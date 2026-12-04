//! Annotation state shared by the two editing hosts: the capture overlay
//! (`OverlayView`) and the pin editor (`pin_edit::GroupEdit`).
//!
//! Both hosts used to carry the same seven fields side by side; they now hold
//! one `AnnotationState` each. The hosts still own everything that differs
//! between them (coordinate mapping, repaint, finish/cancel, host-only
//! toolbar items, the pin's backdrop readback, the overlay's selection).

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    div, px, Bounds, Context, CursorStyle, IntoElement, ParentElement, Pixels, Styled,
    UTF16Selection, Window,
};

use super::annotate::{
    self, MaskCache, MosaicCache, MosaicTiles, OnFraction, OnPick, PropsModel, ShapePopupModel,
    SpotlightDimCache, SwatchesModel, TextDraft, TextLayer, TextStyleModel, ToolbarModel,
};
use super::composite::{CoverageRun, ElementRuns};
use super::editor::{text_placement, Element, Session, Shape, TextAlign, TextFrame, Tool};
use super::{bubble, text_edit, toolbar};
use crate::geom::{Point, Rect};

pub(crate) struct AnnotationState {
    /// The element list, current tool / style and undo history.
    pub(crate) session: Session,
    /// The open text / bubble input, if any (see `annotate::TextDraft`).
    pub(crate) text: Option<TextDraft>,
    /// The colour popup is open. Session state, not settings: the picker changes
    /// the colour of the next annotation, it does not rewrite the saved default.
    pub(crate) color_open: bool,
    /// The glyph outline-colour popup is open. Independent of `color_open`;
    /// opening either one always dismisses the other.
    pub(crate) outline_color_open: bool,
    /// The text-style popup (font size, bold, alignment, text colour) is open.
    /// Mutually exclusive with the two colour popups.
    pub(crate) text_style_open: bool,
    /// Coverage masks for the annotation elements, keyed by the exact element
    /// list, so repaints only rasterize the strokes again when they change.
    pub(crate) mask_cache: MaskCache,
    /// Last mosaic readback, keyed by the elements that produced it. Shared via
    /// `Rc` so a cache hit does not clone a tiles Vec that can hold thousands of
    /// entries.
    pub(crate) mosaic_cache: MosaicCache,
    /// Runs of the spotlight dim layer, keyed by the marks and the dimmed
    /// bounds so the full-canvas mask is not rebuilt every frame.
    pub(crate) spotlight_cache: SpotlightDimCache,
}

impl AnnotationState {
    pub(crate) fn new() -> Self {
        Self {
            session: Session::new(),
            text: None,
            color_open: false,
            outline_color_open: false,
            text_style_open: false,
            mask_cache: RefCell::new(None),
            mosaic_cache: RefCell::new(None),
            spotlight_cache: RefCell::new(None),
        }
    }
}

// ---- what both hosts render from the state ---------------------------------
//
// Pure reads: each host still decides where its chrome goes (the overlay
// follows the selection and clamps to the monitor, the pin toolbar uses a
// fixed window frame) and passes the origin in.
impl AnnotationState {
    /// The frame the properties row edits: the bubble tool carries its own
    /// body choice, the text tool carries the framed-text choice.
    pub(crate) fn active_frame(&self) -> TextFrame {
        if self.session.tool == Tool::SpeechBubble {
            self.session.bubble_body
        } else {
            self.session.text_frame
        }
    }

    /// Cells of the properties row for the active tool (empty: no row).
    pub(crate) fn prop_cells(&self) -> Vec<toolbar::PropCell> {
        annotate::prop_cells(self.session.tool, self.active_frame())
    }

    pub(crate) fn toolbar_model(
        &self,
        origin: (f32, f32),
        items: Vec<&'static str>,
    ) -> ToolbarModel {
        ToolbarModel {
            origin,
            items,
            tool_id: self.session.tool.id(),
            can_undo: self.session.history.can_undo(),
            can_redo: self.session.history.can_redo(),
            color_open: self.color_open,
            stroke: self.session.stroke_argb(),
            line_style: self.session.line_style,
            shape_open: self.session.shape_open,
        }
    }

    pub(crate) fn props_model(&self, origin: (f32, f32)) -> PropsModel {
        let s = &self.session;
        PropsModel {
            origin,
            tool: s.tool,
            stroke_enabled: s.stroke_enabled,
            fill_enabled: s.fill_enabled,
            stroke_width: s.stroke_width,
            line_style: s.line_style,
            arrow_ends: s.arrow_ends,
            arrow_head: s.arrow_head,
            badge_style: s.badge_style,
            badge_size: s.badge_size,
            corner_radius: s.corner_radius,
            text_outline_width: s.text_outline_width,
            text_outline_color: s.text_outline_color,
            outline_color_open: self.outline_color_open,
            text_style_open: self.text_style_open,
            spotlight_kind: s.spotlight_kind,
            text_frame: s.text_frame,
            bubble_body: s.bubble_body,
        }
    }

    /// The main colour popup's model.
    pub(crate) fn color_swatches_model(&self, origin: (f32, f32)) -> SwatchesModel {
        SwatchesModel {
            origin,
            current: self.session.stroke,
            alpha: self.session.alpha,
        }
    }

    /// The glyph outline-colour popup's model; its alpha lives in the colour.
    pub(crate) fn outline_swatches_model(&self, origin: (f32, f32)) -> SwatchesModel {
        SwatchesModel {
            origin,
            current: self.session.text_outline_color,
            alpha: (self.session.text_outline_color >> 24) as u8,
        }
    }

    /// The text-style popup's model: the session's text defaults, which are
    /// also the style of the selected / edited text (`adopt_style`).
    pub(crate) fn text_style_model(&self, origin: (f32, f32)) -> TextStyleModel {
        let s = &self.session;
        TextStyleModel {
            origin,
            font_size: s.text_font_size,
            bold: s.text_attrs.bold,
            align: s.text_attrs.align,
            color: s.text_attrs.color,
        }
    }

    /// The text-style popup shows only while its button is on the row: the
    /// text and bubble tools. Switching tools hides it without a click.
    pub(crate) fn text_style_visible(&self) -> bool {
        self.text_style_open
            && self
                .prop_cells()
                .contains(&toolbar::PropCell::Btn(toolbar::PROP_TEXT_STYLE))
    }

    /// The rect / ellipse picker's model.
    pub(crate) fn shape_popup_model(&self, origin: (f32, f32)) -> ShapePopupModel {
        ShapePopupModel {
            origin,
            current: if self.session.tool == Tool::Ellipse {
                Tool::Ellipse
            } else {
                Tool::Rect
            },
        }
    }

    /// Canvas cursor while annotating: text input or the text tool -> I-beam,
    /// select -> arrow, every drawing tool -> crosshair.
    pub(crate) fn cursor(&self) -> CursorStyle {
        match (self.text.is_some(), self.session.tool) {
            (true, _) | (_, Tool::Text) => CursorStyle::IBeam,
            (_, Tool::Select) => CursorStyle::Arrow,
            _ => CursorStyle::Crosshair,
        }
    }

    /// The element whose selection indicator / tail handles are painted. Only
    /// the select and bubble tools show it (Snow Shot does the same).
    pub(crate) fn selected_for_paint(&self) -> Option<u64> {
        self.session
            .selected_id
            .filter(|_| matches!(self.session.tool, Tool::Select | Tool::SpeechBubble))
    }
}

// ---- live preview (D19) -----------------------------------------------------

/// Everything the canvas paint needs for one frame of the annotation preview,
/// gathered while the host's state is borrowed: the paint closure runs later
/// and must own its data. Both hosts build it with `AnnotationState::preview`
/// and paint it with `paint_preview`.
pub(crate) struct AnnotationPreview {
    /// Committed elements + the held draft (`Session::visible`), cloned once
    /// per frame and shared with the badge / text layers via `Rc`.
    pub(crate) marks: Rc<Vec<Element>>,
    pub(crate) masks: Vec<Option<Rc<ElementRuns>>>,
    pub(crate) mosaic: Rc<MosaicTiles>,
    pub(crate) dim: Option<Rc<Vec<CoverageRun>>>,
    pub(crate) selected: Option<u64>,
    /// `Session::view` at gather time: where the selected bubble's "+" goes.
    pub(crate) view: Option<Rect>,
}

impl AnnotationState {
    /// One frame of preview data: coverage masks, spotlight dim runs and
    /// mosaic tiles, each through its cache, in that order.
    ///
    /// Host differences are parameters:
    /// - `dim_bounds`: the rect spotlight dims (overlay: the shown selection,
    ///   none while there is no selection; pin: the whole group). `None` skips
    ///   the spotlight cache entirely, as the overlay did.
    /// - `extent` + `readback`: edit-space size and BGRA readback for mosaic
    ///   cells (overlay: the frozen capture on the GPU; pin: the group
    ///   backdrop). `None` (overlay without a capture) gives empty tiles
    ///   without touching the mosaic cache.
    pub(crate) fn preview(
        &self,
        dim_bounds: Option<Rect>,
        extent: Option<(u32, u32)>,
        readback: impl FnMut(u32, u32, u32, u32) -> Option<(Vec<u8>, u32, u32, u32)>,
    ) -> AnnotationPreview {
        let marks: Rc<Vec<Element>> = Rc::new(self.session.visible().cloned().collect());
        let masks = annotate::mark_masks(&self.mask_cache, &marks);
        let dim = dim_bounds
            .and_then(|bounds| annotate::spotlight_dim_runs(&self.spotlight_cache, bounds, &marks));
        let mosaic = match extent {
            Some(extent) => annotate::mosaic_tiles(&self.mosaic_cache, &marks, extent, readback),
            None => Rc::new(MosaicTiles::default()),
        };
        AnnotationPreview {
            marks,
            masks,
            mosaic,
            dim,
            selected: self.selected_for_paint(),
            view: self.session.view,
        }
    }
}

/// Paints the preview: spotlight dim first, so a cutout shows the image and
/// marks inside it stay bright, then mosaic tiles and the vector marks. The
/// host sets any content mask (the overlay clips to the selection).
pub(crate) fn paint_preview(
    window: &mut Window,
    preview: &AnnotationPreview,
    offset: Point,
    scale: f32,
) {
    if let Some(runs) = &preview.dim {
        annotate::paint_spotlight(window, runs, offset, scale);
    }
    annotate::paint_marks(
        window,
        &preview.marks,
        &preview.masks,
        &preview.mosaic,
        offset,
        scale,
        (preview.selected, preview.view),
    );
}

/// The badge and text layers as one absolute full-window box. They position
/// themselves with window-local coordinates, so the container is pinned at
/// left/top = 0: GPUI/taffy places an inset-auto abspos box at its static flow
/// slot (or the flex start), neither of which is guaranteed to be (0,0), and a
/// plain flow div would sit below the full-size canvas and push every bubble
/// and caret off-screen.
///
/// `frame` is the logical window-local box text is clipped to (overlay: the
/// selection; pin: the viewport); `offset` the edit-space point at its origin.
pub(crate) fn preview_layers(
    frame: Rect,
    offset: Point,
    scale: f32,
    badges: &[Element],
    texts: &[Element],
    draft: Option<&TextDraft>,
) -> gpui::AnyElement {
    div()
        .absolute()
        .left(px(0.))
        .top(px(0.))
        .size_full()
        .children([
            annotate::badge_layer(frame, offset, scale, badges).into_any_element(),
            annotate::text_layer(TextLayer {
                frame,
                offset,
                scale,
                elements: texts,
                draft,
            })
            .into_any_element(),
        ])
        .into_any_element()
}

// ---- toolbar ----------------------------------------------------------------

/// The toolbar items a host shows from its base list: line style (solid /
/// dashed / cloud) lives on the properties row, not the bar, and items hidden
/// in settings are dropped. The overlay passes `PHASE1_ITEMS`, the pin editor
/// its own list without the capture-only actions.
pub(crate) fn visible_toolbar_items(base: &[&'static str], hidden: &[String]) -> Vec<&'static str> {
    base.iter()
        .copied()
        .filter(|id| !toolbar::is_line_style(id))
        .filter(|id| toolbar::is_visible(id, hidden))
        .collect()
}

impl AnnotationState {
    /// The toolbar ids both hosts handle the same way: the shared dispatcher
    /// (tools, colour popup, undo / redo / clear, text draft), then the
    /// outline-colour popup toggle, which every other id dismisses so the two
    /// popups never stay open together. False: a host-specific id (完成, 取消,
    /// OCR, ...) the host must handle itself.
    pub(crate) fn handle_toolbar(&mut self, id: &str) -> bool {
        // Text style first: its ids must not commit the open draft.
        if annotate::handle_text_style_toolbar(
            &mut self.session,
            &mut self.text_style_open,
            &mut self.color_open,
            &mut self.outline_color_open,
            id,
        ) {
            return true;
        }
        let common = annotate::handle_common_toolbar(
            &mut self.session,
            &mut self.text,
            &mut self.color_open,
            id,
        );
        let outline = annotate::handle_outline_color_toolbar(
            &mut self.session,
            &mut self.outline_color_open,
            id,
        );
        common || outline
    }
}

// ---- pointer / keyboard steps both hosts share ------------------------------
//
// Each host still owns its own press bookkeeping (the overlay's selection
// move / resize and crop clipping, the pin's `edit_down`), when to repaint,
// and what Enter / Esc do once no draft is open. These are the annotation
// steps in between, so the two hosts can no longer drift apart on them.
impl AnnotationState {
    /// A press outside the chrome closes every popup (colour, outline colour,
    /// shape picker).
    pub(crate) fn close_popups(&mut self) {
        self.color_open = false;
        self.outline_color_open = false;
        self.text_style_open = false;
        self.session.shape_open = false;
    }

    /// Folds the open text draft into the document. True when there was one.
    pub(crate) fn commit_text(&mut self) -> bool {
        let had = self.text.is_some();
        annotate::commit_text_draft(&mut self.session, &mut self.text);
        had
    }

    /// Drops the open text draft (new text vanishes, a re-edited element is
    /// restored). True when there was one.
    pub(crate) fn discard_text(&mut self) -> bool {
        annotate::discard_text_draft(&mut self.session, &mut self.text)
    }

    /// A drawing press at `pt`: starts the stroke, or opens a text input when
    /// the tool asks for one (text tool, click on a text / bubble). True when
    /// a text input opened, i.e. the press is over and no drag follows.
    pub(crate) fn press(&mut self, pt: Point) -> bool {
        let press = self.session.pointer_pressed(pt);
        match TextDraft::for_press(&mut self.session, press, pt) {
            Some(draft) => {
                self.text = Some(draft);
                true
            }
            None => false,
        }
    }

    /// Pointer moved with the button held since `down`. Drawing tools resume
    /// the press if it was lost and extend the stroke; select / text only drag
    /// a selected element. True when the annotation consumed the move.
    pub(crate) fn drag(&mut self, down: Point, pt: Point) -> bool {
        // 在草稿文字里按下后拖动：拖选（`text_press`）。
        if self.text.as_ref().is_some_and(|t| t.selecting) {
            self.text_select_to(pt);
            return true;
        }
        if self.session.tool != Tool::Select && self.session.tool != Tool::Text {
            self.session.resume_press(down);
            self.session.pointer_moved(pt);
            return true;
        }
        if self.session.is_dragging() && self.session.selected_id.is_some() {
            self.session.pointer_moved(pt);
            return true;
        }
        false
    }

    /// Button released at `pt`. A bubble dragged out opens its text input
    /// (targeting the new bubble). True when a text input opened.
    pub(crate) fn release(&mut self, pt: Point) -> bool {
        // 拖选结束：这次按下没交给会话，也就不让会话处理松开。
        if let Some(t) = self.text.as_mut().filter(|t| t.selecting) {
            t.selecting = false;
            return false;
        }
        let press = self.session.pointer_released();
        match TextDraft::for_press(&mut self.session, press, pt) {
            Some(draft) => {
                self.text = Some(draft);
                true
            }
            None => false,
        }
    }

    /// Undo. The draft is not in history, so undoing past it would silently
    /// drop the previous annotation while the text field stayed on screen:
    /// the first undo only drops the draft.
    pub(crate) fn undo(&mut self) {
        if !self.discard_text() {
            self.session.undo();
        }
    }

    /// Redo, ignored while a draft is open.
    pub(crate) fn redo(&mut self) {
        if self.text.is_none() {
            self.session.redo();
        }
    }

    /// Backspace in the open draft. True when a character was removed.
    pub(crate) fn backspace(&mut self) -> bool {
        let went = self.text.as_mut().is_some_and(|t| t.backspace());
        if went {
            annotate::sync_text_draft(&mut self.session, &mut self.text);
        }
        went
    }

    /// Enter（以及 Shift+Enter）在草稿里插入换行（Snow Shot：Enter 换行，
    /// Ctrl+Enter / Esc 结束输入）。没有草稿或正在组合输入时返回 false。
    pub(crate) fn newline(&mut self) -> bool {
        self.insert_text("\n")
    }

    /// 在插入点插入文字（粘贴），实时写进元素。返回是否插入了东西。
    pub(crate) fn insert_text(&mut self, text: &str) -> bool {
        let went = self.text.as_mut().is_some_and(|t| t.insert(text));
        if went {
            annotate::sync_text_draft(&mut self.session, &mut self.text);
        }
        went
    }

    /// 草稿在排版后的视觉行（字节区间）。排版来自正在输入的元素；没有
    /// 目标元素时只按换行符拆。
    fn draft_spans(&self) -> Vec<(usize, usize)> {
        let Some(t) = self.text.as_ref() else {
            return Vec::new();
        };
        let lines = t
            .target
            .and_then(|id| self.session.elements.iter().find(|e| e.id == id))
            .and_then(|el| match &el.shape {
                Shape::Text { layout, .. } => Some(layout.lines.as_slice()),
                _ => None,
            })
            .unwrap_or(&[]);
        text_edit::line_spans(&t.buf, lines)
    }

    /// 草稿打开时的编辑键（在草稿里总是吞掉，即使已在开头 / 末尾没动，
    /// 免得落到别的快捷键上）。`key` 是 gpui 的键名；`paste` 只在 Ctrl+V 时
    /// 调用（读剪贴板）。返回 `Handled` 时宿主重绘；`Commit` 表示 Ctrl+Enter
    /// 已经提交了草稿。组合输入中（未上屏）方向键 / 删除交给输入法。
    pub(crate) fn text_key(
        &mut self,
        key: &str,
        mods: TextKeyMods,
        paste: impl FnOnce() -> Option<String>,
    ) -> TextKey {
        if self.text.is_none() {
            return TextKey::Ignored;
        }
        let TextKeyMods { ctrl, shift, alt } = mods;
        if alt {
            return TextKey::Ignored;
        }
        match key {
            "a" if ctrl => {
                if let Some(t) = self.text.as_mut() {
                    t.select_all();
                }
                return TextKey::Handled;
            }
            // 输入中 Ctrl+C / Ctrl+X 归文字（同 Snow Shot 的
            // snow_canvas_text_editor_input.cpp：有选区才复制 / 剪切，没选区
            // 什么也不做但照样吞掉按键）。贴图的「复制整张贴图」在有草稿时
            // 让出 Ctrl+C（`PinView::copy`），yan 2026-12-04 定的。
            "c" if ctrl => {
                return match self.text.as_ref().and_then(|t| t.selected_text()) {
                    Some(text) => TextKey::Copy(text),
                    None => TextKey::Handled,
                };
            }
            "x" if ctrl => {
                let Some(text) = self.text.as_mut().and_then(|t| t.cut()) else {
                    return TextKey::Handled;
                };
                annotate::sync_text_draft(&mut self.session, &mut self.text);
                return TextKey::Copy(text);
            }
            "enter" if ctrl => {
                self.commit_text();
                return TextKey::Commit;
            }
            "enter" => {
                self.newline();
                return TextKey::Handled;
            }
            "v" if ctrl => {
                if let Some(text) = paste() {
                    self.insert_text(&text);
                }
                return TextKey::Handled;
            }
            "backspace" if !ctrl => {
                self.backspace();
                return TextKey::Handled;
            }
            "delete" if !ctrl => {
                let went = self.text.as_mut().is_some_and(|t| t.delete_forward());
                if went {
                    annotate::sync_text_draft(&mut self.session, &mut self.text);
                }
                return TextKey::Handled;
            }
            _ => {}
        }
        let spans = self.draft_spans();
        let Some(t) = self.text.as_mut() else {
            return TextKey::Ignored;
        };
        let at = t.caret_index();
        let sel = t.selection();
        let to = match key {
            // 有选区时不带 Shift 的左 / 右：收到选区的开头 / 结尾。
            "left" if !shift && sel.is_some() => sel.map_or(at, |r| r.start),
            "right" if !shift && sel.is_some() => sel.map_or(at, |r| r.end),
            "left" => text_edit::prev_boundary(&t.buf, at),
            "right" => text_edit::next_boundary(&t.buf, at),
            "up" => text_edit::vertical(&t.buf, &spans, at, false),
            "down" => text_edit::vertical(&t.buf, &spans, at, true),
            "home" if ctrl => 0,
            "end" if ctrl => t.buf.len(),
            "home" => text_edit::line_edge(&spans, at, false),
            "end" => text_edit::line_edge(&spans, at, true),
            _ => return TextKey::Ignored,
        };
        if t.marked.is_some() {
            return TextKey::Ignored;
        }
        if t.set_caret(to, shift) {
            annotate::sync_text_draft(&mut self.session, &mut self.text);
        }
        // 方向键在草稿里总是吞掉（不让它落到别的快捷键），即使已在边上。
        TextKey::Handled
    }

    /// 按在正在输入的草稿文字上：把插入点放到点中的字符边界，并开始拖选
    /// （之后的 `drag` 扩展选区，`release` 结束）。返回 true 时宿主不提交
    /// 草稿、不把这次按下交给会话；按在草稿外面返回 false，宿主照旧提交。
    /// 组合输入中按在草稿上：吞掉，不动插入点（输入法拥有那段文字）。
    pub(crate) fn text_press(&mut self, pt: Point) -> bool {
        let Some(bounds) = self.draft_element().map(|el| el.bounds) else {
            return false;
        };
        // 留一点余量，点在文字边上也算。
        let slop = 4.0;
        let hit = pt.x >= bounds.x - slop
            && pt.x <= bounds.x + bounds.width + slop
            && pt.y >= bounds.y - slop
            && pt.y <= bounds.y + bounds.height + slop;
        if !hit {
            return false;
        }
        let at = self.caret_for_point(pt);
        let Some(t) = self.text.as_mut() else {
            return false;
        };
        if t.marked.is_some() {
            return true;
        }
        if let Some(at) = at {
            t.set_caret(at, false);
        }
        t.selecting = true;
        annotate::sync_text_draft(&mut self.session, &mut self.text);
        true
    }

    /// 拖选：插入点跟着指针，选区另一端留在按下处。
    fn text_select_to(&mut self, pt: Point) {
        let at = self.caret_for_point(pt);
        let changed = match (self.text.as_mut(), at) {
            (Some(t), Some(at)) => t.set_caret(at, true),
            _ => false,
        };
        if changed {
            annotate::sync_text_draft(&mut self.session, &mut self.text);
        }
    }

    /// 草稿正在写入的元素。
    fn draft_element(&self) -> Option<&Element> {
        let id = self.text.as_ref()?.target?;
        self.session.elements.iter().find(|e| e.id == id)
    }

    /// 编辑坐标 `pt` 对应的草稿插入点：按排版找行，再用会话的测量函数
    /// （Windows 上是 DirectWrite，和排版同一套）在行内找最近的字符边界。
    /// 草稿和元素文字对不上（不该发生）时返回 `None`。
    fn caret_for_point(&self, pt: Point) -> Option<usize> {
        let t = self.text.as_ref()?;
        let el = self.draft_element()?;
        let Shape::Text {
            text,
            font_size,
            attrs,
            ..
        } = &el.shape
        else {
            return None;
        };
        if *text != t.buf {
            return None;
        }
        let placement = text_placement(el)?;
        if placement.lines.is_empty() || text.is_empty() {
            return Some(0);
        }
        let rows: Vec<String> = placement.lines.iter().map(|(l, _, _)| l.clone()).collect();
        let spans = text_edit::line_spans(text, &rows);
        let n = spans.len().min(placement.lines.len());
        let row = text_edit::row_at_y(placement.lines[0].2, placement.line_height, n, pt.y);
        let (start, end) = spans[row];
        let line = &text[start..end];
        let font = bubble::Font {
            size: *font_size,
            bold: attrs.bold,
        };
        let measure = self.session.measure;
        let width_of = |s: &str| {
            if s.is_empty() {
                0.0
            } else {
                measure(s, font, None).width
            }
        };
        let anchor = placement.lines[row].1;
        let left = match placement.align {
            TextAlign::Left => anchor,
            TextAlign::Center => anchor - width_of(line) / 2.0,
            TextAlign::Right => anchor - width_of(line),
        };
        Some(start + text_edit::caret_at_x(line, pt.x - left, width_of))
    }

    /// 没有草稿时的 Delete / Backspace：删除选中的元素（Snow Shot 同），
    /// 记一条可撤销的删除。返回是否删了。
    pub(crate) fn delete_selected(&mut self) -> bool {
        self.text.is_none() && self.session.delete_selected()
    }
}

/// `AnnotationState::text_key` 关心的修饰键。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TextKeyMods {
    pub(crate) ctrl: bool,
    /// Shift：方向键 / Home / End 扩展选区。Shift+Enter 同样换行。
    pub(crate) shift: bool,
    pub(crate) alt: bool,
}

impl From<&gpui::Modifiers> for TextKeyMods {
    fn from(m: &gpui::Modifiers) -> Self {
        Self {
            ctrl: m.control,
            shift: m.shift,
            alt: m.alt,
        }
    }
}

/// `AnnotationState::text_key` 的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TextKey {
    /// 不是编辑键（或没有草稿）：宿主照常处理。
    Ignored,
    /// 吞掉了；文字或插入点可能变了，宿主重绘。
    Handled,
    /// Ctrl+Enter：草稿已提交，宿主重绘（贴图还要刷新整组）。
    Commit,
    /// Ctrl+C / Ctrl+X：把这段文字写进剪贴板（剪切时已从草稿删掉），
    /// 宿主重绘。
    Copy(String),
}

// ---- IME ---------------------------------------------------------------------
//
// Both hosts implement gpui's `EntityInputHandler` by forwarding to the open
// text draft. The forwarding lives here; each host keeps its own trait impl
// because it reaches the state differently (overlay: a field; pin: the
// group's `Rc<RefCell<GroupEdit>>`) and repaints differently.
impl AnnotationState {
    pub(crate) fn ime_text_for_range(
        &self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
    ) -> Option<String> {
        Some(
            self.text
                .as_ref()?
                .text_for_range(range_utf16, actual_range),
        )
    }

    pub(crate) fn ime_selected_range(&self) -> Option<UTF16Selection> {
        Some(self.text.as_ref()?.selected_range())
    }

    pub(crate) fn ime_marked_range(&self) -> Option<Range<usize>> {
        self.text.as_ref()?.marked_range()
    }

    pub(crate) fn ime_unmark(&mut self) {
        if let Some(t) = self.text.as_mut() {
            t.unmark();
        }
    }

    /// Commits IME / typed text into the draft and mirrors it into the
    /// session. False when no draft is open (nothing changed).
    pub(crate) fn ime_replace(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
    ) -> bool {
        let Some(t) = self.text.as_mut() else {
            return false;
        };
        t.replace(range_utf16, new_text);
        annotate::sync_text_draft(&mut self.session, &mut self.text);
        true
    }

    /// Composition (marked) text, same contract as `ime_replace`.
    pub(crate) fn ime_replace_and_mark(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
    ) -> bool {
        let Some(t) = self.text.as_mut() else {
            return false;
        };
        t.replace_and_mark(range_utf16, new_text);
        annotate::sync_text_draft(&mut self.session, &mut self.text);
        true
    }

    /// Candidate-window anchor. `offset` is the edit-space point at the
    /// window's top-left (overlay: origin; pin: its tile offset).
    pub(crate) fn ime_bounds(
        &self,
        element_bounds: Bounds<Pixels>,
        offset: Point,
        scale: f32,
    ) -> Option<Bounds<Pixels>> {
        Some(
            self.text
                .as_ref()?
                .ime_bounds(element_bounds, offset, scale),
        )
    }
}

// ---- popup and slider writes ------------------------------------------------
impl AnnotationState {
    /// A swatch in the main colour popup: recolour and close the popup.
    pub(crate) fn pick_color(&mut self, argb: u32) {
        self.session.set_stroke_color(argb);
        self.color_open = false;
    }

    /// The main colour popup's opacity slider.
    pub(crate) fn set_alpha_fraction(&mut self, f: f64) {
        self.session
            .set_alpha(toolbar::alpha_for_fraction(f) as f64);
    }

    /// A swatch in the outline-colour popup: recolour and close the popup.
    pub(crate) fn pick_outline_color(&mut self, argb: u32) {
        self.session.set_text_outline_color(argb);
        self.outline_color_open = false;
    }

    /// The outline-colour popup's opacity slider: keeps the RGB, replaces A.
    pub(crate) fn set_outline_alpha_fraction(&mut self, f: f64) {
        let a = toolbar::alpha_for_fraction(f) as u32;
        let argb = (a << 24) | (self.session.text_outline_color & 0x00FF_FFFF);
        self.session.set_text_outline_color(argb);
    }

    pub(crate) fn set_stroke_width_fraction(&mut self, f: f64) {
        self.session
            .set_stroke_width(toolbar::width_for_fraction(f));
    }

    pub(crate) fn set_badge_size_fraction(&mut self, f: f64) {
        self.session
            .set_badge_size(toolbar::badge_radius_for_fraction(f));
    }

    pub(crate) fn set_corner_radius_fraction(&mut self, f: f64) {
        self.session
            .set_corner_radius(toolbar::corner_radius_for_fraction(f));
    }

    pub(crate) fn set_outline_width_fraction(&mut self, f: f64) {
        self.session
            .set_text_outline_width(toolbar::outline_width_for_fraction(f));
    }

    /// Writes the text defaults (size, bold, alignment, colour, outline, frame,
    /// bubble body, corner) back to the config when an editing session ends,
    /// so the next capture / pin edit starts with them. Once per session, not
    /// per slider frame; nothing is written when they did not change. Only the
    /// fields this session changed are written, so a value the settings window
    /// saved while the editor was open is not reverted to the session's start.
    pub(crate) fn persist_text_style(&self) {
        let current = self.session.text_style_setting();
        let base = &self.session.text_style_base;
        if let Err(e) = crate::config::save_text_style_edits(&current, base) {
            crate::perf::log_app(&format!("text style: 保存默认文字样式失败：{e}"));
        }
    }

    /// The text-style popup's font-size slider.
    pub(crate) fn set_font_size_fraction(&mut self, f: f64) {
        self.session
            .set_text_font_size(toolbar::font_size_for_fraction(f));
    }

    /// A swatch in the text-style popup: a fixed text colour (RGB). The popup
    /// stays open so size / bold / alignment can follow.
    pub(crate) fn pick_text_color(&mut self, rgb: u32) {
        self.session.set_text_color(Some(rgb));
    }
}

// ---- the host hooks and the popup / slider elements built on them -----------

/// What a window that hosts the annotation editor supplies to the shared
/// popup, slider and toolbar elements below. The two hosts differ only here:
///
/// * `OverlayView` owns its `AnnotationState` directly and repaints itself.
/// * `pin_edit::PinToolbar` reaches the state through the group's `GroupEdit`
///   (which may already be gone) and is a separate window from the pin canvas.
///
/// Static dispatch only: every element callback is a plain `Rc<dyn Fn>` built
/// from the host type, so the gpui `cx.listener`-style borrow rules are the
/// same as the hand-written closures these replace.
pub(crate) trait AnnotationHost: Sized + 'static {
    /// Run `f` on the host's annotation state. `None` when the state is gone
    /// (pin: the edit session already ended); the write is then skipped.
    fn with_ann<R>(&mut self, f: impl FnOnce(&mut AnnotationState) -> R) -> Option<R>;

    /// A toolbar / properties-row / shape-popup button. Shared ids are handled
    /// by `AnnotationState::handle_toolbar`; the host adds its own ids and its
    /// own repaint.
    fn on_toolbar_item(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>);

    /// Repaint after a colour pick, opacity or slider write. These writes can
    /// restyle the selected element (`Session::restyle_selected`), so a host
    /// whose canvas is another window must repaint that window too.
    fn after_style_write(&mut self, cx: &mut Context<Self>);
}

fn item_cb<H: AnnotationHost>() -> annotate::OnItem<H> {
    Rc::new(|id, this: &mut H, window, cx| this.on_toolbar_item(id, window, cx))
}

fn pick_cb<H: AnnotationHost>(write: fn(&mut AnnotationState, u32)) -> OnPick<H> {
    Rc::new(move |argb, this: &mut H, _, cx| {
        this.with_ann(|a| write(a, argb));
        this.after_style_write(cx);
    })
}

fn fraction_cb<H: AnnotationHost>(write: fn(&mut AnnotationState, f64)) -> OnFraction<H> {
    Rc::new(move |f, this: &mut H, _, cx| {
        this.with_ann(|a| write(a, f));
        this.after_style_write(cx);
    })
}

/// The main toolbar row, dispatching to `on_toolbar_item`.
pub(crate) fn toolbar_element<H: AnnotationHost>(
    model: ToolbarModel,
    cx: &mut Context<H>,
) -> impl IntoElement {
    annotate::toolbar_element(model, item_cb::<H>(), cx)
}

/// The properties row with its four sliders.
pub(crate) fn props_element<H: AnnotationHost>(
    model: PropsModel,
    cx: &mut Context<H>,
) -> impl IntoElement {
    annotate::props_element(
        model,
        item_cb::<H>(),
        fraction_cb::<H>(AnnotationState::set_stroke_width_fraction),
        fraction_cb::<H>(AnnotationState::set_badge_size_fraction),
        fraction_cb::<H>(AnnotationState::set_corner_radius_fraction),
        fraction_cb::<H>(AnnotationState::set_outline_width_fraction),
        cx,
    )
}

/// The main colour popup: swatch pick closes it, the slider sets opacity.
pub(crate) fn color_swatches_element<H: AnnotationHost>(
    model: SwatchesModel,
    cx: &mut Context<H>,
) -> impl IntoElement {
    annotate::swatches_element(
        model,
        pick_cb::<H>(AnnotationState::pick_color),
        fraction_cb::<H>(AnnotationState::set_alpha_fraction),
        cx,
    )
}

/// The glyph outline-colour popup (same palette, its own colour and alpha).
pub(crate) fn outline_swatches_element<H: AnnotationHost>(
    model: SwatchesModel,
    cx: &mut Context<H>,
) -> impl IntoElement {
    annotate::swatches_element(
        model,
        pick_cb::<H>(AnnotationState::pick_outline_color),
        fraction_cb::<H>(AnnotationState::set_outline_alpha_fraction),
        cx,
    )
}

/// The text-style popup; its buttons route like toolbar items (and are
/// intercepted before the draft commit, see `handle_toolbar`).
pub(crate) fn text_style_element<H: AnnotationHost>(
    model: TextStyleModel,
    cx: &mut Context<H>,
) -> impl IntoElement {
    annotate::text_style_element(
        model,
        item_cb::<H>(),
        fraction_cb::<H>(AnnotationState::set_font_size_fraction),
        pick_cb::<H>(AnnotationState::pick_text_color),
        cx,
    )
}

/// The rect / ellipse picker; its buttons route like toolbar items.
pub(crate) fn shape_popup_element<H: AnnotationHost>(
    model: ShapePopupModel,
    cx: &mut Context<H>,
) -> impl IntoElement {
    annotate::shape_popup_element(model, item_cb::<H>(), cx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_frame_follows_the_bubble_tool() {
        let mut a = AnnotationState::new();
        a.session.text_frame = TextFrame::Rect;
        a.session.bubble_body = TextFrame::Ellipse;
        a.session.tool = Tool::Text;
        assert_eq!(a.active_frame(), TextFrame::Rect);
        a.session.tool = Tool::SpeechBubble;
        assert_eq!(a.active_frame(), TextFrame::Ellipse);
    }

    #[test]
    fn cursor_is_ibeam_while_a_draft_is_open() {
        let mut a = AnnotationState::new();
        a.session.tool = Tool::Select;
        assert_eq!(a.cursor(), CursorStyle::Arrow);
        a.session.tool = Tool::Rect;
        assert_eq!(a.cursor(), CursorStyle::Crosshair);
        a.session.tool = Tool::Text;
        assert_eq!(a.cursor(), CursorStyle::IBeam);
        a.session.tool = Tool::Rect;
        a.text = Some(TextDraft::new(crate::geom::Point { x: 0.0, y: 0.0 }));
        assert_eq!(a.cursor(), CursorStyle::IBeam);
    }

    #[test]
    fn selection_indicator_only_for_select_and_bubble() {
        let mut a = AnnotationState::new();
        a.session.selected_id = Some(7);
        a.session.tool = Tool::Select;
        assert_eq!(a.selected_for_paint(), Some(7));
        a.session.tool = Tool::SpeechBubble;
        assert_eq!(a.selected_for_paint(), Some(7));
        a.session.tool = Tool::Pen;
        assert_eq!(a.selected_for_paint(), None);
    }

    #[test]
    fn preview_without_capture_skips_mosaic_readback_and_spotlight() {
        let mut a = AnnotationState::new();
        a.session.selected_id = Some(3);
        a.session.tool = Tool::Select;
        let mut reads = 0;
        let p = a.preview(None, None, |_, _, _, _| {
            reads += 1;
            None
        });
        assert_eq!(reads, 0);
        assert!(p.marks.is_empty());
        assert!(p.masks.is_empty());
        assert!(p.mosaic.tiles.is_empty());
        assert!(p.dim.is_none());
        assert_eq!(p.selected, Some(3));
    }

    #[test]
    fn picking_a_swatch_closes_its_popup() {
        let mut a = AnnotationState::new();
        a.color_open = true;
        a.pick_color(0xFF00_FF00);
        assert!(!a.color_open);
        a.outline_color_open = true;
        a.pick_outline_color(0x8012_3456);
        assert!(!a.outline_color_open);
        assert_eq!(a.session.text_outline_color, 0x8012_3456);
    }

    #[test]
    fn outline_alpha_slider_keeps_the_rgb() {
        let mut a = AnnotationState::new();
        a.session.set_text_outline_color(0x4012_3456);
        a.set_outline_alpha_fraction(1.0);
        let want = ((toolbar::alpha_for_fraction(1.0) as u32) << 24) | 0x0012_3456;
        assert_eq!(a.session.text_outline_color, want);
    }

    #[test]
    fn outline_model_reads_alpha_from_the_colour() {
        let mut a = AnnotationState::new();
        a.session.set_text_outline_color(0x8012_3456);
        let m = a.outline_swatches_model((1.0, 2.0));
        assert_eq!((m.current, m.alpha), (0x8012_3456, 0x80));
    }

    #[test]
    fn colour_and_outline_popups_are_mutually_exclusive() {
        let mut a = AnnotationState::new();
        assert!(a.handle_toolbar(toolbar::PROP_TEXT_OUTLINE_COLOR));
        assert!(a.outline_color_open);
        assert!(a.handle_toolbar(toolbar::COLOR));
        assert!(a.color_open && !a.outline_color_open);
        // A host-only id is not handled here, but still dismisses the outline popup.
        a.outline_color_open = true;
        assert!(!a.handle_toolbar(toolbar::COMPLETE));
        assert!(!a.outline_color_open);
    }

    #[test]
    fn visible_items_drop_line_style_and_hidden() {
        let base = [toolbar::SELECT, toolbar::LINE_SOLID, toolbar::UNDO];
        let hidden = vec![toolbar::UNDO.to_string()];
        assert_eq!(visible_toolbar_items(&base, &hidden), vec![toolbar::SELECT]);
    }

    fn draft_with(a: &mut AnnotationState, text: &str) {
        a.text = Some(TextDraft::new(Point { x: 10.0, y: 10.0 }));
        assert!(a.ime_replace(None, text));
    }

    #[test]
    fn first_undo_only_drops_the_draft_and_redo_waits() {
        let mut a = AnnotationState::new();
        draft_with(&mut a, "hi");
        assert!(a.commit_text());
        assert_eq!(a.session.elements.len(), 1);
        draft_with(&mut a, "x");
        a.redo(); // ignored while a draft is open
        a.undo(); // drops the draft, keeps the committed text
        assert!(a.text.is_none());
        assert_eq!(a.session.elements.len(), 1);
        a.undo();
        assert!(a.session.elements.is_empty());
        a.redo();
        assert_eq!(a.session.elements.len(), 1);
    }

    #[test]
    fn commit_and_discard_report_whether_a_draft_was_open() {
        let mut a = AnnotationState::new();
        assert!(!a.commit_text());
        assert!(!a.discard_text());
        draft_with(&mut a, "x");
        assert!(a.discard_text());
        assert!(a.session.elements.is_empty());
    }

    #[test]
    fn backspace_only_reports_a_removed_character() {
        let mut a = AnnotationState::new();
        assert!(!a.backspace(), "no draft");
        draft_with(&mut a, "ab");
        assert!(a.backspace());
        assert!(a.backspace());
        assert!(!a.backspace(), "draft is empty");
    }

    const NO_MODS: TextKeyMods = TextKeyMods {
        ctrl: false,
        shift: false,
        alt: false,
    };
    const CTRL: TextKeyMods = TextKeyMods {
        ctrl: true,
        shift: false,
        alt: false,
    };
    const SHIFT: TextKeyMods = TextKeyMods {
        ctrl: false,
        shift: true,
        alt: false,
    };

    fn key(a: &mut AnnotationState, k: &str) -> TextKey {
        a.text_key(k, NO_MODS, || None)
    }

    /// A text-tool click: the draft targets a live element, so typing is
    /// laid out (and the caret keys see the real lines) as on screen.
    fn text_tool_draft(a: &mut AnnotationState) -> u64 {
        a.session.tool = Tool::Text;
        assert!(a.press(Point { x: 10.0, y: 10.0 }));
        a.text
            .as_ref()
            .and_then(|t| t.target)
            .expect("draft targets an element")
    }

    fn element_text(a: &AnnotationState, id: u64) -> String {
        match &a
            .session
            .elements
            .iter()
            .find(|e| e.id == id)
            .unwrap()
            .shape
        {
            Shape::Text { text, .. } => text.clone(),
            _ => panic!("not text"),
        }
    }

    #[test]
    fn enter_inserts_a_newline_and_ctrl_enter_commits() {
        let mut a = AnnotationState::new();
        let id = text_tool_draft(&mut a);
        assert!(a.ime_replace(None, "ab"));
        assert_eq!(key(&mut a, "enter"), TextKey::Handled);
        assert!(a.ime_replace(None, "cd"));
        assert_eq!(
            element_text(&a, id),
            "ab\ncd",
            "typed live into the element"
        );
        assert_eq!(a.text_key("enter", CTRL, || None), TextKey::Commit);
        assert!(a.text.is_none());
        assert_eq!(element_text(&a, id), "ab\ncd");
        assert!(a.session.undo(), "one undo entry for the whole draft");
        assert!(a.session.elements.is_empty());
    }

    #[test]
    fn caret_keys_edit_in_the_middle() {
        let mut a = AnnotationState::new();
        let id = text_tool_draft(&mut a);
        assert!(a.ime_replace(None, "abc"));
        key(&mut a, "left");
        key(&mut a, "left");
        assert!(a.ime_replace(None, "X"));
        assert_eq!(element_text(&a, id), "aXbc");
        key(&mut a, "delete");
        assert_eq!(element_text(&a, id), "aXc");
        key(&mut a, "backspace");
        assert_eq!(element_text(&a, id), "ac");
        key(&mut a, "home");
        assert!(a.ime_replace(None, "0"));
        key(&mut a, "end");
        assert!(a.ime_replace(None, "9"));
        assert_eq!(element_text(&a, id), "0ac9");
        // 两行：上下移动保持列。
        key(&mut a, "enter");
        assert!(a.ime_replace(None, "xy"));
        key(&mut a, "up");
        assert!(a.ime_replace(None, "|"));
        assert_eq!(element_text(&a, id), "0a|c9\nxy");
        key(&mut a, "down");
        key(&mut a, "down");
        assert!(a.ime_replace(None, "!"));
        assert_eq!(
            element_text(&a, id),
            "0a|c9\nxy!",
            "down past the last line -> end"
        );
        assert_eq!(a.text_key("home", CTRL, || None), TextKey::Handled);
        assert!(a.ime_replace(None, "^"));
        assert_eq!(element_text(&a, id), "^0a|c9\nxy!");
    }

    #[test]
    fn ime_selection_reports_the_caret_not_the_end() {
        let mut a = AnnotationState::new();
        text_tool_draft(&mut a);
        assert!(a.ime_replace(None, "中文"));
        key(&mut a, "left");
        assert_eq!(a.ime_selected_range().unwrap().range, 1..1);
        // 组合输入插在插入点，方向键交给输入法。
        assert!(a.ime_replace_and_mark(None, "zh"));
        assert_eq!(a.text.as_ref().unwrap().buf, "中zh文");
        let caret = a.text.as_ref().unwrap().caret;
        key(&mut a, "left");
        assert_eq!(a.text.as_ref().unwrap().caret, caret, "IME owns the arrows");
        assert!(a.ime_replace(None, "字"));
        assert_eq!(a.text.as_ref().unwrap().buf, "中字文");
    }

    #[test]
    fn paste_goes_in_at_the_caret_normalized() {
        let mut a = AnnotationState::new();
        let id = text_tool_draft(&mut a);
        assert!(a.ime_replace(None, "ab"));
        key(&mut a, "left");
        let r = a.text_key("v", CTRL, || Some("1\r\n2\t3".to_string()));
        assert_eq!(r, TextKey::Handled);
        assert_eq!(element_text(&a, id), "a1\n2 3b");
        // 空剪贴板也吞掉 Ctrl+V，不会落到别的快捷键。
        assert_eq!(a.text_key("v", CTRL, || None), TextKey::Handled);
        // 没有草稿时不处理。
        a.commit_text();
        assert_eq!(a.text_key("v", CTRL, || Some("x".into())), TextKey::Ignored);
    }

    #[test]
    fn delete_removes_the_selected_element_with_one_undo() {
        let mut a = AnnotationState::new();
        a.session.add_text(Point { x: 0.0, y: 0.0 }, "hi");
        let id = a.session.elements[0].id;
        a.session.tool = Tool::Select;
        assert!(!a.delete_selected(), "nothing selected");
        a.session.selected_id = Some(id);
        a.session.tool = Tool::Pen;
        assert!(!a.delete_selected(), "selection is not shown under the pen");
        a.session.tool = Tool::Select;
        assert!(a.delete_selected());
        assert!(a.session.elements.is_empty());
        assert_eq!(a.session.selected_id, None);
        assert!(a.session.undo());
        assert_eq!(a.session.elements.len(), 1);
        // 输入中 Delete 删字，不删元素。
        a.session.selected_id = Some(id);
        a.text = Some(TextDraft::new(Point { x: 0.0, y: 0.0 }));
        assert!(!a.delete_selected());
        assert_eq!(a.session.elements.len(), 1);
    }

    #[test]
    fn drag_is_consumed_by_drawing_tools_only() {
        let mut a = AnnotationState::new();
        a.session.tool = Tool::Pen;
        assert!(a.drag(Point { x: 0.0, y: 0.0 }, Point { x: 5.0, y: 5.0 }));
        let mut a = AnnotationState::new();
        a.session.tool = Tool::Select;
        assert!(!a.drag(Point { x: 0.0, y: 0.0 }, Point { x: 5.0, y: 5.0 }));
    }

    #[test]
    fn close_popups_closes_all_three() {
        let mut a = AnnotationState::new();
        a.color_open = true;
        a.outline_color_open = true;
        a.session.shape_open = true;
        a.close_popups();
        assert!(!a.color_open && !a.outline_color_open && !a.session.shape_open);
    }

    #[test]
    fn text_style_buttons_restyle_the_draft_without_committing_it() {
        let mut a = AnnotationState::new();
        a.session.tool = Tool::Text;
        assert!(a.press(Point { x: 10.0, y: 10.0 }));
        assert!(a.ime_replace(None, "abc"));
        a.color_open = true;
        // The toggle opens the popup, closes the colour popup, keeps the draft.
        assert!(a.handle_toolbar(toolbar::PROP_TEXT_STYLE));
        assert!(a.text_style_open && !a.color_open);
        assert!(a.text_style_visible());
        for id in [
            toolbar::PROP_TEXT_BOLD,
            toolbar::PROP_TEXT_ALIGN_RIGHT,
            toolbar::PROP_TEXT_COLOR_AUTO,
        ] {
            assert!(a.handle_toolbar(id));
        }
        a.set_font_size_fraction(1.0);
        a.pick_text_color(0x00_FF00);
        assert!(a.text.is_some(), "draft still open");
        assert!(a.text_style_open, "popup stays open");
        assert!(!a.session.history.can_undo(), "nothing in undo yet");
        let el = &a.session.elements[0];
        match &el.shape {
            crate::overlay::editor::Shape::Text {
                font_size, attrs, ..
            } => {
                assert_eq!(*font_size, toolbar::TEXT_FONT_MAX);
                assert!(attrs.bold);
                assert_eq!(attrs.align, crate::overlay::editor::TextAlign::Right);
                assert_eq!(attrs.color, Some(0x00_FF00));
            }
            _ => unreachable!(),
        }
        // Undo first drops the draft, and nothing styled is left behind.
        a.undo();
        assert!(a.session.elements.is_empty());
        assert!(!a.session.undo());
        // Any other button closes the popup; switching tools hides it.
        a.text_style_open = true;
        a.session.tool = Tool::Rect;
        assert!(!a.text_style_visible());
        assert!(a.handle_toolbar(toolbar::UNDO));
        assert!(!a.text_style_open);
        a.text_style_open = true;
        a.close_popups();
        assert!(!a.text_style_open);
    }

    fn draft(a: &AnnotationState) -> &TextDraft {
        a.text.as_ref().expect("draft open")
    }

    #[test]
    fn shift_arrows_select_and_typing_replaces_the_selection() {
        let mut a = AnnotationState::new();
        let id = text_tool_draft(&mut a);
        assert!(a.ime_replace(None, "abcd"));
        key(&mut a, "home");
        a.text_key("right", SHIFT, || None);
        a.text_key("right", SHIFT, || None);
        assert_eq!(draft(&a).selection(), Some(0..2));
        let ime = a.ime_selected_range().unwrap();
        assert_eq!(ime.range, 0..2, "IME sees the selection");
        assert!(!ime.reversed, "caret at the end of the selection");
        assert!(a.ime_replace(None, "X"));
        assert_eq!(element_text(&a, id), "Xcd");
        assert_eq!(draft(&a).selection(), None);
        // Shift+End 往后选，Shift+Left 收回一格；插入点在前时 reversed。
        a.text_key("end", SHIFT, || None);
        assert_eq!(draft(&a).selection(), Some(1..3));
        key(&mut a, "home");
        a.text_key("end", SHIFT, || None);
        a.text_key("home", SHIFT, || None);
        assert_eq!(draft(&a).selection(), None, "back to the anchor");
        key(&mut a, "end");
        a.text_key("left", SHIFT, || None);
        a.text_key("left", SHIFT, || None);
        assert!(a.ime_selected_range().unwrap().reversed);
        // 不带 Shift 的左 / 右收到选区的一头。
        key(&mut a, "right");
        assert_eq!(draft(&a).selection(), None);
        assert_eq!(draft(&a).caret, 3, "right -> selection end");
        a.text_key("left", SHIFT, || None);
        key(&mut a, "left");
        assert_eq!(draft(&a).caret, 2, "left -> selection start");
        // 退格 / Delete 删整段选区。
        a.text_key("left", SHIFT, || None);
        key(&mut a, "delete");
        assert_eq!(element_text(&a, id), "Xd");
        a.text_key("right", SHIFT, || None);
        key(&mut a, "backspace");
        assert_eq!(element_text(&a, id), "X");
        // 整个草稿仍只记一条撤销。
        assert_eq!(a.text_key("enter", CTRL, || None), TextKey::Commit);
        assert!(a.session.undo());
        assert!(a.session.elements.is_empty());
    }

    #[test]
    fn ctrl_a_copy_cut_and_paste_over_a_selection() {
        let mut a = AnnotationState::new();
        let id = text_tool_draft(&mut a);
        assert!(a.ime_replace(None, "hello"));
        assert_eq!(
            a.text_key("c", CTRL, || None),
            TextKey::Handled,
            "nothing selected: Ctrl+C copies nothing but stays with the text (Snow Shot)"
        );
        assert_eq!(a.text_key("a", CTRL, || None), TextKey::Handled);
        assert_eq!(draft(&a).selection(), Some(0..5));
        assert_eq!(
            a.text_key("c", CTRL, || None),
            TextKey::Copy("hello".to_string())
        );
        assert_eq!(element_text(&a, id), "hello", "copy leaves the text");
        // 粘贴替换选区。
        a.text_key("v", CTRL, || Some("a\r\nb".to_string()));
        assert_eq!(element_text(&a, id), "a\nb");
        a.text_key("a", CTRL, || None);
        assert_eq!(
            a.text_key("x", CTRL, || None),
            TextKey::Copy("a\nb".to_string())
        );
        assert_eq!(element_text(&a, id), "");
        assert_eq!(
            a.text_key("x", CTRL, || None),
            TextKey::Handled,
            "nothing selected: Ctrl+X cuts nothing but stays with the text"
        );
        // 空剪贴板不吞选区。
        assert!(a.ime_replace(None, "xy"));
        a.text_key("a", CTRL, || None);
        a.text_key("v", CTRL, || None);
        assert_eq!(element_text(&a, id), "xy");
        assert_eq!(draft(&a).selection(), Some(0..2));
    }

    #[test]
    fn composing_over_a_selection_replaces_it() {
        let mut a = AnnotationState::new();
        text_tool_draft(&mut a);
        assert!(a.ime_replace(None, "abcd"));
        key(&mut a, "home");
        key(&mut a, "right");
        a.text_key("right", SHIFT, || None);
        a.text_key("right", SHIFT, || None);
        assert!(a.ime_replace_and_mark(None, "ni"));
        assert_eq!(draft(&a).buf, "anid");
        assert_eq!(draft(&a).selection(), None);
        // 组合中 Shift+方向键 / Ctrl+A 不动草稿。
        a.text_key("left", SHIFT, || None);
        a.text_key("a", CTRL, || None);
        assert_eq!(draft(&a).selection(), None);
        assert!(a.ime_replace(None, "你"));
        assert_eq!(draft(&a).buf, "a你d");
    }

    #[test]
    fn click_places_the_caret_and_drag_selects() {
        let mut a = AnnotationState::new();
        let id = text_tool_draft(&mut a);
        assert!(a.ime_replace(None, "abcd"));
        let el = a.session.elements.iter().find(|e| e.id == id).unwrap();
        let placement = text_placement(el).unwrap();
        let (line, x, y) = placement.lines[0].clone();
        assert_eq!(line, "abcd");
        let Shape::Text { font_size, .. } = &el.shape else {
            panic!("not text");
        };
        let font = bubble::Font {
            size: *font_size,
            bold: false,
        };
        let measure = a.session.measure;
        let w = |s: &str| measure(s, font, None).width;
        let mid_y = y + placement.line_height / 2.0;
        // 点在 b 和 c 之间（略偏右）。
        let at = Point {
            x: x + w("ab") + 1.0,
            y: mid_y,
        };
        assert!(a.text_press(at), "press on the draft is taken");
        assert_eq!(draft(&a).caret, 2);
        assert!(draft(&a).selecting);
        assert!(a.ime_replace(None, "X"));
        assert_eq!(element_text(&a, id), "abXcd");
        // 按下再拖到行尾：选中 "cd"。
        let down = Point {
            x: x + w("abX") + 1.0,
            y: mid_y,
        };
        assert!(a.text_press(down));
        assert!(a.drag(
            down,
            Point {
                x: x + w("abXcd") + 50.0,
                y: mid_y
            }
        ));
        assert_eq!(draft(&a).selection(), Some(3..5));
        assert!(!a.release(down), "release ends the drag selection");
        assert!(!draft(&a).selecting);
        assert_eq!(draft(&a).selection(), Some(3..5), "selection stays");
        // 按在草稿外面：不接，宿主照旧提交。
        assert!(!a.text_press(Point {
            x: x + 5000.0,
            y: mid_y
        }));
        assert!(a.text.is_some(), "text_press never commits by itself");
    }
}
