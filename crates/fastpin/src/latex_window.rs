//! LaTeX 公式编辑窗口：源码可编辑、近似预览、复制 / 保存 TXT、撤销 / 重做。
//! 与表格编辑窗口一样，识别完成后自动打开并把焦点交给它。

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    actions, div, prelude::*, px, size, App, Bounds, Context, CursorStyle, Entity, FocusHandle,
    FontWeight, KeyBinding, MouseButton, Render, SharedString, Window, WindowBounds, WindowHandle,
    WindowOptions,
};
use gpui_component::input::{InputEvent, Textarea, TextareaState};

use crate::overlay::theme;

const KEY_CONTEXT: &str = "LatexWindow";

actions!(
    latex_w,
    [CloseLatex, CopyLatex, SaveLatex, UndoLatex, RedoLatex,]
);

thread_local! {
    static LATEX_WINDOW: RefCell<Option<WindowHandle<LatexWindowView>>> =
        const { RefCell::new(None) };
    static KEYS_BOUND: Cell<bool> = const { Cell::new(false) };
}

pub struct LatexWindowView {
    focus_handle: FocusHandle,
    source: String,
    baseline: String,
    undo: Vec<String>,
    redo: Vec<String>,
    text: Entity<TextareaState>,
    /// 程序化 set_value 引起的 Change 不再入撤销栈。
    suppress_change: bool,
    status: SharedString,
}

impl LatexWindowView {
    fn new(cx: &mut Context<Self>, source: String, text: Entity<TextareaState>) -> Self {
        cx.subscribe(&text, |this, state, event, cx| {
            if !matches!(event, InputEvent::Change) || this.suppress_change {
                return;
            }
            let value = state.read(cx).value().to_string();
            if value == this.source {
                return;
            }
            if this.undo.len() >= 100 {
                this.undo.remove(0);
            }
            this.undo.push(this.source.clone());
            this.redo.clear();
            this.source = value;
            cx.notify();
        })
        .detach();
        Self {
            focus_handle: cx.focus_handle(),
            baseline: source.clone(),
            source,
            undo: Vec::new(),
            redo: Vec::new(),
            text,
            suppress_change: false,
            status: "可编辑源码；右侧为近似预览，复杂公式请在目标编辑器核对。".into(),
        }
    }

    fn set_source(&mut self, source: String, cx: &mut Context<Self>, window: &mut Window) {
        self.baseline = source.clone();
        self.source = source.clone();
        self.undo.clear();
        self.redo.clear();
        self.suppress_change = true;
        self.text.update(cx, |state, cx| {
            state.set_value(SharedString::from(source), window, cx)
        });
        self.suppress_change = false;
        self.status = "已载入新的识别结果。".into();
        cx.notify();
    }

    fn apply(&mut self, value: String, cx: &mut Context<Self>, window: &mut Window) {
        self.suppress_change = true;
        self.text.update(cx, |state, cx| {
            state.set_value(SharedString::from(value), window, cx)
        });
        self.suppress_change = false;
        cx.notify();
    }

    fn undo_edit(&mut self, cx: &mut Context<Self>, window: &mut Window) {
        let Some(previous) = self.undo.pop() else {
            self.status = "没有可撤销的修改。".into();
            cx.notify();
            return;
        };
        self.redo.push(self.source.clone());
        self.source = previous.clone();
        self.apply(previous, cx, window);
        self.status = "已撤销。".into();
    }

    fn redo_edit(&mut self, cx: &mut Context<Self>, window: &mut Window) {
        let Some(next) = self.redo.pop() else {
            self.status = "没有可重做的修改。".into();
            cx.notify();
            return;
        };
        self.undo.push(self.source.clone());
        self.source = next.clone();
        self.apply(next, cx, window);
        self.status = "已重做。".into();
    }

    fn copy_source(&mut self, cx: &mut Context<Self>) {
        match crate::codec::set_clipboard_text(&self.source) {
            Ok(()) => self.status = "已复制完整源码到剪贴板。".into(),
            Err(e) => self.status = format!("复制失败：{e}").into(),
        }
        cx.notify();
    }

    fn txt_path(&self) -> std::result::Result<PathBuf, String> {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let dir = crate::config::screenshot_dir().map_err(|e| e.to_string())?;
        Ok(dir.join(format!("Formula-{millis}.txt")))
    }

    fn save_txt(&mut self, cx: &mut Context<Self>) {
        let result = self.txt_path().and_then(|path| {
            std::fs::write(crate::config::extended_path(&path), self.source.as_bytes())
                .map(|_| path)
                .map_err(|e| e.to_string())
        });
        match result {
            Ok(path) => {
                self.status =
                    format!("已保存：{}", crate::config::shell_path(&path).display()).into();
            }
            Err(e) => self.status = format!("保存失败：{e}").into(),
        }
        cx.notify();
    }

    fn on_close(&mut self, _: &CloseLatex, window: &mut Window, _cx: &mut Context<Self>) {
        window.remove_window();
    }

    fn on_copy(&mut self, _: &CopyLatex, _window: &mut Window, cx: &mut Context<Self>) {
        self.copy_source(cx);
    }

    fn on_save(&mut self, _: &SaveLatex, _window: &mut Window, cx: &mut Context<Self>) {
        self.save_txt(cx);
    }

    fn on_undo(&mut self, _: &UndoLatex, window: &mut Window, cx: &mut Context<Self>) {
        self.undo_edit(cx, window);
    }

    fn on_redo(&mut self, _: &RedoLatex, window: &mut Window, cx: &mut Context<Self>) {
        self.redo_edit(cx, window);
    }

    fn titlebar(&self) -> impl IntoElement {
        gpui_kit::component::TitleBar::new().pl(px(14.)).child(
            div().flex().flex_row().items_center().gap(px(9.)).child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::primary_fg())
                    .child("LaTeX 公式识别"),
            ),
        )
    }

    fn tool_button(id: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .flex_none()
            .h(px(28.))
            .px(px(10.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .bg(theme::elevated_surface())
            .border_1()
            .border_color(theme::border())
            .text_size(px(12.))
            .cursor(CursorStyle::PointingHand)
            .hover(|s| s.bg(theme::selection_wash()))
            .child(label)
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex_none()
            .h(px(46.))
            .px(px(14.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .border_b_1()
            .border_color(theme::border())
            .child(Self::tool_button("latex-copy", "复制源码").on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _window, cx| this.copy_source(cx)),
            ))
            .child(Self::tool_button("latex-save", "保存 TXT").on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _window, cx| this.save_txt(cx)),
            ))
            .child(Self::tool_button("latex-undo", "撤销").on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.undo_edit(cx, window)),
            ))
            .child(Self::tool_button("latex-redo", "重做").on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.redo_edit(cx, window)),
            ))
            .child(Self::tool_button("latex-close", "关闭").on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _, window, cx| {
                    window.remove_window();
                    cx.notify();
                }),
            ))
    }

    fn footer(&self) -> impl IntoElement {
        div()
            .flex_none()
            .h(px(32.))
            .px(px(14.))
            .flex()
            .items_center()
            .border_t_1()
            .border_color(theme::border())
            .text_size(px(11.))
            .text_color(theme::secondary_fg())
            .child(self.status.clone())
    }
}

impl Render for LatexWindowView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = crate::latex_preview::preview(&self.source);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::surface_solid())
            .text_color(theme::primary_fg())
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_close))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(Self::on_save))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_redo))
            .child(self.titlebar())
            .child(self.toolbar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_row()
                    .child(
                        div().flex_1().min_w(px(0.)).p(px(12.)).child(
                            Textarea::new(&self.text)
                                .h_full()
                                .text_size(px(14.))
                                .text_color(theme::primary_fg()),
                        ),
                    )
                    .child(
                        div()
                            .w(px(360.))
                            .flex_none()
                            .p(px(16.))
                            .overflow_hidden()
                            .bg(theme::elevated_surface())
                            .border_l_1()
                            .border_color(theme::border())
                            .text_size(px(20.))
                            .text_color(theme::primary_fg())
                            .child(preview),
                    ),
            )
            .child(self.footer())
    }
}

fn bind_keys(cx: &mut App) {
    if KEYS_BOUND.get() {
        return;
    }
    KEYS_BOUND.set(true);
    cx.bind_keys(vec![
        KeyBinding::new("escape", CloseLatex, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-c", CopyLatex, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-s", SaveLatex, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-z", UndoLatex, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-y", RedoLatex, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-shift-z", RedoLatex, Some(KEY_CONTEXT)),
    ]);
}

fn prune_closed(cx: &mut App) {
    LATEX_WINDOW.with(|slot| {
        let stale = slot
            .borrow()
            .as_ref()
            .is_some_and(|handle| handle.update(cx, |_, _, _| ()).is_err());
        if stale {
            *slot.borrow_mut() = None;
        }
    });
}

/// 打开（或载入到已有的）公式编辑窗口。
pub fn show_latex_window(source: String, cx: &mut App) {
    bind_keys(cx);
    prune_closed(cx);
    if let Some(handle) = LATEX_WINDOW.with(|slot| *slot.borrow()) {
        let updated = handle
            .update(cx, |view, window, cx| {
                view.set_source(source.clone(), cx, window);
                window.activate_window();
                window.focus(&view.focus_handle, cx);
            })
            .is_ok();
        if updated {
            return;
        }
        prune_closed(cx);
    }

    let bounds = Bounds::centered(None, size(px(900.), px(620.)), cx);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            focus: true,
            show: true,
            is_movable: true,
            is_resizable: true,
            is_minimizable: true,
            window_min_size: Some(size(px(700.), px(460.))),
            ..gpui_kit::component::TitleBar::window_options()
        },
        |window, cx| {
            let text = cx.new(|cx| TextareaState::new(window, cx));
            cx.new(|cx| LatexWindowView::new(cx, source, text))
        },
    );
    let handle = match opened {
        Ok(h) => h,
        Err(e) => {
            crate::perf::log_app(&format!("latex window failed: {e}"));
            return;
        }
    };
    if handle
        .update(cx, |view, window, cx| {
            window.activate_window();
            window.focus(&view.focus_handle, cx);
            window.on_window_should_close(cx, |_, _cx| {
                LATEX_WINDOW.with(|slot| *slot.borrow_mut() = None);
                true
            });
        })
        .is_err()
    {
        return;
    }
    LATEX_WINDOW.with(|slot| *slot.borrow_mut() = Some(handle));
}
