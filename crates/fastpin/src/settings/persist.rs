//! 持久化：落盘前的逐字段合并、单页/全局重置、重置后回填输入框。从 settings/mod.rs 原样搬出（S1）。

use super::*;

/// 共享字段的逐字段合并：本页改过（快照与上次落盘基线不同）才用快照值，
/// 没改过的一律保留其它窗口写入的最新值。`force` 仅供全局重置使用——默认值
/// 可能恰好等于基线，此时不看差异也必须整份采用快照。单页重置不置全局 force，
/// 由 `force_page` 在常规合并后强制本页字段采用快照。
fn keep_edited<T: PartialEq + Clone>(dst: &mut T, snapshot: &T, baseline: &T, force: bool) {
    if force || snapshot != baseline {
        *dst = snapshot.clone();
    }
}

/// 设置页落盘前的合并：从最新配置出发，只覆盖本页真正改过的字段。
///
/// ocr / translation / history / hotkeys 与截屏页的显示项、水印、13 个独占
/// 控件字段只有本页写，沿用快照（与旧行为一致）。collage / pdf / export /
/// appearance 同时被拼图窗口、切图窗口和主题回写修改：`baseline` 是上次本页
/// 落盘时的值，逐字段比较即可知道本页是否改过，没改过的字段保留 latest，
/// 不再被陈旧快照整体回滚。split 本页没有控件，只有全局重置才会改，因此仅
/// 在 `force` 时取快照。`force_page` 用于单页重置：常规合并完成后把该页字段
/// 无条件覆盖为快照值，解决「重置前值 == 默认值」时差异判断失效的问题。
fn settings_persist_merge(
    latest: &Settings,
    snapshot: &Settings,
    baseline: &Settings,
    force: bool,
    force_page: Option<Page>,
) -> Settings {
    let mut merged = latest.clone();
    merged.ocr = snapshot.ocr.clone();
    merged.translation = snapshot.translation.clone();
    merged.history = snapshot.history.clone();
    merged.hotkeys = snapshot.hotkeys.clone();
    // 贴图设置只有本页写入；贴图行为读取的是持久化后的配置。
    merged.pin = snapshot.pin.clone();
    // 「文本识别」页独占的顶层字段，只有本页写入。
    merged.local_model_idle_seconds = snapshot.local_model_idle_seconds;
    // 「录屏」页独占。
    merged.record = snapshot.record.clone();

    // 从 latest 出发：共享字段未编辑时自然保留其它窗口的写入。本页独占的
    // 显示类字段整份用快照覆盖；共享字段再用 keep_edited 逐字段判断。
    let mut screenshot = latest.screenshot.clone();
    let (s, b) = (&snapshot.screenshot, &baseline.screenshot);
    screenshot.hidden_toolbar_items = s.hidden_toolbar_items.clone();
    screenshot.save_dir = s.save_dir.clone();
    screenshot.annotation = s.annotation.clone();
    screenshot.watermark = s.watermark.clone();
    screenshot.smart_selection = s.smart_selection;
    screenshot.auto_scroll = s.auto_scroll.clone();
    // 截屏页独占的控件字段：无条件采用快照（force 与否都一样）。否则开关改了
    // 也落不了盘，reset_page(Screenshot) / reset_all 也带不回默认值。
    screenshot.capture_mode = s.capture_mode;
    screenshot.show_cursor = s.show_cursor;
    screenshot.show_guides = s.show_guides;
    screenshot.long_capture_auto_start = s.long_capture_auto_start;
    screenshot.left_double_click = s.left_double_click;
    screenshot.middle_click = s.middle_click;
    screenshot.click_outside = s.click_outside;
    screenshot.record_history_sources = s.record_history_sources.clone();
    screenshot.toolbar_position = s.toolbar_position;
    screenshot.panel_position = s.panel_position;
    screenshot.show_magnifier = s.show_magnifier;
    screenshot.show_info_bar = s.show_info_bar;
    screenshot.show_shortcut_hints = s.show_shortcut_hints;
    screenshot.selection_border_style = s.selection_border_style;
    screenshot.selection_border_width = s.selection_border_width;
    screenshot.selection_border_color = s.selection_border_color.clone();
    keep_edited(
        &mut screenshot.collage.direction,
        &s.collage.direction,
        &b.collage.direction,
        force,
    );
    keep_edited(
        &mut screenshot.collage.sizing,
        &s.collage.sizing,
        &b.collage.sizing,
        force,
    );
    keep_edited(
        &mut screenshot.collage.border,
        &s.collage.border,
        &b.collage.border,
        force,
    );
    keep_edited(
        &mut screenshot.collage.spacing,
        &s.collage.spacing,
        &b.collage.spacing,
        force,
    );
    keep_edited(
        &mut screenshot.collage.background_rgba,
        &s.collage.background_rgba,
        &b.collage.background_rgba,
        force,
    );
    keep_edited(
        &mut screenshot.collage.rows,
        &s.collage.rows,
        &b.collage.rows,
        force,
    );
    keep_edited(
        &mut screenshot.collage.columns,
        &s.collage.columns,
        &b.collage.columns,
        force,
    );

    keep_edited(
        &mut screenshot.pdf.stitching_method,
        &s.pdf.stitching_method,
        &b.pdf.stitching_method,
        force,
    );
    keep_edited(
        &mut screenshot.pdf.template_type,
        &s.pdf.template_type,
        &b.pdf.template_type,
        force,
    );
    keep_edited(
        &mut screenshot.pdf.spacing_mm,
        &s.pdf.spacing_mm,
        &b.pdf.spacing_mm,
        force,
    );
    keep_edited(
        &mut screenshot.pdf.paper_size,
        &s.pdf.paper_size,
        &b.pdf.paper_size,
        force,
    );
    keep_edited(
        &mut screenshot.pdf.orientation,
        &s.pdf.orientation,
        &b.pdf.orientation,
        force,
    );
    keep_edited(
        &mut screenshot.pdf.custom_width_mm,
        &s.pdf.custom_width_mm,
        &b.pdf.custom_width_mm,
        force,
    );
    keep_edited(
        &mut screenshot.pdf.custom_height_mm,
        &s.pdf.custom_height_mm,
        &b.pdf.custom_height_mm,
        force,
    );
    keep_edited(
        &mut screenshot.pdf.margin_top_mm,
        &s.pdf.margin_top_mm,
        &b.pdf.margin_top_mm,
        force,
    );
    keep_edited(
        &mut screenshot.pdf.margin_bottom_mm,
        &s.pdf.margin_bottom_mm,
        &b.pdf.margin_bottom_mm,
        force,
    );
    keep_edited(
        &mut screenshot.pdf.margin_left_mm,
        &s.pdf.margin_left_mm,
        &b.pdf.margin_left_mm,
        force,
    );
    keep_edited(
        &mut screenshot.pdf.margin_right_mm,
        &s.pdf.margin_right_mm,
        &b.pdf.margin_right_mm,
        force,
    );
    keep_edited(
        &mut screenshot.pdf.export_mode,
        &s.pdf.export_mode,
        &b.pdf.export_mode,
        force,
    );
    keep_edited(
        &mut screenshot.pdf.image_quality,
        &s.pdf.image_quality,
        &b.pdf.image_quality,
        force,
    );

    keep_edited(
        &mut screenshot.export.format,
        &s.export.format,
        &b.export.format,
        force,
    );
    keep_edited(
        &mut screenshot.export.quality,
        &s.export.quality,
        &b.export.quality,
        force,
    );
    keep_edited(
        &mut screenshot.export.filename_template,
        &s.export.filename_template,
        &b.export.filename_template,
        force,
    );
    keep_edited(
        &mut screenshot.export.auto_save,
        &s.export.auto_save,
        &b.export.auto_save,
        force,
    );
    keep_edited(
        &mut screenshot.export.auto_copy,
        &s.export.auto_copy,
        &b.export.auto_copy,
        force,
    );

    if force {
        // 全局重置才会动 split：此时必须落默认配置，平时保留切图窗口的最新值。
        screenshot.split = s.split.clone();
    }
    // 文字默认样式由本页「文字样式」分组和截图 / 贴图编辑器两处写：逐字段
    // 合并，本页改过的项用快照，没改过的项保留编辑器写入的最新值；全局重置
    // 整份取快照（默认值）。单页重置由下面的 force_page 覆盖。
    {
        let (dst, ts, tb) = (&mut screenshot.text_style, &s.text_style, &b.text_style);
        keep_edited(&mut dst.font_size, &ts.font_size, &tb.font_size, force);
        keep_edited(&mut dst.bold, &ts.bold, &tb.bold, force);
        keep_edited(&mut dst.align, &ts.align, &tb.align, force);
        keep_edited(&mut dst.color, &ts.color, &tb.color, force);
        keep_edited(
            &mut dst.outline_width,
            &ts.outline_width,
            &tb.outline_width,
            force,
        );
        keep_edited(
            &mut dst.outline_color,
            &ts.outline_color,
            &tb.outline_color,
            force,
        );
        keep_edited(&mut dst.frame, &ts.frame, &tb.frame, force);
        keep_edited(
            &mut dst.bubble_body,
            &ts.bubble_body,
            &tb.bubble_body,
            force,
        );
        keep_edited(
            &mut dst.corner_radius,
            &ts.corner_radius,
            &tb.corner_radius,
            force,
        );
    }
    merged.screenshot = screenshot;
    keep_edited(
        &mut merged.appearance,
        &snapshot.appearance,
        &baseline.appearance,
        force,
    );
    // 「以管理员启动」是常规页独占的顶层字段，与 appearance 同构。
    keep_edited(
        &mut merged.run_as_admin,
        &snapshot.run_as_admin,
        &baseline.run_as_admin,
        force,
    );
    // 单页重置：默认值可能恰好等于基线，差异判断识别不出「已重置」，常规
    // 合并后无条件采用本页快照。只覆盖该页字段，其它页 / 窗口不受影响。
    if let Some(page) = force_page {
        model::force_page_fields(&mut merged, snapshot, page);
    }
    merged
}

impl SettingsView {
    /// 返回本次是否真的写盘成功。重置流程据此决定能否显示「已重置」；其它
    /// 调用点忽略即可（bool 不是 must_use，不会触发未使用返回值警告）。
    pub(super) fn persist(&mut self, cx: &mut Context<Self>) -> bool {
        // self.settings 是开窗时的快照，拼图 / 切图窗口期间可能已各自保存过
        // 自己的字段。从最新配置出发，只把本页改过的字段换成快照值；没改过的
        // 共享字段（collage / pdf / export / appearance / split）一律保留 latest。
        let latest = crate::config::get();
        let merged = settings_persist_merge(
            &latest,
            &self.settings,
            &self.baseline,
            self.force_snapshot,
            self.force_page,
        );
        let saved = match crate::config::save(&merged) {
            Ok(()) => {
                // 「本地模型空闲卸载」变了（下拉、页重置、全局重置）：唤醒两个
                // 空闲线程，已加载的模型立即按新时长重新计时。
                if latest.local_model_idle_seconds != merged.local_model_idle_seconds {
                    crate::ocr::wake_idle();
                    crate::local_mt::wake_idle();
                }
                // 文字样式里本页没改的项取的是编辑器写入的最新值：同步回快照与
                // 输入框，页面显示的就是刚落盘的值，下次比较也以它为基线。
                if self.settings.screenshot.text_style != merged.screenshot.text_style {
                    self.settings.screenshot.text_style = merged.screenshot.text_style.clone();
                    self.sync_text_style_inputs(cx);
                }
                // 保存成功才前移基线并撤销重置强制：失败时保留现场，下次
                // 重试仍应把重置的默认值写下去。force_page 同样只在成功时清除。
                self.baseline = self.settings.clone();
                self.force_snapshot = false;
                self.force_page = None;
                self.status = SharedString::default();
                self.status_error = false;
                true
            }
            Err(e) => {
                // 失败文案留在这里，调用方（尤其是重置）不得再用成功提示覆盖。
                self.fail(format!("设置保存失败：{e}"));
                false
            }
        };
        cx.notify();
        saved
    }

    /// Re-fills the text fields after a reset, so the page and the file agree.
    fn sync_inputs(&mut self, cx: &mut Context<Self>) {
        let t = self.settings.translation.clone();
        let wm = self.settings.screenshot.watermark.text.clone();
        let template = self.settings.screenshot.export.filename_template.clone();
        let key = self.translate.saved_api_key.clone();
        // 同步当前正在编辑的记录（若选中项变了则跟随 api_id）。
        if let Some(api) = t.api(&t.api_id) {
            self.translate.editing_api_id = api.id.clone();
            self.translate
                .api_name
                .update(cx, |input, cx| input.set_text(api.name.clone(), cx));
        }
        self.translate
            .base_url
            .update(cx, |input, cx| input.set_text(t.base_url.clone(), cx));
        self.translate
            .api_key
            .update(cx, |input, cx| input.set_text(key, cx));
        self.output
            .export_name
            .update(cx, |input, cx| input.set_text(template, cx));
        self.translate
            .model
            .update(cx, |input, cx| input.set_text(t.model, cx));
        self.translate.timeout.update(cx, |input, cx| {
            input.set_text(t.timeout_seconds.to_string(), cx)
        });
        self.translate
            .prompt
            .update(cx, |input, cx| input.set_text(t.prompt, cx));
        self.output
            .wm_text
            .update(cx, |input, cx| input.set_text(wm, cx));
        // 重置本页 / 全部设置后，拼图与 PDF 的输入框也要跟着配置回退。
        let c = &self.settings.screenshot.collage;
        let p = &self.settings.screenshot.pdf;
        self.output
            .collage_spacing
            .update(cx, |input, cx| input.set_text(c.spacing.to_string(), cx));
        self.output
            .collage_border
            .update(cx, |input, cx| input.set_text(c.border.to_string(), cx));
        self.output
            .collage_rows
            .update(cx, |input, cx| input.set_text(c.rows.to_string(), cx));
        self.output
            .collage_columns
            .update(cx, |input, cx| input.set_text(c.columns.to_string(), cx));
        self.output.collage_bg.update(cx, |input, cx| {
            input.set_text(rgba_hex(c.background_rgba), cx)
        });
        self.output
            .pdf_spacing
            .update(cx, |input, cx| input.set_text(p.spacing_mm.to_string(), cx));
        self.output.pdf_width.update(cx, |input, cx| {
            input.set_text(p.custom_width_mm.to_string(), cx)
        });
        self.output.pdf_height.update(cx, |input, cx| {
            input.set_text(p.custom_height_mm.to_string(), cx)
        });
        self.output.pdf_margin_top.update(cx, |input, cx| {
            input.set_text(p.margin_top_mm.to_string(), cx)
        });
        self.output.pdf_margin_bottom.update(cx, |input, cx| {
            input.set_text(p.margin_bottom_mm.to_string(), cx)
        });
        self.output.pdf_margin_left.update(cx, |input, cx| {
            input.set_text(p.margin_left_mm.to_string(), cx)
        });
        self.output.pdf_margin_right.update(cx, |input, cx| {
            input.set_text(p.margin_right_mm.to_string(), cx)
        });
        self.output.pdf_quality.update(cx, |input, cx| {
            input.set_text(p.image_quality.to_string(), cx)
        });
        let wheel = self.settings.pin.wheel_step.to_string();
        let history = self.settings.pin.close_history_limit.to_string();
        self.pin_page
            .wheel_step
            .update(cx, |input, cx| input.set_text(wheel, cx));
        self.pin_page
            .close_history
            .update(cx, |input, cx| input.set_text(history, cx));
        let border = &self.settings.screenshot;
        let border_width =
            crate::config::clamped_selection_border_width(border.selection_border_width)
                .to_string();
        self.screenshot
            .selection_border_width
            .update(cx, |input, cx| input.set_text(border_width, cx));
        self.screenshot
            .selection_border_color
            .update(cx, |input, cx| {
                input.set_text(border.selection_border_color.clone(), cx)
            });
        let rec_name = self.settings.record.filename_template.clone();
        self.record
            .filename
            .update(cx, |input, cx| input.set_text(rec_name, cx));
        self.sync_text_style_inputs(cx);
        self.translate.http_warn_confirm = false;
    }

    pub(super) fn reset_page(&mut self, cx: &mut Context<Self>) {
        if self.page == Page::General {
            // Autostart lives in the registry / Task Scheduler, not settings.json.
            // `run_as_admin` is the one General field that does live in
            // settings.json: reset it through the same model path as every other
            // page so the "reset value == default" edge case is handled by
            // force_page_fields.
            if self.autostart {
                if let Err(e) = system::set_autostart(false, self.settings.run_as_admin) {
                    self.fail(format!("开机启动设置失败：{e}"));
                    cx.notify();
                    return;
                }
                self.autostart = system::autostart_enabled();
            }
            let before_reset = self.settings.clone();
            model::reset_page(&mut self.settings, Page::General);
            model::copy_page_fields(&mut self.baseline, &before_reset, Page::General);
            self.force_page = Some(Page::General);
            if !self.persist(cx) {
                cx.notify();
                return;
            }
            self.ok("已重置「常规」");
            cx.notify();
            return;
        }
        // 先留一份重置前的快照 / 基线：只把本页字段在基线中标成「已编辑」，
        // 保存失败时还能原样回滚，不污染下次重试的判断。
        let before_reset = self.settings.clone();
        let baseline_before = self.baseline.clone();
        if model::reset_page(&mut self.settings, self.page) {
            // 外观 / 输入框 / 热键 / OCR 引擎都是可见的运行时副作用，必须等
            // persist 成功后才应用；保存失败时 UI 与运行时要继续反映磁盘配置。
            // 不能置全局 force：那会让 collage / pdf / export / appearance /
            // split 整份取开窗快照，回滚其它窗口共享的最新值。这里把本页字段
            // 的基线改成重置前的值，并置本页强制：常规合并后由 force_page_fields
            // 无条件采用本页快照，即使「重置前值 == 默认值」差异判断失效也能落盘。
            model::copy_page_fields(&mut self.baseline, &before_reset, self.page);
            self.force_page = Some(self.page);
            let saved = self.persist(cx);
            if !saved {
                // persist 已写入「设置保存失败」且未前移基线；撤销刚才的本页
                // 标记，下次重试仍按原始基线判断，也不显示「已重置」成功提示。
                // force_page 故意保留，下次保存仍会把本页重置值写下去。
                self.baseline = baseline_before;
            } else {
                // 配置真正落盘后才应用所有可见副作用，避免失败时 UI / 运行时
                // 已变成默认值、与磁盘配置不一致。
                theme::set_appearance(cx, &self.settings.appearance);
                if self.page == Page::Translate {
                    // API Key 存在密钥库而非 settings.json，删除是不可逆的外部副作用，
                    // 必须等配置成功落盘后才执行；保存失败时凭据与缓存都保持原样。
                    // 重置会清空整条 API 列表，逐个清掉各记录自己的凭据槽。
                    let key_err = self
                        .settings
                        .translation
                        .apis
                        .iter()
                        .find(|a| a.id == self.translate.editing_api_id)
                        .map(|a| a.id.clone())
                        .unwrap_or_else(|| self.translate.editing_api_id.clone());
                    let key_err = crate::translate::set_api_key_for(&key_err, "");
                    if let Err(e) = key_err {
                        // 失败提示自带「已重置」语义，不能再叠加成功提示覆盖它。
                        self.fail(format!(
                            "已重置「{}」，但清除 API Key 失败：{e}",
                            self.page.title()
                        ));
                    } else {
                        // 缓存与输入框一起清空：只清缓存的话，失焦时
                        // commit_api_key 会把旧文本再写回密钥库。
                        let text = Self::clear_api_key_text(&mut self.translate.saved_api_key);
                        self.translate
                            .api_key
                            .update(cx, |input, cx| input.set_text(text, cx));
                        self.ok(format!("已重置「{}」", self.page.title()));
                    }
                } else {
                    self.ok(format!("已重置「{}」", self.page.title()));
                }
                // 同步放在清 key 之后：此时 saved_api_key 已为空，输入框不会被写回旧值。
                self.sync_inputs(cx);
                if self.page == Page::Hotkey {
                    self.reapply_hotkeys();
                }
                if self.page == Page::Resources {
                    // 模型目录被重置，缓存的引擎快照与已加载引擎都必须同步失效。
                    crate::ocr::invalidate_engine();
                    self.refresh_engine_status(true, cx);
                }
            }
        } else {
            self.ok("本页没有可重置的配置");
        }
        cx.notify();
    }

    pub(super) fn reset_all(&mut self, cx: &mut Context<Self>) {
        model::reset_all(&mut self.settings);
        self.confirm_reset_all = false;
        // 全局重置包含 split 等由其它窗口写入的字段，必须整份落盘（这里全局
        // force 是语义所需，与单页重置不同）。清掉可能残留的单页强制，语义
        // 已由 force_snapshot 完整覆盖。
        self.force_snapshot = true;
        self.force_page = None;
        let saved = self.persist(cx);
        // 保存失败时 persist 已显示「设置保存失败」，不再用成功文案覆盖，
        // force_snapshot 也保留着，下次重试仍会整份写入默认配置。外观 / 输入框 /
        // 热键 / OCR 等可见副作用也只在成功落盘后应用，失败时 UI 与运行时
        // 必须继续反映磁盘上的旧配置。
        if saved {
            theme::set_appearance(cx, &self.settings.appearance);
            // sync_inputs 会用当时的 saved_api_key 回填输入框，因此清 key 之后
            // 还要再写一次空文本（见下方），否则旧 key 会被失焦写回。
            self.sync_inputs(cx);
            self.reapply_hotkeys();
            // 全局重置也会清掉 OCR 模型目录，刷新状态页快照并让旧引擎立即失效。
            crate::ocr::invalidate_engine();
            self.refresh_engine_status(true, cx);

            // 配置已成功落盘，此时才执行不可逆的外部副作用：清除密钥库中的
            // 凭据、关闭开机启动。保存失败时两者都保持原样，避免用户数据丢失。
            // 全局重置会清空整条 API 列表；清掉当前（重置前）记录自己的凭据槽。
            let key_error =
                crate::translate::set_api_key_for(&self.translate.editing_api_id, "").err();
            let input_text = if key_error.is_none() {
                Some(Self::clear_api_key_text(&mut self.translate.saved_api_key))
            } else {
                None
            };
            let autostart_error = system::set_autostart(false, self.settings.run_as_admin).err();
            self.autostart = system::autostart_enabled();
            if let Some(text) = input_text {
                // 缓存清空后输入框也必须清空，否则失焦会把旧 key 写回。
                self.translate
                    .api_key
                    .update(cx, |input, cx| input.set_text(text, cx));
            }
            // 两类失败分别收集，避免一个失败掩盖另一个，也保留原有提示文案风格。
            let mut failures = Vec::new();
            if let Some(e) = key_error {
                failures.push(format!("清除 API Key 失败：{e}"));
            }
            if let Some(e) = autostart_error {
                failures.push(format!("关闭开机启动失败：{e}"));
            }
            if failures.is_empty() {
                self.ok("所有设置已恢复默认");
            } else {
                self.fail(format!("所有设置已恢复默认，但{}", failures.join("；")));
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 设置页保存时，其它窗口在开窗期间写入的 collage / pdf / export /
    /// appearance 必须保留；只有本页真正编辑过的字段才用快照值覆盖。
    #[test]
    fn persist_merge_keeps_untouched_shared_fields_from_latest() {
        let mut latest = Settings::default();
        latest.screenshot.collage.spacing = 33; // 拼图窗口写入
        latest.screenshot.collage.border = 7; // 拼图窗口写入
        latest.screenshot.pdf.paper_size = crate::config::PaperSize::Letter;
        latest.screenshot.pdf.image_quality = 77;
        latest.screenshot.export.format = crate::config::ImageFormat::Webp; // 切图窗口写入
        latest.screenshot.export.quality = 88; // 切图窗口写入
        latest.screenshot.export.filename_template = "Shot_{date}".into();
        latest.screenshot.split.count = 9; // 切图窗口写入
        latest.appearance = "Tokyo Moon".into(); // 主题回写

        // 基线 = 开窗 / 上次落盘时的配置，这里用默认值模拟。
        let baseline = Settings::default();
        let mut snapshot = baseline.clone();
        // 本页只改了 collage.spacing 与 pdf.paper_size。
        snapshot.screenshot.collage.spacing = 11;
        snapshot.screenshot.pdf.paper_size = crate::config::PaperSize::A5;
        // 本页独占字段不受合并影响，始终用快照。
        snapshot.translation.base_url = "https://snapshot/v1".into();
        snapshot.screenshot.watermark.text = "机密".into();
        snapshot.hotkeys.region = "Ctrl+Shift+1".into();

        let merged = settings_persist_merge(&latest, &snapshot, &baseline, false, None);
        // 本页改过的字段：用快照值，控件才能真正落盘。
        assert_eq!(merged.screenshot.collage.spacing, 11);
        assert_eq!(
            merged.screenshot.pdf.paper_size,
            crate::config::PaperSize::A5
        );
        // 未编辑的共享字段：保留 latest，不再回滚其它窗口的改动。
        assert_eq!(merged.screenshot.collage.border, 7);
        assert_eq!(merged.screenshot.pdf.image_quality, 77);
        assert_eq!(
            merged.screenshot.export.format,
            crate::config::ImageFormat::Webp
        );
        assert_eq!(merged.screenshot.export.quality, 88);
        assert_eq!(merged.screenshot.export.filename_template, "Shot_{date}");
        assert_eq!(merged.screenshot.split.count, 9);
        assert_eq!(merged.appearance, "Tokyo Moon");
        // 本页独占字段仍用快照。
        assert_eq!(merged.translation.base_url, "https://snapshot/v1");
        assert_eq!(merged.screenshot.watermark.text, "机密");
        assert_eq!(merged.hotkeys.region, "Ctrl+Shift+1");

        // 重置：默认值可能恰好等于基线，也必须整份采用快照，否则重置不落盘。
        let reset = settings_persist_merge(&latest, &baseline, &baseline, true, None);
        assert_eq!(reset.screenshot.collage.spacing, 0);
        assert_eq!(reset.screenshot.collage.border, 0);
        assert_eq!(
            reset.screenshot.export.format,
            crate::config::ImageFormat::Png
        );
        assert_eq!(reset.screenshot.export.quality, 90);
        assert_eq!(reset.appearance, crate::config::DEFAULT_APPEARANCE);
        assert_eq!(reset.screenshot.split.count, 2);
    }

    /// 「录屏」页独占 `record` 组：总是采用本页快照，重置也能落盘。
    #[test]
    fn persist_merge_takes_record_page_from_snapshot() {
        let latest = Settings::default();
        let mut snapshot = Settings::default();
        snapshot.record.fps = 60;
        snapshot.record.microphone = true;
        let merged = settings_persist_merge(&latest, &snapshot, &latest, false, None);
        assert_eq!(merged.record, snapshot.record);
        let mut reset = snapshot.clone();
        assert!(model::reset_page(&mut reset, Page::Record));
        let merged =
            settings_persist_merge(&snapshot, &reset, &snapshot, false, Some(Page::Record));
        assert_eq!(merged.record, crate::config::Record::default());
    }

    /// 截屏页 13 个独占字段的非默认样例（与 model.rs 的重置用例一致）。
    fn non_default_exclusive(s: &mut Settings) {
        s.screenshot.capture_mode = crate::config::CaptureMode::Dxgi;
        s.screenshot.show_cursor = true;
        s.screenshot.show_guides = true;
        s.screenshot.long_capture_auto_start = crate::config::LongCaptureAutoStart::Manual;
        s.screenshot.left_double_click = crate::config::ClickAction::Save;
        s.screenshot.middle_click = crate::config::ClickAction::Copy;
        s.screenshot.click_outside = crate::config::ClickOutside::Recreate;
        s.screenshot.record_history_sources = vec!["region".into()];
        s.screenshot.toolbar_position = crate::config::ToolbarPosition::Bottom;
        s.screenshot.panel_position = crate::config::PanelPosition::Right;
        s.screenshot.show_magnifier = false;
        s.screenshot.show_info_bar = false;
        s.screenshot.show_shortcut_hints = false;
    }

    fn assert_exclusive(actual: &Settings, expected: &Settings) {
        assert_eq!(
            actual.screenshot.capture_mode,
            expected.screenshot.capture_mode
        );
        assert_eq!(
            actual.screenshot.show_cursor,
            expected.screenshot.show_cursor
        );
        assert_eq!(
            actual.screenshot.show_guides,
            expected.screenshot.show_guides
        );
        assert_eq!(
            actual.screenshot.long_capture_auto_start,
            expected.screenshot.long_capture_auto_start
        );
        assert_eq!(
            actual.screenshot.left_double_click,
            expected.screenshot.left_double_click
        );
        assert_eq!(
            actual.screenshot.middle_click,
            expected.screenshot.middle_click
        );
        assert_eq!(
            actual.screenshot.click_outside,
            expected.screenshot.click_outside
        );
        assert_eq!(
            actual.screenshot.record_history_sources,
            expected.screenshot.record_history_sources
        );
        assert_eq!(
            actual.screenshot.toolbar_position,
            expected.screenshot.toolbar_position
        );
        assert_eq!(
            actual.screenshot.panel_position,
            expected.screenshot.panel_position
        );
        assert_eq!(
            actual.screenshot.show_magnifier,
            expected.screenshot.show_magnifier
        );
        assert_eq!(
            actual.screenshot.show_info_bar,
            expected.screenshot.show_info_bar
        );
        assert_eq!(
            actual.screenshot.show_shortcut_hints,
            expected.screenshot.show_shortcut_hints
        );
    }

    /// 截图页独占控件没有 keep_edited 保护：无论 force 与否、无论基线如何，
    /// 都必须取快照，否则打开「捕获鼠标光标」这类开关根本落不了盘，重置也无效。
    #[test]
    fn persist_merge_uses_screenshot_page_owned_fields_even_when_unchanged() {
        let baseline = Settings::default();
        let mut snapshot = baseline.clone();
        non_default_exclusive(&mut snapshot);
        let merged =
            settings_persist_merge(&Settings::default(), &snapshot, &baseline, false, None);
        assert_eq!(
            merged.screenshot.capture_mode,
            crate::config::CaptureMode::Dxgi
        );
        assert!(merged.screenshot.show_cursor, "捕获鼠标光标必须落盘");
        assert_exclusive(&merged, &snapshot);

        // 重置：快照已回默认，latest 里还留着非默认值也必须写回默认。
        let mut stale = Settings::default();
        non_default_exclusive(&mut stale);
        let reset = settings_persist_merge(&stale, &baseline, &baseline, false, None);
        assert_exclusive(&reset, &baseline);
        // force=true（全局重置）同理。
        let forced = settings_persist_merge(&stale, &baseline, &baseline, true, None);
        assert_exclusive(&forced, &baseline);
    }

    /// 触发回归的场景：开窗 spacing=0，拼图窗口改成 5，此时点「重置数据页」
    /// 不能把 collage / pdf / export / appearance / split 回滚成开窗值。
    #[test]
    fn page_reset_does_not_roll_back_other_windows_shared_fields() {
        let mut baseline = Settings::default();
        baseline.history.enabled = false; // 本页重置前的旧值
        let mut snapshot = baseline.clone();
        let mut latest = Settings::default();
        latest.screenshot.collage.spacing = 5;
        latest.screenshot.pdf.image_quality = 77;
        latest.screenshot.export.quality = 88;
        latest.appearance = "Tokyo Moon".into();
        latest.screenshot.split.count = 9;

        assert!(model::reset_page(&mut snapshot, Page::Data));
        let mut adjusted = baseline.clone();
        model::copy_page_fields(&mut adjusted, &baseline, Page::Data);
        let merged = settings_persist_merge(&latest, &snapshot, &adjusted, false, None);
        assert_eq!(merged.screenshot.collage.spacing, 5);
        assert_eq!(merged.screenshot.pdf.image_quality, 77);
        assert_eq!(merged.screenshot.export.quality, 88);
        assert_eq!(merged.appearance, "Tokyo Moon");
        assert_eq!(merged.screenshot.split.count, 9);
        assert_eq!(
            serde_json::to_value(&merged.history).expect("serializes"),
            serde_json::to_value(&snapshot.history).expect("serializes")
        );
    }

    /// 本页字段仍要能重置落盘；其它页的字段保持旧 baseline，继续取 latest。
    #[test]
    fn page_reset_baseline_marks_only_owned_fields_edited() {
        let mut before = Settings::default();
        before.screenshot.collage.spacing = 12; // 上次落盘的本页值
        before.appearance = "Catppuccin Latte".into(); // 开窗时本页的外观值
        let mut snapshot = before.clone();
        assert!(model::reset_page(&mut snapshot, Page::Output));

        // 真实的 baseline 包含所有字段的上次落盘值；copy_page_fields 只把
        // 本页字段改成重置前值，其它字段必须保持原样。
        let mut adjusted = before.clone();
        model::copy_page_fields(&mut adjusted, &before, Page::Output);
        assert_eq!(
            adjusted.appearance, "Catppuccin Latte",
            "外观不是输出页的字段，重置输出页不应触碰它"
        );

        let mut latest = before.clone();
        latest.screenshot.collage.spacing = 5; // 其它窗口也写过，但本页重置优先
        latest.appearance = "Tokyo Moon".into(); // 主题回写
        let merged = settings_persist_merge(&latest, &snapshot, &adjusted, false, None);
        assert_eq!(merged.screenshot.collage.spacing, 0, "本页重置值必须落盘");
        assert_eq!(merged.appearance, "Tokyo Moon", "其它页字段保留 latest");
    }

    /// 回归：开窗时 spacing 恰好就是默认值 0，拼图窗口改成 5，点「重置输出页」
    /// 必须把 0 真正写盘。旧逻辑靠基线差异判断，此时 diff 为空而保留 latest=5，
    /// 用户看到「已重置」但配置没变。force_page 只强制本页，不动其它页。
    #[test]
    fn page_reset_before_value_equals_default_still_lands() {
        let snapshot = Settings::default(); // 开窗快照：spacing=0（默认值）
        let baseline = snapshot.clone();
        // 开窗后其它窗口写入的新值。
        let mut latest = snapshot.clone();
        latest.screenshot.collage.spacing = 5;
        latest.screenshot.pdf.image_quality = 77;
        latest.screenshot.export.quality = 88;
        latest.appearance = "Tokyo Moon".into();
        latest.screenshot.split.count = 9;

        // 普通保存（force_page=None）：本页没编辑，仍保留 latest。
        let normal = settings_persist_merge(&latest, &snapshot, &baseline, false, None);
        assert_eq!(normal.screenshot.collage.spacing, 5);

        let defaults = Settings::default();
        let merged =
            settings_persist_merge(&latest, &snapshot, &baseline, false, Some(Page::Output));
        assert_eq!(
            merged.screenshot.collage.spacing, 0,
            "重置前是默认值也必须落盘"
        );
        assert_eq!(
            merged.screenshot.pdf.image_quality, defaults.screenshot.pdf.image_quality,
            "输出页字段随重置一起回默认"
        );
        assert_eq!(
            merged.screenshot.export.quality, defaults.screenshot.export.quality,
            "输出页字段随重置一起回默认"
        );
        assert_eq!(
            merged.appearance, "Tokyo Moon",
            "外观属于其它页，保留 latest"
        );
        assert_eq!(merged.screenshot.split.count, 9, "切图字段保留 latest");
    }

    /// 基线前移后，「把值改回默认值」也必须与基线产生差异，才能跨两次
    /// persist 正确落盘（回归：第二次合并拿旧基线比对，误判成没改过）。
    #[test]
    fn persist_merge_value_returned_to_default_lands_after_baseline_advanced() {
        let baseline = Settings::default();
        let mut snapshot = baseline.clone();
        snapshot.screenshot.collage.spacing = 5;
        let mut latest = Settings::default();
        let first = settings_persist_merge(&latest, &snapshot, &baseline, false, None);
        assert_eq!(first.screenshot.collage.spacing, 5);

        // 第一次保存成功后基线前移为快照；本页再把 spacing 改回默认 0。
        let advanced = snapshot;
        let snapshot2 = Settings::default();
        latest.screenshot.collage.spacing = 5;
        let second = settings_persist_merge(&latest, &snapshot2, &advanced, false, None);
        assert_eq!(second.screenshot.collage.spacing, 0);
    }

    /// 文字样式两处写：编辑器在开窗期间写回的项，本页没改就保留编辑器的值；
    /// 本页改过的项用本页的值，哪怕编辑器写过同一项。
    #[test]
    fn persist_merge_text_style_keeps_editor_values_per_field() {
        let baseline = Settings::default();
        let mut latest = baseline.clone();
        // 编辑器结束一次截图：字号、对齐、颜色写回。
        latest.screenshot.text_style.font_size = 42.0;
        latest.screenshot.text_style.align = crate::config::TextAlignSetting::Right;
        latest.screenshot.text_style.color = "#3B82F6".into();
        // 设置页随后只改了粗体和颜色。
        let mut snapshot = baseline.clone();
        snapshot.screenshot.text_style.bold = true;
        snapshot.screenshot.text_style.color = "#FF0000".into();

        let merged = settings_persist_merge(&latest, &snapshot, &baseline, false, None);
        let ts = &merged.screenshot.text_style;
        assert_eq!(ts.font_size, 42.0, "编辑器写的字号不能被开窗快照冲掉");
        assert_eq!(ts.align, crate::config::TextAlignSetting::Right);
        assert!(ts.bold, "本页改的粗体要落盘");
        assert_eq!(ts.color, "#FF0000", "同一项两边都改时以本页这次修改为准");
        assert_eq!(
            ts.corner_radius,
            crate::config::TextStyle::default().corner_radius
        );
    }

    /// 全局重置与「标注」页重置都把文字样式整份带回默认，编辑器写过的值也不留。
    #[test]
    fn resets_bring_text_style_back_to_defaults_over_editor_values() {
        let defaults = Settings::default();
        let mut latest = defaults.clone();
        latest.screenshot.text_style.font_size = 54.0;
        latest.screenshot.text_style.bold = true;
        latest.screenshot.text_style.frame = crate::config::TextFrameSetting::Ellipse;

        let all = settings_persist_merge(&latest, &defaults, &defaults, true, None);
        assert_eq!(all.screenshot.text_style, defaults.screenshot.text_style);

        // 单页重置：开窗快照恰好就是默认值，差异判断看不出来，靠 force_page。
        let mut snapshot = defaults.clone();
        assert!(model::reset_page(&mut snapshot, Page::Annotation));
        let page =
            settings_persist_merge(&latest, &snapshot, &defaults, false, Some(Page::Annotation));
        assert_eq!(page.screenshot.text_style, defaults.screenshot.text_style);

        // 「截图」页重置不再带走文字样式（它归「标注」页）。
        let mut snapshot = defaults.clone();
        assert!(model::reset_page(&mut snapshot, Page::Screenshot));
        let shot =
            settings_persist_merge(&latest, &snapshot, &defaults, false, Some(Page::Screenshot));
        assert_eq!(shot.screenshot.text_style, latest.screenshot.text_style);

        // 别的页重置不碰文字样式。
        let other =
            settings_persist_merge(&latest, &defaults, &defaults, false, Some(Page::Output));
        assert_eq!(other.screenshot.text_style, latest.screenshot.text_style);
    }
}
