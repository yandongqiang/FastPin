//! Annotation document, history, and pointer FSM.
//! Ported from C# EditorHistory / OverlayAnnotationController.

use crate::geom::{Point, Rect};

pub const DEFAULT_STROKE_WIDTH: f64 = 4.0;
pub const DEFAULT_MOSAIC_BLOCK: i32 = 16;
/// Physical px; the overlay draft and the export raster both use it.
pub const TEXT_FONT_SIZE: f64 = 20.0;
/// Radius of a badge (number bubble) in image px; mirrors FastPin's 11 px disc.
pub const BADGE_RADIUS: f64 = 12.0;
/// Font size of the badge numeral in image px.
pub const BADGE_FONT_SIZE: f64 = 14.0;
/// Default corner radius of framed text / rectangular bubble bodies, in image px.
pub const DEFAULT_CORNER_RADIUS: f64 = 8.0;

/// Numeral size for a bubble of `radius`, so the digit grows with the disc.
pub fn badge_font_size(radius: f64) -> f64 {
    BADGE_FONT_SIZE * (radius.max(1.0) / BADGE_RADIUS)
}
const MIN_KEEP: f64 = 2.0;

/// Default spotlight size, in image px.
pub const SPOTLIGHT_SIZE: f64 = 96.0;

/// Whether a spotlight cutout is a rectangle or an ellipse. A circle is just
/// an ellipse whose width equals its height.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SpotlightKind {
    #[default]
    Ellipse,
    Rect,
    Circle,
}
/// Opacity of the dim layer in percent. Snow Shot's spotlight defaults to 64%;
/// the dim is a fixed property of the tool, never the pen opacity, so a red
/// pen can never paint a red "spotlight".
pub const SPOTLIGHT_DIM_ALPHA: u8 = 64;

/// ARGB of the dim layer: black at `SPOTLIGHT_DIM_ALPHA`.
pub fn spotlight_dim_argb() -> u32 {
    alpha_channel(SPOTLIGHT_DIM_ALPHA) << 24
}
/// Highlighter strokes are fat by default so they read as marker ink even
/// when the user left the width slider at the pen's hairline default.
pub const HIGHLIGHTER_MIN_WIDTH: f64 = 14.0;
/// Highlighter opacity ceiling, in percent: marker ink never hides the text
/// it flies over.
pub const HIGHLIGHTER_ALPHA_MAX: u8 = 50;

/// Percent opacity (0..=100) to the ARGB alpha byte.
fn alpha_channel(percent: u8) -> u32 {
    (percent.min(100) as u32 * 255 / 100) & 0xFF
}

/// Line style of a stroke: solid, dashed, or the revision cloud (云线).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineStyle {
    #[default]
    Solid,
    Dashed,
    Cloud,
}

impl LineStyle {
    pub const ALL: [Self; 3] = [Self::Solid, Self::Dashed, Self::Cloud];

    pub fn id(self) -> &'static str {
        match self {
            Self::Solid => super::toolbar::LINE_SOLID,
            Self::Dashed => super::toolbar::LINE_DASHED,
            Self::Cloud => super::toolbar::LINE_CLOUD,
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            super::toolbar::LINE_SOLID => Self::Solid,
            super::toolbar::LINE_DASHED => Self::Dashed,
            super::toolbar::LINE_CLOUD => Self::Cloud,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Solid => "实线",
            Self::Dashed => "虚线",
            Self::Cloud => "云线",
        }
    }
}

/// Which ends of an arrow carry a head.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArrowEnds {
    Start,
    #[default]
    End,
    Both,
    Neither,
}

impl ArrowEnds {
    pub const ALL: [Self; 4] = [Self::Start, Self::End, Self::Both, Self::Neither];

    pub fn id(self) -> &'static str {
        match self {
            Self::Start => super::toolbar::PROP_ARROW_START,
            Self::End => super::toolbar::PROP_ARROW_END,
            Self::Both => super::toolbar::PROP_ARROW_BOTH,
            Self::Neither => super::toolbar::PROP_ARROW_NONE,
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            super::toolbar::PROP_ARROW_START => Self::Start,
            super::toolbar::PROP_ARROW_END => Self::End,
            super::toolbar::PROP_ARROW_BOTH => Self::Both,
            super::toolbar::PROP_ARROW_NONE => Self::Neither,
            _ => return None,
        })
    }

    pub fn has_start(self) -> bool {
        matches!(self, Self::Start | Self::Both)
    }

    pub fn has_end(self) -> bool {
        matches!(self, Self::End | Self::Both)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "起点箭头",
            Self::End => "终点箭头",
            Self::Both => "两端箭头",
            Self::Neither => "无箭头",
        }
    }
}

/// Arrow head shape. `Filled` is the existing QQ-style solid wedge; `Open`
/// is an open V; `Bar` is a perpendicular T stroke.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArrowHead {
    #[default]
    Filled,
    Open,
    Bar,
}

impl ArrowHead {
    pub const ALL: [Self; 3] = [Self::Filled, Self::Open, Self::Bar];

    pub fn id(self) -> &'static str {
        match self {
            Self::Filled => super::toolbar::PROP_HEAD_FILLED,
            Self::Open => super::toolbar::PROP_HEAD_OPEN,
            Self::Bar => super::toolbar::PROP_HEAD_BAR,
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            super::toolbar::PROP_HEAD_FILLED => Self::Filled,
            super::toolbar::PROP_HEAD_OPEN => Self::Open,
            super::toolbar::PROP_HEAD_BAR => Self::Bar,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Filled => "实心箭头",
            Self::Open => "开口箭头",
            Self::Bar => "线条箭头",
        }
    }
}

/// Bubble appearance of the number tool: a filled disc, a ring, or a square.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BadgeStyle {
    #[default]
    Filled,
    Hollow,
    Square,
}

impl BadgeStyle {
    pub const ALL: [Self; 3] = [Self::Filled, Self::Hollow, Self::Square];

    pub fn id(self) -> &'static str {
        match self {
            Self::Filled => super::toolbar::PROP_BADGE_FILLED,
            Self::Hollow => super::toolbar::PROP_BADGE_HOLLOW,
            Self::Square => super::toolbar::PROP_BADGE_SQUARE,
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            super::toolbar::PROP_BADGE_FILLED => Self::Filled,
            super::toolbar::PROP_BADGE_HOLLOW => Self::Hollow,
            super::toolbar::PROP_BADGE_SQUARE => Self::Square,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Filled => "实心圆",
            Self::Hollow => "空心圆",
            Self::Square => "方形",
        }
    }
}

/// 文字标注的主体形状，复用元素的 `stroke` / `stroke_width` / `line_style` /
/// `stroke_enabled` / `fill`，与图形工具的样式保持一致。
///
/// 「是不是气泡」不由这里决定，而由 `Shape::Text::tail` 是否为 `Some` 决定
/// （见 `text_is_bubble`）：
/// - 文字工具：`None` / `Rect` / `Ellipse` / `Diamond`，`tail` 恒为 `None`；
/// - 气泡工具：`Rect` / `Ellipse` / `Diamond` / `ThoughtBubble`，`tail` 恒为
///   `Some`。`ThoughtBubble`（云朵主体）配圆点尾巴，其余主体配三角尾巴。
///
/// 以前还有一个 `SpeechBubble` 变体，和「`Rect` + 尾巴」是同一种东西的两种
/// 存法，判断逻辑因此散落各处；现已删除，矩形对话气泡只有一种表示。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TextFrame {
    #[default]
    None,
    Rect,
    Ellipse,
    Diamond,
    /// 云朵主体；只出现在气泡上，配小圆点尾巴。
    ThoughtBubble,
}

impl TextFrame {
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::Rect,
        Self::Ellipse,
        Self::Diamond,
        Self::ThoughtBubble,
    ];
    /// 文字工具样式条上的边框选项。
    pub const TEXT: [Self; 4] = [Self::None, Self::Rect, Self::Ellipse, Self::Diamond];
    /// 气泡工具样式条上的主体选项。
    pub const BUBBLE: [Self; 4] = [
        Self::Rect,
        Self::Ellipse,
        Self::Diamond,
        Self::ThoughtBubble,
    ];

    /// 文字工具可用的边框。
    pub fn is_text_frame(self) -> bool {
        Self::TEXT.contains(&self)
    }

    /// 气泡工具可用的主体。
    pub fn is_bubble_body(self) -> bool {
        Self::BUBBLE.contains(&self)
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::None => super::toolbar::PROP_TEXT_NONE,
            Self::Rect => super::toolbar::PROP_TEXT_RECT,
            Self::Ellipse => super::toolbar::PROP_TEXT_ELLIPSE,
            Self::Diamond => super::toolbar::PROP_TEXT_DIAMOND,
            Self::ThoughtBubble => super::toolbar::PROP_TEXT_THOUGHT,
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            super::toolbar::PROP_TEXT_NONE => Self::None,
            super::toolbar::PROP_TEXT_RECT => Self::Rect,
            super::toolbar::PROP_TEXT_ELLIPSE => Self::Ellipse,
            super::toolbar::PROP_TEXT_DIAMOND => Self::Diamond,
            super::toolbar::PROP_TEXT_THOUGHT => Self::ThoughtBubble,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "无边框",
            Self::Rect => "矩形边框",
            Self::Ellipse => "椭圆边框",
            Self::Diamond => "菱形边框",
            Self::ThoughtBubble => "云朵气泡",
        }
    }
}

/// 文字元素是不是气泡：带尾巴且有主体。`frame == None` 却带尾巴的数据不该
/// 出现；万一出现也按纯文字处理，不画尾巴、不露手柄。
pub fn text_is_bubble(frame: TextFrame, tail: Option<&BubbleTail>) -> bool {
    tail.is_some() && frame != TextFrame::None
}

/// 文字的实际绘制颜色。带框且开了填充时，填充色和描边色是同一个颜色
/// （`Session::fill_argb`），直接用描边色画字会和底色融在一起看不见；
/// 这时按填充亮度取黑或白，透明度沿用描边色。
pub fn text_argb(stroke: u32, frame: TextFrame, fill: Option<u32>) -> u32 {
    let Some(fill) = fill.filter(|_| frame != TextFrame::None) else {
        return stroke;
    };
    let r = ((fill >> 16) & 0xFF) as f64;
    let g = ((fill >> 8) & 0xFF) as f64;
    let b = (fill & 0xFF) as f64;
    let luma = 0.299 * r + 0.587 * g + 0.114 * b;
    let rgb = if luma > 150.0 { 0x00_0000 } else { 0xFF_FFFF };
    (stroke & 0xFF00_0000) | rgb
}

/// 某个文字元素当前应该用的文字颜色。
pub fn element_text_argb(el: &Element) -> u32 {
    match &el.shape {
        Shape::Text { frame, .. } => text_argb(el.stroke, *frame, el.fill),
        _ => el.stroke,
    }
}

/// 气泡尾巴：`tip` 是指向目标的尖端；`base1` / `base2` 是主体上两个基部。
/// 对话气泡画三角尾巴；思考气泡在尖端前画小圆点轨迹。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BubbleTail {
    pub tip: Point,
    pub base1: Point,
    pub base2: Point,
}

impl BubbleTail {
    /// Thin wrapper kept for existing callers/tests: the historical defaults
    /// assume a rectangular body (thought = cloud-body trail).
    pub fn default_for(bounds: Rect, thought: bool) -> Self {
        let frame = if thought {
            TextFrame::ThoughtBubble
        } else {
            TextFrame::Rect
        };
        Self::default_for_frame(bounds, frame)
    }

    /// Frame-aware defaults: the two bases must sit ON the chosen body
    /// outline, otherwise a tail on an ellipse/diamond/cloud body floats in
    /// empty space with a visible gap. The tip offset is unchanged.
    pub fn default_for_frame(bounds: Rect, frame: TextFrame) -> Self {
        let thought = frame == TextFrame::ThoughtBubble;
        let tip = Point {
            x: bounds.x + bounds.width * 0.28,
            y: bounds.y + bounds.height + if thought { 26.0 } else { 20.0 },
        };
        let y = bounds.y + bounds.height * if thought { 0.92 } else { 0.95 };
        let cx = bounds.x + bounds.width * 0.5;
        let cy = bounds.y + bounds.height * 0.5;
        let rx = (bounds.width * 0.5).max(1.0);
        let ry = (bounds.height * 0.5).max(1.0);
        let (base1, base2) = match frame {
            // 矩形/对话气泡：维持原来的 x=0.20W / 0.36W，中点正对尖端。
            TextFrame::Rect | TextFrame::None => (
                Point {
                    x: bounds.x + bounds.width * 0.20,
                    y,
                },
                Point {
                    x: bounds.x + bounds.width * 0.36,
                    y,
                },
            ),
            // 椭圆：在 y 处解椭圆方程求横向半宽。
            TextFrame::Ellipse => {
                let t = ((y - cy) / ry).clamp(-1.0, 1.0);
                let half = rx * (1.0 - t * t).sqrt();
                (Point { x: cx - half, y }, Point { x: cx + half, y })
            }
            // 菱形：边界到中心的距离随纵向偏移线性收缩。
            TextFrame::Diamond => {
                let half = rx * (1.0 - ((y - cy).abs() / ry).min(1.0));
                (Point { x: cx - half, y }, Point { x: cx + half, y })
            }
            // 云朵：在略放宽的椭圆上求半宽，再收紧一点避开波浪起伏，
            // 让两个圆点基部仍落在云朵内；圆点轨迹语义不变。
            TextFrame::ThoughtBubble => {
                let t = ((y - cy) / (ry * 1.05)).clamp(-1.0, 1.0);
                let half = (rx * 1.05 * (1.0 - t * t).sqrt()).min(rx * 0.52);
                (Point { x: cx - half, y }, Point { x: cx + half, y })
            }
        };
        Self { tip, base1, base2 }
    }

    fn move_by(&mut self, dx: f64, dy: f64) {
        for p in [&mut self.tip, &mut self.base1, &mut self.base2] {
            p.x += dx;
            p.y += dy;
        }
    }

    fn scaled(&mut self, k: f64) {
        for p in [&mut self.tip, &mut self.base1, &mut self.base2] {
            p.x *= k;
            p.y *= k;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Rect,
    Ellipse,
    Arrow {
        start: Point,
        end: Point,
        head: f64,
    },
    PolylineArrow {
        points: Vec<Point>,
        head: f64,
    },
    CurveArrow {
        points: Vec<Point>,
        head: f64,
    },
    Pen {
        points: Vec<Point>,
    },
    /// A two-point straight line with no head. Kept separate from `Arrow` so
    /// the head geometry can never bleed into it.
    Line {
        start: Point,
        end: Point,
    },
    /// A clear cutout carved out of a whole-image dim layer (a spotlight). The
    /// dim is global, so the element only stores the cutout geometry; the pen
    /// colour has no say in it. `composite::spotlight_dim_mask` rasterizes the
    /// dim layer for both the preview and the export.
    Spotlight {
        center: Point,
        size: gpui::Size<f32>,
        kind: SpotlightKind,
    },
    Mosaic {
        points: Vec<Point>,
        block_size: i32,
    },
    Text {
        text: String,
        font_size: f64,
        /// 文字框边框：纯文字 / 矩形 / 椭圆 / 菱形 / 对话 / 思考。样式见 `Element` 字段。
        frame: TextFrame,
        /// 气泡尾巴；带尾巴的矩形/椭圆/菱形气泡形状也走这里，其他边框为 None。
        tail: Option<BubbleTail>,
        /// 矩形/对话气泡主体的圆角半径，image px；0 为直角。
        corner_radius: f64,
        /// 文字轮廓宽度，image px；0 表示不画轮廓。
        outline_width: f64,
        /// 文字轮廓颜色，ARGB。
        outline_color: u32,
    },
    /// Number bubble at `bounds`'s centre carrying `number`. `radius` is the
    /// outer size in image px (older files defaulted to `BADGE_RADIUS`), and
    /// `style` picks the disc/ring/square look. Placed by a single click;
    /// never has a path, so `has_path` is false.
    Badge {
        number: u32,
        style: BadgeStyle,
        radius: f64,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    pub id: u64,
    pub bounds: Rect,
    /// Full ARGB: the high byte is the opacity chosen on the properties row.
    pub stroke: u32,
    pub stroke_width: f64,
    pub line_style: LineStyle,
    pub shape: Shape,
    /// Closed shapes and arrows can hide their outline / shaft entirely.
    pub stroke_enabled: bool,
    /// Interior fill for rect / ellipse, in ARGB. `None` leaves it hollow.
    pub fill: Option<u32>,
    /// Which ends of an arrow carry a head.
    pub arrow_ends: ArrowEnds,
    /// Shape of the arrow head.
    pub arrow_head: ArrowHead,
}

impl Element {
    fn move_by(&mut self, dx: f64, dy: f64) {
        self.bounds.x += dx;
        self.bounds.y += dy;
        match &mut self.shape {
            Shape::Arrow { start, end, .. } | Shape::Line { start, end } => {
                start.x += dx;
                start.y += dy;
                end.x += dx;
                end.y += dy;
            }
            Shape::Pen { points }
            | Shape::Mosaic { points, .. }
            | Shape::PolylineArrow { points, .. }
            | Shape::CurveArrow { points, .. } => {
                for p in points {
                    p.x += dx;
                    p.y += dy;
                }
            }
            // The cutout must travel with the shape; otherwise dragging a
            // spotlight would leave its clear hole behind at the old spot.
            Shape::Spotlight { center, .. } => {
                center.x += dx;
                center.y += dy;
            }
            // 气泡尾巴随主体一起移动。
            Shape::Text { tail: Some(t), .. } => t.move_by(dx, dy),
            _ => {}
        }
    }

    /// The element mapped from one pixel space to another by a uniform
    /// scale about the origin: geometry, stroke width, mosaic block and font
    /// size all follow, so a mark drawn over a zoomed pin lands on the
    /// native pixels at the same relative size.
    pub fn scaled(&self, k: f64) -> Element {
        let mut el = self.clone();
        el.bounds = Rect::new(
            self.bounds.x * k,
            self.bounds.y * k,
            self.bounds.width * k,
            self.bounds.height * k,
        );
        el.stroke_width = self.stroke_width * k;
        match &mut el.shape {
            Shape::Arrow { start, end, head } => {
                *start = Point {
                    x: start.x * k,
                    y: start.y * k,
                };
                *end = Point {
                    x: end.x * k,
                    y: end.y * k,
                };
                *head *= k;
            }
            Shape::Line { start, end } => {
                *start = Point {
                    x: start.x * k,
                    y: start.y * k,
                };
                *end = Point {
                    x: end.x * k,
                    y: end.y * k,
                };
            }
            Shape::Pen { points } => {
                for p in points {
                    p.x *= k;
                    p.y *= k;
                }
            }
            Shape::PolylineArrow { points, head } | Shape::CurveArrow { points, head } => {
                for p in points {
                    p.x *= k;
                    p.y *= k;
                }
                *head *= k;
            }
            Shape::Mosaic { points, block_size } => {
                for p in points {
                    p.x *= k;
                    p.y *= k;
                }
                *block_size = ((*block_size as f64 * k).round() as i32).max(2);
            }
            Shape::Spotlight { center, size, .. } => {
                *center = Point {
                    x: center.x * k,
                    y: center.y * k,
                };
                *size = gpui::Size {
                    width: size.width * k as f32,
                    height: size.height * k as f32,
                };
            }
            Shape::Text {
                font_size,
                tail,
                corner_radius,
                outline_width,
                ..
            } => {
                *font_size *= k;
                *corner_radius *= k;
                *outline_width *= k;
                if let Some(t) = tail {
                    t.scaled(k);
                }
            }
            Shape::Badge { radius, .. } => *radius *= k,
            Shape::Rect | Shape::Ellipse => {}
        }
        el
    }

    /// Freehand shapes are worth keeping even when the drag never moved.
    fn has_path(&self) -> bool {
        matches!(
            self.shape,
            Shape::Pen { .. }
                | Shape::Mosaic { .. }
                | Shape::PolylineArrow { .. }
                | Shape::CurveArrow { .. }
        )
    }

    pub fn hit_test(&self, p: Point) -> bool {
        match &self.shape {
            Shape::Arrow { start, end, .. } => {
                dist_to_segment(p, *start, *end) <= self.stroke_width.max(4.0)
            }
            Shape::Line { start, end } => {
                dist_to_segment(p, *start, *end) <= self.stroke_width.max(6.0)
            }
            // A spotlight is grabbed anywhere on its disc, like a shape body.
            Shape::Spotlight { .. } => self.bounds.contains(p),
            Shape::Pen { points }
            | Shape::PolylineArrow { points, .. }
            | Shape::CurveArrow { points, .. } => hit_path(p, points, self.stroke_width.max(4.0)),
            Shape::Mosaic { points, block_size } => {
                hit_path(p, points, mosaic_brush_radius(*block_size))
            }
            Shape::Text { frame, tail, .. } => {
                // 陈旧数据可能同时带着 tail 和 frame=None；预览不画尾巴，
                // 命中检测也不能把看不见的手柄暴露出来。
                self.bounds.contains(p)
                    || (text_is_bubble(*frame, tail.as_ref())
                        && tail.is_some_and(|t| tail_hit(t, p, 8.0)))
            }
            _ => self.bounds.contains(p),
        }
    }
}

/// 尾巴控制点命中容差；返回 `None` 表示不在任何尾巴控制点上。
pub fn tail_drag_at(el: &Element, p: Point, tol: f64) -> Option<BubbleDrag> {
    // 只要元素带着尾巴（Rect / Ellipse / Diamond / 对话 / 思考气泡都可能），
    // 三个控制点就都可拖；但 frame=None 的陈旧数据不该露出隐形手柄。
    let Shape::Text {
        frame,
        tail: Some(t),
        ..
    } = &el.shape
    else {
        return None;
    };
    if !text_is_bubble(*frame, Some(t)) {
        return None;
    }
    if (p.x - t.tip.x).hypot(p.y - t.tip.y) <= tol {
        return Some(BubbleDrag {
            id: el.id,
            kind: BubbleDragKind::TailTip,
            original: *t,
        });
    }
    if (p.x - t.base1.x).hypot(p.y - t.base1.y) <= tol {
        return Some(BubbleDrag {
            id: el.id,
            kind: BubbleDragKind::TailBase1,
            original: *t,
        });
    }
    if (p.x - t.base2.x).hypot(p.y - t.base2.y) <= tol {
        return Some(BubbleDrag {
            id: el.id,
            kind: BubbleDragKind::TailBase2,
            original: *t,
        });
    }
    None
}

fn tail_hit(t: BubbleTail, p: Point, tol: f64) -> bool {
    (p.x - t.tip.x).hypot(p.y - t.tip.y) <= tol
        || (p.x - t.base1.x).hypot(p.y - t.base1.y) <= tol
        || (p.x - t.base2.x).hypot(p.y - t.base2.y) <= tol
}

fn hit_path(p: Point, points: &[Point], tolerance: f64) -> bool {
    match points.len() {
        0 => false,
        1 => dist_to_segment(p, points[0], points[0]) <= tolerance,
        _ => points
            .windows(2)
            .any(|w| dist_to_segment(p, w[0], w[1]) <= tolerance),
    }
}

pub(super) fn dist_to_segment(p: Point, a: Point, b: Point) -> f64 {
    let vx = b.x - a.x;
    let vy = b.y - a.y;
    let len2 = vx * vx + vy * vy;
    if len2 <= f64::EPSILON {
        let dx = p.x - a.x;
        let dy = p.y - a.y;
        return (dx * dx + dy * dy).sqrt();
    }
    let t = ((p.x - a.x) * vx + (p.y - a.y) * vy) / len2;
    let t = t.clamp(0.0, 1.0);
    let qx = a.x + t * vx;
    let qy = a.y + t * vy;
    let ex = p.x - qx;
    let ey = p.y - qy;
    (ex * ex + ey * ey).sqrt()
}

#[derive(Clone, Debug)]
enum Command {
    Add(Element),
    Clear {
        snapshot: Vec<Element>,
    },
    Move {
        id: u64,
        dx: f64,
        dy: f64,
    },
    /// Eraser: removes one element; undo puts it back at its position.
    Remove {
        id: u64,
        el: Element,
    },
    /// 气泡尾巴拖动：撤销/重做恢复前后两帧。
    Tail {
        id: u64,
        before: BubbleTail,
        after: BubbleTail,
    },
}

#[derive(Debug)]
pub struct History {
    undo: Vec<Command>,
    redo: Vec<Command>,
    max_depth: usize,
}

impl History {
    pub fn new(max_depth: usize) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            max_depth: max_depth.max(1),
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn execute(&mut self, doc: &mut Vec<Element>, cmd: Command) {
        apply(doc, &cmd, false);
        self.undo.push(cmd);
        if self.undo.len() > self.max_depth {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn undo(&mut self, doc: &mut Vec<Element>) -> bool {
        let Some(cmd) = self.undo.pop() else {
            return false;
        };
        apply(doc, &cmd, true);
        self.redo.push(cmd);
        true
    }

    pub fn redo(&mut self, doc: &mut Vec<Element>) -> bool {
        let Some(cmd) = self.redo.pop() else {
            return false;
        };
        apply(doc, &cmd, false);
        self.undo.push(cmd);
        true
    }
}

fn apply(doc: &mut Vec<Element>, cmd: &Command, undo: bool) {
    match cmd {
        Command::Add(el) => {
            if undo {
                doc.retain(|e| e.id != el.id);
            } else if !doc.iter().any(|e| e.id == el.id) {
                doc.push(el.clone());
            }
        }
        Command::Clear { snapshot } => {
            if undo {
                *doc = snapshot.clone();
            } else {
                doc.clear();
            }
        }
        Command::Move { id, dx, dy } => {
            let (dx, dy) = if undo { (-dx, -dy) } else { (*dx, *dy) };
            if let Some(el) = doc.iter_mut().find(|e| e.id == *id) {
                el.move_by(dx, dy);
            }
        }
        Command::Remove { id, el } => {
            if undo {
                if !doc.iter().any(|e| e.id == *id) {
                    doc.push(el.clone());
                }
            } else {
                doc.retain(|e| e.id != *id);
            }
        }
        Command::Tail { id, before, after } => {
            let target = if undo { before } else { after };
            if let Some(el) = doc.iter_mut().find(|e| e.id == *id) {
                if let Shape::Text { tail: Some(t), .. } = &mut el.shape {
                    *t = *target;
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Rect,
    Ellipse,
    Arrow,
    PolylineArrow,
    CurveArrow,
    Line,
    Pen,
    Highlighter,
    Spotlight,
    Mosaic,
    Eraser,
    Text,
    /// 对话气泡：拖出主体，松开后输入文字；尾巴可拖。
    SpeechBubble,
    Number,
}

impl Tool {
    pub fn id(self) -> &'static str {
        match self {
            Tool::Select => super::toolbar::SELECT,
            Tool::Rect => super::toolbar::RECT,
            Tool::Ellipse => super::toolbar::ELLIPSE,
            Tool::Arrow => super::toolbar::ARROW,
            Tool::PolylineArrow => super::toolbar::POLYLINE_ARROW,
            Tool::CurveArrow => super::toolbar::CURVE_ARROW,
            Tool::Line => super::toolbar::LINE,
            Tool::Pen => super::toolbar::PEN,
            Tool::Highlighter => super::toolbar::HIGHLIGHTER,
            Tool::Spotlight => super::toolbar::SPOTLIGHT,
            Tool::Mosaic => super::toolbar::MOSAIC,
            Tool::Eraser => super::toolbar::ERASER,
            Tool::Text => super::toolbar::TEXT,
            Tool::SpeechBubble => super::toolbar::SPEECH_BUBBLE,
            Tool::Number => super::toolbar::NUMBER,
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            super::toolbar::SELECT => Tool::Select,
            super::toolbar::RECT => Tool::Rect,
            super::toolbar::ELLIPSE => Tool::Ellipse,
            super::toolbar::ARROW => Tool::Arrow,
            super::toolbar::POLYLINE_ARROW => Tool::PolylineArrow,
            super::toolbar::CURVE_ARROW => Tool::CurveArrow,
            super::toolbar::LINE => Tool::Line,
            super::toolbar::PEN => Tool::Pen,
            super::toolbar::HIGHLIGHTER => Tool::Highlighter,
            super::toolbar::SPOTLIGHT => Tool::Spotlight,
            super::toolbar::MOSAIC => Tool::Mosaic,
            super::toolbar::ERASER => Tool::Eraser,
            super::toolbar::TEXT => Tool::Text,
            super::toolbar::SPEECH_BUBBLE => Tool::SpeechBubble,
            super::toolbar::NUMBER => Tool::Number,
            _ => return None,
        })
    }

    /// Closed shapes are the only tools whose outline honours the line style
    /// and whose picker exposes the line-style buttons.
    pub fn is_shape(self) -> bool {
        matches!(self, Tool::Rect | Tool::Ellipse)
    }

    /// The three arrow variants; they share one properties row and are picked
    /// inline there.
    pub fn is_arrow(self) -> bool {
        matches!(self, Tool::Arrow | Tool::PolylineArrow | Tool::CurveArrow)
    }

    /// Tools that drag out a draft on press-move-release and commit on release
    /// via the shared tiny-discard check. The eraser deletes on click instead.
    pub fn is_drawing(self) -> bool {
        !matches!(self, Tool::Select | Tool::Eraser | Tool::Text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PressKind {
    Capture,
    /// 在点击处新建一段文字。
    RequestText,
    /// 刚拖出的气泡：宿主打开一个以该元素为目标的输入框，提交时写回
    /// 这个元素。目标 id 跟着输入框（`TextDraft::target`）走，输入框被
    /// Esc / 右键 / 撤销丢掉时目标也一起丢掉，不会残留到下一段文字。
    EditText(u64),
}

/// 选中状态下拖动的气泡尾巴控制点。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BubbleDragKind {
    TailTip,
    TailBase1,
    TailBase2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BubbleDrag {
    pub id: u64,
    pub kind: BubbleDragKind,
    /// 拖动开始时的尾巴，用于撤销/重做。
    pub original: BubbleTail,
}

#[derive(Debug)]
pub struct Session {
    pub elements: Vec<Element>,
    pub history: History,
    pub tool: Tool,
    pub draft: Option<Element>,
    pub selected_id: Option<u64>,
    next_id: u64,
    press: Point,
    dragging: bool,
    move_dx: f64,
    move_dy: f64,
    /// 当前正在拖动的气泡尾巴控制点（与整体移动互斥）。
    pub bubble_drag: Option<BubbleDrag>,
    /// Defaults for new elements, snapshotted from settings when the session
    /// starts so a mid-capture settings edit cannot change the tool under the
    /// user's hand.
    /// The colour popup writes this mid-session; the settings value only seeds it.
    pub stroke: u32,
    /// Line style applied to newly created elements.
    pub line_style: LineStyle,
    /// Whether the shape picker (rect / ellipse) is expanded.
    pub shape_open: bool,
    /// Outline / shaft on or off for new shapes and arrows.
    pub stroke_enabled: bool,
    /// Fill the interior of new rect / ellipse elements and framed text.
    pub fill_enabled: bool,
    /// Stroke opacity in percent (0..=100); applies to outline and fill.
    pub alpha: u8,
    /// Arrow head placement for new arrows.
    pub arrow_ends: ArrowEnds,
    /// Arrow head style for new arrows.
    pub arrow_head: ArrowHead,
    pub stroke_width: f64,
    /// Bubble style for new numbers.
    pub badge_style: BadgeStyle,
    /// Bubble radius for new numbers, in image px.
    pub badge_size: f64,
    /// Corner radius for new framed text / rectangular bubbles, in image px.
    pub corner_radius: f64,
    /// 文字轮廓宽度，image px；0 为无轮廓（默认，行为不变）。
    pub text_outline_width: f64,
    /// 文字轮廓颜色，ARGB；默认不透明黑。
    pub text_outline_color: u32,
    /// 文字标注的边框形态，见 `TextFrame`。
    pub text_frame: TextFrame,
    /// 气泡工具的主体形态：新建气泡用这个，与 `text_frame` 互不影响；
    /// 改主体只影响之后新建的气泡，已有气泡的形状不变。
    pub bubble_body: TextFrame,
    mosaic_block: i32,
    /// Rect or Ellipse cutout for newly drawn spotlights.
    pub spotlight_kind: SpotlightKind,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    pub fn new() -> Self {
        let ann = crate::config::get().screenshot.annotation;
        Self {
            elements: Vec::new(),
            history: History::new(80),
            tool: Tool::Select,
            draft: None,
            selected_id: None,
            next_id: 1,
            press: Point { x: 0.0, y: 0.0 },
            dragging: false,
            move_dx: 0.0,
            move_dy: 0.0,
            bubble_drag: None,
            stroke: ann.stroke_argb(),
            line_style: LineStyle::Solid,
            shape_open: false,
            stroke_enabled: true,
            fill_enabled: false,
            alpha: 100,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
            stroke_width: ann.clamped_stroke_width(),
            badge_style: BadgeStyle::Filled,
            badge_size: BADGE_RADIUS,
            corner_radius: DEFAULT_CORNER_RADIUS,
            text_outline_width: 0.0,
            text_outline_color: 0xFF00_0000,
            text_frame: TextFrame::None,
            bubble_body: TextFrame::Rect,
            mosaic_block: ann.clamped_mosaic_block(),
            spotlight_kind: SpotlightKind::default(),
        }
    }

    /// The stroke colour elements are created with: the palette RGB plus the
    /// opacity chosen on the properties row.
    pub fn stroke_argb(&self) -> u32 {
        (alpha_channel(self.alpha) << 24) | (self.stroke & 0x00FF_FFFF)
    }

    /// Interior fill colour for new shapes: the stroke colour, so lowering the
    /// opacity tints the fill as well. `None` when the fill toggle is off.
    pub fn fill_argb(&self) -> Option<u32> {
        self.fill_enabled.then(|| self.stroke_argb())
    }

    /// Set opacity from a percentage, rounding and clamping.
    pub fn set_alpha(&mut self, percent: f64) {
        self.alpha = percent.round().clamp(0.0, 100.0) as u8;
    }

    /// Set the default stroke width, clamped to the slider's range.
    pub fn set_stroke_width(&mut self, width: f64) {
        self.stroke_width = width.clamp(super::toolbar::STROKE_MIN, super::toolbar::STROKE_MAX);
    }

    /// Set the badge radius, clamped to the popup slider's range.
    pub fn set_badge_size(&mut self, radius: f64) {
        self.badge_size = radius.clamp(
            super::toolbar::BADGE_MIN_RADIUS,
            super::toolbar::BADGE_MAX_RADIUS,
        );
    }

    /// Set the corner radius, clamped to the properties slider's range.
    pub fn set_corner_radius(&mut self, radius: f64) {
        self.corner_radius = radius.clamp(super::toolbar::CORNER_MIN, super::toolbar::CORNER_MAX);
    }

    /// Set the glyph outline width, clamped to the properties slider's range.
    pub fn set_text_outline_width(&mut self, width: f64) {
        self.text_outline_width = width.clamp(
            super::toolbar::TEXT_OUTLINE_MIN,
            super::toolbar::TEXT_OUTLINE_MAX,
        );
    }

    /// Set the glyph outline colour; the alpha byte is respected on export.
    pub fn set_text_outline_color(&mut self, argb: u32) {
        self.text_outline_color = argb;
    }

    pub fn visible(&self) -> impl Iterator<Item = &Element> {
        self.elements.iter().chain(self.draft.as_ref())
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn pointer_pressed(&mut self, pt: Point) -> PressKind {
        self.press = pt;
        self.dragging = true;
        self.move_dx = 0.0;
        self.move_dy = 0.0;
        if self.tool == Tool::Select {
            // 气泡尾巴控制点优先于整体移动；与 `Command::Move` 互斥。
            if let Some(drag) = self
                .elements
                .iter()
                .rev()
                .find_map(|e| tail_drag_at(e, pt, 8.0))
            {
                self.selected_id = Some(drag.id);
                self.bubble_drag = Some(drag);
                self.dragging = true;
                crate::perf::log_diag(&format!("pointer_pressed bubble tail {:?}", drag.kind));
                return PressKind::Capture;
            }
            self.bubble_drag = None;
            self.selected_id = self
                .elements
                .iter()
                .rev()
                .find(|e| e.hit_test(pt))
                .map(|e| e.id);
            crate::perf::log_diag(&format!(
                "pointer_pressed tool=Select selected={:?} (no draft)",
                self.selected_id
            ));
            return PressKind::Capture;
        }
        if self.tool == Tool::Text {
            self.dragging = false;
            crate::perf::log_diag("pointer_pressed tool=Text (requests text field, no draft)");
            return PressKind::RequestText;
        }
        if self.tool == Tool::Eraser {
            self.dragging = false;
            // Remove the topmost element under the pointer, matching the
            // select tool's hit order. No hit is a no-op click.
            if let Some((id, el)) = self
                .elements
                .iter()
                .rev()
                .find(|e| e.hit_test(pt))
                .map(|e| (e.id, e.clone()))
            {
                crate::perf::log_diag(&format!("erase element id={id}"));
                self.selected_id = None;
                self.history
                    .execute(&mut self.elements, Command::Remove { id, el });
            }
            return PressKind::Capture;
        }
        self.draft = Some(self.create_draft(pt));
        crate::perf::log_diag(&format!(
            "draft created tool={:?} shape={:?} bounds={}x{}",
            self.tool,
            self.draft.as_ref().map(|d| &d.shape),
            self.draft.as_ref().map(|d| d.bounds.width).unwrap_or(0.0),
            self.draft.as_ref().map(|d| d.bounds.height).unwrap_or(0.0),
        ));
        PressKind::Capture
    }

    pub fn pointer_moved(&mut self, pt: Point) {
        if !self.dragging {
            return;
        }
        if self.tool == Tool::Select {
            if let Some(drag) = self.bubble_drag {
                if let Some(el) = self.elements.iter_mut().find(|e| e.id == drag.id) {
                    if let Shape::Text { tail: Some(t), .. } = &mut el.shape {
                        match drag.kind {
                            BubbleDragKind::TailTip => t.tip = pt,
                            BubbleDragKind::TailBase1 => t.base1 = pt,
                            BubbleDragKind::TailBase2 => t.base2 = pt,
                        }
                    }
                }
                return;
            }
            if let Some(id) = self.selected_id {
                let dx = pt.x - self.press.x;
                let dy = pt.y - self.press.y;
                if let Some(el) = self.elements.iter_mut().find(|e| e.id == id) {
                    el.move_by(dx, dy);
                }
                self.move_dx += dx;
                self.move_dy += dy;
                self.press = pt;
            }
            return;
        }
        if let Some(draft) = self.draft.as_mut() {
            update_draft(draft, self.press, pt);
        }
    }

    pub fn pointer_released(&mut self) -> PressKind {
        if !self.dragging {
            crate::perf::log_diag("pointer_released: ignored, not dragging");
            return PressKind::Capture;
        }
        self.dragging = false;
        // 气泡尾巴拖动不进入整体移动撤销，只记录尾巴前后两帧。
        if let Some(drag) = self.bubble_drag.take() {
            let current = self
                .elements
                .iter()
                .find(|e| e.id == drag.id)
                .and_then(|e| match &e.shape {
                    Shape::Text { tail: Some(t), .. } => Some(*t),
                    _ => None,
                });
            if let Some(after) = current {
                if after != drag.original {
                    if let Some(el) = self.elements.iter_mut().find(|e| e.id == drag.id) {
                        if let Shape::Text { tail: Some(t), .. } = &mut el.shape {
                            *t = drag.original;
                        }
                    }
                    self.history.execute(
                        &mut self.elements,
                        Command::Tail {
                            id: drag.id,
                            before: drag.original,
                            after,
                        },
                    );
                }
            }
            return PressKind::Capture;
        }
        if self.tool == Tool::Select {
            if let Some(id) = self.selected_id {
                if self.move_dx != 0.0 || self.move_dy != 0.0 {
                    if let Some(el) = self.elements.iter_mut().find(|e| e.id == id) {
                        el.move_by(-self.move_dx, -self.move_dy);
                    }
                    self.history.execute(
                        &mut self.elements,
                        Command::Move {
                            id,
                            dx: self.move_dx,
                            dy: self.move_dy,
                        },
                    );
                }
            }
        }
        let mut edit_text = None;
        if let Some(mut draft) = self.draft.take() {
            finalize_path_arrow(&mut draft);
            let tiny = draft.bounds.width < MIN_KEEP
                && draft.bounds.height < MIN_KEEP
                && !draft.has_path();
            if !tiny {
                let is_badge = matches!(draft.shape, Shape::Badge { .. });
                let is_bubble =
                    matches!(draft.shape, Shape::Text { .. }) && self.tool == Tool::SpeechBubble;
                let id = draft.id;
                crate::perf::log_diag(&format!(
                    "commit shape={:?} count_after={}",
                    draft.shape,
                    self.elements.len() + 1
                ));
                self.history
                    .execute(&mut self.elements, Command::Add(draft));
                // A freshly dropped badge claims the next number; renumber keeps
                // every badge's number contiguous (1..n) in document order.
                if is_badge {
                    self.renumber_badges();
                }
                // 拖出主体后松开：像 Snow Shot 一样进入文字输入，文字提交给这个元素。
                if is_bubble {
                    edit_text = Some(id);
                }
            } else {
                crate::perf::log_diag(&format!(
                    "discard draft shape={:?}: tiny {}x{}",
                    draft.shape, draft.bounds.width, draft.bounds.height
                ));
            }
        } else {
            crate::perf::log_diag("pointer_released: no draft to commit");
        }
        match edit_text {
            Some(id) => PressKind::EditText(id),
            None => PressKind::Capture,
        }
    }

    /// 把对话气泡创建后的文字输入写入已创建的元素。
    pub fn set_text(&mut self, id: u64, text: &str) {
        let trimmed = text.trim();
        if let Some(el) = self.elements.iter_mut().find(|e| e.id == id) {
            if let Shape::Text { text, .. } = &mut el.shape {
                *text = trimmed.to_string();
            }
        }
    }

    pub fn add_text(&mut self, pt: Point, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let bounds = Rect::new(
            pt.x,
            pt.y,
            (trimmed.chars().count() as f64 * 12.0).max(40.0),
            28.0,
        );
        // 文字工具只建纯文字 / 带框文字，从不带尾巴；气泡只由气泡工具创建。
        let frame = if self.text_frame.is_text_frame() {
            self.text_frame
        } else {
            TextFrame::None
        };
        let tail = None;
        let el = Element {
            id: self.alloc_id(),
            bounds,
            stroke: self.stroke_argb(),
            stroke_width: self.stroke_width,
            line_style: self.line_style,
            stroke_enabled: self.stroke_enabled,
            fill: self.fill_argb(),
            arrow_ends: self.arrow_ends,
            arrow_head: self.arrow_head,
            shape: Shape::Text {
                text: trimmed.to_string(),
                font_size: TEXT_FONT_SIZE,
                frame,
                tail,
                corner_radius: self.corner_radius,
                outline_width: self.text_outline_width,
                outline_color: self.text_outline_color,
            },
        };
        self.history.execute(&mut self.elements, Command::Add(el));
    }

    pub fn undo(&mut self) -> bool {
        self.selected_id = None;
        let did = self.history.undo(&mut self.elements);
        if did {
            self.renumber_badges();
        }
        did
    }

    pub fn redo(&mut self) -> bool {
        self.selected_id = None;
        let did = self.history.redo(&mut self.elements);
        if did {
            self.renumber_badges();
        }
        did
    }

    pub fn clear(&mut self) {
        let snapshot = self.elements.clone();
        self.history
            .execute(&mut self.elements, Command::Clear { snapshot });
        self.selected_id = None;
        self.draft = None;
    }

    pub fn cancel_draft(&mut self) {
        self.draft = None;
        self.dragging = false;
        self.bubble_drag = None;
    }

    /// Next free badge number: badges are numbered 1..n in document order.
    /// A draft badge already in the list counts, so two consecutive clicks never
    /// collide.
    pub fn next_badge_number(&self) -> u32 {
        self.elements
            .iter()
            .filter(|el| matches!(el.shape, Shape::Badge { .. }))
            .count() as u32
            + 1
    }

    /// Close gaps in badge numbering after an undo/redo leaves a hole. Numbers
    /// are reassigned 1..n following `elements` order, so the bubbles always read
    /// 1, 2, 3… with no missing values.
    pub fn renumber_badges(&mut self) {
        let mut next = 1;
        for el in &mut self.elements {
            if let Shape::Badge { number, .. } = &mut el.shape {
                *number = next;
                next += 1;
            }
        }
    }

    fn create_draft(&mut self, pt: Point) -> Element {
        let id = self.alloc_id();
        let bounds = Rect::new(pt.x, pt.y, 1.0, 1.0);
        let shape = match self.tool {
            Tool::Arrow => Shape::Arrow {
                start: pt,
                end: pt,
                head: 12.0,
            },
            Tool::Ellipse => Shape::Ellipse,
            Tool::PolylineArrow => Shape::PolylineArrow {
                points: vec![pt],
                head: 12.0,
            },
            Tool::CurveArrow => Shape::CurveArrow {
                points: vec![pt],
                head: 12.0,
            },
            Tool::Pen | Tool::Highlighter => Shape::Pen { points: vec![pt] },
            Tool::Line => Shape::Line { start: pt, end: pt },
            Tool::Spotlight => Shape::Spotlight {
                center: pt,
                size: gpui::Size::new(SPOTLIGHT_SIZE as f32, SPOTLIGHT_SIZE as f32),
                kind: self.spotlight_kind,
            },
            Tool::Mosaic => Shape::Mosaic {
                points: vec![pt],
                block_size: self.mosaic_block,
            },
            Tool::Number => Shape::Badge {
                number: self.next_badge_number(),
                style: self.badge_style,
                radius: self.badge_size,
            },
            // 对话气泡：拖出主体后，松开会进入文字输入。
            // 主体形态取气泡工具自己的选择（矩形/椭圆/菱形/思考），尾巴类型随主体。
            Tool::SpeechBubble => Shape::Text {
                text: String::new(),
                font_size: TEXT_FONT_SIZE,
                frame: self.bubble_body,
                tail: Some(BubbleTail::default_for_frame(bounds, self.bubble_body)),
                corner_radius: self.corner_radius,
                outline_width: self.text_outline_width,
                outline_color: self.text_outline_color,
            },
            _ => Shape::Rect,
        };
        // The highlighter reuses the pen's rendering path but lays down fat,
        // translucent marker ink: width is floored and opacity capped.
        let (stroke, stroke_width) = if self.tool == Tool::Highlighter {
            let a = self.alpha.min(HIGHLIGHTER_ALPHA_MAX);
            (
                (alpha_channel(a) << 24) | (self.stroke & 0x00FF_FFFF),
                self.stroke_width.max(HIGHLIGHTER_MIN_WIDTH),
            )
        } else {
            (self.stroke_argb(), self.stroke_width)
        };
        // A spotlight is a cutout in the global dim layer, not a filled shape:
        // inheriting the pen colour here is what used to paint a red disc.
        let fill = if self.tool == Tool::Spotlight {
            None
        } else {
            self.fill_argb()
        };
        let mut el = Element {
            id,
            bounds,
            stroke,
            stroke_width,
            line_style: self.line_style,
            shape,
            stroke_enabled: self.stroke_enabled,
            fill,
            arrow_ends: self.arrow_ends,
            arrow_head: self.arrow_head,
        };
        if el.has_path() {
            recalc_path_bounds(&mut el);
        }
        // A badge is a fixed-size disc centred on the press point; keep its
        // bounds (and thus hit-test box) sized so a click with no drag still
        // passes the `tiny` discard check in `pointer_released`.
        if let Shape::Badge { radius, .. } = &el.shape {
            let r = *radius;
            el.bounds = Rect::new(pt.x - r, pt.y - r, r * 2.0, r * 2.0);
        }
        // Same for a spotlight: click (no drag) must still land a cutout.
        if let Shape::Spotlight { center, size, .. } = &el.shape {
            let w = size.width as f64;
            let h = size.height as f64;
            el.bounds = Rect::new(center.x - w * 0.5, center.y - h * 0.5, w, h);
        }
        el
    }
}

fn recalc_path_bounds(el: &mut Element) {
    let (Shape::Pen { points }
    | Shape::Mosaic { points, .. }
    | Shape::PolylineArrow { points, .. }
    | Shape::CurveArrow { points, .. }) = &el.shape
    else {
        return;
    };
    if points.is_empty() {
        el.bounds = Rect::new(0.0, 0.0, 0.0, 0.0);
        return;
    }
    let min_x = points.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
    let min_y = points.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
    let max_x = points.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
    let max_y = points.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max);
    el.bounds = Rect::new(
        min_x,
        min_y,
        (max_x - min_x).max(1.0),
        (max_y - min_y).max(1.0),
    );
}

fn update_draft(draft: &mut Element, start: Point, current: Point) {
    match &mut draft.shape {
        Shape::Arrow { end, .. } | Shape::Line { end, .. } => {
            *end = current;
            draft.bounds = rect_from_points(start, current);
        }
        Shape::Spotlight { center, size, kind } => {
            // Same corner-to-corner gesture as the Rect/Ellipse shapes: the
            // press point is one corner and the cursor is the opposite one, so
            // the cutout actually follows the mouse. The old code pinned the
            // centre at the press point and only grew the size, which left the
            // cursor outside the hole and felt unintuitive.
            let dx = (current.x - start.x).abs().max(1.0);
            let dy = (current.y - start.y).abs().max(1.0);
            let (w, h) = match *kind {
                SpotlightKind::Circle => {
                    let d = dx.max(dy);
                    (d, d)
                }
                SpotlightKind::Ellipse | SpotlightKind::Rect => (dx, dy),
            };
            *center = Point {
                x: (start.x + current.x) * 0.5,
                y: (start.y + current.y) * 0.5,
            };
            *size = gpui::Size::new(w as f32, h as f32);
            draft.bounds = Rect::new(center.x - w * 0.5, center.y - h * 0.5, w, h);
        }
        Shape::Pen { points }
        | Shape::Mosaic { points, .. }
        | Shape::PolylineArrow { points, .. }
        | Shape::CurveArrow { points, .. } => {
            points.push(current);
            recalc_path_bounds(draft);
        }
        Shape::Badge { radius, .. } => {
            // The bubble follows the cursor; its size never changes, so a drag
            // just relocates the bubble rather than stretching it.
            let r = *radius;
            draft.bounds = Rect::new(current.x - r, current.y - r, r * 2.0, r * 2.0);
        }
        _ => {
            draft.bounds = rect_from_points(start, current);
        }
    }
    // 主体范围变化时重算尾巴默认落点；气泡都带尾巴，不依赖 frame 是不是
    // 传统的对话/思考两种。已手动拖动的尾巴在 pointer_released 后再调。
    if let Shape::Text { frame, tail, .. } = &mut draft.shape {
        if tail.is_some() {
            *tail = Some(BubbleTail::default_for_frame(draft.bounds, *frame));
        }
    }
}

fn rect_from_points(a: Point, b: Point) -> Rect {
    Rect::new(
        a.x.min(b.x),
        a.y.min(b.y),
        (b.x - a.x).abs().max(1.0),
        (b.y - a.y).abs().max(1.0),
    )
}

/// QQ-style annotation arrow: tapered body (point tail → thick neck) + filled wedge head.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilledArrow {
    pub tail: Point,
    pub neck_left: Point,
    pub neck_right: Point,
    pub left: Point,
    pub right: Point,
    pub tip: Point,
}

impl FilledArrow {
    pub fn triangles(self) -> [(Point, Point, Point); 2] {
        [
            (self.tail, self.neck_left, self.neck_right),
            (self.tip, self.left, self.right),
        ]
    }

    // Exercised by the geometry tests below; nothing in the UI asks yet.
    #[allow(dead_code)]
    pub fn neck_width(self) -> f64 {
        dist(self.neck_left, self.neck_right)
    }

    #[allow(dead_code)]
    pub fn head_width(self) -> f64 {
        dist(self.left, self.right)
    }
}

#[allow(dead_code)]
fn dist(a: Point, b: Point) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    (dx * dx + dy * dy).sqrt()
}

/// Brush half-width of the mosaic smudge tool: three cells across.
pub fn mosaic_brush_radius(block: i32) -> f64 {
    block.max(2) as f64 * 1.5
}

/// Grid cells the smudge path covers, as `(cell_x, cell_y)` indices into the
/// image-wide grid. Aligning to the image rather than to the stroke is what lets
/// two strokes -- or the same stroke extended, or moved -- keep their cells lined
/// up instead of re-tiling from wherever the path happens to start.
pub fn mosaic_cells(points: &[Point], block: i32) -> Vec<(i32, i32)> {
    let block = block.max(2);
    let r = mosaic_brush_radius(block);
    let Some(first) = points.first() else {
        return Vec::new();
    };
    let mut cells = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let segments: Vec<(Point, Point)> = if points.len() == 1 {
        vec![(*first, *first)]
    } else {
        points.windows(2).map(|w| (w[0], w[1])).collect()
    };
    for (a, b) in segments {
        let x0 = ((a.x.min(b.x) - r) / block as f64).floor() as i32;
        let x1 = ((a.x.max(b.x) + r) / block as f64).floor() as i32;
        let y0 = ((a.y.min(b.y) - r) / block as f64).floor() as i32;
        let y1 = ((a.y.max(b.y) + r) / block as f64).floor() as i32;
        for gy in y0..=y1 {
            for gx in x0..=x1 {
                let center = Point {
                    x: (gx as f64 + 0.5) * block as f64,
                    y: (gy as f64 + 0.5) * block as f64,
                };
                if dist_to_segment(center, a, b) <= r && seen.insert((gx, gy)) {
                    cells.push((gx, gy));
                }
            }
        }
    }
    cells
}

pub fn filled_arrow(start: Point, end: Point, stroke: f64) -> Option<FilledArrow> {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 4.0 {
        return None;
    }
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;
    let stroke = stroke.max(1.0);
    // Cap the girth against the length, or a short drag yields a head that is far
    // wider than it is long -- a T-bar rather than an arrow.
    let neck_half = ((stroke * 1.6 + 1.5).max(4.0)).min(len * 0.12);
    let head_half = neck_half * 1.85;
    let mut head_len = (neck_half * 2.4).min(len * 0.28);
    head_len = head_len.max(10.0_f64.min(len * 0.45));
    let neck_at = (len - head_len).max(0.0);
    let at = |along: f64, across: f64| Point {
        x: start.x + ux * along + px * across,
        y: start.y + uy * along + py * across,
    };
    Some(FilledArrow {
        tail: start,
        neck_left: at(neck_at, neck_half),
        neck_right: at(neck_at, -neck_half),
        left: at(neck_at, head_half),
        right: at(neck_at, -head_half),
        tip: end,
    })
}

// ---- line-style geometry ---------------------------------------------------

/// Closed polyline approximation of an ellipse, dense enough that a thick
/// dashed stroke shows no corners.
pub fn ellipse_ring(r: Rect, segments: usize) -> Vec<Point> {
    let segments = segments.max(8);
    let cx = r.x + r.width * 0.5;
    let cy = r.y + r.height * 0.5;
    let rx = (r.width * 0.5).max(0.5);
    let ry = (r.height * 0.5).max(0.5);
    let mut ring = Vec::with_capacity(segments + 1);
    for i in 0..=segments {
        let a = i as f64 * std::f64::consts::TAU / segments as f64;
        ring.push(Point {
            x: cx + rx * a.cos(),
            y: cy + ry * a.sin(),
        });
    }
    ring
}

/// Dash/gap lengths; both scale with the stroke so a thick dashed outline does
/// not turn solid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DashPattern {
    pub on: f64,
    pub off: f64,
}

impl DashPattern {
    pub fn for_width(width: f64) -> Self {
        let width = width.max(1.0);
        Self {
            on: width * 4.0,
            off: width * 2.5,
        }
    }
}

/// Split a polyline into the drawn ("on") segments of a dash pattern.
pub fn dash_segments(points: &[Point], pattern: DashPattern) -> Vec<[Point; 2]> {
    if pattern.on <= 0.0 || pattern.off <= 0.0 || points.len() < 2 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut drawing = true;
    let mut remaining = pattern.on;
    for pair in points.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        let length = (end.x - start.x).hypot(end.y - start.y);
        if length <= 1e-4 {
            continue;
        }
        let mut walked = 0.0;
        while walked < length - 1e-4 {
            let step = remaining.min(length - walked);
            if drawing {
                out.push([
                    lerp(start, end, walked / length),
                    lerp(start, end, (walked + step) / length),
                ]);
            }
            walked += step;
            remaining -= step;
            if remaining <= 1e-4 {
                drawing = !drawing;
                remaining = if drawing { pattern.on } else { pattern.off };
            }
        }
    }
    out
}

fn lerp(a: Point, b: Point, t: f64) -> Point {
    Point {
        x: a.x + (b.x - a.x) * t,
        y: a.y + (b.y - a.y) * t,
    }
}

/// Total length of a polyline.
pub fn polyline_length(points: &[Point]) -> f64 {
    points
        .windows(2)
        .map(|w| (w[1].x - w[0].x).hypot(w[1].y - w[0].y))
        .sum()
}

fn point_at_distance(points: &[Point], distance: f64) -> Option<Point> {
    if points.len() < 2 {
        return points.first().copied();
    }
    if distance <= 0.0 {
        return points.first().copied();
    }
    let mut walked = 0.0;
    for w in points.windows(2) {
        let (a, b) = (w[0], w[1]);
        let length = (b.x - a.x).hypot(b.y - a.y);
        if length <= 1e-6 {
            continue;
        }
        if walked + length >= distance {
            return Some(lerp(a, b, (distance - walked) / length));
        }
        walked += length;
    }
    points.last().copied()
}

/// Twice the signed area; only the sign is used (positive = clockwise with y down).
fn signed_area(points: &[Point]) -> f64 {
    let mut sum = 0.0;
    for i in 0..points.len() {
        let cur = points[i];
        let next = points[(i + 1) % points.len()];
        sum += cur.x * next.y - next.x * cur.y;
    }
    sum
}

const CLOUD_BUMP_SEGMENTS: usize = 12;

/// Revision-cloud outline: a chain of semicircular scallops laid end to end
/// along a closed ring. Returned as a dense polyline so the shared stroke
/// rasterizer draws it like any other path.
pub fn cloud_polyline(points: &[Point], radius: f64) -> Vec<Point> {
    let radius = radius.max(0.5);
    let mut base = points.to_vec();
    if base.len() < 2 {
        return base;
    }
    let (first, last) = (base[0], base[base.len() - 1]);
    if (first.x - last.x).hypot(first.y - last.y) > 1e-3 {
        base.push(first);
    }
    let total = polyline_length(&base);
    if total <= 1e-3 {
        return base;
    }
    let wanted = (total / (radius * 2.0)).floor().max(1.0);
    let stride = total / wanted;
    if stride * 0.5 < 0.5 {
        return base;
    }
    let outward = if signed_area(&base) >= 0.0 { 1.0 } else { -1.0 };
    let mut out = Vec::with_capacity((wanted as usize + 1) * CLOUD_BUMP_SEGMENTS);
    let mut walked = 0.0;
    while walked < total - 1e-3 {
        let start = point_at_distance(&base, walked).unwrap_or(base[0]);
        let end_distance = (walked + stride).min(total);
        let end = point_at_distance(&base, end_distance).unwrap_or(start);
        push_scallop(&mut out, start, end, outward, walked == 0.0);
        walked = end_distance;
    }
    if out.len() >= 2 {
        out.push(out[0]);
    }
    out
}

fn push_scallop(out: &mut Vec<Point>, start: Point, end: Point, outward: f64, skip_first: bool) {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let chord = dx.hypot(dy);
    if chord <= 1e-4 {
        return;
    }
    let radius = chord * 0.5;
    let center = Point {
        x: (start.x + end.x) * 0.5,
        y: (start.y + end.y) * 0.5,
    };
    let ux = dx / chord;
    let uy = dy / chord;
    let (nx, ny) = (uy * outward, -ux * outward);
    let first = if skip_first { 1 } else { 0 };
    for i in first..=CLOUD_BUMP_SEGMENTS {
        let theta = std::f64::consts::PI * i as f64 / CLOUD_BUMP_SEGMENTS as f64;
        let (sin, cos) = theta.sin_cos();
        out.push(Point {
            x: center.x + radius * (-ux * cos + nx * sin),
            y: center.y + radius * (-uy * cos + ny * sin),
        });
    }
}

// ---- polyline / curve arrow geometry ---------------------------------------

const CURVE_SUBDIVISIONS: usize = 8;
const CURVE_MAX_CONTROLS: usize = 6;

/// Catmull-Rom spline through `points`, duplicating the ends so the curve
/// starts and ends exactly on the first and last control point.
pub fn smooth_polyline(points: &[Point]) -> Vec<Point> {
    if points.len() < 2 {
        return points.to_vec();
    }
    const MAX_CONTROLS: usize = 256;
    let stride = points.len().div_ceil(MAX_CONTROLS);
    let controls: Vec<Point> = if stride > 1 {
        let mut sampled: Vec<Point> = points.iter().step_by(stride).copied().collect();
        if sampled.last() != points.last() {
            sampled.push(*points.last().expect("checked above"));
        }
        sampled
    } else {
        points.to_vec()
    };
    let pts = &controls[..];
    let last = pts.len() - 1;
    let mut out = Vec::with_capacity(pts.len() * CURVE_SUBDIVISIONS);
    for i in 0..last {
        let p0 = pts[i.saturating_sub(1)];
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = pts[(i + 2).min(last)];
        for step in 0..CURVE_SUBDIVISIONS {
            let t = step as f64 / CURVE_SUBDIVISIONS as f64;
            out.push(catmull_rom_point(p0, p1, p2, p3, t));
        }
    }
    out.push(pts[last]);
    out
}

fn catmull_rom_point(p0: Point, p1: Point, p2: Point, p3: Point, t: f64) -> Point {
    let t2 = t * t;
    let t3 = t2 * t;
    let axis = |a: f64, b: f64, c: f64, d: f64| {
        0.5 * ((2.0 * b)
            + (-a + c) * t
            + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2
            + (-a + 3.0 * b - 3.0 * c + d) * t3)
    };
    Point {
        x: axis(p0.x, p1.x, p2.x, p3.x),
        y: axis(p0.y, p1.y, p2.y, p3.y),
    }
}

/// Ramer-Douglas-Peucker simplification: a straight-ish wobble collapses to
/// its two ends while a real bend survives as a vertex.
fn rdp_simplify(points: &[Point], tolerance: f64) -> Vec<Point> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let start = points[0];
    let end = *points.last().expect("checked above");
    let mut worst = 0.0_f64;
    let mut worst_index = 0;
    for (i, p) in points.iter().enumerate().take(points.len() - 1).skip(1) {
        let d = dist_to_segment(*p, start, end);
        if d > worst {
            worst = d;
            worst_index = i;
        }
    }
    if worst <= tolerance {
        return vec![start, end];
    }
    let mut left = rdp_simplify(&points[..=worst_index], tolerance);
    let right = rdp_simplify(&points[worst_index..], tolerance);
    left.pop();
    left.extend(right);
    left
}

/// Collapse a recorded drag into a render-ready polyline/curve arrow: keep the
/// corners that turned, and thin a curve's controls so the spline sweeps a
/// smooth arc instead of chasing hand jitter.
fn finalize_path_arrow(el: &mut Element) {
    let simplified = match &el.shape {
        Shape::PolylineArrow { points, .. } => {
            if points.len() < 3 {
                return;
            }
            rdp_simplify(points, 4.0)
        }
        Shape::CurveArrow { points, .. } => {
            if points.len() < 3 {
                return;
            }
            let simple = rdp_simplify(points, 4.0);
            if simple.len() < 3 {
                simple
            } else {
                let mut out = vec![simple[0]];
                let interior = simple.len() - 2;
                let keep = interior.min(CURVE_MAX_CONTROLS);
                let stride = interior.div_ceil(keep).max(1);
                for p in simple[1..simple.len() - 1].iter().step_by(stride) {
                    out.push(*p);
                }
                out.push(*simple.last().expect("checked above"));
                out
            }
        }
        _ => return,
    };
    match &mut el.shape {
        Shape::PolylineArrow { points, .. } | Shape::CurveArrow { points, .. } => {
            *points = simplified;
        }
        _ => {}
    }
    recalc_path_bounds(el);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    #[test]
    fn rect_press_move_release_adds_element() {
        let mut s = Session::new();
        s.tool = Tool::Rect;
        assert_eq!(s.pointer_pressed(pt(10.0, 10.0)), PressKind::Capture);
        s.pointer_moved(pt(40.0, 30.0));
        s.pointer_released();
        assert_eq!(s.elements.len(), 1);
        assert!(matches!(s.elements[0].shape, Shape::Rect));
        assert_eq!(s.elements[0].bounds, Rect::new(10.0, 10.0, 30.0, 20.0));
    }

    #[test]
    fn speech_bubble_tail_drag_targets_tip_and_bases() {
        let bounds = Rect::new(0.0, 0.0, 100.0, 30.0);
        let tail = BubbleTail::default_for(bounds, false);
        let el = Element {
            id: 1,
            bounds,
            stroke: 0xFFFF_FFFF,
            stroke_width: 1.0,
            line_style: LineStyle::Solid,
            shape: Shape::Text {
                text: "hi".to_string(),
                font_size: 20.0,
                frame: TextFrame::Rect,
                tail: Some(tail),
                corner_radius: DEFAULT_CORNER_RADIUS,
                outline_width: 0.0,
                outline_color: 0xFF00_0000,
            },
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
        };
        assert_eq!(
            tail_drag_at(&el, tail.tip, 4.0).unwrap().kind,
            BubbleDragKind::TailTip
        );
        assert_eq!(
            tail_drag_at(&el, tail.base1, 4.0).unwrap().kind,
            BubbleDragKind::TailBase1
        );
        assert_eq!(
            tail_drag_at(&el, tail.base2, 4.0).unwrap().kind,
            BubbleDragKind::TailBase2
        );
        assert!(tail_drag_at(&el, pt(500.0, 500.0), 4.0).is_none());
    }

    #[test]
    fn dragging_tail_tip_moves_it_and_undo_restores_it() {
        let bounds = Rect::new(0.0, 0.0, 100.0, 30.0);
        let tail = BubbleTail::default_for(bounds, false);
        let mut s = Session::new();
        s.tool = Tool::Select;
        s.elements.push(Element {
            id: 1,
            bounds,
            stroke: 0xFFFF_FFFF,
            stroke_width: 1.0,
            line_style: LineStyle::Solid,
            shape: Shape::Text {
                text: "hi".to_string(),
                font_size: 20.0,
                frame: TextFrame::Rect,
                tail: Some(tail),
                corner_radius: DEFAULT_CORNER_RADIUS,
                outline_width: 0.0,
                outline_color: 0xFF00_0000,
            },
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
        });

        s.pointer_pressed(tail.tip);
        s.pointer_moved(pt(tail.tip.x + 50.0, tail.tip.y + 20.0));
        s.pointer_released();
        let moved = match &s.elements[0].shape {
            Shape::Text { tail: Some(t), .. } => t.tip,
            _ => pt(0.0, 0.0),
        };
        assert_eq!(moved, pt(tail.tip.x + 50.0, tail.tip.y + 20.0));

        assert!(s.undo());
        let restored = match &s.elements[0].shape {
            Shape::Text { tail: Some(t), .. } => t.tip,
            _ => pt(0.0, 0.0),
        };
        assert_eq!(restored, tail.tip);
    }

    #[test]
    fn tiny_non_pen_draft_is_discarded() {
        let mut s = Session::new();
        s.tool = Tool::Rect;
        s.pointer_pressed(pt(5.0, 5.0));
        s.pointer_moved(pt(5.5, 5.5));
        s.pointer_released();
        assert!(s.elements.is_empty());
    }

    #[test]
    fn tiny_pen_is_kept() {
        let mut s = Session::new();
        s.tool = Tool::Pen;
        s.pointer_pressed(pt(8.0, 8.0));
        s.pointer_released();
        assert_eq!(s.elements.len(), 1);
        assert!(matches!(s.elements[0].shape, Shape::Pen { .. }));
    }

    #[test]
    fn arrow_and_mosaic_and_text_create_matching_shapes() {
        let mut s = Session::new();
        s.tool = Tool::Arrow;
        s.pointer_pressed(pt(0.0, 0.0));
        s.pointer_moved(pt(20.0, 0.0));
        s.pointer_released();
        assert!(matches!(s.elements[0].shape, Shape::Arrow { .. }));

        s.tool = Tool::Mosaic;
        s.pointer_pressed(pt(0.0, 10.0));
        s.pointer_moved(pt(32.0, 42.0));
        s.pointer_released();
        match &s.elements[1].shape {
            Shape::Mosaic { points, block_size } => {
                assert_eq!(*block_size, 16);
                assert_eq!(points.first(), Some(&pt(0.0, 10.0)));
                assert_eq!(points.last(), Some(&pt(32.0, 42.0)));
            }
            other => panic!("{other:?}"),
        }

        s.tool = Tool::Text;
        assert_eq!(s.pointer_pressed(pt(50.0, 50.0)), PressKind::RequestText);
        s.add_text(pt(50.0, 50.0), "hi");
        assert!(matches!(
            s.elements.last().unwrap().shape,
            Shape::Text { .. }
        ));
    }

    #[test]
    fn undo_then_redo_of_an_add() {
        let mut s = Session::new();
        s.tool = Tool::Rect;
        s.pointer_pressed(pt(0.0, 0.0));
        s.pointer_moved(pt(10.0, 10.0));
        s.pointer_released();
        assert_eq!(s.elements.len(), 1);
        assert!(s.undo());
        assert!(s.elements.is_empty());
        assert!(s.redo());
        assert_eq!(s.elements.len(), 1);
    }

    #[test]
    fn new_add_clears_redo_stack() {
        let mut s = Session::new();
        s.tool = Tool::Rect;
        s.pointer_pressed(pt(0.0, 0.0));
        s.pointer_moved(pt(10.0, 10.0));
        s.pointer_released();
        s.undo();
        assert!(s.history.can_redo());
        s.pointer_pressed(pt(20.0, 20.0));
        s.pointer_moved(pt(40.0, 40.0));
        s.pointer_released();
        assert!(!s.history.can_redo());
        assert_eq!(s.elements.len(), 1);
    }

    #[test]
    fn undo_clear_restores_elements() {
        let mut s = Session::new();
        s.tool = Tool::Rect;
        s.pointer_pressed(pt(0.0, 0.0));
        s.pointer_moved(pt(8.0, 8.0));
        s.pointer_released();
        s.clear();
        assert!(s.elements.is_empty());
        s.undo();
        assert_eq!(s.elements.len(), 1);
    }

    #[test]
    fn text_bounds_count_characters_not_bytes() {
        let mut s = Session::new();
        s.add_text(pt(0.0, 0.0), "你好");
        let ascii = {
            let mut t = Session::new();
            t.add_text(pt(0.0, 0.0), "ab");
            t.elements[0].bounds.width
        };
        assert_eq!(s.elements[0].bounds.width, ascii);
    }

    #[test]
    fn empty_text_is_ignored() {
        let mut s = Session::new();
        s.add_text(pt(1.0, 1.0), "   ");
        assert!(s.elements.is_empty());
    }

    #[test]
    fn filled_arrow_is_qq_triangle_not_v_stroke() {
        let g = filled_arrow(pt(0.0, 0.0), pt(100.0, 0.0), 3.0).unwrap();
        assert!((g.tip.x - 100.0).abs() < 1e-9);
        assert!((g.tip.y).abs() < 1e-9);
        assert_eq!(g.tail, pt(0.0, 0.0));
        assert!(g.neck_width() >= 8.0, "neck {}", g.neck_width());
        assert!(
            g.head_width() > g.neck_width() + 2.0,
            "head {} neck {}",
            g.head_width(),
            g.neck_width()
        );
        assert!(g.neck_left.x > 40.0 && g.neck_left.x < 100.0);
        assert!(g.left.y > 0.0 && g.right.y < 0.0);
    }

    #[test]
    fn filled_arrow_body_tapers_from_a_point() {
        let g = filled_arrow(pt(0.0, 0.0), pt(80.0, 0.0), 3.0).unwrap();
        let mid_x = g.neck_left.x * 0.4;
        let t = mid_x / g.neck_left.x;
        let half_at_mid = g.neck_width() / 2.0 * t;
        assert!(half_at_mid < g.neck_width() / 2.0 - 1.0);
        assert!(g.tail.x < g.neck_left.x && g.neck_left.x < g.tip.x);
    }

    #[test]
    fn short_arrow_head_is_not_wider_than_it_is_long() {
        let g = filled_arrow(pt(0.0, 0.0), pt(10.0, 0.0), 4.0).unwrap();
        let head_len = g.tip.x - g.left.x;
        assert!(
            g.head_width() <= head_len * 2.0,
            "head {} wide but only {head_len} long",
            g.head_width()
        );
    }

    #[test]
    fn mosaic_cells_align_to_the_image_grid_not_the_stroke() {
        // Same stroke, shifted by a non-multiple of the block: the covered cells
        // must shift by whole cells, never re-tile from the stroke's own origin.
        let at = |x: f64| mosaic_cells(&[pt(x, 100.0), pt(x + 50.0, 100.0)], 16);
        for (gx, _) in at(37.0) {
            assert_eq!(gx * 16 % 16, 0, "cell must sit on the image grid");
        }
        let a = at(0.0);
        let b = at(32.0);
        assert!(a.iter().all(|(gx, gy)| b.contains(&(gx + 2, *gy))));
    }

    #[test]
    fn mosaic_cells_dedupe_across_segments() {
        let doubled = mosaic_cells(&[pt(50.0, 50.0), pt(80.0, 50.0), pt(50.0, 50.0)], 16);
        let mut uniq = doubled.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(doubled.len(), uniq.len());
    }

    #[test]
    fn scaled_maps_geometry_stroke_and_block() {
        let el = Element {
            stroke_enabled: true,
            fill: None,
            arrow_ends: Default::default(),
            arrow_head: Default::default(),
            id: 1,
            bounds: Rect::new(10.0, 20.0, 30.0, 40.0),
            stroke: 0xFFFF_0000,
            stroke_width: 4.0,
            line_style: Default::default(),
            shape: Shape::Mosaic {
                points: vec![Point { x: 10.0, y: 20.0 }],
                block_size: 16,
            },
        };
        let s = el.scaled(0.5);
        assert_eq!(s.bounds, Rect::new(5.0, 10.0, 15.0, 20.0));
        assert_eq!(s.stroke_width, 2.0);
        match s.shape {
            Shape::Mosaic { points, block_size } => {
                assert_eq!(points[0], Point { x: 5.0, y: 10.0 });
                assert_eq!(block_size, 8);
            }
            _ => panic!("shape changed"),
        }
        // Identity leaves the element untouched.
        assert_eq!(el.scaled(1.0), el);
    }

    #[test]
    fn filled_arrow_none_when_too_short() {
        assert!(filled_arrow(pt(1.0, 1.0), pt(1.4, 1.0), 3.0).is_none());
    }

    #[test]
    fn ellipse_ring_is_closed_and_dense() {
        let ring = ellipse_ring(Rect::new(10.0, 20.0, 80.0, 40.0), 96);
        assert_eq!(ring.len(), 97);
        assert!((ring[0].x - ring[96].x).abs() < 1e-6);
        assert!((ring[0].y - ring[96].y).abs() < 1e-6);
        assert!((ring.iter().map(|p| p.x).fold(f64::MAX, f64::min) - 10.0).abs() < 1e-6);
    }

    #[test]
    fn line_style_and_new_tool_ids_roundtrip() {
        for style in LineStyle::ALL {
            assert_eq!(LineStyle::from_id(style.id()), Some(style));
        }
        for tool in [Tool::Ellipse, Tool::PolylineArrow, Tool::CurveArrow] {
            assert_eq!(Tool::from_id(tool.id()), Some(tool));
        }
    }

    #[test]
    fn dash_segments_leave_gaps() {
        let path = vec![pt(0.0, 0.0), pt(100.0, 0.0)];
        let segs = dash_segments(&path, DashPattern::for_width(4.0));
        assert!(segs.len() > 1);
        let drawn: f64 = segs.iter().map(|[a, b]| (b.x - a.x).hypot(b.y - a.y)).sum();
        assert!(drawn > 0.0 && drawn < 100.0, "drawn length {drawn}");
    }

    #[test]
    fn cloud_polyline_scallops_a_closed_ring() {
        let ring = vec![
            pt(0.0, 0.0),
            pt(60.0, 0.0),
            pt(60.0, 40.0),
            pt(0.0, 40.0),
            pt(0.0, 0.0),
        ];
        let cloud = cloud_polyline(&ring, 5.0);
        assert!(
            cloud.len() > ring.len() * 4,
            "cloud too sparse: {}",
            cloud.len()
        );
        assert_eq!(cloud.first(), cloud.last());
    }

    #[test]
    fn smooth_polyline_keeps_endpoints_and_adds_samples() {
        let controls = vec![pt(0.0, 0.0), pt(30.0, 40.0), pt(60.0, 0.0)];
        let curve = smooth_polyline(&controls);
        assert!(curve.len() > controls.len());
        assert_eq!(curve.first(), Some(&controls[0]));
        assert_eq!(curve.last(), Some(&controls[2]));
    }

    #[test]
    fn rdp_collapses_straight_and_keeps_a_corner() {
        let straight = vec![pt(0.0, 0.0), pt(10.0, 1.0), pt(20.0, 0.0), pt(30.0, 0.0)];
        assert_eq!(rdp_simplify(&straight, 4.0).len(), 2);
        let corner = vec![pt(0.0, 0.0), pt(40.0, 0.0), pt(40.0, 40.0)];
        let simplified = rdp_simplify(&corner, 4.0);
        assert_eq!(simplified.len(), 3);
        assert_eq!(simplified[1], pt(40.0, 0.0));
    }

    #[test]
    fn number_tool_creates_a_sized_badge() {
        let mut s = Session::new();
        s.tool = Tool::Number;
        s.pointer_pressed(pt(100.0, 100.0));
        s.pointer_released();
        let badge = s.elements.last().expect("badge added");
        match &badge.shape {
            Shape::Badge { number, .. } => {
                assert_eq!(*number, 1);
                // A single click (no drag) must still clear the `tiny` discard.
                assert_eq!(badge.bounds.width, BADGE_RADIUS * 2.0);
            }
            other => panic!("expected badge, got {other:?}"),
        }
    }

    #[test]
    fn arrow_ends_and_head_ids_roundtrip() {
        for ends in ArrowEnds::ALL {
            assert_eq!(ArrowEnds::from_id(ends.id()), Some(ends));
        }
        for head in ArrowHead::ALL {
            assert_eq!(ArrowHead::from_id(head.id()), Some(head));
        }
        assert!(ArrowEnds::Both.has_start() && ArrowEnds::Both.has_end());
        assert!(!ArrowEnds::Neither.has_start() && !ArrowEnds::Neither.has_end());
    }

    /// Second-row controls mutate the session defaults, those defaults survive
    /// a tool switch, and the next created element carries them.
    #[test]
    fn property_defaults_persist_and_reach_new_elements() {
        use crate::overlay::{annotate, toolbar};

        let mut s = Session::new();
        s.stroke = 0xFF00_00FF; // palette blue
        assert!(annotate::handle_props(&mut s, toolbar::PROP_STROKE));
        assert!(!s.stroke_enabled);
        assert!(annotate::handle_props(&mut s, toolbar::PROP_FILL));
        assert!(s.fill_enabled);
        // The width slider and the colour popup's alpha slider write the same
        // session fields the next element reads.
        s.set_stroke_width(toolbar::width_for_fraction(1.0));
        assert_eq!(s.stroke_width, toolbar::STROKE_MAX);
        s.set_alpha(toolbar::alpha_for_fraction(0.7) as f64);
        assert_eq!(s.alpha, 70);

        // Switching tools must not reset the properties.
        s.tool = Tool::Ellipse;
        s.pointer_pressed(pt(10.0, 10.0));
        s.pointer_moved(pt(50.0, 40.0));
        s.pointer_released();
        let el = &s.elements[0];
        assert!(!el.stroke_enabled);
        assert_eq!(el.stroke_width, toolbar::STROKE_MAX);
        let alpha = (70 * 255 / 100) << 24;
        assert_eq!(el.stroke, alpha | 0x0000_00FF);
        assert_eq!(el.fill, Some(alpha | 0x0000_00FF));
    }

    /// The bubble popup writes style and radius; a dropped number carries both.
    #[test]
    fn badge_style_and_size_reach_new_elements() {
        use crate::overlay::{annotate, toolbar};

        let mut s = Session::new();
        assert!(annotate::handle_props(&mut s, toolbar::PROP_BADGE_HOLLOW));
        assert_eq!(s.badge_style, BadgeStyle::Hollow);
        s.set_badge_size(24.0);
        s.tool = Tool::Number;
        s.pointer_pressed(pt(100.0, 100.0));
        s.pointer_released();
        let badge = s.elements.last().expect("badge added");
        match &badge.shape {
            Shape::Badge {
                style,
                radius,
                number,
            } => {
                assert_eq!(*number, 1);
                assert_eq!(*style, BadgeStyle::Hollow);
                assert_eq!(*radius, 24.0);
                assert_eq!(badge.bounds.width, 48.0);
            }
            other => panic!("expected badge, got {other:?}"),
        }
        // Out-of-range requests clamp instead of moving the bubble off-limits.
        s.set_badge_size(999.0);
        assert_eq!(s.badge_size, toolbar::BADGE_MAX_RADIUS);
        s.set_badge_size(0.0);
        assert_eq!(s.badge_size, toolbar::BADGE_MIN_RADIUS);
        s.set_stroke_width(-3.0);
        assert_eq!(s.stroke_width, toolbar::STROKE_MIN);
    }

    #[test]
    fn badges_are_numbered_contiguously_and_renumbered_after_undo() {
        let mut s = Session::new();
        s.tool = Tool::Number;
        for i in 1..=3 {
            s.pointer_pressed(pt(10.0 * i as f64, 10.0));
            s.pointer_released();
        }
        let nums: Vec<u32> = s
            .elements
            .iter()
            .filter_map(|el| match &el.shape {
                Shape::Badge { number, .. } => Some(*number),
                _ => None,
            })
            .collect();
        assert_eq!(nums, vec![1, 2, 3]);
        // Undo the last badge; the remaining two must renumber 1, 2.
        s.undo();
        let nums: Vec<u32> = s
            .elements
            .iter()
            .filter_map(|el| match &el.shape {
                Shape::Badge { number, .. } => Some(*number),
                _ => None,
            })
            .collect();
        assert_eq!(nums, vec![1, 2]);
    }

    // ---- new annotation tools --------------------------------------------

    #[test]
    fn line_press_move_release_creates_a_line() {
        let mut s = Session::new();
        s.tool = Tool::Line;
        s.pointer_pressed(pt(10.0, 20.0));
        s.pointer_moved(pt(40.0, 60.0));
        s.pointer_released();
        assert_eq!(s.elements.len(), 1);
        match &s.elements[0].shape {
            Shape::Line { start, end } => {
                assert_eq!(*start, pt(10.0, 20.0));
                assert_eq!(*end, pt(40.0, 60.0));
            }
            other => panic!("expected line, got {other:?}"),
        }
        assert_eq!(s.elements[0].bounds, Rect::new(10.0, 20.0, 30.0, 40.0));
        // A line has no path, so a pure click (no drag) is discarded.
        s.pointer_pressed(pt(5.0, 5.0));
        s.pointer_released();
        assert_eq!(s.elements.len(), 1);
    }

    #[test]
    fn highlighter_reuses_pen_with_fat_translucent_stroke() {
        let mut s = Session::new();
        s.set_stroke_width(1.0);
        s.set_alpha(100.0);
        s.tool = Tool::Highlighter;
        s.pointer_pressed(pt(4.0, 4.0));
        s.pointer_moved(pt(40.0, 4.0));
        s.pointer_released();
        assert_eq!(s.elements.len(), 1);
        let el = &s.elements[0];
        assert!(matches!(el.shape, Shape::Pen { .. }));
        assert!(el.stroke_width >= HIGHLIGHTER_MIN_WIDTH);
        assert!(
            ((el.stroke >> 24) & 0xFF) <= alpha_channel(HIGHLIGHTER_ALPHA_MAX),
            "highlighter alpha must be capped"
        );
    }

    #[test]
    fn spotlight_click_lands_a_sized_disc() {
        let mut s = Session::new();
        s.tool = Tool::Spotlight;
        s.pointer_pressed(pt(100.0, 100.0));
        s.pointer_released();
        assert_eq!(s.elements.len(), 1);
        let el = &s.elements[0];
        match &el.shape {
            Shape::Spotlight { center, size, kind } => {
                assert_eq!(*center, pt(100.0, 100.0));
                assert_eq!(size.width as f64, SPOTLIGHT_SIZE);
                assert_eq!(size.height as f64, SPOTLIGHT_SIZE);
                assert_eq!(*kind, SpotlightKind::Ellipse);
            }
            other => panic!("expected spotlight, got {other:?}"),
        }
        assert_eq!(
            el.bounds,
            Rect::new(
                100.0 - SPOTLIGHT_SIZE * 0.5,
                100.0 - SPOTLIGHT_SIZE * 0.5,
                SPOTLIGHT_SIZE,
                SPOTLIGHT_SIZE
            )
        );
        assert!(
            el.fill.is_none(),
            "spotlight is a dim cutout, not a pen-coloured fill"
        );
    }

    #[test]
    fn spotlight_never_inherits_the_stroke_colour() {
        let mut s = Session::new();
        s.stroke = 0xFFFF_0000; // the reported red-dot regression
        s.set_alpha(100.0);
        s.tool = Tool::Spotlight;
        s.pointer_pressed(pt(100.0, 100.0));
        s.pointer_released();
        let el = &s.elements[0];
        assert_eq!(el.fill, None);
        assert_ne!(el.fill, Some(el.stroke));
        assert_eq!((el.stroke >> 24) & 0xFF, 0xFF);
    }

    #[test]
    fn moving_a_spotlight_moves_its_cutout() {
        let mut s = Session::new();
        s.tool = Tool::Spotlight;
        s.pointer_pressed(pt(100.0, 100.0));
        s.pointer_released();
        let id = s.elements[0].id;
        s.tool = Tool::Select;
        assert_eq!(s.pointer_pressed(pt(100.0, 100.0)), PressKind::Capture);
        s.pointer_moved(pt(140.0, 170.0));
        let el = s.elements.iter().find(|e| e.id == id).unwrap();
        match &el.shape {
            Shape::Spotlight { center, size, kind } => {
                assert_eq!(*center, pt(140.0, 170.0));
                assert_eq!(size.width as f64, SPOTLIGHT_SIZE);
                assert_eq!(size.height as f64, SPOTLIGHT_SIZE);
                assert_eq!(*kind, SpotlightKind::Ellipse);
            }
            other => panic!("expected spotlight, got {other:?}"),
        }
        assert_eq!(el.bounds, Rect::new(92.0, 122.0, 96.0, 96.0));
    }

    #[test]
    fn spotlight_drag_covers_press_point_to_cursor() {
        let mut s = Session::new();
        s.tool = Tool::Spotlight;
        s.spotlight_kind = SpotlightKind::Rect;
        // Like the Rect shape: press at (100,100) is one corner, the cursor at
        // (140,130) is the opposite one. The cursor stays on the cutout edge.
        s.pointer_pressed(pt(100.0, 100.0));
        s.pointer_moved(pt(140.0, 130.0));
        s.pointer_released();
        assert_eq!(s.elements.len(), 1);
        let el = &s.elements[0];
        match &el.shape {
            Shape::Spotlight { center, size, kind } => {
                assert_eq!(*center, pt(120.0, 115.0));
                assert_eq!(size.width as f64, 40.0);
                assert_eq!(size.height as f64, 30.0);
                assert_eq!(*kind, SpotlightKind::Rect);
            }
            other => panic!("expected spotlight rect, got {other:?}"),
        }
        assert_eq!(el.bounds, Rect::new(100.0, 100.0, 40.0, 30.0));
    }

    #[test]
    fn spotlight_drag_circle_keeps_equal_dims() {
        let mut s = Session::new();
        s.tool = Tool::Spotlight;
        s.spotlight_kind = SpotlightKind::Circle;
        // Drag farther horizontally than vertically -> circle uses max dim,
        // centred between the press point and the cursor.
        s.pointer_pressed(pt(100.0, 100.0));
        s.pointer_moved(pt(150.0, 110.0));
        s.pointer_released();
        assert_eq!(s.elements.len(), 1);
        let el = &s.elements[0];
        match &el.shape {
            Shape::Spotlight { center, size, kind } => {
                assert_eq!(*center, pt(125.0, 105.0));
                assert_eq!(size.width as f64, 50.0);
                assert_eq!(size.height as f64, 50.0);
                assert_eq!(*kind, SpotlightKind::Circle);
            }
            other => panic!("expected spotlight circle, got {other:?}"),
        }
        assert_eq!(el.bounds, Rect::new(100.0, 80.0, 50.0, 50.0));
    }

    #[test]
    fn eraser_deletes_topmost_hit_and_undo_restores_it() {
        let mut s = Session::new();
        s.tool = Tool::Rect;
        s.pointer_pressed(pt(10.0, 10.0));
        s.pointer_moved(pt(50.0, 50.0));
        s.pointer_released();
        assert_eq!(s.elements.len(), 1);
        let id = s.elements[0].id;

        s.tool = Tool::Eraser;
        // Hit inside the rect: it must be removed via a reversible command.
        assert_eq!(s.pointer_pressed(pt(30.0, 30.0)), PressKind::Capture);
        assert!(s.elements.is_empty());
        assert!(s.undo());
        assert_eq!(s.elements.len(), 1);
        assert_eq!(s.elements[0].id, id);

        // A miss is a harmless click.
        assert_eq!(s.pointer_pressed(pt(500.0, 500.0)), PressKind::Capture);
        assert_eq!(s.elements.len(), 1);
    }

    #[test]
    fn new_tool_ids_roundtrip() {
        for tool in [Tool::Line, Tool::Highlighter, Tool::Spotlight, Tool::Eraser] {
            assert_eq!(Tool::from_id(tool.id()), Some(tool), "{tool:?}");
        }
    }

    #[test]
    fn text_frame_ids_roundtrip_including_diamond() {
        use crate::overlay::toolbar;
        assert_eq!(TextFrame::ALL.len(), 5);
        for frame in TextFrame::ALL {
            assert_eq!(TextFrame::from_id(frame.id()), Some(frame), "{frame:?}");
            assert!(!frame.label().is_empty());
        }
        assert_eq!(
            TextFrame::from_id(toolbar::PROP_TEXT_DIAMOND),
            Some(TextFrame::Diamond)
        );
        // 菱形既能当文字边框，也能当气泡主体；云朵只用于气泡。
        assert!(TextFrame::Diamond.is_text_frame() && TextFrame::Diamond.is_bubble_body());
        assert!(!TextFrame::ThoughtBubble.is_text_frame());
        assert!(!TextFrame::None.is_bubble_body());
    }

    #[test]
    fn bubble_body_choice_reaches_new_bubbles_only() {
        let mut s = Session::new();
        s.tool = Tool::SpeechBubble;
        s.bubble_body = TextFrame::Diamond;
        s.pointer_pressed(pt(10.0, 10.0));
        s.pointer_moved(pt(110.0, 60.0));
        s.pointer_released();
        let el = s.elements.last().expect("diamond bubble added");
        match &el.shape {
            Shape::Text {
                frame,
                tail: Some(t),
                ..
            } => {
                assert_eq!(*frame, TextFrame::Diamond);
                assert_eq!(
                    *t,
                    BubbleTail::default_for_frame(el.bounds, TextFrame::Diamond)
                );
                assert_ne!(*t, BubbleTail::default_for(el.bounds, false));
            }
            other => panic!("expected diamond bubble, got {other:?}"),
        }

        // 改主体只影响之后新建的气泡；已有气泡仍是菱形。
        s.bubble_body = TextFrame::ThoughtBubble;
        s.pointer_pressed(pt(200.0, 10.0));
        s.pointer_moved(pt(300.0, 60.0));
        s.pointer_released();
        let thought = s.elements.last().expect("thought bubble added");
        match &thought.shape {
            Shape::Text {
                frame,
                tail: Some(t),
                ..
            } => {
                assert_eq!(*frame, TextFrame::ThoughtBubble);
                assert_eq!(*t, BubbleTail::default_for(thought.bounds, true));
                assert_ne!(*t, BubbleTail::default_for(thought.bounds, false));
            }
            other => panic!("expected thought bubble, got {other:?}"),
        }
        assert!(matches!(
            &s.elements[0].shape,
            Shape::Text {
                frame: TextFrame::Diamond,
                ..
            }
        ));
    }

    #[test]
    fn diamond_bubble_tail_handles_are_draggable() {
        let bounds = Rect::new(10.0, 10.0, 100.0, 50.0);
        let tail = BubbleTail::default_for(bounds, false);
        let el = Element {
            id: 7,
            bounds,
            stroke: 0xFFFF_FFFF,
            stroke_width: 2.0,
            line_style: LineStyle::Solid,
            shape: Shape::Text {
                text: "hi".to_string(),
                font_size: TEXT_FONT_SIZE,
                frame: TextFrame::Diamond,
                tail: Some(tail),
                corner_radius: DEFAULT_CORNER_RADIUS,
                outline_width: 0.0,
                outline_color: 0xFF00_0000,
            },
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
        };
        let drag = tail_drag_at(&el, tail.tip, 8.0).expect("tip handle");
        assert_eq!(drag.id, el.id);
        assert_eq!(drag.kind, BubbleDragKind::TailTip);
        assert_eq!(drag.original, tail);
        assert_eq!(
            tail_drag_at(&el, tail.base1, 8.0).map(|d| d.kind),
            Some(BubbleDragKind::TailBase1)
        );
        assert_eq!(
            tail_drag_at(&el, tail.base2, 8.0).map(|d| d.kind),
            Some(BubbleDragKind::TailBase2)
        );
    }

    #[test]
    fn stale_tail_with_no_frame_has_no_drag_handles() {
        let bounds = Rect::new(10.0, 10.0, 100.0, 50.0);
        let tail = BubbleTail::default_for(bounds, false);
        let make = |frame| Element {
            id: 7,
            bounds,
            stroke: 0xFFFF_FFFF,
            stroke_width: 2.0,
            line_style: LineStyle::Solid,
            shape: Shape::Text {
                text: "hi".to_string(),
                font_size: TEXT_FONT_SIZE,
                frame,
                tail: Some(tail),
                corner_radius: DEFAULT_CORNER_RADIUS,
                outline_width: 0.0,
                outline_color: 0xFF00_0000,
            },
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
        };
        let stale = make(TextFrame::None);
        assert!(tail_drag_at(&stale, tail.tip, 8.0).is_none());
        assert!(tail_drag_at(&stale, tail.base1, 8.0).is_none());
        assert!(!stale.hit_test(tail.tip));
        // Rect/Ellipse/Diamond bubble bodies legitimately carry tails.
        let framed = make(TextFrame::Diamond);
        assert_eq!(
            tail_drag_at(&framed, tail.tip, 8.0).map(|d| d.kind),
            Some(BubbleDragKind::TailTip)
        );
        assert!(framed.hit_test(tail.tip));
    }

    #[test]
    fn corner_and_outline_defaults_reach_both_text_paths() {
        let mut s = Session::new();
        s.set_corner_radius(12.0);
        s.set_text_outline_width(3.0);
        s.set_text_outline_color(0x80FF_0000);
        let assert_shape = |el: &Element| match &el.shape {
            Shape::Text {
                corner_radius,
                outline_width,
                outline_color,
                ..
            } => {
                assert_eq!(*corner_radius, 12.0);
                assert_eq!(*outline_width, 3.0);
                assert_eq!(*outline_color, 0x80FF_0000);
            }
            other => panic!("expected Shape::Text, got {other:?}"),
        };
        s.add_text(pt(10.0, 10.0), "hello");
        assert_shape(s.elements.last().expect("text added"));
        s.tool = Tool::SpeechBubble;
        s.pointer_pressed(pt(200.0, 10.0));
        s.pointer_moved(pt(300.0, 60.0));
        s.pointer_released();
        assert_shape(s.elements.last().expect("bubble draft added"));
    }

    #[test]
    fn scaled_element_scales_corner_radius() {
        let el = Element {
            id: 1,
            bounds: Rect::new(10.0, 20.0, 100.0, 40.0),
            stroke: 0xFFFF_FFFF,
            stroke_width: 2.0,
            line_style: LineStyle::Solid,
            shape: Shape::Text {
                text: "hi".to_string(),
                font_size: TEXT_FONT_SIZE,
                frame: TextFrame::Rect,
                tail: None,
                corner_radius: 8.0,
                outline_width: 3.0,
                outline_color: 0xFF00_0000,
            },
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
        };
        let scaled = el.scaled(2.0);
        match &scaled.shape {
            Shape::Text {
                corner_radius,
                outline_width,
                ..
            } => {
                assert_eq!(*corner_radius, 16.0);
                assert_eq!(*outline_width, 6.0);
            }
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn dragged_bubble_asks_to_edit_that_element() {
        let mut s = Session::new();
        s.tool = Tool::SpeechBubble;
        s.pointer_pressed(pt(10.0, 10.0));
        s.pointer_moved(pt(120.0, 60.0));
        let press = s.pointer_released();
        let id = s.elements.last().expect("bubble added").id;
        assert_eq!(press, PressKind::EditText(id));
        // 其他图形松开不要求输入。
        s.tool = Tool::Rect;
        s.pointer_pressed(pt(200.0, 10.0));
        s.pointer_moved(pt(260.0, 60.0));
        assert_eq!(s.pointer_released(), PressKind::Capture);
    }

    #[test]
    fn text_tool_never_creates_a_tail() {
        let mut s = Session::new();
        s.tool = Tool::Text;
        for frame in TextFrame::ALL {
            s.text_frame = frame;
            s.add_text(pt(10.0, 10.0), "hi");
            match &s.elements.last().expect("text added").shape {
                Shape::Text { frame: f, tail, .. } => {
                    assert!(tail.is_none(), "{frame:?}");
                    assert!(f.is_text_frame(), "{frame:?} -> {f:?}");
                }
                other => panic!("expected text, got {other:?}"),
            }
        }
    }

    #[test]
    fn filled_frame_text_picks_a_contrasting_colour() {
        let red = 0xFFE5_3935;
        let yellow = 0x80FF_EB3B;
        // 无填充 / 纯文字：保持描边色。
        assert_eq!(text_argb(red, TextFrame::Rect, None), red);
        assert_eq!(text_argb(red, TextFrame::None, Some(red)), red);
        // 深色填充配白字，浅色填充配黑字，透明度沿用描边。
        assert_eq!(text_argb(red, TextFrame::Rect, Some(red)), 0xFFFF_FFFF);
        assert_eq!(
            text_argb(yellow, TextFrame::Ellipse, Some(yellow)),
            0x8000_0000
        );
        assert_ne!(text_argb(red, TextFrame::Rect, Some(red)), red);
    }
}
