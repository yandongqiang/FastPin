//! 原文语言判定：按字符所属文字统计，不做分词、不查词典。纯函数。
//! 轻量档只判中英并拒绝其他文字；标准档（Hy-MT3）允许任意语言，按方向设置
//! 决定译成中文还是英文。

use super::profile::LangSupport;

/// 判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Script {
    /// 以汉字为主（按简体中文处理；繁体也落在这里，模型效果会差）。
    Han,
    /// 以拉丁字母为主（按英文处理）。
    Latin,
    /// 日文假名 / 韩文 / 西里尔 / 阿拉伯 / 泰文等，轻量档不支持。
    Other(&'static str),
    /// 没有任何字母或汉字（纯数字、标点、空白）。
    None,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub han: usize,
    pub latin: usize,
    pub kana: usize,
    pub hangul: usize,
    pub cyrillic: usize,
    pub arabic: usize,
    pub thai: usize,
    pub other_letters: usize,
}

pub fn count(text: &str) -> Counts {
    let mut c = Counts::default();
    for ch in text.chars() {
        let u = ch as u32;
        match u {
            0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F => c.han += 1,
            0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => c.kana += 1,
            0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => c.hangul += 1,
            0x0400..=0x052F => c.cyrillic += 1,
            0x0600..=0x06FF | 0x0750..=0x077F => c.arabic += 1,
            0x0E00..=0x0E7F => c.thai += 1,
            _ if ch.is_ascii_alphabetic() => c.latin += 1,
            // 全角拉丁字母也算拉丁。
            0xFF21..=0xFF3A | 0xFF41..=0xFF5A => c.latin += 1,
            // 带变音的拉丁字母（é、ü…）。
            0x00C0..=0x024F => c.latin += 1,
            _ if ch.is_alphabetic() => c.other_letters += 1,
            _ => {}
        }
    }
    c
}

/// 判定一段文字的主要文字。
///
/// 规则：
/// - 假名或韩文占汉字的 20% 以上 → 日文 / 韩文（日文里汉字很多，所以按比例）。
/// - 其余非中英文字多于汉字 + 拉丁 → 对应语言。
/// - 汉字 ×2 ≥ 拉丁字母数 → 中文（一个汉字的信息量约等于几个字母；
///   「FastPin 是一款 Windows 截图工具」判为中文，「Click 设置 to open」判为英文）。
pub fn detect(text: &str) -> Script {
    let c = count(text);
    let cjk_marks = c.kana + c.hangul;
    if cjk_marks > 0 && cjk_marks * 5 >= c.han.max(1) {
        return Script::Other(if c.kana >= c.hangul {
            "日文"
        } else {
            "韩文"
        });
    }
    let others = [
        (c.cyrillic, "俄文等西里尔文字"),
        (c.arabic, "阿拉伯文"),
        (c.thai, "泰文"),
        (c.other_letters, "其他语言"),
    ];
    let main = c.han + c.latin;
    if let Some((n, name)) = others.iter().copied().max_by_key(|(n, _)| *n)
        && n > 0
        && n > main
    {
        return Script::Other(name);
    }
    if c.han == 0 && c.latin == 0 {
        return Script::None;
    }
    if c.han * 2 >= c.latin {
        Script::Han
    } else {
        Script::Latin
    }
}

/// 设置里的方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// 中文 → 英文，英文 → 中文。
    Auto,
    ToZh,
    ToEn,
}

impl Direction {
    pub fn from_config(value: &str) -> Self {
        match value.trim() {
            "zh-CN" | "zh" | "toZh" => Self::ToZh,
            "en" | "toEn" => Self::ToEn,
            _ => Self::Auto,
        }
    }
}

/// 实际翻译方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pair {
    EnToZh,
    ZhToEn,
}

impl Pair {
    /// 这个方向的目标文字。
    pub fn target(self) -> Script {
        match self {
            Pair::EnToZh => Script::Han,
            Pair::ZhToEn => Script::Latin,
        }
    }
}

/// 由整段原文、方向和档位决定方向；不支持的情况给出能直接显示的中文错误。
///
/// 轻量档（`ZhHansEn`）只做中英互译，遇到其他文字直接报错。标准档（`Multi`）
/// 是多语言模型：其他文字按方向设置译成中文或英文，`auto` 默认译成中文。
pub fn resolve(text: &str, direction: Direction, langs: LangSupport) -> Result<Pair, String> {
    let script = detect(text);
    match (script, direction, langs) {
        (Script::None, _, _) => Err("原文没有可翻译的文字。".into()),
        (Script::Other(name), _, LangSupport::ZhHansEn) => Err(format!(
            "轻量模型仅支持中英互译，原文看起来是{name}。可在 设置 → 翻译 → 本地翻译模型 换成标准・多语言模型，或改用云端 API。"
        )),
        // 标准档：日文 / 韩文 / 俄文等多语言原文，按方向译到中文或英文。
        (Script::Other(_), Direction::ToEn, LangSupport::Multi) => Ok(Pair::ZhToEn),
        (Script::Other(_), _, LangSupport::Multi) => Ok(Pair::EnToZh),
        (Script::Han, Direction::Auto | Direction::ToEn, _) => Ok(Pair::ZhToEn),
        (Script::Latin, Direction::Auto | Direction::ToZh, _) => Ok(Pair::EnToZh),
        (Script::Han, Direction::ToZh, _) => Err("原文已是中文，无需翻译成中文。".into()),
        (Script::Latin, Direction::ToEn, _) => Err("原文已是英文，无需翻译成英文。".into()),
    }
}

/// 一块是否需要送进模型：已经是目标文字、或者没有字母（纯数字/符号）的
/// 块原样保留。双语截图里另一种语言的行因此不会被「反向」翻译。
pub fn needs_translation(segment: &str, pair: Pair) -> bool {
    match detect(segment) {
        Script::None => false,
        s => s != pair.target(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_main_scripts() {
        assert_eq!(detect("Hello, world."), Script::Latin);
        assert_eq!(detect("你好，世界。"), Script::Han);
        assert_eq!(detect("FastPin 是一款 Windows 截图工具"), Script::Han);
        assert_eq!(detect("Click 设置 to open the window"), Script::Latin);
        assert_eq!(detect("OK 确定"), Script::Han);
        assert_eq!(detect("12:30 — 3.5%"), Script::None);
        assert_eq!(detect(""), Script::None);
        assert_eq!(detect("Café résumé"), Script::Latin);
    }

    #[test]
    fn detects_unsupported_languages() {
        assert_eq!(detect("これは日本語の文章です"), Script::Other("日文"));
        // 汉字很多的日文也要认出来。
        assert_eq!(
            detect("東京都千代田区で会議を開催します"),
            Script::Other("日文")
        );
        assert_eq!(detect("안녕하세요 세계"), Script::Other("韩文"));
        assert_eq!(detect("Привет мир"), Script::Other("俄文等西里尔文字"));
        assert_eq!(detect("مرحبا بالعالم"), Script::Other("阿拉伯文"));
        // 中文里夹一个假名不算日文。
        assert_eq!(
            detect("这是一个很长很长很长的中文句子，里面有个の字"),
            Script::Han
        );
    }

    #[test]
    fn resolves_direction() {
        use super::LangSupport;
        assert_eq!(
            resolve("Hello", Direction::Auto, LangSupport::ZhHansEn),
            Ok(Pair::EnToZh)
        );
        assert_eq!(
            resolve("你好", Direction::Auto, LangSupport::ZhHansEn),
            Ok(Pair::ZhToEn)
        );
        assert_eq!(
            resolve("Hello", Direction::ToZh, LangSupport::ZhHansEn),
            Ok(Pair::EnToZh)
        );
        assert_eq!(
            resolve("你好", Direction::ToEn, LangSupport::ZhHansEn),
            Ok(Pair::ZhToEn)
        );
        assert!(
            resolve("你好", Direction::ToZh, LangSupport::ZhHansEn)
                .unwrap_err()
                .contains("已是中文")
        );
        assert!(
            resolve("Hello", Direction::ToEn, LangSupport::ZhHansEn)
                .unwrap_err()
                .contains("已是英文")
        );
        let ja = resolve("これは日本語です", Direction::Auto, LangSupport::ZhHansEn).unwrap_err();
        assert!(ja.contains("仅支持中英互译") && ja.contains("日文"), "{ja}");
        assert!(resolve("123 456", Direction::Auto, LangSupport::ZhHansEn).is_err());
    }

    #[test]
    fn standard_tier_resolves_other_scripts() {
        use super::LangSupport;
        let multi = LangSupport::Multi;
        // 标准档接受多语言原文，按方向译到中文（默认）或英文。
        assert_eq!(
            resolve("これは日本語です", Direction::Auto, multi),
            Ok(Pair::EnToZh)
        );
        assert_eq!(
            resolve("Привет мир", Direction::ToZh, multi),
            Ok(Pair::EnToZh)
        );
        assert_eq!(
            resolve("안녕하세요", Direction::ToEn, multi),
            Ok(Pair::ZhToEn)
        );
        // 中英在标准档下方向不变。
        assert_eq!(resolve("Hello", Direction::Auto, multi), Ok(Pair::EnToZh));
        assert_eq!(resolve("你好", Direction::Auto, multi), Ok(Pair::ZhToEn));
        assert!(resolve("123", Direction::Auto, multi).is_err());
    }

    #[test]
    fn direction_config_values() {
        assert_eq!(Direction::from_config("auto"), Direction::Auto);
        assert_eq!(Direction::from_config(""), Direction::Auto);
        assert_eq!(Direction::from_config("zh-CN"), Direction::ToZh);
        assert_eq!(Direction::from_config("en"), Direction::ToEn);
        assert_eq!(Direction::from_config("ja"), Direction::Auto);
    }

    #[test]
    fn segments_already_in_target_are_kept() {
        assert!(needs_translation("Settings", Pair::EnToZh));
        assert!(!needs_translation("设置", Pair::EnToZh));
        assert!(!needs_translation("2026-12-07", Pair::EnToZh));
        assert!(needs_translation("设置", Pair::ZhToEn));
        assert!(!needs_translation("Settings", Pair::ZhToEn));
    }
}
