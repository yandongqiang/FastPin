//! 表格识别的纯逻辑核心：文档模型、解析、编辑原语与导出。
//!
//! 模型参照 snow-shot 的 `ScreenshotTableDocument`：一个“锚点网格”，每个格子
//! 要么是单元格本身，要么指向左上角的合并锚点。合并 / 拆分 / 清空都在这套
//! 网格上做，导出 HTML / TSV / XLSX 也只依赖它。本模块不依赖 GPUI / Win32 /
//! 网络，所有行为都用单元测试覆盖。
//!
//! 限制与 snow-shot 一致：最多 256 行 / 256 列 / 16384 格，单格文本 32767 字符，
//! 防止视觉模型返回畸形表格时 DoS。

use std::fmt::Write as _;

/// 与 snow-shot 一致的安全上限。
pub const MAX_ROWS: usize = 256;
pub const MAX_COLS: usize = 256;
pub const MAX_CELLS: usize = 16_384;
pub const MAX_CELL_TEXT: usize = 32_767;

/// 表格中的矩形选区（闭区间）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableRange {
    pub top: usize,
    pub left: usize,
    pub bottom: usize,
    pub right: usize,
}

impl TableRange {
    pub fn new(top: usize, left: usize, bottom: usize, right: usize) -> Self {
        Self {
            top,
            left,
            bottom,
            right,
        }
    }
    pub fn is_valid(&self) -> bool {
        self.bottom >= self.top && self.right >= self.left
    }
    pub fn rows(&self) -> usize {
        if self.is_valid() {
            self.bottom - self.top + 1
        } else {
            0
        }
    }
    pub fn cols(&self) -> usize {
        if self.is_valid() {
            self.right - self.left + 1
        } else {
            0
        }
    }
    pub fn contains(&self, row: usize, col: usize) -> bool {
        row >= self.top && row <= self.bottom && col >= self.left && col <= self.right
    }
}

/// 一个单元格。`row_span` / `col_span` 为合并跨度，1×1 表示普通格。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableCell {
    pub text: String,
    pub row_span: usize,
    pub col_span: usize,
    pub header: bool,
}

impl TableCell {
    pub fn new(text: impl Into<String>, header: bool) -> Self {
        Self {
            text: text.into(),
            row_span: 1,
            col_span: 1,
            header,
        }
    }
    fn empty(header: bool) -> Self {
        Self::new(String::new(), header)
    }
}

/// 网格中的槽位。`anchor` 指向单元格左上角；自身不是锚点时 `cell` 为空。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Slot {
    cell: TableCell,
    anchor_row: usize,
    anchor_col: usize,
    is_anchor: bool,
}

impl Slot {
    fn own(cell: TableCell, row: usize, col: usize) -> Self {
        Self {
            cell,
            anchor_row: row,
            anchor_col: col,
            is_anchor: true,
        }
    }
    fn ref_to(row: usize, col: usize) -> Self {
        Self {
            cell: TableCell::empty(false),
            anchor_row: row,
            anchor_col: col,
            is_anchor: false,
        }
    }
}

/// 表格文档：锚点网格 + 首行是否为表头。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableDoc {
    slots: Vec<Vec<Slot>>,
    first_row_is_header: bool,
}

impl TableDoc {
    /// 新建指定行列的空表格。
    pub fn new(rows: usize, cols: usize, first_row_is_header: bool) -> Option<Self> {
        if rows == 0 || cols == 0 || rows > MAX_ROWS || cols > MAX_COLS {
            return None;
        }
        if rows.saturating_mul(cols) > MAX_CELLS {
            return None;
        }
        let mut slots = Vec::with_capacity(rows);
        for r in 0..rows {
            let mut line = Vec::with_capacity(cols);
            for c in 0..cols {
                let header = first_row_is_header && r == 0;
                line.push(Slot::own(TableCell::empty(header), r, c));
            }
            slots.push(line);
        }
        Some(Self {
            slots,
            first_row_is_header,
        })
    }

    pub fn rows(&self) -> usize {
        self.slots.len()
    }
    pub fn cols(&self) -> usize {
        self.slots.first().map_or(0, Vec::len)
    }
    pub fn is_empty(&self) -> bool {
        self.rows() == 0 || self.cols() == 0
    }
    pub fn first_row_is_header(&self) -> bool {
        self.first_row_is_header
    }

    /// 给定格子所属的锚点坐标。
    pub fn anchor_at(&self, row: usize, col: usize) -> Option<(usize, usize)> {
        let slot = self.slots.get(row)?.get(col)?;
        Some((slot.anchor_row, slot.anchor_col))
    }
    pub fn is_anchor(&self, row: usize, col: usize) -> bool {
        self.slots
            .get(row)
            .and_then(|line| line.get(col))
            .is_some_and(|s| s.is_anchor)
    }
    /// 取格子实际显示的单元格（跟随锚点）。
    pub fn cell(&self, row: usize, col: usize) -> Option<&TableCell> {
        let (ar, ac) = self.anchor_at(row, col)?;
        self.slots.get(ar)?.get(ac).map(|s| &s.cell)
    }
    pub fn cell_text(&self, row: usize, col: usize) -> &str {
        self.cell(row, col).map_or("", |c| c.text.as_str())
    }
    /// 返回该格子（合并格则整个合并区域）的矩形范围。
    pub fn span_range_at(&self, row: usize, col: usize) -> Option<TableRange> {
        let (ar, ac) = self.anchor_at(row, col)?;
        let cell = self.slots.get(ar)?.get(ac)?;
        Some(TableRange::new(
            ar,
            ac,
            ar + cell.cell.row_span - 1,
            ac + cell.cell.col_span - 1,
        ))
    }

    /// 把任意选区扩展到完整覆盖其中所有合并格。
    pub fn expanded_range(&self, range: TableRange) -> Option<TableRange> {
        if !range.is_valid() || range.bottom >= self.rows() || range.right >= self.cols() {
            return None;
        }
        let mut out = range;
        loop {
            let mut changed = false;
            for r in out.top..=out.bottom {
                for c in out.left..=out.right {
                    let span = self.span_range_at(r, c)?;
                    if span.top < out.top {
                        out.top = span.top;
                        changed = true;
                    }
                    if span.left < out.left {
                        out.left = span.left;
                        changed = true;
                    }
                    if span.bottom > out.bottom {
                        out.bottom = span.bottom;
                        changed = true;
                    }
                    if span.right > out.right {
                        out.right = span.right;
                        changed = true;
                    }
                }
            }
            if !changed {
                return Some(out);
            }
        }
    }

    /// 修改单元格文字。
    pub fn set_cell_text(&mut self, row: usize, col: usize, text: &str) -> bool {
        if text.chars().count() > MAX_CELL_TEXT {
            return false;
        }
        let Some((ar, ac)) = self.anchor_at(row, col) else {
            return false;
        };
        let Some(cell) = self.slots.get_mut(ar).and_then(|line| line.get_mut(ac)) else {
            return false;
        };
        cell.cell.text = text.to_string();
        true
    }

    /// 选区能否合并：至少两格，且完整覆盖其中所有合并格。
    pub fn can_merge(&self, range: TableRange) -> bool {
        let Some(expanded) = self.expanded_range(range) else {
            return false;
        };
        expanded == range && range.rows() * range.cols() > 1
    }

    /// 合并选区：非空内容按行列顺序用换行连接，放入左上角格。
    pub fn merge(&mut self, range: TableRange) -> bool {
        if !self.can_merge(range) {
            return false;
        }
        let mut parts = Vec::new();
        for r in range.top..=range.bottom {
            for c in range.left..=range.right {
                if !self.is_anchor(r, c) {
                    continue;
                }
                let text = self.cell_text(r, c);
                if !text.is_empty() {
                    parts.push(text.to_string());
                }
            }
        }
        let joined = parts.join("\n");
        if joined.chars().count() > MAX_CELL_TEXT {
            return false;
        }
        let header = self
            .slots
            .get(range.top)
            .and_then(|line| line.get(range.left))
            .is_some_and(|s| s.cell.header);
        // 先把范围内所有槽位改成指向锚点，再设置锚点单元格。
        for (r, line) in self
            .slots
            .iter_mut()
            .enumerate()
            .skip(range.top)
            .take(range.rows())
        {
            for (c, slot) in line
                .iter_mut()
                .enumerate()
                .skip(range.left)
                .take(range.cols())
            {
                *slot = if r == range.top && c == range.left {
                    Slot::own(TableCell::new(joined.clone(), header), r, c)
                } else {
                    Slot::ref_to(range.top, range.left)
                };
            }
        }
        let anchor = &mut self.slots[range.top][range.left];
        anchor.cell.row_span = range.rows();
        anchor.cell.col_span = range.cols();
        true
    }

    /// 选区能否拆分：必须正好是一个合并格。
    pub fn can_split(&self, range: TableRange) -> bool {
        if range.rows() * range.cols() < 1 {
            return false;
        }
        let Some(span) = self.span_range_at(range.top, range.left) else {
            return false;
        };
        span == range && (span.rows() > 1 || span.cols() > 1)
    }

    /// 拆分合并格：边界还原，文字留在左上角。
    pub fn split(&mut self, range: TableRange) -> bool {
        if !self.can_split(range) {
            return false;
        }
        let header = self
            .slots
            .get(range.top)
            .and_then(|line| line.get(range.left))
            .is_some_and(|s| s.cell.header);
        let text = self.cell_text(range.top, range.left).to_string();
        for r in range.top..=range.bottom {
            for c in range.left..=range.right {
                let cell = if r == range.top && c == range.left {
                    TableCell::new(text.clone(), header)
                } else {
                    TableCell::empty(header && r == 0 && self.first_row_is_header)
                };
                self.slots[r][c] = Slot::own(cell, r, c);
            }
        }
        true
    }

    /// 清空选区内文字，保留单元格结构。
    pub fn clear(&mut self, range: TableRange) -> bool {
        if !range.is_valid() || range.bottom >= self.rows() || range.right >= self.cols() {
            return false;
        }
        let mut anchors = Vec::new();
        for r in range.top..=range.bottom {
            for c in range.left..=range.right {
                if self.is_anchor(r, c) {
                    anchors.push((r, c));
                }
            }
        }
        for (r, c) in anchors {
            self.slots[r][c].cell.text.clear();
        }
        true
    }

    /// 选区内的锚点坐标（去重，按行列顺序）。
    pub fn anchors_in(&self, range: TableRange) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        if !range.is_valid() || self.is_empty() {
            return out;
        }
        let bottom = range.bottom.min(self.rows() - 1);
        let right = range.right.min(self.cols() - 1);
        for r in range.top..=bottom {
            for c in range.left..=right {
                if self.is_anchor(r, c) {
                    out.push((r, c));
                }
            }
        }
        out
    }
}

// ---- 解析 ---------------------------------------------------------------

/// 去掉模型输出外层的 ```html ... ``` 代码围栏与前后空白。
pub fn strip_code_fence(source: &str) -> &str {
    let s = source.trim();
    let Some(mut rest) = s.strip_prefix("```") else {
        return s;
    };
    // 常规围栏：语言标识单独占一行。只有看起来确实是语言标识时才跳过，
    // 避免误吃以字母开头的内容。
    if let Some((lang, body)) = rest.split_once('\n') {
        if !lang.is_empty()
            && lang.len() <= 16
            && lang
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-')
        {
            rest = body;
        }
    }
    rest = rest.trim_start();
    // 单行围栏：```html<table>…</table>``` —— 以前要求语言标识后有换行，
    // 这种模型常见的紧凑输出会解析失败。
    let tag_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
    if (1..=10).contains(&tag_len) {
        let after = &rest[tag_len..];
        if after.starts_with('<') || after.starts_with('|') {
            rest = after;
        }
    }
    if let Some(inner) = rest.strip_suffix("```") {
        return inner.trim();
    }
    s
}

/// HTML 实体解码 — 覆盖视觉模型表格输出会用到的常见实体。
pub fn decode_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '&' {
            out.push(c);
            continue;
        }
        let mut ent = String::new();
        while let Some(&n) = chars.peek() {
            if n == ';' {
                chars.next();
                break;
            }
            if ent.len() >= 12 || n == '<' || n == '>' {
                break;
            }
            ent.push(n);
            chars.next();
        }
        let decoded = match ent.as_str() {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some('\u{00a0}'),
            _ => {
                if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(dec) = ent.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    None
                }
            }
        };
        if let Some(ch) = decoded {
            out.push(ch);
        } else {
            out.push('&');
            out.push_str(&ent);
            out.push(';');
        }
    }
    out
}

/// 极简 HTML 表格扫描器：只识别模型输出承诺的有限标签集合。
/// 每个 cell 收集 (text, is_header, rowspan, colspan)。
#[derive(Debug, Clone)]
struct RawCell {
    text: String,
    header: bool,
    row_span: usize,
    col_span: usize,
}
#[derive(Debug, Clone, Default)]
struct RawRow {
    cells: Vec<RawCell>,
}

#[derive(Default)]
struct HtmlTableScanner<'a> {
    source: &'a str,
    pos: usize,
    rows: Vec<RawRow>,
    current_row: Option<RawRow>,
    current_cell: Option<RawCell>,
    in_table: bool,
    depth: usize,
    found_table: bool,
}

impl<'a> HtmlTableScanner<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            ..Self::default()
        }
    }

    fn parse_attr_usize(attrs: &str, name: &str) -> usize {
        let lower = attrs.to_ascii_lowercase();
        let mut start = 0;
        while let Some(idx) = lower[start..].find(name) {
            let p = start + idx + name.len();
            let rest = lower[p..].trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let rest = rest.trim_start();
                let quote = rest.chars().next();
                let value = if quote == Some('"') || quote == Some('\'') {
                    &rest[1..]
                } else {
                    rest
                };
                let end = value
                    .find(|c: char| c == '"' || c == '\'' || c.is_whitespace() || c == '>')
                    .unwrap_or(value.len());
                if let Ok(v) = value[..end].parse::<usize>() {
                    return v.clamp(1, MAX_ROWS);
                }
            }
            start = p;
        }
        1
    }

    fn flush_cell(&mut self) {
        if let Some(cell) = self.current_cell.take() {
            self.current_row
                .get_or_insert_with(RawRow::default)
                .cells
                .push(cell);
        }
    }
    fn flush_row(&mut self) {
        self.flush_cell();
        if let Some(row) = self.current_row.take() {
            if !row.cells.is_empty() {
                self.rows.push(row);
            }
        }
    }

    fn scan(mut self) -> Option<Vec<RawRow>> {
        while self.pos < self.source.len() {
            let rest = &self.source[self.pos..];
            let Some(rel) = rest.find('<') else {
                let text = &self.source[self.pos..];
                if let Some(cell) = self.current_cell.as_mut() {
                    cell.text.push_str(&decode_entities(text));
                }
                break;
            };
            let text = &self.source[self.pos..self.pos + rel];
            if let Some(cell) = self.current_cell.as_mut() {
                cell.text.push_str(&decode_entities(text));
            }
            self.pos += rel;
            let Some(end_rel) = self.source[self.pos..].find('>') else {
                break;
            };
            let end = self.pos + end_rel;
            let tag_full = &self.source[self.pos + 1..end];
            let trimmed = tag_full.trim_start();
            let closing = trimmed.starts_with('/');
            let body = if closing { &trimmed[1..] } else { trimmed };
            let name_end = body
                .find(|c: char| c.is_whitespace() || c == '/')
                .unwrap_or(body.len());
            let name = body[..name_end].to_ascii_lowercase();
            let attrs = &body[name_end..];
            self.pos = end + 1;

            match (name.as_str(), closing) {
                ("table", false) => {
                    self.in_table = true;
                    self.found_table = true;
                    self.depth += 1;
                }
                ("table", true) => {
                    self.flush_row();
                    self.depth = self.depth.saturating_sub(1);
                    self.in_table = self.depth > 0;
                }
                ("tr", false) if self.in_table => {
                    self.flush_row();
                    self.current_row = Some(RawRow::default());
                }
                ("tr", true) if self.in_table => self.flush_row(),
                ("td" | "th", false) if self.in_table => {
                    self.flush_cell();
                    self.current_cell = Some(RawCell {
                        text: String::new(),
                        header: name == "th",
                        row_span: Self::parse_attr_usize(attrs, "rowspan"),
                        col_span: Self::parse_attr_usize(attrs, "colspan"),
                    });
                }
                ("td" | "th", true) if self.in_table => self.flush_cell(),
                ("br", _) if self.current_cell.is_some() => {
                    if let Some(cell) = self.current_cell.as_mut() {
                        cell.text.push('\n');
                    }
                }
                _ => {}
            }
        }
        self.flush_row();
        if self.found_table && !self.rows.is_empty() {
            Some(self.rows)
        } else {
            None
        }
    }
}

/// 将行/列跨度铺成锚点网格。
fn build_doc(rows: Vec<RawRow>, require_table: bool) -> Option<TableDoc> {
    let _ = require_table; // 扫描器本身已经要求出现 <table>。
    if rows.is_empty() || rows.len() > MAX_ROWS {
        return None;
    }
    let cols = rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
    if cols == 0 || cols > MAX_COLS || rows.len() * cols > MAX_CELLS {
        return None;
    }
    let first_row_is_header = rows[0].cells.iter().any(|c| c.header);
    let mut doc = TableDoc::new(rows.len(), cols, first_row_is_header)?;
    // 逐行铺单元格：跳过被上方合并覆盖的槽位。
    let mut occupied = vec![vec![false; cols]; rows.len()];
    for (r, row) in rows.iter().enumerate() {
        let mut c = 0;
        for cell in &row.cells {
            while c < cols && occupied[r][c] {
                c += 1;
            }
            if c >= cols {
                break;
            }
            let rs = cell.row_span.clamp(1, MAX_ROWS - r);
            let cs = cell.col_span.clamp(1, MAX_COLS - c);
            if cell.text.chars().count() > MAX_CELL_TEXT {
                return None;
            }
            doc.slots[r][c].cell = TableCell {
                text: cell.text.clone(),
                row_span: rs,
                col_span: cs,
                header: cell.header || (first_row_is_header && r == 0),
            };
            for rr in r..r + rs {
                for cc in c..c + cs {
                    if rr >= rows.len() || cc >= cols {
                        continue;
                    }
                    occupied[rr][cc] = true;
                    if rr != r || cc != c {
                        doc.slots[rr][cc] = Slot::ref_to(r, c);
                    }
                }
            }
            c += cs;
        }
    }
    Some(doc)
}

/// 从视觉模型输出的 HTML 表格片段解析；要求出现 `<table>`。
pub fn from_html(source: &str) -> Option<TableDoc> {
    let cleaned = strip_code_fence(source);
    build_doc(HtmlTableScanner::new(cleaned).scan()?, true)
}

/// 先找 HTML 表格，找不到再按 Markdown 表格解析（模型契约的宽容回退）。
pub fn from_model_output(source: &str) -> Option<TableDoc> {
    let cleaned = strip_code_fence(source);
    if let Some(doc) = from_html(cleaned) {
        return Some(doc);
    }
    from_markdown(cleaned)
}

/// 解析 GFM Markdown 表格（必须有分隔行 `|---|`）。
pub fn from_markdown(source: &str) -> Option<TableDoc> {
    let lines: Vec<&str> = source
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() < 2 {
        return None;
    }
    let split = |line: &str| -> Vec<String> {
        let mut s = line.trim();
        if s.starts_with('|') {
            s = &s[1..];
        }
        if s.ends_with('|') {
            s = &s[..s.len() - 1];
        }
        s.split('|')
            .map(|cell| decode_entities(cell.trim()))
            .collect()
    };
    let header = split(lines[0]);
    let sep = split(lines[1]);
    if header.is_empty() || sep.len() != header.len() {
        return None;
    }
    if !sep.iter().all(|s| {
        let t = s.trim().trim_matches(':');
        !t.is_empty() && t.chars().all(|c| c == '-')
    }) {
        return None;
    }
    let mut raw_rows = vec![RawRow {
        cells: header
            .iter()
            .map(|t| RawCell {
                text: t.clone(),
                header: true,
                row_span: 1,
                col_span: 1,
            })
            .collect(),
    }];
    for line in &lines[2..] {
        let cells = split(line);
        if cells.len() != header.len() {
            return None;
        }
        raw_rows.push(RawRow {
            cells: cells
                .into_iter()
                .map(|t| RawCell {
                    text: t,
                    header: false,
                    row_span: 1,
                    col_span: 1,
                })
                .collect(),
        });
    }
    build_doc(raw_rows, false)
}

/// 从 Tab 分列、换行分行的纯文本（剪贴板粘贴格式）解析。
pub fn from_tsv(source: &str) -> Option<TableDoc> {
    let lines: Vec<&str> = source.lines().collect();
    if lines.is_empty() {
        return None;
    }
    let cols = lines
        .iter()
        .map(|l| l.split('\t').count())
        .max()
        .unwrap_or(0);
    if cols == 0 || cols > MAX_COLS || lines.len() > MAX_ROWS || lines.len() * cols > MAX_CELLS {
        return None;
    }
    let rows: Vec<RawRow> = lines
        .iter()
        .map(|line| {
            let mut parts: Vec<String> = line.split('\t').map(str::to_string).collect();
            parts.resize(cols, String::new());
            RawRow {
                cells: parts
                    .into_iter()
                    .map(|t| RawCell {
                        text: t,
                        header: false,
                        row_span: 1,
                        col_span: 1,
                    })
                    .collect(),
            }
        })
        .collect();
    build_doc(rows, false)
}

// ---- 导出 ---------------------------------------------------------------

fn escape_xml(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' => out.push_str("<br>"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
}

/// 导出为语义 HTML 表格片段（含 rowspan/colspan），可回灌 `from_html`。
pub fn to_html(doc: &TableDoc) -> String {
    let mut out = String::from("<table>\n");
    for r in 0..doc.rows() {
        out.push_str("<tr>");
        for c in 0..doc.cols() {
            if !doc.is_anchor(r, c) {
                continue;
            }
            let cell = &doc.slots[r][c].cell;
            let tag = if cell.header { "th" } else { "td" };
            let _ = write!(out, "<{tag}");
            if cell.row_span > 1 {
                let _ = write!(out, " rowspan=\"{}\"", cell.row_span);
            }
            if cell.col_span > 1 {
                let _ = write!(out, " colspan=\"{}\"", cell.col_span);
            }
            out.push('>');
            escape_xml(&cell.text, &mut out);
            let _ = write!(out, "</{tag}>");
        }
        out.push_str("</tr>\n");
    }
    out.push_str("</table>");
    out
}

/// 导出为 Markdown 表格片段（合并单元格按锚点文本输出，非锚点留空）。
/// 与 `to_tsv` 一样，合并格只在其左上角输出一次，便于在结果窗口里以纯文本查看。
pub fn to_markdown(doc: &TableDoc) -> String {
    if doc.is_empty() {
        return String::new();
    }
    let escape = |text: &str| text.replace('|', "\\|").replace('\n', "<br>");
    let mut out = String::new();
    let mut row = |cells: &mut Vec<String>| {
        out.push('|');
        for cell in cells.drain(..) {
            out.push(' ');
            out.push_str(&cell);
            out.push_str(" |");
        }
        out.push('\n');
    };
    let mut cells = Vec::with_capacity(doc.cols());
    for r in 0..doc.rows() {
        cells.clear();
        for c in 0..doc.cols() {
            cells.push(if doc.is_anchor(r, c) {
                escape(doc.cell_text(r, c))
            } else {
                String::new()
            });
        }
        row(&mut cells);
        if r == 0 {
            cells.clear();
            for _ in 0..doc.cols() {
                cells.push("---".to_string());
            }
            row(&mut cells);
        }
    }
    out
}

/// 导出为 Tab 分列、换行分行的纯文本（复制到电子表格用）。
pub fn to_tsv(doc: &TableDoc, range: Option<TableRange>) -> String {
    let range = range.unwrap_or_else(|| {
        TableRange::new(
            0,
            0,
            doc.rows().saturating_sub(1),
            doc.cols().saturating_sub(1),
        )
    });
    let (top, left, bottom, right) = (
        range.top.min(doc.rows().saturating_sub(1)),
        range.left.min(doc.cols().saturating_sub(1)),
        range.bottom.min(doc.rows().saturating_sub(1)),
        range.right.min(doc.cols().saturating_sub(1)),
    );
    if top > bottom || left > right || doc.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for r in top..=bottom {
        let mut line = Vec::new();
        for c in left..=right {
            // 合并格只在锚点输出一次；非锚点输出空，保持列对齐。
            if doc.is_anchor(r, c) {
                line.push(doc.cell_text(r, c).to_string());
            } else {
                line.push(String::new());
            }
        }
        out.push_str(&line.join("\t"));
        out.push('\n');
    }
    out
}

/// 导出 CSV（RFC4180 引号规则）。
pub fn to_csv(doc: &TableDoc) -> String {
    let mut out = String::new();
    for r in 0..doc.rows() {
        let mut line = Vec::new();
        for c in 0..doc.cols() {
            let text = if doc.is_anchor(r, c) {
                doc.cell_text(r, c)
            } else {
                ""
            };
            let escaped = if text.contains(['"', ',', '\n', '\r']) {
                format!("\"{}\"", text.replace('"', "\"\""))
            } else {
                text.to_string()
            };
            line.push(escaped);
        }
        out.push_str(&line.join(","));
        out.push('\n');
    }
    out
}

// ---- XLSX（手写最小 OOXML + ZIP stored）--------------------------------

fn crc32(data: &[u8]) -> u32 {
    // IEEE CRC-32，按位计算，导出一张表通常几十 KB，性能足够。
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

struct ZipEntry {
    name: String,
    data: Vec<u8>,
}

/// 把若干条目打成 ZIP（stored 模式，无压缩，Excel 完全兼容）。
fn build_zip(entries: &[ZipEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    let mut offset = 0u32;
    for entry in entries {
        let name = entry.name.as_bytes();
        let crc = crc32(&entry.data);
        let size = entry.data.len() as u32;
        // Local file header
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&0u16.to_le_bytes()); // time
        out.extend_from_slice(&0u16.to_le_bytes()); // date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name);
        out.extend_from_slice(&entry.data);

        // Central directory header
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // comment
        central.extend_from_slice(&0u16.to_le_bytes()); // disk
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
        offset += 30 + name.len() as u32 + size;
    }
    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);
    // EOCD
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// A1 样式列引用（0 → A，26 → AA）。
fn col_ref(mut col: usize) -> String {
    let mut out = [0u8; 8];
    let mut i = out.len();
    loop {
        i -= 1;
        out[i] = b'A' + (col % 26) as u8;
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    String::from_utf8_lossy(&out[i..]).into_owned()
}

fn xml_escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\n' && c != '\t' && c != '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// 导出为 .xlsx 字节。表头加粗，合并区域写 `<mergeCells>`。
pub fn to_xlsx(doc: &TableDoc) -> Option<Vec<u8>> {
    if doc.is_empty() || doc.rows() > 1_048_576 || doc.cols() > 16_384 {
        return None;
    }
    let mut sheet = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>",
    );
    let mut merges = Vec::new();
    for r in 0..doc.rows() {
        let _ = write!(sheet, "<row r=\"{}\">", r + 1);
        for c in 0..doc.cols() {
            if !doc.is_anchor(r, c) {
                continue;
            }
            let cell = &doc.slots[r][c].cell;
            let ref_id = format!("{}{}", col_ref(c), r + 1);
            let style = if cell.header { 1 } else { 0 };
            let text = xml_escape(&cell.text);
            let _ = write!(
                sheet,
                "<c r=\"{ref_id}\" t=\"inlineStr\" s=\"{style}\"><is><t xml:space=\"preserve\">{text}</t></is></c>"
            );
            if cell.row_span > 1 || cell.col_span > 1 {
                merges.push(format!(
                    "{}{}:{}{}",
                    col_ref(c),
                    r + 1,
                    col_ref(c + cell.col_span - 1),
                    r + cell.row_span
                ));
            }
        }
        sheet.push_str("</row>");
    }
    sheet.push_str("</sheetData>");
    if !merges.is_empty() {
        let _ = write!(sheet, "<mergeCells count=\"{}\">", merges.len());
        for m in &merges {
            let _ = write!(sheet, "<mergeCell ref=\"{m}\"/>");
        }
        sheet.push_str("</mergeCells>");
    }
    sheet.push_str("</worksheet>");

    let entries = vec![
        ZipEntry {
            name: "[Content_Types].xml".into(),
            data: br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
<Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>
</Types>"#
                .to_vec(),
        },
        ZipEntry {
            name: "_rels/.rels".into(),
            data: br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#
                .to_vec(),
        },
        ZipEntry {
            name: "xl/workbook.xml".into(),
            data: br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
<sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#
                .to_vec(),
        },
        ZipEntry {
            name: "xl/_rels/workbook.xml.rels".into(),
            data: br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#
                .to_vec(),
        },
        ZipEntry {
            name: "xl/styles.xml".into(),
            data: br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
<fonts count="2"><font><sz val="11"/><name val="Calibri"/></font><font><b/><sz val="11"/><name val="Calibri"/></font></fonts>
<fills count="1"><fill><patternFill patternType="none"/></fill></fills>
<borders count="1"><border/></borders>
<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
<cellXfs count="2"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1"/></cellXfs>
</styleSheet>"#
                .to_vec(),
        },
        ZipEntry {
            name: "xl/worksheets/sheet1.xml".into(),
            data: sheet.into_bytes(),
        },
    ];
    Some(build_zip(&entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_accepts_a_single_column() {
        let doc = from_markdown("| Name |\n| --- |\n| Alice |").expect("one-column table");
        assert_eq!(doc.rows(), 2);
        assert_eq!(doc.cols(), 1);
        assert_eq!(doc.cell_text(1, 0), "Alice");
    }

    #[test]
    fn strip_code_fence_handles_single_line_and_multiline() {
        let html = "<table><tr><td>A</td></tr></table>";
        assert_eq!(strip_code_fence(&format!("```html\n{html}\n```")), html);
        assert_eq!(strip_code_fence(&format!("```html{html}```")), html);
        assert_eq!(strip_code_fence(html), html);
    }

    #[test]
    fn new_doc_is_empty_grid() {
        let doc = TableDoc::new(2, 3, true).unwrap();
        assert_eq!(doc.rows(), 2);
        assert_eq!(doc.cols(), 3);
        assert_eq!(doc.cell_text(0, 0), "");
        assert!(doc.first_row_is_header());
        assert!(TableDoc::new(0, 3, false).is_none());
        assert!(TableDoc::new(MAX_ROWS + 1, 1, false).is_none());
        assert!(TableDoc::new(MAX_ROWS, MAX_COLS, false).is_none()); // 超 MAX_CELLS
    }

    #[test]
    fn parse_html_table_with_rowspan_colspan() {
        let html = r#"<table><thead><tr><th colspan="2">Head</th></tr></thead>
<tbody><tr><td rowspan="2">A</td><td>B</td></tr><tr><td>C</td></tr></tbody></table>"#;
        let doc = from_html(html).unwrap();
        assert_eq!(doc.rows(), 3);
        assert_eq!(doc.cols(), 2);
        assert_eq!(doc.cell_text(0, 0), "Head");
        assert_eq!(doc.cell_text(0, 1), "Head"); // 被 colspan 覆盖，跟随锚点
        assert_eq!(doc.cell_text(1, 0), "A");
        assert_eq!(doc.cell_text(2, 0), "A"); // rowspan 覆盖
        assert_eq!(doc.cell_text(2, 1), "C");
        assert_eq!(doc.span_range_at(0, 0), Some(TableRange::new(0, 0, 0, 1)));
        assert_eq!(doc.span_range_at(1, 0), Some(TableRange::new(1, 0, 2, 0)));
    }

    #[test]
    fn parse_html_entities_and_br() {
        let doc = from_html("<table><tr><td>A&amp;B<br>C</td></tr></table>").unwrap();
        assert_eq!(doc.cell_text(0, 0), "A&B\nC");
    }

    #[test]
    fn strip_fence_and_parse_markdown() {
        let md = "```markdown\n| A | B |\n|---|---|\n| 1 | 2 |\n```";
        let doc = from_model_output(md).unwrap();
        assert_eq!(doc.rows(), 2);
        assert_eq!(doc.cols(), 2);
        assert_eq!(doc.cell_text(0, 0), "A");
        assert_eq!(doc.cell_text(1, 1), "2");
    }

    #[test]
    fn reject_markdown_without_separator() {
        assert!(from_markdown("| A | B |\n| 1 | 2 |").is_none());
    }

    #[test]
    fn merge_and_split_roundtrip() {
        let mut doc = from_tsv("a\tb\nc\td").unwrap();
        assert!(doc.can_merge(TableRange::new(0, 0, 1, 1)));
        assert!(doc.merge(TableRange::new(0, 0, 1, 1)));
        assert_eq!(doc.cell_text(0, 0), "a\nb\nc\nd");
        // cell_text 跟随锚点：被合并格也返回锚点的文字（snow-shot 语义）。
        assert_eq!(doc.cell_text(1, 1), "a\nb\nc\nd");
        assert!(doc.can_split(TableRange::new(0, 0, 1, 1)));
        assert!(doc.split(TableRange::new(0, 0, 1, 1)));
        assert_eq!(doc.cell_text(0, 0), "a\nb\nc\nd"); // 文字留在左上
        assert!(!doc.can_split(TableRange::new(0, 0, 1, 1)));
    }

    #[test]
    fn merge_rejects_partial_span() {
        let doc = from_html(
            "<table><tr><td colspan=\"2\">X</td></tr><tr><td>a</td><td>b</td></tr></table>",
        )
        .unwrap();
        // 选区只覆盖合并格的一部分，不能合并。
        assert!(!doc.can_merge(TableRange::new(0, 1, 1, 1)));
        assert_eq!(
            doc.expanded_range(TableRange::new(0, 1, 1, 1)),
            Some(TableRange::new(0, 0, 1, 1))
        );
    }

    #[test]
    fn clear_keeps_structure() {
        let mut doc = from_tsv("a\tb\nc\td").unwrap();
        assert!(doc.clear(TableRange::new(0, 0, 0, 1)));
        assert_eq!(doc.cell_text(0, 0), "");
        assert_eq!(doc.cell_text(0, 1), "");
        assert_eq!(doc.cell_text(1, 0), "c");
    }

    #[test]
    fn html_roundtrip_preserves_merges() {
        let src = "<table><tr><th colspan=\"2\">H</th></tr><tr><td rowspan=\"2\">A</td><td>B</td></tr><tr><td>C</td></tr></table>";
        let doc = from_html(src).unwrap();
        let html = to_html(&doc);
        let doc2 = from_html(&html).unwrap();
        assert_eq!(doc, doc2);
    }

    #[test]
    fn tsv_and_csv_export() {
        let doc = from_tsv("a\tb\nc\td").unwrap();
        assert_eq!(to_tsv(&doc, None), "a\tb\nc\td\n");
        assert_eq!(to_tsv(&doc, Some(TableRange::new(0, 1, 1, 1))), "b\nd\n");
        assert_eq!(to_csv(&doc), "a,b\nc,d\n");
    }

    #[test]
    fn csv_quotes_commas_and_quotes() {
        let doc = from_tsv("a,b\the\"x").unwrap();
        assert_eq!(to_csv(&doc), "\"a,b\",\"he\"\"x\"\n");
    }

    #[test]
    fn xlsx_is_zip_with_merge_cells() {
        let doc = from_html(
            "<table><tr><th colspan=\"2\">H</th></tr><tr><td>a</td><td>b</td></tr></table>",
        )
        .unwrap();
        let bytes = to_xlsx(&doc).unwrap();
        assert_eq!(&bytes[0..4], &0x0403_4b50u32.to_le_bytes()[..]); // PK\x03\x04
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("mergeCell ref=\"A1:B1\""));
        assert!(text.contains("worksheets/sheet1.xml"));
    }
}
