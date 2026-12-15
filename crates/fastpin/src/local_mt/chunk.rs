//! 把原文切成「要翻的块」和「原样保留的部分」，翻完再按原顺序拼回。
//! 纯函数，不调模型。
//!
//! 轻量模型是句子级训练的：整段多行文字送进去会漏行、甚至陷入重复循环
//! （b13043 实测「File\nEdit\nView\nHelp」→「编辑 查看 查看 …」），所以：
//! - 纯文本：OCR 折行的长句先拼回一句，菜单/列表这类短行逐行翻；超过
//!   `max_tokens` 的块再按句切。
//! - Markdown：逐行，代码块、行内代码、公式、链接地址、标记前缀原样保留。
//! - HTML 表格：只翻标签之间的文字节点，标签和属性原样保留。

use super::prompt::estimate_tokens;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// 原样输出。
    Keep(String),
    /// 送进模型翻译。
    Text(String),
    /// 同一段里按句切开的两块之间的间隔：译成英文时是一个空格，译成中文时为空。
    Gap,
    /// 含行内代码 / 链接地址 / 标签的一行 Markdown：先整行送模型（上下文
    /// 完整、译文通顺），译文里 `spans` 必须原样都在；缺了任何一个就退回
    /// `fallback`（只翻代码之间的文字，结构一定保住）。
    Guarded {
        text: String,
        spans: Vec<String>,
        fallback: Vec<Piece>,
    },
}

/// 把翻好的块按顺序拼回去。`translated` 与 `pieces` 中的 `Text` /
/// `Guarded` 按顺序一一对应（`Guarded` 的那一项是调用方定好的最终文本）。
pub fn assemble(pieces: &[Piece], translated: &[String], target_is_zh: bool) -> String {
    let mut out = String::new();
    let mut it = translated.iter();
    for piece in pieces {
        match piece {
            Piece::Keep(s) => out.push_str(s),
            Piece::Text(_) | Piece::Guarded { .. } => {
                if let Some(t) = it.next() {
                    out.push_str(t);
                }
            }
            Piece::Gap => {
                if !target_is_zh {
                    out.push(' ');
                }
            }
        }
    }
    out
}

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32, 0x3000..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF)
}

/// 显示宽度（全角 2，半角 1），用来判断一行是不是「写满了折过来的」。
fn width(s: &str) -> usize {
    s.chars().map(|c| if is_cjk(c) { 2 } else { 1 }).sum()
}

fn ends_sentence(line: &str) -> bool {
    line.trim_end()
        .chars()
        .last()
        .is_some_and(|c| ".!?。！？：:；;…\"”'’)）】」』".contains(c))
}

/// 列表项、编号、项目符号开头的行不和上一行拼。
fn starts_item(line: &str) -> bool {
    let t = line.trim_start();
    match t.chars().next() {
        Some('-' | '*' | '•' | '·' | '+' | '●' | '○' | '■' | '□' | '▪' | '►' | '>' | '#') => {
            true
        }
        Some(c) if c.is_ascii_digit() => {
            let rest: String = t
                .chars()
                .skip_while(|c| c.is_ascii_digit())
                .take(1)
                .collect();
            matches!(rest.as_str(), "." | ")" | "、" | "）")
        }
        _ => false,
    }
}

/// 两行拼接时中间放什么：中文接中文不加空格，英文行尾连字符接小写开头去掉连字符。
fn join_lines(a: &str, b: &str) -> String {
    let a = a.trim_end();
    let b = b.trim_start();
    let last = a.chars().last();
    let first = b.chars().next();
    match (last, first) {
        (Some(l), Some(f)) if is_cjk(l) && is_cjk(f) => format!("{a}{b}"),
        (Some('-'), Some(f))
            if f.is_lowercase() && a.chars().rev().nth(1).is_some_and(|c| c.is_alphabetic()) =>
        {
            format!("{}{b}", &a[..a.len() - 1])
        }
        _ => format!("{a} {b}"),
    }
}

/// 纯文本切块。
pub fn plain(text: &str, max_tokens: u32) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut i = 0;
    while i < lines.len() {
        // 空行原样保留。
        if lines[i].trim().is_empty() {
            push_keep(&mut pieces, lines[i]);
            i += 1;
            continue;
        }
        // 收集一个段落（连续的非空行）。
        let start = i;
        while i < lines.len() && !lines[i].trim().is_empty() {
            i += 1;
        }
        paragraph(&lines[start..i], max_tokens, &mut pieces);
    }
    pieces
}

fn paragraph(lines: &[&str], max_tokens: u32, pieces: &mut Vec<Piece>) {
    let bodies: Vec<&str> = lines
        .iter()
        .map(|l| l.trim_end_matches(['\n', '\r']))
        .collect();
    let max_w = bodies.iter().map(|l| width(l.trim())).max().unwrap_or(0);
    let mut k = 0;
    while k < bodies.len() {
        let indent_len = bodies[k].len() - bodies[k].trim_start().len();
        push_keep(pieces, &bodies[k][..indent_len]);
        let mut seg = bodies[k].trim().to_string();
        let mut last = k;
        // OCR 折行：本行写到了接近段落最宽处、没有句末标点、下一行不是列表项。
        while last + 1 < bodies.len() {
            let cur = bodies[last].trim();
            let next = bodies[last + 1];
            let w = width(cur);
            let wrapped =
                w >= 24 && w * 10 >= max_w * 6 && !ends_sentence(cur) && !starts_item(next);
            if !wrapped {
                break;
            }
            seg = join_lines(&seg, next);
            last += 1;
        }
        sentences(&seg, max_tokens, pieces);
        // 行尾换行符（含 \r\n）原样保留。
        let ending = &lines[last][bodies[last].len()..];
        push_keep(pieces, ending);
        k = last + 1;
    }
}

/// 按句切，并把短句合并到不超过 `max_tokens` 的块。
pub fn sentences(seg: &str, max_tokens: u32, pieces: &mut Vec<Piece>) {
    if estimate_tokens(seg) <= max_tokens {
        pieces.push(Piece::Text(seg.to_string()));
        return;
    }
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = seg.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        cur.push(ch);
        let next = chars.get(idx + 1).copied();
        let boundary = match ch {
            '。' | '！' | '？' | '；' | '…' => true,
            '.' | '!' | '?' | ';' => next.is_none_or(|n| n.is_whitespace()),
            _ => false,
        };
        if boundary {
            parts.push(std::mem::take(&mut cur));
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur);
    }
    // 合并短句；单句仍超长时按空白/逗号硬切。
    let mut chunk = String::new();
    let mut first = true;
    let flush = |chunk: &mut String, pieces: &mut Vec<Piece>, first: &mut bool| {
        let t = chunk.trim();
        if !t.is_empty() {
            if !*first {
                pieces.push(Piece::Gap);
            }
            pieces.push(Piece::Text(t.to_string()));
            *first = false;
        }
        chunk.clear();
    };
    for part in parts {
        if estimate_tokens(&part) > max_tokens {
            flush(&mut chunk, pieces, &mut first);
            for hard in hard_split(&part, max_tokens) {
                chunk = hard;
                flush(&mut chunk, pieces, &mut first);
            }
            continue;
        }
        let candidate = format!("{chunk}{part}");
        if estimate_tokens(&candidate) > max_tokens {
            flush(&mut chunk, pieces, &mut first);
            chunk = part;
        } else {
            chunk = candidate;
        }
    }
    flush(&mut chunk, pieces, &mut first);
}

fn hard_split(part: &str, max_tokens: u32) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in part.chars() {
        cur.push(ch);
        let soft = ch.is_whitespace() || "，,、".contains(ch);
        if (soft && estimate_tokens(&cur) >= max_tokens * 3 / 4)
            || estimate_tokens(&cur) >= max_tokens
        {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

fn push_keep(pieces: &mut Vec<Piece>, s: &str) {
    if s.is_empty() {
        return;
    }
    if let Some(Piece::Keep(prev)) = pieces.last_mut() {
        prev.push_str(s);
    } else {
        pieces.push(Piece::Keep(s.to_string()));
    }
}

/// 一段行内文字里需要原样保留的片段：`code`、$公式$、$$公式$$、链接/图片
/// 的 `(地址)`、HTML 标签。其余文字送去翻译。
fn inline(text: &str, max_tokens: u32, pieces: &mut Vec<Piece>) {
    let whole = text.trim();
    let lead = text.len() - text.trim_start().len();
    let mut sub = Vec::new();
    let spans: Vec<String> = inline_split(whole, max_tokens, &mut sub)
        .into_iter()
        .filter(|s| s.chars().count() > 2)
        .collect();
    push_keep(pieces, &text[..lead]);
    let has_prose = sub.iter().any(|p| matches!(p, Piece::Text(_)));
    if spans.is_empty() || !has_prose || estimate_tokens(whole) > max_tokens {
        for p in sub {
            match p {
                Piece::Keep(s) => push_keep(pieces, &s),
                other => pieces.push(other),
            }
        }
    } else {
        pieces.push(Piece::Guarded {
            text: whole.to_string(),
            spans,
            fallback: sub,
        });
    }
    push_keep(pieces, &text[lead + whole.len()..]);
}

/// 把行内文字切成要翻的部分和要保留的片段，返回保留的片段。
fn inline_split(text: &str, max_tokens: u32, pieces: &mut Vec<Piece>) -> Vec<String> {
    let mut spans = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut start = 0;
    let flush_text = |from: usize, to: usize, pieces: &mut Vec<Piece>| {
        let s = &text[from..to];
        if s.trim().is_empty() {
            push_keep(pieces, s);
            return;
        }
        let lead = s.len() - s.trim_start().len();
        let trail = s.len() - s.trim_end().len();
        push_keep(pieces, &s[..lead]);
        sentences(s.trim(), max_tokens, pieces);
        push_keep(pieces, &s[s.len() - trail..]);
    };
    while i < bytes.len() {
        let close = match bytes[i] {
            b'`' => {
                let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                let fence = &text[i..i + ticks];
                text[i + ticks..].find(fence).map(|p| i + ticks + p + ticks)
            }
            b'$' => {
                let dollars = if bytes.get(i + 1) == Some(&b'$') {
                    2
                } else {
                    1
                };
                let fence = &text[i..i + dollars];
                text[i + dollars..]
                    .find(fence)
                    .map(|p| i + dollars + p + dollars)
            }
            b']' if bytes.get(i + 1) == Some(&b'(') => text[i..].find(')').map(|p| i + p + 1),
            // `[链接文字](地址)` / `![图片说明](地址)` 的开头标记。
            b'[' if text[i..].contains("](") => Some(i + 1),
            b'!' if bytes.get(i + 1) == Some(&b'[') && text[i..].contains("](") => Some(i + 2),
            b'<' if bytes
                .get(i + 1)
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'/') =>
            {
                text[i..]
                    .find('>')
                    .filter(|&p| !text[i + 1..i + p].contains('<'))
                    .map(|p| i + p + 1)
            }
            _ => None,
        };
        match close {
            Some(end) => {
                flush_text(start, i, pieces);
                push_keep(pieces, &text[i..end]);
                spans.push(text[i..end].to_string());
                i = end;
                start = end;
            }
            None => {
                i += text[i..].chars().next().map_or(1, char::len_utf8);
            }
        }
    }
    flush_text(start, text.len(), pieces);
    spans
}

/// Markdown 行首标记：缩进、`#`、`>`、列表符、编号、任务框。
fn md_prefix(line: &str) -> usize {
    let mut i = line.len() - line.trim_start().len();
    let rest = &line[i..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && rest[hashes..].starts_with(' ') {
        return i + hashes + 1;
    }
    loop {
        let rest = &line[i..];
        if let Some(r) = rest.strip_prefix("> ") {
            i = line.len() - r.len();
            continue;
        }
        if let Some(r) = [
            "- [ ] ", "- [x] ", "- [X] ", "* [ ] ", "* [x] ", "- ", "* ", "+ ",
        ]
        .iter()
        .find_map(|p| rest.strip_prefix(p))
        {
            i = line.len() - r.len();
            continue;
        }
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && (rest[digits..].starts_with(". ") || rest[digits..].starts_with(") ")) {
            i += digits + 2;
            continue;
        }
        return i;
    }
}

/// Markdown 切块。
pub fn markdown(text: &str, max_tokens: u32) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut in_fence = false;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let ending = &line[body.len()..];
        let trimmed = body.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            push_keep(&mut pieces, line);
            continue;
        }
        if in_fence || trimmed.is_empty() || trimmed.starts_with("$$") {
            push_keep(&mut pieces, line);
            continue;
        }
        if trimmed.starts_with('|') {
            table_row(body, max_tokens, &mut pieces);
            push_keep(&mut pieces, ending);
            continue;
        }
        let p = md_prefix(body);
        push_keep(&mut pieces, &body[..p]);
        inline(&body[p..], max_tokens, &mut pieces);
        push_keep(&mut pieces, ending);
    }
    pieces
}

/// `| a | b |`：分隔行（`|---|:--:|`）原样，其余逐个单元格翻。
fn table_row(row: &str, max_tokens: u32, pieces: &mut Vec<Piece>) {
    let is_rule = row
        .chars()
        .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'));
    if is_rule {
        push_keep(pieces, row);
        return;
    }
    let mut first = true;
    for cell in row.split('|') {
        if !first {
            push_keep(pieces, "|");
        }
        first = false;
        inline(cell, max_tokens, pieces);
    }
}

/// HTML 表格片段：标签原样，标签之间的文字逐个翻。
pub fn html(text: &str, max_tokens: u32) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        match rest.find('<') {
            Some(0) => {
                let end = rest.find('>').map_or(rest.len(), |p| p + 1);
                push_keep(&mut pieces, &rest[..end]);
                rest = &rest[end..];
            }
            Some(p) => {
                text_node(&rest[..p], max_tokens, &mut pieces);
                rest = &rest[p..];
            }
            None => {
                text_node(rest, max_tokens, &mut pieces);
                rest = "";
            }
        }
    }
    pieces
}

fn text_node(s: &str, max_tokens: u32, pieces: &mut Vec<Piece>) {
    if s.trim().is_empty() {
        push_keep(pieces, s);
        return;
    }
    let lead = s.len() - s.trim_start().len();
    let trail = s.len() - s.trim_end().len();
    push_keep(pieces, &s[..lead]);
    sentences(s.trim(), max_tokens, pieces);
    push_keep(pieces, &s[s.len() - trail..]);
}

/// 要翻的块数，超过上限直接拒绝（轻量模型逐块请求，太多会很慢）。
pub fn text_count(pieces: &[Piece]) -> usize {
    pieces
        .iter()
        .filter(|p| matches!(p, Piece::Text(_) | Piece::Guarded { .. }))
        .count()
}

/// 要翻的正文（判方向用）：`Guarded` 取去掉代码后的部分。
pub fn prose(pieces: &[Piece]) -> Vec<&str> {
    let mut out = Vec::new();
    for p in pieces {
        match p {
            Piece::Text(t) => out.push(t.as_str()),
            Piece::Guarded { fallback, .. } => out.extend(prose(fallback)),
            _ => {}
        }
    }
    out
}

/// 整行译文是否把所有保留片段原样带回来了。
pub fn spans_intact(translated: &str, spans: &[String]) -> bool {
    spans.iter().all(|s| translated.contains(s.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(p: &[Piece]) -> Vec<&str> {
        prose(p)
    }

    /// 用「原文转大写」当翻译、`Guarded` 走退回路径，检查拼回去的结构。
    fn roundtrip(p: &[Piece], zh: bool) -> String {
        let t: Vec<String> = p
            .iter()
            .filter_map(|p| match p {
                Piece::Text(s) => Some(s.to_uppercase()),
                Piece::Guarded { fallback, .. } => Some(roundtrip(fallback, zh)),
                _ => None,
            })
            .collect();
        assemble(p, &t, zh)
    }

    #[test]
    fn short_lines_are_translated_one_by_one() {
        let p = plain("File\nEdit\nView\nHelp", 200);
        assert_eq!(texts(&p), ["File", "Edit", "View", "Help"]);
        assert_eq!(roundtrip(&p, true), "FILE\nEDIT\nVIEW\nHELP");
    }

    #[test]
    fn ocr_wrapped_sentence_is_joined() {
        let src = "Open the settings window, then choose the\nText Recognition page and select the local\nengine.";
        let p = plain(src, 200);
        assert_eq!(
            texts(&p),
            [
                "Open the settings window, then choose the Text Recognition page and select the local engine."
            ]
        );
        let zh = "截图完成后可以直接在图片上添加箭头和文字\n标注，也可以把图片固定在屏幕上。";
        assert_eq!(
            texts(&plain(zh, 200)),
            ["截图完成后可以直接在图片上添加箭头和文字标注，也可以把图片固定在屏幕上。"]
        );
    }

    #[test]
    fn sentence_end_and_list_items_break_lines() {
        let src =
            "This is the first full sentence of the text.\nThis is the second full sentence here.";
        assert_eq!(texts(&plain(src, 200)).len(), 2);
        let list = "Features of the application include the following:\n- pinning screenshots on top\n- OCR";
        assert_eq!(texts(&plain(list, 200)).len(), 3);
    }

    #[test]
    fn blank_lines_indent_and_crlf_are_kept() {
        let src = "  Hello\r\n\r\nWorld\n";
        let p = plain(src, 200);
        assert_eq!(texts(&p), ["Hello", "World"]);
        assert_eq!(roundtrip(&p, false), "  HELLO\r\n\r\nWORLD\n");
    }

    #[test]
    fn long_segments_are_split_by_sentence() {
        let s = "This is a sentence with some words in it. ".repeat(20);
        let p = plain(s.trim(), 40);
        let t = texts(&p);
        assert!(t.len() > 1);
        assert!(t.iter().all(|c| estimate_tokens(c) <= 40), "{t:?}");
        // 译成英文时块之间补空格，译成中文时不补。
        assert!(roundtrip(&p, false).contains(". THIS"));
        assert!(roundtrip(&p, true).contains(".THIS"));
        // 3.14 不是句末。
        let mut v = Vec::new();
        sentences(
            &format!("{} Pi is 3.14 exactly.", "word ".repeat(60)),
            40,
            &mut v,
        );
        assert!(texts(&v).iter().all(|t| !t.starts_with("14")));
    }

    #[test]
    fn markdown_keeps_syntax() {
        let md = "# Title\n\n- item one\n1. step `cargo build` done\n```\ncode here\n```\n[link text](https://x.y/z) and $a+b$\n| A | B |\n|---|---|\n| cell | two |\n";
        let p = markdown(md, 200);
        let t = texts(&p);
        assert!(t.contains(&"Title"));
        assert!(t.contains(&"item one"));
        assert!(t.contains(&"step"));
        assert!(t.contains(&"done"));
        assert!(
            !t.iter()
                .any(|s| s.contains("code here") || s.contains("cargo") || s.contains("https"))
        );
        assert!(t.contains(&"cell"));
        let out = roundtrip(&p, false);
        assert_eq!(
            out,
            "# TITLE\n\n- ITEM ONE\n1. STEP `cargo build` DONE\n```\ncode here\n```\n[LINK TEXT](https://x.y/z) AND $a+b$\n| A | B |\n|---|---|\n| CELL | TWO |\n"
        );
    }

    #[test]
    fn inline_code_lines_are_guarded() {
        let p = markdown("- Press `F1` to take a screenshot.\n", 200);
        let Some(Piece::Guarded { text, spans, .. }) =
            p.iter().find(|p| matches!(p, Piece::Guarded { .. }))
        else {
            panic!("{p:?}");
        };
        assert_eq!(text, "Press `F1` to take a screenshot.");
        assert_eq!(spans, &["`F1`"]);
        assert!(spans_intact("按 `F1` 截图。", spans));
        assert!(!spans_intact("按 F1 截图。", spans));
        // 只有代码、没有文字的行不送模型。
        assert!(texts(&markdown("`cargo build`\n", 200)).is_empty());
    }

    #[test]
    fn html_keeps_tags_and_attributes() {
        let h = "<table><tr><td rowspan=\"2\">Name</td><td> Total price </td></tr></table>";
        let p = html(h, 200);
        assert_eq!(texts(&p), ["Name", "Total price"]);
        assert_eq!(
            roundtrip(&p, true),
            "<table><tr><td rowspan=\"2\">NAME</td><td> TOTAL PRICE </td></tr></table>"
        );
    }
}
