//! 界面外壳：工具栏条目与几何、工具栏点击分发、属性栏/色板/描边色板/形状弹层等元素。从 overlay/mod.rs 原样搬出（A3-O6）。

use super::*;

/// The single, shared toolbar item list used for sizing, painting and hit
/// testing. Free function (not a method) so unit tests can drive the exact
/// production hit-test without constructing a window-bound `OverlayView`: a
/// real click coordinate -> `toolbar_item_at` -> the id the button dispatched.
/// Line style (solid / dashed / cloud) is a property of closed shapes only, so
/// those buttons live on the bar only while a shape tool is active.
pub(crate) fn toolbar_items_for(_tool: Tool, hidden: &[String]) -> Vec<&'static str> {
    PHASE1_ITEMS
        .iter()
        .copied()
        // Line style is a property, not a tool: it lives on the second row now,
        // for every tool that draws an outline.
        .filter(|id| !toolbar::is_line_style(id))
        .filter(|id| toolbar::is_visible(id, hidden))
        .collect()
}

impl OverlayView {
    /// One list for sizing, hit testing and painting. Sizing the bar for every
    /// tool while painting a filtered subset drifts every slot, so a click on
    /// the last button lands on its neighbour.
    pub(super) fn visible_items(&self) -> Vec<&'static str> {
        toolbar_items_for(self.editor.tool, &self.hidden_toolbar_items)
    }

    pub(super) fn toolbar_geom(&self, scale: f32) -> Option<Rect> {
        if self.phase != Phase::Active || !self.has_sel {
            return None;
        }
        let n = self.visible_items().len();
        let (w, h) = toolbar::bar_size(n);
        let s = scale as f64;
        // Remembered corners are persisted in logical capture pixels; the bar
        // geometry (like the monitor rect) is in physical pixels.
        let remembered = self
            .toolbar_remember_pos
            .map(|(x, y)| (x as f64 * s, y as f64 * s));
        let pos = toolbar::place_toolbar_with_policy(
            self.selection,
            w * s,
            h * s,
            self.active_monitor_rect(),
            toolbar::ANCHOR_GAP * s,
            self.toolbar_position,
            remembered,
        );
        Some(Rect::new(pos.x, pos.y, w * s, h * s))
    }

    pub(super) fn hit_toolbar_item(&self, p: Point, scale: f32) -> Option<&'static str> {
        let geom = self.toolbar_geom(scale)?;
        annotate::toolbar_item_at(p, geom, &self.visible_items())
    }

    pub(super) fn handle_toolbar(
        &mut self,
        id: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Diagnostic ladder: reaching here proves the button's on_mouse_down
        // -> on_item closure actually dispatched the id to the host.
        crate::perf::log_diag(&format!("button dispatched id={id}"));
        // Buttons stop propagation, so `on_mouse_down` never runs for these clicks.
        let common = annotate::handle_common_toolbar(
            &mut self.editor,
            &mut self.text_edit,
            &mut self.color_open,
            id,
        );
        // The outline-colour button has its own swatches popup; every other
        // id dismisses it. Call after the shared dispatcher so opening one
        // popup always closes the other.
        if annotate::handle_outline_color_toolbar(
            &mut self.editor,
            &mut self.outline_color_open,
            id,
        ) {
            cx.notify();
            return;
        }
        if common {
            cx.notify();
            return;
        }
        match id {
            toolbar::OCR | toolbar::TABLE | toolbar::LATEX => self.run_ocr(cx),
            toolbar::TRANSLATE => self.run_translate(cx),
            toolbar::BARCODE => self.run_barcode(cx),
            toolbar::PIN => self.pin(window, cx),
            toolbar::LONG_CAPTURE => self.start_long_capture(window, cx),
            toolbar::SAVE => self.save(window, cx),
            toolbar::COMPLETE => self.confirm(window, cx),
            toolbar::CANCEL => self.cancel(window, cx),
            _ => {}
        }
    }

    pub(super) fn toolbar_element(
        &self,
        scale: f32,
        cx: &mut Context<Self>,
        items: &[&'static str],
        geom: Option<Rect>,
    ) -> Option<impl IntoElement> {
        let geom = geom?;
        let model = ToolbarModel {
            origin: (geom.x as f32 / scale, geom.y as f32 / scale),
            items: items.to_vec(),
            tool_id: self.editor.tool.id(),
            can_undo: self.editor.history.can_undo(),
            can_redo: self.editor.history.can_redo(),
            color_open: self.color_open,
            stroke: self.editor.stroke_argb(),
            line_style: self.editor.line_style,
            shape_open: self.editor.shape_open,
        };
        Some(annotate::toolbar_element(
            model,
            Rc::new(|id, this: &mut Self, window, cx| this.handle_toolbar(id, window, cx)),
            cx,
        ))
    }

    /// The second row. It hangs off the first row on the side away from the
    /// selection -- the same rule `place_toolbar` used to pick the bar's side
    /// -- and is clamped to the monitor like every other popup. Empty for the
    /// select tool, which draws nothing.
    pub(super) fn props_element(
        &self,
        scale: f32,
        cx: &mut Context<Self>,
        geom: Option<Rect>,
        mon: Rect,
    ) -> Option<impl IntoElement> {
        let (_cells, row, _below) = self.props_placement(scale, geom, mon)?;
        Some(annotate::props_element(
            annotate::PropsModel {
                origin: (row.x as f32, row.y as f32),
                tool: self.editor.tool,
                stroke_enabled: self.editor.stroke_enabled,
                fill_enabled: self.editor.fill_enabled,
                stroke_width: self.editor.stroke_width,
                line_style: self.editor.line_style,
                arrow_ends: self.editor.arrow_ends,
                arrow_head: self.editor.arrow_head,
                badge_style: self.editor.badge_style,
                badge_size: self.editor.badge_size,
                corner_radius: self.editor.corner_radius,
                text_outline_width: self.editor.text_outline_width,
                text_outline_color: self.editor.text_outline_color,
                outline_color_open: self.outline_color_open,
                spotlight_kind: self.editor.spotlight_kind,
                text_frame: self.editor.text_frame,
                bubble_body: self.editor.bubble_body,
            },
            Rc::new(|id, this: &mut Self, window, cx| this.handle_toolbar(id, window, cx)),
            Rc::new(|f, this: &mut Self, _, cx| {
                let width = toolbar::width_for_fraction(f);
                this.editor.set_stroke_width(width);
                cx.notify();
            }),
            Rc::new(|f, this: &mut Self, _, cx| {
                let radius = toolbar::badge_radius_for_fraction(f);
                this.editor.set_badge_size(radius);
                cx.notify();
            }),
            Rc::new(|f, this: &mut Self, _, cx| {
                let radius = toolbar::corner_radius_for_fraction(f);
                this.editor.set_corner_radius(radius);
                cx.notify();
            }),
            Rc::new(|f, this: &mut Self, _, cx| {
                let width = toolbar::outline_width_for_fraction(f);
                this.editor.set_text_outline_width(width);
                cx.notify();
            }),
            cx,
        ))
    }

    /// Logical second-row rect plus the side it hangs on.
    fn props_placement(
        &self,
        scale: f32,
        geom: Option<Rect>,
        mon: Rect,
    ) -> Option<(Vec<toolbar::PropCell>, Rect, bool)> {
        let frame = if self.editor.tool == Tool::SpeechBubble {
            self.editor.bubble_body
        } else {
            self.editor.text_frame
        };
        let cells = annotate::prop_cells(self.editor.tool, frame);
        if cells.is_empty() {
            return None;
        }
        let geom = geom?;
        let s = scale.max(0.01) as f64;
        // toolbar_geom is physical; the element tree is logical.
        let bar = Rect::new(geom.x / s, geom.y / s, geom.width / s, geom.height / s);
        let mon = Rect::new(mon.x / s, mon.y / s, mon.width / s, mon.height / s);
        let (w, h) = toolbar::props_size(&cells);
        let below = bar.y + bar.height / 2.0 >= self.selection.y + self.selection.height / 2.0;
        let pos = toolbar::place_second_row(bar, w, h, mon, below, toolbar::ANCHOR_GAP);
        Some((cells, Rect::new(pos.x, pos.y, w, h), below))
    }

    /// The colour popup. Only `visible_items` knows where the COLOR button ended
    /// up once the user hides tools, so the index comes from the same list the
    /// bar is drawn and hit-tested from.
    pub(super) fn swatches_element(
        &self,
        scale: f32,
        cx: &mut Context<Self>,
        items: &[&'static str],
        geom: Option<Rect>,
        mon: Rect,
    ) -> Option<impl IntoElement> {
        if !self.color_open {
            return None;
        }
        let index = items.iter().position(|id| *id == toolbar::COLOR)?;
        // toolbar_geom is physical; the element tree is logical.
        let s = scale.max(0.01) as f64;
        let bar = geom?;
        let bar = Rect::new(bar.x / s, bar.y / s, bar.width / s, bar.height / s);
        let mon = Rect::new(mon.x / s, mon.y / s, mon.width / s, mon.height / s);
        let (w, h) = toolbar::swatches_size(theme::SWATCHES.len());
        let pos = toolbar::place_swatches(
            toolbar::item_center_x(bar, index),
            bar,
            w,
            h,
            mon,
            toolbar::ANCHOR_GAP,
        );
        Some(annotate::swatches_element(
            SwatchesModel {
                origin: (pos.x as f32, pos.y as f32),
                current: self.editor.stroke,
                alpha: self.editor.alpha,
            },
            Rc::new(|argb, this: &mut Self, _, cx| {
                this.editor.set_stroke_color(argb);
                this.color_open = false;
                cx.notify();
            }),
            Rc::new(|f, this: &mut Self, _, cx| {
                this.editor.set_alpha(toolbar::alpha_for_fraction(f) as f64);
                cx.notify();
            }),
            cx,
        ))
    }

    /// The glyph outline-colour popup. It hangs off the outline button in the
    /// properties row, uses the same palette, and is mutually exclusive with
    /// the main colour popup (only one is ever rendered).
    pub(super) fn outline_color_swatches_element(
        &self,
        scale: f32,
        cx: &mut Context<Self>,
        geom: Option<Rect>,
        mon: Rect,
    ) -> Option<impl IntoElement> {
        if !self.outline_color_open {
            return None;
        }
        let (cells, row, _below) = self.props_placement(scale, geom, mon)?;
        let cell = toolbar::PropCell::Btn(toolbar::PROP_TEXT_OUTLINE_COLOR);
        let index = cells.iter().position(|c| *c == cell)?;
        let center = row.x + toolbar::prop_cell_x(&cells, index) + cell.width() / 2.0;
        let s = scale.max(0.01) as f64;
        let mon = Rect::new(mon.x / s, mon.y / s, mon.width / s, mon.height / s);
        let (w, h) = toolbar::swatches_size(theme::SWATCHES.len());
        let pos = toolbar::place_swatches(center, row, w, h, mon, toolbar::ANCHOR_GAP);
        Some(annotate::swatches_element(
            SwatchesModel {
                origin: (pos.x as f32, pos.y as f32),
                current: self.editor.text_outline_color,
                alpha: (self.editor.text_outline_color >> 24) as u8,
            },
            Rc::new(|argb, this: &mut Self, _, cx| {
                this.editor.set_text_outline_color(argb);
                this.outline_color_open = false;
                cx.notify();
            }),
            Rc::new(|f, this: &mut Self, _, cx| {
                let a = toolbar::alpha_for_fraction(f) as u32;
                let argb = (a << 24) | (this.editor.text_outline_color & 0x00FF_FFFF);
                this.editor.set_text_outline_color(argb);
                cx.notify();
            }),
            cx,
        ))
    }

    /// The rect / ellipse picker, centred on the shape button and placed like
    /// the colour popup. Its icon sub-buttons route through `handle_toolbar`
    /// exactly like bar items.
    pub(super) fn shape_popup_element(
        &self,
        scale: f32,
        cx: &mut Context<Self>,
        items: &[&'static str],
        geom: Option<Rect>,
        mon: Rect,
    ) -> Option<impl IntoElement> {
        if !self.editor.shape_open {
            return None;
        }
        let index = items.iter().position(|id| *id == toolbar::SHAPE)?;
        // toolbar_geom is physical; the element tree is logical.
        let s = scale.max(0.01) as f64;
        let bar = geom?;
        let bar = Rect::new(bar.x / s, bar.y / s, bar.width / s, bar.height / s);
        let mon = Rect::new(mon.x / s, mon.y / s, mon.width / s, mon.height / s);
        let (w, h) = toolbar::shape_popup_size();
        let pos = toolbar::place_swatches(
            toolbar::item_center_x(bar, index),
            bar,
            w,
            h,
            mon,
            toolbar::ANCHOR_GAP,
        );
        Some(annotate::shape_popup_element(
            annotate::ShapePopupModel {
                origin: (pos.x as f32, pos.y as f32),
                current: if self.editor.tool == Tool::Ellipse {
                    Tool::Ellipse
                } else {
                    Tool::Rect
                },
            },
            Rc::new(|id, this: &mut Self, window, cx| this.handle_toolbar(id, window, cx)),
            cx,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_item_at_picks_slot_under_pointer() {
        let items = ["select", "rect", "arrow", "pen"];
        let (w, h) = toolbar::bar_size(items.len());
        let geom = Rect::new(100.0, 200.0, w, h);
        // Button i spans [100 + PAD + i*38, +BTN] = [104,140] [142,178] [180,216] [218,254].
        let at = |x: f64| annotate::toolbar_item_at(Point { x, y: 210.0 }, geom, &items);
        assert_eq!(at(104.0), Some("select"));
        assert_eq!(at(139.0), Some("select"));
        assert_eq!(at(142.0), Some("rect"));
        assert_eq!(at(215.0), Some("arrow"));
        assert_eq!(at(253.0), Some("pen"));
        assert_eq!(at(101.0), None, "left padding is not a button");
        assert_eq!(at(141.0), None, "gap between buttons is not a button");
        assert_eq!(at(50.0), None);
        assert_eq!(
            annotate::toolbar_item_at(Point { x: 210.0, y: 10.0 }, geom, &items),
            None
        );
    }

    /// The whole point of the rewrite: the last slot must not steal Cancel's clicks.
    #[test]
    fn toolbar_item_at_matches_rendered_buttons_for_the_full_bar() {
        let items: Vec<&'static str> = PHASE1_ITEMS.to_vec();
        let (w, h) = toolbar::bar_size(items.len());
        let geom = Rect::new(0.0, 0.0, w, h);
        for (i, id) in items.iter().enumerate() {
            let left = toolbar::PAD + i as f64 * (toolbar::BTN + toolbar::ITEM_GAP);
            for x in [left, left + toolbar::BTN / 2.0, left + toolbar::BTN - 0.1] {
                assert_eq!(
                    annotate::toolbar_item_at(Point { x, y: 20.0 }, geom, &items),
                    Some(*id),
                    "x={x} should hit {id}"
                );
            }
        }
    }
}
