//! 按需 Markdown 识别：把截图交给已配置的视觉模型，转换为 Markdown
//! 纯文本。与表格 / 公式识别共用同一套云服务配置，只有用户点击按钮时
//! 才会调用。

use crate::error::{Error, Result};
use crate::translate::{endpoint, message_content, post_json_vision, recognition_api};

pub const MARKDOWN_VISION_PROMPT: &str =
    "Convert everything visible in this image into Markdown plain text. \
Preserve headings, lists, tables, code blocks and emphasis with standard Markdown syntax. \
Render mathematical formulas as LaTeX math inside $...$ or $$...$$. \
Output only the Markdown text, with no prose, explanation or code fence wrapping the whole answer. \
If there is no readable content, output nothing.";

/// Recognize Markdown from one BGRA image via the configured vision model.
/// Blocking — call off the UI thread.
pub fn recognize_markdown(pixels: &[u8], width: u32, height: u32, stride: u32) -> Result<String> {
    let cfg = recognition_api()?;
    let image = crate::vision::image_data_url(pixels, width, height, stride)?;
    let body = serde_json::json!({
        "model": cfg.model,
        "messages": [
            { "role": "system", "content": MARKDOWN_VISION_PROMPT },
            { "role": "user", "content": [
                { "type": "text", "text": "Convert this image faithfully." },
                { "type": "image_url", "image_url": { "url": image } }
            ]}
        ],
        "temperature": 0,
    })
    .to_string();
    let url = endpoint(&cfg.base_url);
    let reply = post_json_vision(&url, &cfg.key, &body, cfg.timeout_seconds)?;
    message_content(&reply).ok_or_else(|| Error::new("识别服务没有返回 Markdown 内容"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_asks_for_markdown_only() {
        assert!(MARKDOWN_VISION_PROMPT.contains("Markdown"));
        assert!(MARKDOWN_VISION_PROMPT.contains("no prose"));
    }
}
