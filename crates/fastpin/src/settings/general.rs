//! 通用 / 外观 / 资源 / 数据 等小页面：语言、主题、开机自启与管理员运行、模型目录、数据与日志目录，以及未支持页面的占位。从 settings/mod.rs 原样搬出（S9）。

use super::*;

pub(super) const LANGUAGES: [(&str, &str); 3] =
    [("zh-CN", "简体中文"), ("en", "English"), ("ja", "日本語")];

/// Data page state.
pub(super) struct DataState {
    /// 数据页「清空历史」的两击确认。与历史页的 `HistoryState::confirm_clear`
    /// 分开，避免两个页面的状态串到一起。
    pub(super) confirm_clear: bool,
    /// Sizes for the Data page, sampled when the window opens and after a
    /// cleanup — never on every frame.
    data_bytes: u64,
    log_bytes: u64,
}

impl DataState {
    pub(super) fn new() -> Self {
        let (data_bytes, log_bytes) = SettingsView::storage_sizes();
        Self {
            confirm_clear: false,
            data_bytes,
            log_bytes,
        }
    }
}

impl SettingsView {
    fn storage_sizes() -> (u64, u64) {
        let data = system::data_dir()
            .map(|p| system::dir_size(&p))
            .unwrap_or(0);
        let logs = crate::perf::log_dir()
            .map(|p| system::dir_size(&p))
            .unwrap_or(0);
        (data, logs)
    }

    pub(super) fn language_label(&self) -> SharedString {
        let code = self.settings.translation.target_language.trim();
        match LANGUAGES.iter().find(|(c, _)| *c == code) {
            Some((c, name)) => format!("{name} ({c})").into(),
            // A code typed into settings.json by hand still shows as itself.
            None if code.is_empty() => "未设置".into(),
            None => code.to_string().into(),
        }
    }

    pub(super) fn set_language(&mut self, code: &str, cx: &mut Context<Self>) {
        self.open_select = None;
        if self.settings.translation.target_language != code {
            self.settings.translation.target_language = code.to_string();
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn appearance_label(&self) -> SharedString {
        let id = self.settings.appearance.trim();
        self.theme_options
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(id))
            .map(|(_, label)| label.clone())
            // 手工编辑的设置值没有对应选项时，原样显示，方便发现拼写错误。
            .unwrap_or_else(|| id.to_string())
            .into()
    }

    /// Appearance switch: save first, then push the theme into gpui-kit and
    /// refresh every window so the toolbar and this window repaint together.
    /// `name` 是 registry 里的主题注册名；未知值在 `theme::set_appearance` 里回退默认浅色。
    fn set_appearance(&mut self, name: &str, cx: &mut Context<Self>) {
        self.open_select = None;
        if !self.settings.appearance.eq_ignore_ascii_case(name) {
            self.settings.appearance = name.to_string();
            theme::set_appearance(cx, name);
            self.persist(cx);
        } else {
            cx.notify();
        }
    }

    fn set_autostart(&mut self, cx: &mut Context<Self>) {
        let want = !self.autostart;
        match system::set_autostart(want, self.settings.run_as_admin) {
            Ok(()) => {
                self.status = SharedString::default();
                self.status_error = false;
            }
            Err(e) => self.fail(format!("开机启动设置失败：{e}")),
        }
        // Re-read rather than assume: the registry / task scheduler is the truth.
        self.autostart = system::autostart_enabled();
        cx.notify();
    }

    fn set_run_as_admin(&mut self, cx: &mut Context<Self>) {
        let want = !self.settings.run_as_admin;
        // 若开机启动已开启，必须按新模式重建注册项：普通 Run 键无法提权，
        // 管理员模式要用最高权限计划任务，两者不能同时存在。
        if self.autostart {
            if let Err(e) = system::set_autostart(true, want) {
                self.fail(format!("开机启动权限设置失败：{e}"));
                cx.notify();
                return;
            }
            self.autostart = system::autostart_enabled();
        }
        self.settings.run_as_admin = want;
        if self.persist(cx) {
            self.ok(if want {
                "已开启以管理员启动，下次启动生效"
            } else {
                "已关闭以管理员启动，下次启动生效"
            });
        }
        cx.notify();
    }

    fn choose_models_dir(&mut self, cx: &mut Context<Self>) {
        let start = self
            .settings
            .ocr
            .models_dir
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        match system::pick_folder(&start) {
            Ok(None) => {}
            Ok(Some(dir)) => {
                // 目录里的模型文件可能还不齐，但设置本身要立刻生效。资源页
                // 用的是缓存快照（不是每次渲染重算），所以改完必须主动刷新。
                self.settings.ocr.models_dir = Some(dir);
                self.persist(cx);
                // 已加载的引擎最长会缓存 60 秒旧模型，换目录必须立刻失效。
                crate::ocr::invalidate_engine();
                self.refresh_engine_status(true, cx);
            }
            Err(e) => {
                self.fail(format!("{e}"));
                cx.notify();
            }
        }
    }

    fn clear_models_dir(&mut self, cx: &mut Context<Self>) {
        if self.settings.ocr.models_dir.take().is_some() {
            self.persist(cx);
            // 清除目录后下一次识别必须重新按默认位置加载，不能用缓存的旧模型。
            crate::ocr::invalidate_engine();
            self.refresh_engine_status(true, cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn open_folder(
        &mut self,
        dir: crate::error::Result<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let result = dir.and_then(|path| system::open_folder(&path));
        if let Err(e) = result {
            self.fail(format!("{e}"));
        }
        cx.notify();
    }

    fn clear_logs(&mut self, cx: &mut Context<Self>) {
        match system::clear_logs() {
            Ok(0) => self.ok("没有可清理的日志"),
            Ok(n) => self.ok(format!("已清理 {n} 个日志文件")),
            Err(e) => self.fail(format!("清理失败：{e}")),
        }
        let (data, logs) = Self::storage_sizes();
        self.data.data_bytes = data;
        self.data.log_bytes = logs;
        cx.notify();
    }

    pub(super) fn page_general(&self, cx: &mut Context<Self>) -> impl IntoElement {
        widgets::rows(vec![
            widgets::row(
                "开机启动",
                format!(
                    "登录 Windows 后自动在托盘中运行 {}，写入当前用户的 Run 注册表项。",
                    crate::APP_NAME
                ),
            )
            .child(widgets::control(
                widgets::toggle("autostart", self.autostart).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.set_autostart(cx)),
                ),
            )),
            widgets::row(
                "以管理员启动",
                "勾选后，手动启动会弹出 UAC 提示并以管理员权限运行；开机启动改用最高权限计划任务。重启程序后生效。",
            )
            .child(widgets::control(
                widgets::toggle("run-as-admin", self.settings.run_as_admin).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.set_run_as_admin(cx)),
                ),
            )),
            widgets::unsupported_row("界面语言", "当前版本仅提供简体中文界面。"),
        ])
    }

    pub(super) fn page_appearance(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.settings.appearance.trim();
        let rows = self
            .theme_options
            .iter()
            .map(|(id, label)| {
                // 监听器要求 'static，把借用自 self 的 id / 标签各克隆一份。
                let id = id.clone();
                let label = label.clone();
                widgets::select_option(
                    SharedString::from(format!("appearance-{id}")),
                    label,
                    current.eq_ignore_ascii_case(&id),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_appearance(&id, cx)),
                )
            })
            .collect();
        let select = self.select_row(
            cx,
            SelectId::Appearance,
            "外观模式",
            "选择界面主题（gpui-kit 内置主题），立即生效并保存。",
            self.appearance_label(),
            rows,
        );
        div()
            .flex()
            .flex_col()
            .child(widgets::rows(vec![select]))
            .child(widgets::hint(
                "主题立即生效并保存：截图工具栏、弹层、贴图工具栏和本窗口会一起切换。",
            ))
    }

    pub(super) fn page_resources(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Sampled on window open, on entering this page, and via 刷新 — never
        // on every frame (engine_status does a full Settings clone + file I/O).
        let engine = self.engine.snapshot();
        let models: SharedString = match &self.settings.ocr.models_dir {
            Some(p) => p.display().to_string().into(),
            None => format!("默认：{}", engine.default_dir).into(),
        };
        // OCR 识别引擎：本地识别，或某条在「云服务」页保存的 API（把图片发给
        // 多模态模型）。API 列表与这里共用 `settings.translation.apis`，在云服务
        // 页增删记录后这里的下拉下一帧就会跟着变。
        let ocr_engine = self.api_engine_row(
            cx,
            SelectId::OcrProvider,
            "OCR 识别引擎",
            "本地识别使用下面的模型，截图不会离开这台机器；选择某条在「云服务」页保存的 API 则云端识别，把图片发给多模态模型。",
            self.settings.ocr.provider,
            &self.settings.ocr.api_id,
            "本地识别",
            Self::set_ocr_engine,
        );
        div()
            .flex()
            .flex_col()
            .child(widgets::rows(vec![
                ocr_engine,
                widgets::row("本地模型", "本地识别使用的模型是否齐全。").child(
                    widgets::control(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(div().w(px(7.)).h(px(7.)).rounded(theme::radius_full()).bg(
                                if engine.available {
                                    theme::success()
                                } else {
                                    // Grey, not red: a missing optional model is
                                    // an "not installed" state, not a failure.
                                    theme::secondary_fg()
                                },
                            ))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme::secondary_fg())
                                    .child(engine.label),
                            )
                            .child(widgets::button("engine-refresh", "刷新").on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.refresh_engine_status(false, cx)),
                            )),
                    ),
                ),
                widgets::stack(
                    "模型目录",
                    "默认使用程序安装位置的 models\\ocr；这里可覆盖为其它目录。",
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.))
                        .child(widgets::path_line(models).flex_1().min_w(px(0.)))
                        .child(widgets::button("models-pick", "更改").on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.choose_models_dir(cx)),
                        ))
                        .child(
                            widgets::icon_button("models-clear", "settings/close.svg")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| this.clear_models_dir(cx)),
                                ),
                        ),
                ),
            ]))
            .child(widgets::hint(format!(
                "当前生效目录：{}；需要检测、识别与字典三个模型文件同时存在且非空，文字识别才可用。翻译相关的引擎、目标语言与本地翻译模型均在「翻译」页设置。",
                engine.dir
            )))
    }

    /// 「本地翻译模型档位」下拉：轻量・仅中英（Haidass 143M）/ 标准・多语言
    /// （Hy-MT3 1.8B）。切换后停掉旧档的服务，页面按新档重新显示下载状态。
    pub(super) fn local_mt_tier_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let profiles = crate::local_mt::profile::PROFILES;
        let current = crate::local_mt::current_profile().tier;
        let rows = profiles
            .iter()
            .filter(|p| p.available)
            .map(|p| {
                let tier = p.tier;
                widgets::select_option(
                    SharedString::from(format!("local-mt-tier-{tier}")),
                    p.label,
                    current == tier,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.open_select = None;
                        if this.settings.translation.local.tier != tier {
                            this.settings.translation.local.tier = tier.to_string();
                            // 换档后旧服务不能再复用：停掉它，下次翻译按新档拉起。
                            crate::local_mt::shutdown();
                            this.persist(cx);
                        }
                        cx.notify();
                    }),
                )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::LocalMtTier,
            "本地翻译模型",
            "轻量・仅中英（Haidass 143M，约 188 MB）或标准・多语言（Hy-MT3 1.8B，约 1.9 GB）。切换后需下载所选模型；译文在本机生成，原文不联网。",
            crate::local_mt::current_profile().label.into(),
            rows,
        )
    }

    /// 「本地翻译模型」行：状态点 + 文字 + 下载 / 取消 / 刷新。
    pub(super) fn local_mt_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let profile = crate::local_mt::current_profile();
        let state = crate::local_mt::status(profile);
        let dot = match &state {
            crate::local_mt::InstallState::Installed => theme::success(),
            crate::local_mt::InstallState::Error(_) => theme::danger(),
            crate::local_mt::InstallState::MissingCrt(_) => theme::danger(),
            _ => theme::secondary_fg(),
        };
        let busy = matches!(
            state,
            crate::local_mt::InstallState::Downloading { .. }
                | crate::local_mt::InstallState::Verifying
        );
        let button = if busy {
            widgets::button("local-mt-cancel", "取消").on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    crate::local_mt::cancel_install();
                    cx.notify();
                }),
            )
        } else if matches!(state, crate::local_mt::InstallState::MissingCrt(_)) {
            // 只在浏览器里打开微软官方下载链接，由用户自己运行安装；装好后设置页
            // 下次重绘就会重新检测（检测结果只缓存 2 秒）。
            widgets::primary_button("local-mt-crt", "获取运行库").on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    if let Err(e) =
                        crate::settings::system::open_url(crate::local_mt::crt::REDIST_URL)
                    {
                        crate::perf::log_app(&format!("local_mt: open redist url: {e}"));
                    }
                    crate::local_mt::clear_error();
                    cx.notify();
                }),
            )
        } else if state == crate::local_mt::InstallState::Installed {
            widgets::button("local-mt-refresh", "刷新").on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    crate::local_mt::clear_error();
                    cx.notify();
                }),
            )
        } else {
            let label = if matches!(state, crate::local_mt::InstallState::Error(_)) {
                "重试"
            } else {
                "下载"
            };
            widgets::primary_button("local-mt-download", label).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    crate::local_mt::clear_error();
                    crate::local_mt::start_install(crate::local_mt::current_profile());
                    this.start_local_mt_poll(cx);
                    cx.notify();
                }),
            )
        };
        let label: SharedString = state.label().into();
        widgets::row("模型安装状态", profile.label).child(widgets::control(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .max_w(px(360.))
                .child(
                    div()
                        .flex_none()
                        .w(px(7.))
                        .h(px(7.))
                        .rounded(theme::radius_full())
                        .bg(dot),
                )
                .child(
                    div()
                        .min_w(px(0.))
                        .text_size(px(12.))
                        .text_color(theme::secondary_fg())
                        .child(label),
                )
                .child(button),
        ))
    }

    /// 「本地翻译方向」下拉：自动 / 译成中文 / 译成英文。
    pub(super) fn local_mt_direction_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        const OPTIONS: [(&str, &str); 3] = [
            ("auto", "自动（中⇄英）"),
            ("zh-CN", "总是译成简体中文"),
            ("en", "总是译成英文"),
        ];
        let current = self.settings.translation.local.direction.clone();
        let current_label = OPTIONS
            .iter()
            .find(|(k, _)| *k == current)
            .map_or(OPTIONS[0].1, |(_, l)| *l);
        let rows = OPTIONS
            .iter()
            .map(|&(key, label)| {
                widgets::select_option(
                    SharedString::from(format!("local-mt-dir-{key}")),
                    label,
                    current_label == label,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.open_select = None;
                        if this.settings.translation.local.direction != key {
                            this.settings.translation.local.direction = key.to_string();
                            this.persist(cx);
                        }
                        cx.notify();
                    }),
                )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::LocalMtDirection,
            "本地翻译方向",
            "自动：中文译成英文，其他语言译成简体中文。轻量档只支持中英，其他语言会提示不支持；标准档支持多语言。不会改用云端。",
            current_label.into(),
            rows,
        )
    }

    /// 「本地模型空闲卸载」下拉：本地 OCR 与本地翻译共用一个时长。
    pub(super) fn local_model_idle_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let current =
            crate::config::local_model_idle_choice(self.settings.local_model_idle_seconds);
        let rows = crate::config::LOCAL_MODEL_IDLE_CHOICES
            .iter()
            .map(|&secs| {
                widgets::select_option(
                    SharedString::from(format!("local-model-idle-{secs}")),
                    idle_label(secs),
                    current == secs,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.open_select = None;
                        if this.settings.local_model_idle_seconds != secs {
                            this.settings.local_model_idle_seconds = secs;
                            // persist 发现值变了会唤醒空闲线程，立即按新时长生效。
                            this.persist(cx);
                        }
                        cx.notify();
                    }),
                )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::LocalModelIdle,
            "本地模型空闲卸载",
            "本地 OCR 与本地翻译模型最后一次使用后多久释放内存。越短越省内存，但下次使用要重新加载（OCR 约 0.2 秒，翻译约 1 秒）。",
            idle_label(current).into(),
            rows,
        )
    }

    /// 下载进行中时每 300 ms 重绘一次本页；下载结束或离开本页就停。
    pub(super) fn start_local_mt_poll(&mut self, cx: &mut Context<Self>) {
        if self.local_mt_poll || !crate::local_mt::installing() {
            return;
        }
        self.local_mt_poll = true;
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                let keep = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        let keep = this.page == Page::Translation && crate::local_mt::installing();
                        if !keep {
                            this.local_mt_poll = false;
                        }
                        keep
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn page_data(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let path_of = |p: crate::error::Result<std::path::PathBuf>| -> SharedString {
            match p {
                Ok(p) => p.display().to_string().into(),
                Err(_) => "LOCALAPPDATA 未设置".into(),
            }
        };
        let usage: SharedString = format!(
            "数据 {} · 日志 {}",
            model::human_size(self.data.data_bytes),
            model::human_size(self.data.log_bytes)
        )
        .into();

        let mut rows = vec![
            widgets::row("数据目录", "settings.json 所在位置。").child(widgets::control(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .w(px(360.))
                    .child(
                        widgets::path_line(path_of(system::data_dir()))
                            .flex_1()
                            .min_w(px(0.)),
                    )
                    .child(
                        widgets::icon_button("open-data", "settings/folder.svg").on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.open_folder(system::data_dir(), cx);
                            }),
                        ),
                    ),
            )),
            widgets::row("日志目录", "perf.log 等运行日志所在位置。").child(widgets::control(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .w(px(360.))
                    .child(
                        widgets::path_line(path_of(crate::perf::log_dir()))
                            .flex_1()
                            .min_w(px(0.)),
                    )
                    .child(
                        widgets::icon_button("open-logs", "settings/folder.svg").on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.open_folder(crate::perf::log_dir(), cx);
                            }),
                        ),
                    ),
            )),
            widgets::row("存储占用", "数据目录与日志目录当前占用的空间。")
                .child(widgets::control(widgets::muted_text(usage))),
            widgets::row("清理日志", "删除运行日志，不影响设置和截图。").child(widgets::control(
                widgets::button("clear-logs", "清理").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.clear_logs(cx)),
                ),
            )),
        ];
        // The standalone History page was folded in here: keeping its controls
        // next to the other storage data means one place to manage what the app
        // keeps on disk.
        rows.extend(self.history_rows(cx));
        widgets::rows(rows)
    }
}

/// 「本地模型空闲卸载」各档位的显示文字。
fn idle_label(secs: u32) -> &'static str {
    match secs {
        0 => "用完立即卸载",
        30 => "30 秒",
        60 => "1 分钟",
        300 => "5 分钟",
        900 => "15 分钟",
        _ => "1 分钟",
    }
}
