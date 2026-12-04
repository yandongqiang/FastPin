//! 显示器同步与 GPU 恢复：sync_from_cap、显示变化重同步、attach_and_show、GPU 重置恢复。从 overlay/mod.rs 原样搬出（A3-O4）。

use super::*;

/// 监视器矩形（物理像素），只保留几何字段，便于显示器变化钳制逻辑做纯函数单测。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MonitorRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// 冻结图矩形在当前监视器并集内的可见性钳制。窗口尺寸保持不变（缩放冻结图会
/// 破坏像素对齐）：只要还有正面积交集就原样返回，避免正在框选时画面跳位；
/// 完全离屏则把左上角搬到并集左上角，保证至少一部分可见可点击。纯函数，
/// 便于单测显示器移除 / 部分相交 / 完全不相交三种场景。
fn clamp_desired_to_workarea(desired: RECT, monitors: &[MonitorRect]) -> RECT {
    if desired.right <= desired.left || desired.bottom <= desired.top {
        return desired;
    }
    let Some(first) = monitors.first() else {
        return desired;
    };
    let mut min_x = first.x;
    let mut min_y = first.y;
    let mut max_x = first.x.saturating_add(first.w);
    let mut max_y = first.y.saturating_add(first.h);
    for m in &monitors[1..] {
        min_x = min_x.min(m.x);
        min_y = min_y.min(m.y);
        max_x = max_x.max(m.x.saturating_add(m.w));
        max_y = max_y.max(m.y.saturating_add(m.h));
    }
    if max_x <= min_x || max_y <= min_y {
        return desired;
    }
    // 半开区间求交；有正面积交集就不动窗口。
    if desired.left < max_x
        && desired.right > min_x
        && desired.top < max_y
        && desired.bottom > min_y
    {
        return desired;
    }
    RECT {
        left: min_x,
        top: min_y,
        right: min_x.saturating_add(desired.right - desired.left),
        bottom: min_y.saturating_add(desired.bottom - desired.top),
    }
}

/// 按冻结图左上角把物理像素监视器矩形换算到截图局部坐标。开场截图与热插拔
/// 重同步都走这里，保证冻结图 / 监视器 / 长截图 abs 坐标永远同一坐标系。
fn monitor_rects_for_origin(monitors: &[MonitorRect], ox: i32, oy: i32) -> Vec<Rect> {
    monitors
        .iter()
        .map(|m| Rect::new((m.x - ox) as f64, (m.y - oy) as f64, m.w as f64, m.h as f64))
        .collect()
}

/// 虚拟桌面原点变化后冻结图左上角的新屏幕坐标。冻结图像素没动，变的是
/// Windows 给同一块物理屏幕分配的坐标，所以整体平移原点差值即可。
fn shift_origin_for_desktop(origin: i32, vd_at_capture: i32, vd_now: i32) -> i32 {
    origin + (vd_now - vd_at_capture)
}

/// 是否可以排一轮几何重同步：已有任务在飞、或当前正在 SetWindowPos 的自触发
/// 窗口里，都直接合并掉。纯函数，便于单测防止 50ms 定时器自我续期回归。
fn resync_should_schedule(pending: bool, self_change: bool) -> bool {
    !pending && !self_change
}

/// 当前窗口矩形与目标矩形是否不同。钳制后的 desired 与窗口现状一致时跳过
/// SetWindowPos，从源头消除 WM_MOVE / WM_SIZE 自触发。纯函数。
fn resync_geometry_changed(current: RECT, target: RECT) -> bool {
    current.left != target.left
        || current.top != target.top
        || current.right != target.right
        || current.bottom != target.bottom
}

/// 仅在一次 SetWindowPos 调用期间屏蔽自触发消息；Drop 负责复位，即使同步
/// 回调 panic 也不会把屏蔽标志永久留在 true。
struct ResyncSelfChangeGuard<'a> {
    flag: &'a mut bool,
}

impl ResyncSelfChangeGuard<'_> {
    fn new(flag: &mut bool) -> ResyncSelfChangeGuard<'_> {
        *flag = true;
        ResyncSelfChangeGuard { flag }
    }
}

impl Drop for ResyncSelfChangeGuard<'_> {
    fn drop(&mut self) {
        *self.flag = false;
    }
}

/// Display-side state: the freeze swap chain and its device generation,
/// GPU-reset recovery, per-capture monitor rects and the display resync bookkeeping.
pub(super) struct DisplayState {
    pub(super) freeze_swap: Option<IDXGISwapChain1>,
    /// Device generation the attached freeze visual belongs to. `None` while
    /// there is no published visual (or after a reset dropped it).
    pub(super) freeze_generation: Option<u64>,
    /// A post-reset rebuild task is already scheduled.
    pub(super) recovering_gpu: bool,
    /// Monitor bounds in capture-relative coordinates, captured once per
    /// capture instead of enumerated every frame -- the overlay repaints at
    /// 60fps for the marching ants, and `active_monitor_rect` is called
    /// several times per frame.
    pub(super) monitor_rects: Vec<Rect>,
    /// 冻结图左上角当前所在的虚拟桌面原点（物理像素）。热插拔改变并集原点时
    /// 用它把 origin_x/origin_y 平移到新坐标系，冻结图 / 监视器 / 长截图 abs
    /// 坐标才不会各用一套坐标。
    display_vd_origin: Option<(i32, i32)>,
    /// DPI / 显示器变化后的几何重同步任务是否已排队（避免观察点重复触发）。
    resync_pending: bool,
    /// SetWindowPos 正在同步派发窗口消息：此时收到的 WM_MOVE / WM_SIZE 都是
    /// 重同步自己造成的，必须直接丢弃，否则会再排一个定时器形成自我触发循环。
    resync_self_change: bool,
    /// 显示器观察点：随 view 一起释放时退订，避免 app 级观察点无人回收。
    display_subscription: Option<Subscription>,
}

impl DisplayState {
    pub(super) fn new(
        freeze_swap: Option<IDXGISwapChain1>,
        freeze_generation: Option<u64>,
    ) -> Self {
        Self {
            freeze_swap,
            freeze_generation,
            recovering_gpu: false,
            monitor_rects: Vec::new(),
            display_vd_origin: None,
            resync_pending: false,
            resync_self_change: false,
            display_subscription: None,
        }
    }
}

impl OverlayView {
    pub(super) fn sync_from_cap(&mut self, window: &Window) {
        let (ox, oy, w, h) = match &self.cap {
            Some(c) => (c.origin_x, c.origin_y, c.width, c.height),
            None => return,
        };
        self.origin_x = ox;
        self.origin_y = oy;
        self.freeze_size = (w, h);
        let mons = crate::capture::enumerate_monitors().unwrap_or_default();
        let vd = crate::capture::virtual_desktop(&mons);
        let monitors: Vec<MonitorRect> = mons
            .iter()
            .map(|m| MonitorRect {
                x: m.x,
                y: m.y,
                w: m.w,
                h: m.h,
            })
            .collect();
        self.display.display_vd_origin = Some((vd.x, vd.y));
        self.display.monitor_rects = monitor_rects_for_origin(&monitors, ox, oy);
        let hwnd = crate::platform::hwnd_of(window);
        self.picker.windows = detect_windows(hwnd, ox, oy);
        // Read the cursor before probing candidates: the first frame used to
        // snap to the previous mouse position because the probe ran before
        // `GetCursorPos`.
        let mut mouse = Point { x: 0.0, y: 0.0 };
        let mut pt = POINT::default();
        // SAFETY: FFI only; `pt` is a valid &mut POINT local.
        let got_cursor = unsafe { GetCursorPos(&mut pt).is_ok() };
        if got_cursor {
            mouse.x = (pt.x - ox) as f64;
            mouse.y = (pt.y - oy) as f64;
        } else {
            pt = POINT {
                x: (self.mouse.x + ox as f64) as i32,
                y: (self.mouse.y + oy as f64) as i32,
            };
            mouse = Point {
                x: self.mouse.x,
                y: self.mouse.y,
            };
        }
        self.mouse = mouse;
        self.press.down_pt = mouse;
        self.picker.candidates = detect_candidates(
            self.picker.smart_selection,
            hwnd,
            pt,
            ox,
            oy,
            self.freeze_size.0,
            self.freeze_size.1,
            &[],
        );
        // UIA 在后台线程查询；结果由 render 里的 poll_uia_result 应用。
        self.request_uia(hwnd, pt);
        self.hover = hit_window(&self.picker.windows, mouse);
    }

    /// DPI 变化 / 显示器热插拔时 GPUI 只按逻辑像素重排窗口，而冻结图与
    /// `monitor_rects` 都是物理像素。挂两个观察点：窗口 bounds 变化（含
    /// WM_DPICHANGED 触发的 WM_SIZE/WM_MOVE）和显示器配置变化，统一走延迟
    /// 重同步，避免在处理 WM_SIZE 期间再次 SetWindowPos 造成重入。
    pub(super) fn register_display_resync(&mut self, cx: &mut Context<Self>, window: &mut Window) {
        cx.observe_window_bounds(window, |view, _window, cx| {
            view.schedule_display_resync(cx);
        })
        .detach();
        // 显示器观察点注册在 app 级，必须持有 Subscription 随 view 一起退订；
        // 窗口 bounds 观察点则随窗口销毁自动失效，仍可 detach。
        self.display.display_subscription = Some(cx.observe_displays(|_, cx| {
            // 全局句柄可能已指向新一轮截图；update 时自然拿到当前 view。
            if let Some(handle) = OVERLAY_WINDOW.with(|s| *s.borrow()) {
                let _ = handle.update(cx, |view, _window, cx| {
                    view.schedule_display_resync(cx);
                });
            }
        }));
    }

    fn schedule_display_resync(&mut self, cx: &mut Context<Self>) {
        // 自触发屏蔽优先于 pending：SetWindowPos 同步派发的窗口事件到达时，
        // 既不排队也不碰 pending，避免 50ms 定时器无限自我续期。
        if !resync_should_schedule(self.display.resync_pending, self.display.resync_self_change)
            || !self.visible
        {
            return;
        }
        self.display.resync_pending = true;
        cx.spawn(async move |_this, cx| {
            // 先让 GPUI 处理完本次 resize/move，再按物理坐标写回窗口位置。
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
            cx.update(|cx| {
                if let Some(handle) = OVERLAY_WINDOW.with(|s| *s.borrow()) {
                    let _ = handle.update(cx, |view, window, cx| {
                        view.apply_display_resync(window, cx);
                    });
                }
            });
        })
        .detach();
    }

    fn apply_display_resync(&mut self, window: &Window, cx: &mut Context<Self>) {
        // try/finally 语义：不论内层是否提前 return，pending 都只在几何真正
        // 写回之后才清。SetWindowPos 会同步派发 WM_MOVE / WM_SIZE，若在入口
        // 就清掉标志，这些自触发事件会立刻排下一轮 50ms 定时器。
        self.apply_display_resync_inner(window, cx);
        self.display.resync_pending = false;
    }

    fn apply_display_resync_inner(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some((w, h)) = self.cap.as_ref().map(|c| (c.width, c.height)) else {
            return;
        };
        let hwnd = crate::platform::hwnd_of(window);
        let mons = crate::capture::enumerate_monitors().unwrap_or_default();
        let vd = crate::capture::virtual_desktop(&mons);
        let monitors: Vec<MonitorRect> = mons
            .iter()
            .map(|m| MonitorRect {
                x: m.x,
                y: m.y,
                w: m.w,
                h: m.h,
            })
            .collect();
        // 热插拔会整体平移 Windows 的虚拟桌面坐标：冻结图像素没变，但它所在的
        // 屏幕已经换了一套坐标。同步平移 origin，冻结图 / 监视器 / 长截图 abs
        // 才会在同一个坐标系里，绝不把旧 cap 原点与新监视器坐标混用。
        let mut placement_changed = false;
        match self.display.display_vd_origin {
            Some((prev_x, prev_y)) if prev_x != vd.x || prev_y != vd.y => {
                self.origin_x = shift_origin_for_desktop(self.origin_x, prev_x, vd.x);
                self.origin_y = shift_origin_for_desktop(self.origin_y, prev_y, vd.y);
                self.display.display_vd_origin = Some((vd.x, vd.y));
                placement_changed = true;
            }
            None => self.display.display_vd_origin = Some((vd.x, vd.y)),
            _ => {}
        }
        let desired = RECT {
            left: self.origin_x,
            top: self.origin_y,
            right: self.origin_x.saturating_add(w as i32),
            bottom: self.origin_y.saturating_add(h as i32),
        };
        // 只刷新与物理像素绑定的几何缓存；选区 / 拖动 / UIA 状态不动，避免
        // 用户正在框选时被重置。
        let clamped = clamp_desired_to_workarea(desired, &monitors);
        if clamped.left != desired.left || clamped.top != desired.top {
            // 冻结屏已不在当前并集内：整窗搬到可见处，同时把局部→屏幕的原点
            // 跟着改，框选和工具条才会指向屏幕上真正显示的位置。
            self.origin_x = clamped.left;
            self.origin_y = clamped.top;
            placement_changed = true;
        }
        // 重同步改写过 origin 后必须同步写回 cap：GPU 重置恢复路径会再走
        // sync_from_cap，若不写回就会把原点还原到旧坐标系 / 已拔掉的屏幕。
        let (ox, oy) = (self.origin_x, self.origin_y);
        if let Some(cap) = self.cap.as_mut() {
            cap.origin_x = ox;
            cap.origin_y = oy;
        }
        self.display.monitor_rects =
            monitor_rects_for_origin(&monitors, self.origin_x, self.origin_y);
        if placement_changed && self.long.take().is_some() {
            // 坐标已平移 / 冻结屏已拔掉：继续滚动会把滚轮投到错误的窗口。
            set_long_passthrough(hwnd, None);
            self.phase = Phase::Active;
            self.invalidate_pending_result();
            self.show_panel(
                "显示器已变化",
                "长截图已停止，请重新开始".to_string(),
                false,
                cx,
            );
        }
        let outer = window_rect_for_client_area(hwnd, clamped);
        let mut current = RECT::default();
        // SAFETY: FFI only; `hwnd` is this overlay's own live window (from `hwnd_of(window)`) and
        // `current` is a valid &mut RECT local; failure is handled by the else branch.
        let geometry_changed = if unsafe { GetWindowRect(hwnd, &mut current) }.is_ok() {
            resync_geometry_changed(current, outer)
        } else {
            // 读不到当前几何时保守写回，避免漏掉真正的位置 / 尺寸变化。
            true
        };
        if geometry_changed {
            // guard 只在 SetWindowPos 调用期间生效：它同步派发窗口消息，
            // 屏蔽标志必须可靠翻转，即使回调 panic 也不能留在 true。
            let _guard = ResyncSelfChangeGuard::new(&mut self.display.resync_self_change);
            // SAFETY: FFI only on the overlay's own window from its UI thread; no pointers are
            // passed. SetWindowPos dispatches messages synchronously, which the guard covers.
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    outer.left,
                    outer.top,
                    outer.right - outer.left,
                    outer.bottom - outer.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        cx.notify();
    }

    pub(super) fn attach_and_show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(swap) = &self.display.freeze_swap {
            if let Err(e) = window.set_background_swap_chain(Some(swap)) {
                eprintln!("set_background_swap_chain: {e}");
            }
        }
        let hwnd = crate::platform::hwnd_of(window);
        let desired = RECT {
            left: self.origin_x,
            top: self.origin_y,
            right: self.origin_x + self.freeze_size.0 as i32,
            bottom: self.origin_y + self.freeze_size.1 as i32,
        };
        let outer = window_rect_for_client_area(hwnd, desired);
        // SAFETY: FFI only on the overlay's own live window (`hwnd_of(window)`), called from
        // its UI thread; all arguments are plain values.
        unsafe {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                outer.left,
                outer.top,
                outer.right - outer.left,
                outer.bottom - outer.top,
                SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        window.focus(&self.focus_handle, cx);
        window.on_window_should_close(cx, |_window, cx| {
            if let Some(handle) = OVERLAY_WINDOW.with(|s| *s.borrow()) {
                let _ = handle.update(cx, |view, window, cx| {
                    view.cancel(window, cx);
                });
            }
            false
        });
        let perf = self.perf.clone();
        window.on_app_ready_sentinel({
            let perf = self.perf.clone();
            move || {
                if let Some(p) = perf.borrow_mut().as_mut() {
                    p.mark("T7");
                }
            }
        });
        window.on_next_frame(move |window, _cx| {
            let _ = window.wait_for_commit_completion();
            if let Some(p) = perf.borrow_mut().as_mut() {
                p.mark("T6");
            }
            let hwnd = crate::platform::hwnd_of(window);
            // SAFETY: FFI only; `hwnd` is re-read from the live `window` inside the frame callback,
            // and PostMessageW carries no pointers (WPARAM/LPARAM are 0).
            unsafe {
                let _ = SetForegroundWindow(hwnd);
                let _ = PostMessageW(Some(hwnd), WM_APP_READY_SENTINEL, WPARAM(0), LPARAM(0));
            }
        });
        // Do not call request_animation_frame here — it requires a paint-time
        // current_view. focus() already refresh()ed; notify + vsync will draw.
        if bench_auto_hide_enabled() {
            self.schedule_bench_auto_hide(cx);
        }
        self.refresh_magnifier_gpu(cx);
        cx.notify();
    }

    /// Painted-frame hook: after a device reset the DirectComposition tree is
    /// recreated and the freeze visual is empty. Schedule exactly one rebuild
    /// per generation (the state machine also refuses while resetting).
    pub(super) fn maybe_recover_gpu(&mut self, cx: &mut Context<Self>) {
        if !self.visible || self.display.recovering_gpu {
            return;
        }
        let state = crate::gpu_lifecycle::snapshot();
        if !crate::gpu_lifecycle::should_rebuild_freeze(state, self.display.freeze_generation) {
            return;
        }
        self.display.recovering_gpu = true;
        cx.spawn(async move |_this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1))
                .await;
            cx.update(|cx| {
                if let Some(handle) = OVERLAY_WINDOW.with(|s| *s.borrow()) {
                    let _ = handle.update(cx, |view, window, cx| {
                        view.recover_gpu_after_reset(window, cx);
                    });
                }
            });
        })
        .detach();
    }

    /// Rebuild the freeze frame on the new device and re-attach it to the
    /// recreated DirectComposition tree. A failed capture/present closes the
    /// overlay cleanly instead of leaving it on an empty visual.
    fn recover_gpu_after_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.display.recovering_gpu = false;
        if !self.visible {
            return;
        }
        let generation = crate::gpu_lifecycle::current_generation();
        if !crate::gpu_lifecycle::is_usable(generation) {
            // Still resetting: the next painted frame retries.
            return;
        }
        // Every live WGC session belongs to the old device generation.
        if self.long.take().is_some() {
            set_long_passthrough(crate::platform::hwnd_of(window), None);
            self.phase = Phase::Active;
            // 在途 OCR / 翻译回执不能覆盖恢复提示，也不能被用户复制走旧文字。
            self.invalidate_pending_result();
            self.show_panel(
                "显示设备已重置",
                "长截图已停止，请重新开始".to_string(),
                false,
                cx,
            );
        }
        self.cap = None;
        self.display.freeze_swap = None;
        self.display.freeze_generation = None;

        let rebuilt = (|| -> crate::error::Result<(CapturedDesktop, IDXGISwapChain1)> {
            let mut perf = PerfSession::start();
            let cap = crate::app::capture_from_app(cx, true, None, &mut perf)?;
            if cap.generation != generation {
                return Err(crate::error::Error::new(
                    "GPU reset recovery captured a stale generation",
                ));
            }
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
                Some(Ok(swap)) => swap,
                Some(Err(e)) => return Err(e),
                None => return Err(crate::error::Error::new("GPU context unavailable")),
            };
            Ok((cap, swap))
        })();

        match rebuilt {
            Ok((cap, swap)) => {
                let missing_regions = cap.missing_regions.clone();
                let missing_count = missing_regions.len();
                self.recog.capture_warning = missing_regions_warning(&missing_regions);
                self.freeze_size = (cap.width, cap.height);
                self.cap = Some(cap);
                self.display.freeze_swap = Some(swap);
                self.display.freeze_generation = Some(generation);
                self.phase = Phase::Active;
                self.magnifier.mag = None;
                self.magnifier.mag_origin = None;
                self.sync_from_cap(window);
                // Re-publish into the tree gpui just recreated; gpui keeps the
                // freeze visual below the UI visual.
                self.attach_and_show(window, cx);
                // 重建期间到达的旧截图识别结果一律过期，恢复面板才能留在屏幕上。
                self.invalidate_pending_result();
                let recovery_text = if missing_count == 0 {
                    "截图窗口已恢复".to_string()
                } else {
                    format!("截图窗口已恢复，但 {missing_count} 块显示器未能采集，对应区域为空白")
                };
                self.show_panel("显示设备已重置", recovery_text, false, cx);
                if crate::gpu_lifecycle::acknowledge_recovery().is_ok() {
                    crate::perf::log_app("gpu reset: overlay freeze visual rebuilt");
                }
            }
            Err(e) => {
                crate::perf::log_app(&format!("gpu reset: overlay recovery failed: {e}"));
                // 冻结视觉没有重建成功，不能确认恢复：保持在 Recreated，
                // 让下一次捕获继续按新 generation 重建，绝不谎报 Ready。
                let _ = crate::gpu_lifecycle::mark_recovery_failed();
                self.finish(empty_result(), window, cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 已有 pending 或 SetWindowPos 自触发期间都不能再排定时器：否则
    /// SetWindowPos → WM_MOVE/WM_SIZE → 新 50ms 任务 → SetWindowPos 无限循环。
    #[test]
    fn resync_should_schedule_only_when_idle_and_not_self_change() {
        assert!(
            resync_should_schedule(false, false),
            "空闲且非自触发时才排一轮重同步"
        );
        assert!(
            !resync_should_schedule(true, false),
            "已有 pending 时合并，避免重复排队"
        );
        assert!(
            !resync_should_schedule(false, true),
            "SetWindowPos 自触发消息直接丢弃"
        );
    }

    /// 钳制后 desired 与当前窗口矩形一致时跳过 SetWindowPos，从源头消除自触发。
    #[test]
    fn resync_skips_set_window_pos_when_geometry_is_unchanged() {
        let current = RECT {
            left: 100,
            top: 200,
            right: 1100,
            bottom: 920,
        };
        let moved = RECT {
            left: current.left + 1,
            ..current
        };
        let resized = RECT {
            right: current.right + 1,
            ..current
        };
        assert!(
            !resync_geometry_changed(current, current),
            "几何一致时跳过 SetWindowPos"
        );
        assert!(
            resync_geometry_changed(current, moved),
            "位置变化时必须写回几何"
        );
        assert!(
            resync_geometry_changed(current, resized),
            "尺寸变化时必须写回几何"
        );
    }

    /// 显示器移除后冻结图矩形不能留在已不存在的屏幕上：整窗搬到并集左上角，
    /// 且尺寸不变（缩放冻结图会破坏像素对齐）。
    #[test]
    fn clamp_desired_to_workarea_moves_a_removed_monitor_into_the_union() {
        let desired = RECT {
            left: 1920,
            top: 0,
            right: 3840,
            bottom: 1080,
        };
        let monitors = [MonitorRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        }];
        let out = clamp_desired_to_workarea(desired, &monitors);
        assert_eq!(
            (out.left, out.top),
            (0, 0),
            "拔掉的副屏矩形要回到主屏左上角"
        );
        assert_eq!(
            (out.right - out.left, out.bottom - out.top),
            (1920, 1080),
            "不能缩放冻结图"
        );
    }

    /// 部分相交时保持原位：交集已保证窗口可见可点击，框选途中不能让画面跳位。
    #[test]
    fn clamp_desired_to_workarea_keeps_a_partially_visible_window() {
        let desired = RECT {
            left: 1000,
            top: 0,
            right: 2920,
            bottom: 1080,
        };
        let monitors = [MonitorRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        }];
        let out = clamp_desired_to_workarea(desired, &monitors);
        assert_eq!(out.left, 1000, "部分相交时保留原位置");
        assert_eq!(out.top, 0, "部分相交时保留原位置");
    }

    /// 完全不相交（多屏并集）时也要搬进并集，绝不让 overlay 离屏不可点击。
    #[test]
    fn clamp_desired_to_workarea_disjoint_from_multi_monitor_union() {
        let desired = RECT {
            left: 5000,
            top: 5000,
            right: 6920,
            bottom: 6080,
        };
        let monitors = [
            MonitorRect {
                x: 0,
                y: 200,
                w: 1920,
                h: 1080,
            },
            MonitorRect {
                x: 1920,
                y: 0,
                w: 1080,
                h: 1920,
            },
        ];
        let out = clamp_desired_to_workarea(desired, &monitors);
        assert_eq!((out.left, out.top), (0, 0), "整窗搬到并集左上角");
        assert_eq!(
            (out.right - out.left, out.bottom - out.top),
            (1920, 1080),
            "尺寸保持不变"
        );
    }

    /// 空监视器列表（枚举失败）不改变窗口，沿用原来的坐标而不是凭空造位置。
    #[test]
    fn clamp_desired_to_workarea_without_monitors_is_a_no_op() {
        let desired = RECT {
            left: 10,
            top: 20,
            right: 30,
            bottom: 40,
        };
        let out = clamp_desired_to_workarea(desired, &[]);
        assert_eq!(
            (out.left, out.top, out.right, out.bottom),
            (10, 20, 30, 40),
            "枚举失败时保持原矩形"
        );
    }

    /// 虚拟桌面原点变化后，冻结图局部坐标与监视器矩形必须整体平移到新坐标系；
    /// 否则长截图的 abs_x/abs_y 会投到错误屏幕点。
    #[test]
    fn display_origin_shift_keeps_monitor_rects_in_freeze_space() {
        let monitors = [
            MonitorRect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
            },
            MonitorRect {
                x: 1920,
                y: 0,
                w: 1920,
                h: 1080,
            },
        ];
        let before = monitor_rects_for_origin(&monitors, 0, 0);
        assert_eq!(
            (before[0].x, before[1].x),
            (0.0, 1920.0),
            "截屏时并集原点为 (0,0)，监视器矩形直接相对冻结图"
        );
        // 左侧新增一块屏：并集原点变成 (-1920,0)，同一物理内容的新屏幕坐标左移。
        let ox = shift_origin_for_desktop(0, 0, -1920);
        assert_eq!(ox, -1920, "冻结图左上角随虚拟桌面原点平移");
        let after = monitor_rects_for_origin(&monitors, ox, 0);
        assert_eq!(
            (after[0].x, after[1].x),
            (1920.0, 3840.0),
            "监视器矩形必须用平移后的原点，仍相对冻结图"
        );
    }
}
