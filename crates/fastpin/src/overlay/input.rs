//! 输入：鼠标按下/移动/抬起、选区拖拽与点击动作、快捷键与撤销重做、Focusable 与 IME（EntityInputHandler）。从 overlay/mod.rs 原样搬出（A3-O7）。

use super::annotation::{TextKey, TextKeyMods};
use super::*;
use gpui::ClipboardItem;

const MIN_RECT: f64 = 5.0;

impl Focusable for OverlayView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Text input for the draft: the caret is always at the end, so this is the
/// minimum the platform needs -- append committed text, keep the IME's
/// composition string marked so the next update replaces it, and tell the IME
/// where the draft sits so the candidate window opens next to it.
impl EntityInputHandler for OverlayView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        self.ann.ime_text_for_range(range_utf16, actual_range)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        self.ann.ime_selected_range()
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.ann.ime_marked_range()
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.ann.ime_unmark();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The overlay repaints only when a draft actually changed.
        if self.ann.ime_replace(range_utf16, new_text) {
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range_utf16: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ann.ime_replace_and_mark(range_utf16, new_text) {
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let scale = window.scale_factor().max(0.01);
        self.ann
            .ime_bounds(element_bounds, Point { x: 0.0, y: 0.0 }, scale)
    }

    fn character_index_for_point(
        &mut self,
        _: GpuiPoint<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

/// Pointer press state: whether a button is held, where it went down, what it
/// hit, the selection at press time and the right-click release gate.
pub(super) struct PressState {
    pub(super) down: bool,
    pub(super) down_pt: Point,
    pub(super) from_drag: bool,
    pub(super) hit: SelectionHitKind,
    sel_at_press: Rect,
    /// 右键按下丢弃文字草稿后吞掉随后的松开，避免顺带取消整个截图。
    right_click: annotate::RightClickGate,
}

impl PressState {
    pub(super) fn new() -> Self {
        Self {
            down: false,
            down_pt: Point { x: 0.0, y: 0.0 },
            from_drag: false,
            hit: SelectionHitKind::None,
            sel_at_press: Rect::new(0.0, 0.0, 0.0, 0.0),
            right_click: annotate::RightClickGate::default(),
        }
    }
}

impl OverlayView {
    fn pointer_to_capture(pos: GpuiPoint<Pixels>, scale: f32) -> Point {
        Point {
            x: (f32::from(pos.x) * scale) as f64,
            y: (f32::from(pos.y) * scale) as f64,
        }
    }

    pub(super) fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.visible {
            return;
        }
        // The toolbar and the popup occlude and stop propagation, so reaching
        // here means the click landed outside both.
        self.ann.close_popups();
        // Any click dismisses the last "copied colour / format" notice.
        self.magnifier.last_color_notice = None;
        if event.button == MouseButton::Right {
            // Cancel happens on release (same as the C# WM_RBUTTONUP path),
            // so a right press mid-capture does nothing yet.
            if self.phase == Phase::LongCapturing {
                return;
            }
            let discarded = self.ann.discard_text();
            self.press.right_click.pressed(discarded);
            if discarded {
                cx.notify();
                return;
            }
            self.cancel(window, cx);
            return;
        }
        // Middle click can be bound to the same finished-crop shortcuts as a
        // left double-click. It only has an effect once a crop exists.
        if event.button == MouseButton::Middle
            && self.trigger_click_action(crate::config::get().screenshot.middle_click, window, cx)
        {
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        if self.phase == Phase::LongCapturing {
            // The selection is click-through; what little lands here is the
            // dim backdrop, which must not start a drag or an edit. Clicking
            // the backdrop also activates this window, which would steal the
            // wheel back -- hand the foreground to the scroll target again.
            if let Some(state) = self.long.as_mut() {
                state.refocus_target(crate::platform::hwnd_of(window));
            }
            return;
        }
        let scale = window.scale_factor();
        self.mouse = Self::pointer_to_capture(event.position, scale);
        if self.phase == Phase::Active
            && let Some(id) = self.hit_toolbar_item(self.mouse, scale)
        {
            crate::perf::log_diag(&format!("root mouse_down: toolbar hit id={id}"));
            self.handle_toolbar(id, window, cx);
            return;
        }
        // 画布上的左键按下意味着选区可能被重画、移动或继续标注：先让在途的
        // OCR / 翻译结果过期，避免旧结果在新选区的面板里显示或被复制。
        self.invalidate_pending_result();
        crate::perf::log_diag(&format!(
            "root mouse_down: canvas phase={:?} tool={:?} mouse=({:.0},{:.0})",
            self.phase, self.ann.session.tool, self.mouse.x, self.mouse.y
        ));
        // 按在正在输入的文字上：放插入点 / 开始拖选，不提交草稿（拖动和
        // 松开走 `ann.drag` / `ann.release`）。按在别处照旧提交。
        if self.phase == Phase::Active && self.ann.text_press(self.mouse) {
            self.press.down = true;
            self.press.down_pt = self.mouse;
            self.press.hit = SelectionHitKind::None;
            cx.notify();
            return;
        }
        self.commit_text_draft();
        // A left double-click on a finished crop runs the configured shortcut.
        // When it closes the overlay the matching release is swallowed by the
        // `!visible` guard in on_mouse_up.
        if event.click_count >= 2
            && self.trigger_click_action(
                crate::config::get().screenshot.left_double_click,
                window,
                cx,
            )
        {
            return;
        }
        self.press.down = true;
        self.press.down_pt = self.mouse;
        self.press.hit = SelectionHitKind::None;
        if self.phase == Phase::Active && self.has_sel {
            self.on_active_press();
        }
        cx.notify();
    }

    /// Fold a pending text draft into the document. Any click that leaves the text
    /// field -- canvas or toolbar -- has to run this or the typed text is lost.
    pub(super) fn commit_text_draft(&mut self) {
        self.ann.commit_text();
    }

    fn on_active_press(&mut self) {
        match self.ann.session.tool {
            Tool::Select => {
                self.press.hit = hit_test(self.selection, self.mouse, 8.0);
                // A press fully outside the crop means "start over" when 点击外部
                // is configured to recreate. Drawing tools keep their own press
                // handling below and are deliberately left alone.
                if self.press.hit == SelectionHitKind::None
                    && matches!(
                        crate::config::get().screenshot.click_outside,
                        crate::config::ClickOutside::Recreate
                    )
                {
                    self.restart_selection();
                    return;
                }
                self.press.sel_at_press = self.selection;
                let on_handle = self.press.hit != SelectionHitKind::None
                    && self.press.hit != SelectionHitKind::Inside;
                if !on_handle {
                    self.ann.session.pointer_pressed(self.mouse);
                    if self.ann.session.selected_id.is_some() {
                        self.press.hit = SelectionHitKind::None;
                    }
                }
            }
            // Drawing tools only start inside the crop. Clipping alone would let a
            // stroke begin off-frame and appear out of nowhere, and a text caret
            // placed outside would be invisible while the user typed into it.
            _ if !self.selection.contains(self.mouse) => {
                self.press.down = false;
            }
            _ => {
                if self.ann.press(self.mouse) {
                    // A text input opened: the press ends here, no drag follows.
                    self.press.down = false;
                }
            }
        }
    }

    /// Clears the finished crop and returns to the fresh-drag phase so the drag
    /// that follows this press defines a replacement selection. Used by
    /// 点击外部 = 重新框选; `down`/`down_pt` stay set for that drag.
    fn restart_selection(&mut self) {
        self.selection = Rect::new(0.0, 0.0, 0.0, 0.0);
        self.has_sel = false;
        self.press.from_drag = false;
        self.press.hit = SelectionHitKind::None;
        self.hover = None;
        self.picker.candidates_at = None;
        self.picker.uia_pending = None;
        self.phase = Phase::Selecting;
    }

    /// Runs the action bound to a left double-click / middle click on a finished
    /// crop. Returns true when the overlay was closed, so the caller stops
    /// processing the event.
    fn trigger_click_action(
        &mut self,
        action: crate::config::ClickAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::config::ClickAction;
        if !self.visible || self.phase != Phase::Active || !self.has_sel {
            return false;
        }
        match action {
            ClickAction::None => false,
            ClickAction::Complete => {
                self.confirm(window, cx);
                true
            }
            ClickAction::Copy => {
                self.export_selection_and_finish(false, true, window, cx);
                true
            }
            ClickAction::Save => {
                self.save(window, cx);
                // Cancelling the Save As dialog leaves the overlay open.
                !self.visible
            }
        }
    }

    /// Exports the finished crop with fixed write/copy flags and closes the
    /// overlay. `confirm` honours the export-page switches instead; a click
    /// shortcut needs a deterministic destination, so it uses this path.
    fn export_selection_and_finish(
        &mut self,
        write_file: bool,
        copy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut result) = self.result_from_current() else {
            return;
        };
        result.write_file = write_file;
        result.copy = copy;
        let source = self.capture_source();
        if let Some(cap) = self.cap.as_ref() {
            crate::app::export_annotated_region(cx, cap, &result, source);
        }
        self.finish(empty_result(), window, cx);
    }

    pub(super) fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.visible {
            return;
        }
        // A trim drag outranks the canvas tools: it owns the pointer from press
        // to release, even after it leaves the thumbnail. Recomputing from the
        // press-time range keeps the pointer delta authoritative.
        if let Some(state) = self.long.as_mut()
            && state.drag_trim(event.position)
        {
            cx.notify();
            return;
        }
        self.mouse = Self::pointer_to_capture(event.position, window.scale_factor());
        self.on_move(window);
        cx.notify();
    }

    pub(super) fn on_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.visible {
            return;
        }
        // Ending a trim drag: release the pointer before anything else looks at
        // it, so the click that ends a drag is not also read as a canvas click.
        if event.button == MouseButton::Left
            && let Some(state) = self.long.as_mut()
            && state.end_trim_drag()
        {
            cx.notify();
            return;
        }
        if event.button == MouseButton::Right {
            // 按下已经丢弃了文字草稿：这次松开到此为止，不再取消截图。
            if self.press.right_click.released() {
                cx.notify();
                return;
            }
            if self.ann.discard_text() {
                cx.notify();
                return;
            }
            // Mid-capture a right-click only cancels the session (the C#
            // HandleRightRelease path); the overlay itself stays open.
            if self.phase == Phase::LongCapturing {
                self.cancel_long_capture(window, cx);
                return;
            }
            self.cancel(window, cx);
            return;
        }
        if self.phase == Phase::LongCapturing {
            return;
        }
        if event.button == MouseButton::Middle {
            // A middle-click shortcut fires on press; its release is swallowed
            // here like any other non-left button.
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        self.mouse = Self::pointer_to_capture(event.position, window.scale_factor());
        if self.on_up() {
            self.confirm(window, cx);
        }
        cx.notify();
    }

    fn on_move(&mut self, window: &mut Window) {
        if self.press.down && self.phase == Phase::Selecting {
            let dx = (self.mouse.x - self.press.down_pt.x).abs();
            let dy = (self.mouse.y - self.press.down_pt.y).abs();
            if dx > MIN_RECT || dy > MIN_RECT {
                self.selection = Rect::normalized(
                    self.press.down_pt.x,
                    self.press.down_pt.y,
                    self.mouse.x,
                    self.mouse.y,
                );
                self.press.from_drag = true;
                self.has_sel = true;
            }
        } else if self.press.down && self.phase == Phase::Active {
            // 旋转时按住 Shift 吸附 15°（会话在移动时读）。
            self.ann.session.shift = window.modifiers().shift;
            if self.ann.drag(self.press.down_pt, self.mouse) {
                return;
            }
            let bounds = Rect::new(
                0.0,
                0.0,
                self.freeze_size.0 as f64,
                self.freeze_size.1 as f64,
            );
            if self.press.hit == SelectionHitKind::Inside {
                self.selection = move_rect(
                    self.press.sel_at_press,
                    self.mouse.x - self.press.down_pt.x,
                    self.mouse.y - self.press.down_pt.y,
                    bounds,
                );
            } else if self.press.hit != SelectionHitKind::None {
                self.selection = resize_rect(
                    self.press.sel_at_press,
                    self.press.hit,
                    self.mouse,
                    bounds,
                    MIN_RECT,
                );
            }
        } else if self.phase == Phase::Selecting {
            // Recompute candidates when the mouse moves to a new pixel.
            if self.picker.candidates_at != Some(self.mouse) {
                let hwnd = crate::platform::hwnd_of(window);
                let pt = POINT {
                    x: (self.mouse.x + self.origin_x as f64) as i32,
                    y: (self.mouse.y + self.origin_y as f64) as i32,
                };
                let cached = uia_cache_usable(
                    self.picker.uia_last_target,
                    window_under_point(hwnd, pt),
                    self.picker.uia_last_point,
                    pt,
                );
                // 只有缓存不可用时才丢弃在途查询并重新发起。缓存可用时保留
                // pending，让在途回执仍能被 poll 到并刷新 uia_last_point；
                // 否则每换一像素就 uia_epoch+=1，旧回执必被 epoch 不匹配
                // 丢弃，UIA 结果只在鼠标完全停下时才落地。
                if !cached {
                    self.picker.uia_pending = None;
                    self.request_uia(hwnd, pt);
                }
                // 复用前按当前点重新验证：旧点处的元素矩形不能原样进入候选表，
                // 否则触顶 100 时会挤掉当前位置的有效边界。
                let filtered;
                let uia: &[RECT] = if cached {
                    filtered = filter_uia_for_point(&self.picker.uia_last, pt, UIA_CACHE_PAD);
                    &filtered
                } else {
                    &[]
                };
                let candidates = detect_candidates(
                    self.picker.smart_selection,
                    hwnd,
                    pt,
                    self.origin_x,
                    self.origin_y,
                    self.freeze_size.0,
                    self.freeze_size.1,
                    uia,
                );
                self.picker.candidates = candidates;
                self.picker.candidates_at = Some(self.mouse);
            }
            // Candidates are ordered deepest-first, but still ask for the one
            // containing the cursor so a stale or empty list cannot snap to an
            // unrelated pane.
            self.hover = crate::smart_selection::preview_rect(
                self.picker.smart_selection,
                &self.picker.candidates,
                self.mouse,
            );
        }
    }

    /// Returns true when the fresh selection should be confirmed right away:
    /// the copy-only flow never enters the toolbar phase.
    fn on_up(&mut self) -> bool {
        if !self.press.down {
            return false;
        }
        self.press.down = false;
        if self.phase == Phase::Active {
            // 对话气泡：拖出主体松开后进入文字输入，输入框以该气泡为目标。
            self.ann.release(self.mouse);
            return false;
        }
        if self.phase == Phase::Selecting {
            let dx = (self.mouse.x - self.press.down_pt.x).abs();
            let dy = (self.mouse.y - self.press.down_pt.y).abs();
            let selected = if dx <= MIN_RECT && dy <= MIN_RECT {
                if let Some(rect) = crate::smart_selection::preview_rect(
                    self.picker.smart_selection,
                    &self.picker.candidates,
                    self.mouse,
                ) {
                    self.selection = rect;
                    self.press.from_drag = false;
                    self.has_sel = true;
                    true
                } else {
                    false
                }
            } else {
                self.has_sel && self.selection.width > MIN_RECT && self.selection.height > MIN_RECT
            };
            if selected {
                if self.opts.copy_only {
                    return true;
                }
                self.phase = Phase::Active;
            }
        }
        false
    }

    pub(super) fn current_rect(&self) -> Option<Rect> {
        if matches!(self.phase, Phase::Active | Phase::LongCapturing) && self.has_sel {
            return Some(self.selection);
        }
        if self.press.down && self.has_sel && self.selection.width > MIN_RECT {
            return Some(self.selection);
        }
        self.hover
    }

    pub(super) fn result_from_current(&self) -> Option<OverlayResult> {
        let rect = if self.has_sel {
            self.selection
        } else {
            self.hover?
        };
        if rect.width < 2.0 || rect.height < 2.0 {
            return None;
        }
        let from_drag = if self.has_sel {
            self.press.from_drag
        } else {
            false
        };
        let (x, y, w, h) = physical_source_rect(
            rect,
            from_drag,
            self.freeze_size.0 as f64,
            self.freeze_size.1 as f64,
            self.freeze_size.0 as i32,
            self.freeze_size.1 as i32,
        );
        if w < 2 || h < 2 {
            return None;
        }
        let (write_file, copy) = export_flags_for(self.opts.copy_only);
        Some(OverlayResult {
            confirmed: true,
            write_file,
            save_as: None,
            copy,
            x: x as u32,
            y: y as u32,
            w: w as u32,
            h: h as u32,
            marks: self.ann.session.elements.clone(),
        })
    }

    pub(super) fn confirm_action(
        &mut self,
        _: &ConfirmSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Enter 在文字里换行（Snow Shot 同）；Ctrl+Enter / Esc / 点别处结束
        // 输入，见 `on_key_down` / `cancel_action`。
        if self.ann.text.is_some() {
            self.ann.newline();
            cx.notify();
            return;
        }
        // Mid-capture Enter finishes the stitch (same as the completed bar's 完成
        // button); Esc / right-click still cancel.
        if self.phase == Phase::LongCapturing {
            self.finish_long_capture(window, cx);
            return;
        }
        self.confirm(window, cx);
    }

    pub(super) fn cancel_action(
        &mut self,
        _: &CancelOverlay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 和 Snow Shot 一致：Esc 提交正在输入的文字并结束输入，而不是丢掉。
        // 只结束输入，不顺带关闭覆盖层；再按一次 Esc 才取消截图。
        if self.ann.text.is_some() {
            self.commit_text_draft();
            cx.notify();
            return;
        }
        // Esc mid-capture drops the session and returns to the editor, same
        // as the C# LongCaptureCancel path -- it never closes the overlay.
        if self.phase == Phase::LongCapturing {
            self.cancel_long_capture(window, cx);
            return;
        }
        self.cancel(window, cx);
    }

    pub(super) fn undo_action(&mut self, _: &UndoEdit, _: &mut Window, cx: &mut Context<Self>) {
        // First undo only drops an open draft (see `AnnotationState::undo`).
        self.ann.undo();
        cx.notify();
    }

    pub(super) fn redo_action(&mut self, _: &RedoEdit, _: &mut Window, cx: &mut Context<Self>) {
        self.ann.redo();
        cx.notify();
    }

    /// Editing keys only (caret movement, Backspace / Delete, Shift+Enter,
    /// Ctrl+Enter, Ctrl+V; see `AnnotationState::text_key`). Characters
    /// arrive through the `EntityInputHandler` below (WM_CHAR and the IME
    /// result string), which is also what makes Chinese input work; inserting
    /// `key_char` as well would type every Latin key twice.
    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ann.text.is_some() {
            let key = event.keystroke.key.as_str();
            let mods = TextKeyMods::from(&event.keystroke.modifiers);
            let paste = || cx.read_from_clipboard().and_then(|item| item.text());
            match self.ann.text_key(key, mods, paste) {
                TextKey::Ignored => {}
                TextKey::Copy(text) => {
                    // 输入中 Ctrl+C / Ctrl+X 复制 / 剪切选中的文字（同 Snow Shot）。
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    cx.stop_propagation();
                    cx.notify();
                }
                TextKey::Handled | TextKey::Commit => {
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            return;
        }
        // Delete / Backspace 删除选中的元素（一条可撤销记录）。
        if matches!(event.keystroke.key.as_str(), "delete" | "backspace")
            && !event.keystroke.modifiers.modified()
            && self.ann.delete_selected()
        {
            cx.notify();
            return;
        }
        // 录屏模式：F / 空格录鼠标所在的整块显示器（取色快捷键在这里不生效）。
        if self.opts.record_mode
            && event.keystroke.modifiers == Default::default()
            && matches!(event.keystroke.key.as_str(), "f" | "space")
        {
            self.start_recording_monitor(window, cx);
            return;
        }
        // Plain `c` / `f` are colour-picker shortcuts outside text editing.
        // Checking the modifiers keeps `ctrl-c` and `shift-f` out.
        if event.keystroke.modifiers == Default::default() {
            match event.keystroke.key.as_str() {
                "c" => self.copy_picked_color(&CopyPickedColor, window, cx),
                "f" => self.cycle_picked_color_format(&CycleColorFormat, window, cx),
                _ => {}
            }
        }
    }
}
