//! 快捷键页：录制会话代号、录制/取消/落键、热键重新下发、页面渲染。从 settings/mod.rs 原样搬出（S2）。

use super::*;

/// Generation of the hotkey-recording session. Closing the settings window now
/// stops the recorder explicitly, but its 10s timeout task may still be in
/// flight, so it has to check its own validity even after the view that armed it
/// is gone — hence a shared counter rather than the view field alone.
/// `HotkeyState::recording_seq` mirrors it.
static RECORDING_SEQ: AtomicU64 = AtomicU64::new(0);

/// The window's close handler: stop the recorder now and bump the generation so
/// an in-flight timeout task no longer touches recording state.
pub(super) fn stop_recording_on_close() {
    crate::platform::stop_recording();
    RECORDING_SEQ.fetch_add(1, Ordering::SeqCst);
}

/// Long enough to press any combo, short enough that a recorder left running by
/// a closed window cannot keep swallowing keys. See `hook::record_proc`.
const RECORDING_TIMEOUT: Duration = Duration::from_secs(10);

/// Hotkey page state: the live recording session, if any.
pub(super) struct HotkeyState {
    /// Which action is being bound, if any. The recording hook is live for
    /// exactly as long as this is `Some`.
    recording: Option<HotkeyAction>,
    /// Generation of the active recording session, paired with every write to
    /// `recording` so an old timeout cannot kill a newer recording.
    recording_seq: u64,
}

impl HotkeyState {
    pub(super) fn new() -> Self {
        Self {
            recording: None,
            recording_seq: 0,
        }
    }
}

const HOTKEY_ROWS: [(HotkeyAction, &str, &str, &str); 7] = [
    (
        HotkeyAction::Region,
        "hk-region",
        "区域截图",
        "冻结屏幕后框选区域，进入标注工具栏。",
    ),
    (
        HotkeyAction::CopyOnly,
        "hk-copy",
        "仅复制",
        "框选后直接复制到剪贴板，不写文件。",
    ),
    (
        HotkeyAction::Fullscreen,
        "hk-full",
        "全屏截图",
        "抓取当前显示器并保存 PNG。",
    ),
    (
        HotkeyAction::Record,
        "hk-record",
        "录屏",
        "框选区域、点选窗口或按 F 录整屏；录制中再按一次停止。",
    ),
    (
        HotkeyAction::TranslateSelection,
        "hk-translate-selection",
        "划词翻译",
        "复制选中的文字并翻译，结果显示在浮窗里；原文会留在剪贴板。",
    ),
    (
        HotkeyAction::PinClipboard,
        "hk-pin-clipboard",
        "贴图剪贴板内容",
        "直接把剪贴板里的图片、文本或文件创建为始终可见的贴图小窗。",
    ),
    (
        HotkeyAction::PinSelection,
        "hk-pin-selection",
        "万能贴图（选中内容）",
        "复制其它应用中选中的文本、图片或文件，再创建为贴图；文本可阅读选择，文件显示信息卡片。",
    ),
];

/// 录制时接受的热键判定：除 PrtSc 外必须带 Ctrl / Alt / Shift / Win 中至少一个。
/// 裸键会被全局钩子一直吞掉，保存后日常输入全部失灵，必须在录制入口拦下；
/// PrtSc 沿用系统截图键的习惯，允许单独使用。
fn recording_hotkey_acceptable(pressed: Hotkey) -> bool {
    pressed.vk == hotkey::VK_SNAPSHOT || pressed.ctrl || pressed.alt || pressed.shift || pressed.win
}

impl SettingsView {
    /// The LL hook and the RegisterHotKey fallback each hold their own copy of
    /// the bindings; push every reset/recording change to both so it takes
    /// effect without a restart.
    pub(super) fn reapply_hotkeys(&self) {
        crate::platform::apply_bindings(HotkeyBindings::from_settings(&self.settings.hotkeys));
    }

    /// Opens a new recording generation and returns its token. Timers from an
    /// earlier generation become no-ops once the counter moves on.
    fn next_recording_seq(&mut self) -> u64 {
        let seq = RECORDING_SEQ.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        self.hotkeys.recording_seq = seq;
        seq
    }

    fn hotkey_text(&self, action: HotkeyAction) -> SharedString {
        if self.hotkeys.recording == Some(action) {
            return "按下组合键…".into();
        }
        let stored = match action {
            HotkeyAction::Region => &self.settings.hotkeys.region,
            HotkeyAction::CopyOnly => &self.settings.hotkeys.copy_only,
            HotkeyAction::Fullscreen => &self.settings.hotkeys.fullscreen,
            HotkeyAction::Record => &self.settings.hotkeys.record,
            HotkeyAction::TranslateSelection => &self.settings.hotkeys.translate_selection,
            HotkeyAction::PinClipboard => &self.settings.hotkeys.pin_clipboard,
            HotkeyAction::PinSelection => &self.settings.hotkeys.pin_selection,
        };
        match hotkey::parse(stored) {
            Some(h) => hotkey::format(h).into(),
            // Show the raw (bad) string so a hand-edited config can be spotted
            // and corrected here instead of masquerading as "未设置".
            None => stored.clone().into(),
        }
    }

    fn start_recording(&mut self, action: HotkeyAction, cx: &mut Context<Self>) {
        // Clicking the field that is already recording cancels it.
        if self.hotkeys.recording == Some(action) {
            self.cancel_recording(cx);
            return;
        }
        let seq = self.next_recording_seq();
        self.hotkeys.recording = Some(action);
        self.ok("按下新的组合键");
        crate::platform::start_recording();

        // Bounded no matter what happens to this window: the recorder swallows
        // bindable keys while it runs, so it must never outlive a stuck UI.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RECORDING_TIMEOUT).await;
            // A superseded timer must not tear down a newer recording — not
            // even when the view that armed it has been dropped in the meantime.
            if RECORDING_SEQ.load(Ordering::SeqCst) != seq {
                return;
            }
            crate::platform::stop_recording();
            let _ = this.update(cx, |view, cx| {
                if view.hotkeys.recording_seq != seq || view.hotkeys.recording != Some(action) {
                    return;
                }
                view.hotkeys.recording = None;
                view.next_recording_seq();
                view.fail("录制超时，快捷键未改动");
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        crate::platform::stop_recording();
        self.hotkeys.recording = None;
        self.next_recording_seq();
        self.status = SharedString::default();
        self.status_error = false;
        cx.notify();
    }

    pub(super) fn hotkey_recorded(&mut self, pressed: Hotkey, cx: &mut Context<Self>) {
        let Some(action) = self.hotkeys.recording.take() else {
            crate::platform::stop_recording();
            self.next_recording_seq();
            return;
        };
        crate::platform::stop_recording();
        self.next_recording_seq();

        // 裸键（如单独按 A）一旦保存，全局钩子会吞掉系统里每一次该按键。
        // hook 侧解析入口也会拒绝裸键，这里在录制入口再拦一道：PrtSc
        // 可单独使用，其余组合至少要有 Ctrl / Alt / Shift / Win。
        // 这里直接退出录制，与 10 秒超时的收尾方式保持一致。
        if !recording_hotkey_acceptable(pressed) {
            self.fail("热键至少需要 Ctrl / Alt / Shift / Win 中的一个（PrtSc 除外）");
            cx.notify();
            return;
        }

        let text = hotkey::format(pressed);
        // Two actions on one combo means one of them silently never fires.
        // Compare the effective bindings, not the raw strings: a bad string
        // falls back to its default in `from_settings`, and that default can
        // still clash with the combo just recorded.
        let bindings = HotkeyBindings::from_settings(&self.settings.hotkeys);
        let clash = [
            HotkeyAction::Region,
            HotkeyAction::CopyOnly,
            HotkeyAction::Fullscreen,
            HotkeyAction::Record,
            HotkeyAction::TranslateSelection,
            HotkeyAction::PinClipboard,
            HotkeyAction::PinSelection,
        ]
        .into_iter()
        .find(|other| *other != action && bindings.binding_for(*other) == pressed);

        if let Some(other) = clash {
            let name = HOTKEY_ROWS
                .iter()
                .find(|(a, _, _, _)| *a == other)
                .map(|(_, _, title, _)| *title)
                .unwrap_or("另一项");
            self.fail(format!("{text} 已被「{name}」占用"));
            cx.notify();
            return;
        }

        match action {
            HotkeyAction::Region => self.settings.hotkeys.region = text.clone(),
            HotkeyAction::CopyOnly => self.settings.hotkeys.copy_only = text.clone(),
            HotkeyAction::Fullscreen => self.settings.hotkeys.fullscreen = text.clone(),
            HotkeyAction::Record => self.settings.hotkeys.record = text.clone(),
            HotkeyAction::TranslateSelection => {
                self.settings.hotkeys.translate_selection = text.clone()
            }
            HotkeyAction::PinClipboard => self.settings.hotkeys.pin_clipboard = text.clone(),
            HotkeyAction::PinSelection => self.settings.hotkeys.pin_selection = text.clone(),
        }
        let saved = self.persist(cx);
        // 保存失败时 persist 已写入「设置保存失败」，磁盘上仍是旧绑定；此时若
        // 照旧 reapply，热键会即时变成新值，UI 报错但运行时已生效，重启又回退。
        // 失败时也不取走 fallback 注册失败记录——本次根本没有触发重注册。
        if saved {
            self.reapply_hotkeys();
            // fallback 模式（LL hook 装不上）下 RegisterHotKey 可能被别的程序占用：
            // 旧代码丢弃 Result 仍提示绑定成功。这里把真实失败显示出来；LL 模式
            // 没有走 RegisterHotKey，查询为 None，文案不变。
            if let Some(detail) = hotkey::take_fallback_register_failure() {
                self.fail(format!("热键被其它程序占用，未生效：{detail}"));
            } else if self.status.is_empty() {
                self.ok(format!("已设为 {text}"));
            }
        }
        cx.notify();
    }

    pub(super) fn page_hotkey(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut items: Vec<gpui::Div> = Vec::new();
        for (action, id, title, desc) in HOTKEY_ROWS {
            let recording = self.hotkeys.recording == Some(action);
            let mut field = widgets::hotkey_field(id, self.hotkey_text(action), recording)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.start_recording(action, cx);
                    }),
                );
            if recording {
                field = field.child(widgets::cancel_button("hk-cancel").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.cancel_recording(cx);
                    }),
                ));
            }
            items.push(widgets::row(title, desc).child(widgets::control(field)));
        }
        div()
            .flex()
            .flex_col()
            .child(widgets::rows(items))
            .child(widgets::hint(
                "点击右侧方框后按下组合键。录制期间截图不会触发；再点一次或等待 10 秒即取消。",
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_rejects_bare_keys_except_prtsc() {
        let bare_a = Hotkey::new(false, false, false, false, hotkey::VK_A);
        let prtsc = Hotkey::new(false, false, false, false, hotkey::VK_SNAPSHOT);
        let ctrl_a = Hotkey::new(true, false, false, false, hotkey::VK_A);
        let alt_a = Hotkey::new(false, true, false, false, hotkey::VK_A);
        let shift_a = Hotkey::new(false, false, true, false, hotkey::VK_A);
        let win_a = Hotkey::new(false, false, false, true, hotkey::VK_A);

        assert!(
            !recording_hotkey_acceptable(bare_a),
            "裸 A 必须拒绝，否则全局钩子会吞掉日常输入"
        );
        assert!(recording_hotkey_acceptable(prtsc), "PrtSc 是唯一允许的裸键");
        assert!(recording_hotkey_acceptable(ctrl_a), "Ctrl 组合可用");
        assert!(recording_hotkey_acceptable(alt_a), "Alt 组合可用");
        assert!(recording_hotkey_acceptable(shift_a), "Shift 组合可用");
        assert!(recording_hotkey_acceptable(win_a), "Win 组合可用");
    }
}
