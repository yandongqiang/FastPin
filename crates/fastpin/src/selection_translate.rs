//! 划词翻译：全局热键触发后合成 Ctrl+C 取当前选中文字，翻译结果放到一个
//! 跟随鼠标的置顶小窗里。不走资源管理器 Shell 扩展：普通程序里选中的文字
//! shell 拿不到，注册表 verb 还要提权安装，Win11 菜单又得另写 COM 扩展。
//!
//! 取词在隐藏窗口的消息线程上同步完成（约 200 ms），翻译本身丢后台线程池；
//! LL 钩子会跳过注入的按键，否则把热键设成 Ctrl+C 时会自触发、选中的文字也
//! 复制不到。

use std::cell::Cell;
use std::cell::RefCell;
use std::time::{Duration, Instant};

use gpui::{
    App, Context, Entity, FocusHandle, KeyBinding, MouseButton, Render, SharedString, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowOptions, actions, div,
    prelude::*, px, size,
};
use gpui_component::input::{Textarea, TextareaState};
use windows::Win32::Foundation::POINT;
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN,
    VK_SHIFT, keybd_event,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HWND_TOPMOST, SWP_NOSIZE, SetWindowPos,
};

use crate::error::Result;
use crate::overlay::theme;

const KEY_CONTEXT: &str = "SelectionTranslate";

actions!(
    selection_translate,
    [CloseTranslate, CopyTranslate, RetryTranslate]
);

thread_local! {
    static WINDOW: RefCell<Option<WindowHandle<SelectionTranslateView>>> = const { RefCell::new(None) };
    static KEYS_BOUND: Cell<bool> = const { Cell::new(false) };
}

/// 取词：合成 Ctrl+C，等目标程序把选中文字写进剪贴板，再读回来。
/// 剪贴板里原有的内容会被覆盖成选中的文字——这和主流划词翻译工具一致，
/// 也让用户可以直接 Ctrl+V 原文。
pub fn copy_selection() -> Result<Option<String>> {
    if !copy_selection_to_clipboard()? {
        return Ok(None);
    }
    crate::codec::get_clipboard_text()
}

/// 只模拟一次 Ctrl+C，等目标应用把「选中的内容」写进剪贴板。
/// 返回 `Ok(true)` 表示剪贴板确实被更新（可能包含文本、图片、富文本或
/// `CF_HDROP` 文件列表）；`Ok(false)` 表示按了 Ctrl+C 但没有任何内容写入，
/// 调用方可据此区分「没有选中内容」与「剪贴板里恰好是旧内容」。
pub fn copy_selection_to_clipboard() -> Result<bool> {
    // 等用户松开热键的修饰键，避免注入的 Ctrl+C 变成 Ctrl+Alt+C（浏览器里
    // 那可能是完全不同的命令）。最多等 400 ms，之后照常取词。
    wait_for_modifier_release();
    // SAFETY: `GetClipboardSequenceNumber` takes no arguments and returns the
    // session-local clipboard change counter.
    let before = unsafe { GetClipboardSequenceNumber() };
    // SAFETY: FFI only; `keybd_event` takes plain virtual-key codes and no pointers.
    unsafe {
        keybd_event(VK_CONTROL.0 as u8, 0, KEYBD_EVENT_FLAGS::default(), 0);
        std::thread::sleep(Duration::from_millis(25));
        keybd_event(b'C', 0, KEYBD_EVENT_FLAGS::default(), 0);
        std::thread::sleep(Duration::from_millis(25));
        keybd_event(b'C', 0, KEYEVENTF_KEYUP, 0);
        std::thread::sleep(Duration::from_millis(25));
        keybd_event(VK_CONTROL.0 as u8, 0, KEYEVENTF_KEYUP, 0);
    }
    // 给目标程序一点时间处理 Ctrl+C；有的应用（浏览器、远程桌面、资源管理器
    // 复制文件）会慢一拍，多等一点再判断剪贴板序号。
    std::thread::sleep(Duration::from_millis(160));
    // SAFETY: same no-argument counter as above.
    Ok(unsafe { GetClipboardSequenceNumber() } != before)
}

fn wait_for_modifier_release() {
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(400) {
        // SAFETY: `GetAsyncKeyState` takes plain virtual-key codes and has no pointers.
        let held = unsafe {
            [VK_CONTROL.0, VK_MENU.0, VK_SHIFT.0, VK_LWIN.0, VK_RWIN.0]
                .iter()
                .any(|vk| GetAsyncKeyState(*vk as i32) as u16 & 0x8000 != 0)
        };
        if !held {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 打开（或复用）译文浮窗，并开始翻译。由 GPUI App 内调用。
pub fn open(cx: &mut App, source: String) {
    bind_keys(cx);

    if let Some(handle) = WINDOW.with(|slot| *slot.borrow()) {
        let reused = handle
            .update(cx, |view, _, cx| {
                view.start(source.clone(), cx);
            })
            .is_ok();
        if reused {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            place_near_cursor(&handle, cx);
            return;
        }
        WINDOW.with(|slot| *slot.borrow_mut() = None);
    }

    let bounds = gpui::Bounds::centered(None, size(px(440.), px(300.)), cx);
    let opened = cx.open_window_sync(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            focus: true,
            show: true,
            kind: gpui::WindowKind::Normal,
            is_movable: true,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        |window, cx| {
            let text = cx.new(|cx| TextareaState::new(window, cx));
            cx.new(|cx| SelectionTranslateView::new(cx, source, text))
        },
    );
    match opened {
        Ok(handle) => {
            place_near_cursor(&handle, cx);
            // 系统级关闭（Alt+F4）也清掉线程局部句柄，避免下次对着已销毁的
            // 窗口反复 update 失败后才新建。
            let _ = handle.update(cx, |_, window, cx| {
                window.on_window_should_close(cx, |_, _| {
                    WINDOW.with(|slot| *slot.borrow_mut() = None);
                    true
                });
            });
            WINDOW.with(|slot| *slot.borrow_mut() = Some(handle));
        }
        Err(e) => eprintln!("selection translate window: {e}"),
    }
}

fn bind_keys(cx: &mut App) {
    if KEYS_BOUND.with(|b| b.get()) {
        return;
    }
    cx.bind_keys(vec![
        KeyBinding::new("escape", CloseTranslate, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-c", CopyTranslate, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-r", RetryTranslate, Some(KEY_CONTEXT)),
    ]);
    KEYS_BOUND.with(|b| b.set(true));
}

/// 把窗口放到鼠标附近，并夹在当前显示器工作区内。窗口尺寸由 GPUI 按 DPI
/// 决定，这里只改位置，避免把逻辑像素当成物理像素写死尺寸。
fn place_near_cursor(handle: &WindowHandle<SelectionTranslateView>, cx: &mut App) {
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: `GetCursorPos` writes the caller-owned POINT; no owned pointers escape.
    let cursor = unsafe {
        GetCursorPos(&mut point)
            .is_ok()
            .then_some((point.x, point.y))
    };
    let Some((x, y)) = cursor else { return };

    let _ = handle.update(cx, |_, window, _| {
        let scale = window.scale_factor().max(0.01);
        let viewport = window.viewport_size();
        let w = (viewport.width.as_f32() * scale).round() as i32;
        let h = (viewport.height.as_f32() * scale).round() as i32;
        let monitors = crate::capture::enumerate_monitors().unwrap_or_default();
        let monitor = monitors
            .iter()
            .find(|m| x >= m.x && x < m.x + m.w && y >= m.y && y < m.y + m.h);
        let (mx, my, mw, mh) =
            monitor
                .map(|m| (m.x, m.y, m.w, m.h))
                .unwrap_or((0, 0, w + 200, h + 200));
        let mut left = x + 14;
        let mut top = y + 14;
        if left + w > mx + mw - 8 {
            left = x - w - 14;
        }
        if top + h > my + mh - 8 {
            top = y - h - 14;
        }
        left = left.clamp(mx + 8, mx + mw - w - 8);
        top = top.clamp(my + 8, my + mh - h - 8);
        let hwnd = crate::platform::hwnd_of(window);
        // SAFETY: SetWindowPos only receives this window's own handle and integers.
        unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), left, top, 0, 0, SWP_NOSIZE);
        }
    });
}

pub struct SelectionTranslateView {
    source: SharedString,
    result: SharedString,
    status: SharedString,
    busy: bool,
    failed: bool,
    focus_handle: FocusHandle,
    /// 只读 Textarea 承载译文，用户可拖动选中其中文字，Ctrl+C 走 Input
    /// context 的 Copy，只复制选中的部分。
    text: Entity<TextareaState>,
}

impl SelectionTranslateView {
    fn new(cx: &mut Context<Self>, source: String, text: Entity<TextareaState>) -> Self {
        let mut this = Self {
            source: source.clone().into(),
            result: "翻译中…".into(),
            status: "翻译中…".into(),
            busy: false,
            failed: false,
            focus_handle: cx.focus_handle(),
            text,
        };
        this.start(source, cx);
        this
    }

    fn start(&mut self, source: String, cx: &mut Context<Self>) {
        self.busy = true;
        self.failed = false;
        self.source = source.clone().into();
        self.result = "翻译中…".into();
        self.status = "翻译中…".into();
        cx.notify();

        let background = cx.background_spawn(async move { crate::translate::translate(&source) });
        cx.spawn(async move |this, cx| {
            let outcome = background.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match outcome {
                    Ok(text) if text.trim().is_empty() => {
                        this.failed = true;
                        this.status = "翻译没有返回内容。".into();
                    }
                    Ok(text) => {
                        this.result = text.trim().to_string().into();
                        this.status = "翻译完成 · 可选中文字复制，Esc 关闭".into();
                    }
                    Err(e) => {
                        this.failed = true;
                        this.status = format!("翻译失败：{e}").into();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_result(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.failed {
            return;
        }
        self.status = match crate::codec::set_clipboard_text(&self.result) {
            Ok(()) => "译文已复制到剪贴板".into(),
            Err(e) => format!("复制失败：{e}").into(),
        };
        cx.notify();
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let source = self.source.to_string();
        self.start(source, cx);
    }

    fn close(&mut self, _: &CloseTranslate, window: &mut Window, _: &mut Context<Self>) {
        window.remove_window();
    }
}

impl Render for SelectionTranslateView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 与识别窗口一致：在 render 期间同步只读 Textarea，避免异步回调里
        // 借用同一个窗口造成 double-lease。只在内容变化时 set_value，以保留
        // 用户正在进行的部分选中。
        if self.text.read(cx).value() != *self.result {
            let result = self.result.clone();
            self.text
                .update(cx, |state, cx| state.set_value(result, window, cx));
        }

        let status_color = if self.failed {
            theme::danger()
        } else {
            theme::secondary_fg()
        };
        let copy = if self.busy || self.failed {
            crate::settings::widgets::button("st-copy", "复制")
        } else {
            crate::settings::widgets::primary_button("st-copy", "复制译文")
        }
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| this.copy_result(cx)),
        );
        let retry = crate::settings::widgets::button("st-retry", "重试").on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| this.retry(cx)),
        );
        let close = crate::settings::widgets::button("st-close", "关闭").on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| this.close(&CloseTranslate, window, cx)),
        );

        div()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .w_full()
            .h_full()
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .rounded(theme::radius_lg())
            .border_1()
            .border_color(theme::border())
            .bg(theme::surface_solid())
            .text_color(theme::primary_fg())
            .on_action(cx.listener(Self::close))
            .on_action(cx.listener(|this, _: &CopyTranslate, _, cx| this.copy_result(cx)))
            .on_action(cx.listener(|this, _: &RetryTranslate, _, cx| this.retry(cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("划词翻译"),
                    )
                    .child(close),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(theme::secondary_fg())
                    .whitespace_normal()
                    .child(format!("原文：{}", truncate(&self.source, 90))),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(90.))
                    .w_full()
                    .p(px(4.))
                    .rounded(theme::radius())
                    .bg(theme::surface())
                    .child(
                        Textarea::new(&self.text)
                            .readonly(true)
                            .appearance(false)
                            .bordered(false)
                            .h_full()
                            .text_size(px(13.))
                            .text_color(theme::primary_fg()),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(status_color)
                    .whitespace_normal()
                    .child(self.status.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(retry)
                    .child(copy),
            )
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    if chars.len() <= max_chars {
        return flat;
    }
    let mut out: String = chars[..max_chars].iter().collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn truncate_keeps_short_text_and_folds_whitespace() {
        assert_eq!(
            super::truncate("hello  world\nagain", 90),
            "hello world again"
        );
    }

    #[test]
    fn truncate_adds_ellipsis_for_long_text() {
        let s = "字".repeat(120);
        let out = super::truncate(&s, 90);
        assert_eq!(out.chars().count(), 91);
        assert!(out.ends_with('…'));
    }
}
