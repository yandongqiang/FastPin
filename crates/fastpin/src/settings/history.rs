//! 历史记录：历史设置（开关/保留/上限/磁盘/目录）与历史页（列表/缩略图/筛选/复制/删除/轮询）。从 settings/mod.rs 原样搬出（S4）。

use super::*;

/// 「历史图片」内嵌页的呈现方式。会话内状态即可，不需要持久化。
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum HistoryViewMode {
    /// 瀑布流宫格：卡片按最矮列投放。
    #[default]
    Grid,
    /// 单列列表：小缩略图 + 详细信息。
    List,
}

/// History page state: the embedded gallery grid.
pub(super) struct HistoryState {
    /// Embedded "历史图片" gallery state. The standalone Page::History renders
    /// the same grid as the dedicated gallery window, so the images are visible
    /// the moment the user opens the nav option instead of a near-empty page.
    records: Vec<HistoryRecord>,
    thumbs: HashMap<String, Option<Arc<RenderImage>>>,
    /// Modification time (unix millis) of the image each cached thumb was built
    /// from. A cached thumb is reused only while this still matches the file.
    thumb_mtime: HashMap<String, u64>,
    thumb_seq: u64,
    status: SharedString,
    /// index.json 读取失败的原因。非空时历史图片可能仍在磁盘上，页面不能
    /// 显示成空历史；状态栏和空态提示都会据此给出可见的损坏说明。
    index_error: Option<String>,
    /// Incremented on every history status change so an older auto-fade timer
    /// cannot clear a newer message.
    status_seq: u64,
    selected: Option<String>,
    /// Destructive history actions ask for a second click, matching the global
    /// reset pattern: the first click arms, the second performs the action.
    confirm_delete: bool,
    confirm_clear: bool,
    /// Source filter for the embedded gallery ("all" / a record source string).
    filter: String,
    /// 宫格 / 列表切换状态（仅本次会话有效）。
    view_mode: HistoryViewMode,
    /// 宫格容器的真实宽度。GPUI 此 fork 没有 `on_bounds_changed`，由 canvas
    /// 的 prepaint 回调写入；仅宽度变化时 `notify()` 触发重排。
    grid_width: Rc<Cell<f32>>,
    /// Last history index revision this view loaded. A 400ms poll compares it
    /// with `history_revision()` so a capture copied on the bare export thread
    /// appears without the user pressing 刷新.
    revision_seen: u64,
    /// Guards against spawning more than one history polling task. The task
    /// clears it when the History page (or the whole window) is left.
    poll_running: bool,
}

impl HistoryState {
    pub(super) fn new(window: &Window) -> Self {
        Self {
            records: Vec::new(),
            thumbs: HashMap::new(),
            thumb_mtime: HashMap::new(),
            thumb_seq: 0,
            status: SharedString::default(),
            index_error: None,
            status_seq: 0,
            selected: None,
            confirm_delete: false,
            confirm_clear: false,
            filter: "all".to_string(),
            view_mode: HistoryViewMode::Grid,
            // 近似值：页面内容区宽度 ≈ 视口宽 - 导航(200) - 内边距(24*2)。
            // 历史页不套 `CONTENT_MAX_W`，首帧由 canvas prepaint 用真实宽度覆盖。
            grid_width: Rc::new(Cell::new(
                (f32::from(window.viewport_size().width) - 248.0).max(240.0),
            )),
            revision_seen: crate::history::history_revision(),
            poll_running: false,
        }
    }

    /// Disarms the two-click delete / clear confirmations.
    pub(super) fn disarm_confirms(&mut self) {
        self.confirm_delete = false;
        self.confirm_clear = false;
    }
}

/// Gallery source-filter predicate. `"all"` accepts everything; other values
/// match a record's source string exactly.
fn history_matches_filter(source: &str, filter: &str) -> bool {
    filter == "all" || source == filter
}

/// Height of a `thumb_w`-wide preview for an image of `width × height`.
/// 极端比例做 clamp，避免过高/过宽的图片把瀑布流列撑得失衡。
fn thumb_height(thumb_w: f32, width: u32, height: u32) -> f32 {
    const MIN_H: f32 = 48.0;
    if width == 0 || height == 0 {
        return thumb_w;
    }
    (thumb_w * height as f32 / width as f32).clamp(MIN_H, thumb_w * 2.0)
}

/// 宫格列数与卡片宽度。卡片最窄 300（窄窗口放不下两张就退成单列），
/// 再把剩余宽度均分给每一列，所以窄窗口是一列、宽窗口会多出几列，
/// 且始终铺满容器。
fn gallery_geometry(inner_w: f32) -> (usize, f32) {
    const MIN_CARD_W: f32 = 300.0;
    const GAP: f32 = 16.0;
    let cols = (((inner_w + GAP) / (MIN_CARD_W + GAP)).floor() as usize).max(1);
    let card_w = (inner_w - (cols - 1) as f32 * GAP) / cols as f32;
    (cols, card_w.max(1.0))
}

/// Modification time of a history image in unix millis, used to decide whether
/// a cached thumbnail is still valid. `None` means the file could not be
/// inspected and forces a fresh decode.
fn history_file_mtime(path: &PathBuf) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(duration.as_millis() as u64)
}

impl SettingsView {
    /// Load history as soon as the window opens. The settings window can be
    /// launched directly into the History page (or opened there before any
    /// nav click), so waiting only for `go_page` would leave a blank grid.
    pub(super) fn load_history_on_open(&mut self, cx: &mut Context<Self>) {
        self.reload_history(cx);
    }

    fn toggle_history_enabled(&mut self, cx: &mut Context<Self>) {
        let h = &mut self.settings.history;
        h.enabled = !h.enabled;
        self.persist(cx);
    }

    fn toggle_history_keep(&mut self, cx: &mut Context<Self>) {
        let h = &mut self.settings.history;
        h.keep_permanently = !h.keep_permanently;
        self.persist(cx);
        // Retention changes apply to records already on disk, not just future
        // ones, so the new limit takes effect the moment it is chosen.
        self.prune_history_now();
    }

    /// Sentinel value used by the retention dropdown for the "永久" option.
    /// `0` never matches a numbered day option, and maps to `keep_permanently`.
    const RETENTION_FOREVER: u64 = 0;

    fn set_history_retention(&mut self, days: u64, cx: &mut Context<Self>) {
        self.open_select = None;
        let changed = {
            let h = &mut self.settings.history;
            if days == Self::RETENTION_FOREVER {
                // "永久" is a view of the same flag as the "始终保留" toggle —
                // never delete by age, no matter what retention_days says.
                let c = !h.keep_permanently;
                h.keep_permanently = true;
                c
            } else {
                let c = h.retention_days != days || h.keep_permanently;
                h.retention_days = days;
                h.keep_permanently = false;
                c
            }
        };
        if changed {
            self.persist(cx);
            self.prune_history_now();
        } else {
            cx.notify();
        }
    }

    fn set_history_limit(&mut self, limit: usize, cx: &mut Context<Self>) {
        self.open_select = None;
        if self.settings.history.limit != limit {
            self.settings.history.limit = limit;
            self.persist(cx);
            self.prune_history_now();
        } else {
            cx.notify();
        }
    }

    fn set_history_disk(&mut self, mib: u64, cx: &mut Context<Self>) {
        self.open_select = None;
        if self.settings.history.max_disk_mib != mib {
            self.settings.history.max_disk_mib = mib;
            self.persist(cx);
            self.prune_history_now();
        } else {
            cx.notify();
        }
    }

    /// Apply the current retention policy to records already on disk. Each
    /// history setter calls this after persisting so lowering a limit removes
    /// the excess immediately instead of waiting for the next save or launch.
    fn prune_history_now(&self) {
        let h = &self.settings.history;
        if let Ok(dir) = h.store_dir() {
            let store = crate::history::HistoryStore::new(dir);
            let retention = h.retention();
            // Prune is best-effort: a failed cleanup must never make the
            // settings change look like it failed to save.
            let _ = store.prune(&retention);
        }
    }

    fn open_history(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        crate::history_window::show_history_window(cx);
    }

    /// Build the store for the effective history directory (config override or
    /// the default `capture_history` folder).
    fn history_store(&self) -> Option<HistoryStore> {
        self.settings
            .history
            .store_dir()
            .ok()
            .map(HistoryStore::new)
    }

    /// Refresh the embedded history grid from disk. Called whenever the user
    /// opens the History page or changes its contents.
    pub(super) fn reload_history(&mut self, cx: &mut Context<Self>) {
        match self.history_store() {
            None => {
                self.history.records.clear();
                self.history.index_error = Some("历史目录不可用".to_string());
                self.set_history_status("历史目录不可用，无法读取历史记录", true, cx);
            }
            Some(store) => match store.list() {
                Ok(records) => {
                    let was_corrupt = self.history.index_error.is_some();
                    self.history.records = records;
                    self.history.index_error = None;
                    // 索引恢复正常时撤掉之前的损坏提示；用户刚做的删除 / 清空
                    // 提示是别的状态文案，不要误伤。
                    if was_corrupt {
                        self.history.status = SharedString::default();
                        self.history.status_seq = self.history.status_seq.wrapping_add(1);
                    }
                }
                Err(e) => {
                    self.history.records.clear();
                    self.history.index_error = Some(e.to_string());
                    self.set_history_status(
                        format!("历史索引损坏，图片仍在磁盘：{e}。可从「打开文件夹」查看原图。"),
                        true,
                        cx,
                    );
                }
            },
        }
        if self
            .history
            .selected
            .as_ref()
            .is_some_and(|id| !self.history.records.iter().any(|r| &r.id == id))
        {
            self.history.selected = None;
        }
        self.load_history_thumbs_async(cx);
        cx.notify();
    }

    /// Starts the single 400ms revision poll for the embedded history page.
    /// `add()` bumps the global revision from a bare export thread, so polling
    /// is the only way the view can notice a new capture. Each tick does at
    /// most one reload even if several captures landed in between. The loop
    /// ends itself when the view is dropped or the page is left; the running
    /// flag prevents duplicate loops when the page is re-entered.
    pub(super) fn start_history_poll(&mut self, cx: &mut Context<Self>) {
        if self.history.poll_running {
            return;
        }
        self.history.poll_running = true;
        // Anything saved before this point is already covered by the reload
        // performed on page entry.
        self.history.revision_seen = crate::history::history_revision();
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                // `this.update` fails once the window is gone — exit promptly.
                let keep_polling = this
                    .update(cx, |this, cx| {
                        if this.page != Page::History {
                            this.history.poll_running = false;
                            return false;
                        }
                        let revision = crate::history::history_revision();
                        if revision != this.history.revision_seen {
                            this.history.revision_seen = revision;
                            this.reload_history(cx);
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_polling {
                    break;
                }
            }
        })
        .detach();
    }

    /// Decode thumbnails off the UI thread, reusing the gallery window's
    /// decoder. A sequence number prevents a stale batch from overwriting a
    /// newer refresh's thumbnails. Thumbs already decoded from an unchanged
    /// file are reused, so re-entering the page does not re-decode everything.
    fn load_history_thumbs_async(&mut self, cx: &mut Context<Self>) {
        let seq = {
            self.history.thumb_seq = self.history.thumb_seq.wrapping_add(1);
            self.history.thumb_seq
        };
        let Some(store) = self.history_store() else {
            return;
        };
        // Keep only cache entries for records that still exist, then work out
        // which images actually need (re)decoding. A file is unchanged when its
        // modification time still matches the one the cached thumb was built
        // from; a missing/unreadable mtime forces a fresh decode.
        let live_ids: std::collections::HashSet<String> =
            self.history.records.iter().map(|r| r.id.clone()).collect();
        self.history.thumbs.retain(|id, _| live_ids.contains(id));
        self.history
            .thumb_mtime
            .retain(|id, _| live_ids.contains(id));

        let mut jobs: Vec<(String, PathBuf)> = Vec::new();
        for r in &self.history.records {
            let path = store.image_path(r);
            let mtime = history_file_mtime(&path);
            let cached = self.history.thumbs.contains_key(&r.id)
                && self.history.thumb_mtime.get(&r.id).copied() == mtime
                && mtime.is_some();
            if !cached {
                jobs.push((r.id.clone(), path));
            }
        }
        if jobs.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    jobs.into_iter()
                        .map(|(id, path)| {
                            let mtime = history_file_mtime(&path);
                            let thumb = crate::history_window::load_thumb(&path);
                            (id, mtime, thumb)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                if this.history.thumb_seq == seq {
                    for (id, mtime, thumb) in decoded {
                        if let Some(m) = mtime {
                            this.history.thumb_mtime.insert(id.clone(), m);
                        }
                        this.history.thumbs.insert(id, thumb);
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn history_selected_record(&self) -> Option<&HistoryRecord> {
        let id = self.history.selected.as_ref()?;
        self.history.records.iter().find(|r| &r.id == id)
    }

    /// Set a history status line. Transient messages fade after a few seconds;
    /// confirmation prompts (`persist`) stay until the next action. A sequence
    /// number stops an older timer from clearing a newer message.
    fn set_history_status(
        &mut self,
        text: impl Into<SharedString>,
        persist: bool,
        cx: &mut Context<Self>,
    ) {
        self.history.status = text.into();
        self.history.status_seq = self.history.status_seq.wrapping_add(1);
        let seq = self.history.status_seq;
        if !persist {
            cx.spawn(async move |this, cx: &mut AsyncApp| {
                cx.background_executor().timer(Duration::from_secs(4)).await;
                this.update(cx, |this, cx| {
                    if this.history.status_seq == seq {
                        this.history.status = SharedString::default();
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    fn history_copy_selected(&mut self, cx: &mut Context<Self>) {
        let Some(record) = self.history_selected_record().cloned() else {
            self.set_history_status("请先选择一张图片", false, cx);
            return;
        };
        let Some(store) = self.history_store() else {
            return;
        };
        let path = store.image_path(&record);
        match crate::codec::decode_bgra(&path) {
            Some((bgra, w, h)) => match crate::codec::set_clipboard_dib(&bgra, w, h, w * 4) {
                Ok(()) => self.set_history_status("已复制到剪贴板", false, cx),
                Err(e) => self.set_history_status(format!("复制失败：{e}"), false, cx),
            },
            None => self.set_history_status("图片解码失败", false, cx),
        }
    }

    fn history_delete_selected(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.history.selected.clone() else {
            self.set_history_status("请先选择一张图片", false, cx);
            return;
        };
        // Two-click confirmation: deletion is a two-phase, irreversible commit.
        if !self.history.confirm_delete {
            self.history.confirm_delete = true;
            self.history.confirm_clear = false;
            self.set_history_status("再次点击「删除」以确认删除这张图片", true, cx);
            return;
        }
        self.history.confirm_delete = false;
        let removed = match self.history_store() {
            Some(store) => store.remove(&id).map_err(|e| e.to_string()),
            None => Err("历史目录不可用".to_string()),
        };
        match removed {
            Ok(()) => {
                self.set_history_status("已删除", false, cx);
                self.history.selected = None;
                self.reload_history(cx);
            }
            Err(e) => self.set_history_status(
                format!("删除失败：{e}。若为索引损坏，图片仍在磁盘。"),
                false,
                cx,
            ),
        }
    }

    fn history_clear(&mut self, cx: &mut Context<Self>) {
        // Two-click confirmation: clearing wipes every record irreversibly.
        if !self.history.confirm_clear {
            self.history.confirm_clear = true;
            self.history.confirm_delete = false;
            self.set_history_status("再次点击「清空」以确认清空全部历史", true, cx);
            return;
        }
        self.history.confirm_clear = false;
        match self.history_store_clear() {
            Ok(()) => {
                self.set_history_status("已清空历史", false, cx);
                self.history.selected = None;
                self.reload_history(cx);
            }
            Err(msg) => self.set_history_status(msg, false, cx),
        }
    }

    /// Source filter for the embedded gallery. Changing it also disarms any
    /// pending destructive confirmation so a hidden item cannot be deleted.
    fn set_history_filter(&mut self, filter: &str, cx: &mut Context<Self>) {
        self.history.filter = filter.to_string();
        self.open_select = None;
        self.history.confirm_delete = false;
        self.history.confirm_clear = false;
        // A filtered-out selection must not stay selected.
        if let Some(id) = self.history.selected.clone() {
            let visible = self
                .history
                .records
                .iter()
                .any(|r| r.id == id && history_matches_filter(&r.source, &self.history.filter));
            if !visible {
                self.history.selected = None;
            }
        }
        cx.notify();
    }

    fn history_open_folder(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.history_store() else {
            self.set_history_status("历史目录不可用", false, cx);
            return;
        };
        let selected = self.history_selected_record().cloned();
        let had_selection = selected.is_some();
        match store.folder_target(selected.as_ref()) {
            crate::history::HistoryFolderTarget::Reveal(path) => match system::reveal_file(&path) {
                Ok(()) => self.set_history_status("已在文件夹中定位图片", false, cx),
                Err(e) => self.set_history_status(format!("定位失败：{e}"), false, cx),
            },
            crate::history::HistoryFolderTarget::OpenDir(dir) => match system::open_folder(&dir) {
                Ok(()) if had_selection => {
                    self.set_history_status("图片文件不存在，已打开历史目录", false, cx)
                }
                Ok(()) => self.set_history_status("已打开历史目录", false, cx),
                Err(e) => self.set_history_status(format!("打开失败：{e}"), false, cx),
            },
        }
    }

    /// Shared low-level history operations. Both the Data page and the embedded
    /// History page call these so the actual logic lives in one place; each
    /// caller keeps its own status channel and confirmation behaviour.
    fn history_dir(&self) -> std::result::Result<PathBuf, String> {
        self.settings
            .history
            .store_dir()
            .map_err(|e| format!("历史目录不可用：{e}"))
    }

    fn history_store_clear(&self) -> std::result::Result<(), String> {
        crate::history::HistoryStore::new(self.history_dir()?)
            .clear()
            .map_err(|e| format!("清空历史失败：{e}"))
    }

    /// Data-page "清空截图历史" button. Uses the Data page's status line and
    /// the same two-click confirmation as the History page.
    fn clear_history(&mut self, cx: &mut Context<Self>) {
        if !self.data.confirm_clear {
            self.data.confirm_clear = true;
            self.ok("再次点击「清空」以确认清空全部历史记录");
            cx.notify();
            return;
        }
        self.data.confirm_clear = false;
        match self.history_store_clear() {
            Ok(()) => self.ok("截图历史已清空"),
            Err(e) => self.fail(e),
        }
        cx.notify();
    }

    /// Data-page "打开历史目录" button. Uses the Data page's status line.
    fn open_history_dir(&mut self, cx: &mut Context<Self>) {
        match self
            .history_dir()
            .and_then(|dir| system::open_folder(&dir).map_err(|e| format!("打开历史目录失败：{e}")))
        {
            Ok(()) => {}
            Err(e) => self.fail(e),
        }
        cx.notify();
    }

    fn choose_history_dir(&mut self, cx: &mut Context<Self>) {
        // Start the picker at the effective directory (configured or default).
        let current = self.settings.history.store_dir().unwrap_or_default();
        match system::pick_folder(&current) {
            Ok(None) => {}
            Ok(Some(dir)) => {
                self.settings.history.dir = Some(dir);
                self.persist(cx);
            }
            Err(e) => {
                // 系统选择器返回的是英文 HRESULT（如 0x80004005），补上中文
                // 上下文；取消走上面的 Ok(None)，不会误报。
                self.fail(format!("选择目录失败：{e}，请重试"));
                cx.notify();
            }
        }
    }

    fn history_retention_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        // `let`, not `const`: the rows below reference Self::RETENTION_FOREVER,
        // and a nested const item cannot use Self from its enclosing type.
        let days: [(&str, u64); 5] = [
            ("1 天", 1),
            ("7 天", 7),
            ("30 天", 30),
            ("90 天", 90),
            ("永久", Self::RETENTION_FOREVER),
        ];
        let h = &self.settings.history;
        // "永久" is backed by keep_permanently, not a day count (the config
        // layer clamps retention_days to 365, so a large value could never
        // actually mean "forever"). Reflect that in both the label and check.
        let current: SharedString = if h.keep_permanently {
            "永久".into()
        } else {
            // 手改配置可能写入超界天数（如 5000）：显示与实际清理保持一致，
            // 都用 clamp 后的 getter，而不是原始字段。
            let days_value = h.retention_days();
            days.iter()
                .find(|(_, d)| *d == days_value)
                .map(|(label, _)| (*label).into())
                .unwrap_or_else(|| format!("{} 天", days_value).into())
        };
        let rows = days
            .iter()
            .map(|(label, d)| {
                // Copy the day out of the local array: the listener is 'static
                // and cannot borrow from `days`, which is dropped at return.
                let day = *d;
                let selected = if day == Self::RETENTION_FOREVER {
                    h.keep_permanently
                } else {
                    !h.keep_permanently && day == h.retention_days()
                };
                widgets::select_option(("hist-ret", day as u32), *label, selected).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_history_retention(day, cx)),
                )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::HistoryRetention,
            "保留期限",
            "超过该天数的历史记录会在启动时、保存后以及更改后立即清理已有记录；选择“永久”等同于开启“始终保留”。",
            current,
            rows,
        )
    }

    fn history_limit_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        const LIMITS: [(&str, usize); 5] = [
            ("20 张", 20),
            ("50 张", 50),
            ("100 张", 100),
            ("300 张", 300),
            ("1000 张", 1000),
        ];
        let h = &self.settings.history;
        // 与 config::History::limit 的 clamp 保持一致，手改的超界值不误导用户。
        let limit = h.limit();
        let current: SharedString = format!("{} 张", limit).into();
        let rows = LIMITS
            .iter()
            .map(|(label, n)| {
                widgets::select_option(("hist-limit", *n as u32), *label, *n == limit)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| this.set_history_limit(*n, cx)),
                    )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::HistoryLimit,
            "数量上限",
            "最多保留的记录条数，超出后删除最旧的。",
            current,
            rows,
        )
    }

    fn history_disk_row(&self, cx: &mut Context<Self>) -> gpui::Div {
        const SIZES: [(&str, u64); 5] = [
            ("128 MB", 128),
            ("512 MB", 512),
            ("1 GB", 1024),
            ("4 GB", 4096),
            ("10 GB", 10240),
        ];
        let h = &self.settings.history;
        // getter 返回字节，这里转回 MiB 显示；单位与 config 的 clamp 保持一致。
        let max_disk_mib = h.max_disk_bytes() / (1024 * 1024);
        let current: SharedString = if max_disk_mib >= 1024 {
            format!("{} GB", max_disk_mib / 1024).into()
        } else {
            format!("{} MB", max_disk_mib).into()
        };
        let rows = SIZES
            .iter()
            .map(|(label, m)| {
                widgets::select_option(("hist-disk", *m as u32), *label, *m == max_disk_mib)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| this.set_history_disk(*m, cx)),
                    )
            })
            .collect();
        self.select_row(
            cx,
            SelectId::HistoryDisk,
            "占用上限",
            "历史目录的最大体积，超出后删除最旧的记录。",
            current,
            rows,
        )
    }

    /// History controls, owned by the Data page. Kept as a row builder so the
    /// search index and the rendered page stay in the same place.
    pub(super) fn history_rows(&self, cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let h = &self.settings.history;
        let store_dir: SharedString = match h.store_dir() {
            // 历史目录内部用 `\\?\` 长路径读写，显示时还原成普通路径。
            Ok(p) => crate::config::shell_path(&p).display().to_string().into(),
            Err(e) => format!("{e}").into(),
        };
        let location = widgets::stack(
            "历史目录",
            "历史图片是保存截图的独立副本；删除这里的记录不影响原截图文件。",
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .child(widgets::path_line(store_dir).flex_1().min_w(px(0.)))
                .child(widgets::button("hist-dir-change", "更改").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.choose_history_dir(cx)),
                ))
                .child(
                    widgets::button("hist-dir-open", "打开文件夹").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.open_history_dir(cx)),
                    ),
                ),
        );
        let actions = widgets::row("浏览历史", "打开历史窗口，查看、复制或删除以往截图。").child(
            widgets::control(
                widgets::button("hist-open-window", "查看历史").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.open_history(window, cx)),
                ),
            ),
        );
        let clear_label = if self.data.confirm_clear {
            "再次点击清空"
        } else {
            "清空"
        };
        let clear =
            widgets::row("清空历史", "删除所有历史记录；此操作不可撤销。").child(widgets::control(
                widgets::danger_button("hist-clear", clear_label).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.clear_history(cx)),
                ),
            ));

        vec![
            widgets::row("记录截图历史", "保存截图时自动留存一份副本到历史目录。").child(
                widgets::control(widgets::toggle("hist-enabled", h.enabled).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.toggle_history_enabled(cx)),
                )),
            ),
            self.history_retention_row(cx),
            self.history_limit_row(cx),
            self.history_disk_row(cx),
            widgets::row("始终保留", "开启后忽略保留期限，只按数量与体积上限清理。").child(
                widgets::control(
                    widgets::toggle("hist-keep", h.keep_permanently).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.toggle_history_keep(cx)),
                    ),
                ),
            ),
            location,
            actions,
            clear,
        ]
    }

    /// 视图切换按钮（宫格 / 列表），当前模式高亮。样式与独立历史窗口一致。
    fn history_view_toggle(
        &self,
        id: &'static str,
        label: &'static str,
        mode: HistoryViewMode,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.history.view_mode == mode;
        div()
            .id(id)
            .flex_none()
            .h(px(24.))
            .px(px(10.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::radius_sm())
            .text_size(px(11.))
            .cursor(CursorStyle::PointingHand)
            .bg(if active {
                theme::accent()
            } else {
                theme::elevated_surface()
            })
            .text_color(if active {
                theme::on_accent()
            } else {
                theme::primary_fg()
            })
            .border_1()
            .border_color(if active {
                theme::accent()
            } else {
                theme::border()
            })
            .hover(|s| s.border_color(theme::accent_hover()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.history.view_mode = mode;
                    cx.notify();
                }),
            )
            .child(label)
    }

    /// 列表模式下的单行历史卡片：左侧小缩略图，右侧日期 / 尺寸 / 大小 / 来源。
    /// 点击整行即选中该图片，与宫格卡片行为一致。
    fn history_list_row(
        &self,
        record: &HistoryRecord,
        index: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        const ROW_THUMB_W: f32 = 80.0;
        const ROW_PAD: f32 = 8.0;

        let selected = self.history.selected.as_ref() == Some(&record.id);
        let id = record.id.clone();
        let thumb = self.history.thumbs.get(&record.id).and_then(|t| t.clone());
        // 小缩略图按原图比例缩放，限制在合理区间避免把行撑得过高/过矮。
        let thumb_h = if record.width == 0 || record.height == 0 {
            ROW_THUMB_W
        } else {
            (ROW_THUMB_W * record.height as f32 / record.width as f32).clamp(44.0, 80.0)
        };

        div()
            .id(("settings-history-row", index))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .p(px(ROW_PAD))
            .rounded(theme::radius_lg())
            .cursor(CursorStyle::PointingHand)
            .bg(if selected {
                theme::selection_wash()
            } else {
                theme::elevated_surface()
            })
            .border_1()
            .border_color(if selected {
                theme::accent()
            } else {
                theme::border()
            })
            .hover(|s| s.border_color(theme::accent_hover()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.history.selected = Some(id.clone());
                    this.history.status = SharedString::default();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(ROW_THUMB_W))
                    .h(px(thumb_h))
                    .rounded(theme::radius_sm())
                    .bg(theme::muted())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(match thumb {
                        Some(image) => img(ImageSource::Render(image))
                            .w(px(ROW_THUMB_W))
                            .h(px(thumb_h))
                            .object_fit(gpui::ObjectFit::Contain)
                            .rounded(theme::radius_sm())
                            .into_any_element(),
                        None => div()
                            .w(px(ROW_THUMB_W))
                            .h(px(thumb_h))
                            .rounded(theme::radius_sm())
                            .bg(theme::muted())
                            .flex()
                            .items_center()
                            .justify_center()
                            .child("无预览")
                            .into_any_element(),
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::primary_fg())
                            .child(crate::history::format_utc(record.created_ms)),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme::secondary_fg())
                            .child(format!("{} × {}", record.width, record.height)),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme::secondary_fg())
                            .child(model::human_size(record.bytes)),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme::secondary_fg())
                            .child(crate::history::source_label(&record.source)),
                    ),
            )
    }

    /// Embedded history gallery. This renders the *same* grid as the standalone
    /// history window so clicking "历史图片" in the nav shows the actual captured
    /// images — not a near-empty action page that looks like "nothing loaded".
    pub(super) fn page_history(&self, cx: &mut Context<Self>) -> impl IntoElement {
        const PAD: f32 = 12.0;

        // Only records matching the source filter are shown and counted.
        let visible: Vec<&HistoryRecord> = self
            .history
            .records
            .iter()
            .filter(|r| history_matches_filter(&r.source, &self.history.filter))
            .collect();
        let total_bytes: u64 = visible.iter().map(|r| r.bytes).sum();
        let total_label = model::human_size(total_bytes);

        // Source filter dropdown. New records use concrete source keys; older
        // ones kept `saved_to_file` / `copied_to_clipboard`, both still matched.
        const FILTERS: [(&str, &str); 7] = [
            ("all", "全部来源"),
            ("region", "普通截屏"),
            ("copyOnly", "快速截屏"),
            ("fullscreen", "截取全屏"),
            ("currentWindow", "截取当前窗口"),
            ("saved_to_file", "保存到文件（旧）"),
            ("copied_to_clipboard", "复制到剪贴板（旧）"),
        ];
        let filter_open = self.open_select == Some(SelectId::HistoryFilter);
        let current_label: SharedString = FILTERS
            .iter()
            .find(|(value, _)| *value == self.history.filter)
            .map(|(_, label)| *label)
            .unwrap_or("全部来源")
            .into();
        let filter_field = widgets::select(
            SharedString::from(format!("select-{}", SelectId::HistoryFilter as u8)),
            current_label,
            filter_open,
            Some(140.),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.open_select = if filter_open {
                    None
                } else {
                    Some(SelectId::HistoryFilter)
                };
                cx.notify();
            }),
        );
        let filter_value = self.history.filter.clone();
        let filter_rows = FILTERS
            .iter()
            .enumerate()
            .map(|(i, (value, label))| {
                let value = value.to_string();
                let selected = value == filter_value;
                widgets::select_option(("hist-filter", i), *label, selected).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_history_filter(&value, cx)),
                )
            })
            .collect::<Vec<_>>();
        let filter_control = div()
            .relative()
            .child(filter_field)
            .when(filter_open, |el| {
                el.child(deferred(
                    div()
                        .absolute()
                        .top(px(DROPDOWN_TOP))
                        .right(px(0.))
                        .w(px(140.))
                        .child(
                            widgets::select_list("select-list-hist-filter").children(filter_rows),
                        ),
                ))
            });

        const GAP: f32 = 16.0;
        // 卡片中除缩略图以外的固定高度估算：上下内边距 + 边框。
        // 只用于瀑布流列高平衡，不影响卡片真实布局。
        // Grid cards show the image only, so the chrome is just the card padding.
        const CARD_CHROME_H: f32 = 2.0 * PAD + 2.0;

        let view_id = cx.entity_id();
        let width_cell = self.history.grid_width.clone();

        let gallery = if visible.is_empty() {
            let (title, hint) = if self.history.records.is_empty() {
                if self.history.index_error.is_some() {
                    (
                        "历史索引损坏，图片仍在磁盘。",
                        "请从「打开文件夹」查看原图，或检查 index.json 后刷新重试。",
                    )
                } else {
                    (
                        "还没有截图历史。",
                        "保存截图或将截图复制到剪贴板后会自动记录到这里。",
                    )
                }
            } else {
                ("当前筛选下没有图片。", "试试将来源筛选切换为“全部来源”。")
            };
            div()
                .id("settings-history-grid")
                .w_full()
                .py(px(60.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(theme::secondary_fg())
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme::secondary_fg())
                        .child(hint),
                )
        } else if self.history.view_mode == HistoryViewMode::List {
            // 列表模式：纵向堆叠的单行卡片。
            let mut list = div()
                .id("settings-history-list")
                .w_full()
                .flex()
                .flex_col()
                .gap(px(8.));
            for (i, record) in visible.iter().enumerate() {
                list = list.child(self.history_list_row(record, i, cx));
            }
            list
        } else {
            // 宫格模式：Masonry 瀑布流。列数由实测容器宽度决定：窄窗口一列，
            // 宽窗口多列；每列等宽并均分剩余空间，保证宫格铺满整行。
            let w = width_cell.get();
            let inner_w = (w - 2.0 * PAD).max(1.0);
            let (cols, card_w) = gallery_geometry(inner_w);
            let thumb_w = (card_w - 2.0 * PAD).max(1.0);
            let mut col_heights = vec![0.0f32; cols];
            let mut placements: Vec<((f32, f32), &HistoryRecord, usize)> =
                Vec::with_capacity(visible.len());
            for (i, record) in visible.iter().enumerate() {
                let card_h =
                    thumb_height(thumb_w, record.width, record.height) + CARD_CHROME_H + GAP;
                // 投放到当前最矮的一列；相同高度时保留靠左的优先级。
                let col = col_heights
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
                    .map(|(c, _)| c)
                    .unwrap_or(0);
                let x = PAD + col as f32 * (card_w + GAP);
                let y = col_heights[col];
                col_heights[col] += card_h;
                placements.push(((x, y), *record, i));
            }
            let max_h = col_heights.iter().copied().fold(0.0f32, f32::max).max(PAD);

            let mut grid = div()
                .id("settings-history-grid")
                .relative()
                .w_full()
                .h(px(max_h))
                // 用 canvas 的 prepaint 读取真实容器宽度；只有变化超过 1px 才
                // notify 重排，避免滚动条或舍入误差引起的抖动。
                .child(
                    canvas(
                        move |bounds, _, app| {
                            let new_w: f32 = bounds.size.width.into();
                            if (new_w - width_cell.get()).abs() > 1.0 {
                                width_cell.set(new_w);
                                app.notify(view_id);
                            }
                        },
                        |_, _, _, _| (),
                    )
                    .w_full()
                    .h(px(1.)),
                );

            for ((x, y), record, i) in placements {
                let selected = self.history.selected.as_ref() == Some(&record.id);
                let id = record.id.clone();
                let thumb = self.history.thumbs.get(&record.id).and_then(|t| t.clone());
                let thumb_h = thumb_height(thumb_w, record.width, record.height);
                grid = grid.child(
                    div()
                        .id(("settings-history-card", i))
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(card_w))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .p(px(PAD))
                        .rounded(theme::radius_lg())
                        .cursor(CursorStyle::PointingHand)
                        .bg(if selected {
                            theme::selection_wash()
                        } else {
                            theme::elevated_surface()
                        })
                        .border_1()
                        .border_color(if selected {
                            theme::accent()
                        } else {
                            theme::border()
                        })
                        .hover(|s| s.border_color(theme::accent_hover()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.history.selected = Some(id.clone());
                                this.history.status = SharedString::default();
                                cx.notify();
                            }),
                        )
                        // 缩略图宽度跟随列宽，高度按原图比例（record.width/height）计算。
                        .child(
                            div()
                                .w_full()
                                .h(px(thumb_h))
                                .rounded(theme::radius().min(theme::radius_lg()))
                                .bg(theme::muted())
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(match thumb {
                                    Some(image) => img(ImageSource::Render(image))
                                        .w_full()
                                        .h(px(thumb_h))
                                        .object_fit(gpui::ObjectFit::Contain)
                                        .rounded(theme::radius().min(theme::radius_lg()))
                                        .into_any_element(),
                                    None => div()
                                        .w_full()
                                        .h(px(thumb_h))
                                        .rounded(theme::radius().min(theme::radius_lg()))
                                        .bg(theme::muted())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child("无预览")
                                        .into_any_element(),
                                }),
                        ),
                );
            }
            grid
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::primary_fg())
                            .child(format!("{} 张图片", visible.len())),
                    )
                    .child(div().w(px(1.)).h(px(10.)).bg(theme::border()))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::secondary_fg())
                            .child(total_label),
                    )
                    .child(div().flex_1())
                    .child(filter_control),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    // 宫格 / 列表切换：选中项用强调色高亮。
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.))
                            .child(self.history_view_toggle(
                                "hist-view-grid",
                                "宫格",
                                HistoryViewMode::Grid,
                                cx,
                            ))
                            .child(self.history_view_toggle(
                                "hist-view-list",
                                "列表",
                                HistoryViewMode::List,
                                cx,
                            )),
                    )
                    .child(widgets::button("hist-refresh", "刷新").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.reload_history(cx)),
                    ))
                    .child(
                        widgets::button("hist-open-window", "独立窗口打开").on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| this.open_history(window, cx)),
                        ),
                    )
                    .child(widgets::button("hist-folder", "打开文件夹").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.history_open_folder(cx)),
                    ))
                    .child(widgets::button("hist-copy", "复制").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.history_copy_selected(cx)),
                    ))
                    .child(
                        widgets::button(
                            "hist-delete",
                            if self.history.confirm_delete {
                                "再次点击删除"
                            } else {
                                "删除"
                            },
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.history_delete_selected(cx)),
                        ),
                    )
                    .child(
                        widgets::button(
                            "hist-clear",
                            if self.history.confirm_clear {
                                "再次点击清空"
                            } else {
                                "清空"
                            },
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.history_clear(cx)),
                        ),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(if self.history.status.is_empty() {
                        theme::secondary_fg()
                    } else {
                        theme::accent()
                    })
                    .child(self.history.status.clone()),
            )
            .child(gallery)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_thumb_height_follows_aspect_ratio_with_clamp() {
        // 16:9 → 176 * 9 / 16 = 99
        assert_eq!(thumb_height(176.0, 1920, 1080), 99.0);
        // 1:1 → 176
        assert_eq!(thumb_height(176.0, 1000, 1000), 176.0);
        // 极宽图 → 下限 48
        assert_eq!(thumb_height(176.0, 10000, 100), 48.0);
        // 极高图 → 上限 176 * 2 = 352
        assert_eq!(thumb_height(176.0, 100, 10000), 352.0);
        // 尺寸缺失时回退方形
        assert_eq!(thumb_height(176.0, 0, 0), 176.0);
    }

    #[test]
    fn gallery_columns_follow_the_container_width() {
        const GAP: f32 = 16.0;
        // 最小窗口（860）的内容宽约 612：退成单列。
        let (cols, card_w) = gallery_geometry(612.0);
        assert_eq!(cols, 1);
        assert_eq!(card_w, 612.0);

        // 窄窗口单列；默认窗口两列；宽窗口更多列。
        let (cols, card_w) = gallery_geometry(520.0);
        assert_eq!(cols, 1);
        assert_eq!(card_w, 520.0);

        let (cols, card_w) = gallery_geometry(728.0);
        assert_eq!(cols, 2);
        assert_eq!(card_w, (728.0 - GAP) / 2.0);

        let (cols, card_w) = gallery_geometry(1252.0);
        assert_eq!(cols, 4);
        assert_eq!(card_w, (1252.0 - 3.0 * GAP) / 4.0);

        // 每列等宽且铺满容器（误差只来自浮点）。
        for inner in [520.0, 728.0, 900.0, 1252.0, 1800.0] {
            let (cols, card_w) = gallery_geometry(inner);
            assert!(cols >= 1);
            assert!(card_w >= 300.0 || cols == 1, "inner={inner} card={card_w}");
            assert!(
                (cols as f32 * card_w + (cols - 1) as f32 * GAP - inner).abs() < 0.01,
                "inner={inner}"
            );
        }
    }

    #[test]
    fn history_source_filter_matches_all_and_exact_sources() {
        assert!(history_matches_filter("saved_to_file", "all"));
        assert!(history_matches_filter("copied_to_clipboard", "all"));
        assert!(history_matches_filter("saved_to_file", "saved_to_file"));
        assert!(!history_matches_filter(
            "saved_to_file",
            "copied_to_clipboard"
        ));
        assert!(!history_matches_filter(
            "copied_to_clipboard",
            "saved_to_file"
        ));
        assert!(!history_matches_filter("clipboard", "copied_to_clipboard"));
    }
}
