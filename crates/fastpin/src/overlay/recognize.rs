//! Recognition on the overlay: OCR / translate / barcode runs, the result
//! panel, and the stale-result sequence that guards them.

use super::*;

/// OCR / translation output: read-only text plus copy, same as the C# panel.
pub(super) struct Panel {
    title: SharedString,
    body: SharedString,
    busy: bool,
    /// 条码结果额外提供「保存 TXT / 打开链接」，与 snow-shot 的结果栏一致。
    save_txt: bool,
    url: Option<String>,
}

const OCR_TITLE: &str = "文字识别";
const TRANSLATE_TITLE: &str = "翻译";
const COPIED_TITLE: &str = "已复制";
const PANEL_W: f32 = 320.;
const PANEL_MAX_H: f32 = 260.;
/// Title row, gaps and padding; the copy button row adds `PANEL_COPY_H`.
const PANEL_CHROME: f32 = 48.;
const PANEL_COPY_H: f32 = 32.;
/// The body scrolls, so even a cramped monitor keeps this much text visible.
const PANEL_MIN_BODY_H: f32 = 48.;
const PANEL_MARGIN: f32 = 4.;

/// OCR / 翻译回执是否还属于当前选区。选区重画或新一轮截图会推进 `result_seq`；
/// 序号不一致的后台结果必须直接丢弃，不能覆盖新选区的面板。
fn should_accept_result(captured_seq: u64, current_seq: u64) -> bool {
    captured_seq == current_seq
}

/// 识别序号前进。选区重画、GPU 重置恢复都用它让在途回执过期。
fn next_result_seq(seq: u64) -> u64 {
    seq.wrapping_add(1)
}

/// 多屏采集中失败的显示器区域 → 用户可见文案。返回 None 表示整张桌面完整。
pub(super) fn missing_regions_warning(regions: &[crate::capture::MissingRegion]) -> Option<String> {
    if regions.is_empty() {
        return None;
    }
    let detail = regions
        .iter()
        .map(|m| {
            format!(
                "显示器 {}（{}, {}，{}×{}）",
                m.monitor + 1,
                m.x,
                m.y,
                m.w,
                m.h
            )
        })
        .collect::<Vec<_>>()
        .join("；");
    Some(format!(
        "{detail} 未能采集，截图对应区域为空白。请检查显示器连接后重试。"
    ))
}

/// Recognition state: the result panel, its selectable text, the capture
/// warning banner and the sequence / in-flight guards for background results.
pub(super) struct RecognitionState {
    pub(super) panel: Option<Panel>,
    /// OCR / 翻译结果的可选取文本状态；只读 Textarea 支持鼠标拖拽选一部分复制。
    /// placeholder 没有 window，无法创建 TextareaState，因此是 Option。
    panel_text: Option<Entity<TextareaState>>,
    /// 多显示器采集中缺失区域的可见告警。独立于 panel：panel 依赖 toolbar
    /// 几何，在选区完成前根本不会渲染，而采集失败发生在选区之前。
    pub(super) capture_warning: Option<String>,
    /// OCR / 翻译序号：选区重画或新截图都会推进它，后台任务回执带旧序号时
    /// 直接丢弃，避免上一次截图的识别 / 翻译内容显示在新选区的面板里。
    result_seq: u64,
    /// 统一识别后台任务是否已发起。与 busy()（过程面板）分开：正常识别不
    /// 展示过程窗口，只在失败时弹面板；这个标志只防重复点击。
    recognition_in_flight: bool,
}

impl RecognitionState {
    pub(super) fn new(
        panel_text: Option<Entity<TextareaState>>,
        capture_warning: Option<String>,
    ) -> Self {
        Self {
            panel: None,
            panel_text,
            capture_warning,
            result_seq: 0,
            recognition_in_flight: false,
        }
    }
}

impl OverlayView {
    /// 选区即将被重画 / 移动：推进识别序号并撤掉旧面板。
    /// 后台 OCR / 翻译回执带着旧序号返回时会被丢弃；清掉面板（包括 busy 的
    /// 「识别中…」）则保证新选区能立刻重新发起识别，也避免旧结果被复制。
    pub(super) fn invalidate_pending_result(&mut self) {
        self.recog.result_seq = next_result_seq(self.recog.result_seq);
        self.recog.panel = None;
        self.recog.recognition_in_flight = false;
    }

    pub(super) fn busy(&self) -> bool {
        self.recog.panel.as_ref().is_some_and(|p| p.busy)
    }

    pub(super) fn show_panel(
        &mut self,
        title: &str,
        body: String,
        busy: bool,
        cx: &mut Context<Self>,
    ) {
        self.show_panel_actions(title, body, busy, false, None, cx);
    }

    fn show_panel_actions(
        &mut self,
        title: &str,
        body: String,
        busy: bool,
        save_txt: bool,
        url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.recog.panel = Some(Panel {
            title: title.to_string().into(),
            body: body.into(),
            busy,
            save_txt,
            url,
        });
        cx.notify();
    }

    /// 统一识别入口：先产出纯文本并自动弹出结果窗口；只有失败（例如模型
    /// 配置错误）时才在截图内保留过程 / 错误面板。表格、公式、Markdown、
    /// 翻译都在结果窗口里按需触发，点击前不会发起任何云端请求。
    pub(super) fn run_ocr(&mut self, cx: &mut Context<Self>) {
        // Inference is ~130 ms; without this a double click queues two of them.
        if self.busy() || self.recog.recognition_in_flight {
            crate::perf::log_diag(&format!(
                "ocr skip: busy={} in_flight={} panel_busy={} seq={}",
                self.busy(),
                self.recog.recognition_in_flight,
                self.recog.panel.as_ref().is_some_and(|p| p.busy),
                self.recog.result_seq
            ));
            return;
        }
        // 截屏可能因 GPU 上下文暂不可用、暂态读回失败而偶发。先丢弃残留面板，
        // 截屏失败时重试一次，避免「点了识别却没正确截屏，必须重新选择再点」。
        self.recog.panel = None;
        // 正常识别不展示过程窗口；只有下面失败分支才会 show_panel。
        self.recog.recognition_in_flight = true;
        cx.notify();
        // 选区重画会推进 result_seq；回执序号不一致时直接丢弃。
        let result_gen = self.recog.result_seq;
        self.ocr_attempt(cx, result_gen, false);
    }

    /// 一次「截屏 + 识别」尝试。截屏失败重试一次；识别返回空（但没有报错）时
    /// 重新截屏 + 识别一次，避免「一次成功下一次不成功」。`retried` 防无限递归；
    /// `recognition_in_flight` 贯穿整轮尝试，结束时复位。
    fn ocr_attempt(&mut self, cx: &mut Context<Self>, result_gen: u64, retried: bool) {
        let captured = match self.selection_pixels(cx) {
            Ok(pixels) => Ok(pixels),
            Err(first) => {
                // 第二次失败才报错；第一次失败保留第二次的错误信息。
                self.selection_pixels(cx).map_err(|_| first)
            }
        };
        let (px, w, h, stride) = match captured {
            Ok(pixels) => pixels,
            Err(e) => {
                crate::perf::log_diag(&format!("ocr capture failed: {e}"));
                self.recog.recognition_in_flight = false;
                self.show_panel("失败", e, false, cx);
                return;
            }
        };
        let crop = crate::recognition_window::recognition_crop(px, w, h, stride);
        let task_crop = crop.clone();
        let task = cx.background_spawn(async move { (task_crop.recognize_text(), task_crop) });
        cx.spawn(async move |this, cx| {
            let (recognized, crop) = task.await;
            let recognized_len = recognized.as_ref().map(|t| t.trim().len()).unwrap_or(0);
            // 结果窗口要新建窗口，不能在实体自己的 update 里借用同一个窗口，
            // 否则 gpui 会 double-lease。先只在 update 里改面板，再回到 App 层。
            let update = this.update(cx, |this, cx| -> Option<String> {
                let accept = should_accept_result(result_gen, this.recog.result_seq) && this.visible;
                crate::perf::log_diag(&format!(
                    "ocr done len={recognized_len} accept={accept} gen={result_gen} seq={} retried={retried} err={}",
                    this.recog.result_seq,
                    recognized
                        .as_ref()
                        .err()
                        .map(|e| e.to_string())
                        .unwrap_or_default()
                ));
                if !accept {
                    // 无论结果是否被接受，都要释放防重复点击标志。
                    this.recog.recognition_in_flight = false;
                    return None;
                }
                match recognized {
                    Ok(text) if !text.trim().is_empty() => {
                        this.recog.recognition_in_flight = false;
                        this.recog.panel = None;
                        this.visible = false;
                        cx.notify();
                        Some(text)
                    }
                    Ok(_) => {
                        // 没有报错但识别为空：重新截屏 + 识别一次（应对偶发空读回）。
                        if !retried {
                            this.ocr_attempt(cx, result_gen, true);
                        } else {
                            this.recog.recognition_in_flight = false;
                            this.show_panel(OCR_TITLE, "未识别到文字".into(), false, cx);
                        }
                        None
                    }
                    Err(e) => {
                        this.recog.recognition_in_flight = false;
                        this.show_panel("识别失败", e.to_string(), false, cx);
                        None
                    }
                }
            });
            // 无论 update 成败，都不能把防重复点击标志留在 set 状态。
            if update.is_err() {
                let _ = this.update(cx, |this, _| this.recog.recognition_in_flight = false);
            }
            let text = update.ok().flatten();
            if let Some(text) = text {
                cx.update(|cx| {
                    crate::recognition_window::show_recognition_window(text, crop, cx);
                    if let Some(handle) = OVERLAY_WINDOW.with(|slot| *slot.borrow()) {
                        let _ = handle.update(cx, |view, window, cx| {
                            view.finish(empty_result(), window, cx);
                        });
                    }
                });
            }
        })
        .detach();
    }

    /// Recognizes first, like the C# button. It does not reuse the last OCR:
    /// inference is ~130 ms, and a cache keyed on nothing would translate the
    /// previous selection after the user reframes.
    ///
    /// 本地 OCR 模型没有安装时，直接把原图交给「设置 → 云服务」里的多模态
    /// 模型翻译：云服务不应该因为缺本机模型就整条链路不可用。
    pub(super) fn run_translate(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let (px, w, h, stride) = match self.selection_pixels(cx) {
            Ok(pixels) => pixels,
            Err(e) => {
                self.show_panel("失败", e, false, cx);
                return;
            }
        };
        self.show_panel(TRANSLATE_TITLE, "翻译中…".into(), true, cx);
        // 同 OCR：先记下序号，回执过期就不写面板。
        let result_gen = self.recog.result_seq;
        let task = cx.background_spawn(async move {
            // 本地翻译只吃文字：先 OCR（本地模型，或用户自己选的云端 OCR），
            // 识别失败或没文字就直接报错，不把截图交给云端视觉翻译兜底。
            if crate::translate::uses_local_translation() {
                let cloud_ocr =
                    crate::config::get().ocr.provider == crate::config::RecognitionProvider::Cloud;
                if !cloud_ocr && !crate::ocr::models_available() {
                    return Err(crate::error::Error::new(
                        crate::translate::LOCAL_NEEDS_CLOUD,
                    ));
                }
                let source = crate::ocr::recognize(&px, w, h, stride)?;
                if source.trim().is_empty() {
                    return Err(crate::error::Error::new("选区内没有识别到文字"));
                }
                return crate::translate::translate(&source);
            }
            if crate::ocr::models_available()
                && let Ok(source) = crate::ocr::recognize(&px, w, h, stride)
                && !source.trim().is_empty()
            {
                return crate::translate::translate(&source);
            }
            crate::translate::translate_image(&px, w, h, stride)
        });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            let _ = this.update(cx, |this, cx| {
                if !should_accept_result(result_gen, this.recog.result_seq) || !this.visible {
                    return;
                }
                match outcome {
                    Ok(translated) => this.show_panel(TRANSLATE_TITLE, translated, false, cx),
                    Err(e) => this.show_panel("翻译失败", e.to_string(), false, cx),
                }
            });
        })
        .detach();
    }

    /// 条码 / 二维码识别：完全在本机完成，不调用文字 OCR 模型或云服务。
    pub(super) fn run_barcode(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let (px, w, h, stride) = match self.selection_pixels(cx) {
            Ok(pixels) => pixels,
            Err(e) => {
                self.show_panel("失败", e, false, cx);
                return;
            }
        };
        self.show_panel("条码识别", "识别中…".into(), true, cx);
        let result_gen = self.recog.result_seq;
        let task = cx.background_spawn(async move { crate::barcode::recognize(&px, w, h, stride) });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            let _ = this.update(cx, |this, cx| {
                if !should_accept_result(result_gen, this.recog.result_seq) || !this.visible {
                    return;
                }
                match outcome {
                    Ok(found) if found.is_empty() => this.show_panel(
                        "条码识别",
                        "未识别到条码。请完整框选条码并保留白边，放大原图后重试。".into(),
                        false,
                        cx,
                    ),
                    Ok(found) => {
                        let body = found
                            .iter()
                            .map(|b| b.text.as_str())
                            .collect::<Vec<_>>()
                            .join("\n");
                        let url = if found.len() == 1 {
                            let text = found[0].text.trim();
                            (text.starts_with("http://") || text.starts_with("https://"))
                                .then(|| text.to_string())
                        } else {
                            None
                        };
                        this.show_panel_actions("条码识别", body, false, true, url, cx);
                    }
                    Err(e) => this.show_panel("条码识别失败", e.to_string(), false, cx),
                }
            });
        })
        .detach();
    }

    /// Pins the annotated crop to the screen and ends this capture: the pin
    /// window holds the pixels, so no file or clipboard export runs.
    pub(super) fn pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let Some(result) = self.result_from_current() else {
            self.show_panel("失败", "没有可贴图的选区".into(), false, cx);
            return;
        };
        let (px, w, h, stride) = match self.selection_pixels(cx) {
            Ok(pixels) => pixels,
            Err(e) => {
                self.show_panel("失败", e, false, cx);
                return;
            }
        };
        let screen_x = self.origin_x + result.x as i32;
        let screen_y = self.origin_y + result.y as i32;
        if let Err(e) = crate::pin::show_pin(cx, px, w, h, stride, screen_x, screen_y) {
            // 贴图失败时保留截图界面，让用户能重试；关窗会连失败原因一起藏起来。
            self.show_panel("失败", format!("贴图失败：{e}"), false, cx);
            return;
        }
        self.finish(empty_result(), window, cx);
    }

    fn copy_panel(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = self.recog.panel.as_ref() else {
            return;
        };
        if panel.busy {
            return;
        }
        // 先克隆出正文再放手 self.recog.panel 的借用，下面失败分支要改面板本身。
        let body = panel.body.to_string();
        if let Err(e) = crate::codec::set_clipboard_text(&body) {
            crate::perf::log_app(&format!("clipboard text failed: {e}"));
            self.show_panel("失败", format!("复制到剪贴板失败：{e}"), false, cx);
            return;
        }
        self.show_panel(COPIED_TITLE, body, false, cx);
    }

    /// 条码识别结果的「保存 TXT」：保存完整正文，不受面板里的局部选择影响。
    fn save_panel_txt(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = self.recog.panel.as_ref() else {
            return;
        };
        if panel.busy || !panel.save_txt {
            return;
        }
        let body = panel.body.to_string();
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let result = crate::config::screenshot_dir()
            .map_err(|e| e.to_string())
            .map(|dir| dir.join(format!("Barcode-{millis}.txt")))
            .and_then(|path| {
                std::fs::write(crate::config::extended_path(&path), body.as_bytes())
                    .map(|_| path)
                    .map_err(|e| e.to_string())
            });
        match result {
            Ok(path) => self.show_panel(
                "已保存",
                crate::config::shell_path(&path).display().to_string(),
                false,
                cx,
            ),
            Err(e) => self.show_panel("保存失败", e, false, cx),
        }
    }

    fn open_panel_url(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.recog.panel.as_ref().and_then(|p| p.url.clone()) else {
            return;
        };
        match crate::update::open_external_url(&url) {
            Ok(()) => self.finish_from_panel(cx),
            Err(e) => self.show_panel("打开链接失败", e.to_string(), false, cx),
        }
    }

    /// 打开链接成功后结束本次截图；不能在实体 update 里再次更新同一窗口，
    /// 因此把收尾交给下一帧的异步回调。
    fn finish_from_panel(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |_this, cx| {
            cx.update(|cx| {
                if let Some(handle) = OVERLAY_WINDOW.with(|slot| *slot.borrow()) {
                    let _ = handle.update(cx, |view, window, cx| {
                        view.finish(empty_result(), window, cx);
                    });
                }
            });
        })
        .detach();
    }

    /// 采集告警横幅：不依赖 toolbar/selection 几何，截图一落下就能看见，且
    /// 不会被首次鼠标按下时的 `invalidate_pending_result()` 清掉。
    pub(super) fn capture_warning_element(&self) -> Option<impl IntoElement> {
        let text = self.recog.capture_warning.as_ref()?;
        Some(
            div()
                .id("overlay-capture-warning")
                .absolute()
                .top(px(12.))
                .left(px(12.))
                .max_w(px(460.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .p(px(10.))
                .rounded_lg()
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
                // 纯提示，不能吞掉框选、工具栏点击或右键菜单；鼠标事件照常
                // 冒泡到 root。
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::secondary_fg())
                        .child("截图不完整"),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(theme::primary_fg())
                        .child(text.clone()),
                ),
        )
    }

    pub(super) fn panel_element(
        &self,
        scale: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
        geom: Option<Rect>,
        mon: Rect,
    ) -> Option<impl IntoElement> {
        let panel = self.recog.panel.as_ref()?;
        let bar = geom?;
        // 同步只读 Textarea 的文本。只在内容变化时 set_value，避免每帧重置
        // 用户正在进行的部分选中。
        let text_state = self.recog.panel_text.as_ref()?;
        if text_state.read(cx).value() != *panel.body {
            text_state.update(cx, |state, c| {
                state.set_value(panel.body.clone(), window, c);
            });
        }
        let copyable = !panel.busy && !panel.body.is_empty();
        // toolbar_geom and active_monitor_rect are in physical pixels; the
        // element tree is logical, so convert before placing.
        let s = scale.max(0.01) as f64;
        let bar = Rect::new(bar.x / s, bar.y / s, bar.width / s, bar.height / s);
        let sel = self.selection;
        let sel = Rect::new(sel.x / s, sel.y / s, sel.width / s, sel.height / s);
        let mon = Rect::new(mon.x / s, mon.y / s, mon.width / s, mon.height / s);
        let chrome = (PANEL_CHROME + if copyable { PANEL_COPY_H } else { 0. }) as f64;
        let place = toolbar::place_panel_with_policy(
            bar,
            sel,
            PANEL_W as f64,
            chrome,
            (PANEL_MIN_BODY_H as f64, PANEL_MAX_H as f64),
            mon,
            toolbar::ANCHOR_GAP,
            PANEL_MARGIN as f64,
            self.opts.panel_position,
            self.opts
                .panel_remember_pos
                .map(|(x, y)| (x as f64, y as f64)),
        );
        let el = div()
            .id("overlay-panel")
            .absolute()
            .left(px(place.x as f32))
            .w(px(PANEL_W));
        // AboveBar bottom-anchors because the content height is unknown before
        // layout: a top edge cannot be precomputed, while the bottom edge hugs
        // the toolbar regardless of how tall the body is.
        let el = match place.y {
            toolbar::PanelY::BelowBar => {
                el.top(px((bar.y + bar.height + toolbar::ANCHOR_GAP) as f32))
            }
            toolbar::PanelY::AboveBar => {
                let parent_h = self.freeze_size.1 as f64 / s;
                el.bottom(px((parent_h - bar.y + toolbar::ANCHOR_GAP) as f32))
            }
            toolbar::PanelY::Top(y) => el.top(px(y as f32)),
        };
        Some(
            el.flex()
                .flex_col()
                .gap(px(6.))
                .p(px(10.))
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
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::secondary_fg())
                        .child(panel.title.clone()),
                )
                .child(
                    Textarea::new(text_state)
                        .readonly(true)
                        .appearance(false)
                        .bordered(false)
                        .h(px(place.body_max_h as f32))
                        .text_size(px(13.))
                        .text_color(theme::primary_fg()),
                )
                .children(copyable.then(|| {
                    let row = div().flex().flex_row().justify_end().gap(px(8.)).child(
                        div()
                            .id("overlay-panel-copy")
                            .px(px(10.))
                            .py(px(4.))
                            .rounded_md()
                            .text_size(px(12.))
                            .text_color(theme::primary_fg())
                            .bg(theme::active_background())
                            .hover(|s| s.bg(theme::accent_hover()))
                            .cursor(CursorStyle::PointingHand)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.copy_panel(cx);
                                }),
                            )
                            .child("复制"),
                    );
                    let row = if panel.save_txt {
                        row.child(
                            div()
                                .id("overlay-panel-save")
                                .px(px(10.))
                                .py(px(4.))
                                .rounded_md()
                                .text_size(px(12.))
                                .text_color(theme::primary_fg())
                                .bg(theme::active_background())
                                .hover(|s| s.bg(theme::accent_hover()))
                                .cursor(CursorStyle::PointingHand)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.save_panel_txt(cx);
                                    }),
                                )
                                .child("保存 TXT"),
                        )
                    } else {
                        row
                    };
                    if panel.url.is_some() {
                        row.child(
                            div()
                                .id("overlay-panel-open")
                                .px(px(10.))
                                .py(px(4.))
                                .rounded_md()
                                .text_size(px(12.))
                                .text_color(theme::primary_fg())
                                .bg(theme::active_background())
                                .hover(|s| s.bg(theme::accent_hover()))
                                .cursor(CursorStyle::PointingHand)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.open_panel_url(cx);
                                    }),
                                )
                                .child("打开链接"),
                        )
                    } else {
                        row
                    }
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GPU 重置恢复的面板路径会先推进识别序号：在途回执不能覆盖「已恢复」提示，
    /// 也不能被用户当成当前截图文字复制走。
    #[test]
    fn gpu_reset_recovery_invalidates_pending_recognition() {
        let pending_seq = 41;
        let after_recovery = next_result_seq(pending_seq);
        assert!(
            !should_accept_result(pending_seq, after_recovery),
            "恢复面板显示后旧 OCR 回执必须过期"
        );
        assert!(should_accept_result(after_recovery, after_recovery));
    }

    /// 选区重画推进序号后，在途的 OCR / 翻译结果必须被丢弃。
    #[test]
    fn stale_recognition_result_is_discarded() {
        assert!(should_accept_result(3, 3));
        assert!(!should_accept_result(3, 4));
        assert!(!should_accept_result(u64::MAX, 0));
    }

    #[test]
    fn missing_regions_warning_lists_the_holes() {
        assert!(missing_regions_warning(&[]).is_none());
        let text = missing_regions_warning(&[crate::capture::MissingRegion {
            monitor: 1,
            x: -1920,
            y: 0,
            w: 1920,
            h: 1080,
        }])
        .expect("有一块缺失就必须有告警");
        assert!(text.contains("显示器 2"), "{text}");
        assert!(text.contains("1920×1080"), "{text}");
        assert!(text.contains("重试"), "{text}");
    }
}
