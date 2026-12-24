//! OpenAI-compatible translation through the user's own API.
//!
//! WinHTTP rather than an HTTP crate: this binary's size and cold start are the
//! point of the Rust port, and a full async stack buys nothing for one POST.

use std::ffi::c_void;

use windows::Security::Credentials::{PasswordCredential, PasswordVault};
#[cfg(test)]
use windows::Win32::Networking::WinHttp::WINHTTP_INTERNET_SCHEME_HTTP;
use windows::Win32::Networking::WinHttp::{
    URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_INTERNET_SCHEME_HTTPS, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};

use crate::config;
use crate::error::{Error, Result};

/// Vault entry name. Renamed with the product; `migrate_legacy_vault` moves an
/// existing key over so users do not have to paste it again.
const VAULT_RESOURCE: &str = "FastPin.Translation";
const LEGACY_VAULT_RESOURCE: &str = "Zshot.Translation";
const VAULT_ACCOUNT: &str = "apiKey";

const DEFAULT_SYSTEM_PROMPT: &str = "You are a translator. Output only the translation. Keep paragraph structure. Do not explain. Do not translate URLs, file paths, or code. Keep numbers and units.";

/// 把 Markdown 译文交给文本翻译接口时追加的约束：只翻译可读文字，
/// Markdown 语法本身（标题、列表、链接、代码块、数学公式）必须原样保留。
const MARKDOWN_TRANSLATION_HINT: &str = "The input is Markdown. Preserve every Markdown construct and all syntax exactly (headings, lists, links, code fences, tables and $...$/$$...$$ math). Translate only human-readable text outside syntax and code.";

/// 表格用语义 HTML 送文本翻译：`to_html` 带 rowspan/colspan，译文要原样
/// 保留标签与属性，只翻译单元格文字，才能回灌 `from_html` 而不丢合并格。
const HTML_TABLE_TRANSLATION_HINT: &str = "The input is an HTML table fragment. Translate only the text inside cells. Keep every tag, attribute, rowspan, colspan and the exact row/column structure. Never output a Markdown table or any commentary.";

/// A cloud API resolved from settings plus its vault key. Every cloud feature
/// (translation, OCR, table / LaTeX / Markdown) goes through this so a saved API
/// record is used consistently and a plaintext key can never slip past the
/// acknowledgement guard.
pub struct CloudApiConfig {
    pub base_url: String,
    pub model: String,
    pub target_language: String,
    pub prompt: String,
    pub timeout_seconds: u32,
    pub key: String,
}

/// Vault resource for one saved API. The legacy/empty id keeps the original
/// resource so existing keys survive the upgrade. `api-1` is the record the
/// inline config migrates into, so it keeps the original resource too — that
/// way an existing key is never orphaned by the upgrade.
pub fn vault_resource(api_id: &str) -> String {
    if api_id.is_empty() || api_id == "api-1" {
        VAULT_RESOURCE.to_string()
    } else {
        format!("{VAULT_RESOURCE}.{api_id}")
    }
}

/// Reads the key for one saved API from the credential vault.
pub fn api_key_for(api_id: &str) -> Result<String> {
    let vault = PasswordVault::new()?;
    let Ok(cred) = vault.Retrieve(
        &HSTRING::from(vault_resource(api_id)),
        &HSTRING::from(VAULT_ACCOUNT),
    ) else {
        return Ok(String::new());
    };
    cred.RetrievePassword()?;
    Ok(cred.Password()?.to_string())
}

/// Replaces the key for one saved API. Empty removes the entry.
pub fn set_api_key_for(api_id: &str, key: &str) -> Result<()> {
    set_api_key_in(&vault_resource(api_id), key)
}

/// Resolve a saved cloud API by id (empty id = first record). Errors carry the
/// same user-facing settings pointers as the old inline config so nothing is
/// lost in the migration.
pub fn resolve_cloud_api(api_id: &str) -> Result<CloudApiConfig> {
    let settings = config::get();
    let t = &settings.translation;
    let api = t
        .api(api_id)
        .ok_or_else(|| Error::new("云端识别未配置：请先在 设置 → 云服务 中保存一个 API。"))?;
    if api.base_url.trim().is_empty() {
        return Err(Error::new(
            "云端识别未配置：请在 设置 → 云服务 中填写「接口地址」。",
        ));
    }
    let key = api_key_for(&api.id)?;
    if !key.is_empty() && is_insecure_http(&api.base_url) && !api.allow_insecure_http {
        return Err(Error::new(
            "API Key 将通过明文 HTTP 发送。请先在 设置 → 云服务 中确认此风险。",
        ));
    }
    Ok(CloudApiConfig {
        base_url: api.base_url.clone(),
        model: api.model.clone(),
        target_language: api.target_language.clone(),
        prompt: api.prompt.clone(),
        timeout_seconds: api.timeout_seconds,
        key,
    })
}

/// Resolve the cloud API selected for translation. With the local provider
/// selected there is no cloud API to use: the text paths go to `local_mt`
/// instead, and anything that would need the cloud (image translation) is
/// refused here so local mode never uploads a screenshot silently.
pub fn translation_api() -> Result<CloudApiConfig> {
    let t = &config::get().translation;
    if t.provider == config::RecognitionProvider::Local {
        return Err(Error::new(LOCAL_NEEDS_CLOUD));
    }
    resolve_cloud_api(&t.api_id)
}

/// 本地翻译模式下遇到只有云端能做的事（整图视觉翻译）时的提示。
pub const LOCAL_NEEDS_CLOUD: &str = "当前使用本地翻译：本地模型只能翻译文字，需要先安装本地 OCR 模型（设置 → 文本识别），或在 设置 → 云服务 中改用云端 API。";

/// Whether translation runs on the local model (设置 → 云服务 → 翻译引擎).
pub fn uses_local_translation() -> bool {
    config::get().translation.provider == config::RecognitionProvider::Local
}

/// Resolve the cloud API used by on-demand recognition features (table, LaTeX,
/// Markdown) and by OCR when configured to use the cloud. These features are
/// always cloud-backed; they use the OCR-selected API when OCR is on cloud,
/// otherwise the translation-selected API / first saved record.
pub fn recognition_api() -> Result<CloudApiConfig> {
    let settings = config::get();
    if settings.ocr.provider == config::RecognitionProvider::Cloud
        && !settings.ocr.api_id.is_empty()
    {
        return resolve_cloud_api(&settings.ocr.api_id);
    }
    resolve_cloud_api(&settings.translation.api_id)
}

/// Blocking. Call it off the UI thread.
pub fn translate(text: &str) -> Result<String> {
    translate_with_hint(text, "", crate::local_mt::Kind::Plain)
}

/// 按 Markdown 原文的结构翻译，保留语法。Blocking，须在后台线程调用。
pub fn translate_markdown(text: &str) -> Result<String> {
    translate_with_hint(
        text,
        MARKDOWN_TRANSLATION_HINT,
        crate::local_mt::Kind::Markdown,
    )
}

/// 按 HTML 表格结构翻译，保留合并单元格。Blocking，须在后台线程调用。
pub fn translate_html_table(text: &str) -> Result<String> {
    translate_with_hint(
        text,
        HTML_TABLE_TRANSLATION_HINT,
        crate::local_mt::Kind::HtmlTable,
    )
}

/// 本地模式走 `local_mt`（llama-server 子进程）；它的错误原样返回，
/// 绝不悄悄改走云端。`hint` 只对云端提示词有意义，本地按 `kind` 切块。
fn translate_with_hint(text: &str, hint: &str, kind: crate::local_mt::Kind) -> Result<String> {
    if uses_local_translation() {
        return crate::local_mt::translate(text, kind).map_err(Error::new);
    }
    let cfg = translation_api()?;
    let system = system_prompt(&cfg.prompt, &cfg.target_language);
    let system = if hint.is_empty() {
        system
    } else {
        format!("{system}\n{hint}")
    };
    let body = serde_json::json!({
        "model": cfg.model,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": text },
        ],
        "temperature": 0.2,
    })
    .to_string();

    let response = post_json(
        &endpoint(&cfg.base_url),
        &cfg.key,
        &body,
        cfg.timeout_seconds.clamp(5, 300),
    )?;
    message_content(&response)
        .ok_or_else(|| Error::new("翻译接口返回空结果，请检查模型名称与提示词配置。"))
}

/// 云端视觉翻译：把整张截图交给多模态模型，直接返回译文。
///
/// 本地 OCR 模型没有安装时用它兜底——用户只要在「设置 → 云服务」里配置了
/// 支持图片输入的模型，翻译就不再依赖本机的 ONNX 模型。Blocking，须在后台
/// 线程调用。
pub fn translate_image(pixels: &[u8], width: u32, height: u32, stride: u32) -> Result<String> {
    let cfg = translation_api()?;
    let image = crate::vision::image_data_url(pixels, width, height, stride)?;
    let body = vision_body(&cfg, image);

    let response = post_json_vision(
        &endpoint(&cfg.base_url),
        &cfg.key,
        &body,
        cfg.timeout_seconds.clamp(5, 300),
    )?;
    message_content(&response)
        .ok_or_else(|| Error::new("翻译接口返回空结果，请检查模型是否支持图片输入。"))
}

/// OpenAI 兼容的多模态请求体：文本指令 + 图片 data URL。
fn vision_body(cfg: &CloudApiConfig, image: String) -> String {
    serde_json::json!({
        "model": cfg.model,
        "messages": [
            { "role": "system", "content": system_prompt(&cfg.prompt, &cfg.target_language) },
            { "role": "user", "content": [
                {
                    "type": "text",
                    "text": "Translate all readable text in this image. Output only the translation."
                },
                { "type": "image_url", "image_url": { "url": image } }
            ]}
        ],
        "temperature": 0.2,
    })
    .to_string()
}

/// Whether the actual request would be plaintext — anything that is not HTTPS.
/// Used by both the runtime guard and the settings warning banner so the two
/// cannot disagree.
///
/// 判定必须与 `post_json` 的 `WINHTTP_FLAG_SECURE` 判定同源：后者只在
/// `parts.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS` 时加安全标志，其余 scheme
/// （`http`、`ftp` 等）都会把 `Authorization: Bearer <key>` 明文发出。
/// 因此这里问的不是"字面是不是 http"，而是"非 HTTPS 即明文"。解析失败也
/// 按不安全处理——此时 `post_json` 同样会失败，不会真的发出请求。
/// 函数名中的 `http` 是历史遗留，保持原名以免改动调用点。
pub fn is_insecure_http(base_url: &str) -> bool {
    let wide: Vec<u16> = base_url.trim().encode_utf16().chain([0]).collect();
    let mut parts = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        // u32::MAX asks WinHttp for pointers into `wide` instead of copies.
        dwSchemeLength: u32::MAX,
        dwHostNameLength: u32::MAX,
        dwUrlPathLength: u32::MAX,
        dwExtraInfoLength: u32::MAX,
        ..Default::default()
    };
    // SAFETY: `parts.dwStructSize` is set and the length fields are u32::MAX, so
    // WinHTTP stores pointers into `wide` (NUL-terminated, alive for this fn).
    if unsafe { WinHttpCrackUrl(&wide, 0, &mut parts) }.is_ok() {
        return parts.nScheme != WINHTTP_INTERNET_SCHEME_HTTPS;
    }
    // 解析失败时 post_json 同样会失败，不会真的发出请求；这里保守兜底为
    // true，宁可多提示一次也不能把可疑地址当成安全的 HTTPS 放行。
    true
}

/// Shared vault writer: backs up the old credential before removing it and
/// restores it if writing the new key fails, so a failed save never loses the
/// user's key. An empty key removes the entry.
fn set_api_key_in(resource: &str, key: &str) -> Result<()> {
    let vault = PasswordVault::new()?;
    let resource = HSTRING::from(resource);
    let account = HSTRING::from(VAULT_ACCOUNT);
    let key = key.trim();

    let old = match vault.Retrieve(&resource, &account) {
        Ok(cred) => {
            cred.RetrievePassword()?;
            vault.Remove(&cred)?;
            Some(cred)
        }
        Err(_) => None,
    };

    if key.is_empty() {
        return Ok(());
    }

    let result = (|| -> Result<()> {
        let cred =
            PasswordCredential::CreatePasswordCredential(&resource, &account, &HSTRING::from(key))?;
        vault.Add(&cred)?;
        Ok(())
    })();
    if result.is_err()
        && let Some(cred) = old.as_ref()
    {
        let _ = vault.Add(cred);
    }
    result
}

/// 读取 vault 条目密码的三种结果。`Retrieve` 成功只证明条目存在，密码
/// 读取的瞬时错误必须与"确认是空密码"分开，否则会把有效 key 误判成可删除。
#[derive(Debug, Clone, PartialEq, Eq)]
enum VaultPassword {
    Valid(String),
    Empty,
    Unreadable,
}

impl VaultPassword {
    /// 从条目读取密码并分类。任何读取失败都归入 Unreadable，绝不降级成 Empty。
    fn read(cred: &PasswordCredential) -> Self {
        if cred.RetrievePassword().is_err() {
            return Self::Unreadable;
        }
        match cred.Password() {
            Ok(password) if !password.is_empty() => Self::Valid(password.to_string()),
            Ok(_) => Self::Empty,
            Err(_) => Self::Unreadable,
        }
    }
}

/// `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)`。Credential Manager 对"没有该条目"
/// 返回这个码；这是全新安装、需要从 legacy 迁移的正常场景，而不是读失败。
const HRESULT_NOT_FOUND: i32 = 0x8007_0490u32 as i32;

/// 区分"条目不存在"与"读取条目/密码失败"：
/// - 条目不存在：等同空条目，允许从 legacy 补写（正常迁移路径）；
/// - 其它 Retrieve 错误 / 密码读取失败：视为瞬时不可读，跳过迁移，绝不删 key；
/// - 条目存在：只有密码读取成功且确认为空时才允许替换。
fn classify_current(
    existing: Option<&PasswordCredential>,
    retrieve_error: Option<i32>,
) -> VaultPassword {
    if let Some(cred) = existing {
        return VaultPassword::read(cred);
    }
    match retrieve_error {
        Some(code) if code != HRESULT_NOT_FOUND => VaultPassword::Unreadable,
        // 没有条目（None）或未找到（HRESULT_NOT_FOUND）都按空条目处理。
        _ => VaultPassword::Empty,
    }
}

/// 迁移决策。current 只有在确认密码为空时才可能被替换；读取失败或已有效
/// 时一律保留。legacy 无可用值时同样保留 current，绝不留下"两边都删空"。
#[derive(Debug, Clone, PartialEq, Eq)]
enum MigrationDecision {
    AlreadyMigrated,
    SkipUnreadableCurrent,
    ReplaceEmptyCurrent(String),
    NothingToMigrate,
}

/// 纯函数：把 current/legacy 的读取结果映射成迁移动作，便于单测覆盖
/// Credential Manager 难以在测试中模拟的瞬时失败分支。
fn migration_decision(current: VaultPassword, legacy: VaultPassword) -> MigrationDecision {
    match current {
        VaultPassword::Valid(_) => MigrationDecision::AlreadyMigrated,
        VaultPassword::Unreadable => MigrationDecision::SkipUnreadableCurrent,
        VaultPassword::Empty => match legacy {
            VaultPassword::Valid(key) => MigrationDecision::ReplaceEmptyCurrent(key),
            VaultPassword::Empty | VaultPassword::Unreadable => MigrationDecision::NothingToMigrate,
        },
    }
}

/// Copies a key stored under the legacy credential resource to
/// `FastPin.Translation`, then drops the old entry. A missing legacy entry is
/// the normal case (fresh install), not an error. Best-effort: every failure is
/// reported as a note for the caller to log and never blocks startup.
/// A current entry whose password reads as empty is replaced with the legacy
/// value; a failed `Retrieve` of the current entry (including "not found") and
/// an unreadable password count as transient failures and leave both entries
/// untouched so a failed read can never delete a valid key.
pub(crate) fn migrate_legacy_vault() -> Vec<String> {
    let vault = match PasswordVault::new() {
        Ok(v) => v,
        Err(e) => return vec![format!("vault: unavailable ({e})")],
    };
    let account = HSTRING::from(VAULT_ACCOUNT);
    let legacy = HSTRING::from(LEGACY_VAULT_RESOURCE);
    let current = HSTRING::from(VAULT_RESOURCE);
    let Ok(old) = vault.Retrieve(&legacy, &account) else {
        return Vec::new();
    };
    let legacy_password = VaultPassword::read(&old);
    if matches!(&legacy_password, VaultPassword::Unreadable) {
        return vec!["vault: legacy translation key unreadable".into()];
    }

    // Retrieve 成功只说明条目存在，不代表 key 可用；读不到密码就更不能删。
    // Retrieve 失败（含条目不存在）也不能当成"确认空条目"：没读到就没有
    // 替换权限，按 Unreadable 跳过，只有确认空才走替换路径。
    // Retrieve 失败要区分"没有条目"（正常迁移）与"读失败"（瞬时错误）。
    // 后者绝不能当成空条目去替换，否则杀软/凭据管理器瞬时抖动就可能删掉有效 key。
    let mut existing = None;
    let mut retrieve_error = None;
    match vault.Retrieve(&current, &account) {
        Ok(cred) => existing = Some(cred),
        Err(e) => retrieve_error = Some(e.code().0),
    }
    let current_password = classify_current(existing.as_ref(), retrieve_error);

    match migration_decision(current_password, legacy_password) {
        // 幂等：current 已有有效 key，绝不动它，只清掉重复的 legacy 条目。
        MigrationDecision::AlreadyMigrated => match vault.Remove(&old) {
            Ok(()) => vec!["vault: duplicate legacy translation key removed".into()],
            Err(_) => vec!["vault: FastPin key already present, legacy entry not removed".into()],
        },
        // Credential Manager 瞬时错误：立即返回，current 与 legacy 都保留。
        MigrationDecision::SkipUnreadableCurrent => {
            vec!["vault: cannot read current translation key, skip migration".into()]
        }
        // legacy 无可用值：不删 current（即使它是空条目），也不动 legacy。
        MigrationDecision::NothingToMigrate => {
            vec!["vault: no translation key to migrate".into()]
        }
        MigrationDecision::ReplaceEmptyCurrent(key) => {
            // current 已确认为空，Add 不接受同名条目：先删坏条目再补写。
            if let Some(cred) = existing
                && let Err(e) = vault.Remove(&cred)
            {
                return vec![format!("vault: could not remove empty FastPin entry ({e})")];
            }
            let cred = match PasswordCredential::CreatePasswordCredential(
                &current,
                &account,
                &HSTRING::from(key.as_str()),
            ) {
                Ok(c) => c,
                Err(e) => return vec![format!("vault: could not create FastPin entry ({e})")],
            };
            if let Err(e) = vault.Add(&cred) {
                return vec![format!("vault: could not save FastPin entry ({e})")];
            }
            match vault.Remove(&old) {
                Ok(()) => vec!["vault: moved translation key to FastPin.Translation".into()],
                Err(_) => vec!["vault: FastPin key written, legacy entry not removed".into()],
            }
        }
    }
}

/// Accept a bare host, a `/v1` root, or the full path — users paste all three.
pub(crate) fn endpoint(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        return base.to_string();
    }
    if base.ends_with("/v1") {
        return format!("{base}/chat/completions");
    }
    format!("{base}/v1/chat/completions")
}

fn system_prompt(custom: &str, target_language: &str) -> String {
    let base = if custom.trim().is_empty() {
        DEFAULT_SYSTEM_PROMPT
    } else {
        custom.trim()
    };
    format!("{base}\nTarget language: {target_language}")
}

/// `choices[0].message.content` 可能是字符串，也可能是 `[{type:"text",text:"…"}]`
/// （部分 OpenAI 兼容网关的视觉响应就是这样）；两种都取出来。
fn content_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(parts) => {
            let joined: String = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect();
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

/// `choices[0].message.content`, with the streaming and Responses-API shapes as
/// fallbacks. Gateways return all three.
pub(crate) fn message_content(json: &str) -> Option<String> {
    // An HTML error page from a proxy is not worth handing to the JSON parser.
    if json.trim_start().starts_with('<') {
        return None;
    }
    let root: serde_json::Value = serde_json::from_str(json).ok()?;
    let first = root.get("choices").and_then(|c| c.get(0));
    let text = first
        .and_then(|c| c.pointer("/message/content"))
        .or_else(|| first.and_then(|c| c.pointer("/delta/content")))
        .or_else(|| root.get("output_text"))
        .and_then(content_text)?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// `{"error":{"message":"..."}}` —— 网关失败时真正的原因在这里（401 只显示
/// 状态码会把"API Key 无效"这类信息丢掉）。与 `message_content` 一样容错：
/// 非 JSON / HTML 错误页一律忽略，文本经去敏（含本次请求实际使用的 Key）、
/// 截断后才给用户看。
fn error_message(json: &str, key: &str) -> Option<String> {
    if json.trim_start().starts_with('<') {
        return None;
    }
    let root: serde_json::Value = serde_json::from_str(json).ok()?;
    let msg = root
        .get("error")
        .and_then(|e| e.get("message"))
        .or_else(|| root.get("error"))
        .and_then(|v| v.as_str())?;
    let msg = crate::net::redact_api_message_with_secret(msg.trim(), key);
    (!msg.is_empty()).then_some(msg)
}

/// 非 2xx 响应的统一错误文案。这个传输层同时服务翻译、云端 OCR、表格与
/// Markdown 识别，所以不能写成「翻译失败」——否则 OCR 走云端 API 失败时，
/// 用户会误以为本地翻译被调用或翻译配置出了问题。带功能名的标题由各调用方
/// 自己加（结果面板标题 / 状态栏前缀）。
///
/// 5xx 视为服务端暂时不可用：除了原文的错误详情，再给一条可操作建议
/// （稍后重试或更换该功能使用的 API / 模型），避免用户只能反复点击。
fn request_failure_message(status: u32, provider_message: Option<&str>) -> String {
    let detail = provider_message
        .filter(|m| !m.is_empty())
        .map(|m| format!("：{m}"))
        .unwrap_or_default();
    let hint = if (500..600).contains(&status) {
        " 服务端暂时不可用，请稍后重试；若持续出现，请在 设置 → 云服务 中更换该功能使用的 API 或模型。"
    } else {
        ""
    };
    format!("云端请求失败（HTTP {status}）{detail}{hint}")
}

/// Closes on every path, including the error returns below.
struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from WinHttpOpen/Connect/OpenRequest and `Handle` owns it
        // alone. It may be null (failed open); WinHttpCloseHandle(NULL) just fails.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// Removes CR/LF from an API Key before it is written into a WinHTTP header.
/// A pasted key containing `\r\n` could otherwise terminate the Authorization
/// line and inject extra headers into the request.
fn header_safe_key(key: &str) -> String {
    key.chars().filter(|c| *c != '\r' && *c != '\n').collect()
}

/// Per-phase timeout handed to `WinHttpSetTimeouts`, in milliseconds.
///
/// WinHTTP applies its four timeouts (resolve / connect / send / receive) to
/// *each phase separately* — they are not one budget for the whole exchange.
/// Passing the configured `timeout_seconds * 1000` to all four therefore lets
/// a slow gateway occupy the background executor for roughly 4x the configured
/// time (300 s -> ~20 minutes). Split the budget between the phases instead,
/// with a 2 s floor so a slow DNS lookup still has a chance to finish.
///
/// Two limits remain by design: receive timeout is re-armed for every chunk,
/// so a slow trickle can still outlast the total budget, and there is no
/// cancellation — the request runs on a background thread where closing the
/// WinHTTP handle from another thread is unsafe. Short per-phase limits are
/// the whole mitigation.
fn phase_timeout_ms(timeout_seconds: u32) -> i32 {
    const PHASES: u32 = 4;
    const MIN_MS: u64 = 2_000;
    let total_ms = u64::from(timeout_seconds.clamp(5, 300)).saturating_mul(1000);
    let per_phase = (total_ms / u64::from(PHASES)).max(MIN_MS);
    per_phase.min(i32::MAX as u64) as i32
}

/// 视觉请求的接收超时：模型要先「看」图再生成答案，首字节可能要等几十秒，
/// 不能沿用文本请求的四等分预算。至少给 120 秒（与 snow-shot 的翻译请求
/// 一致），用户把「请求超时」调得更大时按用户值走。
fn vision_timeout_ms(timeout_seconds: u32) -> i32 {
    let total_ms = u64::from(timeout_seconds.clamp(5, 300).max(120)).saturating_mul(1000);
    total_ms.min(i32::MAX as u64) as i32
}

pub(crate) fn post_json(
    url: &str,
    api_key: &str,
    body: &str,
    timeout_seconds: u32,
) -> Result<String> {
    let ms = phase_timeout_ms(timeout_seconds);
    post_json_with(url, api_key, body, ms, ms)
}

/// 图片输入（云端 OCR / 表格 / Markdown / 云端视觉翻译）专用：连接阶段仍限
/// 15 秒，接收阶段用完整的视觉预算，避免服务器还在推理时被判成连接超时。
pub(crate) fn post_json_vision(
    url: &str,
    api_key: &str,
    body: &str,
    timeout_seconds: u32,
) -> Result<String> {
    let receive = vision_timeout_ms(timeout_seconds);
    let connect = 15_000.min(receive);
    post_json_with(url, api_key, body, connect, receive)
}

fn post_json_with(
    url: &str,
    api_key: &str,
    body: &str,
    connect_ms: i32,
    receive_ms: i32,
) -> Result<String> {
    let wide: Vec<u16> = url.encode_utf16().chain([0]).collect();
    let mut parts = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        // u32::MAX asks WinHttp for pointers into `wide` instead of copies.
        dwSchemeLength: u32::MAX,
        dwHostNameLength: u32::MAX,
        dwUrlPathLength: u32::MAX,
        dwExtraInfoLength: u32::MAX,
        ..Default::default()
    };
    // 与设置页的「接口地址」保持同一术语；地址里的用户名密码须脱敏后再回显。
    // SAFETY: `parts.dwStructSize` is set and the length fields are u32::MAX, so
    // WinHTTP stores pointers into `wide` (NUL-terminated, alive for this fn).
    unsafe { WinHttpCrackUrl(&wide, 0, &mut parts) }.map_err(|_| {
        Error::new(format!(
            "接口地址无效，请在 设置 → 云服务 中检查地址：{}",
            crate::net::redact_url(url)
        ))
    })?;

    // SAFETY: on success `lpszHostName` and its length point into `wide`, which is still
    // alive; `slice_of` returns empty for a null/zero pair.
    let host = unsafe { slice_of(parts.lpszHostName, parts.dwHostNameLength) };
    // SAFETY: on success `lpszUrlPath` and its length point into `wide`, which is still
    // alive; `slice_of` returns empty for a null/zero pair.
    let mut path = unsafe { slice_of(parts.lpszUrlPath, parts.dwUrlPathLength) };
    // SAFETY: on success `lpszExtraInfo` and its length point into `wide`, which is still
    // alive; `slice_of` returns empty for a null/zero pair.
    path.extend_from_slice(&unsafe { slice_of(parts.lpszExtraInfo, parts.dwExtraInfoLength) });
    let secure = parts.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS;

    let mut headers = String::from("Content-Type: application/json\r\n");
    if !api_key.trim().is_empty() {
        // Key 来自用户粘贴的文本框：其中的 CR/LF 会提前结束 Authorization
        // 头并注入任意请求头，必须在拼接头之前剥掉。
        let key = header_safe_key(api_key.trim());
        if !key.is_empty() {
            headers.push_str(&format!("Authorization: Bearer {key}\r\n"));
        }
    }

    // SAFETY: each WinHTTP handle is null-checked before use and owned by a `Handle`.
    // `host_w`/`verb`/`path_w`/`header_w` are locals alive to the end; the body pointer
    // and length come from the same `&str`; `status`/`size` describe a 4-byte local.
    unsafe {
        let session = Handle(WinHttpOpen(
            PCWSTR(nul_terminated("FastPin").as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            // 本地网络栈初始化失败，给出可操作的方向。
            return Err(Error::new("网络初始化失败，请检查网络或代理设置后重试"));
        }
        // 文本请求四段各拿四分之一（2 s 下限），墙钟接近配置值；视觉请求的
        // 接收阶段用完整预算，避免模型还在推理时被判超时。详见两个超时函数。
        WinHttpSetTimeouts(session.0, connect_ms, connect_ms, receive_ms, receive_ms)
            .map_err(|e| crate::net::winhttp_error(&e))?;

        let host_w = nul_terminated_from(&host);
        let connect = Handle(WinHttpConnect(
            session.0,
            PCWSTR(host_w.as_ptr()),
            parts.nPort,
            0,
        ));
        if connect.0.is_null() {
            // 连不上云端接口，多为代理或 DNS 问题，提示稍后重试。
            return Err(Error::new("无法连接到云端服务，请稍后重试"));
        }

        let verb = nul_terminated("POST");
        let path_w = nul_terminated_from(&path);
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            PCWSTR(verb.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            if secure {
                WINHTTP_FLAG_SECURE
            } else {
                Default::default()
            },
        ));
        if request.0.is_null() {
            // 会话与连接都有效却建不出请求，按瞬时故障提示重试。
            return Err(Error::new("无法创建云端请求，请稍后重试"));
        }

        let header_w: Vec<u16> = headers.encode_utf16().collect();
        WinHttpSendRequest(
            request.0,
            Some(&header_w),
            Some(body.as_ptr() as *const c_void),
            body.len() as u32,
            body.len() as u32,
            0,
        )
        .map_err(|e| crate::net::winhttp_error(&e))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| crate::net::winhttp_error(&e))?;

        let mut status = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|e| crate::net::winhttp_error(&e))?;

        let payload = crate::net::read_response(request.0, crate::net::MAX_RESPONSE_BYTES)?;

        if !(200..300).contains(&status) {
            // 401 只报状态码会丢掉"API Key 无效"这类真正原因。附上服务端
            // error.message（已去敏、截断），HTML 错误页等无法解析的情况则
            // 退回简短状态码提示。
            let payload_text = String::from_utf8_lossy(&payload);
            let provider_message = error_message(&payload_text, api_key);
            return Err(Error::new(request_failure_message(
                status,
                provider_message.as_deref(),
            )));
        }
        String::from_utf8(payload)
            .map_err(|_| Error::new("云端接口返回的内容不是有效的 UTF-8 文本。"))
    }
}

/// Copies one `lpszX`/`dwXLength` pair out of a cracked URL.
///
/// # Safety
///
/// `p` must be null or point to at least `len` initialized `u16`s that stay valid
/// for this call (the buffer that was passed to `WinHttpCrackUrl`).
unsafe fn slice_of(p: PWSTR, len: u32) -> Vec<u16> {
    // SAFETY: null/zero pairs return early; otherwise, per the contract, `p` points
    // to `len` valid u16s, which are copied out before returning.
    unsafe {
        if p.is_null() || len == 0 {
            return Vec::new();
        }
        std::slice::from_raw_parts(p.0, len as usize).to_vec()
    }
}

fn nul_terminated(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn nul_terminated_from(s: &[u16]) -> Vec<u16> {
    s.iter().copied().chain([0]).collect()
}

/// Test-only probe: the scheme WinHTTP actually resolved, or `None` when it
/// refuses the URL. Keeps the backslash-URL test tied to real parser behavior
/// instead of an assumption about it.
#[cfg(test)]
fn cracked_scheme(url: &str) -> Option<u16> {
    let wide: Vec<u16> = url.trim().encode_utf16().chain([0]).collect();
    let mut parts = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        dwSchemeLength: u32::MAX,
        dwHostNameLength: u32::MAX,
        dwUrlPathLength: u32::MAX,
        dwExtraInfoLength: u32::MAX,
        ..Default::default()
    };
    // SAFETY: `parts.dwStructSize` is set and the length fields are u32::MAX, so
    // WinHTTP stores pointers into `wide` (NUL-terminated, alive for this fn).
    if unsafe { WinHttpCrackUrl(&wide, 0, &mut parts) }.is_ok() {
        Some(parts.nScheme.0 as u16)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vision_timeout_is_not_quartered() {
        // 文本请求把 30 s 分成四段，每段 7.5 s。
        assert_eq!(phase_timeout_ms(30), 7_500);
        // 视觉请求最少 120 s，接收阶段使用完整预算。
        assert_eq!(vision_timeout_ms(30), 120_000);
        assert_eq!(vision_timeout_ms(200), 200_000);
        // 与设置页的 300 s 上限一致。
        assert_eq!(vision_timeout_ms(999), 300_000);
    }

    #[test]
    fn vision_body_carries_the_image_and_target_language() {
        let cfg = CloudApiConfig {
            base_url: String::new(),
            model: "vision-model".into(),
            target_language: "zh-CN".into(),
            prompt: String::new(),
            timeout_seconds: 30,
            key: String::new(),
        };
        let image = "data:image/png;base64,AA==".to_string();
        let body = vision_body(&cfg, image.clone());
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["model"], "vision-model");
        assert_eq!(
            value["messages"][1]["content"][1]["image_url"]["url"],
            image
        );
        assert!(body.contains("zh-CN"));
        assert!(body.contains("Translate all readable text"));
    }

    #[test]
    fn migration_keeps_a_valid_current_key_in_every_legacy_state() {
        // current 已有效：无论 legacy 是什么，都不进入删除/补写路径。
        let decision = migration_decision(
            VaultPassword::Valid("sk-current".into()),
            VaultPassword::Valid("sk-legacy".into()),
        );
        assert_eq!(
            decision,
            MigrationDecision::AlreadyMigrated,
            "a valid current key is already migrated"
        );
        let decision = migration_decision(
            VaultPassword::Valid("sk-current".into()),
            VaultPassword::Empty,
        );
        assert_eq!(
            decision,
            MigrationDecision::AlreadyMigrated,
            "an empty legacy entry must not remove a valid current key"
        );
        let decision = migration_decision(
            VaultPassword::Valid("sk-current".into()),
            VaultPassword::Unreadable,
        );
        assert_eq!(
            decision,
            MigrationDecision::AlreadyMigrated,
            "an unreadable legacy entry must not remove a valid current key"
        );
    }

    #[test]
    fn migration_never_deletes_an_unreadable_current_key() {
        // Credential Manager 瞬时错误必须立即停下，不能当成空密码删条目。
        let decision = migration_decision(
            VaultPassword::Unreadable,
            VaultPassword::Valid("sk-legacy".into()),
        );
        assert_eq!(
            decision,
            MigrationDecision::SkipUnreadableCurrent,
            "an unreadable current key must be preserved, not replaced"
        );
        let decision = migration_decision(VaultPassword::Unreadable, VaultPassword::Empty);
        assert_eq!(
            decision,
            MigrationDecision::SkipUnreadableCurrent,
            "an empty legacy must not turn a failed current read into a deletion"
        );
        let decision = migration_decision(VaultPassword::Unreadable, VaultPassword::Unreadable);
        assert_eq!(
            decision,
            MigrationDecision::SkipUnreadableCurrent,
            "both unreadable still preserves the current entry"
        );
    }

    #[test]
    fn a_transient_current_retrieve_failure_never_counts_as_confirmed_empty() {
        // 非 NotFound 的 Retrieve 失败可能只是瞬时错误，绝不当空条目补写。
        let transient_error = HRESULT_NOT_FOUND.wrapping_add(1);
        let decision = migration_decision(
            classify_current(None, Some(transient_error)),
            VaultPassword::Valid("sk-legacy".into()),
        );
        assert_eq!(
            decision,
            MigrationDecision::SkipUnreadableCurrent,
            "a failed retrieve must skip migration, not replace the entry"
        );
    }

    #[test]
    fn a_missing_current_entry_still_migrates_the_legacy_key() {
        // 条目不存在是正常迁移场景（全新安装），不能被当成读取失败跳过。
        let expected = MigrationDecision::ReplaceEmptyCurrent("sk-legacy".into());
        let decision = migration_decision(
            classify_current(None, None),
            VaultPassword::Valid("sk-legacy".into()),
        );
        assert_eq!(decision, expected.clone(), "no entry at all must migrate");
        let decision = migration_decision(
            classify_current(None, Some(HRESULT_NOT_FOUND)),
            VaultPassword::Valid("sk-legacy".into()),
        );
        assert_eq!(decision, expected, "ERROR_NOT_FOUND must migrate");
    }

    #[test]
    fn migration_only_replaces_a_confirmed_empty_current_with_a_legacy_key() {
        let decision = migration_decision(
            VaultPassword::Empty,
            VaultPassword::Valid("sk-legacy".into()),
        );
        assert_eq!(
            decision,
            MigrationDecision::ReplaceEmptyCurrent("sk-legacy".into()),
            "a confirmed empty current is replaced with the legacy key"
        );
        let decision = migration_decision(VaultPassword::Empty, VaultPassword::Empty);
        assert_eq!(
            decision,
            MigrationDecision::NothingToMigrate,
            "no valid legacy key means the current entry stays untouched"
        );
        let decision = migration_decision(VaultPassword::Empty, VaultPassword::Unreadable);
        assert_eq!(
            decision,
            MigrationDecision::NothingToMigrate,
            "an unreadable legacy key is not proof of an empty key"
        );
    }

    #[test]
    fn api_key_cannot_inject_extra_http_headers() {
        assert_eq!(header_safe_key("sk-valid"), "sk-valid");
        assert_eq!(
            header_safe_key("sk-a\r\nX-Evil: 1\nX-Other: 2"),
            "sk-aX-Evil: 1X-Other: 2"
        );
        assert_eq!(header_safe_key("\r\n"), "");
    }

    #[test]
    fn timeout_budget_is_split_across_winhttp_phases() {
        // 四段之和应与配置的预算同量级，而不是每段都拿到整份预算。
        assert_eq!(phase_timeout_ms(30), 7_500, "30 s budget / 4");
        assert_eq!(phase_timeout_ms(300), 75_000, "worst case stays ~5 min");
        // 小预算也要保住慢 DNS：2 s 下限会让墙钟略超配置，但远好于原来的 4x。
        assert_eq!(phase_timeout_ms(5), 2_000, "2 s floor for short budgets");
        // 异常配置同样收敛到安全区间，避免 u32 溢出或无限等待。
        assert_eq!(phase_timeout_ms(0), 2_000, "clamped up to 5 s");
        assert_eq!(phase_timeout_ms(u32::MAX), 75_000, "clamped down to 300 s");
    }

    #[test]
    fn detects_plaintext_http_endpoints() {
        assert!(is_insecure_http("http://localhost:11434"));
        assert!(is_insecure_http("  HTTP://gateway.local/v1 "));
        assert!(!is_insecure_http("https://api.openai.com/v1"));
        // 非 HTTPS 一律按明文处理：post_json 只在 HTTPS 时加 WINHTTP_FLAG_SECURE。
        assert!(is_insecure_http("ftp://gateway.local/v1"));
        // 解析失败（含空串）时 post_json 同样失败，保守兜底为 true。
        assert!(is_insecure_http(""));
        // 反斜杠形式：本机实测 WinHttpCrackUrl 返回 12005（解析失败），
        // 因此不构成绕过；其他版本若真解析为 HTTP，scheme 必须是 HTTP。
        if let Some(scheme) = cracked_scheme("http:\\gateway.local\\v1") {
            assert_eq!(
                scheme, WINHTTP_INTERNET_SCHEME_HTTP.0 as u16,
                "WinHTTP 若解析该 URL，必须按明文 HTTP 判为不安全"
            );
        }
        // None 时 post_json 不会发请求；两种情形守卫都必须返回 true。
        assert!(is_insecure_http("http:\\gateway.local\\v1"));
    }

    #[test]
    fn endpoint_accepts_the_three_shapes_users_paste() {
        let full = "https://api.openai.com/v1/chat/completions";
        assert_eq!(endpoint("https://api.openai.com"), full);
        assert_eq!(endpoint("https://api.openai.com/"), full);
        assert_eq!(endpoint("https://api.openai.com/v1"), full);
        assert_eq!(endpoint("https://api.openai.com/v1/"), full);
        assert_eq!(
            endpoint("  https://api.openai.com/v1/chat/completions  "),
            full
        );
    }

    #[test]
    fn format_hints_keep_markdown_and_html_table_structure() {
        assert!(MARKDOWN_TRANSLATION_HINT.contains("Markdown"));
        assert!(MARKDOWN_TRANSLATION_HINT.contains("Preserve"));
        assert!(HTML_TABLE_TRANSLATION_HINT.contains("HTML table"));
        assert!(HTML_TABLE_TRANSLATION_HINT.contains("rowspan"));
    }

    #[test]
    fn a_custom_prompt_replaces_the_default_but_keeps_the_target_line() {
        assert_eq!(
            system_prompt("", "zh-CN"),
            format!("{DEFAULT_SYSTEM_PROMPT}\nTarget language: zh-CN")
        );
        assert_eq!(
            system_prompt("  只译不解释  ", "en"),
            "只译不解释\nTarget language: en"
        );
    }

    #[test]
    fn reads_the_standard_chat_completion_shape() {
        let json = r#"{"choices":[{"message":{"role":"assistant","content":"  你好世界  "}}]}"#;
        assert_eq!(message_content(json).as_deref(), Some("你好世界"));
    }

    #[test]
    fn reads_array_content_parts_from_vision_gateways() {
        let json = r#"{"choices":[{"message":{"content":[{"type":"text","text":"<table>"},{"type":"text","text":"<tr></tr></table>"}]}}]}"#;
        assert_eq!(
            message_content(json).as_deref(),
            Some("<table><tr></tr></table>")
        );
    }

    #[test]
    fn falls_back_to_delta_and_output_text() {
        assert_eq!(
            message_content(r#"{"choices":[{"delta":{"content":"partial"}}]}"#).as_deref(),
            Some("partial")
        );
        assert_eq!(
            message_content(r#"{"output_text":"responses api"}"#).as_deref(),
            Some("responses api")
        );
    }

    #[test]
    fn error_message_extracts_and_redacts_the_providers_reason() {
        let json = r#"{"error":{"message":"Incorrect API key provided: sk-abcdefghijklmnop"}}"#;
        let msg = error_message(json, "").expect("error.message is present");
        assert!(msg.contains("Incorrect API key"));
        assert!(!msg.contains("sk-abcdefghijklmnop"));
        assert!(msg.contains("***"));
        // 直接是字符串、HTML 错误页、缺字段都要容错。
        assert_eq!(
            error_message(r#"{"error":"model not found"}"#, "").as_deref(),
            Some("model not found")
        );
        assert!(error_message("<html>502 Bad Gateway</html>", "").is_none());
        assert!(error_message(r#"{"error":{}}"#, "").is_none());
        assert!(error_message("{", "").is_none());
    }

    #[test]
    fn http_failures_are_not_misattributed_to_translation() {
        // OCR 走云端 API 收到 503 时不能显示「翻译失败」：传输层是多功能共用的。
        let ocr = request_failure_message(
            503,
            Some("content safety screening is temporarily unavailable"),
        );
        assert!(
            ocr.starts_with("云端请求失败（HTTP 503）：content safety screening"),
            "{ocr}"
        );
        assert!(!ocr.contains("翻译"), "{ocr}");
        assert!(ocr.contains("稍后重试"), "{ocr}");
        assert!(ocr.contains("设置 → 云服务"), "{ocr}");

        // 4xx 是请求/配置问题，不追加“稍后重试”的误导建议，但保留服务端原因。
        let unauthorized = request_failure_message(401, Some("Incorrect API key"));
        assert_eq!(unauthorized, "云端请求失败（HTTP 401）：Incorrect API key");
        assert!(!unauthorized.contains("翻译"), "{unauthorized}");
        assert!(!unauthorized.contains("稍后重试"), "{unauthorized}");

        // 没有可解析详情（HTML 错误页等）时退回简短状态码。
        let empty = request_failure_message(502, None);
        assert!(empty.starts_with("云端请求失败（HTTP 502）"), "{empty}");
        assert!(!empty.contains("："), "{empty}");
        assert!(empty.contains("稍后重试"), "{empty}");
    }

    #[test]
    fn error_message_redacts_the_key_echoed_by_the_gateway() {
        // gsk_/AIza/key= 这类真实 Key 没有 Bearer/sk- 外观，只有拿本次请求
        // 实际带上的 Key 做精确替换才能去掉。
        let json = r#"{"error":{"message":"invalid api key gsk_secret123"}}"#;
        let msg = error_message(json, "gsk_secret123").expect("error.message is present");
        assert!(!msg.contains("gsk_secret123"));
        assert!(msg.contains("***"));
    }

    #[test]
    fn malformed_bodies_yield_none_rather_than_panicking() {
        for json in [
            "",
            "<html><body>502 Bad Gateway</body></html>",
            "{",
            r#"{"choices":[]}"#,
            r#"{"choices":[{"message":{}}]}"#,
            r#"{"choices":[{"message":{"content":"   "}}]}"#,
            r#"{"error":{"message":"bad key"}}"#,
        ] {
            assert!(message_content(json).is_none(), "{json:?}");
        }
    }
}
