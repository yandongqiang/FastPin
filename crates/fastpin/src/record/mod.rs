//! 屏幕录制（P1）：区域 / 窗口 / 全屏，单显示器，导出 MP4（H.264 + AAC）、
//! GIF 或动画 WebP。
//!
//! 架构（详见 `FastPin-录屏功能-方案.md`）：
//!
//! ```text
//! UI 线程（gpui）                 rec-session 线程                     ffmpeg.exe（Job 托管）
//! 选区 / 热键 / 托盘 ── start ──▶ 状态机、拼命令行、分段、拼接 ──▶ gfxcapture → 编码 → MKV 分段
//! 控制条（每 200 ms 读快照）◀──  快照                          ◀── -progress（stdout）
//!                                 rec-audio：WASAPI → 混音 ───────▶ handle: 管道（s16le）
//! ```
//!
//! - FastPin 进程里没有任何视频帧或 D3D 调用；gpui 只在 UI 线程上用（控制条、录制框）。
//! - 同一时间只有一个会话。状态：准备（下载 / 探测）→ 倒计时 → 录制 ⇄ 暂停 → 保存 →
//!   完成 / 失败 / 已取消。
//! - 暂停 = 当前段发 `q` 收尾；继续 = 同样的参数起新进程写下一段；停止时
//!   concat / remux 成 MP4（`segments.rs`）。

pub mod audio;
pub mod clock;
pub mod cmdline;
pub mod ffmpeg;
pub mod mixer;
mod process;
pub mod segments;
mod ui;

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use gpui::App;

use crate::config::RecordFormat;
use clock::Clock;
use cmdline::{Encoder, Grabber, PxRect, Quality, Source, VideoPlan};

/// 录屏需要的最低系统：Win10 2004（build 19041），`WDA_EXCLUDEFROMCAPTURE` 从这里开始。
pub const MIN_BUILD: u32 = 19041;
/// 一段 FFmpeg 起来后多久还没出第一帧就算失败，换下一种方案。
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(8);
/// 发 `q` 后等多久。
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// 开始前保存目录剩余空间低于这个值就提示。
const LOW_DISK_BYTES: u64 = 1 << 30;

/// 从入口传进来的录制目标（物理像素，虚拟桌面坐标）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// 选区（可能就是整块显示器）。
    Region(PxRect),
    /// 某个顶层窗口；`rect` 用来放控制条和录制框。
    Window { hwnd: isize, rect: PxRect },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    /// 还没装 FFmpeg：控制条上提示下载。
    NeedDownload(Option<String>),
    Downloading,
    /// 探测编码器。
    Preparing,
    Countdown {
        until: Instant,
    },
    /// FFmpeg 启动中（开始 / 继续）。
    Starting,
    Recording,
    Paused,
    Finalizing,
    Done {
        path: PathBuf,
        duration: Duration,
        size: u64,
    },
    Failed(String),
    Cancelled,
}

impl Phase {
    pub fn terminal(&self) -> bool {
        matches!(self, Self::Done { .. } | Self::Failed(_) | Self::Cancelled)
    }
}

/// 控制条要显示的一切。
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub phase: Phase,
    pub elapsed: Duration,
    pub system_audio: bool,
    pub microphone: bool,
    /// 这次录制有没有音轨（开始时两路都关就没有，录制中无法再加）。
    pub has_audio: bool,
    pub encoder: Option<Encoder>,
    pub warning: Option<String>,
    pub area: PxRect,
    /// 本次会话开始时的导出格式（停止后同步 / 转码用）。
    pub format: RecordFormat,
}

enum Cmd {
    Download,
    Pause,
    Resume,
    Stop,
    Discard,
    Cancel,
    Audio { system: bool, microphone: bool },
}

struct Shared {
    snap: Snapshot,
    clock: Clock,
    tx: Sender<Cmd>,
}

static SESSION: Mutex<Option<Shared>> = Mutex::new(None);

fn with_session<T>(f: impl FnOnce(&mut Shared) -> T) -> Option<T> {
    let mut g = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    g.as_mut().map(f)
}

fn set_phase(phase: Phase) {
    with_session(|s| {
        let now = Instant::now();
        match phase {
            Phase::Recording => s.clock.start(now),
            _ => s.clock.pause(now),
        }
        s.snap.phase = phase;
    });
}

fn set_warning(w: Option<String>) {
    with_session(|s| s.snap.warning = w);
}

/// 控制条 / 托盘读的快照；没有会话时为 `None`。
pub fn snapshot() -> Option<Snapshot> {
    with_session(|s| {
        let mut snap = s.snap.clone();
        snap.elapsed = s.clock.elapsed(Instant::now());
        snap
    })
}

/// 有一个还没结束的会话（含倒计时、下载、保存中）。
pub fn active() -> bool {
    snapshot().is_some_and(|s| !s.phase.terminal())
}

fn send(cmd: Cmd) {
    with_session(|s| {
        let _ = s.tx.send(cmd);
    });
}

pub fn download() {
    send(Cmd::Download);
}
pub fn pause() {
    send(Cmd::Pause);
}
pub fn resume() {
    send(Cmd::Resume);
}
pub fn stop() {
    send(Cmd::Stop);
}
pub fn discard() {
    send(Cmd::Discard);
}
pub fn cancel() {
    send(Cmd::Cancel);
}

pub fn set_audio(system: bool, microphone: bool) {
    with_session(|s| {
        s.snap.system_audio = system;
        s.snap.microphone = microphone;
        let _ = s.tx.send(Cmd::Audio { system, microphone });
    });
}

/// 热键 / 托盘的「停止」：录制中就停止并保存，准备 / 倒计时中就取消。
pub fn stop_or_cancel() {
    match snapshot().map(|s| s.phase) {
        Some(Phase::Recording | Phase::Paused | Phase::Starting) => stop(),
        Some(p) if !p.terminal() => cancel(),
        _ => {}
    }
}

/// 结果卡片关掉后清掉会话。
pub(crate) fn clear_if_terminal() {
    let mut g = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().is_some_and(|s| s.snap.phase.terminal()) {
        *g = None;
    }
}

/// 退出程序前调用：正在录就停止并保存，最多等 `timeout`。保存来不及的话分段留在
/// 临时目录，不会丢（恢复在 P2）。
pub fn shutdown_blocking(timeout: Duration) {
    if !active() {
        return;
    }
    stop_or_cancel();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline && active() {
        std::thread::sleep(Duration::from_millis(50));
    }
    if active() {
        crate::perf::log_app("record: exit while still finalizing; segments kept in record-tmp");
    }
}

// ---- 开始 --------------------------------------------------------------------

/// Windows build 号（注册表 `CurrentBuildNumber`，不受兼容清单影响）。
fn os_build() -> Option<u32> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::w;
    let mut buf = [0u16; 32];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: `buf` / `len` are locals describing a writable buffer of `len` bytes;
    // RegGetValueW writes at most that many bytes and updates `len`.
    let ok = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    }
    .is_ok();
    if !ok {
        return None;
    }
    let n = (len as usize / 2).min(buf.len());
    String::from_utf16_lossy(&buf[..n])
        .trim_end_matches('\0')
        .trim()
        .parse()
        .ok()
}

/// 系统是否满足录屏要求；不满足时返回给用户看的原因。
pub fn os_supported() -> Result<(), String> {
    match os_build() {
        Some(b) if b < MIN_BUILD => Err(format!(
            "录屏需要 Windows 10 2004（版本 19041）或更新的系统，当前是 {b}。"
        )),
        _ => Ok(()),
    }
}

/// DXGI 输出序号（ddagrab 用默认显卡的输出编号）。
fn dxgi_output_index(hmonitor: windows::Win32::Graphics::Gdi::HMONITOR) -> Option<u32> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    // SAFETY: plain DXGI enumeration on a factory this function owns; COM objects are
    // released on drop. Only adapter 0 is considered because that is the device ddagrab
    // creates by default.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let adapter = factory.EnumAdapters1(0).ok()?;
        let mut i = 0;
        while let Ok(output) = adapter.EnumOutputs(i) {
            if output.GetDesc().is_ok_and(|d| d.Monitor == hmonitor) {
                return Some(i);
            }
            i += 1;
        }
    }
    None
}

/// 把入口给的目标换成 FFmpeg 的录制源。
fn resolve(target: Target) -> Result<(Source, PxRect), String> {
    match target {
        Target::Window { hwnd, rect } => {
            let size = (rect.w.max(2) as u32, rect.h.max(2) as u32);
            Ok((
                Source::Window {
                    hwnd: hwnd as usize as u64,
                    size,
                },
                rect,
            ))
        }
        Target::Region(sel) => {
            let monitors = crate::capture::enumerate_monitors()
                .map_err(|e| format!("无法获取显示器信息：{e}"))?;
            let rects: Vec<PxRect> = monitors
                .iter()
                .map(|m| PxRect {
                    x: m.x,
                    y: m.y,
                    w: m.w,
                    h: m.h,
                })
                .collect();
            let i = cmdline::pick_monitor(&rects, sel).ok_or("选区不在任何显示器上")?;
            let area = cmdline::monitor_area(rects[i], sel).ok_or(format!(
                "录制区域太小（至少 {0}×{0} 像素）",
                cmdline::MIN_EDGE
            ))?;
            let m = &monitors[i];
            Ok((
                Source::Monitor {
                    hmonitor: m.handle.0 as usize as u64,
                    area,
                    output_idx: dxgi_output_index(m.handle),
                },
                area.area,
            ))
        }
    }
}

/// 开始一次录制（UI 线程）。已有会话在进行时什么也不做。
pub fn start(cx: &mut App, target: Target) {
    if active() {
        return;
    }
    // 上一次的结果卡片还开着：关掉，开始新的。
    ui::close(cx);
    clear_if_terminal();
    let cfg = crate::config::get().record;
    let (tx, rx) = channel();
    let area = match target {
        Target::Region(r) => r,
        Target::Window { rect, .. } => rect,
    };
    let has_audio = cfg.system_audio || cfg.microphone;
    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(Shared {
        snap: Snapshot {
            phase: Phase::Preparing,
            elapsed: Duration::ZERO,
            system_audio: cfg.system_audio,
            microphone: cfg.microphone,
            has_audio,
            encoder: None,
            warning: None,
            area,
            format: cfg.format_choice(),
        },
        clock: Clock::default(),
        tx,
    });
    let resolved = os_supported().and_then(|()| resolve(target));
    let (source, area) = match resolved {
        Ok(v) => v,
        Err(e) => {
            set_phase(Phase::Failed(e));
            ui::open(cx, area, false);
            return;
        }
    };
    with_session(|s| s.snap.area = area);
    ui::open(cx, area, cfg.show_frame);
    let spawned = std::thread::Builder::new()
        .name("rec-session".into())
        .spawn(move || {
            let outcome = run_session(&rx, source, &cfg);
            crate::perf::log_app(&format!("record: session ended: {outcome:?}"));
            set_phase(outcome);
        });
    if spawned.is_err() {
        set_phase(Phase::Failed("无法启动录屏线程".into()));
    }
}

// ---- 会话线程 ----------------------------------------------------------------

/// 等组件下载好；用户取消返回 `Err(Cancelled)`。
fn ensure_ffmpeg(rx: &Receiver<Cmd>) -> Result<(), Phase> {
    if ffmpeg::installed() {
        return Ok(());
    }
    let mut last_error = None;
    loop {
        if ffmpeg::installing() {
            set_phase(Phase::Downloading);
        } else {
            set_phase(Phase::NeedDownload(last_error.clone()));
            match rx.recv() {
                Ok(Cmd::Download) => {
                    ffmpeg::clear_error();
                    ffmpeg::start_install();
                    set_phase(Phase::Downloading);
                }
                Ok(Cmd::Cancel | Cmd::Discard | Cmd::Stop) | Err(_) => {
                    return Err(Phase::Cancelled);
                }
                Ok(_) => continue,
            }
        }
        // 下载中：取消也取消下载。
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Cmd::Cancel | Cmd::Discard | Cmd::Stop) => {
                    ffmpeg::cancel_install();
                    return Err(Phase::Cancelled);
                }
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(Phase::Cancelled),
            }
            if !ffmpeg::installing() {
                break;
            }
        }
        if ffmpeg::installed() {
            return Ok(());
        }
        last_error = match ffmpeg::status() {
            ffmpeg::InstallState::Error(e) => Some(e),
            _ => None,
        };
    }
}

fn now_stamp() -> (String, String) {
    let now = chrono::Local::now();
    (
        now.format("%Y%m%d").to_string(),
        now.format("%H%M%S").to_string(),
    )
}

fn free_bytes(dir: &std::path::Path) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::HSTRING;
    let mut free = 0u64;
    let p = HSTRING::from(dir.as_os_str());
    // SAFETY: `p` is a NUL-terminated wide string alive for the call; `free` is a local
    // out-parameter.
    unsafe { GetDiskFreeSpaceExW(&p, Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// 依次尝试的方案：选定编码器 + gfxcapture → x264 + gfxcapture → ddagrab（只限显示器）。
fn ladder(source: Source, encoder: Encoder, working: &[Encoder]) -> Vec<(Grabber, Encoder)> {
    let mut v = vec![(Grabber::GfxCapture, encoder)];
    let x264 = working.contains(&Encoder::X264);
    if encoder != Encoder::X264 && x264 {
        v.push((Grabber::GfxCapture, Encoder::X264));
    }
    if let Source::Monitor {
        output_idx: Some(_),
        ..
    } = source
    {
        v.push((Grabber::DdaGrab, encoder));
        if encoder != Encoder::X264 && x264 {
            v.push((Grabber::DdaGrab, Encoder::X264));
        }
    }
    v
}

struct Live {
    rec: process::Recorder,
    segment: PathBuf,
}

/// 起一段；成功（出了第一帧）返回进程。`audio` 有值时把管道写端交给它。
fn start_segment(
    plan: &VideoPlan,
    segment: &std::path::Path,
    audio: Option<&audio::AudioEngine>,
    log: &std::path::Path,
) -> Result<process::Recorder, String> {
    let exe = ffmpeg::exe_path()?;
    let _ = std::fs::remove_file(segment);
    let out = segment.to_string_lossy().into_owned();
    let mut rec = process::spawn(&exe, audio.is_some(), log, |pipe| {
        cmdline::record_args(plan, pipe.map(cmdline::audio_input_args), &out)
    })?;
    if let (Some(engine), Some(pipe)) = (audio, rec.take_audio()) {
        engine.begin_segment(pipe);
    }
    let deadline = Instant::now() + FIRST_FRAME_TIMEOUT;
    loop {
        if rec.progress().progress.frame > 0 {
            return Ok(rec);
        }
        if let Some(code) = rec.exit_code() {
            if let Some(a) = audio {
                a.end_segment();
            }
            return Err(format!(
                "FFmpeg 退出（代码 {code}）：{}",
                log_tail(log).unwrap_or_default()
            ));
        }
        if Instant::now() >= deadline {
            if let Some(a) = audio {
                a.end_segment();
            }
            rec.kill();
            return Err("FFmpeg 启动后没有收到画面".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 日志最后一行有内容的输出（错误提示用）。
fn log_tail(log: &std::path::Path) -> Option<String> {
    let text = std::fs::read(log).ok()?;
    let start = text.len().saturating_sub(4096);
    let tail = String::from_utf8_lossy(&text[start..]).into_owned();
    let line = ffmpeg::last_line(&tail);
    (!line.is_empty() && !line.starts_with("====")).then_some(line)
}

fn log_path() -> PathBuf {
    crate::perf::log_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("ffmpeg-rec.log")
}

fn run_session(rx: &Receiver<Cmd>, source: Source, cfg: &crate::config::Record) -> Phase {
    if let Err(p) = ensure_ffmpeg(rx) {
        return p;
    }
    set_phase(Phase::Preparing);
    let probe = match ffmpeg::probe_blocking() {
        Ok(p) => p,
        Err(e) => return Phase::Failed(e),
    };
    let Some(encoder) = ffmpeg::choose(&probe, &cfg.encoder) else {
        return Phase::Failed(
            "没有可用的视频编码器：显卡编码器和软件编码都无法使用，请在 设置 → 录屏 中点「重新检测」，或查看日志 ffmpeg-rec.log。"
                .into(),
        );
    };
    with_session(|s| s.snap.encoder = Some(encoder));
    if Encoder::from_key(&cfg.encoder).is_some_and(|e| e != encoder) {
        set_warning(Some(format!(
            "设置里指定的编码器不可用，已改用 {}",
            encoder.label()
        )));
    }

    // 保存目录与磁盘空间。
    let out_dir = match crate::config::record_dir() {
        Ok(d) => d,
        Err(e) => return Phase::Failed(format!("无法确定保存位置：{e}")),
    };
    if let Err(e) = std::fs::create_dir_all(crate::config::extended_path(&out_dir)) {
        return Phase::Failed(format!("无法创建保存目录 {}：{e}", out_dir.display()));
    }
    if free_bytes(&out_dir).is_some_and(|b| b < LOW_DISK_BYTES) {
        set_warning(Some("保存目录所在磁盘剩余空间不足 1 GB".into()));
    }

    // 倒计时（期间可取消）。
    let countdown = cfg.countdown_choice();
    if countdown > 0 {
        let until = Instant::now() + Duration::from_secs(countdown as u64);
        set_phase(Phase::Countdown { until });
        while Instant::now() < until {
            let left = until.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left.min(Duration::from_millis(100))) {
                Ok(Cmd::Cancel | Cmd::Discard | Cmd::Stop) => return Phase::Cancelled,
                Ok(Cmd::Audio { system, microphone }) => {
                    with_session(|s| {
                        s.snap.system_audio = system;
                        s.snap.microphone = microphone;
                    });
                }
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Phase::Cancelled,
            }
        }
    }
    set_phase(Phase::Starting);

    let (date, time) = now_stamp();
    let tmp_root = match ffmpeg::temp_root() {
        Ok(r) => r,
        Err(e) => return Phase::Failed(e),
    };
    for left in segments::leftovers(&tmp_root) {
        crate::perf::log_app(&format!(
            "record: leftover segments from an earlier session kept at {}",
            left.display()
        ));
    }
    let mut segs = match segments::Segments::create(
        &tmp_root,
        &segments::session_name(&date, &time, std::process::id()),
    ) {
        Ok(s) => s,
        Err(e) => return Phase::Failed(format!("无法创建临时目录：{e}")),
    };
    let snap = snapshot();
    let (sys_on, mic_on) = snap
        .as_ref()
        .map_or((cfg.system_audio, cfg.microphone), |s| {
            (s.system_audio, s.microphone)
        });
    let has_audio = snap.as_ref().is_some_and(|s| s.has_audio);
    let engine = has_audio.then(|| audio::AudioEngine::start(sys_on, mic_on));
    let log = log_path();

    // 第一段：按方案梯子依次尝试，记下成功的那种，后面的段沿用。
    let mut plan = VideoPlan {
        source,
        grabber: Grabber::GfxCapture,
        fps: cfg.fps_choice(),
        cursor: cfg.show_cursor,
        encoder,
        quality: Quality::from_key(&cfg.quality),
    };
    let first = segs.next();
    let mut live: Option<Live> = None;
    let mut first_error = None;
    for (grabber, enc) in ladder(source, encoder, &probe.working) {
        let candidate = VideoPlan {
            grabber,
            encoder: enc,
            ..plan
        };
        match start_segment(&candidate, &first, engine.as_ref(), &log) {
            Ok(rec) => {
                crate::perf::log_app(&format!(
                    "record: recording with {grabber:?} + {}",
                    enc.ffmpeg_name()
                ));
                if enc != encoder {
                    set_warning(Some(format!(
                        "{} 无法录制，已改用 {}",
                        encoder.label(),
                        enc.label()
                    )));
                    with_session(|s| s.snap.encoder = Some(enc));
                }
                plan = candidate;
                live = Some(Live {
                    rec,
                    segment: first.clone(),
                });
                break;
            }
            Err(e) => {
                crate::perf::log_app(&format!(
                    "record: {grabber:?} + {} failed: {e}",
                    enc.ffmpeg_name()
                ));
                first_error.get_or_insert(e);
            }
        }
    }
    if live.is_none() {
        drop(engine);
        segs.remove();
        return Phase::Failed(format!(
            "无法开始录制：{}。详细信息见日志 ffmpeg-rec.log。",
            first_error.unwrap_or_default()
        ));
    }
    set_phase(Phase::Recording);

    let finish = |segs: &segments::Segments, ended_early: Option<String>| -> Phase {
        set_phase(Phase::Finalizing);
        let format = cfg.format_choice();
        let stem = cfg.expand_name_for(&date, &time, Some(&out_dir));
        let out = segments::unique_output(
            &crate::config::extended_path(&out_dir),
            &stem,
            format.extension(),
        );
        let duration = snapshot().map_or(Duration::ZERO, |s| s.elapsed);
        let result = segs.finalize(&out, format, &mut |args| match ffmpeg::run(
            args,
            Duration::from_secs(600),
        ) {
            Ok((true, _, _)) => Ok(()),
            Ok((false, _, err)) => Err(format!(
                "导出 {} 失败：{}",
                format.name(),
                ffmpeg::last_line(&err)
            )),
            Err(e) => Err(e),
        });
        match result {
            Ok(()) => {
                segs.remove();
                if let Some(w) = ended_early {
                    set_warning(Some(w));
                }
                let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                let path = crate::config::shell_path(&out);
                crate::perf::log_app(&format!("record: saved {}", path.display()));
                Phase::Done {
                    path,
                    duration,
                    size,
                }
            }
            Err(e) => Phase::Failed(format!("{e}。已录制的分段保留在 {}", segs.dir().display())),
        }
    };

    loop {
        let cmd = rx.recv_timeout(Duration::from_millis(250));
        match cmd {
            Ok(Cmd::Audio { system, microphone }) => {
                if let Some(e) = &engine {
                    e.set_sources(system, microphone);
                }
            }
            Ok(Cmd::Pause) => {
                if let Some(l) = live.take() {
                    if let Some(e) = &engine {
                        e.end_segment();
                    }
                    let mut rec = l.rec;
                    set_phase(Phase::Paused);
                    rec.stop(STOP_TIMEOUT);
                }
            }
            Ok(Cmd::Resume) => {
                if live.is_none() {
                    set_phase(Phase::Starting);
                    let seg = segs.next();
                    match start_segment(&plan, &seg, engine.as_ref(), &log) {
                        Ok(rec) => {
                            live = Some(Live { rec, segment: seg });
                            set_phase(Phase::Recording);
                        }
                        Err(e) => {
                            crate::perf::log_app(&format!("record: resume failed: {e}"));
                            drop(engine);
                            return finish(
                                &segs,
                                Some(format!("继续录制失败（{e}），已保存暂停前的部分")),
                            );
                        }
                    }
                }
            }
            Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => {
                // 先切到「保存中」并停表，让控制条立刻响应停止；FFmpeg 收尾和拼接
                // 都在这个阶段里完成，不再让界面停留在录制中继续走表。
                set_phase(Phase::Finalizing);
                if let Some(e) = &engine {
                    e.end_segment();
                }
                if let Some(mut l) = live.take() {
                    l.rec.stop(STOP_TIMEOUT);
                }
                drop(engine);
                return finish(&segs, None);
            }
            Ok(Cmd::Discard | Cmd::Cancel) => {
                if let Some(e) = &engine {
                    e.end_segment();
                }
                if let Some(mut l) = live.take() {
                    l.rec.kill();
                }
                drop(engine);
                segs.remove();
                return Phase::Cancelled;
            }
            Ok(Cmd::Download) | Err(RecvTimeoutError::Timeout) => {}
        }
        // 进程自己结束了：窗口关闭 / 显示器拔掉（gfxcapture 返回 EOF）或出错。
        let ended = live.as_ref().and_then(|l| l.rec.exit_code());
        if let Some(code) = ended {
            if let Some(e) = &engine {
                e.end_segment();
            }
            let seg = live.take().map(|l| l.segment);
            drop(engine);
            let why = if code == 0 {
                "录制目标已关闭，录制提前结束".to_string()
            } else {
                format!(
                    "FFmpeg 意外退出（代码 {code}）：{}",
                    log_tail(&log).unwrap_or_default()
                )
            };
            crate::perf::log_app(&format!("record: segment {seg:?} ended by itself: {why}"));
            return finish(&segs, Some(why));
        }
        // 丢帧提示。
        if let Some(l) = &live {
            let p = l.rec.progress().progress;
            let total = p.frame + p.drop_frames;
            if total > u64::from(plan.fps) * 4 && p.drop_frames * 20 > total {
                set_warning(Some(
                    "电脑跟不上，已有丢帧：可以在设置里降低帧率或画质".into(),
                ));
            }
        }
    }
}

/// 停止后按设置做的事（UI 线程，控制条看到「完成」时调用）。返回是否还要显示结果卡片。
pub(crate) fn after_stop(path: &std::path::Path) -> bool {
    match crate::config::get().record.after_stop.as_str() {
        "openFolder" => {
            reveal(path);
            false
        }
        "copyFile" => {
            copy_file(path);
            true
        }
        _ => true,
    }
}

/// 在资源管理器里选中文件。
pub(crate) fn reveal(path: &std::path::Path) {
    if let Err(e) = crate::settings::system::reveal_file(path) {
        crate::perf::log_app(&format!("record: reveal failed: {e}"));
    }
}

pub(crate) fn copy_file(path: &std::path::Path) -> bool {
    match crate::codec::set_clipboard_files(&[path.to_path_buf()]) {
        Ok(()) => true,
        Err(e) => {
            crate::perf::log_app(&format!("record: copy file failed: {e}"));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladder_orders_fallbacks() {
        let area = cmdline::monitor_area(
            PxRect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
            },
            PxRect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
            },
        )
        .unwrap();
        let mon = Source::Monitor {
            hmonitor: 1,
            area,
            output_idx: Some(0),
        };
        let all = [Encoder::Nvenc, Encoder::X264];
        assert_eq!(
            ladder(mon, Encoder::Nvenc, &all),
            vec![
                (Grabber::GfxCapture, Encoder::Nvenc),
                (Grabber::GfxCapture, Encoder::X264),
                (Grabber::DdaGrab, Encoder::Nvenc),
                (Grabber::DdaGrab, Encoder::X264),
            ]
        );
        let win = Source::Window {
            hwnd: 1,
            size: (800, 600),
        };
        assert_eq!(
            ladder(win, Encoder::X264, &[Encoder::X264]),
            vec![(Grabber::GfxCapture, Encoder::X264)]
        );
        assert!(Phase::Cancelled.terminal());
        assert!(!Phase::Paused.terminal());
    }
}
