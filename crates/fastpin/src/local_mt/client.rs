//! 与本机 llama-server 通信的最小 HTTP/1.1 客户端。
//!
//! 直接用 `std::net::TcpStream` 连 127.0.0.1，而不是 WinHTTP：回环地址
//! 不能被系统代理截走（WinHTTP 的自动代理会把 127.0.0.1 也交给 PAC 判定），
//! 不需要 TLS，而且这样整条请求路径能在 Linux 上对着真实 llama-server 测。
//! 每个请求 `Connection: close`，读到 EOF 为止，响应体上限 8 MiB。

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

pub const MAX_BODY: usize = 8 * 1024 * 1024;

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// 发一个请求。`body` 为 None 时是 GET。
pub fn request(
    port: u16,
    method: &str,
    path: &str,
    key: &str,
    body: Option<&str>,
    timeout: Duration,
) -> Result<Response, String> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .map_err(|e| format!("无法连接本地翻译服务：{e}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .and_then(|()| stream.set_write_timeout(Some(Duration::from_secs(10))))
        .map_err(|e| format!("本地翻译服务连接设置失败：{e}"))?;
    let payload = body.unwrap_or("");
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nAccept: application/json\r\n"
    );
    if !key.is_empty() {
        head.push_str(&format!("Authorization: Bearer {key}\r\n"));
    }
    if body.is_some() {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(payload.as_bytes()))
        .map_err(|e| format!("发送到本地翻译服务失败：{e}"))?;

    let mut raw = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len() + n > MAX_BODY + 64 * 1024 {
                    return Err("本地翻译服务响应过大".into());
                }
                raw.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err("本地翻译超时".into());
            }
            Err(e) => return Err(format!("读取本地翻译服务响应失败：{e}")),
        }
    }
    parse_response(&raw)
}

/// 解析状态行、头和正文（支持 Content-Length、chunked 和读到 EOF 三种）。
pub fn parse_response(raw: &[u8]) -> Result<Response, String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("本地翻译服务响应不完整")?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|_| "本地翻译服务响应头无效")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or("本地翻译服务响应状态无效")?;
    let mut length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().ok();
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        }
    }
    let rest = &raw[split + 4..];
    let body = if chunked {
        dechunk(rest)?
    } else if let Some(n) = length {
        rest.get(..n).ok_or("本地翻译服务响应被截断")?.to_vec()
    } else {
        rest.to_vec()
    };
    if body.len() > MAX_BODY {
        return Err("本地翻译服务响应过大".into());
    }
    Ok(Response { status, body })
}

fn dechunk(mut rest: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("本地翻译服务分块响应不完整")?;
        let size_text = std::str::from_utf8(&rest[..line_end]).map_err(|_| "分块长度无效")?;
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| "分块长度无效")?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        let chunk = rest.get(..size).ok_or("本地翻译服务分块响应被截断")?;
        out.extend_from_slice(chunk);
        if out.len() > MAX_BODY {
            return Err("本地翻译服务响应过大".into());
        }
        rest = rest.get(size + 2..).ok_or("本地翻译服务分块响应被截断")?;
    }
}

/// `/completion` 的结果。
#[derive(Debug, PartialEq)]
pub struct Completion {
    pub content: String,
    /// `eos` / `word`（命中 stop 串）/ `limit`（达到 n_predict）。
    pub stop_type: String,
}

pub fn completion_body(
    prompt: &str,
    n_predict: u32,
    s: &super::profile::Sampling,
    stop: &str,
) -> String {
    serde_json::json!({
        "prompt": prompt,
        "n_predict": n_predict,
        "temperature": s.temperature,
        "top_k": s.top_k,
        "top_p": s.top_p,
        "repeat_penalty": s.repeat_penalty,
        "stop": [stop],
        "stream": false,
        // 每块都是一次独立翻译，没有可复用的前缀；关掉省得 KV 里残留。
        "cache_prompt": false,
    })
    .to_string()
}

pub fn parse_completion(body: &[u8]) -> Result<Completion, String> {
    let v: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "本地翻译服务返回的不是 JSON".to_string())?;
    let content = v
        .get("content")
        .and_then(|c| c.as_str())
        .ok_or("本地翻译服务返回缺少 content")?
        .to_string();
    let stop_type = v
        .get("stop_type")
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    Ok(Completion { content, stop_type })
}

/// `/v1/chat/completions` 的请求体（Hy-MT3 标准档走 GGUF 内置模板）。
///
/// Hy-MT3 没有默认 system prompt：把翻译指令放进 system（server 模式、每块
/// 单轮的推荐用法），原文作为唯一的 user 消息。`max_tokens` 对应 OpenAI 兼容
/// 端点；采样参数与官方 1.8B 推荐值一致（见 `profile::HY_MT3`）。
pub fn chat_body(
    system: Option<&str>,
    user: &str,
    max_tokens: u32,
    s: &super::profile::Sampling,
) -> String {
    let mut messages = Vec::new();
    if let Some(system) = system {
        messages.push(serde_json::json!({"role": "system", "content": system}));
    }
    messages.push(serde_json::json!({"role": "user", "content": user}));
    serde_json::json!({
        "messages": messages,
        "max_tokens": max_tokens,
        "temperature": s.temperature,
        "top_k": s.top_k,
        "top_p": s.top_p,
        "repetition_penalty": s.repeat_penalty,
        "stream": false,
        "cache_prompt": false,
    })
    .to_string()
}

/// 解析 `/v1/chat/completions` 的响应：取 `choices[0].message.content`，
/// 并把 `finish_reason` 归一到 `Completion::stop_type`（`length` → `limit`）。
pub fn parse_chat_completion(body: &[u8]) -> Result<Completion, String> {
    let v: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "本地翻译服务返回的不是 JSON".to_string())?;
    let choice = v
        .get("choices")
        .and_then(|c| c.get(0))
        .ok_or("本地翻译服务返回缺少 choices")?;
    let content = choice
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    let finish = choice
        .get("finish_reason")
        .and_then(|f| f.as_str())
        .unwrap_or("");
    let stop_type = if finish == "length" {
        "limit"
    } else {
        // stop / eos / tool_calls 等一律按正常结束处理。
        "eos"
    }
    .to_string();
    Ok(Completion { content, stop_type })
}

/// 非 2xx 时从 `{"error":{"message":…}}` 取一句可读的原因。
pub fn error_message(body: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    let m = v.get("error")?.get("message")?.as_str()?.trim();
    (!m.is_empty()).then(|| m.chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_length_and_chunked() {
        let r = parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhelloEXTRA").unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"hello"[..]));
        let r = parse_response(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x=y\r\nde\r\n0\r\n\r\n",
        )
        .unwrap();
        assert_eq!(r.body, b"abcde");
        let r = parse_response(b"HTTP/1.1 503 Service Unavailable\r\n\r\nloading").unwrap();
        assert_eq!((r.status, r.body.as_slice()), (503, &b"loading"[..]));
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nshort").is_err());
        assert!(parse_response(b"garbage").is_err());
    }

    #[test]
    fn completion_json_roundtrip() {
        let body = completion_body("p", 32, &super::super::profile::GREEDY, "<|im_end|>");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["n_predict"], 32);
        assert_eq!(v["top_k"], 1);
        assert_eq!(v["temperature"], 0.0);
        assert_eq!(v["stop"][0], "<|im_end|>");
        let c = parse_completion(br#"{"content":"hi","stop_type":"eos"}"#).unwrap();
        assert_eq!(
            c,
            Completion {
                content: "hi".into(),
                stop_type: "eos".into()
            }
        );
        assert_eq!(
            error_message(br#"{"error":{"message":"Invalid API Key","code":401}}"#).as_deref(),
            Some("Invalid API Key")
        );
        assert!(parse_completion(b"{}").is_err());
    }

    #[test]
    fn chat_body_uses_official_sampling_and_single_turn_messages() {
        let body = chat_body(
            Some("Translate into Chinese."),
            "Hello",
            64,
            &super::super::profile::HY_MT3.sampling,
        );
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["messages"].as_array().unwrap().len(), 2);
        assert_eq!(v["messages"][0]["role"], "system");
        assert_eq!(v["messages"][0]["content"], "Translate into Chinese.");
        assert_eq!(v["messages"][1]["role"], "user");
        assert_eq!(v["messages"][1]["content"], "Hello");
        assert_eq!(v["max_tokens"], 64);
        let close = |key: &str, want: f64| {
            let got = v[key].as_f64().unwrap();
            assert!((got - want).abs() < 1e-5, "{key}: got {got}, want {want}");
        };
        close("temperature", 0.7);
        close("top_p", 0.6);
        assert_eq!(v["top_k"], 20);
        close("repetition_penalty", 1.05);
        assert_eq!(v["stream"], false);
        // 无 system 时只有一条 user 消息。
        let v2: serde_json::Value =
            serde_json::from_str(&chat_body(None, "Hi", 8, &super::super::profile::GREEDY))
                .unwrap();
        assert_eq!(v2["messages"].as_array().unwrap().len(), 1);
        assert_eq!(v2["messages"][0]["role"], "user");
    }

    #[test]
    fn parses_chat_completion_content_and_finish_reason() {
        // 用 JSON \u 转义写中文，避免 raw byte string 里的非 ASCII。
        let c = parse_chat_completion(
            br#"{"choices":[{"message":{"role":"assistant","content":"\u4f60\u597d"},"finish_reason":"stop"}]}"#,
        )
        .unwrap();
        assert_eq!(
            c,
            Completion {
                content: "你好".into(),
                stop_type: "eos".into()
            }
        );

        let c = parse_chat_completion(
            br#"{"choices":[{"message":{"content":"\u534a\u53e5"},"finish_reason":"length"}]}"#,
        )
        .unwrap();
        assert_eq!(c.content, "半句");
        assert_eq!(c.stop_type, "limit");

        assert!(parse_chat_completion(b"{}").is_err());
        assert!(parse_chat_completion(br#"{"choices":[]}"#).is_err());
    }
}
