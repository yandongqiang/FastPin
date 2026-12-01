//! 统一识别结果窗口：默认只展示纯文本，表格 / Markdown / 翻译
//! 三个按钮仅在用户点击时才开始对应的识别或转换；未点击时不会发起任何
//! 云端请求，也不会打开表格编辑器。
//!
//! - Markdown 键：把截图转换为 Markdown（原 LaTeX 公式键合并入此，公式以
//!   Markdown 数学语法输出），默认识别仍为纯文本。
//! - 表格键：不把表格转成 Markdown 文本，而是打开自带按钮的表格编辑窗口，
//!   保留合并 / 拆分、撤销 / 重做、复制粘贴、导出 CSV / XLSX 等操作。
//!
//! 截图覆盖层在文字识别成功后把图片像素交给本窗口并结束截图会话；本窗口
//! 持有像素直到关闭，因此按需按钮不受截图会话生命周期影响。

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    actions, div, prelude::*, px, size, App, Bounds, Context, CursorStyle, Entity, FocusHandle,
    FontWeight, KeyBinding, MouseButton, MouseDownEvent, Render, SharedString, Window,
    WindowBounds, WindowHandle, WindowOptions,
};
use gpui_component::input::{Textarea, TextareaState};

use crate::error::Result as AppResult;
use crate::overlay::theme;

const KEY_CONTEXT: &str = "RecognitionWindow";

actions!(
    recognition_w,
    [
        CloseRecognition,
        RecognizeTable,
        RecognizeMarkdown,
        RecognizeTranslate,
        CopyRecognition,
        SaveRecognition,
    ]
);

thread_local! {
    static WINDOW: RefCell<Option<WindowHandle<RecognitionWindowView>>> =
        const { RefCell::new(None) };
    static KEYS_BOUND: Cell<bool> = const { Cell::new(false) };
}

/// 三个按需功能共用的状态机。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ActionState {
    Idle,
    Busy,
    Done,
    Failed,
}

/// 哪个按钮的状态需要更新。
#[derive(Clone, Copy)]
enum Action {
    Table,
    Markdown,
    Translate,
}

#[derive(Clone)]
pub struct Crop {
    pixels: Arc<Vec<u8>>,
    width: u32,
    height: u32,
    stride: u32,
}

/// 供覆盖层构造的裁剪像素。
pub type RecognitionCrop = Crop;

pub fn recognition_crop(pixels: Vec<u8>, width: u32, height: u32, stride: u32) -> RecognitionCrop {
    Crop {
        pixels: Arc::new(pixels),
        width,
        height,
        stride,
    }
}

impl Crop {
    /// 后台线程读取裁剪像素（按 BGRA、自底向上 stride 布局）。
    pub fn recognize_text(&self) -> crate::error::Result<String> {
        crate::ocr::recognize(&self.pixels, self.width, self.height, self.stride)
    }
}

pub struct RecognitionWindowView {
    focus_handle: FocusHandle,
    /// OCR 产出的纯文本；用户按需按钮的结果会替换它。
    text: Entity<TextareaState>,
    body: SharedString,
    crop: Crop,
    table: ActionState,
    markdown: ActionState,
    translate: ActionState,
    status: SharedString,
    /// 防止同一次点击在结果回来前重复发起请求。
    in_flight: bool,
}

fn bind_keys(cx: &mut App) {
    if KEYS_BOUND.get() {
        return;
    }
    KEYS_BOUND.set(true);
    cx.bind_keys(vec![
        KeyBinding::new("escape", CloseRecognition, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-c", CopyRecognition, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-s", SaveRecognition, Some(KEY_CONTEXT)),
    ]);
}

fn prune_closed(cx: &mut App) {
    WINDOW.with(|slot| {
        let stale = slot
            .borrow()
            .as_ref()
            .is_some_and(|handle| handle.update(cx, |_, _, _| ()).is_err());
        if stale {
            *slot.borrow_mut() = None;
        }
    });
}

impl RecognitionWindowView {
    fn new(
        cx: &mut Context<Self>,
        text: String,
        crop: Crop,
        textarea: Entity<TextareaState>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            text: textarea,
            body: SharedString::from(text),
            crop,
            table: ActionState::Idle,
            markdown: ActionState::Idle,
            translate: ActionState::Idle,
            status: "纯文本已就绪；点击上方按钮才会执行对应识别 / 转换。".into(),
            in_flight: false,
        }
    }

    fn state_of(&self, action: Action) -> ActionState {
        match action {
            Action::Table => self.table,
            Action::Markdown => self.markdown,
            Action::Translate => self.translate,
        }
    }

    fn set_state(&mut self, action: Action, state: ActionState) {
        let slot = match action {
            Action::Table => &mut self.table,
            Action::Markdown => &mut self.markdown,
            Action::Translate => &mut self.translate,
        };
        *slot = state;
    }

    fn copy_text(&mut self, cx: &mut Context<Self>) {
        match crate::codec::set_clipboard_text(self.body.as_ref()) {
            Ok(()) => self.status = "已复制到剪贴板。".into(),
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
        Ok(dir.join(format!("Recognition-{millis}.txt")))
    }

    fn save_txt(&mut self, cx: &mut Context<Self>) {
        let result = self.txt_path().and_then(|path| {
            std::fs::write(
                crate::config::extended_path(&path),
                self.body.as_ref().as_bytes(),
            )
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

    /// 通用后台任务：成功则替换正文，失败只在状态栏报告，不弹过程窗口。
    fn run_action<F>(
        &mut self,
        label: &'static str,
        action: Action,
        task: F,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce() -> AppResult<String> + Send + 'static,
    {
        if self.in_flight {
            return;
        }
        self.in_flight = true;
        self.set_state(action, ActionState::Busy);
        self.status = format!("{label}中…").into();
        cx.notify();

        let background = cx.background_spawn(async move { task() });
        cx.spawn(async move |this, cx| {
            let outcome = background.await;
            let _ = this.update(cx, |this, cx| {
                this.in_flight = false;
                match outcome {
                    Ok(text) if text.trim().is_empty() => {
                        this.status = format!("{label}没有返回可识别内容。").into();
                        this.set_state(action, ActionState::Failed);
                    }
                    Ok(text) => {
                        this.body = SharedString::from(text);
                        this.status = format!("{label}完成，正文已替换。").into();
                        this.set_state(action, ActionState::Done);
                    }
                    Err(e) => {
                        this.status = format!("{label}失败：{e}").into();
                        this.set_state(action, ActionState::Failed);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 表格键：不转成 Markdown 文本。识别完成后打开自带按钮的表格编辑窗口，
    /// 保留合并 / 拆分、撤销 / 重做、编辑、复制粘贴、导出 CSV / XLSX 等操作；
    /// 正文不被替换。
    fn recognize_table(&mut self, cx: &mut Context<Self>) {
        if self.in_flight {
            return;
        }
        self.in_flight = true;
        self.set_state(Action::Table, ActionState::Busy);
        self.status = "表格识别中…".into();
        cx.notify();

        let crop = self.crop.clone();
        let background = cx.background_spawn(async move {
            crate::table_api::recognize_table(&crop.pixels, crop.width, crop.height, crop.stride)
        });
        cx.spawn(async move |this, cx| {
            let outcome = background.await;
            let _ = this.update(cx, |this, cx| {
                this.in_flight = false;
                match &outcome {
                    Ok(_) => {
                        this.set_state(Action::Table, ActionState::Done);
                        this.status = "表格识别完成，已打开表格编辑窗口。".into();
                    }
                    Err(e) => {
                        this.set_state(Action::Table, ActionState::Failed);
                        this.status = format!("表格识别失败：{e}").into();
                    }
                }
                cx.notify();
            });
            if let Ok(doc) = outcome {
                // 不在本实体 update 内开窗，避免 double-lease；回到 App 层。
                cx.update(|cx| crate::table_window::show_table_window(doc, cx));
            }
        })
        .detach();
    }

    /// Markdown 键：原 LaTeX 公式键合并入此。截图转换为 Markdown（公式以
    /// Markdown 数学语法输出）；默认识别仍为纯文本，仅在点击时调用。
    fn recognize_markdown(&mut self, cx: &mut Context<Self>) {
        let crop = self.crop.clone();
        self.run_action(
            "Markdown 识别",
            Action::Markdown,
            move || {
                crate::markdown_api::recognize_markdown(
                    &crop.pixels,
                    crop.width,
                    crop.height,
                    crop.stride,
                )
            },
            cx,
        );
    }

    fn recognize_translate(&mut self, cx: &mut Context<Self>) {
        let crop = self.crop.clone();
        self.run_action(
            "翻译",
            Action::Translate,
            move || {
                crate::translate::translate_image(
                    &crop.pixels,
                    crop.width,
                    crop.height,
                    crop.stride,
                )
            },
            cx,
        );
    }

    fn on_close(&mut self, _: &CloseRecognition, window: &mut Window, _cx: &mut Context<Self>) {
        window.remove_window();
    }

    fn on_copy(&mut self, _: &CopyRecognition, _window: &mut Window, cx: &mut Context<Self>) {
        self.copy_text(cx);
    }

    fn on_save(&mut self, _: &SaveRecognition, _window: &mut Window, cx: &mut Context<Self>) {
        self.save_txt(cx);
    }

    fn action_button(
        id: &'static str,
        label: &'static str,
        state: ActionState,
        enabled: bool,
        cx: &mut Context<Self>,
        handler: impl Fn(&mut Self, &MouseDownEvent, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl IntoElement {
        let (bg, fg) = match state {
            ActionState::Idle => (theme::elevated_surface(), theme::primary_fg()),
            ActionState::Busy => (theme::active_background(), theme::secondary_fg()),
            ActionState::Done => (theme::accent(), theme::on_accent()),
            ActionState::Failed => (theme::elevated_surface(), theme::secondary_fg()),
        };
        let suffix = match state {
            ActionState::Idle => "",
            ActionState::Busy => " …",
            ActionState::Done => " ✓",
            ActionState::Failed => " !",
        };
        div()
            .id(id)
            .flex_none()
            .h(px(30.))
            .px(px(12.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .bg(bg)
            .border_1()
            .border_color(theme::border())
            .text_size(px(13.))
            .text_color(fg)
            .when(!enabled, |el| el.opacity(0.5))
            .when(enabled, |el| {
                el.cursor(CursorStyle::PointingHand)
                    .hover(|s| s.bg(theme::selection_wash()))
            })
            .child(format!("{label}{suffix}"))
            .when(enabled, |el| {
                el.on_mouse_down(MouseButton::Left, cx.listener(handler))
            })
    }
}

impl Render for RecognitionWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 与覆盖层面板一致：在 render 期间同步只读 Textarea，避免异步回调里
        // 借用同一个窗口造成 double-lease。只在内容变化时 set_value，以保留
        // 用户正在进行的部分选中。
        if self.text.read(cx).value() != *self.body {
            let body = self.body.clone();
            self.text.update(cx, |state, cx| {
                state.set_value(body, window, cx);
            });
        }
        let enabled = !self.in_flight;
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
            .child(
                gpui_kit::component::TitleBar::new().pl(px(14.)).child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("识别结果"),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(52.))
                    .px(px(14.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(theme::border())
                    .child(Self::action_button(
                        "rec-table",
                        "表格",
                        self.state_of(Action::Table),
                        enabled,
                        cx,
                        |this, _, _, cx| this.recognize_table(cx),
                    ))
                    .child(Self::action_button(
                        "rec-markdown",
                        "Markdown",
                        self.state_of(Action::Markdown),
                        enabled,
                        cx,
                        |this, _, _, cx| this.recognize_markdown(cx),
                    ))
                    .child(Self::action_button(
                        "rec-translate",
                        "翻译",
                        self.state_of(Action::Translate),
                        enabled,
                        cx,
                        |this, _, _, cx| this.recognize_translate(cx),
                    )),
            )
            .child(
                div().flex_1().min_h(px(0.)).p(px(12.)).child(
                    Textarea::new(&self.text)
                        .h_full()
                        .text_size(px(14.))
                        .text_color(theme::primary_fg()),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(42.))
                    .px(px(14.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(theme::border())
                    .text_size(px(12.))
                    .text_color(theme::secondary_fg())
                    .child(self.status.clone())
                    .child(
                        div()
                            .ml_auto()
                            .flex()
                            .gap(px(8.))
                            .child(Self::action_button(
                                "rec-copy",
                                "复制",
                                ActionState::Idle,
                                true,
                                cx,
                                |this, _, _, cx| this.copy_text(cx),
                            ))
                            .child(Self::action_button(
                                "rec-save",
                                "保存 TXT",
                                ActionState::Idle,
                                true,
                                cx,
                                |this, _, _, cx| this.save_txt(cx),
                            )),
                    ),
            )
    }
}

/// 打开（或载入到已有的）识别结果窗口。
pub fn show_recognition_window(text: String, crop: Crop, cx: &mut App) {
    bind_keys(cx);
    prune_closed(cx);

    if let Some(handle) = WINDOW.with(|slot| *slot.borrow()) {
        let updated = handle
            .update(cx, |view, window, cx| {
                view.crop = crop.clone();
                view.body = SharedString::from(text.clone());
                view.table = ActionState::Idle;
                view.markdown = ActionState::Idle;
                view.translate = ActionState::Idle;
                view.in_flight = false;
                view.status = "纯文本已就绪；点击上方按钮才会执行对应识别 / 转换。".into();
                // Textarea 在 render 时按 body 同步。
                cx.notify();
                window.activate_window();
                window.focus(&view.focus_handle, cx);
            })
            .is_ok();
        if updated {
            return;
        }
        prune_closed(cx);
    }

    let bounds = Bounds::centered(None, size(px(760.), px(560.)), cx);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            focus: true,
            show: true,
            is_movable: true,
            is_resizable: true,
            is_minimizable: true,
            window_min_size: Some(size(px(600.), px(420.))),
            ..gpui_kit::component::TitleBar::window_options()
        },
        |window, cx| {
            let textarea = cx.new(|cx| TextareaState::new(window, cx));
            cx.new(|cx| RecognitionWindowView::new(cx, text, crop, textarea))
        },
    );
    let handle = match opened {
        Ok(handle) => handle,
        Err(e) => {
            crate::perf::log_app(&format!("recognition window failed: {e}"));
            return;
        }
    };
    if handle
        .update(cx, |view, window, cx| {
            window.activate_window();
            window.focus(&view.focus_handle, cx);
            window.on_window_should_close(cx, |_, _cx| {
                WINDOW.with(|slot| *slot.borrow_mut() = None);
                true
            });
        })
        .is_err()
    {
        return;
    }
    WINDOW.with(|slot| *slot.borrow_mut() = Some(handle));
}
