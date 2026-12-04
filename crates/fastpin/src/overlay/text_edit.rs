//! 文字草稿的纯编辑逻辑：插入点在缓冲区里的移动、删除、粘贴归一化，以及
//! 缓冲区下标和排版后视觉行（自动换行 + 显式换行）之间的换算。不依赖
//! GPUI，两个宿主（截图覆盖层、贴图编辑）通过 `TextDraft` 共用。
//!
//! 下标一律是 UTF-8 字节下标，并且总落在字符边界上。移动按 `char` 走，
//! 不按字素簇（组合 emoji 会被拆成几步，和退格一致）。

/// 草稿文字的上限（字节），和 Snow Shot 的 64 KiB 编辑上限一致；粘贴超出
/// 部分被截掉。导出 / 测量各自还有更大的保护上限。
pub const MAX_TEXT_BYTES: usize = 64 * 1024;

/// `caret` 之前一个字符的起点；已在开头时返回 0。
pub fn prev_boundary(text: &str, caret: usize) -> usize {
    let caret = clamp(text, caret);
    text[..caret]
        .char_indices()
        .next_back()
        .map_or(0, |(i, _)| i)
}

/// `caret` 之后一个字符的终点；已在末尾时返回 `text.len()`。
pub fn next_boundary(text: &str, caret: usize) -> usize {
    let caret = clamp(text, caret);
    text[caret..]
        .chars()
        .next()
        .map_or(text.len(), |c| caret + c.len_utf8())
}

/// 把任意下标收进 `[0, len]` 并退到字符边界。
pub fn clamp(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// 粘贴 / 插入的文本归一化：`\r\n` 和单独的 `\r` 变成 `\n`，Tab 变成空格，
/// 其余控制字符（含 NUL）丢掉。`room` 是还能放下的字节数，超出部分在
/// 字符边界上截断。
pub fn normalize_insert(text: &str, room: usize) -> String {
    let mut out = String::with_capacity(text.len().min(room));
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let c = match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                '\n'
            }
            '\t' => ' ',
            '\n' => '\n',
            c if c.is_control() => continue,
            c => c,
        };
        if out.len() + c.len_utf8() > room {
            break;
        }
        out.push(c);
    }
    out
}

/// 视觉行在缓冲区里的字节区间（不含换行符）。`lines` 是排版结果
/// （`TextLayout::lines`）：每段按 `\n` 拆开，段内再自动换行，行内容拼起来
/// 就是原文去掉换行符。排版和原文对不上时（老数据、截断）退回只按 `\n` 拆。
pub fn line_spans(text: &str, lines: &[String]) -> Vec<(usize, usize)> {
    let mut spans = Vec::with_capacity(lines.len().max(1));
    let mut pos = 0usize;
    let mut ok = true;
    for (i, line) in lines.iter().enumerate() {
        if !text[pos..].starts_with(line.as_str()) {
            ok = false;
            break;
        }
        let end = pos + line.len();
        spans.push((pos, end));
        pos = end;
        let rest = &text[pos..];
        if rest.starts_with("\r\n") {
            pos += 2;
        } else if rest.starts_with('\n') || rest.starts_with('\r') {
            pos += 1;
        } else if i + 1 < lines.len() && lines[i + 1].is_empty() && !rest.is_empty() {
            // 自动换行后面不会跟空行；空行只能来自换行符。对不上就放弃。
            ok = false;
            break;
        }
    }
    if ok && pos == text.len() && !spans.is_empty() {
        return spans;
    }
    // 退路：只按换行符拆。
    let mut spans = Vec::new();
    let mut start = 0usize;
    for (i, c) in text.char_indices() {
        if c == '\n' {
            let end = if text[..i].ends_with('\r') { i - 1 } else { i };
            spans.push((start, end));
            start = i + 1;
        }
    }
    spans.push((start, text.len()));
    spans
}

/// 插入点所在的视觉行和行内字节偏移。正好落在自动换行处时算下一行的
/// 行首（和常见编辑器一致）；落在换行符前算本行行尾。
pub fn caret_line_col(spans: &[(usize, usize)], caret: usize) -> (usize, usize) {
    if spans.is_empty() {
        return (0, 0);
    }
    for (i, &(start, end)) in spans.iter().enumerate() {
        let last = i + 1 == spans.len();
        // 下一行紧接着本行（自动换行，中间没有换行符）。
        let wrapped = !last && spans[i + 1].0 == end;
        if caret < end || (caret == end && !wrapped) || (caret >= start && last) {
            return (i, caret.clamp(start, end) - start);
        }
        if caret < spans[i + 1].0 && caret >= end {
            // 换行符中间（\r\n 之间），算本行行尾。
            return (i, end - start);
        }
    }
    let i = spans.len() - 1;
    (i, spans[i].1 - spans[i].0)
}

/// 视觉行 `line` 上第 `col_chars` 个字符处的下标（超出行尾取行尾）。
fn at_column(text: &str, span: (usize, usize), col_chars: usize) -> usize {
    let (start, end) = span;
    text[start..end]
        .char_indices()
        .nth(col_chars)
        .map_or(end, |(i, _)| start + i)
}

/// 上 / 下移一行：按字符列对齐（近似 Snow Shot 的 preferred_x，比例字体下
/// 会有少许偏差）。第一行再往上到开头，最后一行再往下到末尾。
pub fn vertical(text: &str, spans: &[(usize, usize)], caret: usize, down: bool) -> usize {
    if spans.is_empty() {
        return caret;
    }
    let (line, col) = caret_line_col(spans, caret);
    let (start, _) = spans[line];
    let col_chars = text[start..start + col].chars().count();
    if down {
        match spans.get(line + 1) {
            Some(&next) => at_column(text, next, col_chars),
            None => text.len(),
        }
    } else if line == 0 {
        0
    } else {
        at_column(text, spans[line - 1], col_chars)
    }
}

/// Home / End：插入点所在视觉行的行首 / 行尾。
pub fn line_edge(spans: &[(usize, usize)], caret: usize, end: bool) -> usize {
    if spans.is_empty() {
        return caret;
    }
    let (line, _) = caret_line_col(spans, caret);
    if end {
        spans[line].1
    } else {
        spans[line].0
    }
}

/// 选区 `sel`（缓冲区字节区间，已按前后排好）落在视觉行 `span` 上的部分，
/// 换成行内字节偏移；这一行没有选中的字时返回 `None`。实时预览画选区
/// 高亮用（导出从不画选区）。
pub fn selection_on_line(span: (usize, usize), sel: (usize, usize)) -> Option<(usize, usize)> {
    let (start, end) = span;
    let from = sel.0.max(start);
    let to = sel.1.min(end);
    (from < to).then(|| (from - start, to - start))
}

/// 点击的 y 落在第几行（行顶 `first_top`、行高 `line_height`，共 `rows` 行），
/// 收进 `[0, rows)`；行上方算第一行，行下方算最后一行。
pub fn row_at_y(first_top: f64, line_height: f64, rows: usize, y: f64) -> usize {
    if rows == 0 {
        return 0;
    }
    let lh = if line_height.is_finite() && line_height > 0.0 {
        line_height
    } else {
        1.0
    };
    let row = ((y - first_top) / lh).floor();
    if !row.is_finite() || row < 0.0 {
        0
    } else {
        (row as usize).min(rows - 1)
    }
}

/// 一行里离 `x`（相对行左边）最近的字符边界（行内字节偏移）。`width_of`
/// 量一段前缀的宽度，宽度随前缀单调不减，所以二分只量 O(log n) 次（贴图 /
/// 截图里点一下就量这几次，不会每帧都量）。
pub fn caret_at_x(line: &str, x: f64, width_of: impl Fn(&str) -> f64) -> usize {
    let mut cuts: Vec<usize> = line.char_indices().map(|(i, _)| i).collect();
    cuts.push(line.len());
    if !x.is_finite() || x <= 0.0 || cuts.len() == 1 {
        return 0;
    }
    // 最后一个前缀宽度 <= x 的边界。
    let (mut lo, mut hi) = (0usize, cuts.len() - 1);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if width_of(&line[..cuts[mid]]) <= x {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo + 1 >= cuts.len() {
        return cuts[lo];
    }
    let left = width_of(&line[..cuts[lo]]);
    let right = width_of(&line[..cuts[lo + 1]]);
    if x - left <= right - x {
        cuts[lo]
    } else {
        cuts[lo + 1]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn boundaries_step_over_multibyte_chars() {
        let t = "a中b";
        assert_eq!(next_boundary(t, 0), 1);
        assert_eq!(next_boundary(t, 1), 4);
        assert_eq!(prev_boundary(t, 4), 1);
        assert_eq!(prev_boundary(t, 0), 0);
        assert_eq!(next_boundary(t, t.len()), t.len());
        assert_eq!(clamp(t, 2), 1, "inside 中 falls back to its start");
        assert_eq!(clamp(t, 99), t.len());
    }

    #[test]
    fn paste_is_normalized_and_capped() {
        assert_eq!(normalize_insert("a\r\nb\rc\nd", 100), "a\nb\nc\nd");
        assert_eq!(normalize_insert("x\ty\u{0}z\u{7}", 100), "x yz");
        assert_eq!(
            normalize_insert("中文字", 7),
            "中文",
            "cut on a char boundary"
        );
        assert_eq!(normalize_insert("abc", 0), "");
    }

    #[test]
    fn spans_follow_wraps_and_newlines() {
        let t = "hello world\n\nab";
        let l = lines(&["hello ", "world", "", "ab"]);
        assert_eq!(line_spans(t, &l), vec![(0, 6), (6, 11), (12, 12), (13, 15)]);
        // 末尾换行：最后一行是空行。
        let t = "ab\n";
        assert_eq!(line_spans(t, &lines(&["ab", ""])), vec![(0, 2), (3, 3)]);
        // 排版缺失 / 对不上：退回按换行符拆。
        assert_eq!(line_spans("a\nb", &[]), vec![(0, 1), (2, 3)]);
        assert_eq!(line_spans("a\nb", &lines(&["x"])), vec![(0, 1), (2, 3)]);
        assert_eq!(line_spans("", &[]), vec![(0, 0)]);
        assert_eq!(
            line_spans("a\r\nb", &lines(&["a", "b"])),
            vec![(0, 1), (3, 4)]
        );
    }

    #[test]
    fn caret_at_a_wrap_goes_to_the_next_line_start() {
        let t = "hello world\n\nab";
        let s = line_spans(t, &lines(&["hello ", "world", "", "ab"]));
        assert_eq!(caret_line_col(&s, 0), (0, 0));
        assert_eq!(caret_line_col(&s, 3), (0, 3));
        assert_eq!(caret_line_col(&s, 6), (1, 0), "wrap point -> next line");
        assert_eq!(
            caret_line_col(&s, 11),
            (1, 5),
            "before newline -> end of line"
        );
        assert_eq!(caret_line_col(&s, 12), (2, 0), "empty line");
        assert_eq!(caret_line_col(&s, 13), (3, 0));
        assert_eq!(caret_line_col(&s, 15), (3, 2), "end of text");
        // 末尾换行后的插入点在新的空行上。
        let s = line_spans("ab\n", &lines(&["ab", ""]));
        assert_eq!(caret_line_col(&s, 3), (1, 0));
        assert_eq!(caret_line_col(&s, 2), (0, 2));
    }

    #[test]
    fn up_down_keep_the_column_and_clamp_at_the_ends() {
        let t = "abcd\nxy\n中文字";
        let s = line_spans(t, &lines(&["abcd", "xy", "中文字"]));
        assert_eq!(vertical(t, &s, 3, true), 7, "col 3 -> end of short line");
        assert_eq!(vertical(t, &s, 6, true), 8 + 3, "col 1 -> after 中");
        assert_eq!(
            vertical(t, &s, 8 + 6, false),
            7,
            "col 2 on 中文|字 -> end of xy"
        );
        assert_eq!(vertical(t, &s, 2, false), 0, "first line up -> start");
        assert_eq!(vertical(t, &s, 11, true), t.len(), "last line down -> end");
    }

    #[test]
    fn home_end_use_the_visual_line() {
        let t = "hello world";
        let s = line_spans(t, &lines(&["hello ", "world"]));
        assert_eq!(line_edge(&s, 8, false), 6);
        assert_eq!(line_edge(&s, 8, true), 11);
        assert_eq!(line_edge(&s, 2, true), 6);
    }

    #[test]
    fn selection_is_cut_per_line() {
        // "hello " | "world" | "" | "ab" 里选中 3..14（"lo world\n\na"）。
        let t = "hello world\n\nab";
        let s = line_spans(t, &lines(&["hello ", "world", "", "ab"]));
        let sel = (3, 14);
        let cut: Vec<_> = s.iter().map(|&sp| selection_on_line(sp, sel)).collect();
        assert_eq!(cut, vec![Some((3, 6)), Some((0, 5)), None, Some((0, 1))]);
        assert_eq!(selection_on_line((0, 5), (5, 5)), None, "empty selection");
    }

    #[test]
    fn rows_clamp_above_and_below() {
        assert_eq!(row_at_y(100.0, 20.0, 3, 50.0), 0);
        assert_eq!(row_at_y(100.0, 20.0, 3, 100.0), 0);
        assert_eq!(row_at_y(100.0, 20.0, 3, 125.0), 1);
        assert_eq!(row_at_y(100.0, 20.0, 3, 999.0), 2);
        assert_eq!(row_at_y(100.0, 0.0, 3, 101.5), 1, "bad line height -> 1px");
        assert_eq!(row_at_y(0.0, 20.0, 0, 10.0), 0);
    }

    #[test]
    fn click_x_picks_the_nearest_boundary() {
        // 拉丁 10px / 汉字 20px。
        let w = |s: &str| {
            s.chars()
                .map(|c| if (c as u32) >= 0x2E80 { 20.0 } else { 10.0 })
                .sum::<f64>()
        };
        let line = "ab中c";
        assert_eq!(caret_at_x(line, -5.0, w), 0);
        assert_eq!(caret_at_x(line, 4.0, w), 0);
        assert_eq!(caret_at_x(line, 6.0, w), 1);
        assert_eq!(caret_at_x(line, 21.0, w), 2, "just past b");
        assert_eq!(caret_at_x(line, 29.0, w), 2, "left half of 中");
        assert_eq!(caret_at_x(line, 31.0, w), 5, "right half of 中");
        assert_eq!(caret_at_x(line, 44.0, w), 5);
        assert_eq!(caret_at_x(line, 46.0, w), line.len());
        assert_eq!(caret_at_x(line, 999.0, w), line.len());
        assert_eq!(caret_at_x("", 10.0, w), 0);
    }
}
