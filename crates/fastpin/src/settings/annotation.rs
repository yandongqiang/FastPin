//! 标注页：标注工具的默认样式——新画笔 / 形状 / 文字的颜色、线条粗细、马赛克
//! 格子大小，以及「文字样式」分组（`text_style.rs`）。
//!
//! 这些行原来在「截图」页，从 `screenshot.rs` 原样搬出；配置键不变，仍是
//! `screenshot.annotation` 与 `screenshot.textStyle`，所以旧配置无需迁移。

use super::text_style::TextStyleState;
use super::*;

/// 标注页状态：「文字样式」分组的输入框。
pub(super) struct AnnotationState {
    pub(super) text: TextStyleState,
}

impl AnnotationState {
    pub(super) fn new(
        settings: &Settings,
        cx: &mut Context<SettingsView>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        Self {
            text: TextStyleState::new(settings, cx, subscriptions),
        }
    }
}

/// (label, value) presets for the annotation dropdowns.
const STROKE_WIDTHS: [(&str, f64); 4] = [
    ("细 2 px", 2.0),
    ("中 4 px", 4.0),
    ("粗 6 px", 6.0),
    ("特粗 8 px", 8.0),
];

const MOSAIC_BLOCKS: [(&str, i32); 4] = [
    ("小 8 px", 8),
    ("中 16 px", 16),
    ("大 24 px", 24),
    ("特大 32 px", 32),
];

/// Number-bubble radius presets, in image px. The default is the middle one.
const BADGE_SIZES: [(&str, f64); 4] = [
    ("小 12 px", 12.0),
    ("中 20 px", 20.0),
    ("大 28 px", 28.0),
    ("特大 40 px", 40.0),
];

impl SettingsView {
    pub(super) fn page_annotation(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ann = &self.settings.screenshot.annotation;
        let current_argb = ann.stroke_argb();
        let swatches = theme::SWATCHES.map(|(hex, rgb24)| {
            let selected = current_argb == 0xFF00_0000 | rgb24;
            div()
                .id(SharedString::from(format!("swatch-{hex}")))
                .flex_none()
                .w(px(22.))
                .h(px(22.))
                .rounded(theme::radius_full())
                .bg(gpui::rgb(rgb24))
                .border_2()
                .border_color(if selected {
                    widgets::accent()
                } else {
                    theme::border()
                })
                .cursor(CursorStyle::PointingHand)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        if this.settings.screenshot.annotation.stroke_color != hex {
                            this.settings.screenshot.annotation.stroke_color = hex.into();
                            this.persist(cx);
                        }
                    }),
                )
        });

        let stored_w = ann.stroke_width;
        let width_label: SharedString = STROKE_WIDTHS
            .iter()
            .find(|(_, v)| (*v - stored_w).abs() < f64::EPSILON)
            .map(|(label, _)| label.to_string().into())
            .unwrap_or_else(|| format!("{stored_w:.0} px").into());
        let width_rows = STROKE_WIDTHS
            .map(|(label, v)| {
                widgets::select_option(
                    SharedString::from(format!("width-{v}")),
                    label,
                    (v - stored_w).abs() < f64::EPSILON,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.settings.screenshot.annotation.stroke_width = v;
                        this.open_select = None;
                        this.persist(cx);
                    }),
                )
            })
            .into_iter()
            .collect();
        let width = self.select_row(
            cx,
            SelectId::StrokeWidth,
            "线条粗细",
            "画笔、形状和箭头的描边宽度。",
            width_label,
            width_rows,
        );

        let stored_b = ann.mosaic_block;
        let mosaic_label: SharedString = MOSAIC_BLOCKS
            .iter()
            .find(|(_, v)| *v == stored_b)
            .map(|(label, _)| label.to_string().into())
            .unwrap_or_else(|| format!("{stored_b} px").into());
        let mosaic_rows = MOSAIC_BLOCKS
            .map(|(label, v)| {
                widgets::select_option(
                    SharedString::from(format!("mosaic-{v}")),
                    label,
                    v == stored_b,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.settings.screenshot.annotation.mosaic_block = v;
                        this.open_select = None;
                        this.persist(cx);
                    }),
                )
            })
            .into_iter()
            .collect();
        let mosaic = self.select_row(
            cx,
            SelectId::MosaicBlock,
            "马赛克大小",
            "马赛克涂抹的格子边长，单位是图像像素。",
            mosaic_label,
            mosaic_rows,
        );

        let stored_badge = ann.badge_size;
        let badge_label: SharedString = BADGE_SIZES
            .into_iter()
            .find(|(_, v)| (*v - stored_badge).abs() < f64::EPSILON)
            .map(|(label, _)| label.to_string().into())
            .unwrap_or_else(|| format!("{stored_badge:.0} px").into());
        let badge_rows = BADGE_SIZES
            .into_iter()
            .map(|(label, v)| {
                widgets::select_option(
                    SharedString::from(format!("badge-{v}")),
                    label,
                    (v - stored_badge).abs() < f64::EPSILON,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.settings.screenshot.annotation.badge_size = v;
                        this.open_select = None;
                        this.persist(cx);
                    }),
                )
            })
            .collect();
        let badge = self.select_row(
            cx,
            SelectId::BadgeSize,
            "序号大小",
            "序号气泡的半径，单位是图像像素；编辑器里的滑块可临时调整。",
            badge_label,
            badge_rows,
        );

        div()
            .flex()
            .flex_col()
            .child(widgets::rows(vec![
                widgets::row("默认颜色", "新画笔、形状和文字标注的颜色。").child(widgets::control(
                    div().flex().flex_row().gap(px(8.)).children(swatches),
                )),
                width,
                mosaic,
                badge,
            ]))
            .child(widgets::group_header("文字样式"))
            .child(widgets::rows(self.text_style_rows(cx)))
            .child(widgets::hint(
                "标注默认值在下一次截图或贴图编辑时生效；编辑器里改过的文字样式也会记到这里。",
            ))
    }
}
