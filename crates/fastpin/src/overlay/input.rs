//! 输入：鼠标按下/移动/抬起、选区拖拽与点击动作、快捷键与撤销重做、Focusable 与 IME（EntityInputHandler）。从 overlay/mod.rs 原样搬出（A3-O7）。

use super::*;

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
        Some(
            self.text_edit
                .as_ref()?
                .text_for_range(range_utf16, actual_range),
        )
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(self.text_edit.as_ref()?.selected_range())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.text_edit.as_ref()?.marked_range()
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        if let Some(edit) = self.text_edit.as_mut() {
            edit.unmark();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(edit) = self.text_edit.as_mut() {
            edit.replace(range_utf16, new_text);
            annotate::sync_text_draft(&mut self.editor, &mut self.text_edit);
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
        if let Some(edit) = self.text_edit.as_mut() {
            edit.replace_and_mark(range_utf16, new_text);
            annotate::sync_text_draft(&mut self.editor, &mut self.text_edit);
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
        let edit = self.text_edit.as_ref()?;
        let scale = window.scale_factor().max(0.01);
        Some(edit.ime_bounds(element_bounds, Point { x: 0.0, y: 0.0 }, scale))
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
        self.color_open = false;
        self.outline_color_open = false;
        self.editor.shape_open = false;
        // Any click dismisses the last "copied colour / format" notice.
        self.last_color_notice = None;
        if event.button == MouseButton::Right {
            // Cancel happens on release (same as the C# WM_RBUTTONUP path),
            // so a right press mid-capture does nothing yet.
            if self.phase == Phase::LongCapturing {
                return;
            }
            let discarded = annotate::discard_text_draft(&mut self.editor, &mut self.text_edit);
            self.right_click.pressed(discarded);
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
                let center = POINT {
                    x: state.abs_x + (state.w / 2) as i32,
                    y: state.abs_y + (state.h / 2) as i32,
                };
                state.target = focus_window_under(crate::platform::hwnd_of(window), center);
            }
            return;
        }
        let scale = window.scale_factor();
        self.mouse = Self::pointer_to_capture(event.position, scale);
        if self.phase == Phase::Active {
            if let Some(id) = self.hit_toolbar_item(self.mouse, scale) {
                crate::perf::log_diag(&format!("root mouse_down: toolbar hit id={id}"));
                self.handle_toolbar(id, window, cx);
                return;
            }
        }
        // 画布上的左键按下意味着选区可能被重画、移动或继续标注：先让在途的
        // OCR / 翻译结果过期，避免旧结果在新选区的面板里显示或被复制。
        self.invalidate_pending_result();
        crate::perf::log_diag(&format!(
            "root mouse_down: canvas phase={:?} tool={:?} mouse=({:.0},{:.0})",
            self.phase, self.editor.tool, self.mouse.x, self.mouse.y
        ));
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
        self.down = true;
        self.down_pt = self.mouse;
        self.hit = SelectionHitKind::None;
        if self.phase == Phase::Active && self.has_sel {
            self.on_active_press();
        }
        cx.notify();
    }

    /// Fold a pending text draft into the document. Any click that leaves the text
    /// field -- canvas or toolbar -- has to run this or the typed text is lost.
    pub(super) fn commit_text_draft(&mut self) {
        annotate::commit_text_draft(&mut self.editor, &mut self.text_edit);
    }

    fn on_active_press(&mut self) {
        match self.editor.tool {
            Tool::Select => {
                self.hit = hit_test(self.selection, self.mouse, 8.0);
                // A press fully outside the crop means "start over" when 点击外部
                // is configured to recreate. Drawing tools keep their own press
                // handling below and are deliberately left alone.
                if self.hit == SelectionHitKind::None
                    && matches!(
                        crate::config::get().screenshot.click_outside,
                        crate::config::ClickOutside::Recreate
                    )
                {
                    self.restart_selection();
                    return;
                }
                self.sel_at_press = self.selection;
                let on_handle =
                    self.hit != SelectionHitKind::None && self.hit != SelectionHitKind::Inside;
                if !on_handle {
                    self.editor.pointer_pressed(self.mouse);
                    if self.editor.selected_id.is_some() {
                        self.hit = SelectionHitKind::None;
                    }
                }
            }
            // Drawing tools only start inside the crop. Clipping alone would let a
            // stroke begin off-frame and appear out of nowhere, and a text caret
            // placed outside would be invisible while the user typed into it.
            _ if !self.selection.contains(self.mouse) => {
                self.down = false;
            }
            _ => {
                let press = self.editor.pointer_pressed(self.mouse);
                if let Some(draft) = TextDraft::for_press(&mut self.editor, press, self.mouse) {
                    self.down = false;
                    self.text_edit = Some(draft);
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
        self.from_drag = false;
        self.hit = SelectionHitKind::None;
        self.hover = None;
        self.candidates_at = None;
        self.uia_pending = None;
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
                self.export_selection_and_finish(true, false, window, cx);
                true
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
        if let Some(drag) = self.long.as_ref().and_then(|s| s.trim_drag.as_ref()) {
            // start_ptr was captured from event.position in logical pixels and
            // thumb_extent is measured in logical pixels too; converting the
            // pointer again would put the drag delta in the wrong unit.
            let pointer = f32::from(if drag.axis == Axis::Horizontal {
                event.position.x
            } else {
                event.position.y
            });
            let delta = pointer - drag.start_ptr;
            let edge = drag.edge;
            let start_range = drag.start_range;
            let thumb_extent = drag.thumb_extent;
            if let Some(state) = self.long.as_mut() {
                let canvas = state.total_height.max(1) as u32;
                let next = match edge {
                    crate::longtrim::TrimHit::Handle(which) => crate::longtrim::dragged_edge(
                        start_range,
                        which,
                        match which {
                            crate::longtrim::TrimEdge::Top => start_range.top,
                            crate::longtrim::TrimEdge::Bottom => start_range.bottom,
                        },
                        delta,
                        thumb_extent,
                        canvas,
                    ),
                    crate::longtrim::TrimHit::Band => {
                        crate::longtrim::dragged_band(start_range, delta, thumb_extent, canvas)
                    }
                    crate::longtrim::TrimHit::None => None,
                };
                if let Some(next) = next {
                    state.trim = next;
                }
            }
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
        if event.button == MouseButton::Left {
            if let Some(state) = self.long.as_mut() {
                if state.trim_drag.take().is_some() {
                    cx.notify();
                    return;
                }
            }
        }
        if event.button == MouseButton::Right {
            // 按下已经丢弃了文字草稿：这次松开到此为止，不再取消截图。
            if self.right_click.released() {
                cx.notify();
                return;
            }
            if annotate::discard_text_draft(&mut self.editor, &mut self.text_edit) {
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
        if self.down && self.phase == Phase::Selecting {
            let dx = (self.mouse.x - self.down_pt.x).abs();
            let dy = (self.mouse.y - self.down_pt.y).abs();
            if dx > MIN_RECT || dy > MIN_RECT {
                self.selection =
                    Rect::normalized(self.down_pt.x, self.down_pt.y, self.mouse.x, self.mouse.y);
                self.from_drag = true;
                self.has_sel = true;
            }
        } else if self.down && self.phase == Phase::Active {
            if self.editor.tool != Tool::Select && self.editor.tool != Tool::Text {
                self.editor.resume_press(self.down_pt);
                self.editor.pointer_moved(self.mouse);
                return;
            }
            if self.editor.is_dragging() && self.editor.selected_id.is_some() {
                self.editor.pointer_moved(self.mouse);
                return;
            }
            let bounds = Rect::new(
                0.0,
                0.0,
                self.freeze_size.0 as f64,
                self.freeze_size.1 as f64,
            );
            if self.hit == SelectionHitKind::Inside {
                self.selection = move_rect(
                    self.sel_at_press,
                    self.mouse.x - self.down_pt.x,
                    self.mouse.y - self.down_pt.y,
                    bounds,
                );
            } else if self.hit != SelectionHitKind::None {
                self.selection =
                    resize_rect(self.sel_at_press, self.hit, self.mouse, bounds, MIN_RECT);
            }
        } else if self.phase == Phase::Selecting {
            // Recompute candidates when the mouse moves to a new pixel.
            if self.candidates_at != Some(self.mouse) {
                let hwnd = crate::platform::hwnd_of(window);
                let pt = POINT {
                    x: (self.mouse.x + self.origin_x as f64) as i32,
                    y: (self.mouse.y + self.origin_y as f64) as i32,
                };
                let cached = uia_cache_usable(
                    self.uia_last_target,
                    window_under_point(hwnd, pt),
                    self.uia_last_point,
                    pt,
                );
                // 只有缓存不可用时才丢弃在途查询并重新发起。缓存可用时保留
                // pending，让在途回执仍能被 poll 到并刷新 uia_last_point；
                // 否则每换一像素就 uia_epoch+=1，旧回执必被 epoch 不匹配
                // 丢弃，UIA 结果只在鼠标完全停下时才落地。
                if !cached {
                    self.uia_pending = None;
                    self.request_uia(hwnd, pt);
                }
                // 复用前按当前点重新验证：旧点处的元素矩形不能原样进入候选表，
                // 否则触顶 100 时会挤掉当前位置的有效边界。
                let filtered;
                let uia: &[RECT] = if cached {
                    filtered = filter_uia_for_point(&self.uia_last, pt, UIA_CACHE_PAD);
                    &filtered
                } else {
                    &[]
                };
                let candidates = detect_candidates(
                    self.smart_selection,
                    hwnd,
                    pt,
                    self.origin_x,
                    self.origin_y,
                    self.freeze_size.0,
                    self.freeze_size.1,
                    uia,
                );
                self.candidates = candidates;
                self.candidates_at = Some(self.mouse);
            }
            // Candidates are ordered deepest-first, but still ask for the one
            // containing the cursor so a stale or empty list cannot snap to an
            // unrelated pane.
            self.hover = crate::smart_selection::preview_rect(
                self.smart_selection,
                &self.candidates,
                self.mouse,
            );
        }
    }

    /// Returns true when the fresh selection should be confirmed right away:
    /// the copy-only flow never enters the toolbar phase.
    fn on_up(&mut self) -> bool {
        if !self.down {
            return false;
        }
        self.down = false;
        if self.phase == Phase::Active {
            let press = self.editor.pointer_released();
            // 对话气泡：拖出主体松开后进入文字输入，输入框以该气泡为目标。
            if let Some(draft) = TextDraft::for_press(&mut self.editor, press, self.mouse) {
                self.text_edit = Some(draft);
            }
            return false;
        }
        if self.phase == Phase::Selecting {
            let dx = (self.mouse.x - self.down_pt.x).abs();
            let dy = (self.mouse.y - self.down_pt.y).abs();
            let selected = if dx <= MIN_RECT && dy <= MIN_RECT {
                if let Some(rect) = crate::smart_selection::preview_rect(
                    self.smart_selection,
                    &self.candidates,
                    self.mouse,
                ) {
                    self.selection = rect;
                    self.from_drag = false;
                    self.has_sel = true;
                    true
                } else {
                    false
                }
            } else {
                self.has_sel && self.selection.width > MIN_RECT && self.selection.height > MIN_RECT
            };
            if selected {
                if self.copy_only {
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
        if self.down && self.has_sel && self.selection.width > MIN_RECT {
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
        let from_drag = if self.has_sel { self.from_drag } else { false };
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
        let (write_file, copy) = export_flags_for(self.copy_only);
        Some(OverlayResult {
            confirmed: true,
            write_file,
            copy,
            x: x as u32,
            y: y as u32,
            w: w as u32,
            h: h as u32,
            marks: self.editor.elements.clone(),
        })
    }

    pub(super) fn confirm_action(
        &mut self,
        _: &ConfirmSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.text_edit.is_some() {
            self.commit_text_draft();
            cx.notify();
            return;
        }
        // The C# build ignores Enter mid-capture: 完成 on the bar is the only
        // way out with pixels, so a stray Enter cannot end a scroll early.
        if self.phase == Phase::LongCapturing {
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
        if self.text_edit.is_some() {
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
        // The draft is not in history, so undoing past it would silently drop the
        // previous annotation while the text field stayed on screen.
        if !annotate::discard_text_draft(&mut self.editor, &mut self.text_edit) {
            self.editor.undo();
        }
        cx.notify();
    }

    pub(super) fn redo_action(&mut self, _: &RedoEdit, _: &mut Window, cx: &mut Context<Self>) {
        if self.text_edit.is_none() {
            self.editor.redo();
        }
        cx.notify();
    }

    /// Only Backspace lives here. Characters arrive through the
    /// `EntityInputHandler` below (WM_CHAR and the IME result string), which is
    /// also what makes Chinese input work; inserting `key_char` as well would
    /// type every Latin key twice.
    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(edit) = self.text_edit.as_mut() {
            if event.keystroke.key == "backspace" && edit.backspace() {
                annotate::sync_text_draft(&mut self.editor, &mut self.text_edit);
                cx.notify();
            }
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
