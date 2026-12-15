//! 取窗 / 智能选区：顶层窗口枚举、UIA 子元素候选的异步查询与缓存复用。
//! 从 overlay/mod.rs 原样搬出（A3-O3）。

use super::*;

/// 同一窗口连续超时这么多次后熔断其 UIA 候选，直到 hover 移到别的窗口。
const UIA_TIMEOUT_TRIP: u8 = 3;
/// UIA 失败 / 被丢弃后自动重试的间隔。鼠标停在原处不动时也要能自愈，
/// 不能再依赖“再动一下鼠标”才重新发起查询。
const UIA_RETRY_DELAY: Duration = Duration::from_millis(120);
/// 鼠标每轴移动不超过这个像素数时，仍复用上一次成功应用的 UIA 结果。
/// 与 snow-shot 对齐：refinement 在后台持续 1500ms，鼠标会自然移动，容差太小
/// 会让每一帧回执都被判为过期、深层元素永远不落地。
const UIA_POINT_TOLERANCE: i32 = 120;
/// 复用缓存矩形时，按当前点重新验证允许的外扩像素数。旧点处的元素矩形若不
/// 经这一步就进入候选表，触顶 100 时会挤掉当前位置的有效边界。与容差一致，
/// 避免 24px 带内慢慢移动时深层小元素被 8px 过滤逐个剔除。
pub(super) const UIA_CACHE_PAD: i32 = 120;

/// 缓存复用判定：目标窗口未变、且屏幕点仍在容差内时才复用上一次成功应用
/// 的 UIA 结果。纯函数，便于单测窗口切换 / 超距移动 / 无目标三种失效场景。
pub(super) fn uia_cache_usable(
    last_target: Option<HWND>,
    cur_target: Option<HWND>,
    last_point: POINT,
    pt: POINT,
) -> bool {
    last_target.is_some()
        && last_target == cur_target
        && (pt.x - last_point.x).abs() <= UIA_POINT_TOLERANCE
        && (pt.y - last_point.y).abs() <= UIA_POINT_TOLERANCE
}

/// 复用缓存前按当前屏幕点重新验证：只保留（各边外扩 `pad` 像素后）包含当前
/// 点的矩形。当前点落在窗口空白区时旧位置的子元素不再入选，避免它们挤占
/// 候选名额。RECT 的 `contains` 是半开区间 `[left, right) × [top, bottom)`。
pub(super) fn filter_uia_for_point(rects: &[RECT], pt: POINT, pad: i32) -> Vec<RECT> {
    let x = pt.x as i64;
    let y = pt.y as i64;
    let pad = pad as i64;
    rects
        .iter()
        .copied()
        .filter(|r| {
            x >= r.left as i64 - pad
                && x < r.right as i64 + pad
                && y >= r.top as i64 - pad
                && y < r.bottom as i64 + pad
        })
        .collect()
}

/// 一次异步 UIA 查询的状态。查询在专用 STA 线程上运行，这里只做非阻塞轮询。
pub(super) struct UiaPending {
    rx: std::sync::mpsc::Receiver<crate::uia::UiaReply>,
    epoch: u64,
    /// 发起查询时锁定的目标窗口。200ms 内 HWND 可能关闭并被复用，应用结果前
    /// 必须重新确认当前 hover 窗口仍是它，否则会把吸附框画到新窗口上。
    target: HWND,
    /// 发起查询时的屏幕坐标；只有仍是当前 hover 点时才应用结果。
    point: POINT,
    started: Instant,
}

/// Smallest sub-element worth snapping to. Matches snow-shot's
/// `kScreenshotSelectionMinimumSize` (1 physical px): a hairline may be a poor
/// crop edge, but dropping it here removed legitimate thin controls (scrollbar
/// thumbs, separators, high-DPI icons) from the candidate list entirely.
const MIN_CANDIDATE_EXTENT: u32 = 1;

/// Window-picker state: top-level window rects, smart-selection candidates
/// under the cursor, and the non-blocking UIA query / cache bookkeeping.
pub(super) struct PickerState {
    pub(super) windows: Vec<Rect>,
    /// Smart-selection candidates for the point under the cursor: the finest
    /// boundary first, coarser ancestors behind it. Empty when the mode is
    /// disabled or the cursor is over dead space, which is exactly when a free
    /// drag must be allowed to start.
    pub(super) candidates: Vec<crate::smart_selection::Candidate>,
    /// The mode this capture was opened with. Read once so flipping the setting
    /// cannot change the picker's behaviour underneath an open overlay.
    pub(super) smart_selection: crate::config::SmartSelectionMode,
    /// Where the last candidate lookup happened, so a mouse move that stays on
    /// the same pixel does not re-enumerate every child window.
    pub(super) candidates_at: Option<Point>,
    /// 正在进行的 UIA 查询；UIA 在专用 STA 线程上运行，这里只非阻塞轮询，
    /// 超时或 epoch 过期的回执一律丢弃，绝不等待跨进程 COM。
    pub(super) uia_pending: Option<UiaPending>,
    /// 最近一次成功应用的 UIA 矩形。鼠标小幅移动时复用，避免每次换像素都把
    /// UIA 候选清空；新查询不会清它，只有窗口切换 / 新一轮截图才失效。
    pub(super) uia_last: Vec<RECT>,
    /// `uia_last` 对应的目标窗口（顶层应用窗口，不是 overlay 自己）。
    pub(super) uia_last_target: Option<HWND>,
    /// `uia_last` 对应的查询屏幕点，用于容差比较。
    pub(super) uia_last_point: POINT,
    /// UIA 查询序号，用于丢弃鼠标移动后返回的过期结果。
    uia_epoch: u64,
    /// 截图会话序号。变化时 worker 刷新 snow-shot selector 的窗口快照。
    uia_session: u64,
    /// 连续超时次数；达到阈值后暂时禁用当前窗口的 UIA 候选（熔断）。
    uia_timeouts: u8,
    /// 被熔断的 UIA 提供程序所属顶层窗口；hover 移到别的窗口时解除。
    uia_blocked_hwnd: Option<HWND>,
    /// 失败后安排的下一次自动重试时间（鼠标停住也能恢复）。
    uia_retry_at: Option<Instant>,
}

impl PickerState {
    pub(super) fn new(smart_selection: crate::config::SmartSelectionMode) -> Self {
        Self {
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
            uia_retry_at: None,
        }
    }

    /// New capture on a reused view: nothing from the previous image may leak
    /// into this one.
    pub(super) fn reset_for_capture(&mut self, smart_selection: crate::config::SmartSelectionMode) {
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
        self.uia_retry_at = None;
    }
}

impl OverlayView {
    /// 记一次 UIA 失败；连续 UIA_TIMEOUT_TRIP 次后熔断该窗口，之后不再投递。
    fn note_uia_timeout(&mut self, target: HWND) {
        self.picker.uia_timeouts = self.picker.uia_timeouts.saturating_add(1);
        if self.picker.uia_timeouts >= UIA_TIMEOUT_TRIP {
            self.picker.uia_blocked_hwnd = Some(target);
            self.picker.uia_timeouts = 0;
        }
    }

    fn schedule_uia_retry(&mut self) {
        self.picker.uia_retry_at = Some(Instant::now() + UIA_RETRY_DELAY);
    }

    /// 发起一次异步 UIA 查询。只有目标窗口与上次熔断的窗口不同时才重新启用。
    pub(super) fn request_uia(&mut self, self_hwnd: HWND, pt: POINT) {
        if !self.picker.smart_selection.wants_sub_elements() {
            self.picker.uia_pending = None;
            self.picker.uia_retry_at = None;
            return;
        }
        let Some(target) = window_under_point(self_hwnd, pt) else {
            self.picker.uia_pending = None;
            self.picker.uia_retry_at = None;
            return;
        };
        if self.picker.uia_blocked_hwnd == Some(target) {
            self.picker.uia_pending = None;
            self.picker.uia_retry_at = None;
            return;
        }
        self.picker.uia_epoch = self.picker.uia_epoch.wrapping_add(1);
        // 排除覆盖层自身窗口（snow-shot selector 在顶层窗口快照里剔除它），
        // 并带上截图会话序号让 worker 在新一轮截图时刷新快照。
        let query = crate::uia::elements_at_point_async(
            self_hwnd,
            pt,
            self.picker.uia_epoch,
            self.picker.uia_session,
        );
        if query.failed_fast {
            // worker 线程不可用：不当作熔断，稍后自动重试。
            self.picker.uia_pending = None;
            self.schedule_uia_retry();
            return;
        }
        self.picker.uia_pending = Some(UiaPending {
            rx: query.rx,
            epoch: self.picker.uia_epoch,
            target,
            point: pt,
            started: Instant::now(),
        });
        self.picker.uia_retry_at = None;
    }

    /// 鼠标停在原处、上次查询失败 / 被丢弃时按间隔自动补发一次查询。
    /// 渲染帧驱动，受限流与熔断约束（3 次失败后该窗口不再重试）。
    pub(super) fn maybe_retry_uia(&mut self, window: &Window) {
        if self.picker.uia_pending.is_some() {
            return;
        }
        let Some(due) = self.picker.uia_retry_at else {
            return;
        };
        if Instant::now() < due {
            return;
        }
        self.picker.uia_retry_at = None;
        let hwnd = crate::platform::hwnd_of(window);
        let pt = POINT {
            x: (self.mouse.x + self.origin_x as f64) as i32,
            y: (self.mouse.y + self.origin_y as f64) as i32,
        };
        self.request_uia(hwnd, pt);
    }

    /// 非阻塞轮询 UIA 回执。只接受当前 epoch、当前 hover 点、当前目标窗口的
    /// 结果；超时、断开或过期的回执一律丢弃。连续失败达到阈值后熔断该窗口。
    pub(super) fn poll_uia_result(&mut self, window: &Window) {
        // 把借用收进局部作用域，回调里可以自由改写 self 的字段。
        let received = {
            let Some(pending) = self.picker.uia_pending.as_ref() else {
                return;
            };
            let info = (
                pending.epoch,
                pending.point,
                pending.started,
                pending.target,
            );
            (pending.rx.try_recv(), info)
        };
        let (recv, (epoch, point, started, target)) = received;
        match recv {
            Ok(reply) => {
                if reply.epoch != epoch {
                    // 鼠标已经移动，旧结果直接丢弃；pending 属于更新的 epoch。
                    return;
                }
                let now = POINT {
                    x: (self.mouse.x + self.origin_x as f64) as i32,
                    y: (self.mouse.y + self.origin_y as f64) as i32,
                };
                // 点漂移只跳过**这一帧**的显示，绝不清 pending：refinement 每
                // 32ms 一帧、持续 1500ms，清掉 pending 就等于把之后所有更丰富
                // 的帧全部丢弃——那是 vendored 之后元素仍然少的主因。
                let drifted = (now.x - point.x).abs() > UIA_POINT_TOLERANCE
                    || (now.y - point.y).abs() > UIA_POINT_TOLERANCE;
                let hwnd = crate::platform::hwnd_of(window);
                // HWND 可能关闭并被复用：只在窗口句柄**明确变化**时才丢弃。
                // 用 DWM 扩展边框判定的 window_under_point 与 selector 的
                // visible_window_rect 在边缘几像素上口径不同，不能据此整批丢弃。
                let target_gone = window_under_point(hwnd, now).is_some_and(|w| w != target);
                if drifted || target_gone {
                    // 收到帧本身就证明 worker 还活着：即使这一帧不显示，也要
                    // 推后超时计时，否则 refinement 持续 1500ms 期间用户的自然
                    // 移动会被误判为 400ms 超时，累积三次就熔断该窗口。
                    if reply.final_reply {
                        self.picker.uia_pending = None;
                        // 这一批结果对应旧点 / 旧窗口：稍后按当前点自动重查，
                        // 不必等鼠标再动一下。
                        self.schedule_uia_retry();
                    } else if let Some(pending) = self.picker.uia_pending.as_mut() {
                        pending.started = Instant::now();
                    }
                    return;
                }
                if !reply.ok {
                    // 查询或会话刷新失败：保留已经应用过的上一批好结果，只
                    // 在最终失败时计数并安排自动重试。
                    if reply.final_reply {
                        self.picker.uia_pending = None;
                        self.note_uia_timeout(target);
                        self.schedule_uia_retry();
                    } else if let Some(pending) = self.picker.uia_pending.as_mut() {
                        pending.started = Instant::now();
                    }
                    return;
                }
                self.picker.uia_retry_at = None;
                self.picker.uia_timeouts = 0;
                self.picker.uia_blocked_hwnd = None;
                let uia_rects: Vec<RECT> = reply.rects.into_iter().map(|el| el.rect).collect();
                self.picker.candidates = detect_candidates(
                    self.picker.smart_selection,
                    hwnd,
                    point,
                    self.origin_x,
                    self.origin_y,
                    self.freeze_size.0,
                    self.freeze_size.1,
                    &uia_rects,
                );
                // 缓存成功应用的矩形：后续鼠标小幅移动时继续复用，直到窗口
                // 切换或新一轮截图让它失效。request_uia 不碰这份缓存。
                // 关键：空结果绝不能建立缓存。首轮 foreground 在 provider 尚未
                // 就绪时可能返回空，若此时把 uia_last_target 设为 Some，
                // uia_cache_usable 会一直判为“缓存可用”，后续鼠标移动都不再
                // 发起查询——于是元素检测持续为空，只有重新截图清空缓存才恢复。
                if uia_rects.is_empty() {
                    self.picker.uia_last.clear();
                    self.picker.uia_last_target = None;
                } else {
                    self.picker.uia_last = uia_rects;
                    self.picker.uia_last_target = Some(target);
                }
                self.picker.uia_last_point = point;
                self.hover = crate::smart_selection::preview_rect(
                    self.picker.smart_selection,
                    &self.picker.candidates,
                    self.mouse,
                );
                if reply.final_reply {
                    // refinement 已结束，释放 pending；此间的每一帧都已应用。
                    self.picker.uia_pending = None;
                } else if let Some(pending) = self.picker.uia_pending.as_mut() {
                    // 每收到一帧就把超时计时推后，refinement 持续期间不算超时；
                    // 只有真正没有新帧到达（provider 卡死）才触发熔断计数。
                    pending.started = Instant::now();
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if started.elapsed() > crate::uia::UIA_QUERY_TIMEOUT {
                    self.picker.uia_pending = None;
                    self.note_uia_timeout(target);
                    self.schedule_uia_retry();
                }
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // 回执通道断开（worker 退出 / 请求被丢弃）也算一次失败，
                // 过去这里只清 pending，导致熔断计数永远到不了阈值。
                self.picker.uia_pending = None;
                self.note_uia_timeout(target);
                self.schedule_uia_retry();
            }
        }
    }
}

pub(super) fn detect_windows(self_hwnd: HWND, ox: i32, oy: i32) -> Vec<Rect> {
    let mut ctx = WinCtx {
        self_hwnd,
        ox,
        oy,
        rects: Vec::new(),
    };
    // SAFETY: `ctx` is a local that outlives the synchronous EnumWindows call; `enum_win`
    // casts lparam back to `*mut WinCtx` and is the only user of the pointer meanwhile.
    unsafe {
        let _ = EnumWindows(Some(enum_win), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.rects
}

/// Collects the smart-selection candidates under `pt`, in screen pixels then
/// shifted into the frozen image's coordinate space.
///
/// Two sources, matching snow-shot's split between whole windows and the panes
/// inside them:
///
/// * `Window` mode asks only for the top-level window at the point — a single
///   rect, no child enumeration.
/// * `WindowSubElement` adds the visible child HWNDs under the cursor (the way
///   snow-shot's `visible_child_window_rects` does, for classic Win32 apps) and
///   the UIA elements under it (for apps that paint panes inside one HWND).
///
/// Depth is assigned by rect containment: a pane inside another candidate is
/// one layer deeper. That puts the same scale on child HWNDs and UIA elements,
/// so the hover walk can order them without knowing where each came from.
#[allow(clippy::too_many_arguments)]
pub(super) fn detect_candidates(
    mode: crate::config::SmartSelectionMode,
    self_hwnd: HWND,
    pt: POINT,
    ox: i32,
    oy: i32,
    capture_w: u32,
    capture_h: u32,
    uia_rects: &[RECT],
) -> Vec<crate::smart_selection::Candidate> {
    use crate::smart_selection::{Candidate, candidates_for};
    if !mode.enabled() {
        return Vec::new();
    }
    // The top-level window under the point: the same z-ordered walk the
    // long-capture focus hand-off uses, so both features agree on what "the
    // window under the cursor" is.
    let Some(top) = window_under_point(self_hwnd, pt) else {
        return Vec::new();
    };
    let shift = |r: RECT| -> Rect {
        Rect::new(
            (r.left - ox) as f64,
            (r.top - oy) as f64,
            (r.right - r.left) as f64,
            (r.bottom - r.top) as f64,
        )
    };
    let mut rects: Vec<Rect> = Vec::new();
    if let Some(bounds) = real_window_rect(top) {
        rects.push(shift(bounds));
        if mode.wants_sub_elements() {
            // Two sources of sub-elements, mirroring snow-shot's split:
            // classic child HWNDs ...
            let mut ctx = ChildCtx {
                bounds,
                rects: Vec::new(),
            };
            // SAFETY: `ctx` is a local ChildCtx that outlives the synchronous EnumChildWindows
            // call; `enum_child_window_proc` is the only user of the pointer meanwhile.
            unsafe {
                let _ = EnumChildWindows(
                    Some(top),
                    Some(enum_child_window_proc),
                    LPARAM(&mut ctx as *mut _ as isize),
                );
            }
            rects.extend(ctx.rects.into_iter().map(shift));

            // ... and UIA elements for modern apps that paint their panes
            // inside a single HWND (WPF / Electron / Chromium). The query runs
            // on a dedicated STA worker; we only consume an already-returned
            // result here, so a hung provider can never stall the UI thread.
            rects.extend(uia_rects.iter().map(|r| shift(*r)));
        }
    }
    if rects.is_empty() {
        return Vec::new();
    }
    // Nesting gives depth: a rect contained by another is one layer deeper.
    let depths: Vec<u32> = rects
        .iter()
        .map(|r| {
            rects
                .iter()
                .filter(|o| o != &r && contains_rect(o, r))
                .count() as u32
        })
        .collect();
    let raw: Vec<Candidate> = rects
        .into_iter()
        .zip(depths)
        .map(|(rect, depth)| Candidate { rect, depth })
        .collect();
    // Deepest / smallest first, filter to the frozen image. Without this the
    // window rect — pushed first — would always win `.first()` and the picker
    // would never snap to a child pane.
    candidates_for(
        mode,
        raw,
        Rect::new(0.0, 0.0, capture_w as f64, capture_h as f64),
        MIN_CANDIDATE_EXTENT as f64,
    )
}

/// Whether `outer` fully contains `inner`.
fn contains_rect(outer: &Rect, inner: &Rect) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.right() >= inner.right()
        && outer.bottom() >= inner.bottom()
        && (outer.width > inner.width || outer.height > inner.height)
}

/// Top-level window under a screen point, skipping this overlay.
pub(super) fn window_under_point(self_hwnd: HWND, pt: POINT) -> Option<HWND> {
    struct Ctx {
        exclude: HWND,
        pt: POINT,
        found: HWND,
    }
    /// # Safety
    /// EnumWindows callback; called by the OS synchronously inside `window_under_point`
    /// with `lparam` = pointer to the `Ctx` local there, which is exclusively ours.
    unsafe extern "system" fn walk(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        // SAFETY: lparam is the `&mut Ctx` passed to EnumWindows below, alive and unaliased
        // for the whole enumeration; `hwnd` comes from the OS enumerator.
        unsafe {
            let ctx = &mut *(lparam.0 as *mut Ctx);
            if hwnd == ctx.exclude {
                return windows::core::BOOL(1);
            }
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
        exclude: self_hwnd,
        pt,
        found: HWND::default(),
    };
    // SAFETY: `ctx` is a local that outlives the synchronous EnumWindows call; `walk`
    // casts lparam back to `*mut Ctx` and is the only user of the pointer meanwhile.
    unsafe {
        let _ = EnumWindows(Some(walk), LPARAM(&mut ctx as *mut _ as isize));
    }
    if ctx.found.0.is_null() {
        None
    } else {
        Some(ctx.found)
    }
}

struct ChildCtx {
    bounds: RECT,
    rects: Vec<RECT>,
}

/// Collects one visible child window's rect, clipped to the parent window.
///
/// Mirrors snow-shot's `enum_child_window_proc`: enumerate *all* descendants,
/// not just the one under the cursor. Only invisible children, empty rects and
/// children that cover the whole parent are skipped — a child identical to its
/// parent adds no boundary and would duplicate the window rect. A sibling pane
/// on the other side of the window is still a legitimate snap boundary once the
/// user moves there, and enumerating it up front removes the per-pixel HWND
/// walk and makes classic Win32 apps expose as many candidates as snow-shot.
///
/// # Safety
/// EnumChildWindows callback; called by the OS synchronously inside `detect_candidates`
/// with `lparam` = pointer to a live, exclusively borrowed `ChildCtx`.
unsafe extern "system" fn enum_child_window_proc(
    hwnd: HWND,
    lparam: LPARAM,
) -> windows::core::BOOL {
    // SAFETY: lparam is the `&mut ChildCtx` passed by `detect_candidates`, alive for the
    // enumeration; `rect` is a valid &mut local and `hwnd` comes from the OS enumerator.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return windows::core::BOOL(1);
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return windows::core::BOOL(1);
        }
        let ctx = &mut *(lparam.0 as *mut ChildCtx);
        let clipped = RECT {
            left: rect.left.max(ctx.bounds.left),
            top: rect.top.max(ctx.bounds.top),
            right: rect.right.min(ctx.bounds.right),
            bottom: rect.bottom.min(ctx.bounds.bottom),
        };
        let non_empty = clipped.right - clipped.left > 5 && clipped.bottom - clipped.top > 5;
        let same_as_parent = clipped.left == ctx.bounds.left
            && clipped.top == ctx.bounds.top
            && clipped.right == ctx.bounds.right
            && clipped.bottom == ctx.bounds.bottom;
        // 不再要求 under_cursor：snow-shot 的 window.rs 枚举全部后代，
        // 兄弟窗口也是真实边界，交给上层按面积/深度排序即可。
        if non_empty && !same_as_parent {
            ctx.rects.push(clipped);
        }
        windows::core::BOOL(1)
    }
}

/// Frame bounds of a window a user could actually be looking at: visible, not
/// minimised, not a cloaked ghost (suspended UWP frames stay "visible" and
/// full-screen), not a passive tool window, not a sliver. Both the snap
/// detection and the long-capture focus hand-off need exactly this set.
pub(super) fn real_window_rect(hwnd: HWND) -> Option<RECT> {
    // SAFETY: FFI only; a stale HWND makes these calls fail, not UB. Out-buffers are &mut
    // locals whose sizes match the size passed (DWMWA_CLOAKED is a 4-byte BOOL/i32).
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut cloaked: i32 = 0;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        if cloaked != 0 {
            return None;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOOLWINDOW.0 != 0 && ex & WS_EX_NOACTIVATE.0 != 0 {
            return None;
        }
        let mut wr = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut wr as *mut _ as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
            && GetWindowRect(hwnd, &mut wr).is_err()
        {
            return None;
        }
        if wr.right - wr.left <= 5 || wr.bottom - wr.top <= 5 {
            return None;
        }
        Some(wr)
    }
}

/// # Safety
/// EnumWindows callback; called by the OS synchronously inside `detect_windows` with
/// `lparam` = pointer to the live, exclusively borrowed `WinCtx` local there.
unsafe extern "system" fn enum_win(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
    // SAFETY: lparam is the `&mut WinCtx` passed by `detect_windows`, alive and unaliased
    // for the whole enumeration; `hwnd` comes from the OS enumerator.
    unsafe {
        let ctx = &mut *(lparam.0 as *mut WinCtx);
        if hwnd == ctx.self_hwnd {
            return windows::core::BOOL(1);
        }
        let Some(wr) = real_window_rect(hwnd) else {
            return windows::core::BOOL(1);
        };
        ctx.rects.push(Rect::new(
            (wr.left - ctx.ox) as f64,
            (wr.top - ctx.oy) as f64,
            (wr.right - wr.left) as f64,
            (wr.bottom - wr.top) as f64,
        ));
        windows::core::BOOL(1)
    }
}

struct WinCtx {
    self_hwnd: HWND,
    ox: i32,
    oy: i32,
    rects: Vec<Rect>,
}

pub(super) fn hit_window(windows: &[Rect], p: Point) -> Option<Rect> {
    windows.iter().copied().find(|r| r.contains(p))
}

/// Outer HWND rect whose client area equals `desired` (screen coordinates).
/// GPUI PopUp `WM_NCCALCSIZE` insets would otherwise shift the freeze visual right.
pub(super) fn window_rect_for_client_area(hwnd: HWND, desired: RECT) -> RECT {
    let mut window = RECT::default();
    let mut client = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: FFI only; `window`, `client` and `origin` are valid &mut locals. A bad `hwnd`
    // makes the calls fail, and we fall back to `desired`.
    unsafe {
        if GetWindowRect(hwnd, &mut window).is_err()
            || GetClientRect(hwnd, &mut client).is_err()
            || !ClientToScreen(hwnd, &mut origin).as_bool()
        {
            return desired;
        }
    }
    apply_nc_borders(window, origin, client, desired)
}

fn apply_nc_borders(window: RECT, client_origin: POINT, client: RECT, desired: RECT) -> RECT {
    let left = client_origin.x - window.left;
    let top = client_origin.y - window.top;
    let right = window.right - (client_origin.x + client.right - client.left);
    let bottom = window.bottom - (client_origin.y + client.bottom - client.top);
    RECT {
        left: desired.left - left,
        top: desired.top - top,
        right: desired.right + right,
        bottom: desired.bottom + bottom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nc_insets_expand_window_so_client_matches_capture() {
        // Win11-style: 8px left/right/bottom, 1px top.
        let window = RECT {
            left: 100,
            top: 50,
            right: 100 + 1920 + 16,
            bottom: 50 + 1080 + 9,
        };
        let client_origin = POINT { x: 108, y: 51 };
        let client = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let desired = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let outer = apply_nc_borders(window, client_origin, client, desired);
        assert_eq!(outer.left, -8);
        assert_eq!(outer.top, -1);
        assert_eq!(outer.right, 1928);
        assert_eq!(outer.bottom, 1088);
    }

    #[test]
    fn zero_nc_insets_keep_window_on_capture_bounds() {
        let window = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        let client_origin = POINT { x: 0, y: 0 };
        let client = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        let desired = RECT {
            left: -1920,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let outer = apply_nc_borders(window, client_origin, client, desired);
        assert_eq!(outer.left, desired.left);
        assert_eq!(outer.top, desired.top);
        assert_eq!(outer.right, desired.right);
        assert_eq!(outer.bottom, desired.bottom);
    }

    // ---- 智能选区：UIA 缓存复用判定与按点重新验证 --------------------------

    fn pt(x: i32, y: i32) -> POINT {
        POINT { x, y }
    }

    fn hwnd(raw: usize) -> HWND {
        HWND(raw as *mut core::ffi::c_void)
    }

    #[test]
    fn uia_cache_reuse_within_tolerance_and_same_window() {
        let target = hwnd(0x1234);
        // snow-shot 对齐：refinement 持续 1500ms，容差放宽到 120px，
        // 容差内（含边界）且目标窗口不变时继续复用。
        assert!(uia_cache_usable(
            Some(target),
            Some(target),
            pt(100, 100),
            pt(220, 220)
        ));
        assert!(uia_cache_usable(
            Some(target),
            Some(target),
            pt(100, 100),
            pt(76, 76)
        ));
        // 超过 120px 后缓存失效，必须重新查询。
        assert!(!uia_cache_usable(
            Some(target),
            Some(target),
            pt(100, 100),
            pt(221, 100)
        ));
        assert!(!uia_cache_usable(
            Some(target),
            Some(target),
            pt(100, 100),
            pt(100, 221)
        ));
    }

    #[test]
    fn uia_cache_invalid_on_window_change_or_missing_last() {
        let a = hwnd(0x1234);
        let b = hwnd(0x5678);
        // HWND 变更（包括当前点找不到窗口）都不能复用旧缓存。
        assert!(!uia_cache_usable(
            Some(a),
            Some(b),
            pt(100, 100),
            pt(100, 100)
        ));
        assert!(!uia_cache_usable(Some(a), None, pt(100, 100), pt(100, 100)));
        // 从未成功应用过 UIA 结果，没有缓存可复用。
        assert!(!uia_cache_usable(None, Some(a), pt(100, 100), pt(100, 100)));
        assert!(!uia_cache_usable(None, None, pt(100, 100), pt(100, 100)));
    }

    #[test]
    fn filter_uia_for_point_keeps_only_rects_near_the_cursor() {
        let rect = |l, t, r, b| RECT {
            left: l,
            top: t,
            right: r,
            bottom: b,
        };
        let rects = [
            rect(100, 100, 200, 200), // 当前点 (150,150) 在内
            rect(300, 300, 400, 400), // 旧位置，远离当前点
            rect(140, 140, 160, 160), // 在内
            rect(158, 158, 200, 200), // 点在外 8px：pad=8 时保留，pad=0 时丢弃
        ];
        let kept = filter_uia_for_point(&rects, pt(150, 150), 8);
        assert_eq!(kept.len(), 3);
        assert!(kept.contains(&rect(100, 100, 200, 200)));
        assert!(kept.contains(&rect(140, 140, 160, 160)));
        assert!(kept.contains(&rect(158, 158, 200, 200)));
        assert!(!kept.contains(&rect(300, 300, 400, 400)));

        // pad=0 时按半开区间严格 contains：右/下边界不算在内。
        let strict = filter_uia_for_point(&rects, pt(150, 150), 0);
        assert_eq!(strict.len(), 2);
        assert!(!strict.contains(&rect(158, 158, 200, 200)));
        assert!(filter_uia_for_point(&rects, pt(200, 150), 0).is_empty());
    }
}
