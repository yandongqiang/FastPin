//! 进程级 Job 对象（`KILL_ON_JOB_CLOSE`）：放进来的子进程（llama-server、
//! ffmpeg）在 FastPin 无论怎么退出时都会被系统一起结束。

use std::os::windows::io::AsRawHandle;
use std::process::Child;
use std::sync::OnceLock;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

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

/// 把刚拉起的子进程放进 Job。失败只记日志：正常退出路径仍会主动结束子进程。
pub fn assign(child: &Child, what: &str) {
    assign_raw(HANDLE(child.as_raw_handle()), what);
}

/// 同 [`assign`]，给直接用 `CreateProcessW` 拿到的进程句柄。
pub fn assign_raw(process: HANDLE, what: &str) {
    let Some(job) = job() else { return };
    // SAFETY: `job` is the live job handle owned by the JOB static; `process` is a
    // live process handle owned by the caller for the duration of this call.
    let assigned = unsafe { AssignProcessToJobObject(job, process) };
    if assigned.is_err() {
        crate::perf::log_app(&format!("{what}: AssignProcessToJobObject failed"));
    }
}
