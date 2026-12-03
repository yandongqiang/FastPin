//! 生命周期：显示/复用覆盖层窗口、从截图构造与重置、完成/保存/取消、导出标志、选区像素与遮罩准备。从 overlay/mod.rs 原样搬出（A3-O8）。

use super::*;

/// 完成 / Enter 按「输出」页的两个独立开关决定是否写文件与复制；
/// 工具栏的保存按钮另有语义，只写文件、不复制（见 `save`）。
fn complete_export_flags() -> (bool, bool) {
    let export = crate::config::get().screenshot.export;
    (export.auto_save, export.auto_copy)
}

/// 仅复制（Ctrl+Alt+W 快速截图）无论「输出」页的两个开关如何，都只写剪贴板：
/// 关掉 auto_copy 后不能让热键什么都不做，开启 auto_save 后也不能偷偷写文件。
pub(super) fn export_flags_for(copy_only: bool) -> (bool, bool) {
    if copy_only {
        (false, true)
    } else {
        complete_export_flags()
    }
}

pub fn bench_auto_hide_enabled() -> bool {
    std::env::var_os("FASTPIN_BENCH").is_some()
}

thread_local! {
    pub(super) static OVERLAY_WINDOW: RefCell<Option<WindowHandle<OverlayView>>> = const { RefCell::new(None) };
    // 同一个覆盖层窗口会被后续截图复用，光比对句柄分不清新旧捕获。每开始一
    // 张新图就换一代，finish 排的延迟隐藏只能作用于它自己那一代。
    static OVERLAY_GENERATION: Cell<u64> = const { Cell::new(0) };
    static KEYS_BOUND: Cell<bool> = const { Cell::new(false) };
}

pub(crate) struct OverlayResult {
    pub confirmed: bool,
    pub write_file: bool,
    pub copy: bool,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub marks: Vec<Element>,
}

pub(super) fn empty_result() -> OverlayResult {
    OverlayResult {
        confirmed: false,
        write_file: false,
        copy: false,
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        marks: Vec::new(),
    }
}

pub fn show_overlay(
    cx: &mut App,
    cap: CapturedDesktop,
    perf: &mut PerfSession,
    copy_only: bool,
) -> Entity<OverlayView> {
    bind_overlay_keys(cx);
    let session = std::mem::replace(perf, PerfSession::start());
    let smart_selection = crate::config::get().screenshot.smart_selection;
    match show_overlay_inner(cx, cap, session, copy_only, smart_selection) {
        Ok(entity) => entity,
        Err(e) => {
            eprintln!("overlay: {e}");
            crate::app::complete_region_shot(
                empty_result(),
                None,
                None,
                if copy_only { "copyOnly" } else { "region" },
                cx,
            );
            cx.new(OverlayView::placeholder)
        }
    }
}

fn bind_overlay_keys(cx: &mut App) {
    if KEYS_BOUND.get() {
        return;
    }
    cx.bind_keys(vec![
        KeyBinding::new("enter", ConfirmSelection, Some("Overlay")),
        KeyBinding::new("escape", CancelOverlay, Some("Overlay")),
        KeyBinding::new("ctrl-z", UndoEdit, Some("Overlay")),
        KeyBinding::new("ctrl-y", RedoEdit, Some("Overlay")),
        // `c` / `f` are handled in `on_key_down` rather than bound here: a
        // binding is dispatched before character input, so it would swallow
        // the letters while the text tool is active.
    ]);
    KEYS_BOUND.set(true);
}

fn show_overlay_inner(
    cx: &mut App,
    cap: CapturedDesktop,
    perf: PerfSession,
    copy_only: bool,
    smart_selection: crate::config::SmartSelectionMode,
) -> Result<Entity<OverlayView>> {
    // 无论复用旧窗口还是新建窗口，这都是一张全新的截图；上一张 finish 时
    // 挂起的延迟隐藏必须在回调里发现自己已经过期。
    OVERLAY_GENERATION.with(|g| g.set(g.get().wrapping_add(1)));
    let swap = match cx.with_gpu_context(|device, context| {
        present_freeze_from_texture(
            device,
            context,
            &cap.sdr_display,
            cap.width,
            cap.height,
            cap.generation,
        )
    }) {
        Some(Ok(s)) => s,
        Some(Err(e)) => return Err(e),
        None => return Err(crate::error::Error::new("GPU context unavailable")),
    };

    if let Some(handle) = OVERLAY_WINDOW.with(|slot| *slot.borrow()) {
        if let Ok(entity) = handle.entity(cx) {
            let _ = handle.update(cx, |view, window, cx| {
                view.reset_from_capture(cap, perf, swap, copy_only, smart_selection, window, cx);
                view.attach_and_show(window, cx);
            });
            return Ok(entity);
        }
    }

    let bounds = Bounds {
        origin: point(px(cap.origin_x as f32), px(cap.origin_y as f32)),
        size: size(px(cap.width as f32), px(cap.height as f32)),
    };
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                focus: true,
                show: false,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx| {
                    OverlayView::from_capture(
                        cx,
                        cap,
                        perf,
                        swap,
                        copy_only,
                        smart_selection,
                        window,
                    )
                })
            },
        )
        .map_err(|e| crate::error::Error::new(e.to_string()))?;

    OVERLAY_WINDOW.with(|slot| {
        *slot.borrow_mut() = Some(handle);
    });

    let entity = handle
        .entity(cx)
        .map_err(|e| crate::error::Error::new(e.to_string()))?;
    let _ = handle.update(cx, |view, window, cx| {
        view.attach_and_show(window, cx);
    });
    Ok(entity)
}

impl OverlayView {
    fn placeholder(cx: &mut Context<Self>) -> Self {
        let screenshot = crate::config::get().screenshot;
        Self {
            selection: Rect::new(0.0, 0.0, 0.0, 0.0),
            hover: None,
            mouse: Point { x: 0.0, y: 0.0 },
            freeze_size: (1, 1),
            focus_handle: cx.focus_handle(),
            cap: None,
            perf: Rc::new(RefCell::new(None)),
            freeze_swap: None,
            freeze_generation: None,
            recovering_gpu: false,
            origin_x: 0,
            origin_y: 0,
            phase: Phase::Selecting,
            down: false,
            down_pt: Point { x: 0.0, y: 0.0 },
            from_drag: false,
            has_sel: false,
            windows: Vec::new(),
            candidates: Vec::new(),
            smart_selection: crate::config::SmartSelectionMode::default(),
            candidates_at: None,
            uia_pending: None,
            uia_last: Vec::new(),
            uia_last_target: None,
            uia_last_point: POINT::default(),
            uia_epoch: 0,
            uia_session: 0,
            uia_timeouts: 0,
            uia_blocked_hwnd: None,
            monitor_rects: Vec::new(),
            display_vd_origin: None,
            resync_pending: false,
            resync_self_change: false,
            display_subscription: None,
            hit: SelectionHitKind::None,
            sel_at_press: Rect::new(0.0, 0.0, 0.0, 0.0),
            start: Instant::now(),
            visible: false,
            mag: None,
            mag_origin: None,
            editor: Session::new(),
            text_edit: None,
            right_click: annotate::RightClickGate::default(),
            mosaic_cache: RefCell::new(None),
            mask_cache: RefCell::new(None),
            spotlight_cache: RefCell::new(None),
            panel: None,
            panel_text: None,
            capture_warning: None,
            hidden_toolbar_items: crate::config::get().screenshot.hidden_toolbar_items,
            toolbar_position: screenshot.toolbar_position,
            panel_position: screenshot.panel_position,
            toolbar_remember_pos: screenshot.toolbar_remember_pos,
            panel_remember_pos: screenshot.panel_remember_pos,
            copy_only: false,
            show_magnifier: screenshot.show_magnifier,
            show_info_bar: screenshot.show_info_bar,
            show_guides: screenshot.show_guides,
            show_shortcut_hints: screenshot.show_shortcut_hints,
            picked_color: None,
            color_format: crate::colorpicker::ColorFormat::Hex,
            last_color_notice: None,
            color_open: false,
            outline_color_open: false,
            long: None,
            long_seq: 0,
            result_seq: 0,
            recognition_in_flight: false,
        }
    }

    fn from_capture(
        cx: &mut Context<Self>,
        cap: CapturedDesktop,
        perf: PerfSession,
        swap: IDXGISwapChain1,
        copy_only: bool,
        smart_selection: crate::config::SmartSelectionMode,
        window: &mut Window,
    ) -> Self {
        let freeze_generation = Some(cap.generation);
        let capture_warning = missing_regions_warning(&cap.missing_regions);
        let screenshot = crate::config::get().screenshot;
        let mut view = Self {
            selection: Rect::new(0.0, 0.0, 0.0, 0.0),
            hover: None,
            mouse: Point { x: 0.0, y: 0.0 },
            freeze_size: (cap.width, cap.height),
            focus_handle: cx.focus_handle(),
            cap: Some(cap),
            perf: Rc::new(RefCell::new(Some(perf))),
            freeze_swap: Some(swap),
            freeze_generation,
            recovering_gpu: false,
            origin_x: 0,
            origin_y: 0,
            phase: Phase::Selecting,
            down: false,
            down_pt: Point { x: 0.0, y: 0.0 },
            from_drag: false,
            has_sel: false,
            windows: Vec::new(),
            candidates: Vec::new(),
            smart_selection,
            candidates_at: None,
            uia_pending: None,
            uia_last: Vec::new(),
            uia_last_target: None,
            uia_last_point: POINT::default(),
            uia_epoch: 0,
            uia_session: 0,
            uia_timeouts: 0,
            uia_blocked_hwnd: None,
            monitor_rects: Vec::new(),
            display_vd_origin: None,
            resync_pending: false,
            resync_self_change: false,
            display_subscription: None,
            hit: SelectionHitKind::None,
            sel_at_press: Rect::new(0.0, 0.0, 0.0, 0.0),
            start: Instant::now(),
            visible: true,
            mag: None,
            mag_origin: None,
            editor: Session::new(),
            text_edit: None,
            right_click: annotate::RightClickGate::default(),
            mosaic_cache: RefCell::new(None),
            mask_cache: RefCell::new(None),
            spotlight_cache: RefCell::new(None),
            panel: None,
            panel_text: Some(cx.new(|c| TextareaState::new(window, c))),
            capture_warning,
            hidden_toolbar_items: crate::config::get().screenshot.hidden_toolbar_items,
            toolbar_position: screenshot.toolbar_position,
            panel_position: screenshot.panel_position,
            toolbar_remember_pos: screenshot.toolbar_remember_pos,
            panel_remember_pos: screenshot.panel_remember_pos,
            copy_only,
            show_magnifier: screenshot.show_magnifier,
            show_info_bar: screenshot.show_info_bar,
            show_guides: screenshot.show_guides,
            show_shortcut_hints: screenshot.show_shortcut_hints,
            picked_color: None,
            color_format: crate::colorpicker::ColorFormat::Hex,
            last_color_notice: None,
            color_open: false,
            outline_color_open: false,
            long: None,
            long_seq: 0,
            result_seq: 0,
            recognition_in_flight: false,
        };
        view.sync_from_cap(window);
        view.register_display_resync(cx, window);
        view
    }

    #[allow(clippy::too_many_arguments)]
    fn reset_from_capture(
        &mut self,
        cap: CapturedDesktop,
        perf: PerfSession,
        swap: IDXGISwapChain1,
        copy_only: bool,
        smart_selection: crate::config::SmartSelectionMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let screenshot = crate::config::get().screenshot;
        self.selection = Rect::new(0.0, 0.0, 0.0, 0.0);
        self.hover = None;
        self.mouse = Point { x: 0.0, y: 0.0 };
        self.freeze_size = (cap.width, cap.height);
        let missing_regions = cap.missing_regions.clone();
        self.cap = Some(cap);
        self.perf = Rc::new(RefCell::new(Some(perf)));
        self.freeze_swap = Some(swap);
        self.freeze_generation = self.cap.as_ref().map(|c| c.generation);
        self.recovering_gpu = false;
        self.phase = Phase::Selecting;
        self.down = false;
        self.from_drag = false;
        self.has_sel = false;
        self.hit = SelectionHitKind::None;
        self.start = Instant::now();
        self.visible = true;
        self.mag = None;
        self.mag_origin = None;
        self.editor = Session::new();
        self.text_edit = None;
        self.mask_cache = RefCell::new(None);
        self.panel = None;
        self.hidden_toolbar_items = crate::config::get().screenshot.hidden_toolbar_items;
        self.toolbar_position = screenshot.toolbar_position;
        self.panel_position = screenshot.panel_position;
        self.toolbar_remember_pos = screenshot.toolbar_remember_pos;
        self.panel_remember_pos = screenshot.panel_remember_pos;
        self.copy_only = copy_only;
        self.show_magnifier = screenshot.show_magnifier;
        self.show_info_bar = screenshot.show_info_bar;
        self.show_guides = screenshot.show_guides;
        self.show_shortcut_hints = screenshot.show_shortcut_hints;
        self.picked_color = None;
        self.last_color_notice = None;
        self.smart_selection = smart_selection;
        self.candidates.clear();
        self.candidates_at = None;
        // 上一张图的 UIA 回执和缓存都不能落到这一张图上。
        self.uia_pending = None;
        self.uia_last.clear();
        self.uia_last_target = None;
        // 新一轮截图：worker 据此刷新 snow-shot selector 的窗口快照。
        self.uia_session = self.uia_session.wrapping_add(1);
        self.uia_timeouts = 0;
        self.uia_blocked_hwnd = None;
        self.color_open = false;
        self.outline_color_open = false;
        self.long = None;
        self.long_seq = self.long_seq.wrapping_add(1);
        // 新一轮截图：上一张图的 OCR / 翻译回执不能再落到这张图上。
        self.invalidate_pending_result();
        set_long_passthrough(crate::platform::hwnd_of(window), None);
        self.sync_from_cap(window);
        // 多显示器时某一路 WGC/DXGI 都失败会留下空白区域。采集层已写日志，
        // 这里用独立于 panel 的常驻横幅提示：panel 在选区完成前不会渲染。
        self.capture_warning = missing_regions_warning(&missing_regions);
        cx.notify();
    }

    pub(super) fn schedule_bench_auto_hide(&self, cx: &mut Context<Self>) {
        let perf = self.perf.clone();
        cx.spawn(async move |_this, cx| {
            for _ in 0..5_000 {
                cx.background_executor()
                    .timer(Duration::from_millis(1))
                    .await;
                let ready = perf
                    .borrow()
                    .as_ref()
                    .map(|p| p.has_mark("T7"))
                    .unwrap_or(true);
                if ready {
                    break;
                }
            }
            cx.update(|cx| {
                if let Some(handle) = OVERLAY_WINDOW.with(|s| *s.borrow()) {
                    let _ = handle.update(cx, |view, window, cx| {
                        view.cancel(window, cx);
                    });
                }
            });
        })
        .detach();
    }

    fn hide_window(window: &Window) {
        unsafe {
            let _ = ShowWindow(crate::platform::hwnd_of(window), SW_HIDE);
        }
    }

    /// Capture-origin tag persisted with history records. The overlay is only
    /// opened for region or copy-only shots; long previews tag themselves.
    pub(super) fn capture_source(&self) -> &'static str {
        if self.copy_only {
            "copyOnly"
        } else {
            "region"
        }
    }

    pub(super) fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        let Some(result) = self.result_from_current() else {
            return;
        };
        self.finish(result, window, cx);
    }

    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut result) = self.result_from_current() else {
            return;
        };
        result.copy = false;
        result.write_file = true;
        let source = self.capture_source();
        if let Some(cap) = self.cap.as_ref() {
            crate::app::export_annotated_region(cx, cap, &result, source);
        }
        // 「保存」即结束本次截图：不 finish 的话覆盖层保持可见、BUSY 不清，
        // 用户随后点「完成」会再导出一次同一张图，写两份文件。
        self.finish(empty_result(), window, cx);
    }

    pub(super) fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.finish(empty_result(), window, cx);
    }

    pub(super) fn finish(
        &mut self,
        result: OverlayResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 截图会话结束：在途的 OCR / 翻译 / 表格识别回执都必须作废，否则用户
        // 取消后仍可能弹出面板或打开编辑器。
        self.invalidate_pending_result();
        self.visible = false;
        // Whatever path ends the capture, the click-through and any poll task
        // must not outlive it.
        self.long = None;
        set_long_passthrough(crate::platform::hwnd_of(window), None);
        // Hide only once the now-empty frame has been committed, so nothing of this
        // capture survives in gpui's swap chain for the next one to flash. Hiding is
        // idempotent, and a full-screen topmost window that never goes away would be
        // far worse than a flash, so a timer hides it regardless if that frame never
        // arrives. Both callbacks are bound to this capture's generation: if another
        // screenshot has already started, they must not hide its (reused) window
        // while that new view still thinks it is visible.
        let gen = OVERLAY_GENERATION.with(|g| g.get());
        window.on_next_frame(move |window, _cx| {
            if OVERLAY_GENERATION.with(|g| g.get()) != gen {
                return;
            }
            let _ = window.wait_for_commit_completion();
            Self::hide_window(window);
        });
        cx.spawn(async move |_this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(80))
                .await;
            cx.update(|cx| {
                if OVERLAY_GENERATION.with(|g| g.get()) != gen {
                    return;
                }
                if let Some(handle) = OVERLAY_WINDOW.with(|s| *s.borrow()) {
                    let _ = handle.update(cx, |_view, window, _cx| {
                        Self::hide_window(window);
                    });
                }
            });
        })
        .detach();
        let source = self.capture_source();
        let cap = self.cap.take();
        let perf = self.perf.borrow_mut().take();
        crate::app::complete_region_shot(result, cap, perf, source, cx);
        cx.notify();
    }

    pub(super) fn active_monitor_rect(&self) -> Rect {
        // Capture-relative, so compare against the selection's center in the
        // same space (monitor rects are already shifted by origin_x/origin_y).
        let cx = self.selection.x + self.selection.width / 2.0;
        let cy = self.selection.y + self.selection.height / 2.0;
        for m in &self.monitor_rects {
            if cx >= m.x && cx < m.x + m.width && cy >= m.y && cy < m.y + m.height {
                return *m;
            }
        }
        Rect::new(
            0.0,
            0.0,
            self.freeze_size.0 as f64,
            self.freeze_size.1 as f64,
        )
    }

    pub(super) fn mark_masks(&self, marks: &[Element]) -> Vec<Option<Rc<ElementRuns>>> {
        annotate::mark_masks(&self.mask_cache, marks)
    }

    pub(super) fn spotlight_dim_runs(
        &self,
        bounds: Rect,
        marks: &[Element],
    ) -> Option<Rc<Vec<CoverageRun>>> {
        annotate::spotlight_dim_runs(&self.spotlight_cache, bounds, marks)
    }

    /// What OCR reads is the annotated crop, same as the C# `FlattenSelection`:
    /// a mosaic over a password must hide it from the recognizer too.
    /// 取出当前选区经标注合成后的像素。失败时带回可读的中文原因，供 OCR /
    /// 翻译 / 贴图按钮在面板上明确告知，而不是点了没反应。
    pub(super) fn selection_pixels(
        &self,
        cx: &mut Context<Self>,
    ) -> std::result::Result<(Vec<u8>, u32, u32, u32), String> {
        let result = self
            .result_from_current()
            .ok_or_else(|| "没有可处理的选区".to_string())?;
        let cap = self
            .cap
            .as_ref()
            .ok_or_else(|| "截图数据已释放，请重新截图".to_string())?;
        let (mut px, w, h, stride) =
            crate::app::crop_from_app(cx, cap, result.x, result.y, result.w, result.h)
                .map_err(|e| format!("裁剪选区失败：{e}"))?;
        // 源帧采样在这里取：裁出全零时，日志能区分「源帧本身全零」与「拷贝丢失」。
        let src_nonzero = crate::app::sample_source_nonzero(cx, cap);
        Self::log_raw_px_nonzero(&px, w, h, stride, src_nonzero);
        composite::apply_annotations(
            &mut px,
            w,
            h,
            stride,
            result.x as f64,
            result.y as f64,
            &result.marks,
        );
        // 诊断：截屏像素是否为空 / 全黑，用于定位「成功/失败交替」的偶发空截屏。
        let nonzero = px.iter().filter(|&&b| b != 0).count();
        crate::perf::log_diag(&format!(
            "ocr px {w}x{h} stride={stride} bytes={} nonzero={nonzero}",
            px.len()
        ));
        // 读回全零不可能是真实画面：ps_copy / ps_main 都会把 alpha 强制为 1。
        // 全零只说明截图纹理本身没画进去，不要送进 OCR 显示“未识别到文字”。
        if px.iter().all(|&b| b == 0) {
            return Err("截图读取失败：读回的画面为空，请重新截图再试一次".to_string());
        }
        Ok((px, w, h, stride))
    }

    /// 原始读回（未合成标注）像素诊断，用于区分「读回空」与「标注把画面清空」。
    /// `src_nonzero` 是源帧粗采样的非零字节数（取不到时记 na）。
    fn log_raw_px_nonzero(px: &[u8], w: u32, h: u32, stride: u32, src_nonzero: Option<usize>) {
        let nonzero = px.iter().filter(|&&b| b != 0).count();
        let src = match src_nonzero {
            Some(n) => n.to_string(),
            None => "na".to_string(),
        };
        crate::perf::log_diag(&format!(
            "ocr raw px {w}x{h} stride={stride} bytes={} nonzero={nonzero} src_nonzero={src}",
            px.len()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_defaults_to_clipboard_not_file() {
        // 标志现在来自配置；同一次读取做参照，避免本机 settings.json 的非缺省值
        // 让测试变得不确定。缺省语义由 config 的 export 单测固定。
        let export = crate::config::get().screenshot.export;
        let (write_file, copy) = complete_export_flags();
        assert_eq!(write_file, export.auto_save);
        assert_eq!(copy, export.auto_copy);

        let default = crate::config::Export::default();
        assert!(!default.auto_save);
        assert!(default.auto_copy);
    }

    #[test]
    fn copy_only_always_copies_and_never_writes_a_file() {
        // 快捷截图（Ctrl+Alt+W）的结果不能被「输出」页开关改写：关掉 auto_copy
        // 后热键必须仍然复制到剪贴板，开启 auto_save 后也不能写文件。
        assert_eq!(export_flags_for(true), (false, true));
        // 普通截图仍完全遵循配置。
        let export = crate::config::get().screenshot.export;
        assert_eq!(
            export_flags_for(false),
            (export.auto_save, export.auto_copy)
        );
    }
}
