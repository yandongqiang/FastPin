//! 贴图页：贴图开关与复选框、页面渲染。从 settings/mod.rs 原样搬出（S7）。

use super::*;

/// Pin page state: numeric text inputs.
pub(super) struct PinPageState {
    pub(super) wheel_step: Entity<TextInput>,
    pub(super) close_history: Entity<TextInput>,
}

impl PinPageState {
    pub(super) fn new(
        settings: &Settings,
        cx: &mut Context<SettingsView>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let pin_defaults = settings.pin.clone();
        let wheel_step = SettingsView::number_field(
            cx,
            subscriptions,
            pin_defaults.wheel_step.to_string(),
            "10",
            |s, raw| {
                let Some(v) = parse_u32_clamped(raw, 1, 50) else {
                    return false;
                };
                if s.pin.wheel_step != v {
                    s.pin.wheel_step = v;
                    true
                } else {
                    false
                }
            },
        );
        let close_history = SettingsView::number_field(
            cx,
            subscriptions,
            pin_defaults.close_history_limit.to_string(),
            "25",
            |s, raw| {
                let Some(v) = parse_u32_clamped(raw, 0, 200) else {
                    return false;
                };
                if s.pin.close_history_limit != v {
                    s.pin.close_history_limit = v;
                    true
                } else {
                    false
                }
            },
        );

        Self {
            wheel_step,
            close_history,
        }
    }
}

/// 贴图页的布尔开关，共用一套「取反后写回」逻辑。
#[derive(Clone, Copy, PartialEq, Eq)]
enum PinToggle {
    ShowMagnifier,
    Topmost,
    Shadow,
    Titlebar,
    DoubleClickClose,
    ThumbToggle,
    CloseConfirm,
    UniversalText,
    UniversalFile,
    UniversalImage,
    AutoRecognize,
    AutoCopy,
}

impl SettingsView {
    fn toggle_pin_bool(&mut self, which: PinToggle, cx: &mut Context<Self>) {
        let slot = match which {
            PinToggle::ShowMagnifier => &mut self.settings.pin.show_magnifier,
            PinToggle::Topmost => &mut self.settings.pin.topmost,
            PinToggle::Shadow => &mut self.settings.pin.shadow,
            PinToggle::Titlebar => &mut self.settings.pin.titlebar,
            PinToggle::DoubleClickClose => &mut self.settings.pin.double_click_close,
            PinToggle::ThumbToggle => &mut self.settings.pin.thumb_toggle,
            PinToggle::CloseConfirm => &mut self.settings.pin.close_confirm,
            PinToggle::UniversalText => &mut self.settings.pin.universal_text,
            PinToggle::UniversalFile => &mut self.settings.pin.universal_file,
            PinToggle::UniversalImage => &mut self.settings.pin.universal_image,
            PinToggle::AutoRecognize => &mut self.settings.pin.auto_recognize,
            PinToggle::AutoCopy => &mut self.settings.pin.auto_copy,
        };
        *slot = !*slot;
        self.persist(cx);
    }

    fn pin_toggle_row(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        title: &'static str,
        desc: &'static str,
        value: bool,
        which: PinToggle,
    ) -> gpui::Div {
        widgets::row(title, desc).child(widgets::control(widgets::toggle(id, value).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| this.toggle_pin_bool(which, cx)),
        )))
    }

    fn pin_check_box(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        label: &'static str,
        value: bool,
        which: PinToggle,
    ) -> gpui::Stateful<gpui::Div> {
        widgets::checkbox(id, label, value).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| this.toggle_pin_bool(which, cx)),
        )
    }

    pub(super) fn page_pin(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::config::{PinAutoJoin, PinGroupSwitch, PinLock, PinZoomMode, ToolbarPosition};

        let p = &self.settings.pin;
        let mut rows: Vec<gpui::Div> = vec![
            self.pin_toggle_row(
                cx,
                "pin-magnifier",
                "默认放大镜",
                "新建贴图时默认开启像素放大镜。",
                p.show_magnifier,
                PinToggle::ShowMagnifier,
            ),
            self.pin_toggle_row(
                cx,
                "pin-topmost",
                "默认窗口置顶",
                "新建贴图时默认保持窗口置顶。",
                p.topmost,
                PinToggle::Topmost,
            ),
            self.pin_toggle_row(
                cx,
                "pin-shadow",
                "默认窗口阴影",
                "新建贴图时默认显示窗口阴影。",
                p.shadow,
                PinToggle::Shadow,
            ),
            self.pin_toggle_row(
                cx,
                "pin-titlebar",
                "默认显示标题栏",
                "新建贴图时默认显示独立标题栏。",
                p.titlebar,
                PinToggle::Titlebar,
            ),
            self.enum_select_row(
                cx,
                SelectId::PinLock,
                "默认锁定",
                "限制贴图窗口的拖动或缩放。",
                p.lock,
                &PinLock::ALL,
                |v| match v {
                    PinLock::None => "none",
                    PinLock::Position => "position",
                    PinLock::Size => "size",
                },
                PinLock::label,
                |s: &mut Settings, v: PinLock| {
                    if s.pin.lock != v {
                        s.pin.lock = v;
                        true
                    } else {
                        false
                    }
                },
            ),
            self.pin_toggle_row(
                cx,
                "pin-double-close",
                "双击关闭贴图",
                "在贴图窗口空白区域双击时关闭当前贴图。",
                p.double_click_close,
                PinToggle::DoubleClickClose,
            ),
            self.pin_toggle_row(
                cx,
                "pin-thumb-toggle",
                "鼠标切换缩略图",
                "按住左键时点击右键，可在原图与缩略图之间切换。",
                p.thumb_toggle,
                PinToggle::ThumbToggle,
            ),
            widgets::row("滚轮缩放步长", "每次滚轮缩放调整的百分比，范围 1-50。").child(
                widgets::control(div().w(px(90.)).child(self.pin_page.wheel_step.clone())),
            ),
            self.pin_toggle_row(
                cx,
                "pin-close-confirm",
                "关闭时确认",
                "关闭贴图前弹出确认提示，避免误关。",
                p.close_confirm,
                PinToggle::CloseConfirm,
            ),
            widgets::row(
                "关闭历史保留数量",
                "关闭的贴图可通过快捷键逐张恢复，最多保留 200 张，0 表示不记录。",
            )
            .child(widgets::control(
                div().w(px(90.)).child(self.pin_page.close_history.clone()),
            )),
        ];

        rows.push(
            widgets::row("万能贴图类型", "控制万能贴图快捷键可创建的内容类型。").child(
                widgets::control(div().flex().flex_row().gap(px(8.)).children([
                    self.pin_check_box(
                        cx,
                        "pin-universal-text",
                        "文本贴图",
                        p.universal_text,
                        PinToggle::UniversalText,
                    ),
                    self.pin_check_box(
                        cx,
                        "pin-universal-file",
                        "文件贴图",
                        p.universal_file,
                        PinToggle::UniversalFile,
                    ),
                    self.pin_check_box(
                        cx,
                        "pin-universal-image",
                        "图片贴图",
                        p.universal_image,
                        PinToggle::UniversalImage,
                    ),
                ])),
            ),
        );
        rows.push(self.pin_toggle_row(
            cx,
            "pin-auto-recognize",
            "自动识别文字",
            "新建图片贴图后自动识别文字。",
            p.auto_recognize,
            PinToggle::AutoRecognize,
        ));
        rows.push(self.pin_toggle_row(
            cx,
            "pin-auto-copy",
            "自动复制到剪贴板",
            "贴图创建成功后，自动把贴图图片复制到剪贴板。",
            p.auto_copy,
            PinToggle::AutoCopy,
        ));
        rows.push(self.enum_select_row(
            cx,
            SelectId::PinGroupSwitch,
            "切换分组时",
            "切换一个分组时，其他已显示分组的处理方式。",
            p.group_switch,
            &PinGroupSwitch::ALL,
            |v| match v {
                PinGroupSwitch::KeepOthers => "keepOthers",
                PinGroupSwitch::HideOthers => "hideOthers",
            },
            PinGroupSwitch::label,
            |s: &mut Settings, v: PinGroupSwitch| {
                if s.pin.group_switch != v {
                    s.pin.group_switch = v;
                    // 切回「保留其他分组」时，之前被隐藏的窗口必须立刻恢复。
                    if v != PinGroupSwitch::HideOthers {
                        crate::pin::restore_all_hidden();
                    }
                    true
                } else {
                    false
                }
            },
        ));
        rows.push(self.enum_select_row(
            cx,
            SelectId::PinAutoJoin,
            "新贴图自动加入分组",
            "新建贴图时是否自动加入当前分组。",
            p.auto_join_group,
            &PinAutoJoin::ALL,
            |v| match v {
                PinAutoJoin::None => "none",
                PinAutoJoin::Current => "current",
            },
            PinAutoJoin::label,
            |s: &mut Settings, v: PinAutoJoin| {
                if s.pin.auto_join_group != v {
                    s.pin.auto_join_group = v;
                    true
                } else {
                    false
                }
            },
        ));
        rows.push(
            widgets::row("贴图分组管理", "创建和管理贴图分组。").child(widgets::control(
                widgets::button("pin-manage-groups", "管理分组...").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.ok("把一张贴图拖到另一张贴图上即可成组；无需单独管理窗口");
                        cx.notify();
                    }),
                ),
            )),
        );
        rows.push(
            widgets::row(
                "自定义工具栏",
                "贴图编辑沿用「截屏 → 工具栏按钮」的显隐设置。",
            )
            .child(widgets::control(
                widgets::button("pin-goto-toolbar", "打开截屏设置").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.go_page(Page::Screenshot, window, cx)),
                ),
            )),
        );
        rows.push(self.enum_select_row(
            cx,
            SelectId::PinToolbarPosition,
            "工具栏位置",
            "选择跟随贴图、记住位置，或固定在贴图所在屏幕的顶部/底部。",
            p.toolbar_position,
            &ToolbarPosition::ALL,
            ToolbarPosition::id,
            ToolbarPosition::label,
            |s: &mut Settings, v: ToolbarPosition| {
                if s.pin.toolbar_position != v {
                    s.pin.toolbar_position = v;
                    true
                } else {
                    false
                }
            },
        ));
        rows.push(self.enum_select_row(
            cx,
            SelectId::PinPanelPosition,
            "参数面板位置",
            "选择跟随贴图、记住位置，或固定在贴图所在屏幕的左侧/右侧。",
            p.panel_position,
            &crate::config::PanelPosition::ALL,
            crate::config::PanelPosition::id,
            crate::config::PanelPosition::label,
            |s: &mut Settings, v: crate::config::PanelPosition| {
                if s.pin.panel_position != v {
                    s.pin.panel_position = v;
                    true
                } else {
                    false
                }
            },
        ));
        rows.push(self.enum_select_row(
            cx,
            SelectId::PinZoomMode,
            "缩放模式",
            "选择贴图缩放时保持左上角或中心位置不变。",
            p.zoom_mode,
            &PinZoomMode::ALL,
            |v| match v {
                PinZoomMode::TopLeft => "topLeft",
                PinZoomMode::Center => "center",
            },
            PinZoomMode::label,
            |s: &mut Settings, v: PinZoomMode| {
                if s.pin.zoom_mode != v {
                    s.pin.zoom_mode = v;
                    true
                } else {
                    false
                }
            },
        ));
        widgets::rows(rows)
    }
}
