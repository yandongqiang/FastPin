//! 截屏页：开关、工具栏自定义、线宽/马赛克/自动滚动选项、记录来源，以及页面渲染。从 settings/mod.rs 原样搬出（S6）。

use super::text_style::TextStyleState;
use super::*;

/// Screenshot page state: selection-border inputs and the toolbar customise panel.
pub(super) struct ScreenshotState {
    /// 选区边框线宽（1~10）与颜色 hex 输入框。
    pub(super) selection_border_width: Entity<TextInput>,
    pub(super) selection_border_color: Entity<TextInput>,
    /// 「自定义工具栏」按钮是否展开下方的勾选面板。
    pub(super) customize_panel_open: bool,
    /// 「文字样式」分组的输入框。
    pub(super) text: TextStyleState,
}

impl ScreenshotState {
    pub(super) fn new(
        settings: &Settings,
        cx: &mut Context<SettingsView>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let border_width_value = crate::config::clamped_selection_border_width(
            settings.screenshot.selection_border_width,
        );
        let selection_border_width = SettingsView::number_field(
            cx,
            subscriptions,
            border_width_value.to_string(),
            "1",
            |s, raw| {
                let Some(v) = parse_u32_clamped(raw, 1, 10) else {
                    return false;
                };
                if s.screenshot.selection_border_width != v {
                    s.screenshot.selection_border_width = v;
                    true
                } else {
                    false
                }
            },
        );
        let border_color_hex = settings.screenshot.selection_border_color.clone();
        let selection_border_color =
            SettingsView::number_field(cx, subscriptions, border_color_hex, "#F4F4F4", |s, raw| {
                if crate::config::parse_hex_color(raw).is_none() {
                    return false;
                }
                if s.screenshot.selection_border_color != raw {
                    s.screenshot.selection_border_color = raw.into();
                    true
                } else {
                    false
                }
            });

        let text = TextStyleState::new(settings, cx, subscriptions);

        Self {
            selection_border_width,
            selection_border_color,
            customize_panel_open: false,
            text,
        }
    }
}

/// 截屏页的布尔开关，共用一套「取反后写回」逻辑。
#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
enum ScreenshotToggle {
    ShowCursor,
    ShowGuides,
    ShowMagnifier,
    ShowInfoBar,
    ShowShortcutHints,
}

/// 「记录截屏历史」的可记录截屏类型。id 与 `record_history_sources` 里存的
/// 字符串一致。当前窗口截屏没有采集入口，对应复选框已移除，避免死控件。
const RECORD_HISTORY_SOURCES: [(&str, &str); 3] = [
    ("region", "普通截屏"),
    ("copyOnly", "快速截屏"),
    ("fullscreen", "截取全屏"),
];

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

/// (label, milliseconds) presets for the long-capture auto-scroll beat. Values
/// stay inside scroll_step's `[128, 1000] ms` range so a persisted pick is never
/// silently clamped to something other than what the dropdown showed.
const SCROLL_INTERVALS: [(&str, u32); 4] = [
    ("快 200 ms", 200),
    ("标准 600 ms", 600),
    ("慢 800 ms", 800),
    ("最慢 1000 ms", 1000),
];

/// (label, notches) presets; same reasoning as [`SCROLL_INTERVALS`].
const SCROLL_NOTCHES: [(&str, u32); 4] = [("1 格", 1), ("2 格", 2), ("4 格", 4), ("8 格", 8)];

impl SettingsView {
    fn set_scroll_interval(&mut self, ms: u32, cx: &mut Context<Self>) {
        self.open_select = None;
        if self.settings.screenshot.auto_scroll.interval_ms != ms {
            self.settings.screenshot.auto_scroll.interval_ms = ms;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn set_scroll_notches(&mut self, notches: u32, cx: &mut Context<Self>) {
        self.open_select = None;
        if self.settings.screenshot.auto_scroll.notches != notches {
            self.settings.screenshot.auto_scroll.notches = notches;
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn toggle_toolbar_item(&mut self, id: &str, cx: &mut Context<Self>) {
        // 矩形/圆形常驻显示，任何调用入口都不允许再隐藏它们。
        if id == toolbar::RECT || id == toolbar::ELLIPSE {
            return;
        }
        let hidden = &mut self.settings.screenshot.hidden_toolbar_items;
        match hidden.iter().position(|h| h == id) {
            Some(i) => {
                hidden.remove(i);
            }
            None => hidden.push(id.to_string()),
        }
        self.persist(cx);
    }

    /// 截屏页的布尔开关统一入口：取反后写回配置并持久化。
    fn toggle_screenshot_bool(&mut self, which: ScreenshotToggle, cx: &mut Context<Self>) {
        let s = &mut self.settings.screenshot;
        let slot = match which {
            ScreenshotToggle::ShowCursor => &mut s.show_cursor,
            ScreenshotToggle::ShowGuides => &mut s.show_guides,
            ScreenshotToggle::ShowMagnifier => &mut s.show_magnifier,
            ScreenshotToggle::ShowInfoBar => &mut s.show_info_bar,
            ScreenshotToggle::ShowShortcutHints => &mut s.show_shortcut_hints,
        };
        *slot = !*slot;
        self.persist(cx);
    }

    /// 「记录截屏历史」的四类截屏复选框；配置里的 vec 就是唯一存储。
    fn toggle_record_history_source(&mut self, id: &str, cx: &mut Context<Self>) {
        let sources = &mut self.settings.screenshot.record_history_sources;
        match sources.iter().position(|s| s == id) {
            Some(i) => {
                sources.remove(i);
            }
            None => sources.push(id.to_string()),
        }
        self.persist(cx);
    }

    /// 「自定义...」按钮展开 / 收起下方的工具栏勾选面板。
    fn toggle_customize_panel(&mut self, cx: &mut Context<Self>) {
        self.screenshot.customize_panel_open = !self.screenshot.customize_panel_open;
        cx.notify();
    }

    pub(super) fn page_screenshot(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let hidden = self.settings.screenshot.hidden_toolbar_items.clone();
        let items: Vec<&'static str> = toolbar::PHASE1_ITEMS
            .iter()
            .copied()
            .filter(|id| toolbar::CUSTOMIZABLE.contains(id))
            .collect();
        // Fixed rows of four, as the C# `VariableSizedWrapGrid` lays them out.
        let mut grid: Vec<gpui::Div> = Vec::new();
        for chunk in items.chunks(TOOLBAR_COLUMNS) {
            let mut cells = Vec::new();
            for id in chunk.iter().copied() {
                let checked = !hidden.iter().any(|h| h == id);
                cells.push(
                    widgets::checkbox(id, toolbar::label(id), checked).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.toggle_toolbar_item(id, cx);
                        }),
                    ),
                );
            }
            grid.push(div().flex().flex_row().gap(px(4.)).children(cells));
        }

        let ann = &self.settings.screenshot.annotation;
        let current_argb = ann.stroke_argb();
        let swatches = theme::SWATCHES.map(|(hex, rgb24)| {
            let selected = current_argb == 0xFF00_0000 | rgb24;
            div()
                .id(SharedString::from(format!("swatch-{hex}")))
                .flex_none()
                .w(px(22.))
                .h(px(22.))
                .rounded_full()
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

        use crate::config::{
            CaptureMode, ClickAction, ClickOutside, LongCaptureAutoStart, PanelPosition,
            SmartSelectionMode, ToolbarPosition,
        };

        // 1 截屏模式
        let capture_mode = self.enum_select_row(
            cx,
            SelectId::CaptureMode,
            "截屏模式",
            "仅影响长截图是否保持持续捕获会话；WGC/DXGI 项当前均走自动选择。",
            self.settings.screenshot.capture_mode,
            &CaptureMode::ALL,
            CaptureMode::id,
            CaptureMode::label,
            |s: &mut Settings, v: CaptureMode| {
                if s.screenshot.capture_mode != v {
                    s.screenshot.capture_mode = v;
                    true
                } else {
                    false
                }
            },
        );

        // 2 捕获鼠标光标
        let show_cursor = widgets::row(
            "捕获鼠标光标",
            "在截屏结果中显示鼠标光标；DXGI 回退时无效（平台限制）。",
        )
        .child(widgets::control(
            widgets::toggle("toggle-show-cursor", self.settings.screenshot.show_cursor)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_screenshot_bool(ScreenshotToggle::ShowCursor, cx)
                    }),
                ),
        ));

        // 3 未选区时显示辅助线
        let show_guides = widgets::row(
            "未选区时显示辅助线",
            "开始截屏且尚未创建选区时自动显示辅助线；选区完成后自动隐藏。",
        )
        .child(widgets::control(
            widgets::toggle("toggle-show-guides", self.settings.screenshot.show_guides)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_screenshot_bool(ScreenshotToggle::ShowGuides, cx)
                    }),
                ),
        ));

        // 4 长截屏自动开始
        let long_capture = self.enum_select_row(
            cx,
            SelectId::LongCaptureAutoStart,
            "长截图自动开始",
            "选择进入长截图工具时的开始策略。",
            self.settings.screenshot.long_capture_auto_start,
            &LongCaptureAutoStart::ALL,
            LongCaptureAutoStart::id,
            LongCaptureAutoStart::label,
            |s: &mut Settings, v: LongCaptureAutoStart| {
                if s.screenshot.long_capture_auto_start != v {
                    s.screenshot.long_capture_auto_start = v;
                    true
                } else {
                    false
                }
            },
        );

        // 5 左键双击行为
        let left_double_click = self.enum_select_row(
            cx,
            SelectId::LeftDoubleClick,
            "左键双击行为",
            "在截屏选区完成后双击左键时执行的操作。",
            self.settings.screenshot.left_double_click,
            &ClickAction::ALL,
            ClickAction::id,
            ClickAction::label,
            |s: &mut Settings, v: ClickAction| {
                if s.screenshot.left_double_click != v {
                    s.screenshot.left_double_click = v;
                    true
                } else {
                    false
                }
            },
        );

        // 6 中键单击行为
        let middle_click = self.enum_select_row(
            cx,
            SelectId::MiddleClick,
            "中键单击行为",
            "在截屏选区完成后单击中键时执行的操作。",
            self.settings.screenshot.middle_click,
            &ClickAction::ALL,
            ClickAction::id,
            ClickAction::label,
            |s: &mut Settings, v: ClickAction| {
                if s.screenshot.middle_click != v {
                    s.screenshot.middle_click = v;
                    true
                } else {
                    false
                }
            },
        );

        // 7 点击选区外行为
        let click_outside = self.enum_select_row(
            cx,
            SelectId::ClickOutside,
            "点击选区外行为",
            "选择点击选区外时扩展现有选区，或重新创建新选区。",
            self.settings.screenshot.click_outside,
            &ClickOutside::ALL,
            ClickOutside::id,
            ClickOutside::label,
            |s: &mut Settings, v: ClickOutside| {
                if s.screenshot.click_outside != v {
                    s.screenshot.click_outside = v;
                    true
                } else {
                    false
                }
            },
        );

        // 9 记录截屏历史：配置里的 vec 就是四个复选框的唯一存储。
        let history_sources = self.settings.screenshot.record_history_sources.clone();
        let history_checks: Vec<gpui::Stateful<gpui::Div>> = RECORD_HISTORY_SOURCES
            .iter()
            .map(|(id, label)| {
                let checked = history_sources.iter().any(|s| s == *id);
                widgets::checkbox(
                    SharedString::from(format!("history-src-{id}")),
                    *label,
                    checked,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.toggle_record_history_source(id, cx);
                    }),
                )
            })
            .collect();
        let record_history = widgets::stack(
            "记录截屏历史",
            "选择自动记录到历史图片的截屏类型；成功复制或保存后才会记录。",
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(4.))
                .children(history_checks),
        );

        // 11 工具栏位置
        let toolbar_position = self.enum_select_row(
            cx,
            SelectId::ToolbarPosition,
            "工具栏位置",
            "选择跟随选区，或固定在选区所在屏幕的顶部或底部。",
            self.settings.screenshot.toolbar_position,
            &ToolbarPosition::ALL,
            ToolbarPosition::id,
            ToolbarPosition::label,
            |s: &mut Settings, v: ToolbarPosition| {
                if s.screenshot.toolbar_position != v {
                    s.screenshot.toolbar_position = v;
                    true
                } else {
                    false
                }
            },
        );

        // 12 参数面板位置
        let panel_position = self.enum_select_row(
            cx,
            SelectId::PanelPosition,
            "参数面板位置",
            "选择跟随选区，或固定在选区所在屏幕的左侧或右侧。",
            self.settings.screenshot.panel_position,
            &PanelPosition::ALL,
            PanelPosition::id,
            PanelPosition::label,
            |s: &mut Settings, v: PanelPosition| {
                if s.screenshot.panel_position != v {
                    s.screenshot.panel_position = v;
                    true
                } else {
                    false
                }
            },
        );

        // 13 放大镜
        let show_magnifier =
            widgets::row("放大镜", "在鼠标附近显示像素放大预览。").child(widgets::control(
                widgets::toggle(
                    "toggle-show-magnifier",
                    self.settings.screenshot.show_magnifier,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_screenshot_bool(ScreenshotToggle::ShowMagnifier, cx)
                    }),
                ),
            ));

        // 14 信息栏
        let show_info_bar =
            widgets::row("信息栏", "在选区附近显示坐标、尺寸与取色值。").child(widgets::control(
                widgets::toggle(
                    "toggle-show-info-bar",
                    self.settings.screenshot.show_info_bar,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_screenshot_bool(ScreenshotToggle::ShowInfoBar, cx)
                    }),
                ),
            ));

        // 15 快捷键提示
        let show_shortcut_hints =
            widgets::row("快捷键提示", "显示常用操作提示。").child(widgets::control(
                widgets::toggle(
                    "toggle-show-shortcut-hints",
                    self.settings.screenshot.show_shortcut_hints,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_screenshot_bool(ScreenshotToggle::ShowShortcutHints, cx)
                    }),
                ),
            ));

        // 8 元素检测：复用 smart_selection 配置，只改标题与选项文案。
        let element_detection = self.enum_select_row(
            cx,
            SelectId::ElementDetection,
            "元素检测",
            "选择框选时吸附到窗口与元素、仅窗口，或完全不检测。",
            self.settings.screenshot.smart_selection,
            &SmartSelectionMode::ALL,
            SmartSelectionMode::id,
            SmartSelectionMode::label,
            |s: &mut Settings, v: SmartSelectionMode| {
                if s.screenshot.smart_selection != v {
                    s.screenshot.smart_selection = v;
                    true
                } else {
                    false
                }
            },
        );

        // 10 自定义工具栏：按钮切换下方的勾选面板，逻辑沿用 toggle_toolbar_item。
        use crate::config::SelectionBorderStyle;
        let border_style = self.enum_select_row(
            cx,
            SelectId::SelectionBorderStyle,
            "选区边框线类型",
            "选择选区边框线使用虚线或实线。",
            self.settings.screenshot.selection_border_style,
            &SelectionBorderStyle::ALL,
            SelectionBorderStyle::id,
            SelectionBorderStyle::label,
            |s: &mut Settings, v: SelectionBorderStyle| {
                if s.screenshot.selection_border_style != v {
                    s.screenshot.selection_border_style = v;
                    true
                } else {
                    false
                }
            },
        );
        let border_width = self.number_row(
            "选区边框线粗细",
            "设置选区边框线粗细，范围为 1~10 像素，边框向选区外侧扩展。",
            &self.screenshot.selection_border_width,
            60.,
        );
        let border_color_row = {
            let current = self.settings.screenshot.selection_border_color.trim();
            let swatches = [
                ("#F4F4F4", 0xF4F4F4u32),
                ("#FFFFFF", 0xFFFFFFu32),
                ("#40A0FF", 0x40A0FFu32),
                ("#FA3C3C", 0xFA3C3Cu32),
            ]
            .into_iter()
            .map(|(hex, rgb24)| {
                div()
                    .id(SharedString::from(format!("border-swatch-{hex}")))
                    .w(px(18.))
                    .h(px(18.))
                    .rounded_full()
                    .bg(gpui::rgb(rgb24))
                    .border_2()
                    .border_color(if current.eq_ignore_ascii_case(hex) {
                        widgets::accent()
                    } else {
                        theme::border()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            let input = this.screenshot.selection_border_color.clone();
                            input.update(cx, |i, cx| i.set_text(hex, cx));
                            if this.settings.screenshot.selection_border_color != hex {
                                this.settings.screenshot.selection_border_color = hex.into();
                                this.persist(cx);
                            }
                        }),
                    )
            })
            .collect::<Vec<_>>();
            widgets::row("选区边框线颜色", "设置截屏选区边框线的颜色。").child(widgets::control(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .children(swatches)
                    .child(
                        div()
                            .w(px(110.))
                            .child(self.screenshot.selection_border_color.clone()),
                    ),
            ))
        };

        let customize = widgets::stack(
            "自定义工具栏",
            "选择截屏工具栏上显示的按钮；完成与取消始终显示。",
        )
        .child(
            widgets::button("customize-toolbar", "自定义…").on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.toggle_customize_panel(cx)),
            ),
        )
        .when(self.screenshot.customize_panel_open, |el| {
            el.child(div().flex().flex_col().gap(px(2.)).children(grid))
        });

        div()
            .flex()
            .flex_col()
            .child(widgets::rows(vec![
                capture_mode,
                show_cursor,
                show_guides,
                long_capture,
                left_double_click,
                middle_click,
                click_outside,
                element_detection,
                border_style,
                border_width,
                border_color_row,
                record_history,
                widgets::row("默认颜色", "新画笔、形状和文字标注的颜色。").child(widgets::control(
                    div().flex().flex_row().gap(px(8.)).children(swatches),
                )),
                width,
                mosaic,
                self.scroll_interval_row(cx),
                self.scroll_notches_row(cx),
                customize,
                toolbar_position,
                panel_position,
                show_magnifier,
                show_info_bar,
                show_shortcut_hints,
            ]))
            .child(widgets::group_header("文字样式"))
            .child(widgets::rows(self.text_style_rows(cx)))
            .child(widgets::hint(
                "工具栏与标注默认值在下一次截图时生效；文字样式在下一次截图或贴图编辑时生效，编辑器里改过的样式也会记到这里；自动滚动的间隔与步长在下一次长截图时生效。",
            ))
    }

    /// Auto-scroll cadence for long captures. Persisted through the shared
    /// `Screenshot` config so the next capture picks the values up; the clamp
    /// lives in `AutoScroll::step`, not here, to keep one source of truth.
    fn scroll_interval_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let ms = self.settings.screenshot.auto_scroll.interval_ms;
        let current: SharedString = SCROLL_INTERVALS
            .iter()
            .find(|(_, v)| *v == ms)
            .map(|(label, _)| (*label).into())
            .unwrap_or_else(|| format!("{ms} ms").into());
        let rows = SCROLL_INTERVALS
            .iter()
            .map(|(label, v)| {
                widgets::select_option(("scroll-int", *v), *label, *v == ms).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_scroll_interval(*v, cx)),
                )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::AutoScrollInterval,
            "自动滚动间隔",
            "长截图自动滚动时，两次滚动之间的等待时间；间隔越短滚动越快。",
            current,
            rows,
        )
    }

    fn scroll_notches_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let notches = self.settings.screenshot.auto_scroll.notches;
        let current: SharedString = SCROLL_NOTCHES
            .iter()
            .find(|(_, v)| *v == notches)
            .map(|(label, _)| (*label).into())
            .unwrap_or_else(|| format!("{notches} 格").into());
        let rows = SCROLL_NOTCHES
            .iter()
            .map(|(label, v)| {
                widgets::select_option(("scroll-notch", *v), *label, *v == notches).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_scroll_notches(*v, cx)),
                )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::AutoScrollNotches,
            "自动滚动步长",
            "每次滚动发送的原生滚轮格数；格数越大，一步跨过的页面越多。",
            current,
            rows,
        )
    }
}
