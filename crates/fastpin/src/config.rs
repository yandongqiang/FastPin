//! `settings.json` in `%LOCALAPPDATA%\FastPin`. Cached after the first read;
//! `save` swaps the cache so the settings window takes effect without a restart.
//!
//! The API key is deliberately absent: it stays in the Windows credential
//! vault, shared with the C# build. See `translate::api_key`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};

use serde::{Deserialize, Serialize};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_Pictures, FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};

use crate::error::{Error, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub ocr: Ocr,
    pub translation: Translation,
    pub screenshot: Screenshot,
    /// 「贴图」页的默认行为；与截屏工具栏设置分开保存。
    pub pin: Pin,
    pub history: History,
    pub hotkeys: Hotkeys,
    /// UI 外观：gpui-kit 主题注册名（themes 目录里各 `themes` 条目的 `name`，
    /// 如 `"Ayu Light"`，以及默认 `"Default Light"` / `"Default Dark"`），默认
    /// `"Default Light"`。纯字符串保持配置文件可手改；未知值在启动时回退到
    /// 默认浅色主题，不会让整个配置文件失效。
    pub appearance: String,
    /// 「常规」页的「以管理员启动」。勾选后：手动启动走 UAC 自提升，开机启动
    /// 改用最高权限计划任务（Run 注册表项无法提权）。只影响下一次启动，运行
    /// 中切换不会立刻提权当前进程。默认关闭。
    pub run_as_admin: bool,
    /// 「文本识别」页的「本地模型空闲卸载」：本地 OCR 模型与本地翻译引擎
    /// （llama-server）最后一次使用后保留多少秒再释放。0 = 用完立即卸载。
    /// 只取 [`LOCAL_MODEL_IDLE_CHOICES`] 里的值；手改成其它数字时按最近的
    /// 档位处理（见 [`local_model_idle_choice`]），旧配置缺这个键按 60 秒。
    pub local_model_idle_seconds: u32,
    /// 「录屏」页。
    pub record: Record,
}

/// 「本地模型空闲卸载」的可选档位（秒）：立即 / 30 秒 / 1 分钟 / 5 分钟 /
/// 15 分钟。不提供「永不」：常驻托盘的程序不该一直占着模型内存。
pub const LOCAL_MODEL_IDLE_CHOICES: [u32; 5] = [0, 30, 60, 300, 900];
/// 默认 1 分钟，与之前写死的 60 秒一致。
pub const DEFAULT_LOCAL_MODEL_IDLE_SECONDS: u32 = 60;

/// 把任意秒数归到最近的档位；距离相同取较短的一档（更省内存）。
pub fn local_model_idle_choice(secs: u32) -> u32 {
    LOCAL_MODEL_IDLE_CHOICES
        .iter()
        .copied()
        .min_by_key(|c| (c.abs_diff(secs), *c))
        .unwrap_or(DEFAULT_LOCAL_MODEL_IDLE_SECONDS)
}

/// 当前生效的空闲卸载时长。每次调用都读最新配置，设置页改完立即生效。
pub fn local_model_idle() -> std::time::Duration {
    std::time::Duration::from_secs(u64::from(local_model_idle_choice(
        get().local_model_idle_seconds,
    )))
}

/// gpui-kit 默认浅色变体在 `ThemeRegistry` 里的注册名，也是 `appearance` 的默认值。
pub const DEFAULT_APPEARANCE: &str = "Default Light";
/// gpui-kit 默认深色变体的注册名，仅供 light/dark 布尔入口与下拉回退使用。
pub const DEFAULT_DARK_APPEARANCE: &str = "Default Dark";

/// 旧版 `dark()` 的明暗启发式：真实变体的明暗由 `ThemeConfig.mode` 决定，
/// 这里只按名字猜测，供纯逻辑调用方与测试兼容，UI 不再依赖。
#[cfg(test)]
pub fn appearance_dark(name: &str) -> bool {
    name.trim().to_ascii_lowercase().contains("dark")
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ocr: Ocr::default(),
            translation: Translation::default(),
            screenshot: Screenshot::default(),
            pin: Pin::default(),
            history: History::default(),
            hotkeys: Hotkeys::default(),
            appearance: DEFAULT_APPEARANCE.into(),
            run_as_admin: false,
            local_model_idle_seconds: DEFAULT_LOCAL_MODEL_IDLE_SECONDS,
            record: Record::default(),
        }
    }
}

impl Settings {
    /// 仅按名字猜测明暗，供纯逻辑调用方与测试兼容；真实变体的明暗由
    /// 应用主题时的 `ThemeConfig.mode` 决定，UI 不再依赖这里。
    #[cfg(test)]
    pub fn dark(&self) -> bool {
        appearance_dark(&self.appearance)
    }
}

/// Stored the way the settings page shows them ("Ctrl+Alt+A"), so the file
/// stays hand-editable. An unparsable entry falls back to its default rather
/// than leaving the action unbound; see `hotkey::HotkeyBindings::from_settings`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Hotkeys {
    pub region: String,
    pub copy_only: String,
    pub fullscreen: String,
    /// 开始录屏（打开选区进入录屏模式）；录制中再按一次就是停止。
    pub record: String,
    /// 划词翻译：把当前选中的文字翻译后在浮窗中显示。
    pub translate_selection: String,
    /// 贴图剪贴板内容：直接把剪贴板里的图片 / 文本 / 文件创建为贴图。
    pub pin_clipboard: String,
    /// 贴图选中内容（万能贴图）：复制其它应用里选中的文本 / 图片 / 文件后贴图。
    pub pin_selection: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            region: "Ctrl+Alt+A".into(),
            copy_only: "Ctrl+Alt+W".into(),
            fullscreen: "PrtSc".into(),
            record: "Ctrl+Alt+R".into(),
            translate_selection: "Ctrl+Alt+T".into(),
            pin_clipboard: "Ctrl+Alt+P".into(),
            pin_selection: "Ctrl+Alt+Shift+P".into(),
        }
    }
}

/// 录屏导出容器：MP4 保留音轨，GIF / WebP 为无声动图。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecordFormat {
    #[default]
    Mp4,
    Gif,
    Webp,
}

impl RecordFormat {
    pub const ALL: [Self; 3] = [Self::Mp4, Self::Gif, Self::Webp];

    /// 配置 `record.format` 里的写法；未知值归到 MP4。
    pub fn from_key(key: &str) -> Self {
        let key = key.trim();
        if key.eq_ignore_ascii_case("gif") {
            Self::Gif
        } else if key.eq_ignore_ascii_case("webp") {
            Self::Webp
        } else {
            Self::Mp4
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Gif => "gif",
            Self::Webp => "webp",
        }
    }

    /// 文件扩展名（不含点）。
    pub fn extension(self) -> &'static str {
        self.key()
    }

    /// 错误提示里的简短名称。
    pub fn name(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4",
            Self::Gif => "GIF",
            Self::Webp => "WebP",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4 视频（含声音）",
            Self::Gif => "GIF 动图（无声）",
            Self::Webp => "WebP 动图（无声）",
        }
    }
}

/// 「录屏」页。全部带默认值，旧配置缺这一组时按默认处理，不需要迁移。
/// 字符串类的值保持可手改；未知值在使用处归到默认档（见 `record::cmdline`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Record {
    /// 15 / 24 / 30 / 60；其它值归到最近的一档。
    pub fps: u32,
    /// `smooth` / `standard` / `high`。
    pub quality: String,
    pub show_cursor: bool,
    pub system_audio: bool,
    pub microphone: bool,
    /// 0 / 3 / 5 秒。
    pub countdown: u32,
    /// `None` = `视频\FastPin`。
    pub save_dir: Option<PathBuf>,
    /// 支持 `{date}` / `{time}` / `{datetime}`，空白按默认。
    pub filename_template: String,
    /// `notify` / `openFolder` / `copyFile`。
    pub after_stop: String,
    /// `auto` / `nvenc` / `qsv` / `amf` / `mf` / `x264`。
    pub encoder: String,
    /// 录制时在区域外画一圈录制框。
    pub show_frame: bool,
    /// 导出格式：`mp4` / `gif` / `webp`；未知值按 `mp4`。
    pub format: String,
}

pub const DEFAULT_RECORD_FILENAME_TEMPLATE: &str = "FastPin_Rec_{date}_{time}";
pub const RECORD_FPS_CHOICES: [u32; 4] = [15, 24, 30, 60];
pub const RECORD_COUNTDOWN_CHOICES: [u32; 3] = [0, 3, 5];

impl Default for Record {
    fn default() -> Self {
        Self {
            fps: 30,
            quality: "standard".into(),
            show_cursor: true,
            system_audio: true,
            microphone: false,
            countdown: 3,
            save_dir: None,
            filename_template: DEFAULT_RECORD_FILENAME_TEMPLATE.into(),
            after_stop: "notify".into(),
            encoder: "auto".into(),
            show_frame: true,
            format: "mp4".into(),
        }
    }
}

/// 最近的一档；距离相同取较小的一档。
fn nearest_choice(choices: &[u32], v: u32) -> u32 {
    choices
        .iter()
        .copied()
        .min_by_key(|c| (c.abs_diff(v), *c))
        .unwrap_or(v)
}

impl Record {
    pub fn fps_choice(&self) -> u32 {
        nearest_choice(&RECORD_FPS_CHOICES, self.fps)
    }

    pub fn countdown_choice(&self) -> u32 {
        nearest_choice(&RECORD_COUNTDOWN_CHOICES, self.countdown)
    }

    pub fn format_choice(&self) -> RecordFormat {
        RecordFormat::from_key(&self.format)
    }

    pub fn effective_template(&self) -> &str {
        let t = self.filename_template.trim();
        if t.is_empty() {
            DEFAULT_RECORD_FILENAME_TEMPLATE
        } else {
            t
        }
    }

    /// 展开文件名模板（不含扩展名），规则与截图的 [`Export::expand_name_for`] 相同。
    pub fn expand_name_for(&self, date: &str, time: &str, parent: Option<&Path>) -> String {
        let datetime = format!("{date}_{time}");
        let expanded = self
            .effective_template()
            .replace("{date}", date)
            .replace("{time}", time)
            .replace("{datetime}", &datetime);
        sanitize_stem_with_budget(
            &expanded,
            stem_budget(parent, self.format_choice().extension()),
        )
    }
}

// Auto-start is deliberately not here: the `Run` registry value is the truth,
// and a copy in this file would desync the moment the user removes that entry
// from Task Manager. See `settings::autostart`.

/// Which engine a feature uses: the bundled local model or one of the saved
/// cloud APIs. Persisted as `local` / `cloud` so the file stays hand-editable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum RecognitionProvider {
    #[default]
    Local,
    Cloud,
}

/// One saved cloud API record from 设置 → 云服务. Filling in the form and
/// clicking 保存 creates a record; OCR and translation each pick a record by
/// id. Kept independent so changing one feature never rewrites the other.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CloudApi {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub model: String,
    pub target_language: String,
    pub prompt: String,
    pub timeout_seconds: u32,
    /// Two-click acknowledgement that the key may be sent over plaintext HTTP.
    pub allow_insecure_http: bool,
}

impl Default for CloudApi {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            base_url: String::new(),
            model: "gpt-4o-mini".into(),
            target_language: "zh-CN".into(),
            prompt: String::new(),
            timeout_seconds: 30,
            allow_insecure_http: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Ocr {
    /// Overrides the default `<exe dir>\models\ocr`.
    pub models_dir: Option<PathBuf>,
    /// 本地识别 or 云端识别。默认本地，保持旧配置行为。
    pub provider: RecognitionProvider,
    /// provider == Cloud 时使用的云端 API id；指向 `translation.apis` 里的记录。
    pub api_id: String,
}

impl Default for Ocr {
    fn default() -> Self {
        Self {
            models_dir: None,
            provider: RecognitionProvider::Local,
            api_id: String::new(),
        }
    }
}

/// Defaults match the C# `AppConfig` so both builds behave the same when the
/// file is missing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Translation {
    /// Legacy inline fields, kept so an old settings.json keeps working before
    /// the user visits 云服务. `parse` migrates them into `apis` on first load.
    pub base_url: String,
    pub model: String,
    pub target_language: String,
    pub prompt: String,
    pub timeout_seconds: u32,
    /// Explicit, persisted acknowledgement that the API Key may be sent over
    /// plaintext HTTP. Confirmation is a two-click action in 设置 → 云服务; the
    /// runtime refuses to send a key over `http://` while this is false.
    pub allow_insecure_http: bool,
    /// All saved cloud API records. Shared by OCR and translation.
    pub apis: Vec<CloudApi>,
    /// 本地轻量模型（`local_mt`，仅中英）or 云端某个 API。
    pub provider: RecognitionProvider,
    /// provider == Cloud 时使用的云端 API id。
    pub api_id: String,
    /// provider == Local 时的本地模型设置。
    pub local: LocalTranslation,
}

/// 本地翻译（llama-server 子进程）的设置。旧配置没有这一节，按默认值处理，
/// 不需要迁移。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LocalTranslation {
    /// 模型档位：`lite`（轻量・仅中英，Haidass）或 `standard`（标准・多语言，
    /// Hy-MT3）。未知值按 `lite` 处理。
    pub tier: String,
    /// `auto`（中→英、英→中）/ `zh-CN`（总是译成简体中文）/ `en`（总是译成英文）。
    pub direction: String,
}

impl Default for LocalTranslation {
    fn default() -> Self {
        Self {
            tier: "lite".into(),
            direction: "auto".into(),
        }
    }
}

impl Default for Translation {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            model: "gpt-4o-mini".into(),
            target_language: "zh-CN".into(),
            prompt: String::new(),
            timeout_seconds: 30,
            allow_insecure_http: false,
            apis: Vec::new(),
            provider: RecognitionProvider::Cloud,
            api_id: String::new(),
            local: LocalTranslation::default(),
        }
    }
}

impl Translation {
    /// 解析未显式指定 API 时的兜底：优先选中 `api_id` 指向的记录，否则取
    /// 第一条，最后才回退到仍保留在内嵌字段里的旧配置。这样老用户升级后
    /// 不用重新填地址也能继续翻译。
    pub fn selected_api(&self) -> Option<&CloudApi> {
        if !self.api_id.is_empty()
            && let Some(api) = self.apis.iter().find(|a| a.id == self.api_id)
        {
            return Some(api);
        }
        if let Some(first) = self.apis.first() {
            return Some(first);
        }
        None
    }

    /// 按 id 找一条 API；id 为空时返回第一条。
    pub fn api(&self, id: &str) -> Option<&CloudApi> {
        if id.is_empty() {
            return self.apis.first();
        }
        self.apis.iter().find(|a| a.id == id)
    }

    /// 生成不重复的新 id：api-<序号>，跳过已占用的编号。
    pub fn next_api_id(&self) -> String {
        let mut n = 1;
        loop {
            let id = format!("api-{n}");
            if !self.apis.iter().any(|a| a.id == id) {
                return id;
            }
            n += 1;
        }
    }

    /// 首次从旧配置迁移：内嵌地址还在、`apis` 为空时，把旧字段包装成一条
    /// 记录，让旧设置继续可用；之后界面保存会改写 `apis`，不再回写内嵌字段。
    pub fn migrate_legacy(&mut self) {
        if self.apis.is_empty() && !self.base_url.trim().is_empty() {
            let api = CloudApi {
                id: "api-1".into(),
                name: "默认 API".into(),
                base_url: self.base_url.clone(),
                model: self.model.clone(),
                target_language: self.target_language.clone(),
                prompt: self.prompt.clone(),
                timeout_seconds: self.timeout_seconds,
                allow_insecure_http: self.allow_insecure_http,
            };
            self.apis.push(api);
            self.api_id = "api-1".into();
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Screenshot {
    /// Toolbar ids the user turned off. Empty keeps every tool on the bar,
    /// which is what the build did before this field existed — the C# default
    /// of hiding four tools would silently remove two working ones here.
    pub hidden_toolbar_items: Vec<String>,
    /// Where 保存 writes. `None` means `Pictures\FastPin`; see `screenshot_dir`.
    pub save_dir: Option<PathBuf>,
    pub annotation: Annotation,
    /// 文字 / 气泡工具的默认样式（字号、粗体、对齐、文字颜色、轮廓、边框、
    /// 主体、圆角）。截图 / 贴图编辑器在会话结束时写回；设置「截图」页的
    /// 「文字样式」各行也能改，落盘时逐字段合并，谁最后改的哪一项就留谁的。
    pub text_style: TextStyle,
    /// Exported-image watermark (text and/or image). Empty by default — the
    /// export composite only touches the image when this is visible.
    pub watermark: Watermark,
    /// How the region picker snaps to windows. See [`SmartSelectionMode`].
    pub smart_selection: SmartSelectionMode,
    /// Auto-scroll cadence for long screenshots. See [`AutoScroll`].
    pub auto_scroll: AutoScroll,
    /// Encoded-file format, quality and name for 保存 / export.
    pub export: Export,
    /// Static image collage settings (direction, spacing, border, grid).
    pub collage: CollageSettings,
    /// PDF export settings (paper size, margins, template, stitching method).
    pub pdf: PdfSettings,
    /// 图片切图设置（方向、类型、单位、数量 / 网格、精确尺寸与重叠）。
    /// 与 collage / pdf 不同，这里直接复用可序列化的 `imagesplit::SplitSettings`，
    /// 由图片切图窗口的 setter 逐项写回。
    pub split: crate::imagesplit::SplitSettings,
    /// 截屏时使用的捕获方式。
    pub capture_mode: CaptureMode,
    /// 截屏结果中是否显示鼠标光标。
    pub show_cursor: bool,
    /// 开始截屏且尚未创建选区时是否自动显示辅助线。
    pub show_guides: bool,
    /// 进入长截屏工具时的开始策略。
    pub long_capture_auto_start: LongCaptureAutoStart,
    /// 选区完成后双击左键执行的操作。
    pub left_double_click: ClickAction,
    /// 选区完成后单击中键执行的操作。
    pub middle_click: ClickAction,
    /// 点击选区外时的行为。
    pub click_outside: ClickOutside,
    /// 自动记录到历史图片的截屏类型。
    pub record_history_sources: Vec<String>,
    /// 截屏工具栏的位置策略。
    pub toolbar_position: ToolbarPosition,
    /// 参数面板的位置策略。
    pub panel_position: PanelPosition,
    /// 旧版「记住位置」策略使用的工具栏左上角（截屏逻辑像素，未乘缩放）。
    /// 截屏流程从不写入该字段，策略因此已不再提供给用户；保留字段仅为兼容
    /// 旧配置文件，值永远是 `None`，布局退回「跟随选区」。
    pub toolbar_remember_pos: Option<(f32, f32)>,
    /// 旧版「记住位置」策略使用的参数面板左上角（截屏逻辑像素，未乘缩放）。
    /// 同 `toolbar_remember_pos`：没有写入点，已不在设置页提供该选项。
    pub panel_remember_pos: Option<(f32, f32)>,
    /// 是否在鼠标附近显示像素放大预览和当前颜色信息。
    pub show_magnifier: bool,
    /// 是否在选区附近显示尺寸、圆角和比例等信息。
    pub show_info_bar: bool,
    /// 是否每次开始截屏时显示当前阶段可用的快捷键提示。
    pub show_shortcut_hints: bool,
    /// 选区边框线型（实线 / 运动虚线）。默认虚线与旧版一致。
    pub selection_border_style: SelectionBorderStyle,
    /// 选区边框线宽（逻辑像素），1..=10；边框向选区外侧扩展。
    pub selection_border_width: u32,
    /// 选区边框颜色 "#RRGGBB" / "#AARRGGBB"。默认浅灰白，比黑线更显眼。
    pub selection_border_color: String,
}

impl Default for Screenshot {
    fn default() -> Self {
        Self {
            hidden_toolbar_items: Vec::new(),
            save_dir: None,
            annotation: Annotation::default(),
            text_style: TextStyle::default(),
            watermark: Watermark::default(),
            smart_selection: SmartSelectionMode::default(),
            auto_scroll: AutoScroll::default(),
            export: Export::default(),
            collage: CollageSettings::default(),
            pdf: PdfSettings::default(),
            split: crate::imagesplit::SplitSettings::default(),
            capture_mode: CaptureMode::default(),
            show_cursor: false,
            show_guides: false,
            long_capture_auto_start: LongCaptureAutoStart::default(),
            left_double_click: ClickAction::default(),
            middle_click: ClickAction::default(),
            click_outside: ClickOutside::default(),
            // 当前窗口截屏没有采集入口，选项已从设置页移除；旧配置里残留的
            // `currentWindow` 仍被历史读取逻辑识别，只是不再自动记录。
            record_history_sources: vec!["region".into(), "copyOnly".into(), "fullscreen".into()],
            toolbar_position: ToolbarPosition::default(),
            panel_position: PanelPosition::default(),
            toolbar_remember_pos: None,
            panel_remember_pos: None,
            show_magnifier: true,
            show_info_bar: true,
            show_shortcut_hints: true,
            selection_border_style: SelectionBorderStyle::default(),
            selection_border_width: 1,
            selection_border_color: "#F4F4F4".into(),
        }
    }
}

/// 贴图窗口的默认锁定方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PinLock {
    #[default]
    None,
    /// 锁定位置，仍可缩放。
    Position,
    /// 锁定大小，仍可移动。
    Size,
}

impl PinLock {
    pub const ALL: [Self; 3] = [Self::None, Self::Position, Self::Size];
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "无",
            Self::Position => "锁定位置",
            Self::Size => "锁定大小",
        }
    }
}

/// 切换分组时其它分组的处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PinGroupSwitch {
    #[default]
    KeepOthers,
    HideOthers,
}

impl PinGroupSwitch {
    pub const ALL: [Self; 2] = [Self::KeepOthers, Self::HideOthers];
    pub fn label(self) -> &'static str {
        match self {
            Self::KeepOthers => "保留其他分组",
            Self::HideOthers => "隐藏其他分组",
        }
    }
}

/// 新贴图是否自动加入当前分组。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PinAutoJoin {
    #[default]
    None,
    Current,
}

impl PinAutoJoin {
    pub const ALL: [Self; 2] = [Self::None, Self::Current];
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "不自动加入",
            Self::Current => "加入当前分组",
        }
    }
}

/// 贴图缩放锚点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PinZoomMode {
    #[default]
    TopLeft,
    Center,
}

impl PinZoomMode {
    pub const ALL: [Self; 2] = [Self::TopLeft, Self::Center];
    pub fn label(self) -> &'static str {
        match self {
            Self::TopLeft => "左上角缩放",
            Self::Center => "中心缩放",
        }
    }
}

/// 「设置 → 贴图」页拥有的默认行为；键名与 C# AppConfig 对齐，便于手改配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Pin {
    pub show_magnifier: bool,
    pub topmost: bool,
    pub shadow: bool,
    pub titlebar: bool,
    pub lock: PinLock,
    pub double_click_close: bool,
    pub thumb_toggle: bool,
    /// 滚轮每格缩放步长，使用时钳到 1..=50。
    pub wheel_step: u32,
    pub close_confirm: bool,
    /// 保留的最近关闭贴图数量，0 表示不记录。
    pub close_history_limit: u32,
    pub universal_text: bool,
    pub universal_file: bool,
    pub universal_image: bool,
    pub auto_recognize: bool,
    pub auto_copy: bool,
    pub group_switch: PinGroupSwitch,
    pub auto_join_group: PinAutoJoin,
    pub toolbar_position: ToolbarPosition,
    pub panel_position: PanelPosition,
    pub zoom_mode: PinZoomMode,
}

impl Default for Pin {
    fn default() -> Self {
        Self {
            show_magnifier: false,
            topmost: true,
            shadow: true,
            titlebar: false,
            lock: PinLock::None,
            double_click_close: true,
            thumb_toggle: true,
            wheel_step: 10,
            close_confirm: true,
            close_history_limit: 25,
            universal_text: true,
            universal_file: true,
            universal_image: true,
            auto_recognize: false,
            auto_copy: false,
            group_switch: PinGroupSwitch::KeepOthers,
            auto_join_group: PinAutoJoin::None,
            toolbar_position: ToolbarPosition::FollowSelection,
            panel_position: PanelPosition::FollowSelection,
            zoom_mode: PinZoomMode::TopLeft,
        }
    }
}

/// Long-capture auto-scroll cadence, persisted so the settings page can honour
/// the README's "interval and step are configurable" promise. Integers keep the
/// file hand-editable; [`scroll_step`](crate::scroll_step) stays the single
/// source of truth for the bounds applied when the values are used.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AutoScroll {
    /// Beat interval in milliseconds, clamped to `[128, 1000]` when used.
    pub interval_ms: u32,
    /// Native wheel notches per step, clamped to `[1, 8]` when used.
    pub notches: u32,
}

impl Default for AutoScroll {
    fn default() -> Self {
        Self {
            interval_ms: crate::scroll_step::DEFAULT_INTERVAL.as_millis() as u32,
            notches: crate::scroll_step::DEFAULT_NOTCHES,
        }
    }
}

impl AutoScroll {
    /// Builds the runtime step, applying the shared clamps so a hand-edited
    /// settings.json cannot push past the stitcher's motion window.
    pub fn step(&self) -> crate::scroll_step::ScrollStep {
        let mut step = crate::scroll_step::ScrollStep::new();
        step.set_interval(std::time::Duration::from_millis(u64::from(
            self.interval_ms,
        )));
        step.set_notches(self.notches);
        step
    }
}

/// Container format for an exported screenshot. PNG is lossless and stays the
/// default because it is the only format every paste target and every build of
/// this app has always produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImageFormat {
    #[default]
    #[serde(rename = "png")]
    Png,
    /// Lossy, smallest files for photos and long pages. Quality comes from
    /// [`Export::quality`].
    #[serde(rename = "jpeg")]
    Jpeg,
    #[serde(rename = "webp")]
    Webp,
}

impl ImageFormat {
    pub const ALL: [Self; 3] = [Self::Png, Self::Jpeg, Self::Webp];

    /// Lowercase extension without the dot, as written to disk.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }

    /// Label for the settings dropdown.
    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG（无损）",
            Self::Jpeg => "JPG（有损）",
            Self::Webp => "WebP",
        }
    }

    /// Whether [`Export::quality`] changes the output. PNG ignores it, so the
    /// settings page hides the slider for that format instead of showing a
    /// control that does nothing.
    pub fn honours_quality(self) -> bool {
        !matches!(self, Self::Png)
    }
}

/// How an exported image is encoded and named.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Export {
    pub format: ImageFormat,
    /// Encoder quality, 1..=100. Clamped on read; see [`Export::clamped_quality`].
    pub quality: u8,
    /// File stem template. Supports `{date}` (YYYYMMDD), `{time}` (HHMMSS) and
    /// `{datetime}` (YYYYMMDD_HHMMSS) placeholders. Empty falls back to
    /// [`DEFAULT_FILENAME_TEMPLATE`].
    pub filename_template: String,
    /// 完成截图时是否自动写文件。默认关闭，保持旧行为（完成只复制到剪贴板）。
    pub auto_save: bool,
    /// 完成截图时是否自动复制到剪贴板。默认开启，保持旧行为。
    pub auto_copy: bool,
}

/// The name every build produced before this setting existed, so an untouched
/// config keeps writing exactly the same files.
pub const DEFAULT_FILENAME_TEMPLATE: &str = "FastPin_{date}_{time}";

impl Default for Export {
    fn default() -> Self {
        Self {
            format: ImageFormat::Png,
            quality: 90,
            filename_template: DEFAULT_FILENAME_TEMPLATE.to_string(),
            auto_save: false,
            auto_copy: true,
        }
    }
}

impl Export {
    /// Quality the encoder is actually given. Out-of-range values come from a
    /// hand-edited config, not from any UI path.
    pub fn clamped_quality(&self) -> u8 {
        self.quality.clamp(1, 100)
    }

    /// Template actually expanded: a blank or whitespace-only entry means the
    /// default rather than a nameless file.
    pub fn effective_template(&self) -> &str {
        let t = self.filename_template.trim();
        if t.is_empty() {
            DEFAULT_FILENAME_TEMPLATE
        } else {
            t
        }
    }

    /// Expands `{date}` / `{time}` / `{datetime}` and replaces characters that
    /// cannot appear in a Windows file name. Unknown `{...}` placeholders are
    /// left verbatim so a typo is visible in the resulting file name instead of
    /// being silently dropped.
    #[cfg(test)]
    pub fn expand_name(&self, date: &str, time: &str) -> String {
        self.expand_name_for(date, time, None)
    }

    /// 同样展开模板，但按 `parent` 的剩余路径预算截断主干：深目录下不再
    /// 固定留 200 字符，而是 `MAX_PATH - parent_len - ext_len - 余量`，
    /// 从源头避免"深父目录 + 长文件名"超过 MAX_PATH。
    pub fn expand_name_for(&self, date: &str, time: &str, parent: Option<&Path>) -> String {
        let datetime = format!("{date}_{time}");
        let expanded = self
            .effective_template()
            .replace("{date}", date)
            .replace("{time}", time)
            .replace("{datetime}", &datetime);
        sanitize_stem_with_budget(&expanded, stem_budget(parent, self.format.extension()))
    }
}

/// Static image collage settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CollageSettings {
    /// Arrangement direction.
    pub direction: Direction,
    /// Sizing mode.
    pub sizing: Sizing,
    /// Border around the whole collage (pixels).
    pub border: u32,
    /// Spacing between images (pixels).
    pub spacing: u32,
    /// Background color as RGBA.
    pub background_rgba: [u8; 4],
    /// Grid rows (for custom/grid direction).
    pub rows: u32,
    /// Grid columns (for custom/grid direction).
    pub columns: u32,
}

impl Default for CollageSettings {
    fn default() -> Self {
        Self {
            direction: Direction::Vertical,
            sizing: Sizing::Uniform,
            border: 0,
            spacing: 0,
            background_rgba: [255, 255, 255, 255],
            rows: 1,
            columns: 1,
        }
    }
}

/// Collage direction for static image stitching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(Default)]
pub enum Direction {
    #[default]
    Vertical,
    Horizontal,
    Custom,
}

/// Sizing mode for static image stitching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(Default)]
pub enum Sizing {
    #[default]
    Original,
    Uniform,
}

/// PDF export settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PdfSettings {
    /// Stitching method: automatic per-page or template-based.
    pub stitching_method: StitchingMethod,
    /// Template type for template-based stitching.
    pub template_type: TemplateType,
    /// Spacing between images on a page (mm).
    pub spacing_mm: f32,
    /// Paper size.
    pub paper_size: PaperSize,
    /// Page orientation.
    pub orientation: Orientation,
    /// Custom paper width (mm).
    pub custom_width_mm: f32,
    /// Custom paper height (mm).
    pub custom_height_mm: f32,
    /// Top margin (mm).
    pub margin_top_mm: f32,
    /// Bottom margin (mm).
    pub margin_bottom_mm: f32,
    /// Left margin (mm).
    pub margin_left_mm: f32,
    /// Right margin (mm).
    pub margin_right_mm: f32,
    /// Export mode: combined PDF or one PDF per page.
    pub export_mode: ExportMode,
    /// JPEG/WebP quality 1..100.
    pub image_quality: u8,
}

impl Default for PdfSettings {
    fn default() -> Self {
        Self {
            stitching_method: StitchingMethod::PageBased,
            template_type: TemplateType::TwoImages,
            spacing_mm: 5.0,
            paper_size: PaperSize::A4,
            orientation: Orientation::Portrait,
            custom_width_mm: 210.0,
            custom_height_mm: 297.0,
            margin_top_mm: 10.0,
            margin_bottom_mm: 10.0,
            margin_left_mm: 10.0,
            margin_right_mm: 10.0,
            export_mode: ExportMode::Combined,
            image_quality: 90,
        }
    }
}

// The settings file and the pure layout code keep separate copies of these
// types: one is serde-facing, the other is layout-only. These conversions are
// the single bridge between them.
impl From<&CollageSettings> for crate::collage::CollageSettings {
    fn from(s: &CollageSettings) -> Self {
        Self {
            direction: match s.direction {
                Direction::Vertical => crate::collage::Direction::Vertical,
                Direction::Horizontal => crate::collage::Direction::Horizontal,
                Direction::Custom => crate::collage::Direction::Custom,
            },
            sizing: match s.sizing {
                Sizing::Original => crate::collage::Sizing::Original,
                Sizing::Uniform => crate::collage::Sizing::Uniform,
            },
            border: s.border,
            spacing: s.spacing,
            background_rgba: s.background_rgba,
            rows: s.rows,
            columns: s.columns,
        }
    }
}

impl From<&crate::collage::CollageSettings> for CollageSettings {
    fn from(s: &crate::collage::CollageSettings) -> Self {
        Self {
            direction: match s.direction {
                crate::collage::Direction::Vertical => Direction::Vertical,
                crate::collage::Direction::Horizontal => Direction::Horizontal,
                crate::collage::Direction::Custom => Direction::Custom,
            },
            sizing: match s.sizing {
                crate::collage::Sizing::Original => Sizing::Original,
                crate::collage::Sizing::Uniform => Sizing::Uniform,
            },
            border: s.border,
            spacing: s.spacing,
            background_rgba: s.background_rgba,
            rows: s.rows,
            columns: s.columns,
        }
    }
}

impl From<&PdfSettings> for crate::collage::PdfSettings {
    fn from(s: &PdfSettings) -> Self {
        Self {
            stitching_method: match s.stitching_method {
                StitchingMethod::PageBased => crate::collage::StitchingMethod::PageBased,
                StitchingMethod::TemplateBased => crate::collage::StitchingMethod::TemplateBased,
            },
            template_type: match s.template_type {
                TemplateType::TwoImages => crate::collage::TemplateType::TwoImages,
                TemplateType::ThreeImages => crate::collage::TemplateType::ThreeImages,
                TemplateType::FourImages => crate::collage::TemplateType::FourImages,
                TemplateType::SixImages => crate::collage::TemplateType::SixImages,
                TemplateType::NineImages => crate::collage::TemplateType::NineImages,
            },
            spacing_mm: s.spacing_mm,
            paper_size: match s.paper_size {
                PaperSize::A3 => crate::collage::PaperSize::A3,
                PaperSize::A4 => crate::collage::PaperSize::A4,
                PaperSize::A5 => crate::collage::PaperSize::A5,
                PaperSize::B5 => crate::collage::PaperSize::B5,
                PaperSize::Letter => crate::collage::PaperSize::Letter,
                PaperSize::Legal => crate::collage::PaperSize::Legal,
                PaperSize::Custom => crate::collage::PaperSize::Custom(
                    s.custom_width_mm.round().max(1.0) as u32,
                    s.custom_height_mm.round().max(1.0) as u32,
                ),
                PaperSize::ImageSize => crate::collage::PaperSize::ImageSize,
            },
            orientation: match s.orientation {
                Orientation::Portrait => crate::collage::Orientation::Portrait,
                Orientation::Landscape => crate::collage::Orientation::Landscape,
            },
            margin_top_mm: s.margin_top_mm,
            margin_bottom_mm: s.margin_bottom_mm,
            margin_left_mm: s.margin_left_mm,
            margin_right_mm: s.margin_right_mm,
            export_mode: match s.export_mode {
                ExportMode::Combined => crate::collage::ExportMode::Combined,
                ExportMode::PerPage => crate::collage::ExportMode::PerPage,
            },
            image_quality: s.image_quality,
        }
    }
}

impl From<&crate::collage::PdfSettings> for PdfSettings {
    fn from(s: &crate::collage::PdfSettings) -> Self {
        let mut out = Self {
            stitching_method: match s.stitching_method {
                crate::collage::StitchingMethod::PageBased => StitchingMethod::PageBased,
                crate::collage::StitchingMethod::TemplateBased => StitchingMethod::TemplateBased,
            },
            template_type: match s.template_type {
                crate::collage::TemplateType::TwoImages => TemplateType::TwoImages,
                crate::collage::TemplateType::ThreeImages => TemplateType::ThreeImages,
                crate::collage::TemplateType::FourImages => TemplateType::FourImages,
                crate::collage::TemplateType::SixImages => TemplateType::SixImages,
                crate::collage::TemplateType::NineImages => TemplateType::NineImages,
            },
            spacing_mm: s.spacing_mm,
            paper_size: match s.paper_size {
                crate::collage::PaperSize::A3 => PaperSize::A3,
                crate::collage::PaperSize::A4 => PaperSize::A4,
                crate::collage::PaperSize::A5 => PaperSize::A5,
                crate::collage::PaperSize::B5 => PaperSize::B5,
                crate::collage::PaperSize::Letter => PaperSize::Letter,
                crate::collage::PaperSize::Legal => PaperSize::Legal,
                crate::collage::PaperSize::Custom(..) => PaperSize::Custom,
                crate::collage::PaperSize::ImageSize => PaperSize::ImageSize,
            },
            orientation: match s.orientation {
                crate::collage::Orientation::Portrait => Orientation::Portrait,
                crate::collage::Orientation::Landscape => Orientation::Landscape,
            },
            margin_top_mm: s.margin_top_mm,
            margin_bottom_mm: s.margin_bottom_mm,
            margin_left_mm: s.margin_left_mm,
            margin_right_mm: s.margin_right_mm,
            export_mode: match s.export_mode {
                crate::collage::ExportMode::Combined => ExportMode::Combined,
                crate::collage::ExportMode::PerPage => ExportMode::PerPage,
            },
            image_quality: s.image_quality,
            ..Self::default()
        };
        if let crate::collage::PaperSize::Custom(w, h) = s.paper_size {
            out.custom_width_mm = w as f32;
            out.custom_height_mm = h as f32;
        }
        out
    }
}

/// PDF stitching method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(Default)]
pub enum StitchingMethod {
    #[default]
    PageBased,
    TemplateBased,
}

/// Template type for template-based PDF stitching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(Default)]
#[allow(clippy::enum_variant_names)] // serde names are the persisted config values
pub enum TemplateType {
    #[default]
    TwoImages,
    ThreeImages,
    FourImages,
    SixImages,
    NineImages,
}

impl TemplateType {}

/// Paper sizes in millimetres.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(Default)]
pub enum PaperSize {
    A3,
    #[default]
    A4,
    A5,
    B5,
    Letter,
    Legal,
    Custom,
    ImageSize,
}

/// PDF page orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(Default)]
pub enum Orientation {
    #[default]
    Portrait,
    Landscape,
}

/// Export mode for PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(Default)]
pub enum ExportMode {
    #[default]
    Combined,
    PerPage,
}

/// Windows 传统路径上限（UTF-16 码元）。超过这个长度的路径必须走 `\\?\`。
const MAX_PATH_CHARS: usize = 260;
/// 触发 `\\?\` 前缀的路径长度。这是刻意取的安全值：文件名主干最多
/// `MAX_FILENAME_STEM_CHARS`，再加扩展名、分隔符、`_2` 序号后缀与前缀预算，
/// 远低于 260 才需要加前缀的临界点。早于此阈值的路径即使再拼接文件名也不会
/// 逼近 MAX_PATH，直接用普通路径即可。
const LONG_PATH_THRESHOLD: usize = 190;
/// 文件名主干的硬上限，路径预算更紧时按预算进一步缩短。
const MAX_FILENAME_STEM_CHARS: usize = 200;
/// 父目录极深时仍保留的主干长度，避免算出空名字。
const MIN_FILENAME_STEM_CHARS: usize = 24;
/// 扩展名、分隔符、`_2` 序号后缀及 `\\?\` 前缀的预留长度。
const PATH_RESERVE_CHARS: usize = 32;

/// 路径长度按 UTF-16 码元计：`CreateFileW` 的 MAX_PATH 限制就是按码元算的，
/// 一个 BMP 汉字与一个 ASCII 字符等价，代理对算两个。
fn path_length(p: &Path) -> usize {
    p.to_string_lossy().encode_utf16().count()
}

/// 词法规范化 Windows 绝对路径：消去 `.` / `..` 并把 `/` 统一成 `\`。
/// `\\?\` 路径不解析这两个组件，所以加前缀前必须先规范化。不访问磁盘，
/// 目标不存在也能处理。
fn normalize_windows_path(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in p.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push("\\"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// Windows 长路径助手：绝对路径超过 [`LONG_PATH_THRESHOLD`] 时转成 `\\?\`
/// 形式，绕开 MAX_PATH=260；UNC 路径映射为 `\\?\UNC\server\share\...`。
/// 相对路径、短路径以及已有 `\\?\` / `\\.\` 前缀的路径原样返回，因此可在
/// 文件操作处重复调用（幂等）。非 Windows 平台一律原样返回。
pub(crate) fn extended_path(p: &Path) -> PathBuf {
    if !cfg!(windows) || !p.is_absolute() || path_length(p) <= LONG_PATH_THRESHOLD {
        return p.to_path_buf();
    }
    let normalized = normalize_windows_path(p);
    let raw = normalized.to_string_lossy();
    if raw.starts_with(r"\\?\") || raw.starts_with(r"\\.\") {
        return normalized;
    }
    if let Some(unc) = raw.strip_prefix(r"\\") {
        PathBuf::from(format!(r"\\?\UNC\{unc}"))
    } else {
        PathBuf::from(format!(r"\\?\{raw}"))
    }
}

/// 把 `\\?\` 长路径还原成 Shell API 能解析的普通 Win32 形式。
/// `ShellExecuteW` / `SHCreateItemFromParsingName` 不认识 `\\?\` 前缀，直接传
/// 长路径会静默失败；本函数把 `\\?\C:\...` 变成 `C:\...`，把
/// `\\?\UNC\server\share` 变成 `\\server\share`。无前缀路径原样返回，因此
/// 可重复调用（幂等）。
pub fn shell_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    if let Some(local) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(local);
    }
    path.to_path_buf()
}

/// 按父目录已占用的长度计算文件名主干预算：`MAX_PATH - parent - ext - 余量`。
/// 没有父目录上下文（例如单纯展开模板做展示）时沿用 200 字符硬上限。
fn stem_budget(parent: Option<&Path>, extension: &str) -> usize {
    let Some(parent) = parent else {
        return MAX_FILENAME_STEM_CHARS;
    };
    let used = path_length(parent) + 1 + extension.encode_utf16().count() + PATH_RESERVE_CHARS;
    MAX_PATH_CHARS
        .saturating_sub(used)
        .clamp(MIN_FILENAME_STEM_CHARS, MAX_FILENAME_STEM_CHARS)
}

/// Windows 保留设备名。即使后面带扩展名（如 `con.txt`）也不能作为文件名，
/// `CreateFile` 会直接失败；大小写不敏感，这里统一按大写比较。
const WINDOWS_RESERVED_STEMS: [&str; 24] = [
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM1", "COM2", "COM3", "COM4", "COM5",
    "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8",
    "LPT9",
];

/// Replaces the characters Windows refuses in a file name, and strips trailing
/// dots/spaces that `CreateFile` would otherwise reject. Returns
/// [`DEFAULT_FILENAME_TEMPLATE`] if nothing usable survives. Also caps the
/// length and escapes reserved device names so a hand-edited template cannot
/// produce an unsaveable path.
#[cfg(test)]
fn sanitize_stem(raw: &str) -> String {
    sanitize_stem_with_budget(raw, MAX_FILENAME_STEM_CHARS)
}

/// 与 [`sanitize_stem`] 相同，但按 `budget` 截断，供深目录场景压缩文件名。
fn sanitize_stem_with_budget(raw: &str, budget: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return DEFAULT_FILENAME_TEMPLATE.to_string();
    }
    // 按字符截断（不是字节），避免把一个多字节汉字切成两半；截断后可能
    // 又留下尾部点/空格，再修一次。
    let mut stem: String = trimmed.chars().take(budget).collect();
    let end = stem.trim_end_matches(['.', ' ']).len();
    stem.truncate(end);
    if stem.is_empty() {
        return DEFAULT_FILENAME_TEMPLATE.to_string();
    }
    // `CON` / `NUL` / `COM1` 等即使带扩展名也不能使用；在保留名后插入下划线，
    // 例如 `con.txt` -> `con_.txt`，正常文件名一个字符都不变。
    let dot = stem.find('.').unwrap_or(stem.len());
    let (upper, insert_at) = {
        let base = stem[..dot].trim_end_matches([' ', '.']);
        (base.to_ascii_uppercase(), base.len())
    };
    if WINDOWS_RESERVED_STEMS.contains(&upper.as_str()) {
        // Drop trailing spaces/dots between the reserved name and its extension
        // (`"CON .txt"` -> `"CON_.txt"`), then insert the escaping underscore.
        stem.replace_range(insert_at..dot, "");
        stem.insert(insert_at, '_');
    }
    stem
}

/// Screenshot history retention. Mirrors snow-shot's `CaptureHistoryPolicy`
/// with three limits (age, count, disk) plus a "keep forever" escape hatch.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct History {
    /// Whether saving an image also records it in history.
    pub enabled: bool,
    /// Optional override for the history directory. `None` uses
    /// `%LOCALAPPDATA%\FastPin\capture_history`, the folder every build shares.
    pub dir: Option<PathBuf>,
    /// Delete records older than this many days. 0 disables age-based pruning.
    pub retention_days: u64,
    /// Maximum number of records. The oldest are pruned first.
    pub limit: usize,
    /// Maximum total size of stored images, in MiB.
    pub max_disk_mib: u64,
    /// When true, ignore `retention_days` (count/disk limits still apply).
    pub keep_permanently: bool,
}

impl Default for History {
    fn default() -> Self {
        Self {
            enabled: true,
            dir: None,
            retention_days: 7,
            limit: 100,
            max_disk_mib: 1024,
            keep_permanently: false,
        }
    }
}

impl History {
    /// Bounds for values typed into settings.json by hand. `0` is preserved:
    /// it disables age-based pruning (see the field doc and `Retention`).
    pub fn retention_days(&self) -> u64 {
        self.retention_days.min(365)
    }
    pub fn limit(&self) -> usize {
        self.limit.clamp(1, 1000)
    }
    pub fn max_disk_bytes(&self) -> u64 {
        self.max_disk_mib
            .clamp(128, 10_240)
            .saturating_mul(1024 * 1024)
    }

    /// Directory history lives in. A configured path wins; otherwise the
    /// per-user application data folder.
    /// 历史模块的建目录/写索引/删除都在别的模块里，这里直接返回 `\\?\` 形式的
    /// 长路径，调用方无需改动即可绕过 MAX_PATH（短路径原样返回）。相对目录先
    /// 按 exe 所在目录绝对化；传给 Shell API 前请用 [`shell_path`] 去掉前缀。
    pub fn store_dir(&self) -> Result<PathBuf> {
        if let Some(dir) = &self.dir {
            return Ok(extended_path(&resolve_configured_dir(dir.clone())));
        }
        let base =
            std::env::var("LOCALAPPDATA").map_err(|_| Error::new("LOCALAPPDATA is not set"))?;
        Ok(extended_path(
            &PathBuf::from(base).join("FastPin").join("capture_history"),
        ))
    }

    /// Convert to the store's retention view, applying the same clamps as the
    /// settings page would.
    pub fn retention(&self) -> crate::history::Retention {
        crate::history::Retention {
            limit: self.limit(),
            retention_days: self.retention_days(),
            max_disk_bytes: self.max_disk_bytes(),
            keep_permanently: self.keep_permanently,
        }
    }
}

/// What the region picker offers under the cursor as a candidate boundary.
///
/// Mirrors snow-shot's `SmartSelectionMode`: whole windows, the accessibility
/// sub-elements inside them (a finer boundary for one pane or button), or no
/// snapping at all so the user drags freely.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SmartSelectionMode {
    /// Offer the window and every pane inside it: the deepest element under the
    /// cursor first, its ancestors next. Snow-shot calls this
    /// `window_sub_element`.
    #[default]
    #[serde(rename = "windowSubElement")]
    WindowSubElement,
    /// Offer only the whole window under the cursor — the fastest way to grab
    /// one app window.
    #[serde(rename = "window")]
    Window,
    /// No snapping: a plain drag, exactly as the picker behaved before this
    /// feature existed.
    #[serde(rename = "disabled")]
    Disabled,
}

/// 截屏选区边框线型。虚线保留 marching-ants 动画；实线为静止描边。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SelectionBorderStyle {
    /// 运动虚线（默认，与旧版黑色底衬 + 白色蚂蚁线一致但颜色可配）。
    #[default]
    #[serde(rename = "dashed")]
    Dashed,
    /// 静止实线。
    #[serde(rename = "solid")]
    Solid,
}

impl SelectionBorderStyle {
    pub const ALL: [Self; 2] = [Self::Dashed, Self::Solid];

    pub fn id(self) -> &'static str {
        match self {
            Self::Dashed => "dashed",
            Self::Solid => "solid",
        }
    }

    #[cfg(test)]
    pub fn from_id(id: &str) -> Self {
        match id {
            "solid" => Self::Solid,
            _ => Self::Dashed,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dashed => "虚线",
            Self::Solid => "实线",
        }
    }
}

impl SmartSelectionMode {
    pub const ALL: [Self; 3] = [Self::WindowSubElement, Self::Window, Self::Disabled];

    /// Stable key persisted in the settings file (and accepted from the CLI).
    pub fn id(self) -> &'static str {
        match self {
            Self::WindowSubElement => "windowSubElement",
            Self::Window => "window",
            Self::Disabled => "disabled",
        }
    }

    /// Round-trips anything, defaulting to [`Self::WindowSubElement`] the way
    /// snow-shot's `smartSelectionModeFromId` does.
    #[cfg(test)]
    pub fn from_id(id: &str) -> Self {
        match id {
            "window" => Self::Window,
            "disabled" => Self::Disabled,
            _ => Self::WindowSubElement,
        }
    }

    /// Short label for the picker's mode switch. Mirrors the 元素检测 options.
    pub fn label(self) -> &'static str {
        match self {
            Self::WindowSubElement => "窗口与元素",
            Self::Window => "仅窗口",
            Self::Disabled => "不检测",
        }
    }

    /// Whether the picker should look up candidate rectangles at all. A
    /// disabled mode never touches the accessibility APIs.
    pub fn enabled(self) -> bool {
        self != Self::Disabled
    }

    /// Whether candidates include the panes inside a window.
    pub fn wants_sub_elements(self) -> bool {
        self == Self::WindowSubElement
    }
}

/// 截屏时使用的捕获方式。自动模式由运行时根据系统环境挑选最佳实现。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptureMode {
    /// 根据系统环境选择最佳方式。
    #[default]
    Auto,
    /// Windows Graphics Capture。
    Wgc,
    /// Desktop Duplication API。
    Dxgi,
}

impl CaptureMode {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Wgc, Self::Dxgi];

    pub fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Wgc => "wgc",
            Self::Dxgi => "dxgi",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动（推荐）",
            Self::Wgc => "WGC",
            Self::Dxgi => "DXGI",
        }
    }
}

/// 进入长截屏工具时的开始策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LongCaptureAutoStart {
    /// 进入工具后自动开始滚动截取。
    #[default]
    Auto,
    /// 由用户手动点击开始。
    Manual,
}

impl LongCaptureAutoStart {
    pub const ALL: [Self; 2] = [Self::Auto, Self::Manual];

    pub fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动开始（默认）",
            Self::Manual => "手动开始",
        }
    }
}

/// 选区完成后鼠标按键触发的操作；左键双击与中键单击共用同一组选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClickAction {
    /// 不执行任何操作。
    #[default]
    None,
    /// 完成当前截屏。
    Complete,
    /// 复制图片到剪贴板。
    Copy,
    /// 另存为图片到所选文件（弹出 Windows 保存对话框）。
    Save,
}

impl ClickAction {
    pub const ALL: [Self; 4] = [Self::None, Self::Complete, Self::Copy, Self::Save];

    pub fn id(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Complete => "complete",
            Self::Copy => "copy",
            Self::Save => "save",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "无",
            Self::Complete => "完成截屏",
            Self::Copy => "复制到剪贴板",
            Self::Save => "另存为",
        }
    }
}

/// 点击选区外时的行为。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClickOutside {
    /// 扩展现有选区。
    #[default]
    Expand,
    /// 丢弃现有选区并重新创建。
    Recreate,
}

impl ClickOutside {
    pub const ALL: [Self; 2] = [Self::Expand, Self::Recreate];

    pub fn id(self) -> &'static str {
        match self {
            Self::Expand => "expand",
            Self::Recreate => "recreate",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Expand => "扩展选区（默认）",
            Self::Recreate => "重新创建",
        }
    }
}

/// 截屏工具栏相对选区的位置策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolbarPosition {
    /// 跟随选区移动。
    #[default]
    FollowSelection,
    /// 记住上一次的位置。已废弃：截屏流程从不写入记住的坐标，该策略实际
    /// 等同「跟随选区」，因此不再出现在设置页的下拉中；仅保留变体以兼容
    /// 旧配置文件。
    Remember,
    /// 固定在选区所在屏幕的顶部。
    Top,
    /// 固定在选区所在屏幕的底部。
    Bottom,
}

impl ToolbarPosition {
    /// 设置页实际提供的策略；`Remember` 没有位置写入点，属于死设置。
    pub const ALL: [Self; 3] = [Self::FollowSelection, Self::Top, Self::Bottom];

    pub fn id(self) -> &'static str {
        match self {
            Self::FollowSelection => "followSelection",
            Self::Remember => "remember",
            Self::Top => "top",
            Self::Bottom => "bottom",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::FollowSelection => "跟随选区",
            // 旧配置里的值仍可读，但每次渲染都退回跟随选区。
            Self::Remember => "跟随选区（旧「记住位置」）",
            Self::Top => "顶部",
            Self::Bottom => "底部",
        }
    }
}

/// 参数面板相对选区的位置策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PanelPosition {
    /// 跟随选区移动。
    #[default]
    FollowSelection,
    /// 记住上一次的位置。已废弃：参数面板坐标从未被写入，策略实际等同
    /// 「跟随选区」，不再出现在设置页下拉中；仅保留变体兼容旧配置文件。
    Remember,
    /// 固定在选区所在屏幕的左侧。
    Left,
    /// 固定在选区所在屏幕的右侧。
    Right,
}

impl PanelPosition {
    /// 设置页实际提供的位置策略（`Remember` 无写入点，已移除）。
    pub const ALL: [Self; 3] = [Self::FollowSelection, Self::Left, Self::Right];

    pub fn id(self) -> &'static str {
        match self {
            Self::FollowSelection => "followSelection",
            Self::Remember => "remember",
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::FollowSelection => "跟随选区",
            // 同 ToolbarPosition：历史值只显示为「跟随选区」。
            Self::Remember => "跟随选区（旧「记住位置」）",
            Self::Left => "左侧",
            Self::Right => "右侧",
        }
    }
}

/// Defaults for new annotation elements. The color stays a hex string so the
/// file remains hand-editable, same rationale as the hotkey strings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Annotation {
    /// Stroke width in logical px; clamped to 1..=20 when applied.
    pub stroke_width: f64,
    /// "#RRGGBB" or "#AARRGGBB".
    pub stroke_color: String,
    /// Mosaic cell size in image px; clamped to 4..=64 when applied.
    pub mosaic_block: i32,
    /// Radius of new number bubbles in image px; clamped to the toolbar's 8..=40.
    pub badge_size: f64,
}

/// 文字的多行对齐（与编辑器的 `TextAlign` 一一对应）。默认左对齐，同 Snow Shot。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextAlignSetting {
    #[default]
    Left,
    Center,
    Right,
}

/// 文字工具的边框（与编辑器的 `TextFrame` 文字边框一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextFrameSetting {
    #[default]
    None,
    Rect,
    Ellipse,
    Diamond,
}

/// 气泡工具的主体（与编辑器的 `TextFrame` 气泡主体一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BubbleBodySetting {
    #[default]
    Rect,
    Ellipse,
    Diamond,
    Thought,
}

impl TextAlignSetting {
    pub const ALL: [Self; 3] = [Self::Left, Self::Center, Self::Right];

    pub fn id(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Left => "左对齐",
            Self::Center => "居中",
            Self::Right => "右对齐",
        }
    }
}

impl TextFrameSetting {
    pub const ALL: [Self; 4] = [Self::None, Self::Rect, Self::Ellipse, Self::Diamond];

    pub fn id(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Rect => "rect",
            Self::Ellipse => "ellipse",
            Self::Diamond => "diamond",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "无边框",
            Self::Rect => "矩形",
            Self::Ellipse => "椭圆",
            Self::Diamond => "菱形",
        }
    }
}

impl BubbleBodySetting {
    pub const ALL: [Self; 4] = [Self::Rect, Self::Ellipse, Self::Diamond, Self::Thought];

    pub fn id(self) -> &'static str {
        match self {
            Self::Rect => "rect",
            Self::Ellipse => "ellipse",
            Self::Diamond => "diamond",
            Self::Thought => "thought",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Rect => "矩形",
            Self::Ellipse => "椭圆",
            Self::Diamond => "菱形",
            Self::Thought => "思考（云朵）",
        }
    }
}

/// 文字 / 气泡工具的默认样式。颜色用十六进制字符串，文件可以手改，理由同
/// `Annotation`；越界数值在套用到编辑器时再夹到滑块范围内。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TextStyle {
    /// 字号，image px；套用时夹到 10..=72。
    pub font_size: f64,
    pub bold: bool,
    pub align: TextAlignSetting,
    /// 文字颜色 "#RRGGBB"；空字符串为「自动」（跟描边色，填充时取黑 / 白）。
    pub color: String,
    /// 文字轮廓宽度，image px；0 为无轮廓。套用时夹到 0..=6。
    pub outline_width: f64,
    /// 文字轮廓颜色 "#AARRGGBB" / "#RRGGBB"。
    pub outline_color: String,
    /// 文字工具的边框。
    pub frame: TextFrameSetting,
    /// 气泡工具的主体。
    pub bubble_body: BubbleBodySetting,
    /// 矩形 / 菱形边框和气泡的圆角，image px；套用时夹到 0..=24。
    pub corner_radius: f64,
}

impl Default for TextStyle {
    // 取编辑器常量，两边不会漂移。
    fn default() -> Self {
        Self {
            font_size: crate::overlay::editor::TEXT_FONT_SIZE,
            bold: false,
            align: TextAlignSetting::default(),
            color: String::new(),
            outline_width: 0.0,
            outline_color: "#FF000000".into(),
            frame: TextFrameSetting::default(),
            bubble_body: BubbleBodySetting::default(),
            corner_radius: crate::overlay::editor::DEFAULT_CORNER_RADIUS,
        }
    }
}

impl TextStyle {
    /// 文字颜色 RGB；空 / 非法为 `None`（自动）。
    pub fn color_rgb(&self) -> Option<u32> {
        if self.color.trim().is_empty() {
            return None;
        }
        parse_hex_color(&self.color).map(|c| c & 0x00FF_FFFF)
    }

    /// 轮廓颜色 ARGB；非法回退不透明黑。
    pub fn outline_argb(&self) -> u32 {
        parse_hex_color(&self.outline_color).unwrap_or(0xFF00_0000)
    }
}

/// 文字颜色写成配置里的字符串：`None` → ""，`Some(rgb)` → "#RRGGBB"。
pub fn text_color_string(rgb: Option<u32>) -> String {
    rgb.map(|c| format!("#{:06X}", c & 0x00FF_FFFF))
        .unwrap_or_default()
}

/// 编辑器会话结束时写回文字默认样式：从最新配置出发，只改 `text_style` 里
/// 本会话相对 `base`（会话开始时的值）改过的项；和磁盘上一样就不写，避免每次
/// 截图都落盘。
pub fn save_text_style_edits(current: &TextStyle, base: &TextStyle) -> Result<()> {
    let mut latest = get();
    let mut merged = latest.screenshot.text_style.clone();
    merge_text_style_edits(&mut merged, current, base);
    if latest.screenshot.text_style == merged {
        return Ok(());
    }
    latest.screenshot.text_style = merged;
    save(&latest)
}

/// 逐字段合并：`current` 相对会话开始时的 `base` 改过的项写进 `latest`，
/// 没改的项保留 `latest`（可能是设置窗口在会话期间保存的新值）。
pub fn merge_text_style_edits(latest: &mut TextStyle, current: &TextStyle, base: &TextStyle) {
    fn take<T: Clone + PartialEq>(dst: &mut T, cur: &T, base: &T) {
        if cur != base {
            *dst = cur.clone();
        }
    }
    take(&mut latest.font_size, &current.font_size, &base.font_size);
    take(&mut latest.bold, &current.bold, &base.bold);
    take(&mut latest.align, &current.align, &base.align);
    take(&mut latest.color, &current.color, &base.color);
    take(
        &mut latest.outline_width,
        &current.outline_width,
        &base.outline_width,
    );
    take(
        &mut latest.outline_color,
        &current.outline_color,
        &base.outline_color,
    );
    take(&mut latest.frame, &current.frame, &base.frame);
    take(
        &mut latest.bubble_body,
        &current.bubble_body,
        &base.bubble_body,
    );
    take(
        &mut latest.corner_radius,
        &current.corner_radius,
        &base.corner_radius,
    );
}

/// Where a watermark sits on the exported image (9-grid).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WatermarkPosition {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    #[default]
    #[serde(rename = "bottomRight")]
    BottomRight,
}

impl WatermarkPosition {
    pub const ALL: [Self; 9] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::MiddleLeft,
        Self::Center,
        Self::MiddleRight,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::TopLeft => "topLeft",
            Self::TopCenter => "topCenter",
            Self::TopRight => "topRight",
            Self::MiddleLeft => "middleLeft",
            Self::Center => "center",
            Self::MiddleRight => "middleRight",
            Self::BottomLeft => "bottomLeft",
            Self::BottomCenter => "bottomCenter",
            Self::BottomRight => "bottomRight",
        }
    }

    pub fn from_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|p| p.key() == key)
            .unwrap_or_default()
    }
}

/// Text/image watermark burned into the exported image. An empty text and no
/// image disables it; the export composite skips it entirely so a screenshot
/// tool whose settings are empty behaves exactly as before.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Watermark {
    /// Watermark text; empty disables the text layer.
    pub text: String,
    /// 10–100 (%).
    pub opacity: u8,
    /// 9-grid position key (`WatermarkPosition::key`).
    pub position: String,
    /// Font/image size multiplier; 0.5–3.0.
    pub scale: f32,
    /// Repeat the text watermark across the whole image.
    pub tiled: bool,
    /// Prepend the capture time (UTC `YYYY-MM-DD HH:MM:SS`).
    pub timestamp: bool,
    /// Optional image watermark path. Only used when it is an existing file.
    pub image_path: Option<PathBuf>,
}

impl Default for Watermark {
    fn default() -> Self {
        Self {
            text: String::new(),
            opacity: 50,
            position: "bottomRight".into(),
            scale: 1.0,
            tiled: false,
            timestamp: false,
            image_path: None,
        }
    }
}

impl Watermark {
    /// Whether the watermark produces any pixels at all.
    pub fn is_visible(&self) -> bool {
        self.timestamp
            || !self.text.trim().is_empty()
            || self.image_path.as_ref().is_some_and(|p| p.is_file())
    }

    /// The text actually rasterized: the user's text, optionally prefixed with
    /// the current capture time.
    pub fn resolved_text(&self) -> String {
        let stamp = self.timestamp.then(Self::utc_stamp);
        match (stamp, self.text.trim()) {
            (Some(stamp), "") => stamp,
            (Some(stamp), text) => format!("{stamp}  {text}"),
            (None, text) => text.to_string(),
        }
    }

    /// `YYYY-MM-DD HH:MM:SS` in UTC. `chrono` handles the calendar (month
    /// lengths, leap years) that hand-rolled epoch arithmetic gets wrong.
    fn utc_stamp() -> String {
        chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()
    }
}

impl Default for Annotation {
    // Derives from the editor constants so the two can never drift apart.
    fn default() -> Self {
        Self {
            stroke_width: crate::overlay::editor::DEFAULT_STROKE_WIDTH,
            stroke_color: format!("#{:06X}", crate::overlay::theme::STROKE_ARGB & 0xFF_FFFF),
            mosaic_block: crate::overlay::editor::DEFAULT_MOSAIC_BLOCK,
            badge_size: crate::overlay::editor::BADGE_RADIUS,
        }
    }
}

impl Annotation {
    /// Opaque ARGB. A broken hex string falls back to the shipped red rather
    /// than making every annotation invisible.
    pub fn stroke_argb(&self) -> u32 {
        parse_hex_color(&self.stroke_color).unwrap_or(crate::overlay::theme::STROKE_ARGB)
    }

    pub fn clamped_stroke_width(&self) -> f64 {
        self.stroke_width.clamp(1.0, 20.0)
    }

    pub fn clamped_mosaic_block(&self) -> i32 {
        self.mosaic_block.clamp(4, 64)
    }

    pub fn clamped_badge_size(&self) -> f64 {
        self.badge_size.clamp(
            crate::overlay::toolbar::BADGE_MIN_RADIUS,
            crate::overlay::toolbar::BADGE_MAX_RADIUS,
        )
    }
}

/// 选区边框线宽：设置页限制 1..=10，这里再次 clamp 防止手改配置越界。
pub fn clamped_selection_border_width(w: u32) -> u32 {
    w.clamp(1, 10)
}

/// 选区边框颜色解析；非法或空值回退到默认浅灰白。
pub fn selection_border_argb(text: &str) -> u32 {
    parse_hex_color(text).unwrap_or(0xFF_F4F4F4)
}

/// "#RRGGBB" is made opaque; "#AARRGGBB" keeps its alpha.
pub fn parse_hex_color(text: &str) -> Option<u32> {
    let hex = text.trim().strip_prefix('#').unwrap_or(text.trim());
    let v = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => Some(0xFF00_0000 | v),
        8 => Some(v),
        _ => None,
    }
}

/// 配置里手填的相对目录按 exe 所在目录解析，而不是进程当前目录：托盘/服务
/// 启动时 CWD 可能是 System32，相对路径会写到系统目录或根本找不到。解析后
/// 一律返回绝对路径，便于设置页、文件夹对话框和落盘代码看到同一位置。
fn resolve_configured_dir(dir: PathBuf) -> PathBuf {
    if dir.is_absolute() {
        return dir;
    }
    let base = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .or_else(|| std::env::current_dir().ok());
    match base {
        Some(base) => {
            let resolved = base.join(&dir);
            crate::perf::log_app(&format!(
                "配置中的相对目录 {} 按 exe 所在目录解析为 {}",
                dir.display(),
                resolved.display()
            ));
            resolved
        }
        None => dir,
    }
}

/// Where saved PNGs land. A configured directory wins; otherwise
/// `Pictures\FastPin`, the folder the build has always used. Not created here
/// — the caller writes into it and `create_dir_all` right before.
/// 这里保留用户可见的原始路径（相对目录已按 exe 位置绝对化）供设置页/文件
/// 夹对话框显示；真正落盘前调用方必须用 [`extended_path`] 转换，否则深目录下
/// 的截图会卡在 MAX_PATH 上写不进去。
pub fn screenshot_dir() -> Result<PathBuf> {
    if let Some(dir) = get().screenshot.save_dir {
        return Ok(resolve_configured_dir(dir));
    }
    default_screenshot_dir()
}

pub fn default_screenshot_dir() -> Result<PathBuf> {
    Ok(pictures_dir()?.join("FastPin"))
}

/// 录屏保存目录：「录屏」页设置的目录优先，否则 `视频\FastPin`。
/// 与 [`screenshot_dir`] 一样返回用户可见路径，落盘前用 [`extended_path`]。
pub fn record_dir() -> Result<PathBuf> {
    if let Some(dir) = get().record.save_dir {
        return Ok(resolve_configured_dir(dir));
    }
    default_record_dir()
}

pub fn default_record_dir() -> Result<PathBuf> {
    Ok(videos_dir()?.join("FastPin"))
}

/// 用户的「视频」已知文件夹。
pub fn videos_dir() -> Result<PathBuf> {
    // SAFETY: On success `pw` is a shell-allocated CoTaskMem string; it is read once
    // and freed exactly once, and never used after the free.
    let videos = unsafe {
        let pw = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None)?;
        let text = pw.to_string();
        CoTaskMemFree(Some(pw.0 as *const _));
        text.map_err(|e| Error::new(e.to_string()))?
    };
    Ok(PathBuf::from(videos))
}

/// The user's Pictures known folder. Split out so the rebrand migration and
/// the default save path cannot drift apart.
pub fn pictures_dir() -> Result<PathBuf> {
    // SAFETY: On success `pw` is a shell-allocated CoTaskMem string; it is read once
    // and freed exactly once, and never used after the free.
    let pictures = unsafe {
        let pw = SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None)?;
        // Freed before the `?`: an early return here would leak the COM string.
        let text = pw.to_string();
        CoTaskMemFree(Some(pw.0 as *const _));
        text.map_err(|e| Error::new(e.to_string()))?
    };
    Ok(PathBuf::from(pictures))
}

pub fn path() -> Result<PathBuf> {
    let base = std::env::var("LOCALAPPDATA").map_err(|_| Error::new("LOCALAPPDATA is not set"))?;
    Ok(PathBuf::from(base).join("FastPin").join("settings.json"))
}

/// Cloned rather than borrowed: the settings window replaces the cache, so a
/// `&'static` would have to outlive a value that is meant to change.
///
/// 单元测试下直接返回默认配置：测试进程不应受本机 `%LOCALAPPDATA%\FastPin\
/// settings.json` 影响，否则开发机上的界面设置（文字样式等）会让断言随环境
/// 漂移。测试需要非默认配置时应显式构造并注入，而不是走全局读取。
pub fn get() -> Settings {
    #[cfg(test)]
    {
        Settings::default()
    }
    #[cfg(not(test))]
    {
        {
            let guard = cache().read().unwrap_or_else(|e| e.into_inner());
            if let Some(settings) = guard.as_ref() {
                return settings.clone();
            }
        }
        let result = read_file();
        // 只有读到文本或文件不存在（首次启动）能按默认值继续并写缓存；其它
        // 读取失败（杀软占用、同步冲突、权限）若把默认值缓存下来，下一次 save
        // 就会把默认值整份写回原文件。先把原文件改名留档，save 写的是新文件，
        // 用户仍可从 .broken-* 备份恢复；本次也不写缓存，避免污染后续读取。
        let recoverable = load_text_is_recoverable(&result);
        // 只有在原文成功隔离（或本来就没有可损坏的文件）时才允许缓存默认值。
        // 隔离失败时缓存 + 后续 save 会把用户刚修好的原配置整份覆盖。
        let mut cache_defaults = recoverable;
        if !recoverable {
            let quarantined = path().map(|p| quarantine_broken(&p, None)).unwrap_or(false);
            if !quarantined {
                block_save_after_failed_quarantine();
            }
            cache_defaults = false;
        }
        let text = result.unwrap_or_default();
        // 语法错误 / 非对象根节点会让 parse 直接回默认值；若放任不管，下一次
        // 保存会把默认值整份写回，原配置永久丢失。先把损坏文件改名留档，
        // 之后的 save 写的是新文件，用户仍可从 .broken-* 备份恢复。
        if is_broken_config(&text) {
            let quarantined = path()
                .map(|p| quarantine_broken(&p, Some(&text)))
                .unwrap_or(false);
            if !quarantined {
                block_save_after_failed_quarantine();
                cache_defaults = false;
            }
        }
        let loaded = parse(&text);
        if !cache_defaults {
            return loaded;
        }
        let mut guard = cache().write().unwrap_or_else(|e| e.into_inner());
        guard.get_or_insert(loaded).clone()
    }
}

/// Writes a temporary file beside the real one and renames it into place.
/// `std::fs::rename` on Windows uses `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`,
/// so a crash or a failed serialize leaves the previous settings intact rather
/// than a truncated file that silently resets everything on next start.
/// Cache-last: on failure the process keeps the settings the user can see.
pub fn save(settings: &Settings) -> Result<()> {
    let path = path()?;
    if SAVE_BLOCKED.load(Ordering::Acquire) {
        // 启动时的瞬时 IO/隔离失败不该让整个会话永远不能保存。磁盘上的文件
        // 若已恢复成合法配置，就解除封锁并继续；否则保持拒绝，绝不覆盖原文件。
        if !save_restored_by_valid_file(&path) {
            return Err(Error::new(
                "配置文件暂时无法写入，本次会话已暂停保存；请检查 settings.json 后重试或重启",
            ));
        }
        SAVE_BLOCKED.store(false, Ordering::Release);
    }
    let _write_guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(settings).map_err(|e| Error::new(format!("{e}")))?;
    // 临时名带自增序号：即便将来有后台任务加入 save，也不会共用同一个文件。
    let seq = SAVE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp-{}-{}", std::process::id(), seq));
    write_temp_file(&tmp, |p| std::fs::write(p, &text))?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    *cache().write().unwrap_or_else(|e| e.into_inner()) = Some(settings.clone());
    Ok(())
}

/// 写临时文件；写入失败（磁盘满 / 目录只读 / 句柄被占用）时删除可能残留的
/// 半成品，避免 `settings.tmp-<pid>` 散落在配置目录里。
/// `write` 以参数注入，便于单测模拟“建了文件但返回错误”的半写入场景。
fn write_temp_file(
    tmp: &Path,
    write: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if let Err(e) = write(tmp) {
        let _ = std::fs::remove_file(tmp);
        return Err(e);
    }
    Ok(())
}

/// 删除目录下所有 `settings.tmp-*` 残留（上次进程被强杀时 save 来不及清理的）。
fn cleanup_temp_files_in(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("settings.tmp-") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// 启动时 best-effort 清理陈旧的 `settings.tmp-<pid>` 临时文件。
/// 正常路径下 save 失败会自己删除，这里只兜底进程被强杀的情况；
/// 任何失败都静默忽略，绝不影响启动。需要主会话在 app.rs 的启动 sweep 里接线调用。
pub fn cleanup_stale_temp_files() {
    if let Ok(p) = path()
        && let Some(parent) = p.parent()
    {
        cleanup_temp_files_in(parent);
    }
}

fn cache() -> &'static RwLock<Option<Settings>> {
    static CACHE: RwLock<Option<Settings>> = RwLock::new(None);
    &CACHE
}

/// 损坏配置隔离失败时，本次进程一律拒绝保存：否则默认值会把用户刚修好的
/// settings.json 整份覆盖。只在进程内生效，重启后可重新尝试。
static SAVE_BLOCKED: AtomicBool = AtomicBool::new(false);
/// 序列化 → 写临时文件 → rename 全程持锁，避免后台任务加入后两个 save
/// 共用同一个临时文件、互相发布半写内容。
static SAVE_LOCK: Mutex<()> = Mutex::new(());
static SAVE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg_attr(test, allow(dead_code))] // 测试下 `get()` 不读盘
fn block_save_after_failed_quarantine() {
    SAVE_BLOCKED.store(true, Ordering::Release);
    crate::perf::log_app("settings.json 隔离失败：本次进程已禁用保存，避免默认值覆盖原文件");
}

/// 隔离失败后磁盘文件是否已恢复成合法配置；是则可以解除保存封锁。
fn save_restored_by_valid_file(path: &Path) -> bool {
    std::fs::read_to_string(path).ok().is_some_and(|text| {
        !is_broken_config(&text) && serde_json::from_str::<Settings>(&text).is_ok()
    })
}

/// 读配置文件，区分“文件不存在”与真正的 IO 失败。过去这里把所有错误都
/// 吞成空串，让合法配置在读取失败时被当成空配置回默认值，随后被 save 覆盖。
/// `path()` 失败（LOCALAPPDATA 未设置）也归为 NotFound，与首次启动同样处理。
#[cfg_attr(test, allow(dead_code))] // 测试下 `get()` 不读盘
fn read_file() -> std::io::Result<String> {
    let p = path().map_err(|e| std::io::Error::new(std::io::ErrorKind::NotFound, e.to_string()))?;
    std::fs::read_to_string(p)
}

/// 读配置的结果是否能按“空配置=默认值”继续。只有读到文本和文件不存在
/// （首次启动）成立；其它 IO 错误必须走隔离分支，否则默认值会被 save
/// 写回并覆盖原文件。抽成纯函数便于覆盖各分支，不必注入真实 IO 错误。
fn load_text_is_recoverable(result: &std::io::Result<String>) -> bool {
    match result {
        Ok(_) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// 文本非空但 JSON 语法错误（尾逗号、半截文件）或根节点不是对象时，`parse`
/// 只能回默认值。这类文件必须在加载路径上隔离，否则下一次保存会覆盖它。
fn is_broken_config(text: &str) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    !matches!(serde_json::from_str::<serde_json::Value>(text), Ok(value) if value.is_object())
}

/// 把损坏配置改名成同目录下的 `settings.json.broken-<pid>-<unix秒>`，
/// 撞名再加序号，避免多进程 / 多次启动互相覆盖。`rename` 而非复制，
/// 让后续 `save` 写一份全新的 settings.json。成功记一条 app 日志，
/// 失败静默返回 false（调用方照常用默认配置继续运行）。
/// `text` 为 None 表示文件读不到（IO 错误）：跳过内容一致性校验直接改名，
/// 这样才能保住原文件，不让默认值覆盖它。
fn quarantine_broken(path: &Path, text: Option<&str>) -> bool {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let Some(file_name) = path.file_name() else {
        return false;
    };
    let mut name = file_name.to_os_string();
    name.push(format!(".broken-{}-{}", std::process::id(), secs));
    let base = path.with_file_name(name);

    // 读取与隔离之间文件可能被另一进程修好：内容变了就不要动它，
    // 更不能把一份有效配置搬走。读不到文本时无从比对，直接隔离以保住原文件。
    if let Some(text) = text
        && std::fs::read_to_string(path).ok().as_deref() != Some(text)
    {
        return false;
    }
    for seq in 0..1024u32 {
        let candidate = if seq == 0 {
            base.clone()
        } else {
            let mut suffixed = base.clone().into_os_string();
            suffixed.push(format!("-{seq}"));
            PathBuf::from(suffixed)
        };
        // Windows 的 rename 会替换已存在的目标，所以先查重、撞名换序号，
        // 保证先前的备份不会被这一次覆盖。
        if candidate.exists() {
            continue;
        }
        match std::fs::rename(path, &candidate) {
            Ok(()) => {
                crate::perf::log_app(&format!(
                    "settings.json 语法错误或根节点不是对象，已隔离到 {}",
                    candidate.display()
                ));
                return true;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return false,
        }
    }
    false
}

/// A missing or malformed file falls back to defaults — a screenshot tool must
/// still capture when its settings are broken.
fn parse(text: &str) -> Settings {
    if text.trim().is_empty() {
        return Settings::default();
    }
    let mut settings = match serde_json::from_str::<Settings>(text) {
        Ok(settings) => settings,
        Err(e) => {
            // 一个坏值（`"captureMode":"banana"`、`"paperSize":"A3XL"`、
            // `backgroundRgba:[1,2]`）过去会让整份配置归零，连 baseUrl /
            // history / saveDir 一起丢掉，下次保存又覆盖原文件。这里改为
            // 逐字段恢复：只有坏字段回退默认，其它好字段全部保留。
            eprintln!("settings.json has invalid fields ({e}); recovering field by field");
            let input: serde_json::Value = match serde_json::from_str(text) {
                Ok(value) => value,
                Err(_) => return Settings::default(),
            };
            recover_settings(&input)
        }
    };
    // 直接反序列化也会把超大数组完整收进缓存，这里与恢复路径一样截断。
    cap_settings_vecs(&mut settings);
    // 数字输入可由手改配置写入越界值，读取时就钳到设置页声明的范围。
    settings.pin.wheel_step = settings.pin.wheel_step.clamp(1, 50);
    settings.pin.close_history_limit = settings.pin.close_history_limit.min(200);
    // 手改的空闲卸载秒数归到最近的档位，设置页下拉总能显示一个选中项。
    settings.local_model_idle_seconds = local_model_idle_choice(settings.local_model_idle_seconds);
    // 旧配置只有内嵌地址：首次读取时包装成一条 API 记录，不丢用户配置。
    settings.translation.migrate_legacy();
    settings
}

/// 读取单个字段：反序列化失败时保留默认值并记日志。各结构体都带
/// `#[serde(default)]`，因此缺失的键由字段类型自己补齐，未知键被忽略。
fn recover_field<T: serde::de::DeserializeOwned>(
    input: &serde_json::Value,
    key: &str,
    label: &str,
) -> Option<T> {
    let value = input.get(key)?;
    match serde_json::from_value::<T>(value.clone()) {
        Ok(value) => Some(value),
        Err(e) => {
            eprintln!("settings.json: 字段 {label} 无效（{e}），已回退默认值");
            None
        }
    }
}

/// 批量恢复一个结构体对象里的字段，避免逐个字段写重复的 fallback 逻辑。
macro_rules! recover_fields {
    ($input:expr, $out:expr, $prefix:literal $(, $key:literal => $field:ident)* $(,)?) => {
        $(
            if let Some(value) = recover_field($input, $key, concat!($prefix, ".", $key)) {
                $out.$field = value;
            }
        )*
    };
}

/// 只有这两个字符串数组没有 schema 上限：手改的超大数组会拖慢启动。
const MAX_STRING_VEC_LEN: usize = 256;

fn cap_string_vec(items: &mut Vec<String>, label: &str) {
    if items.len() > MAX_STRING_VEC_LEN {
        eprintln!(
            "settings.json: 字段 {label} 有 {} 项，超过 {MAX_STRING_VEC_LEN} 项，已截断",
            items.len()
        );
        items.truncate(MAX_STRING_VEC_LEN);
    }
}

fn cap_settings_vecs(settings: &mut Settings) {
    cap_string_vec(
        &mut settings.screenshot.hidden_toolbar_items,
        "screenshot.hiddenToolbarItems",
    );
    // 矩形/圆形改为常驻工具：旧配置里残留的隐藏值也要在读取时清掉，
    // 否则升级后仍会缺按钮，而设置页已无法再把它加回来。
    settings
        .screenshot
        .hidden_toolbar_items
        .retain(|id| id != crate::overlay::toolbar::RECT && id != crate::overlay::toolbar::ELLIPSE);
    cap_string_vec(
        &mut settings.screenshot.record_history_sources,
        "screenshot.recordHistorySources",
    );
}

/// `recover_field` 之外的专用恢复：先按类型恢复，再限制数组长度。
fn recover_string_vec(input: &serde_json::Value, key: &str, label: &str) -> Option<Vec<String>> {
    let mut items = recover_field(input, key, label)?;
    cap_string_vec(&mut items, label);
    Some(items)
}

/// 顶层字段逐个恢复。`screenshot` 内部含多个枚举，交给 `recover_screenshot`
/// 再按二级字段恢复，尽量少丢用户数据。新增字段必须在这里（或对应的
/// `recover_*`）接上，`field_recovery_covers_every_settings_field` 会检查。
fn recover_settings(input: &serde_json::Value) -> Settings {
    let mut out = Settings::default();
    if !input.is_object() {
        eprintln!("settings.json: 根节点不是对象，已回退默认值");
        return out;
    }
    out.ocr = recover_ocr(input.get("ocr"));
    out.translation = recover_translation(input.get("translation"));
    out.screenshot = recover_screenshot(input.get("screenshot"));
    out.pin = recover_pin(input.get("pin"));
    out.history = recover_history(input.get("history"));
    out.hotkeys = recover_hotkeys(input.get("hotkeys"));
    if let Some(value) = recover_field(input, "appearance", "appearance") {
        out.appearance = value;
    }
    if let Some(value) = recover_field(input, "runAsAdmin", "runAsAdmin") {
        out.run_as_admin = value;
    }
    if let Some(value) = recover_field(input, "localModelIdleSeconds", "localModelIdleSeconds") {
        out.local_model_idle_seconds = value;
    }
    out.record = recover_record(input.get("record"));
    out
}

fn recover_pin(input: Option<&serde_json::Value>) -> Pin {
    let mut out = Pin::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 pin 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "pin",
        "showMagnifier" => show_magnifier,
        "topmost" => topmost,
        "shadow" => shadow,
        "titlebar" => titlebar,
        "lock" => lock,
        "doubleClickClose" => double_click_close,
        "thumbToggle" => thumb_toggle,
        "wheelStep" => wheel_step,
        "closeConfirm" => close_confirm,
        "closeHistoryLimit" => close_history_limit,
        "universalText" => universal_text,
        "universalFile" => universal_file,
        "universalImage" => universal_image,
        "autoRecognize" => auto_recognize,
        "autoCopy" => auto_copy,
        "groupSwitch" => group_switch,
        "autoJoinGroup" => auto_join_group,
        "toolbarPosition" => toolbar_position,
        "panelPosition" => panel_position,
        "zoomMode" => zoom_mode,
    );
    out
}

fn recover_ocr(input: Option<&serde_json::Value>) -> Ocr {
    let mut out = Ocr::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 ocr 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "ocr", "modelsDir" => models_dir);
    recover_fields!(input, out, "ocr",
        "provider" => provider,
        "apiId" => api_id,
    );
    out
}

fn recover_translation(input: Option<&serde_json::Value>) -> Translation {
    let mut out = Translation::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 translation 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "translation",
        "baseUrl" => base_url,
        "model" => model,
        "targetLanguage" => target_language,
        "prompt" => prompt,
        "timeoutSeconds" => timeout_seconds,
        "allowInsecureHttp" => allow_insecure_http,
        "apis" => apis,
        "provider" => provider,
        "apiId" => api_id,
        "local" => local,
    );
    out.migrate_legacy();
    out
}

fn recover_history(input: Option<&serde_json::Value>) -> History {
    let mut out = History::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 history 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "history",
        "enabled" => enabled,
        "dir" => dir,
        "retentionDays" => retention_days,
        "limit" => limit,
        "maxDiskMib" => max_disk_mib,
        "keepPermanently" => keep_permanently,
    );
    out
}

fn recover_hotkeys(input: Option<&serde_json::Value>) -> Hotkeys {
    let mut out = Hotkeys::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 hotkeys 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "hotkeys",
        "region" => region,
        "copyOnly" => copy_only,
        "fullscreen" => fullscreen,
        "record" => record,
        "translateSelection" => translate_selection,
        "pinClipboard" => pin_clipboard,
        "pinSelection" => pin_selection,
    );
    out
}

fn recover_record(input: Option<&serde_json::Value>) -> Record {
    let mut out = Record::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 record 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "record",
        "fps" => fps,
        "quality" => quality,
        "showCursor" => show_cursor,
        "systemAudio" => system_audio,
        "microphone" => microphone,
        "countdown" => countdown,
        "saveDir" => save_dir,
        "filenameTemplate" => filename_template,
        "afterStop" => after_stop,
        "encoder" => encoder,
        "showFrame" => show_frame,
        "format" => format,
    );
    out
}

/// `screenshot` 是最大的字段：其中每个二级字段独立尝试，坏枚举只回退它自己。
fn recover_screenshot(input: Option<&serde_json::Value>) -> Screenshot {
    let mut out = Screenshot::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 screenshot 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "screenshot",
        "saveDir" => save_dir,
        "smartSelection" => smart_selection,
        "captureMode" => capture_mode,
        "showCursor" => show_cursor,
        "showGuides" => show_guides,
        "longCaptureAutoStart" => long_capture_auto_start,
        "leftDoubleClick" => left_double_click,
        "middleClick" => middle_click,
        "clickOutside" => click_outside,
        "toolbarPosition" => toolbar_position,
        "panelPosition" => panel_position,
        "toolbarRememberPos" => toolbar_remember_pos,
        "panelRememberPos" => panel_remember_pos,
        "showMagnifier" => show_magnifier,
        "showInfoBar" => show_info_bar,
        "showShortcutHints" => show_shortcut_hints,
        "selectionBorderStyle" => selection_border_style,
        "selectionBorderWidth" => selection_border_width,
        "selectionBorderColor" => selection_border_color,
    );
    // 两个数组字段需要额外的长度上限，避免损坏文件里的大数组拖慢启动。
    if let Some(value) =
        recover_string_vec(input, "hiddenToolbarItems", "screenshot.hiddenToolbarItems")
    {
        out.hidden_toolbar_items = value;
    }
    if let Some(value) = recover_string_vec(
        input,
        "recordHistorySources",
        "screenshot.recordHistorySources",
    ) {
        out.record_history_sources = value;
    }
    // 这些二级字段本身也是结构体，坏值再往下一层恢复，保住同结构里的好字段。
    out.annotation = recover_annotation(input.get("annotation"));
    out.text_style = recover_text_style(input.get("textStyle"));
    out.watermark = recover_watermark(input.get("watermark"));
    out.auto_scroll = recover_auto_scroll(input.get("autoScroll"));
    out.export = recover_export(input.get("export"));
    out.collage = recover_collage(input.get("collage"));
    out.pdf = recover_pdf(input.get("pdf"));
    // split 也逐字段恢复：坏 count 不再连方向 / 单位 / 网格一起丢掉。
    out.split = recover_split(input.get("split"));
    out
}

fn recover_annotation(input: Option<&serde_json::Value>) -> Annotation {
    let mut out = Annotation::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 screenshot.annotation 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "screenshot.annotation",
        "strokeWidth" => stroke_width,
        "strokeColor" => stroke_color,
        "mosaicBlock" => mosaic_block,
        "badgeSize" => badge_size,
    );
    out
}

fn recover_text_style(input: Option<&serde_json::Value>) -> TextStyle {
    let mut out = TextStyle::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 screenshot.textStyle 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "screenshot.textStyle",
        "fontSize" => font_size,
        "bold" => bold,
        "align" => align,
        "color" => color,
        "outlineWidth" => outline_width,
        "outlineColor" => outline_color,
        "frame" => frame,
        "bubbleBody" => bubble_body,
        "cornerRadius" => corner_radius,
    );
    out
}

fn recover_watermark(input: Option<&serde_json::Value>) -> Watermark {
    let mut out = Watermark::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 screenshot.watermark 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "screenshot.watermark",
        "text" => text,
        "opacity" => opacity,
        "position" => position,
        "scale" => scale,
        "tiled" => tiled,
        "timestamp" => timestamp,
        "imagePath" => image_path,
    );
    out
}

fn recover_auto_scroll(input: Option<&serde_json::Value>) -> AutoScroll {
    let mut out = AutoScroll::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 screenshot.autoScroll 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "screenshot.autoScroll",
        "intervalMs" => interval_ms,
        "notches" => notches,
    );
    out
}

fn recover_export(input: Option<&serde_json::Value>) -> Export {
    let mut out = Export::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 screenshot.export 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "screenshot.export",
        "format" => format,
        "quality" => quality,
        "filenameTemplate" => filename_template,
        "autoSave" => auto_save,
        "autoCopy" => auto_copy,
    );
    out
}

fn recover_collage(input: Option<&serde_json::Value>) -> CollageSettings {
    let mut out = CollageSettings::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 screenshot.collage 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "screenshot.collage",
        "direction" => direction,
        "sizing" => sizing,
        "border" => border,
        "spacing" => spacing,
        "backgroundRgba" => background_rgba,
        "rows" => rows,
        "columns" => columns,
    );
    out
}

fn recover_pdf(input: Option<&serde_json::Value>) -> PdfSettings {
    let mut out = PdfSettings::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 screenshot.pdf 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "screenshot.pdf",
        "stitchingMethod" => stitching_method,
        "templateType" => template_type,
        "spacingMm" => spacing_mm,
        "paperSize" => paper_size,
        "orientation" => orientation,
        "customWidthMm" => custom_width_mm,
        "customHeightMm" => custom_height_mm,
        "marginTopMm" => margin_top_mm,
        "marginBottomMm" => margin_bottom_mm,
        "marginLeftMm" => margin_left_mm,
        "marginRightMm" => margin_right_mm,
        "exportMode" => export_mode,
        "imageQuality" => image_quality,
    );
    out
}

/// `split` 定义在 imagesplit 模块，同样逐字段恢复，保持与 annotation /
/// collage 等结构体一致的退化方式：坏子字段回默认，好字段全部保留。
fn recover_split(input: Option<&serde_json::Value>) -> crate::imagesplit::SplitSettings {
    let mut out = crate::imagesplit::SplitSettings::default();
    let Some(input) = input else { return out };
    if !input.is_object() {
        eprintln!("settings.json: 字段 screenshot.split 不是对象，已回退默认值");
        return out;
    }
    recover_fields!(input, out, "screenshot.split",
        "direction" => direction,
        "splitType" => split_type,
        "unit" => unit,
        "count" => count,
        "rows" => rows,
        "columns" => columns,
        "pixels" => pixels,
        "percentage" => percentage,
        "overlapWidth" => overlap_width,
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_model_idle_defaults_and_clamps() {
        // 旧配置没有这个键：按 60 秒。
        let s = parse(r#"{"ocr": {}}"#);
        assert_eq!(s.local_model_idle_seconds, 60);
        let s = parse(r#"{"localModelIdleSeconds": 300}"#);
        assert_eq!(s.local_model_idle_seconds, 300);
        // 手改的非档位值读取时归档。
        let s = parse(r#"{"localModelIdleSeconds": 120}"#);
        assert_eq!(s.local_model_idle_seconds, 60);
        // 类型错回退默认值。
        let s = parse(r#"{"localModelIdleSeconds": "x", "runAsAdmin": true}"#);
        assert_eq!(s.local_model_idle_seconds, 60);
        assert!(s.run_as_admin);
        // 档位本身原样返回。
        for c in LOCAL_MODEL_IDLE_CHOICES {
            assert_eq!(local_model_idle_choice(c), c);
        }
        // 其它值归到最近一档；等距取较短。
        assert_eq!(local_model_idle_choice(1), 0);
        assert_eq!(local_model_idle_choice(15), 0);
        assert_eq!(local_model_idle_choice(16), 30);
        assert_eq!(local_model_idle_choice(45), 30);
        assert_eq!(local_model_idle_choice(120), 60);
        assert_eq!(local_model_idle_choice(180), 60);
        assert_eq!(local_model_idle_choice(181), 300);
        assert_eq!(local_model_idle_choice(u32::MAX), 900);
        let json = serde_json::to_string(&Settings::default()).unwrap();
        assert!(json.contains(r#""localModelIdleSeconds":60"#), "{json}");
    }

    #[test]
    fn record_group_has_defaults_and_recovers_per_field() {
        // 旧配置没有 record 组、也没有 hotkeys.record：全部按默认。
        let s = parse(r#"{"hotkeys": {"region": "Ctrl+Alt+Q"}}"#);
        assert_eq!(s.record, Record::default());
        assert_eq!(s.hotkeys.record, "Ctrl+Alt+R");
        assert_eq!(s.hotkeys.region, "Ctrl+Alt+Q");
        let d = Record::default();
        assert_eq!(d.fps, 30);
        assert_eq!(d.quality, "standard");
        assert!(d.show_cursor && d.system_audio && !d.microphone && d.show_frame);
        assert_eq!(d.countdown, 3);
        assert_eq!(d.save_dir, None);
        assert_eq!(d.filename_template, "FastPin_Rec_{date}_{time}");
        assert_eq!(d.after_stop, "notify");
        assert_eq!(d.encoder, "auto");
        assert_eq!(d.format, "mp4");
        assert_eq!(d.format_choice(), RecordFormat::Mp4);
        // 一个坏值只回退它自己。
        let s = parse(
            r#"{"record": {"fps": "x", "microphone": true, "encoder": "qsv", "format": "GIF"}}"#,
        );
        assert_eq!(s.record.fps, 30);
        assert!(s.record.microphone);
        assert_eq!(s.record.encoder, "qsv");
        assert_eq!(s.record.format, "GIF");
        assert_eq!(s.record.format_choice(), RecordFormat::Gif);
        assert_eq!(RecordFormat::from_key("webp"), RecordFormat::Webp);
        assert_eq!(RecordFormat::from_key("unknown"), RecordFormat::Mp4);
        assert_eq!(RecordFormat::Webp.extension(), "webp");
        assert_eq!(RecordFormat::Gif.name(), "GIF");
        // 档位归一。
        let r = Record {
            fps: 50,
            countdown: 4,
            ..Record::default()
        };
        assert_eq!(r.fps_choice(), 60);
        assert_eq!(r.countdown_choice(), 3);
        assert_eq!(
            Record {
                fps: 27,
                ..Record::default()
            }
            .fps_choice(),
            24
        );
        // 文件名模板与截图同一套规则。
        assert_eq!(
            d.expand_name_for("20261208", "104000", None),
            "FastPin_Rec_20261208_104000"
        );
        let blank = Record {
            filename_template: "  ".into(),
            ..Record::default()
        };
        assert_eq!(
            blank.expand_name_for("20261208", "104000", None),
            "FastPin_Rec_20261208_104000"
        );
        let json = serde_json::to_string(&Settings::default()).unwrap();
        assert!(json.contains(r#""record":{"fps":30"#), "{json}");
        assert!(json.contains(r#""record":"Ctrl+Alt+R""#), "{json}");
    }

    #[test]
    fn local_translation_defaults_and_recovers() {
        // 旧配置没有 local：默认轻量档、自动方向。
        let s = parse(r#"{"translation": {"provider": "local"}}"#);
        assert_eq!(s.translation.local, LocalTranslation::default());
        assert_eq!(s.translation.local.tier, "lite");
        assert_eq!(s.translation.local.direction, "auto");
        let s = parse(r#"{"translation": {"local": {"direction": "en"}}}"#);
        assert_eq!(s.translation.local.direction, "en");
        assert_eq!(s.translation.local.tier, "lite");
        // 类型错的整节回退默认值，不影响同级字段。
        let s = parse(r#"{"translation": {"local": 5, "apiId": "x"}}"#);
        assert_eq!(s.translation.local, LocalTranslation::default());
        assert_eq!(s.translation.api_id, "x");
        // 往返。
        let json = serde_json::to_string(&Settings::default()).unwrap();
        assert!(
            json.contains(r#""local":{"tier":"lite","direction":"auto"}"#),
            "{json}"
        );
    }

    #[test]
    fn selection_border_width_is_clamped_to_one_through_ten() {
        assert_eq!(clamped_selection_border_width(0), 1);
        assert_eq!(clamped_selection_border_width(1), 1);
        assert_eq!(clamped_selection_border_width(10), 10);
        assert_eq!(clamped_selection_border_width(u32::MAX), 10);
    }

    #[test]
    fn selection_border_color_parses_argb_and_falls_back() {
        assert_eq!(selection_border_argb("#F4F4F4"), 0xFF_F4F4F4);
        assert_eq!(selection_border_argb("#80FFFFFF"), 0x80_FFFFFF);
        assert_eq!(selection_border_argb(""), 0xFF_F4F4F4);
        assert_eq!(selection_border_argb("not-a-color"), 0xFF_F4F4F4);
    }

    #[test]
    fn selection_border_style_round_trips() {
        for style in SelectionBorderStyle::ALL {
            assert_eq!(SelectionBorderStyle::from_id(style.id()), style);
        }
        assert_eq!(
            SelectionBorderStyle::from_id("nonsense"),
            SelectionBorderStyle::Dashed
        );
        assert_eq!(
            SelectionBorderStyle::default(),
            SelectionBorderStyle::Dashed
        );
    }

    #[test]
    fn legacy_hidden_rect_and_ellipse_are_ignored() {
        let mut settings = Settings::default();
        settings.screenshot.hidden_toolbar_items =
            vec!["rect".into(), "ellipse".into(), "text".into()];
        cap_settings_vecs(&mut settings);
        assert_eq!(settings.screenshot.hidden_toolbar_items, ["text"]);
    }

    #[test]
    fn save_stays_blocked_until_the_file_is_valid_again() {
        let dir = test_dir("save-restore");
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "not json").unwrap();
        assert!(!save_restored_by_valid_file(&path));
        std::fs::write(&path, serde_json::to_string(&Settings::default()).unwrap()).unwrap();
        assert!(save_restored_by_valid_file(&path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// %TEMP% 在受限 CI / 沙箱里可能不可写。测试文件统一放到 crate 的
    /// target/ 下（cargo 已为该目录授予写权限），pid + 序号保证并行测试
    /// 各有独立目录；各测试结束时用 remove_dir_all 清理自己的目录。
    fn test_dir(label: &str) -> PathBuf {
        use std::sync::atomic::AtomicUsize;
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "fastpin-config-test-{}-{seq}-{label}",
                std::process::id()
            ));
        std::fs::create_dir_all(&dir).expect("creates test dir under target");
        dir
    }

    #[test]
    fn missing_or_broken_file_falls_back_to_defaults() {
        for text in ["", "not json", "{", "[]"] {
            let s = parse(text);
            assert_eq!(s.translation.model, "gpt-4o-mini", "{text:?}");
            assert_eq!(s.translation.target_language, "zh-CN", "{text:?}");
            assert_eq!(s.translation.timeout_seconds, 30, "{text:?}");
            assert!(s.translation.base_url.is_empty(), "{text:?}");
            assert!(s.ocr.models_dir.is_none(), "{text:?}");
            assert!(s.screenshot.hidden_toolbar_items.is_empty(), "{text:?}");
        }
    }

    #[test]
    fn absent_fields_keep_their_defaults() {
        let s = parse(r#"{"translation": {"baseUrl": "https://api.example.com/v1"}}"#);
        assert_eq!(s.translation.base_url, "https://api.example.com/v1");
        assert_eq!(s.translation.model, "gpt-4o-mini");
        assert_eq!(s.translation.timeout_seconds, 30);
    }

    /// 旧版配置文件里残留的本地翻译字段是未知键：`#[serde(default)]` 负责
    /// 补齐缺省值，serde 默认忽略未知键，逐字段恢复路径也会把它们丢掉。
    /// 用户手动升级设置文件时不能因为这些残留字段而丢失 API 配置。
    #[test]
    fn leftover_local_translate_fields_are_ignored() {
        let text = r#"{
          "translation": {
            "baseUrl": "https://api.example.com/v1",
            "localModelsDir": "D:/models",
            "localThreads": 8,
            "defaultService": "haidass-143m-fp16",
            "localServices": [{
              "id": "haidass-143m-fp16",
              "name": "Haidass Translate 143M · FP16",
              "downloadUrl": "https://example.com/model.zip",
              "archiveBytes": 224593262
            }]
          }
        }"#;
        // `parse` 会把旧的 inline base_url 迁移成一条默认 API，保证升级后
        // 云端识别继续可用；直接反序列化不经过 parse，只保留内联字段。
        let mut expected = Translation {
            base_url: "https://api.example.com/v1".into(),
            ..Translation::default()
        };
        expected.migrate_legacy();
        assert_eq!(parse(text).translation, expected);
        let direct: Settings = serde_json::from_str(text).expect("unknown keys are ignored");
        assert_eq!(direct.translation.base_url, expected.base_url);

        // 未知键即使用户改成了奇怪的类型也一样被忽略。
        let weird = r#"{"translation": {"localServices": "not-an-array", "localThreads": "8"}}"#;
        assert_eq!(parse(weird).translation, Translation::default());
        let direct: Settings =
            serde_json::from_str(weird).expect("unknown keys of any JSON type are ignored");
        assert_eq!(direct.translation, Translation::default());

        // 同时存在坏字段时走逐字段恢复路径：未知键仍被丢弃，好字段保留。
        let mixed = r#"{"translation": {
          "baseUrl": "https://api.example.com/v1",
          "timeoutSeconds": "30",
          "defaultService": "haidass-143m-fp16",
          "localServices": [{"id": "custom"}]
        }}"#;
        assert_eq!(parse(mixed).translation, expected);
        // parse(mixed) 走逐字段恢复路径：超时是坏字段，走默认值 30。
        assert_eq!(parse(mixed).translation.timeout_seconds, 30);

        // 再次写回时这些残留字段不会复活。
        let json = serde_json::to_string(&parse(text).translation).expect("serializes");
        for key in [
            "localModelsDir",
            "localThreads",
            "defaultService",
            "localServices",
            "downloadUrl",
        ] {
            assert!(!json.contains(key), "{key} survived in {json}");
        }
    }

    #[test]
    fn a_bad_field_does_not_discard_the_rest_of_the_file() {
        let s = parse(
            r#"{
              "translation": {"baseUrl": "https://api.example.com/v1", "timeoutSeconds": "30"},
              "ocr": {"modelsDir": "D:/models"}
            }"#,
        );
        assert_eq!(s.translation.base_url, "https://api.example.com/v1");
        // The bad type falls back to its own default; valid fields survive.
        assert_eq!(s.translation.timeout_seconds, 30);
        assert_eq!(
            s.ocr.models_dir.as_deref(),
            Some(std::path::Path::new("D:/models"))
        );
    }

    /// 坏枚举 / 坏定长数组只能通过 JSON 种类检查，却在第二次反序列化时失败；
    /// 过去这会让 `unwrap_or_default()` 把整份配置归零。现在只回退坏字段。
    #[test]
    fn a_bad_enum_keeps_every_other_field() {
        let s = parse(
            r#"{
              "translation": {"baseUrl": "https://api.example.com/v1"},
              "history": {"dir": "D:/history"},
              "screenshot": {
                "captureMode": "banana",
                "saveDir": "D:/shots",
                "collage": {"backgroundRgba": [1, 2], "spacing": 9},
                "pdf": {"paperSize": "A3XL", "imageQuality": 55}
              }
            }"#,
        );
        // 好字段一个都不能丢。
        assert_eq!(s.translation.base_url, "https://api.example.com/v1");
        assert_eq!(
            s.history.dir.as_deref(),
            Some(std::path::Path::new("D:/history"))
        );
        assert_eq!(
            s.screenshot.save_dir.as_deref(),
            Some(std::path::Path::new("D:/shots"))
        );
        assert_eq!(s.screenshot.collage.spacing, 9);
        assert_eq!(s.screenshot.pdf.image_quality, 55);
        // 坏枚举与坏定长数组只回退各自字段的默认值。
        assert_eq!(s.screenshot.capture_mode, CaptureMode::Auto);
        assert_eq!(s.screenshot.collage.background_rgba, [255, 255, 255, 255]);
        assert_eq!(s.screenshot.pdf.paper_size, PaperSize::A4);
    }

    #[test]
    fn keys_are_camel_case() {
        let s = parse(
            r#"{
              "ocr": {"modelsDir": "D:/models"},
              "screenshot": {"hiddenToolbarItems": ["text", "redo"]},
              "translation": {
                "baseUrl": "https://x/v1",
                "model": "qwen-plus",
                "targetLanguage": "en",
                "prompt": "be terse",
                "timeoutSeconds": 5
              }
            }"#,
        );
        assert_eq!(
            s.ocr.models_dir.as_deref(),
            Some(std::path::Path::new("D:/models"))
        );
        assert_eq!(s.screenshot.hidden_toolbar_items, ["text", "redo"]);
        assert_eq!(s.translation.base_url, "https://x/v1");
        assert_eq!(s.translation.model, "qwen-plus");
        assert_eq!(s.translation.target_language, "en");
        assert_eq!(s.translation.prompt, "be terse");
        assert_eq!(s.translation.timeout_seconds, 5);
    }

    /// The settings window round-trips through this pair; a field that
    /// serializes under a different name than it parses would silently reset.
    /// A settings.json written before the annotation/watermark/hotkey fields
    /// existed must still load: `#[serde(default)]` fills the gaps instead of
    /// erroring out and dropping every other setting with it.
    #[test]
    fn a_legacy_file_keeps_the_fields_it_never_had() {
        let s = parse(
            r#"{
              "translation": {"targetLanguage": "en", "timeoutSeconds": 12},
              "screenshot": {"saveDir": "D:/shots"}
            }"#,
        );
        assert_eq!(s.translation.target_language, "en");
        assert_eq!(s.translation.timeout_seconds, 12);
        assert_eq!(
            s.screenshot.save_dir.as_deref(),
            Some(std::path::Path::new("D:/shots"))
        );
        // Fields absent from that old file fall back to the shipped defaults.
        assert_eq!(s.translation.model, "gpt-4o-mini");
        assert!(s.translation.base_url.is_empty());
        assert!(s.ocr.models_dir.is_none());
        assert!(s.screenshot.hidden_toolbar_items.is_empty());
        assert_eq!(
            s.screenshot.annotation.stroke_color,
            Annotation::default().stroke_color
        );
        assert_eq!(
            s.screenshot.watermark.position,
            Watermark::default().position
        );
        // 旧文件没有这两个开关时回落到默认行为：只复制、不写文件。
        assert!(!s.screenshot.export.auto_save);
        assert!(s.screenshot.export.auto_copy);
        assert_eq!(s.hotkeys.region, Hotkeys::default().region);
        // A file written before the appearance field existed starts with the
        // gpui-kit default light variant.
        assert_eq!(s.appearance, DEFAULT_APPEARANCE);
        assert!(!s.dark());
    }

    #[test]
    fn appearance_variant_names_roundtrip() {
        assert_eq!(Settings::default().appearance, DEFAULT_APPEARANCE);
        // 变体注册名（含空格）原样写入、原样读回，不依赖任何内置 tint id。
        for name in [
            DEFAULT_APPEARANCE,
            DEFAULT_DARK_APPEARANCE,
            "Catppuccin Latte",
            "Catppuccin Mocha",
            "Tokyo Moon",
            "Tokyo Storm",
        ] {
            let s = Settings {
                appearance: name.into(),
                ..Default::default()
            };
            let json = serde_json::to_string_pretty(&s).expect("serializes");
            assert!(
                json.contains(&format!("\"appearance\": \"{name}\"")),
                "{json}"
            );
            let back = parse(&json);
            assert_eq!(back.appearance, name, "{name}");
        }
        // 手改的未知值也不会让整个配置文件失效；主题切换时回退默认浅色。
        let unknown = parse(r#"{"appearance": "nonsense"}"#);
        assert_eq!(unknown.appearance, "nonsense");
        assert!(!unknown.dark());
    }

    #[test]
    fn appearance_dark_is_a_name_heuristic() {
        // 真实明暗由 ThemeConfig.mode 决定；这里只验证历史名字启发式。
        assert!(!appearance_dark(DEFAULT_APPEARANCE));
        for name in [
            DEFAULT_DARK_APPEARANCE,
            "macOS Classic Dark",
            "Ayu Dark",
            "legacy-dark",
            "DARK",
        ] {
            assert!(appearance_dark(name), "{name}");
        }
        assert!(!appearance_dark("Catppuccin Mocha"));
        assert!(!appearance_dark(""));
        assert!(!appearance_dark("nonsense"));
    }

    #[test]
    fn theme_variant_names_do_not_need_a_dark_suffix() {
        // 真实明暗由 ThemeConfig.mode 决定，与名字后缀无关。下面的名字启发式
        // 只按是否含 "dark" 猜测，因此无后缀的深色变体不会被它识别为深色——
        // 这正说明深色变体靠 mode 而非后缀决定明暗，启发式仅按名字猜。
        for name in ["Catppuccin Mocha", "Tokyo Moon", "Adventure"] {
            assert!(!appearance_dark(name), "{name}");
        }
        assert!(!appearance_dark("Ayu Light"));
        assert!(appearance_dark("Ayu Dark"));
        // 大小写不敏感，首尾空白不影响判断。
        assert!(appearance_dark("  DARK  "));
    }

    #[test]
    fn what_we_write_is_what_we_read_back() {
        let mut before = Settings::default();
        before.translation.base_url = "https://x/v1".into();
        before.translation.prompt = "be terse".into();
        before.translation.target_language = "ja".into();
        before.translation.timeout_seconds = 60;
        before.translation.allow_insecure_http = true;
        before.screenshot.hidden_toolbar_items = vec!["text".into()];
        before.ocr.models_dir = Some(PathBuf::from("D:/models"));

        let json = serde_json::to_string_pretty(&before).expect("serializes");
        // 翻译字段全部走 camelCase，和老字段保持同一套命名约定。
        assert!(json.contains("\"baseUrl\""), "{json}");
        assert!(json.contains("\"targetLanguage\""), "{json}");
        assert!(json.contains("\"timeoutSeconds\""), "{json}");
        assert!(json.contains("\"allowInsecureHttp\""), "{json}");
        let after = parse(&json);

        assert_eq!(after.translation.base_url, before.translation.base_url);
        assert_eq!(after.translation.prompt, before.translation.prompt);
        assert_eq!(after.translation.model, before.translation.model);
        assert_eq!(
            after.translation.target_language,
            before.translation.target_language
        );
        assert_eq!(
            after.translation.timeout_seconds,
            before.translation.timeout_seconds
        );
        assert_eq!(
            after.translation.allow_insecure_http,
            before.translation.allow_insecure_http
        );
        assert_eq!(
            after.screenshot.hidden_toolbar_items,
            before.screenshot.hidden_toolbar_items
        );
        assert_eq!(after.ocr.models_dir, before.ocr.models_dir);
        assert_eq!(after.screenshot.annotation.stroke_color, "#FA3C3C");
    }

    /// 缺省值与旧行为一致：「完成」只复制，不写文件。
    #[test]
    fn export_auto_flags_default_to_clipboard_only() {
        let export = Export::default();
        assert!(!export.auto_save);
        assert!(export.auto_copy);

        // 从未写过这两个键的配置文件也必须保留这一行为。
        let s = parse(r#"{"screenshot": {"export": {}}}"#);
        assert!(!s.screenshot.export.auto_save);
        assert!(s.screenshot.export.auto_copy);
    }

    #[test]
    fn export_auto_flags_use_camel_case_keys_and_roundtrip() {
        let s = parse(r#"{"screenshot": {"export": {"autoSave": true, "autoCopy": false}}}"#);
        assert!(s.screenshot.export.auto_save);
        assert!(!s.screenshot.export.auto_copy);

        let json = serde_json::to_string(&s.screenshot.export).expect("serializes");
        assert!(json.contains("\"autoSave\":true"), "{json}");
        assert!(json.contains("\"autoCopy\":false"), "{json}");
        let back: Export = serde_json::from_str(&json).expect("parses");
        assert_eq!(back.auto_save, s.screenshot.export.auto_save);
        assert_eq!(back.auto_copy, s.screenshot.export.auto_copy);
    }

    #[test]
    fn auto_scroll_defaults_match_the_shared_step_policy() {
        let s = Settings::default();
        assert_eq!(s.screenshot.auto_scroll.interval_ms, 600);
        assert_eq!(s.screenshot.auto_scroll.notches, 1);
        assert_eq!(
            s.screenshot.auto_scroll.step(),
            crate::scroll_step::ScrollStep::new()
        );
    }

    #[test]
    fn auto_scroll_values_are_clamped_when_applied() {
        // A hand-edited file must not be able to push the beat outside the
        // stitcher's motion window or the step past the notch ceiling.
        let s = AutoScroll {
            interval_ms: 10,
            notches: 999,
        };
        assert_eq!(s.step().interval, crate::scroll_step::MIN_INTERVAL);
        assert_eq!(s.step().notches, crate::scroll_step::MAX_NOTCHES);

        let s = AutoScroll {
            interval_ms: 5000,
            notches: 0,
        };
        assert_eq!(s.step().interval, crate::scroll_step::MAX_INTERVAL);
        assert_eq!(s.step().notches, crate::scroll_step::DEFAULT_NOTCHES);
    }

    #[test]
    fn absent_auto_scroll_keeps_its_defaults() {
        let s = parse(r#"{"screenshot": {}}"#);
        assert_eq!(s.screenshot.auto_scroll.interval_ms, 600);
        assert_eq!(s.screenshot.auto_scroll.notches, 1);
    }

    #[test]
    fn annotation_defaults_match_the_editor_constants() {
        let a = Annotation::default();
        assert_eq!(a.stroke_argb(), crate::overlay::theme::STROKE_ARGB);
        assert_eq!(
            a.clamped_stroke_width(),
            crate::overlay::editor::DEFAULT_STROKE_WIDTH
        );
        assert_eq!(
            a.clamped_mosaic_block(),
            crate::overlay::editor::DEFAULT_MOSAIC_BLOCK
        );
        assert_eq!(a.clamped_badge_size(), crate::overlay::editor::BADGE_RADIUS);
    }

    #[test]
    fn hex_colors_parse_both_forms() {
        assert_eq!(parse_hex_color("#FA3C3C"), Some(0xFFFA_3C3C));
        assert_eq!(parse_hex_color("fa3c3c"), Some(0xFFFA_3C3C));
        assert_eq!(parse_hex_color("#80FA3C3C"), Some(0x80FA_3C3C));
        assert_eq!(parse_hex_color("red"), None);
        assert_eq!(parse_hex_color("#12345"), None);
    }

    /// Hand-edited extremes must not break the renderer.
    #[test]
    fn annotation_values_are_clamped_when_applied() {
        let a = Annotation {
            stroke_width: 999.0,
            stroke_color: String::new(),
            mosaic_block: 0,
            badge_size: 999.0,
        };
        assert_eq!(a.clamped_stroke_width(), 20.0);
        assert_eq!(a.clamped_mosaic_block(), 4);
        assert_eq!(a.clamped_badge_size(), 40.0);
        assert_eq!(a.stroke_argb(), crate::overlay::theme::STROKE_ARGB);
    }

    #[test]
    fn annotation_badge_size_round_trips_and_clamps_when_applied() {
        let s = parse(r##"{ "screenshot": { "annotation": { "badgeSize": 28 } } }"##);
        assert_eq!(s.screenshot.annotation.badge_size, 28.0);
        assert_eq!(s.screenshot.annotation.clamped_badge_size(), 28.0);
        let s = parse(r##"{ "screenshot": { "annotation": { "badgeSize": 999 } } }"##);
        assert_eq!(s.screenshot.annotation.clamped_badge_size(), 40.0);
        let json = serde_json::to_string(&s).expect("serializes");
        assert!(json.contains("\"badgeSize\""), "{json}");
    }

    #[test]
    fn watermark_defaults_match_the_ui_presets() {
        let wm = Watermark::default();
        assert_eq!(wm.opacity, 50);
        assert_eq!(wm.position, "bottomRight");
        assert_eq!(wm.scale, 1.0);
        assert!(!wm.tiled);
        assert!(!wm.timestamp);
        assert!(!wm.is_visible());
    }

    #[test]
    fn watermark_is_visible_only_when_text_timestamp_or_image() {
        let mut wm = Watermark::default();
        assert!(!wm.is_visible());
        wm.text = "机密".into();
        assert!(wm.is_visible());
        wm.text.clear();
        wm.timestamp = true;
        assert!(wm.is_visible());
        wm.timestamp = false;
        wm.image_path = Some(PathBuf::from("C:/does/not/exist.png"));
        assert!(
            !wm.is_visible(),
            "a missing image must not enable the watermark"
        );
    }

    #[test]
    fn watermark_resolved_text_prepends_the_stamp() {
        let mut wm = Watermark {
            text: "内部资料".into(),
            ..Default::default()
        };
        assert_eq!(wm.resolved_text(), "内部资料");
        wm.timestamp = true;
        let out = wm.resolved_text();
        assert!(out.ends_with("内部资料"));
        // `YYYY-MM-DD HH:MM:SS  内部资料`
        assert!(out.len() >= "内部资料".len() + 19);
    }

    #[test]
    fn watermark_position_roundtrips_through_its_key() {
        for p in WatermarkPosition::ALL {
            assert_eq!(WatermarkPosition::from_key(p.key()), p);
        }
        // An unknown key falls back to the default (BottomRight).
        assert_eq!(
            WatermarkPosition::from_key("nonsense"),
            WatermarkPosition::default()
        );
    }

    #[test]
    fn watermark_serializes_and_parses_back() {
        let wm = Watermark {
            text: "机密".into(),
            position: "topLeft".into(),
            scale: 2.0,
            image_path: Some(PathBuf::from("D:/a/b.png")),
            ..Default::default()
        };
        let json = serde_json::to_string(&wm).expect("serializes");
        let back: Watermark = serde_json::from_str(&json).expect("parses");
        assert_eq!(back.text, "机密");
        assert_eq!(back.position, "topLeft");
        assert_eq!(back.scale, 2.0);
        assert_eq!(back.image_path, Some(PathBuf::from("D:/a/b.png")));
    }

    /// 手写模板可能长达上万字符（超过 MAX_PATH），也可能正好是 Windows
    /// 保留设备名。截断 + 转义后保存才不会失败，正常文件名保持不变。
    #[test]
    fn sanitize_stem_caps_length_and_escapes_reserved_names() {
        let long = "a".repeat(10_000);
        let out = sanitize_stem(&long);
        assert_eq!(out.chars().count(), MAX_FILENAME_STEM_CHARS);

        for name in ["CON", "nul", "COM1", "Lpt9", "aux", "prn", "CONIN$"] {
            let out = sanitize_stem(name);
            assert_ne!(out, name, "{name:?} 必须转义");
            assert!(out.starts_with(name), "{name:?} 不应被改写正文");
            assert!(out.ends_with('_'), "{name:?} 应加下划线后缀");
        }
        assert_eq!(sanitize_stem("con.txt"), "con_.txt");
        assert_eq!(sanitize_stem("CON .txt"), "CON_.txt");

        let export = Export {
            filename_template: long,
            ..Default::default()
        };
        assert_eq!(
            export.expand_name("20260101", "120000").chars().count(),
            MAX_FILENAME_STEM_CHARS
        );
        // 默认模板（以及任何普通名字）一个字符都不变。
        let normal = Export::default();
        assert_eq!(
            normal.expand_name("20260101", "120000"),
            "FastPin_20260101_120000"
        );
    }

    /// 长路径助手：只有长绝对路径才加 `\\?\`，短路径、相对路径与已有
    /// 前缀的路径保持原样，UNC 映射到 `\\?\UNC\` 形式。
    #[test]
    #[cfg(windows)]
    fn extended_path_prefixes_only_long_absolute_paths() {
        let short = Path::new(r"C:\Users\me\FastPin\shot.png");
        assert_eq!(
            extended_path(short),
            short.to_path_buf(),
            "短绝对路径不应加 \\?\\ 前缀"
        );

        let long = Path::new(r"C:\").join("d".repeat(250)).join("shot.png");
        let extended = extended_path(&long);
        let text = extended.to_string_lossy();
        assert!(text.starts_with(r"\\?\C:\"), "长绝对路径应加 \\?\\ 前缀");
        assert!(!text.contains('/'), "\\?\\ 路径不得保留正斜杠");
        assert_eq!(extended_path(&extended), extended, "重复调用应幂等");
    }

    #[test]
    #[cfg(windows)]
    fn extended_path_leaves_relative_paths_untouched() {
        let relative = Path::new(
            "some/relative/path/with/a/very/very/very/long/name/that/definitely/exceeds/the/extended/path/threshold",
        );
        assert_eq!(
            extended_path(relative),
            relative.to_path_buf(),
            "相对路径不能加前缀"
        );
    }

    #[test]
    #[cfg(windows)]
    fn extended_path_handles_unc_and_dot_components() {
        let unc = Path::new(r"\\server\share")
            .join("d".repeat(250))
            .join("shot.png");
        let text = extended_path(&unc).to_string_lossy().into_owned();
        assert!(
            text.starts_with(r"\\?\UNC\server\share\"),
            "UNC 应转成 \\?\\UNC\\ 形式"
        );

        let dotted = Path::new(r"C:\a\..\b").join("d".repeat(250));
        let normalized = extended_path(&dotted).to_string_lossy().into_owned();
        assert!(!normalized.contains(".."), "\\?\\ 路径必须消去 .. 组件");
        assert!(
            normalized.starts_with(r"\\?\C:\b\"),
            "规范化后应为 C:\\b\\..."
        );
    }

    /// Shell API 只认普通 Win32 路径：`\\?\` 必须剥掉，UNC 还原成 `\\server`。
    #[test]
    #[cfg(windows)]
    fn shell_path_strips_extended_prefixes() {
        let local = Path::new(r"\\?\C:\Users\me\FastPin\history");
        assert_eq!(
            shell_path(local),
            PathBuf::from(r"C:\Users\me\FastPin\history"),
            "本地长路径应去掉 \\?\\ 前缀"
        );

        let unc = Path::new(r"\\?\UNC\server\share\FastPin");
        assert_eq!(
            shell_path(unc),
            PathBuf::from(r"\\server\share\FastPin"),
            "UNC 长路径应还原为 \\server\\share"
        );

        let plain = Path::new(r"C:\Users\me\FastPin");
        assert_eq!(shell_path(plain), plain.to_path_buf(), "无前缀路径原样返回");
        assert_eq!(
            shell_path(&shell_path(local)),
            shell_path(local),
            "重复调用应幂等"
        );
    }

    /// 阈值必须为追加的文件名留余量：190 及以下不加前缀，200 必须加。
    #[test]
    #[cfg(windows)]
    fn extended_path_threshold_reserves_room_for_file_name() {
        let boundary = r"C:\".len();
        let short = Path::new(r"C:\").join("d".repeat(190 - boundary));
        assert_eq!(path_length(&short), 190, "测试路径长度应为 190");
        assert_eq!(extended_path(&short), short, "190 及以下不应加 \\?\\ 前缀");

        let long = Path::new(r"C:\").join("d".repeat(200 - boundary));
        let text = extended_path(&long).to_string_lossy().into_owned();
        assert!(
            text.starts_with(r"\\?\C:\"),
            "200 字符的父目录必须加 \\?\\ 前缀"
        );
    }

    /// 深目录必须压缩文件名主干预算，普通目录沿用 200 字符硬上限。
    #[test]
    fn stem_budget_shrinks_for_deep_parent_directories() {
        let shallow = Path::new(r"C:\Pictures\FastPin");
        let deep = Path::new(r"C:\Pictures").join("d".repeat(250));
        assert_eq!(
            stem_budget(None, "png"),
            MAX_FILENAME_STEM_CHARS,
            "无父目录时沿用固定上限"
        );
        assert!(
            stem_budget(Some(&deep), "png") < stem_budget(Some(shallow), "png"),
            "深目录应留出更多路径预算"
        );
        assert_eq!(
            stem_budget(Some(&deep), "png"),
            MIN_FILENAME_STEM_CHARS,
            "极深目录至少保留最小主干"
        );

        let export = Export {
            filename_template: "a".repeat(200),
            ..Default::default()
        };
        let stem = export.expand_name_for("20260101", "120000", Some(&deep));
        assert_eq!(
            stem.chars().count(),
            MIN_FILENAME_STEM_CHARS,
            "深目录下按剩余预算截断主干"
        );
    }

    /// 语法错误不能只回默认值：下一次保存会把默认值整份写回原文件。
    /// 加载路径必须先把损坏文件改名留档，且不覆盖已有备份。
    #[test]
    fn broken_config_is_quarantined_before_defaults_are_saved() {
        let dir = test_dir("quarantine");
        let path = dir.join("settings.json");
        let prefix = "settings.json.broken-";

        fn backups(dir: &Path, prefix: &str) -> Vec<PathBuf> {
            let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
                .expect("reads test dir")
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(prefix))
                })
                .collect();
            found.sort();
            found
        }

        // 尾逗号是语法错误，parse 会直接回默认值，必须先隔离原文件。
        let first = "{\"appearance\": \"Default Light\",}";
        std::fs::write(&path, first).expect("writes broken file");
        assert!(quarantine_broken(&path, Some(first)));
        assert!(!path.exists(), "损坏文件应已被移走");
        let first_backups = backups(&dir, prefix);
        assert_eq!(first_backups.len(), 1, "应留下一份备份");
        let saved = std::fs::read_to_string(&first_backups[0]).expect("reads backup");
        assert_eq!(saved, first, "备份内容必须原样保留");
        assert!(is_broken_config(first));

        // 第二次损坏要另建备份（撞名加序号），不得覆盖第一次的内容。
        let second = "{\"screenshot\":";
        std::fs::write(&path, second).expect("writes second broken file");
        assert!(quarantine_broken(&path, Some(second)));
        assert!(!path.exists());
        let all = backups(&dir, prefix);
        assert_eq!(all.len(), 2, "第二次隔离应另建备份");
        let first_saved = std::fs::read_to_string(&all[0]).expect("reads first backup");
        let second_saved = std::fs::read_to_string(&all[1]).expect("reads second backup");
        assert_eq!(first_saved, first, "旧备份不能被覆盖");
        assert_eq!(second_saved, second);

        // 合法对象与空文件都不该被隔离。
        assert!(!is_broken_config(r#"{"appearance":"Default Light"}"#));
        assert!(!is_broken_config("   "));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 读取失败（杀软/同步占用/权限）不能被当成空配置：加载路径会用
    /// `quarantine_broken(.., None)` 把原文件改名留档，本次按默认值运行但
    /// 不写缓存，下次读盘已是 NotFound 才会缓存默认值。这里覆盖“无文本
    /// 可读”的隔离、备份内容保留，以及判定函数的各分支。
    #[test]
    fn read_failure_quarantines_original_and_keeps_backup() {
        let not_found = std::io::Error::new(std::io::ErrorKind::NotFound, "missing");
        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked");
        assert!(load_text_is_recoverable(&Ok(
            r#"{"appearance":"Default Light"}"#.into()
        )));
        assert!(load_text_is_recoverable(&Err(not_found)));
        assert!(!load_text_is_recoverable(&Err(denied)));

        let dir = test_dir("unreadable");
        let path = dir.join("settings.json");
        let prefix = "settings.json.broken-";
        // 合法配置：读取失败时绝不能被默认值覆盖，必须先原样留档。
        let original = r#"{"translation":{"baseUrl":"https://api.example.com/v1"}}"#;
        std::fs::write(&path, original).expect("writes valid config");
        assert!(quarantine_broken(&path, None));
        assert!(!path.exists(), "读取失败时原文件应已被隔离");
        let backups: Vec<PathBuf> = std::fs::read_dir(&dir)
            .expect("reads test dir")
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(prefix))
            })
            .collect();
        assert_eq!(backups.len(), 1, "应留下一份备份");
        let saved = std::fs::read_to_string(&backups[0]).expect("reads backup");
        assert_eq!(saved, original, "合法配置必须原样保留在备份中");
        // 无文本可读时加载路径返回 parse("") 的默认值，且不写缓存。
        let defaults = parse("");
        assert_eq!(
            defaults.translation.model, "gpt-4o-mini",
            "读取失败时本次仍按默认配置继续运行"
        );
        assert_eq!(
            defaults.translation.base_url, "",
            "默认值不应带用户的 baseUrl"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bad_split_field_keeps_the_other_split_fields() {
        let s = parse(
            r#"{
              "screenshot": {
                "saveDir": "D:/shots",
                "split": {
                  "direction": "grid",
                  "splitType": "precise",
                  "unit": "pixels",
                  "count": "2",
                  "rows": 3,
                  "columns": 4,
                  "pixels": 32,
                  "percentage": "70",
                  "overlapWidth": 2
                }
              }
            }"#,
        );
        assert_eq!(
            s.screenshot.save_dir.as_deref(),
            Some(std::path::Path::new("D:/shots"))
        );
        assert_eq!(
            s.screenshot.split.direction,
            crate::imagesplit::SplitDirection::Grid
        );
        assert_eq!(
            s.screenshot.split.split_type,
            crate::imagesplit::SplitType::Precise
        );
        assert_eq!(
            s.screenshot.split.unit,
            crate::imagesplit::SplitUnit::Pixels
        );
        assert_eq!(s.screenshot.split.count, 2, "坏字段回默认");
        assert_eq!(s.screenshot.split.rows, 3);
        assert_eq!(s.screenshot.split.columns, 4);
        assert_eq!(s.screenshot.split.pixels, 32);
        assert_eq!(s.screenshot.split.percentage, "70");
        assert_eq!(s.screenshot.split.overlap_width, 2);
    }

    #[test]
    fn oversized_string_vecs_are_capped() {
        let mut before = Settings::default();
        before.screenshot.hidden_toolbar_items = (0..300).map(|i| format!("tool-{i}")).collect();
        before.screenshot.record_history_sources = (0..300).map(|i| format!("src-{i}")).collect();
        let json = serde_json::to_string(&before).expect("serializes");

        // 合法但超大的数组仍会被完整反序列化，parse 出口也要截断。
        let direct = parse(&json);
        assert_eq!(direct.screenshot.hidden_toolbar_items.len(), 256);
        assert_eq!(direct.screenshot.hidden_toolbar_items[255], "tool-255");
        assert_eq!(direct.screenshot.record_history_sources.len(), 256);
        assert_eq!(direct.screenshot.record_history_sources[255], "src-255");

        // 逐字段恢复路径同样截断。
        let mut broken: serde_json::Value = serde_json::from_str(&json).expect("parses");
        broken["screenshot"]["captureMode"] = serde_json::json!("banana");
        let recovered = parse(&broken.to_string());
        assert_eq!(recovered.screenshot.capture_mode, CaptureMode::Auto);
        assert_eq!(recovered.screenshot.hidden_toolbar_items.len(), 256);
        assert_eq!(recovered.screenshot.hidden_toolbar_items[0], "tool-0");
        assert_eq!(recovered.screenshot.record_history_sources.len(), 256);
        assert_eq!(recovered.screenshot.record_history_sources[0], "src-0");
    }

    /// 写临时文件失败时不能留下半成品：这里模拟“文件已创建但写入返回错误”
    /// 的场景（磁盘满 / 只读目录的真实失败无法可靠注入）。
    #[test]
    fn failed_temp_write_removes_partial_file() {
        let dir = test_dir("temp-write-fail");
        let tmp = dir.join("settings.tmp-4242");
        let result = write_temp_file(&tmp, |p| {
            std::fs::write(p, b"partial")?;
            Err(std::io::Error::other("simulated disk full"))
        });
        assert!(result.is_err(), "写失败应向外传播错误");
        assert!(!tmp.exists(), "写失败后残留的临时文件必须被删除");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 成功路径不能误删临时文件（rename 还需要它）。
    #[test]
    fn successful_temp_write_keeps_file() {
        let dir = test_dir("temp-write-ok");
        let tmp = dir.join("settings.tmp-4243");
        let result = write_temp_file(&tmp, |p| std::fs::write(p, b"complete"));
        assert!(result.is_ok(), "写成功应返回 Ok");
        assert!(tmp.exists(), "写成功时临时文件应保留供 rename 使用");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 启动 sweep 只清 `settings.tmp-*`，不能碰正常配置和其它文件。
    #[test]
    fn cleanup_removes_only_stale_temp_files() {
        let dir = test_dir("cleanup-temp");
        let stale = dir.join("settings.tmp-9999");
        let config = dir.join("settings.json");
        let unrelated = dir.join("notes.txt");
        std::fs::write(&stale, b"partial").expect("writes stale temp");
        std::fs::write(&config, b"{}").expect("writes config");
        std::fs::write(&unrelated, b"keep").expect("writes unrelated file");

        cleanup_temp_files_in(&dir);

        assert!(!stale.exists(), "陈旧的 settings.tmp-* 应被清理");
        assert!(config.exists(), "正常配置文件不能删除");
        assert!(unrelated.exists(), "非临时文件不能删除");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- 逐字段恢复必须覆盖所有字段 ----

    #[test]
    fn recovery_keeps_run_as_admin_and_selection_border_fields() {
        // 一个坏枚举触发逐字段恢复；其余好字段都要保住。
        let text = r##"{
            "runAsAdmin": true,
            "screenshot": {
                "captureMode": "banana",
                "selectionBorderStyle": "solid",
                "selectionBorderWidth": 6,
                "selectionBorderColor": "#00FF00"
            }
        }"##;
        let s = parse(text);
        assert!(s.run_as_admin);
        assert_eq!(
            serde_json::to_value(s.screenshot.selection_border_style).unwrap(),
            serde_json::json!("solid")
        );
        assert_eq!(s.screenshot.selection_border_width, 6);
        assert_eq!(s.screenshot.selection_border_color, "#00FF00");
        assert_eq!(
            s.screenshot.capture_mode,
            Screenshot::default().capture_mode
        );
    }

    #[test]
    fn old_config_without_text_style_loads_the_left_aligned_defaults() {
        let s = parse(r##"{ "screenshot": { "annotation": { "strokeWidth": 5 } } }"##);
        assert_eq!(s.screenshot.text_style, TextStyle::default());
        let d = TextStyle::default();
        assert_eq!(d.font_size, crate::overlay::editor::TEXT_FONT_SIZE);
        assert_eq!(d.align, TextAlignSetting::Left);
        assert!(!d.bold && d.color.is_empty() && d.color_rgb().is_none());
        assert_eq!(d.outline_argb(), 0xFF00_0000);
        assert_eq!(d.frame, TextFrameSetting::None);
        assert_eq!(d.bubble_body, BubbleBodySetting::Rect);
        // 只写了一部分字段时，其余字段走默认值。
        let s = parse(r##"{ "screenshot": { "textStyle": { "fontSize": 42, "bold": true } } }"##);
        assert_eq!(s.screenshot.text_style.font_size, 42.0);
        assert!(s.screenshot.text_style.bold);
        assert_eq!(s.screenshot.text_style.align, TextAlignSetting::Left);
    }

    #[test]
    fn text_style_round_trips_with_camel_case_keys() {
        let mut s = Settings::default();
        s.screenshot.text_style = TextStyle {
            font_size: 54.0,
            bold: true,
            align: TextAlignSetting::Right,
            color: text_color_string(Some(0x00AB_CDEF)),
            outline_width: 2.0,
            outline_color: "#80112233".into(),
            frame: TextFrameSetting::Ellipse,
            bubble_body: BubbleBodySetting::Thought,
            corner_radius: 4.0,
        };
        let json = serde_json::to_value(&s).unwrap();
        let ts = &json["screenshot"]["textStyle"];
        assert_eq!(ts["fontSize"], serde_json::json!(54.0));
        assert_eq!(ts["align"], serde_json::json!("right"));
        assert_eq!(ts["color"], serde_json::json!("#ABCDEF"));
        assert_eq!(ts["frame"], serde_json::json!("ellipse"));
        assert_eq!(ts["bubbleBody"], serde_json::json!("thought"));
        let back = parse(&json.to_string());
        assert_eq!(back.screenshot.text_style, s.screenshot.text_style);
        assert_eq!(back.screenshot.text_style.color_rgb(), Some(0x00AB_CDEF));
        assert_eq!(text_color_string(None), "");
    }

    #[test]
    fn recovery_keeps_text_style_fields_next_to_a_broken_one() {
        // 一个坏枚举触发逐字段恢复；textStyle 里其余好字段都要保住，坏字段回默认。
        let text = r##"{
            "screenshot": {
                "captureMode": "banana",
                "textStyle": {
                    "fontSize": 30,
                    "bold": true,
                    "align": "sideways",
                    "color": "#FF0000",
                    "outlineWidth": 2,
                    "outlineColor": "#FF00FF00",
                    "frame": "diamond",
                    "bubbleBody": "ellipse",
                    "cornerRadius": 3
                }
            }
        }"##;
        let ts = parse(text).screenshot.text_style;
        assert_eq!(ts.font_size, 30.0);
        assert!(ts.bold);
        assert_eq!(ts.align, TextAlignSetting::Left);
        assert_eq!(ts.color, "#FF0000");
        assert_eq!(ts.outline_width, 2.0);
        assert_eq!(ts.outline_color, "#FF00FF00");
        assert_eq!(ts.frame, TextFrameSetting::Diamond);
        assert_eq!(ts.bubble_body, BubbleBodySetting::Ellipse);
        assert_eq!(ts.corner_radius, 3.0);
        // textStyle 整个不是对象：回默认，别的字段不受影响。
        let s = parse(r##"{ "runAsAdmin": true, "screenshot": { "textStyle": 7 } }"##);
        assert!(s.run_as_admin);
        assert_eq!(s.screenshot.text_style, TextStyle::default());
    }

    /// 设置页下拉用的 id 必须和 serde 落盘的字符串一致，否则下拉显示的选项
    /// 和文件里的值对不上。
    /// 编辑器只写自己改过的项：会话期间设置窗口保存的字号不被会话开始时的
    /// 旧字号冲掉；两边都改的同一项以编辑器（后结束的一方）为准。
    #[test]
    fn editor_text_style_writes_only_fields_the_session_changed() {
        let base = TextStyle::default();
        let mut current = base.clone();
        current.bold = true;
        current.color = "#FF0000".into();

        let mut latest = base.clone();
        latest.font_size = 42.0; // 设置窗口在会话期间改的
        latest.color = "#3B82F6".into();
        merge_text_style_edits(&mut latest, &current, &base);
        assert_eq!(latest.font_size, 42.0);
        assert!(latest.bold);
        assert_eq!(latest.color, "#FF0000");
        assert_eq!(latest.align, base.align);

        // 什么都没改：latest 原样保留。
        let mut untouched = latest.clone();
        merge_text_style_edits(&mut untouched, &base, &base);
        assert_eq!(untouched, latest);
    }

    #[test]
    fn text_style_enum_ids_match_their_serde_names() {
        fn serde_name<T: Serialize>(v: T) -> String {
            serde_json::to_value(v)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        }
        for a in TextAlignSetting::ALL {
            assert_eq!(a.id(), serde_name(a));
            assert!(!a.label().is_empty());
        }
        for f in TextFrameSetting::ALL {
            assert_eq!(f.id(), serde_name(f));
            assert!(!f.label().is_empty());
        }
        for b in BubbleBodySetting::ALL {
            assert_eq!(b.id(), serde_name(b));
            assert!(!b.label().is_empty());
        }
    }

    /// 给一个叶子值找几个可能被严格反序列化接受、且和原值不同的替换值。
    /// 枚举字符串的其它变体另由 `enum_variants_from_error` 提供。
    fn leaf_alternatives(value: &serde_json::Value) -> Vec<serde_json::Value> {
        use serde_json::{Value, json};
        match value {
            Value::Bool(b) => vec![json!(!b)],
            Value::Number(n) => {
                let mut out = Vec::new();
                if let Some(u) = n.as_u64() {
                    out.push(json!(u + 1));
                    if u > 0 {
                        out.push(json!(u - 1));
                    }
                }
                if let Some(i) = n.as_i64() {
                    out.push(json!(i - 1));
                }
                if let Some(f) = n.as_f64() {
                    out.push(json!(f + 0.5));
                    out.push(json!(f * 0.5));
                }
                out
            }
            Value::String(s) => vec![json!(format!("{s}x")), json!("#12345678")],
            Value::Null => vec![json!("x"), json!(1), json!(true), json!([1, 2])],
            Value::Array(items) if items.is_empty() => vec![json!(["x"]), json!([1])],
            _ => Vec::new(),
        }
    }

    /// serde 的未知变体报错：`expected `a` or `b`` / `expected one of `a`, `b`, `c``。
    fn enum_variants_from_error(err: &str) -> Vec<serde_json::Value> {
        let Some((_, expected)) = err.split_once("expected") else {
            return Vec::new();
        };
        expected
            .split('`')
            .skip(1)
            .step_by(2)
            .map(|variant| serde_json::json!(variant))
            .collect()
    }

    /// 所有叶子的 JSON 指针（数组元素也算叶子，空对象跳过）。
    fn leaf_pointers(value: &serde_json::Value, prefix: String, out: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (k, v) in map {
                    leaf_pointers(v, format!("{prefix}/{k}"), out);
                }
            }
            serde_json::Value::Array(items) if !items.is_empty() => {
                for (i, v) in items.iter().enumerate() {
                    leaf_pointers(v, format!("{prefix}/{i}"), out);
                }
            }
            _ => out.push(prefix),
        }
    }

    fn normalized(mut s: Settings) -> serde_json::Value {
        // 两条路径在 parse 里随后都会再走一遍 migrate_legacy；这里先对齐。
        s.translation.migrate_legacy();
        serde_json::to_value(s).unwrap()
    }

    /// 防漏网：默认配置的每一个叶子逐个改成另一个合法值，逐字段恢复的结果
    /// 必须和严格反序列化完全一致。以后新增字段忘了接进 `recover_*`，这里
    /// 会直接报出它的 JSON 路径。
    #[test]
    fn field_recovery_covers_every_settings_field() {
        let base = serde_json::to_value(Settings::default()).unwrap();
        let mut pointers = Vec::new();
        leaf_pointers(&base, String::new(), &mut pointers);
        let mut checked = Vec::new();
        let mut missed = Vec::new();
        for ptr in &pointers {
            let original = base.pointer(ptr).unwrap().clone();
            let mut candidates = leaf_alternatives(&original);
            // 字符串先试一次，借报错拿到枚举的其它变体。
            if original.is_string() {
                let mut probe = base.clone();
                *probe.pointer_mut(ptr).unwrap() = serde_json::json!("\u{1}not-a-variant");
                if let Err(e) = serde_json::from_value::<Settings>(probe) {
                    candidates.extend(
                        enum_variants_from_error(&e.to_string())
                            .into_iter()
                            .filter(|v| *v != original),
                    );
                }
            }
            let mutated = candidates.into_iter().find_map(|candidate| {
                let mut m = base.clone();
                *m.pointer_mut(ptr).unwrap() = candidate;
                let strict = serde_json::from_value::<Settings>(m.clone()).ok()?;
                let strict = normalized(strict);
                (strict != normalized(Settings::default())).then_some((m, strict))
            });
            let Some((m, strict)) = mutated else {
                continue;
            };
            checked.push(ptr.clone());
            if normalized(recover_settings(&m)) != strict {
                missed.push(ptr.clone());
            }
        }
        assert!(
            missed.is_empty(),
            "recover_settings drops these fields: {missed:?}"
        );
        // 不能因为找不到替换值而空跑：绝大多数叶子都要真正被检查到。
        assert!(
            checked.len() * 10 >= pointers.len() * 9,
            "only {} of {} leaves were exercised: unchecked {:?}",
            checked.len(),
            pointers.len(),
            pointers
                .iter()
                .filter(|p| !checked.contains(p))
                .collect::<Vec<_>>()
        );
    }
}
