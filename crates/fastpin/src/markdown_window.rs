//! Markdown 编辑窗口（预留）：当前识别结果统一在识别结果窗口内展示，
//! Markdown 按钮会直接把结果写回该窗口的正文；本模块保留窗口入口以便
//! 将来需要独立编辑时使用。

use gpui::App;

/// Markdown 结果当前由识别结果窗口承载；这里不打开独立窗口。
pub fn show_markdown_window(_source: String, _cx: &mut App) {}
