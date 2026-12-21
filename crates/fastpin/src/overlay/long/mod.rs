//! Scrolling (long) capture on the overlay: session state, the poll loop,
//! click-through passthrough and the long-capture bar.

mod autoscroll;
mod bar;

use super::*;
use autoscroll::*;

/// One scrolling-capture session, ported from the C# LongCaptureRunner: poll
/// the region every `LONG_POLL`, SAD-align each frame against the previous
/// one, and append the rows that scrolled into view. The user scrolls by
/// hand; 完成 stitches and exports, 取消 restores the editor.
pub(super) struct LongCaptureState {
    /// Absolute screen coordinates of the polled region.
    abs_x: i32,
    abs_y: i32,
    w: u32,
    h: u32,
    /// Screen-space scroll axis. Horizontal sessions rotate every frame so the
    /// SAD matcher and stitcher keep working on a vertical axis.
    axis: Axis,
    status: String,
    /// Bumped per session so a stale poll task from a cancelled session
    /// cannot append into a new one.
    session_gen: u64,
    /// Device generation the session's GPU resources belong to. A reset makes
    /// every one of them stale, so the poll loop stops instead of spinning on
    /// failed WGC crops.
    gpu_generation: u64,
    /// Height cap hit: polling stops, the bar stays up for 完成/取消.
    maxed: bool,
    /// Persistent WGC session for this capture's monitor, if one could be
    /// started. `None` falls back to `capture_region_bgra` per tick (a fresh
    /// WGC start every poll), same as before this session existed.
    live: Option<LongLive>,
    /// Polls served, used by the paused-page decimation.
    poll_ticks: u64,
    /// Polls that found the previous frame still in the worker: the tick that
    /// would have exceeded `LONG_POLL`, reported in the next diag line.
    late_ticks: u64,
    /// Consecutive capture failures (device reset, size change, protected
    /// content). After a few, the session reports a real error instead of
    /// polling forever with a "scroll the page" hint that can never progress.
    capture_failures: u32,
    /// Latest `StallTracker::paused` from the worker (P1-05 decimation).
    stall_paused: bool,
    /// Latest stitched counters, mirrored from the last applied result so the
    /// bar can draw without touching the worker's buffer.
    segments: usize,
    /// 沿 stitch 轴的已拼接长度（worker 从 `canvas_height()` 取得）：纵向为画布
    /// 高，横向为旋转后的画布长边 L。横向屏幕高是常量，绝不能拿它当增长值，
    /// 否则 trim / 状态栏 / 自动滚动都会停在首屏。
    total_height: usize,
    /// Latest live-preview thumbnail, rendered once when a progress frame
    /// arrives and cached here so the bar draws without touching the worker.
    /// `None` until the first frame established a canvas.
    preview: Option<(Arc<RenderImage>, u32, u32)>,
    /// Trim selection over the stitched canvas, in canvas rows: the thumbnail's
    /// two handles pick what 完成 exports. Ported from snow-shot's
    /// `ScreenshotScrollingTrimRange`; starts as the whole canvas so an
    /// untouched session exports everything.
    trim: crate::longtrim::TrimRange,
    /// Active thumbnail-handle drag, if any. Held across mouse moves so the
    /// handle keeps following the pointer even once it leaves the handle's hit
    /// radius.
    trim_drag: Option<TrimDrag>,
    /// Tight BGRA accumulator for the incremental preview bands the worker
    /// sends. Each band is blitted into this buffer (bottom for a downward
    /// scroll, top for an upward one) and `preview` is then rebuilt from it, so
    /// the UI shows the whole growing thumbnail while only the new rows ever
    /// cross the thread boundary.
    preview_buf: Vec<u8>,
    /// Width of the accumulated bands; 0 before the first band.
    preview_buf_w: u32,
    /// Height of the accumulated content; 0 before the first band.
    preview_buf_h: u32,
    /// Generation/epoch/sequence gate: the only thing that decides whether a
    /// finished job may touch this session (P1-01).
    gate: ResultGate,
    /// Owns `prev_gray` + `Stitcher`; every frame-sized pass runs there.
    worker: LongWorker,
    /// Top-level window under the selection centre: the one
    /// `focus_window_under` handed the foreground to, and the one auto-scroll
    /// posts its wheel messages to. `None` when no window could be found.
    target: Option<HWND>,
    /// Opt-in automatic scrolling (default off). Session-only: never written
    /// to `config`, so a later capture cannot start scrolling by itself.
    auto_scroll: AutoScroll,
    /// Adaptive frame-rate controller. Watches capture/stitch cost per frame
    /// and lowers the poll rate while either stage is overloaded; the poll
    /// loop asks it for the next timer interval on every tick.
    cadence: crate::capture_cadence::CaptureCadence,
    /// Hover preview over the thumbnail: while the pointer rests on it the
    /// capture pauses and that band of the canvas is rendered at full
    /// resolution, so the stitched page can be checked mid-scroll.
    hover: crate::hoverpreview::HoverPreview,
    /// The rendered hover band plus its canvas range, cached so drawing costs
    /// nothing between requests.
    hover_image: Option<(Arc<RenderImage>, u32, u32)>,
    /// Canvas rows the hover band covers, for highlighting them on the
    /// thumbnail. Kept next to the image so the two can never disagree.
    hover_rows: Option<(u32, u32)>,
}

/// The canvas rows the hover preview should render for a pointer at `y` (in
/// thumbnail logical pixels, measured from the thumbnail's top edge).
///
/// The band is one viewport tall and centred on the pointer's row, clamped to
/// the canvas -- the same shape snow-shot's thumbnail asks for, so the preview
/// shows what one more scroll step would have captured rather than a sliver.
/// `None` when the pointer is off the thumbnail or the canvas is empty.
fn hover_rows_at(y: f32, thumb_h: f32, canvas: u32, viewport_h: u32) -> Option<(u32, u32)> {
    if !(y.is_finite()) || thumb_h <= 0.0 || canvas == 0 {
        return None;
    }
    if y < 0.0 || y > thumb_h {
        return None;
    }
    let row = crate::longtrim::row_at(y, thumb_h, canvas);
    let span = viewport_h.clamp(1, canvas);
    let top = row
        .saturating_sub(span / 2)
        .min(canvas.saturating_sub(span));
    Some((top, top + span))
}

#[cfg(test)]
mod hover_rows_tests {
    use super::hover_rows_at;

    #[test]
    fn a_pointer_band_is_one_viewport_tall_and_centred() {
        // 1000 canvas rows shown in a 200 px thumbnail; a 200-row viewport.
        let (top, bottom) = hover_rows_at(100.0, 200.0, 1000, 200).unwrap();
        assert_eq!(bottom - top, 200);
        assert_eq!(top, 400, "the pointer's row (500) is the band's centre");
    }

    #[test]
    fn a_band_near_the_top_or_bottom_is_clamped_into_the_canvas() {
        let (top, _) = hover_rows_at(0.0, 200.0, 1000, 200).unwrap();
        assert_eq!(top, 0);
        let (top, bottom) = hover_rows_at(200.0, 200.0, 1000, 200).unwrap();
        assert_eq!((top, bottom), (800, 1000));
    }

    #[test]
    fn a_band_is_never_taller_than_the_canvas() {
        let (top, bottom) = hover_rows_at(10.0, 200.0, 50, 400).unwrap();
        assert_eq!((top, bottom), (0, 50));
    }

    #[test]
    fn a_pointer_outside_the_thumbnail_asks_for_nothing() {
        assert!(hover_rows_at(-1.0, 200.0, 1000, 200).is_none());
        assert!(hover_rows_at(201.0, 200.0, 1000, 200).is_none());
        assert!(hover_rows_at(f32::NAN, 200.0, 1000, 200).is_none());
        assert!(hover_rows_at(10.0, 0.0, 1000, 200).is_none());
        assert!(hover_rows_at(10.0, 200.0, 0, 200).is_none());
    }
}

fn long_status_hint(axis: Axis) -> String {
    match axis {
        Axis::Vertical => "滚动页面以继续截图".to_string(),
        Axis::Horizontal => "左右滚动页面以继续截图".to_string(),
    }
}

/// What a thumbnail drag is currently moving.
///
/// The drag is recorded when the pointer goes down on a handle or inside the
/// selected band and stays active until mouse-up, so the handle keeps following
/// the pointer after it has moved away from the handle itself.
struct TrimDrag {
    /// stitch 轴：纵向读指针的 y，横向读 x，和绘制 / 命中测试保持同一轴。
    axis: Axis,
    edge: crate::longtrim::TrimHit,
    /// Trim selection at press time. Every move recomputes from this instead of
    /// from the live range, so the pointer delta is never applied twice.
    start_range: crate::longtrim::TrimRange,
    /// Pointer position along the stitch axis in window-local logical pixels
    /// when the drag started. Moves apply `current - start_ptr`, which is all a
    /// drag needs: the handlers never learn the thumbnail's laid-out position.
    start_ptr: f32,
    /// Drawn thumbnail extent along the stitch axis in logical pixels: dh for a
    /// vertical capture, dw for a horizontal one. Captured at press time so a
    /// preview that grows mid-drag cannot rescale the pointer delta.
    thumb_extent: f32,
}

impl LongCaptureState {
    /// Clicking the dim backdrop activates the overlay and steals the wheel;
    /// hand the foreground back to the window under the selection centre.
    pub(super) fn refocus_target(&mut self, overlay: HWND) {
        let center = POINT {
            x: self.abs_x + (self.w / 2) as i32,
            y: self.abs_y + (self.h / 2) as i32,
        };
        self.target = focus_window_under(overlay, center);
    }

    /// Apply an in-progress trim drag for a pointer move. Returns `false` when
    /// no trim drag is active, so the caller falls through to the canvas tools.
    pub(super) fn drag_trim(&mut self, position: GpuiPoint<Pixels>) -> bool {
        let Some(drag) = self.trim_drag.as_ref() else {
            return false;
        };
        // start_ptr was captured from event.position in logical pixels and
        // thumb_extent is measured in logical pixels too; converting the
        // pointer again would put the drag delta in the wrong unit.
        let pointer = f32::from(if drag.axis == Axis::Horizontal {
            position.x
        } else {
            position.y
        });
        let delta = pointer - drag.start_ptr;
        let edge = drag.edge;
        let start_range = drag.start_range;
        let thumb_extent = drag.thumb_extent;
        let canvas = self.total_height.max(1) as u32;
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
            self.trim = next;
        }
        true
    }

    /// End a trim drag on left release. Returns whether one was active.
    pub(super) fn end_trim_drag(&mut self) -> bool {
        self.trim_drag.take().is_some()
    }
}

/// Wraps a tight BGRA thumbnail buffer in a GPUI `RenderImage`. The pixel
/// convention matches `pin.rs`: BGRA bytes go straight into an `RgbaImage` and
/// GPUI handles the channel order on upload. Returns `None` on a size mismatch
/// so a malformed preview can never panic the overlay.
fn render_image(pixels: &Arc<Vec<u8>>, w: u32, h: u32) -> Option<Arc<RenderImage>> {
    let rgba = image::RgbaImage::from_raw(w, h, pixels.as_ref().clone())?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

/// Blits one incremental preview band into the session's accumulated buffer and
/// rebuilds the cached `RenderImage` from it.
///
/// The worker only renders the canvas rows that a frame actually added, so this
/// is the whole accumulation contract: a `reset` band replaces the buffer, a
/// prepend inserts rows at the top (shifting the older content down), and an
/// append writes rows at `top_offset`. Row strides are `width * 4` throughout,
/// matching tight BGRA.
fn apply_preview_band(
    buf: &mut Vec<u8>,
    buf_w: &mut u32,
    buf_h: &mut u32,
    band: &crate::longworker::LivePreview,
) -> Option<(Arc<Vec<u8>>, u32, u32)> {
    let w = band.width as usize;
    let full_h = band.full_height as usize;
    let band_h = band.height as usize;
    if w == 0 || full_h == 0 || band_h == 0 {
        return None;
    }
    if band.reset || *buf_w != band.width {
        buf.clear();
        *buf_w = band.width;
        *buf_h = 0;
    }
    let row_bytes = w * 4;
    let needed = row_bytes * full_h;
    if buf.len() < needed {
        buf.resize(needed, 0);
    }
    // A prepend lands at the top and pushes the older rows down; the band then
    // covers exactly those inserted rows, so nothing stale survives at [0, band_h).
    if band.prepend_shift > 0 {
        let shift = (band.prepend_shift as usize).min(full_h);
        let old_h = (*buf_h as usize).min(full_h.saturating_sub(shift));
        if shift > 0 && old_h > 0 {
            buf.copy_within(0..old_h * row_bytes, shift * row_bytes);
        }
    }
    let y0 = (band.top_offset as usize).min(full_h.saturating_sub(band_h));
    let src_len = band.pixels.len().min(band_h * row_bytes);
    let dst_start = y0 * row_bytes;
    buf[dst_start..dst_start + src_len].copy_from_slice(&band.pixels[..src_len]);
    *buf_h = band.full_height;
    Some((Arc::new(buf.clone()), band.width, band.full_height))
}

/// Axis every long-capture session starts on. Deliberately a constant rather
/// than `infer_axis(selection)`: horizontal capture is entered only by the
/// user clicking the bar's ↕/↔ button, so no selection shape, config value or
/// previous session can start a session sideways.
const INITIAL_LONG_AXIS: Axis = Axis::Vertical;

/// The only axis transition in a session: the bar's direction button being
/// clicked. `clicked` is that button's event; there is no other caller, which
/// is what keeps `Axis::Horizontal` user-initiated.
fn axis_after_bar_click(current: Axis, clicked: bool) -> Axis {
    if clicked { current.flipped() } else { current }
}

/// Whether the long-capture poll loop must keep running.
///
/// A stall, a pause, a static edge or a fast scroll is a *state* the bar
/// reflects; none of them appears here, so no status can end the loop. Only a
/// superseded session (`generation_matches == false`), a hard stop (`maxed`:
/// height cap, image budget, GPU reset, worker gone) or leaving the capture
/// phase (完成/取消) stops it. A later stitched tick brings the session back
/// to full speed, and the decimation keeps sampling meanwhile.
fn should_keep_polling(generation_matches: bool, maxed: bool, capturing: bool) -> bool {
    generation_matches && !maxed && capturing
}

/// 长截图失败面板只呈现面向用户的中文：已知底层英文文案映射成原因 + 下一步
/// 动作；已是中文的回执原样透传；未知英文保留原文但加中文前缀，既不暴露裸
/// 英文，也不丢掉可用于反馈的诊断信息。
fn long_capture_error_text(raw: &str) -> String {
    let text = raw.trim();
    if text.contains("WGC produced no frame")
        || text.contains("no capture frames")
        || text.contains("capture unsupported: no WGC frame")
    {
        return "截图超时，未取得画面，请确认窗口未被最小化或被遮挡后重试".to_string();
    }
    if text.contains("GPU device is resetting") {
        return "显卡设备正在重置，请稍候重试".to_string();
    }
    if text.contains("GPU context unavailable") {
        return "显卡上下文不可用，请重新截图".to_string();
    }
    if text.contains("region outside the fresh capture") {
        return "选区超出当前屏幕范围，请重新框选后重试".to_string();
    }
    if text.contains("monitor that could not be captured") {
        return "选区包含未能采集的显示器，请检查显示器连接后重新截图".to_string();
    }
    if text.contains("readback region") || text.contains("outside texture") {
        return "选区超出当前画面范围，请重新截图后重试".to_string();
    }
    if text.contains("long-capture frame") || text.contains("frame buffer holds") {
        return "画面数据无效或不完整，请重新框选后重试".to_string();
    }
    if text.contains("does not match the stitcher width") {
        return "画面宽度发生变化，请重新截图后重试".to_string();
    }
    if text.contains("long-capture limit") || text.contains("exceeds the") {
        return "画面超出尺寸或长度限制，请缩小选区后重试".to_string();
    }
    if text.contains("failed to spawn thread") {
        return "无法启动后台处理线程，请稍候重试".to_string();
    }
    // 已是中文（例如长截图后台任务已停止）的回执不需要再套一层前缀。
    if text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
        return text.to_string();
    }
    format!("未知错误：{text}")
}

/// A running WGC session plus what `capture_region_live` needs to crop it:
/// the GPU handle it was started on and the monitor's origin, so an absolute
/// screen rect can be converted to monitor-local coordinates.
struct LongLive {
    session: WgcLive,
    gpu: Gpu,
    /// Device generation the WGC session and `gpu` handle were created on.
    generation: u64,
    sdr_white: f32,
    mon_x: i32,
    mon_y: i32,
}

/// How often a frame is sampled. Was 450 ms (the C# cadence) with a full SAD
/// sweep per direction on the UI thread; ORB feature matching now runs on the
/// worker and recovers offsets up to 0.6 x the viewport between samples, so a
/// 150 ms cadence keeps plenty of overlap per small-step scroll without
/// queueing frames the worker cannot align.
const LONG_POLL: Duration = Duration::from_millis(150);
/// D3D texture height limit, same cap as the C# LongImageBuffer. Derived from
/// the shared image budget so the stitcher and the export path cannot drift.
const LONG_MAX_H: usize = crate::image_budget::MAX_SIDE as usize;
/// While the page has been still for `STALL_TICKS`, only every Nth poll
/// captures a frame (P1-05). A reader who paused should not cost a WGC crop,
/// a rotation and a full-frame grayscale pass every 150 ms; a 4x slower poll
/// notices the resumed scroll within 600 ms.
const SLOW_POLL_EVERY: u64 = 4;
/// Cross-axis cap for the hover preview raster. The band is shown at up to
/// 240 px wide on the bar, so rendering wider than this only costs memory; a
/// region read at this width still has 4x the detail of the thumbnail.
const HOVER_PREVIEW_WIDTH: u32 = 640;
/// How long the tick waits on a hover render. It runs on the worker thread, so
/// this is a stall bound rather than an expected duration; a timeout simply
/// drops the preview and the capture resumes.
const HOVER_PREVIEW_WAIT: Duration = Duration::from_millis(400);

/// 延迟清 passthrough 洞的守卫。设备复位后清洞被推迟到下一个任务，期间用户
/// 可能已经开启新的长截图会话并设置了新的洞；只有会话序号没前进、且当前没有
/// 新会话占用洞时才允许清，否则会把新会话刚挖的洞一起抹掉。
fn should_clear_long_passthrough(captured_seq: u64, current_seq: u64, new_session: bool) -> bool {
    captured_seq == current_seq && !new_session
}

/// Click-through for the selection while a long capture runs: the wheel must
/// reach the app underneath, not the overlay. HTTRANSPARENT from a WM_NCHITTEST
/// subclass does not do this -- it only walks windows of the same thread -- and
/// WS_EX_TRANSPARENT needs WS_EX_LAYERED, which gpui's DirectComposition window
/// (WS_EX_NOREDIRECTIONBITMAP) cannot take. Cutting the selection out of the
/// window region does work across processes, keeps the backdrop and the
/// long-capture bar clickable, and stops painting the stale freeze over the
/// page the user is scrolling.
pub(super) fn set_long_passthrough(hwnd: HWND, rect: Option<RECT>) {
    // The selection is click-through, so the overlay itself never sees a
    // double-click inside it. Keep the low-level mouse hook armed with exactly
    // the click-through hole: any clear/disarm path turns it off, and moving
    // the hole (preview/hover growth, bar relocation) updates its rect.
    match rect {
        Some(r) => crate::platform::arm_long_double_click((r.left, r.top, r.right, r.bottom)),
        None => crate::platform::disarm_long_double_click(),
    }
    // SAFETY: `hwnd` is the overlay window (a stale handle just makes the calls fail).
    // `full` is handed to SetWindowRgn, which owns it on success; `hole` and a rejected
    // `full` are deleted here, so no region leaks or is freed twice.
    unsafe {
        let Some(r) = rect else {
            let _ = SetWindowRgn(hwnd, None, true);
            return;
        };
        // SetWindowRgn takes window coordinates, and gpui's popup insets the
        // client area, so the screen rect is offset by the window origin.
        let mut wr = RECT::default();
        if GetWindowRect(hwnd, &mut wr).is_err() {
            return;
        }
        let full = CreateRectRgn(0, 0, wr.right - wr.left, wr.bottom - wr.top);
        let hole = CreateRectRgn(
            r.left - wr.left,
            r.top - wr.top,
            r.right - wr.left,
            r.bottom - wr.top,
        );
        CombineRgn(Some(full), Some(full), Some(hole), RGN_DIFF);
        let _ = DeleteObject(hole.into());
        // On success the region belongs to the system; only a failed call
        // leaves it ours to free.
        if SetWindowRgn(hwnd, Some(full), true) == 0 {
            let _ = DeleteObject(full.into());
        }
    }
}

/// Pulls the hole back so the long-capture bar is not inside it. `place_toolbar`
/// clamps the bar into the monitor, so a selection that fills the screen leaves
/// it sitting over the selection -- and nothing inside the hole is drawn or
/// clickable, which would strip the 完成 button. The band it gives up only
/// stops being click-through; the capture reads the screen, not the overlay.
fn hole_clear_of_bar(mut hole: RECT, bar_top: i32, bar_bottom: i32) -> RECT {
    if bar_bottom <= hole.top || bar_top >= hole.bottom {
        return hole;
    }
    if bar_top < (hole.top + hole.bottom) / 2 {
        hole.top = bar_bottom.min(hole.bottom);
    } else {
        hole.bottom = bar_top.max(hole.top);
    }
    hole
}

/// WM_MOUSEWHEEL goes to the window with keyboard focus, not the one under
/// the cursor, so the region hole alone cannot make the page scroll: the
/// focused overlay would swallow every wheel tick the capture is waiting for. Handing the foreground to the topmost window under the
/// selection center is what actually lets the user scroll. Returns that window
/// so auto-scroll can post to the same target.
fn focus_window_under(overlay: HWND, pt: POINT) -> Option<HWND> {
    struct Ctx {
        exclude: HWND,
        pt: POINT,
        found: HWND,
    }
    /// EnumWindows callback for `focus_window_under`.
    ///
    /// # Safety
    ///
    /// Only called by the OS during the synchronous EnumWindows call below: `lparam`
    /// must point to the live, exclusively borrowed `Ctx` passed there.
    unsafe extern "system" fn walk(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        // SAFETY: per the contract above, lparam is the caller's `Ctx`, alive and not
        // otherwise borrowed for the duration of EnumWindows.
        unsafe {
            let ctx = &mut *(lparam.0 as *mut Ctx);
            if hwnd == ctx.exclude {
                return windows::core::BOOL(1);
            }
            // Without the cloak filter the foreground goes to a suspended UWP
            // frame that still reports a full-screen rect, and the wheel then
            // reaches nobody.
            let Some(wr) = real_window_rect(hwnd) else {
                return windows::core::BOOL(1);
            };
            if ctx.pt.x >= wr.left
                && ctx.pt.x < wr.right
                && ctx.pt.y >= wr.top
                && ctx.pt.y < wr.bottom
            {
                ctx.found = hwnd;
                return windows::core::BOOL(0);
            }
            windows::core::BOOL(1)
        }
    }
    let mut ctx = Ctx {
        exclude: overlay,
        pt,
        found: HWND::default(),
    };
    // SAFETY: `walk` casts lparam back to `Ctx`, which is what we pass, and `ctx`
    // outlives the synchronous EnumWindows call. `found` is null-checked before use.
    unsafe {
        // EnumWindows walks top-level windows in z-order: the overlay is
        // topmost and skipped, so the first hit is the scrolled app.
        let _ = EnumWindows(Some(walk), LPARAM(&mut ctx as *mut _ as isize));
        if ctx.found.0.is_null() {
            None
        } else {
            let _ = SetForegroundWindow(ctx.found);
            Some(ctx.found)
        }
    }
}

impl OverlayView {
    /// Recomputes the click-through hole from the bar's current *real* height
    /// (preview and hover preview can make it hundreds of logical pixels tall)
    /// and applies it, together with the double-click detector's rect. Every
    /// place that changes the bar's layout calls this so the button row can
    /// never end up inside the click-through region.
    pub(super) fn refresh_long_passthrough(&self, window: &Window) -> Option<RECT> {
        let state = self.long.as_ref()?;
        let scale = window.scale_factor().max(0.01);
        let est_w = bar::long_bar_est_width(&state.status, scale);
        let (pos, bar_h) = self.long_bar_placement(scale, est_w, self.active_monitor_rect());
        let hole = RECT {
            left: state.abs_x,
            top: state.abs_y,
            right: state.abs_x + state.w as i32,
            bottom: state.abs_y + state.h as i32,
        };
        let rect = hole_clear_of_bar(
            hole,
            self.origin_y + pos.y.floor() as i32,
            self.origin_y + (pos.y + bar_h).ceil() as i32,
        );
        set_long_passthrough(crate::platform::hwnd_of(window), Some(rect));
        Some(rect)
    }

    /// Enters scrolling capture on the current selection (the C#
    /// `LongCapture_Click`): the toolbar swaps for the long-capture bar, the
    /// selection turns click-through so the app beneath can scroll, and a poll
    /// task stitches one frame every `LONG_POLL`.
    pub(super) fn start_long_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Active || !self.has_sel || self.busy() {
            return;
        }
        self.commit_text_draft();
        let Some(result) = self.result_from_current() else {
            return;
        };
        let abs_x = self.origin_x + result.x as i32;
        let abs_y = self.origin_y + result.y as i32;
        let (w, h) = (result.w as usize, result.h as usize);
        // Every session starts vertical: a wide selection no longer implies a
        // horizontal page, and neither the previous session nor the config can
        // carry an axis in. The bar's ↕/↔ button is the only way across.
        let axis = INITIAL_LONG_AXIS;
        // The freeze frame may be stale by the time the user reaches for this
        // button, so -- like the C# runner -- the first frame is a fresh
        // capture, not a crop of it. A persistent WGC session on the covering
        // monitor turns every later poll into a crop of its newest frame
        // instead of a fresh WGC start every poll.
        let live = self.start_live_session(abs_x, abs_y, result.w, result.h);
        let live_first = live.as_ref().and_then(|l| {
            crate::app::capture_region_live(
                cx,
                &l.session,
                &l.gpu,
                l.sdr_white,
                l.mon_x,
                l.mon_y,
                abs_x,
                abs_y,
                result.w,
                result.h,
            )
            .ok()
            .flatten()
        });
        let (live, (px, pw, ph, _)) = match live_first {
            Some(frame) => (live, frame),
            None => {
                if live.is_some() {
                    crate::perf::log_app(
                        "long-capture: live session produced no first frame, falling back",
                    );
                }
                match crate::app::capture_region_bgra(cx, abs_x, abs_y, result.w, result.h) {
                    Ok(frame) => (None, frame),
                    Err(e) => {
                        self.show_panel(
                            "长截图失败",
                            long_capture_error_text(&e.to_string()),
                            false,
                            cx,
                        );
                        return;
                    }
                }
            }
        };
        if pw != result.w || ph != result.h {
            return;
        }
        // The 16384 px cap applies in matcher space, i.e. to the scroll axis:
        // for a horizontal session that is the stitched long side (exported
        // width), which is exactly the D3D limit that matters.
        let mut stitcher = match OrbStitcher::new(axis, w, h, LONG_MAX_H) {
            Ok(s) => s,
            Err(e) => {
                self.show_panel(
                    "长截图失败",
                    long_capture_error_text(&e.to_string()),
                    false,
                    cx,
                );
                return;
            }
        };
        // Seed the stitcher with the first frame. This only initializes snow's
        // canvas / ORB reference (no matching), and the neutral decision is
        // discarded here — the worker owns every later frame.
        if let Err(e) = stitcher.push(&px, w, h) {
            self.show_panel(
                "长截图失败",
                long_capture_error_text(&e.to_string()),
                false,
                cx,
            );
            return;
        }
        // 首帧已建立画布：沿 stitch 轴的增长长度就是 total_height / trim 的
        // 初始 extent。横向会话里它是选区宽 w（旋转后成为 snow 画布高），
        // 不是屏幕高 h —— 后者是常量，会让 trim 从一开始就钉在首屏。
        let initial_extent = stitcher.canvas_extent();
        self.long_seq = self.long_seq.wrapping_add(1);
        let session_gen = self.long_seq;
        let gpu_generation = self
            .cap
            .as_ref()
            .map(|c| c.generation)
            .unwrap_or_else(crate::gpu_lifecycle::current_generation);
        // The first frame is the session baseline: it is built here so a
        // budget refusal can still be shown before the phase changes, then
        // handed to the worker, which owns it (and every later frame) for the
        // rest of the session.
        let worker = match LongWorker::new(session_gen, axis, stitcher) {
            Ok(w) => w,
            Err(e) => {
                self.show_panel(
                    "长截图失败",
                    format!(
                        "后台任务启动失败：{}",
                        long_capture_error_text(&e.to_string())
                    ),
                    false,
                    cx,
                );
                return;
            }
        };
        let (segments, total_height) = (1, initial_extent);
        self.long = Some(LongCaptureState {
            abs_x,
            abs_y,
            w: result.w,
            h: result.h,
            axis,
            status: long_status_hint(axis),
            session_gen,
            gpu_generation,
            maxed: false,
            live,
            poll_ticks: 0,
            late_ticks: 0,
            capture_failures: 0,
            stall_paused: false,
            segments,
            total_height,
            preview: None,
            preview_buf: Vec::new(),
            preview_buf_w: 0,
            preview_buf_h: 0,
            // A fresh session selects everything: 完成 without touching a
            // handle exports the whole stitch, exactly as before this existed.
            // 用增长维度初始化（横向为长边宽），不是常量屏幕高。
            trim: crate::longtrim::TrimRange::full(initial_extent.max(1) as u32),
            trim_drag: None,
            gate: ResultGate::new(session_gen),
            worker,
            // Filled in just below by `focus_window_under`; auto-scroll cannot
            // post anything until that window is known.
            target: None,
            auto_scroll: AutoScroll::with_step(crate::config::get().screenshot.auto_scroll.step()),
            cadence: crate::capture_cadence::CaptureCadence::new(),
            hover: crate::hoverpreview::HoverPreview::new(),
            hover_image: None,
            hover_rows: None,
        });
        // The OCR/translate panel has no meaning mid-capture; the C# build
        // collapses ResultPanel here too.
        self.recog.panel = None;
        self.phase = Phase::LongCapturing;
        // The hover preview is a scrolling-phase feature: it only makes sense
        // once there is a thumbnail to hover.
        if let Some(state) = self.long.as_mut() {
            state.hover.set_enabled(true);
        }
        let center = POINT {
            x: abs_x + result.w as i32 / 2,
            y: abs_y + result.h as i32 / 2,
        };
        let target = focus_window_under(crate::platform::hwnd_of(window), center);
        if let Some(state) = self.long.as_mut() {
            state.target = target;
            // Auto-scroll starts off by default (Manual); the Auto setting
            // turns it on for this session the moment the target is known,
            // without persisting anything back to config.
            if matches!(
                crate::config::get().screenshot.long_capture_auto_start,
                crate::config::LongCaptureAutoStart::Auto
            ) {
                if state.target.is_some() {
                    state.auto_scroll.set_enabled(true);
                    state.status = "自动滚动：开".to_string();
                } else {
                    state.status = AUTO_SCROLL_POST_FAILED.to_string();
                }
            }
        }
        self.refresh_long_passthrough(window);
        self.spawn_long_poll(session_gen, cx);
        cx.notify();
    }

    /// Starts a persistent WGC session for the monitor that fully contains the
    /// polled region, so every long-capture poll can crop the session's
    /// newest frame instead of paying for a fresh WGC start every 450 ms.
    /// Any failure -- no containing monitor, a start error, or no frame
    /// within the wait -- returns `None`; the caller then falls back to
    /// `capture_region_bgra` for the whole session.
    /// ponytail: exclusive-fullscreen apps and DXGI-duplication-only monitors
    /// have no WGC frame to deliver here either, so they take the same
    /// fallback path as any other start failure -- no separate detection.
    fn start_live_session(&self, abs_x: i32, abs_y: i32, w: u32, h: u32) -> Option<LongLive> {
        // 只有 Auto 模式才尝试持续 WGC live 会话；显式选择 Wgc / Dxgi 时
        // 越过它，整场长截图都走 fallback（由选中的捕获模式接管）。
        if !matches!(
            crate::config::get().screenshot.capture_mode,
            crate::config::CaptureMode::Auto
        ) {
            return None;
        }
        let cap = self.cap.as_ref()?;
        let monitors = crate::capture::enumerate_monitors().ok()?;
        let mon = monitors.iter().find(|m| {
            abs_x >= m.x
                && abs_y >= m.y
                && abs_x + w as i32 <= m.x + m.w
                && abs_y + h as i32 <= m.y + m.h
        })?;
        let show_cursor = crate::config::get().screenshot.show_cursor;
        let session = crate::capture::start_live(&cap.gpu, mon, mon.hdr, show_cursor).ok()?;
        // A cold WGC session used to busy-wait up to 500 ms here, on the UI
        // thread, before the bar even appeared. The very first frame has a
        // fresh-capture fallback anyway, so only give the live session a short
        // head start and let later ticks pick it up once it warms up.
        if !session.wait_first(Duration::from_millis(50)) {
            return None;
        }
        Some(LongLive {
            session,
            gpu: cap.gpu.clone(),
            generation: cap.generation,
            sdr_white: cap.sdr_white_nits,
            mon_x: mon.x,
            mon_y: mon.y,
        })
    }

    fn spawn_long_poll(&self, session_gen: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                // Adaptive cadence: the interval follows the slower of the
                // capture / stitch costs measured on the frames processed so
                // far. Falls back to the fixed 150 ms until a session exists
                // or after it ends.
                let interval = this
                    .update(cx, |this, _cx| {
                        this.long
                            .as_ref()
                            .map(|state| state.cadence.interval())
                            .unwrap_or(LONG_POLL)
                    })
                    .unwrap_or(LONG_POLL);
                cx.background_executor().timer(interval).await;
                let keep_going = cx.update(|cx| {
                    let Some(handle) = OVERLAY_WINDOW.with(|s| *s.borrow()) else {
                        return false;
                    };
                    handle
                        .update(cx, |this, window, cx| {
                            this.long_tick(session_gen, window, cx)
                        })
                        .unwrap_or(false)
                });
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// One poll: fresh frame, then hand it to the worker, which aligns it
    /// against the previous one and appends the rows that scrolled into view.
    /// Returns false when the loop should stop.
    ///
    /// The UI thread only ever does the capture/readback (the D3D11 immediate
    /// context is single-threaded, so the staging `Map` cannot move), then
    /// applies the verdict of the previous frame. All of normalize, gray, SAD,
    /// stitch and the diag write happen on the worker (P1-01).
    fn long_tick(&mut self, session_gen: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let started = Instant::now();
        // A device reset invalidates the live WGC session and the capture
        // generation. Stop the session with a visible reason instead of
        // polling forever on a dead session.
        let gpu_stale = self.long.as_ref().is_some_and(|state| {
            !crate::gpu_lifecycle::is_usable(state.gpu_generation)
                || state
                    .live
                    .as_ref()
                    .is_some_and(|live| !crate::gpu_lifecycle::is_usable(live.generation))
        });
        if gpu_stale {
            self.abort_long_for_gpu_reset(cx);
            return false;
        }
        let Some(state) = self.long.as_ref() else {
            return false;
        };
        if !should_keep_polling(
            state.session_gen == session_gen,
            state.maxed,
            self.phase == Phase::LongCapturing,
        ) {
            return false;
        }
        // Fold in whatever the worker finished since the last poll. Only one
        // job is ever in flight, so this is normally exactly one result; a
        // stale one (old generation or old axis) is dropped by the gate.
        loop {
            let polled = match self.long.as_ref() {
                Some(state) => state.worker.poll(),
                None => return false,
            };
            match polled {
                Poll::Empty => break,
                Poll::Done(done) => {
                    if !self.apply_long_done(done, window, cx) {
                        return false;
                    }
                }
                // The thread ended under an active session: no result can
                // arrive, so stop instead of waiting on the in-flight job.
                Poll::Gone => {
                    if let Some(state) = self.long.as_mut() {
                        state.maxed = true;
                        state.status = "长截图后台任务已停止".to_string();
                    }
                    cx.notify();
                    return false;
                }
            }
        }
        let Some(state) = self.long.as_mut() else {
            return false;
        };
        if !should_keep_polling(true, state.maxed, self.phase == Phase::LongCapturing) {
            return false;
        }
        // Hover preview handshake. A hover pauses the capture so the canvas
        // cannot move under the band being rendered; the pause only becomes
        // real once no job is in flight, which is exactly the state this tick
        // waits for before it submits anything.
        if state.hover.paused()
            && !state.hover.want_pause()
            && let Some(request) = state.hover.next_request()
        {
            let (epoch, revision) = (state.hover.epoch(), state.hover.content_revision());
            let job = crate::longworker::RegionJob {
                generation: session_gen,
                top: request.top,
                bottom: request.bottom,
                target_width: HOVER_PREVIEW_WIDTH,
            };
            match state.worker.render_region(job, HOVER_PREVIEW_WAIT) {
                Some((pixels, w, h)) => {
                    if state.hover.accept(request, epoch, revision, true) {
                        let rows = (request.top, request.bottom);
                        state.hover_rows = Some(rows);
                        state.hover_image =
                            render_image(&Arc::new(pixels), w, h).map(|img| (img, w, h));
                    }
                }
                None => {
                    state.hover.accept(request, epoch, revision, false);
                    state.hover_image = None;
                    state.hover_rows = None;
                }
            }
            cx.notify();
            self.refresh_long_passthrough(window);
        }
        let Some(state) = self.long.as_mut() else {
            return false;
        };
        // While a hover holds the capture no frame is submitted: the canvas is
        // what the preview is reading.
        if state.hover.paused() {
            if !state.gate.in_flight() {
                state.hover.pause_ready();
            }
            state.poll_ticks = state.poll_ticks.wrapping_add(1);
            return true;
        }
        // Auto-scroll runs on its own beat, independent of the frame cadence:
        // a paused page (which decimates polling) is exactly what it is for.
        // Its plan refuses to post while a job is in flight.
        let in_flight = state.gate.in_flight();
        self.pump_auto_scroll(started, in_flight, cx);
        let Some(state) = self.long.as_mut() else {
            return false;
        };
        // Still processing the previous frame: skip this sample. The cadence
        // then follows the worker instead of queueing frames it cannot keep
        // up with, and the skip is counted for the next diag line.
        if state.gate.in_flight() {
            state.late_ticks = state.late_ticks.wrapping_add(1);
            state.poll_ticks = state.poll_ticks.wrapping_add(1);
            // Consecutive in-flight polls are backpressure: the worker cannot
            // drain as fast as we are polling, so lower the target rate.
            state.cadence.record_pressure(state.late_ticks as usize);
            return true;
        }
        // Reduced cadence while the page is still (P1-05): skip the capture
        // and the align pass, but keep the poll clock moving so the
        // decimation stays in phase with the loop.
        if state.stall_paused && state.poll_ticks % SLOW_POLL_EVERY != 0 {
            state.poll_ticks = state.poll_ticks.wrapping_add(1);
            return true;
        }
        let (ax, ay, w, h) = (state.abs_x, state.abs_y, state.w, state.h);
        let (axis, epoch) = (state.axis, state.gate.epoch());
        let captured = match state.live.as_ref() {
            Some(live) => crate::app::capture_region_live(
                cx,
                &live.session,
                &live.gpu,
                live.sdr_white,
                live.mon_x,
                live.mon_y,
                ax,
                ay,
                w,
                h,
            )
            .map(|frame| frame.map(|(px, pw, ph, _)| (px, pw, ph))),
            None => crate::app::capture_region_bgra(cx, ax, ay, w, h)
                .map(|(px, pw, ph, _)| Some((px, pw, ph))),
        };
        // 显示器断开/越界是致命错误，不该被计入「连续失败」后再换成泛化文案。
        if let Err(e) = captured.as_ref() {
            let text = e.to_string();
            if text.contains("monitor that could not be captured")
                || text.contains("readback region")
                || text.contains("outside texture")
            {
                state.status = long_capture_error_text(&text);
                crate::perf::log_app(&format!("long capture stopped: {text}"));
                return false;
            }
        }
        let px = match captured {
            // No new frame since the last poll: nothing scrolled, not an error.
            Ok(None) => return true,
            Ok(Some((px, pw, ph))) if pw == w && ph == h => {
                state.capture_failures = 0;
                px
            }
            // A wrong size or a hard error is a failed sample. A few are
            // transient; a long run used to poll forever with a misleading
            // "scroll the page" status and no way to tell the user why.
            Ok(_) | Err(_) => {
                state.capture_failures = state.capture_failures.saturating_add(1);
                if state.capture_failures >= 5 {
                    state.status = "采集连续失败，请取消后重新开始长截图".to_string();
                    crate::perf::log_app("long capture stopped after 5 capture failures");
                    return false;
                }
                return true;
            }
        };
        state.poll_ticks = state.poll_ticks.wrapping_add(1);
        let Some(seq) = state.gate.issue(epoch) else {
            return true;
        };
        let capture_ms = started.elapsed().as_secs_f64() * 1e3;
        let late = std::mem::take(&mut state.late_ticks);
        // The frame got through, so the previous burst is over: let the next
        // one cut the rate again instead of compounding on a stale counter.
        state.cadence.clear_pressure();
        let job = Job {
            generation: session_gen,
            epoch,
            seq,
            axis,
            width: w as usize,
            height: h as usize,
            bgra: px,
            capture_ms,
            late,
        };
        if !state.worker.submit(job) {
            // Worker gone (or cancelled): end the polling; the bar stays up.
            state.maxed = true;
            state.status = "长截图后台任务已停止".to_string();
            cx.notify();
            return false;
        }
        true
    }

    /// One auto-scroll step, driven from the poll tick. The beat and the
    /// give-up rule live in [`AutoScroll`]; only the post itself touches
    /// Win32. `in_flight` means the worker still owns the previous frame, so
    /// nothing may be posted (the page would move past the frame being
    /// stitched).
    fn pump_auto_scroll(&mut self, now: Instant, in_flight: bool, cx: &mut Context<Self>) {
        let Some(state) = self.long.as_mut() else {
            return;
        };
        if !state.auto_scroll.enabled() {
            return;
        }
        match state.auto_scroll.plan(now, in_flight) {
            AutoScrollStep::Post => {
                let center = POINT {
                    x: state.abs_x + (state.w / 2) as i32,
                    y: state.abs_y + (state.h / 2) as i32,
                };
                let multiplier = state.auto_scroll.notch_multiplier();
                let posted = state
                    .target
                    .is_some_and(|hwnd| post_wheel(hwnd, state.axis, center, multiplier));
                if !state.auto_scroll.observe_post(posted) {
                    state.status = AUTO_SCROLL_POST_FAILED.to_string();
                    crate::perf::log_diag("long-capture: auto scroll post failed");
                    cx.notify();
                }
            }
            AutoScrollStep::StopNoProgress => {
                state.status = AUTO_SCROLL_NO_PROGRESS.to_string();
                crate::perf::log_diag("long-capture: auto scroll stopped, no new rows");
                cx.notify();
            }
            AutoScrollStep::Wait => {}
        }
    }

    /// 自动滚动 on the long-capture bar: flips the session switch only. No
    /// re-baseline, no axis change, no buffer reset -- turning it off restores
    /// the manual behaviour exactly.
    fn toggle_auto_scroll(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.long.as_mut() else {
            return;
        };
        let on = !state.auto_scroll.enabled();
        state.auto_scroll.set_enabled(on);
        if on && state.target.is_none() {
            // Nothing to post to: say so now instead of collecting empty
            // beats until the give-up rule fires.
            state.auto_scroll.set_enabled(false);
            state.status = AUTO_SCROLL_POST_FAILED.to_string();
        } else {
            state.status = if on {
                "自动滚动：开".to_string()
            } else {
                long_status_hint(state.axis)
            };
        }
        cx.notify();
    }

    /// Single-step scroll: posts exactly one configured step to the capture
    /// target, on demand, whether or not auto-scroll is running.
    ///
    /// This is the manual counterpart of the auto beat and the API snow-shot
    /// exposes as `scrollOnce`. It deliberately ignores the beat and the
    /// in-flight guard's *timing*: it is a user action, so the caller decides
    /// when to press it. It still refuses to run with no target, and it does
    /// not touch `idle_posts`, so a manual nudge can neither trip nor silence
    /// the automatic give-up rule.
    fn step_scroll_once(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.long.as_mut() else {
            return;
        };
        let Some(hwnd) = state.target else {
            state.status = AUTO_SCROLL_POST_FAILED.to_string();
            cx.notify();
            return;
        };
        let center = POINT {
            x: state.abs_x + (state.w / 2) as i32,
            y: state.abs_y + (state.h / 2) as i32,
        };
        let multiplier = state.auto_scroll.notch_multiplier();
        if post_wheel(hwnd, state.axis, center, multiplier) {
            // A manual step means the user is driving the wheel: turn
            // auto-scroll off so its own beat can't fight the user's scroll.
            state.auto_scroll.set_enabled(false);
            state.auto_scroll.observe_manual_step(Instant::now());
            state.status = format!("已滚动一步（{multiplier} 格）");
        } else {
            state.status = AUTO_SCROLL_POST_FAILED.to_string();
            crate::perf::log_diag("long-capture: manual step post failed");
        }
        cx.notify();
    }

    /// Applies one finished worker result. Returns false when polling must
    /// stop (the session ended or the worker refused the frame).
    fn apply_long_done(&mut self, done: Done, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.long.as_mut() else {
            return false;
        };
        // The gate is the only place a result is accepted: a result from a
        // closed session or a replaced axis is dropped before it can reach the
        // pixels or the status line.
        if !state.gate.accept(&done) {
            return true;
        }
        let mut layout_changed = false;
        let keep_going = match done.outcome {
            Outcome::Discarded => true,
            Outcome::Stopped { reason } => {
                // Every hard stop is surfaced: the bar keeps the last frame
                // and 完成/取消 available, and the status says which cap was
                // hit instead of a bare "已达最大高度" for all of them.
                state.maxed = true;
                state.status = match reason {
                    StopReason::HeightCap => "已达最大高度".to_string(),
                    StopReason::Budget => "图像超出内存预算".to_string(),
                    StopReason::FrameSize => "捕获帧尺寸变化，请重试".to_string(),
                };
                cx.notify();
                false
            }
            Outcome::Frame(frame) => {
                // Feed the adaptive cadence with this frame's two real costs:
                // capture on the UI thread, stitch (ORB + canvas) on the worker.
                // The slower stage drives the next poll interval.
                state
                    .cadence
                    .record_frame(frame.spans.capture, frame.spans.process);
                state.segments = frame.segments;
                // `frame.total_height` 由 worker 从 `canvas_height()` 取得：横向时
                // 是旋转后的长边 L（增长维度），纵向时是画布高。统一用它维护
                // total_height / trim / status / 自动滚动，不再用常量屏幕高。
                let extent = frame.total_height;
                state.total_height = extent;
                state.stall_paused = frame.paused;
                // A progress frame carries only the canvas rows it added; blit
                // them into the accumulated buffer and rebuild the thumbnail
                // from that. Idle frames leave the previous preview in place.
                // `reset` also drives the trim update below, so read it before
                // the band is moved into the blit.
                let preview_reset = frame.preview.as_ref().is_some_and(|band| band.reset);
                if let Some(band) = frame.preview
                    && let Some((buf, w, h)) = apply_preview_band(
                        &mut state.preview_buf,
                        &mut state.preview_buf_w,
                        &mut state.preview_buf_h,
                        &band,
                    )
                    && let Some(image) = render_image(&buf, w, h)
                {
                    state.preview = Some((image, w, h));
                    layout_changed = true;
                }
                // New rows confirm that scrolling works, whether they came
                // from auto-scroll or from the user's own wheel. 横向传入的是
                // 增长的长边 L，常量屏幕高会让自动滚动误判"未检测到滚动"。
                state.auto_scroll.observe_height(extent);
                // Keep the trim selection meaningful as the canvas grows. The
                // growth direction comes from the frame that grew it: a reset
                // (first frame, axis flip) selects everything again, an upward
                // scroll inserted rows above the selection, anything else
                // appended below it. Ported from the snow-shot controller's
                // Initial/Replaced, PrependedUp and append branches.
                let canvas = extent as u32;
                state.trim = if preview_reset {
                    crate::longtrim::TrimRange::after_reset(canvas)
                } else {
                    match frame.verdict {
                        Verdict::Progress {
                            is_up: true,
                            new_rows,
                        } => state.trim.after_prepend(new_rows as u32, canvas),
                        _ => state.trim.after_append(canvas),
                    }
                }
                .unwrap_or(crate::longtrim::TrimRange::full(canvas));
                // A drag in flight is anchored to a range that may no longer be
                // meaningful after a reset; drop it rather than let the next
                // move jump the handle across the canvas.
                if state
                    .trim_drag
                    .as_ref()
                    .is_some_and(|drag| drag.start_range.bottom > canvas)
                {
                    state.trim_drag = None;
                }
                match frame.verdict {
                    Verdict::Progress { .. } => {
                        state.status = format!("已捕获 {} 段 · 共 {} px", frame.segments, extent);
                    }
                    Verdict::Paused => {
                        state.status = "未检测到滚动，继续等待…".to_string();
                    }
                    // Nothing to say: keep the previous status.
                    Verdict::Idle => {}
                    // A static page with a local animation: neutral status,
                    // never "画面移动", and the session stays alive.
                    Verdict::LocalChange => {
                        state.status = format!(
                            "已捕获 {} 段 · 共 {} px · 等待滚动…",
                            frame.segments, extent
                        );
                    }
                    // A transient bad frame was skipped; keep capturing.
                    Verdict::FrameSkipped => {
                        state.status = "捕获帧瞬时异常，已跳过该帧".to_string();
                    }
                    Verdict::SceneCut => {
                        // The page navigated or reflowed: full poll speed, no
                        // end, and an honest status instead of "match failed".
                        state.status = "检测到页面内容切换，请继续滚动".to_string();
                    }
                    Verdict::StaticEdge => {
                        // The band is covering the strip right now: say so on
                        // the first tick instead of after 1.5 s.
                        state.status = "固定页眉/页脚遮挡，请缩小选区".to_string();
                    }
                    Verdict::FastScroll => {
                        state.status = "滚动过快，请慢一点".to_string();
                    }
                    // The page moved but no offset could be confirmed. This is
                    // the normal mid-scroll state, never a pause: say what the
                    // matcher saw instead of "no scrolling detected".
                    Verdict::Unaligned {
                        verification_failed,
                    } => {
                        state.status = if verification_failed {
                            // Soft, actionable wording: a refused offset is
                            // not a failure and does not stop the session.
                            "本次位移未确认，请继续滚动".to_string()
                        } else {
                            "画面移动但未能对齐，请稍慢或稍等…".to_string()
                        };
                    }
                    // The stall threshold was reached while the page itself
                    // did not move. Keep the session: `frame.paused` already
                    // put the loop on the slow cadence, and the next stitched
                    // tick restores full speed and the "已捕获 N 段" status.
                    Verdict::Stalled { static_edge } => {
                        state.status = if static_edge {
                            "固定页眉/页脚遮挡，请缩小选区".to_string()
                        } else {
                            "内容未能对齐，请继续滚动".to_string()
                        };
                    }
                }
                cx.notify();
                true
            }
        };
        if layout_changed && keep_going {
            // A taller thumbnail can push the bar against the selection or
            // switch it to the other side of the selection; re-cut the hole
            // with the new placement so 完成 stays clickable.
            self.refresh_long_passthrough(window);
        }
        keep_going
    }

    /// Captures one fresh frame of the long-capture region, preferring the
    /// persistent session and falling back to a full capture.
    /// 返回像素与实际用的 GPU generation：GPU reset 后 rebaseline 必须把
    /// 会话 generation 更新到新设备，否则下一 tick 会误判整个会话失效。
    fn long_frame(
        &mut self,
        cx: &mut Context<Self>,
        ax: i32,
        ay: i32,
        w: u32,
        h: u32,
    ) -> Option<(Vec<u8>, u64)> {
        let current = cx.gpu_generation();
        let live_generation = self
            .long
            .as_ref()
            .and_then(|s| s.live.as_ref())
            .map(|live| live.generation);
        if live_generation == Some(current) {
            if let Some(live) = self.long.as_ref().and_then(|s| s.live.as_ref())
                && let Ok(Some((px, pw, ph, _))) = crate::app::capture_region_live(
                    cx,
                    &live.session,
                    &live.gpu,
                    live.sdr_white,
                    live.mon_x,
                    live.mon_y,
                    ax,
                    ay,
                    w,
                    h,
                )
                && pw == w
                && ph == h
            {
                return Some((px, current));
            }
        } else if live_generation.is_some() {
            // 设备已换代：旧 WGC 会话属于旧 generation，必须丢掉，否则下一
            // tick 仍会命中 live.generation stale 而中止刚 rebaseline 的会话。
            if let Some(state) = self.long.as_mut() {
                state.live = None;
            }
        }
        match crate::app::capture_region_bgra(cx, ax, ay, w, h) {
            Ok((px, pw, ph, _)) if pw == w && ph == h => Some((px, current)),
            _ => None,
        }
    }

    /// Direction toggle on the long-capture bar: flip vertical <-> horizontal
    /// and re-baseline from a fresh frame. Resetting the stitcher is what keeps
    /// the two axes from ever mixing their pixel rows. This is the only path
    /// to a horizontal session, and it stops auto-scroll: the user is taking
    /// over the wheel again.
    fn switch_long_axis(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((ax, ay, w, h, next)) = self.long.as_ref().map(|s| {
            (
                s.abs_x,
                s.abs_y,
                s.w,
                s.h,
                axis_after_bar_click(s.axis, true),
            )
        }) else {
            return;
        };
        let Some((px, frame_generation)) = self.long_frame(cx, ax, ay, w, h) else {
            return;
        };
        let (wu, hu) = (w as usize, h as usize);
        let mut stitcher = match OrbStitcher::new(next, wu, hu, LONG_MAX_H) {
            Ok(s) => s,
            Err(e) => {
                crate::perf::log_diag(&format!("long-capture axis switch: {e}"));
                if let Some(state) = self.long.as_mut() {
                    state.status = "图像超出内存预算".to_string();
                }
                cx.notify();
                return;
            }
        };
        if let Err(e) = stitcher.push(&px, wu, hu) {
            crate::perf::log_diag(&format!("long-capture axis switch: {e}"));
            if let Some(state) = self.long.as_mut() {
                state.status = "图像超出内存预算".to_string();
            }
            cx.notify();
            return;
        }
        // 新 stitcher 已推入首帧：增长维度从它读取（横向为选区宽 w，旋转后
        // 成为 snow 画布高），不能再沿用屏幕高 h —— 那会让 trim 与状态栏
        // 停在首屏。首帧到达后 apply_long_done 还会按同一维度再 reset 一次。
        let nh = stitcher.canvas_extent();
        if let Some(state) = self.long.as_mut() {
            // A fresh epoch invalidates the in-flight frame of the old axis and
            // hands the worker a new baseline, so the two axes can never mix
            // their pixel rows.
            let epoch = state.gate.epoch().wrapping_add(1);
            let generation = state.session_gen;
            state.worker.rebaseline(Rebase {
                generation,
                epoch,
                axis: next,
                stitcher,
            });
            state.gate.rebaseline(epoch);
            // 抓这一帧用的设备可能已换代；同步会话 generation，下一 tick 才
            // 不会把可继续的会话当成 stale 中止。
            state.gpu_generation = frame_generation;
            // 只取消当前 hover 请求并让画布内容失效；`reset()` 会把 enabled
            // 永久关掉，而本会话不会再重新启用它。
            state.hover.set_hover(None);
            state.hover.content_changed();
            state.hover_image = None;
            state.hover_rows = None;
            state.axis = next;
            state.maxed = false;
            state.stall_paused = false;
            state.auto_scroll.set_enabled(false);
            state.segments = 1;
            state.total_height = nh;
            state.trim = crate::longtrim::TrimRange::full(nh.max(1) as u32);
            state.status = long_status_hint(next);
        }
        crate::perf::log_diag(&format!("long-capture: axis switched to {}", next.label()));
        self.refresh_long_passthrough(window);
        cx.notify();
    }

    /// 完成 on the bar: stitch whatever was captured, hand the result to the
    /// review window, then close the overlay.
    ///
    /// The worker owns the stitcher now, so 完成 is a terminal hand-off: it
    /// folds the headroom away, rotates a horizontal capture back to screen
    /// space and returns the pixels. That wait is bounded by one pass over the
    /// already-captured buffer and only happens when the user ends the session.
    ///
    /// The pixels go to `longpreview` rather than straight to the screenshot
    /// folder, so the user sees the stitch before it lands anywhere — snow-shot
    /// does the same with its `ImageStitchingWindow` and treats closing that
    /// window without saving as discarding the result.
    pub(super) fn finish_long_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut state) = self.long.take() else {
            return;
        };
        set_long_passthrough(crate::platform::hwnd_of(window), None);
        self.phase = Phase::Active;
        // The session is over: the hover preview holds a pause that must never
        // outlive the canvas it was reading.
        state.hover.reset();
        match state.worker.finish(FINISH_WAIT) {
            Ok((px, w, h)) => {
                // The stitched image is the whole canvas; honour the trim
                // selection the user made on the thumbnail. A selection that no
                // longer covers exactly the canvas (a frame landed between the
                // last blit and 完成) still yields the intersection, and a
                // degenerate one falls back to the full image rather than
                // exporting nothing.
                let (px, w, h) = state
                    .trim
                    .crop_bgra_axis(&px, w, h, state.axis)
                    .unwrap_or((px, w, h));
                crate::longpreview::show_long_preview(cx, px, w, h);
            }
            Err(msg) => {
                // The stitched buffer was already within budget, so this is a
                // failed allocation or a stopped worker rather than a size
                // refusal; keep the reason visible instead of closing silently.
                crate::perf::log_app(&format!("long capture export: {msg}"));
                self.show_panel("长截图失败", long_capture_error_text(&msg), false, cx);
                // 失败也必须结束截图会话并清掉 BUSY，否则错误面板虽然可见，
                // 用户却必须按 Esc 才能进行下一次截图。不能直接调用 finish()：
                // 它会隐藏窗口，连带刚显示的错误面板一起消失。
                let source = self.capture_source();
                let cap = self.cap.take();
                let perf = self.perf.borrow_mut().take();
                crate::app::complete_region_shot(empty_result(), cap, perf, source, cx);
                return;
            }
        }
        self.finish(empty_result(), window, cx);
    }

    /// 取消 / Esc / right-click: drop the session, back to the editor.
    pub(super) fn cancel_long_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut state) = self.long.take() {
            state.hover.reset();
            state.worker.shutdown();
        } else {
            return;
        }
        set_long_passthrough(crate::platform::hwnd_of(window), None);
        self.phase = Phase::Active;
        cx.notify();
    }

    /// The GPU device was lost/reset under a running long capture. The WGC
    /// live session and every stitched GPU crop are stale, so end the session
    /// with a status the user can read instead of keeping the poll loop alive.
    fn abort_long_for_gpu_reset(&mut self, cx: &mut Context<Self>) {
        if self.long.take().is_none() {
            return;
        }
        crate::platform::disarm_long_double_click();
        // 捕获被中止会话的序号：下面的清洞任务被推迟执行，届时新会话可能
        // 已经调用 set_long_passthrough(Some(rect))。用序号把旧任务挡掉。
        let seq = self.long_seq;
        self.phase = Phase::Active;
        // 与 recover_gpu_after_reset 的两条路径一致：旧识别结果不得覆盖提示。
        self.invalidate_pending_result();
        self.show_panel(
            "显示设备已重置",
            "长截图已停止，请重新开始".to_string(),
            false,
            cx,
        );
        // Clearing the click-through hole needs the window; do it once the
        // foreground task can borrow the overlay handle again.
        cx.spawn(async move |_this, cx| {
            cx.update(|cx| {
                if let Some(handle) = OVERLAY_WINDOW.with(|s| *s.borrow()) {
                    let _ = handle.update(cx, |view, window, _cx| {
                        if !should_clear_long_passthrough(seq, view.long_seq, view.long.is_some()) {
                            return;
                        }
                        set_long_passthrough(crate::platform::hwnd_of(window), None);
                    });
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hole_gives_up_the_band_under_the_bar() {
        let hole = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        // Bar below the selection: the hole is untouched.
        assert_eq!(hole_clear_of_bar(hole, 1088, 1132).top, 0);
        assert_eq!(hole_clear_of_bar(hole, 1088, 1132).bottom, 1080);
        // Full-screen selection clamps the bar to the top edge, inside the hole.
        assert_eq!(hole_clear_of_bar(hole, 0, 44).top, 44);
        // Same at the bottom edge.
        assert_eq!(hole_clear_of_bar(hole, 1036, 1080).bottom, 1036);
        // A selection shorter than the bar cannot end up with an inverted hole.
        let tiny = RECT {
            left: 0,
            top: 100,
            right: 200,
            bottom: 120,
        };
        let cut = hole_clear_of_bar(tiny, 90, 134);
        assert!(cut.top <= cut.bottom, "{cut:?}");
    }

    /// 设备复位后的延迟清洞任务不能误清新会话刚设置的 passthrough 洞：
    /// 序号前进或已有新会话时都必须跳过。
    #[test]
    fn delayed_passthrough_clear_skips_a_new_long_session() {
        assert!(should_clear_long_passthrough(7, 7, false));
        assert!(!should_clear_long_passthrough(7, 8, false));
        assert!(!should_clear_long_passthrough(7, 7, true));
        assert!(!should_clear_long_passthrough(7, 8, true));
    }

    /// 失败面板只说中文：WGC 超时映射为原因 + 重试动作，中文回执原样透传，
    /// 未知英文保留原文并加中文前缀。
    #[test]
    fn long_capture_error_text_is_chinese_and_actionable() {
        let timeout = long_capture_error_text("WGC produced no frame before the deadline");
        assert!(
            timeout.contains("超时") && timeout.contains("重试"),
            "{timeout}"
        );
        assert!(!timeout.contains("WGC"), "{timeout}");
        assert_eq!(
            long_capture_error_text("长截图后台任务已停止"),
            "长截图后台任务已停止"
        );
        let missing =
            long_capture_error_text("capture region includes a monitor that could not be captured");
        assert!(
            missing.contains("显示器") && missing.contains("重新截图"),
            "{missing}"
        );
        let oob = long_capture_error_text("readback region (0, 0, 15, 15) is outside texture 4x4");
        assert!(
            oob.contains("重新截图") && !oob.contains("outside texture"),
            "{oob}"
        );
        let unknown = long_capture_error_text("strange failure 0x1");
        assert!(unknown.starts_with("未知错误："), "{unknown}");
        assert!(unknown.contains("strange failure 0x1"), "{unknown}");
    }

    /// A stall, a pause or a static edge is a state the bar reflects; the poll
    /// predicate has no input for any of them, so no status the worker reports
    /// can end the loop (the P1-05 regression this fix removes).
    #[test]
    fn a_stall_never_stops_the_long_poll_loop() {
        assert!(should_keep_polling(true, false, true));
    }

    /// Only the hard stops end the loop: a superseded session, `maxed` (height
    /// cap, image budget, GPU reset, worker gone) and leaving the phase.
    #[test]
    fn only_hard_stops_end_the_long_poll_loop() {
        assert!(
            !should_keep_polling(false, false, true),
            "a stale generation must stop the old loop"
        );
        assert!(
            !should_keep_polling(true, true, true),
            "maxed keeps the bar but stops the polling"
        );
        assert!(
            !should_keep_polling(true, false, false),
            "完成/取消 leaves the capture phase"
        );
    }

    // ---- axis: vertical by default, horizontal only on the button ----------

    #[test]
    fn a_new_session_starts_vertical() {
        assert_eq!(INITIAL_LONG_AXIS, Axis::Vertical);
        // Starting again after a horizontal session must not inherit it: the
        // start path reads the constant, never the previous session's axis.
        let mut axis = INITIAL_LONG_AXIS;
        for _ in 0..3 {
            axis = axis_after_bar_click(axis, true);
            assert_eq!(axis, Axis::Horizontal);
            axis = INITIAL_LONG_AXIS;
            assert_eq!(axis, Axis::Vertical, "a horizontal session leaked");
        }
    }

    #[test]
    fn axis_changes_only_when_the_button_is_used() {
        // No click: the axis is whatever it was, in both directions.
        assert_eq!(axis_after_bar_click(Axis::Vertical, false), Axis::Vertical);
        assert_eq!(
            axis_after_bar_click(Axis::Horizontal, false),
            Axis::Horizontal
        );
        // Every click flips, so the same button goes back and forth.
        assert_eq!(axis_after_bar_click(Axis::Vertical, true), Axis::Horizontal);
        assert_eq!(axis_after_bar_click(Axis::Horizontal, true), Axis::Vertical);
    }
}
