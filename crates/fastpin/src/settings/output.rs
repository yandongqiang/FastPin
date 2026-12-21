//! 输出页：保存目录、水印、导出格式/质量、拼图与 PDF 默认值（数字框解析、中文标签、下拉写回）、切图/拼图入口及页面渲染。从 settings/mod.rs 原样搬出（S5）。

use super::*;

/// Output page state: watermark / file-name / collage / PDF text inputs.
pub(super) struct OutputState {
    pub(super) wm_text: Entity<TextInput>,
    /// Export file-name template. Persists as typed; a blank field falls back
    /// to `config::DEFAULT_FILENAME_TEMPLATE` when a file is actually named.
    pub(super) export_name: Entity<TextInput>,
    // 输出页的拼图 / PDF 默认设置。数字框解析失败时保留上次有效值。
    pub(super) collage_spacing: Entity<TextInput>,
    pub(super) collage_border: Entity<TextInput>,
    pub(super) collage_rows: Entity<TextInput>,
    pub(super) collage_columns: Entity<TextInput>,
    pub(super) collage_bg: Entity<TextInput>,
    pub(super) pdf_spacing: Entity<TextInput>,
    pub(super) pdf_width: Entity<TextInput>,
    pub(super) pdf_height: Entity<TextInput>,
    pub(super) pdf_margin_top: Entity<TextInput>,
    pub(super) pdf_margin_bottom: Entity<TextInput>,
    pub(super) pdf_margin_left: Entity<TextInput>,
    pub(super) pdf_margin_right: Entity<TextInput>,
    pub(super) pdf_quality: Entity<TextInput>,
}

impl OutputState {
    pub(super) fn new(
        settings: &Settings,
        cx: &mut Context<SettingsView>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let wm_text = cx.new(|cx| {
            TextInput::new(
                cx,
                settings.screenshot.watermark.text.clone(),
                "水印文字，留空则不显示文字",
                false,
            )
        });

        let export_name = cx.new(|cx| {
            TextInput::new(
                cx,
                settings.screenshot.export.filename_template.clone(),
                crate::config::DEFAULT_FILENAME_TEMPLATE,
                false,
            )
        });

        // 拼图默认设置。间距 / 边框 0..100，行数 / 列数 1..10，颜色 #RRGGBB(AA)。
        let collage = &settings.screenshot.collage;
        let collage_spacing = SettingsView::number_field(
            cx,
            subscriptions,
            collage.spacing.to_string(),
            "0",
            |s, raw| {
                let Some(v) = parse_u32_clamped(raw, 0, 100) else {
                    return false;
                };
                let slot = &mut s.screenshot.collage.spacing;
                if *slot != v {
                    *slot = v;
                    true
                } else {
                    false
                }
            },
        );
        let collage_border = SettingsView::number_field(
            cx,
            subscriptions,
            collage.border.to_string(),
            "0",
            |s, raw| {
                let Some(v) = parse_u32_clamped(raw, 0, 100) else {
                    return false;
                };
                let slot = &mut s.screenshot.collage.border;
                if *slot != v {
                    *slot = v;
                    true
                } else {
                    false
                }
            },
        );
        let collage_rows = SettingsView::number_field(
            cx,
            subscriptions,
            collage.rows.to_string(),
            "1",
            |s, raw| {
                let Some(v) = parse_u32_clamped(raw, 1, 10) else {
                    return false;
                };
                let slot = &mut s.screenshot.collage.rows;
                if *slot != v {
                    *slot = v;
                    true
                } else {
                    false
                }
            },
        );
        let collage_columns = SettingsView::number_field(
            cx,
            subscriptions,
            collage.columns.to_string(),
            "1",
            |s, raw| {
                let Some(v) = parse_u32_clamped(raw, 1, 10) else {
                    return false;
                };
                let slot = &mut s.screenshot.collage.columns;
                if *slot != v {
                    *slot = v;
                    true
                } else {
                    false
                }
            },
        );
        let collage_bg = SettingsView::number_field(
            cx,
            subscriptions,
            rgba_hex(collage.background_rgba),
            "#FFFFFFFF",
            |s, raw| {
                let Some(v) = parse_rgba(raw) else {
                    return false;
                };
                if s.screenshot.collage.background_rgba != v {
                    s.screenshot.collage.background_rgba = v;
                    true
                } else {
                    false
                }
            },
        );

        // PDF 默认设置。间距 / 边距不小于 0，自定义宽高大于 0，质量 1..100。
        let pdf = &settings.screenshot.pdf;
        let pdf_spacing = SettingsView::number_field(
            cx,
            subscriptions,
            pdf.spacing_mm.to_string(),
            "5",
            |s, raw| {
                let Some(v) = parse_f32_clamped(raw, 0.0, 1000.0) else {
                    return false;
                };
                let slot = &mut s.screenshot.pdf.spacing_mm;
                if (*slot - v).abs() > f32::EPSILON {
                    *slot = v;
                    true
                } else {
                    false
                }
            },
        );
        let pdf_width = SettingsView::number_field(
            cx,
            subscriptions,
            pdf.custom_width_mm.to_string(),
            "210",
            |s, raw| {
                let Some(v) = parse_f32_clamped(raw, 1.0, 10_000.0) else {
                    return false;
                };
                let slot = &mut s.screenshot.pdf.custom_width_mm;
                if (*slot - v).abs() > f32::EPSILON {
                    *slot = v;
                    true
                } else {
                    false
                }
            },
        );
        let pdf_height = SettingsView::number_field(
            cx,
            subscriptions,
            pdf.custom_height_mm.to_string(),
            "297",
            |s, raw| {
                let Some(v) = parse_f32_clamped(raw, 1.0, 10_000.0) else {
                    return false;
                };
                let slot = &mut s.screenshot.pdf.custom_height_mm;
                if (*slot - v).abs() > f32::EPSILON {
                    *slot = v;
                    true
                } else {
                    false
                }
            },
        );
        let pdf_margin_top = SettingsView::number_field(
            cx,
            subscriptions,
            pdf.margin_top_mm.to_string(),
            "10",
            |s, raw| {
                let Some(v) = parse_f32_clamped(raw, 0.0, 1000.0) else {
                    return false;
                };
                let slot = &mut s.screenshot.pdf.margin_top_mm;
                if (*slot - v).abs() > f32::EPSILON {
                    *slot = v;
                    true
                } else {
                    false
                }
            },
        );
        let pdf_margin_bottom = SettingsView::number_field(
            cx,
            subscriptions,
            pdf.margin_bottom_mm.to_string(),
            "10",
            |s, raw| {
                let Some(v) = parse_f32_clamped(raw, 0.0, 1000.0) else {
                    return false;
                };
                let slot = &mut s.screenshot.pdf.margin_bottom_mm;
                if (*slot - v).abs() > f32::EPSILON {
                    *slot = v;
                    true
                } else {
                    false
                }
            },
        );
        let pdf_margin_left = SettingsView::number_field(
            cx,
            subscriptions,
            pdf.margin_left_mm.to_string(),
            "10",
            |s, raw| {
                let Some(v) = parse_f32_clamped(raw, 0.0, 1000.0) else {
                    return false;
                };
                let slot = &mut s.screenshot.pdf.margin_left_mm;
                if (*slot - v).abs() > f32::EPSILON {
                    *slot = v;
                    true
                } else {
                    false
                }
            },
        );
        let pdf_margin_right = SettingsView::number_field(
            cx,
            subscriptions,
            pdf.margin_right_mm.to_string(),
            "10",
            |s, raw| {
                let Some(v) = parse_f32_clamped(raw, 0.0, 1000.0) else {
                    return false;
                };
                let slot = &mut s.screenshot.pdf.margin_right_mm;
                if (*slot - v).abs() > f32::EPSILON {
                    *slot = v;
                    true
                } else {
                    false
                }
            },
        );
        let pdf_quality = SettingsView::number_field(
            cx,
            subscriptions,
            pdf.image_quality.to_string(),
            "90",
            |s, raw| {
                let Some(v) = parse_u32_clamped(raw, 1, 100) else {
                    return false;
                };
                let v = v as u8;
                let slot = &mut s.screenshot.pdf.image_quality;
                if *slot != v {
                    *slot = v;
                    true
                } else {
                    false
                }
            },
        );

        // The watermark text persists as typed; an empty field disables the
        // text layer without touching the timestamp/image layers.
        subscriptions.push(cx.observe(&wm_text, |this, input, cx| {
            let value = input.read(cx).text().to_string();
            if this.settings.screenshot.watermark.text != value {
                this.settings.screenshot.watermark.text = value;
                this.persist(cx);
            }
        }));

        // The name template persists verbatim, blank included: `expand_name`
        // substitutes the default at naming time, so clearing the field
        // restores the shipped name instead of writing a nameless file.
        subscriptions.push(cx.observe(&export_name, |this, input, cx| {
            let value = input.read(cx).text().to_string();
            if this.settings.screenshot.export.filename_template != value {
                this.settings.screenshot.export.filename_template = value;
                this.persist(cx);
            }
        }));

        Self {
            wm_text,
            export_name,
            collage_spacing,
            collage_border,
            collage_rows,
            collage_columns,
            collage_bg,
            pdf_spacing,
            pdf_width,
            pdf_height,
            pdf_margin_top,
            pdf_margin_bottom,
            pdf_margin_left,
            pdf_margin_right,
            pdf_quality,
        }
    }
}

/// (label, position key) presets for the watermark 9-grid.
const WM_POSITIONS: [(&str, &str); 9] = [
    ("左上", "topLeft"),
    ("上中", "topCenter"),
    ("右上", "topRight"),
    ("左中", "middleLeft"),
    ("居中", "center"),
    ("右中", "middleRight"),
    ("左下", "bottomLeft"),
    ("下中", "bottomCenter"),
    ("右下", "bottomRight"),
];

const WM_OPACITIES: [(&str, u8); 5] = [
    ("10%", 10),
    ("25%", 25),
    ("50%", 50),
    ("75%", 75),
    ("100%", 100),
];

const WM_SCALES: [(&str, f32); 4] = [
    ("小 0.5x", 0.5),
    ("中 1x", 1.0),
    ("大 2x", 2.0),
    ("特大 3x", 3.0),
];

/// (label, value) presets for the JPG/WebP quality dropdown. PNG ignores it.
const EXPORT_QUALITIES: [(&str, u8); 5] = [
    ("60%（最低预设）", 60),
    ("75%", 75),
    ("85%", 85),
    ("90%（推荐）", 90),
    ("100%（最大）", 100),
];

// ---- 拼图 / PDF 默认值：解析与中文标签 -------------------------------------
// 数字框沿用「解析失败保留上次有效值」的规则，避免把用户正在输入的半截
// 数字直接写回配置文件；范围与 collage.rs 的校验保持一致。

pub(super) fn parse_u32_clamped(raw: &str, min: u32, max: u32) -> Option<u32> {
    raw.trim().parse::<u32>().ok().map(|v| v.clamp(min, max))
}

fn parse_f32_clamped(raw: &str, min: f32, max: f32) -> Option<f32> {
    raw.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(min, max))
}

/// `#RRGGBB` / `#RRGGBBAA`（不带 # 亦可）转成配置里的 RGBA。
fn parse_rgba(raw: &str) -> Option<[u8; 4]> {
    let s = raw.trim().trim_start_matches('#');
    if !s.is_ascii() || (s.len() != 6 && s.len() != 8) {
        return None;
    }
    let channel = |range: std::ops::Range<usize>| u8::from_str_radix(&s[range], 16).ok();
    let r = channel(0..2)?;
    let g = channel(2..4)?;
    let b = channel(4..6)?;
    let a = if s.len() == 8 { channel(6..8)? } else { 255 };
    Some([r, g, b, a])
}

pub(super) fn rgba_hex(rgba: [u8; 4]) -> String {
    let [r, g, b, a] = rgba;
    format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
}

fn collage_direction_label(d: crate::config::Direction) -> &'static str {
    match d {
        crate::config::Direction::Vertical => "垂直",
        crate::config::Direction::Horizontal => "水平",
        crate::config::Direction::Custom => "网格",
    }
}

fn collage_sizing_label(v: crate::config::Sizing) -> &'static str {
    match v {
        crate::config::Sizing::Original => "原始",
        crate::config::Sizing::Uniform => "统一",
    }
}

fn pdf_stitching_label(v: crate::config::StitchingMethod) -> &'static str {
    match v {
        crate::config::StitchingMethod::PageBased => "按页拼接",
        crate::config::StitchingMethod::TemplateBased => "按模板拼版",
    }
}

fn pdf_template_label(v: crate::config::TemplateType) -> &'static str {
    match v {
        crate::config::TemplateType::TwoImages => "2 张",
        crate::config::TemplateType::ThreeImages => "3 张",
        crate::config::TemplateType::FourImages => "4 张",
        crate::config::TemplateType::SixImages => "6 张",
        crate::config::TemplateType::NineImages => "9 张",
    }
}

fn pdf_export_mode_label(v: crate::config::ExportMode) -> &'static str {
    match v {
        crate::config::ExportMode::Combined => "合并为一个 PDF",
        crate::config::ExportMode::PerPage => "每页单独导出",
    }
}

fn pdf_paper_label(v: crate::config::PaperSize) -> &'static str {
    match v {
        crate::config::PaperSize::A3 => "A3",
        crate::config::PaperSize::A4 => "A4",
        crate::config::PaperSize::A5 => "A5",
        crate::config::PaperSize::B5 => "B5",
        crate::config::PaperSize::Letter => "Letter",
        crate::config::PaperSize::Legal => "Legal",
        crate::config::PaperSize::Custom => "自定义",
        crate::config::PaperSize::ImageSize => "图片尺寸",
    }
}

fn pdf_orientation_label(v: crate::config::Orientation) -> &'static str {
    match v {
        crate::config::Orientation::Portrait => "纵向",
        crate::config::Orientation::Landscape => "横向",
    }
}

impl SettingsView {
    fn set_water_position(&mut self, key: &str, cx: &mut Context<Self>) {
        let wm = &mut self.settings.screenshot.watermark;
        self.open_select = None;
        if wm.position != key {
            wm.position = key.to_string();
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn set_water_opacity(&mut self, value: u8, cx: &mut Context<Self>) {
        let wm = &mut self.settings.screenshot.watermark;
        self.open_select = None;
        if wm.opacity != value {
            wm.opacity = value;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn set_water_scale(&mut self, value: f32, cx: &mut Context<Self>) {
        let wm = &mut self.settings.screenshot.watermark;
        self.open_select = None;
        if (wm.scale - value).abs() > f32::EPSILON {
            wm.scale = value;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn set_export_format(&mut self, format: crate::config::ImageFormat, cx: &mut Context<Self>) {
        let export = &mut self.settings.screenshot.export;
        self.open_select = None;
        if export.format != format {
            export.format = format;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn set_export_quality(&mut self, quality: u8, cx: &mut Context<Self>) {
        let export = &mut self.settings.screenshot.export;
        self.open_select = None;
        if export.quality != quality {
            export.quality = quality;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    // ---- 输出页：拼图 / PDF 默认设置的下拉写回 ------------------------------

    fn set_collage_direction(&mut self, v: crate::config::Direction, cx: &mut Context<Self>) {
        self.open_select = None;
        let slot = &mut self.settings.screenshot.collage.direction;
        if *slot != v {
            *slot = v;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn set_collage_sizing(&mut self, v: crate::config::Sizing, cx: &mut Context<Self>) {
        self.open_select = None;
        let slot = &mut self.settings.screenshot.collage.sizing;
        if *slot != v {
            *slot = v;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn set_pdf_stitching(&mut self, v: crate::config::StitchingMethod, cx: &mut Context<Self>) {
        self.open_select = None;
        let slot = &mut self.settings.screenshot.pdf.stitching_method;
        if *slot != v {
            *slot = v;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn set_pdf_template(&mut self, v: crate::config::TemplateType, cx: &mut Context<Self>) {
        self.open_select = None;
        let slot = &mut self.settings.screenshot.pdf.template_type;
        if *slot != v {
            *slot = v;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn set_pdf_export_mode(&mut self, v: crate::config::ExportMode, cx: &mut Context<Self>) {
        self.open_select = None;
        let slot = &mut self.settings.screenshot.pdf.export_mode;
        if *slot != v {
            *slot = v;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn set_pdf_paper(&mut self, v: crate::config::PaperSize, cx: &mut Context<Self>) {
        self.open_select = None;
        let slot = &mut self.settings.screenshot.pdf.paper_size;
        if *slot != v {
            *slot = v;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn set_pdf_orientation(&mut self, v: crate::config::Orientation, cx: &mut Context<Self>) {
        self.open_select = None;
        let slot = &mut self.settings.screenshot.pdf.orientation;
        if *slot != v {
            *slot = v;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn toggle_export_auto_save(&mut self, cx: &mut Context<Self>) {
        let export = &mut self.settings.screenshot.export;
        export.auto_save = !export.auto_save;
        self.persist(cx);
    }

    fn toggle_export_auto_copy(&mut self, cx: &mut Context<Self>) {
        let export = &mut self.settings.screenshot.export;
        export.auto_copy = !export.auto_copy;
        self.persist(cx);
    }

    fn open_image_split(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        crate::imagesplit_window::show_split_window(cx);
    }

    fn open_collage(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        crate::collage_window::show_collage_window(cx);
    }

    fn toggle_water_timestamp(&mut self, cx: &mut Context<Self>) {
        let wm = &mut self.settings.screenshot.watermark;
        wm.timestamp = !wm.timestamp;
        self.persist(cx);
    }

    fn toggle_water_tiled(&mut self, cx: &mut Context<Self>) {
        let wm = &mut self.settings.screenshot.watermark;
        wm.tiled = !wm.tiled;
        self.persist(cx);
    }

    fn clear_water_image(&mut self, cx: &mut Context<Self>) {
        let wm = &mut self.settings.screenshot.watermark;
        if wm.image_path.is_some() {
            wm.image_path = None;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn choose_water_image(&mut self, cx: &mut Context<Self>) {
        let start = self
            .settings
            .screenshot
            .watermark
            .image_path
            .clone()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        match system::pick_image(&start) {
            Ok(None) => {}
            Ok(Some(path)) => {
                self.settings.screenshot.watermark.image_path = Some(path);
                self.persist(cx);
            }
            Err(e) => {
                // 同上：补中文上下文，取消是 Ok(None)，不会进入这里。
                self.fail(format!("选择图片失败：{e}，请重试"));
                cx.notify();
            }
        }
    }

    fn choose_save_dir(&mut self, cx: &mut Context<Self>) {
        let current = crate::config::screenshot_dir().unwrap_or_default();
        match system::pick_folder(&current) {
            // Cancel is not a failure, so it leaves the status line alone.
            Ok(None) => {}
            Ok(Some(dir)) => {
                self.settings.screenshot.save_dir = Some(dir);
                self.persist(cx);
            }
            Err(e) => {
                self.fail(format!("{e}"));
                cx.notify();
            }
        }
    }

    /// 输出页的「拼图默认设置」分组：保存后对新打开的拼图窗口生效。
    fn collage_controls(&self, cx: &mut Context<Self>) -> gpui::Div {
        let c = &self.settings.screenshot.collage;
        let directions = [
            (crate::config::Direction::Vertical, "垂直"),
            (crate::config::Direction::Horizontal, "水平"),
            (crate::config::Direction::Custom, "网格"),
        ];
        let direction_rows = directions
            .into_iter()
            .map(|(v, label)| {
                widgets::select_option(
                    SharedString::from(format!("collage-dir-{v:?}")),
                    label,
                    c.direction == v,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_collage_direction(v, cx)),
                )
            })
            .collect();
        let direction = self.select_row(
            cx,
            SelectId::CollageDirection,
            "拼图方向",
            "多张图片的排列方向：垂直、水平或网格。",
            collage_direction_label(c.direction).into(),
            direction_rows,
        );

        let sizings = [
            (crate::config::Sizing::Original, "原始"),
            (crate::config::Sizing::Uniform, "统一"),
        ];
        let sizing_rows = sizings
            .into_iter()
            .map(|(v, label)| {
                widgets::select_option(
                    SharedString::from(format!("collage-sizing-{v:?}")),
                    label,
                    c.sizing == v,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_collage_sizing(v, cx)),
                )
            })
            .collect();
        let sizing = self.select_row(
            cx,
            SelectId::CollageSizing,
            "尺寸模式",
            "图片按原始尺寸排布，或统一缩放到相同尺寸。",
            collage_sizing_label(c.sizing).into(),
            sizing_rows,
        );

        // 背景色：输入框（#RRGGBB / #RRGGBBAA）+ 常用预设。
        let swatches = [
            ("#FFFFFFFF", "白"),
            ("#000000FF", "黑"),
            ("#FF0000FF", "红"),
            ("#87CEEBFF", "天蓝"),
        ]
        .into_iter()
        .map(|(hex, _label)| {
            let [r, g, b, _] = parse_rgba(hex).unwrap_or([255; 4]);
            let rgb = gpui::rgb(((r as u32) << 16) | ((g as u32) << 8) | (b as u32));
            div()
                .id(SharedString::from(format!("collage-bg-{hex}")))
                .flex_none()
                .w(px(18.))
                .h(px(18.))
                .rounded(theme::radius_full())
                .bg(rgb)
                .border_1()
                .border_color(theme::border())
                .cursor(CursorStyle::PointingHand)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        let Some(rgba) = parse_rgba(hex) else {
                            return;
                        };
                        if this.settings.screenshot.collage.background_rgba == rgba {
                            return;
                        }
                        this.settings.screenshot.collage.background_rgba = rgba;
                        this.output
                            .collage_bg
                            .update(cx, |input, cx| input.set_text(hex, cx));
                        this.persist(cx);
                    }),
                )
        });
        let background =
            widgets::stack("背景颜色", "支持 #RRGGBB 或 #RRGGBBAA；也可点选下方预设。").child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .children(swatches)
                    .child(div().w(px(110.)).child(self.output.collage_bg.clone())),
            );

        widgets::rows(vec![
            direction,
            sizing,
            self.number_row(
                "拼图间距",
                "图片之间的间隔，像素，0 到 100。",
                &self.output.collage_spacing,
                90.,
            ),
            self.number_row(
                "拼图边框",
                "整张拼图外围的边框宽度，像素，0 到 100。",
                &self.output.collage_border,
                90.,
            ),
            self.number_row(
                "网格行数",
                "网格方向布局的行数，1 到 10。",
                &self.output.collage_rows,
                90.,
            ),
            self.number_row(
                "网格列数",
                "网格方向布局的列数，1 到 10。",
                &self.output.collage_columns,
                90.,
            ),
            background,
        ])
    }

    /// 输出页的「PDF 默认设置」分组。
    fn pdf_controls(&self, cx: &mut Context<Self>) -> gpui::Div {
        let p = &self.settings.screenshot.pdf;
        let stitchings = [
            (crate::config::StitchingMethod::PageBased, "按页拼接"),
            (crate::config::StitchingMethod::TemplateBased, "按模板拼版"),
        ];
        let stitching_rows = stitchings
            .into_iter()
            .map(|(v, label)| {
                widgets::select_option(
                    SharedString::from(format!("pdf-stitching-{v:?}")),
                    label,
                    p.stitching_method == v,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_pdf_stitching(v, cx)),
                )
            })
            .collect();
        let stitching = self.select_row(
            cx,
            SelectId::PdfStitching,
            "PDF 拼接方式",
            "按页自动拼接，或使用固定模板拼版。",
            pdf_stitching_label(p.stitching_method).into(),
            stitching_rows,
        );

        let templates = [
            (crate::config::TemplateType::TwoImages, "2 张"),
            (crate::config::TemplateType::ThreeImages, "3 张"),
            (crate::config::TemplateType::FourImages, "4 张"),
            (crate::config::TemplateType::SixImages, "6 张"),
            (crate::config::TemplateType::NineImages, "9 张"),
        ];
        let template_rows = templates
            .into_iter()
            .map(|(v, label)| {
                widgets::select_option(
                    SharedString::from(format!("pdf-template-{v:?}")),
                    label,
                    p.template_type == v,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_pdf_template(v, cx)),
                )
            })
            .collect();
        let template = self.select_row(
            cx,
            SelectId::PdfTemplate,
            "PDF 拼版模板",
            "模板每页容纳的图片数量：2、3、4、6 或 9 张。",
            pdf_template_label(p.template_type).into(),
            template_rows,
        );

        let modes = [
            (crate::config::ExportMode::Combined, "合并为一个 PDF"),
            (crate::config::ExportMode::PerPage, "每页单独导出"),
        ];
        let mode_rows = modes
            .into_iter()
            .map(|(v, label)| {
                widgets::select_option(
                    SharedString::from(format!("pdf-mode-{v:?}")),
                    label,
                    p.export_mode == v,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_pdf_export_mode(v, cx)),
                )
            })
            .collect();
        let mode = self.select_row(
            cx,
            SelectId::PdfExportMode,
            "PDF 分页模式",
            "合并为一个 PDF，或每页单独导出一个文件。",
            pdf_export_mode_label(p.export_mode).into(),
            mode_rows,
        );

        let papers = [
            (crate::config::PaperSize::A3, "A3"),
            (crate::config::PaperSize::A4, "A4"),
            (crate::config::PaperSize::A5, "A5"),
            (crate::config::PaperSize::B5, "B5"),
            (crate::config::PaperSize::Letter, "Letter"),
            (crate::config::PaperSize::Legal, "Legal"),
            (crate::config::PaperSize::Custom, "自定义"),
            (crate::config::PaperSize::ImageSize, "图片尺寸"),
        ];
        let paper_rows = papers
            .into_iter()
            .map(|(v, label)| {
                widgets::select_option(
                    SharedString::from(format!("pdf-paper-{v:?}")),
                    label,
                    p.paper_size == v,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_pdf_paper(v, cx)),
                )
            })
            .collect();
        let paper = self.select_row(
            cx,
            SelectId::PdfPaperSize,
            "纸张大小",
            "A3、A4、A5、B5、Letter、Legal、自定义或图片尺寸。",
            pdf_paper_label(p.paper_size).into(),
            paper_rows,
        );

        let orientations = [
            (crate::config::Orientation::Portrait, "纵向"),
            (crate::config::Orientation::Landscape, "横向"),
        ];
        let orientation_rows = orientations
            .into_iter()
            .map(|(v, label)| {
                widgets::select_option(
                    SharedString::from(format!("pdf-orientation-{v:?}")),
                    label,
                    p.orientation == v,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_pdf_orientation(v, cx)),
                )
            })
            .collect();
        let orientation = self.select_row(
            cx,
            SelectId::PdfOrientation,
            "页面方向",
            "PDF 页面使用纵向还是横向。",
            pdf_orientation_label(p.orientation).into(),
            orientation_rows,
        );

        widgets::rows(vec![
            stitching,
            template,
            mode,
            paper,
            orientation,
            self.number_row(
                "PDF 图片间距",
                "同一页图片之间的间距，毫米，不小于 0。",
                &self.output.pdf_spacing,
                90.,
            ),
            self.number_row(
                "自定义纸张宽度",
                "纸张大小选择自定义时生效，毫米，大于 0。",
                &self.output.pdf_width,
                90.,
            ),
            self.number_row(
                "自定义纸张高度",
                "纸张大小选择自定义时生效，毫米，大于 0。",
                &self.output.pdf_height,
                90.,
            ),
            self.number_row(
                "上边距",
                "页面上边缘留白，毫米，不小于 0。",
                &self.output.pdf_margin_top,
                90.,
            ),
            self.number_row(
                "下边距",
                "页面下边缘留白，毫米，不小于 0。",
                &self.output.pdf_margin_bottom,
                90.,
            ),
            self.number_row(
                "左边距",
                "页面左边缘留白，毫米，不小于 0。",
                &self.output.pdf_margin_left,
                90.,
            ),
            self.number_row(
                "右边距",
                "页面右边缘留白，毫米，不小于 0。",
                &self.output.pdf_margin_right,
                90.,
            ),
            self.number_row(
                "PDF 图片质量",
                "导出 JPG / WebP 页面的编码质量，1 到 100。",
                &self.output.pdf_quality,
                90.,
            ),
        ])
    }

    pub(super) fn page_output(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let save_dir: SharedString = match crate::config::screenshot_dir() {
            Ok(p) => p.display().to_string().into(),
            Err(e) => format!("{e}").into(),
        };
        let location = widgets::stack(
            "保存位置",
            "自动保存把截图写到这里，也是「另存为」对话框的默认目录。",
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .child(widgets::path_line(save_dir).flex_1().min_w(px(0.)))
                .child(widgets::button("save-dir-pick", "更改").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.choose_save_dir(cx)),
                ))
                .child(
                    widgets::icon_button("save-dir-open", "settings/folder.svg").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.open_folder(crate::config::screenshot_dir(), cx);
                        }),
                    ),
                ),
        );

        let wm = &self.settings.screenshot.watermark;
        let path_text: SharedString = match &wm.image_path {
            Some(p) => p.display().to_string().into(),
            None => "未设置（仅使用文字水印）".into(),
        };
        let image = widgets::stack("图片水印", "优先于文字水印烧录；选择有效的图片文件才生效。")
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .child(widgets::path_line(path_text).flex_1().min_w(px(0.)))
                    .child(widgets::button("wm-img-pick", "选择图片").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.choose_water_image(cx)),
                    ))
                    .child(
                        widgets::icon_button("wm-img-clear", "settings/close.svg").on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.clear_water_image(cx)),
                        ),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .child(widgets::rows(vec![
                location,
                self.export_format_row(cx),
                self.export_quality_row(cx),
                widgets::stack(
                    "文件名称",
                    "可用 {date}（年月日）、{time}（时分秒）、{datetime}（两者）。留空使用默认名。",
                )
                .child(self.output.export_name.clone()),
                widgets::row(
                    "自动保存",
                    "完成截图时自动把图片写入保存位置；关闭后「完成」不写文件。",
                )
                .child(widgets::control(
                    widgets::toggle(
                        "export-auto-save",
                        self.settings.screenshot.export.auto_save,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.toggle_export_auto_save(cx)),
                    ),
                )),
                widgets::row(
                    "自动复制",
                    "完成截图时自动把图片复制到剪贴板；与自动保存相互独立。",
                )
                .child(widgets::control(
                    widgets::toggle(
                        "export-auto-copy",
                        self.settings.screenshot.export.auto_copy,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.toggle_export_auto_copy(cx)),
                    ),
                )),
                widgets::stack(
                    "水印文字",
                    "导出时烧录的文字，留空则仅当勾选时间或设置了图片时显示。",
                )
                .child(self.output.wm_text.clone()),
                self.watermark_position_row(cx),
                self.watermark_opacity_row(cx),
                self.watermark_scale_row(cx),
                image,
                widgets::row(
                    "添加拍摄时间",
                    "在文字前附加 UTC 时间，格式 YYYY-MM-DD HH:MM:SS。",
                )
                .child(widgets::control(
                    widgets::toggle("wm-timestamp", self.settings.screenshot.watermark.timestamp)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.toggle_water_timestamp(cx)),
                        ),
                )),
                widgets::row(
                    "平铺水印",
                    "把文字水印重复铺满整张图片；关闭时只放在九宫格位置。",
                )
                .child(widgets::control(
                    widgets::toggle("wm-tiled", self.settings.screenshot.watermark.tiled)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.toggle_water_tiled(cx)),
                        ),
                )),
            ]))
            .child(widgets::group_header("拼图默认设置"))
            .child(self.collage_controls(cx))
            .child(widgets::group_header("PDF 默认设置"))
            .child(self.pdf_controls(cx))
            .child(widgets::rows(vec![
                widgets::stack(
                    "图片切图",
                    "把一张图片切成等分/精确的网格，逐块导出，适合分页打印长截图。",
                )
                .child(
                    widgets::button("split-open-window", "打开切图工具").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.open_image_split(window, cx)),
                    ),
                ),
                widgets::stack(
                    "拼图工具",
                    "把多张图片拼成一张，支持垂直/水平/网格布局，可导出 PNG 或多页 PDF。",
                )
                .child(
                    widgets::button("collage-open-window", "打开拼图工具").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.open_collage(window, cx)),
                    ),
                ),
            ]))
            .child(widgets::hint(
                "水印随导出一并烧录到图片，不写入原图；留空且未设图片时不添加任何水印。拼图与 PDF 的默认值保存后，对之后打开的工具生效。",
            ))
    }

    fn watermark_position_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let wm = &self.settings.screenshot.watermark;
        let current: SharedString = WM_POSITIONS
            .iter()
            .find(|(_, k)| wm.position == *k)
            .map(|(label, _)| (*label).into())
            .unwrap_or_else(|| "右下".into());
        let rows = WM_POSITIONS
            .map(|(label, key)| {
                widgets::select_option(key, label, wm.position == key).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_water_position(key, cx)),
                )
            })
            .into_iter()
            .collect();
        self.select_row(
            cx,
            SelectId::WaterPosition,
            "水印位置",
            "水印在图片上的九宫格落点。",
            current,
            rows,
        )
    }

    fn watermark_opacity_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let wm = &self.settings.screenshot.watermark;
        let current: SharedString = WM_OPACITIES
            .iter()
            .find(|(_, v)| *v == wm.opacity)
            .map(|(label, _)| (*label).into())
            .unwrap_or_else(|| format!("{}%", wm.opacity).into());
        let rows = WM_OPACITIES
            .map(|(label, v)| {
                widgets::select_option(("wm-op", v as u32), label, v == wm.opacity).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_water_opacity(v, cx)),
                )
            })
            .into_iter()
            .collect();
        self.select_row(
            cx,
            SelectId::WaterOpacity,
            "水印不透明度",
            "10% 到 100%。",
            current,
            rows,
        )
    }

    fn watermark_scale_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let wm = &self.settings.screenshot.watermark;
        let current: SharedString = WM_SCALES
            .iter()
            .find(|(_, v)| (*v - wm.scale).abs() < f32::EPSILON)
            .map(|(label, _)| (*label).into())
            .unwrap_or_else(|| format!("{:.1}x", wm.scale).into());
        let rows = WM_SCALES
            .map(|(label, v)| {
                widgets::select_option(
                    ("wm-sc", v as u32),
                    label,
                    (v - wm.scale).abs() < f32::EPSILON,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_water_scale(v, cx)),
                )
            })
            .into_iter()
            .collect();
        self.select_row(
            cx,
            SelectId::WaterScale,
            "水印大小",
            "水印文字或图片的缩放，0.5x 到 3x。",
            current,
            rows,
        )
    }

    fn export_format_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        use crate::config::ImageFormat;
        let current_format = self.settings.screenshot.export.format;
        // 与导出线程使用同一个 effective_format：本机没有编码器时，界面必须
        // 显示真实落盘的格式，不能再摆出一个无效的 WebP + 质量滑块。
        let effective = crate::codec::effective_format(current_format);
        let current: SharedString = if effective == current_format {
            current_format.label().into()
        } else {
            format!(
                "{}（本机不支持，实际保存为 {}）",
                current_format.label(),
                effective.label()
            )
            .into()
        };
        let rows = ImageFormat::ALL
            .into_iter()
            // WebP comes from an optional Windows package; offering it where
            // the codec is missing would silently export PNG under a .webp
            // setting the user just picked on purpose.
            .filter(|f| crate::codec::format_available(*f))
            .map(|f| {
                widgets::select_option(("export-fmt", f as u32), f.label(), f == effective)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| this.set_export_format(f, cx)),
                    )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::ExportFormat,
            "图片格式",
            "PNG 无损体积大；JPG/WebP 有损但适合长页面与照片；本机不支持的格式自动回退为 PNG。",
            current,
            rows,
        )
    }

    fn export_quality_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let export = &self.settings.screenshot.export;
        // PNG ignores quality, so the row explains that instead of offering a
        // control that changes nothing. Use the same fallback as the export
        // thread: a selected-but-unavailable WebP really writes PNG.
        if !crate::codec::effective_format(export.format).honours_quality() {
            return widgets::row(
                "图片质量",
                "PNG 为无损格式，质量设置对它不生效；不支持的格式会自动回退为 PNG，选择 JPG（或可用的 WebP）后可调。",
            );
        }
        // 与 app.rs 导出线程一致用 clamp 后的值，手改超界配置不显示假数字。
        let quality = export.clamped_quality();
        let current: SharedString = EXPORT_QUALITIES
            .iter()
            .find(|(_, v)| *v == quality)
            .map(|(label, _)| (*label).into())
            .unwrap_or_else(|| format!("{}%", quality).into());
        let rows = EXPORT_QUALITIES
            .map(|(label, v)| {
                widgets::select_option(("export-q", v as u32), label, v == quality).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_export_quality(v, cx)),
                )
            })
            .into_iter()
            .collect();
        self.select_row(
            cx,
            SelectId::ExportQuality,
            "图片质量",
            "有损格式的编码质量，越高越清晰、文件越大。",
            current,
            rows,
        )
    }
}
