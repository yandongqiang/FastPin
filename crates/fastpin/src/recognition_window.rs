//! 统一识别结果窗口：识别后默认展示纯文本。顶部是
//! 纯文本 / Markdown / 表格 三个单选项和「翻译」动作：
//!
//! - 纯文本：OCR 原文，底部工具为复制 / 保存 TXT。
//! - Markdown：首次点击才调用云端视觉识别，底部工具为复制 / 另存为 MD。
//! - 表格：首次点击才识别；结果直接内嵌在本窗口里编辑，底部工具栏换成
//!   原表格编辑器的合并 / 拆分 / 撤销 / 重做 / 复制 / 粘贴 / 保存 XLSX / CSV。
//! - 翻译：把当前选中格式的正文送文本翻译接口，译文保持同一种格式
//!   （纯文本段落、Markdown 语法或表格行列都不丢）。
//!
//! 未点击 Markdown / 表格 / 翻译时不会发起任何云端请求，也不会打开额外窗口。
//! 覆盖层在文字识别成功后把图片像素交给本窗口并结束截图会话；本窗口
//! 持有像素直到关闭，因此按需按钮不受截图会话生命周期影响。

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    App, Bounds, Context, CursorStyle, Entity, FocusHandle, FontWeight, KeyBinding, MouseButton,
    MouseDownEvent, Render, SharedString, Window, WindowBounds, WindowHandle, WindowOptions,
    actions, div, prelude::*, px, size,
};
use gpui_component::input::{InputState, Textarea, TextareaState};

use crate::error::Result as AppResult;
use crate::overlay::theme;
use crate::table::{self, TableDoc};
use crate::table_window::TableWindowView;

const KEY_CONTEXT: &str = "RecognitionWindow";

actions!(
    recognition_w,
    [
        CloseRecognition,
        SelectTextMode,
        SelectMarkdownMode,
        SelectTableMode,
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

/// 三个按需识别 / 翻译动作共用的状态机。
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

/// 当前展示（且会被翻译）的格式。三个格式单选项共用同一个正文区。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ResultMode {
    Text,
    Markdown,
    Table,
}

/// 翻译前的原文，按格式各存一份；再次点翻译时用它还原并关闭译文。
#[derive(Clone)]
enum TranslationBackup {
    Text(SharedString),
    Markdown(SharedString),
    Table(TableDoc),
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
    /// 当前正文区显示的文本（纯文本或 Markdown 模式）。
    text: Entity<TextareaState>,
    body: SharedString,
    /// OCR 原文。翻译纯文本时更新，切回「纯文本」时恢复显示。
    plain_text: SharedString,
    /// 首次切到 Markdown 时识别出的内容；切回时直接恢复，不重复请求。
    markdown_text: Option<SharedString>,
    /// 表格识别结果直接内嵌在这里，而不是打开独立窗口。
    table_view: Entity<TableWindowView>,
    table_ready: bool,
    /// 表格显示出来后把键盘焦点交给表格编辑器，否则方向键等快捷键要先
    /// 点一下表格才生效。在 render 里消费（那里才有 Window）。
    focus_table: bool,
    mode: ResultMode,
    /// 下标与 ResultMode 顺序一致：None 表示该格式没有译文。
    translations: [Option<TranslationBackup>; 3],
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
        KeyBinding::new("ctrl-1", SelectTextMode, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-2", SelectMarkdownMode, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-3", SelectTableMode, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-t", RecognizeTranslate, Some(KEY_CONTEXT)),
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

fn empty_doc() -> TableDoc {
    TableDoc::new(1, 1, false).expect("1x1 表格始终有效")
}

impl RecognitionWindowView {
    fn new(
        cx: &mut Context<Self>,
        text: String,
        crop: Crop,
        textarea: Entity<TextareaState>,
        table_view: Entity<TableWindowView>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            text: textarea,
            body: SharedString::from(text.clone()),
            plain_text: SharedString::from(text),
            markdown_text: None,
            table_view,
            table_ready: false,
            focus_table: false,
            mode: ResultMode::Text,
            translations: [None, None, None],
            crop,
            table: ActionState::Idle,
            markdown: ActionState::Idle,
            translate: ActionState::Idle,
            status:
                "默认纯文本；切到 Markdown / 表格才会识别，翻译按当前格式处理，再点翻译可还原。"
                    .into(),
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

    fn mode_index(&self) -> usize {
        match self.mode {
            ResultMode::Text => 0,
            ResultMode::Markdown => 1,
            ResultMode::Table => 2,
        }
    }

    /// 再次点翻译：还原该格式翻译前的原文，清掉译文状态。
    fn restore_translation(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(backup) = self.translations[index].take() else {
            return;
        };
        match backup {
            TranslationBackup::Text(text) => {
                self.plain_text = text.clone();
                self.body = text;
            }
            TranslationBackup::Markdown(text) => {
                self.markdown_text = Some(text.clone());
                self.body = text;
            }
            TranslationBackup::Table(doc) => {
                self.table_view
                    .update(cx, |view, cx| view.replace_doc(doc, cx));
            }
        }
        self.translate = ActionState::Idle;
        self.status = "已恢复原文，翻译已关闭。".into();
        cx.notify();
    }

    /// 单选项切换。切回已生成过的内容时直接恢复，不重复发起请求。
    fn select_mode(&mut self, mode: ResultMode, cx: &mut Context<Self>) {
        if self.in_flight || self.mode == mode {
            return;
        }
        self.mode = mode;
        match mode {
            ResultMode::Text => {
                self.body = self.plain_text.clone();
                self.status = "纯文本：底部工具为复制 / 保存 TXT。".into();
            }
            ResultMode::Markdown => {
                if let Some(markdown) = self.markdown_text.clone() {
                    self.body = markdown;
                    self.status = "Markdown：底部工具为复制 / 另存为 MD。".into();
                } else {
                    self.recognize_markdown(cx);
                    return;
                }
            }
            ResultMode::Table => {
                if self.table_ready {
                    self.focus_table = true;
                    self.status = "表格：在表格下方使用编辑与导出工具。".into();
                } else {
                    self.recognize_table(cx);
                    return;
                }
            }
        }
        cx.notify();
    }

    fn copy_text(&mut self, cx: &mut Context<Self>) {
        if self.mode == ResultMode::Table {
            self.table_view.update(cx, |table, cx| table.copy(cx));
            return;
        }
        match crate::codec::set_clipboard_text(self.body.as_ref()) {
            Ok(()) => self.status = "已复制到剪贴板。".into(),
            Err(e) => self.status = format!("复制失败：{e}").into(),
        }
        cx.notify();
    }

    /// 按当前格式选文件名；Markdown 译文用 .md，其余沿用 .txt。
    fn save_path(&self, ext: &str, prefix: &str) -> std::result::Result<PathBuf, String> {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let dir = crate::config::screenshot_dir().map_err(|e| e.to_string())?;
        Ok(dir.join(format!("{prefix}-{millis}.{ext}")))
    }

    fn save_text(&mut self, ext: &str, prefix: &str, cx: &mut Context<Self>) {
        let result = self.save_path(ext, prefix).and_then(|path| {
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

    fn save_txt(&mut self, cx: &mut Context<Self>) {
        self.save_text("txt", "Recognition", cx);
    }

    fn save_md(&mut self, cx: &mut Context<Self>) {
        self.save_text("md", "Recognition", cx);
    }

    /// 通用后台任务：成功则按格式写入正文，失败只在状态栏报告。
    /// `apply` 决定译文是覆盖 OCR 原文还是 Markdown 缓存。
    fn run_action<F, A>(
        &mut self,
        label: &'static str,
        action: Action,
        task: F,
        apply: A,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce() -> AppResult<String> + Send + 'static,
        A: FnOnce(&mut Self, String) + Send + 'static,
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
                        apply(this, text);
                        this.status = format!("{label}完成，正文已更新。").into();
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

    /// 表格键：识别出的 TableDoc 直接替换内嵌表格，基线随识别结果重置。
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
                match outcome {
                    Ok(doc) => {
                        this.table_view
                            .update(cx, |view, cx| view.replace_doc(doc, cx));
                        this.table_ready = true;
                        this.focus_table = this.mode == ResultMode::Table;
                        this.set_state(Action::Table, ActionState::Done);
                        this.status = "表格已就绪：在表格下方使用编辑与导出工具。".into();
                    }
                    Err(e) => {
                        this.set_state(Action::Table, ActionState::Failed);
                        this.status = format!("表格识别失败：{e}").into();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Markdown 键：原 LaTeX 公式键合并入此，首次点击才调用视觉识别。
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
            move |this, text| {
                this.markdown_text = Some(SharedString::from(text.clone()));
                this.body = SharedString::from(text);
            },
            cx,
        );
    }

    /// 按当前选中格式翻译正文；纯文本 / Markdown 走文本接口，表格按带
    /// rowspan/colspan 的 HTML 翻译后读回 TableDoc，行列与合并状态不变。
    fn translate(&mut self, cx: &mut Context<Self>) {
        let index = self.mode_index();
        if self.translations[index].is_some() {
            self.restore_translation(index, cx);
            return;
        }
        match self.mode {
            ResultMode::Text => {
                let source = self.plain_text.to_string();
                let original = self.plain_text.clone();
                self.run_action(
                    "翻译",
                    Action::Translate,
                    move || crate::translate::translate(&source),
                    move |this, text| {
                        if this.translations[0].is_none() {
                            this.translations[0] = Some(TranslationBackup::Text(original));
                        }
                        this.plain_text = SharedString::from(text.clone());
                        this.body = SharedString::from(text);
                    },
                    cx,
                );
            }
            ResultMode::Markdown => {
                let source = self.body.to_string();
                let original = self
                    .markdown_text
                    .clone()
                    .unwrap_or_else(|| self.body.clone());
                self.run_action(
                    "翻译",
                    Action::Translate,
                    move || crate::translate::translate_markdown(&source),
                    move |this, text| {
                        if this.translations[1].is_none() {
                            this.translations[1] = Some(TranslationBackup::Markdown(original));
                        }
                        this.markdown_text = Some(SharedString::from(text.clone()));
                        this.body = SharedString::from(text);
                    },
                    cx,
                );
            }
            ResultMode::Table => self.translate_table(cx),
        }
    }

    /// 表格译文仍是语义 HTML：失败时保留原表格，只更新状态栏。
    fn translate_table(&mut self, cx: &mut Context<Self>) {
        if self.in_flight {
            return;
        }
        if self.translations[2].is_some() {
            self.restore_translation(2, cx);
            return;
        }
        if !self.table_ready {
            self.status = "请先完成表格识别，再翻译表格。".into();
            cx.notify();
            return;
        }
        let original = self.table_view.read(cx).doc().clone();
        let source = table::to_html(&original);
        self.in_flight = true;
        self.set_state(Action::Translate, ActionState::Busy);
        self.status = "翻译中…".into();
        cx.notify();

        let background =
            cx.background_spawn(async move { crate::translate::translate_html_table(&source) });
        cx.spawn(async move |this, cx| {
            let outcome = background.await;
            let _ = this.update(cx, |this, cx| {
                this.in_flight = false;
                match outcome {
                    Ok(text) if text.trim().is_empty() => {
                        this.status = "翻译没有返回可识别内容。".into();
                        this.set_state(Action::Translate, ActionState::Failed);
                    }
                    Ok(text) => match table::from_html(&text) {
                        Some(doc) => {
                            if this.translations[2].is_none() {
                                this.translations[2] = Some(TranslationBackup::Table(original));
                            }
                            this.table_view
                                .update(cx, |view, cx| view.replace_doc(doc, cx));
                            this.set_state(Action::Translate, ActionState::Done);
                            this.status = "表格译文已载入，行列结构保持不变。".into();
                        }
                        None => {
                            this.status = "翻译失败：译文不是可识别的表格文本。".into();
                            this.set_state(Action::Translate, ActionState::Failed);
                        }
                    },
                    Err(e) => {
                        this.status = format!("翻译失败：{e}").into();
                        this.set_state(Action::Translate, ActionState::Failed);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn on_close(&mut self, _: &CloseRecognition, window: &mut Window, _cx: &mut Context<Self>) {
        window.remove_window();
    }

    fn on_select_text(&mut self, _: &SelectTextMode, _window: &mut Window, cx: &mut Context<Self>) {
        self.select_mode(ResultMode::Text, cx);
    }

    fn on_select_markdown(
        &mut self,
        _: &SelectMarkdownMode,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_mode(ResultMode::Markdown, cx);
    }

    fn on_select_table(
        &mut self,
        _: &SelectTableMode,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_mode(ResultMode::Table, cx);
    }

    fn on_translate(
        &mut self,
        _: &RecognizeTranslate,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.translate(cx);
    }

    fn on_copy(&mut self, _: &CopyRecognition, _window: &mut Window, cx: &mut Context<Self>) {
        self.copy_text(cx);
    }

    fn on_save(&mut self, _: &SaveRecognition, _window: &mut Window, cx: &mut Context<Self>) {
        match self.mode {
            ResultMode::Text => self.save_txt(cx),
            ResultMode::Markdown => self.save_md(cx),
            // 与表格编辑窗口的 Ctrl+S 保持一致：导出 XLSX。
            ResultMode::Table => self.table_view.update(cx, |table, cx| table.save_xlsx(cx)),
        }
    }

    /// 单选项 / 动作通用的按钮。选中态用强调色常驻显示，不靠 hover 表达。
    fn toolbar_button(
        id: &'static str,
        label: &'static str,
        selected: bool,
        state: ActionState,
        enabled: bool,
        cx: &mut Context<Self>,
        handler: impl Fn(&mut Self, &MouseDownEvent, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl IntoElement {
        let (bg, fg) = if selected {
            (theme::accent(), theme::on_accent())
        } else {
            match state {
                // 强调色只留给「当前选中」：已完成用 ✓ 表达，绝不能再给
                // 同样的底色，否则切换单选项后旧按钮看起来仍是选中态。
                ActionState::Idle | ActionState::Done => {
                    (theme::elevated_surface(), theme::primary_fg())
                }
                ActionState::Busy => (theme::active_background(), theme::secondary_fg()),
                ActionState::Failed => (theme::elevated_surface(), theme::secondary_fg()),
            }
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
        if self.focus_table && self.mode == ResultMode::Table {
            self.focus_table = false;
            let handle = gpui::Focusable::focus_handle(self.table_view.read(cx), cx);
            window.defer(cx, move |window, cx| window.focus(&handle, cx));
        }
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
        let content: gpui::AnyElement = if self.mode == ResultMode::Table {
            // 表格编辑器自己负责表格区、底部工具栏和状态栏。
            div()
                .flex_1()
                .min_h(px(0.))
                .child(self.table_view.clone())
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h(px(0.))
                .p(px(12.))
                .child(
                    Textarea::new(&self.text)
                        .h_full()
                        .text_size(px(14.))
                        .text_color(theme::primary_fg()),
                )
                .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::surface_solid())
            .text_color(theme::primary_fg())
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_close))
            .on_action(cx.listener(Self::on_select_text))
            .on_action(cx.listener(Self::on_select_markdown))
            .on_action(cx.listener(Self::on_select_table))
            .on_action(cx.listener(Self::on_translate))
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
                    .child(Self::toolbar_button(
                        "rec-text",
                        "纯文本",
                        self.mode == ResultMode::Text,
                        ActionState::Idle,
                        enabled,
                        cx,
                        |this, _, _, cx| this.select_mode(ResultMode::Text, cx),
                    ))
                    .child(Self::toolbar_button(
                        "rec-markdown",
                        "Markdown",
                        self.mode == ResultMode::Markdown,
                        self.state_of(Action::Markdown),
                        enabled,
                        cx,
                        |this, _, _, cx| this.select_mode(ResultMode::Markdown, cx),
                    ))
                    .child(Self::toolbar_button(
                        "rec-table",
                        "表格",
                        self.mode == ResultMode::Table,
                        self.state_of(Action::Table),
                        enabled,
                        cx,
                        |this, _, _, cx| this.select_mode(ResultMode::Table, cx),
                    ))
                    .child(Self::toolbar_button(
                        "rec-translate",
                        "翻译",
                        false,
                        self.state_of(Action::Translate),
                        enabled,
                        cx,
                        |this, _, _, cx| this.translate(cx),
                    )),
            )
            .child(content)
            // 表格模式由内嵌编辑器渲染自己的工具栏/状态栏，不再叠加文字工具。
            .when(self.mode != ResultMode::Table, |el| {
                el.child(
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
                                .child(Self::toolbar_button(
                                    "rec-copy",
                                    "复制",
                                    false,
                                    ActionState::Idle,
                                    true,
                                    cx,
                                    |this, _, _, cx| this.copy_text(cx),
                                ))
                                .child(Self::toolbar_button(
                                    "rec-save",
                                    if self.mode == ResultMode::Markdown {
                                        "另存为 MD"
                                    } else {
                                        "保存 TXT"
                                    },
                                    false,
                                    ActionState::Idle,
                                    true,
                                    cx,
                                    |this, _, _, cx| {
                                        if this.mode == ResultMode::Markdown {
                                            this.save_md(cx);
                                        } else {
                                            this.save_txt(cx);
                                        }
                                    },
                                )),
                        ),
                )
            })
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
                view.plain_text = SharedString::from(text.clone());
                view.body = SharedString::from(text.clone());
                view.markdown_text = None;
                view.mode = ResultMode::Text;
                view.translations = [None, None, None];
                view.table_ready = false;
                view.table_view.update(cx, |table, cx| table.clear_doc(cx));
                view.table = ActionState::Idle;
                view.markdown = ActionState::Idle;
                view.translate = ActionState::Idle;
                view.in_flight = false;
                view.status =
                    "默认纯文本；切到 Markdown / 表格才会识别，翻译按当前格式处理，再点翻译可还原。"
                        .into();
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
    let opened = cx.open_window_sync(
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
            let input = cx.new(|cx| InputState::new(window, cx));
            let table_view = cx.new(|cx| TableWindowView::new_embedded(cx, empty_doc(), input));
            cx.new(|cx| RecognitionWindowView::new(cx, text, crop, textarea, table_view))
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
