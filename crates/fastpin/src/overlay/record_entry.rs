//! 录屏入口：截图工具栏的「录屏」按钮，以及录屏热键打开的「录屏模式」遮罩。
//!
//! - 录屏模式（`CaptureOptions::record_mode`）：框选松手 / 点选窗口 / Enter 直接开始录制，
//!   不进入标注工具栏；按 F 或空格录鼠标所在的整块显示器；Esc 取消。
//! - 选区和某个顶层窗口的外框重合（±4 px）时按「录窗口」处理：窗口移动、被遮挡时
//!   照样录它自己。否则按区域录。
//!
//! 遮罩先结束（`finish`），再把目标交给 `record::start`；倒计时 / FFmpeg 启动都在遮罩
//! 隐藏之后，遮罩本身也设了 `WDA_EXCLUDEFROMCAPTURE`。

use super::*;
use crate::record::cmdline::PxRect;
use crate::record::Target;

thread_local! {
    /// 下一次打开的遮罩是否为录屏模式；`CaptureOptions::from_config` 取走。
    static NEXT_RECORD_MODE: Cell<bool> = const { Cell::new(false) };
}

/// 录屏热键：在 `show_overlay` 之前调用。
pub fn set_next_record_mode(on: bool) {
    NEXT_RECORD_MODE.with(|c| c.set(on));
}

pub(super) fn take_record_mode() -> bool {
    NEXT_RECORD_MODE.with(|c| c.replace(false))
}

/// 选区与窗口外框是否算同一个（容差 4 物理像素）。
fn same_rect(a: PxRect, r: RECT) -> bool {
    const TOL: i32 = 4;
    (a.x - r.left).abs() <= TOL
        && (a.y - r.top).abs() <= TOL
        && (a.right() - r.right).abs() <= TOL
        && (a.bottom() - r.bottom).abs() <= TOL
}

impl OverlayView {
    /// 当前选区（物理像素，虚拟桌面坐标）。
    fn record_selection(&self) -> Option<PxRect> {
        let result = self.result_from_current()?;
        Some(PxRect {
            x: self.origin_x + result.x as i32,
            y: self.origin_y + result.y as i32,
            w: result.w as i32,
            h: result.h as i32,
        })
    }

    /// 选区就是某个窗口：录窗口。
    fn record_target_for(&self, sel: PxRect, window: &Window) -> Target {
        let me = crate::platform::hwnd_of(window);
        let center = POINT {
            x: sel.x + sel.w / 2,
            y: sel.y + sel.h / 2,
        };
        if let Some(hwnd) = picker::window_under_point(me, center) {
            if let Some(r) = picker::real_window_rect(hwnd) {
                if same_rect(sel, r) {
                    return Target::Window {
                        hwnd: hwnd.0 as isize,
                        rect: sel,
                    };
                }
            }
        }
        Target::Region(sel)
    }

    /// 工具栏「录屏」按钮 / 录屏模式下确认选区。
    pub(super) fn start_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible || self.busy() {
            return;
        }
        let Some(sel) = self.record_selection() else {
            return;
        };
        let target = self.record_target_for(sel, window);
        self.begin_record(target, window, cx);
    }

    /// 录屏模式里按 F / 空格：录鼠标所在的整块显示器。
    pub(super) fn start_recording_monitor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        let m = self
            .display
            .monitor_rects
            .iter()
            .find(|m| {
                self.mouse.x >= m.x
                    && self.mouse.x < m.x + m.width
                    && self.mouse.y >= m.y
                    && self.mouse.y < m.y + m.height
            })
            .copied()
            .unwrap_or_else(|| {
                Rect::new(
                    0.0,
                    0.0,
                    self.freeze_size.0 as f64,
                    self.freeze_size.1 as f64,
                )
            });
        let sel = PxRect {
            x: self.origin_x + m.x.round() as i32,
            y: self.origin_y + m.y.round() as i32,
            w: m.width.round() as i32,
            h: m.height.round() as i32,
        };
        self.begin_record(Target::Region(sel), window, cx);
    }

    fn begin_record(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        crate::perf::log_app(&format!("record: start from overlay {target:?}"));
        self.finish(empty_result(), window, cx);
        // 等遮罩这一帧提交、窗口隐藏之后再开控制条，避免它被遮罩压住。
        cx.spawn(async move |_this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            cx.update(|cx| crate::record::start(cx, target));
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_match_tolerance() {
        let sel = PxRect {
            x: 100,
            y: 100,
            w: 800,
            h: 600,
        };
        let r = RECT {
            left: 98,
            top: 103,
            right: 902,
            bottom: 700,
        };
        assert!(same_rect(sel, r));
        let r = RECT { left: 90, ..r };
        assert!(!same_rect(sel, r));
        // 下一次遮罩的录屏模式只取一次。
        set_next_record_mode(true);
        assert!(take_record_mode());
        assert!(!take_record_mode());
    }
}
