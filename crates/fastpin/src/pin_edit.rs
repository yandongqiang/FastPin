//! Annotating a pinned image, or a whole stitched group at once. The group
//! shares one `Session`: every tile paints the same element list offset by
//! its own position, the tile that receives the press drives the stroke
//! (mouse capture keeps the events flowing when the cursor crosses a seam),
//! and 完成 composites the group once, rasterizes the marks, and hands each
//! tile its slice back. A separate non-activating toolbar window sits under
//! the group while the edit is open.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{
    div, prelude::*, px, size, App, AsyncApp, Bounds, Context, FocusHandle, Focusable,
    Point as GpuiPoint, Render, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle,
    WindowKind, WindowOptions,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, WS_EX_NOACTIVATE,
};

use crate::geom::Rect;
use crate::overlay::annotate::{
    self, MaskCache, MosaicCache, SpotlightDimCache, SwatchesModel, TextDraft, ToolbarModel,
};
use crate::overlay::composite::apply_annotations;
use crate::overlay::editor::{Element, Session, TextFrame, Tool};
use crate::overlay::{theme, toolbar};
use crate::pin::{self, TileSnapshot};
use crate::pin_snap::{compose, crop, layout, tile_dest, IRect, TileImage};

/// The pin toolbar: every annotation tool of the capture overlay
/// (`toolbar::PHASE1_ITEMS`, same order), without the capture-only actions
/// (`PIN_EXCLUDED`). Hidden items from settings apply here too.
const ITEMS: &[&str] = &[
    toolbar::SELECT,
    toolbar::SHAPE,
    toolbar::ARROW_GROUP,
    toolbar::LINE,
    toolbar::PEN,
    toolbar::HIGHLIGHTER,
    toolbar::MOSAIC,
    toolbar::SPOTLIGHT,
    toolbar::ERASER,
    toolbar::TEXT,
    toolbar::SPEECH_BUBBLE,
    toolbar::NUMBER,
    toolbar::COLOR,
    toolbar::LINE_SOLID,
    toolbar::LINE_DASHED,
    toolbar::LINE_CLOUD,
    toolbar::UNDO,
    toolbar::REDO,
    toolbar::CLEAR,
    toolbar::COMPLETE,
    toolbar::CANCEL,
];

/// Overlay toolbar items deliberately absent from the pin toolbar: they act on
/// a live capture (recognize / translate / scan the selection, long capture,
/// pin it, save it), not on annotations. A pin already offers copy / save /
/// recognize from its own context menu.
#[cfg(test)]
const PIN_EXCLUDED: &[&str] = &[
    toolbar::OCR,
    toolbar::TRANSLATE,
    toolbar::BARCODE,
    toolbar::LONG_CAPTURE,
    toolbar::PIN,
    toolbar::SAVE,
];

/// One open annotation session over a group.
pub struct GroupEdit {
    pub session: Session,
    pub text: Option<TextDraft>,
    pub color_open: bool,
    /// Glyph outline-colour popup, independent of `color_open` but mutually
    /// exclusive with it.
    pub outline_color_open: bool,
    /// Edit space: screen physical pixels relative to this origin, the
    /// group's bounding box top-left when the edit began. Tiles cannot move
    /// or zoom while editing, so it stays valid.
    pub origin: (i32, i32),
    pub extent: (u32, u32),
    /// The group composited in screen pixels, for mosaic averaging. Filled by
    /// a worker after `start`; until then effects that read it are skipped.
    backdrop: Vec<u8>,
    /// True while the worker is composing the backdrop.
    pub preparing: bool,
    /// Identifies this session so a compose finishing after a cancel is ignored.
    epoch: u64,
    pub mask_cache: MaskCache,
    pub mosaic_cache: MosaicCache,
    /// Whole-group spotlight dim layer, edit space (`0,0,extent`).
    pub spotlight_cache: SpotlightDimCache,
    toolbar: Option<WindowHandle<PinToolbar>>,
}

impl GroupEdit {
    fn commit_drafts(&mut self) {
        // 这里是在提交「当前所有草稿」：即使刚松开的是气泡，也只落下空主体，
        // 不在提交路径里再开新的输入框。
        let _ = self.session.pointer_released();
        annotate::commit_text_draft(&mut self.session, &mut self.text);
    }

    pub fn toolbar_handle(&self) -> Option<WindowHandle<PinToolbar>> {
        self.toolbar
    }

    /// BGRA pixels of an edit-space rect, tight stride.
    pub fn readback(&self, x: u32, y: u32, w: u32, h: u32) -> Option<(Vec<u8>, u32, u32, u32)> {
        if self.preparing {
            return None; // backdrop not ready yet; effects skip until it is
        }
        let rect = IRect::from_origin_size(x as i32, y as i32, w as i32, h as i32);
        let px = crop(&self.backdrop, self.extent.0, self.extent.1, rect)?;
        Some((px, w, h, w * 4))
    }
}

thread_local! {
    static EDITS: RefCell<HashMap<u64, Rc<RefCell<GroupEdit>>>> = RefCell::new(HashMap::new());
}

static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);

pub fn edit_for_group(group: u64) -> Option<Rc<RefCell<GroupEdit>>> {
    EDITS.with(|slot| slot.borrow().get(&group).cloned())
}

pub fn is_editing(group: u64) -> bool {
    EDITS.with(|slot| slot.borrow().contains_key(&group))
}

/// Opens an edit over `group`, whose current tiles are `tiles`.
///
/// The backdrop is composited on a worker: a large group used to freeze the UI
/// between the key press and the toolbar appearing. The session is inserted
/// immediately with an empty backdrop and `preparing = true`; the worker's
/// result is installed back on the UI thread, guarded by an epoch so a compose
/// finishing after a cancel cannot resurrect the edit.
pub(crate) fn start(cx: &mut App, group: u64, tiles: &[TileSnapshot]) {
    if is_editing(group) || tiles.is_empty() {
        return;
    }
    let bbox = tiles
        .iter()
        .skip(1)
        .fold(tiles[0].rect, |acc, t| acc.union(&t.rect));
    let owned: Vec<TileSnapshot> = tiles
        .iter()
        .map(|t| TileSnapshot {
            id: t.id,
            rect: t.rect,
            precise_rect: t.precise_rect,
            pixels: t.pixels.clone(),
            size: t.size,
            zoom: t.zoom,
        })
        .collect();
    let epoch = NEXT_EPOCH.fetch_add(1, Ordering::Relaxed);
    let edit = Rc::new(RefCell::new(GroupEdit {
        session: Session::new(),
        text: None,
        color_open: false,
        outline_color_open: false,
        origin: (bbox.left, bbox.top),
        // Filled in by the worker; effects that read the backdrop skip while
        // preparing, and the toolbar is already usable.
        extent: (bbox.width().max(1) as u32, bbox.height().max(1) as u32),
        backdrop: Vec::new(),
        preparing: true,
        epoch,
        mask_cache: RefCell::new(None),
        mosaic_cache: RefCell::new(None),
        spotlight_cache: RefCell::new(None),
        toolbar: None,
    }));
    EDITS.with(|slot| slot.borrow_mut().insert(group, edit.clone()));
    let toolbar = open_toolbar(cx, group, bbox);
    edit.borrow_mut().toolbar = toolbar;
    pin::refresh_group(cx, group);

    let task = cx.background_executor().spawn(async move {
        // Zoom 1 for every tile forces a screen-pixel canvas: the backdrop is
        // what the user sees, resampled tiles included.
        let images: Vec<TileImage> = owned
            .iter()
            .map(|t| TileImage {
                rect: t.rect.precise(),
                pixels: &t.pixels[..],
                width: t.size.0,
                height: t.size.1,
                zoom: 1.0,
            })
            .collect();
        compose(&images).ok()
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let composed = task.await;
        cx.update(|cx: &mut App| {
            let Some(edit) = EDITS.with(|slot| slot.borrow().get(&group).cloned()) else {
                return;
            };
            let mut edit = edit.borrow_mut();
            if edit.epoch != epoch {
                return; // cancelled and reopened while the worker ran
            }
            match composed {
                Some((backdrop, bw, bh)) => {
                    edit.extent = (bw, bh);
                    edit.backdrop = backdrop;
                }
                None => {
                    crate::perf::log_app("pin edit: backdrop compose failed");
                    // 底图没合成出来时依赖它的效果会静默失效，必须让用户看见原因。
                    crate::app::report_error("底图合成失败，马赛克暂不可用，请关闭后重新进入编辑");
                }
            }
            edit.preparing = false;
            drop(edit);
            pin::refresh_group(cx, group);
        });
    })
    .detach();
}

/// Ends the edit. With `commit`, the marks are rasterized onto the tiles:
/// the group is composited once at its native resolution, annotated, and
/// sliced back, so seams and mosaic cells match the preview exactly. Tiles
/// are updated in place; the one the caller is currently inside (which
/// cannot be re-entered) comes back as `(id, pixels, w, h, zoom)` for the
/// caller to apply itself.
pub(crate) fn finish(
    cx: &mut App,
    group: u64,
    commit: bool,
    tiles: Vec<TileSnapshot>,
) -> Vec<(u64, Vec<u8>, u32, u32, f32)> {
    let Some(edit) = EDITS.with(|slot| slot.borrow_mut().remove(&group)) else {
        return Vec::new();
    };
    let mut leftover = Vec::new();
    {
        let mut e = edit.borrow_mut();
        if let Some(toolbar) = e.toolbar.take() {
            // Fails harmlessly when the toolbar itself is the caller; it
            // removes its own window after this returns.
            let _ = toolbar.update(cx, |_, window, _| window.remove_window());
        }
        if commit {
            let e = &mut *e;
            // A stroke whose release never arrived is still a draft; land it
            // rather than lose it.
            e.commit_drafts();
            if !e.session.elements.is_empty() {
                for (id, px, w, h, zoom) in flatten(&e.session.elements, &tiles) {
                    let applied = pin::entry_handle(id).and_then(|handle| {
                        handle
                            .update(cx, |view, _, cx| {
                                view.replace_pixels(px.clone(), w, h, zoom);
                                cx.notify();
                            })
                            .ok()
                    });
                    if applied.is_none() {
                        leftover.push((id, px, w, h, zoom));
                    }
                }
            }
        }
    }
    pin::refresh_group(cx, group);
    leftover
}

/// 窗口被系统关闭（贴图窗口 Alt+F4、工具栏窗口关闭按钮）时调用。此时没有
/// 「完成 / 取消」按钮可点，必须在这里撤掉编辑：否则 EDITS 里的 backdrop
/// （可能是很大的合成图）和工具栏窗口一直留着，Pin 侧的 INFLIGHT_FINISHES
/// 也会让后续 finish_edit_deferred 的等待循环永不归零。
pub(crate) fn abort_group(cx: &mut App, group: u64) {
    // finish(false) 移除 EDITS 并关闭工具栏；取消路径不写回像素，
    // 已提交的标注不受影响。EDITS 里没有该 group 时是幂等的空操作。
    let _ = finish(cx, group, false, Vec::new());
    // EDITS 是这里的 thread_local，PENDING/FLUSHING/INFLIGHT 在 Pin 侧。
    pin::clear_group_writes(group);
}

/// Ends an edit with `commit` on a worker thread. The cancel path has no pixel
/// work and stays synchronous; only 完成 composes + rasterizes off-thread.
/// Results are applied to every member handle on the UI thread, so the caller
/// no longer has to carry a "leftover" tile back into its own view.
pub(crate) fn finish_async(cx: &mut App, group: u64, commit: bool, tiles: Vec<TileSnapshot>) {
    if !commit {
        let _ = finish(cx, group, false, Vec::new());
        return;
    }
    let Some(edit) = EDITS.with(|slot| slot.borrow_mut().remove(&group)) else {
        return;
    };
    let elements = {
        let mut e = edit.borrow_mut();
        if let Some(toolbar) = e.toolbar.take() {
            let _ = toolbar.update(cx, |_, window, _| window.remove_window());
        }
        e.commit_drafts();
        e.session.elements.clone()
    };
    if elements.is_empty() {
        pin::refresh_group(cx, group);
        return;
    }

    // 登记在途完成：同一 group 的后续完成必须等这次写回真正落到 view 上，
    // 否则它抓到的 tiles 不含本次标注，两笔标注会互相覆盖。
    pin::begin_finish(group);
    let task = cx
        .background_executor()
        .spawn(async move { flatten(&elements, &tiles) });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let applied = task.await;
        cx.update(|cx: &mut App| {
            // 先入队再按序冲刷：写回顺序跟着完成顺序走，而不是让最后返回的
            // 后台任务覆盖先返回的那笔。snapshots() 也会先冲刷同一队列。
            pin::enqueue_pending_writes(group, applied);
            pin::flush_pending_writes(cx, group);
            pin::refresh_group(cx, group);
        });
        // 即使 UI 已关闭、cx.update 失败，也必须解除在途标记。
        pin::end_finish(group);
    })
    .detach();
}

/// Rasterizes `elements` (edit space) over the tiles and returns each tile's
/// new native pixels.
fn flatten(elements: &[Element], tiles: &[TileSnapshot]) -> Vec<(u64, Vec<u8>, u32, u32, f32)> {
    let images: Vec<TileImage> = tiles
        .iter()
        .map(|t| TileImage {
            rect: t.precise_rect,
            pixels: &t.pixels[..],
            width: t.size.0,
            height: t.size.1,
            zoom: t.zoom,
        })
        .collect();
    let Some(lay) = layout(
        &tiles
            .iter()
            .map(|t| (t.precise_rect, t.zoom))
            .collect::<Vec<_>>(),
    ) else {
        return Vec::new();
    };
    let (mut canvas, cw, ch) = match compose(&images) {
        Ok(v) => v,
        Err(e) => {
            crate::perf::log_app(&format!("pin edit: {e}"));
            return Vec::new();
        }
    };
    // Elements are screen pixels relative to the bounding box; the canvas is
    // that space scaled by k about the same corner.
    let scaled: Vec<Element> = elements.iter().map(|el| el.scaled(lay.k as f64)).collect();
    apply_annotations(&mut canvas, cw, ch, cw * 4, 0.0, 0.0, &scaled);
    tiles
        .iter()
        .filter_map(|t| {
            let dest = tile_dest(t.precise_rect, &lay);
            let px = crop(&canvas, cw, ch, dest)?;
            let zoom = 1.0 / lay.k;
            Some((t.id, px, dest.width() as u32, dest.height() as u32, zoom))
        })
        .collect()
}

// ---- toolbar window ---------------------------------------------------------

/// The floating tool bar under an editing group. Its window never activates,
/// so keyboard focus (and the IME) stays with the tile being drawn on.
pub struct PinToolbar {
    group: u64,
    focus_handle: FocusHandle,
}

fn visible_items(_tool: Tool) -> Vec<&'static str> {
    let hidden = crate::config::get().screenshot.hidden_toolbar_items;
    visible_items_from(ITEMS, &hidden)
}

fn visible_items_from(items: &[&'static str], hidden: &[String]) -> Vec<&'static str> {
    items
        .iter()
        .copied()
        // Line style moved to the second (properties) row, same as the capture
        // overlay: it is a property of the shape, not a tool.
        .filter(|id| !toolbar::is_line_style(id))
        .filter(|id| toolbar::is_visible(id, hidden))
        .collect()
}

/// Logical layout of the toolbar window: the swatch row above, a gap, the
/// bar, then the properties row. Returns (window w, window h, bar x, bar y,
/// bar w).
fn toolbar_layout(n: usize) -> (f64, f64, f64, f64, f64) {
    let (bw, bh) = toolbar::bar_size(n);
    let (sw, sh) = toolbar::swatches_size(theme::SWATCHES.len());
    // The shape picker is a two-button bar (44 px tall); reserve room above
    // the toolbar for whichever popup is taller.
    let (pw, ph) = toolbar::shape_popup_size();
    // Every second row must fit inside the fixed window frame. Measure every
    // tool that can own a property row: Text and SpeechBubble now carry frame,
    // corner and outline controls and are wider than the old arrow row. Using
    // `props_size` keeps the padding and gaps exact.
    let props_w = [
        Tool::Rect,
        Tool::Ellipse,
        Tool::Arrow,
        Tool::PolylineArrow,
        Tool::CurveArrow,
        Tool::Line,
        Tool::Pen,
        Tool::Highlighter,
        Tool::Spotlight,
        Tool::Mosaic,
        Tool::Eraser,
        Tool::Text,
        Tool::SpeechBubble,
        Tool::Number,
    ]
    .into_iter()
    // Rect frame keeps the corner slider, i.e. the widest possible row.
    .map(|tool| toolbar::props_size(&annotate::prop_cells(tool, TextFrame::Rect)).0)
    .fold(0.0, f64::max);
    let w = bw.max(sw).max(pw).max(props_w);
    let bar_y = sh.max(ph) + toolbar::ANCHOR_GAP;
    let props_h = toolbar::H + toolbar::ANCHOR_GAP;
    (w, bar_y + bh + props_h, (w - bw) / 2.0, bar_y, bw)
}

/// 编辑窗口同时承载工具栏与参数行：参数行存在时按 panel_position 放到
/// 屏幕左/右侧，否则按 toolbar_position 摆放，默认两者都是跟随贴图。
fn place_pin_edit_window(
    sel: Rect,
    w: f64,
    h: f64,
    mon: Rect,
    gap: f64,
    tool: crate::config::ToolbarPosition,
    panel: crate::config::PanelPosition,
) -> crate::geom::Point {
    use crate::config::PanelPosition;
    match panel {
        PanelPosition::Left => crate::geom::Point {
            x: mon.x + gap,
            y: sel.y.clamp(mon.y, (mon.bottom() - h - gap).max(mon.y)),
        },
        PanelPosition::Right => crate::geom::Point {
            x: mon.right() - w - gap,
            y: sel.y.clamp(mon.y, (mon.bottom() - h - gap).max(mon.y)),
        },
        PanelPosition::FollowSelection | PanelPosition::Remember => {
            toolbar::place_toolbar_with_policy(sel, w, h, mon, gap, tool, None)
        }
    }
}

fn open_toolbar(cx: &mut App, group: u64, bbox: IRect) -> Option<WindowHandle<PinToolbar>> {
    // The window keeps its full width for the whole edit: line-style buttons
    // come and go with the active shape tool, but the frame must not resize
    // under the pointer. Size it for the largest possible bar.
    let (w, h, _, _, _) = toolbar_layout(ITEMS.len());
    let bounds = Bounds {
        origin: GpuiPoint::new(px(bbox.left as f32), px(bbox.bottom as f32)),
        size: size(px(w as f32), px(h as f32)),
    };
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                focus: false,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            },
            |_, cx| {
                cx.new(|cx| PinToolbar {
                    group,
                    focus_handle: cx.focus_handle(),
                })
            },
        )
        .ok()?;
    let _ = handle.update(cx, |_, window, cx| {
        // 工具栏被系统关闭时也要撤销编辑，否则 EDITS 永久残留，
        // is_editing(group) 一直为真，贴图窗口再也进不了编辑模式。
        window.on_window_should_close(cx, move |_, cx| {
            abort_group(cx, group);
            true
        });
        let hwnd = crate::platform::hwnd_of(window);
        let scale = window.scale_factor().max(0.01) as f64;
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE.0 as isize);
        }
        let sel = Rect::new(
            bbox.left as f64,
            bbox.top as f64,
            bbox.width() as f64,
            bbox.height() as f64,
        );
        // Pins own their toolbar policy; the capture overlay's screenshot
        // setting no longer controls this window.
        let pin_cfg = &crate::config::get().pin;
        let has_props = edit_for_group(group).is_some_and(|edit| {
            let e = edit.borrow();
            !annotate::prop_cells(e.session.tool, e.session.text_frame).is_empty()
        });
        let pos = place_pin_edit_window(
            sel,
            w * scale,
            h * scale,
            monitor_rect_for(bbox),
            toolbar::ANCHOR_GAP * scale,
            pin_cfg.toolbar_position,
            if has_props {
                pin_cfg.panel_position
            } else {
                crate::config::PanelPosition::FollowSelection
            },
        );
        place_window(
            hwnd,
            IRect::from_origin_size(
                pos.x.round() as i32,
                pos.y.round() as i32,
                (w * scale).round() as i32,
                (h * scale).round() as i32,
            ),
        );
    });
    Some(handle)
}

/// The monitor holding the group's centre, physical px; the group's own box
/// when enumeration fails.
fn monitor_rect_for(bbox: IRect) -> Rect {
    let cx = (bbox.left + bbox.right) / 2;
    let cy = (bbox.top + bbox.bottom) / 2;
    let mons = crate::capture::enumerate_monitors().unwrap_or_default();
    mons.iter()
        .find(|m| cx >= m.x && cx < m.x + m.w && cy >= m.y && cy < m.y + m.h)
        .or(mons.first())
        .map(|m| Rect::new(m.x as f64, m.y as f64, m.w as f64, m.h as f64))
        .unwrap_or_else(|| {
            Rect::new(
                bbox.left as f64,
                bbox.top as f64,
                bbox.width() as f64,
                bbox.height() as f64,
            )
        })
}

fn place_window(hwnd: HWND, client: IRect) {
    let outer = pin::window_rect_for_client_area(hwnd, client);
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(crate::pin::topmost_insert_after()),
            outer.left,
            outer.top,
            outer.width(),
            outer.height(),
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

impl PinToolbar {
    fn on_item(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = edit_for_group(self.group) else {
            window.remove_window();
            return;
        };
        let handled = {
            let e = &mut *edit.borrow_mut();
            let common =
                annotate::handle_common_toolbar(&mut e.session, &mut e.text, &mut e.color_open, id);
            // Outline colour has its own swatches popup; every other id
            // dismisses it. Runs after the shared dispatcher so the two
            // popups never stay open together.
            let outline = annotate::handle_outline_color_toolbar(
                &mut e.session,
                &mut e.outline_color_open,
                id,
            );
            common || outline
        };
        if handled {
            pin::refresh_group(cx, self.group);
            cx.notify();
            return;
        }
        match id {
            toolbar::COMPLETE | toolbar::CANCEL => {
                // 走与画布上回车同一条异步路径：先等同一 group 上一次 flatten
                // 写回完成再抓 tiles，避免快速重开时两笔标注互相覆盖。
                pin::finish_edit_deferred(cx, self.group, id == toolbar::COMPLETE);
                window.remove_window();
            }
            _ => {}
        }
    }
}

impl Focusable for PinToolbar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PinToolbar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(edit) = edit_for_group(self.group) else {
            return div().size_full();
        };
        let tool = edit.borrow().session.tool;
        let items = visible_items(tool);
        // Centre the (possibly shorter) bar inside the fixed frame, so adding
        // or hiding line-style buttons never shifts the whole toolbar.
        let (w, _, _, bar_y, _) = toolbar_layout(ITEMS.len());
        let bar_w = toolbar::bar_size(items.len()).0;
        let bar_x = (w - bar_w) / 2.0;
        let (model, swatches, shape_popup, props, outline_swatches) = {
            let e = edit.borrow();
            let model = ToolbarModel {
                origin: (bar_x as f32, bar_y as f32),
                items: items.clone(),
                tool_id: e.session.tool.id(),
                can_undo: e.session.history.can_undo(),
                can_redo: e.session.history.can_redo(),
                color_open: e.color_open,
                stroke: e.session.stroke_argb(),
                line_style: e.session.line_style,
                shape_open: e.session.shape_open,
            };
            let swatches = e.color_open.then(|| {
                let (sw, _) = toolbar::swatches_size(theme::SWATCHES.len());
                let idx = items
                    .iter()
                    .position(|id| *id == toolbar::COLOR)
                    .unwrap_or(0);
                let bar = Rect::new(bar_x, bar_y, bar_w, toolbar::H);
                let x = (toolbar::item_center_x(bar, idx) - sw / 2.0).clamp(0.0, (w - sw).max(0.0));
                SwatchesModel {
                    origin: (x as f32, 0.0),
                    current: e.session.stroke,
                    alpha: e.session.alpha,
                }
            });
            let shape_popup = e.session.shape_open.then(|| {
                let (pw, _) = toolbar::shape_popup_size();
                let idx = items
                    .iter()
                    .position(|id| *id == toolbar::SHAPE)
                    .unwrap_or(0);
                let bar = Rect::new(bar_x, bar_y, bar_w, toolbar::H);
                let x = (toolbar::item_center_x(bar, idx) - pw / 2.0).clamp(0.0, (w - pw).max(0.0));
                annotate::ShapePopupModel {
                    origin: (x as f32, 0.0),
                    current: if e.session.tool == Tool::Ellipse {
                        Tool::Ellipse
                    } else {
                        Tool::Rect
                    },
                }
            });
            // Which frame the row currently edits: the bubble tool carries its
            // own body choice, the text tool carries the framed-text choice.
            let active_frame = if e.session.tool == Tool::SpeechBubble {
                e.session.bubble_body
            } else {
                e.session.text_frame
            };
            // The properties row under the bar, centred inside the fixed
            // window frame. Content follows the active tool, exactly like the
            // capture overlay.
            let props = {
                let cells = annotate::prop_cells(e.session.tool, active_frame);
                if cells.is_empty() {
                    None
                } else {
                    let (pw, _) = toolbar::props_size(&cells);
                    let x = ((w - pw) / 2.0).clamp(0.0, (w - pw).max(0.0));
                    Some(annotate::PropsModel {
                        origin: (x as f32, (bar_y + toolbar::H + toolbar::ANCHOR_GAP) as f32),
                        tool: e.session.tool,
                        stroke_enabled: e.session.stroke_enabled,
                        fill_enabled: e.session.fill_enabled,
                        stroke_width: e.session.stroke_width,
                        line_style: e.session.line_style,
                        arrow_ends: e.session.arrow_ends,
                        arrow_head: e.session.arrow_head,
                        badge_style: e.session.badge_style,
                        badge_size: e.session.badge_size,
                        corner_radius: e.session.corner_radius,
                        text_outline_width: e.session.text_outline_width,
                        text_outline_color: e.session.text_outline_color,
                        outline_color_open: e.outline_color_open,
                        spotlight_kind: e.session.spotlight_kind,
                        text_frame: e.session.text_frame,
                        bubble_body: e.session.bubble_body,
                    })
                }
            };
            // The outline-colour popup shares the top slot with the main
            // palette; the two are mutually exclusive, so only one is shown.
            let outline_swatches = e.outline_color_open.then(|| {
                let (sw, _) = toolbar::swatches_size(theme::SWATCHES.len());
                let cells = annotate::prop_cells(e.session.tool, active_frame);
                let cell = toolbar::PropCell::Btn(toolbar::PROP_TEXT_OUTLINE_COLOR);
                let idx = cells.iter().position(|c| *c == cell).unwrap_or(0);
                let (pw, _) = toolbar::props_size(&cells);
                let row_x = ((w - pw) / 2.0).clamp(0.0, (w - pw).max(0.0));
                let center = row_x + toolbar::prop_cell_x(&cells, idx) + cell.width() / 2.0;
                let x = (center - sw / 2.0).clamp(0.0, (w - sw).max(0.0));
                SwatchesModel {
                    origin: (x as f32, 0.0),
                    current: e.session.text_outline_color,
                    alpha: (e.session.text_outline_color >> 24) as u8,
                }
            });
            (model, swatches, shape_popup, props, outline_swatches)
        };
        let group = self.group;
        div()
            .size_full()
            .child(annotate::toolbar_element(
                model,
                Rc::new(|id, this: &mut Self, window, cx| this.on_item(id, window, cx)),
                cx,
            ))
            .children(swatches.map(|m| {
                annotate::swatches_element(
                    m,
                    Rc::new(move |argb, _: &mut Self, _, cx| {
                        if let Some(edit) = edit_for_group(group) {
                            let mut e = edit.borrow_mut();
                            e.session.set_stroke_color(argb);
                            e.color_open = false;
                        }
                        cx.notify();
                    }),
                    Rc::new(move |f, _: &mut Self, _, cx| {
                        if let Some(edit) = edit_for_group(group) {
                            edit.borrow_mut()
                                .session
                                .set_alpha(toolbar::alpha_for_fraction(f) as f64);
                        }
                        cx.notify();
                    }),
                    cx,
                )
            }))
            .children(outline_swatches.map(|m| {
                annotate::swatches_element(
                    m,
                    Rc::new(move |argb, _: &mut Self, _, cx| {
                        if let Some(edit) = edit_for_group(group) {
                            let mut e = edit.borrow_mut();
                            e.session.set_text_outline_color(argb);
                            e.outline_color_open = false;
                        }
                        cx.notify();
                    }),
                    Rc::new(move |f, _: &mut Self, _, cx| {
                        if let Some(edit) = edit_for_group(group) {
                            let mut e = edit.borrow_mut();
                            let a = (toolbar::alpha_for_fraction(f) as u32) << 24;
                            let argb = a | (e.session.text_outline_color & 0x00FF_FFFF);
                            e.session.set_text_outline_color(argb);
                        }
                        cx.notify();
                    }),
                    cx,
                )
            }))
            .children(shape_popup.map(|m| {
                annotate::shape_popup_element(
                    m,
                    Rc::new(|id, this: &mut Self, window, cx| this.on_item(id, window, cx)),
                    cx,
                )
            }))
            .children(props.map(|m| {
                annotate::props_element(
                    m,
                    Rc::new(|id, this: &mut Self, window, cx| this.on_item(id, window, cx)),
                    Rc::new(move |f, _: &mut Self, _, cx| {
                        if let Some(edit) = edit_for_group(group) {
                            edit.borrow_mut()
                                .session
                                .set_stroke_width(toolbar::width_for_fraction(f));
                        }
                        cx.notify();
                    }),
                    Rc::new(move |f, _: &mut Self, _, cx| {
                        if let Some(edit) = edit_for_group(group) {
                            edit.borrow_mut()
                                .session
                                .set_badge_size(toolbar::badge_radius_for_fraction(f));
                        }
                        cx.notify();
                    }),
                    Rc::new(move |f, _: &mut Self, _, cx| {
                        if let Some(edit) = edit_for_group(group) {
                            edit.borrow_mut()
                                .session
                                .set_corner_radius(toolbar::corner_radius_for_fraction(f));
                        }
                        cx.notify();
                    }),
                    Rc::new(move |f, _: &mut Self, _, cx| {
                        if let Some(edit) = edit_for_group(group) {
                            edit.borrow_mut()
                                .session
                                .set_text_outline_width(toolbar::outline_width_for_fraction(f));
                        }
                        cx.notify();
                    }),
                    cx,
                )
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Rect as GRect;
    use crate::overlay::editor::Shape;
    use crate::pin::tile_pixels_for_test;

    fn tile(id: u64, x: i32, w: u32, h: u32, zoom: f32) -> TileSnapshot {
        let screen_w = (w as f32 * zoom).round() as i32;
        let screen_h = (h as f32 * zoom).round() as i32;
        TileSnapshot {
            id,
            rect: IRect::from_origin_size(x, 0, screen_w, screen_h),
            precise_rect: GRect::new(
                x as f64,
                0.0,
                w as f64 * zoom as f64,
                h as f64 * zoom as f64,
            ),
            pixels: tile_pixels_for_test(vec![255u8; (w * h * 4) as usize], w, h),
            size: (w, h),
            zoom,
        }
    }

    fn marked(px: &[u8]) -> usize {
        px.as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[..3] != [255, 255, 255])
            .count()
    }

    /// The fixed toolbar frame must fit the widest second row (the arrow row
    /// now carries three variants plus ends, heads and the slider), so no
    /// property is ever clipped and the frame never jumps.
    #[test]
    fn toolbar_frame_fits_the_widest_property_row() {
        let (w, _, _, _, _) = toolbar_layout(ITEMS.len());
        for tool in [
            Tool::Rect,
            Tool::Ellipse,
            Tool::Arrow,
            Tool::PolylineArrow,
            Tool::CurveArrow,
            Tool::Line,
            Tool::Highlighter,
            Tool::Pen,
            Tool::Spotlight,
            Tool::Mosaic,
            Tool::Eraser,
            Tool::Number,
        ] {
            let (row_w, _) = toolbar::props_size(&annotate::prop_cells(tool, TextFrame::Rect));
            assert!(row_w <= w, "{tool:?} row {row_w} wider than frame {w}");
        }
    }

    /// Text and bubble property rows carry the frame/outline pickers and are
    /// wider than the old arrow row; their buttons must stay inside the frame.
    #[test]
    fn toolbar_frame_fits_text_and_bubble_property_rows() {
        let (w, _, _, _, _) = toolbar_layout(ITEMS.len());
        for tool in [Tool::Text, Tool::SpeechBubble] {
            let (row_w, _) = toolbar::props_size(&annotate::prop_cells(tool, TextFrame::Rect));
            assert!(w >= row_w, "{tool:?} row {row_w} wider than frame {w}");
        }
    }

    /// The pin toolbar offers every annotation tool of the capture overlay,
    /// in the same order; only the capture-only actions stay out.
    #[test]
    fn pin_toolbar_carries_every_overlay_annotation_tool() {
        let expected: Vec<&str> = toolbar::PHASE1_ITEMS
            .iter()
            .copied()
            .filter(|id| !PIN_EXCLUDED.contains(id))
            .collect();
        assert_eq!(ITEMS, expected.as_slice());
        for id in [
            toolbar::SPEECH_BUBBLE,
            toolbar::HIGHLIGHTER,
            toolbar::SPOTLIGHT,
            toolbar::ERASER,
            toolbar::LINE,
        ] {
            assert!(visible_items_from(ITEMS, &[]).contains(&id), "{id} missing");
        }
        for id in PIN_EXCLUDED {
            assert!(
                toolbar::PHASE1_ITEMS.contains(id),
                "{id} is not an overlay item"
            );
        }
    }

    /// Every tool button on the pin toolbar actually switches the shared
    /// session to its tool (same dispatcher as the capture overlay).
    #[test]
    fn every_pin_tool_button_selects_its_tool() {
        for &id in ITEMS {
            let mut session = Session::new();
            let mut text = None;
            let mut color_open = false;
            let handled =
                annotate::handle_common_toolbar(&mut session, &mut text, &mut color_open, id);
            if id == toolbar::COMPLETE || id == toolbar::CANCEL {
                assert!(!handled, "{id} is the pin's own action");
                continue;
            }
            assert!(handled, "{id} not handled");
            match id {
                toolbar::SHAPE => assert!(session.tool.is_shape()),
                toolbar::ARROW_GROUP => assert!(session.tool.is_arrow()),
                toolbar::SPOTLIGHT => assert_eq!(session.tool, Tool::Spotlight),
                _ => {
                    if let Some(tool) = Tool::from_id(id) {
                        assert_eq!(session.tool, tool, "{id}");
                    }
                }
            }
        }
    }

    /// A spotlight drawn on one tile dims the whole group on 完成, including
    /// the other tile of the seam, and leaves its cutout clear.
    #[test]
    fn flatten_dims_the_whole_group_around_a_spotlight() {
        let a = tile(1, 0, 200, 200, 1.0);
        let b = tile(2, 200, 200, 200, 1.0);
        let mut s = Session::new();
        s.tool = Tool::Spotlight;
        // Default cutout is a 96 px disc: entirely inside tile a.
        s.pointer_pressed(crate::geom::Point { x: 60.0, y: 100.0 });
        s.pointer_released();
        assert_eq!(s.elements.len(), 1);
        let out = flatten(&s.elements, &[a, b]);
        assert_eq!(out.len(), 2);
        let px = |tile: &(u64, Vec<u8>, u32, u32, f32), x: u32, y: u32| {
            let i = ((y * tile.2 + x) * 4) as usize;
            [tile.1[i], tile.1[i + 1], tile.1[i + 2]]
        };
        let (ta, tb) = if out[0].0 == 1 {
            (&out[0], &out[1])
        } else {
            (&out[1], &out[0])
        };
        assert_eq!(px(ta, 60, 100), [255, 255, 255], "cutout stays clear");
        assert!(px(tb, 100, 100)[0] < 255, "the other tile is dimmed too");
        assert!(px(ta, 190, 10)[0] < 255, "outside the cutout is dimmed");
    }

    /// Eraser on a pin: one press removes one element, and the following
    /// moves of the same press (`pin::edit_drag`) remove nothing else.
    #[test]
    fn eraser_press_with_moves_removes_one_element_only() {
        let mut s = Session::new();
        for _ in 0..2 {
            s.tool = Tool::Rect;
            s.pointer_pressed(crate::geom::Point { x: 4.0, y: 4.0 });
            s.pointer_moved(crate::geom::Point { x: 40.0, y: 40.0 });
            s.pointer_released();
        }
        s.tool = Tool::Eraser;
        let down = crate::geom::Point { x: 20.0, y: 20.0 };
        s.pointer_pressed(down);
        for dx in [1.0, 2.0, 3.0] {
            s.resume_press(down);
            s.pointer_moved(crate::geom::Point {
                x: 20.0 + dx,
                y: 20.0,
            });
        }
        s.pointer_released();
        assert_eq!(s.elements.len(), 1);
    }

    #[test]
    fn flatten_lands_one_rect_on_both_tiles_of_a_seam() {
        let a = tile(1, 0, 20, 20, 1.0);
        let b = tile(2, 20, 20, 20, 1.0);
        // Edit space is screen px from the group's top-left: a rect from x=4
        // to x=36 straddles the seam at x=20.
        let el = Element {
            stroke_enabled: true,
            fill: None,
            arrow_ends: Default::default(),
            arrow_head: Default::default(),
            id: 1,
            bounds: GRect::new(4.0, 4.0, 32.0, 12.0),
            stroke: 0xFFFF_0000,
            stroke_width: 2.0,
            line_style: Default::default(),
            shape: Shape::Rect,
        };
        let out = flatten(&[el], &[a, b]);
        assert_eq!(out.len(), 2);
        for (id, px, w, h, zoom) in &out {
            assert_eq!((*w, *h), (20, 20), "tile {id} keeps its native size");
            assert_eq!(*zoom, 1.0);
            assert!(marked(px) > 0, "tile {id} received no stroke pixels");
        }
    }

    #[test]
    fn flatten_keeps_native_resolution_for_a_uniformly_zoomed_group() {
        let a = tile(1, 0, 10, 10, 2.0);
        let b = tile(2, 20, 10, 10, 2.0);
        let el = Element {
            stroke_enabled: true,
            fill: None,
            arrow_ends: Default::default(),
            arrow_head: Default::default(),
            id: 1,
            bounds: GRect::new(2.0, 2.0, 36.0, 16.0),
            stroke: 0xFFFF_0000,
            stroke_width: 2.0,
            line_style: Default::default(),
            shape: Shape::Rect,
        };
        let out = flatten(&[el], &[a, b]);
        for (_, px, w, h, zoom) in &out {
            assert_eq!((*w, *h), (10, 10));
            assert!((*zoom - 2.0).abs() < 1e-3);
            assert!(marked(px) > 0);
        }
    }

    #[test]
    fn export_commit_includes_unreleased_stroke_and_text_draft() {
        let mut edit = GroupEdit {
            session: Session::new(),
            text: None,
            color_open: false,
            outline_color_open: false,
            origin: (0, 0),
            extent: (100, 100),
            backdrop: Vec::new(),
            preparing: false,
            epoch: 0,
            mask_cache: RefCell::new(None),
            mosaic_cache: RefCell::new(None),
            spotlight_cache: RefCell::new(None),
            toolbar: None,
        };
        edit.session.tool = crate::overlay::editor::Tool::Rect;
        edit.session
            .pointer_pressed(crate::geom::Point { x: 4.0, y: 4.0 });
        edit.session
            .pointer_moved(crate::geom::Point { x: 40.0, y: 40.0 });
        let mut text = TextDraft::new(crate::geom::Point { x: 5.0, y: 50.0 });
        text.buf = "export".into();
        edit.text = Some(text);
        edit.commit_drafts();
        assert!(edit.text.is_none());
        assert_eq!(edit.session.elements.len(), 2);
        assert!(edit
            .session
            .elements
            .iter()
            .any(|el| matches!(&el.shape, Shape::Text { text, .. } if text == "export")));
        let out = flatten(&edit.session.elements, &[tile(1, 0, 100, 100, 1.0)]);
        assert_eq!(out.len(), 1);
        assert!(marked(&out[0].1) > 0);
    }

    #[test]
    fn flatten_after_repeated_zoom_keeps_original_size() {
        let mut t = tile(1, 0, 100, 100, 1.0);
        for _ in 0..14 {
            let next = t.zoom * (1.0f32 / 1.1);
            t.precise_rect =
                crate::pin_snap::zoom_rect(t.precise_rect, (0, 0), next as f64 / t.zoom as f64);
            t.rect = crate::pin_snap::rounded_rect(t.precise_rect);
            t.zoom = next;
        }
        let el = Element {
            stroke_enabled: true,
            fill: None,
            arrow_ends: Default::default(),
            arrow_head: Default::default(),
            id: 1,
            bounds: GRect::new(2.0, 2.0, 10.0, 10.0),
            stroke: 0xFFFF_0000,
            stroke_width: 2.0,
            line_style: Default::default(),
            shape: Shape::Rect,
        };
        let out = flatten(&[el], &[t]);
        assert_eq!((out[0].2, out[0].3), (100, 100));
        assert!(marked(&out[0].1) > 0);
    }
}
