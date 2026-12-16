//! 录制用的 FFmpeg 子进程：`CreateProcessW` + 只继承指定的几个句柄。
//!
//! - stdin：控制通道，发 `q` 让 FFmpeg 正常收尾。
//! - stdout：`-progress pipe:1`，后台线程逐行解析成 [`Progress`]。
//! - stderr：直接写进日志目录的 `ffmpeg-rec.log`（追加）。
//! - 音频：命名管道 `\\.\pipe\FastPinAudio-<pid>-<seq>`，FFmpeg 用普通文件协议打开。
//!   不用 `handle:` 协议是因为 FFmpeg 9.1 见到它就会关掉 stdin 交互，停止时 `q` 失效。
//!
//! Rust 的 `Command` 不能限定继承哪些句柄，所以这里直接调 `CreateProcessW`，用
//! `STARTUPINFOEX` + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 只放这三个句柄过去。
//! 进程放进 `KILL_ON_JOB_CLOSE` 的 Job，FastPin 怎么退出都会带走它。

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, GetLastError, HANDLE,
    HANDLE_FLAG_INHERIT, HANDLE_FLAGS, INVALID_HANDLE_VALUE, SetHandleInformation, WAIT_OBJECT_0,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_OUTBOUND};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, CreatePipe, PIPE_NOWAIT, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_WAIT, SetNamedPipeHandleState,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

use super::cmdline::{self, Progress, ProgressParser};

/// 音频管道的缓冲：约 0.33 秒的 48k/2ch/s16。FFmpeg 开始读之前写端会阻塞，
/// 音频时间线从第一次写成功算起（见 `audio.rs`），缓冲越小起点越准。
pub const AUDIO_PIPE_BYTES: u32 = 64 * 1024;

/// 音频命名管道的服务端写端。FFmpeg 作为客户端按名字打开它（`-i \\.\pipe\...`）。
///
/// 之前用匿名管道 + `-handle <N> -i handle:`，但 FFmpeg 9.1 对 `handle:` 输入会禁用
/// stdin 交互，停止时写 `q` 不再生效，只能等超时强杀。命名管道走常规文件协议，
/// `q` 正常有效，停止后 FFmpeg 能立即刷新并退出。
pub struct AudioPipe {
    name: String,
    handle: HANDLE,
}

// SAFETY: `handle` is a named-pipe server handle owned exclusively by this struct,
// a plain kernel object usable from any thread; it is only touched by the writer
// thread after being moved there.
unsafe impl Send for AudioPipe {}

impl Drop for AudioPipe {
    fn drop(&mut self) {
        if !self.handle.is_invalid() && !self.handle.0.is_null() {
            // SAFETY: `handle` is a handle this struct owns and has not closed yet.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

impl AudioPipe {
    /// 等 FFmpeg 连上管道后返回阻塞写的 [`File`]。`cancel` 置位时放弃等待。
    pub fn connect(mut self, cancel: &AtomicBool) -> Option<File> {
        loop {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            // SAFETY: `self.handle` is our named-pipe server handle; no overlapped I/O.
            let connected = unsafe { ConnectNamedPipe(self.handle, None) };
            if connected.is_ok() {
                break;
            }
            // SAFETY: plain thread-local last-error read.
            let err = unsafe { GetLastError() };
            if err == ERROR_PIPE_CONNECTED {
                break;
            }
            if err == ERROR_PIPE_LISTENING || err == ERROR_NO_DATA {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            crate::perf::log_app(&format!(
                "record: audio pipe connect failed: {}",
                std::io::Error::from_raw_os_error(err.0 as i32)
            ));
            return None;
        }
        // 连接阶段用非阻塞模式轮询；写音频前切回阻塞，避免缓冲满时短写忙等。
        let mode = PIPE_READMODE_BYTE | PIPE_WAIT;
        // SAFETY: `self.handle` is our connected pipe handle; `mode` is a valid local
        // out-parameter for the call.
        if let Err(e) = unsafe { SetNamedPipeHandleState(self.handle, Some(&mode), None, None) } {
            crate::perf::log_app(&format!("record: audio pipe set blocking failed: {e}"));
            return None;
        }
        let handle = self.handle;
        self.handle = INVALID_HANDLE_VALUE;
        // SAFETY: the server handle is ours and not closed elsewhere; File owns it now.
        Some(unsafe { File::from_raw_handle(handle.0 as _) })
    }
}

static AUDIO_PIPE_SEQ: AtomicU64 = AtomicU64::new(0);

/// 创建一次录制用的音频命名管道实例（唯一名字，服务端写端）。
fn create_audio_pipe() -> Result<AudioPipe, String> {
    let seq = AUDIO_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!(r"\\.\pipe\FastPinAudio-{}-{seq}", std::process::id());
    let wide_name = wide(&name);
    // SAFETY: `wide_name` is a NUL-terminated UTF-16 local alive for the call; the
    // returned handle is owned by `AudioPipe` and closed on drop.
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide_name.as_ptr()),
            PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT,
            1,
            AUDIO_PIPE_BYTES,
            AUDIO_PIPE_BYTES,
            0,
            None,
        )
    };
    if handle.is_invalid() {
        return Err(format!(
            "创建音频管道失败：{}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(AudioPipe { name, handle })
}

/// 最近一次进度。`updated` 用来判断 FFmpeg 是否卡住。
#[derive(Debug, Clone, Copy)]
pub struct LastProgress {
    pub progress: Progress,
    pub updated: Instant,
    pub blocks: u64,
}

pub struct Recorder {
    process: HANDLE,
    stdin: Option<File>,
    audio: Option<AudioPipe>,
    progress: Arc<Mutex<LastProgress>>,
}

// SAFETY: `process` is a process handle owned exclusively by this struct; handles are
// plain kernel object references usable from any thread, and every use goes through
// `&mut self` or `&self` methods that only call thread-safe Win32 functions.
unsafe impl Send for Recorder {}

/// 一对匿名管道；`child_end` 设为可继承，`our_end` 不可继承。
struct Pipe {
    read: HANDLE,
    write: HANDLE,
}

fn pipe(size: u32, child_reads: bool) -> Result<Pipe, String> {
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: true.into(),
    };
    let mut read = HANDLE::default();
    let mut write = HANDLE::default();
    // SAFETY: both out-pointers are locals; `sa` outlives the call. The handles are
    // owned by the returned `Pipe` and closed by the caller.
    unsafe {
        CreatePipe(&mut read, &mut write, Some(&sa), size)
            .map_err(|e| format!("创建管道失败：{e}"))?;
        // 我们这一端不能被子进程继承，否则子进程退出后读端永远等不到 EOF。
        let ours = if child_reads { write } else { read };
        let _ = SetHandleInformation(ours, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
    }
    Ok(Pipe { read, write })
}

fn close(h: HANDLE) {
    if !h.is_invalid() && !h.0.is_null() {
        // SAFETY: `h` is a handle this module created and has not closed yet.
        unsafe {
            let _ = CloseHandle(h);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 启动一段录制。`build_args` 拿到音频管道名（不录音时为 `None`）返回参数表。
pub fn spawn(
    exe: &Path,
    with_audio: bool,
    log: &Path,
    build_args: impl FnOnce(Option<&str>) -> Option<Vec<String>>,
) -> Result<Recorder, String> {
    let stdin = pipe(0, true)?;
    let stdout = match pipe(0, false) {
        Ok(p) => p,
        Err(e) => {
            close(stdin.read);
            close(stdin.write);
            return Err(e);
        }
    };
    let audio = if with_audio {
        match create_audio_pipe() {
            Ok(p) => Some(p),
            Err(e) => {
                for h in [stdin.read, stdin.write, stdout.read, stdout.write] {
                    close(h);
                }
                return Err(e);
            }
        }
    } else {
        None
    };
    let cleanup_all = || {
        for h in [stdin.read, stdin.write, stdout.read, stdout.write] {
            close(h);
        }
    };
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let log_file = match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
    {
        Ok(f) => f,
        Err(e) => {
            cleanup_all();
            return Err(format!("无法写入日志 {}：{e}", log.display()));
        }
    };
    let err_handle = HANDLE(log_file.as_raw_handle());
    // SAFETY: `err_handle` belongs to `log_file`, alive until after CreateProcessW.
    unsafe {
        let _ = SetHandleInformation(err_handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT);
    }
    let Some(args) = build_args(audio.as_ref().map(|a| a.name.as_str())) else {
        cleanup_all();
        return Err("无法为当前录制目标生成命令行".into());
    };
    let exe_s = exe.to_string_lossy().into_owned();
    let line = cmdline::command_line(&exe_s, &args);
    {
        let mut lf = &log_file;
        let _ = writeln!(
            lf,
            "\n==== {} ====\n{line}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        );
    }
    let inherit: Vec<HANDLE> = vec![stdin.read, stdout.write, err_handle];

    let result = create(
        &exe_s,
        &line,
        &inherit,
        stdin.read,
        stdout.write,
        err_handle,
    );
    // 子进程那一端在父进程里关掉；日志文件句柄随 `log_file` 一起关。
    close(stdin.read);
    close(stdout.write);
    drop(log_file);
    let process = match result {
        Ok(p) => p,
        Err(e) => {
            close(stdin.write);
            close(stdout.read);
            return Err(e);
        }
    };
    crate::sidecar::job::assign_raw(process, "record");

    // SAFETY: each handle is our own end of a pipe created above, not shared with
    // anything else; File takes ownership and closes it on drop.
    let (stdin_f, stdout_f) = unsafe {
        (
            File::from_raw_handle(stdin.write.0 as _),
            File::from_raw_handle(stdout.read.0 as _),
        )
    };
    let progress = Arc::new(Mutex::new(LastProgress {
        progress: Progress::default(),
        updated: Instant::now(),
        blocks: 0,
    }));
    let shared = progress.clone();
    let _ = std::thread::Builder::new()
        .name("rec-progress".into())
        .spawn(move || {
            let mut parser = ProgressParser::default();
            for line in BufReader::new(stdout_f).lines() {
                let Ok(line) = line else { break };
                if let Some(p) = parser.feed(&line) {
                    let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
                    g.progress = p;
                    g.updated = Instant::now();
                    g.blocks += 1;
                }
            }
        });
    Ok(Recorder {
        process,
        stdin: Some(stdin_f),
        audio,
        progress,
    })
}

fn create(
    exe: &str,
    line: &str,
    inherit: &[HANDLE],
    stdin: HANDLE,
    stdout: HANDLE,
    stderr: HANDLE,
) -> Result<HANDLE, String> {
    let app = wide(exe);
    let mut cmd = wide(line);
    // SAFETY: the attribute list is sized by the first (query) call, allocated as a
    // u64 buffer (8-byte aligned) that outlives CreateProcessW, initialised once and
    // deleted exactly once. `inherit` outlives the list (UpdateProcThreadAttribute
    // stores the pointer). `app` / `cmd` are NUL-terminated locals; `cmd` is mutable
    // as CreateProcessW requires. `si` / `pi` are fully initialised locals.
    unsafe {
        let mut size = 0usize;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        let mut buf = vec![0u64; size.div_ceil(8).max(1)];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)
            .map_err(|e| format!("初始化进程属性失败：{e}"))?;
        let updated = UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(inherit.as_ptr().cast()),
            std::mem::size_of_val(inherit),
            None,
            None,
        );
        if let Err(e) = updated {
            DeleteProcThreadAttributeList(list);
            return Err(format!("设置句柄继承失败：{e}"));
        }
        let mut si = STARTUPINFOEXW::default();
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = stdin;
        si.StartupInfo.hStdOutput = stdout;
        si.StartupInfo.hStdError = stderr;
        si.lpAttributeList = list;
        let mut pi = PROCESS_INFORMATION::default();
        let created = CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            None,
            PCWSTR::null(),
            &si.StartupInfo,
            &mut pi,
        );
        DeleteProcThreadAttributeList(list);
        drop(buf);
        created.map_err(|e| format!("无法启动 FFmpeg：{e}"))?;
        close(pi.hThread);
        Ok(pi.hProcess)
    }
}

impl Recorder {
    /// 音频管道服务端；录音线程拿走后等 FFmpeg 连接再写入。
    pub fn take_audio(&mut self) -> Option<AudioPipe> {
        self.audio.take()
    }

    pub fn progress(&self) -> LastProgress {
        *self.progress.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 进程已退出时返回退出码。
    pub fn exit_code(&self) -> Option<u32> {
        // SAFETY: `process` is our live process handle; both calls only read its state.
        unsafe {
            if WaitForSingleObject(self.process, 0) != WAIT_OBJECT_0 {
                return None;
            }
            let mut code = 0u32;
            GetExitCodeProcess(self.process, &mut code).ok()?;
            Some(code)
        }
    }

    /// 发 `q` 请求正常收尾，等最多 `timeout`；超时就强制结束。返回退出码
    /// （被强制结束时为 `None`）。
    pub fn stop(&mut self, timeout: Duration) -> Option<u32> {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = stdin.write_all(b"q");
            let _ = stdin.flush();
        }
        // 音频写端由录音线程持有；它看到停止标志后会丢掉写端，FFmpeg 读到 EOF。
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(code) = self.exit_code() {
                return Some(code);
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        crate::perf::log_app("record: ffmpeg did not exit after 'q', terminating");
        self.kill();
        None
    }

    pub fn kill(&mut self) {
        self.audio = None;
        // SAFETY: `process` is our live process handle; terminating an already-exited
        // process just fails, which is ignored.
        unsafe {
            let _ = TerminateProcess(self.process, 1);
            let _ = WaitForSingleObject(self.process, 2000);
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if self.exit_code().is_none() {
            self.kill();
        }
        close(self.process);
    }
}
