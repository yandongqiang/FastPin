//! 绘制：蚂蚁线、遮罩、选区边框/手柄、放大镜与取色、坐标/取色标签、快捷键提示、马赛克与文字层。从 overlay/mod.rs 原样搬出（A3-O5）。

use super::*;

const MAG_COUNT: u32 = 15;

const MAG_PIXEL: f32 = 10.0;

/// C# RegionCaptureWindow: dash {5,5}, offset = elapsed * -15.
pub const ANTS_DASH: [f32; 2] = [5.0, 5.0];

pub const ANTS_SPEED: f32 = -15.0;

pub fn marching_ants_dash_offset(elapsed_secs: f32) -> f32 {
    elapsed_secs * ANTS_SPEED
}

pub(super) fn coord_label(
    shown: Option<Rect>,
    mouse: Point,
    phase: Phase,
    scale: f32,
) -> impl IntoElement {
    let (text, x, y) = if let Some(r) = shown {
        (
            format!(
                "X: {:.0} Y: {:.0} W: {:.0} H: {:.0}",
                r.x, r.y, r.width, r.height
            ),
            r.x as f32 / scale + 4.0,
            r.y as f32 / scale + 4.0,
        )
    } else if phase == Phase::Selecting {
        (
            format!("X: {:.0} Y: {:.0}", mouse.x, mouse.y),
            mouse.x as f32 / scale + 12.0,
            mouse.y as f32 / scale + 12.0,
        )
    } else {
        return div();
    };
    div()
        .absolute()
        .left(px(x.max(0.0)))
        .top(px(y.max(0.0)))
        .bg(hsla(0., 0., 0., 0.8))
        .text_color(white())
        .text_xs()
        .px(px(4.))
        .py(px(2.))
        .child(text)
}

/// Colour swatch + value next to the magnifier while selecting. `C` copies the
/// value, `F` cycles the format; a transient notice confirms the last action.
pub(super) fn color_picker_label(
    color: Option<crate::colorpicker::Color>,
    format: crate::colorpicker::ColorFormat,
    notice: Option<SharedString>,
    mouse: Point,
    phase: Phase,
    scale: f32,
) -> impl IntoElement {
    if phase != Phase::Selecting || color.is_none() && notice.is_none() {
        return div();
    }
    // Sits just below the coordinate label, to the right of the cursor.
    let x = mouse.x as f32 / scale + 12.0;
    let y = mouse.y as f32 / scale + 30.0;
    let text = match color {
        Some(c) => crate::colorpicker::format_color(c, format),
        None => String::new(),
    };
    let notice = notice.unwrap_or_default();
    let swatch = color
        .map(|c| rgb((u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)))
        .unwrap_or_else(|| hsla(0., 0., 0., 1.).into());
    div()
        .absolute()
        .left(px(x.max(0.0)))
        .top(px(y.max(0.0)))
        .flex()
        .items_center()
        .gap(px(4.0))
        .bg(hsla(0., 0., 0., 0.8))
        .text_color(white())
        .text_xs()
        .px(px(4.))
        .py(px(2.))
        .child(
            div()
                .w(px(10.0))
                .h(px(10.0))
                .bg(swatch)
                .border_1()
                .border_color(white()),
        )
        .child(
            div()
                .child(text)
                .when(!notice.is_empty(), |el| el.child(div().child(notice))),
        )
}

/// 覆盖层底部的一行快捷键提示；长截图阶段换成对应文案。
/// 与信息栏一样是纯 UI，不参与导出图像。
pub(super) fn shortcut_hints_bar(phase: Phase) -> impl IntoElement {
    let text = if phase == Phase::LongCapturing {
        "Enter 完成 · Esc 取消 · 滚动栏切换方向/自动"
    } else {
        "Enter 完成 · Esc 取消 · 右键菜单"
    };
    div()
        .absolute()
        .bottom(px(10.0))
        .left(px(0.0))
        .w_full()
        .flex()
        .justify_center()
        .child(
            div()
                .bg(hsla(0., 0., 0., 0.7))
                .text_color(white())
                .text_xs()
                .px(px(8.0))
                .py(px(4.0))
                .child(text),
        )
}

pub(super) struct OverlayPaint {
    pub(super) shown: Option<Rect>,
    pub(super) mouse: Point,
    pub(super) mag: Option<(Vec<u8>, u32, u32, u32)>,
    pub(super) phase: Phase,
    pub(super) start: Instant,
    pub(super) has_sel: bool,
    pub(super) scale: f32,
    pub(super) marks: Rc<Vec<Element>>,
    pub(super) masks: Vec<Option<Rc<ElementRuns>>>,
    pub(super) dim: Option<Rc<Vec<CoverageRun>>>,
    pub(super) mosaic: Rc<MosaicTiles>,
    pub(super) candidates: Vec<crate::smart_selection::Candidate>,
    pub(super) show_magnifier: bool,
    pub(super) show_guides: bool,
    pub(super) selected: Option<u64>,
}

pub(super) fn paint_overlay(window: &mut Window, bounds: Bounds<Pixels>, paint: OverlayPaint) {
    let OverlayPaint {
        shown,
        mouse,
        mag,
        phase,
        start,
        has_sel,
        scale,
        marks,
        masks,
        dim,
        mosaic,
        candidates,
        show_magnifier,
        show_guides,
        selected,
    } = paint;
    let origin = Point { x: 0.0, y: 0.0 };
    let hole = shown.map(|r| annotate::rect_to_bounds(r, scale));
    for dim in dim_around(bounds, hole) {
        window.paint_quad(fill(dim, hsla(0., 0., 0., 0.2)));
    }
    if let Some(r) = shown {
        let dest = annotate::rect_to_bounds(r, scale);
        let shot = crate::config::get().screenshot;
        let width =
            crate::config::clamped_selection_border_width(shot.selection_border_width) as f32;
        let argb = crate::config::selection_border_argb(&shot.selection_border_color);
        // config uses AARRGGBB, gpui::rgba takes RRGGBBAA.
        let a = (argb >> 24) as u8;
        let rrggbb = ((argb & 0x00FF_FFFF) << 8) | u32::from(a);
        let color = Hsla::from(rgba(rrggbb));
        match shot.selection_border_style {
            crate::config::SelectionBorderStyle::Solid => {
                paint_selection_border(window, dest, color, px(width))
            }
            crate::config::SelectionBorderStyle::Dashed => {
                paint_ants(
                    window,
                    dest,
                    start.elapsed().as_secs_f32(),
                    color,
                    px(width),
                );
            }
        }
        if phase == Phase::Active && has_sel {
            paint_handles(window, dest, scale);
        }
    }
    // Smart selection candidates: draw a subtle outline around the candidate
    // boundaries when in selecting mode and no selection is made yet.
    if phase == Phase::Selecting && shown.is_none() {
        // Candidates are in screen-space pixels (capture-relative). We need to
        // draw them with the same scale as the overlay.
        if let Some(cand) = candidates.first() {
            let bounds = annotate::rect_to_bounds(cand.rect, scale);
            window.paint_quad(outline(bounds, hsla(0., 0.8, 1., 0.8), BorderStyle::Solid));
        }
        // 未选区时的辅助线：一对过光标的半透明细线。鼠标是截图像素坐标，
        // 这里按 scale 换回逻辑像素；一旦按下拖出选区（shown）就不再画。
        if show_guides {
            let mx = mouse.x as f32 / scale;
            let my = mouse.y as f32 / scale;
            let thin = px(1.0 / scale);
            let guide = hsla(0., 0., 1., 0.35);
            window.paint_quad(fill(
                Bounds {
                    origin: point(bounds.origin.x, px(my)),
                    size: size(bounds.size.width, thin),
                },
                guide,
            ));
            window.paint_quad(fill(
                Bounds {
                    origin: point(px(mx), bounds.origin.y),
                    size: size(thin, bounds.size.height),
                },
                guide,
            ));
        }
    }
    // Annotations are clipped to the selection: the export composites onto a buffer
    // that IS the crop, so anything outside it never reaches the saved image. Without
    // the same clip here the overlay would promise strokes the file does not have.
    match shown {
        Some(r) => {
            let mask = ContentMask {
                bounds: annotate::rect_to_bounds(r, scale),
            };
            window.with_content_mask(Some(mask), |window| {
                if let Some(runs) = &dim {
                    annotate::paint_spotlight(window, runs, origin, scale);
                }
                annotate::paint_marks(window, &marks, &masks, &mosaic, origin, scale, selected);
            });
        }
        None => {
            if let Some(runs) = &dim {
                annotate::paint_spotlight(window, runs, origin, scale);
            }
            annotate::paint_marks(window, &marks, &masks, &mosaic, origin, scale, selected);
        }
    }
    if phase == Phase::Selecting && show_magnifier {
        if let Some(pixels) = mag {
            paint_magnifier(window, bounds, mouse, pixels, scale);
        }
    }
}

fn dim_around(full: Bounds<Pixels>, hole: Option<Bounds<Pixels>>) -> Vec<Bounds<Pixels>> {
    let Some(hole) = hole else {
        return vec![full];
    };
    let mut out = Vec::new();
    if hole.origin.y > full.origin.y {
        out.push(Bounds {
            origin: full.origin,
            size: size(full.size.width, hole.origin.y - full.origin.y),
        });
    }
    let hole_bottom = hole.origin.y + hole.size.height;
    let full_bottom = full.origin.y + full.size.height;
    if hole_bottom < full_bottom {
        out.push(Bounds {
            origin: point(full.origin.x, hole_bottom),
            size: size(full.size.width, full_bottom - hole_bottom),
        });
    }
    if hole.origin.x > full.origin.x {
        out.push(Bounds {
            origin: point(full.origin.x, hole.origin.y),
            size: size(hole.origin.x - full.origin.x, hole.size.height),
        });
    }
    let hole_right = hole.origin.x + hole.size.width;
    let full_right = full.origin.x + full.size.width;
    if hole_right < full_right {
        out.push(Bounds {
            origin: point(hole_right, hole.origin.y),
            size: size(full_right - hole_right, hole.size.height),
        });
    }
    out
}

fn ants_dash_array(elapsed: f32) -> Vec<Pixels> {
    let offset = marching_ants_dash_offset(elapsed);
    let period = ANTS_DASH[0] + ANTS_DASH[1];
    let o = ((-offset) % period + period) % period;
    if o < 0.05 {
        vec![px(ANTS_DASH[0]), px(ANTS_DASH[1])]
    } else {
        vec![px(0.01), px(o), px(ANTS_DASH[0]), px(ANTS_DASH[1])]
    }
}

/// 运动虚线边框。线宽与颜色来自设置；虚线相位仍按 marching ants 动画推进。
fn paint_ants(window: &mut Window, dest: Bounds<Pixels>, elapsed: f32, color: Hsla, width: Pixels) {
    let mut path = PathBuilder::stroke(width).dash_array(&ants_dash_array(elapsed));
    let origin = dest.origin;
    let tr = point(dest.origin.x + dest.size.width, dest.origin.y);
    let br = point(
        dest.origin.x + dest.size.width,
        dest.origin.y + dest.size.height,
    );
    let bl = point(dest.origin.x, dest.origin.y + dest.size.height);
    path.move_to(origin);
    path.line_to(tr);
    path.line_to(br);
    path.line_to(bl);
    path.close();
    if let Ok(p) = path.build() {
        window.paint_path(p, color);
    }
}

/// 实线边框：四条向选区外侧扩展的描边，宽度可配（1~10 逻辑像素）。
fn paint_selection_border(window: &mut Window, dest: Bounds<Pixels>, color: Hsla, width: Pixels) {
    let w = width.max(px(1.));
    let left = dest.origin.x - w;
    let top = dest.origin.y - w;
    let right = dest.origin.x + dest.size.width;
    let bottom = dest.origin.y + dest.size.height;
    for rect in [
        Bounds {
            origin: point(left, top),
            size: size(dest.size.width + w * 2., w),
        },
        Bounds {
            origin: point(left, bottom),
            size: size(dest.size.width + w * 2., w),
        },
        Bounds {
            origin: point(left, top),
            size: size(w, dest.size.height + w * 2.),
        },
        Bounds {
            origin: point(right, top),
            size: size(w, dest.size.height + w * 2.),
        },
    ] {
        window.paint_quad(fill(rect, color));
    }
}

fn paint_handles(window: &mut Window, dest: Bounds<Pixels>, scale: f32) {
    let half = px(3.0 / scale);
    let pts = [
        dest.origin,
        point(dest.origin.x + dest.size.width, dest.origin.y),
        point(dest.origin.x, dest.origin.y + dest.size.height),
        point(
            dest.origin.x + dest.size.width,
            dest.origin.y + dest.size.height,
        ),
        point(dest.origin.x + dest.size.width / 2., dest.origin.y),
        point(
            dest.origin.x + dest.size.width / 2.,
            dest.origin.y + dest.size.height,
        ),
        point(dest.origin.x, dest.origin.y + dest.size.height / 2.),
        point(
            dest.origin.x + dest.size.width,
            dest.origin.y + dest.size.height / 2.,
        ),
    ];
    for p in pts {
        window.paint_quad(fill(
            Bounds {
                origin: point(p.x - half, p.y - half),
                size: size(half * 2., half * 2.),
            },
            white(),
        ));
    }
}

fn paint_magnifier(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    mouse: Point,
    pixels: (Vec<u8>, u32, u32, u32),
    scale: f32,
) {
    let (px_buf, mw, mh, stride) = pixels;
    let mag = MAG_COUNT as f32 * MAG_PIXEL / scale;
    let mut dest_x = mouse.x as f32 / scale + 10.0 / scale;
    let mut dest_y = mouse.y as f32 / scale + 10.0 / scale;
    let right = f32::from(bounds.origin.x) + f32::from(bounds.size.width);
    let bottom = f32::from(bounds.origin.y) + f32::from(bounds.size.height);
    if dest_x + mag > right {
        dest_x = mouse.x as f32 / scale - 10.0 / scale - mag;
    }
    if dest_y + mag > bottom {
        dest_y = mouse.y as f32 / scale - 10.0 / scale - mag;
    }
    dest_x = dest_x.max(0.0);
    dest_y = dest_y.max(0.0);
    let cell = MAG_PIXEL / scale;
    // ponytail: 15x15 = 225 quads per frame, batched by the renderer. Upgrade to a
    // single sampled texture only if the overlay frame budget actually shows it.
    for y in 0..mh {
        for x in 0..mw {
            let i = (y * stride + x * 4) as usize;
            if i + 2 >= px_buf.len() {
                continue;
            }
            let b = px_buf[i] as u32;
            let g = px_buf[i + 1] as u32;
            let r = px_buf[i + 2] as u32;
            let color = rgb((r << 16) | (g << 8) | b);
            let origin = point(px(dest_x + x as f32 * cell), px(dest_y + y as f32 * cell));
            window.paint_quad(fill(
                Bounds {
                    origin,
                    size: size(px(cell), px(cell)),
                },
                color,
            ));
        }
    }
    window.paint_quad(outline(
        Bounds {
            origin: point(px(dest_x), px(dest_y)),
            size: size(px(mag), px(mag)),
        },
        white(),
        BorderStyle::Solid,
    ));
}

impl OverlayView {
    /// Pixelated tiles plus the ids of the elements that produced them; an element
    /// missing from that list still needs a placeholder drawn for it.
    pub(super) fn mosaic_tiles(&self, marks: &[Element], cx: &mut App) -> Rc<MosaicTiles> {
        let Some(cap) = self.cap.as_ref() else {
            return Rc::new(MosaicTiles::default());
        };
        annotate::mosaic_tiles(
            &self.mosaic_cache,
            marks,
            (cap.width, cap.height),
            |x, y, w, h| {
                cx.with_gpu_context(|_d, ctx| crop_sdr_bgra(cap, ctx, x, y, w, h))?
                    .ok()
            },
        )
    }

    pub(super) fn refresh_magnifier_gpu(&mut self, cx: &mut App) {
        let Some(cap) = self.cap.as_ref() else {
            self.mag = None;
            return;
        };
        let half = (MAG_COUNT / 2) as i32;
        let x = (self.mouse.x.floor() as i32 - half).clamp(0, i32::MAX) as u32;
        let y = (self.mouse.y.floor() as i32 - half).clamp(0, i32::MAX) as u32;
        // 严格越界检查要求请求区域完整落在纹理内：原点钳制之后还要钳制宽高，
        // 否则极小画面（< MAG_COUNT）会让放大镜和取色一起静默失效。
        let w = MAG_COUNT.min(cap.width.saturating_sub(x));
        let h = MAG_COUNT.min(cap.height.saturating_sub(y));
        if w == 0 || h == 0 {
            self.mag = None;
            self.mag_origin = None;
            self.picked_color = None;
            return;
        }
        // A staging texture + CopySubresourceRegion + Map is a GPU sync; skip it
        // when the cursor has not moved to a new source pixel since the last
        // readback (high-polling mice fire hundreds of moves per painted frame).
        if self.mag_origin == Some((x, y, w, h)) && self.mag.is_some() {
            return;
        }
        self.mag = cx
            .with_gpu_context(|_device, ctx| crate::capture::crop_sdr_bgra(cap, ctx, x, y, w, h))
            .and_then(|r| r.ok());
        self.mag_origin = if self.mag.is_some() {
            Some((x, y, w, h))
        } else {
            None
        };
        // 放大镜以光标为中心；不足 MAG_COUNT 时以实际缓冲中心取色。
        self.picked_color = self.mag.as_ref().and_then(|(buf, bw, bh, stride)| {
            let cx = *bw / 2;
            let cy = *bh / 2;
            crate::colorpicker::Color::from_bgra(buf, cx, cy, *bw, *bh, *stride)
        });
    }

    /// `C`: copy the colour under the cursor in the current format. Mirrors
    /// snow-shot's `copyColorToClipboard` — it flushes the picker first so the
    /// text always matches the pixel currently under the crosshair.
    pub(super) fn copy_picked_color(
        &mut self,
        _: &CopyPickedColor,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Never steal keys from a text draft — the IME already got this `c`.
        if self.text_edit.is_some() {
            return;
        }
        self.refresh_magnifier_gpu(cx);
        let Some(color) = self.picked_color else {
            return;
        };
        let text = crate::colorpicker::format_color(color, self.color_format);
        match crate::codec::set_clipboard_text(&text) {
            Ok(()) => {
                self.last_color_notice = Some(format!("已复制颜色 {text}").into());
            }
            Err(_) => {
                self.last_color_notice = Some("复制颜色失败".into());
            }
        }
        cx.notify();
    }

    /// `F`: cycle Hex → HexWithoutHash → Rgb → Hsl, matching snow-shot's
    /// `ScreenshotColorPickerWindow::cycleColorFormat`.
    pub(super) fn cycle_picked_color_format(
        &mut self,
        _: &CycleColorFormat,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.text_edit.is_some() {
            return;
        }
        self.color_format = self.color_format.next();
        if let Some(color) = self.picked_color {
            self.last_color_notice = Some(
                format!(
                    "颜色格式 {}",
                    crate::colorpicker::format_color(color, self.color_format)
                )
                .into(),
            );
        }
        cx.notify();
    }

    /// Text annotations live in the element tree, not the canvas, so the paint-time
    /// content mask does not reach them. Same clip, done with a container: positioned
    /// on the selection, children placed relative to it, overflow hidden.
    pub(super) fn text_layer(&self, scale: f32, marks: &[Element]) -> Option<impl IntoElement> {
        if !self.has_sel {
            return None;
        }
        let sel = self.selection;
        let s = scale as f64;
        // `marks` is `editor.visible()` (committed elements + the held draft),
        // cloned once in `render` and shared with the canvas paint. Both layers
        // filter by shape, so the draft is already folded into that one clone:
        // no second clone and no temporary Vec, even while a badge is held.
        let frame = Rect::new(sel.x / s, sel.y / s, sel.width / s, sel.height / s);
        let offset = Point { x: sel.x, y: sel.y };
        // Badge and text layers position themselves with absolute window-local
        // coordinates, so their container must be an absolute full-window box.
        // A plain flow div sits below the full-size canvas and pushes every
        // bubble and caret off-screen -- which is why badges looked as though
        // they were never drawn even though the element was in the document.
        // Anchor the origin explicitly: GPUI/taffy positions an inset-auto
        // abspos box at its static flow slot (or the flex start, depending on
        // the container), neither of which is guaranteed to be (0,0). Pinning
        // left/top=0 makes the full-window box unambiguous on the real tree.
        Some(
            div()
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .size_full()
                .children([
                    annotate::badge_layer(frame, offset, scale, marks).into_any_element(),
                    annotate::text_layer(TextLayer {
                        frame,
                        offset,
                        scale,
                        elements: marks,
                        draft: self.text_edit.as_ref(),
                    })
                    .into_any_element(),
                ]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dash phase must stay in [0, period) for every elapsed value, including
    /// large ones: `offset` is negative and grows without bound, so a single `%`
    /// would hand a negative leading gap to PathBuilder.
    #[test]
    fn ants_dash_phase_is_never_negative() {
        for ms in 0..2000 {
            let arr = ants_dash_array(ms as f32 / 100.0);
            for p in &arr {
                assert!(f32::from(*p) >= 0.0, "elapsed={ms} produced {arr:?}");
            }
        }
    }

    #[test]
    fn ants_dash_wraps_at_one_period() {
        let period = ANTS_DASH[0] + ANTS_DASH[1];
        // phase 0 => plain {5,5}, no leading gap.
        assert_eq!(ants_dash_array(0.0).len(), 2);
        // one full period later the pattern is back to phase 0.
        let one_period = period / ANTS_SPEED.abs();
        assert_eq!(ants_dash_array(one_period).len(), 2);
        // mid-period inserts a leading gap equal to the phase.
        let mid = ants_dash_array(0.2);
        assert_eq!(mid.len(), 4);
        assert!((f32::from(mid[1]) - 3.0).abs() < 1e-3, "{mid:?}");
    }
}
