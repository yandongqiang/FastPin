//! llama.cpp 运行时依赖的 VC++ 运行库（MSVC CRT）检测，纯逻辑部分。
//!
//! 上游 win-cpu-x64 包里的 llama-server.exe / *.dll 动态链接
//! `msvcp140.dll`、`vcruntime140.dll`、`vcruntime140_1.dll`（逐个查 PE 导入表
//! 确认；`api-ms-win-crt-*` 是 Windows 10 起系统自带的 UCRT，不用管），包里
//! 不带这三个 DLL。FastPin.exe 自己也导入它们（外加 `msvcp140_1.dll`），所以
//! 正常由安装器检测并安装「Microsoft Visual C++ v14 运行库」（见
//! installer/fastpin.iss 的 [Code]）。这里是启动 llama-server 前的兜底：
//! 按子进程的 DLL 搜索顺序看一遍，缺了就给出明确的中文提示，而不是让子进程
//! 带着 0xC0000135 退出。

use std::path::{Path, PathBuf};

/// llama-server 及其 DLL 需要、但运行时包里没有的 CRT DLL。
pub const REQUIRED: [&str; 3] = ["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"];

/// 微软官方的「最新 v14 x64 运行库」短链（重定向到 download.visualstudio.microsoft.com）。
/// 只用来在浏览器里打开让用户自己装，程序不下载也不执行它。
pub const REDIST_URL: &str = "https://aka.ms/vc14/vc_redist.x64.exe";

/// 子进程找 DLL 时会看的目录（按顺序）：运行时目录（exe 所在目录）、
/// System32、以及我们额外放进子进程 PATH 的 FastPin.exe 所在目录
/// （便携版用户把 CRT 放在 FastPin.exe 旁边时也能用上）。
pub fn search_dirs(
    runtime: &Path,
    system32: Option<&Path>,
    app_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = vec![runtime.to_path_buf()];
    dirs.extend(system32.map(Path::to_path_buf));
    dirs.extend(app_dir.map(Path::to_path_buf));
    dirs
}

/// 在 `dirs` 里都找不到的 DLL（保持 `REQUIRED` 的顺序）。
pub fn missing(dirs: &[PathBuf], exists: impl Fn(&Path) -> bool) -> Vec<&'static str> {
    REQUIRED
        .iter()
        .copied()
        .filter(|dll| !dirs.iter().any(|d| exists(&d.join(dll))))
        .collect()
}

/// 缺运行库时给用户看的话（设置页状态行与翻译报错共用）。
pub fn missing_message(missing: &[&str]) -> String {
    format!(
        "缺少 Microsoft Visual C++ 运行库（{}）。请在 设置 → 文本识别 点「获取运行库」，或从 {REDIST_URL} 下载安装 x64 版，也可以重新运行 FastPin 安装程序，然后重试。",
        missing.join("、")
    )
}

/// 子进程 PATH：把 FastPin.exe 所在目录放在最前面，原 PATH 跟在后面。
pub fn child_path(app_dir: &Path, old: Option<&std::ffi::OsStr>) -> std::ffi::OsString {
    let mut parts = vec![app_dir.to_path_buf()];
    if let Some(old) = old {
        parts.extend(std::env::split_paths(old));
    }
    std::env::join_paths(parts).unwrap_or_else(|_| app_dir.as_os_str().to_os_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn set(paths: &[&str]) -> HashSet<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn all_in_system32() {
        let have = set(&[
            "/sys/msvcp140.dll",
            "/sys/vcruntime140.dll",
            "/sys/vcruntime140_1.dll",
        ]);
        let dirs = search_dirs(Path::new("/rt"), Some(Path::new("/sys")), None);
        assert!(missing(&dirs, |p| have.contains(p)).is_empty());
    }

    #[test]
    fn split_across_dirs_counts_as_present() {
        let have = set(&[
            "/rt/msvcp140.dll",
            "/sys/vcruntime140.dll",
            "/app/vcruntime140_1.dll",
        ]);
        let dirs = search_dirs(
            Path::new("/rt"),
            Some(Path::new("/sys")),
            Some(Path::new("/app")),
        );
        assert!(missing(&dirs, |p| have.contains(p)).is_empty());
    }

    #[test]
    fn reports_missing_in_order() {
        let have = set(&["/sys/vcruntime140.dll"]);
        let dirs = search_dirs(Path::new("/rt"), Some(Path::new("/sys")), None);
        assert_eq!(
            missing(&dirs, |p| have.contains(p)),
            vec!["msvcp140.dll", "vcruntime140_1.dll"]
        );
    }

    #[test]
    fn nothing_anywhere() {
        let dirs = search_dirs(Path::new("/rt"), None, None);
        assert_eq!(missing(&dirs, |_| false), REQUIRED.to_vec());
    }

    #[test]
    fn message_names_dlls() {
        let m = missing_message(&["msvcp140.dll", "vcruntime140_1.dll"]);
        assert!(m.contains("msvcp140.dll、vcruntime140_1.dll"));
        assert!(m.contains("Visual C++"));
        assert!(m.contains(REDIST_URL));
    }

    #[test]
    fn child_path_prepends_app_dir() {
        let old = std::env::join_paths([Path::new("/a"), Path::new("/b")]).unwrap();
        let p = child_path(Path::new("/app"), Some(&old));
        let parts: Vec<PathBuf> = std::env::split_paths(&p).collect();
        assert_eq!(
            parts,
            vec![
                PathBuf::from("/app"),
                PathBuf::from("/a"),
                PathBuf::from("/b")
            ]
        );
        let p = child_path(Path::new("/app"), None);
        assert_eq!(
            std::env::split_paths(&p).collect::<Vec<_>>(),
            vec![PathBuf::from("/app")]
        );
    }

    #[test]
    fn redist_url_is_https_microsoft() {
        assert!(REDIST_URL.starts_with("https://aka.ms/"));
    }
}
