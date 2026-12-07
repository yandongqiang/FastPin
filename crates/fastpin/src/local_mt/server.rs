//! llama-server 子进程：按需拉起、只听 127.0.0.1、随机端口 + 随机 key、
//! 放进 KILL_ON_JOB_CLOSE 的 Job（FastPin 无论怎么退出子进程都跟着结束）、
//! 空闲按设置「本地模型空闲卸载」结束（0 = 每次翻译完立即结束）。翻译请求串行（一个 Mutex），P1a 不做并发。

use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Condvar, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use super::client::{self, Completion};
use super::pipeline::Backend;
use super::profile::{ModelProfile, SERVER_EXE};

/// 等待模型加载完成（Haidass 实测 < 1 秒，慢盘 / 杀软扫描留足余量）。
const READY_TIMEOUT: Duration = Duration::from_secs(30);
/// 单块翻译最长等待：256 token 在最慢的 CPU 上也应在这之内。
const CHUNK_TIMEOUT: Duration = Duration::from_secs(90);

/// Windows 加载器找不到依赖 DLL（这里几乎总是 VC++ 运行库）时的退出码。
const STATUS_DLL_NOT_FOUND: u32 = 0xC000_0135;
/// 指令集不支持（极老的 CPU）。
const STATUS_ILLEGAL_INSTRUCTION: u32 = 0xC000_001D;

struct Running {
    child: Child,
    tier: &'static str,
    port: u16,
    key: String,
    last_used: Instant,
}

impl Running {
    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
    fn kill(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

static SERVER: Mutex<Option<Running>> = Mutex::new(None);
static IDLE: Condvar = Condvar::new();
static IDLE_THREAD: Once = Once::new();

/// Job 句柄存成整数（HANDLE 不是 Send/Sync）；进程退出时由系统关闭，
/// 关闭即结束 Job 里的所有进程。故意不 CloseHandle。
static JOB: OnceLock<Option<isize>> = OnceLock::new();

fn job() -> Option<HANDLE> {
    let raw = *JOB.get_or_init(|| {
        // SAFETY: no security attributes / name; the returned handle is owned by this
        // static for the life of the process. `info` is a fully initialised struct whose
        // exact size is passed to SetInformationJobObject.
        unsafe {
            let job = CreateJobObjectW(None, windows::core::PCWSTR::null()).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .ok()?;
            Some(job.0 as isize)
        }
    });
    raw.map(|h| HANDLE(h as *mut std::ffi::c_void))
}

fn random_key() -> String {
    let mut buf = [0u8; 24];
    // SAFETY: `buf` is a valid writable slice; no algorithm handle is needed with
    // BCRYPT_USE_SYSTEM_PREFERRED_RNG.
    let status = unsafe { BCryptGenRandom(None, &mut buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status.is_err() {
        // 退而用时间 + 进程号；key 只防同机其他程序误连本地端口，不是机密边界。
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        return format!("{nanos:x}{:x}", std::process::id());
    }
    super::download::hex(&buf)
}

/// 先绑 127.0.0.1:0 让系统挑一个空闲端口再放掉；极小概率被抢，失败重试一次。
fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("找不到可用的本地端口：{e}"))
}

pub fn threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    (cores / 2).clamp(1, 4)
}

fn args(
    profile: &ModelProfile,
    model: &Path,
    port: u16,
    key: &str,
    log: Option<&Path>,
) -> Vec<String> {
    let mut a = vec![
        "-m".into(),
        model.display().to_string(),
        "-c".into(),
        profile.context.to_string(),
        "-np".into(),
        "1".into(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string(),
        "--api-key".into(),
        key.to_string(),
        "-t".into(),
        threads().to_string(),
        "--no-webui".into(),
        "--offline".into(),
        "--no-slots".into(),
    ];
    if !profile.gpu_ok {
        a.extend(["-ngl".into(), "0".into()]);
    }
    if let Some(log) = log {
        a.extend(["--log-file".into(), log.display().to_string()]);
    }
    a
}

fn exit_message(code: Option<i32>) -> String {
    match code.map(|c| c as u32) {
        // 启动前已经按搜索顺序查过 CRT；到这里多半是运行库版本不对或文件损坏。
        Some(STATUS_DLL_NOT_FOUND) => format!(
            "本地翻译引擎找不到所需的系统组件（多半是 Microsoft Visual C++ 运行库）。请从 {} 下载安装 x64 版，或重新运行 FastPin 安装程序，然后重试。",
            super::crt::REDIST_URL
        ),
        Some(STATUS_ILLEGAL_INSTRUCTION) => "本地翻译引擎不支持这台电脑的 CPU。".into(),
        Some(c) => format!(
            "本地翻译引擎启动失败（退出码 0x{c:08X}），详情见日志目录下的 llama-server.log。"
        ),
        None => "本地翻译引擎意外退出。".into(),
    }
}

fn spawn(profile: &'static ModelProfile, runtime: &Path, model: &Path) -> Result<Running, String> {
    let exe = runtime.join(SERVER_EXE);
    // 先查 VC++ 运行库，缺了直接说清楚，不让子进程带着 0xC0000135 退出。
    let missing = super::crt::missing(&super::crt_search_dirs(runtime), |p| p.is_file());
    if !missing.is_empty() {
        return Err(super::crt::missing_message(&missing));
    }
    // FastPin.exe 所在目录放进子进程 PATH：便携版把 CRT 放在 exe 旁边时也能找到。
    let path =
        super::app_dir().map(|d| super::crt::child_path(&d, std::env::var_os("PATH").as_deref()));
    let log: Option<PathBuf> = crate::perf::log_dir()
        .ok()
        .map(|d| d.join("llama-server.log"));
    let mut last = String::new();
    for _ in 0..2 {
        let port = free_port()?;
        let key = random_key();
        let mut cmd = Command::new(&exe);
        if let Some(path) = &path {
            cmd.env("PATH", path);
        }
        let child = cmd
            .args(args(profile, model, port, &key, log.as_deref()))
            .current_dir(runtime)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .map_err(|e| format!("无法启动本地翻译引擎：{e}"))?;
        if let Some(job) = job() {
            // SAFETY: `job` is the live job handle owned by the JOB static; the child's
            // process handle is valid while `child` is alive (not yet waited).
            let assigned = unsafe { AssignProcessToJobObject(job, HANDLE(child.as_raw_handle())) };
            if assigned.is_err() {
                crate::perf::log_app("local_mt: AssignProcessToJobObject failed");
            }
        }
        let mut running = Running {
            child,
            tier: profile.tier,
            port,
            key,
            last_used: Instant::now(),
        };
        match wait_ready(&mut running) {
            Ok(()) => {
                crate::perf::log_app(&format!(
                    "local_mt: llama-server ready (tier {}, port {port}, {} threads)",
                    profile.tier,
                    threads()
                ));
                return Ok(running);
            }
            Err(e) => {
                last = e;
                running.kill();
            }
        }
    }
    Err(last)
}

fn wait_ready(r: &mut Running) -> Result<(), String> {
    let start = Instant::now();
    loop {
        if let Ok(Some(status)) = r.child.try_wait() {
            return Err(exit_message(status.code()));
        }
        // /health 不需要 key；加载中返回 503，就绪 200。
        if let Ok(resp) =
            client::request(r.port, "GET", "/health", "", None, Duration::from_secs(2))
        {
            if resp.status == 200 {
                return Ok(());
            }
        }
        if start.elapsed() > READY_TIMEOUT {
            return Err("本地翻译引擎启动超时，详情见日志目录下的 llama-server.log。".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 拿着锁的 Backend：每块一次 `/completion`。
struct Live<'a>(&'a mut Running, &'static ModelProfile);

impl Backend for Live<'_> {
    fn complete(&mut self, prompt: &str, n_predict: u32) -> Result<Completion, String> {
        let body =
            client::completion_body(prompt, n_predict, &self.1.sampling, super::prompt::IM_END);
        let resp = client::request(
            self.0.port,
            "POST",
            "/completion",
            &self.0.key,
            Some(&body),
            CHUNK_TIMEOUT,
        )?;
        self.0.last_used = Instant::now();
        if resp.status != 200 {
            let why = client::error_message(&resp.body).unwrap_or_default();
            return Err(format!("本地翻译服务返回错误（HTTP {}）{why}", resp.status));
        }
        client::parse_completion(&resp.body)
    }
}

/// 拉起（或复用）对应档案的服务并执行 `f`。服务崩了就重启一次。
pub fn with_server<T>(
    profile: &'static ModelProfile,
    runtime: &Path,
    model: &Path,
    f: impl Fn(&mut dyn Backend) -> Result<T, String>,
) -> Result<T, String> {
    ensure_idle_thread();
    let mut guard = SERVER.lock().unwrap_or_else(|p| p.into_inner());
    for attempt in 0..2 {
        let reuse = guard
            .as_mut()
            .is_some_and(|r| r.tier == profile.tier && r.alive());
        if !reuse {
            if let Some(old) = guard.take() {
                old.kill();
            }
            *guard = Some(spawn(profile, runtime, model)?);
        }
        let running = guard.as_mut().expect("server just ensured");
        running.last_used = Instant::now();
        let result = f(&mut Live(running, profile));
        let died = !running.alive();
        if died && attempt == 0 {
            crate::perf::log_app("local_mt: llama-server exited during a request, restarting");
            if let Some(old) = guard.take() {
                old.kill();
            }
            continue;
        }
        if let Some(r) = guard.as_mut() {
            r.last_used = Instant::now();
        }
        IDLE.notify_all();
        return result;
    }
    Err("本地翻译引擎反复退出，详情见日志目录下的 llama-server.log。".into())
}

/// 结束服务（删除模型、切档、退出时调用；Job 是最后兜底）。
pub fn shutdown() {
    let mut guard = SERVER.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(r) = guard.take() {
        r.kill();
    }
}

fn ensure_idle_thread() {
    IDLE_THREAD.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("local-mt-idle".into())
            .spawn(idle_loop);
    });
}

/// 设置页改了「本地模型空闲卸载」后调用：唤醒空闲线程按新时长重新计时。
/// 在锁内通知才不会丢唤醒；翻译进行中 `with_server` 会一直持锁，所以放到
/// 一个短命线程里等，绝不阻塞 UI 线程。
pub fn wake_idle() {
    let _ = std::thread::Builder::new()
        .name("local-mt-idle-wake".into())
        .spawn(|| {
            let _guard = SERVER.lock().unwrap_or_else(|p| p.into_inner());
            IDLE.notify_all();
        });
}

/// 每次醒来都重读配置里的时长。请求期间 `with_server` 一直持锁，所以「用完
/// 立即卸载」是在整次翻译（含所有分块）结束后才结束进程，不会切在半途。
fn idle_loop() {
    let mut guard = SERVER.lock().unwrap_or_else(|p| p.into_inner());
    loop {
        let limit = crate::config::local_model_idle();
        let wait = match guard.as_ref() {
            None => Duration::from_secs(3600),
            Some(r) => {
                if super::should_stop(r.last_used.elapsed(), limit) {
                    if let Some(r) = guard.take() {
                        crate::perf::log_app("local_mt: llama-server idle, stopping");
                        r.kill();
                    }
                    continue;
                }
                limit.saturating_sub(r.last_used.elapsed()) + Duration::from_millis(200)
            }
        };
        guard = IDLE
            .wait_timeout(guard, wait)
            .map(|(g, _)| g)
            .unwrap_or_else(|p| p.into_inner().0);
    }
}
