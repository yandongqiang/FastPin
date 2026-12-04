//! Opt-in auto-scroll for long capture: pacing bookkeeping and wheel posting.

use super::*;

/// Consecutive unconfirmed notches before the page is treated as at its end:
/// 10 x 600 ms = 6 s of scrolling without a single new row.
const AUTO_SCROLL_MAX_IDLE_POSTS: u32 = 10;

pub(super) const AUTO_SCROLL_POST_FAILED: &str = "无法向目标窗口发送滚动，请手动滚动";
pub(super) const AUTO_SCROLL_NO_PROGRESS: &str = "自动滚动已停止：未检测到更多内容";

/// Pacing and give-up accounting for opt-in auto-scroll. Pure bookkeeping --
/// no Win32 and no timer: the host asks [`AutoScroll::plan`] on each poll,
/// posts the wheel itself, reports the result with
/// [`AutoScroll::observe_post`], and feeds the stitched extent（沿 stitch 轴的
/// 增长长度，横向为长边宽度）to [`AutoScroll::observe_height`]. Everything
/// about when to post and when to give up is therefore testable without a
/// window.
#[derive(Debug, Default)]
pub(super) struct AutoScroll {
    enabled: bool,
    last_post: Option<Instant>,
    /// Notches posted since the stitched image last grew.
    idle_posts: u32,
    /// 上一帧的 stitch 轴长度（横向为长边宽 L），用来判断是否真的在增长。
    last_extent: Option<usize>,
    /// Beat interval and step magnitude. One source of truth shared with the
    /// manual single step, so the two can never drift apart.
    step: crate::scroll_step::ScrollStep,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum AutoScrollStep {
    /// Post one notch now.
    Post,
    /// Nothing to post: off, a frame is in flight, or the beat has not elapsed.
    Wait,
    /// Too many notches produced no new rows: auto-scroll turned itself off.
    StopNoProgress,
}

impl AutoScroll {
    /// Session starts from the persisted cadence. The config struct clamps on
    /// the way in, so a hand-edited file can never outrun the stitcher.
    pub(super) fn with_step(step: crate::scroll_step::ScrollStep) -> Self {
        Self {
            enabled: false,
            last_post: None,
            idle_posts: 0,
            last_extent: None,
            step,
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    /// Turns the switch on or off, restarting the beat either way. Never
    /// touches the axis, the stitcher or the buffer: turning it off restores
    /// the exact manual behaviour.
    pub(super) fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        self.last_post = None;
        self.idle_posts = 0;
        self.last_extent = None;
    }

    /// Folds the session's stitched extent in after each applied frame: a
    /// longer image means content arrived, so the give-up counter restarts.
    /// 横向必须传增长后的长边 L，而不是常量屏幕高，否则 10 次空转后会误判
    /// "未检测到滚动"并自行关闭。
    pub(super) fn observe_height(&mut self, extent: usize) {
        if self.last_extent.is_some_and(|h| extent > h) {
            self.idle_posts = 0;
        }
        self.last_extent = Some(extent);
    }

    /// Folds one post's result in. Returns whether auto-scroll stays on: a
    /// refused message disables it at once, because a switch that is on while
    /// nothing scrolls is the failure this feature must never have.
    pub(super) fn observe_post(&mut self, posted: bool) -> bool {
        if !posted {
            self.enabled = false;
        }
        self.enabled
    }

    /// Decides this tick. `in_flight` is `true` while the worker still owns
    /// the previous frame, in which case no notch may be posted -- it would
    /// scroll the page past the frame being stitched.
    pub(super) fn plan(&mut self, now: Instant, in_flight: bool) -> AutoScrollStep {
        if !self.enabled {
            return AutoScrollStep::Wait;
        }
        if in_flight {
            return AutoScrollStep::Wait;
        }
        let due = self
            .last_post
            .is_none_or(|t| now.saturating_duration_since(t) >= self.step.interval);
        if !due {
            return AutoScrollStep::Wait;
        }
        if self.idle_posts >= AUTO_SCROLL_MAX_IDLE_POSTS {
            self.enabled = false;
            return AutoScrollStep::StopNoProgress;
        }
        self.last_post = Some(now);
        self.idle_posts = self.idle_posts.saturating_add(1);
        AutoScrollStep::Post
    }

    /// The configured step magnitude, in native notches.
    pub(super) fn notch_multiplier(&self) -> i32 {
        self.step.notch_multiplier()
    }

    /// A manual step restarts the beat, so the automatic post cannot fire
    /// immediately on top of it: two steps within one interval would move the
    /// page twice under the same in-flight frame and could outrun the
    /// estimator's motion window.
    pub(super) fn observe_manual_step(&mut self, now: Instant) {
        self.last_post = Some(now);
    }
}

/// Message and signed delta of one step that continues the capture direction.
/// Win32 signs: `WM_MOUSEWHEEL` is positive when the wheel turns forward (away
/// from the user), which scrolls most apps further down the page;
/// `WM_MOUSEHWHEEL` is positive to the right. Both are the direction the
/// stitched image grows, so both take a positive delta. `multiplier` widens one
/// step to several native notches; it is never negative, so a step can only
/// ever move the page the way the capture is growing.
fn wheel_notch(axis: Axis, multiplier: i32) -> (u32, i32) {
    let delta = (WHEEL_DELTA as i32).saturating_mul(multiplier.max(1));
    match axis {
        Axis::Vertical => (WM_MOUSEWHEEL, delta),
        Axis::Horizontal => (WM_MOUSEHWHEEL, delta),
    }
}

/// `MAKELPARAM(x, y)` in screen coordinates: the wheel messages go to a
/// focused window while the cursor sits elsewhere, so the target needs the
/// selection centre, not the pointer position.
fn wheel_lparam(x: i32, y: i32) -> isize {
    (((y as u16 as u32) << 16) | (x as u16 as u32)) as i32 as isize
}

/// Posts one scroll step (possibly several notches) to `hwnd` at screen point
/// `center`.
///
/// `false` when the window is gone or refused the message; the caller then
/// turns auto-scroll off with a visible reason instead of keeping a switch
/// that cannot do anything.
pub(super) fn post_wheel(hwnd: HWND, axis: Axis, center: POINT, multiplier: i32) -> bool {
    // SAFETY: IsWindow accepts any HWND value and only reports whether it is live.
    if hwnd.0.is_null() || unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return false;
    }
    let (msg, delta) = wheel_notch(axis, multiplier);
    // Low word of wParam is the key state (none), high word the signed delta.
    let wparam = ((delta as u32) << 16) as usize;
    let lparam = LPARAM(wheel_lparam(center.x, center.y));
    // SAFETY: PostMessageW copies the plain-integer wParam/lParam; no pointers are
    // passed, and a window that died since IsWindow just makes the post fail.
    unsafe { PostMessageW(Some(hwnd), msg, WPARAM(wparam), lparam).is_ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- opt-in auto scroll -------------------------------------------------

    /// The beat the tests advance by: the configured default, so a change to
    /// the policy in `scroll_step` shows up here as a test failure rather than
    /// as a silently different cadence.
    const BEAT: Duration = crate::scroll_step::DEFAULT_INTERVAL;

    #[test]
    fn auto_scroll_off_by_default() {
        let mut auto = AutoScroll::default();
        assert!(!auto.enabled(), "every session starts with auto off");
        // Off means off: even a due beat posts nothing.
        assert_eq!(auto.plan(Instant::now(), false), AutoScrollStep::Wait);
        assert!(!auto.observe_post(true), "no post may keep it on");
        assert!(!auto.enabled());
    }

    #[test]
    fn auto_scroll_waits_for_the_previous_frame() {
        let mut auto = AutoScroll::default();
        auto.set_enabled(true);
        let t0 = Instant::now();
        // Due (nothing posted yet), but the worker still owns a frame.
        assert_eq!(auto.plan(t0, true), AutoScrollStep::Wait);
        assert_eq!(
            auto.plan(t0 + BEAT * 3, true),
            AutoScrollStep::Wait,
            "a long in-flight frame must not accumulate posts"
        );
        // The frame landed: the notch goes out.
        assert_eq!(auto.plan(t0, false), AutoScrollStep::Post);
        assert_eq!(
            auto.plan(t0 + Duration::from_millis(100), false),
            AutoScrollStep::Wait,
            "the beat has to elapse before the next notch"
        );
        assert_eq!(auto.plan(t0 + BEAT, false), AutoScrollStep::Post);
    }

    /// A fresh session must carry the persisted step into its beat. Without
    /// this, the settings dropdown would write a value the capture never reads.
    #[test]
    fn auto_scroll_session_starts_from_the_configured_step() {
        let configured = crate::config::AutoScroll {
            interval_ms: 250,
            notches: 4,
        }
        .step();
        let mut auto = AutoScroll::with_step(configured);
        auto.set_enabled(true);
        let t0 = Instant::now();
        assert_eq!(auto.plan(t0, false), AutoScrollStep::Post);
        assert_eq!(
            auto.plan(t0 + Duration::from_millis(249), false),
            AutoScrollStep::Wait
        );
        assert_eq!(
            auto.plan(t0 + Duration::from_millis(250), false),
            AutoScrollStep::Post
        );
        assert_eq!(auto.step.notch_multiplier(), 4);
    }

    /// The beat comes from the configuration, not from a constant buried in
    /// this file, so a slower step really does slow the session down.
    #[test]
    fn auto_scroll_honours_the_configured_interval() {
        let mut auto = AutoScroll::default();
        auto.set_enabled(true);
        auto.step.set_interval(Duration::from_millis(200));
        let t0 = Instant::now();
        assert_eq!(auto.plan(t0, false), AutoScrollStep::Post);
        assert_eq!(
            auto.plan(t0 + Duration::from_millis(199), false),
            AutoScrollStep::Wait
        );
        assert_eq!(
            auto.plan(t0 + Duration::from_millis(200), false),
            AutoScrollStep::Post,
            "a 200 ms step must beat at 200 ms, not at the old 600 ms"
        );
    }

    #[test]
    fn auto_scroll_stops_after_repeated_no_progress() {
        let mut auto = AutoScroll::default();
        auto.set_enabled(true);
        auto.observe_height(1000);
        let mut now = Instant::now();
        for i in 0..AUTO_SCROLL_MAX_IDLE_POSTS {
            assert_eq!(auto.plan(now, false), AutoScrollStep::Post, "beat {i}");
            assert!(auto.enabled());
            // Nothing new arrived from this notch.
            auto.observe_height(1000);
            now += BEAT;
        }
        assert_eq!(auto.plan(now, false), AutoScrollStep::StopNoProgress);
        assert!(
            !auto.enabled(),
            "a switch that scrolls nothing must not stay on"
        );
        assert_eq!(
            auto.plan(now + BEAT, false),
            AutoScrollStep::Wait,
            "stopped, not paused: nothing more is posted"
        );
    }

    #[test]
    fn auto_scroll_stops_when_posting_fails() {
        let mut auto = AutoScroll::default();
        auto.set_enabled(true);
        assert!(auto.observe_post(true), "a delivered notch keeps it on");
        assert!(!auto.observe_post(false), "a refused post reports stop");
        assert!(!auto.enabled());
        assert_eq!(auto.plan(Instant::now(), false), AutoScrollStep::Wait);
    }

    /// A growth in the stitched image is the only thing that proves a notch
    /// worked, so it restarts the give-up counter.
    #[test]
    fn auto_scroll_progress_restarts_the_no_progress_counter() {
        let mut auto = AutoScroll::default();
        auto.set_enabled(true);
        auto.observe_height(1000);
        let mut now = Instant::now();
        for _ in 0..AUTO_SCROLL_MAX_IDLE_POSTS - 1 {
            assert_eq!(auto.plan(now, false), AutoScrollStep::Post);
            auto.observe_height(1000);
            now += BEAT;
        }
        // One real scroll arrives: the next notches start from zero again.
        auto.observe_height(1400);
        assert_eq!(auto.plan(now, false), AutoScrollStep::Post);
        assert!(auto.enabled());
    }

    /// Forward wheel (away from the user) scrolls most apps further down;
    /// `WM_MOUSEHWHEEL` is positive to the right. Both continue the capture.
    #[test]
    fn wheel_notch_continues_the_capture_direction() {
        assert_eq!(
            wheel_notch(Axis::Vertical, 1),
            (WM_MOUSEWHEEL, WHEEL_DELTA as i32)
        );
        assert_eq!(
            wheel_notch(Axis::Horizontal, 1),
            (WM_MOUSEHWHEEL, WHEEL_DELTA as i32)
        );
        // MAKELPARAM packs x in the low word and y in the high word.
        assert_eq!(wheel_lparam(0x1234, 0x5678), 0x5678_1234);
        assert_eq!(wheel_lparam(-1, 0), 0x0000_ffff);
    }

    /// A wider step multiplies the delta and is never negative, so a step can
    /// only ever move the page the way the capture is growing.
    #[test]
    fn a_wider_step_posts_proportionally_more() {
        assert_eq!(
            wheel_notch(Axis::Vertical, 3),
            (WM_MOUSEWHEEL, (WHEEL_DELTA as i32) * 3)
        );
        assert_eq!(
            wheel_notch(Axis::Vertical, 0),
            (WM_MOUSEWHEEL, WHEEL_DELTA as i32),
            "a zero multiplier still posts one notch, never nothing"
        );
        assert_eq!(
            wheel_notch(Axis::Vertical, -5),
            (WM_MOUSEWHEEL, WHEEL_DELTA as i32),
            "a step never reverses direction"
        );
    }
}
