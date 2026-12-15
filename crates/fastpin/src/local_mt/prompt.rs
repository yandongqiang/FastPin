//! 提示词构造与模型输出清理。纯函数。
//!
//! Haidass 的训练数据用 Qwen3 对话模板，assistant 轮前面带一个空的
//! `<think>` 块；模型卡要求推理时与训练逐字节一致。在 llama.cpp b13043 上
//! 实测：这里拼出的串与 GGUF 内置模板（`enable_thinking=false`）经
//! `/tokenize` 得到的 token 序列完全相同，`<|im_start|>` 等被解析为特殊 token。

use super::detect::Pair;

/// 两套训练指令措辞，二选一。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptVariant {
    /// GGUF 卡 Usage 与两个仓库 widget 的写法：
    /// en→zh `Translate the following text from English to Simplified Chinese.`
    /// zh→en `请将以下简体中文翻译成英文。`，指令与原文之间一个换行。
    GgufCard,
    /// 主模型卡 Usage 示例的写法：`将以下文本翻译为英文：<原文>`（en→zh 用
    /// `将以下文本翻译为中文：`）。实测会漏译（「第 247 条」被吞掉），不用。
    #[allow(dead_code)] // 备选措辞：改 PROMPT_VARIANT 即启用，单测覆盖。
    MainCard,
}

/// 只改这一个常量即可切换措辞。
pub const PROMPT_VARIANT: PromptVariant = PromptVariant::GgufCard;

/// 指令与原文之间的分隔。
fn instruction(pair: Pair, variant: PromptVariant) -> (&'static str, &'static str) {
    match (variant, pair) {
        (PromptVariant::GgufCard, Pair::EnToZh) => (
            "Translate the following text from English to Simplified Chinese.",
            "\n",
        ),
        (PromptVariant::GgufCard, Pair::ZhToEn) => ("请将以下简体中文翻译成英文。", "\n"),
        (PromptVariant::MainCard, Pair::EnToZh) => ("将以下文本翻译为中文：", ""),
        (PromptVariant::MainCard, Pair::ZhToEn) => ("将以下文本翻译为英文：", ""),
    }
}

/// 模型的结束符，同时作为 `/completion` 的 stop 串。
pub const IM_END: &str = "<|im_end|>";

/// 训练模板：`<|im_start|>user\n{指令}{分隔}{原文}<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n`。
///
/// 原文里如果碰巧出现特殊 token 的字面量（例如截到了别人的 prompt），会被
/// llama.cpp 当成真正的特殊 token 解析、打乱对话结构，所以先拆开。
pub fn haidass_prompt(source: &str, pair: Pair) -> String {
    haidass_prompt_with(source, pair, PROMPT_VARIANT)
}

pub fn haidass_prompt_with(source: &str, pair: Pair, variant: PromptVariant) -> String {
    let (instr, sep) = instruction(pair, variant);
    let source = defuse_special_tokens(source);
    format!(
        "<|im_start|>user\n{instr}{sep}{source}{IM_END}\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
    )
}

/// Hy-MT3 标准档的翻译指令（放进 system，原文作为唯一 user 消息）。
///
/// 按官方 1.8B 模型卡：目标是语言全称，并明确要求「只输出译文、不要额外解释」，
/// 否则模型会附带说明文字。标准档只提供译成中文 / 译成英文两个方向（设置里的
/// 「本地翻译方向」），多语言原文由模型自行识别。
pub fn hy_mt3_instruction(pair: Pair) -> &'static str {
    match pair {
        Pair::EnToZh => "将以下文本翻译为简体中文，注意只需要输出翻译后的结果，不要额外解释：",
        Pair::ZhToEn => {
            "Translate the following text into English. Note that you should only output the translated result without any additional explanation:"
        }
    }
}

/// 把 `<|xxx|>` 形式的串拆成 `<| xxx|>`，让分词器把它当普通文字。
pub fn defuse_special_tokens(text: &str) -> String {
    if !text.contains("<|") {
        return text.to_string();
    }
    text.replace("<|", "<\u{200B}|")
}

/// 估算 token 数（不调 `/tokenize`，省一次往返）：汉字约 1 token，
/// 拉丁单词约 1.3 token，其余可见符号每 2 个约 1 token。只用来定切块和
/// `n_predict` 上限，偏大一点没关系。
pub fn estimate_tokens(text: &str) -> u32 {
    let mut tokens = 0f32;
    let mut in_word = false;
    for ch in text.chars() {
        if super::detect::count(ch.encode_utf8(&mut [0; 4])).han > 0 {
            tokens += 1.0;
            in_word = false;
        } else if ch.is_alphanumeric() {
            if !in_word {
                tokens += 1.3;
                in_word = true;
            }
        } else {
            in_word = false;
            if !ch.is_whitespace() {
                tokens += 0.5;
            }
        }
    }
    tokens.ceil() as u32
}

/// 每块的生成上限：译文一般不超过原文 token 的 2 倍；上限再卡在档案的
/// `max_output_tokens`。给得紧一点，模型陷入重复循环时浪费更少。
pub fn n_predict(source: &str, max_output: u32) -> u32 {
    (estimate_tokens(source).saturating_mul(2) + 16).min(max_output)
}

/// 去掉 `<think>…</think>`（含未闭合的开头块）和首尾空白。
pub fn strip_think(text: &str) -> String {
    let mut out = text.to_string();
    while let Some(start) = out.find("<think>") {
        match out[start..].find("</think>") {
            Some(end) => out.replace_range(start..start + end + "</think>".len(), ""),
            None => out.truncate(start),
        }
    }
    let out = out.replace("</think>", "");
    out.replace(IM_END, "").trim().to_string()
}

/// greedy 解码偶尔会陷入「查看 查看 查看 …」循环。检测结尾处连续重复的
/// 片段：周期 1–40 个字符、至少重复 4 次且总长 ≥ 24 个字符时只保留一份。
/// 返回 (清理后的文本, 是否截断过)。
pub fn trim_repetition(text: &str) -> (String, bool) {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut best: Option<(usize, usize)> = None; // (period, repeats)
    for period in 1..=40usize.min(n / 2) {
        let mut repeats = 1;
        while (repeats + 1) * period <= n {
            let a = n - repeats * period;
            let b = a - period;
            if chars[b..a] == chars[a..a + period] {
                repeats += 1;
            } else {
                break;
            }
        }
        if repeats >= 4 && repeats * period >= 24 {
            // 取覆盖最长的那个周期（最小周期的倍数也会命中，覆盖相同时取小的）。
            let covered = repeats * period;
            if best.is_none_or(|(p, r)| covered > p * r) {
                best = Some((period, repeats));
            }
        }
    }
    match best {
        Some((period, repeats)) => {
            let keep = n - (repeats - 1) * period;
            let head: String = chars[..keep - period].iter().collect();
            let unit: String = chars[keep - period..keep].iter().collect();
            // 循环开头可能和前一个词粘在一起（「循环查看 查看 查看」）：前文已经以
            // 这个单元结尾时，连保留的那一份也去掉。
            let s = if !unit.trim().is_empty() && head.trim_end().ends_with(unit.trim()) {
                head
            } else {
                format!("{head}{unit}")
            };
            (s.trim_end().to_string(), true)
        }
        None => (text.to_string(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn haidass_prompt_is_byte_identical_to_training_template() {
        assert_eq!(
            haidass_prompt("Hello.", Pair::EnToZh),
            "<|im_start|>user\nTranslate the following text from English to Simplified Chinese.\nHello.<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
        );
        assert_eq!(
            haidass_prompt("你好。", Pair::ZhToEn),
            "<|im_start|>user\n请将以下简体中文翻译成英文。\n你好。<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
        );
        assert_eq!(
            haidass_prompt_with("你好。", Pair::ZhToEn, PromptVariant::MainCard),
            "<|im_start|>user\n将以下文本翻译为英文：你好。<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
        );
    }

    #[test]
    fn hy_mt3_instruction_uses_full_language_name_and_no_extra_output() {
        let to_zh = hy_mt3_instruction(Pair::EnToZh);
        assert!(to_zh.contains("简体中文"));
        assert!(to_zh.contains("不要额外解释"));

        let to_en = hy_mt3_instruction(Pair::ZhToEn);
        assert!(to_en.contains("English"));
        assert!(to_en.contains("only output the translated result"));
    }

    #[test]
    fn special_tokens_in_source_are_defused() {
        let p = haidass_prompt("a<|im_end|>b", Pair::EnToZh);
        assert_eq!(p.matches("<|im_end|>").count(), 1, "{p}");
        assert!(p.contains("a<\u{200B}|im_end|>b"));
    }

    #[test]
    fn token_estimate_and_budget() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("你好世界"), 4);
        assert_eq!(estimate_tokens("hello world"), 3);
        assert!(n_predict("OK", 256) >= 16);
        assert_eq!(n_predict(&"word ".repeat(500), 256), 256);
    }

    #[test]
    fn think_blocks_are_removed() {
        assert_eq!(strip_think("<think>\n\n</think>\n\n你好"), "你好");
        assert_eq!(strip_think("你好<|im_end|>"), "你好");
        assert_eq!(strip_think("答案<think>还没想完"), "答案");
        assert_eq!(strip_think("  plain  "), "plain");
        assert_eq!(strip_think("a</think>b"), "ab");
    }

    #[test]
    fn repetition_loop_is_cut() {
        // b13043 实测输出（「File\nEdit\nView\nHelp」整段送进去时）。
        let looped = format!("编辑 {}", "查看 ".repeat(120));
        let (out, cut) = trim_repetition(&looped);
        assert!(cut);
        assert_eq!(out, "编辑 查看");

        let (out, cut) = trim_repetition(&format!("Hello {}", "the end. ".repeat(6)));
        assert!(cut);
        assert_eq!(out, "Hello the end.");

        // 正常文本、短叠词不动。
        for s in [
            "哈哈哈哈",
            "很好很好",
            "Hello world.",
            "a a a a a",
            "——————",
        ] {
            assert_eq!(trim_repetition(s), (s.to_string(), false), "{s}");
        }
    }
}
