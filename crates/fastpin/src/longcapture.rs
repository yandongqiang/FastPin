//! Shared long-capture types: the per-tick [`ScrollReport`], the stall
//! tracker that turns no-progress ticks into a pause, the scroll [`Axis`] and
//! the 90-degree rotations that map a horizontal session onto the vertical
//! model, and the stitch error/statistics types.
//!
//! The stitching itself is done by [`crate::orb_stitcher::OrbStitcher`]
//! (driven by `longworker`). The original SAD-based matcher and `Stitcher`
//! ported from the C# `FastPin.Core.LongCapture` used to live here; they had
//! no callers left and were removed.

use crate::image_budget::{BudgetError, BUDGET};

/// A frame that changed at least this fraction of its sampled pixels is
/// *moving*. Only a frame below this may count towards a pause: a slow scroll,
/// or a scroll that stops for a moment to read, still changes 5-40 % of the
/// sampled pixels, while a still page measures 0.00 -- the real diagnostic log
/// of a slow scroll reads 0.13-0.17 on every unaligned tick. Counting those
/// ticks as idle was what reported "no scrolling detected" mid-scroll.
pub const MOTION_CHANGED: f64 = 0.02;

/// Everything a tick wants for its diagnostic log, plus the decision.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScrollReport {
    /// `Some((is_up, offset_y, new_rows))` when a genuine scroll was accepted.
    pub direction: Option<(bool, usize, usize)>,
    /// Sampled fraction of pixels that changed by more than 24 levels. Only
    /// computed when both directions were rejected; a high value there means
    /// "scrolled too fast to align", not "nothing happened".
    pub changed: f64,
    /// The edge strip matched itself, unchanged, while the rest of the frame
    /// moved: a fixed header/footer band is covering the strip. When the
    /// interior retry cannot recover, the host tells the user to shrink the
    /// selection instead of waiting forever.
    pub static_edge: bool,
    /// The interior probe confirmed the content behind a stuck edge strip did
    /// move: the band at the frame edge is fixed header/footer, and the host
    /// asks the user to shrink the selection instead of waiting.
    pub inner_content_moved: bool,
    /// Confidence of the accepted offset; `0.0` when nothing was verified.
    pub overlap_score: f64,
    /// A candidate offset was refused by verification: the strip matched,
    /// the rest of the frame disagreed.
    pub rejected_by_verification: bool,
    /// The estimator saw a genuine content jump (its 3-frame
    /// `MotionStage::SceneCut` streak): low direct similarity with no
    /// consistent offset. This is a navigation / reflow, not a user pause and
    /// not an ordinary match failure, so the host shows a distinct status and
    /// keeps full poll speed. `false` for hand-built reports.
    pub scene_cut: bool,
    /// The frame changed, but the changes are concentrated in only a few
    /// horizontal bands: a static page with a local animation (caret / clock /
    /// video), not a whole-page scroll. Computed on the reject path only. The host must never call this "画面移动" and must not
    /// end the session for it; `false` for hand-built reports means "no
    /// distribution evidence, treat a change as a real scroll".
    pub local_change: bool,
}

// ---- stall detection ------------------------------------------------------
//
// A fixed header/footer band occupies exactly the edge strip, so the matcher
// reports a perfect match with zero new rows on every tick: the bar keeps
// saying "keep scrolling" while nothing can ever be stitched. Polling forever
// also burns a WGC crop and a full-frame memcpy every 150 ms. The tracker
// turns consecutive no-progress ticks into a state the host can surface, and
// keeps both a genuinely paused page and an unalignable (stalled) one alive at
// a reduced poll rate instead of killing a session the user has only briefly
// stopped reading. A stall is never a terminal state: only 完成/取消 and the
// hard limits end a session.

/// Consecutive *unchanged* ticks before the host reports a pause. At the
/// 150 ms poll this is 3 s: reading a paragraph or thinking about where to
/// scroll next is normal operation, and a shorter window turned those pauses
/// into a premature "no scrolling detected".
pub const STALL_TICKS: u32 = 20;

/// What the last tick's progress state means for the session.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StallPhase {
    /// Rows were stitched on this tick.
    Progress,
    /// Nothing stitched yet, but under the threshold: stay quiet.
    Watching,
    /// The page did not change for `STALL_TICKS` ticks: the user paused. Keep
    /// the session (and the bar) alive, but poll far less often.
    Paused,
    /// The page did not move, yet the strip kept offering an offset that the
    /// seam check refused: unalignable content, not a user pause. Recoverable
    /// like [`StallPhase::Paused`] -- the host keeps the session and the bar
    /// alive at a reduced poll rate, and any later stitched tick restores full
    /// speed. Never reported as "no scrolling detected".
    Stalled,
    /// The content jumped (the estimator's 3-frame `MotionStage::SceneCut`
    /// streak): a navigation / reflow, NOT a pause and NOT an ordinary match
    /// failure. The page is definitely changing, so the idle counter resets
    /// and polling stays at full speed; the host shows a distinct hint.
    SceneCut,
}

/// Per-session no-progress counter.
#[derive(Clone, Copy, Debug, Default)]
pub struct StallTracker {
    idle: u32,
    phase: Option<StallPhase>,
}

impl StallTracker {
    pub fn new() -> Self {
        StallTracker::default()
    }

    #[cfg(test)]
    pub fn idle_ticks(&self) -> u32 {
        self.idle
    }

    /// `Paused` or `Stalled`: the host should decimate its polling. Both are
    /// recoverable states -- a still page and an unalignable one both deserve
    /// a lower poll rate, never an ended session; a later stitched tick clears
    /// this again.
    pub fn paused(&self) -> bool {
        matches!(
            self.phase,
            Some(StallPhase::Paused) | Some(StallPhase::Stalled)
        )
    }

    /// Folds one tick's report into the counter.
    ///
    /// Only a frame that did not move may count towards a pause. A confirmed
    /// offset is progress; so is a frame whose sampled pixels changed by more
    /// than [`MOTION_CHANGED`], even when the matcher could not lock onto that
    /// motion. A slow scroll, a sub-pixel scroll and a scroll that paused just
    /// long enough to be caught mid-step all land in that second group, and
    /// counting them as idle is what made a moving page report "no scrolling
    /// detected". Every such tick resets the counter and restores full speed,
    /// and no state below the threshold ever ends a session.
    pub fn observe(&mut self, report: &ScrollReport) -> StallPhase {
        let phase = if report.direction.is_some() {
            self.idle = 0;
            StallPhase::Progress
        } else if report.scene_cut {
            // A genuine content jump (the estimator's 3-frame SceneCut streak).
            // The page is definitely changing, so this is neither a pause nor
            // an unalignable stall: reset the idle counter and keep full speed.
            self.idle = 0;
            StallPhase::SceneCut
        } else if report.changed > MOTION_CHANGED {
            // The page is moving; the matcher just could not confirm an
            // offset. Never a pause, never a stall.
            self.idle = 0;
            StallPhase::Watching
        } else {
            self.idle = self.idle.saturating_add(1);
            if self.idle < STALL_TICKS {
                StallPhase::Watching
            } else if report.rejected_by_verification {
                // Still page, but a candidate offset keeps failing the seam
                // check: unalignable, not a user pause.
                StallPhase::Stalled
            } else {
                StallPhase::Paused
            }
        };
        self.phase = Some(phase);
        phase
    }
}

// ---- scroll axis: horizontal sessions rotate into the vertical model ------

/// Which way the user scrolls. The stitcher only understands
/// a vertical scroll axis, so a horizontal session rotates every frame 90
/// degrees clockwise while capturing and rotates the stitched image back on
/// export (the reference scrollshot does the same with `rotate90`/`rotate270`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Axis {
    #[default]
    Vertical,
    Horizontal,
}

impl Axis {
    pub fn flipped(self) -> Self {
        match self {
            Axis::Vertical => Axis::Horizontal,
            Axis::Horizontal => Axis::Vertical,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Axis::Vertical => "垂直",
            Axis::Horizontal => "水平",
        }
    }
}

/// Rotates a tight BGRA frame 90 degrees clockwise. `dst(w=height, h=width)`
/// at (x', y') = (height-1-y, x) for every source pixel (x, y): the right edge
/// -- where new content enters on a rightward scroll -- becomes the bottom
/// edge, exactly what the bottom-strip matcher expects. The output is budget
/// checked and fallibly allocated; a short input is an error.
pub fn rotate_bgra90(
    bgra: &[u8],
    width: usize,
    height: usize,
) -> Result<(Vec<u8>, usize, usize), BudgetError> {
    let mut out = checked_frame(bgra, width, height)?;
    let (dw, dh) = (height, width);
    for y in 0..height {
        for x in 0..width {
            let s = (y * width + x) * 4;
            let d = (x * dw + (dw - 1 - y)) * 4;
            out[d..d + 4].copy_from_slice(&bgra[s..s + 4]);
        }
    }
    Ok((out, dw, dh))
}

/// Inverse of [`rotate_bgra90`] (90 degrees counter-clockwise).
pub fn rotate_bgra270(
    bgra: &[u8],
    width: usize,
    height: usize,
) -> Result<(Vec<u8>, usize, usize), BudgetError> {
    let mut out = checked_frame(bgra, width, height)?;
    let (dw, dh) = (height, width);
    for y in 0..height {
        for x in 0..width {
            let s = (y * width + x) * 4;
            let d = ((width - 1 - x) * dw + y) * 4;
            out[d..d + 4].copy_from_slice(&bgra[s..s + 4]);
        }
    }
    Ok((out, dw, dh))
}

/// Allocates a zeroed BGRA frame of `width * height` after checking both the
/// buffer length and the image budget.
fn checked_frame(bgra: &[u8], width: usize, height: usize) -> Result<Vec<u8>, BudgetError> {
    let needed = BUDGET.checked_bytes(width as u64, height as u64, 4)?;
    if bgra.len() < needed {
        return Err(BudgetError::ShortBuffer {
            needed: needed as u64,
            available: bgra.len() as u64,
        });
    }
    BUDGET.alloc_rgba(width as u64, height as u64)
}

/// Why a stitcher refused an operation. Every variant is returned, never
/// swallowed: the long-capture bar maps them to a status, the log gets the
/// full message.
#[derive(Debug)]
pub enum StitchError {
    /// Zero dimensions, zero new rows, or more rows than the frame carries.
    InvalidFrame {
        width: usize,
        height: usize,
        rows: usize,
    },
    /// The frame does not have the width the stitcher was built for.
    WidthMismatch { expected: usize, got: usize },
    /// Adding the segment would pass the long-capture height cap.
    HeightCap {
        total: usize,
        extra: usize,
        max: usize,
    },
    /// The image budget refused the side, pixel or byte count.
    Budget(BudgetError),
}

impl std::fmt::Display for StitchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StitchError::InvalidFrame {
                width,
                height,
                rows,
            } => write!(
                f,
                "long-capture frame {width}x{height} ({rows} new rows) is not usable"
            ),
            StitchError::WidthMismatch { expected, got } => write!(
                f,
                "frame width {got} px does not match the stitcher width {expected} px"
            ),
            StitchError::HeightCap { total, extra, max } => write!(
                f,
                "adding {extra} rows to {total} would exceed the {max} row long-capture limit"
            ),
            StitchError::Budget(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for StitchError {}

impl From<BudgetError> for StitchError {
    fn from(e: BudgetError) -> Self {
        StitchError::Budget(e)
    }
}

/// Copy/allocation counters reported by the stitcher. `copied_bytes` counts
/// only the bytes the stitcher moves itself; allocator-internal moves are
/// invisible here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StitchStats {
    pub copied_bytes: u64,
    pub compactions: u64,
    pub allocations: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_round_trips_every_pixel() {
        let width = 5;
        let height = 3;
        let mut frame = Vec::with_capacity(width * height * 4);
        for i in 0..width * height {
            frame.extend_from_slice(&[i as u8, (i * 2) as u8, (i * 3) as u8, 255]);
        }
        let (rot, rw, rh) = rotate_bgra90(&frame, width, height).unwrap();
        assert_eq!((rw, rh), (height, width));
        let (back, bw, bh) = rotate_bgra270(&rot, rw, rh).unwrap();
        assert_eq!((bw, bh), (width, height));
        assert_eq!(back, frame);
    }

    /// The regression the user hit: while the page keeps moving, an unmatched
    /// tick must not count as a pause. A slow scroll changes 0.13-0.17 of the
    /// sampled pixels with no confirmed offset on every tick.
    #[test]
    fn moving_frame_never_reads_as_idle() {
        let mut stall = StallTracker::new();
        let changes = [0.05, 0.15, 0.40];
        for tick in 0..30 {
            let report = ScrollReport {
                changed: changes[tick % changes.len()],
                ..ScrollReport::default()
            };
            let phase = stall.observe(&report);
            assert_eq!(phase, StallPhase::Watching, "tick {tick}");
            assert_eq!(stall.idle_ticks(), 0, "tick {tick}");
            assert!(!stall.paused(), "tick {tick}");
        }
    }

    #[test]
    fn a_still_page_pauses_only_after_the_longer_threshold() {
        let mut stall = StallTracker::new();
        let still = ScrollReport::default();
        for tick in 1..STALL_TICKS {
            assert_eq!(stall.observe(&still), StallPhase::Watching, "tick {tick}");
            assert_eq!(stall.idle_ticks(), tick);
            assert!(!stall.paused());
        }
        assert_eq!(
            stall.observe(&still),
            StallPhase::Paused,
            "tick {STALL_TICKS}"
        );
        assert!(stall.paused());

        // Motion restores full speed on the very same tick.
        let moving = ScrollReport {
            changed: 0.15,
            ..ScrollReport::default()
        };
        assert_eq!(stall.observe(&moving), StallPhase::Watching);
        assert_eq!(stall.idle_ticks(), 0);
        assert!(!stall.paused());
    }

    #[test]
    fn stall_tracker_reaches_paused_and_stalled() {
        // A candidate offset that keeps failing the seam check on an otherwise
        // still page is the one remaining stall: unalignable, not a pause.
        let mut stall = StallTracker::new();
        let rejected = ScrollReport {
            rejected_by_verification: true,
            ..ScrollReport::default()
        };
        for i in 1..=STALL_TICKS {
            let phase = stall.observe(&rejected);
            if i < STALL_TICKS {
                assert_eq!(phase, StallPhase::Watching, "tick {i}");
            } else {
                assert_eq!(phase, StallPhase::Stalled, "tick {i}");
            }
        }
        // Stalled is a state the host slows down for, not an end: the next
        // tick may still be stalled, and an aligned one clears it.
        assert!(stall.paused(), "a stall decimates polling");
        assert_eq!(
            stall.observe(&rejected),
            StallPhase::Stalled,
            "the stall persists while nothing aligns"
        );
        assert!(stall.paused());

        // A stitch resets the run.
        let stitched = ScrollReport {
            direction: Some((false, 10, 5)),
            changed: 0.3,
            ..ScrollReport::default()
        };
        assert_eq!(stall.observe(&stitched), StallPhase::Progress);
        assert_eq!(stall.idle_ticks(), 0);

        // A still page with no rejected candidate is a plain pause, not a
        // stall.
        let still = ScrollReport::default();
        let mut phase = StallPhase::Watching;
        for _ in 0..STALL_TICKS {
            phase = stall.observe(&still);
        }
        assert_eq!(phase, StallPhase::Paused);
        assert!(stall.paused());
    }

    #[test]
    fn a_scene_cut_resets_idle_and_never_pauses() {
        // A content jump is not a pause: even after accumulating almost a full
        // stall run, a SceneCut tick resets the counter and keeps full speed.
        let mut stall = StallTracker::new();
        let still = ScrollReport::default();
        for _ in 0..STALL_TICKS - 1 {
            stall.observe(&still);
        }
        assert!(!stall.paused());
        let cut = ScrollReport {
            scene_cut: true,
            ..ScrollReport::default()
        };
        assert_eq!(stall.observe(&cut), StallPhase::SceneCut);
        assert_eq!(stall.idle_ticks(), 0);
        assert!(!stall.paused(), "a scene cut must not decimate polling");
    }
}
