//! 翻译 / OCR 页：识别引擎状态快照、云端 API 记录的增改与密钥、引擎下拉、页面渲染。从 settings/mod.rs 原样搬出（S3）。

use super::*;

/// 合并的识别引擎下拉里「本地」选项的 id（其余选项为已保存 API 的 id）。
const ENGINE_LOCAL_KEY: &str = "local";

/// 翻译页底部的本地模型说明。把两档模型的完整存放路径（含 GGUF 文件名）
/// 列出来，自动下载失败时用户可照此手动下载并放入。目录与文件名直接取自
/// profile 常量，避免文案和实际下载位置脱节。
fn local_mt_manual_install_hint() -> String {
    let files = crate::local_mt::profile::PROFILES
        .iter()
        .map(|p| {
            format!(
                "{}：models\\translate\\{}\\{}",
                p.label, p.model_dir, p.model.file_name
            )
        })
        .collect::<Vec<_>>()
        .join("；");
    format!(
        "翻译识别引擎选「本地」时使用本机翻译模型：译文在本机生成，原文不会发到网络。轻量档（Haidass 143M）只做中英互译，首次需下载约 214 MB（llama.cpp 引擎 26 MB + 模型 188 MB）；标准档（Hy-MT3 1.8B）支持多语言，需下载约 1.9 GB。自动下载失败时可自行下载模型放到程序安装目录的下列位置（文件名须完全一致），再点「刷新」即可识别：{files}。OCR 模型在 models\\ocr，旧版下载的模型仍可继续使用；llama.cpp 引擎保存在 %LOCALAPPDATA%\\FastPin\\runtime，卸载时一并删除。本地模型质量低于云端大模型；轻量档不支持的语言会直接提示，不会改用云端。"
    )
}

/// Translate page state: the API record form being edited and its inputs.
pub(super) struct TranslateState {
    /// What is currently in the credential vault, so blurring the field without
    /// touching it does not rewrite the entry on every focus change.
    pub(super) saved_api_key: String,
    /// 云服务 API 记录的显示名称；随「保存设置」写入一条记录。
    pub(super) api_name: Entity<TextInput>,
    /// 当前表单正在编辑（或新建）的 API 记录 id。空表示新建。
    pub(super) editing_api_id: String,
    /// 「新增 API」/选中一条记录后是否跳出 API 名称、接口地址、API Key、
    /// 模型名称等子选项表单。
    api_editor_open: bool,
    pub(super) base_url: Entity<TextInput>,
    pub(super) api_key: Entity<TextInput>,
    pub(super) model: Entity<TextInput>,
    pub(super) timeout: Entity<TextInput>,
    pub(super) prompt: Entity<TextInput>,
    prompt_open: bool,
    /// Two-click arming for the plaintext-HTTP API Key warning. The second click
    /// persists `allowInsecureHttp`, so the runtime guard and this banner agree.
    pub(super) http_warn_confirm: bool,
}

impl TranslateState {
    pub(super) fn new(
        settings: &Settings,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let t = settings.translation.clone();
        // 表单字段是「当前正在编辑的 API 记录」的草稿。内联字段保存草稿，
        // `apis` 保存已确认的记录；点「保存设置」把草稿写入对应记录。
        let editing_api_id = t
            .selected_api()
            .map(|api| api.id.clone())
            .unwrap_or_default();
        let saved_api_key = crate::translate::api_key_for(&editing_api_id).unwrap_or_default();

        let api_name = cx.new(|cx| {
            let name = t
                .selected_api()
                .map(|api| api.name.clone())
                .unwrap_or_default();
            TextInput::new(cx, name, "例如：主 API / 备用 API", false)
        });
        let base_url =
            cx.new(|cx| TextInput::new(cx, t.base_url.clone(), "https://api.openai.com/v1", false));
        let api_key = cx.new(|cx| TextInput::new(cx, saved_api_key.clone(), "sk-...", true));
        let model = cx.new(|cx| TextInput::new(cx, t.model.clone(), "gpt-4o-mini", false));
        let timeout = cx.new(|cx| TextInput::new(cx, t.timeout_seconds.to_string(), "30", false));
        let prompt = cx.new(|cx| TextInput::new(cx, t.prompt.clone(), "使用内置提示词", false));

        // Every field compares before storing: the inputs notify on cursor moves
        // too, and writing the file on a click would be pure churn.
        // 表单字段是「当前正在编辑的 API 记录」的草稿：随输入落到内联字段，
        // 只有点「保存设置」才把草稿写进 `apis` 里的那条记录。
        subscriptions.push(cx.observe(&base_url, |this, input, cx| {
            let value = input.read(cx).text().to_string();
            if this.settings.translation.base_url != value {
                // 授权只针对用户确认过的那个地址：任何改动（包括 http → 另一个
                // http）都要重新确认，否则一个被改过的明文端点仍能拿到 API Key。
                this.settings.translation.allow_insecure_http = false;
                this.translate.http_warn_confirm = false;
                this.settings.translation.base_url = value;
                this.persist(cx);
            }
        }));
        subscriptions.push(cx.observe(&model, |this, input, cx| {
            let value = input.read(cx).text().to_string();
            if this.settings.translation.model != value {
                this.settings.translation.model = value;
                this.persist(cx);
            }
        }));
        subscriptions.push(cx.observe(&prompt, |this, input, cx| {
            let value = input.read(cx).text().to_string();
            if this.settings.translation.prompt != value {
                this.settings.translation.prompt = value;
                this.persist(cx);
            }
        }));
        // Unparsable input keeps the last good value rather than resetting to a
        // default the user never chose; the field itself keeps what they typed.
        subscriptions.push(cx.observe(&timeout, |this, input, cx| {
            let Ok(parsed) = input.read(cx).text().trim().parse::<u32>() else {
                return;
            };
            let clamped = parsed.clamp(5, 300);
            if this.settings.translation.timeout_seconds != clamped {
                this.settings.translation.timeout_seconds = clamped;
                this.persist(cx);
            }
        }));

        // The key goes to the credential vault, not the config file, so it is
        // written on blur rather than per keystroke. Same trigger as the C#
        // `ApiKeyBox_LostFocus`.
        let key_focus = api_key.read(cx).focus_handle(cx);
        let this = cx.weak_entity();
        subscriptions.push(window.on_focus_out(&key_focus, cx, move |_, _, cx| {
            if let Some(view) = this.upgrade() {
                view.update(cx, |view, cx| view.commit_api_key(cx));
            }
        }));

        Self {
            saved_api_key,
            api_name,
            editing_api_id,
            api_editor_open: false,
            base_url,
            api_key,
            model,
            timeout,
            prompt,
            prompt_open: false,
            http_warn_confirm: false,
        }
    }
}

/// Render-ready snapshot of the OCR engine status. `crate::ocr::engine_status()`
/// clones the whole Settings and walks the filesystem (exe path + three
/// `metadata()` calls), so the view samples it once and reuses the snapshot
/// across frames instead of paying that cost on every render.
pub(super) struct EngineStatusSnapshot {
    pub(super) available: bool,
    /// 实际生效的目录（与页面上的“默认安装位置”可能不同，例如调试回退或
    /// 自定义目录）。
    pub(super) dir: SharedString,
    /// 采样一次的默认安装位置，避免每帧调用 current_exe()。
    pub(super) default_dir: SharedString,
    pub(super) label: &'static str,
}

/// Resources page: cached OCR engine status.
pub(super) struct EngineStatusState {
    /// Cached engine status for the Resources page, refreshed on window open,
    /// on entering that page, or via the page's 刷新 button — never per frame.
    snapshot: EngineStatusSnapshot,
    /// Sampling timestamp; also throttles back-to-back refresh requests so a
    /// double click cannot repeat the expensive filesystem walk.
    sampled_at: Instant,
}

impl EngineStatusState {
    pub(super) fn new() -> Self {
        Self {
            snapshot: EngineStatusSnapshot::sample(),
            sampled_at: Instant::now(),
        }
    }

    pub(super) fn snapshot(&self) -> &EngineStatusSnapshot {
        &self.snapshot
    }
}

impl EngineStatusSnapshot {
    fn sample() -> Self {
        Self::from(crate::ocr::engine_status())
    }
}

impl From<crate::ocr::EngineStatus> for EngineStatusSnapshot {
    fn from(engine: crate::ocr::EngineStatus) -> Self {
        Self {
            available: engine.available,
            dir: engine
                .dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "未找到".into())
                .into(),
            default_dir: crate::ocr::default_models_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "程序目录\\models\\ocr".into())
                .into(),
            label: engine.label,
        }
    }
}

impl SettingsView {
    /// 「云服务」页的显式保存按钮：把当前表单草稿写成一条 API 记录（新建或
    /// 更新），并把尚未失焦的 API Key 提交到该记录自己的凭据槽。每点一次生成
    /// 一条记录；OCR/翻译各自按 id 选用。
    fn save_cloud_settings(&mut self, cx: &mut Context<Self>) {
        if !self.commit_api_key(cx) {
            return;
        }
        let name = self.translate.api_name.read(cx).text().trim().to_string();
        if name.is_empty() {
            self.fail("请填写 API 名称");
            cx.notify();
            return;
        }
        let t = &self.settings.translation;
        let id = if self.translate.editing_api_id.is_empty() {
            t.next_api_id()
        } else {
            self.translate.editing_api_id.clone()
        };
        let record = CloudApi {
            id: id.clone(),
            name,
            base_url: t.base_url.clone(),
            model: t.model.clone(),
            target_language: t.target_language.clone(),
            prompt: t.prompt.clone(),
            timeout_seconds: t.timeout_seconds,
            allow_insecure_http: t.allow_insecure_http,
        };
        let apis = &mut self.settings.translation.apis;
        if let Some(existing) = apis.iter_mut().find(|a| a.id == id) {
            *existing = record;
        } else {
            apis.push(record);
        }
        self.settings.translation.api_id = id.clone();
        self.translate.editing_api_id = id;
        if self.persist(cx) {
            self.ok("云服务设置已保存");
        }
    }

    /// 把一条已保存的 API 记录载入表单草稿。切换记录不会立刻改 key：key 仍
    /// 留在各自凭据槽，载入时同步输入框与缓存。
    fn load_api(&mut self, id: &str, cx: &mut Context<Self>) {
        let t = &self.settings.translation;
        let Some(api) = t.api(id) else {
            return;
        };
        let api = api.clone();
        self.open_select = None;
        self.translate.editing_api_id = api.id.clone();
        self.translate.saved_api_key = crate::translate::api_key_for(&api.id).unwrap_or_default();
        self.translate.http_warn_confirm = false;
        self.translate
            .api_name
            .update(cx, |input, cx| input.set_text(api.name, cx));
        self.translate
            .base_url
            .update(cx, |input, cx| input.set_text(api.base_url.clone(), cx));
        self.translate.api_key.update(cx, |input, cx| {
            input.set_text(self.translate.saved_api_key.clone(), cx)
        });
        self.translate
            .model
            .update(cx, |input, cx| input.set_text(api.model.clone(), cx));
        self.translate.timeout.update(cx, |input, cx| {
            input.set_text(api.timeout_seconds.to_string(), cx)
        });
        self.translate
            .prompt
            .update(cx, |input, cx| input.set_text(api.prompt.clone(), cx));
        self.settings.translation.base_url = api.base_url.clone();
        self.settings.translation.model = api.model.clone();
        self.settings.translation.target_language = api.target_language;
        self.settings.translation.prompt = api.prompt;
        self.settings.translation.timeout_seconds = api.timeout_seconds;
        self.settings.translation.allow_insecure_http = api.allow_insecure_http;
        // 选中一条已保存记录后跳出它的子选项，便于直接编辑。
        self.translate.api_editor_open = true;
        cx.notify();
    }

    /// 开始新建一条 API：清空草稿表单，id 留空直到点「保存设置」。
    fn new_api(&mut self, cx: &mut Context<Self>) {
        self.open_select = None;
        self.translate.editing_api_id.clear();
        self.translate.saved_api_key.clear();
        self.translate.http_warn_confirm = false;
        let d = CloudApi::default();
        self.translate
            .api_name
            .update(cx, |input, cx| input.set_text("", cx));
        self.translate
            .base_url
            .update(cx, |input, cx| input.set_text("", cx));
        self.translate
            .api_key
            .update(cx, |input, cx| input.set_text("", cx));
        self.translate
            .model
            .update(cx, |input, cx| input.set_text(d.model.clone(), cx));
        self.translate.timeout.update(cx, |input, cx| {
            input.set_text(d.timeout_seconds.to_string(), cx)
        });
        self.translate
            .prompt
            .update(cx, |input, cx| input.set_text("", cx));
        self.settings.translation.base_url = d.base_url;
        self.settings.translation.model = d.model;
        self.settings.translation.prompt = d.prompt;
        self.settings.translation.timeout_seconds = d.timeout_seconds;
        self.settings.translation.allow_insecure_http = false;
        // 点击「新增 API」后跳出 API 名称、接口地址、API Key、模型名称等子选项。
        self.translate.api_editor_open = true;
        cx.notify();
    }

    /// 收起 API 子选项表单（不改动已保存记录）。
    fn close_api_editor(&mut self, cx: &mut Context<Self>) {
        self.translate.api_editor_open = false;
        cx.notify();
    }

    pub(super) fn commit_api_key(&mut self, cx: &mut Context<Self>) -> bool {
        let key = self.translate.api_key.read(cx).text().to_string();
        if key == self.translate.saved_api_key {
            return true;
        }
        // 首次保存（editing_api_id 为空）时按下一条的 id 建槽，与保存记录一致。
        let id = if self.translate.editing_api_id.is_empty() {
            self.settings.translation.next_api_id()
        } else {
            self.translate.editing_api_id.clone()
        };
        let saved = match crate::translate::set_api_key_for(&id, &key) {
            Ok(()) => {
                let mut saved = true;
                if key.trim().is_empty() && self.settings.translation.allow_insecure_http {
                    self.settings.translation.allow_insecure_http = false;
                    saved = self.persist(cx);
                }
                self.translate.http_warn_confirm = false;
                self.translate.saved_api_key = key;
                if saved {
                    self.ok("API Key 已保存");
                }
                // 失败时 persist 已写入「设置保存失败」，不能再覆盖成成功文案。
                saved
            }
            Err(e) => {
                self.fail(format!("API Key 保存失败：{e}"));
                false
            }
        };
        cx.notify();
        saved
    }

    /// 清除密钥库成功后，同步凭据缓存与输入框文本。返回的正是要写进
    /// `TextInput` 的文本；清空它是核心不变量——否则失焦时的 `commit_api_key`
    /// 会把旧文本当成新 key 再写回密钥库。抽成纯函数便于直接单测。
    pub(super) fn clear_api_key_text(saved_api_key: &mut String) -> String {
        saved_api_key.clear();
        saved_api_key.clone()
    }

    /// Re-samples the OCR engine status. Entering the page (`force`) always
    /// refreshes; a 刷新 button click within a second of the last sample is
    /// ignored so a double click cannot repeat the expensive filesystem walk.
    pub(super) fn refresh_engine_status(&mut self, force: bool, cx: &mut Context<Self>) {
        if !force && self.engine.sampled_at.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.engine.snapshot = EngineStatusSnapshot::sample();
        self.engine.sampled_at = Instant::now();
        cx.notify();
    }

    /// 下拉里列出所有已保存的 API；空 id（未指向任何记录）显示为「未选择」。
    fn api_label(&self, id: &str) -> SharedString {
        if id.is_empty() {
            return "未选择".into();
        }
        self.settings
            .translation
            .apis
            .iter()
            .find(|a| a.id == id)
            .map(|a| {
                if a.name.trim().is_empty() {
                    a.id.clone().into()
                } else {
                    format!("{} ({})", a.name, a.id).into()
                }
            })
            .unwrap_or_else(|| "未选择".into())
    }

    /// 合并的「识别引擎」下拉：第一项为本地，其余每一项是一条已保存的云端
    /// API；选中本地即 `provider=Local`，选中 API 即 `provider=Cloud` + id。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn api_engine_row(
        &self,
        cx: &mut Context<Self>,
        which: SelectId,
        header: &'static str,
        desc: &'static str,
        provider: RecognitionProvider,
        api_id: &str,
        local_label: &'static str,
        apply: fn(&mut Self, &str, &mut Context<Self>),
    ) -> gpui::Div {
        let mut options: Vec<gpui::Stateful<gpui::Div>> = Vec::new();
        options.push(
            widgets::select_option(
                SharedString::from(format!("{which:?}-{ENGINE_LOCAL_KEY}")),
                local_label,
                provider == RecognitionProvider::Local,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| apply(this, ENGINE_LOCAL_KEY, cx)),
            ),
        );
        for api in &self.settings.translation.apis {
            let id = api.id.clone();
            let label = if api.name.trim().is_empty() {
                id.clone()
            } else {
                format!("{} ({})", api.name, id)
            };
            let selected = provider == RecognitionProvider::Cloud && api_id == id;
            let key = id.clone();
            options.push(
                widgets::select_option(
                    SharedString::from(format!("{which:?}-{id}")),
                    label,
                    selected,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| apply(this, &key, cx)),
                ),
            );
        }
        let current: SharedString = if provider == RecognitionProvider::Local {
            local_label.into()
        } else {
            self.api_label(api_id)
        };
        self.select_row(cx, which, header, desc, current, options)
    }

    /// OCR 识别引擎合并下拉：`local` 选本地识别，其余为某条已保存 API 的 id
    /// （选中即云端识别 + 该 API）。
    pub(super) fn set_ocr_engine(&mut self, key: &str, cx: &mut Context<Self>) {
        self.open_select = None;
        let ocr = &mut self.settings.ocr;
        if key == ENGINE_LOCAL_KEY {
            if ocr.provider != RecognitionProvider::Local {
                ocr.provider = RecognitionProvider::Local;
                self.persist(cx);
                return;
            }
        } else if ocr.provider != RecognitionProvider::Cloud || ocr.api_id != key {
            ocr.provider = RecognitionProvider::Cloud;
            ocr.api_id = key.to_string();
            self.persist(cx);
            return;
        }
        cx.notify();
    }

    /// 翻译识别引擎合并下拉：`local` 选本地模型（`local_mt`），其余为某条已保存 API 的
    /// id（选中即云端翻译 + 该 API）。
    fn set_translation_engine(&mut self, key: &str, cx: &mut Context<Self>) {
        self.open_select = None;
        let t = &mut self.settings.translation;
        if key == ENGINE_LOCAL_KEY {
            if t.provider != RecognitionProvider::Local {
                t.provider = RecognitionProvider::Local;
                self.persist(cx);
                return;
            }
        } else if t.provider != RecognitionProvider::Cloud || t.api_id != key {
            t.provider = RecognitionProvider::Cloud;
            t.api_id = key.to_string();
            self.persist(cx);
            return;
        }
        cx.notify();
    }

    /// 云服务页：只管理已保存的 API 条目与接口凭据。引擎选择与翻译行为都在
    /// 「翻译」页，OCR 引擎在「文本识别」页。
    pub(super) fn page_translate(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // 顶部一行：「API 列表」标题 + 「新增 API」按钮。点按钮清空草稿并
        // 弹出下面的子选项表单（即原先下拉里的「新增 API」选项）。
        let api_list_header = widgets::row(
            "API 列表",
            "已保存的云端 API；点击一条载入下面的子选项编辑，或点「新增 API」新建一条。",
        )
        .child(widgets::control(
            widgets::primary_button("api-add", "＋ 新增 API").on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.new_api(cx)),
            ),
        ));

        // 已保存的 API 以「序号. 名称 (id)」逐行列在下方；点击一条载入表单。
        let mut api_rows: Vec<gpui::Stateful<gpui::Div>> = Vec::new();
        for (index, api) in self.settings.translation.apis.iter().enumerate() {
            let id = api.id.clone();
            let name: SharedString = if api.name.trim().is_empty() {
                api.id.clone().into()
            } else {
                format!("{} ({})", api.name, api.id).into()
            };
            let selected = self.translate.api_editor_open && self.translate.editing_api_id == id;
            api_rows.push(
                div()
                    .id(SharedString::from(format!("api-list-{}", id)))
                    .w_full()
                    .min_h(px(30.))
                    .px(px(10.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .rounded(crate::overlay::theme::radius())
                    .cursor(CursorStyle::PointingHand)
                    .hover(|s| s.bg(crate::overlay::theme::elevated_surface()))
                    .when(selected, |el| el.bg(widgets::accent_soft()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| this.load_api(&id, cx)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(px(18.))
                            .text_size(px(12.))
                            .text_color(crate::overlay::theme::secondary_fg())
                            .child(format!("{}.", index + 1)),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .flex_1()
                            .whitespace_normal()
                            .text_size(px(12.))
                            .text_color(crate::overlay::theme::primary_fg())
                            .child(name),
                    ),
            );
        }
        let api_list_items = if api_rows.is_empty() {
            div().w_full().px(px(20.)).pb(px(14.)).child(
                div()
                    .text_size(px(12.))
                    .text_color(crate::overlay::theme::secondary_fg())
                    .child("还没有保存的 API，点「＋ 新增 API」添加一条。"),
            )
        } else {
            div()
                .w_full()
                .px(px(20.))
                .pb(px(14.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .children(api_rows)
        };

        let mut rows: Vec<gpui::Div> = vec![api_list_header, api_list_items];

        // 新增 API / 选中一条记录后跳出 API 名称、接口地址、API Key、模型名称
        // 等子选项；保存生成或更新一条 API 记录。
        if self.translate.api_editor_open {
            rows.push(
                widgets::stack(
                    "API 名称",
                    "这条记录的名称，用于「翻译 → 翻译识别引擎」与「文本识别 → OCR 识别引擎」下拉中区分；保存后生成一条记录。",
                )
                .child(self.translate.api_name.clone()),
            );
            rows.push(
                widgets::stack(
                    "接口地址",
                    "OpenAI 兼容接口，例如 https://api.openai.com/v1；留空则云端翻译与表格识别不可用。",
                )
                .child(self.translate.base_url.clone()),
            );
            rows.push(
                widgets::stack("API Key", "保存在 Windows 凭据管理器，不写入配置文件。")
                    .child(self.translate.api_key.clone()),
            );
            rows.push(
                widgets::row(
                    "模型名称",
                    "请求使用的模型名称；翻译与表格识别需要支持图片输入。",
                )
                .child(widgets::control(
                    div()
                        .w(px(INLINE_FIELD_W))
                        .child(self.translate.model.clone()),
                )),
            );
            rows.push(
                widgets::row(
                    "请求超时",
                    "秒，5 到 300。文本翻译按四阶段分摊；图片识别与图片翻译至少按 120 秒计算。",
                )
                .child(widgets::control(
                    div().w(px(120.)).child(self.translate.timeout.clone()),
                )),
            );
            rows.push(
                widgets::row(
                    "保存设置",
                    "把上面的表单保存成一条 API 记录（新建或更新当前记录），并提交 API Key。",
                )
                .child(widgets::control(
                    widgets::primary_button("cloud-save", "保存设置").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.save_cloud_settings(cx)),
                    ),
                ))
                .child(widgets::control(
                    widgets::button("cloud-editor-close", "收起").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.close_api_editor(cx)),
                    ),
                )),
            );
        }
        // A key on a plaintext endpoint is the one case where the vault is not
        // enough: show a two-click acknowledgement and gate the runtime on it.
        // 空地址只是「翻译不可用」，不是「正在用明文 HTTP」；is_insecure_http
        // 对空串/解析失败也返回 true，必须先排除空值再显示警告。
        if !self.translate.saved_api_key.trim().is_empty()
            && !self.settings.translation.base_url.trim().is_empty()
            && crate::translate::is_insecure_http(&self.settings.translation.base_url)
        {
            let acknowledged = self.settings.translation.allow_insecure_http;
            let label = if acknowledged {
                "已确认：点击撤销明文 HTTP 授权"
            } else if self.translate.http_warn_confirm {
                "再次点击以确认明文传输风险"
            } else {
                "我了解风险，仍要使用 HTTP"
            };
            rows.insert(
                0,
                widgets::row(
                    "明文 HTTP 警告",
                    "当前接口使用 http://，API Key 会以明文发送。仅对本地或可信服务使用。",
                )
                .child(widgets::danger_button("http-risk", label).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        if this.settings.translation.allow_insecure_http {
                            this.settings.translation.allow_insecure_http = false;
                            this.translate.http_warn_confirm = false;
                            // persist 失败时自己会写入「设置保存失败」，这里不能
                            // 再用成功文案覆盖它。
                            if this.persist(cx) {
                                this.ok("已撤销明文 HTTP 授权");
                            }
                        } else if this.translate.http_warn_confirm {
                            this.settings.translation.allow_insecure_http = true;
                            this.translate.http_warn_confirm = false;
                            if this.persist(cx) {
                                this.ok("已确认：允许明文 HTTP 发送 API Key");
                            }
                        } else {
                            this.translate.http_warn_confirm = true;
                            this.ok("再次点击以确认明文传输风险");
                        }
                        cx.notify();
                    }),
                )),
            );
        }

        div()
            .flex()
            .flex_col()
            .child(widgets::rows(rows))
            .child(widgets::hint(
                "这里只保存 API 记录：接口地址、Key、模型名称与超时。这些 API 由「翻译」页的翻译识别引擎与「文本识别」页的 OCR 识别引擎选用；云端 OCR 会用多模态模型读图，表格识别复用所选 API。目标语言、提示词与本地翻译模型都在「翻译」页设置。",
            ))
    }

    /// 翻译页：翻译识别引擎（本地 / 云端 API）、目标语言、提示词，以及本地
    /// 翻译模型 / 方向 / 空闲卸载。所有翻译行为集中在这一页。
    pub(super) fn page_translation(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // 翻译识别引擎与翻译使用的 API 合并成一个下拉：本地（本机模型，
        // 档位见 local_mt），或某条已保存的云端 API。
        let translation_provider = self.api_engine_row(
            cx,
            SelectId::TranslationProvider,
            "翻译识别引擎",
            "本地：用本机下载的模型翻译（档位在下方选择并下载），原文不出本机；选择某条在「云服务」页保存的 API 则云端翻译。",
            self.settings.translation.provider,
            &self.settings.translation.api_id,
            "本地（本机模型）",
            Self::set_translation_engine,
        );

        let current = self.settings.translation.target_language.clone();
        let language_options = LANGUAGES
            .map(|(code, name)| {
                widgets::select_option(code, format!("{name} ({code})"), current == code)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| this.set_language(code, cx)),
                    )
            })
            .into_iter()
            .collect();
        let language = self.select_row(
            cx,
            SelectId::Language,
            "目标语言",
            "翻译输出的语言。",
            self.language_label(),
            language_options,
        );

        let prompt_summary = if self.settings.translation.prompt.trim().is_empty() {
            "使用内置提示词"
        } else {
            "自定义提示词"
        };
        // Collapsed by default, as the C# `SettingsExpander` has it: a prompt is
        // set once and then never looked at.
        let prompt = div()
            .flex()
            .flex_col()
            .child(
                widgets::row("提示词", "留空则使用内置的翻译提示词。")
                    .child(widgets::control(widgets::expander_summary(
                        prompt_summary,
                        self.translate.prompt_open,
                    )))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.translate.prompt_open = !this.translate.prompt_open;
                            cx.notify();
                        }),
                    ),
            )
            .when(self.translate.prompt_open, |el| {
                el.child(
                    widgets::stack("提示词内容", "发送给模型的系统提示词。")
                        .child(self.translate.prompt.clone()),
                )
            });

        div()
            .flex()
            .flex_col()
            .child(widgets::rows(vec![
                translation_provider,
                language,
                prompt,
                self.local_mt_tier_row(cx),
                self.local_mt_row(cx),
                self.local_mt_direction_row(cx),
                self.local_model_idle_row(cx),
            ]))
            .child(widgets::hint(local_mt_manual_install_hint()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 手动兜底说明必须列出每档模型的目录与 GGUF 文件名，否则下载失败时
    /// 用户无从知道该把文件放到哪里。内容取自 profile，改常量即同步。
    #[test]
    fn manual_install_hint_lists_every_profile_dir_and_gguf_file() {
        let hint = local_mt_manual_install_hint();
        for p in crate::local_mt::profile::PROFILES {
            assert!(
                hint.contains(&format!(
                    "models\\translate\\{}\\{}",
                    p.model_dir, p.model.file_name
                )),
                "{} missing from hint",
                p.tier
            );
        }
        assert!(hint.contains("自动下载失败"));
        assert!(hint.contains("刷新"));
    }

    #[test]
    fn engine_status_snapshot_keeps_only_renderable_fields() {
        let installed = crate::ocr::EngineStatus {
            available: true,
            dir: Some(PathBuf::from("D:/models")),
            label: "PP-OCRv6 Small",
        };
        let snapshot = EngineStatusSnapshot::from(installed);
        assert!(snapshot.available);
        assert_eq!(&*snapshot.dir, "D:/models");
        assert_eq!(snapshot.label, "PP-OCRv6 Small");

        let missing = crate::ocr::EngineStatus {
            available: false,
            dir: None,
            label: "模型缺失，识别不可用",
        };
        let snapshot = EngineStatusSnapshot::from(missing);
        assert!(!snapshot.available);
        assert_eq!(&*snapshot.dir, "未找到");
    }
}
