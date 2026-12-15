//! UI Automation / MSAA sub-element discovery for the region picker.
//!
//! Thin async adapter over the vendored `snow-ui-selector` crate — the exact
//! backend snow-shot uses. Two dedicated threads mirror snow-shot's C FFI
//! service layout:
//!
//! * a **query worker** owns an `ElementRegionService`, refreshes its window
//!   snapshot once per capture session, and answers a 168ms foreground pass;
//! * a **refinement worker** builds its own service from the published snapshot
//!   and runs the 1500ms progressive query that exposes the full tree of lazy
//!   providers (Chromium / Edge). A cursor move replaces the pending refine
//!   point (snow-shot's `RefinementQueue::replace`) but never cancels a query
//!   in flight — only a session change invalidates refinement.
//!
//! Replies travel on an 8-slot channel so one slow UI frame cannot drop the
//! final frame.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use snow_ui_selector::{
    AccessibilityBackend, ElementRegionService, HitTestMode, Point as SelectorPoint, QueryControl,
    WindowSnapshot,
};
use windows::Win32::Foundation::{HWND, POINT, RECT};

/// UI 侧等待一次 UIA 查询首帧的上限；超时即丢弃结果，UI 线程从不为 COM 阻塞。
pub const UIA_QUERY_TIMEOUT: Duration = Duration::from_millis(400);
const WORKER_IDLE_TICK: Duration = Duration::from_millis(50);
/// 回执通道容量。refinement 每 32ms 一帧，UI 掉一帧也不能丢最终帧。
const REPLY_CAPACITY: usize = 8;

/// One UIA element rect.
#[derive(Clone, Copy)]
pub struct ElementRect {
    pub rect: RECT,
}

/// 一次异步查询的回执。`final_reply` 标记 refinement 阶段的最后一帧；
/// `ok` 为 false 表示查询/服务刷新失败（区别于正常返回空路径），UI 据此重试。
pub struct UiaReply {
    pub epoch: u64,
    pub rects: Vec<ElementRect>,
    pub final_reply: bool,
    pub ok: bool,
}

/// 异步查询句柄：`failed_fast` 表示请求没能入队（工作线程不可用）。
pub struct UiaQuery {
    pub rx: Receiver<UiaReply>,
    pub failed_fast: bool,
}

/// 投递给 query worker 的请求。
struct UiaRequest {
    /// 覆盖层自身 HWND（按 usize 传，避免裸指针跨线程）。必须从 UIA 窗口
    /// 快照里排除，否则查询命中的是最顶层、盖住全屏的覆盖层自己。
    excluded: usize,
    pt: POINT,
    epoch: u64,
    session: u64,
    reply: SyncSender<UiaReply>,
}

/// Snapshot + generation. The query worker publishes; the refinement worker
/// rebuilds its service only when the generation changes.
struct SnapshotSlot {
    generation: u64,
    snapshot: Option<WindowSnapshot>,
}

static SNAPSHOT: OnceLock<Mutex<SnapshotSlot>> = OnceLock::new();

fn snapshot_slot() -> &'static Mutex<SnapshotSlot> {
    SNAPSHOT.get_or_init(|| {
        Mutex::new(SnapshotSlot {
            generation: 0,
            snapshot: None,
        })
    })
}

/// Pending refine command. A cursor move replaces it (snow-shot semantics);
/// the worker picks up the newest one at its next command boundary.
struct RefineCommand {
    pt: POINT,
    epoch: u64,
    session: u64,
    reply: SyncSender<UiaReply>,
}

static REFINE_PENDING: OnceLock<Mutex<Option<RefineCommand>>> = OnceLock::new();

fn refine_pending() -> &'static Mutex<Option<RefineCommand>> {
    REFINE_PENDING.get_or_init(|| Mutex::new(None))
}

static WORKER_TX: OnceLock<Mutex<Option<Sender<UiaRequest>>>> = OnceLock::new();
static WAKE_TX: OnceLock<Mutex<Option<SyncSender<()>>>> = OnceLock::new();

fn worker_tx() -> Option<Sender<UiaRequest>> {
    let slot = WORKER_TX.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(tx) = guard.as_ref() {
        return Some(tx.clone());
    }
    // 无界队列不会把最新请求以 Full 丢掉；worker 每轮取最新一条、丢弃积压的
    // 旧坐标请求（epoch 已过期，UI 也只保留最新 pending），旧请求不会拖慢响应。
    let (tx, rx) = mpsc::channel::<UiaRequest>();
    thread::Builder::new()
        .name("fastpin-uia-query".to_string())
        .spawn(move || run_query_worker(rx))
        .ok()?;
    *guard = Some(tx.clone());
    Some(tx)
}

fn wake_tx() -> Option<SyncSender<()>> {
    let slot = WAKE_TX.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(tx) = guard.as_ref() {
        return Some(tx.clone());
    }
    let (tx, rx) = mpsc::sync_channel::<()>(1);
    // OnceLock initialises this lazily, so both workers start exactly once.
    thread::Builder::new()
        .name("fastpin-uia-refine".to_string())
        .spawn(move || run_refine_worker(rx))
        .ok()?;
    *guard = Some(tx.clone());
    Some(tx)
}

/// Converts a snow-shot hit path (deepest → window) into FastPin's rect list.
fn convert_path(path: Vec<snow_ui_selector::ElementRect>) -> Vec<ElementRect> {
    path.into_iter()
        .map(|r| ElementRect {
            rect: RECT {
                left: r.left(),
                top: r.top(),
                right: r.right(),
                bottom: r.bottom(),
            },
        })
        .collect()
}

fn query_point(pt: POINT) -> SelectorPoint {
    SelectorPoint {
        x: pt.x,
        y: pt.y,
        display_id: 0,
        window_id: None,
    }
}

/// Foreground worker: snapshot lifecycle + 168ms pass.
fn run_query_worker(rx: Receiver<UiaRequest>) {
    let mut service: Option<ElementRegionService> = None;
    let mut service_session: u64 = u64::MAX;
    let mut service_excluded: usize = usize::MAX;
    loop {
        let mut req = match rx.recv_timeout(WORKER_IDLE_TICK) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // 只保留最新鼠标位置：积压的旧请求坐标已过期（UI 也只保留最新
        // pending），丢掉 sender 即可；这样快速移动时 worker 不会被旧查询
        // 拖慢，最新位置也能立即进入队列而不是被 Full 丢弃。
        while let Ok(newer) = rx.try_recv() {
            req = newer;
        }
        let excluded = [req.excluded];
        let mut snapshot_dirty = false;
        if service.is_none() {
            match ElementRegionService::with_backend_and_displays(
                AccessibilityBackend::Uia,
                &excluded,
                None,
            ) {
                Ok(svc) => {
                    service = Some(svc);
                    service_session = req.session;
                    service_excluded = req.excluded;
                    snapshot_dirty = true;
                }
                Err(_) => {
                    let _ = req.reply.try_send(UiaReply {
                        epoch: req.epoch,
                        rects: Vec::new(),
                        final_reply: true,
                        ok: false,
                    });
                    continue;
                }
            }
        } else if service_session != req.session || service_excluded != req.excluded {
            // Only advance on success so a transient COM error is retried.
            let refreshed = service
                .as_mut()
                .is_some_and(|svc| svc.refresh_excluding_ids(&excluded).is_ok());
            if refreshed {
                service_session = req.session;
                service_excluded = req.excluded;
                snapshot_dirty = true;
            } else {
                // 明确回一帧失败，别静默丢请求：UI 看到 Disconnected 会计入
                // 超时熔断，而且鼠标停住时不会自动再发起查询。
                let _ = req.reply.try_send(UiaReply {
                    epoch: req.epoch,
                    rects: Vec::new(),
                    final_reply: true,
                    ok: false,
                });
                continue;
            }
        }
        let Some(svc) = service.as_mut() else {
            continue;
        };

        // 快照只在创建 / 会话刷新后变化，此时才换 generation；每次查询都
        // 递增会让 refine worker 反复重建服务并取消正在进行的 refinement。
        if snapshot_dirty && let Some(snapshot) = svc.window_snapshot() {
            let mut slot = snapshot_slot().lock().unwrap_or_else(|p| p.into_inner());
            slot.generation = slot.generation.wrapping_add(1);
            slot.snapshot = Some(snapshot);
        }

        let result = svc.query(
            query_point(req.pt),
            HitTestMode::UiElement,
            &QueryControl::foreground(),
            &mut |_| {},
        );
        let (rects, ok) = match result {
            Ok(r) => (r.path.map(convert_path).unwrap_or_default(), true),
            Err(_) => (Vec::new(), false),
        };
        // A failed send never skips query submission: refinement still runs.
        let _ = req.reply.try_send(UiaReply {
            epoch: req.epoch,
            rects,
            final_reply: false,
            ok,
        });

        let mut pending = refine_pending().lock().unwrap_or_else(|p| p.into_inner());
        let replaced = pending.replace(RefineCommand {
            pt: req.pt,
            epoch: req.epoch,
            session: req.session,
            reply: req.reply.clone(),
        });
        // A replaced command's receiver may be stale; dropping it is enough.
        drop(replaced);
        drop(pending);
        if let Some(wake) = wake_tx() {
            let _ = wake.try_send(());
        }
    }
}

/// Refinement worker: separate service from the immutable snapshot.
fn run_refine_worker(rx: Receiver<()>) {
    let mut service: Option<ElementRegionService> = None;
    let mut service_key: Option<(u64, u64)> = None;
    while rx.recv().is_ok() {
        // Drain commands, keeping only the newest cursor point (replace).
        let cmd = {
            let mut pending = refine_pending().lock().unwrap_or_else(|p| p.into_inner());
            pending.take()
        };
        let Some(cmd) = cmd else { continue };

        let (generation, snapshot) = {
            let slot = snapshot_slot().lock().unwrap_or_else(|p| p.into_inner());
            (slot.generation, slot.snapshot.clone())
        };
        let key = (cmd.session, generation);
        if service_key != Some(key) {
            service = snapshot
                .as_ref()
                .and_then(|s| ElementRegionService::from_snapshot(s).ok());
            service_key = Some(key);
        }
        let Some(svc) = service.as_mut() else {
            let _ = cmd.reply.try_send(UiaReply {
                epoch: cmd.epoch,
                rects: Vec::new(),
                final_reply: true,
                ok: false,
            });
            continue;
        };

        // snow-shot semantics: cancel only on refresh/session change, never
        // on a cursor move. Capturing `key` keeps the check constant-time.
        let cancelled = || {
            let slot = snapshot_slot().lock().unwrap_or_else(|p| p.into_inner());
            slot.generation != generation || slot.snapshot.is_none()
        };
        let result = svc.query(
            query_point(cmd.pt),
            HitTestMode::UiElement,
            &QueryControl::refinement(&cancelled),
            &mut |path| {
                let _ = cmd.reply.try_send(UiaReply {
                    epoch: cmd.epoch,
                    rects: convert_path(path.to_vec()),
                    final_reply: false,
                    ok: true,
                });
            },
        );
        let (rects, ok) = match result {
            Ok(r) => (r.path.map(convert_path).unwrap_or_default(), true),
            Err(_) => (Vec::new(), false),
        };
        let _ = cmd.reply.try_send(UiaReply {
            epoch: cmd.epoch,
            rects,
            final_reply: true,
            ok,
        });
    }
}

/// 在专用线程上发起一次查询，立即返回，绝不等待 COM。
pub fn elements_at_point_async(excluded: HWND, pt: POINT, epoch: u64, session: u64) -> UiaQuery {
    let excluded = excluded.0 as usize;
    let mut attempt = 0;
    loop {
        let (reply_tx, reply_rx) = mpsc::sync_channel(REPLY_CAPACITY);
        let request = UiaRequest {
            excluded,
            pt,
            epoch,
            session,
            reply: reply_tx,
        };
        let Some(tx) = worker_tx() else {
            return UiaQuery {
                rx: reply_rx,
                failed_fast: true,
            };
        };
        match tx.send(request) {
            Ok(()) => {
                return UiaQuery {
                    rx: reply_rx,
                    failed_fast: false,
                };
            }
            Err(_) => {
                if attempt >= 1 {
                    return UiaQuery {
                        rx: reply_rx,
                        failed_fast: true,
                    };
                }
                attempt += 1;
                if let Some(slot) = WORKER_TX.get() {
                    *slot.lock().unwrap_or_else(|p| p.into_inner()) = None;
                }
            }
        }
    }
}
