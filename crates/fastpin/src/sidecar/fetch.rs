//! WinHTTP 下载：Range 续传、手动跟随重定向并逐跳复核主机白名单、
//! 分块写盘、可取消；`RemoteFile::range_prefix` 时只取远端文件开头一段。
//! 决策逻辑在 `download.rs`，这里只做收发。

use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts, URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_INTERNET_SCHEME_HTTPS, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_QUERY_CONTENT_LENGTH,
    WINHTTP_QUERY_CONTENT_RANGE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION,
    WINHTTP_QUERY_STATUS_CODE,
};

use super::download::{self, range_header, Start, Write};
use super::{Hosts, RemoteFile};
use crate::net::{self, DownloadProgress};

/// 前缀下载时服务器回了 200（不支持 Range）：调用方应改下整个文件。
pub(crate) const PREFIX_UNSUPPORTED: &str = "下载服务器不支持分段下载";

/// 每个下载源最多跟几跳（HF：resolve → 区域 CDN；GitHub：release → objects）。
const MAX_REDIRECTS: usize = 5;
/// 连接/发送 30 秒，单次读 60 秒没数据算断线（之后可续传）。
const CONNECT_TIMEOUT_MS: i32 = 30_000;
const RECEIVE_TIMEOUT_MS: i32 = 60_000;

fn trusted_hf_gh(authority_and_path: &str) -> bool {
    net::strict_host(authority_and_path).is_some_and(|h| Hosts::HuggingFaceAndGitHub.allows(h))
}

fn trusted_gh(authority_and_path: &str) -> bool {
    net::strict_host(authority_and_path).is_some_and(|h| Hosts::GitHub.allows(h))
}

/// `net::resolve_redirect_with` 要函数指针，按主机组各给一个。
fn authority_check(hosts: Hosts) -> fn(&str) -> bool {
    match hosts {
        Hosts::HuggingFaceAndGitHub => trusted_hf_gh,
        Hosts::GitHub => trusted_gh,
    }
}

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is non-null and came from WinHttpOpen/Connect/OpenRequest;
            // `Handle` is its sole owner and drop runs once, so it is closed exactly once.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// 一个已收到响应头的请求。字段顺序即析构顺序：先关 request 再关父句柄。
struct Opened {
    request: Handle,
    _connect: Handle,
    _session: Handle,
    status: u32,
    content_length: Option<u64>,
    content_range: Option<String>,
    location: Option<String>,
}

/// # Safety
///
/// `request` must be a live WinHTTP request handle on which
/// `WinHttpReceiveResponse` has succeeded.
unsafe fn header_string(request: *mut c_void, info: u32) -> Option<String> {
    let mut buf = vec![0u16; 4096];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: `request` is live per this fn's contract; `size` is the byte length of
    // `buf`, so WinHTTP cannot write past it.
    let ok = unsafe {
        WinHttpQueryHeaders(
            request,
            info,
            PCWSTR::null(),
            Some(buf.as_mut_ptr() as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        )
    };
    if ok.is_err() {
        return None;
    }
    let len = (size as usize / 2).min(buf.len());
    let end = buf[..len].iter().position(|&c| c == 0).unwrap_or(len);
    Some(String::from_utf16_lossy(&buf[..end]))
}

/// `lpszX`/`dwXLength` pairs point into the cracked URL buffer; copy out.
///
/// # Safety
///
/// `p` must be null or point to at least `len` initialized `u16`s that stay valid
/// for this call (the buffer that was passed to `WinHttpCrackUrl`).
unsafe fn slice_of(p: windows::core::PWSTR, len: u32) -> Vec<u16> {
    if p.is_null() || len == 0 {
        return Vec::new();
    }
    // SAFETY: `p` is non-null and `len > 0` (checked above); per the contract it
    // points to `len` valid u16s, which are copied out before returning.
    unsafe { std::slice::from_raw_parts(p.0, len as usize) }.to_vec()
}

/// 打开一个 GET：`from > 0` 或给了 `end` 时带 Range（`end` 是含在内的最后一个字节）。
/// 自动重定向关闭，3xx 交回调用方。
fn open(
    url: &str,
    from: u64,
    end: Option<u64>,
    trusted: fn(&str) -> bool,
) -> Result<Opened, String> {
    let url_w = wide(url);
    let mut parts = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        dwSchemeLength: u32::MAX,
        dwHostNameLength: u32::MAX,
        dwUrlPathLength: u32::MAX,
        dwExtraInfoLength: u32::MAX,
        ..Default::default()
    };
    // SAFETY: `dwStructSize` is set and the length fields are u32::MAX, so WinHTTP
    // stores pointers into `url_w` (NUL-terminated, alive for this fn).
    unsafe { WinHttpCrackUrl(&url_w, 0, &mut parts) }
        .map_err(|_| format!("下载地址无效：{}", net::redact_url(url)))?;
    // SAFETY: on success these pointer/length pairs point into `url_w`, still alive.
    let host = unsafe { slice_of(parts.lpszHostName, parts.dwHostNameLength) };
    // SAFETY: as above.
    let mut path = unsafe { slice_of(parts.lpszUrlPath, parts.dwUrlPathLength) };
    // SAFETY: as above.
    path.extend_from_slice(&unsafe { slice_of(parts.lpszExtraInfo, parts.dwExtraInfoLength) });
    // 按 WinHTTP 实际解析出的主机复核白名单，而不只信字符串。
    let secure = parts.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS;
    if !secure || !trusted(&String::from_utf16_lossy(&host)) {
        return Err(format!("下载地址不可信，已拒绝：{}", net::redact_url(url)));
    }
    let host_w: Vec<u16> = host.iter().copied().chain([0]).collect();
    let path_w: Vec<u16> = path.iter().copied().chain([0]).collect();
    let agent = wide("FastPin");
    let get = wide("GET");

    // SAFETY: every handle is null-checked before use and owned by a `Handle`; the
    // wide strings outlive the calls that read them.
    unsafe {
        let session = Handle(WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err("网络初始化失败，请检查网络或代理设置后重试".into());
        }
        WinHttpSetTimeouts(
            session.0,
            CONNECT_TIMEOUT_MS,
            CONNECT_TIMEOUT_MS,
            CONNECT_TIMEOUT_MS,
            RECEIVE_TIMEOUT_MS,
        )
        .map_err(|e| net::winhttp_error(&e).to_string())?;
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
        WinHttpSetOption(
            Some(session.0 as *const c_void),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy),
        )
        .map_err(|e| net::winhttp_error(&e).to_string())?;

        let connect = Handle(WinHttpConnect(
            session.0,
            PCWSTR(host_w.as_ptr()),
            parts.nPort,
            0,
        ));
        if connect.0.is_null() {
            return Err("无法连接到下载服务器，请稍后重试".into());
        }
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            PCWSTR(get.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err("无法创建下载请求，请稍后重试".into());
        }
        let headers: Vec<u16> = match range_header(from, end) {
            Some(h) => format!("{h}\r\n").encode_utf16().collect(),
            None => Vec::new(),
        };
        WinHttpSendRequest(
            request.0,
            (!headers.is_empty()).then_some(headers.as_slice()),
            None,
            0,
            0,
            0,
        )
        .map_err(|e| net::winhttp_error(&e).to_string())?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| net::winhttp_error(&e).to_string())?;

        let mut status = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|e| net::winhttp_error(&e).to_string())?;
        // Content-Length 按字符串取：NUMBER 形式只有 32 位，P1b 的模型接近 2 GB。
        let content_length = header_string(request.0, WINHTTP_QUERY_CONTENT_LENGTH)
            .and_then(|s| s.trim().parse::<u64>().ok());
        let content_range = header_string(request.0, WINHTTP_QUERY_CONTENT_RANGE);
        let location = header_string(request.0, WINHTTP_QUERY_LOCATION);
        Ok(Opened {
            request,
            _connect: connect,
            _session: session,
            status,
            content_length,
            content_range,
            location,
        })
    }
}

/// 把 `file` 下到 `dest`：已有 `.part` 就续传，完成后校验 SHA-256 再改名。
/// 依次尝试 `file.urls`；取消时保留 `.part`，下次点下载接着下。
pub fn fetch(
    file: &RemoteFile,
    dest: &Path,
    hosts: Hosts,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<(), String> {
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("无法创建目录 {}：{e}", dir.display()))?;
    }
    let part = download::part_path(dest);
    let mut last_err = String::from("没有可用的下载地址");
    for url in file.urls {
        match fetch_from(url, file, &part, hosts, cancel, on_progress) {
            Ok(()) => return download::finish(&part, dest, file.size, file.sha256),
            Err(e) if e == net::CANCELLED || e == PREFIX_UNSUPPORTED => return Err(e),
            Err(e) => {
                crate::perf::log_app(&format!(
                    "sidecar: download {} failed: {e}",
                    net::redact_url(url)
                ));
                last_err = e;
            }
        }
    }
    Err(last_err)
}

fn fetch_from(
    url: &str,
    file: &RemoteFile,
    part: &Path,
    hosts: Hosts,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<(), String> {
    let trusted = authority_check(hosts);
    let end = file.range_prefix.then(|| file.size.saturating_sub(1));
    let have = fs::metadata(part).ok().map(|m| m.len());
    let from = match download::plan(have, file.size) {
        Start::Verify => return Ok(()),
        Start::Resume(n) => n,
        Start::Fresh => {
            let _ = fs::remove_file(part);
            0
        }
    };
    let mut current = url.to_string();
    let mut hops = 0;
    let opened = loop {
        let o = open(&current, from, end, trusted)?;
        if !net::is_redirect(o.status) {
            break o;
        }
        hops += 1;
        if hops > MAX_REDIRECTS {
            return Err("下载重定向次数过多".into());
        }
        let location = o.location.unwrap_or_default();
        current = net::resolve_redirect_with(&current, &location, trusted)
            .ok_or_else(|| "下载被重定向到不可信的地址，已拒绝".to_string())?;
    };
    if file.range_prefix && opened.status == 200 {
        return Err(PREFIX_UNSUPPORTED.into());
    }
    let start = match download::on_response(opened.status, from, opened.content_range.as_deref()) {
        Write::Append => from,
        Write::Truncate => 0,
        Write::VerifyExisting => return Ok(()),
        Write::Fail(e) => return Err(e),
    };
    let total = opened.content_length.map(|n| start + n);
    if total.is_some_and(|t| t != file.size) {
        return Err(format!(
            "下载文件大小不符（期望 {} 字节，服务器给出 {} 字节），已停止",
            file.size,
            total.unwrap_or(0)
        ));
    }
    let mut out = OpenOptions::new()
        .create(true)
        .write(true)
        .append(start > 0)
        .truncate(start == 0)
        .open(part)
        .map_err(|e| format!("无法写入 {}：{e}", part.display()))?;
    let total = Some(file.size);
    let result = net::copy_body(
        opened.request.0,
        &mut out,
        start,
        total,
        file.size,
        Some(cancel),
        &mut |p| on_progress(p),
    );
    let _ = out.flush();
    result.map(|_| ()).map_err(|e| e.to_string())
}
