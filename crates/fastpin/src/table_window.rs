//! 表格编辑窗口 — FastPin front end for [`crate::table`].
//!
//! 参照 snow-shot 的 `ScreenshotTableEditor`，但用 GPUI 实现：canvas 自绘网格 /
//! 合并格 / 选区，单元格文字用绝对定位的 div 裁剪显示，编辑态用 gpui-component
//! 的 `Input` 覆盖在单元格上。所有编辑原语都直接调用 `crate::table` 的纯逻辑，
//! 每次修改前克隆当前文档压入撤销栈（上限 100 步）。

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    actions, canvas, div, point, prelude::*, px, size, App, BorderStyle, Bounds, Context,
    CursorStyle, Entity, FocusHandle, Focusable, FontWeight, KeyBinding, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Render, SharedString, Stateful, Window,
    WindowBounds, WindowHandle, WindowOptions,
};
use gpui_component::input::{Input, InputEvent, InputState};

use crate::overlay::theme;
use crate::table::{self, TableDoc, TableRange};

const KEY_CONTEXT: &str = "TableWindow";
const CELL_W: f32 = 120.0;
const ROW_H: f32 = 28.0;
const UNDO_LIMIT: usize = 100;
/// 两次左键按下视为双击的宽松时间窗。
const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(500);
/// Windows 原生双击只有几像素容差；轻抖就可能跨过单元格边界。这里用自己的
/// 容差，并按第一次落点所在的单元格编辑，避免「点了却跑到相邻格」。
const DOUBLE_CLICK_SLOP: f32 = 12.0;

/// 这次按下是否是上次点击后的补击。命中时返回第一次点击的单元格。
fn repeated_click_cell(
    last: Option<(gpui::Point<Pixels>, (usize, usize), Instant)>,
    position: gpui::Point<Pixels>,
    now: Instant,
) -> Option<(usize, usize)> {
    let (at_position, cell, at) = last?;
    if now.duration_since(at) > DOUBLE_CLICK_INTERVAL {
        return None;
    }
    let dx = (f32::from(position.x) - f32::from(at_position.x)).abs();
    let dy = (f32::from(position.y) - f32::from(at_position.y)).abs();
    (dx <= DOUBLE_CLICK_SLOP && dy <= DOUBLE_CLICK_SLOP).then_some(cell)
}
/// 窗口里除表格外的高度：标题栏（gpui-component `TITLE_BAR_HEIGHT`）+ 工具栏 +
/// 状态栏 + 表格容器的上下内边距。
const CHROME_H: f32 = 34.0 + 46.0 + 38.0 + 32.0;
/// 表格容器的左右内边距 + 边框 / 滚动条余量。
const CHROME_W: f32 = 32.0 + 12.0;
const MIN_WINDOW_W: f32 = 760.0;
const MIN_WINDOW_H: f32 = 420.0;

actions!(
    table_window,
    [
        CloseTable,
        TableMerge,
        TableSplit,
        TableUndo,
        TableRedo,
        TableReset,
        TableSaveXlsx,
        TableSaveCsv,
        TableCopy,
        TablePaste,
        TableClear,
        TableSelectAll,
        TableEdit,
        TableMoveUp,
        TableMoveDown,
        TableMoveLeft,
        TableMoveRight,
    ]
);

thread_local! {
    static TABLE_WINDOWS: RefCell<Vec<(u64, WindowHandle<TableWindowView>)>> =
        const { RefCell::new(Vec::new()) };
    static KEYS_BOUND: Cell<bool> = const { Cell::new(false) };
}
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// 按表格行列数估算窗口大小：刚好放下表格时窗口不出现滚动条，大表格则封顶，
/// 由表格区域自己滚动。上限同时避开任务栏与屏幕边缘。
fn preferred_window_size(doc: &TableDoc, screen: Option<gpui::Size<Pixels>>) -> gpui::Size<Pixels> {
    // 留出窗口边框与屏幕边距；没有屏幕信息时用 1440×1000 兜底。
    let width_cap = screen
        .map(|s| f32::from(s.width) - 80.0)
        .unwrap_or(1440.0)
        .clamp(MIN_WINDOW_W, 1440.0);
    let height_cap = screen
        .map(|s| f32::from(s.height) - 120.0)
        .unwrap_or(1000.0)
        .clamp(MIN_WINDOW_H, 1000.0);

    let grid_w = doc.cols() as f32 * CELL_W + CHROME_W;
    let grid_h = doc.rows() as f32 * ROW_H + CHROME_H;
    size(
        px(grid_w.max(MIN_WINDOW_W).min(width_cap)),
        px(grid_h.max(MIN_WINDOW_H).min(height_cap)),
    )
}

/// 打开（或激活）表格编辑窗口。识别完成后的入口。
pub fn show_table_window(doc: TableDoc, cx: &mut App) {
    bind_keys(cx);
    prune_closed(cx);
    let wanted = preferred_window_size(&doc, cx.primary_display().map(|d| d.visible_bounds().size));

    // 已经有一个编辑窗口时直接载入新的识别结果并调整大小，避免结果被丢掉。
    if let Some(handle) = TABLE_WINDOWS.with(|slot| slot.borrow().last().map(|(_, handle)| *handle))
    {
        let updated = handle
            .update(cx, |view, window, cx| {
                view.replace_doc(doc.clone(), cx);
                window.resize(wanted);
                window.activate_window();
                window.focus(&view.focus_handle, cx);
            })
            .is_ok();
        if updated {
            return;
        }
        // 句柄已失效：上面已经清理过，继续走新建流程。
        prune_closed(cx);
    }

    let bounds = Bounds::centered(None, wanted, cx);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            focus: true,
            show: true,
            is_movable: true,
            is_resizable: true,
            is_minimizable: true,
            window_min_size: Some(size(px(MIN_WINDOW_W), px(MIN_WINDOW_H))),
            ..gpui_kit::component::TitleBar::window_options()
        },
        |window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            cx.new(|cx| TableWindowView::new(cx, doc, input))
        },
    );
    let handle = match opened {
        Ok(h) => h,
        Err(e) => {
            crate::perf::log_app(&format!("table window failed: {e}"));
            return;
        }
    };
    if handle
        .update(cx, |view, window, cx| {
            // 识别是从截图覆盖层发起的：新建的编辑器必须显式置前，否则仍停留
            // 在截图会话的窗口上，看起来像「没有跳转」。
            window.activate_window();
            window.focus(&view.focus_handle, cx);
            window.on_window_should_close(cx, move |_, cx| {
                forget(id);
                cx.refresh_windows();
                true
            });
        })
        .is_err()
    {
        return;
    }
    TABLE_WINDOWS.with(|slot| slot.borrow_mut().push((id, handle)));
}

fn bind_keys(cx: &mut App) {
    if KEYS_BOUND.get() {
        return;
    }
    KEYS_BOUND.set(true);
    let context = Some(KEY_CONTEXT);
    cx.bind_keys(vec![
        KeyBinding::new("escape", CloseTable, context),
        KeyBinding::new("ctrl-m", TableMerge, context),
        KeyBinding::new("ctrl-shift-m", TableSplit, context),
        KeyBinding::new("ctrl-z", TableUndo, context),
        KeyBinding::new("ctrl-y", TableRedo, context),
        KeyBinding::new("ctrl-shift-z", TableRedo, context),
        KeyBinding::new("ctrl-s", TableSaveXlsx, context),
        KeyBinding::new("ctrl-e", TableSaveCsv, context),
        KeyBinding::new("ctrl-c", TableCopy, context),
        KeyBinding::new("ctrl-v", TablePaste, context),
        KeyBinding::new("ctrl-a", TableSelectAll, context),
        KeyBinding::new("delete", TableClear, context),
        KeyBinding::new("backspace", TableClear, context),
        KeyBinding::new("f2", TableEdit, context),
        KeyBinding::new("enter", TableEdit, context),
        KeyBinding::new("up", TableMoveUp, context),
        KeyBinding::new("down", TableMoveDown, context),
        KeyBinding::new("left", TableMoveLeft, context),
        KeyBinding::new("right", TableMoveRight, context),
    ]);
}

fn prune_closed(cx: &mut App) {
    TABLE_WINDOWS.with(|slot| {
        slot.borrow_mut()
            .retain(|(_, handle)| handle.update(cx, |_, _, _| ()).is_ok());
    });
}

fn forget(id: u64) {
    TABLE_WINDOWS.with(|slot| slot.borrow_mut().retain(|(open, _)| *open != id));
}

#[derive(Clone, Copy)]
enum MenuAction {
    Copy,
    Paste,
    Clear,
    Merge,
    Split,
}

pub struct TableWindowView {
    focus_handle: FocusHandle,
    /// 内嵌在识别结果窗口时不画标题栏，工具栏移到内容下方。
    embedded: bool,
    /// 识别结果（重置目标）。
    baseline: TableDoc,
    doc: TableDoc,
    undo: Vec<TableDoc>,
    redo: Vec<TableDoc>,
    selection: Option<TableRange>,
    /// 拖选起点（格子坐标）。
    drag_anchor: Option<(usize, usize)>,
    /// 上一次左键落点（窗口坐标）、所在单元格与时间。Windows 的双击像素容差
    /// 只有几像素，手抖就会让 GPUI 的 click_count 退回 1 甚至跨到相邻格。
    last_click: Option<(gpui::Point<Pixels>, (usize, usize), Instant)>,
    dragging: bool,
    /// 正在编辑的单元格锚点。
    editing: Option<(usize, usize)>,
    input: Entity<InputState>,
    /// canvas 在窗口中的实际位置，由 prepaint 写入，鼠标事件换算格坐标用。
    grid_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    menu_pos: Option<gpui::Point<Pixels>>,
    status: SharedString,
}

impl TableWindowView {
    fn new(cx: &mut Context<Self>, doc: TableDoc, input: Entity<InputState>) -> Self {
        Self::build(cx, doc, input, false)
    }

    /// 识别结果窗口内嵌的表格编辑器：状态与编辑逻辑与独立窗口完全一致，
    /// 只是不画标题栏、工具栏放在表格下方。
    pub fn new_embedded(cx: &mut Context<Self>, doc: TableDoc, input: Entity<InputState>) -> Self {
        Self::build(cx, doc, input, true)
    }

    fn build(
        cx: &mut Context<Self>,
        doc: TableDoc,
        input: Entity<InputState>,
        embedded: bool,
    ) -> Self {
        cx.subscribe(&input, |this, _input, event, cx| {
            // 点击别处导致 Input 失焦时自动提交；Esc 取消会先清掉 editing，
            // 因此这里的 Blur 不会重复写入。
            if matches!(event, InputEvent::Blur) {
                this.commit_edit(cx);
            }
        })
        .detach();

        Self {
            focus_handle: cx.focus_handle(),
            embedded,
            baseline: doc.clone(),
            doc,
            undo: Vec::new(),
            redo: Vec::new(),
            selection: None,
            drag_anchor: None,
            last_click: None,
            dragging: false,
            editing: None,
            input,
            grid_bounds: Rc::new(Cell::new(None)),
            menu_pos: None,
            status: "单击选中，双击编辑；拖动选择矩形区域。".into(),
        }
    }

    /// 载入新的识别结果：重置撤销栈、选区与编辑状态，基线同步更新。
    pub fn replace_doc(&mut self, doc: TableDoc, cx: &mut Context<Self>) {
        self.baseline = doc.clone();
        self.doc = doc;
        self.undo.clear();
        self.redo.clear();
        self.selection = None;
        self.drag_anchor = None;
        self.last_click = None;
        self.dragging = false;
        self.editing = None;
        self.menu_pos = None;
        self.set_status("已载入新的识别结果。");
        cx.notify();
    }

    /// 识别结果窗口载入新截图时清空内嵌表格，避免旧的识别表格闪现。
    pub fn clear_doc(&mut self, cx: &mut Context<Self>) {
        let empty = TableDoc::new(1, 1, false).expect("1x1 表格始终有效");
        self.replace_doc(empty, cx);
    }

    /// 供识别结果窗口翻译表格、导出时读取当前文档。
    pub fn doc(&self) -> &TableDoc {
        &self.doc
    }

    // ---- 编辑原语 ---------------------------------------------------------

    fn push_undo(&mut self) {
        if self.undo.len() >= UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.undo.push(self.doc.clone());
        self.redo.clear();
    }

    fn set_status(&mut self, text: impl Into<SharedString>) {
        self.status = text.into();
    }

    fn select_cell(&mut self, row: usize, col: usize, cx: &mut Context<Self>) {
        self.selection = self.doc.span_range_at(row, col);
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        if !self.doc.is_empty() {
            self.selection = Some(TableRange::new(
                0,
                0,
                self.doc.rows() - 1,
                self.doc.cols() - 1,
            ));
            cx.notify();
        }
    }

    fn move_selection(&mut self, dr: i32, dc: i32, cx: &mut Context<Self>) {
        if self.doc.is_empty() {
            return;
        }
        let (top, left) = self
            .selection
            .map(|r| (r.top as i32, r.left as i32))
            .unwrap_or((0, 0));
        let row = (top + dr).clamp(0, self.doc.rows() as i32 - 1) as usize;
        let col = (left + dc).clamp(0, self.doc.cols() as i32 - 1) as usize;
        self.select_cell(row, col, cx);
    }

    fn merge(&mut self, cx: &mut Context<Self>) {
        let Some(range) = self.selection else {
            self.set_status("请先选择要合并的单元格。");
            cx.notify();
            return;
        };
        if !self.doc.can_merge(range) {
            self.set_status("选区不能合并：请选中完整单元格组成的矩形。");
            cx.notify();
            return;
        }
        self.push_undo();
        self.doc.merge(range);
        self.selection = self.doc.span_range_at(range.top, range.left);
        self.set_status("已合并单元格。");
        cx.notify();
    }

    fn split(&mut self, cx: &mut Context<Self>) {
        let Some(range) = self.selection else {
            self.set_status("请先选择要拆分的合并单元格。");
            cx.notify();
            return;
        };
        if !self.doc.can_split(range) {
            self.set_status("选区不是一个合并单元格。");
            cx.notify();
            return;
        }
        self.push_undo();
        self.doc.split(range);
        // 拆分后原来的选区不再是单个锚点，收敛到左上角单元格，避免后续合并 /
        // 清空仍指向一个跨多格的旧矩形。
        self.selection = self.doc.span_range_at(range.top, range.left);
        self.set_status("已拆分单元格。");
        cx.notify();
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        let Some(range) = self.selection else {
            self.set_status("请先选择要清空的单元格。");
            cx.notify();
            return;
        };
        self.push_undo();
        self.doc.clear(range);
        self.set_status("已清空选区内容。");
        cx.notify();
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        let Some(prev) = self.undo.pop() else {
            return;
        };
        self.redo.push(self.doc.clone());
        self.doc = prev;
        self.editing = None;
        self.set_status("已撤销。");
        cx.notify();
    }

    fn redo(&mut self, cx: &mut Context<Self>) {
        let Some(next) = self.redo.pop() else {
            return;
        };
        self.undo.push(self.doc.clone());
        self.doc = next;
        self.editing = None;
        self.set_status("已重做。");
        cx.notify();
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        if self.doc == self.baseline {
            return;
        }
        self.push_undo();
        self.doc = self.baseline.clone();
        self.editing = None;
        self.selection = None;
        self.set_status("已恢复为识别结果。");
        cx.notify();
    }

    // ---- 单元格编辑 -------------------------------------------------------

    fn begin_edit(&mut self, row: usize, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_edit(cx);
        let Some(span) = self.doc.span_range_at(row, col) else {
            return;
        };
        let anchor = (span.top, span.left);
        let text = self.doc.cell_text(anchor.0, anchor.1).to_string();
        self.selection = Some(span);
        self.editing = Some(anchor);
        self.input
            .update(cx, |state, cx| state.set_value(text, window, cx));
        let focus = self.input.read(cx).focus_handle(cx).clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    fn commit_edit(&mut self, cx: &mut Context<Self>) {
        let Some((row, col)) = self.editing.take() else {
            return;
        };
        let text = self.input.read(cx).value().to_string();
        if self.doc.cell_text(row, col) != text {
            self.push_undo();
            self.doc.set_cell_text(row, col, &text);
            self.set_status("已更新单元格。");
        }
        cx.notify();
    }

    fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        if self.editing.take().is_some() {
            cx.notify();
        }
    }

    // ---- 剪贴板 / 导出 ----------------------------------------------------

    pub fn copy(&mut self, cx: &mut Context<Self>) {
        let tsv = table::to_tsv(&self.doc, self.selection);
        match crate::codec::set_clipboard_text(&tsv) {
            Ok(()) => self.set_status("已复制选区到剪贴板。"),
            Err(e) => self.set_status(format!("复制失败：{e}")),
        }
        cx.notify();
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = crate::codec::clipboard_text() else {
            self.set_status("剪贴板中没有文本。");
            cx.notify();
            return;
        };
        let Some(source) = table::from_tsv(&text) else {
            self.set_status("剪贴板内容不是可粘贴的表格文本。");
            cx.notify();
            return;
        };
        if self.doc.is_empty() {
            return;
        }
        let (top, left) = self.selection.map(|r| (r.top, r.left)).unwrap_or((0, 0));
        self.push_undo();
        let mut changed = false;
        for r in 0..source.rows() {
            for c in 0..source.cols() {
                if !source.is_anchor(r, c) {
                    continue;
                }
                let row = top + r;
                let col = left + c;
                // 不改变现有行列数：超界直接截断。
                if row >= self.doc.rows() || col >= self.doc.cols() {
                    continue;
                }
                if self.doc.set_cell_text(row, col, source.cell_text(r, c)) {
                    changed = true;
                }
            }
        }
        if changed {
            self.set_status("已粘贴剪贴板内容。");
        } else {
            self.undo.pop();
            self.set_status("粘贴内容超出表格范围。");
        }
        cx.notify();
    }

    fn export_path(ext: &str) -> Result<PathBuf, String> {
        let dir = crate::config::screenshot_dir().map_err(|e| e.to_string())?;
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Ok(dir.join(format!("Table-{millis}.{ext}")))
    }

    pub fn save_xlsx(&mut self, cx: &mut Context<Self>) {
        let Some(bytes) = table::to_xlsx(&self.doc) else {
            self.set_status("表格为空，无法导出。");
            cx.notify();
            return;
        };
        let path = Self::export_path("xlsx").and_then(|path| {
            std::fs::write(&path, bytes)
                .map(|_| path)
                .map_err(|e| e.to_string())
        });
        match path {
            Ok(path) => self.set_status(format!(
                "已导出 XLSX：{}",
                crate::config::shell_path(&path).display()
            )),
            Err(e) => self.set_status(format!("导出 XLSX 失败：{e}")),
        }
        cx.notify();
    }

    fn save_csv(&mut self, cx: &mut Context<Self>) {
        let csv = table::to_csv(&self.doc);
        let path = Self::export_path("csv").and_then(|path| {
            std::fs::write(&path, csv.as_bytes())
                .map(|_| path)
                .map_err(|e| e.to_string())
        });
        match path {
            Ok(path) => self.set_status(format!(
                "已导出 CSV：{}",
                crate::config::shell_path(&path).display()
            )),
            Err(e) => self.set_status(format!("导出 CSV 失败：{e}")),
        }
        cx.notify();
    }

    // ---- Action 处理 ------------------------------------------------------

    fn on_close(&mut self, _: &CloseTable, window: &mut Window, _cx: &mut Context<Self>) {
        window.remove_window();
    }

    fn on_merge(&mut self, _: &TableMerge, _window: &mut Window, cx: &mut Context<Self>) {
        self.merge(cx);
    }
    fn on_split(&mut self, _: &TableSplit, _window: &mut Window, cx: &mut Context<Self>) {
        self.split(cx);
    }
    fn on_undo(&mut self, _: &TableUndo, _window: &mut Window, cx: &mut Context<Self>) {
        self.undo(cx);
    }
    fn on_redo(&mut self, _: &TableRedo, _window: &mut Window, cx: &mut Context<Self>) {
        self.redo(cx);
    }
    fn on_reset(&mut self, _: &TableReset, _window: &mut Window, cx: &mut Context<Self>) {
        self.reset(cx);
    }
    fn on_save_xlsx(&mut self, _: &TableSaveXlsx, _window: &mut Window, cx: &mut Context<Self>) {
        self.save_xlsx(cx);
    }
    fn on_save_csv(&mut self, _: &TableSaveCsv, _window: &mut Window, cx: &mut Context<Self>) {
        self.save_csv(cx);
    }
    fn on_copy(&mut self, _: &TableCopy, _window: &mut Window, cx: &mut Context<Self>) {
        self.copy(cx);
    }
    fn on_paste(&mut self, _: &TablePaste, _window: &mut Window, cx: &mut Context<Self>) {
        self.paste(cx);
    }
    fn on_clear(&mut self, _: &TableClear, _window: &mut Window, cx: &mut Context<Self>) {
        self.clear(cx);
    }
    fn on_select_all(&mut self, _: &TableSelectAll, _window: &mut Window, cx: &mut Context<Self>) {
        self.select_all(cx);
    }
    fn on_edit(&mut self, _: &TableEdit, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((top, left)) = self.selection.map(|r| (r.top, r.left)) {
            self.begin_edit(top, left, window, cx);
        }
    }
    fn on_up(&mut self, _: &TableMoveUp, _window: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(-1, 0, cx);
    }
    fn on_down(&mut self, _: &TableMoveDown, _window: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(1, 0, cx);
    }
    fn on_left(&mut self, _: &TableMoveLeft, _window: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(0, -1, cx);
    }
    fn on_right(&mut self, _: &TableMoveRight, _window: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(0, 1, cx);
    }

    // ---- 鼠标 -------------------------------------------------------------

    fn cell_at(&self, local: gpui::Point<Pixels>) -> Option<(usize, usize)> {
        if local.x < px(0.) || local.y < px(0.) {
            return None;
        }
        let col = (f32::from(local.x) / CELL_W) as usize;
        let row = (f32::from(local.y) / ROW_H) as usize;
        if row < self.doc.rows() && col < self.doc.cols() {
            Some((row, col))
        } else {
            None
        }
    }

    fn local_point(&self, position: gpui::Point<Pixels>) -> Option<gpui::Point<Pixels>> {
        let bounds = self.grid_bounds.get()?;
        Some(point(
            position.x - bounds.origin.x,
            position.y - bounds.origin.y,
        ))
    }

    fn on_grid_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button == MouseButton::Right {
            if let Some(cell) = self
                .local_point(event.position)
                .and_then(|p| self.cell_at(p))
            {
                self.select_cell(cell.0, cell.1, cx);
            }
            self.last_click = None;
            self.menu_pos = Some(event.position);
            cx.notify();
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        self.menu_pos = None;
        self.commit_edit(cx);
        let Some(cell) = self
            .local_point(event.position)
            .and_then(|p| self.cell_at(p))
        else {
            return;
        };
        // 三条进入编辑的路径：原生双击、自定义的像素容差补击、以及
        // 「已选中的格子再单击」（与 Snow Shot 的选中→点内容一致）。
        // 这样即使第二下轻抖跨到相邻格，也不会退化成必须三击。
        let now = Instant::now();
        let repeat = repeated_click_cell(self.last_click, event.position, now);
        self.last_click = None;
        let span = self.doc.span_range_at(cell.0, cell.1);
        let already_selected = span.is_some() && self.selection == span;
        if let Some((row, col)) = repeat
            .or_else(|| (event.click_count >= 2 || already_selected).then_some((cell.0, cell.1)))
        {
            self.begin_edit(row, col, window, cx);
            return;
        }
        self.select_cell(cell.0, cell.1, cx);
        self.drag_anchor = Some(cell);
        self.last_click = Some((event.position, cell, now));
        self.dragging = true;
    }

    fn on_grid_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.dragging || !event.dragging() {
            return;
        }
        let (Some(anchor), Some(cell)) = (
            self.drag_anchor,
            self.local_point(event.position)
                .and_then(|p| self.cell_at(p)),
        ) else {
            return;
        };
        // 已经拖动到别的格子就不是双击意图，避免拖选后下一次单击误入编辑。
        if anchor != cell {
            self.last_click = None;
        }
        let range = TableRange::new(
            anchor.0.min(cell.0),
            anchor.1.min(cell.1),
            anchor.0.max(cell.0),
            anchor.1.max(cell.1),
        );
        let Some(expanded) = self.doc.expanded_range(range) else {
            return;
        };
        if self.selection != Some(expanded) {
            self.selection = Some(expanded);
            cx.notify();
        }
    }

    fn on_grid_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.dragging = false;
        self.drag_anchor = None;
    }

    fn apply_menu(&mut self, action: MenuAction, cx: &mut Context<Self>) {
        match action {
            MenuAction::Copy => self.copy(cx),
            MenuAction::Paste => self.paste(cx),
            MenuAction::Clear => self.clear(cx),
            MenuAction::Merge => self.merge(cx),
            MenuAction::Split => self.split(cx),
        }
    }

    // ---- 渲染 -------------------------------------------------------------

    fn titlebar(&self) -> impl IntoElement {
        // 用组件自带的 TitleBar：它声明 WindowControlArea::Drag 并调用
        // start_window_move，同时提供最小化 / 最大化 / 关闭按钮。手写 div
        // 标题栏没有这些命中区域，窗口会拖不动。
        gpui_kit::component::TitleBar::new().pl(px(14.)).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(9.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::primary_fg())
                        .child("表格编辑"),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme::secondary_fg())
                        .child(format!("{} 行 × {} 列", self.doc.rows(), self.doc.cols())),
                ),
        )
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_merge = self.selection.is_some_and(|r| self.doc.can_merge(r));
        let can_split = self.selection.is_some_and(|r| self.doc.can_split(r));
        let mut row = div()
            .flex_none()
            .min_h(px(46.))
            .px(px(12.))
            .py(px(8.))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .bg(theme::surface_solid())
            .when(self.embedded, |el| el.border_t_1())
            .when(!self.embedded, |el| el.border_b_1())
            .border_color(theme::border());

        row = row
            .child(
                tool_button("table-merge", "合并单元格", can_merge).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.merge(cx)),
                ),
            )
            .child(
                tool_button("table-split", "拆分单元格", can_split).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.split(cx)),
                ),
            )
            .child(
                tool_button("table-clear", "清空", self.selection.is_some()).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.clear(cx)),
                ),
            )
            .child(tool_separator())
            .child(
                tool_button("table-undo", "撤销", !self.undo.is_empty()).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.undo(cx)),
                ),
            )
            .child(
                tool_button("table-redo", "重做", !self.redo.is_empty()).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.redo(cx)),
                ),
            )
            .child(
                tool_button("table-reset", "重置", self.doc != self.baseline).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.reset(cx)),
                ),
            )
            .child(tool_separator())
            .child(tool_button("table-copy", "复制", true).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.copy(cx)),
            ))
            .child(tool_button("table-paste", "粘贴", true).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.paste(cx)),
            ))
            .child(tool_button("table-xlsx", "保存 XLSX", true).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.save_xlsx(cx)),
            ))
            .child(tool_button("table-csv", "保存 CSV", true).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.save_csv(cx)),
            ))
            // 内嵌时由识别结果窗口负责关闭，避免出现两个「关闭」。
            .when(!self.embedded, |row| {
                row.child(tool_separator()).child(
                    tool_button("table-close", "关闭", true).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.on_close(&CloseTable, window, cx)),
                    ),
                )
            });
        row
    }

    fn grid(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.doc.rows();
        let cols = self.doc.cols();
        let grid_w = (cols as f32 * CELL_W + 1.0).max(1.0);
        let grid_h = (rows as f32 * ROW_H + 1.0).max(1.0);
        let bounds_holder = self.grid_bounds.clone();
        let doc = self.doc.clone();
        let selection = self.selection;
        let editing = self.editing;

        let paint_grid = canvas(
            move |bounds, _, _| {
                bounds_holder.set(Some(bounds));
            },
            move |bounds, _, window, _| {
                let ox = bounds.origin.x;
                let oy = bounds.origin.y;
                let rect = |r: usize, c: usize, rs: usize, cs: usize| Bounds {
                    origin: point(ox + px(c as f32 * CELL_W), oy + px(r as f32 * ROW_H)),
                    size: size(px(cs as f32 * CELL_W), px(rs as f32 * ROW_H)),
                };

                // 底色：表头、普通格、选区。
                for r in 0..doc.rows() {
                    for c in 0..doc.cols() {
                        if !doc.is_anchor(r, c) {
                            continue;
                        }
                        let Some(span) = doc.span_range_at(r, c) else {
                            continue;
                        };
                        let cell_rect = rect(r, c, span.rows(), span.cols());
                        let bg = if selection.is_some_and(|s| s.contains(r, c)) {
                            theme::selection_wash()
                        } else if doc.cell(r, c).is_some_and(|cell| cell.header) {
                            theme::elevated_surface()
                        } else {
                            theme::surface_solid()
                        };
                        window.paint_quad(gpui::fill(cell_rect, bg));
                    }
                }
                if let Some(sel) = selection {
                    let sel_rect = rect(sel.top, sel.left, sel.rows(), sel.cols());
                    window.paint_quad(gpui::fill(sel_rect, theme::active_background()));
                }
                // 合并格只画外框，跨格区域内部没有网格线。
                for r in 0..doc.rows() {
                    for c in 0..doc.cols() {
                        if !doc.is_anchor(r, c) {
                            continue;
                        }
                        let Some(span) = doc.span_range_at(r, c) else {
                            continue;
                        };
                        window.paint_quad(gpui::outline(
                            rect(r, c, span.rows(), span.cols()),
                            theme::border(),
                            BorderStyle::Solid,
                        ));
                    }
                }
                if let Some(sel) = selection {
                    window.paint_quad(gpui::outline(
                        rect(sel.top, sel.left, sel.rows(), sel.cols()),
                        theme::accent(),
                        BorderStyle::Solid,
                    ));
                }
                if let Some((r, c)) = editing {
                    if let Some(span) = doc.span_range_at(r, c) {
                        window.paint_quad(gpui::outline(
                            rect(r, c, span.rows(), span.cols()),
                            theme::accent(),
                            BorderStyle::Solid,
                        ));
                    }
                }
            },
        )
        .absolute()
        .left(px(0.))
        .top(px(0.))
        .w(px(grid_w))
        .h(px(grid_h));

        let mut grid = div()
            .id("table-grid")
            .relative()
            .w(px(grid_w))
            .h(px(grid_h))
            .cursor(CursorStyle::Crosshair)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_grid_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_grid_mouse_down))
            .on_mouse_move(cx.listener(Self::on_grid_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_grid_mouse_up))
            .child(paint_grid);

        // 文字用绝对定位的 div 覆盖在 canvas 上，固定单元格尺寸天然裁剪超长内容。
        for r in 0..rows {
            for c in 0..cols {
                if !self.doc.is_anchor(r, c) {
                    continue;
                }
                let Some(span) = self.doc.span_range_at(r, c) else {
                    continue;
                };
                if editing == Some((r, c)) {
                    continue;
                }
                let header = self.doc.cell(r, c).is_some_and(|cell| cell.header);
                let text = self.doc.cell_text(r, c).replace('\n', " ");
                grid = grid.child(
                    div()
                        .absolute()
                        .left(px(c as f32 * CELL_W + 6.0))
                        .top(px(r as f32 * ROW_H + 6.0))
                        .w(px(span.cols() as f32 * CELL_W - 12.0))
                        .h(px(span.rows() as f32 * ROW_H - 12.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .font_weight(if header {
                            FontWeight::BOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(theme::primary_fg())
                        .child(text),
                );
            }
        }

        if let Some((row, col)) = editing {
            if let Some(span) = self.doc.span_range_at(row, col) {
                let focus = self.focus_handle.clone();
                grid = grid.child(
                    div()
                        .absolute()
                        .left(px(col as f32 * CELL_W + 2.0))
                        .top(px(row as f32 * ROW_H + 2.0))
                        .w(px(span.cols() as f32 * CELL_W - 4.0))
                        .h(px(span.rows() as f32 * ROW_H - 4.0))
                        .bg(theme::surface_solid())
                        .capture_key_down(cx.listener(
                            move |this, event: &KeyDownEvent, window, cx| {
                                match event.keystroke.key.as_str() {
                                    "escape" => {
                                        this.cancel_edit(cx);
                                        window.focus(&focus, cx);
                                    }
                                    "enter" => {
                                        this.commit_edit(cx);
                                        window.focus(&focus, cx);
                                    }
                                    _ => {}
                                }
                            },
                        ))
                        .child(
                            Input::new(&self.input)
                                .appearance(false)
                                .bordered(false)
                                .focus_bordered(false)
                                .w_full()
                                .h_full(),
                        ),
                );
            }
        }

        div()
            .id("table-scroll")
            .flex_1()
            .min_h(px(0.))
            .overflow_scroll()
            .bg(theme::muted())
            .p(px(16.))
            .child(grid)
    }

    fn context_menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<Stateful<gpui::Div>> {
        let pos = self.menu_pos?;
        let width = px(132.);
        let height = px(5.0 * 30.0 + 8.0);
        let left = (f32::from(pos.x))
            .min(f32::from(window.bounds().size.width) - f32::from(width) - 8.0)
            .max(0.0);
        let top = (f32::from(pos.y))
            .min(f32::from(window.bounds().size.height) - f32::from(height) - 8.0)
            .max(0.0);

        let item =
            |id: &'static str, label: &'static str, action: MenuAction, cx: &mut Context<Self>| {
                menu_item(id, label).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.menu_pos = None;
                        this.apply_menu(action, cx);
                    }),
                )
            };

        Some(
            div()
                .id("table-context-menu")
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(width)
                .p(px(4.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .bg(theme::surface_solid())
                .border_1()
                .border_color(theme::border())
                .rounded(px(6.))
                .child(item("table-menu-copy", "复制", MenuAction::Copy, cx))
                .child(item("table-menu-paste", "粘贴", MenuAction::Paste, cx))
                .child(item("table-menu-clear", "清空", MenuAction::Clear, cx))
                .child(item(
                    "table-menu-merge",
                    "合并单元格",
                    MenuAction::Merge,
                    cx,
                ))
                .child(item(
                    "table-menu-split",
                    "拆分单元格",
                    MenuAction::Split,
                    cx,
                )),
        )
    }

    fn footer(&self) -> impl IntoElement {
        let selection = self
            .selection
            .map(|r| {
                format!(
                    "选区 {}:{} → {}:{}（{}×{}）",
                    r.top + 1,
                    r.left + 1,
                    r.bottom + 1,
                    r.right + 1,
                    r.rows(),
                    r.cols()
                )
            })
            .unwrap_or_else(|| "未选择单元格".to_string());

        div()
            .flex_none()
            .h(px(38.))
            .px(px(16.))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .bg(theme::surface_solid())
            .border_t_1()
            .border_color(theme::border())
            .child(
                div()
                    .min_w(px(0.))
                    .text_size(px(11.))
                    .text_color(theme::primary_fg())
                    .child(self.status.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(theme::secondary_fg())
                    .child(selection),
            )
    }
}

impl Focusable for TableWindowView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TableWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 内嵌时表格占满剩余空间，操作按钮移到表格下方；独立窗口保持
        // 标题栏 → 顶部工具栏 → 表格 → 状态栏的原布局。
        let mut content: Vec<gpui::AnyElement> = Vec::new();
        if self.embedded {
            content.push(self.grid(cx).into_any_element());
            content.push(self.toolbar(cx).into_any_element());
        } else {
            content.push(self.titlebar().into_any_element());
            content.push(self.toolbar(cx).into_any_element());
            content.push(self.grid(cx).into_any_element());
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::surface_solid())
            .text_color(theme::primary_fg())
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_close))
            .on_action(cx.listener(Self::on_merge))
            .on_action(cx.listener(Self::on_split))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_redo))
            .on_action(cx.listener(Self::on_reset))
            .on_action(cx.listener(Self::on_save_xlsx))
            .on_action(cx.listener(Self::on_save_csv))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_clear))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_edit))
            .on_action(cx.listener(Self::on_up))
            .on_action(cx.listener(Self::on_down))
            .on_action(cx.listener(Self::on_left))
            .on_action(cx.listener(Self::on_right))
            .children(content)
            .child(self.footer())
            .children(self.context_menu(window, cx))
    }
}

fn tool_button(id: &'static str, label: &'static str, enabled: bool) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(28.))
        .px(px(10.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .bg(theme::elevated_surface())
        .border_1()
        .border_color(theme::border())
        .text_size(px(12.))
        .cursor(if enabled {
            CursorStyle::PointingHand
        } else {
            CursorStyle::Arrow
        })
        .hover(move |s| {
            if enabled {
                s.bg(theme::selection_wash())
            } else {
                s
            }
        })
        .child(label)
}

fn tool_separator() -> gpui::Div {
    div().flex_none().h(px(20.)).w(px(1.)).bg(theme::border())
}

fn menu_item(id: &'static str, label: &'static str) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(30.))
        .px(px(10.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .text_size(px(12.))
        .cursor(CursorStyle::PointingHand)
        .hover(|s| s.bg(theme::selection_wash()))
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(rows: usize, cols: usize) -> TableDoc {
        let tsv = (0..rows)
            .map(|r| {
                (0..cols)
                    .map(|c| format!("{r}{c}"))
                    .collect::<Vec<_>>()
                    .join("\t")
            })
            .collect::<Vec<_>>()
            .join("\n");
        table::from_tsv(&tsv).unwrap()
    }

    #[test]
    fn second_click_near_the_first_one_edits_the_original_cell() {
        let now = Instant::now();
        let recent = now.checked_sub(Duration::from_millis(120)).unwrap();
        let origin = point(px(100.), px(60.));
        let last = Some((origin, (2, 3), recent));

        // 轻抖跨到相邻格仍按第一次落点编辑。
        assert_eq!(
            repeated_click_cell(last, point(px(108.), px(66.)), now),
            Some((2, 3))
        );
        // 超出容差 / 超时 / 没有上次点击都不算双击。
        assert_eq!(
            repeated_click_cell(last, point(px(120.), px(66.)), now),
            None
        );
        assert_eq!(repeated_click_cell(None, origin, now), None);
        let stale = now.checked_sub(DOUBLE_CLICK_INTERVAL + Duration::from_millis(1));
        assert_eq!(
            repeated_click_cell(Some((origin, (2, 3), stale.unwrap())), origin, now),
            None
        );
    }

    #[test]
    fn window_size_follows_the_table_and_caps_at_the_screen() {
        let small = preferred_window_size(&doc(2, 2), None);
        assert_eq!(
            small,
            size(px(MIN_WINDOW_W), px(MIN_WINDOW_H)),
            "small tables use the minimum window"
        );

        let wide = preferred_window_size(&doc(2, 8), None);
        assert!(
            f32::from(wide.width) > f32::from(small.width),
            "more columns make the window wider"
        );

        let taller = preferred_window_size(&doc(20, 2), None);
        assert!(
            f32::from(taller.height) > f32::from(small.height),
            "more rows make the window taller"
        );

        let huge = preferred_window_size(&doc(200, 40), Some(size(px(1920.), px(1080.))));
        assert!(f32::from(huge.width) <= 1440.0);
        assert!(f32::from(huge.height) <= 1000.0);
        assert!(f32::from(huge.height) <= 1080.0 - 120.0);
    }
}
