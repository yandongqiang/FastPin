//! Annotation UI shared by the capture overlay and pinned images: the text
//! draft the IME types into, the cached coverage masks and mosaic tiles behind
//! the live preview, the mark painter, and the toolbar / colour popup / text
//! layer elements. The hosting view owns the `Session` and decides what each
//! toolbar button does; this module renders and dispatches.
//!
//! Coordinates: elements live in the host's *edit space* (capture pixels for
//! the overlay, group pixels for a pin). Painters take an `offset`, the edit
//! space point that sits at the window's client origin, so one element list
//! can be drawn by several windows each showing a different part of it.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, AnyView, Bounds, BoxShadow, Context, CursorStyle, FontWeight, MouseButton,
    MouseDownEvent, Pixels, Render, SharedString, UTF16Selection, Window, div, fill, point,
    prelude::*, px, rgb, size, svg, white,
};

use crate::geom::{Point, Rect};
use crate::overlay::composite::{
    CoverageRun, ElementRuns, element_coverage, spotlight_dim_mask, stroke_mask,
};
use crate::overlay::editor::{
    ArrowEnds, ArrowHead, BadgeStyle, Element, LineStyle, PressKind, Session, Shape, SpotlightKind,
    TEXT_FONT_SIZE, TextAlign, TextFrame, Tool, add_tail_handle, badge_font_size,
    element_text_argb, rotate_handle, rotated_corners, rotation_center, spotlight_dim_argb,
    tail_handles, text_placement,
};
use crate::overlay::{text_edit, text_raster, theme, toolbar};

// ---- text draft -----------------------------------------------------------

/// A text annotation being typed. `caret` is a byte index into `buf`: typed and
/// IME text goes in at the caret, the composition string stays marked so the
/// next update replaces it, and the caret can move (`text_edit`) across
/// wrapped and explicit lines.
pub struct TextDraft {
    /// Edit-space origin of the text.
    pub pt: Point,
    pub buf: String,
    /// Byte range of the IME composition (未上屏) text inside `buf`; the next
    /// composition update or result replaces exactly this range.
    pub marked: Option<Range<usize>>,
    /// 插入点（`buf` 的字节下标，总在字符边界上）。
    pub caret: usize,
    /// 选区的另一端（Shift+方向键 / Ctrl+A / 拖选）；`None` 或等于插入点
    /// 时没有选区。输入、粘贴、退格、Delete 都先替换掉选区。
    pub anchor: Option<usize>,
    /// 正在按住鼠标拖选（`AnnotationState::text_press` 打开，松开时关）。
    pub selecting: bool,
    /// 提交时写回的已有元素（刚拖出的气泡）；`None` 表示新建一段文字。
    /// 目标跟着草稿走：草稿被丢弃，目标也一起消失，不会写进别的元素。
    pub target: Option<u64>,
}

impl TextDraft {
    pub fn new(pt: Point) -> Self {
        Self {
            pt,
            buf: String::new(),
            marked: None,
            caret: 0,
            anchor: None,
            selecting: false,
            target: None,
        }
    }

    /// 以已有文字元素为目标的草稿：缓冲区从元素现有文字开始（再次编辑）。
    /// 颜色跟元素走（文字实时写进元素，见 `TextLayer::draft`）。
    pub fn for_element(el: &Element) -> Self {
        let buf = match &el.shape {
            Shape::Text { text, .. } => text.clone(),
            _ => String::new(),
        };
        let mut draft = Self {
            pt: Point {
                x: el.bounds.x,
                y: el.bounds.y,
            },
            caret: buf.len(),
            buf,
            target: Some(el.id),
            ..Self::new(Point { x: 0.0, y: 0.0 })
        };
        draft.follow(el);
        draft
    }

    /// 按一次按下 / 松开的结果打开输入框；不需要输入时返回 `None`。
    /// 截图覆盖层和贴图共用，两边行为不再分叉。文字直接写进文档里的元素
    /// （边输入边排版、主体跟着长大），提交 / 丢弃见 `commit_text_draft` /
    /// `discard_text_draft`。
    pub fn for_press(session: &mut Session, press: PressKind, pt: Point) -> Option<Self> {
        let id = match press {
            PressKind::Capture => return None,
            PressKind::RequestText => session.start_text_at(pt),
            PressKind::EditText(id) => {
                if !session.start_text_edit(id) {
                    return None;
                }
                id
            }
        };
        session
            .elements
            .iter()
            .find(|e| e.id == id)
            .map(Self::for_element)
    }

    /// 把输入法候选框的位置挪到插入点所在的行（行首 x：精确的字符 x 要
    /// 测量，候选框停在行首附近就够了）。
    fn follow(&mut self, el: &Element) {
        let Some(placement) = text_placement(el) else {
            return;
        };
        let line = match &el.shape {
            Shape::Text { layout, .. } => {
                let spans = text_edit::line_spans(&self.buf, &layout.lines);
                text_edit::caret_line_col(&spans, self.caret).0
            }
            _ => 0,
        };
        match placement.lines.get(line).or(placement.lines.last()) {
            Some((_, x, y)) => {
                self.pt = Point {
                    x: placement.content.map_or(*x, |(left, _)| left),
                    y: *y,
                };
            }
            None => {
                if placement.content.is_some() {
                    self.pt = placement.empty_anchor(el.bounds);
                }
            }
        }
    }

    pub fn text_for_range(
        &self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
    ) -> String {
        let buf = &self.buf;
        let range = utf16_to_byte(buf, range_utf16.start)..utf16_to_byte(buf, range_utf16.end);
        actual_range.replace(byte_to_utf16(buf, range.start)..byte_to_utf16(buf, range.end));
        buf[range].to_string()
    }

    /// 报给输入法的选区：有选区时是选区（插入点在前面时 `reversed`），
    /// 否则是插入点。
    pub fn selected_range(&self) -> UTF16Selection {
        let caret = self.caret_index();
        match self.selection() {
            Some(sel) => UTF16Selection {
                range: byte_to_utf16(&self.buf, sel.start)..byte_to_utf16(&self.buf, sel.end),
                reversed: caret == sel.start,
            },
            None => {
                let at = byte_to_utf16(&self.buf, caret);
                UTF16Selection {
                    range: at..at,
                    reversed: false,
                }
            }
        }
    }

    /// 选中的字节区间（排好前后、对齐字符边界）；没有选区时 `None`。
    pub fn selection(&self) -> Option<Range<usize>> {
        let anchor = text_edit::clamp(&self.buf, self.anchor?);
        let caret = self.caret_index();
        (anchor != caret).then(|| anchor.min(caret)..anchor.max(caret))
    }

    /// 选中的文字（Ctrl+C / Ctrl+X）。
    pub fn selected_text(&self) -> Option<String> {
        self.selection().map(|r| self.buf[r].to_string())
    }

    /// Ctrl+A：全选。组合输入中不动。返回选区是否变了。
    pub fn select_all(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let before = self.selection();
        self.anchor = Some(0);
        self.caret = self.buf.len();
        self.selection() != before
    }

    /// 删掉选区，插入点落在选区开头。没有选区时返回 false。
    fn delete_selection(&mut self) -> bool {
        let Some(sel) = self.selection() else {
            self.anchor = None;
            return false;
        };
        self.buf.replace_range(sel.clone(), "");
        self.caret = sel.start;
        self.anchor = None;
        true
    }

    /// Ctrl+X：剪下选中的文字（返回给宿主写剪贴板）。组合输入中不动。
    pub fn cut(&mut self) -> Option<String> {
        if self.marked.is_some() {
            return None;
        }
        let text = self.selected_text()?;
        self.delete_selection();
        Some(text)
    }

    /// 插入点，收进缓冲区并对齐到字符边界（缓冲区被外部改短时也安全）。
    pub fn caret_index(&self) -> usize {
        text_edit::clamp(&self.buf, self.caret)
    }

    pub fn marked_range(&self) -> Option<Range<usize>> {
        let m = self.marked.as_ref()?;
        Some(byte_to_utf16(&self.buf, m.start)..byte_to_utf16(&self.buf, m.end))
    }

    pub fn unmark(&mut self) {
        self.marked = None;
    }

    /// 输入法要替换的区间：平台给的区间，否则组合中的文字，否则选区，
    /// 否则插入点（打字 / 开始组合都替换掉选区）。
    fn resolve(&self, range_utf16: Option<Range<usize>>) -> Range<usize> {
        let at = self.caret_index();
        range_utf16
            .map(|r| utf16_to_byte(&self.buf, r.start)..utf16_to_byte(&self.buf, r.end))
            .or_else(|| self.marked.clone())
            .or_else(|| self.selection())
            .unwrap_or(at..at)
    }

    /// 还能放下的字节数（替换掉 `range` 之后）。
    fn room(&self, range: &Range<usize>) -> usize {
        text_edit::MAX_TEXT_BYTES.saturating_sub(self.buf.len() - range.len())
    }

    pub fn replace(&mut self, range_utf16: Option<Range<usize>>, new_text: &str) {
        let range = self.resolve(range_utf16);
        let new_text = text_edit::normalize_insert(new_text, self.room(&range));
        self.buf.replace_range(range.clone(), &new_text);
        self.marked = None;
        self.anchor = None;
        self.caret = range.start + new_text.len();
    }

    pub fn replace_and_mark(&mut self, range_utf16: Option<Range<usize>>, new_text: &str) {
        let range = self.resolve(range_utf16);
        let new_text = text_edit::normalize_insert(new_text, self.room(&range));
        self.buf.replace_range(range.clone(), &new_text);
        self.marked = (!new_text.is_empty()).then(|| range.start..range.start + new_text.len());
        self.anchor = None;
        self.caret = range.start + new_text.len();
    }

    /// 在插入点插入文字（换行、粘贴），先替换掉选区；规则同 `replace`：
    /// `\r\n` 归一成 `\n`、去掉控制字符、总长不超过上限。组合输入中不插
    /// （输入法拥有这段文字）。返回文字是否变了。
    pub fn insert(&mut self, text: &str) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let at = self.caret_index();
        let range = self.selection().unwrap_or(at..at);
        let text = text_edit::normalize_insert(text, self.room(&range));
        if text.is_empty() {
            // 空粘贴不吞选区。
            return false;
        }
        self.buf.replace_range(range.clone(), &text);
        self.caret = range.start + text.len();
        self.anchor = None;
        true
    }

    /// Mid-composition the IME owns Backspace; returns whether a char went.
    pub fn backspace(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        if self.delete_selection() {
            return true;
        }
        let at = self.caret_index();
        if at == 0 {
            return false;
        }
        let from = text_edit::prev_boundary(&self.buf, at);
        self.buf.replace_range(from..at, "");
        self.caret = from;
        true
    }

    /// Delete：删掉插入点后面的一个字符。组合输入中交给输入法。
    pub fn delete_forward(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        if self.delete_selection() {
            return true;
        }
        let at = self.caret_index();
        if at >= self.buf.len() {
            return false;
        }
        let to = text_edit::next_boundary(&self.buf, at);
        self.buf.replace_range(at..to, "");
        self.caret = at;
        true
    }

    /// 移动插入点；`extend` 时保留（或从当前插入点开始）选区的另一端，
    /// 即 Shift+方向键 / 拖选。组合输入中不动。返回插入点或选区是否变了。
    pub fn set_caret(&mut self, to: usize, extend: bool) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let before = (self.caret_index(), self.selection());
        let at = before.0;
        self.anchor = if extend {
            Some(self.anchor.map_or(at, |a| text_edit::clamp(&self.buf, a)))
        } else {
            None
        };
        self.caret = text_edit::clamp(&self.buf, to);
        (self.caret_index(), self.selection()) != before
    }

    /// Where the IME parks its candidate window: the whole draft line, not the
    /// exact caret x. `offset` is the edit-space point at the element origin.
    pub fn ime_bounds(
        &self,
        element_bounds: Bounds<Pixels>,
        offset: Point,
        scale: f32,
    ) -> Bounds<Pixels> {
        Bounds {
            origin: point(
                element_bounds.origin.x + px((self.pt.x - offset.x) as f32 / scale),
                element_bounds.origin.y + px((self.pt.y - offset.y) as f32 / scale),
            ),
            size: size(px(1.), px(TEXT_FONT_SIZE as f32 / scale)),
        }
    }
}

/// UTF-16 offset (what the platform IME speaks) to a byte offset in `s`.
fn utf16_to_byte(s: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (i, ch) in s.char_indices() {
        if units >= utf16 {
            return i;
        }
        units += ch.len_utf16();
    }
    s.len()
}

fn byte_to_utf16(s: &str, byte: usize) -> usize {
    s[..byte.min(s.len())].encode_utf16().count()
}

// ---- shared toolbar semantics ----------------------------------------------

/// The buttons every host handles the same way: tool switches, the colour
/// popup toggle, undo / redo / clear, and folding or dropping the text draft.
/// Returns false for ids the host must handle itself (完成, 取消, OCR, ...).
pub fn handle_common_toolbar(
    session: &mut Session,
    text: &mut Option<TextDraft>,
    color_open: &mut bool,
    id: &str,
) -> bool {
    // Diagnostic ladder (logs/diag.log): the button id reaching the shared
    // dispatcher is the first link a real-machine click can confirm.
    crate::perf::log_diag(&format!("dispatch id={id} tool_in={:?}", session.tool));
    // Undo/redo/cancel discard the draft instead, matching their keyboard paths.
    if matches!(id, toolbar::UNDO | toolbar::REDO | toolbar::CANCEL) {
        if discard_text_draft(session, text) {
            return true;
        }
    } else {
        commit_text_draft(session, text);
    }
    // Any button other than COLOR dismisses the popup; COLOR toggles it.
    *color_open = id == toolbar::COLOR && !*color_open;
    // Second-row property buttons mutate the session defaults; the next
    // element picks them up. They never change the active tool.
    if handle_props(session, id) {
        return true;
    }
    // The shape button only switches to the shape tool; rect / ellipse are
    // picked directly on the second row, next to the rest of the shape
    // properties. Entering from another tool defaults to rect; clicking the
    // button while already drawing a shape keeps the current kind.
    if id == toolbar::SHAPE {
        if !session.tool.is_shape() {
            session.tool = Tool::Rect;
            crate::perf::log_diag("tool -> Rect (shape)");
        }
        session.cancel_draft();
        return true;
    }
    if id == toolbar::SHAPE_RECT || id == toolbar::SHAPE_ELLIPSE {
        session.tool = if id == toolbar::SHAPE_RECT {
            Tool::Rect
        } else {
            Tool::Ellipse
        };
        crate::perf::log_diag(&format!("tool -> {:?} (shape kind)", session.tool));
        session.cancel_draft();
        return true;
    }
    // The arrow button selects an arrow tool directly; the three variants
    // live inline on the properties row, so there is no picker to open. An
    // active variant is kept, so clicking the button only switches back from
    // another tool.
    if id == toolbar::ARROW_GROUP {
        if !session.tool.is_arrow() {
            session.tool = Tool::Arrow;
            crate::perf::log_diag("tool -> Arrow (default variant)");
        }
        session.cancel_draft();
        return true;
    }
    // Clicking the spotlight button while the spotlight tool is active toggles
    // the cutout kind between rect and ellipse; the button still switches the
    // tool to Spotlight so a non-spotlight user can reach it in one click.
    if id == toolbar::SPOTLIGHT {
        session.tool = Tool::Spotlight;
        session.spotlight_kind = match session.spotlight_kind {
            SpotlightKind::Ellipse => SpotlightKind::Rect,
            SpotlightKind::Rect => SpotlightKind::Circle,
            SpotlightKind::Circle => SpotlightKind::Ellipse,
        };
        crate::perf::log_diag(&format!("spotlight kind -> {:?}", session.spotlight_kind));
        session.cancel_draft();
        return true;
    }
    // Spotlight cutout kind: rect / ellipse / circle. Picks the kind for the
    // next spotlight drawn and keeps the spotlight tool active.
    if id == toolbar::SPOTLIGHT_RECT
        || id == toolbar::SPOTLIGHT_ELLIPSE
        || id == toolbar::SPOTLIGHT_CIRCLE
    {
        session.tool = Tool::Spotlight;
        session.spotlight_kind = match id {
            toolbar::SPOTLIGHT_RECT => SpotlightKind::Rect,
            toolbar::SPOTLIGHT_ELLIPSE => SpotlightKind::Ellipse,
            toolbar::SPOTLIGHT_CIRCLE => SpotlightKind::Circle,
            _ => session.spotlight_kind,
        };
        crate::perf::log_diag(&format!("spotlight kind -> {:?}", session.spotlight_kind));
        session.cancel_draft();
        return true;
    }
    if let Some(style) = LineStyle::from_id(id) {
        session.line_style = style;
        session.restyle_selected(false);
        return true;
    }
    if let Some(tool) = Tool::from_id(id) {
        session.cancel_draft();
        session.tool = tool;
        crate::perf::log_diag(&format!("tool -> {tool:?}"));
        return true;
    }
    match id {
        toolbar::COLOR => true,
        toolbar::UNDO => {
            session.undo();
            true
        }
        toolbar::REDO => {
            session.redo();
            true
        }
        toolbar::CLEAR => {
            session.clear();
            true
        }
        _ => false,
    }
}

/// The outline-colour popup is a second, independent swatches popup. Call this
/// right after `handle_common_toolbar` so the two popups stay mutually
/// exclusive: its own button toggles it (and reports handled), every other id
/// dismisses it (and reports unhandled) without changing `color_open`.
/// Returns true only for the outline-colour button itself.
pub fn handle_outline_color_toolbar(
    _session: &mut Session,
    outline_color_open: &mut bool,
    id: &str,
) -> bool {
    *outline_color_open = id == toolbar::PROP_TEXT_OUTLINE_COLOR && !*outline_color_open;
    *outline_color_open || id == toolbar::PROP_TEXT_OUTLINE_COLOR
}

/// The text-style popup, toggled by its properties-row button. Call this
/// *before* `handle_common_toolbar`: neither the toggle nor the popup's own
/// buttons commit the open text draft, so bold / alignment / 「自动」 land on the
/// text being typed (`Session::restyle_selected` writes the live element
/// without history while a draft is open). The toggle closes the other
/// popups; any other id closes this one and reports unhandled.
pub fn handle_text_style_toolbar(
    session: &mut Session,
    text_style_open: &mut bool,
    color_open: &mut bool,
    outline_color_open: &mut bool,
    id: &str,
) -> bool {
    match id {
        toolbar::PROP_TEXT_STYLE => {
            *text_style_open = !*text_style_open;
            *color_open = false;
            *outline_color_open = false;
        }
        toolbar::PROP_TEXT_BOLD => session.toggle_text_bold(),
        toolbar::PROP_TEXT_ALIGN_LEFT => session.set_text_align(TextAlign::Left),
        toolbar::PROP_TEXT_ALIGN_CENTER => session.set_text_align(TextAlign::Center),
        toolbar::PROP_TEXT_ALIGN_RIGHT => session.set_text_align(TextAlign::Right),
        toolbar::PROP_TEXT_COLOR_AUTO => session.set_text_color(None),
        _ => match toolbar::text_size_preset(id) {
            Some(size) => session.set_text_font_size_preset(size),
            None => {
                *text_style_open = false;
                return false;
            }
        },
    }
    true
}

/// Fold a pending text draft into the document. Any click that leaves the text
/// field -- canvas or toolbar -- has to run this or the typed text is lost.
pub fn commit_text_draft(session: &mut Session, text: &mut Option<TextDraft>) {
    if let Some(edit) = text.take() {
        match edit.target {
            Some(id) => session.commit_text(id, &edit.buf),
            None => session.add_text(edit.pt, &edit.buf),
        }
    }
}

/// 丢弃输入（撤销 / 重做 / 取消）：新建的文字消失，再次编辑的元素恢复原样。
/// 返回是否真的有草稿被丢弃。
pub fn discard_text_draft(session: &mut Session, text: &mut Option<TextDraft>) -> bool {
    match text.take() {
        Some(edit) => {
            if let Some(id) = edit.target {
                session.discard_text(id);
            }
            true
        }
        None => false,
    }
}

/// 截图覆盖层的右键：按下和松开两个事件都会到画布。按下时若丢弃了正在
/// 输入的文字，随后那次松开必须被吞掉，否则它会落到「没有草稿 → 取消截图」
/// 分支，连同所有标注把整个截图关掉。
#[derive(Debug, Default)]
pub struct RightClickGate {
    swallow_release: bool,
}

impl RightClickGate {
    /// 右键按下。`discarded_draft` 为这次按下是否丢弃了文字草稿。
    pub fn pressed(&mut self, discarded_draft: bool) {
        self.swallow_release = discarded_draft;
    }

    /// 右键松开。返回 `true` 表示这次松开已被对应的按下消费，宿主什么都
    /// 不做；只吞一次。
    pub fn released(&mut self) -> bool {
        std::mem::take(&mut self.swallow_release)
    }
}

/// 每次改动输入缓冲区后调用：把文字（含未上屏的组合串）实时写进元素并
/// 重新排版，主体随之长大；插入点跟到最后一行。
pub fn sync_text_draft(session: &mut Session, text: &mut Option<TextDraft>) {
    let Some(edit) = text.as_mut() else {
        return;
    };
    let Some(id) = edit.target else {
        return;
    };
    session.update_text(id, &edit.buf);
    if let Some(el) = session.elements.iter().find(|e| e.id == id) {
        edit.follow(el);
    }
}

/// Second-row property buttons. Returns whether `id` was one of them; the
/// session defaults persist across tool switches, which is what makes the
/// "set once, draw many" flow work. Width, opacity and bubble size are
/// sliders, not buttons, so they never route through here.
pub fn handle_props(session: &mut Session, id: &str) -> bool {
    let handled = handle_prop_defaults(session, id);
    if handled {
        // 选中的文字 / 气泡跟着改（Snow Shot：选中后改样式作用于该元素）。
        session.restyle_selected(false);
    }
    handled
}

fn handle_prop_defaults(session: &mut Session, id: &str) -> bool {
    if id == toolbar::PROP_STROKE {
        session.stroke_enabled = !session.stroke_enabled;
        return true;
    }
    if id == toolbar::PROP_FILL {
        session.fill_enabled = !session.fill_enabled;
        return true;
    }
    if let Some(ends) = ArrowEnds::from_id(id) {
        session.arrow_ends = ends;
        return true;
    }
    if let Some(head) = ArrowHead::from_id(id) {
        session.arrow_head = head;
        return true;
    }
    if let Some(style) = BadgeStyle::from_id(id) {
        session.badge_style = style;
        return true;
    }
    if let Some(frame) = TextFrame::from_id(id) {
        // 气泡工具和文字工具共用这几个按钮 id；当前工具决定改哪一份默认值。
        // 气泡必须有主体，所以 None 不会写进 bubble_body。
        // 两边各自只接受自己的选项：气泡必须有主体，文字工具没有云朵。
        if session.tool == Tool::SpeechBubble {
            if frame.is_bubble_body() {
                session.bubble_body = frame;
            }
        } else if frame.is_text_frame() {
            session.text_frame = frame;
        }
        return true;
    }
    false
}

/// 属性行里画分组竖线的格子索引。竖线画在 `index` 格子左侧的空隙里
/// （见 `toolbar::prop_group_separator_x`），不占 flex 槽位，格子顺序和点击
/// 命中都不变。箭头行分三组：类型（直线/曲线）| 端点（左/右/两端/无）|
/// 箭头样式（填充/空心/横杠）与线宽，故在 2、6 处各画一条；形状行沿用旧的
/// 在 2 处一条；其余工具不分组。
fn prop_divider_indices(tool: Tool) -> &'static [usize] {
    if tool.is_arrow() {
        &[2, 6]
    } else if tool.is_shape() {
        &[2]
    } else {
        &[]
    }
}

/// The cells of the second row for `tool`. Shapes get outline/fill/width/line
/// style; arrows get their three variants, then ends/head/width; the number
/// tool shows its three bubble styles plus a size slider inline, so choosing a
/// number needs no second click into a popup. Opacity lives in the colour popup
/// for every tool, so no row carries alpha any more.
pub fn prop_cells(tool: Tool, frame: TextFrame) -> Vec<toolbar::PropCell> {
    use toolbar::PropCell::Btn;
    let mut cells: Vec<toolbar::PropCell> = Vec::new();
    if tool.is_shape() {
        // 矩形/椭圆是第二行最前面的形状类型组，与后面的描边、填充、线宽、
        // 线型用一条竖线分开；不再单独弹一个子选项条。
        cells.push(Btn(toolbar::SHAPE_RECT));
        cells.push(Btn(toolbar::SHAPE_ELLIPSE));
        cells.push(Btn(toolbar::PROP_STROKE));
        cells.push(Btn(toolbar::PROP_FILL));
        cells.push(toolbar::PropCell::WidthSlider);
        cells.extend(
            [
                toolbar::LINE_SOLID,
                toolbar::LINE_DASHED,
                toolbar::LINE_CLOUD,
            ]
            .map(Btn),
        );
    } else if tool.is_arrow() {
        // Straight / curve sit inline ahead of the arrow settings, so every
        // arrow property lives in one row and no picker is needed. The old
        // polyline variant was retired: it is kept in the id map so historical
        // annotations still render, but it no longer ships as a button.
        cells.extend([toolbar::ARROW, toolbar::CURVE_ARROW].map(Btn));
        cells.extend(
            [
                toolbar::PROP_ARROW_START,
                toolbar::PROP_ARROW_END,
                toolbar::PROP_ARROW_BOTH,
                toolbar::PROP_ARROW_NONE,
            ]
            .map(Btn),
        );
        cells.extend(
            [
                toolbar::PROP_HEAD_FILLED,
                toolbar::PROP_HEAD_OPEN,
                toolbar::PROP_HEAD_BAR,
            ]
            .map(Btn),
        );
        cells.push(toolbar::PropCell::WidthSlider);
    } else if tool == Tool::Text {
        // 文字边框：文字样式 + 描边开关/填充/线宽/线型 + 无边框/矩形/椭圆/菱形。
        // 气泡只在气泡工具里建，这里不再给对话/思考，避免同一种气泡两种存法。
        cells.push(Btn(toolbar::PROP_TEXT_STYLE));
        cells.push(Btn(toolbar::PROP_STROKE));
        cells.push(Btn(toolbar::PROP_FILL));
        cells.push(toolbar::PropCell::WidthSlider);
        // 圆角只作用于矩形和菱形主体；其它边框形态拖动它没有效果，直接隐藏。
        if matches!(frame, TextFrame::Rect | TextFrame::Diamond) {
            cells.push(toolbar::PropCell::CornerSlider);
        }
        cells.push(toolbar::PropCell::OutlineWidthSlider);
        cells.push(Btn(toolbar::PROP_TEXT_OUTLINE_COLOR));
        cells.extend(
            [
                toolbar::LINE_SOLID,
                toolbar::LINE_DASHED,
                toolbar::LINE_CLOUD,
            ]
            .map(Btn),
        );
        cells.extend(TextFrame::TEXT.map(|f| Btn(f.id())));
    } else if tool == Tool::SpeechBubble {
        // 对话气泡：描边/填充/线宽/线型 + 四种主体（矩形/椭圆/菱形/思考），尾巴可拖、可加、可删。
        // 主体选择作用于选中的气泡，同时是之后新建气泡的默认值；未选中的已有气泡不变。
        cells.push(Btn(toolbar::PROP_TEXT_STYLE));
        cells.push(Btn(toolbar::PROP_STROKE));
        cells.push(Btn(toolbar::PROP_FILL));
        cells.push(toolbar::PropCell::WidthSlider);
        // 圆角只作用于矩形和菱形主体；其它边框形态拖动它没有效果，直接隐藏。
        if matches!(frame, TextFrame::Rect | TextFrame::Diamond) {
            cells.push(toolbar::PropCell::CornerSlider);
        }
        cells.push(toolbar::PropCell::OutlineWidthSlider);
        cells.push(Btn(toolbar::PROP_TEXT_OUTLINE_COLOR));
        cells.extend(
            [
                toolbar::LINE_SOLID,
                toolbar::LINE_DASHED,
                toolbar::LINE_CLOUD,
            ]
            .map(Btn),
        );
        cells.extend(TextFrame::BUBBLE.map(|f| Btn(f.id())));
    } else if tool == Tool::Number {
        cells.extend(
            [
                toolbar::PROP_BADGE_FILLED,
                toolbar::PROP_BADGE_HOLLOW,
                toolbar::PROP_BADGE_SQUARE,
            ]
            .map(Btn),
        );
        cells.push(toolbar::PropCell::BadgeSizeSlider);
    } else if matches!(tool, Tool::Line | Tool::Highlighter) {
        // The new straight-line and highlighter tools expose a width slider.
        // The highlighter still floors the chosen value at HIGHLIGHTER_MIN_WIDTH
        // at draw time. Pen keeps its historically empty row.
        cells.push(toolbar::PropCell::WidthSlider);
    } else if tool == Tool::Spotlight {
        // Spotlight offers rect / ellipse / circle cutout kind on the second row.
        cells.extend(
            [
                toolbar::SPOTLIGHT_RECT,
                toolbar::SPOTLIGHT_ELLIPSE,
                toolbar::SPOTLIGHT_CIRCLE,
            ]
            .map(Btn),
        );
    }
    cells
}

/// The second row under the toolbar. Its content is entirely driven by the
/// active tool; buttons reuse the first row's style and the width cell is a
/// draggable slider.
pub struct PropsModel {
    /// Logical, window-local top-left of the row.
    pub origin: (f32, f32),
    pub tool: Tool,
    pub stroke_enabled: bool,
    pub fill_enabled: bool,
    pub stroke_width: f64,
    pub line_style: LineStyle,
    pub arrow_ends: ArrowEnds,
    pub arrow_head: ArrowHead,
    pub badge_style: BadgeStyle,
    /// Bubble radius in image px.
    pub badge_size: f64,
    /// Corner radius of framed text / rectangular bubbles, in image px.
    pub corner_radius: f64,
    /// Glyph outline width for text annotations, in image px (0 = off).
    pub text_outline_width: f64,
    /// Glyph outline colour for text annotations, ARGB.
    pub text_outline_color: u32,
    /// The outline-colour popup is open; highlights its toolbar button.
    pub outline_color_open: bool,
    /// The text-style popup is open; highlights its toolbar button.
    pub text_style_open: bool,
    /// Active spotlight cutout kind for highlighting the shape button.
    pub spotlight_kind: SpotlightKind,
    /// 文字边框形态，见 `TextFrame`。
    pub text_frame: TextFrame,
    /// 气泡工具当前选择的主体形态（新建气泡用）。
    pub bubble_body: TextFrame,
}

fn prop_active(model: &PropsModel, id: &str) -> bool {
    if id == toolbar::SHAPE_RECT {
        return model.tool == Tool::Rect;
    }
    if id == toolbar::SHAPE_ELLIPSE {
        return model.tool == Tool::Ellipse;
    }
    if id == toolbar::PROP_STROKE {
        return model.stroke_enabled;
    }
    if id == toolbar::PROP_FILL {
        return model.fill_enabled;
    }
    // The outline-colour button wears its own swatch and highlights while the
    // second popup is open, just like COLOR does for `color_open`.
    if id == toolbar::PROP_TEXT_OUTLINE_COLOR {
        return model.outline_color_open;
    }
    if id == toolbar::PROP_TEXT_STYLE {
        return model.text_style_open;
    }
    // The three arrow variants are prop buttons now: the active one tracks the
    // session's arrow tool rather than a stored style.
    if let Some(variant) = Tool::from_id(id).filter(|t| t.is_arrow()) {
        return variant == model.tool;
    }
    if let Some(style) = LineStyle::from_id(id) {
        return style == model.line_style;
    }
    if let Some(ends) = ArrowEnds::from_id(id) {
        return ends == model.arrow_ends;
    }
    if let Some(head) = ArrowHead::from_id(id) {
        return head == model.arrow_head;
    }
    if let Some(style) = BadgeStyle::from_id(id) {
        return style == model.badge_style;
    }
    if let Some(frame) = TextFrame::from_id(id) {
        // 气泡工具的按钮高亮当前气泡主体，文字工具高亮当前文字边框。
        let active = if model.tool == Tool::SpeechBubble {
            model.bubble_body
        } else {
            model.text_frame
        };
        return frame == active;
    }
    // Spotlight shape buttons: highlight the active cutout kind.
    if id == toolbar::SPOTLIGHT_RECT {
        return model.spotlight_kind == SpotlightKind::Rect;
    }
    if id == toolbar::SPOTLIGHT_ELLIPSE {
        return model.spotlight_kind == SpotlightKind::Ellipse;
    }
    if id == toolbar::SPOTLIGHT_CIRCLE {
        return model.spotlight_kind == SpotlightKind::Circle;
    }
    false
}

/// A callback receiving a 0..=1 slider ratio. Each caller maps it onto its own
/// value range (stroke width, opacity, bubble radius, corner radius).
pub type OnFraction<V> = Rc<dyn Fn(f64, &mut V, &mut Window, &mut Context<V>)>;

// Drag markers: gpui's active-drag keeps delivering moves after the pointer
// leaves the track (pointer capture), which hover-gated `on_mouse_move` cannot.
struct WidthSliderDrag;
struct AlphaSliderDrag;
struct BadgeSizeSliderDrag;
struct CornerSliderDrag;
struct OutlineWidthSliderDrag;

pub fn props_element<V: 'static>(
    model: PropsModel,
    on_item: OnItem<V>,
    on_width: OnFraction<V>,
    on_badge_size: OnFraction<V>,
    on_corner: OnFraction<V>,
    on_outline_width: OnFraction<V>,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let PropsModel {
        origin,
        tool,
        stroke_width,
        badge_size,
        corner_radius,
        text_outline_width,
        text_outline_color,
        ..
    } = model;
    let frame = if tool == Tool::SpeechBubble {
        model.bubble_body
    } else {
        model.text_frame
    };
    let cells = prop_cells(tool, frame);
    let mut children: Vec<AnyElement> = Vec::with_capacity(cells.len());
    // 在分组之间的空隙里画竖线：箭头行分「类型 | 端点 | 样式+线宽」三组，
    // 形状行分「矩形/椭圆 | 其余属性」两组。分隔线绝对定位，不占 flex 槽位，
    // 所以 `prop_cell_x` 和点击命中都不受影响。
    let mut separators: Vec<AnyElement> = Vec::new();
    for &index in prop_divider_indices(tool) {
        if index < cells.len() {
            let x = toolbar::prop_group_separator_x(&cells, index);
            separators.push(
                div()
                    .absolute()
                    .left(px(x as f32))
                    .top(px(9.))
                    .w(px(1.))
                    .h(px(26.))
                    .bg(theme::secondary_fg().opacity(0.18))
                    .into_any_element(),
            );
        }
    }
    for (i, cell) in cells.iter().enumerate() {
        match *cell {
            toolbar::PropCell::Btn(id) => {
                // The outline-colour button wears the current outline colour,
                // like the main colour button wears the stroke colour.
                let swatch = (id == toolbar::PROP_TEXT_OUTLINE_COLOR).then_some(text_outline_color);
                children.push(
                    toolbar_button(
                        id,
                        prop_active(&model, id),
                        false,
                        swatch,
                        on_item.clone(),
                        cx,
                    )
                    .into_any_element(),
                );
            }
            toolbar::PropCell::WidthSlider => {
                let track_x =
                    origin.0 + toolbar::BORDER as f32 + toolbar::prop_cell_x(&cells, i) as f32;
                children.push(
                    width_slider_cell(track_x, stroke_width, on_width.clone(), cx)
                        .into_any_element(),
                );
            }
            toolbar::PropCell::BadgeSizeSlider => {
                let track_x =
                    origin.0 + toolbar::BORDER as f32 + toolbar::prop_cell_x(&cells, i) as f32;
                children.push(
                    badge_size_slider_cell(track_x, badge_size, on_badge_size.clone(), cx)
                        .into_any_element(),
                );
            }
            toolbar::PropCell::CornerSlider => {
                let track_x =
                    origin.0 + toolbar::BORDER as f32 + toolbar::prop_cell_x(&cells, i) as f32;
                children.push(
                    corner_slider_cell(track_x, corner_radius, on_corner.clone(), cx)
                        .into_any_element(),
                );
            }
            toolbar::PropCell::OutlineWidthSlider => {
                let track_x =
                    origin.0 + toolbar::BORDER as f32 + toolbar::prop_cell_x(&cells, i) as f32;
                children.push(
                    outline_width_slider_cell(
                        track_x,
                        text_outline_width,
                        on_outline_width.clone(),
                        cx,
                    )
                    .into_any_element(),
                );
            }
        }
    }
    div()
        .absolute()
        .left(px(origin.0))
        .top(px(origin.1))
        // The inner row is the positioned ancestor for the painted group
        // divider, so it lands in the gap rather than at the window origin.
        .child(
            div()
                .relative()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(toolbar::ITEM_GAP as f32))
                .px(px(toolbar::PAD as f32))
                .py(px(toolbar::PAD as f32))
                .rounded_xl()
                .bg(theme::surface())
                .border_1()
                .border_color(theme::border())
                .shadow(chrome_shadow())
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .children(separators)
                .children(children),
        )
}

/// The width cell: track + `12px` readout, sized to `toolbar::SLIDER_W`.
fn width_slider_cell<V: 'static>(
    track_x: f32,
    width: f64,
    on_change: OnFraction<V>,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let readout = format!("{:.0}px", width);
    div()
        .w(px(toolbar::SLIDER_W as f32))
        .h(px(toolbar::BTN as f32))
        .flex()
        .items_center()
        .child(slider_row(
            "prop-width-track",
            WidthSliderDrag,
            track_x,
            toolbar::SLIDER_TRACK_W as f32,
            toolbar::fraction_for_width(width),
            readout,
            toolbar::SLIDER_READOUT_W as f32,
            on_change,
            cx,
        ))
}

/// The bubble-size cell: same track + readout as the width cell, mapped onto
/// the 8-40 px radius range the export burns.
fn badge_size_slider_cell<V: 'static>(
    track_x: f32,
    radius: f64,
    on_change: OnFraction<V>,
    cx: &mut Context<V>,
) -> impl IntoElement {
    div()
        .w(px(toolbar::SLIDER_W as f32))
        .h(px(toolbar::BTN as f32))
        .flex()
        .items_center()
        .child(slider_row(
            "badge-size-track",
            BadgeSizeSliderDrag,
            track_x,
            toolbar::SLIDER_TRACK_W as f32,
            toolbar::fraction_for_badge_radius(radius),
            format!("{radius:.0}px"),
            toolbar::SLIDER_READOUT_W as f32,
            on_change,
            cx,
        ))
}

/// The corner-radius cell: same track + readout as the width cell, mapped onto
/// the 0-24 px range used by framed text bodies.
fn corner_slider_cell<V: 'static>(
    track_x: f32,
    radius: f64,
    on_change: OnFraction<V>,
    cx: &mut Context<V>,
) -> impl IntoElement {
    div()
        .w(px(toolbar::SLIDER_W as f32))
        .h(px(toolbar::BTN as f32))
        .flex()
        .items_center()
        .id("corner-slider-cell")
        .tooltip(move |_, cx| {
            let view: AnyView = cx
                .new(|_| ToolLabel("圆角：作用于选中的和之后新建的矩形 / 菱形边框与气泡".into()))
                .into();
            view
        })
        .child(slider_row(
            "corner-radius-track",
            CornerSliderDrag,
            track_x,
            toolbar::SLIDER_TRACK_W as f32,
            toolbar::fraction_for_corner_radius(radius),
            format!("{radius:.0}px"),
            toolbar::SLIDER_READOUT_W as f32,
            on_change,
            cx,
        ))
}

/// The glyph outline-width cell: same track + readout as the width cell,
/// mapped onto the 0-6 px range used by text annotations.
fn outline_width_slider_cell<V: 'static>(
    track_x: f32,
    width: f64,
    on_change: OnFraction<V>,
    cx: &mut Context<V>,
) -> impl IntoElement {
    div()
        .w(px(toolbar::SLIDER_W as f32))
        .h(px(toolbar::BTN as f32))
        .flex()
        .items_center()
        .id("outline-width-slider-cell")
        .tooltip(move |_, cx| {
            let view: AnyView = cx
                .new(|_| ToolLabel("轮廓宽度：作用于选中的和之后新建的文字".into()))
                .into();
            view
        })
        .child(slider_row(
            "text-outline-width-track",
            OutlineWidthSliderDrag,
            track_x,
            toolbar::SLIDER_TRACK_W as f32,
            toolbar::fraction_for_outline_width(width),
            format!("{width:.0}px"),
            toolbar::SLIDER_READOUT_W as f32,
            on_change,
            cx,
        ))
}

/// Rail + filled portion + knob, then a fixed-width readout. The press already
/// maps to a value (so clicking the track jumps); `on_drag`/`on_drag_move`
/// keep the thumb following the pointer after it leaves the track, and the
/// mouse-up that ends the drag does not touch the value again.
#[allow(clippy::too_many_arguments)]
fn slider_row<T: 'static, V: 'static>(
    id: &'static str,
    drag: T,
    track_x: f32,
    track_w: f32,
    fraction: f64,
    readout: String,
    readout_w: f32,
    on_change: OnFraction<V>,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let f = fraction.clamp(0.0, 1.0) as f32;
    let knob = toolbar::KNOB as f32;
    let usable = (track_w - knob).max(1.0);
    let knob_x = f * usable;
    let hit_h = toolbar::TRACK_HIT_H as f32;
    let rail_h = toolbar::TRACK_H as f32;
    let press = on_change.clone();
    let dragged = on_change.clone();
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(toolbar::ROW_GAP as f32))
        .child(
            div()
                .id(id)
                .relative()
                .flex_none()
                .w(px(track_w))
                .h(px(hit_h))
                .cursor(CursorStyle::PointingHand)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        // 每次按下滑块是一次新的拖动：撤销只合并这次拖动里的改动。
                        crate::overlay::editor::begin_style_gesture();
                        let f = toolbar::slider_fraction(
                            f32::from(event.position.x) as f64,
                            track_x as f64,
                            track_w as f64,
                        );
                        press(f, this, window, cx);
                    }),
                )
                .on_drag(drag, |_, _, _, cx| cx.new(|_| gpui::Empty))
                .on_drag_move::<T>(cx.listener(
                    move |this, event: &gpui::DragMoveEvent<T>, window, cx| {
                        let bounds = event.bounds;
                        let f = toolbar::slider_fraction(
                            f32::from(event.event.position.x) as f64,
                            f32::from(bounds.origin.x) as f64,
                            f32::from(bounds.size.width) as f64,
                        );
                        dragged(f, this, window, cx);
                        cx.stop_propagation();
                    },
                ))
                .child(
                    div()
                        .absolute()
                        .left(px(0.))
                        .top(px((hit_h - rail_h) / 2.0))
                        .w(px(track_w))
                        .h(px(rail_h))
                        .rounded_full()
                        .bg(theme::input()),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(knob / 2.0))
                        .top(px((hit_h - rail_h) / 2.0))
                        .w(px(knob_x))
                        .h(px(rail_h))
                        .rounded_full()
                        .bg(theme::accent()),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(knob_x))
                        .top(px((hit_h - knob) / 2.0))
                        .w(px(knob))
                        .h(px(knob))
                        .rounded_full()
                        .bg(theme::accent())
                        .border_1()
                        .border_color(theme::surface()),
                ),
        )
        .child(
            div()
                .w(px(readout_w))
                .text_size(px(11.))
                .text_color(theme::secondary_fg())
                .child(readout),
        )
}

// ---- preview caches ---------------------------------------------------------

/// Identity of a mosaic readback: which elements, where, at what block size, and
/// how many path points -- extending a stroke inside its own bounds moves nothing else.
/// The last field hashes the path itself: a rotation (e.g. 90° / 180° about the
/// centre) can move every cell while bounds and point count stay the same.
pub type MosaicKey = Vec<(u64, Rect, i32, usize, u64)>;

fn points_hash(points: &[Point]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in points {
        p.x.to_bits().hash(&mut h);
        p.y.to_bits().hash(&mut h);
    }
    h.finish()
}

#[derive(Default)]
pub struct MosaicTiles {
    pub tiles: Vec<(Rect, u32)>,
    pub covered: Vec<u64>,
}

/// Last mosaic readback, keyed by the elements that produced it. Hosts repaint
/// every frame; without this each mosaic costs a readback per frame. Shared via
/// `Rc` so a cache hit does not clone a tiles Vec that can hold thousands.
pub type MosaicCache = RefCell<Option<(MosaicKey, Rc<MosaicTiles>)>>;

/// Averaged mosaic cells for the visible elements. `readback(x, y, w, h)`
/// returns BGRA pixels of that edit-space rect (`pixels, w, h, stride`);
/// `extent` bounds the requests.
pub fn mosaic_tiles(
    cache: &MosaicCache,
    marks: &[Element],
    extent: (u32, u32),
    mut readback: impl FnMut(u32, u32, u32, u32) -> Option<(Vec<u8>, u32, u32, u32)>,
) -> Rc<MosaicTiles> {
    let mut out = MosaicTiles::default();
    let key: MosaicKey = marks
        .iter()
        .filter_map(|el| match &el.shape {
            Shape::Mosaic { points, block_size } => Some((
                el.id,
                el.bounds,
                *block_size,
                points.len(),
                points_hash(points),
            )),
            _ => None,
        })
        .collect();
    if let Some((cached_key, tiles)) = cache.borrow().as_ref()
        && *cached_key == key
    {
        return tiles.clone();
    }
    for el in marks {
        let Shape::Mosaic { points, block_size } = &el.shape else {
            continue;
        };
        let block = (*block_size).max(2);
        let cells = crate::overlay::editor::mosaic_cells(points, block);
        if cells.is_empty() {
            continue;
        }
        // Read back one grid-aligned rect covering every cell, then average
        // inside it. Per-cell readbacks would be one round trip per tile.
        // ponytail: every new path point invalidates the cache and re-reads the
        // whole stroke bounds. Fine up to a few hundred cells; if smudging across
        // a full screen drops frames, cache per element id and only read back the
        // cells the newest segment added.
        let gx0 = cells.iter().map(|c| c.0).min().unwrap_or(0);
        let gy0 = cells.iter().map(|c| c.1).min().unwrap_or(0);
        let gx1 = cells.iter().map(|c| c.0).max().unwrap_or(0) + 1;
        let gy1 = cells.iter().map(|c| c.1).max().unwrap_or(0) + 1;
        let x = (gx0 * block).clamp(0, extent.0 as i32) as u32;
        let y = (gy0 * block).clamp(0, extent.1 as i32) as u32;
        let w = (gx1 * block).clamp(0, extent.0 as i32) as u32 - x;
        let h = (gy1 * block).clamp(0, extent.1 as i32) as u32 - y;
        if w < 1 || h < 1 {
            continue;
        }
        let Some((px, cw, ch, stride)) = readback(x, y, w, h) else {
            continue;
        };
        for (gx, gy) in cells {
            let cx0 = (gx * block - x as i32).clamp(0, cw as i32);
            let cy0 = (gy * block - y as i32).clamp(0, ch as i32);
            let cx1 = (gx * block + block - x as i32).clamp(0, cw as i32);
            let cy1 = (gy * block + block - y as i32).clamp(0, ch as i32);
            if cx1 <= cx0 || cy1 <= cy0 {
                continue;
            }
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            for sy in cy0..cy1 {
                for sx in cx0..cx1 {
                    let i = (sy as u32 * stride + sx as u32 * 4) as usize;
                    if i + 2 >= px.len() {
                        continue;
                    }
                    b += px[i] as u32;
                    g += px[i + 1] as u32;
                    r += px[i + 2] as u32;
                    n += 1;
                }
            }
            if n == 0 {
                continue;
            }
            let rgb = ((r / n) << 16) | ((g / n) << 8) | (b / n);
            out.tiles.push((
                Rect::new(
                    (gx * block) as f64,
                    (gy * block) as f64,
                    block as f64,
                    block as f64,
                ),
                rgb,
            ));
        }
        out.covered.push(el.id);
    }
    let out = Rc::new(out);
    *cache.borrow_mut() = Some((key, out.clone()));
    out
}

/// Cached coverage runs, keyed per element id by a geometry/style fingerprint.
/// Drawing or moving one stroke now re-rasterizes only that stroke; badges,
/// text, mosaics and spotlights never rebuild any vector mask. `None` is the
/// empty cache, keeping `RefCell::new(None)` initializers valid for all hosts
/// (`OverlayView`, `PinEdit`, `Pin`).
pub type MarkMasks = (Vec<Element>, Vec<Option<Rc<ElementRuns>>>);
pub type MaskCache = RefCell<Option<MarkMasks>>;

/// Coverage runs aligned 1:1 with the element list that produced them. A
/// per-element fingerprint cache was measured on 200 rects and a 5000-point
/// pen stroke and showed no gain: the cost is the per-frame element clone,
/// not re-rasterization, so the simpler whole-list key stays.
pub fn mark_masks(cache: &MaskCache, marks: &[Element]) -> Vec<Option<Rc<ElementRuns>>> {
    if let Some((key, masks)) = cache.borrow().as_ref()
        && key.as_slice() == marks
    {
        return masks.clone();
    }
    let masks: Vec<Option<Rc<ElementRuns>>> = marks
        .iter()
        .map(|el| {
            let cov = element_coverage(el);
            let runs = ElementRuns {
                fill: cov.fill.map(|m| m.runs()).unwrap_or_default(),
                stroke: cov.stroke.map(|m| m.runs()).unwrap_or_default(),
            };
            (!runs.is_empty()).then(|| Rc::new(runs))
        })
        .collect();
    *cache.borrow_mut() = Some((marks.to_vec(), masks.clone()));
    masks
}

/// Cached runs of the whole-image dim layer. Keyed only by the spotlight
/// elements and the image rect: drawing or moving an ordinary annotation can
/// no longer invalidate it, and with no spotlight nothing is rasterized.
pub type SpotlightDimCache = RefCell<Option<(Vec<Element>, Rect, Option<Rc<Vec<CoverageRun>>>)>>;

pub fn spotlight_dim_runs(
    cache: &SpotlightDimCache,
    bounds: Rect,
    marks: &[Element],
) -> Option<Rc<Vec<CoverageRun>>> {
    // Nothing to dim: skip the full scan, the cache write and the w×h mask.
    if !marks
        .iter()
        .any(|el| matches!(el.shape, Shape::Spotlight { .. }))
    {
        return None;
    }
    let spots: Vec<Element> = marks
        .iter()
        .filter(|el| matches!(el.shape, Shape::Spotlight { .. }))
        .cloned()
        .collect();
    if let Some((key, key_bounds, runs)) = cache.borrow().as_ref()
        && key.as_slice() == spots
        && *key_bounds == bounds
    {
        return runs.clone();
    }
    // `spotlight_dim_mask` filters spotlights itself, so pass only that subset:
    // identical pixels, without re-scanning unrelated annotations.
    let runs = spotlight_dim_mask(bounds, &spots).map(|mask| Rc::new(mask.runs()));
    *cache.borrow_mut() = Some((spots, bounds, runs.clone()));
    runs
}

// ---- painting ---------------------------------------------------------------

/// Paints the mosaic tiles and every non-text element. Text is a GPUI div in
/// the host's element tree (`text_layer`); the CPU composite handles export.
/// The last argument is the selected element (only bubbles get handles) and
/// the host's visible area that places the bubble's "+" handle.
pub fn paint_marks(
    window: &mut Window,
    marks: &[Element],
    masks: &[Option<Rc<ElementRuns>>],
    mosaic: &MosaicTiles,
    offset: Point,
    scale: f32,
    (selected, view): (Option<u64>, Option<Rect>),
) {
    for (r, color) in &mosaic.tiles {
        window.paint_quad(fill(rect_to_bounds_at(*r, offset, scale), rgb(*color)));
    }
    for (el, mask) in marks.iter().zip(masks.iter()) {
        match &el.shape {
            Shape::Mosaic { .. } => {
                if !mosaic.covered.contains(&el.id) {
                    window.paint_quad(fill(
                        rect_to_bounds_at(el.bounds, offset, scale),
                        gpui::hsla(0., 0., 0.5, 0.35),
                    ));
                }
            }
            // 纯文字不出 coverage；带边框/气泡的文字要和导出一样画出框。
            Shape::Text { frame, .. } if *frame != TextFrame::None => {
                let Some(runs) = mask else { continue };
                if let Some(fill_color) = el.fill {
                    paint_mask(window, &runs.fill, offset, scale, argb_color(fill_color));
                }
                paint_mask(window, &runs.stroke, offset, scale, argb_color(el.stroke));
            }
            Shape::Text { .. } => {}
            _ => {
                let Some(runs) = mask else { continue };
                if let Some(fill_color) = el.fill {
                    paint_mask(window, &runs.fill, offset, scale, argb_color(fill_color));
                }
                paint_mask(window, &runs.stroke, offset, scale, argb_color(el.stroke));
            }
        }
    }
    if let Some(el) = selected.and_then(|id| marks.iter().find(|e| e.id == id)) {
        paint_selection(window, el, offset, scale, view);
    }
}

/// 选中元素的指示：外接框细线 + （气泡）每条尾巴的尖端 / 基部控制点和
/// 「加尾巴」控制点（位置由 `view` 决定，见 `bubble::add_tail_anchor`）。
/// 和 Snow Shot 一样，控制点只在选中单个气泡时出现。
fn paint_selection(
    window: &mut Window,
    el: &Element,
    offset: Point,
    scale: f32,
    view: Option<Rect>,
) {
    let line = 1.0_f32;
    let b = rect_to_bounds_at(el.bounds, offset, scale);
    let pad = px(2.0);
    let (x, y) = (b.origin.x - pad, b.origin.y - pad);
    let (w, h) = (b.size.width + pad * 2.0, b.size.height + pad * 2.0);
    let mut accent = theme::accent();
    accent.a *= 0.7;
    // 旋转控制点：引线 + 空心圆，和尾巴 / 「加尾巴」控制点区分开。
    let s = scale as f64;
    if let Some(hp) = rotate_handle(el, view) {
        let c = rotation_center(el);
        let (dx, dy) = (hp.x - c.x, hp.y - c.y);
        let len = dx.hypot(dy).max(1e-6);
        let (ux, uy) = (dx / len, dy / len);
        // 引线从外框边（含 2px 间距）画到圆的边上。
        let from = el.bounds.height / 2.0 + 2.0 * s;
        let to = len - 7.0 * s;
        if to > from {
            let seg = [
                Point {
                    x: c.x + ux * from,
                    y: c.y + uy * from,
                },
                Point {
                    x: c.x + ux * to,
                    y: c.y + uy * to,
                },
            ];
            if let Some(m) = stroke_mask(&seg, s) {
                paint_mask(window, &m.runs(), offset, scale, accent.to_rgb());
            }
        }
        let hc = point(
            px((hp.x - offset.x) as f32 / scale),
            px((hp.y - offset.y) as f32 / scale),
        );
        let r = 6.0_f32;
        window.paint_quad(
            fill(
                Bounds {
                    origin: point(hc.x - px(r), hc.y - px(r)),
                    size: size(px(r * 2.0), px(r * 2.0)),
                },
                theme::accent(),
            )
            .corner_radii(px(r)),
        );
        let ri = 3.5_f32;
        window.paint_quad(
            fill(
                Bounds {
                    origin: point(hc.x - px(ri), hc.y - px(ri)),
                    size: size(px(ri * 2.0), px(ri * 2.0)),
                },
                white(),
            )
            .corner_radii(px(ri)),
        );
    }
    // 存了角度的元素：选中框跟着转（本地框外扩 2px 后的四个角连成闭合线）。
    if el.rotation != 0.0 {
        let p = 2.0 * s;
        let grown = Rect::new(
            el.bounds.x - p,
            el.bounds.y - p,
            el.bounds.width + p * 2.0,
            el.bounds.height + p * 2.0,
        );
        let corners = rotated_corners(grown, el.rotation);
        let ring = [corners[0], corners[1], corners[2], corners[3], corners[0]];
        if let Some(m) = stroke_mask(&ring, s) {
            paint_mask(window, &m.runs(), offset, scale, accent.to_rgb());
        }
        return;
    }
    for edge in [
        Bounds {
            origin: point(x, y),
            size: size(w, px(line)),
        },
        Bounds {
            origin: point(x, y + h - px(line)),
            size: size(w, px(line)),
        },
        Bounds {
            origin: point(x, y),
            size: size(px(line), h),
        },
        Bounds {
            origin: point(x + w - px(line), y),
            size: size(px(line), h),
        },
    ] {
        window.paint_quad(fill(edge, accent));
    }
    let half = 4.0_f32;
    for p in tail_handles(el) {
        let c = point(
            px((p.x - offset.x) as f32 / scale),
            px((p.y - offset.y) as f32 / scale),
        );
        window.paint_quad(fill(
            Bounds {
                origin: point(c.x - px(half + 1.0), c.y - px(half + 1.0)),
                size: size(px(half * 2.0 + 2.0), px(half * 2.0 + 2.0)),
            },
            white(),
        ));
        window.paint_quad(fill(
            Bounds {
                origin: point(c.x - px(half), c.y - px(half)),
                size: size(px(half * 2.0), px(half * 2.0)),
            },
            theme::accent(),
        ));
    }
    // 「加尾巴」控制点：默认在主体底边中点下方，下方放不下时在顶边上方；
    // 一条细引线连到主体最近的那条边，圆点里一个「+」。
    if let Some(p) = add_tail_handle(el, view) {
        let c = point(
            px((p.x - offset.x) as f32 / scale),
            px((p.y - offset.y) as f32 / scale),
        );
        if super::bubble::add_tail_above(el.bounds, p) {
            let bottom = b.origin.y - pad;
            if c.y + px(6.0) < bottom {
                window.paint_quad(fill(
                    Bounds {
                        origin: point(c.x - px(0.5), c.y + px(6.0)),
                        size: size(px(1.0), bottom - c.y - px(6.0)),
                    },
                    accent,
                ));
            }
        } else {
            let top = b.origin.y + b.size.height + pad;
            if c.y - px(6.0) > top {
                window.paint_quad(fill(
                    Bounds {
                        origin: point(c.x - px(0.5), top),
                        size: size(px(1.0), c.y - px(6.0) - top),
                    },
                    accent,
                ));
            }
        }
        let r = 6.0_f32;
        window.paint_quad(
            fill(
                Bounds {
                    origin: point(c.x - px(r + 1.0), c.y - px(r + 1.0)),
                    size: size(px(r * 2.0 + 2.0), px(r * 2.0 + 2.0)),
                },
                white(),
            )
            .corner_radii(px(r + 1.0)),
        );
        window.paint_quad(
            fill(
                Bounds {
                    origin: point(c.x - px(r), c.y - px(r)),
                    size: size(px(r * 2.0), px(r * 2.0)),
                },
                theme::accent(),
            )
            .corner_radii(px(r)),
        );
        for (w, h) in [(7.0_f32, 1.5_f32), (1.5, 7.0)] {
            window.paint_quad(fill(
                Bounds {
                    origin: point(c.x - px(w / 2.0), c.y - px(h / 2.0)),
                    size: size(px(w), px(h)),
                },
                white(),
            ));
        }
    }
}

/// Full-ARGB to the gpui colour the preview paints, alpha included: the
/// properties row's opacity must look the same on screen as in the export.
fn argb_color(argb: u32) -> gpui::Rgba {
    let mut c = rgb(argb & 0x00FF_FFFF);
    c.a = ((argb >> 24) & 0xFF) as f32 / 255.0;
    c
}

/// Paint one element's coverage mask as alpha-weighted quads, one per
/// constant-coverage run of physical pixels.
///
/// The mask IS the per-pixel coverage the export composite blends
/// (`composite::element_mask`), so the preview cannot drift from the saved
/// image. Each run becomes a quad whose logical coordinates are physical/scale,
/// which `paint_quad` multiplies back by `scale_factor`: at 100%/125%/.../200%
/// DPI every quad lands exactly on whole device pixels, and the coverage alpha
/// supplies the antialiasing the quad pipeline itself does not have (plain
/// filled quads take a hard-edged fast path in the DirectX shader). Runs are
/// disjoint, so overlapping segments never double-blend -- the mask already
/// resolved them with max.
fn paint_mask(
    window: &mut Window,
    runs: &[CoverageRun],
    offset: Point,
    scale: f32,
    color: gpui::Rgba,
) {
    for run in runs {
        let mut c = color;
        c.a *= run.alpha as f32 / 255.0;
        window.paint_quad(fill(
            Bounds {
                origin: point(
                    px((run.x0 as f64 - offset.x) as f32 / scale),
                    px((run.y as f64 - offset.y) as f32 / scale),
                ),
                size: size(px((run.x1 - run.x0) as f32 / scale), px(1.0 / scale)),
            },
            c,
        ));
    }
}

/// Paint the global dim layer. Called before `paint_marks` so a spotlight's
/// clear cutout shows the screenshot and annotations inside it stay bright.
pub fn paint_spotlight(window: &mut Window, runs: &[CoverageRun], offset: Point, scale: f32) {
    paint_mask(
        window,
        runs,
        offset,
        scale,
        argb_color(spotlight_dim_argb()),
    );
}

pub fn rect_to_bounds(r: Rect, scale: f32) -> Bounds<Pixels> {
    rect_to_bounds_at(r, Point { x: 0.0, y: 0.0 }, scale)
}

fn rect_to_bounds_at(r: Rect, offset: Point, scale: f32) -> Bounds<Pixels> {
    Bounds {
        origin: point(
            px((r.x - offset.x) as f32 / scale),
            px((r.y - offset.y) as f32 / scale),
        ),
        size: size(px(r.width as f32 / scale), px(r.height as f32 / scale)),
    }
}

// ---- text layer -------------------------------------------------------------

pub struct TextLayer<'a> {
    /// Logical, window-local box the text is clipped to.
    pub frame: Rect,
    /// Edit-space point at the frame's origin, physical px.
    pub offset: Point,
    pub scale: f32,
    pub elements: &'a [Element],
    /// 正在输入的草稿：只用来决定在哪个元素上画插入点，文字本身已经实时
    /// 写进元素（`sync_text_draft`），颜色 / 轮廓跟元素走。
    pub draft: Option<&'a TextDraft>,
}

/// Eight copies around a circle of radius `r` used for the live glyph outline.
/// GPUI text has no stroke or shadow, so the preview keeps eight offset copies;
/// the diagonals sit on the circle (`r/√2`) rather than the square's corners so
/// the ring approximates the export's round dilation (`text_outline`).
fn text_outline_offsets(r: f32) -> [(f32, f32); 8] {
    let d = r * std::f32::consts::FRAC_1_SQRT_2;
    [
        (r, 0.0),
        (-r, 0.0),
        (0.0, r),
        (0.0, -r),
        (d, d),
        (d, -d),
        (-d, d),
        (-d, -d),
    ]
}

/// Text elements, drawn line by line exactly where the export puts them
/// (`editor::text_placement`): framed text and bubbles centre each wrapped line
/// in the body's content box, plain text is left-aligned. The element being
/// typed into already holds the live buffer (`sync_text_draft`), so the draft
/// only adds a caret. An optional outline is painted first at eight offsets
/// around a circle, then the fill on top (the export dilates instead).
pub fn text_layer(layer: TextLayer<'_>) -> impl IntoElement {
    let TextLayer {
        frame,
        offset,
        scale,
        elements,
        draft,
    } = layer;
    let editing = draft.and_then(|d| d.target);
    let committed: Vec<_> = elements
        .iter()
        .filter_map(|el| {
            let Shape::Text {
                font_size,
                outline_width,
                outline_color,
                attrs,
                ..
            } = &el.shape
            else {
                return None;
            };
            let placement = text_placement(el)?;
            let caret = editing == Some(el.id);
            let mut lines = placement.lines.clone();
            // 插入点：所在视觉行 + 行内字节偏移。画成一根不占宽度的细竖条，
            // 不再往行里拼 '|'，所以插入点在行中间时后面的字不会被挤开，
            // 居中 / 右对齐的行也不会因为插入点而挪动。导出从不画插入点。
            let caret_at = caret.then(|| {
                if lines.is_empty() {
                    // 空文字：插入点按对齐落在内容框里垂直居中（带框）或
                    // 外接框顶边（纯文字）。
                    let at = placement.empty_anchor(el.bounds);
                    lines.push((String::new(), at.x, at.y));
                    return (0, 0);
                }
                let text = match &el.shape {
                    Shape::Text { text, .. } => text.as_str(),
                    _ => "",
                };
                let rows: Vec<String> = lines.iter().map(|(l, _, _)| l.clone()).collect();
                let spans = text_edit::line_spans(text, &rows);
                let at = draft.map_or(text.len(), |d| d.caret_index());
                let (row, col) = text_edit::caret_line_col(&spans, at);
                let row = row.min(lines.len() - 1);
                (row, text_edit::clamp(&lines[row].0, col))
            });
            // 选区：每个视觉行上选中的行内区间（只在实时预览里画高亮，
            // 导出不画）。
            let selected: Vec<Option<(usize, usize)>> =
                match (caret, draft.and_then(|d| d.selection())) {
                    (true, Some(sel)) => {
                        let text = match &el.shape {
                            Shape::Text { text, .. } => text.as_str(),
                            _ => "",
                        };
                        let rows: Vec<String> = lines.iter().map(|(l, _, _)| l.clone()).collect();
                        text_edit::line_spans(text, &rows)
                            .into_iter()
                            .zip(&lines)
                            .map(|(span, (line, _, _))| {
                                text_edit::selection_on_line(span, (sel.start, sel.end)).map(
                                    |(a, b)| (text_edit::clamp(line, a), text_edit::clamp(line, b)),
                                )
                            })
                            .collect()
                    }
                    _ => Vec::new(),
                };
            let size = px(*font_size as f32 / scale);
            let line_height = px(placement.line_height as f32 / scale);
            let line_div = |child: AnyElement, x: f64, y: f64, dx: f32, dy: f32, color: u32| {
                let top = (y - offset.y) as f32 / scale + dy;
                let d = div()
                    .absolute()
                    .top(px(top))
                    .h(line_height)
                    .line_height(line_height)
                    .whitespace_nowrap()
                    .font_family(text_raster::FONT_FAMILY)
                    .font_weight(if attrs.bold {
                        FontWeight::BOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(argb_color(color))
                    .text_size(size);
                // 居中 / 右对齐：给一个以锚点为中心 / 右边的宽盒子，让 GPUI
                // 在盒子里排这一行（与导出 `composite::aligned_left` 同一锚点），
                // 盒子宽到足以放下任何一行，不会触发 GPUI 自己换行。
                let anchor = (x - offset.x) as f32 / scale + dx;
                let wide = 8192.0_f32;
                let d = match placement.align {
                    TextAlign::Left => d.left(px(anchor)),
                    TextAlign::Center => d
                        .left(px(anchor - wide / 2.0))
                        .w(px(wide))
                        .flex()
                        .justify_center(),
                    TextAlign::Right => d.left(px(anchor - wide)).w(px(wide)).flex().justify_end(),
                };
                d.child(child).into_any_element()
            };
            let mut parts: Vec<AnyElement> = Vec::new();
            // 选区高亮垫在所有文字（含描边）下面：整行用透明字排一遍，
            // 只给选中的那段铺底色，宽度和对齐跟真正的文字一样。
            for (i, (line, x, y)) in lines.iter().enumerate() {
                if let Some(Some((a, b))) = selected.get(i) {
                    let child = selection_row(line, *a, *b, line_height).into_any_element();
                    parts.push(line_div(child, *x, *y, 0.0, 0.0, 0));
                }
            }
            if *outline_width > 0.0 {
                let r = (*outline_width).round().max(1.0) as f32 / scale;
                for (dx, dy) in text_outline_offsets(r) {
                    for (line, x, y) in &lines {
                        let child = line.clone().into_any_element();
                        parts.push(line_div(child, *x, *y, dx, dy, *outline_color));
                    }
                }
            }
            let color = element_text_argb(el);
            for (i, (line, x, y)) in lines.iter().enumerate() {
                let child = match caret_at {
                    Some((row, col)) if row == i => {
                        caret_row(line, col, line_height, scale, color).into_any_element()
                    }
                    _ => line.clone().into_any_element(),
                };
                parts.push(line_div(child, *x, *y, 0.0, 0.0, color));
            }
            let group = div().children(parts);
            Some(if caret { group.occlude() } else { group })
        })
        .collect();
    div()
        .absolute()
        .left(px(frame.x as f32))
        .top(px(frame.y as f32))
        .w(px(frame.width as f32))
        .h(px(frame.height as f32))
        .overflow_hidden()
        .children(committed)
}

/// 文字选区的底色（实时预览专用，导出不画）。
const SELECTION_ARGB: u32 = 0x6633_99FF;

/// 选区高亮行：`前半 | 选中 | 后半`，字是透明的（由调用方给透明色），
/// 只有选中段铺底色，所以宽度、对齐都和真正那一行一致。
fn selection_row(line: &str, from: usize, to: usize, line_height: Pixels) -> gpui::Div {
    let to = to.min(line.len());
    let from = from.min(to);
    let (before, rest) = line.split_at(from);
    let (picked, after) = rest.split_at(to - from);
    div()
        .flex()
        .flex_row()
        .h(line_height)
        .when(!before.is_empty(), |d| d.child(before.to_string()))
        .child(
            div()
                .h(line_height)
                .bg(argb_color(SELECTION_ARGB))
                .child(picked.to_string()),
        )
        .when(!after.is_empty(), |d| d.child(after.to_string()))
}

/// 插入点所在的一行：`前半 | 插入点 | 后半`。插入点是一个 0 宽的盒子，
/// 里面绝对定位一根细竖条，所以整行宽度和不带插入点时一样。
fn caret_row(line: &str, col: usize, line_height: Pixels, scale: f32, color: u32) -> gpui::Div {
    let (before, after) = line.split_at(col.min(line.len()));
    let bar_w = (2.0 / scale).max(1.0);
    let caret = div().relative().w(px(0.)).h(line_height).child(
        div()
            .absolute()
            .top(px(0.))
            .left(px(-bar_w / 2.0))
            .w(px(bar_w))
            .h(line_height)
            .bg(argb_color(color)),
    );
    div()
        .flex()
        .flex_row()
        .h(line_height)
        .when(!before.is_empty(), |d| d.child(before.to_string()))
        .child(caret)
        .when(!after.is_empty(), |d| d.child(after.to_string()))
}

/// Number bubbles live in the element tree like text (they are not a vector
/// coverage mask), so the live preview draws the same disc/ring/square and
/// numeral the export rasterizer burns in `composite::draw_badge`. `elements`
/// includes the draft, so a bubble follows the cursor while the button is held
/// down.
pub fn badge_layer(
    frame: Rect,
    offset: Point,
    scale: f32,
    elements: &[Element],
) -> impl IntoElement {
    let committed = elements
        .iter()
        .filter_map(|el| {
            let Shape::Badge {
                number,
                style,
                radius,
            } = &el.shape
            else {
                return None;
            };
            let left = (el.bounds.x - offset.x) as f32 / scale;
            let top = (el.bounds.y - offset.y) as f32 / scale;
            let size = el.bounds.width as f32 / scale;
            let ink: gpui::Hsla = argb_color(el.stroke).into();
            let ring = (*radius * 0.16).max(1.5) as f32 / scale;
            let font = badge_font_size(*radius) as f32 / scale;
            let mut bubble = div()
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(size))
                .h(px(size))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(font))
                .font_family(text_raster::FONT_FAMILY);
            bubble = match style {
                BadgeStyle::Filled => bubble.rounded_full().bg(ink).text_color(white()),
                BadgeStyle::Hollow => bubble
                    .rounded_full()
                    .border(px(ring))
                    .border_color(ink)
                    .text_color(ink),
                BadgeStyle::Square => bubble.bg(ink).text_color(white()),
            };
            Some(bubble.child(number.to_string()))
        })
        .collect::<Vec<_>>();
    // Diagnostic ladder: prove the element tree actually received the bubbles.
    // Throttled to count changes so a 60 fps repaint does not spam the file.
    static LAST_BADGE_COUNT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
    let n = committed.len() as i32;
    if n != LAST_BADGE_COUNT.swap(n, std::sync::atomic::Ordering::Relaxed) {
        crate::perf::log_diag(&format!("badge_layer renders {n} bubble(s)"));
    }
    div()
        .absolute()
        .left(px(frame.x as f32))
        .top(px(frame.y as f32))
        .w(px(frame.width as f32))
        .h(px(frame.height as f32))
        .overflow_hidden()
        .children(committed)
}

// ---- toolbar ----------------------------------------------------------------

/// Callback for a toolbar button press, keyed by the button id.
pub type OnItem<V> = Rc<dyn Fn(&'static str, &mut V, &mut Window, &mut Context<V>)>;
/// Callback for a swatch pick: the ARGB stroke colour chosen.
pub type OnPick<V> = Rc<dyn Fn(u32, &mut V, &mut Window, &mut Context<V>)>;

pub struct ToolbarModel {
    /// Logical, window-local top-left of the bar.
    pub origin: (f32, f32),
    pub items: Vec<&'static str>,
    pub tool_id: &'static str,
    pub can_undo: bool,
    pub can_redo: bool,
    pub color_open: bool,
    pub stroke: u32,
    pub line_style: LineStyle,
}

fn chrome_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: theme::base().opacity(0.12),
        offset: point(px(0.), px(4.)),
        blur_radius: px(16.),
        spread_radius: px(0.),
        inset: false,
    }]
}

pub fn toolbar_element<V: 'static>(
    model: ToolbarModel,
    on_item: OnItem<V>,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let ToolbarModel {
        origin,
        items,
        tool_id,
        can_undo,
        can_redo,
        color_open,
        stroke,
        line_style,
    } = model;
    // Separators are painted in the gaps instead of occupying layout space:
    // hit-testing (`toolbar_item_at`) assumes one uniform BTN + ITEM_GAP pitch,
    // so an extra flex child would shift every slot after it.
    let mut buttons: Vec<AnyElement> = Vec::with_capacity(items.len());
    let mut separators: Vec<AnyElement> = Vec::new();
    for (i, id) in items.iter().enumerate() {
        if i > 0 && toolbar::starts_group(id) {
            let x = toolbar::separator_x(i) as f32;
            separators.push(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(9.))
                    .w(px(1.))
                    .h(px(26.))
                    .bg(theme::secondary_fg().opacity(0.18))
                    .into_any_element(),
            );
        }
        let is_color = *id == toolbar::COLOR;
        // The colour button tracks its popup, line-style buttons track the
        // active style, everything else tracks the active tool.
        let active = if is_color {
            color_open
        } else if *id == toolbar::SHAPE {
            tool_id == toolbar::RECT || tool_id == toolbar::ELLIPSE
        } else if *id == toolbar::ARROW_GROUP {
            tool_id == toolbar::ARROW
                || tool_id == toolbar::POLYLINE_ARROW
                || tool_id == toolbar::CURVE_ARROW
        } else if let Some(style) = LineStyle::from_id(id) {
            style == line_style
        } else {
            tool_id == *id
        };
        let dim = (*id == toolbar::UNDO && !can_undo) || (*id == toolbar::REDO && !can_redo);
        buttons.push(
            toolbar_button(
                id,
                active,
                dim,
                is_color.then_some(stroke),
                on_item.clone(),
                cx,
            )
            .into_any_element(),
        );
    }
    div()
        .absolute()
        .left(px(origin.0))
        .top(px(origin.1))
        // The inner row is the positioned ancestor for the painted separators,
        // so they land in the gaps rather than at the window origin.
        .child(
            div()
                .relative()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(toolbar::ITEM_GAP as f32))
                .px(px(toolbar::PAD as f32))
                .py(px(toolbar::PAD as f32))
                .rounded_xl()
                .bg(theme::surface())
                .border_1()
                .border_color(theme::border())
                .shadow(chrome_shadow())
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .children(buttons)
                .children(separators),
        )
}

pub struct SwatchesModel {
    /// Logical, window-local top-left of the popup.
    pub origin: (f32, f32),
    pub current: u32,
    /// Current opacity, percent; the swatch row stays the palette colour and
    /// the slider controls how it is composited.
    pub alpha: u8,
}

/// The colour popup: palette row plus the alpha slider. Opacity lives here so
/// every tool (shape, arrow, pen, text, number, mosaic) shares one control and
/// one source of truth (`Session.alpha`).
pub fn swatches_element<V: 'static>(
    model: SwatchesModel,
    on_pick: OnPick<V>,
    on_alpha: OnFraction<V>,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let SwatchesModel {
        origin,
        current,
        alpha,
    } = model;
    let alpha_label = div()
        .w(px(toolbar::ALPHA_LABEL_W as f32))
        .text_size(px(11.))
        .text_color(theme::secondary_fg())
        .child("透明度");
    div()
        .absolute()
        .left(px(origin.0))
        .top(px(origin.1))
        .flex()
        .flex_col()
        .items_start()
        .gap(px(toolbar::ROW_GAP as f32))
        .p(px(toolbar::PAD as f32))
        .rounded_xl()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .shadow(chrome_shadow())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(toolbar::SWATCH_GAP as f32))
                .children(theme::SWATCHES.map(|(hex, rgb24)| {
                    let argb = 0xFF00_0000 | rgb24;
                    let on_pick = on_pick.clone();
                    div()
                        .id(SharedString::from(hex))
                        .w(px(toolbar::SWATCH as f32))
                        .h(px(toolbar::SWATCH as f32))
                        .rounded_full()
                        .bg(rgb(rgb24))
                        .border_2()
                        .border_color(if current == argb {
                            theme::accent()
                        } else {
                            theme::border()
                        })
                        .cursor(CursorStyle::PointingHand)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                on_pick(argb, this, window, cx);
                            }),
                        )
                })),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(toolbar::ROW_GAP as f32))
                .child(alpha_label)
                .child(slider_row(
                    "alpha-track",
                    AlphaSliderDrag,
                    toolbar::alpha_track_x(origin.0 as f64) as f32,
                    toolbar::ALPHA_TRACK_W as f32,
                    alpha as f64 / 100.0,
                    format!("{alpha}%"),
                    toolbar::ALPHA_READOUT_W as f32,
                    on_alpha,
                    cx,
                )),
        )
}

/// The text-style popup (properties-row 「文字样式」 button): bold and the three
/// alignments, the font-size slider, then 「自动」 + palette for the text colour.
pub struct TextStyleModel {
    /// Logical, window-local top-left of the popup.
    pub origin: (f32, f32),
    /// Font size in image px.
    pub font_size: f64,
    pub bold: bool,
    pub align: TextAlign,
    /// Text colour RGB, `None` = 自动.
    pub color: Option<u32>,
}

struct FontSizeSliderDrag;

fn text_style_active(model: &TextStyleModel, id: &str) -> bool {
    match id {
        toolbar::PROP_TEXT_BOLD => model.bold,
        toolbar::PROP_TEXT_ALIGN_LEFT => model.align == TextAlign::Left,
        toolbar::PROP_TEXT_ALIGN_CENTER => model.align == TextAlign::Center,
        toolbar::PROP_TEXT_ALIGN_RIGHT => model.align == TextAlign::Right,
        _ => false,
    }
}

pub fn text_style_element<V: 'static>(
    model: TextStyleModel,
    on_item: OnItem<V>,
    on_font_size: OnFraction<V>,
    on_color: OnPick<V>,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let origin = model.origin;
    let buttons: Vec<AnyElement> = [
        toolbar::PROP_TEXT_BOLD,
        toolbar::PROP_TEXT_ALIGN_LEFT,
        toolbar::PROP_TEXT_ALIGN_CENTER,
        toolbar::PROP_TEXT_ALIGN_RIGHT,
    ]
    .into_iter()
    .map(|id| {
        toolbar_button(
            id,
            text_style_active(&model, id),
            false,
            None,
            on_item.clone(),
            cx,
        )
        .into_any_element()
    })
    .collect();
    // 字号档位：当前字号正好等于某一档时高亮它。
    let presets: Vec<AnyElement> = toolbar::TEXT_SIZE_PRESETS
        .into_iter()
        .map(|(id, text, size)| {
            let on = (model.font_size - size).abs() < 0.5;
            let on_item = on_item.clone();
            div()
                .id(id)
                .w(px(toolbar::TEXT_PRESET_W as f32))
                .h(px(toolbar::SWATCH as f32))
                .rounded(px(7.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.))
                .font_weight(FontWeight::BOLD)
                .text_color(if on {
                    theme::accent()
                } else {
                    theme::primary_fg()
                })
                .bg(if on {
                    theme::active_background()
                } else {
                    theme::transparent()
                })
                .border_1()
                .border_color(if on { theme::accent() } else { theme::border() })
                .cursor(CursorStyle::PointingHand)
                .tooltip(move |_, cx| {
                    let view: AnyView = cx.new(|_| ToolLabel(toolbar::label(id).into())).into();
                    view
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        on_item(id, this, window, cx);
                    }),
                )
                .child(text)
                .into_any_element()
        })
        .collect();
    let size_label = div()
        .w(px(toolbar::ALPHA_LABEL_W as f32))
        .text_size(px(11.))
        .text_color(theme::secondary_fg())
        .child("字号");
    let auto = model.color.is_none();
    let on_auto = on_item.clone();
    let auto_chip = div()
        .id(toolbar::PROP_TEXT_COLOR_AUTO)
        .w(px(toolbar::TEXT_AUTO_W as f32))
        .h(px(toolbar::SWATCH as f32))
        .rounded(px(7.))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.))
        .text_color(if auto {
            theme::accent()
        } else {
            theme::primary_fg()
        })
        .bg(if auto {
            theme::active_background()
        } else {
            theme::transparent()
        })
        .border_1()
        .border_color(if auto {
            theme::accent()
        } else {
            theme::border()
        })
        .cursor(CursorStyle::PointingHand)
        .tooltip(move |_, cx| {
            let view: AnyView = cx
                .new(|_| ToolLabel(toolbar::label(toolbar::PROP_TEXT_COLOR_AUTO).into()))
                .into();
            view
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                on_auto(toolbar::PROP_TEXT_COLOR_AUTO, this, window, cx);
            }),
        )
        .child("自动");
    let current = model.color;
    let swatches = theme::SWATCHES.map(|(hex, rgb24)| {
        let on_color = on_color.clone();
        div()
            .id(SharedString::from(format!("text-color-{hex}")))
            .w(px(toolbar::SWATCH as f32))
            .h(px(toolbar::SWATCH as f32))
            .rounded_full()
            .bg(rgb(rgb24))
            .border_2()
            .border_color(if current == Some(rgb24) {
                theme::accent()
            } else {
                theme::border()
            })
            .cursor(CursorStyle::PointingHand)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    on_color(rgb24, this, window, cx);
                }),
            )
    });
    div()
        .absolute()
        .left(px(origin.0))
        .top(px(origin.1))
        .flex()
        .flex_col()
        .items_start()
        .gap(px(toolbar::ROW_GAP as f32))
        .p(px(toolbar::PAD as f32))
        .rounded_xl()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .shadow(chrome_shadow())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(toolbar::ITEM_GAP as f32))
                .children(buttons)
                .child(div().w(px(
                    (toolbar::TEXT_PRESET_GAP - 2.0 * toolbar::ITEM_GAP) as f32
                )))
                .children(presets),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(toolbar::ROW_GAP as f32))
                .child(size_label)
                .child(slider_row(
                    "text-font-size-track",
                    FontSizeSliderDrag,
                    toolbar::alpha_track_x(origin.0 as f64) as f32,
                    toolbar::ALPHA_TRACK_W as f32,
                    toolbar::fraction_for_font_size(model.font_size),
                    format!("{:.0}px", model.font_size),
                    toolbar::ALPHA_READOUT_W as f32,
                    on_font_size,
                    cx,
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(toolbar::SWATCH_GAP as f32))
                .child(auto_chip)
                .children(swatches),
        )
}

/// Hover label for a toolbar button. gpui owns the show delay and placement; this
/// only has to render the bubble.
struct ToolLabel(SharedString);

impl Render for ToolLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(6.))
            .py(px(3.))
            .rounded_md()
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .text_color(theme::primary_fg())
            .text_size(px(12.))
            .child(self.0.clone())
    }
}

/// `swatch` is `Some` only for COLOR, which shows the current stroke colour
/// instead of an icon.
fn toolbar_button<V: 'static>(
    id: &'static str,
    active: bool,
    dim: bool,
    swatch: Option<u32>,
    on_item: OnItem<V>,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let fg = if dim {
        theme::disabled_fg()
    } else if active {
        theme::accent()
    } else {
        theme::primary_fg()
    };
    let idle_bg = if active {
        theme::active_background()
    } else {
        theme::transparent()
    };
    let hover_bg = if active {
        theme::active_background()
    } else {
        theme::elevated_surface()
    };
    div()
        .id(id)
        .w(px(toolbar::BTN as f32))
        .h(px(toolbar::BTN as f32))
        .rounded(px(7.))
        .flex()
        .items_center()
        .justify_center()
        .bg(idle_bg)
        .text_color(fg)
        .cursor(if dim {
            CursorStyle::Arrow
        } else {
            CursorStyle::PointingHand
        })
        .when(!dim, |el| el.hover(move |s| s.bg(hover_bg)))
        .child(match swatch {
            // Checkerboard behind the colour so the alpha byte is visible, not
            // just stored. A 2x2 grey/white grid reads as "transparent" at
            // 16 px without needing a pattern shader.
            Some(argb) => {
                let mut tint = rgb(argb & 0xFF_FFFF);
                tint.a = ((argb >> 24) & 0xFF) as f32 / 255.0;
                let half = toolbar::SWATCH_ICON / 2.0;
                div()
                    .relative()
                    .w(px(toolbar::SWATCH_ICON))
                    .h(px(toolbar::SWATCH_ICON))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(theme::surface_solid())
                    .border_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .absolute()
                            .left(px(half))
                            .top(px(0.))
                            .w(px(half))
                            .h(px(half))
                            .bg(theme::elevated_surface()),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(half))
                            .w(px(half))
                            .h(px(half))
                            .bg(theme::elevated_surface()),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(0.))
                            .size_full()
                            .rounded_full()
                            .bg(tint),
                    )
                    .into_any_element()
            }
            None => svg()
                .path(toolbar::icon_path(id).unwrap_or(""))
                .w(px(toolbar::ICON))
                .h(px(toolbar::ICON))
                .text_color(fg)
                .into_any_element(),
        })
        .tooltip(move |_, cx| {
            let view: AnyView = cx.new(|_| ToolLabel(toolbar::label(id).into())).into();
            view
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, _, window, cx| {
                on_item(id, view, window, cx);
                cx.stop_propagation();
            }),
        )
}

/// Mirror the rendered layout -- `PAD`, then one `BTN` every `BTN + ITEM_GAP`.
/// Splitting `geom.width` into equal slots instead drifts by the padding and can
/// land a click on Cancel in Complete's slot.
pub fn toolbar_item_at(p: Point, geom: Rect, items: &[&'static str]) -> Option<&'static str> {
    if items.is_empty() || !geom.contains(p) {
        return None;
    }
    let s = geom.width / toolbar::bar_size(items.len()).0;
    let pitch = (toolbar::BTN + toolbar::ITEM_GAP) * s;
    if pitch <= 0.0 {
        return None;
    }
    let rel = p.x - geom.x - toolbar::PAD * s;
    if rel < 0.0 {
        return None;
    }
    let i = (rel / pitch).floor();
    if rel - i * pitch > toolbar::BTN * s {
        return None;
    }
    items.get(i as usize).copied()
}

#[cfg(test)]
mod tests {

    #[test]
    fn right_release_after_a_discarding_press_is_swallowed_once() {
        let mut gate = RightClickGate::default();
        // 按下丢弃了草稿：随后的松开被吞掉，不会走到取消截图。
        gate.pressed(true);
        assert!(gate.released());
        // 只吞一次：下一次右键松开照常处理。
        assert!(!gate.released());
        // 没有草稿的按下不吞松开。
        gate.pressed(false);
        assert!(!gate.released());
        // 按下丢弃后又来一次没有草稿的按下（例如松开丢在窗口外）：标记被重置。
        gate.pressed(true);
        gate.pressed(false);
        assert!(!gate.released());
    }
    use super::*;
    use crate::overlay::toolbar::PropCell;

    /// Selecting the number tool shows its three bubble styles and the size
    /// slider directly on the second row -- no second click into a popup.
    #[test]
    fn number_row_has_three_styles_and_a_size_slider() {
        assert_eq!(
            prop_cells(Tool::Number, TextFrame::None),
            vec![
                PropCell::Btn(toolbar::PROP_BADGE_FILLED),
                PropCell::Btn(toolbar::PROP_BADGE_HOLLOW),
                PropCell::Btn(toolbar::PROP_BADGE_SQUARE),
                PropCell::BadgeSizeSlider,
            ]
        );
    }

    #[test]
    fn bubble_body_buttons_are_shared_with_the_text_tool() {
        let text_cells = prop_cells(Tool::Text, TextFrame::Rect);
        for id in [
            toolbar::PROP_TEXT_NONE,
            toolbar::PROP_TEXT_RECT,
            toolbar::PROP_TEXT_ELLIPSE,
            toolbar::PROP_TEXT_DIAMOND,
        ] {
            assert!(text_cells.contains(&PropCell::Btn(id)), "{id}");
        }
        // 文字工具不再提供气泡形态：气泡只由气泡工具创建。
        assert!(!text_cells.contains(&PropCell::Btn(toolbar::PROP_TEXT_THOUGHT)));
        let bubble_cells = prop_cells(Tool::SpeechBubble, TextFrame::Rect);
        for id in [
            toolbar::PROP_TEXT_RECT,
            toolbar::PROP_TEXT_ELLIPSE,
            toolbar::PROP_TEXT_DIAMOND,
            toolbar::PROP_TEXT_THOUGHT,
        ] {
            assert!(bubble_cells.contains(&PropCell::Btn(id)), "{id}");
        }
        assert!(!bubble_cells.contains(&PropCell::Btn(toolbar::PROP_TEXT_NONE)));
    }

    #[test]
    fn frame_prop_writes_bubble_body_only_on_the_bubble_tool() {
        let mut s = Session::new();
        s.tool = Tool::Text;
        assert!(handle_props(&mut s, toolbar::PROP_TEXT_DIAMOND));
        assert_eq!(s.text_frame, TextFrame::Diamond);
        assert_eq!(s.bubble_body, TextFrame::Rect);

        s.tool = Tool::SpeechBubble;
        assert!(handle_props(&mut s, toolbar::PROP_TEXT_THOUGHT));
        assert_eq!(s.bubble_body, TextFrame::ThoughtBubble);
        assert_eq!(s.text_frame, TextFrame::Diamond);
        // 气泡不能没有主体：None 按钮对 bubble_body 无效。
        assert!(handle_props(&mut s, toolbar::PROP_TEXT_NONE));
        assert_eq!(s.bubble_body, TextFrame::ThoughtBubble);
        // 文字工具也不接受云朵主体。
        s.tool = Tool::Text;
        assert!(handle_props(&mut s, toolbar::PROP_TEXT_THOUGHT));
        assert_eq!(s.text_frame, TextFrame::Diamond);
        s.tool = Tool::SpeechBubble;

        let model = PropsModel {
            origin: (0.0, 0.0),
            tool: Tool::SpeechBubble,
            stroke_enabled: true,
            fill_enabled: false,
            stroke_width: 4.0,
            line_style: LineStyle::Solid,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
            badge_style: BadgeStyle::Filled,
            badge_size: 12.0,
            corner_radius: 8.0,
            text_outline_width: 0.0,
            text_outline_color: 0xFF00_0000,
            outline_color_open: false,
            text_style_open: false,
            spotlight_kind: SpotlightKind::Ellipse,
            text_frame: s.text_frame,
            bubble_body: s.bubble_body,
        };
        assert!(prop_active(&model, toolbar::PROP_TEXT_THOUGHT));
        assert!(!prop_active(&model, toolbar::PROP_TEXT_DIAMOND));
    }

    #[test]
    fn text_and_bubble_rows_carry_the_corner_slider() {
        for tool in [Tool::Text, Tool::SpeechBubble] {
            let cells = prop_cells(tool, TextFrame::Rect);
            assert!(cells.contains(&PropCell::CornerSlider), "{tool:?}");
            assert!(cells.contains(&PropCell::OutlineWidthSlider), "{tool:?}");
            assert!(
                cells.contains(&PropCell::Btn(toolbar::PROP_TEXT_OUTLINE_COLOR)),
                "{tool:?}"
            );
            assert!(cells.contains(&PropCell::WidthSlider), "{tool:?}");
        }
        assert!(!prop_cells(Tool::Number, TextFrame::None).contains(&PropCell::CornerSlider));
        assert!(!prop_cells(Tool::Rect, TextFrame::None).contains(&PropCell::CornerSlider));
        assert!(
            !prop_cells(Tool::Rect, TextFrame::None).contains(&PropCell::OutlineWidthSlider),
            "outline width belongs only to text rows"
        );
    }

    #[test]
    fn outline_color_popup_toggles_on_its_own_id_and_dismisses_on_any_other() {
        let mut s = Session::new();
        let mut open = false;
        assert!(handle_outline_color_toolbar(
            &mut s,
            &mut open,
            toolbar::PROP_TEXT_OUTLINE_COLOR
        ));
        assert!(open);
        // Same button again closes it, and still reports handled.
        assert!(handle_outline_color_toolbar(
            &mut s,
            &mut open,
            toolbar::PROP_TEXT_OUTLINE_COLOR
        ));
        assert!(!open);
        // Reopen, then any other id dismisses it and reports unhandled.
        assert!(handle_outline_color_toolbar(
            &mut s,
            &mut open,
            toolbar::PROP_TEXT_OUTLINE_COLOR
        ));
        assert!(!handle_outline_color_toolbar(
            &mut s,
            &mut open,
            toolbar::COLOR
        ));
        assert!(!open);
        assert!(!handle_outline_color_toolbar(
            &mut s,
            &mut open,
            toolbar::TEXT
        ));
        assert!(!open);
        assert!(!handle_props(&mut s, toolbar::PROP_TEXT_OUTLINE_COLOR));
    }

    #[test]
    fn outline_color_button_tracks_its_popup_state() {
        let mut model = PropsModel {
            origin: (0.0, 0.0),
            tool: Tool::Text,
            stroke_enabled: true,
            fill_enabled: false,
            stroke_width: 4.0,
            line_style: LineStyle::Solid,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
            badge_style: BadgeStyle::Filled,
            badge_size: 12.0,
            corner_radius: 8.0,
            text_outline_width: 3.0,
            text_outline_color: 0xFF00_0000,
            outline_color_open: false,
            text_style_open: false,
            spotlight_kind: SpotlightKind::Ellipse,
            text_frame: TextFrame::Rect,
            bubble_body: TextFrame::Rect,
        };
        assert!(!prop_active(&model, toolbar::PROP_TEXT_OUTLINE_COLOR));
        model.outline_color_open = true;
        assert!(prop_active(&model, toolbar::PROP_TEXT_OUTLINE_COLOR));
        // The frame button keeps its own active state; both can highlight.
        assert!(prop_active(&model, toolbar::PROP_TEXT_RECT));
    }

    #[test]
    fn corner_slider_is_absent_for_frames_it_cannot_round() {
        for frame in [
            TextFrame::None,
            TextFrame::Ellipse,
            TextFrame::ThoughtBubble,
        ] {
            assert!(
                !prop_cells(Tool::Text, frame).contains(&PropCell::CornerSlider),
                "text frame {frame:?}"
            );
        }
        // Rectangles and diamonds round, both as text frames and bubble bodies.
        for frame in [TextFrame::Rect, TextFrame::Diamond] {
            assert!(prop_cells(Tool::Text, frame).contains(&PropCell::CornerSlider));
            assert!(prop_cells(Tool::SpeechBubble, frame).contains(&PropCell::CornerSlider));
        }
        for frame in [TextFrame::Ellipse, TextFrame::ThoughtBubble] {
            assert!(
                !prop_cells(Tool::SpeechBubble, frame).contains(&PropCell::CornerSlider),
                "bubble body {frame:?}"
            );
        }
        let wide = toolbar::props_size(&prop_cells(Tool::Text, TextFrame::Rect)).0;
        let narrow = toolbar::props_size(&prop_cells(Tool::Text, TextFrame::Ellipse)).0;
        assert!(narrow < wide, "the hidden slider must shrink the row");
    }

    #[test]
    fn common_and_outline_color_dispatchers_keep_one_popup_open() {
        let mut s = Session::new();
        let mut text = None;
        let mut color_open = false;
        let mut outline_open = false;
        // COLOR opens the main palette and dismisses the outline one.
        assert!(handle_common_toolbar(
            &mut s,
            &mut text,
            &mut color_open,
            toolbar::COLOR
        ));
        assert!(!handle_outline_color_toolbar(
            &mut s,
            &mut outline_open,
            toolbar::COLOR
        ));
        assert!(color_open && !outline_open);
        // The outline button closes the main palette and opens its own.
        assert!(!handle_common_toolbar(
            &mut s,
            &mut text,
            &mut color_open,
            toolbar::PROP_TEXT_OUTLINE_COLOR
        ));
        assert!(handle_outline_color_toolbar(
            &mut s,
            &mut outline_open,
            toolbar::PROP_TEXT_OUTLINE_COLOR
        ));
        assert!(!color_open && outline_open);
        // Any other button dismisses both.
        assert!(handle_common_toolbar(
            &mut s,
            &mut text,
            &mut color_open,
            toolbar::UNDO
        ));
        assert!(!handle_outline_color_toolbar(
            &mut s,
            &mut outline_open,
            toolbar::UNDO
        ));
        assert!(!color_open && !outline_open);
    }

    #[test]
    fn session_clamps_text_outline_width_but_keeps_the_colour() {
        let mut s = Session::new();
        assert_eq!(s.text_outline_width, 0.0);
        assert_eq!(s.text_outline_color, 0xFF00_0000);
        s.set_text_outline_width(-3.0);
        assert_eq!(s.text_outline_width, toolbar::TEXT_OUTLINE_MIN);
        s.set_text_outline_width(100.0);
        assert_eq!(s.text_outline_width, toolbar::TEXT_OUTLINE_MAX);
        s.set_text_outline_width(3.0);
        assert_eq!(s.text_outline_width, 3.0);
        s.set_text_outline_color(0x80FF_0000);
        assert_eq!(s.text_outline_color, 0x80FF_0000);
    }

    /// The row carries no opacity control (it lives in the colour popup) and
    /// no entry that opens a second number panel.
    #[test]
    fn number_row_has_no_alpha_and_no_popup_button() {
        let cells = prop_cells(Tool::Number, TextFrame::None);
        assert!(!cells.contains(&PropCell::WidthSlider));
        assert!(!cells.iter().any(|c| matches!(
            c,
            PropCell::Btn(id) if *id != toolbar::PROP_BADGE_FILLED
                && *id != toolbar::PROP_BADGE_HOLLOW
                && *id != toolbar::PROP_BADGE_SQUARE
        )));
        assert_eq!(
            cells
                .iter()
                .filter(|c| **c == PropCell::BadgeSizeSlider)
                .count(),
            1
        );
    }

    /// 形状行的前两个格子是矩形/椭圆，后面才是描边、填充、线宽和线型；
    /// 渲染时在这两组之间画一条竖线。
    #[test]
    fn shape_row_puts_rect_and_ellipse_before_the_other_properties() {
        let cells = prop_cells(Tool::Rect, TextFrame::None);
        assert_eq!(
            &cells[..2],
            &[
                PropCell::Btn(toolbar::SHAPE_RECT),
                PropCell::Btn(toolbar::SHAPE_ELLIPSE),
            ]
        );
        assert_eq!(
            &cells[2..],
            &[
                PropCell::Btn(toolbar::PROP_STROKE),
                PropCell::Btn(toolbar::PROP_FILL),
                PropCell::WidthSlider,
                PropCell::Btn(toolbar::LINE_SOLID),
                PropCell::Btn(toolbar::LINE_DASHED),
                PropCell::Btn(toolbar::LINE_CLOUD),
            ]
        );
        assert_eq!(prop_cells(Tool::Ellipse, TextFrame::None), cells);
    }

    #[test]
    fn shape_kind_buttons_switch_between_rect_and_ellipse() {
        for (id, want) in [
            (toolbar::SHAPE_RECT, Tool::Rect),
            (toolbar::SHAPE_ELLIPSE, Tool::Ellipse),
        ] {
            let mut s = Session::new();
            let mut text = None;
            let mut color_open = false;
            assert!(handle_common_toolbar(
                &mut s,
                &mut text,
                &mut color_open,
                id
            ));
            assert_eq!(s.tool, want, "{id}");
        }
        // 形状主按钮只切到形状工具，并保留当前种类。
        let mut s = Session::new();
        let mut text = None;
        let mut color_open = false;
        assert!(handle_common_toolbar(
            &mut s,
            &mut text,
            &mut color_open,
            toolbar::SHAPE_ELLIPSE
        ));
        s.tool = Tool::Select;
        assert!(handle_common_toolbar(
            &mut s,
            &mut text,
            &mut color_open,
            toolbar::SHAPE
        ));
        assert_eq!(s.tool, Tool::Rect, "离开形状工具后回来用默认矩形");
    }

    /// Shape and arrow rows swapped the four width presets for one slider;
    /// the remaining drawing tools keep an empty row (opacity moved to the
    /// colour popup).
    #[test]
    fn shape_and_arrow_rows_use_one_width_slider() {
        for tool in [
            Tool::Rect,
            Tool::Ellipse,
            Tool::Arrow,
            Tool::PolylineArrow,
            Tool::CurveArrow,
        ] {
            let cells = prop_cells(tool, TextFrame::Rect);
            assert_eq!(
                cells
                    .iter()
                    .filter(|c| **c == PropCell::WidthSlider)
                    .count(),
                1,
                "{tool:?}"
            );
            assert!(!cells.contains(&PropCell::BadgeSizeSlider), "{tool:?}");
        }
        for tool in [Tool::Line, Tool::Highlighter] {
            assert_eq!(
                prop_cells(tool, TextFrame::Rect)
                    .iter()
                    .filter(|c| **c == PropCell::WidthSlider)
                    .count(),
                1,
                "{tool:?}"
            );
        }
        // 文字工具现在有边框/填充/线宽/线型样式行，不再为空。
        for tool in [Tool::Select, Tool::Pen, Tool::Mosaic, Tool::Eraser] {
            assert!(prop_cells(tool, TextFrame::Rect).is_empty(), "{tool:?}");
        }
    }

    /// Every arrow property lives on one row: the two remaining variants
    /// first, then the four end options, the three head styles and the width
    /// slider. The retired polyline variant is no longer a button.
    #[test]
    fn arrow_row_has_two_variants_then_ends_then_heads() {
        assert_eq!(
            prop_cells(Tool::Arrow, TextFrame::None),
            vec![
                PropCell::Btn(toolbar::ARROW),
                PropCell::Btn(toolbar::CURVE_ARROW),
                PropCell::Btn(toolbar::PROP_ARROW_START),
                PropCell::Btn(toolbar::PROP_ARROW_END),
                PropCell::Btn(toolbar::PROP_ARROW_BOTH),
                PropCell::Btn(toolbar::PROP_ARROW_NONE),
                PropCell::Btn(toolbar::PROP_HEAD_FILLED),
                PropCell::Btn(toolbar::PROP_HEAD_OPEN),
                PropCell::Btn(toolbar::PROP_HEAD_BAR),
                PropCell::WidthSlider,
            ]
        );
        // The curve tool shares the identical row.
        assert_eq!(
            prop_cells(Tool::CurveArrow, TextFrame::Rect),
            prop_cells(Tool::Arrow, TextFrame::None),
        );
    }

    /// 箭头属性行按「类型 | 端点 | 样式+线宽」三组各画一条分隔：竖线落在
    /// 索引 2（端点首格）与 6（样式首格）左侧的空隙，形状行仍只在 2 处，
    /// 其余工具不分组。分隔不占槽位，格子数不受影响。
    #[test]
    fn arrow_row_dividers_group_variants_ends_and_styles() {
        assert_eq!(prop_divider_indices(Tool::Arrow), &[2, 6]);
        assert_eq!(prop_divider_indices(Tool::CurveArrow), &[2, 6]);
        assert_eq!(prop_divider_indices(Tool::PolylineArrow), &[2, 6]);
        // 分隔索引正好是第二、三组的首格，且都落在行内。
        let cells = prop_cells(Tool::Arrow, TextFrame::None);
        for &index in prop_divider_indices(Tool::Arrow) {
            assert!(index > 0 && index < cells.len());
        }
        assert_eq!(cells[2], PropCell::Btn(toolbar::PROP_ARROW_START));
        assert_eq!(cells[6], PropCell::Btn(toolbar::PROP_HEAD_FILLED));
        // 形状行维持旧的一条；其它工具无分隔。
        assert_eq!(prop_divider_indices(Tool::Rect), &[2]);
        assert_eq!(prop_divider_indices(Tool::Ellipse), &[2]);
        assert!(prop_divider_indices(Tool::Text).is_empty());
        assert!(prop_divider_indices(Tool::Number).is_empty());
    }

    /// The spotlight second row offers rect / ellipse / circle kind buttons.
    #[test]
    fn spotlight_row_has_shape_kind_buttons() {
        let cells = prop_cells(Tool::Spotlight, TextFrame::None);
        assert_eq!(
            cells,
            vec![
                PropCell::Btn(toolbar::SPOTLIGHT_RECT),
                PropCell::Btn(toolbar::SPOTLIGHT_ELLIPSE),
                PropCell::Btn(toolbar::SPOTLIGHT_CIRCLE),
            ]
        );
    }

    #[test]
    fn spotlight_kind_buttons_set_the_matching_kind() {
        for (id, want) in [
            (toolbar::SPOTLIGHT_RECT, SpotlightKind::Rect),
            (toolbar::SPOTLIGHT_ELLIPSE, SpotlightKind::Ellipse),
            (toolbar::SPOTLIGHT_CIRCLE, SpotlightKind::Circle),
        ] {
            let mut s = Session::new();
            let mut text = None;
            let mut color_open = false;
            assert!(handle_common_toolbar(
                &mut s,
                &mut text,
                &mut color_open,
                id
            ));
            assert_eq!(s.tool, Tool::Spotlight, "{id}");
            assert_eq!(s.spotlight_kind, want, "{id} must set its own kind");
        }
    }

    /// A variant button on the row switches the tool and leaves the row (and
    /// the property defaults) in place.
    #[test]
    fn arrow_variant_button_switches_the_tool() {
        let mut s = Session::new();
        let mut text = None;
        let mut color_open = false;
        s.arrow_ends = ArrowEnds::Both;
        s.arrow_head = ArrowHead::Bar;
        for (id, want) in [
            (toolbar::CURVE_ARROW, Tool::CurveArrow),
            (toolbar::ARROW, Tool::Arrow),
        ] {
            assert!(handle_common_toolbar(
                &mut s,
                &mut text,
                &mut color_open,
                id
            ));
            assert_eq!(s.tool, want);
            assert_eq!(s.arrow_ends, ArrowEnds::Both, "{id} keeps the ends");
            assert_eq!(s.arrow_head, ArrowHead::Bar, "{id} keeps the head");
            assert_eq!(
                prop_cells(s.tool, TextFrame::Rect).len(),
                10,
                "{id} keeps the row open"
            );
        }
        // The active variant is what the row highlights.
        let model = PropsModel {
            origin: (0.0, 0.0),
            tool: s.tool,
            stroke_enabled: true,
            fill_enabled: false,
            stroke_width: 4.0,
            line_style: LineStyle::Solid,
            arrow_ends: s.arrow_ends,
            arrow_head: s.arrow_head,
            badge_style: BadgeStyle::Filled,
            badge_size: 12.0,
            corner_radius: 8.0,
            text_outline_width: 0.0,
            text_outline_color: 0xFF00_0000,
            outline_color_open: false,
            text_style_open: false,
            spotlight_kind: SpotlightKind::Ellipse,
            text_frame: TextFrame::None,
            bubble_body: TextFrame::Rect,
        };
        assert!(prop_active(&model, toolbar::ARROW));
        assert!(!prop_active(&model, toolbar::POLYLINE_ARROW));
    }

    /// The bar button selects an arrow directly; it never opens a popup, and
    /// clicking it again keeps the variant the user already chose.
    #[test]
    fn arrow_button_no_longer_opens_a_popup() {
        let mut s = Session::new();
        let mut text = None;
        let mut color_open = false;
        assert!(!s.tool.is_arrow());
        assert!(handle_common_toolbar(
            &mut s,
            &mut text,
            &mut color_open,
            toolbar::ARROW_GROUP,
        ));
        assert_eq!(s.tool, Tool::Arrow, "defaults to the straight arrow");
        // A second press must not toggle anything off.
        assert!(handle_common_toolbar(
            &mut s,
            &mut text,
            &mut color_open,
            toolbar::ARROW_GROUP,
        ));
        assert_eq!(s.tool, Tool::Arrow);
        // Choosing a variant, then pressing the bar button again, keeps it.
        assert!(handle_common_toolbar(
            &mut s,
            &mut text,
            &mut color_open,
            toolbar::CURVE_ARROW,
        ));
        assert!(handle_common_toolbar(
            &mut s,
            &mut text,
            &mut color_open,
            toolbar::ARROW_GROUP,
        ));
        assert_eq!(s.tool, Tool::CurveArrow);
    }

    /// Opacity has one source: the same percent drives outline and fill.
    #[test]
    fn alpha_drives_both_stroke_and_fill() {
        let mut s = Session::new();
        s.stroke = 0xFF00_00FF;
        s.fill_enabled = true;
        s.set_alpha(40.0);
        let a = (40 * 255 / 100) << 24;
        assert_eq!(s.stroke_argb(), a | 0x0000_00FF);
        assert_eq!(s.fill_argb(), Some(a | 0x0000_00FF));
        s.fill_enabled = false;
        assert_eq!(s.fill_argb(), None);
    }

    /// The inline style buttons write the session default straight away, and
    /// the size slider's fraction maps onto the 8-40 px radius range.
    #[test]
    fn number_style_buttons_write_the_session_default() {
        let mut s = Session::new();
        let mut text = None;
        let mut color_open = false;
        for (id, style) in [
            (toolbar::PROP_BADGE_HOLLOW, BadgeStyle::Hollow),
            (toolbar::PROP_BADGE_SQUARE, BadgeStyle::Square),
            (toolbar::PROP_BADGE_FILLED, BadgeStyle::Filled),
        ] {
            assert!(handle_common_toolbar(
                &mut s,
                &mut text,
                &mut color_open,
                id
            ));
            assert_eq!(s.badge_style, style);
        }
        for (f, want) in [(0.0, 8.0), (0.5, 24.0), (1.0, 40.0)] {
            s.set_badge_size(toolbar::badge_radius_for_fraction(f));
            assert_eq!(s.badge_size, want);
        }
    }

    fn p(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    /// 拖出气泡 -> 输入框以该气泡为目标，插入点落在主体中央。
    fn drag_bubble(s: &mut Session) -> (u64, Option<TextDraft>) {
        s.tool = Tool::SpeechBubble;
        s.pointer_pressed(p(10.0, 10.0));
        s.pointer_moved(p(150.0, 70.0));
        let press = s.pointer_released();
        let id = s.elements.last().expect("bubble added").id;
        (id, TextDraft::for_press(s, press, p(150.0, 70.0)))
    }

    #[test]
    fn bubble_draft_targets_the_new_bubble_at_its_origin() {
        let mut s = Session::new();
        let (id, draft) = drag_bubble(&mut s);
        let mut draft = draft.expect("bubble opens a text field");
        assert_eq!(draft.target, Some(id));
        let el = s.elements.iter().find(|e| e.id == id).unwrap();
        assert!(el.bounds.contains(draft.pt), "caret inside the bubble body");
        draft.buf.push_str("你好");
        let mut slot = Some(draft);
        let before = s.elements.len();
        commit_text_draft(&mut s, &mut slot);
        assert_eq!(s.elements.len(), before, "text went into the bubble");
        assert!(matches!(
            &s.elements.last().unwrap().shape,
            Shape::Text { text, .. } if text == "你好"
        ));
    }

    /// 回归：以前丢弃气泡输入框（Esc / 右键 / 撤销）会留下 pending 目标，
    /// 下一段普通文字被写进那个旧气泡并凭空消失。
    #[test]
    fn discarded_bubble_draft_does_not_capture_the_next_text() {
        let mut s = Session::new();
        let (bubble, draft) = drag_bubble(&mut s);
        let mut slot = draft;
        assert!(discard_text_draft(&mut s, &mut slot)); // 宿主丢弃输入框
        assert!(s.editing_id().is_none());
        s.tool = Tool::Text;
        let press = s.pointer_pressed(p(300.0, 300.0));
        let mut draft = TextDraft::for_press(&mut s, press, p(300.0, 300.0)).expect("text field");
        assert_ne!(draft.target, Some(bubble));
        draft.buf.push_str("新文字");
        let mut slot = Some(draft);
        commit_text_draft(&mut s, &mut slot);
        let last = s.elements.last().unwrap();
        assert_ne!(last.id, bubble);
        assert!(matches!(&last.shape, Shape::Text { text, .. } if text == "新文字"));
    }

    #[test]
    fn filled_bubble_draft_uses_the_contrast_colour() {
        let mut s = Session::new();
        s.fill_enabled = true;
        let (id, _draft) = drag_bubble(&mut s);
        let el = s.elements.iter().find(|e| e.id == id).unwrap();
        assert_ne!(element_text_argb(el), el.fill.unwrap());
    }

    /// 输入时文字实时写进气泡并重新排版：主体随文字长高，撤销回到空气泡。
    #[test]
    fn typing_updates_the_bubble_live_and_commit_is_one_undo_step() {
        let mut s = Session::new();
        let (id, draft) = drag_bubble(&mut s);
        let mut slot = draft;
        let h0 = s.elements[0].bounds.height;
        for chunk in ["很长很长", "的一段说明文字", "，会换好几行，主体要跟着长高"]
        {
            slot.as_mut().unwrap().replace(None, chunk);
            sync_text_draft(&mut s, &mut slot);
        }
        let el = s.elements.iter().find(|e| e.id == id).unwrap();
        assert!(el.bounds.height > h0, "body grows while typing");
        assert!(el.bounds.contains(slot.as_ref().unwrap().pt));
        commit_text_draft(&mut s, &mut slot);
        assert!(s.undo());
        assert!(matches!(
            &s.elements[0].shape,
            Shape::Text { text, .. } if text.is_empty()
        ));
        assert_eq!(s.elements[0].bounds.height, h0);
    }
}
