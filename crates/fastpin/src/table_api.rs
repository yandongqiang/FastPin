//! Vision-model table recognition over the existing OpenAI-compatible API
//! configuration (the same Base URL / API Key / model used by translation).
//!
//! The image is encoded as PNG and sent as a `data:` URL in a chat message with
//! snow-shot's table prompt; the model returns a single semantic HTML table
//! fragment, which `table::from_model_output` parses into a `TableDoc`.

use crate::error::{Error, Result};
use crate::table::TableDoc;
use crate::translate::{endpoint, message_content, post_json_vision};

/// snow-shot `tableVisionPrompt()` —— 输出单个语义 HTML 表格片段，合并单元格
/// 用 rowspan/colspan 且左上角只输出一次。移植时保持措辞一致以获得相同行为。
pub const TABLE_VISION_PROMPT: &str =
    "Convert the table in this image into a single semantic HTML table fragment. \
Output only the <table> element, with no prose or code fence. Use only <table>, <thead>, <tbody>, \
<tfoot>, <tr>, <th>, <td> and <br>. Represent merged cells with rowspan and colspan attributes; \
output the merged cell's content only once in its top-left cell. Preserve the exact text and \
numbers of every cell, including punctuation. If the image contains no table, output nothing.";

/// Recognize a table in one BGRA image via the configured vision model.
/// Blocking — call off the UI thread.
pub fn recognize_table(pixels: &[u8], width: u32, height: u32, stride: u32) -> Result<TableDoc> {
    let cfg = crate::config::get().translation.clone();
    if cfg.base_url.trim().is_empty() {
        return Err(Error::new("请先在「设置 → 云服务」里配置 API 地址与模型"));
    }
    if !cfg.allow_insecure_http && crate::translate::is_insecure_http(&cfg.base_url) {
        return Err(Error::new(
            "API 地址为明文 HTTP；请在「设置 → 云服务」里确认允许明文传输",
        ));
    }
    let image = crate::vision::image_data_url(pixels, width, height, stride)?;
    let body = serde_json::json!({
        "model": cfg.model,
        "messages": [
            { "role": "system", "content": TABLE_VISION_PROMPT },
            { "role": "user", "content": [
                { "type": "text", "text": "Convert this image faithfully." },
                { "type": "image_url", "image_url": { "url": image } }
            ]}
        ],
        "temperature": 0,
    })
    .to_string();
    let url = endpoint(&cfg.base_url);
    let key = crate::translate::api_key()?;
    let reply = post_json_vision(&url, &key, &body, cfg.timeout_seconds)?;
    let html = message_content(&reply).ok_or_else(|| Error::new("识别服务没有返回表格内容"))?;
    crate::table::from_model_output(&html).ok_or_else(|| Error::new("未能从识别结果中解析出表格"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_is_a_single_html_table_instruction() {
        assert!(TABLE_VISION_PROMPT.contains("rowspan"));
        assert!(TABLE_VISION_PROMPT.contains("<table>"));
    }
}
