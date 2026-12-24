//! Settings window, laid out like the Citepix settings window: one caption
//! (logo + title + centred search) in the component title bar, a 200px
//! navigation pane with a global reset, and pages built from rounded row
//! sections.
//!
//! Only pages whose settings this build can actually honour carry controls;
//! the rest say so in a disabled row instead of offering dead switches.

mod about;
mod annotation;
mod chrome;
mod general;
mod history;
mod hotkeys;
pub(crate) mod model;
mod output;
mod persist;
mod pin_page;
mod record;
mod screenshot;
pub(crate) mod system;
pub mod text_input;
mod text_style;
mod translate;
pub mod widgets;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

use gpui::{
    App, AsyncApp, Bounds, Context, CursorStyle, Entity, FocusHandle, Focusable, FontWeight,
    ImageSource, MouseButton, RenderImage, SharedString, Subscription, Window, WindowBounds,
    WindowHandle, WindowOptions, canvas, deferred, div, img, prelude::*, px, size,
};

use crate::config::{CloudApi, RecognitionProvider, Settings};
use crate::history::{HistoryRecord, HistoryStore};
use crate::hotkey::{self, Hotkey, HotkeyAction, HotkeyBindings};
use crate::overlay::{theme, toolbar};
use about::UpdateState;
use annotation::AnnotationState;
use chrome::{DROPDOWN_TOP, INLINE_FIELD_W};
use general::{DataState, LANGUAGES};
use history::HistoryState;
use hotkeys::HotkeyState;
use model::{Page, RowMeta};
use output::{OutputState, parse_u32_clamped, rgba_hex};
use pin_page::PinPageState;
use record::RecordState;
use screenshot::ScreenshotState;
use text_input::TextInput;
use translate::{EngineStatusState, TranslateState};
use widgets::{CONTENT_MAX_W, TOOLBAR_COLUMNS};

thread_local! {
    static SETTINGS_WINDOW: RefCell<Option<WindowHandle<SettingsView>>> = const { RefCell::new(None) };
    static KEYS_BOUND: Cell<bool> = const { Cell::new(false) };
}

/// Opens the window, or raises the one already open. Called from the tray.
pub fn open(cx: &mut App) {
    bind_keys(cx);

    if let Some(handle) = SETTINGS_WINDOW.with(|slot| *slot.borrow()) {
        let raised = handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok();
        if raised {
            return;
        }
        // The user closed it; the handle is stale.
        SETTINGS_WINDOW.with(|slot| *slot.borrow_mut() = None);
    }

    let bounds = Bounds::centered(None, size(px(1000.), px(720.)), cx);
    let opened = cx.open_window_sync(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // The component title bar draws itself over the whole client area
            // (`appears_transparent` hides the OS caption) and owns dragging
            // through its own `WindowControlArea::Drag` plus
            // `start_window_move`; the min/max/close controls are part of the
            // component. The sizing frame is kept by `is_resizable`, and the
            // minimum size is unchanged.
            focus: true,
            show: true,
            is_movable: true,
            is_resizable: true,
            is_minimizable: true,
            window_min_size: Some(size(px(860.), px(560.))),
            ..gpui_kit::component::TitleBar::window_options()
        },
        |window, cx| cx.new(|cx| SettingsView::new(window, cx)),
    );

    match opened {
        Ok(handle) => {
            // Populate the embedded history grid up front so the History page
            // shows real thumbnails even when reached without a nav click.
            handle
                .update(cx, |view, window, cx| {
                    view.load_history_on_open(cx);
                    // 关窗即通知安装包下载任务收尾：轮询任务立刻退出，worker
                    // 在每次进度回调里跳过上报。闭包持有与 view 同一个 Arc，
                    // 覆盖窗口打开之后才启动的下载。
                    let download_cancel = view.updater.download_cancel();
                    // 点过热键输入框后直接关窗也要立刻收钩子：否则录制钩子会
                    // 继续吞掉可绑定的按键，直到 10 秒超时才被撤下。递增代号让
                    // 旧超时任务发现失效，不再碰新窗口的录制状态。
                    window.on_window_should_close(cx, move |_, cx| {
                        download_cancel.store(true, Ordering::Release);
                        hotkeys::stop_recording_on_close();
                        cx.refresh_windows();
                        true
                    });
                })
                .ok();
            SETTINGS_WINDOW.with(|slot| *slot.borrow_mut() = Some(handle))
        }
        Err(e) => eprintln!("settings window: {e}"),
    }
}

/// Routed from the hidden window's message loop; the recording hook posts raw
/// virtual keys because gpui never reports PrtSc as a keystroke.
pub fn on_hotkey_recorded(cx: &mut App, hotkey: Hotkey) {
    let Some(handle) = SETTINGS_WINDOW.with(|slot| *slot.borrow()) else {
        // No window to receive it — do not leave the recorder swallowing keys.
        crate::platform::stop_recording();
        return;
    };
    if handle
        .update(cx, |view, _, cx| view.hotkey_recorded(hotkey, cx))
        .is_err()
    {
        crate::platform::stop_recording();
    }
}

fn bind_keys(cx: &mut App) {
    if KEYS_BOUND.with(|b| b.get()) {
        return;
    }
    cx.bind_keys(text_input::key_bindings());
    cx.bind_keys(history::key_bindings());
    KEYS_BOUND.with(|b| b.set(true));
}

/// The dropdown currently open, if any — only one overlays the page at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectId {
    Language,
    StrokeWidth,
    MosaicBlock,
    BadgeSize,
    WaterPosition,
    WaterOpacity,
    WaterScale,
    ExportFormat,
    ExportQuality,
    // 旧「智能选区」行的 id，已被 ElementDetection 取代，保留以兼容历史引用。
    #[allow(dead_code)]
    SmartSelection,
    AutoScrollInterval,
    AutoScrollNotches,
    HistoryRetention,
    HistoryLimit,
    HistoryDisk,
    Appearance,
    HistoryFilter,
    // 输出页的拼图 / PDF 默认设置。
    CollageDirection,
    CollageSizing,
    PdfStitching,
    PdfTemplate,
    PdfExportMode,
    PdfPaperSize,
    PdfOrientation,
    // 截屏页新增的下拉；SmartSelection 保留给旧id，元素检测改用一个新id。
    CaptureMode,
    LongCaptureAutoStart,
    LeftDoubleClick,
    MiddleClick,
    ClickOutside,
    ElementDetection,
    ToolbarPosition,
    PanelPosition,
    SelectionBorderStyle,
    // 标注页「文字样式」分组的下拉。
    TextAlign,
    TextFrame,
    BubbleBody,
    // 贴图页下拉。
    PinLock,
    PinGroupSwitch,
    PinAutoJoin,
    PinToolbarPosition,
    PinPanelPosition,
    PinZoomMode,
    // 云服务多 API：识别引擎选择（本地 / 某条已保存 API，合并成一个下拉）。
    OcrProvider,
    TranslationProvider,
    // 文本识别页：本地翻译模型档位、本地翻译方向、本地模型空闲卸载。
    LocalMtTier,
    LocalMtDirection,
    LocalModelIdle,
    // 录屏页。
    RecordEncoder,
    RecordFps,
    RecordQuality,
    RecordCountdown,
    RecordAfterStop,
    RecordFormat,
}

pub struct SettingsView {
    page: Page,
    settings: Settings,
    /// 上一次由本页落盘时的配置基线。`persist()` 逐字段比较 `settings` 与它，
    /// 差异即为本页真正改过的字段；相同字段保留其它窗口写入的最新值。
    /// 每次保存成功后前移，避免「改回原值」被误判成从未编辑过。
    baseline: Settings,
    /// 仅全局重置时置位：默认配置可能恰好等于开窗基线，此时逐字段差异无法
    /// 区分「重置」与「没碰过」，必须强制整份采用快照让重置落盘。单页重置
    /// 改用 `force_page`，不置这个全局开关。
    force_snapshot: bool,
    /// 单页重置时置为本页：`settings_persist_merge` 常规合并完成后，把本页
    /// 字段无条件采用快照值。重置前的值恰好等于默认值时差异判断会失效，靠
    /// 此强制让重置真正落盘；只覆盖本页字段，不回滚其它窗口的共享值。
    force_page: Option<Page>,
    /// 外观下拉的全部选项（gpui-kit registry 里的主题名，默认两项在前），开窗时取样一次。
    theme_options: Vec<(String, String)>,
    status: SharedString,
    status_error: bool,
    open_select: Option<SelectId>,
    autostart: bool,
    search: Entity<TextInput>,
    /// Focus target for the window root, used to route the History page's
    /// keyboard shortcuts while its gallery is visible.
    focus_handle: FocusHandle,
    /// The global reset asks for a second click; a single stray press must not
    /// wipe every setting.
    confirm_reset_all: bool,
    /// Hotkey page: recording session.
    hotkeys: HotkeyState,
    /// About page: update check / installer download.
    updater: UpdateState,
    /// History page: embedded gallery.
    history: HistoryState,
    /// Data page: sizes and clear confirmation.
    data: DataState,
    /// Resources page: cached OCR engine status.
    engine: EngineStatusState,
    /// 本地翻译模型下载进度的刷新循环是否在跑（下载本身在 `local_mt` 的
    /// 全局后台线程里，关窗不中断）。
    local_mt_poll: bool,
    /// Translate page: API record form.
    translate: TranslateState,
    /// Output page: text inputs.
    output: OutputState,
    /// Pin page: numeric inputs.
    pin_page: PinPageState,
    /// Screenshot page: border inputs, customise panel.
    screenshot: ScreenshotState,
    /// Annotation page: text-style inputs.
    annotation: AnnotationState,
    /// Record page: filename input, download / probe refresh.
    record: RecordState,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = crate::config::get();
        let theme_options = theme::available_themes();
        let mut subscriptions = Vec::new();
        let translate = TranslateState::new(&settings, window, cx, &mut subscriptions);
        let output = OutputState::new(&settings, cx, &mut subscriptions);
        let search = cx.new(|cx| TextInput::new(cx, "", "搜索所有配置…", false).flat());
        let pin_page = PinPageState::new(&settings, cx, &mut subscriptions);
        let screenshot = ScreenshotState::new(&settings, cx, &mut subscriptions);
        let annotation = AnnotationState::new(&settings, cx, &mut subscriptions);
        let record = RecordState::new(&settings, cx, &mut subscriptions);

        // Search only filters what is drawn; nothing is written.
        subscriptions.push(cx.observe(&search, |this, _, cx| {
            this.confirm_reset_all = false;
            cx.notify();
        }));
        // 标题栏搜索框的外框画在本视图里（输入框本身是 flat），聚焦状态变化时
        // 要重绘本视图，边框才能在强调色和普通边框之间切换。
        let search_focus = search.read(cx).focus_handle(cx);
        subscriptions.push(cx.on_focus(&search_focus, window, |_, _, cx| cx.notify()));
        subscriptions.push(cx.on_blur(&search_focus, window, |_, _, cx| cx.notify()));

        Self {
            page: Page::General,
            baseline: settings.clone(),
            settings,
            force_snapshot: false,
            force_page: None,
            theme_options,
            status: SharedString::default(),
            status_error: false,
            open_select: None,
            autostart: system::autostart_enabled(),
            search,
            focus_handle: cx.focus_handle(),
            confirm_reset_all: false,
            hotkeys: HotkeyState::new(),
            updater: UpdateState::new(),
            history: HistoryState::new(window),
            data: DataState::new(),
            engine: EngineStatusState::new(),
            local_mt_poll: false,
            translate,
            output,
            pin_page,
            screenshot,
            annotation,
            record,
            _subscriptions: subscriptions,
        }
    }

    fn ok(&mut self, text: impl Into<SharedString>) {
        self.status = text.into();
        self.status_error = false;
    }

    fn fail(&mut self, text: impl Into<SharedString>) {
        self.status = text.into();
        self.status_error = true;
    }

    fn go_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.open_select = None;
        self.screenshot.customize_panel_open = false;
        self.confirm_reset_all = false;
        self.translate.http_warn_confirm = false;
        // Leaving/entering a page disarms any pending destructive confirmation.
        self.history.disarm_confirms();
        self.search.update(cx, |input, cx| input.set_text("", cx));
        if self.page == Page::History {
            // Keep keyboard shortcuts (Ctrl+C / Delete / Ctrl+A / F5) routed to
            // the gallery as soon as the page opens.
            window.focus(&self.focus_handle, cx);
            // Load records + decode thumbnails on entry so the grid is never a
            // blank page. Refreshing again is harmless (sequence-guarded).
            self.reload_history(cx);
            // Keep the grid in sync with captures saved elsewhere while the
            // page stays open; the task stops itself when we leave the page.
            self.start_history_poll(cx);
        }
        if self.page == Page::Annotation {
            // 截图 / 贴图编辑器可能在开窗期间写回过文字样式，进页时同步一次。
            self.refresh_text_style_from_config(cx);
        }
        if self.page == Page::Resources {
            // Model files may have changed since the window opened; sample once
            // on entry instead of gating every frame on a filesystem walk.
            self.refresh_engine_status(true, cx);
        }
        if self.page == Page::Translation {
            // 关窗期间仍在下载本地翻译模型：回到本页时接着刷新进度。
            self.start_local_mt_poll(cx);
        }
        if self.page == Page::Record {
            // 关窗期间仍在下载 / 检测：回到本页时接着刷新。
            self.start_record_poll(cx);
        }
        cx.notify();
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let search_focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let query = self.search.read(cx).text().trim().to_string();
        let searching = !query.is_empty();
        // One search per frame feeds both the result count and the list.
        let hits = if searching {
            model::search(&query)
        } else {
            Vec::new()
        };

        let header = if searching {
            let n = hits.len();
            self.heading(
                "搜索结果",
                format!("在所有页面中匹配「{query}」，共 {n} 项；点击可跳转到来源页面。"),
                false,
                cx,
            )
            .into_any_element()
        } else {
            self.heading(self.page.title(), self.page.desc(), true, cx)
                .into_any_element()
        };
        let body = if searching {
            self.search_results(&hits, cx)
        } else {
            self.page_body(cx)
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(widgets::page_bg())
            .text_color(theme::primary_fg())
            .track_focus(&self.focus_handle)
            .when(
                self.page == Page::History && !searching && !search_focused,
                |el| el.key_context(history::KEY_CONTEXT),
            )
            .on_action(cx.listener(Self::history_action_copy))
            .on_action(cx.listener(Self::history_action_delete))
            .on_action(cx.listener(Self::history_action_refresh))
            .on_action(cx.listener(Self::history_action_select_all))
            .child(self.titlebar(search_focused))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(0.))
                    .child(self.nav(cx))
                    .child(
                        div().flex_1().h_full().flex().flex_col().child(
                            div()
                                .id("settings-page")
                                .flex_1()
                                .overflow_y_scroll()
                                .px(px(24.))
                                .pb(px(24.))
                                .child({
                                    // 表单页保持一列可读宽度；历史图片是数据视图，
                                    // 让宫格跟着窗口变宽，多放几列，而不是停在 760。
                                    let content = div().w_full().flex().flex_col().child(header);
                                    if self.page == Page::History {
                                        content.child(body)
                                    } else {
                                        content.max_w(px(CONTENT_MAX_W)).child(body)
                                    }
                                }),
                        ),
                    ),
            )
    }
}
