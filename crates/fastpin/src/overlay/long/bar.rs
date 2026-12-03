//! The long-capture bar that replaces the toolbar mid-capture.

use super::*;

impl OverlayView {
    /// The bar that replaces the toolbar mid-capture (the C# LongCaptureBar):
    /// status text plus 完成/取消 chips, placed where the toolbar would sit.
    /// It must stay outside the selection -- that area is click-through.
    /// Where the long-capture bar lands, in capture coordinates: top-left plus
    /// height. `est_w` only shifts x, so the passthrough hole can ask for the
    /// band with a zero width and still get the y the bar will be drawn at.
    pub(super) fn long_bar_placement(&self, scale: f32, est_w: f64, mon: Rect) -> (Point, f64) {
        let s = scale.max(0.01) as f64;
        let h = toolbar::H * s;
        let remembered = self
            .opts
            .toolbar_remember_pos
            .map(|(x, y)| (x as f64 * s, y as f64 * s));
        let pos = toolbar::place_toolbar_with_policy(
            self.selection,
            est_w,
            h,
            mon,
            toolbar::ANCHOR_GAP * s,
            self.opts.toolbar_position,
            remembered,
        );
        (pos, h)
    }

    pub(in crate::overlay) fn long_bar_element(
        &self,
        scale: f32,
        cx: &mut Context<Self>,
        mon: Rect,
    ) -> Option<impl IntoElement> {
        if self.phase != Phase::LongCapturing {
            return None;
        }
        let state = self.long.as_ref()?;
        let s = scale.max(0.01) as f64;
        // place_toolbar centers on the selection and clamps into the monitor;
        // the width estimate only affects centering -- the bar sizes to
        // content once laid out.
        let est_w = (state.status.chars().count() as f64 * 13.0 + 4.0 * 88.0 + 72.0) * s;
        let (pos, _) = self.long_bar_placement(scale, est_w, mon);
        let status: SharedString = state.status.clone().into();
        let axis_label: SharedString = match state.axis {
            Axis::Vertical => "↕ 垂直".into(),
            Axis::Horizontal => "↔ 水平".into(),
        };
        let auto_on = state.auto_scroll.enabled();
        let auto_label: SharedString = if auto_on {
            "自动滚动：开".into()
        } else {
            "自动滚动：关".into()
        };

        // Live preview: a downsampled snapshot of the growing canvas, sent from
        // the worker on each progress frame. It is cached as a RenderImage on
        // the session, so drawing costs nothing. Kept small so the capture bar
        // stays unobtrusive; the full image is shown in the preview window on
        // 完成.
        //
        // The thumbnail doubles as the trim editor (the snow-shot scrolling
        // thumbnail widget): the rows outside the selection are dimmed, and two
        // handles drag the top and bottom edges. GPUI does not hand a mouse
        // handler its element's bounds, so the handlers work in thumbnail
        // coordinates obtained from the pointer minus the position the bar was
        // laid out at -- the same placement the element uses. Mouse events report
        // that same logical-pixel space, so no second scale division belongs in
        // the hit tests below; dividing twice lands handles at physical/scale².
        let preview_el: gpui::AnyElement = if let Some((image, pw, ph)) = &state.preview {
            const MAX_W: f32 = 240.0;
            const MAX_H: f32 = 170.0;
            let pw = *pw;
            let ph = *ph;
            let k = (MAX_W / pw.max(1) as f32)
                .min(MAX_H / ph.max(1) as f32)
                .min(1.0);
            let dw = (pw.max(1) as f32 * k).max(1.0);
            let dh = (ph.max(1) as f32 * k).max(1.0);
            // Thumbnail geometry, in the same logical pixels GPUI reports mouse
            // positions in. The bar is placed at `pos` (capture coordinates,
            // divided by the scale factor to get logical pixels) and pads its
            // content by 12px horizontally and 6px vertically.
            const BAR_PAD_X: f32 = 12.0;
            const BAR_PAD_Y: f32 = 6.0;
            let bar_left = pos.x as f32 / scale;
            let thumb_top = pos.y as f32 / scale + BAR_PAD_Y;
            // 横向把缩略图靠左放置，左边缘因此是确定的，命中测试才能用 x。
            // 纵向维持居中，只需要 top。
            let horizontal = state.axis == Axis::Horizontal;
            let thumb_left = bar_left + BAR_PAD_X;
            // stitch 轴纵向是缩略图的高，横向是宽。total_height 在横向已经是
            // 增长长边 L，必须映射到 dw；若映射到 dh（常量屏幕高），[0,L] 会
            // 被压成顶部一条细缝，手柄既画不出也点不中。
            let thumb_extent = if horizontal { dw } else { dh };
            let canvas = state.total_height.max(1) as u32;
            let trim = state.trim;
            let trim_scale = thumb_extent / canvas as f32;
            let near = trim.top as f32 * trim_scale;
            let far = trim.bottom as f32 * trim_scale;
            div()
                .flex()
                .when(!horizontal, |el| el.justify_center())
                .when(horizontal, |el| el.justify_start())
                .w_full()
                .mb(px(6.))
                .child(
                    div()
                        .id("long-thumb")
                        .relative()
                        .rounded_md()
                        .border_1()
                        .border_color(theme::border())
                        .overflow_hidden()
                        .cursor(if state.trim_drag.is_some() {
                            CursorStyle::ClosedHand
                        } else {
                            CursorStyle::Arrow
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                                // event.position is already in GPUI logical pixels,
                                // the same space thumb_left / thumb_top use.
                                let pointer = f32::from(if horizontal {
                                    event.position.x
                                } else {
                                    event.position.y
                                });
                                let along =
                                    pointer - (if horizontal { thumb_left } else { thumb_top });
                                let Some(state) = this.long.as_mut() else {
                                    return;
                                };
                                let canvas = state.total_height.max(1) as u32;
                                let hit = if horizontal {
                                    crate::longtrim::hit_test_x(
                                        along,
                                        thumb_extent,
                                        state.trim,
                                        canvas,
                                    )
                                } else {
                                    crate::longtrim::hit_test(
                                        along,
                                        thumb_extent,
                                        state.trim,
                                        canvas,
                                    )
                                };
                                match hit {
                                    crate::longtrim::TrimHit::None => {}
                                    hit => {
                                        cx.stop_propagation();
                                        state.trim_drag = Some(TrimDrag {
                                            axis: state.axis,
                                            edge: hit,
                                            start_range: state.trim,
                                            start_ptr: pointer,
                                            thumb_extent,
                                        });
                                        // A trim drag and the hover preview want
                                        // the same pointer: cropping wins, so
                                        // the capture resumes while dragging.
                                        state.hover.set_hover(None);
                                        state.hover_image = None;
                                        state.hover_rows = None;
                                        cx.notify();
                                    }
                                }
                            }),
                        )
                        // Hover preview: the pointer picks a band of canvas
                        // rows and the capture pauses while it is rendered at
                        // full resolution. Tracking only while no trim drag is
                        // active keeps one pointer from doing two jobs.
                        .on_mouse_move(cx.listener(
                            move |this, event: &MouseMoveEvent, _window, cx| {
                                let Some(state) = this.long.as_mut() else {
                                    return;
                                };
                                if state.trim_drag.is_some() {
                                    return;
                                }
                                // Logical pixels, matching thumb_top / thumb_left -- no
                                // second scale division or the hover row drifts.
                                let pointer = f32::from(if horizontal {
                                    event.position.x
                                } else {
                                    event.position.y
                                });
                                let canvas = state.total_height.max(1) as u32;
                                // One viewport-tall band, along the stitch axis:
                                // the height of a vertical capture, the width of a
                                // horizontal one.
                                let viewport = match state.axis {
                                    Axis::Vertical => state.h,
                                    Axis::Horizontal => state.w,
                                };
                                let rows = hover_rows_at(
                                    pointer - (if horizontal { thumb_left } else { thumb_top }),
                                    thumb_extent,
                                    canvas,
                                    viewport,
                                );
                                if state.hover.hover() != rows {
                                    state.hover.set_cropping(false);
                                    state.hover.set_hover(rows);
                                    cx.notify();
                                }
                            },
                        ))
                        .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                            if *hovered {
                                return;
                            }
                            let Some(state) = this.long.as_mut() else {
                                return;
                            };
                            state.hover.set_hover(None);
                            state.hover_image = None;
                            state.hover_rows = None;
                            cx.notify();
                        }))
                        .child(img(ImageSource::Render(image.clone())).w(px(dw)).h(px(dh)))
                        // Dim the rows / columns the selection excludes: two
                        // translucent bands on either side of the range, laid
                        // out along the stitch axis.
                        .when(near > 0.5, |el| {
                            let band = div().absolute().bg(theme::base().opacity(0.55));
                            let band = if horizontal {
                                band.left(px(0.)).top(px(0.)).w(px(near)).h(px(dh))
                            } else {
                                band.left(px(0.)).top(px(0.)).w(px(dw)).h(px(near))
                            };
                            el.child(band)
                        })
                        .when(far < thumb_extent - 0.5, |el| {
                            let band = div().absolute().bg(theme::base().opacity(0.55));
                            let band = if horizontal {
                                band.left(px(far))
                                    .top(px(0.))
                                    .w(px((thumb_extent - far).max(0.)))
                                    .h(px(dh))
                            } else {
                                band.left(px(0.))
                                    .top(px(far))
                                    .w(px(dw))
                                    .h(px((thumb_extent - far).max(0.)))
                            };
                            el.child(band)
                        })
                        // The two edges of the kept range, drawn as thin accent
                        // rules so the boundary is visible without a handle
                        // glyph on so small a thumbnail: horizontal rules for a
                        // vertical capture, vertical ones for a horizontal one.
                        .child({
                            let edge = div().absolute().bg(theme::accent());
                            if horizontal {
                                edge.left(px(near)).top(px(0.)).w(px(1.)).h(px(dh))
                            } else {
                                edge.left(px(0.)).top(px(near)).w(px(dw)).h(px(1.))
                            }
                        })
                        .child({
                            let edge = div().absolute().bg(theme::accent());
                            if horizontal {
                                edge.left(px((far - 1.).max(0.)))
                                    .top(px(0.))
                                    .w(px(1.))
                                    .h(px(dh))
                            } else {
                                edge.left(px(0.))
                                    .top(px((far - 1.).max(0.)))
                                    .w(px(dw))
                                    .h(px(1.))
                            }
                        })
                        // Hover band: the canvas interval the pointer picked,
                        // outlined along the same stitch axis on the thumbnail.
                        .when_some(state.hover_rows, |el, (h_top, h_bottom)| {
                            let h_near = h_top as f32 * trim_scale;
                            let h_len = ((h_bottom - h_top) as f32 * trim_scale).max(1.0);
                            let band = div()
                                .absolute()
                                .border_1()
                                .border_color(theme::primary_fg());
                            let band = if horizontal {
                                band.left(px(h_near)).top(px(0.)).w(px(h_len)).h(px(dh))
                            } else {
                                band.left(px(0.)).top(px(h_near)).w(px(dw)).h(px(h_len))
                            };
                            el.child(band)
                        }),
                )
                .into_any_element()
        } else {
            div().into_any_element()
        };

        // Hover preview: the band under the pointer, rendered from the canvas
        // at capture resolution while the capture is held. It sits under the
        // thumbnail rather than over it so neither occludes the other, and it
        // is sized to the same width the thumbnail is capped at.
        let hover_el: gpui::AnyElement = match (&state.hover_image, state.hover_rows) {
            (Some((image, hw, hh)), Some((top, bottom))) => {
                const MAX_W: f32 = 240.0;
                const MAX_H: f32 = 120.0;
                let k = (MAX_W / (*hw).max(1) as f32)
                    .min(MAX_H / (*hh).max(1) as f32)
                    .min(1.0);
                let dw = ((*hw).max(1) as f32 * k).max(1.0);
                let dh = ((*hh).max(1) as f32 * k).max(1.0);
                let label: SharedString = format!("第 {top}–{bottom} 行（采集已暂停）").into();
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(2.))
                    .w_full()
                    .mb(px(6.))
                    .child(
                        div()
                            .relative()
                            .rounded_md()
                            .border_1()
                            .border_color(theme::primary_fg())
                            .overflow_hidden()
                            .child(img(ImageSource::Render(image.clone())).w(px(dw)).h(px(dh))),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(theme::secondary_fg())
                            .child(label),
                    )
                    .into_any_element()
            }
            _ => div().into_any_element(),
        };

        Some(
            div()
                .absolute()
                .left(px(pos.x as f32 / scale))
                .top(px(pos.y as f32 / scale))
                .flex()
                .flex_col()
                .items_center()
                .px(px(12.))
                .py(px(6.))
                .rounded_xl()
                .bg(theme::surface())
                .border_1()
                .border_color(theme::border())
                .shadow(vec![BoxShadow {
                    color: theme::base().opacity(0.12),
                    offset: point(px(0.), px(4.)),
                    blur_radius: px(16.),
                    spread_radius: px(0.),
                    inset: false,
                }])
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(preview_el)
                .child(hover_el)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        // Direction toggle: wide pages are captured left/right.
                        // Toggling resets the session so the two axes never mix.
                        .child(
                            div()
                                .id("long-axis")
                                .px(px(10.))
                                .py(px(5.))
                                .rounded_md()
                                .text_size(px(12.))
                                .text_color(theme::primary_fg())
                                .bg(theme::active_background())
                                .hover(|s| s.bg(theme::elevated_surface()))
                                .cursor(CursorStyle::PointingHand)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _window, cx| {
                                        cx.stop_propagation();
                                        this.switch_long_axis(cx);
                                    }),
                                )
                                .child(axis_label),
                        )
                        // Auto-scroll switch: opt-in, session-only, and
                        // independent of the axis and the buffer. Off is the
                        // manual model exactly as it was.
                        .child(
                            div()
                                .id("long-auto")
                                .px(px(10.))
                                .py(px(5.))
                                .rounded_md()
                                .text_size(px(12.))
                                .text_color(if auto_on {
                                    theme::on_accent()
                                } else {
                                    theme::primary_fg()
                                })
                                .bg(if auto_on {
                                    theme::accent()
                                } else {
                                    theme::active_background()
                                })
                                .hover(|s| s.bg(theme::elevated_surface()))
                                .cursor(CursorStyle::PointingHand)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _window, cx| {
                                        cx.stop_propagation();
                                        this.toggle_auto_scroll(cx);
                                    }),
                                )
                                .child(auto_label),
                        )
                        // Single-step nudge: posts one configured step on
                        // demand, whether auto-scroll is running or not. The
                        // snow-shot `scrollOnce` equivalent, handy to push
                        // past a stall or to step a page by hand.
                        .child(
                            div()
                                .id("long-step")
                                .px(px(10.))
                                .py(px(5.))
                                .rounded_md()
                                .text_size(px(12.))
                                .text_color(theme::primary_fg())
                                .bg(theme::active_background())
                                .hover(|s| s.bg(theme::elevated_surface()))
                                .cursor(CursorStyle::PointingHand)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _window, cx| {
                                        cx.stop_propagation();
                                        this.step_scroll_once(cx);
                                    }),
                                )
                                .child("单步"),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme::primary_fg())
                                .child(status),
                        )
                        .child(
                            div()
                                .id("long-finish")
                                .px(px(10.))
                                .py(px(5.))
                                .rounded_md()
                                .text_size(px(12.))
                                .text_color(theme::on_accent())
                                .bg(theme::accent())
                                .hover(|s| s.bg(theme::accent_hover()))
                                .cursor(CursorStyle::PointingHand)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.finish_long_capture(window, cx);
                                    }),
                                )
                                .child("完成"),
                        )
                        .child(
                            div()
                                .id("long-cancel")
                                .px(px(10.))
                                .py(px(5.))
                                .rounded_md()
                                .text_size(px(12.))
                                .text_color(theme::primary_fg())
                                .bg(theme::active_background())
                                .hover(|s| s.bg(theme::elevated_surface()))
                                .cursor(CursorStyle::PointingHand)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.cancel_long_capture(window, cx);
                                    }),
                                )
                                .child("取消"),
                        ),
                ),
        )
    }
}
