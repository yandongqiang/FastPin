//! 界面外壳：工具栏条目与几何、工具栏点击分发、属性栏/色板/描边色板/形状弹层等元素。从 overlay/mod.rs 原样搬出（A3-O6）。

use super::*;

/// The single, shared toolbar item list used for sizing, painting and hit
/// testing. Free function (not a method) so unit tests can drive the exact
/// production hit-test without constructing a window-bound `OverlayView`: a
/// real click coordinate -> `toolbar_item_at` -> the id the button dispatched.
/// Line style (solid / dashed / cloud) is a property of closed shapes only, so
/// those buttons live on the bar only while a shape tool is active.
pub(crate) fn toolbar_items_for(_tool: Tool, hidden: &[String]) -> Vec<&'static str> {
    annotation::visible_toolbar_items(PHASE1_ITEMS, hidden)
}

impl OverlayView {
    /// One list for sizing, hit testing and painting. Sizing the bar for every
    /// tool while painting a filtered subset drifts every slot, so a click on
    /// the last button lands on its neighbour.
    pub(super) fn visible_items(&self) -> Vec<&'static str> {
        toolbar_items_for(self.ann.session.tool, &self.opts.hidden_toolbar_items)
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
            .opts
            .toolbar_remember_pos
            .map(|(x, y)| (x as f64 * s, y as f64 * s));
        let pos = toolbar::place_toolbar_with_policy(
            self.selection,
            w * s,
            h * s,
            self.active_monitor_rect(),
            toolbar::ANCHOR_GAP * s,
            self.opts.toolbar_position,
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
        // Shared ids (tools, popups, undo / redo / clear, text draft).
        if self.ann.handle_toolbar(id) {
            cx.notify();
            return;
        }
        match id {
            toolbar::OCR | toolbar::TABLE | toolbar::LATEX => self.run_ocr(cx),
            toolbar::TRANSLATE => self.run_translate(cx),
            toolbar::BARCODE => self.run_barcode(cx),
            toolbar::PIN => self.pin(window, cx),
            toolbar::LONG_CAPTURE => self.start_long_capture(window, cx),
            toolbar::RECORD => self.start_recording(window, cx),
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
        let model = self.ann.toolbar_model(
            (geom.x as f32 / scale, geom.y as f32 / scale),
            items.to_vec(),
        );
        Some(annotation::toolbar_element(model, cx))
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
        Some(annotation::props_element(
            self.ann.props_model((row.x as f32, row.y as f32)),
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
        let cells = self.ann.prop_cells();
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
        if !self.ann.color_open {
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
        Some(annotation::color_swatches_element(
            self.ann.color_swatches_model((pos.x as f32, pos.y as f32)),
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
        if !self.ann.outline_color_open {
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
        Some(annotation::outline_swatches_element(
            self.ann
                .outline_swatches_model((pos.x as f32, pos.y as f32)),
            cx,
        ))
    }

    /// The text-style popup, hung off the 「文字样式」 button in the properties
    /// row like the outline-colour popup.
    pub(super) fn text_style_popup_element(
        &self,
        scale: f32,
        cx: &mut Context<Self>,
        geom: Option<Rect>,
        mon: Rect,
    ) -> Option<impl IntoElement> {
        if !self.ann.text_style_visible() {
            return None;
        }
        let (cells, row, _below) = self.props_placement(scale, geom, mon)?;
        let cell = toolbar::PropCell::Btn(toolbar::PROP_TEXT_STYLE);
        let index = cells.iter().position(|c| *c == cell)?;
        let center = row.x + toolbar::prop_cell_x(&cells, index) + cell.width() / 2.0;
        let s = scale.max(0.01) as f64;
        let mon = Rect::new(mon.x / s, mon.y / s, mon.width / s, mon.height / s);
        let (w, h) = toolbar::text_style_size(theme::SWATCHES.len());
        let pos = toolbar::place_swatches(center, row, w, h, mon, toolbar::ANCHOR_GAP);
        Some(annotation::text_style_element(
            self.ann.text_style_model((pos.x as f32, pos.y as f32)),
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
        if !self.ann.session.shape_open {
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
        Some(annotation::shape_popup_element(
            self.ann.shape_popup_model((pos.x as f32, pos.y as f32)),
            cx,
        ))
    }
}

/// The capture overlay owns its annotation state and is its own canvas, so
/// every write just repaints this window.
impl annotation::AnnotationHost for OverlayView {
    fn with_ann<R>(&mut self, f: impl FnOnce(&mut AnnotationState) -> R) -> Option<R> {
        Some(f(&mut self.ann))
    }

    fn on_toolbar_item(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.handle_toolbar(id, window, cx);
    }

    fn after_style_write(&mut self, cx: &mut Context<Self>) {
        cx.notify();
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
