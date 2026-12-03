//! GPUI freeze overlay: dim, marching ants, window snap, 15×15 magnifier.

pub(crate) mod annotate;
mod assets;
pub(crate) mod bubble;
mod chrome;
pub(crate) mod composite;
mod display;
pub(crate) mod editor;
mod input;
mod lifecycle;
mod long;
mod paint;
mod picker;
mod recognize;
pub(crate) mod text_raster;
pub(crate) mod theme;
pub(crate) mod toolbar;

pub use assets::AppAssets;
#[cfg(test)]
pub(crate) use assets::ToolbarAssets;

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    actions, canvas, div, fill, hsla, img, outline, point, prelude::*, px, rgb, rgba, size, white,
    App, BorderStyle, Bounds, BoxShadow, ContentMask, Context, CursorStyle, ElementInputHandler,
    Entity, EntityInputHandler, FocusHandle, Focusable, Hsla, ImageSource, InteractiveElement,
    KeyBinding, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathBuilder, Pixels, Point as GpuiPoint, RenderImage, SharedString, Subscription,
    UTF16Selection, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind,
    WindowOptions,
};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain1;
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CombineRgn, CreateRectRgn, DeleteObject, SetWindowRgn, RGN_DIFF,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect,
    IsIconic, IsWindow, IsWindowVisible, PostMessageW, SetForegroundWindow,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, GWL_EXSTYLE, HWND_TOPMOST, SWP_NOACTIVATE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, WDA_EXCLUDEFROMCAPTURE, WHEEL_DELTA,
    WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

use gpui_component::input::{Textarea, TextareaState};

use crate::capture::{crop_sdr_bgra, CapturedDesktop, Gpu, WgcLive};
use crate::error::Result;
use crate::geom::{
    hit_test, move_rect, physical_source_rect, resize_rect, Point, Rect, SelectionHitKind,
};
use crate::gpui_bridge::present_freeze_from_texture;
use crate::longcapture::Axis;
use crate::longworker::{
    Done, Job, LongWorker, Outcome, Poll, Rebase, ResultGate, StopReason, Verdict, FINISH_WAIT,
};
use crate::orb_stitcher::OrbStitcher;
use crate::overlay::annotate::{
    MaskCache, MosaicCache, MosaicTiles, SpotlightDimCache, SwatchesModel, TextDraft, TextLayer,
    ToolbarModel,
};
use crate::overlay::composite::{CoverageRun, ElementRuns};
use crate::overlay::editor::{Element, Session, Tool};
use crate::overlay::toolbar::PHASE1_ITEMS;
use crate::perf::PerfSession;
use crate::platform::WM_APP_READY_SENTINEL;
#[cfg(test)]
pub(crate) use chrome::toolbar_items_for;
use lifecycle::*;
pub(crate) use lifecycle::{bench_auto_hide_enabled, show_overlay, OverlayResult};
use long::{focus_window_under, set_long_passthrough, LongCaptureState};
use paint::*;
use picker::*;
use recognize::{missing_regions_warning, Panel};

actions!(
    overlay,
    [
        ConfirmSelection,
        CancelOverlay,
        UndoEdit,
        RedoEdit,
        CopyPickedColor,
        CycleColorFormat
    ]
);

/// Region overlay root view. Freeze is DComp visual 0; this paints UI visual 1.
pub struct OverlayView {
    pub selection: Rect,
    pub hover: Option<Rect>,
    pub mouse: Point,
    pub freeze_size: (u32, u32),
    focus_handle: FocusHandle,
    cap: Option<CapturedDesktop>,
    perf: Rc<RefCell<Option<PerfSession>>>,
    freeze_swap: Option<IDXGISwapChain1>,
    /// Device generation the attached freeze visual belongs to. `None` while
    /// there is no published visual (or after a reset dropped it).
    freeze_generation: Option<u64>,
    /// A post-reset rebuild task is already scheduled.
    recovering_gpu: bool,
    origin_x: i32,
    origin_y: i32,
    phase: Phase,
    down: bool,
    down_pt: Point,
    from_drag: bool,
    has_sel: bool,
    windows: Vec<Rect>,
    /// Smart-selection candidates for the point under the cursor: the finest
    /// boundary first, coarser ancestors behind it. Empty when the mode is
    /// disabled or the cursor is over dead space, which is exactly when a free
    /// drag must be allowed to start.
    candidates: Vec<crate::smart_selection::Candidate>,
    /// The mode this capture was opened with. Read once so flipping the setting
    /// cannot change the picker's behaviour underneath an open overlay.
    smart_selection: crate::config::SmartSelectionMode,
    /// Where the last candidate lookup happened, so a mouse move that stays on
    /// the same pixel does not re-enumerate every child window.
    candidates_at: Option<Point>,
    /// 正在进行的 UIA 查询；UIA 在专用 STA 线程上运行，这里只非阻塞轮询，
    /// 超时或 epoch 过期的回执一律丢弃，绝不等待跨进程 COM。
    uia_pending: Option<UiaPending>,
    /// 最近一次成功应用的 UIA 矩形。鼠标小幅移动时复用，避免每次换像素都把
    /// UIA 候选清空；新查询不会清它，只有窗口切换 / 新一轮截图才失效。
    uia_last: Vec<RECT>,
    /// `uia_last` 对应的目标窗口（顶层应用窗口，不是 overlay 自己）。
    uia_last_target: Option<HWND>,
    /// `uia_last` 对应的查询屏幕点，用于容差比较。
    uia_last_point: POINT,
    /// UIA 查询序号，用于丢弃鼠标移动后返回的过期结果。
    uia_epoch: u64,
    /// 截图会话序号。变化时 worker 刷新 snow-shot selector 的窗口快照。
    uia_session: u64,
    /// 连续超时次数；达到阈值后暂时禁用当前窗口的 UIA 候选（熔断）。
    uia_timeouts: u8,
    /// 被熔断的 UIA 提供程序所属顶层窗口；hover 移到别的窗口时解除。
    uia_blocked_hwnd: Option<HWND>,
    /// Monitor bounds in capture-relative coordinates, captured once per
    /// capture instead of enumerated every frame -- the overlay repaints at
    /// 60fps for the marching ants, and `active_monitor_rect` is called
    /// several times per frame.
    monitor_rects: Vec<Rect>,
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
    hit: SelectionHitKind,
    sel_at_press: Rect,
    start: Instant,
    visible: bool,
    mag: Option<(Vec<u8>, u32, u32, u32)>,
    /// Clamped (x, y) the last magnifier readback was taken at, so a mouse
    /// move that lands on the same source pixel skips the GPU round trip.
    /// (x, y, w, h) of the last magnifier readback; size is part of the key so
    /// a shrinking capture cannot be skipped by a stale hit.
    mag_origin: Option<(u32, u32, u32, u32)>,
    editor: Session,
    text_edit: Option<TextDraft>,
    /// 右键按下丢弃文字草稿后吞掉随后的松开，避免顺带取消整个截图。
    right_click: annotate::RightClickGate,
    /// Last mosaic readback, keyed by the elements that produced it. The overlay
    /// repaints every frame; without this each mosaic costs a GPU readback per frame.
    /// Shared via `Rc` so a cache hit does not clone a tiles Vec that can hold
    /// thousands of entries.
    mosaic_cache: MosaicCache,
    /// Coverage masks for the annotation elements, keyed by the exact element list.
    /// The overlay repaints every frame for the marching ants; rasterizing the
    /// strokes again only happens when the annotations actually change.
    mask_cache: MaskCache,
    /// Runs of the whole-image spotlight dim layer, keyed by the marks and the
    /// selection rect so the full-canvas mask is not rebuilt every frame.
    spotlight_cache: SpotlightDimCache,
    panel: Option<Panel>,
    /// OCR / 翻译结果的可选取文本状态；只读 Textarea 支持鼠标拖拽选一部分复制。
    /// placeholder 没有 window，无法创建 TextareaState，因此是 Option。
    panel_text: Option<Entity<TextareaState>>,
    /// 多显示器采集中缺失区域的可见告警。独立于 panel：panel 依赖 toolbar
    /// 几何，在选区完成前根本不会渲染，而采集失败发生在选区之前。
    capture_warning: Option<String>,
    /// Read when the overlay is shown, not per frame: the settings window can
    /// rewrite it while this view is alive, and the bar must not change shape
    /// underneath a capture the user is already working in.
    hidden_toolbar_items: Vec<String>,
    /// 工具栏 / 面板的位置策略，同 `hidden_toolbar_items` 开场读一次，避免
    /// Settings 在截屏途中改写配置让画面中途跳位。
    toolbar_position: crate::config::ToolbarPosition,
    panel_position: crate::config::PanelPosition,
    /// 「记住位置」策略使用的已存左上角（截屏逻辑像素，未乘缩放）。
    /// 为 `None` 时布局退回「跟随选区」。
    toolbar_remember_pos: Option<(f32, f32)>,
    panel_remember_pos: Option<(f32, f32)>,
    /// Copy-only capture: mouse-up on a fresh selection confirms immediately,
    /// skipping the toolbar — "框选后直接复制".
    copy_only: bool,
    /// 截屏显示开关：打开覆盖层时从配置读一次，整场截屏内保持不变，
    /// Settings 窗口在截屏途中改写配置也不会让画面中途变形。
    show_magnifier: bool,
    show_info_bar: bool,
    show_guides: bool,
    show_shortcut_hints: bool,
    /// Screen colour picker state: the colour under the magnifier crosshair and
    /// the format it is shown in. `C` copies it, `F` cycles the format. Ported
    /// from snow-shot's `ScreenshotColorPicker` controller/window pair.
    picked_color: Option<crate::colorpicker::Color>,
    color_format: crate::colorpicker::ColorFormat,
    last_color_notice: Option<SharedString>,
    /// The colour popup is open. Session state, not settings: the picker changes
    /// the colour of the next annotation, it does not rewrite the saved default.
    color_open: bool,
    /// The glyph outline-colour popup is open. Independent of `color_open`;
    /// opening either one always dismisses the other.
    outline_color_open: bool,
    /// Active scrolling-capture session, if any.
    long: Option<LongCaptureState>,
    /// Session counter: each start bumps it, so a stale poll task wakes up,
    /// sees its generation is gone, and exits instead of appending into a
    /// new session.
    long_seq: u64,
    /// OCR / 翻译序号：选区重画或新截图都会推进它，后台任务回执带旧序号时
    /// 直接丢弃，避免上一次截图的识别 / 翻译内容显示在新选区的面板里。
    result_seq: u64,
    /// 统一识别后台任务是否已发起。与 busy()（过程面板）分开：正常识别不
    /// 展示过程窗口，只在失败时弹面板；这个标志只防重复点击。
    recognition_in_flight: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Selecting,
    Active,
    /// Scrolling capture running: the bar is swapped for the long-capture
    /// bar, the selection is frozen, and the selection area is click-through.
    LongCapturing,
}

impl Render for OverlayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.maybe_recover_gpu(cx);
        // UIA 查询在专用 STA 线程上跑；这里只非阻塞取回结果，绝不在渲染帧里
        // 等待跨进程 COM（提供程序无响应时曾把截图窗口整条 UI 线程卡死）。
        if self.visible && self.phase == Phase::Selecting {
            self.poll_uia_result(window);
        }
        if self.visible {
            window.request_animation_frame();
        }
        // One magnifier readback per painted frame, not one per WM_MOUSEMOVE:
        // `refresh_magnifier_gpu` also short-circuits when the cursor has not
        // moved to a new source pixel since the last readback.
        // 放大镜关闭时连 GPU 回读一起省掉，不只是不画。
        if self.visible && self.phase == Phase::Selecting && self.show_magnifier {
            self.refresh_magnifier_gpu(cx);
        }
        let scale = window.scale_factor().max(0.01);
        // One pass per frame for the values every bar/popup placement reuses.
        let visible_items = self.visible_items();
        let toolbar_geom = self.toolbar_geom(scale);
        let active_monitor = self.active_monitor_rect();
        let shown = self.current_rect();
        let mouse = self.mouse;
        let mag = self.mag.clone();
        let phase = self.phase;
        let start = self.start;
        let has_sel = self.has_sel;
        // The one deep clone per frame: committed elements + held draft, shared
        // by the canvas paint and the text/badge layers via `Rc`.
        let marks: Rc<Vec<Element>> = Rc::new(self.editor.visible().cloned().collect());
        let masks = self.mark_masks(&marks);
        let dim = shown.and_then(|r| self.spotlight_dim_runs(r, &marks));
        let mosaic = self.mosaic_tiles(&marks, cx);
        let tool = self.editor.tool;
        // Registered from the canvas paint so the IME talks to this view while
        // a text draft is open; the handler is a no-op otherwise.
        let input = self
            .text_edit
            .is_some()
            .then(|| (self.focus_handle.clone(), cx.entity()));
        let cursor = match (phase, tool, self.text_edit.is_some()) {
            (_, _, true) => CursorStyle::IBeam,
            (Phase::Selecting, _, _) => CursorStyle::Crosshair,
            (Phase::Active, Tool::Select, _) => CursorStyle::Arrow,
            (Phase::Active, Tool::Text, _) => CursorStyle::IBeam,
            _ => CursorStyle::Crosshair,
        };
        let candidates = self.candidates.clone();
        let picked_color = self.picked_color;
        let color_format = self.color_format;
        let color_notice = self.last_color_notice.clone();
        let show_magnifier = self.show_magnifier;
        let show_guides = self.show_guides;
        let show_info_bar = self.show_info_bar;
        let show_shortcut_hints = self.show_shortcut_hints;
        // The canvas paint closure is `move`: give it its own `Rc` handle so the
        // original stays available for `text_layer` later in this same frame.
        let paint_marks = marks.clone();
        // 选中指示和尾巴控制点只在选择 / 气泡工具下出现（Snow Shot 同款）。
        let selected = self
            .editor
            .selected_id
            .filter(|_| matches!(self.editor.tool, Tool::Select | Tool::SpeechBubble));

        div()
            .id("overlay-root")
            .size_full()
            .key_context("Overlay")
            .track_focus(&self.focus_handle)
            .cursor(cursor)
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(Self::confirm_action))
            .on_action(cx.listener(Self::cancel_action))
            .on_action(cx.listener(Self::undo_action))
            .on_action(cx.listener(Self::redo_action))
            .on_action(cx.listener(Self::copy_picked_color))
            .on_action(cx.listener(Self::cycle_picked_color_format))
            // Everything visible hangs off `visible`, so the frame drawn on the way
            // out is empty. gpui's layer is a separate swap chain from the freeze
            // frame and keeps its last frame while the window is hidden; leaving the
            // finished overlay in it means the next capture shows those pixels until
            // the first repaint lands.
            .when(self.visible, |el| {
                el.child(
                    canvas(
                        move |_, _, _| (),
                        move |bounds, _, window, cx| {
                            if let Some((focus, entity)) = input {
                                window.handle_input(
                                    &focus,
                                    ElementInputHandler::new(bounds, entity),
                                    cx,
                                );
                            }
                            paint_overlay(
                                window,
                                bounds,
                                OverlayPaint {
                                    shown,
                                    mouse,
                                    mag,
                                    phase,
                                    start,
                                    has_sel,
                                    scale,
                                    marks: paint_marks.clone(),
                                    masks,
                                    dim,
                                    mosaic,
                                    candidates,
                                    show_magnifier,
                                    show_guides,
                                    selected,
                                },
                            );
                        },
                    )
                    .size_full(),
                )
                .when(show_info_bar, |el| {
                    el.child(coord_label(shown, mouse, phase, scale))
                        .child(color_picker_label(
                            picked_color,
                            color_format,
                            color_notice,
                            mouse,
                            phase,
                            scale,
                        ))
                })
                .when(show_shortcut_hints, |el| {
                    el.child(shortcut_hints_bar(phase))
                })
                .children(self.capture_warning_element())
                .children(self.toolbar_element(scale, cx, &visible_items, toolbar_geom))
                .children(self.props_element(scale, cx, toolbar_geom, active_monitor))
                .children(self.long_bar_element(scale, cx, active_monitor))
                .children(self.swatches_element(
                    scale,
                    cx,
                    &visible_items,
                    toolbar_geom,
                    active_monitor,
                ))
                .children(self.outline_color_swatches_element(
                    scale,
                    cx,
                    toolbar_geom,
                    active_monitor,
                ))
                .children(self.shape_popup_element(
                    scale,
                    cx,
                    &visible_items,
                    toolbar_geom,
                    active_monitor,
                ))
                .children(self.panel_element(scale, window, cx, toolbar_geom, active_monitor))
                .children(self.text_layer(scale, &marks))
            })
    }
}
