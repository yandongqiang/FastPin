//! 录屏的界面：悬浮控制条（gpui，UI 线程）与录制框（四条 Win32 细窗）。
//!
//! 两者都设 `WDA_EXCLUDEFROMCAPTURE`（Win10 2004+），gfxcapture / ddagrab 录不到它们。
//! 录制框画在区域**外侧**，就算排除失效也不会进画面。
//! 倒计时、组件下载提示、结果卡片都在控制条这一个窗口里，按会话快照切换内容。

use std::cell::RefCell;
use std::time::{Duration, Instant};

use gpui::{
    App, AsyncApp, Bounds, Context, FocusHandle, Focusable, KeyDownEvent, MouseButton,
    Point as GpuiPoint, Render, SharedString, Window, WindowBackgroundAppearance, WindowBounds,
    WindowHandle, WindowKind, WindowOptions, div, prelude::*, px, size,
};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::CreateSolidBrush;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GetWindowLongPtrW, HWND_TOPMOST,
    RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow, WDA_EXCLUDEFROMCAPTURE,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_POPUP,
};
use windows::core::w;

use super::clock::{format_duration, format_size};
use super::cmdline::PxRect;
use super::{Phase, Snapshot};
use crate::overlay::theme;
use crate::pin_snap::IRect;
use crate::settings::widgets;

/// 控制条逻辑尺寸。
const BAR_W: f32 = 560.0;
const BAR_H: f32 = 66.0;
const GAP: f64 = 8.0;
const TICK: Duration = Duration::from_millis(200);
/// 结果卡片自动关闭。
const DONE_LINGER: Duration = Duration::from_secs(12);
const CANCEL_LINGER: Duration = Duration::from_millis(300);
/// 「丢弃」要在这段时间里点第二次才生效。
const DISCARD_ARM: Duration = Duration::from_secs(3);

thread_local! {
    static BAR: RefCell<Option<WindowHandle<ControlBar>>> = const { RefCell::new(None) };
    static FRAME: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

pub(super) struct ControlBar {
    focus: FocusHandle,
    discard_armed: Option<Instant>,
    terminal_since: Option<Instant>,
    after_stop_done: bool,
    copied: bool,
    area: PxRect,
}

impl Focusable for ControlBar {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn hwnd_raw(h: HWND) -> isize {
    h.0 as isize
}

/// 打开控制条（和录制框）。UI 线程。
pub(super) fn open(cx: &mut App, area: PxRect, show_frame: bool) {
    close(cx);
    let bounds = Bounds {
        origin: GpuiPoint::new(px(area.x as f32), px(area.bottom() as f32)),
        size: size(px(BAR_W), px(BAR_H)),
    };
    let opened = cx.open_window_sync(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: true,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        |_, cx| {
            cx.new(|cx| ControlBar {
                focus: cx.focus_handle(),
                discard_armed: None,
                terminal_since: None,
                after_stop_done: false,
                copied: false,
                area,
            })
        },
    );
    let handle = match opened {
        Ok(h) => h,
        Err(e) => {
            crate::perf::log_app(&format!("record: control bar failed: {e}"));
            return;
        }
    };
    let _ = handle.update(cx, |view, window, cx| {
        window.focus(&view.focus, cx);
        window.on_window_should_close(cx, |_, _| {
            // 系统关闭（Alt+F4）等于取消 / 停止。
            super::stop_or_cancel();
            true
        });
        let hwnd = crate::platform::hwnd_of(window);
        let scale = window.scale_factor().max(0.01) as f64;
        place_bar(hwnd, area, scale);
        view.start_poll(cx);
    });
    BAR.with(|b| *b.borrow_mut() = Some(handle));
    if show_frame {
        open_frame(area);
    }
}

/// 关掉控制条和录制框；终态的会话一并清除。UI 线程。
pub(super) fn close(cx: &mut App) {
    if let Some(h) = BAR.with(|b| b.borrow_mut().take()) {
        let _ = h.update(cx, |_, window, _| window.remove_window());
    }
    close_frame();
    super::clear_if_terminal();
}

/// 放在区域下方；放不下就上方；再不行贴区域内底部。水平居中、夹在显示器内。
fn place_bar(hwnd: HWND, area: PxRect, scale: f64) {
    let w = (BAR_W as f64 * scale).round() as i32;
    let h = (BAR_H as f64 * scale).round() as i32;
    let gap = (GAP * scale).round() as i32;
    let mons: Vec<PxRect> = crate::capture::enumerate_monitors()
        .unwrap_or_default()
        .iter()
        .map(|m| PxRect {
            x: m.x,
            y: m.y,
            w: m.w,
            h: m.h,
        })
        .collect();
    let mon = super::cmdline::pick_monitor(&mons, area)
        .map(|i| mons[i])
        .unwrap_or(area);
    let (x, y) = bar_position(area, mon, w, h, gap);
    // SAFETY: `hwnd` is the control bar just opened on this (UI) thread; only its
    // ex-style word, z-order/position and display affinity are changed.
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW.0 as isize);
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    }
    let outer = crate::pin::window_rect_for_client_area(hwnd, IRect::from_origin_size(x, y, w, h));
    // SAFETY: as above; plain integers only.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            outer.left,
            outer.top,
            outer.width(),
            outer.height(),
            SWP_SHOWWINDOW,
        );
    }
}

/// 纯计算：控制条左上角（物理像素）。
pub(super) fn bar_position(area: PxRect, mon: PxRect, w: i32, h: i32, gap: i32) -> (i32, i32) {
    let x = (area.x + (area.w - w) / 2).clamp(mon.x, (mon.right() - w).max(mon.x));
    let y = if area.bottom() + gap + h <= mon.bottom() {
        area.bottom() + gap
    } else if area.y - gap - h >= mon.y {
        area.y - gap - h
    } else {
        (area.bottom() - gap - h).max(mon.y)
    };
    (x, y)
}

// ---- 录制框 ------------------------------------------------------------------

unsafe extern "system" fn frame_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: forwards the unmodified OS-supplied arguments to the default procedure.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn frame_class() -> windows::core::PCWSTR {
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    let name = w!("FastPinRecordFrame");
    REGISTERED.call_once(|| {
        // SAFETY: registers a class with a static name, our own module handle and a
        // solid brush that lives for the process (classes are never unregistered).
        unsafe {
            let module = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(frame_proc),
                hInstance: module.into(),
                lpszClassName: name,
                hbrBackground: CreateSolidBrush(COLORREF(frame_colorref())),
                ..Default::default()
            };
            RegisterClassW(&wc);
        }
    });
    name
}

/// 主题强调色的 COLORREF（0x00BBGGRR）。
fn frame_colorref() -> u32 {
    let c: gpui::Rgba = theme::danger().into();
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    b(c.r) | (b(c.g) << 8) | (b(c.b) << 16)
}

/// 区域外侧一圈的四条矩形（物理像素）。
pub(super) fn frame_strips(area: PxRect, t: i32) -> [PxRect; 4] {
    [
        PxRect {
            x: area.x - t,
            y: area.y - t,
            w: area.w + 2 * t,
            h: t,
        },
        PxRect {
            x: area.x - t,
            y: area.bottom(),
            w: area.w + 2 * t,
            h: t,
        },
        PxRect {
            x: area.x - t,
            y: area.y,
            w: t,
            h: area.h,
        },
        PxRect {
            x: area.right(),
            y: area.y,
            w: t,
            h: area.h,
        },
    ]
}

fn open_frame(area: PxRect) {
    close_frame();
    let class = frame_class();
    let mut made = Vec::new();
    for r in frame_strips(area, 2) {
        // SAFETY: creates a top-level popup of our registered class on the UI thread;
        // the handle is stored in FRAME and destroyed by `close_frame`. Layered +
        // transparent makes it click-through; affinity keeps it out of the capture.
        unsafe {
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST
                    | WS_EX_NOACTIVATE,
                class,
                w!(""),
                WS_POPUP,
                r.x,
                r.y,
                r.w,
                r.h,
                None,
                None,
                None,
                None,
            ) else {
                continue;
            };
            let _ = windows::Win32::UI::WindowsAndMessaging::SetLayeredWindowAttributes(
                hwnd,
                COLORREF(0),
                230,
                windows::Win32::UI::WindowsAndMessaging::LWA_ALPHA,
            );
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                r.x,
                r.y,
                r.w,
                r.h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            made.push(hwnd_raw(hwnd));
        }
    }
    FRAME.with(|f| *f.borrow_mut() = made);
}

fn show_frame(visible: bool) {
    FRAME.with(|f| {
        for &h in f.borrow().iter() {
            // SAFETY: `h` is a frame window created by `open_frame` on this thread and
            // not yet destroyed.
            unsafe {
                let _ = ShowWindow(
                    HWND(h as *mut std::ffi::c_void),
                    if visible { SW_SHOWNOACTIVATE } else { SW_HIDE },
                );
            }
        }
    });
}

fn close_frame() {
    FRAME.with(|f| {
        for h in f.borrow_mut().drain(..) {
            // SAFETY: `h` is a frame window created by `open_frame` on this thread; it
            // is removed from FRAME before being destroyed, so it is destroyed once.
            unsafe {
                let _ = DestroyWindow(HWND(h as *mut std::ffi::c_void));
            }
        }
    });
}

// ---- 控制条视图 --------------------------------------------------------------

impl ControlBar {
    fn start_poll(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(TICK).await;
                let close_now = this
                    .update(cx, |view, cx| {
                        cx.notify();
                        view.tick()
                    })
                    .unwrap_or(true);
                if close_now {
                    cx.update(close);
                    break;
                }
            }
        })
        .detach();
    }

    /// 每 200 ms：录制框显隐、停止后的动作、结果卡片自动关闭。返回是否该关窗。
    fn tick(&mut self) -> bool {
        let Some(snap) = super::snapshot() else {
            return true;
        };
        show_frame(matches!(
            snap.phase,
            Phase::Countdown { .. } | Phase::Starting | Phase::Recording | Phase::Paused
        ));
        if self
            .discard_armed
            .is_some_and(|t| t.elapsed() > DISCARD_ARM)
        {
            self.discard_armed = None;
        }
        if !snap.phase.terminal() {
            return false;
        }
        let since = *self.terminal_since.get_or_insert_with(Instant::now);
        match &snap.phase {
            Phase::Cancelled => since.elapsed() >= CANCEL_LINGER,
            Phase::Done { path, .. } => {
                if !self.after_stop_done {
                    self.after_stop_done = true;
                    let keep = super::after_stop(path);
                    if crate::config::get().record.after_stop == "copyFile" {
                        self.copied = true;
                    }
                    if !keep {
                        return true;
                    }
                }
                since.elapsed() >= DONE_LINGER
            }
            // 失败提示留着，等用户自己关。
            _ => false,
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        if ev.keystroke.key == "escape" {
            match super::snapshot().map(|s| s.phase) {
                Some(
                    Phase::Countdown { .. }
                    | Phase::NeedDownload(_)
                    | Phase::Downloading
                    | Phase::Preparing,
                ) => super::cancel(),
                Some(p) if p.terminal() => super::clear_if_terminal(),
                _ => {}
            }
        }
    }
}

fn label(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(12.))
        .text_color(theme::primary_fg())
        .child(text.into())
}

fn hint(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(11.))
        .text_color(theme::secondary_fg())
        .overflow_hidden()
        .child(text.into())
}

fn toggle(
    id: &'static str,
    text: &'static str,
    on: bool,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let b = widgets::button(
        id,
        if on {
            format!("{text} 开")
        } else {
            format!("{text} 关")
        },
    );
    if enabled { b } else { b.opacity(0.45) }
}

impl Render for ControlBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snap = super::snapshot().unwrap_or(Snapshot {
            phase: Phase::Cancelled,
            elapsed: Duration::ZERO,
            system_audio: false,
            microphone: false,
            has_audio: false,
            encoder: None,
            warning: None,
            area: self.area,
            format: Default::default(),
        });
        let hotkey = crate::config::get().hotkeys.record;
        let mut main = div().flex().flex_row().items_center().gap(px(8.)).flex_1();
        let mut buttons = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .flex_none();
        let mut sub: Option<String> = snap.warning.clone();

        match &snap.phase {
            Phase::NeedDownload(err) => {
                main = main.child(label("录屏需要先下载录屏组件 FFmpeg（约 39 MB）"));
                sub = Some(match err {
                    Some(e) => format!("上次下载失败：{e}"),
                    None => "从 GitHub 下载 Gyan 9.1 官方构建，按 SHA-256 校验，保存在 %LOCALAPPDATA%\\FastPin。".into(),
                });
                buttons = buttons
                    .child(
                        widgets::primary_button(
                            "rec-download",
                            if err.is_some() { "重试" } else { "下载" },
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, _| super::download()),
                    )
                    .child(
                        widgets::button("rec-cancel", "取消")
                            .on_mouse_down(MouseButton::Left, |_, _, _| super::cancel()),
                    );
            }
            Phase::Downloading => {
                main = main.child(label(format!(
                    "录屏组件 {}",
                    super::ffmpeg::status().label()
                )));
                sub = Some("下载完成后自动开始录制。".into());
                buttons = buttons.child(
                    widgets::button("rec-cancel", "取消")
                        .on_mouse_down(MouseButton::Left, |_, _, _| super::cancel()),
                );
            }
            Phase::Preparing => {
                main = main.child(label(if super::ffmpeg::probing() {
                    "正在检测编码器…（只在第一次或换显卡 / 驱动后进行）"
                } else {
                    "正在准备…"
                }));
                buttons = buttons.child(
                    widgets::button("rec-cancel", "取消")
                        .on_mouse_down(MouseButton::Left, |_, _, _| super::cancel()),
                );
            }
            Phase::Countdown { until } => {
                let left = until
                    .saturating_duration_since(Instant::now())
                    .as_secs_f32()
                    .ceil() as u32;
                main = main
                    .child(
                        div()
                            .text_size(px(22.))
                            .text_color(theme::accent())
                            .child(left.max(1).to_string()),
                    )
                    .child(label("秒后开始录制"));
                sub = sub.or(Some("Esc 取消".into()));
                buttons = buttons.child(
                    widgets::button("rec-cancel", "取消")
                        .on_mouse_down(MouseButton::Left, |_, _, _| super::cancel()),
                );
            }
            Phase::Starting | Phase::Recording | Phase::Paused => {
                let paused = snap.phase == Phase::Paused;
                let starting = snap.phase == Phase::Starting;
                main = main
                    .child(
                        div()
                            .flex_none()
                            .w(px(9.))
                            .h(px(9.))
                            .rounded(theme::radius_full())
                            .bg(if paused || starting {
                                theme::secondary_fg()
                            } else {
                                theme::danger()
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(15.))
                            .text_color(theme::primary_fg())
                            .child(format_duration(snap.elapsed)),
                    )
                    .child(hint(if starting {
                        "准备中…"
                    } else if paused {
                        "已暂停"
                    } else {
                        ""
                    }));
                let (sys, mic) = (snap.system_audio, snap.microphone);
                let has_audio = snap.has_audio;
                buttons = buttons
                    .child(toggle("rec-sys", "系统声音", sys, has_audio).on_mouse_down(
                        MouseButton::Left,
                        move |_, _, _| {
                            if has_audio {
                                super::set_audio(!sys, mic);
                            }
                        },
                    ))
                    .child(toggle("rec-mic", "麦克风", mic, has_audio).on_mouse_down(
                        MouseButton::Left,
                        move |_, _, _| {
                            if has_audio {
                                super::set_audio(sys, !mic);
                            }
                        },
                    ))
                    .child(
                        widgets::button("rec-pause", if paused { "继续" } else { "暂停" })
                            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                if paused {
                                    super::resume();
                                } else if !starting {
                                    super::pause();
                                }
                            }),
                    )
                    .child(
                        widgets::primary_button("rec-stop", "停止")
                            .on_mouse_down(MouseButton::Left, |_, _, _| super::stop()),
                    )
                    .child(
                        widgets::button(
                            "rec-discard",
                            if self.discard_armed.is_some() {
                                "确认丢弃"
                            } else {
                                "丢弃"
                            },
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if this.discard_armed.take().is_some() {
                                    super::discard();
                                } else {
                                    this.discard_armed = Some(Instant::now());
                                }
                                cx.notify();
                            }),
                        ),
                    );
                if sub.is_none() {
                    let enc = snap.encoder.map(|e| e.label()).unwrap_or("");
                    sub = Some(if has_audio {
                        format!("{hotkey} 停止 · {enc}")
                    } else {
                        format!("{hotkey} 停止 · {enc} · 本次录制无音轨（开始时两路声音都关闭）")
                    });
                }
            }
            Phase::Finalizing => {
                main = main.child(label(format!("正在保存 {}…", snap.format.name())));
            }
            Phase::Done {
                path,
                duration,
                size,
            } => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                main = main.child(label(format!(
                    "已保存 {name} · {} · {}",
                    format_duration(*duration),
                    format_size(*size)
                )));
                if self.copied && sub.is_none() {
                    sub = Some("已复制文件，可直接粘贴到聊天窗口或文件夹".into());
                }
                let (p1, p2) = (path.clone(), path.clone());
                buttons = buttons
                    .child(
                        widgets::button("rec-reveal", "打开文件夹")
                            .on_mouse_down(MouseButton::Left, move |_, _, _| super::reveal(&p1)),
                    )
                    .child(widgets::button("rec-copy", "复制文件").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.copied = super::copy_file(&p2);
                            cx.notify();
                        }),
                    ))
                    .child(
                        widgets::button("rec-close", "关闭")
                            .on_mouse_down(MouseButton::Left, |_, _, cx| close(cx)),
                    );
            }
            Phase::Failed(e) => {
                main = main.child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::danger())
                        .child("录屏失败"),
                );
                sub = Some(e.clone());
                buttons = buttons
                    .child(widgets::button("rec-log", "打开日志目录").on_mouse_down(
                        MouseButton::Left,
                        |_, _, _| {
                            if let Ok(dir) = crate::perf::log_dir() {
                                let _ = crate::settings::system::open_folder(&dir);
                            }
                        },
                    ))
                    .child(
                        widgets::button("rec-close", "关闭")
                            .on_mouse_down(MouseButton::Left, |_, _, cx| close(cx)),
                    );
            }
            Phase::Cancelled => {
                main = main.child(label("已取消"));
            }
        }

        div()
            .id("rec-bar")
            .key_context("RecordBar")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .p(px(2.))
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(3.))
                    .px(px(10.))
                    .rounded(theme::radius_lg())
                    .bg(theme::elevated_surface())
                    .border_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                // 拖动手柄。
                                div()
                                    .id("rec-drag")
                                    .flex_none()
                                    .w(px(10.))
                                    .h(px(26.))
                                    .rounded(theme::radius_sm())
                                    .bg(theme::muted())
                                    .cursor_move()
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.start_window_move();
                                    }),
                            )
                            .child(main)
                            .child(buttons),
                    )
                    .children(
                        sub.filter(|s| !s.is_empty())
                            .map(|s| div().pl(px(18.)).child(hint(s))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_goes_below_then_above_then_inside() {
        let mon = PxRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let area = PxRect {
            x: 100,
            y: 100,
            w: 800,
            h: 600,
        };
        assert_eq!(bar_position(area, mon, 560, 66, 8), (220, 708));
        let low = PxRect {
            y: 980,
            h: 90,
            ..area
        };
        assert_eq!(bar_position(low, mon, 560, 66, 8).1, 980 - 8 - 66);
        // 整屏：贴在区域内底部。
        assert_eq!(bar_position(mon, mon, 560, 66, 8), (680, 1080 - 8 - 66));
        // 水平夹在显示器内。
        let left = PxRect {
            x: 0,
            w: 100,
            ..area
        };
        assert_eq!(bar_position(left, mon, 560, 66, 8).0, 0);
    }

    #[test]
    fn frame_is_outside_the_area() {
        let a = PxRect {
            x: 10,
            y: 20,
            w: 100,
            h: 50,
        };
        let s = frame_strips(a, 2);
        for r in s {
            assert!(a.intersect(&r).is_none(), "{r:?}");
        }
        assert_eq!(
            s[0],
            PxRect {
                x: 8,
                y: 18,
                w: 104,
                h: 2
            }
        );
        assert_eq!(
            s[3],
            PxRect {
                x: 110,
                y: 20,
                w: 2,
                h: 50
            }
        );
    }
}
