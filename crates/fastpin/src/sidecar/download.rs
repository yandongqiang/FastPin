//! 下载的平台无关部分：续传计划、响应状态判定、SHA-256 校验、落盘。
//! WinHTTP 收发在 `fetch.rs`。纯逻辑，Linux harness 直接编译测试。

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// `<目标>.part`：未完成的下载，按已有长度续传。
pub fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}

/// 开始前看一眼 `.part`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// 没有或无效：从头下。
    Fresh,
    /// 已有这么多字节：带 `Range: bytes=N-` 续传。
    Resume(u64),
    /// 已经够长：直接校验。
    Verify,
}

pub fn plan(part_len: Option<u64>, expected: u64) -> Start {
    match part_len {
        None | Some(0) => Start::Fresh,
        Some(n) if n < expected => Start::Resume(n),
        Some(n) if n == expected => Start::Verify,
        // 比应有的还长：一定是坏的。
        Some(_) => Start::Fresh,
    }
}

/// 收到响应后怎么写。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Write {
    /// 206 且 Content-Range 从我们请求的位置开始：追加。
    Append,
    /// 200（服务器不支持 Range 或本来就是从头下）：清空重写。
    Truncate,
    /// 416：请求的起点已经到头，校验已有部分。
    VerifyExisting,
    Fail(String),
}

pub fn on_response(status: u32, requested_from: u64, content_range: Option<&str>) -> Write {
    match status {
        200 => Write::Truncate,
        206 if requested_from == 0 => Write::Truncate,
        206 => match content_range.and_then(range_start) {
            Some(start) if start == requested_from => Write::Append,
            _ => Write::Fail("服务器返回的续传位置不对，请重试".into()),
        },
        416 if requested_from > 0 => Write::VerifyExisting,
        404 => Write::Fail("下载地址已失效（404）".into()),
        403 | 401 => Write::Fail(format!("下载被拒绝（{status}）")),
        429 => Write::Fail("下载过于频繁（429），请稍后再试".into()),
        s if s >= 500 => Write::Fail(format!("下载服务器暂时不可用（{s}），请稍后重试")),
        s => Write::Fail(format!("下载失败（HTTP {s}）")),
    }
}

/// 请求头 `Range`：`from > 0` 续传，`end`（含）只取到这个字节为止。都没有就不带。
pub fn range_header(from: u64, end: Option<u64>) -> Option<String> {
    match end {
        Some(end) => Some(format!("Range: bytes={from}-{end}")),
        None if from > 0 => Some(format!("Range: bytes={from}-")),
        None => None,
    }
}

/// `bytes 100-199/1000` → 100。
pub fn range_start(header: &str) -> Option<u64> {
    let rest = header.trim().strip_prefix("bytes")?.trim_start();
    let (start, _) = rest.split_once('-')?;
    start.trim().parse().ok()
}

/// 流式计算文件 SHA-256（小写十六进制）。
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `.part` 长度够了之后：校验大小与 SHA-256，通过就原子改名为正式文件；
/// 不通过就删掉 `.part`（坏数据续传没有意义）。
pub fn finish(
    part: &Path,
    dest: &Path,
    expected_size: u64,
    expected_sha: &str,
) -> Result<(), String> {
    let len = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    if len != expected_size {
        return Err(format!(
            "下载不完整：期望 {expected_size} 字节，实际 {len} 字节，可重新点「下载」续传"
        ));
    }
    let actual = sha256_file(part).map_err(|e| format!("读取下载文件失败：{e}"))?;
    if !actual.eq_ignore_ascii_case(expected_sha) {
        let _ = fs::remove_file(part);
        return Err("文件校验失败（SHA-256 不符），已删除，请重新下载".into());
    }
    let _ = fs::remove_file(dest);
    fs::rename(part, dest).map_err(|e| format!("保存下载文件失败：{e}"))
}

/// 已安装文件的快速检查：存在且大小对。完整 SHA-256 只在安装时做一次。
pub fn installed(path: &Path, expected_size: u64) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == expected_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_plan() {
        assert_eq!(plan(None, 100), Start::Fresh);
        assert_eq!(plan(Some(0), 100), Start::Fresh);
        assert_eq!(plan(Some(40), 100), Start::Resume(40));
        assert_eq!(plan(Some(100), 100), Start::Verify);
        assert_eq!(plan(Some(101), 100), Start::Fresh);
    }

    #[test]
    fn response_handling() {
        assert_eq!(on_response(200, 40, None), Write::Truncate);
        assert_eq!(on_response(206, 40, Some("bytes 40-99/100")), Write::Append);
        assert!(matches!(
            on_response(206, 40, Some("bytes 0-99/100")),
            Write::Fail(_)
        ));
        assert!(matches!(on_response(206, 40, None), Write::Fail(_)));
        assert_eq!(on_response(206, 0, None), Write::Truncate);
        assert_eq!(on_response(416, 100, None), Write::VerifyExisting);
        assert!(matches!(on_response(416, 0, None), Write::Fail(_)));
        assert!(matches!(on_response(404, 0, None), Write::Fail(m) if m.contains("404")));
        assert!(matches!(on_response(503, 0, None), Write::Fail(m) if m.contains("503")));
        assert_eq!(
            range_start("bytes 1048576-188214495/188214496"),
            Some(1_048_576)
        );
        assert_eq!(range_start("bytes */100"), None);
    }

    #[test]
    fn range_headers() {
        assert_eq!(range_header(0, None), None);
        assert_eq!(range_header(40, None).as_deref(), Some("Range: bytes=40-"));
        assert_eq!(
            range_header(0, Some(38_917_659)).as_deref(),
            Some("Range: bytes=0-38917659")
        );
        assert_eq!(
            range_header(1_048_576, Some(38_917_659)).as_deref(),
            Some("Range: bytes=1048576-38917659")
        );
    }

    #[test]
    fn part_path_appends_suffix() {
        assert_eq!(
            part_path(Path::new("/m/a.gguf")),
            PathBuf::from("/m/a.gguf.part")
        );
    }

    #[test]
    fn finish_verifies_then_renames() {
        let dir = std::env::temp_dir().join(format!("fastpin-dl-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("x.bin");
        let part = part_path(&dest);
        fs::write(&part, b"abc").unwrap();
        // sha256("abc")
        let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(finish(&part, &dest, 4, sha).unwrap_err().contains("不完整"));
        assert!(part.exists(), "不完整时保留 .part 以便续传");
        finish(&part, &dest, 3, sha).unwrap();
        assert!(installed(&dest, 3) && !part.exists());

        fs::write(&part, b"abd").unwrap();
        assert!(
            finish(&part, &dest, 3, sha)
                .unwrap_err()
                .contains("SHA-256")
        );
        assert!(!part.exists(), "校验失败删除 .part");
        let _ = fs::remove_dir_all(&dir);
    }
}
