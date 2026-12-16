//! 「录屏」页：录屏组件（FFmpeg）状态、编码器、帧率、画质、声音、倒计时、
//! 保存位置、文件名、停止后动作、录制框。配置键都在 `record` 组（serde 默认值，
//! 旧配置无需迁移）；录屏热键在「快捷键」页。

use super::*;
use crate::config::RecordFormat;
use crate::record::cmdline::{Encoder, Quality};
use crate::record::ffmpeg;

/// 录屏页状态：文件名模板输入框、下载 / 探测进度刷新循环。
pub(super) struct RecordState {
    pub(super) filename: Entity<TextInput>,
    poll: bool,
}

impl RecordState {
    pub(super) fn new(
        settings: &Settings,
        cx: &mut Context<SettingsView>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let filename = cx.new(|cx| {
            TextInput::new(
                cx,
                settings.record.filename_template.clone(),
                crate::config::DEFAULT_RECORD_FILENAME_TEMPLATE,
                false,
            )
        });
        // 原样保存（空白也保存）：命名时空白按默认模板处理。
        subscriptions.push(cx.observe(&filename, |this, input, cx| {
            let value = input.read(cx).text().to_string();
            if this.settings.record.filename_template != value {
                this.settings.record.filename_template = value;
                this.persist(cx);
            }
        }));
        Self {
            filename,
            poll: false,
        }
    }
}

const AFTER_STOP: [(&str, &str); 3] = [
    ("notify", "弹出提示（打开文件夹 / 复制文件）"),
    ("openFolder", "打开所在文件夹"),
    ("copyFile", "复制文件到剪贴板"),
];

const COUNTDOWNS: [(u32, &str); 3] = [(0, "不倒计时"), (3, "3 秒"), (5, "5 秒")];

impl SettingsView {
    /// 下载或探测进行中时每 300 ms 重绘；结束或离开本页就停。
    pub(super) fn start_record_poll(&mut self, cx: &mut Context<Self>) {
        if self.record.poll || !(ffmpeg::installing() || ffmpeg::probing()) {
            return;
        }
        self.record.poll = true;
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                let keep = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        let keep = this.page == Page::Record
                            && (ffmpeg::installing() || ffmpeg::probing());
                        if !keep {
                            this.record.poll = false;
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

    fn record_component_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let state = ffmpeg::status();
        let dot = match &state {
            ffmpeg::InstallState::Installed => theme::success(),
            ffmpeg::InstallState::Error(_) => theme::danger(),
            _ => theme::secondary_fg(),
        };
        let button = if state.busy() {
            widgets::button("rec-ffmpeg-cancel", "取消").on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    ffmpeg::cancel_install();
                    cx.notify();
                }),
            )
        } else if state == ffmpeg::InstallState::Installed {
            widgets::button(
                "rec-ffmpeg-probe",
                if ffmpeg::probing() {
                    "检测中…"
                } else {
                    "重新检测编码器"
                },
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if !ffmpeg::probing() {
                        ffmpeg::reprobe_async();
                        this.start_record_poll(cx);
                    }
                    cx.notify();
                }),
            )
        } else {
            let label = if matches!(state, ffmpeg::InstallState::Error(_)) {
                "重试"
            } else {
                "下载"
            };
            widgets::primary_button("rec-ffmpeg-download", label).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    ffmpeg::clear_error();
                    ffmpeg::start_install();
                    this.start_record_poll(cx);
                    cx.notify();
                }),
            )
        };
        let label: SharedString = state.label().into();
        widgets::row(
            "录屏组件",
            "FFmpeg 录屏组件的安装状态；首次使用需下载约 39 MB，可取消、重试。",
        )
        .child(widgets::control(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .max_w(px(380.))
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

    fn record_encoder_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let probe = ffmpeg::cached_probe();
        let current = self.settings.record.encoder.clone();
        let auto_label: String = match probe.as_ref().and_then(|p| p.best()) {
            Some(e) => format!("自动（{}）", e.label()),
            None => "自动".into(),
        };
        let mut options: Vec<(String, String)> = vec![("auto".into(), auto_label.clone())];
        for e in Encoder::PROBE_ORDER {
            let usable = probe.as_ref().is_none_or(|p| p.working.contains(&e));
            let label = if usable {
                e.label().to_string()
            } else {
                format!("{}（不可用）", e.label())
            };
            options.push((e.key().into(), label));
        }
        let current_label = options
            .iter()
            .find(|(k, _)| *k == current)
            .map_or(auto_label, |(_, l)| l.clone());
        let rows = options
            .into_iter()
            .map(|(key, label)| {
                let selected = key == current;
                widgets::select_option(
                    SharedString::from(format!("rec-enc-{key}")),
                    label,
                    selected,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.open_select = None;
                        if this.settings.record.encoder != key {
                            this.settings.record.encoder = key.clone();
                            this.persist(cx);
                        }
                        cx.notify();
                    }),
                )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::RecordEncoder,
            "编码器",
            "自动：按 NVIDIA → Intel → AMD → Media Foundation → x264 软件编码的顺序选第一个可用的；也可手动指定。",
            current_label.into(),
            rows,
        )
    }

    fn record_fps_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let current = self.settings.record.fps_choice();
        let rows = crate::config::RECORD_FPS_CHOICES
            .iter()
            .map(|&fps| {
                widgets::select_option(
                    SharedString::from(format!("rec-fps-{fps}")),
                    format!("{fps} 帧/秒"),
                    fps == current,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.open_select = None;
                        if this.settings.record.fps != fps {
                            this.settings.record.fps = fps;
                            this.persist(cx);
                        }
                        cx.notify();
                    }),
                )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::RecordFps,
            "帧率",
            "每秒录制的帧数：15 / 24 / 30 / 60。",
            format!("{current} 帧/秒").into(),
            rows,
        )
    }

    fn record_quality_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let current = Quality::from_key(&self.settings.record.quality);
        let rows = Quality::ALL
            .iter()
            .map(|&q| {
                widgets::select_option(
                    SharedString::from(format!("rec-q-{}", q.key())),
                    q.label(),
                    q == current,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.open_select = None;
                        if this.settings.record.quality != q.key() {
                            this.settings.record.quality = q.key().into();
                            this.persist(cx);
                        }
                        cx.notify();
                    }),
                )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::RecordQuality,
            "画质",
            "流畅文件最小，高清最清晰；硬件编码器的实际码率因显卡而异。",
            current.label().into(),
            rows,
        )
    }

    fn record_countdown_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let current = self.settings.record.countdown_choice();
        let current_label = COUNTDOWNS
            .iter()
            .find(|(v, _)| *v == current)
            .map_or("3 秒", |(_, l)| *l);
        let rows = COUNTDOWNS
            .iter()
            .map(|&(v, label)| {
                widgets::select_option(
                    SharedString::from(format!("rec-cd-{v}")),
                    label,
                    v == current,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.open_select = None;
                        if this.settings.record.countdown != v {
                            this.settings.record.countdown = v;
                            this.persist(cx);
                        }
                        cx.notify();
                    }),
                )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::RecordCountdown,
            "倒计时",
            "开始录制前的倒计时，期间按 Esc 取消。",
            current_label.into(),
            rows,
        )
    }

    fn record_format_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let current = self.settings.record.format_choice();
        self.enum_select_row(
            cx,
            SelectId::RecordFormat,
            "导出格式",
            "MP4 保留声音与完整画质；GIF / WebP 导出无声动图，会自动限制帧率和宽度以控制体积。",
            current,
            &RecordFormat::ALL,
            RecordFormat::key,
            RecordFormat::label,
            |s, f| {
                if s.record.format != f.key() {
                    s.record.format = f.key().into();
                    true
                } else {
                    false
                }
            },
        )
    }

    fn record_after_stop_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        let current = self.settings.record.after_stop.clone();
        let current_label = AFTER_STOP
            .iter()
            .find(|(k, _)| *k == current)
            .map_or(AFTER_STOP[0].1, |(_, l)| *l);
        let rows = AFTER_STOP
            .iter()
            .map(|&(key, label)| {
                widgets::select_option(
                    SharedString::from(format!("rec-after-{key}")),
                    label,
                    current_label == label,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.open_select = None;
                        if this.settings.record.after_stop != key {
                            this.settings.record.after_stop = key.into();
                            this.persist(cx);
                        }
                        cx.notify();
                    }),
                )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::RecordAfterStop,
            "停止后",
            "停止录制后弹出提示、直接打开所在文件夹，或把文件复制到剪贴板。",
            current_label.into(),
            rows,
        )
    }

    fn record_toggle_row(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        title: &'static str,
        desc: &'static str,
        on: bool,
        set: fn(&mut crate::config::Record, bool),
    ) -> gpui::Div {
        widgets::row(title, desc).child(widgets::control(widgets::toggle(id, on).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                set(&mut this.settings.record, !on);
                this.persist(cx);
            }),
        )))
    }

    fn choose_record_dir(&mut self, cx: &mut Context<Self>) {
        let current = crate::config::record_dir().unwrap_or_default();
        match system::pick_folder(&current) {
            Ok(None) => {}
            Ok(Some(dir)) => {
                self.settings.record.save_dir = Some(dir);
                self.persist(cx);
            }
            Err(e) => {
                self.fail(format!("{e}"));
                cx.notify();
            }
        }
    }

    pub(super) fn page_record(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let r = &self.settings.record;
        let save_dir: SharedString = match crate::config::record_dir() {
            Ok(p) => p.display().to_string().into(),
            Err(e) => format!("{e}").into(),
        };
        let location = widgets::stack(
            "保存位置",
            "录好的文件保存到这里，默认是「视频\\FastPin」。",
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .child(widgets::path_line(save_dir).flex_1().min_w(px(0.)))
                .child(widgets::button("rec-dir-pick", "更改").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.choose_record_dir(cx)),
                ))
                .child(
                    widgets::icon_button("rec-dir-reset", "settings/close.svg").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if this.settings.record.save_dir.is_some() {
                                this.settings.record.save_dir = None;
                                this.persist(cx);
                            }
                        }),
                    ),
                )
                .child(
                    widgets::icon_button("rec-dir-open", "settings/folder.svg").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.open_folder(crate::config::record_dir(), cx);
                        }),
                    ),
                ),
        );
        let probe_text = ffmpeg::probe_label(ffmpeg::cached_probe().as_ref());
        div()
            .flex()
            .flex_col()
            .child(widgets::rows(vec![
                self.record_component_row(cx),
                self.record_encoder_row(cx),
            ]))
            .child(widgets::hint(format!(
                "编码器检测：{probe_text}。录屏组件是 Gyan 构建的 FFmpeg 9.1（GPLv3），从 GitHub 按需下载并校验，保存在 %LOCALAPPDATA%\\FastPin\\runtime，卸载时一并删除。需要 Windows 10 2004 或更新的系统。"
            )))
            .child(widgets::rows(vec![
                self.record_fps_row(cx),
                self.record_quality_row(cx),
                self.record_toggle_row(
                    cx,
                    "rec-cursor",
                    "录制光标",
                    "在录屏画面中显示鼠标指针。",
                    r.show_cursor,
                    |r, v| r.show_cursor = v,
                ),
                self.record_toggle_row(
                    cx,
                    "rec-sys-audio",
                    "系统声音",
                    "录下电脑正在播放的声音；录制中可以在控制条上开关。",
                    r.system_audio,
                    |r, v| r.system_audio = v,
                ),
                self.record_toggle_row(
                    cx,
                    "rec-mic",
                    "麦克风",
                    "录下默认麦克风；录制中可以在控制条上开关。",
                    r.microphone,
                    |r, v| r.microphone = v,
                ),
                self.record_countdown_row(cx),
            ]))
            .child(widgets::group_header("输出"))
            .child(widgets::rows(vec![
                self.record_format_row(cx),
                location,
                widgets::stack(
                    "文件名模板",
                    "支持 {date}、{time}、{datetime}；留空使用默认名称。",
                )
                .child(self.record.filename.clone()),
                self.record_after_stop_row(cx),
                self.record_toggle_row(
                    cx,
                    "rec-frame",
                    "显示录制框",
                    "录制时在区域外侧显示一圈红框；录制框不会被录进画面。",
                    r.show_frame,
                    |r, v| r.show_frame = v,
                ),
            ]))
            .child(widgets::hint(
                "开始录屏：截图工具栏上的「录屏」按钮、快捷键（默认 Ctrl+Alt+R，可在「快捷键」页修改）或托盘菜单。录制中再按一次快捷键停止。",
            ))
    }
}
