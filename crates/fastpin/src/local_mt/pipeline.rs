//! 翻译主流程（与平台无关）：判方向 → 切块 → 逐块请求 → 清理 → 拼回。
//! 真正发请求的部分抽成 `Backend`，Windows 上是 llama-server 子进程，
//! harness 里可以换成对着 Linux 版 llama-server 的同一个 client。

use super::chunk::{self, Piece};
use super::client::Completion;
use super::detect::{self, Direction, Pair};
use super::profile::{ModelProfile, TemplateMode};
use super::prompt;

/// 翻译的输入形态，对应 `translate.rs` 的三个入口。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Plain,
    Markdown,
    HtmlTable,
}

/// 单次翻译最多多少块；轻量模型逐块请求，超过就提示改用云端或分段。
pub const MAX_PIECES: usize = 400;

/// 截断过的块末尾追加的提示。
pub const INCOMPLETE_NOTE: &str = "（部分译文可能不完整）";

pub trait Backend {
    /// 轻量档：把拼好的完整 prompt 送到 `/completion`。
    fn complete(&mut self, prompt: &str, n_predict: u32) -> Result<Completion, String>;

    /// 标准档（Jinja）：翻译指令进 system、原文作为唯一 user 消息，走
    /// `/v1/chat/completions`，由 GGUF 内置模板渲染。默认实现表示后端未接入。
    fn complete_chat(
        &mut self,
        _instruction: &str,
        _user: &str,
        _n_predict: u32,
    ) -> Result<Completion, String> {
        Err("该本地模型尚未接入。".into())
    }
}

/// 切块并判方向。方向只按要翻的文字判（HTML 标签、代码块里的英文不算），
/// 所以中文表格不会因为 `<td>` 被当成英文。
pub fn plan(
    profile: &ModelProfile,
    text: &str,
    kind: Kind,
    direction: Direction,
) -> Result<(Vec<Piece>, Pair), String> {
    let pieces = match kind {
        Kind::Plain => chunk::plain(text, profile.max_chunk_tokens),
        Kind::Markdown => chunk::markdown(text, profile.max_chunk_tokens),
        Kind::HtmlTable => chunk::html(text, profile.max_chunk_tokens),
    };
    if chunk::text_count(&pieces) > MAX_PIECES {
        return Err(format!(
            "文本过长：轻量模型一次最多翻译 {MAX_PIECES} 段，请缩小选区或改用云端 API。"
        ));
    }
    let pair = detect::resolve(&chunk::prose(&pieces).join("\n"), direction, profile.langs)?;
    Ok((pieces, pair))
}

pub fn translate(
    backend: &mut dyn Backend,
    profile: &ModelProfile,
    text: &str,
    kind: Kind,
    direction: Direction,
) -> Result<String, String> {
    if text.trim().is_empty() {
        return Err("原文为空。".into());
    }
    let (pieces, pair) = plan(profile, text, kind, direction)?;
    let mut incomplete = false;
    let out = translate_pieces(backend, profile, &pieces, pair, &mut incomplete)?;
    let mut result = chunk::assemble(&pieces, &out, pair == Pair::EnToZh);
    if incomplete {
        result.push('\n');
        result.push_str(INCOMPLETE_NOTE);
    }
    Ok(result)
}

fn translate_pieces(
    backend: &mut dyn Backend,
    profile: &ModelProfile,
    pieces: &[Piece],
    pair: Pair,
    incomplete: &mut bool,
) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for piece in pieces {
        match piece {
            Piece::Text(src) => {
                if !detect::needs_translation(src, pair) {
                    out.push(src.clone());
                    continue;
                }
                let (t, cut) = translate_one(backend, profile, src, pair)?;
                *incomplete |= cut;
                out.push(t);
            }
            Piece::Guarded {
                text,
                spans,
                fallback,
            } => {
                let prose = chunk::prose(fallback).join(" ");
                if !detect::needs_translation(&prose, pair) {
                    out.push(text.clone());
                    continue;
                }
                let (t, cut) = translate_one(backend, profile, text, pair)?;
                if !cut && chunk::spans_intact(&t, spans) {
                    out.push(t);
                    continue;
                }
                let sub = translate_pieces(backend, profile, fallback, pair, incomplete)?;
                out.push(chunk::assemble(fallback, &sub, pair == Pair::EnToZh));
            }
            _ => {}
        }
    }
    Ok(out)
}

fn translate_one(
    backend: &mut dyn Backend,
    profile: &ModelProfile,
    src: &str,
    pair: Pair,
) -> Result<(String, bool), String> {
    let n = prompt::n_predict(src, profile.max_output_tokens);
    let c = match profile.template {
        TemplateMode::RawQwen3 => {
            let p = prompt::haidass_prompt(src, pair);
            backend.complete(&p, n)?
        }
        TemplateMode::Jinja => {
            let instruction = prompt::hy_mt3_instruction(pair);
            backend.complete_chat(instruction, src, n)?
        }
    };
    let text = prompt::strip_think(&c.content);
    let (text, looped) = prompt::trim_repetition(&text);
    // 达到 n_predict 上限且不是循环：可能是真的没写完。
    let cut = looped || c.stop_type == "limit";
    if text.is_empty() {
        // 模型偶尔对单个符号/专名吐空结果：保留原文比给空行好。
        return Ok((src.to_string(), false));
    }
    Ok((text, cut))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_mt::profile::HAIDASS;

    struct Fake(Vec<String>);
    impl Backend for Fake {
        fn complete(&mut self, prompt: &str, _n: u32) -> Result<Completion, String> {
            self.0.push(prompt.to_string());
            let src = prompt
                .split('\n')
                .nth(2)
                .unwrap_or("")
                .trim_end_matches("<|im_end|>")
                .to_string();
            Ok(Completion {
                content: if src == "Loop" {
                    format!("循环{}", "查看 ".repeat(50))
                } else {
                    format!("<think>\n\n</think>\n\n[{src}]")
                },
                stop_type: if src == "Loop" {
                    "limit".into()
                } else {
                    "eos".into()
                },
            })
        }
    }

    #[test]
    fn plain_text_goes_line_by_line_and_keeps_target_lines() {
        let mut f = Fake(Vec::new());
        let out = translate(
            &mut f,
            &HAIDASS,
            "File\n文件\nEdit",
            Kind::Plain,
            Direction::Auto,
        )
        .unwrap();
        assert_eq!(out, "[File]\n文件\n[Edit]");
        assert_eq!(f.0.len(), 2, "中文行已是目标语言，不送模型");
        assert!(
            f.0[0]
                .contains("Translate the following text from English to Simplified Chinese.\nFile")
        );
    }

    #[test]
    fn loops_are_cut_and_flagged() {
        let mut f = Fake(Vec::new());
        let out = translate(&mut f, &HAIDASS, "Loop", Kind::Plain, Direction::Auto).unwrap();
        assert_eq!(out, format!("循环查看\n{INCOMPLETE_NOTE}"));
    }

    #[test]
    fn unsupported_language_never_reaches_backend() {
        let mut f = Fake(Vec::new());
        let err = translate(
            &mut f,
            &HAIDASS,
            "これは日本語です",
            Kind::Plain,
            Direction::Auto,
        )
        .unwrap_err();
        assert!(err.contains("仅支持中英互译"));
        assert!(f.0.is_empty());
    }

    #[test]
    fn guarded_markdown_line_falls_back_when_code_is_lost() {
        struct Lossy(Vec<String>);
        impl Backend for Lossy {
            fn complete(&mut self, prompt: &str, _n: u32) -> Result<Completion, String> {
                let src = prompt
                    .split('\n')
                    .nth(2)
                    .unwrap_or("")
                    .trim_end_matches("<|im_end|>");
                self.0.push(src.to_string());
                // 整行时把反引号吞掉，分段时正常。
                Ok(Completion {
                    content: format!("<{}>", src.replace('`', "")),
                    stop_type: "eos".into(),
                })
            }
        }
        let mut f = Lossy(Vec::new());
        let out = translate(
            &mut f,
            &HAIDASS,
            "- Press `F1` now",
            Kind::Markdown,
            Direction::Auto,
        )
        .unwrap();
        assert_eq!(out, "- <Press> `F1` <now>");
        assert_eq!(f.0, ["Press `F1` now", "Press", "now"]);

        let mut f = Fake(Vec::new());
        let out = translate(
            &mut f,
            &HAIDASS,
            "- Press `F1` now",
            Kind::Markdown,
            Direction::Auto,
        )
        .unwrap();
        assert_eq!(out, "- [Press `F1` now]");
    }

    #[test]
    fn html_direction_ignores_tags() {
        let mut f = Fake(Vec::new());
        let out = translate(
            &mut f,
            &HAIDASS,
            "<table><tr><td>名称</td><td>价格</td></tr></table>",
            Kind::HtmlTable,
            Direction::Auto,
        )
        .unwrap();
        assert_eq!(
            out,
            "<table><tr><td>[名称]</td><td>[价格]</td></tr></table>"
        );
        assert!(f.0[0].contains("请将以下简体中文翻译成英文。"));
    }

    /// 标准档后端：记录 (instruction, user)，回一个带 <think> 的译文，验证
    /// pipeline 走的是 chat 路径而非 /completion。
    struct ChatFake(Vec<(String, String)>);
    impl Backend for ChatFake {
        fn complete(&mut self, _prompt: &str, _n: u32) -> Result<Completion, String> {
            Err("标准档不应调用 /completion".into())
        }
        fn complete_chat(
            &mut self,
            instruction: &str,
            user: &str,
            _n: u32,
        ) -> Result<Completion, String> {
            self.0.push((instruction.to_string(), user.to_string()));
            Ok(Completion {
                content: format!("<think>\n\n</think>\n\n[{user}]"),
                stop_type: "eos".into(),
            })
        }
    }

    #[test]
    fn standard_tier_uses_chat_template() {
        let mut f = ChatFake(Vec::new());
        let p = crate::local_mt::profile::HY_MT3;
        let out = translate(&mut f, &p, "Hello", Kind::Plain, Direction::Auto).unwrap();
        assert_eq!(out, "[Hello]");
        assert_eq!(f.0.len(), 1);
        assert!(
            f.0[0].0.contains("简体中文"),
            "auto 下英文译成简体中文：{}",
            f.0[0].0
        );
        assert_eq!(f.0[0].1, "Hello");

        // 显式译成英文：中文原文走英文指令。
        let mut f = ChatFake(Vec::new());
        translate(&mut f, &p, "你好", Kind::Plain, Direction::ToEn).unwrap();
        assert_eq!(f.0.len(), 1);
        assert!(
            f.0[0]
                .0
                .contains("Translate the following text into English"),
            "译成英文用英文指令：{}",
            f.0[0].0
        );
        assert_eq!(f.0[0].1, "你好");
    }

    #[test]
    fn standard_tier_resolves_multilingual_source() {
        let mut f = ChatFake(Vec::new());
        let p = crate::local_mt::profile::HY_MT3;
        // 日文原文在标准档下不再被拒绝，按 auto 译成中文。
        translate(&mut f, &p, "これはテストです", Kind::Plain, Direction::Auto).unwrap();
        assert_eq!(f.0.len(), 1);
        assert!(f.0[0].0.contains("简体中文"));
        assert_eq!(f.0[0].1, "これはテストです");
    }
}
