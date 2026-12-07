//! 标注页的「文字样式」分组：文字 / 气泡工具的默认样式（`screenshot.textStyle`）。
//!
//! 同一份配置也由截图 / 贴图编辑器在会话结束时写回。落盘时 `persist` 逐字段
//! 合并：本页改过的项用本页的值，没改过的项保留编辑器写入的最新值；保存成功
//! 或切到本页时再把最新值同步回本页的快照与输入框，避免显示旧值。

use super::*;
use crate::config::{text_color_string, BubbleBodySetting, TextAlignSetting, TextFrameSetting};

/// 文字样式分组的输入框。
pub(super) struct TextStyleState {
    /// 默认字号（10~72）。
    font_size: Entity<TextInput>,
    /// 文字颜色 hex；留空为「自动」。
    color: Entity<TextInput>,
    /// 文字轮廓粗细（0~6）与轮廓颜色。
    outline_width: Entity<TextInput>,
    outline_color: Entity<TextInput>,
    /// 矩形 / 菱形边框和气泡的圆角（0~24）。
    corner_radius: Entity<TextInput>,
}

/// 文字轮廓颜色的快捷色板（ARGB hex）。
const OUTLINE_SWATCHES: [(&str, u32); 2] = [("#FF000000", 0x000000), ("#FFFFFFFF", 0xFFFFFF)];

/// 输入框里的数：有限、落在 `[min, max]` 内才接受，取整。越界不夹取，
/// 这样边打字边落盘时，敲到一半的「4」（想输 42）不会先被写成 10。
pub(super) fn parse_in_range(raw: &str, min: f64, max: f64) -> Option<f64> {
    raw.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(f64::round)
        .filter(|v| (min..=max).contains(v))
}

/// 文字颜色输入：空为「自动」（""），合法 hex 规范成 "#RRGGBB"（透明度跟
/// 编辑器的不透明度滑块，这里只存 RGB），其它为 `None`（不落盘）。
pub(super) fn text_color_from_input(raw: &str) -> Option<String> {
    if raw.trim().is_empty() {
        return Some(String::new());
    }
    crate::config::parse_hex_color(raw).map(|argb| text_color_string(Some(argb)))
}

/// 轮廓颜色输入：合法 hex 规范成 "#AARRGGBB"，其它为 `None`。
pub(super) fn outline_color_from_input(raw: &str) -> Option<String> {
    crate::config::parse_hex_color(raw).map(|argb| format!("#{argb:08X}"))
}

/// 数值显示：越界值（手改的配置）按编辑器实际会用的范围显示。
fn shown(v: f64, min: f64, max: f64, fallback: f64) -> String {
    let v = if v.is_finite() { v } else { fallback };
    v.clamp(min, max).round().to_string()
}

fn font_size_text(ts: &crate::config::TextStyle) -> String {
    shown(
        ts.font_size,
        toolbar::TEXT_FONT_MIN,
        toolbar::TEXT_FONT_MAX,
        crate::overlay::editor::TEXT_FONT_SIZE,
    )
}

fn outline_width_text(ts: &crate::config::TextStyle) -> String {
    shown(
        ts.outline_width,
        toolbar::TEXT_OUTLINE_MIN,
        toolbar::TEXT_OUTLINE_MAX,
        0.0,
    )
}

fn corner_radius_text(ts: &crate::config::TextStyle) -> String {
    shown(
        ts.corner_radius,
        toolbar::CORNER_MIN,
        toolbar::CORNER_MAX,
        crate::overlay::editor::DEFAULT_CORNER_RADIUS,
    )
}

/// 输入框现有文本和要回填的数是不是同一个值（"42" 与 "42.0" 算相同）。
fn same_number(current: &str, want: &str) -> bool {
    match (current.trim().parse::<f64>(), want.trim().parse::<f64>()) {
        (Ok(a), Ok(b)) => a.is_finite() && a.round() == b,
        _ => false,
    }
}

/// 文字颜色：空与空相同；hex 按规范化后的值比较（大小写、# 前缀、透明度位）。
fn same_text_color(current: &str, want: &str) -> bool {
    text_color_from_input(current).is_some_and(|c| Some(c) == text_color_from_input(want))
}

/// 轮廓颜色：按解析出的 ARGB 比较。
fn same_outline_color(current: &str, want: &str) -> bool {
    let c = crate::config::parse_hex_color(current);
    c.is_some() && c == crate::config::parse_hex_color(want)
}

impl TextStyleState {
    pub(super) fn new(
        settings: &Settings,
        cx: &mut Context<SettingsView>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let ts = &settings.screenshot.text_style;
        let font_size =
            SettingsView::number_field(cx, subscriptions, font_size_text(ts), "20", |s, raw| {
                let Some(v) = parse_in_range(raw, toolbar::TEXT_FONT_MIN, toolbar::TEXT_FONT_MAX)
                else {
                    return false;
                };
                let slot = &mut s.screenshot.text_style.font_size;
                if *slot != v {
                    *slot = v;
                    true
                } else {
                    false
                }
            });
        let color =
            SettingsView::number_field(cx, subscriptions, ts.color.clone(), "自动", |s, raw| {
                let Some(v) = text_color_from_input(raw) else {
                    return false;
                };
                let slot = &mut s.screenshot.text_style.color;
                if *slot != v {
                    *slot = v;
                    true
                } else {
                    false
                }
            });
        let outline_width =
            SettingsView::number_field(cx, subscriptions, outline_width_text(ts), "0", |s, raw| {
                let Some(v) =
                    parse_in_range(raw, toolbar::TEXT_OUTLINE_MIN, toolbar::TEXT_OUTLINE_MAX)
                else {
                    return false;
                };
                let slot = &mut s.screenshot.text_style.outline_width;
                if *slot != v {
                    *slot = v;
                    true
                } else {
                    false
                }
            });
        let outline_color = SettingsView::number_field(
            cx,
            subscriptions,
            ts.outline_color.clone(),
            "#FF000000",
            |s, raw| {
                let Some(v) = outline_color_from_input(raw) else {
                    return false;
                };
                let slot = &mut s.screenshot.text_style.outline_color;
                // 同一颜色的不同写法（#000000 / #FF000000）不算改动。
                if crate::config::parse_hex_color(slot) != crate::config::parse_hex_color(&v) {
                    *slot = v;
                    true
                } else {
                    false
                }
            },
        );
        let corner_radius =
            SettingsView::number_field(cx, subscriptions, corner_radius_text(ts), "8", |s, raw| {
                let Some(v) = parse_in_range(raw, toolbar::CORNER_MIN, toolbar::CORNER_MAX) else {
                    return false;
                };
                let slot = &mut s.screenshot.text_style.corner_radius;
                if *slot != v {
                    *slot = v;
                    true
                } else {
                    false
                }
            });
        Self {
            font_size,
            color,
            outline_width,
            outline_color,
            corner_radius,
        }
    }
}

impl SettingsView {
    /// 用 `self.settings` 里的文字样式回填本分组的输入框（重置后 / 编辑器写入
    /// 新值后）。输入框里现有文本已经解析成同一个值的不动，免得打断正在输入
    /// 的那一格；回填的文本解析出来与配置相同，观察者不会再触发落盘。
    pub(super) fn sync_text_style_inputs(&mut self, cx: &mut Context<Self>) {
        let ts = self.settings.screenshot.text_style.clone();
        let t = &self.annotation.text;
        let jobs: [SyncJob; 5] = [
            (t.font_size.clone(), font_size_text(&ts), same_number),
            (t.color.clone(), ts.color.clone(), same_text_color),
            (
                t.outline_width.clone(),
                outline_width_text(&ts),
                same_number,
            ),
            (
                t.outline_color.clone(),
                ts.outline_color.clone(),
                same_outline_color,
            ),
            (
                t.corner_radius.clone(),
                corner_radius_text(&ts),
                same_number,
            ),
        ];
        for (input, want, same) in jobs {
            if same(input.read(cx).text(), &want) {
                continue;
            }
            input.update(cx, |i, cx| i.set_text(want, cx));
        }
    }

    /// 编辑器在开窗期间写回的文字样式同步到本页（切到标注页时调用）。本页
    /// 有未落盘的改动（上次保存失败）时不动，留给下次保存按逐字段合并处理。
    pub(super) fn refresh_text_style_from_config(&mut self, cx: &mut Context<Self>) {
        if self.settings.screenshot.text_style != self.baseline.screenshot.text_style {
            return;
        }
        let latest = crate::config::get().screenshot.text_style;
        if latest != self.settings.screenshot.text_style {
            self.settings.screenshot.text_style = latest.clone();
            self.baseline.screenshot.text_style = latest;
            self.sync_text_style_inputs(cx);
        }
    }

    fn toggle_text_bold(&mut self, cx: &mut Context<Self>) {
        let ts = &mut self.settings.screenshot.text_style;
        ts.bold = !ts.bold;
        self.persist(cx);
    }

    /// 字号档位 / 颜色色板：写进输入框，由输入框的观察者统一校验并落盘。
    fn set_text_style_input(&mut self, which: TextStyleInput, text: &str, cx: &mut Context<Self>) {
        let t = &self.annotation.text;
        let input = match which {
            TextStyleInput::FontSize => t.font_size.clone(),
            TextStyleInput::Color => t.color.clone(),
            TextStyleInput::OutlineColor => t.outline_color.clone(),
        };
        let text = text.to_string();
        input.update(cx, |i, cx| i.set_text(text, cx));
    }

    /// 标注页「文字样式」分组的各行。
    pub(super) fn text_style_rows(&self, cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let ts = &self.settings.screenshot.text_style;
        let t = &self.annotation.text;

        // 字号：输入框 + S/M/L/XL 档位（与编辑器文字样式弹窗同一组值）。
        let size_now = parse_in_range(
            &font_size_text(ts),
            toolbar::TEXT_FONT_MIN,
            toolbar::TEXT_FONT_MAX,
        );
        let presets = toolbar::TEXT_SIZE_PRESETS.map(|(id, label, size)| {
            let active = size_now == Some(size);
            div()
                .id(SharedString::from(format!("settings-{id}")))
                .flex_none()
                .px(px(8.))
                .h(px(24.))
                .flex()
                .items_center()
                .rounded(theme::radius_sm())
                .border_1()
                .border_color(if active {
                    widgets::accent()
                } else {
                    theme::border()
                })
                .when(active, |d| d.bg(widgets::accent_wash()))
                .text_size(px(12.))
                .cursor(CursorStyle::PointingHand)
                .child(label)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.set_text_style_input(
                            TextStyleInput::FontSize,
                            &size.round().to_string(),
                            cx,
                        );
                    }),
                )
        });
        let font_size = widgets::row(
            "文字字号",
            "文字和气泡的默认字号，范围 10~72 像素；S / M / L / XL 对应 24 / 30 / 42 / 54。",
        )
        .child(widgets::control(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .children(presets)
                .child(div().w(px(60.)).child(t.font_size.clone())),
        ));

        let bold = widgets::row("文字粗体", "新建文字和气泡默认使用粗体。").child(
            widgets::control(widgets::toggle("toggle-text-bold", ts.bold).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.toggle_text_bold(cx)),
            )),
        );

        let align = self.enum_select_row(
            cx,
            SelectId::TextAlign,
            "文字对齐",
            "多行文字在文字框或气泡里的默认对齐方式。",
            ts.align,
            &TextAlignSetting::ALL,
            TextAlignSetting::id,
            TextAlignSetting::label,
            |s: &mut Settings, v: TextAlignSetting| {
                if s.screenshot.text_style.align != v {
                    s.screenshot.text_style.align = v;
                    true
                } else {
                    false
                }
            },
        );

        // 文字颜色：「自动」+ 标注色板 + hex 输入框（留空即自动）。
        let color_rgb = ts.color_rgb();
        let auto = div()
            .id("text-color-auto")
            .flex_none()
            .px(px(8.))
            .h(px(22.))
            .flex()
            .items_center()
            .rounded(theme::radius_sm())
            .border_1()
            .border_color(if color_rgb.is_none() {
                widgets::accent()
            } else {
                theme::border()
            })
            .when(color_rgb.is_none(), |d| d.bg(widgets::accent_wash()))
            .text_size(px(12.))
            .cursor(CursorStyle::PointingHand)
            .child("自动")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.set_text_style_input(TextStyleInput::Color, "", cx);
                }),
            );
        let color_swatches = theme::SWATCHES.map(|(hex, rgb24)| {
            let selected = color_rgb == Some(rgb24);
            div()
                .id(SharedString::from(format!("text-color-{hex}")))
                .flex_none()
                .w(px(18.))
                .h(px(18.))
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
                        this.set_text_style_input(TextStyleInput::Color, hex, cx);
                    }),
                )
        });
        let color = widgets::stack(
            "文字颜色",
            "「自动」跟随描边色，带填充时按填充深浅取黑或白；也可以指定颜色，不透明度仍跟标注的不透明度。",
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(auto)
                .children(color_swatches)
                .child(div().w(px(110.)).child(t.color.clone())),
        );

        let outline_width = self.number_row(
            "文字轮廓粗细",
            "文字外圈描边的宽度，范围 0~6 像素，0 为无轮廓。",
            &t.outline_width,
            60.,
        );
        let outline_now = crate::config::parse_hex_color(&ts.outline_color);
        let outline_swatches = OUTLINE_SWATCHES.map(|(hex, rgb24)| {
            let selected = outline_now == crate::config::parse_hex_color(hex);
            div()
                .id(SharedString::from(format!("text-outline-{hex}")))
                .flex_none()
                .w(px(18.))
                .h(px(18.))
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
                        this.set_text_style_input(TextStyleInput::OutlineColor, hex, cx);
                    }),
                )
        });
        let outline_color = widgets::row(
            "文字轮廓颜色",
            "文字外圈描边的颜色，支持 #RRGGBB 或 #AARRGGBB。",
        )
        .child(widgets::control(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .children(outline_swatches)
                .child(div().w(px(110.)).child(t.outline_color.clone())),
        ));

        let frame = self.enum_select_row(
            cx,
            SelectId::TextFrame,
            "文字边框",
            "文字工具默认的边框：无边框、矩形、椭圆或菱形。",
            ts.frame,
            &TextFrameSetting::ALL,
            TextFrameSetting::id,
            TextFrameSetting::label,
            |s: &mut Settings, v: TextFrameSetting| {
                if s.screenshot.text_style.frame != v {
                    s.screenshot.text_style.frame = v;
                    true
                } else {
                    false
                }
            },
        );

        let bubble_body = self.enum_select_row(
            cx,
            SelectId::BubbleBody,
            "气泡主体",
            "气泡工具默认的主体形状：矩形、椭圆、菱形或思考（云朵）。",
            ts.bubble_body,
            &BubbleBodySetting::ALL,
            BubbleBodySetting::id,
            BubbleBodySetting::label,
            |s: &mut Settings, v: BubbleBodySetting| {
                if s.screenshot.text_style.bubble_body != v {
                    s.screenshot.text_style.bubble_body = v;
                    true
                } else {
                    false
                }
            },
        );

        let corner = self.number_row(
            "边框圆角",
            "矩形、菱形边框和气泡的圆角半径，范围 0~24 像素（菱形最多取短边的 1/4）。",
            &t.corner_radius,
            60.,
        );

        vec![
            font_size,
            bold,
            align,
            color,
            outline_width,
            outline_color,
            frame,
            bubble_body,
            corner,
        ]
    }
}

/// 回填一格：输入框、要写的文本、判断「已经是这个值」的比较函数。
type SyncJob = (Entity<TextInput>, String, fn(&str, &str) -> bool);

/// 档位 / 色板点击写入的是哪个输入框。
#[derive(Clone, Copy)]
enum TextStyleInput {
    FontSize,
    Color,
    OutlineColor,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_outside_the_range_are_rejected_not_clamped() {
        assert_eq!(parse_in_range("42", 10.0, 72.0), Some(42.0));
        assert_eq!(parse_in_range(" 24 ", 10.0, 72.0), Some(24.0));
        assert_eq!(parse_in_range("41.6", 10.0, 72.0), Some(42.0));
        // 敲到一半的「4」不能先被写成 10。
        assert_eq!(parse_in_range("4", 10.0, 72.0), None);
        assert_eq!(parse_in_range("100", 10.0, 72.0), None);
        assert_eq!(parse_in_range("", 0.0, 6.0), None);
        assert_eq!(parse_in_range("NaN", 0.0, 6.0), None);
        assert_eq!(parse_in_range("0", 0.0, 6.0), Some(0.0));
    }

    #[test]
    fn text_colour_input_empty_is_auto_and_hex_is_normalised() {
        assert_eq!(text_color_from_input(""), Some(String::new()));
        assert_eq!(text_color_from_input("  "), Some(String::new()));
        assert_eq!(text_color_from_input("#ff0000"), Some("#FF0000".into()));
        assert_eq!(text_color_from_input("3B82F6"), Some("#3B82F6".into()));
        // 带透明度的写法只取 RGB：透明度跟编辑器的不透明度滑块。
        assert_eq!(text_color_from_input("#80112233"), Some("#112233".into()));
        assert_eq!(text_color_from_input("#12"), None);
        assert_eq!(text_color_from_input("red"), None);
    }

    #[test]
    fn outline_colour_input_is_normalised_to_argb() {
        assert_eq!(
            outline_color_from_input("#000000"),
            Some("#FF000000".into())
        );
        assert_eq!(
            outline_color_from_input("#80FFFFFF"),
            Some("#80FFFFFF".into())
        );
        assert_eq!(outline_color_from_input(""), None);
        assert_eq!(outline_color_from_input("nope"), None);
    }

    #[test]
    fn shown_values_use_the_editor_ranges() {
        let mut ts = crate::config::TextStyle::default();
        assert_eq!(font_size_text(&ts), "20");
        assert_eq!(corner_radius_text(&ts), "8");
        assert_eq!(outline_width_text(&ts), "0");
        // 手改配置的越界值按编辑器会夹到的值显示。
        ts.font_size = 500.0;
        ts.corner_radius = -3.0;
        ts.outline_width = f64::NAN;
        assert_eq!(font_size_text(&ts), "72");
        assert_eq!(corner_radius_text(&ts), "0");
        assert_eq!(outline_width_text(&ts), "0");
    }

    /// 回填前的「是否同值」判断：同值不动输入框，避免打断正在输入的那一格。
    #[test]
    fn sync_skips_inputs_that_already_hold_the_value() {
        assert!(same_number("42", "42"));
        assert!(same_number(" 41.6 ", "42"));
        assert!(!same_number("4", "42"));
        assert!(!same_number("abc", "42"));
        assert!(same_text_color("", ""));
        assert!(same_text_color("#ff0000", "#FF0000"));
        assert!(!same_text_color("", "#FF0000"));
        assert!(!same_text_color("#12", "#FF0000"));
        assert!(same_outline_color("#000000", "#FF000000"));
        assert!(!same_outline_color("#FFFFFF", "#FF000000"));
        assert!(!same_outline_color("", "#FF000000"));
    }

    /// 档位按钮与输入框共用一套解析：每一档写进去都能被接受。
    #[test]
    fn every_size_preset_is_accepted_by_the_font_size_field() {
        for (_, _, size) in toolbar::TEXT_SIZE_PRESETS {
            assert_eq!(
                parse_in_range(
                    &size.round().to_string(),
                    toolbar::TEXT_FONT_MIN,
                    toolbar::TEXT_FONT_MAX
                ),
                Some(size)
            );
        }
    }
}
