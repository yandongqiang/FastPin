//! The bits of the general page that touch Windows rather than settings.json.

use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
    FOS_STRICTFILETYPES, FileOpenDialog, FileSaveDialog, IFileOpenDialog, IFileSaveDialog,
    IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

use crate::config::{ImageFormat, shell_path};
use crate::error::{Error, Result};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "FastPin";
/// Pre-rebrand value name; `migrate_legacy_run_value` moves it over.
const LEGACY_RUN_VALUE: &str = "Zshot";
/// Scheduled task used instead of the Run key when "run as admin" is on. A Run
/// entry always starts unelevated; only a task with `/RL HIGHEST` can start
/// elevated at logon.
const TASK_NAME: &str = "FastPin";
/// CREATE_NO_WINDOW: keep `schtasks.exe` from flashing a console during a
/// settings toggle.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `%LOCALAPPDATA%\FastPin` — settings.json and the log folder live under it.
pub fn data_dir() -> Result<PathBuf> {
    let base = std::env::var("LOCALAPPDATA").map_err(|_| Error::new("LOCALAPPDATA is not set"))?;
    Ok(PathBuf::from(base).join("FastPin"))
}

fn run_key_enabled() -> bool {
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: FFI only. The `wide(..)` name temporaries live until the end of this
    // `let`; `buf` and `len` describe the same 2048-byte buffer.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(wide(RUN_KEY).as_ptr()),
            PCWSTR(wide(RUN_VALUE).as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut len),
        )
    };
    status.is_ok()
}

/// Autostart is on when either mechanism is present: the plain Run key or the
/// elevated scheduled task. Both are external state (Task Manager / Task
/// Scheduler), so a cached copy in settings.json would lie.
pub fn autostart_enabled() -> bool {
    run_key_enabled() || task_exists()
}

/// Whether the current process already has a high-integrity token. Checked at
/// startup in `app::run` before deciding to re-launch through UAC.
pub fn is_elevated() -> bool {
    // SAFETY: IsUserAnAdmin takes no arguments; unsafe only because it is FFI.
    unsafe { windows::Win32::UI::Shell::IsUserAnAdmin().as_bool() }
}

/// Re-launches this exe through the `runas` verb so UAC grants it a
/// high-integrity token. The new process sees `is_elevated() == true` and does
/// not re-launch, so this never loops. A UAC denial reports `ERROR_CANCELLED`
/// through ShellExecuteW's `<= 32` error range; that is treated as "user
/// declined", which the caller turns into a silent exit rather than an error
/// dialog.
pub fn relaunch_elevated() -> Result<()> {
    let exe = std::env::current_exe()?;
    // Re-pass CLI args verbatim; quote any that contain spaces so e.g.
    // `--once-capture "C:\my shots\a.png"` survives the elevated relaunch.
    let args: Vec<String> = std::env::args()
        .skip(1)
        .map(|a| {
            if a.contains(' ') {
                format!("\"{a}\"")
            } else {
                a
            }
        })
        .collect();
    let args_wide = wide(&args.join(" "));
    let verb = wide("runas");
    let target = wide(&exe.display().to_string());
    // SAFETY: FFI only. All string arguments are NUL-terminated locals that outlive
    // the call; a null HWND and null dir are allowed by ShellExecuteW.
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR(args_wide.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = result.0 as usize;
    // ERROR_CANCELLED (1223) is > 32 yet means the user declined UAC; the
    // classic `runas` decline also shows up as SE_ERR_ACCESSDENIED (5). Both
    // are silent exits, not error dialogs.
    if code == ERROR_CANCELLED.0 as usize || code == 5 {
        return Ok(());
    }
    if code > 32 {
        return Ok(());
    }
    Err(Error::new(format!("请求管理员权限失败（{code}）")))
}

fn set_run_key(enabled: bool) -> Result<()> {
    let key = wide(RUN_KEY);
    let name = wide(RUN_VALUE);
    if !enabled {
        // Absent already is the desired state; a real delete failure must be
        // reported instead of letting the UI claim success while the checkbox
        // keeps showing enabled after a re-read.
        // SAFETY: FFI only. `key`/`name` are NUL-terminated locals that outlive the call.
        let status = unsafe {
            RegDeleteKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(name.as_ptr()),
            )
        };
        // WIN32_ERROR is a plain newtype: 0 means success, ERROR_FILE_NOT_FOUND
        // means already absent. Any other code is a real failure to report.
        if status != windows::Win32::Foundation::ERROR_SUCCESS
            && status != windows::Win32::Foundation::ERROR_FILE_NOT_FOUND
        {
            return Err(crate::error::Error::new(format!(
                "关闭开机启动失败：{}",
                status.0
            )));
        }
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    // Quoted: the path has spaces under "Program Files", and an unquoted Run
    // entry would launch the first token instead.
    let command = wide(&format!("\"{}\"", exe.display()));
    let bytes = command.len() * 2;
    // SAFETY: FFI only. `command` is NUL-terminated UTF-16 and `bytes` is its exact
    // byte length including the NUL, as REG_SZ requires; `key`/`name` are locals.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            REG_SZ.0,
            Some(command.as_ptr() as *const c_void),
            bytes as u32,
        )
        .ok()?;
    }
    Ok(())
}

/// `schtasks /Query` exit status is the source of truth for whether the task
/// exists (the user can remove it from Task Scheduler behind our back).
fn task_exists() -> bool {
    Command::new("schtasks.exe")
        .args(["/Query", "/TN", TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn task_create(exe: &Path) -> Result<()> {
    // `/TR` must be the quoted exe path: Program Files paths contain spaces.
    let tr = format!("\"{}\"", exe.display());
    let output = Command::new("schtasks.exe")
        .args([
            "/Create", "/TN", TASK_NAME, "/SC", "ONLOGON", "/RL", "HIGHEST", "/TR", &tr, "/F",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| Error::new(format!("创建计划任务失败：{e}")))?;
    if !output.status.success() {
        return Err(Error::new(format!(
            "创建计划任务失败：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

fn task_delete() -> Result<()> {
    if !task_exists() {
        return Ok(());
    }
    let output = Command::new("schtasks.exe")
        .args(["/Delete", "/TN", TASK_NAME, "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| Error::new(format!("删除计划任务失败：{e}")))?;
    if !output.status.success() {
        return Err(Error::new(format!(
            "删除计划任务失败：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// Configures autostart for the requested mode. `elevated` picks the highest-
/// privilege scheduled task; otherwise the plain Run key is used. When turning
/// autostart off both mechanisms are removed so switching the admin toggle
/// cannot leave an orphan entry behind.
pub fn set_autostart(enabled: bool, elevated: bool) -> Result<()> {
    if !enabled {
        let run = set_run_key(false);
        let task = task_delete();
        return run.and(task);
    }
    if elevated {
        task_create(&std::env::current_exe()?)?;
        // Do not leave a lower-privilege Run entry alongside the task: it would
        // start a second, unelevated instance at logon.
        set_run_key(false)?;
    } else {
        task_delete()?;
        set_run_key(true)?;
    }
    Ok(())
}

/// Rebrand migration for the autostart entry: the old build registered under
/// the pre-rebrand value name, which the new build no longer reads. Only touches
/// the registry when that value exists, so users who never enabled autostart
/// are unaffected. Idempotent: after the move the legacy value is gone.
pub(crate) fn migrate_legacy_run_value() -> Vec<String> {
    let key = wide(RUN_KEY);
    let legacy = wide(LEGACY_RUN_VALUE);
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: FFI only. The key/value names are NUL-terminated and outlive the call;
    // `buf` and `len` describe the same 2048-byte buffer.
    let found = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(legacy.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut len),
        )
    };
    if found.is_err() {
        return Vec::new();
    }
    let Ok(exe) = std::env::current_exe() else {
        return vec!["autostart: legacy entry found but current_exe failed".into()];
    };
    let name = wide(RUN_VALUE);
    let command = wide(&format!("\"{}\"", exe.display()));
    // SAFETY: FFI only. `command` is NUL-terminated and the size passed is its exact
    // byte length; `key`/`name` are NUL-terminated locals.
    let write = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            REG_SZ.0,
            Some(command.as_ptr() as *const c_void),
            (command.len() * 2) as u32,
        )
    };
    if write.is_err() {
        return vec!["autostart: could not write FastPin entry".into()];
    }
    // SAFETY: FFI only. `key`/`legacy` are NUL-terminated locals that outlive the call.
    let removed = unsafe {
        RegDeleteKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(legacy.as_ptr()),
        )
    };
    if removed.is_ok() {
        vec!["autostart: moved legacy -> FastPin".into()]
    } else {
        vec!["autostart: FastPin written, legacy entry not removed".into()]
    }
}

pub fn open_folder(path: &Path) -> Result<()> {
    // 建目录可以继续用 `\\?\` 长路径，但 ShellExecuteW 不解析该前缀，
    // 传进去会静默失败；这里统一剥掉前缀（普通路径原样返回）。
    std::fs::create_dir_all(path)?;
    let display = shell_path(path);
    let verb = wide("open");
    let target = wide(&display.display().to_string());
    // SAFETY: FFI only. All string arguments are NUL-terminated locals that outlive
    // the call; a null HWND and null dir are allowed by ShellExecuteW.
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW returns a fake HINSTANCE; <= 32 is the error range.
    if result.0 as usize <= 32 {
        return Err(Error::new(format!("无法打开 {}", display.display())));
    }
    Ok(())
}

/// 在资源管理器里打开文件所在目录并选中它（`explorer.exe /select,"<path>"`）。
pub fn reveal_file(path: &Path) -> Result<()> {
    let display = shell_path(path);
    let verb = wide("open");
    let exe = wide("explorer.exe");
    let params = wide(&format!("/select,\"{}\"", display.display()));
    // SAFETY: FFI only. All string arguments are NUL-terminated locals that outlive
    // the call; a null HWND and null dir are allowed by ShellExecuteW.
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(exe.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as usize <= 32 {
        return Err(Error::new(format!("无法打开 {}", display.display())));
    }
    Ok(())
}

/// Opens an https URL in the default browser (only fixed, hard-coded URLs are
/// passed here; anything else is refused).
pub fn open_url(url: &str) -> Result<()> {
    if !url.starts_with("https://") {
        return Err(Error::new(format!("拒绝打开非 https 链接：{url}")));
    }
    let verb = wide("open");
    let target = wide(url);
    // SAFETY: FFI only. All string arguments are NUL-terminated locals that outlive
    // the call; a null HWND and null dir are allowed by ShellExecuteW.
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW returns a fake HINSTANCE; <= 32 is the error range.
    if result.0 as usize <= 32 {
        return Err(Error::new(format!("无法打开 {url}")));
    }
    Ok(())
}

/// Deletes the files in the log folder, keeping the folder itself. Returns how
/// many went away so the page can say something more useful than "done".
pub fn clear_logs() -> Result<usize> {
    let dir = crate::perf::log_dir()?;
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut removed = 0;
    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        // A log the running process still holds open cannot be deleted on
        // Windows; skipping it is better than aborting the whole sweep.
        if path.is_file() && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Total bytes under `path`, a bounded number of subdirectory levels deep —
/// enough for the data folder and the log folder without walking an entire
/// drive (and without recursing forever through a self-pointing junction).
pub fn dir_size(path: &Path) -> u64 {
    /// `metadata()` 会跟随 junction/符号链接；`symlink_metadata()` 不会，
    /// 因此 reparse point 一律跳过。再加上深度上限，目录成环时递归必然收敛，
    /// 不会在 `panic = "abort"` 下把整个进程爆栈带走。
    fn walk(path: &Path, depth: u32) -> u64 {
        const MAX_DEPTH: u32 = 8;
        let Ok(entries) = std::fs::read_dir(path) else {
            return 0;
        };
        entries
            .filter_map(|e| e.ok())
            .map(|e| {
                let path = e.path();
                let Ok(md) = std::fs::symlink_metadata(&path) else {
                    return 0;
                };
                if md.file_type().is_symlink() {
                    return 0;
                }
                if md.is_file() {
                    md.len()
                } else if md.is_dir() && depth < MAX_DEPTH {
                    walk(&path, depth + 1)
                } else {
                    0
                }
            })
            .sum()
    }
    walk(path, 0)
}

/// Folder picker for the save-location card. `Ok(None)` is the user pressing
/// cancel, which must not read as a failure — every other error does.
pub fn pick_folder(current: &Path) -> Result<Option<PathBuf>> {
    // SAFETY: called from gpui UI-thread handlers, a thread gpui OleInitialize'd as
    // STA (assumed, not checked here). `start` outlives SHCreateItemFromParsingName;
    // the GetDisplayName string is copied, then freed once with CoTaskMemFree.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS)?;
        // Open where the user already saves. A path that no longer exists just
        // leaves the dialog at the shell default. SHCreateItemFromParsingName
        // 同样不解析 `\\?\`，先还原成普通路径，否则初始目录会被悄悄忽略。
        let start = wide(&shell_path(current).display().to_string());
        if let Ok(item) =
            SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(start.as_ptr()), None)
        {
            let _ = dialog.SetFolder(&item);
        }
        if let Err(e) = dialog.Show(None) {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(e.into());
        }
        let pw = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        // Freed before the `?`: an early return here would leak the COM string.
        let text = pw.to_string();
        CoTaskMemFree(Some(pw.0 as *const _));
        Ok(Some(PathBuf::from(
            text.map_err(|e| Error::new(e.to_string()))?,
        )))
    }
}

/// Image picker for the watermark asset. `Ok(None)` is a cancel, like
/// `pick_folder`. A broken or cancelled pick never touches the stored path.
pub fn pick_image(current: &Path) -> Result<Option<PathBuf>> {
    // SAFETY: called from gpui UI-thread handlers, a thread gpui OleInitialize'd as
    // STA (assumed, not checked here). `start` outlives SHCreateItemFromParsingName;
    // the GetDisplayName string is copied, then freed once with CoTaskMemFree.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let start = wide(&shell_path(current).display().to_string());
        if let Ok(item) =
            SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(start.as_ptr()), None)
        {
            let _ = dialog.SetFolder(&item);
        }
        if let Err(e) = dialog.Show(None) {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(e.into());
        }
        let pw = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let text = pw.to_string();
        CoTaskMemFree(Some(pw.0 as *const _));
        Ok(Some(PathBuf::from(
            text.map_err(|e| Error::new(e.to_string()))?,
        )))
    }
}

fn save_filter_label(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "PNG 图片 (*.png)",
        ImageFormat::Jpeg => "JPG 图片 (*.jpg;*.jpeg)",
        ImageFormat::Webp => "WebP 图片 (*.webp)",
    }
}

fn save_filter_pattern(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "*.png",
        ImageFormat::Jpeg => "*.jpg;*.jpeg",
        ImageFormat::Webp => "*.webp",
    }
}

/// Save-as picker for screenshots, long previews and pins. `Ok(None)` is the
/// user pressing cancel, which must not read as a failure. `owner` becomes the
/// dialog's owner window so a topmost capture overlay cannot hide it.
pub fn pick_save_file(
    owner: Option<HWND>,
    current_dir: &Path,
    default_name: &str,
    format: ImageFormat,
) -> Result<Option<(PathBuf, ImageFormat)>> {
    let formats: Vec<ImageFormat> = ImageFormat::ALL
        .into_iter()
        .filter(|f| crate::codec::format_available(*f))
        .collect();
    // Keep the wide buffers alive for as long as the COMDLG_FILTERSPEC slice
    // points into them.
    let filter_names: Vec<Vec<u16>> = formats
        .iter()
        .map(|f| wide(save_filter_label(*f)))
        .collect();
    let filter_specs: Vec<Vec<u16>> = formats
        .iter()
        .map(|f| wide(save_filter_pattern(*f)))
        .collect();
    let filters: Vec<COMDLG_FILTERSPEC> = filter_names
        .iter()
        .zip(&filter_specs)
        .map(|(name, spec)| COMDLG_FILTERSPEC {
            pszName: PCWSTR(name.as_ptr()),
            pszSpec: PCWSTR(spec.as_ptr()),
        })
        .collect();

    // SAFETY: called from gpui UI-thread handlers, a thread gpui OleInitialize'd as
    // STA (assumed, not checked here). `filters` and the wide strings behind it
    // outlive Show; `start` outlives SHCreateItemFromParsingName; the GetDisplayName
    // string is copied, then freed once with CoTaskMemFree.
    unsafe {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            dialog.GetOptions()?
                | FOS_FORCEFILESYSTEM
                | FOS_OVERWRITEPROMPT
                | FOS_NOCHANGEDIR
                | FOS_PATHMUSTEXIST
                | FOS_STRICTFILETYPES,
        )?;
        if !filters.is_empty() {
            dialog.SetFileTypes(&filters)?;
            let index = formats.iter().position(|f| *f == format).unwrap_or(0) as u32 + 1;
            let _ = dialog.SetFileTypeIndex(index);
        }
        // Open where the app normally saves. A path that no longer exists just
        // leaves the dialog at the shell default. SHCreateItemFromParsingName
        // 同样不解析 `\\?\`，先还原成普通路径，否则初始目录会被悄悄忽略。
        let start = wide(&shell_path(current_dir).display().to_string());
        if let Ok(item) =
            SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(start.as_ptr()), None)
        {
            let _ = dialog.SetFolder(&item);
        }
        let title = wide("另存为");
        let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
        let extension = wide(format.extension());
        let _ = dialog.SetDefaultExtension(PCWSTR(extension.as_ptr()));
        let name = wide(default_name);
        let _ = dialog.SetFileName(PCWSTR(name.as_ptr()));
        if let Err(e) = dialog.Show(owner) {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(e.into());
        }
        let pw = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        // Freed before the `?`: an early return here would leak the COM string.
        let text = pw.to_string();
        CoTaskMemFree(Some(pw.0 as *const _));
        // If the dialog returned a name without an extension (rare, but possible
        // when the user typed one and the shell did not append it), the fallback
        // must follow the file-type filter the user actually picked.
        let selected = dialog
            .GetFileTypeIndex()
            .ok()
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| formats.get(i.saturating_sub(1)).copied())
            .unwrap_or(format);
        Ok(Some((
            PathBuf::from(text.map_err(|e| Error::new(e.to_string()))?),
            selected,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(tag: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // 受限环境里系统 temp 根目录可能不可写；工作目录始终可写且同样唯一。
        let path = std::env::current_dir().expect("scratch base").join(format!(
            "fastpin-dir-size-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("scratch dir");
        path
    }

    #[test]
    fn dir_size_counts_files_in_nested_subdirectories() {
        let root = scratch_dir("sum");
        std::fs::write(root.join("a.bin"), vec![0u8; 10]).expect("write root file");
        let child = root.join("child");
        std::fs::create_dir_all(&child).expect("child dir");
        std::fs::write(child.join("b.bin"), vec![0u8; 25]).expect("write child file");
        assert_eq!(dir_size(&root), 35, "files at both levels are counted");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dir_size_is_bounded_by_the_depth_limit() {
        let root = scratch_dir("depth");
        let mut dir = root.clone();
        for level in 0..12 {
            dir = dir.join(format!("level{level}"));
            std::fs::create_dir_all(&dir).expect("nested dir");
            std::fs::write(dir.join("payload.bin"), vec![0u8; 4]).expect("payload");
        }
        // 超过上限的层级不再计入；关键是递归有界、不会爆栈。
        let size = dir_size(&root);
        assert!(size <= 12 * 4, "depth-limited sum stays bounded: {size}");
        assert!(size >= 8 * 4, "levels within the limit are counted: {size}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
