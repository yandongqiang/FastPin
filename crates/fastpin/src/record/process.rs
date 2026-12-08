//! 录制用的 FFmpeg 子进程：`CreateProcessW` + 只继承指定的几个句柄。
//!
//! - stdin：控制通道，发 `q` 让 FFmpeg 正常收尾。
//! - stdout：`-progress pipe:1`，后台线程逐行解析成 [`Progress`]。
//! - stderr：直接写进日志目录的 `ffmpeg-rec.log`（追加）。
//! - 音频：匿名管道（非 overlapped）的读端，经 `-handle <N> -i handle:` 交给 FFmpeg。
//!
//! Rust 的 `Command` 不能限定继承哪些句柄，所以这里直接调 `CreateProcessW`，用
//! `STARTUPINFOEX` + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 只放这四个句柄过去。
//! 进程放进 `KILL_ON_JOB_CLOSE` 的 Job，FastPin 怎么退出都会带走它。

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT,
    EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

use super::cmdline::{self, Progress, ProgressParser};

/// 音频管道的缓冲：约 0.33 秒的 48k/2ch/s16。FFmpeg 开始读之前写端会阻塞，
/// 音频时间线从第一次写成功算起（见 `audio.rs`），缓冲越小起点越准。
pub const AUDIO_PIPE_BYTES: u32 = 64 * 1024;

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
    audio: Option<File>,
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

/// 启动一段录制。`build_args` 拿到音频句柄（不录音时为 `None`）返回参数表。
pub fn spawn(
    exe: &Path,
    with_audio: bool,
    log: &Path,
    build_args: impl FnOnce(Option<u64>) -> Option<Vec<String>>,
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
        match pipe(AUDIO_PIPE_BYTES, true) {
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
    let cleanup_all = |audio: &Option<Pipe>| {
        for h in [stdin.read, stdin.write, stdout.read, stdout.write] {
            close(h);
        }
        if let Some(a) = audio {
            close(a.read);
            close(a.write);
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
            cleanup_all(&audio);
            return Err(format!("无法写入日志 {}：{e}", log.display()));
        }
    };
    let err_handle = HANDLE(log_file.as_raw_handle());
    // SAFETY: `err_handle` belongs to `log_file`, alive until after CreateProcessW.
    unsafe {
        let _ = SetHandleInformation(err_handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT);
    }
    let audio_child = audio.as_ref().map(|a| a.read);
    let Some(args) = build_args(audio_child.map(|h| h.0 as usize as u64)) else {
        cleanup_all(&audio);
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
    let mut inherit: Vec<HANDLE> = vec![stdin.read, stdout.write, err_handle];
    if let Some(h) = audio_child {
        inherit.push(h);
    }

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
    if let Some(a) = &audio {
        close(a.read);
    }
    drop(log_file);
    let process = match result {
        Ok(p) => p,
        Err(e) => {
            close(stdin.write);
            close(stdout.read);
            if let Some(a) = &audio {
                close(a.write);
            }
            return Err(e);
        }
    };
    crate::sidecar::job::assign_raw(process, "record");

    // SAFETY: each handle is our own end of a pipe created above, not shared with
    // anything else; File takes ownership and closes it on drop.
    let (stdin_f, stdout_f, audio_f) = unsafe {
        (
            File::from_raw_handle(stdin.write.0 as _),
            File::from_raw_handle(stdout.read.0 as _),
            audio.map(|a| File::from_raw_handle(a.write.0 as _)),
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
        audio: audio_f,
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
    /// 音频写端；录音线程拿走后写入，丢掉即 EOF。
    pub fn take_audio(&mut self) -> Option<File> {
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
