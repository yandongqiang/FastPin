//! 按需下载的外部组件共用的基础设施：本地翻译（llama.cpp 运行时 + 模型）
//! 与录屏（FFmpeg）都走这里。
//!
//! - `download`：续传计划、响应判定、SHA-256、落盘（纯逻辑）。
//! - `fetch`：WinHTTP 收发，关闭自动重定向、逐跳复核主机白名单，可续传、可取消，
//!   支持「只下文件开头一段」（Range 带结束位置）。
//! - `zip`：最小 zip 读取器（内存里按白名单解多个小文件 / 从本地头流式解一个大文件）。
//! - `job`：`KILL_ON_JOB_CLOSE` 的 Job 对象，子进程随 FastPin 退出。
//! - `remote`：要下载的文件（`RemoteFile`）与主机白名单（`Hosts`）。
//!
//! 原先都在 `local_mt/` 里，录屏加入后挪出来共用，本地翻译的行为不变。

pub mod download;
pub(crate) mod fetch;
pub(crate) mod job;
mod remote;
pub mod zip;

pub use remote::{Hosts, RemoteFile};
