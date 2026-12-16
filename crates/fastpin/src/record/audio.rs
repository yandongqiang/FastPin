//! 录音：WASAPI 系统声音（loopback）+ 麦克风 → [`Mixer`] → 写进 FFmpeg 的音频管道。
//!
//! - 两路都用共享模式 + `AUTOCONVERTPCM | SRC_DEFAULT_QUALITY`，让系统直接给
//!   48 kHz 立体声 f32，FastPin 不做重采样。
//! - 每 10 ms 取一次包；loopback 没声音时没有包，靠混音器按真实时间补静音。
//! - 麦克风只在打开开关时才打开设备（避免系统托盘一直显示「麦克风使用中」）；
//!   录制中切换：打开时按需打开设备，关闭时那一路照常消费但不计入混音。
//! - 写管道在单独的线程里：FFmpeg 卡住时采集线程不被拖住，缓冲满了就丢块并记日志。
//! - 时间线起点：写线程先写 2 倍管道容量的静音，这次写能返回说明 FFmpeg 已经开始读
//!   管道，此刻作为本段音频的 0 点（误差约 20 ms）。
//!
//! 本模块不碰任何 D3D / gpui 对象。

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient,
    IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eCapture, eConsole,
    eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};

use super::mixer::{self, Mixer};
use super::process::{AUDIO_PIPE_BYTES, AudioPipe};

const SYS: usize = 0;
const MIC: usize = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
/// 共享模式缓冲 200 ms（100 ns 单位）。
const BUFFER_HNS: i64 = 2_000_000;
const TICK: Duration = Duration::from_millis(10);
const REOPEN_EVERY: Duration = Duration::from_secs(1);

struct Segment {
    tx: SyncSender<Vec<u8>>,
    started: Arc<OnceLock<Instant>>,
    cancel: Arc<AtomicBool>,
    done: Receiver<()>,
}

struct Ctl {
    quit: AtomicBool,
    want: [AtomicBool; 2],
    open: [AtomicBool; 2],
    segment: Mutex<Option<Segment>>,
}

pub struct AudioEngine {
    ctl: Arc<Ctl>,
    thread: Option<JoinHandle<()>>,
}

impl AudioEngine {
    pub fn start(system: bool, microphone: bool) -> Self {
        let ctl = Arc::new(Ctl {
            quit: AtomicBool::new(false),
            want: [AtomicBool::new(system), AtomicBool::new(microphone)],
            open: [AtomicBool::new(false), AtomicBool::new(false)],
            segment: Mutex::new(None),
        });
        let c = ctl.clone();
        let thread = std::thread::Builder::new()
            .name("rec-audio".into())
            .spawn(move || capture_thread(&c))
            .ok();
        if thread.is_none() {
            crate::perf::log_app("record: audio thread failed to start");
        }
        Self { ctl, thread }
    }

    pub fn set_sources(&self, system: bool, microphone: bool) {
        self.ctl.want[SYS].store(system, Ordering::Relaxed);
        self.ctl.want[MIC].store(microphone, Ordering::Relaxed);
    }

    /// 新的一段：把命名管道写端交给写线程。
    pub fn begin_segment(&self, pipe: AudioPipe) {
        let (tx, rx) = sync_channel::<Vec<u8>>(400);
        let started = Arc::new(OnceLock::new());
        let cancel = Arc::new(AtomicBool::new(false));
        let (done_tx, done) = sync_channel::<()>(1);
        let s = started.clone();
        let c = cancel.clone();
        let spawned = std::thread::Builder::new()
            .name("rec-audio-pipe".into())
            .spawn(move || {
                if let Some(mut pipe) = pipe.connect(&c) {
                    let prime = vec![0u8; AUDIO_PIPE_BYTES as usize * 2];
                    if pipe.write_all(&prime).is_ok() {
                        let _ = s.set(Instant::now());
                        while let Ok(chunk) = rx.recv() {
                            if pipe.write_all(&chunk).is_err() {
                                break;
                            }
                        }
                    }
                    // 先丢掉 `pipe` 关闭写端，FFmpeg 才能读到 EOF；再通知 end_segment。
                    drop(pipe);
                }
                let _ = done_tx.try_send(());
            });
        if spawned.is_err() {
            crate::perf::log_app("record: audio pipe thread failed to start");
            return;
        }
        *self.ctl.segment.lock().unwrap_or_else(|e| e.into_inner()) = Some(Segment {
            tx,
            started,
            cancel,
            done,
        });
    }

    /// 结束本段：写线程写完积压后关闭管道，最多等 300ms 让它真正关掉写端。
    pub fn end_segment(&self) {
        let seg = self
            .ctl
            .segment
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some(Segment {
            tx, cancel, done, ..
        }) = seg
        else {
            return;
        };
        // 还没连上时让 connect 的轮询尽快放弃。
        cancel.store(true, Ordering::Relaxed);
        drop(tx);
        // 等写端关闭（FFmpeg 读到 EOF 才会立刻处理停止/收尾）；写线程卡在
        // WriteFile 时不能无限等，超时后照常继续。
        let _ = done.recv_timeout(Duration::from_millis(300));
    }

    fn shutdown(&mut self) {
        self.end_segment();
        self.ctl.quit.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Capture {
    _client: IAudioClient,
    capture: IAudioCaptureClient,
}

fn open(loopback: bool) -> windows::core::Result<Capture> {
    let fmt = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: mixer::CHANNELS as u16,
        nSamplesPerSec: mixer::RATE,
        nAvgBytesPerSec: mixer::RATE * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if loopback {
        flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
    }
    // SAFETY: COM is initialised (MTA) on this thread by `capture_thread`; `fmt` is a
    // fully initialised local that outlives Initialize; every interface is an owned
    // reference-counted COM pointer released on drop.
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev =
            en.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eConsole)?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_HNS, 0, &fmt, None)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        Ok(Capture {
            _client: client,
            capture,
        })
    }
}

/// 把这一路所有就绪的包倒进混音器。设备失效（拔掉、默认设备切换）时返回错误。
fn drain(c: &Capture, mixer: &mut Mixer, src: usize) -> windows::core::Result<()> {
    // SAFETY: `c.capture` is a started capture client owned by this thread. GetBuffer's
    // out-pointers are locals; `data` is valid for `frames * 8` bytes (the 32-bit
    // stereo format requested in `open`) until the matching ReleaseBuffer.
    unsafe {
        loop {
            let packet = c.capture.GetNextPacketSize()?;
            if packet == 0 {
                return Ok(());
            }
            let mut data: *mut u8 = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            c.capture
                .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                mixer.push_silence(src, frames as usize);
            } else {
                let bytes = std::slice::from_raw_parts(data, frames as usize * 8);
                mixer.push(src, &mixer::f32_from_le_bytes(bytes));
            }
            c.capture.ReleaseBuffer(frames)?;
        }
    }
}

fn capture_thread(ctl: &Ctl) {
    // SAFETY: initialises COM for this thread only; balanced by CoUninitialize below,
    // after every COM object created on this thread has been dropped.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    {
        let mut caps: [Option<Capture>; 2] = [None, None];
        let mut last_try = [None::<Instant>; 2];
        let mut mixer = Mixer::new(2);
        // 当前段（按 `started` 的地址区分）及其 0 点。
        let mut t0: Option<(usize, Instant)> = None;
        let mut dropped_chunks = 0u64;
        while !ctl.quit.load(Ordering::SeqCst) {
            for src in [SYS, MIC] {
                let want = ctl.want[src].load(Ordering::Relaxed);
                mixer.set_muted(src, !want);
                if want
                    && caps[src].is_none()
                    && last_try[src].is_none_or(|t: Instant| t.elapsed() >= REOPEN_EVERY)
                {
                    last_try[src] = Some(Instant::now());
                    match open(src == SYS) {
                        Ok(c) => caps[src] = Some(c),
                        Err(e) => crate::perf::log_app(&format!(
                            "record: open {} failed: {e}",
                            if src == SYS { "loopback" } else { "microphone" }
                        )),
                    }
                }
                // 麦克风关掉就释放设备；系统声音保留（不涉及隐私指示）。
                if !want && src == MIC {
                    caps[src] = None;
                }
                if let Some(c) = &caps[src]
                    && let Err(e) = drain(c, &mut mixer, src)
                {
                    crate::perf::log_app(&format!("record: audio device lost: {e}"));
                    caps[src] = None;
                }
                ctl.open[src].store(caps[src].is_some(), Ordering::Relaxed);
            }
            let seg = ctl.segment.lock().unwrap_or_else(|e| e.into_inner());
            match seg.as_ref().and_then(|s| s.started.get().map(|t| (s, *t))) {
                Some((s, started)) => {
                    let id = Arc::as_ptr(&s.started) as usize;
                    if t0.is_none_or(|(cur, _)| cur != id) {
                        mixer.reset();
                        t0 = Some((id, started));
                    }
                    let start = started;
                    let elapsed = start.elapsed();
                    let frames = (elapsed.as_micros() * mixer::RATE as u128 / 1_000_000) as u64;
                    let mut out = Vec::new();
                    if mixer.pull(frames, &mut out) > 0 {
                        match s.tx.try_send(mixer::i16_to_le_bytes(&out)) {
                            Ok(()) => {}
                            Err(TrySendError::Full(_)) => {
                                dropped_chunks += 1;
                                if dropped_chunks == 1 || dropped_chunks.is_multiple_of(100) {
                                    crate::perf::log_app(&format!(
                                        "record: audio pipe full, dropped {dropped_chunks} chunks"
                                    ));
                                }
                            }
                            Err(TrySendError::Disconnected(_)) => {}
                        }
                    }
                }
                None => {
                    // 暂停中 / FFmpeg 还没开始读：丢掉采到的数据，下段从 0 开始。
                    t0 = None;
                    mixer.reset();
                }
            }
            drop(seg);
            std::thread::sleep(TICK);
        }
        for src in [SYS, MIC] {
            ctl.open[src].store(false, Ordering::Relaxed);
        }
    }
    if com {
        // SAFETY: balances the successful CoInitializeEx above on the same thread.
        unsafe { CoUninitialize() };
    }
}
