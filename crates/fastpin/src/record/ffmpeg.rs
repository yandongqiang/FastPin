//! 录屏组件 FFmpeg：钉死的版本、按需下载、编码器探测与缓存。
//!
//! - 来源：Gyan 9.1 essentials（GPLv3 静态构建，GitHub release `GyanD/codexffmpeg` 9.1），
//!   只依赖系统 DLL 和 UCRT，不需要 VC++ 运行库。
//! - 下载：只要 zip 开头 38.9 MB（`ffmpeg.exe` 是第一个文件，本地头在 120 字节处），
//!   按 Range 只下这一段；服务器不支持 Range（回 200）就改下整个 zip（114 MB）。
//!   两种都按写死的 SHA-256 校验，解出的 exe 再校验一次。
//! - 安装到 `%LOCALAPPDATA%\FastPin\runtime\ffmpeg-9.1\ffmpeg.exe`，旁边的标记文件写
//!   exe 的 SHA-256；卸载时安装包的 `[UninstallDelete]` 会删掉整个 runtime 目录。
//! - 主机白名单只有 GitHub（`github.com`、`*.githubusercontent.com`）。

use std::fs;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::sidecar::zip::StreamTarget;
use crate::sidecar::{fetch, zip, Hosts, RemoteFile};

use super::cmdline::{self, Encoder};

pub const VERSION: &str = "9.1";
/// `runtime\` 下的目录名。
pub const DIR_NAME: &str = "ffmpeg-9.1";

const ZIP_URL: &str =
    "https://github.com/GyanD/codexffmpeg/releases/download/9.1/ffmpeg-9.1-essentials_build.zip";

/// zip 的前 38,917,660 字节：正好包含 `ffmpeg.exe` 的本地头和全部压缩数据。
pub const PREFIX: RemoteFile = RemoteFile {
    file_name: "ffmpeg-9.1-essentials_build.zip.head",
    size: 38_917_660,
    sha256: "06cccf5767d272f2265657eb8cf47a38a064471afab2fe2c38e155abda97b224",
    urls: &[ZIP_URL],
    range_prefix: true,
};

/// 整个 zip：服务器不支持 Range 时的退路。
pub const FULL_ZIP: RemoteFile = RemoteFile {
    file_name: "ffmpeg-9.1-essentials_build.zip",
    size: 119_467_219,
    sha256: "b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd",
    urls: &[ZIP_URL],
    range_prefix: false,
};

pub const EXE_SIZE: u64 = 110_590_976;
pub const EXE_SHA256: &str = "ed8f66cb877087a96f5bbb40a2944f0e764f2ad8870d5cb647360d912e62bc07";

/// 解压目标：完整条目名、大小上限、期望哈希。
pub const EXE_ENTRY: StreamTarget<'static> = StreamTarget {
    entry: "ffmpeg-9.1-essentials_build/bin/ffmpeg.exe",
    max_size: EXE_SIZE,
    sha256: EXE_SHA256,
};

const HOSTS: Hosts = Hosts::GitHub;
const MARKER: &str = ".fastpin-ffmpeg";
const ENCODER_CACHE: &str = "encoders.json";

fn runtime_root() -> Result<PathBuf, String> {
    std::env::var_os("LOCALAPPDATA")
        .map(|r| PathBuf::from(r).join("FastPin").join("runtime"))
        .ok_or_else(|| "找不到 %LOCALAPPDATA%，无法保存录屏组件".to_string())
}

pub fn dir() -> Result<PathBuf, String> {
    Ok(runtime_root()?.join(DIR_NAME))
}

pub fn exe_path() -> Result<PathBuf, String> {
    Ok(dir()?.join("ffmpeg.exe"))
}

/// 已安装：exe 大小对、标记文件里的哈希对（完整 SHA-256 只在安装时算一次）。
pub fn installed() -> bool {
    let Ok(d) = dir() else { return false };
    let marker_ok = fs::read_to_string(d.join(MARKER)).is_ok_and(|s| s.trim() == EXE_SHA256);
    marker_ok && crate::sidecar::download::installed(&d.join("ffmpeg.exe"), EXE_SIZE)
}

// ---- 安装状态 ---------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallState {
    NotInstalled,
    Downloading { received: u64, total: u64 },
    Verifying,
    Installed,
    Error(String),
}

impl InstallState {
    pub fn label(&self) -> String {
        match self {
            Self::NotInstalled => "未安装".into(),
            Self::Downloading { received, total } => {
                let pct = crate::net::progress_percent(*received, Some(*total)).unwrap_or(0);
                format!(
                    "下载中 {pct}%（{:.1} / {:.1} MB）",
                    *received as f64 / 1e6,
                    *total as f64 / 1e6
                )
            }
            Self::Verifying => "解压校验中…".into(),
            Self::Installed => format!("已安装（FFmpeg {VERSION}）"),
            Self::Error(e) => format!("错误：{e}"),
        }
    }

    pub fn busy(&self) -> bool {
        matches!(self, Self::Downloading { .. } | Self::Verifying)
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

/// 已安装检查缓存 2 秒：设置页 / 控制条每次重绘都会问。
static INSTALLED_CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

fn installed_cached() -> bool {
    let mut g = INSTALLED_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, ok)) = *g {
        if at.elapsed() < Duration::from_secs(2) {
            return ok;
        }
    }
    let ok = installed();
    *g = Some((Instant::now(), ok));
    ok
}

fn invalidate_installed_cache() {
    *INSTALLED_CACHE.lock().unwrap_or_else(|p| p.into_inner()) = None;
}

pub fn status() -> InstallState {
    let (running, state) = with_job(|j| (j.running, j.state.clone()));
    if let Some(state) = state {
        if running || matches!(state, InstallState::Error(_)) {
            return state;
        }
    }
    if installed_cached() {
        InstallState::Installed
    } else {
        InstallState::NotInstalled
    }
}

pub fn installing() -> bool {
    with_job(|j| j.running)
}

/// 后台下载并安装；已经在下就什么也不做。
pub fn start_install() {
    let cancel = with_job(|j| {
        if j.running {
            return None;
        }
        j.running = true;
        j.cancel = Arc::new(AtomicBool::new(false));
        j.state = Some(InstallState::Downloading {
            received: 0,
            total: PREFIX.size,
        });
        Some(j.cancel.clone())
    });
    let Some(cancel) = cancel else { return };
    let spawned = std::thread::Builder::new()
        .name("ffmpeg-install".into())
        .spawn(move || {
            let result = install(&cancel);
            if let Err(e) = &result {
                crate::perf::log_app(&format!("record: ffmpeg install failed: {e}"));
            }
            invalidate_installed_cache();
            with_job(|j| {
                j.running = false;
                j.state = match result {
                    Ok(()) => None,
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

fn install(cancel: &AtomicBool) -> Result<(), String> {
    let root = runtime_root()?;
    fs::create_dir_all(&root).map_err(|e| format!("无法创建 {}：{e}", root.display()))?;
    let head = root.join(PREFIX.file_name);
    let full = root.join(FULL_ZIP.file_name);
    // 先试只下开头一段；对方不支持 Range 才下整包。
    let first = fetch::fetch(&PREFIX, &head, HOSTS, cancel, &mut |p| {
        set_state(InstallState::Downloading {
            received: p.received,
            total: PREFIX.size,
        })
    });
    let zip_path = match first {
        Ok(()) => head.clone(),
        Err(e) if e == fetch::PREFIX_UNSUPPORTED => {
            crate::perf::log_app("record: server ignored Range, downloading the full zip");
            let _ = fs::remove_file(crate::sidecar::download::part_path(&head));
            fetch::fetch(&FULL_ZIP, &full, HOSTS, cancel, &mut |p| {
                set_state(InstallState::Downloading {
                    received: p.received,
                    total: FULL_ZIP.size,
                })
            })?;
            full.clone()
        }
        Err(e) => return Err(e),
    };
    set_state(InstallState::Verifying);
    let target = dir()?;
    let tmp = target.with_extension("tmp");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("无法创建 {}：{e}", tmp.display()))?;
    let result = zip::stream_entry(&zip_path, EXE_ENTRY, &tmp.join("ffmpeg.exe"))
        .and_then(|()| {
            fs::write(tmp.join(MARKER), EXE_SHA256).map_err(|e| format!("写入组件标记失败：{e}"))
        })
        .and_then(|()| {
            let _ = fs::remove_dir_all(&target);
            fs::rename(&tmp, &target).map_err(|e| format!("安装录屏组件失败：{e}"))
        });
    // 不论成败，压缩包都不留（坏包重下也要从头来）。
    let _ = fs::remove_file(&zip_path);
    if result.is_err() {
        let _ = fs::remove_dir_all(&tmp);
    }
    result?;
    // 换了 exe（目录整个重建），旧的编码器探测结果作废。
    *PROBE.lock().unwrap_or_else(|p| p.into_inner()) = None;
    crate::perf::log_app(&format!("record: ffmpeg {VERSION} installed"));
    Ok(())
}

// ---- 运行 FFmpeg（探测、拼接）------------------------------------------------

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 跑一条短命令（探测 / concat / remux），收集 stderr；超时就结束进程。
pub fn run(args: &[String], timeout: Duration) -> Result<(bool, String, String), String> {
    let exe = exe_path()?;
    let mut child = Command::new(&exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("无法启动 FFmpeg：{e}"))?;
    crate::sidecar::job::assign(&child, "record");
    // 两个管道各开一个线程读，避免对方写满管道后卡住。
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_t = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = out_pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let err_t = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
            Err(e) => return Err(format!("等待 FFmpeg 失败：{e}")),
        }
    };
    let out = out_t.join().unwrap_or_default();
    let err = err_t.join().unwrap_or_default();
    match status {
        Some(s) => Ok((s.success(), out, err)),
        None => Err("FFmpeg 超时未结束，已中止".into()),
    }
}

/// stderr 的最后一行非空内容，放进中文提示里。
pub fn last_line(stderr: &str) -> String {
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect()
}

// ---- 编码器探测 --------------------------------------------------------------

/// 探测结果：可用的编码器（按优先顺序）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub working: Vec<Encoder>,
}

impl Probe {
    pub fn best(&self) -> Option<Encoder> {
        self.working.first().copied()
    }
}

static PROBE: Mutex<Option<Probe>> = Mutex::new(None);
static PROBING: AtomicBool = AtomicBool::new(false);

/// 内存里已有的探测结果（设置页显示用，不触发探测）。
pub fn cached_probe() -> Option<Probe> {
    if let Some(p) = PROBE.lock().unwrap_or_else(|p| p.into_inner()).clone() {
        return Some(p);
    }
    let p = load_cache(&gpu_key())?;
    *PROBE.lock().unwrap_or_else(|p| p.into_inner()) = Some(p.clone());
    Some(p)
}

pub fn probing() -> bool {
    PROBING.load(Ordering::Relaxed)
}

/// 「重新检测」：丢掉缓存，后台重测。
pub fn reprobe_async() {
    *PROBE.lock().unwrap_or_else(|p| p.into_inner()) = None;
    if let Ok(d) = dir() {
        let _ = fs::remove_file(d.join(ENCODER_CACHE));
    }
    if PROBING.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("ffmpeg-probe".into())
        .spawn(|| {
            let _ = probe_now();
            PROBING.store(false, Ordering::SeqCst);
        });
}

/// 阻塞探测（录屏开始前在后台线程调用）。有缓存就直接用。
pub fn probe_blocking() -> Result<Probe, String> {
    if let Some(p) = cached_probe() {
        return Ok(p);
    }
    PROBING.store(true, Ordering::SeqCst);
    let r = probe_now();
    PROBING.store(false, Ordering::SeqCst);
    r
}

fn probe_now() -> Result<Probe, String> {
    let (ok, list, err) = run(
        &["-hide_banner".into(), "-encoders".into()],
        Duration::from_secs(10),
    )?;
    if !ok {
        return Err(format!("FFmpeg 无法运行：{}", last_line(&err)));
    }
    let candidates = cmdline::parse_encoders(&list);
    let mut working = Vec::new();
    for enc in candidates {
        let started = Instant::now();
        let ok = matches!(
            run(&cmdline::probe_args(enc), Duration::from_secs(15)),
            Ok((true, _, _))
        );
        crate::perf::log_app(&format!(
            "record: probe {} -> {} ({} ms)",
            enc.ffmpeg_name(),
            if ok { "ok" } else { "unavailable" },
            started.elapsed().as_millis()
        ));
        if ok {
            working.push(enc);
        }
    }
    let probe = Probe { working };
    save_cache(&gpu_key(), &probe);
    *PROBE.lock().unwrap_or_else(|p| p.into_inner()) = Some(probe.clone());
    Ok(probe)
}

/// 按设置挑编码器：手动指定且可用就用它，否则按探测顺序第一个。
pub fn choose(probe: &Probe, setting: &str) -> Option<Encoder> {
    if let Some(e) = Encoder::from_key(setting) {
        if probe.working.contains(&e) {
            return Some(e);
        }
    }
    probe.best()
}

/// 缓存键：显卡（厂商 / 设备 / LUID / 驱动版本）+ FFmpeg 版本。换卡、换驱动就重测。
fn gpu_key() -> String {
    use windows::core::Interface;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1};
    let mut parts = vec![format!("ffmpeg-{VERSION}")];
    // SAFETY: plain DXGI enumeration on a factory this function owns; every returned
    // COM object is reference-counted by the windows crate and released on drop.
    unsafe {
        if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
            let mut i = 0;
            while let Ok(adapter) = factory.EnumAdapters1(i) {
                i += 1;
                let Ok(desc) = adapter.GetDesc1() else {
                    continue;
                };
                let driver = adapter
                    .CheckInterfaceSupport(&IDXGIDevice::IID)
                    .map(|v| v as u64)
                    .unwrap_or(0);
                parts.push(format!(
                    "{:04x}:{:04x}:{:08x}{:08x}:{driver:x}",
                    desc.VendorId,
                    desc.DeviceId,
                    desc.AdapterLuid.HighPart as u32,
                    desc.AdapterLuid.LowPart
                ));
            }
        }
    }
    parts.join("|")
}

fn load_cache(key: &str) -> Option<Probe> {
    let text = fs::read_to_string(dir().ok()?.join(ENCODER_CACHE)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    if v.get("key")?.as_str()? != key {
        return None;
    }
    let working = v
        .get("working")?
        .as_array()?
        .iter()
        .filter_map(|e| Encoder::from_key(e.as_str()?))
        .collect();
    Some(Probe { working })
}

fn save_cache(key: &str, probe: &Probe) {
    let Ok(d) = dir() else { return };
    let v = serde_json::json!({
        "key": key,
        "working": probe.working.iter().map(|e| e.key()).collect::<Vec<_>>(),
    });
    let _ = fs::write(d.join(ENCODER_CACHE), v.to_string());
}

/// 设置页「编码器」行的说明文字。
pub fn probe_label(p: Option<&Probe>) -> String {
    match p {
        None if probing() => "检测中…".into(),
        None => "尚未检测（首次录屏时自动检测）".into(),
        Some(p) if p.working.is_empty() => "没有可用的编码器".into(),
        Some(p) => {
            let names: Vec<&str> = p.working.iter().map(|e| e.label()).collect();
            format!("可用：{}", names.join("、"))
        }
    }
}

/// 临时分段的根目录：`%LOCALAPPDATA%\FastPin\record-tmp`。
pub fn temp_root() -> Result<PathBuf, String> {
    std::env::var_os("LOCALAPPDATA")
        .map(|r| PathBuf::from(r).join("FastPin").join("record-tmp"))
        .ok_or_else(|| "找不到 %LOCALAPPDATA%".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_profile_is_consistent() {
        assert_eq!(PREFIX.urls, FULL_ZIP.urls);
        const { assert!(PREFIX.range_prefix && !FULL_ZIP.range_prefix) };
        const { assert!(PREFIX.size < FULL_ZIP.size) };
        // 前缀必须盖住 exe 的本地头（120 + 30 + 名字长度）和压缩数据（38,917,468）。
        let header = 120 + 30 + EXE_ENTRY.entry.len() as u64;
        assert!(PREFIX.size >= header + 38_917_468, "{header}");
        for f in [&PREFIX, &FULL_ZIP] {
            assert_eq!(f.sha256.len(), 64);
            assert!(f.urls.iter().all(|u| u.starts_with("https://github.com/")));
        }
        assert_eq!(EXE_SHA256.len(), 64);
        assert!(HOSTS.allows("release-assets.githubusercontent.com"));
        assert!(!HOSTS.allows("huggingface.co"));
    }

    #[test]
    fn choose_respects_override_only_when_working() {
        let p = Probe {
            working: vec![Encoder::Amf, Encoder::X264],
        };
        assert_eq!(choose(&p, "auto"), Some(Encoder::Amf));
        assert_eq!(choose(&p, "x264"), Some(Encoder::X264));
        // 手动指定的不可用：退回自动。
        assert_eq!(choose(&p, "nvenc"), Some(Encoder::Amf));
        assert_eq!(choose(&Probe { working: vec![] }, "auto"), None);
    }

    #[test]
    fn labels() {
        assert_eq!(InstallState::NotInstalled.label(), "未安装");
        assert_eq!(
            InstallState::Downloading {
                received: 19_458_830,
                total: 38_917_660
            }
            .label(),
            "下载中 50%（19.5 / 38.9 MB）"
        );
        assert!(InstallState::Verifying.busy());
        assert_eq!(last_line("a\n  boom  \n\n"), "boom");
        assert_eq!(
            probe_label(Some(&Probe {
                working: vec![Encoder::Nvenc, Encoder::X264]
            })),
            "可用：NVIDIA NVENC、x264 软件编码"
        );
    }
}
