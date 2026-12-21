//! GPUI freeze overlay: dim, marching ants, window snap, 15×15 magnifier.

pub(crate) mod annotate;
pub(crate) mod annotation;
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
mod record_entry;
pub(crate) mod text_cache;
pub(crate) mod text_edit;
pub(crate) mod text_outline;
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
    App, BorderStyle, Bounds, BoxShadow, ContentMask, Context, CursorStyle, ElementInputHandler,
    Entity, EntityInputHandler, FocusHandle, Focusable, Hsla, ImageSource, InteractiveElement,
    KeyBinding, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathBuilder, Pixels, Point as GpuiPoint, RenderImage, SharedString, Subscription,
    UTF16Selection, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind,
    WindowOptions, actions, canvas, div, fill, hsla, img, outline, point, prelude::*, px, rgb,
    rgba, size, white,
};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain1;
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CombineRgn, CreateRectRgn, DeleteObject, RGN_DIFF, SetWindowRgn,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GWL_EXSTYLE, GetClientRect, GetCursorPos, GetWindowLongPtrW,
    GetWindowRect, HWND_TOPMOST, IsIconic, IsWindow, IsWindowVisible, PostMessageW, SW_HIDE,
    SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SetForegroundWindow,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WHEEL_DELTA,
    WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

use gpui_component::input::{Textarea, TextareaState};

use crate::capture::{CapturedDesktop, Gpu, WgcLive, crop_sdr_bgra};
use crate::error::Result;
use crate::geom::{
    Point, Rect, SelectionHitKind, hit_test, move_rect, physical_source_rect, resize_rect,
};
use crate::gpui_bridge::present_freeze_from_texture;
use crate::longcapture::Axis;
use crate::longworker::{
    Done, FINISH_WAIT, Job, LongWorker, Outcome, Poll, Rebase, ResultGate, StopReason, Verdict,
};
use crate::orb_stitcher::OrbStitcher;
use crate::overlay::editor::{Element, Session, Tool};
use crate::overlay::toolbar::PHASE1_ITEMS;
use crate::perf::PerfSession;
use crate::platform::WM_APP_READY_SENTINEL;
use annotation::{AnnotationPreview, AnnotationState};
#[cfg(test)]
pub(crate) use chrome::toolbar_items_for;
use display::DisplayState;
use input::PressState;
use lifecycle::*;
pub(crate) use lifecycle::{OverlayResult, bench_auto_hide_enabled, show_overlay};
use long::{LongCaptureState, set_long_passthrough};
use paint::*;
use picker::*;
use recognize::{RecognitionState, missing_regions_warning};
pub(crate) use record_entry::set_next_record_mode;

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
    /// Freeze swap chain, GPU-reset recovery and display (DPI / hotplug) resync.
    display: DisplayState,
    origin_x: i32,
    origin_y: i32,
    phase: Phase,
    /// Pointer press / drag bookkeeping for the selection and canvas.
    press: PressState,
    has_sel: bool,
    /// Window snapping / smart-selection candidates and the UIA query cache.
    picker: PickerState,
    start: Instant,
    visible: bool,
    /// Magnifier readback and the screen colour picker under its crosshair.
    magnifier: MagnifierState,
    /// Annotation session, text draft, colour popups and paint caches; the
    /// same state the pin editor holds (see `annotation::AnnotationState`).
    ann: AnnotationState,
    /// OCR / translate / barcode result panel and its in-flight bookkeeping.
    recog: RecognitionState,
    /// Settings snapshot read once when the overlay opens (toolbar layout, display toggles, copy-only).
    opts: CaptureOptions,
    /// Active scrolling-capture session, if any.
    long: Option<LongCaptureState>,
    /// Session counter: each start bumps it, so a stale poll task wakes up,
    /// sees its generation is gone, and exits instead of appending into a
    /// new session.
    long_seq: u64,
}

/// Route a long-capture double-click detected by the low-level mouse hook into
/// the live overlay view's finish path. The selection is click-through, so the
/// overlay never receives that gesture as a normal mouse event.
pub(crate) fn finish_long_capture_from_gesture(cx: &mut App) {
    if let Some(handle) = OVERLAY_WINDOW.with(|s| *s.borrow()) {
        let _ = handle.update(cx, |view, window, cx| {
            if view.visible && view.phase == Phase::LongCapturing {
                view.finish_long_capture(window, cx);
            }
        });
    }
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
            self.maybe_retry_uia(window);
        }
        if self.visible {
            window.request_animation_frame();
        }
        // One magnifier readback per painted frame, not one per WM_MOUSEMOVE:
        // `refresh_magnifier_gpu` also short-circuits when the cursor has not
        // moved to a new source pixel since the last readback.
        // 放大镜关闭时连 GPU 回读一起省掉，不只是不画。
        if self.visible && self.phase == Phase::Selecting && self.opts.show_magnifier {
            self.refresh_magnifier_gpu(cx);
        }
        let scale = window.scale_factor().max(0.01);
        // One pass per frame for the values every bar/popup placement reuses.
        let visible_items = self.visible_items();
        let toolbar_geom = self.toolbar_geom(scale);
        let active_monitor = self.active_monitor_rect();
        let shown = self.current_rect();
        let mouse = self.mouse;
        let mag = self.magnifier.mag.clone();
        let phase = self.phase;
        let start = self.start;
        let has_sel = self.has_sel;
        // Annotations are clipped to the selection, so that is where the
        // bubble "+" handle must stay visible (`bubble::add_tail_anchor`); the
        // next press hit-tests against the same rect.
        self.ann.session.view = shown;
        // The shared preview pipeline (`AnnotationState::preview`): spotlight
        // dims the shown selection, mosaic reads back the frozen capture.
        let cap = self.cap.as_ref();
        let preview = self.ann.preview(
            shown,
            cap.map(|cap| (cap.width, cap.height)),
            |x, y, w, h| {
                let cap = cap?;
                cx.with_gpu_context(|_d, ctx| crop_sdr_bgra(cap, ctx, x, y, w, h))?
                    .ok()
            },
        );
        // The one deep clone per frame (committed elements + held draft) lives
        // in `preview.marks`; the text/badge layers share it via `Rc`.
        let marks = preview.marks.clone();
        // Registered from the canvas paint so the IME talks to this view while
        // a text draft is open; the handler is a no-op otherwise.
        let input = self
            .ann
            .text
            .is_some()
            .then(|| (self.focus_handle.clone(), cx.entity()));
        // While annotating the cursor follows the shared rule (`AnnotationState::
        // cursor`); a text draft keeps the I-beam in every phase.
        let cursor = match phase {
            Phase::Active => self.ann.cursor(),
            _ if self.ann.text.is_some() => CursorStyle::IBeam,
            _ => CursorStyle::Crosshair,
        };
        let candidates = self.picker.candidates.clone();
        let picked_color = self.magnifier.picked_color;
        let color_format = self.magnifier.color_format;
        let color_notice = self.magnifier.last_color_notice.clone();
        let show_magnifier = self.opts.show_magnifier;
        let show_guides = self.opts.show_guides;
        let show_info_bar = self.opts.show_info_bar;
        let show_shortcut_hints = self.opts.show_shortcut_hints;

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
                                    preview,
                                    candidates,
                                    show_magnifier,
                                    show_guides,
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
                .children(self.text_style_popup_element(scale, cx, toolbar_geom, active_monitor))
                .children(self.panel_element(scale, window, cx, toolbar_geom, active_monitor))
                .children(self.text_layer(scale, &marks))
            })
    }
}
