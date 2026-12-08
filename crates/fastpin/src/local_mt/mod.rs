//! 本地翻译（P1a：轻量・仅中英 = Haidass-Translate-143M）。
//!
//! - 模型与 llama.cpp 运行时都按需下载到 `%LOCALAPPDATA%\FastPin\`：
//!   `models\<档案目录>\<gguf>` 与 `runtime\llama-<版本>\`。续传、SHA-256、
//!   逐跳主机白名单见 `crate::sidecar`（与录屏的 FFmpeg 共用）。
//! - 翻译时拉起 llama-server 子进程（只听 127.0.0.1、随机端口 + key、CPU、
//!   Job 对象保证随 FastPin 退出），空闲按设置「本地模型空闲卸载」结束（`config::local_model_idle`），见 `server.rs`。
//! - 方向判定、切块、提示词、输出清理都是纯函数（`detect` / `chunk` /
//!   `prompt` / `pipeline`），Linux harness 对真实 llama-server 测过。
//! - 本地模式下的任何错误都原样报给用户，绝不悄悄改走云端。

pub mod chunk;
pub mod client;
pub mod crt;
pub mod detect;
pub mod pipeline;
pub mod profile;
pub mod prompt;
mod server;

use crate::sidecar::{download, fetch, zip, Hosts, RemoteFile};

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use pipeline::Kind;
use profile::{ModelProfile, RUNTIME_FILES, RUNTIME_VERSION, RUNTIME_ZIP};

/// 模型在 Hugging Face，运行时在 GitHub release。
const HOSTS: Hosts = Hosts::HuggingFaceAndGitHub;

/// 空闲是否该结束服务（与 OCR 的 `should_drop` 同一判定，独立便于单测）。
pub fn should_stop(idle_for: Duration, limit: Duration) -> bool {
    idle_for >= limit
}

fn root() -> Result<PathBuf, String> {
    std::env::var_os("LOCALAPPDATA")
        .map(|r| PathBuf::from(r).join("FastPin"))
        .ok_or_else(|| "找不到 %LOCALAPPDATA%，无法保存本地翻译模型".to_string())
}

/// `%LOCALAPPDATA%\FastPin\runtime\llama-b13043`
pub fn runtime_dir() -> Result<PathBuf, String> {
    Ok(root()?
        .join("runtime")
        .join(format!("llama-{RUNTIME_VERSION}")))
}

/// `%LOCALAPPDATA%\FastPin\models\<档案目录>`
pub fn model_dir(profile: &ModelProfile) -> Result<PathBuf, String> {
    Ok(root()?.join("models").join(profile.model_dir))
}

pub fn model_path(profile: &ModelProfile) -> Result<PathBuf, String> {
    Ok(model_dir(profile)?.join(profile.model.file_name))
}

/// 解压完成后写入的标记：内容是运行时 zip 的 SHA-256，换版本即失效。
const RUNTIME_MARKER: &str = ".fastpin-runtime";

fn runtime_installed() -> bool {
    let Ok(dir) = runtime_dir() else { return false };
    let marker_ok =
        fs::read_to_string(dir.join(RUNTIME_MARKER)).is_ok_and(|s| s.trim() == RUNTIME_ZIP.sha256);
    marker_ok && RUNTIME_FILES.iter().all(|f| dir.join(f).is_file())
}

/// FastPin.exe 所在目录（便携版可能把 VC++ 运行库放在这里）。
pub(crate) fn app_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

fn system32() -> Option<PathBuf> {
    std::env::var_os("SystemRoot").map(|r| PathBuf::from(r).join("System32"))
}

/// llama-server 子进程找 DLL 时会看的目录，见 `crt::search_dirs`。
pub(crate) fn crt_search_dirs(runtime: &Path) -> Vec<PathBuf> {
    crt::search_dirs(runtime, system32().as_deref(), app_dir().as_deref())
}

/// 当前缺的 VC++ 运行库 DLL；空表示齐全。
pub fn crt_missing() -> Vec<&'static str> {
    let Ok(runtime) = runtime_dir() else {
        return Vec::new();
    };
    crt::missing(&crt_search_dirs(&runtime), |p| p.is_file())
}

fn model_installed(profile: &ModelProfile) -> bool {
    model_path(profile).is_ok_and(|p| download::installed(&p, profile.model.size))
}

/// 当前配置选中的档案。P1a 只有轻量档可用，标准档按轻量处理。
pub fn current_profile() -> &'static ModelProfile {
    let tier = crate::config::get().translation.local.tier;
    let p = profile::profile_for(&tier);
    if p.available {
        p
    } else {
        &profile::HAIDASS
    }
}

/// 设置页显示的安装状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallState {
    NotInstalled,
    /// 下载中：已下 / 总字节（运行时 + 模型合计，只算还缺的部分）。
    Downloading {
        received: u64,
        total: u64,
    },
    Verifying,
    Installed,
    /// 模型与运行时都在，但缺 VC++ 运行库，llama-server 起不来。
    MissingCrt(Vec<&'static str>),
    Error(String),
}

impl InstallState {
    pub fn label(&self) -> String {
        match self {
            Self::NotInstalled => "未安装".into(),
            Self::Downloading { received, total } => {
                let pct = crate::net::progress_percent(*received, Some(*total)).unwrap_or(0);
                format!(
                    "下载中 {pct}%（{:.0} / {:.0} MB）",
                    *received as f64 / 1e6,
                    *total as f64 / 1e6
                )
            }
            Self::Verifying => "校验中…".into(),
            Self::Installed => "已安装".into(),
            Self::MissingCrt(dlls) => format!("已安装，但缺少 VC++ 运行库（{}）", dlls.join("、")),
            Self::Error(e) => format!("错误：{e}"),
        }
    }
}

#[derive(Default)]
struct Job {
    running: bool,
    cancel: Arc<AtomicBool>,
    state: Option<InstallState>,
}

static INSTALL: Mutex<Option<Job>> = Mutex::new(None);

fn with_job<T>(f: impl FnOnce(&mut Job) -> T) -> T {
    let mut g = INSTALL.lock().unwrap_or_else(|p| p.into_inner());
    f(g.get_or_insert_with(Job::default))
}

/// 「是否已安装」的文件检查结果缓存 2 秒：设置页每次重绘都会问，
/// 不必每帧做二十几次 stat。安装结束时清掉。
/// 同时缓存 VC++ 运行库检查（只在已安装时做）。
type InstalledCache = (std::time::Instant, &'static str, bool, Vec<&'static str>);
static INSTALLED_CACHE: Mutex<Option<InstalledCache>> = Mutex::new(None);

/// （是否已安装，缺的 CRT DLL）
fn installed_cached(profile: &'static ModelProfile) -> (bool, Vec<&'static str>) {
    let mut g = INSTALLED_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, tier, ok, missing)) = g.as_ref() {
        if *tier == profile.tier && at.elapsed() < Duration::from_secs(2) {
            return (*ok, missing.clone());
        }
    }
    let ok = runtime_installed() && model_installed(profile);
    let missing = if ok { crt_missing() } else { Vec::new() };
    *g = Some((std::time::Instant::now(), profile.tier, ok, missing.clone()));
    (ok, missing)
}

fn invalidate_installed_cache() {
    *INSTALLED_CACHE.lock().unwrap_or_else(|p| p.into_inner()) = None;
}

/// 便宜的状态查询，设置页可以频繁调用。
pub fn status(profile: &'static ModelProfile) -> InstallState {
    let (running, state) = with_job(|j| (j.running, j.state.clone()));
    if let Some(state) = state {
        if running || matches!(state, InstallState::Error(_)) {
            return state;
        }
    }
    let (installed, missing) = installed_cached(profile);
    if installed && !missing.is_empty() {
        InstallState::MissingCrt(missing)
    } else if installed {
        InstallState::Installed
    } else {
        InstallState::NotInstalled
    }
}

pub fn installing() -> bool {
    with_job(|j| j.running)
}

/// 后台下载并安装运行时 + 模型；已经在下就什么也不做。
pub fn start_install(profile: &'static ModelProfile) {
    let cancel = with_job(|j| {
        if j.running {
            return None;
        }
        j.running = true;
        j.cancel = Arc::new(AtomicBool::new(false));
        j.state = Some(InstallState::Downloading {
            received: 0,
            total: 0,
        });
        Some(j.cancel.clone())
    });
    let Some(cancel) = cancel else { return };
    let spawned = std::thread::Builder::new()
        .name("local-mt-install".into())
        .spawn(move || {
            let result = install(profile, &cancel);
            if let Err(e) = &result {
                crate::perf::log_app(&format!("local_mt: install failed: {e}"));
            }
            invalidate_installed_cache();
            with_job(|j| {
                j.running = false;
                j.state = match result {
                    Ok(()) => None,
                    // 取消不算错误：保留 .part，状态回到「未安装」。
                    Err(e) if e == crate::net::CANCELLED => None,
                    Err(e) => Some(InstallState::Error(e)),
                };
            });
        });
    if spawned.is_err() {
        with_job(|j| {
            j.running = false;
            j.state = Some(InstallState::Error("无法启动下载线程".into()));
        });
    }
}

pub fn cancel_install() {
    with_job(|j| j.cancel.store(true, Ordering::Relaxed));
}

/// 清掉上次的错误（设置页「刷新」）。
pub fn clear_error() {
    invalidate_installed_cache();
    with_job(|j| {
        if !j.running {
            j.state = None;
        }
    });
}

fn set_state(state: InstallState) {
    with_job(|j| j.state = Some(state));
}

fn install(profile: &'static ModelProfile, cancel: &AtomicBool) -> Result<(), String> {
    let need_runtime = !runtime_installed();
    let need_model = !model_installed(profile);
    let mut planned: Vec<&RemoteFile> = Vec::new();
    if need_runtime {
        planned.push(&RUNTIME_ZIP);
    }
    if need_model {
        planned.push(&profile.model);
    }
    let total: u64 = planned.iter().map(|f| f.size).sum();
    let mut done = 0u64;

    if need_runtime {
        let runtime = runtime_dir()?;
        let parent = runtime.parent().ok_or("运行时目录无效")?.to_path_buf();
        let zip_path = parent.join(RUNTIME_ZIP.file_name);
        fetch::fetch(&RUNTIME_ZIP, &zip_path, HOSTS, cancel, &mut |p| {
            set_state(InstallState::Downloading {
                received: done + p.received,
                total,
            });
        })?;
        done += RUNTIME_ZIP.size;
        set_state(InstallState::Verifying);
        extract_runtime(&zip_path, &runtime)?;
        let _ = fs::remove_file(&zip_path);
    }
    if need_model {
        let path = model_path(profile)?;
        fetch::fetch(&profile.model, &path, HOSTS, cancel, &mut |p| {
            set_state(InstallState::Downloading {
                received: done + p.received,
                total,
            });
        })?;
    }
    crate::perf::log_app(&format!(
        "local_mt: installed tier {} (runtime {RUNTIME_VERSION})",
        profile.tier
    ));
    Ok(())
}

/// 校验过的 zip → `<目录>.tmp` → 改名为正式目录。只解白名单里的文件。
fn extract_runtime(zip_path: &std::path::Path, dest: &std::path::Path) -> Result<(), String> {
    let bytes = fs::read(zip_path).map_err(|e| format!("读取运行时压缩包失败：{e}"))?;
    let files = zip::extract_named(&bytes, RUNTIME_FILES)?;
    let tmp = dest.with_extension("tmp");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("无法创建 {}：{e}", tmp.display()))?;
    for (name, data) in &files {
        fs::write(tmp.join(name), data).map_err(|e| format!("写入 {name} 失败：{e}"))?;
    }
    fs::write(tmp.join(RUNTIME_MARKER), RUNTIME_ZIP.sha256)
        .map_err(|e| format!("写入运行时标记失败：{e}"))?;
    // 旧目录可能被正在运行的服务占用，先停掉。
    server::shutdown();
    let _ = fs::remove_dir_all(dest);
    fs::rename(&tmp, dest).map_err(|e| format!("安装运行时失败：{e}"))
}

/// 翻译入口（阻塞，须在后台线程调用）。错误是可以直接显示给用户的中文。
pub fn translate(text: &str, kind: Kind) -> Result<String, String> {
    let profile = current_profile();
    if !runtime_installed() || !model_installed(profile) {
        return Err(if installing() {
            "本地翻译模型正在下载，完成后即可使用（设置 → 文本识别）。".into()
        } else {
            "本地翻译模型未安装：请在 设置 → 文本识别 → 本地翻译模型 中点击「下载」。".into()
        });
    }
    let direction =
        detect::Direction::from_config(&crate::config::get().translation.local.direction);
    // 方向不支持、文本过长时在拉起进程之前就报错。
    pipeline::plan(profile, text, kind, direction)?;
    let runtime = runtime_dir()?;
    let model = model_path(profile)?;
    let started = std::time::Instant::now();
    let out = server::with_server(profile, &runtime, &model, |backend| {
        pipeline::translate(backend, profile, text, kind, direction)
    });
    crate::perf::log_app(&format!(
        "local_mt: translate {} chars in {} ms ({})",
        text.chars().count(),
        started.elapsed().as_millis(),
        if out.is_ok() { "ok" } else { "error" }
    ));
    out
}

/// 结束 llama-server（如果在跑）。退出时 Job 对象也会兜底。
/// 「本地模型空闲卸载」改动后唤醒空闲线程，新时长对已运行的服务立即生效。
pub fn wake_idle() {
    server::wake_idle();
}

pub fn shutdown() {
    server::shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_stop_threshold() {
        let limit = Duration::from_secs(60);
        assert!(!should_stop(Duration::from_secs(59), limit));
        assert!(should_stop(Duration::from_secs(60), limit));
        // 0 = 用完立即卸载：请求一结束就停。
        assert!(should_stop(Duration::ZERO, Duration::ZERO));
        let quarter = Duration::from_secs(900);
        assert!(!should_stop(Duration::from_secs(899), quarter));
        assert!(should_stop(quarter, quarter));
    }

    #[test]
    fn install_labels() {
        assert_eq!(InstallState::NotInstalled.label(), "未安装");
        assert_eq!(InstallState::Installed.label(), "已安装");
        assert_eq!(
            InstallState::MissingCrt(vec!["msvcp140.dll", "vcruntime140_1.dll"]).label(),
            "已安装，但缺少 VC++ 运行库（msvcp140.dll、vcruntime140_1.dll）"
        );
        assert_eq!(
            InstallState::Downloading {
                received: 107_000_000,
                total: 213_848_407
            }
            .label(),
            "下载中 50%（107 / 214 MB）"
        );
        assert_eq!(InstallState::Error("x".into()).label(), "错误：x");
    }
}
