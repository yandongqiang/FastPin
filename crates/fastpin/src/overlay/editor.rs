//! Annotation document, history, and pointer FSM.
//! Ported from C# EditorHistory / OverlayAnnotationController.

use crate::geom::{Point, Rect};

pub const DEFAULT_STROKE_WIDTH: f64 = 4.0;
pub const DEFAULT_MOSAIC_BLOCK: i32 = 16;
/// Physical px; the overlay draft and the export raster both use it.
pub const TEXT_FONT_SIZE: f64 = 20.0;
/// Default radius of a badge (number bubble) in image px.
pub const BADGE_RADIUS: f64 = 20.0;
/// Numeral size at `BADGE_FONT_REF_RADIUS`, in image px.
pub const BADGE_FONT_SIZE: f64 = 14.0;
/// Kept at the old 12 px badge radius so enlarging the default bubble also
/// enlarges its numeral instead of leaving a small digit in a big disc.
const BADGE_FONT_REF_RADIUS: f64 = 12.0;
/// Default corner radius of framed text / rectangular bubble bodies, in image px.
pub const DEFAULT_CORNER_RADIUS: f64 = 8.0;

/// Numeral size for a bubble of `radius`, so the digit grows with the disc.
pub fn badge_font_size(radius: f64) -> f64 {
    BADGE_FONT_SIZE * (radius.max(1.0) / BADGE_FONT_REF_RADIUS)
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
    #[cfg(test)]
    pub const ALL: [Self; 3] = [Self::Solid, Self::Dashed, Self::Cloud];

    #[cfg(test)]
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
    #[cfg(test)]
    pub const ALL: [Self; 4] = [Self::Start, Self::End, Self::Both, Self::Neither];

    #[cfg(test)]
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
    #[cfg(test)]
    pub const ALL: [Self; 3] = [Self::Filled, Self::Open, Self::Bar];

    #[cfg(test)]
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
    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            super::toolbar::PROP_BADGE_FILLED => Self::Filled,
            super::toolbar::PROP_BADGE_HOLLOW => Self::Hollow,
            super::toolbar::PROP_BADGE_SQUARE => Self::Square,
            _ => return None,
        })
    }
}

/// 文字标注的主体形状，复用元素的 `stroke` / `stroke_width` / `line_style` /
/// `stroke_enabled` / `fill`，与图形工具的样式保持一致。
///
/// 「是不是气泡」不由这里决定，而由 `Shape::Text::tails` 是否为 `Some` 决定
/// （见 `text_is_bubble`）：
/// - 文字工具：`None` / `Rect` / `Ellipse` / `Diamond`，`tails` 恒为 `None`；
/// - 气泡工具：`Rect` / `Ellipse` / `Diamond` / `ThoughtBubble`，`tails` 恒为
///   `Some`（可以有 0 到多条尾巴）。`ThoughtBubble`（云朵主体）配圆点尾巴，其余主体配三角尾巴。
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
    #[cfg(test)]
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "无边框",
            Self::Rect => "矩形边框",
            Self::Ellipse => "椭圆边框",
            Self::Diamond => "菱形边框",
            Self::ThoughtBubble => "云朵气泡",
        }
    }

    #[cfg(test)]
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
}

/// 文字元素是不是气泡：是气泡工具画的（`tails` 为 `Some`，尾巴可以全删光）
/// 且有主体。`frame == None` 却是气泡的数据不该出现；万一出现也按纯文字
/// 处理，不画尾巴、不露手柄。
pub fn text_is_bubble(frame: TextFrame, tails: Option<&Vec<BubbleTail>>) -> bool {
    tails.is_some() && frame != TextFrame::None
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

/// 某个文字元素当前应该用的文字颜色：用户选了文字颜色就用它（透明度
/// 仍跟描边色走，和透明度滑块一致）；「自动」时按 `text_argb`。
pub fn element_text_argb(el: &Element) -> u32 {
    match &el.shape {
        Shape::Text { attrs, .. } if attrs.color.is_some() => {
            let rgb = attrs.color.unwrap_or_default() & 0x00FF_FFFF;
            (el.stroke & 0xFF00_0000) | rgb
        }
        Shape::Text { frame, .. } => text_argb(el.stroke, *frame, el.fill),
        _ => el.stroke,
    }
}

/// 文字样式：粗体、多行对齐、文字颜色。字号在 `Shape::Text::font_size`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextAttrs {
    pub bold: bool,
    /// 默认左对齐（同 Snow Shot）；单行纯文字三种对齐看起来一样。
    pub align: TextAlign,
    /// 文字颜色 RGB（只用低 24 位）；`None` 为「自动」：纯文字跟描边色，
    /// 带填充的文字框按填充亮度取黑 / 白（`text_argb`）。
    pub color: Option<u32>,
}

impl Default for TextAttrs {
    fn default() -> Self {
        Self {
            bold: false,
            align: TextAlign::Left,
            color: None,
        }
    }
}

/// 字号夹到文字样式弹窗的滑块范围，取整。
fn clamp_font_size(size: f64) -> f64 {
    let size = if size.is_finite() {
        size
    } else {
        TEXT_FONT_SIZE
    };
    size.round()
        .clamp(super::toolbar::TEXT_FONT_MIN, super::toolbar::TEXT_FONT_MAX)
}

fn align_from_setting(a: crate::config::TextAlignSetting) -> TextAlign {
    use crate::config::TextAlignSetting as A;
    match a {
        A::Left => TextAlign::Left,
        A::Center => TextAlign::Center,
        A::Right => TextAlign::Right,
    }
}

fn align_to_setting(a: TextAlign) -> crate::config::TextAlignSetting {
    use crate::config::TextAlignSetting as A;
    match a {
        TextAlign::Left => A::Left,
        TextAlign::Center => A::Center,
        TextAlign::Right => A::Right,
    }
}

fn frame_from_setting(f: crate::config::TextFrameSetting) -> TextFrame {
    use crate::config::TextFrameSetting as F;
    match f {
        F::None => TextFrame::None,
        F::Rect => TextFrame::Rect,
        F::Ellipse => TextFrame::Ellipse,
        F::Diamond => TextFrame::Diamond,
    }
}

/// 只有文字边框能写进 `frame`；会话里不会出现别的值，万一出现按无边框存。
fn frame_to_setting(f: TextFrame) -> crate::config::TextFrameSetting {
    use crate::config::TextFrameSetting as F;
    match f {
        TextFrame::Rect => F::Rect,
        TextFrame::Ellipse => F::Ellipse,
        TextFrame::Diamond => F::Diamond,
        TextFrame::None | TextFrame::ThoughtBubble => F::None,
    }
}

fn body_from_setting(b: crate::config::BubbleBodySetting) -> TextFrame {
    use crate::config::BubbleBodySetting as B;
    match b {
        B::Rect => TextFrame::Rect,
        B::Ellipse => TextFrame::Ellipse,
        B::Diamond => TextFrame::Diamond,
        B::Thought => TextFrame::ThoughtBubble,
    }
}

/// 气泡主体没有「无边框」；会话里不会出现，万一出现按矩形存。
fn body_to_setting(b: TextFrame) -> crate::config::BubbleBodySetting {
    use crate::config::BubbleBodySetting as B;
    match b {
        TextFrame::Ellipse => B::Ellipse,
        TextFrame::Diamond => B::Diamond,
        TextFrame::ThoughtBubble => B::Thought,
        TextFrame::None | TextFrame::Rect => B::Rect,
    }
}

/// 气泡尾巴：尖端 + 基部宽度，几何见 `bubble`。基部不存，由主体轮廓和
/// 「中心 → 尖端」方向算出来，所以根部始终贴着主体、两条腰与主体无缝相接。
pub use super::bubble::BubbleTail;
pub use super::bubble::TextAlign;
use super::bubble::{self, Body, BodyShape, Font, MeasureFn, TextLayout};

impl TextFrame {
    /// 对应的几何主体形状；纯文字没有主体。
    pub fn body_shape(self) -> Option<BodyShape> {
        Some(match self {
            Self::None => return None,
            Self::Rect => BodyShape::Rect,
            Self::Ellipse => BodyShape::Ellipse,
            Self::Diamond => BodyShape::Diamond,
            Self::ThoughtBubble => BodyShape::Cloud,
        })
    }
}

/// 带框文字 / 气泡的主体；纯文字和其他元素返回 `None`。
pub fn text_body(el: &Element) -> Option<Body> {
    match &el.shape {
        Shape::Text {
            frame,
            corner_radius,
            ..
        } => Some(Body::new(el.bounds, frame.body_shape()?, *corner_radius)),
        _ => None,
    }
}

/// 第一条可见尾巴（测试用）。
#[cfg(test)]
pub fn visible_tail(el: &Element) -> Option<&BubbleTail> {
    visible_tails(el).first()
}

/// 元素是不是气泡（选中时有尾巴控制点和「加尾巴」控制点）。
pub fn is_bubble(el: &Element) -> bool {
    matches!(&el.shape, Shape::Text { frame, tails, .. } if text_is_bubble(*frame, tails.as_ref()))
}

/// 元素上真正参与绘制的尾巴：只有气泡（有主体）才有，非气泡为空。
pub fn visible_tails(el: &Element) -> &[BubbleTail] {
    match &el.shape {
        Shape::Text {
            frame,
            tails: Some(tails),
            ..
        } if *frame != TextFrame::None => tails,
        _ => &[],
    }
}

/// 主体 + 尾巴的展平几何（预览、导出、命中共用）。
pub fn text_geometry(el: &Element) -> Option<bubble::Geometry> {
    let body = text_body(el)?;
    let width = if el.stroke_enabled {
        el.stroke_width
    } else {
        0.0
    };
    Some(bubble::geometry(&body, visible_tails(el), width))
}

/// 文字的一行：内容、锚点 x、顶边 y。x 的含义随 `align`：左对齐是行左边，
/// 居中是行中心，右对齐是行右边（`bubble::align_anchor`）。
#[derive(Clone, Debug, PartialEq)]
pub struct TextPlacement {
    pub lines: Vec<(String, f64, f64)>,
    pub line_height: f64,
    /// 带框文字的内容框 `(left, width)`；纯文字为 None。
    pub content: Option<(f64, f64)>,
    pub align: TextAlign,
}

impl TextPlacement {
    /// 空文字时插入点的锚点：带框在内容框里按对齐取 x、垂直居中；纯文字
    /// 在外接框里按对齐取 x、贴顶边。
    pub fn empty_anchor(&self, bounds: Rect) -> Point {
        match self.content {
            Some((left, width)) => Point {
                x: bubble::align_anchor(left, width, self.align),
                y: bounds.y + (bounds.height - self.line_height) / 2.0,
            },
            None => Point {
                x: bubble::align_anchor(bounds.x, bounds.width, self.align),
                y: bounds.y,
            },
        }
    }
}

/// 文字元素每一行的落点，预览（GPUI）和导出（DirectWrite）都按它逐行画，
/// 所以两边换行位置一致。
pub fn text_placement(el: &Element) -> Option<TextPlacement> {
    let Shape::Text {
        text,
        font_size,
        layout,
        outline_width,
        attrs,
        ..
    } = &el.shape
    else {
        return None;
    };
    // 老数据 / 测试数据没有排版结果：按原文换行，行高 1.33em。
    let fallback;
    let layout = if layout.lines.is_empty() && !text.is_empty() {
        fallback = TextLayout {
            lines: text.split('\n').map(str::to_string).collect(),
            line_height: font_size * 1.33,
        };
        &fallback
    } else {
        layout
    };
    let stroke = if el.stroke_enabled {
        el.stroke_width
    } else {
        0.0
    };
    let body = text_body(el);
    let framed = body.as_ref().map(|b| (b, stroke, *outline_width));
    let origins = bubble::line_origins(el.bounds, framed, layout, attrs.align);
    let content = body.map(|b| {
        let c = bubble::content_rect(&b, stroke, *outline_width);
        (c.x, c.width)
    });
    Some(TextPlacement {
        lines: origins
            .into_iter()
            .map(|(l, x, y)| (l.to_string(), x, y))
            .collect(),
        line_height: layout.line_height,
        content,
        align: attrs.align,
    })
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
        /// 气泡尾巴：气泡为 `Some`（0 到多条，后加的画在上面），文字工具的
        /// 纯文字 / 带框文字为 `None`。
        tails: Option<Vec<BubbleTail>>,
        /// 矩形 / 菱形主体（带框文字和气泡）的圆角半径，image px；0 为直角。
        /// 菱形实际生效值另有上限，见 `bubble::Body::effective_radius`。
        corner_radius: f64,
        /// 文字轮廓宽度，image px；0 表示不画轮廓。
        outline_width: f64,
        /// 文字轮廓颜色，ARGB。
        outline_color: u32,
        /// 排版结果（换行后的行 + 行高）。预览和导出逐行照画。
        layout: TextLayout,
        /// 粗体 / 对齐 / 文字颜色。
        attrs: TextAttrs,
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
    /// 旋转角（弧度，顺时针为正，绕 `bounds` 中心）。只有矩形 / 椭圆存这个
    /// 角度，`bounds` 仍是未旋转的本地框（Snow Shot 的 center + size +
    /// rotation 模型）；箭头、直线、画笔、马赛克旋转时直接转点，角度保持 0。
    /// 0 时所有几何、命中和导出与没有旋转前逐字节相同。
    pub rotation: f64,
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
            Shape::Text {
                tails: Some(tails), ..
            } => {
                for t in tails {
                    t.move_by(dx, dy);
                }
            }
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
                tails,
                corner_radius,
                outline_width,
                layout,
                ..
            } => {
                *font_size *= k;
                *corner_radius *= k;
                *outline_width *= k;
                layout.scaled(k);
                for t in tails.iter_mut().flatten() {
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
            // 带框文字 / 气泡：主体、尾巴、思考圆点都能抓；纯文字只看外接框。
            // frame=None 的陈旧尾巴不参与（`visible_tails` 已过滤）。
            Shape::Text { .. } => match text_body(self) {
                Some(body) => {
                    self.bounds.contains(p) || bubble::hit(&body, visible_tails(self), p, 4.0)
                }
                None => self.bounds.contains(p),
            },
            // 存了角度的矩形 / 椭圆：把点转回本地框再判断。
            Shape::Rect | Shape::Ellipse if self.rotation != 0.0 => self
                .bounds
                .contains(rotate_point(p, rect_center(self.bounds), -self.rotation)),
            _ => self.bounds.contains(p),
        }
    }
}

/// 尾巴控制点命中；返回 `None` 表示不在任何控制点上。顺序：尖端（后加的
/// 尾巴优先）→ 基部（两个基部都改同一个宽度）→「加尾巴」控制点。
/// 「加尾巴」时返回的 `index` 是新尾巴将要占的位置（`tails.len()`）。
/// `view` 是宿主的可见区域（见 `bubble::add_tail_anchor`），与绘制用的同一个。
pub fn tail_drag_at(el: &Element, p: Point, tol: f64, view: Option<Rect>) -> Option<BubbleDrag> {
    if !is_bubble(el) {
        return None;
    }
    let tails = visible_tails(el);
    let near = |q: Point| (p.x - q.x).hypot(p.y - q.y) <= tol;
    let drag = |kind, index| {
        Some(BubbleDrag {
            id: el.id,
            kind,
            index,
            original: tails.to_vec(),
            deleted: false,
        })
    };
    if let Some(i) = tails.iter().rposition(|t| near(t.tip)) {
        return drag(BubbleDragKind::TailTip, i);
    }
    let bases = tail_bases(el);
    if let Some(i) = bases
        .iter()
        .rposition(|b| b.is_some_and(|[b1, b2]| near(b1) || near(b2)))
    {
        return drag(BubbleDragKind::TailBase, i);
    }
    if near(bubble::add_tail_anchor(el.bounds, view)) {
        return drag(BubbleDragKind::AddTail, tails.len());
    }
    None
}

/// 尾巴基部（`text_geometry(el).bases`），按元素内容缓存一份（B11）：选中
/// 气泡时每帧都要画控制点，整套气泡几何（轮廓合并、云朵弧）不必每帧重算。
/// 键是元素本身，任何改动（文字、样式、尾巴、移动）都让它失效；每线程一份，
/// 只存最近一个元素（同一时刻只有一个选中气泡）。
type TailBases = Vec<Option<[Point; 2]>>;

fn tail_bases(el: &Element) -> TailBases {
    thread_local! {
        static BASES: std::cell::RefCell<Option<(Element, TailBases)>> =
            const { std::cell::RefCell::new(None) };
    }
    BASES.with(|slot| {
        if let Some((key, bases)) = slot.borrow().as_ref()
            && key == el
        {
            return bases.clone();
        }
        let bases = text_geometry(el).map(|g| g.bases).unwrap_or_default();
        *slot.borrow_mut() = Some((el.clone(), bases.clone()));
        bases
    })
}

/// 选中气泡的尾巴控制点位置（每条尾巴的尖端 + 两个基部；尾巴藏进主体时
/// 没有基部）。
pub fn tail_handles(el: &Element) -> Vec<Point> {
    let tails = visible_tails(el);
    let bases = tail_bases(el);
    let mut pts = Vec::with_capacity(tails.len() * 3);
    for (t, b) in tails.iter().zip(bases) {
        pts.push(t.tip);
        if let Some([b1, b2]) = b {
            pts.push(b1);
            pts.push(b2);
        }
    }
    pts
}

/// 选中气泡的「加尾巴」控制点；非气泡为 `None`。`view` 同 `tail_drag_at`。
pub fn add_tail_handle(el: &Element, view: Option<Rect>) -> Option<Point> {
    is_bubble(el).then(|| bubble::add_tail_anchor(el.bounds, view))
}

// ---- rotation ---------------------------------------------------------------

/// 旋转控制点离元素外框（未旋转的本地框）顶边的距离，image px。和「加尾巴」
/// 控制点的 22px 同一量级（Snow Shot：选择框 padding + 20px）。
pub const ROTATE_HANDLE_GAP: f64 = 24.0;
/// 按住 Shift 旋转时吸附的角度步长（Snow Shot `SHIFT_LOCKING_ANGLE` = π/12）。
pub const ROTATE_SNAP: f64 = std::f64::consts::PI / 12.0;

/// 把角度规范到 (-π, π]，避免一直转下去角度无限增长。
pub fn normalize_rotation(a: f64) -> f64 {
    let tau = std::f64::consts::TAU;
    let r = a.rem_euclid(tau);
    if r > std::f64::consts::PI { r - tau } else { r }
}

/// 绕 `c` 旋转 `angle` 弧度（屏幕坐标 y 向下，正角度顺时针）。
pub fn rotate_point(p: Point, c: Point, angle: f64) -> Point {
    let (sin, cos) = angle.sin_cos();
    let (dx, dy) = (p.x - c.x, p.y - c.y);
    Point {
        x: c.x + dx * cos - dy * sin,
        y: c.y + dx * sin + dy * cos,
    }
}

fn rect_center(r: Rect) -> Point {
    Point {
        x: r.x + r.width / 2.0,
        y: r.y + r.height / 2.0,
    }
}

/// 元素旋转时绕的中心：外框中心。
pub fn rotation_center(el: &Element) -> Point {
    rect_center(el.bounds)
}

/// 本 v1 能旋转的元素：矩形 / 椭圆存角度；箭头、直线、画笔（含荧光笔）、
/// 马赛克直接转点。文字 / 气泡 / 序号 / 聚光灯不旋转（预览文字是 GPUI div，
/// 不能旋转；见 phase3-rotation-plan.md）。
pub fn is_rotatable(el: &Element) -> bool {
    matches!(
        el.shape,
        Shape::Rect
            | Shape::Ellipse
            | Shape::Arrow { .. }
            | Shape::Line { .. }
            | Shape::Pen { .. }
            | Shape::PolylineArrow { .. }
            | Shape::CurveArrow { .. }
            | Shape::Mosaic { .. }
    )
}

/// 存了角度的元素（矩形 / 椭圆，角度非 0）的四个角（顺时针，从左上开始），
/// 已转到画布坐标。用于命中、选中框和导出轮廓。
pub fn rotated_corners(bounds: Rect, angle: f64) -> [Point; 4] {
    let c = rect_center(bounds);
    [
        Point {
            x: bounds.x,
            y: bounds.y,
        },
        Point {
            x: bounds.x + bounds.width,
            y: bounds.y,
        },
        Point {
            x: bounds.x + bounds.width,
            y: bounds.y + bounds.height,
        },
        Point {
            x: bounds.x,
            y: bounds.y + bounds.height,
        },
    ]
    .map(|p| rotate_point(p, c, angle))
}

/// `base` 整体转 `delta` 弧度后的元素。矩形 / 椭圆只改角度（外框不变）；
/// 点构成的元素把点绕 `base` 外框中心转过去，再按点重算外框，角度不变。
/// `delta == 0` 时原样返回。
pub fn rotated(base: &Element, delta: f64) -> Element {
    let mut el = base.clone();
    if delta == 0.0 {
        return el;
    }
    let c = rotation_center(base);
    match &mut el.shape {
        Shape::Rect | Shape::Ellipse => {
            el.rotation = normalize_rotation(base.rotation + delta);
            if el.rotation.abs() < 1e-9 {
                el.rotation = 0.0;
            }
        }
        Shape::Arrow { start, end, .. } | Shape::Line { start, end } => {
            *start = rotate_point(*start, c, delta);
            *end = rotate_point(*end, c, delta);
            el.bounds = rect_from_points(*start, *end);
        }
        Shape::Pen { points }
        | Shape::Mosaic { points, .. }
        | Shape::PolylineArrow { points, .. }
        | Shape::CurveArrow { points, .. } => {
            for p in points.iter_mut() {
                *p = rotate_point(*p, c, delta);
            }
            recalc_path_bounds(&mut el);
        }
        _ => {}
    }
    el
}

/// 旋转控制点：外框顶边中点上方 `ROTATE_HANDLE_GAP`，随元素角度一起转。
/// 上方超出宿主可见区（`view`，留 10px 边距）而下方放得下时放到底边下方，
/// 和「加尾巴」控制点一样；两边都放不下仍放上方。不能旋转的元素为 `None`。
pub fn rotate_handle(el: &Element, view: Option<Rect>) -> Option<Point> {
    if !is_rotatable(el) {
        return None;
    }
    let c = rotation_center(el);
    let reach = el.bounds.height / 2.0 + ROTATE_HANDLE_GAP;
    let above = rotate_point(
        Point {
            x: c.x,
            y: c.y - reach,
        },
        c,
        el.rotation,
    );
    let Some(v) = view else {
        return Some(above);
    };
    let inside = |p: Point| {
        const MARGIN: f64 = 10.0;
        p.x >= v.x + MARGIN
            && p.x <= v.x + v.width - MARGIN
            && p.y >= v.y + MARGIN
            && p.y <= v.y + v.height - MARGIN
    };
    if inside(above) {
        return Some(above);
    }
    let below = rotate_point(
        Point {
            x: c.x,
            y: c.y + reach,
        },
        c,
        el.rotation,
    );
    Some(if inside(below) { below } else { above })
}

/// 拖动旋转控制点时，指针相对中心转过的角度（弧度）。
fn pointer_angle(c: Point, p: Point) -> f64 {
    (p.y - c.y).atan2(p.x - c.x)
}

/// 一次旋转手势：按下控制点时的元素快照、中心和指针角度。
#[derive(Clone, Debug, PartialEq)]
pub struct RotateDrag {
    pub id: u64,
    pub original: Element,
    center: Point,
    start_angle: f64,
}

/// 手势里的旋转增量：Shift 时把元素的**最终角度**吸附到 15° 的整数倍
/// （Snow Shot `lock_rotation_to_discrete_angle`，作用在原角度 + 增量上）。
/// 点构成的元素没有存角度（原角度视为 0），吸附的就是转过的角度。
pub fn rotation_delta(original: f64, raw_delta: f64, snap: bool) -> f64 {
    if !snap {
        return raw_delta;
    }
    let total = original + raw_delta;
    (total / ROTATE_SNAP).round() * ROTATE_SNAP - original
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

thread_local! {
    static STYLE_GESTURE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// 一次滑块拖动开始（属性栏滑块按下时调用）。之后的样式替换只和同一次拖动
/// 的替换合并：两次分开的拖动、或换了一个滑块，各是一条撤销记录。
pub fn begin_style_gesture() {
    STYLE_GESTURE.with(|g| g.set(g.get().wrapping_add(1)));
}

fn current_style_gesture() -> u64 {
    STYLE_GESTURE.with(|g| g.get())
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
        before: Vec<BubbleTail>,
        after: Vec<BubbleTail>,
    },
    /// 整个元素替换（文字提交、改已选元素的样式）。同一次滑块拖动
    /// （`gesture` 相同）里的连续替换合并成一条撤销记录；`None` 不合并。
    Replace {
        id: u64,
        before: Box<Element>,
        after: Box<Element>,
        gesture: Option<u64>,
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

    /// 执行一条替换；和栈顶同一元素、同一次滑块拖动的替换合成一条（保留
    /// 最早的 before）。合并后若前后相同（滑块拖回原值），整条记录弹掉，
    /// 不留一次「什么都不变」的撤销。
    fn execute_replace(
        &mut self,
        doc: &mut Vec<Element>,
        id: u64,
        before: Element,
        after: Element,
        coalesce: bool,
    ) {
        let gesture = coalesce.then(current_style_gesture);
        if let Some(g) = gesture
            && let Some(Command::Replace {
                id: top,
                before: top_before,
                after: top_after,
                gesture: Some(top_gesture),
            }) = self.undo.last_mut()
            && *top == id
            && *top_gesture == g
        {
            let unchanged = **top_before == after;
            **top_after = after.clone();
            put_element(doc, after);
            if unchanged {
                self.undo.pop();
            }
            self.redo.clear();
            return;
        }
        self.execute(
            doc,
            Command::Replace {
                id,
                before: Box::new(before),
                after: Box::new(after),
                gesture,
            },
        );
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
            if let Some(el) = doc.iter_mut().find(|e| e.id == *id)
                && let Shape::Text { tails: Some(t), .. } = &mut el.shape
            {
                t.clone_from(target);
            }
        }
        Command::Replace { before, after, .. } => {
            let target = if undo { before } else { after };
            put_element(doc, (**target).clone());
        }
    }
}

/// 按 id 原地替换元素；不存在时追加。
fn put_element(doc: &mut Vec<Element>, el: Element) {
    match doc.iter_mut().find(|e| e.id == el.id) {
        Some(slot) => *slot = el,
        None => doc.push(el),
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
    /// 拖尖端：改方向和长度，根部沿主体轮廓滑动。
    TailTip,
    /// 拖基部：改尾巴根部宽度。
    TailBase,
    /// 按下「加尾巴」控制点：在控制点处加一条尾巴并接着拖它的尖端。
    AddTail,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BubbleDrag {
    pub id: u64,
    pub kind: BubbleDragKind,
    /// 拖的是第几条尾巴（`AddTail` 时是新尾巴的位置）。
    pub index: usize,
    /// 拖动开始时的全部尾巴，用于撤销/重做。
    pub original: Vec<BubbleTail>,
    /// 这次拖动里尖端被拖进主体、尾巴已删掉：之后的移动不再生效。
    pub deleted: bool,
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
    /// 当前正在拖动的旋转控制点（与整体移动、尾巴拖动互斥）。
    pub rotate: Option<RotateDrag>,
    /// 宿主在每次指针移动前写入的 Shift 状态：旋转时按住 Shift 吸附 15°。
    pub shift: bool,
    /// 宿主里标注实际可见的区域（edit 坐标）：截图是选区，贴图是整组画布；
    /// `None` 不限制。宿主每帧渲染时写入，「加尾巴」控制点据此决定放在
    /// 主体下方还是上方，绘制和按下命中读的是同一个值。
    pub view: Option<Rect>,
    /// Defaults for new elements, snapshotted from settings when the session
    /// starts so a mid-capture settings edit cannot change the tool under the
    /// user's hand.
    /// The colour popup writes this mid-session; the settings value only seeds it.
    pub stroke: u32,
    /// Line style applied to newly created elements.
    pub line_style: LineStyle,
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
    /// 新建文字 / 气泡的字号，image px。
    pub text_font_size: f64,
    /// 新建文字 / 气泡的粗体、对齐、文字颜色（默认：常规、左对齐、自动）。
    pub text_attrs: TextAttrs,
    /// 文字标注的边框形态，见 `TextFrame`。
    pub text_frame: TextFrame,
    /// 气泡工具的主体形态：新建气泡用这个，与 `text_frame` 互不影响；
    /// 选中气泡时改主体也作用到这个气泡上（`styled`）。
    pub bubble_body: TextFrame,
    /// 会话开始时的文字默认样式（已按编辑器范围规范化）。结束时只把相对它
    /// 改过的项写回配置，期间设置窗口改的其它项不会被本会话的旧值冲掉。
    pub text_style_base: crate::config::TextStyle,
    mosaic_block: i32,
    /// Rect or Ellipse cutout for newly drawn spotlights.
    pub spotlight_kind: SpotlightKind,
    /// 文字测量：正式构建用 DirectWrite，测试用平台无关的估算。
    pub measure: MeasureFn,
    /// 正在输入的文字元素（见 `start_text_at` / `start_text_edit`）。
    editing: Option<TextEdit>,
    /// 按下落在已有元素上：拖动即整体移动（选择工具、气泡工具共用）。
    moving: bool,
    /// 按下的是已经选中的文字元素：松开时没拖动就重新编辑它。
    reedit: Option<u64>,
    /// 按住鼠标期间手势已被撤销 / 重做 / 清空 / 切工具收尾：直到真正松开
    /// 前，宿主不得用 `resume_press` 在按下点重新开始一次手势。
    press_settled: bool,
}

/// 一次文字输入：目标元素 + 开始前的快照（新建的文字没有快照）。
#[derive(Clone, Debug)]
struct TextEdit {
    id: u64,
    base: Option<Element>,
    /// 排版的起点：已有元素用它原来的外接框，新建文字用点击处 1×1。
    base_bounds: Rect,
}

#[cfg(not(test))]
fn default_measure() -> MeasureFn {
    super::text_raster::measure
}

#[cfg(test)]
fn default_measure() -> MeasureFn {
    bubble::estimate_measure
}

/// 文字元素按当前文字重新排版：带框文字 / 气泡按 Snow Shot 的约束换行并
/// 让主体从左上角长大（只长不缩，起点是 `base_bounds`）；纯文字外接框就是
/// 文字本身。尖端是绝对坐标，主体长大时尾巴尖不动——除非它会被长大的主体
/// 吞掉（见 `keep_tails_outside`）。
pub fn refit_text(el: &mut Element, base_bounds: Rect, measure: MeasureFn) {
    let stroke = if el.stroke_enabled {
        el.stroke_width
    } else {
        0.0
    };
    let Shape::Text {
        text,
        font_size,
        frame,
        tails,
        corner_radius,
        outline_width,
        layout,
        attrs,
        ..
    } = &mut el.shape
    else {
        return;
    };
    let tailless = tails.is_none();
    let font = Font {
        size: *font_size,
        bold: attrs.bold,
    };
    // 没有尾巴的文字（纯文字、文字工具放的带框文字）外接框完全由文字决定：
    // 从左上角的 1×1 起排，字号调小 / 取消粗体 / 删字后框也跟着缩回去。
    // 拖出的气泡保持用户拖出的主体，只长不缩。
    let base_bounds = if tailless {
        Rect::new(base_bounds.x, base_bounds.y, 1.0, 1.0)
    } else {
        base_bounds
    };
    let fitted = match frame.body_shape() {
        Some(shape) => bubble::fit_text(
            &Body::new(base_bounds, shape, *corner_radius),
            stroke,
            *outline_width,
            font,
            text,
            // 文字工具放的带框文字没有尾巴，宽度跟着文字走；拖出的气泡保持
            // 用户拖出的宽度，在里面换行。
            tailless,
            measure,
        ),
        None => bubble::fit_plain_text(
            Point {
                x: base_bounds.x,
                y: base_bounds.y,
            },
            font,
            text,
            measure,
        ),
    };
    *layout = fitted.layout;
    let before = el.bounds;
    el.bounds = fitted.bounds;
    keep_tails_outside(el, before);
}

/// 主体长大后尖端落进了主体（外接框或主体轮廓内）：尾巴被吞掉、画不出来。
/// 菱形 / 云朵的内容区小，多打几行字就长得很高。
///
/// 打字 / 改样式引起的长大不是用户的手势，所以不像 Snow Shot 那样直接删：
/// 把尖端跟着主体的增长按比例推出去——主体从左上角长大，尖端在原外接框里
/// 的相对位置决定它分到多少增量（在右下方外侧的尖端整份平移，左上方的
/// 不动）。没被吞的尖端一律不动。推完仍落在主体轮廓里（或者改主体形状 /
/// 圆角让尖端落进了主体）的尾巴才删掉（Snow Shot `remove_swallowed_tails`）；
/// 用户可以再从「加尾巴」控制点加回来。
fn keep_tails_outside(el: &mut Element, before: Rect) {
    let after = el.bounds;
    let Some(body) = text_body(el) else {
        return;
    };
    let Shape::Text {
        tails: Some(tails), ..
    } = &mut el.shape
    else {
        return;
    };
    if after != before {
        let swallowed = |p: Point| rect_contains_open(after, p) || body.contains(p);
        let share = |p: f64, start: f64, len: f64| {
            if len > 0.0 {
                ((p - start) / len).clamp(0.0, 1.0)
            } else {
                1.0
            }
        };
        for t in tails.iter_mut().filter(|t| swallowed(t.tip)) {
            t.tip = Point {
                x: t.tip.x
                    + (after.x - before.x)
                    + (after.width - before.width) * share(t.tip.x, before.x, before.width),
                y: t.tip.y
                    + (after.y - before.y)
                    + (after.height - before.height) * share(t.tip.y, before.y, before.height),
            };
        }
    }
    tails.retain(|t| !bubble::swallows(&body, t.tip));
}

/// 点严格在矩形内部（边上不算）。
fn rect_contains_open(r: Rect, p: Point) -> bool {
    p.x > r.x && p.x < r.x + r.width && p.y > r.y && p.y < r.y + r.height
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    pub fn new() -> Self {
        let shot = crate::config::get().screenshot;
        let ann = shot.annotation;
        let ts = shot.text_style;
        let mut session = Self {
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
            rotate: None,
            shift: false,
            view: None,
            stroke: ann.stroke_argb(),
            line_style: LineStyle::Solid,
            stroke_enabled: true,
            fill_enabled: false,
            alpha: 100,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
            stroke_width: ann.clamped_stroke_width(),
            badge_style: BadgeStyle::Filled,
            badge_size: ann.clamped_badge_size(),
            corner_radius: DEFAULT_CORNER_RADIUS,
            text_outline_width: 0.0,
            text_outline_color: 0xFF00_0000,
            text_font_size: TEXT_FONT_SIZE,
            text_attrs: TextAttrs::default(),
            text_frame: TextFrame::None,
            bubble_body: TextFrame::Rect,
            text_style_base: crate::config::TextStyle::default(),
            mosaic_block: ann.clamped_mosaic_block(),
            spotlight_kind: SpotlightKind::default(),
            measure: default_measure(),
            editing: None,
            moving: false,
            reedit: None,
            press_settled: false,
        };
        session.apply_text_style(&ts);
        session.text_style_base = session.text_style_setting();
        session
    }

    /// 把配置里的文字默认样式套到会话上（截图 / 贴图编辑开始时）。越界值夹到
    /// 各自滑块的范围，非法颜色回退「自动」/ 黑色轮廓。只改默认值，不碰元素。
    pub fn apply_text_style(&mut self, ts: &crate::config::TextStyle) {
        use super::toolbar::{CORNER_MAX, CORNER_MIN, TEXT_OUTLINE_MAX, TEXT_OUTLINE_MIN};
        let finite = |v: f64, fallback: f64| if v.is_finite() { v } else { fallback };
        self.corner_radius =
            finite(ts.corner_radius, DEFAULT_CORNER_RADIUS).clamp(CORNER_MIN, CORNER_MAX);
        self.text_outline_width =
            finite(ts.outline_width, 0.0).clamp(TEXT_OUTLINE_MIN, TEXT_OUTLINE_MAX);
        self.text_outline_color = ts.outline_argb();
        self.text_font_size = clamp_font_size(ts.font_size);
        self.text_attrs = TextAttrs {
            bold: ts.bold,
            align: align_from_setting(ts.align),
            color: ts.color_rgb(),
        };
        self.text_frame = frame_from_setting(ts.frame);
        self.bubble_body = body_from_setting(ts.bubble_body);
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
        self.restyle_selected(true);
    }

    /// 调色板选色：改默认描边色，并作用到选中的文字 / 气泡。
    pub fn set_stroke_color(&mut self, argb: u32) {
        self.stroke = argb;
        self.restyle_selected(false);
    }

    /// Set the default stroke width, clamped to the slider's range.
    pub fn set_stroke_width(&mut self, width: f64) {
        self.stroke_width = width.clamp(super::toolbar::STROKE_MIN, super::toolbar::STROKE_MAX);
        self.restyle_selected(true);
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
        self.restyle_selected(true);
    }

    /// Set the glyph outline width, clamped to the properties slider's range.
    pub fn set_text_outline_width(&mut self, width: f64) {
        self.text_outline_width = width.clamp(
            super::toolbar::TEXT_OUTLINE_MIN,
            super::toolbar::TEXT_OUTLINE_MAX,
        );
        self.restyle_selected(true);
    }

    /// Set the glyph outline colour; the alpha byte is respected on export.
    pub fn set_text_outline_color(&mut self, argb: u32) {
        self.text_outline_color = argb;
        self.restyle_selected(false);
    }

    /// 字号（文字样式弹窗的滑块），夹在滑块范围内；作用到选中 / 正在输入的
    /// 文字上，同一次拖动只留一条撤销记录。
    pub fn set_text_font_size(&mut self, size: f64) {
        self.text_font_size = clamp_font_size(size);
        self.restyle_selected(true);
    }

    /// 字号档位按钮（S / M / L / XL）：和滑块同一个范围，但每点一次是一条
    /// 独立的撤销记录，不和前后的拖动或点击合并。
    pub fn set_text_font_size_preset(&mut self, size: f64) {
        self.text_font_size = clamp_font_size(size);
        self.restyle_selected(false);
    }

    /// 当前文字默认样式，写回配置用（`config::save_text_style_edits`）。
    pub fn text_style_setting(&self) -> crate::config::TextStyle {
        crate::config::TextStyle {
            font_size: self.text_font_size,
            bold: self.text_attrs.bold,
            align: align_to_setting(self.text_attrs.align),
            color: crate::config::text_color_string(self.text_attrs.color),
            outline_width: self.text_outline_width,
            outline_color: format!("#{:08X}", self.text_outline_color),
            frame: frame_to_setting(self.text_frame),
            bubble_body: body_to_setting(self.bubble_body),
            corner_radius: self.corner_radius,
        }
    }

    /// 粗体开关。
    pub fn toggle_text_bold(&mut self) {
        self.text_attrs.bold = !self.text_attrs.bold;
        self.restyle_selected(false);
    }

    /// 多行对齐：左 / 中 / 右。
    pub fn set_text_align(&mut self, align: TextAlign) {
        self.text_attrs.align = align;
        self.restyle_selected(false);
    }

    /// 文字颜色：`None` 为「自动」（跟描边色 / 按填充取黑白），`Some` 取 RGB。
    pub fn set_text_color(&mut self, rgb: Option<u32>) {
        self.text_attrs.color = rgb.map(|c| c & 0x00FF_FFFF);
        self.restyle_selected(false);
    }

    /// 当前选中、且可以被属性栏改样式的文字 / 气泡元素 id。
    /// 像 Snow Shot 一样：用选择工具或气泡工具选中后，改形状、描边、填充、
    /// 圆角、轮廓都作用在这个元素上（同时也是之后新建元素的默认值）。
    fn restyle_target(&self) -> Option<u64> {
        if !matches!(self.tool, Tool::Select | Tool::SpeechBubble) {
            return None;
        }
        let id = self.selected_id?;
        self.elements
            .iter()
            .find(|e| e.id == id && matches!(e.shape, Shape::Text { .. }))
            .map(|e| e.id)
    }

    /// 把会话里的样式写到选中的文字 / 气泡上，记一条可撤销的替换。
    /// `coalesce` 用于滑块：同一次拖动只留一条撤销记录。
    ///
    /// 正在输入的元素（不论当前是什么工具）总是改样式的目标，但只就地改
    /// 实时元素、不写历史：文字还没提交，写进历史的「before」会把未提交的
    /// 文字带进撤销链（放弃输入后再撤销，被放弃的字又冒出来）。提交时
    /// `commit_text` 的那一条 Replace 已经包含了这些样式；放弃则一并还原。
    pub fn restyle_selected(&mut self, coalesce: bool) {
        let editing = self
            .editing
            .as_ref()
            .map(|e| (e.id, e.base_bounds))
            .filter(|(id, _)| self.elements.iter().any(|e| e.id == *id));
        let Some(id) = editing.map(|(id, _)| id).or_else(|| self.restyle_target()) else {
            return;
        };
        let Some(before) = self.elements.iter().find(|e| e.id == id).cloned() else {
            return;
        };
        let after = self.styled(&before, editing.map_or(before.bounds, |(_, b)| b));
        if after == before {
            return;
        }
        if editing.is_some() {
            put_element(&mut self.elements, after);
        } else {
            self.history
                .execute_replace(&mut self.elements, id, before, after, coalesce);
        }
    }

    /// `el` 套上会话当前样式并重新排版后的样子。
    fn styled(&self, el: &Element, base_bounds: Rect) -> Element {
        let mut after = el.clone();
        after.stroke = self.stroke_argb();
        after.stroke_width = self.stroke_width;
        after.stroke_enabled = self.stroke_enabled;
        after.line_style = self.line_style;
        after.fill = self.fill_argb();
        if let Shape::Text {
            frame,
            tails,
            corner_radius,
            outline_width,
            outline_color,
            font_size,
            attrs,
            ..
        } = &mut after.shape
        {
            *font_size = self.text_font_size;
            *attrs = self.text_attrs;
            if tails.is_some() {
                if self.bubble_body.is_bubble_body() {
                    *frame = self.bubble_body;
                }
            } else if *frame != TextFrame::None && self.text_frame.is_text_frame() {
                // 已有边框的文字可以换边框形状；纯文字保持纯文字。
                if self.text_frame != TextFrame::None {
                    *frame = self.text_frame;
                }
            }
            *corner_radius = self.corner_radius;
            *outline_width = self.text_outline_width;
            *outline_color = self.text_outline_color;
        }
        refit_text(&mut after, base_bounds, self.measure);
        after
    }

    /// 选中文字 / 气泡时把它的样式读回会话，属性栏显示的就是它的样式，
    /// 接着新建的元素也沿用（Snow Shot 选中元素后工具跟随元素样式）。
    fn adopt_style(&mut self, id: u64) {
        let Some(el) = self.elements.iter().find(|e| e.id == id) else {
            return;
        };
        let Shape::Text {
            frame,
            tails,
            corner_radius,
            outline_width,
            outline_color,
            font_size,
            attrs,
            ..
        } = &el.shape
        else {
            return;
        };
        self.text_font_size = *font_size;
        self.text_attrs = *attrs;
        self.stroke = el.stroke | 0xFF00_0000;
        self.alpha = ((((el.stroke >> 24) & 0xFF) as f64) * 100.0 / 255.0).round() as u8;
        self.stroke_width = el.stroke_width;
        self.stroke_enabled = el.stroke_enabled;
        self.fill_enabled = el.fill.is_some();
        self.line_style = el.line_style;
        self.corner_radius = *corner_radius;
        self.text_outline_width = *outline_width;
        self.text_outline_color = *outline_color;
        if tails.is_some() && frame.is_bubble_body() {
            self.bubble_body = *frame;
        } else if frame.is_text_frame() {
            self.text_frame = *frame;
        }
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

    /// 宿主在拖动中发现会话没有处于按住状态时调用（例如按下发生在别的
    /// 阶段）：在按下点补一次按下。手势已被撤销 / 切工具等收尾时什么都不做，
    /// 否则会在按下点凭空开始新的移动、草稿或擦除。
    pub fn resume_press(&mut self, down: Point) {
        if !self.dragging && !self.press_settled {
            let _ = self.pointer_pressed(down);
        }
    }

    pub fn pointer_pressed(&mut self, pt: Point) -> PressKind {
        self.press = pt;
        self.dragging = true;
        self.press_settled = false;
        self.move_dx = 0.0;
        self.move_dy = 0.0;
        self.moving = false;
        self.reedit = None;
        self.bubble_drag = None;
        self.rotate = None;
        if matches!(self.tool, Tool::Select | Tool::SpeechBubble) {
            let view = self.view;
            // 旋转控制点（选中可旋转元素时出现在它上方）优先于一切。
            if let Some(el) = self
                .selected_id
                .and_then(|id| self.elements.iter().find(|e| e.id == id))
                .filter(|e| {
                    rotate_handle(e, view).is_some_and(|h| (pt.x - h.x).hypot(pt.y - h.y) <= 8.0)
                })
            {
                let center = rotation_center(el);
                crate::perf::log_diag(&format!("pointer_pressed rotate id={}", el.id));
                self.rotate = Some(RotateDrag {
                    id: el.id,
                    original: el.clone(),
                    center,
                    start_angle: pointer_angle(center, pt),
                });
                return PressKind::Capture;
            }
            // 尾巴控制点只在选中的气泡上出现，优先于整体移动。
            if let Some(drag) = self
                .selected_id
                .and_then(|id| self.elements.iter().find(|e| e.id == id))
                .and_then(|e| tail_drag_at(e, pt, 8.0, view))
            {
                crate::perf::log_diag(&format!(
                    "pointer_pressed bubble tail {:?} #{}",
                    drag.kind, drag.index
                ));
                if drag.kind == BubbleDragKind::AddTail {
                    // 像 Snow Shot 一样：按下就在控制点处加一条尾巴，接着拖它的
                    // 尖端；只单击不拖也会留下这条尾巴（控制点在下方时朝下，被挪到上方
                    // 时朝上；一条撤销）。
                    if let Some(el) = self.elements.iter_mut().find(|e| e.id == drag.id) {
                        let bounds = el.bounds;
                        if let Shape::Text {
                            tails: Some(tails), ..
                        } = &mut el.shape
                        {
                            tails.push(bubble::new_tail_at(
                                bounds,
                                bubble::add_tail_anchor(bounds, view),
                            ));
                        }
                    }
                }
                self.bubble_drag = Some(drag);
                return PressKind::Capture;
            }
            // 气泡工具只抓气泡（点空白处照常拖出新气泡）；选择工具抓任何元素。
            let bubble_tool = self.tool == Tool::SpeechBubble;
            let hit = self
                .elements
                .iter()
                .rev()
                .find(|e| e.hit_test(pt) && (!bubble_tool || is_bubble(e)))
                .map(|e| (e.id, matches!(e.shape, Shape::Text { .. })));
            if let Some((id, is_text)) = hit {
                if is_text && self.selected_id == Some(id) {
                    self.reedit = Some(id);
                }
                self.selected_id = Some(id);
                self.moving = true;
                if is_text {
                    self.adopt_style(id);
                }
                crate::perf::log_diag(&format!("pointer_pressed select id={id}"));
                return PressKind::Capture;
            }
            self.selected_id = None;
            if !bubble_tool {
                crate::perf::log_diag("pointer_pressed tool=Select selected=None (no draft)");
                return PressKind::Capture;
            }
        }
        if self.tool == Tool::Text {
            self.dragging = false;
            // 点在已有文字（含带框文字、气泡）上：重新编辑它，而不是叠一段新字。
            if let Some(id) = self
                .elements
                .iter()
                .rev()
                .find(|e| matches!(e.shape, Shape::Text { .. }) && e.hit_test(pt))
                .map(|e| e.id)
            {
                self.selected_id = Some(id);
                crate::perf::log_diag(&format!("pointer_pressed tool=Text re-edit id={id}"));
                return PressKind::EditText(id);
            }
            crate::perf::log_diag("pointer_pressed tool=Text (requests text field, no draft)");
            return PressKind::RequestText;
        }
        if self.tool == Tool::Eraser {
            // 按住期间保持 dragging，直到松开。以前这里立即结束手势，宿主的
            // 拖动路径每收到一次移动就在按下点「补按」一次，把按下点下面
            // 叠着的元素一个接一个全擦掉（截图与贴图两个宿主都会）。
            self.erase_at(pt);
            return PressKind::Capture;
        }
        self.selected_id = None;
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

    /// Removes the topmost element under `pt`, matching the select tool's hit
    /// order. No hit is a no-op.
    fn erase_at(&mut self, pt: Point) {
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
    }

    /// Delete / Backspace without a text draft: removes the selected element
    /// (one undoable `Remove`, same record the eraser writes). Only while the
    /// selection is shown (select / bubble tools) and no press is in flight.
    pub fn delete_selected(&mut self) -> bool {
        if self.dragging || !matches!(self.tool, Tool::Select | Tool::SpeechBubble) {
            return false;
        }
        let Some(id) = self.selected_id else {
            return false;
        };
        if self.editing_id() == Some(id) {
            return false;
        }
        let Some(el) = self.elements.iter().find(|e| e.id == id).cloned() else {
            self.selected_id = None;
            return false;
        };
        crate::perf::log_diag(&format!("delete selected id={id}"));
        self.selected_id = None;
        self.reedit = None;
        self.history
            .execute(&mut self.elements, Command::Remove { id, el });
        true
    }

    pub fn pointer_moved(&mut self, pt: Point) {
        if !self.dragging {
            return;
        }
        // 橡皮擦是单击擦除：按住拖动不再擦别的（也不会落到下面的分支）。
        if self.tool == Tool::Eraser && self.draft.is_none() && !self.moving {
            return;
        }
        if let Some(rot) = self.rotate.as_ref() {
            let raw = pointer_angle(rot.center, pt) - rot.start_angle;
            let delta = rotation_delta(rot.original.rotation, normalize_rotation(raw), self.shift);
            let next = rotated(&rot.original, delta);
            put_element(&mut self.elements, next);
            return;
        }
        if let Some(drag) = self.bubble_drag.as_mut() {
            if drag.deleted {
                return;
            }
            if let Some(el) = self.elements.iter_mut().find(|e| e.id == drag.id) {
                let body = text_body(el);
                if let (
                    Some(body),
                    Shape::Text {
                        tails: Some(tails), ..
                    },
                ) = (body, &mut el.shape)
                    && drag.index < tails.len()
                {
                    match drag.kind {
                        // 尖端拖进主体：删掉这条尾巴（Snow Shot 同款），这次
                        // 拖动剩下的移动不再生效；松开时记一条撤销。
                        BubbleDragKind::TailTip | BubbleDragKind::AddTail => {
                            if bubble::swallows(&body, pt) {
                                tails.remove(drag.index);
                                drag.deleted = true;
                            } else {
                                tails[drag.index].tip = pt;
                            }
                        }
                        BubbleDragKind::TailBase => {
                            let t = &mut tails[drag.index];
                            t.base_width = bubble::base_width_from_point(&body, t, pt);
                        }
                    }
                }
            }
            return;
        }
        if self.moving {
            if let Some(id) = self.selected_id {
                let dx = pt.x - self.press.x;
                let dy = pt.y - self.press.y;
                if let Some(el) = self.elements.iter_mut().find(|e| e.id == id) {
                    el.move_by(dx, dy);
                }
                self.move_dx += dx;
                self.move_dy += dy;
                self.press = pt;
                if self.move_dx.abs() + self.move_dy.abs() > 2.0 {
                    self.reedit = None;
                }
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
            self.press_settled = false;
            return PressKind::Capture;
        }
        self.dragging = false;
        // 旋转：手势中直接改元素，松开时换回快照、记一条整元素替换（一条撤销）。
        if let Some(rot) = self.rotate.take() {
            if let Some(after) = self.elements.iter().find(|e| e.id == rot.id).cloned()
                && after != rot.original
            {
                let id = rot.id;
                self.history
                    .execute_replace(&mut self.elements, id, rot.original, after, false);
            }
            return PressKind::Capture;
        }
        // 气泡尾巴拖动（加 / 拖 / 删）不进入整体移动撤销，只记录全部尾巴的
        // 前后两帧：一次手势一条撤销。
        if let Some(drag) = self.bubble_drag.take() {
            let current = self
                .elements
                .iter()
                .find(|e| e.id == drag.id)
                .and_then(|e| match &e.shape {
                    Shape::Text { tails: Some(t), .. } => Some(t.clone()),
                    _ => None,
                });
            if let Some(after) = current
                && after != drag.original
            {
                if let Some(el) = self.elements.iter_mut().find(|e| e.id == drag.id)
                    && let Shape::Text { tails: Some(t), .. } = &mut el.shape
                {
                    t.clone_from(&drag.original);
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
            return PressKind::Capture;
        }
        if std::mem::take(&mut self.moving) {
            let reedit = self.reedit.take();
            if let Some(id) = self.selected_id
                && (self.move_dx != 0.0 || self.move_dy != 0.0)
            {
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
            // 再次单击已选中的文字 / 气泡（没拖动）：进入文字编辑。
            return match reedit {
                Some(id) => PressKind::EditText(id),
                None => PressKind::Capture,
            };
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
                if is_bubble {
                    // 主体至少容得下一行字（Snow Shot 的文字约束）。拖动中的
                    // 尾巴一直是按拖出范围算的默认尾巴，用户还没动过它；主体
                    // 因此长高后要按长高后的主体重放，否则菱形 / 云朵这类内容
                    // 区小的主体会把尖端吞进主体里。
                    let base = draft.bounds;
                    refit_text(&mut draft, base, self.measure);
                    if let Shape::Text { tails: Some(t), .. } = &mut draft.shape {
                        *t = vec![BubbleTail::default_for(draft.bounds)];
                    }
                }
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
                // 拖出主体后松开：像 Snow Shot 一样选中它并进入文字输入。
                if is_bubble {
                    self.selected_id = Some(id);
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

    // ---- text editing --------------------------------------------------------

    /// 正在输入的文字元素 id。
    pub fn editing_id(&self) -> Option<u64> {
        self.editing.as_ref().map(|e| e.id)
    }

    /// 文字工具在 `pt` 新建一段文字：元素立即进入文档（不进历史），边输入
    /// 边排版；提交时才记一条 `Add`，丢弃则直接移除。
    pub fn start_text_at(&mut self, pt: Point) -> u64 {
        self.abort_text_edit();
        // 文字工具只建纯文字 / 带框文字，从不带尾巴；气泡只由气泡工具创建。
        let frame = if self.text_frame.is_text_frame() {
            self.text_frame
        } else {
            TextFrame::None
        };
        let base_bounds = Rect::new(pt.x, pt.y, 1.0, 1.0);
        let mut el = Element {
            id: self.alloc_id(),
            bounds: base_bounds,
            stroke: self.stroke_argb(),
            stroke_width: self.stroke_width,
            line_style: self.line_style,
            stroke_enabled: self.stroke_enabled,
            fill: self.fill_argb(),
            arrow_ends: self.arrow_ends,
            arrow_head: self.arrow_head,
            shape: Shape::Text {
                text: String::new(),
                font_size: self.text_font_size,
                frame,
                tails: None,
                corner_radius: self.corner_radius,
                outline_width: self.text_outline_width,
                outline_color: self.text_outline_color,
                layout: TextLayout::default(),
                attrs: self.text_attrs,
            },
            rotation: 0.0,
        };
        refit_text(&mut el, base_bounds, self.measure);
        let id = el.id;
        self.elements.push(el);
        self.editing = Some(TextEdit {
            id,
            base: None,
            base_bounds,
        });
        id
    }

    /// 编辑已有文字元素（刚拖出的气泡、再次单击的文字）。返回是否开始。
    pub fn start_text_edit(&mut self, id: u64) -> bool {
        if self.editing_id() == Some(id) {
            return true;
        }
        self.abort_text_edit();
        let Some(el) = self
            .elements
            .iter()
            .find(|e| e.id == id && matches!(e.shape, Shape::Text { .. }))
        else {
            return false;
        };
        self.editing = Some(TextEdit {
            id,
            base_bounds: el.bounds,
            base: Some(el.clone()),
        });
        true
    }

    /// 输入过程中的实时更新：写入（含输入法未上屏的）文字并重新排版，
    /// 主体随文字长大。不进历史。
    pub fn update_text(&mut self, id: u64, text: &str) {
        let Some(edit) = self.editing.as_ref().filter(|e| e.id == id) else {
            return;
        };
        let base_bounds = edit.base_bounds;
        let measure = self.measure;
        if let Some(el) = self.elements.iter_mut().find(|e| e.id == id) {
            if let Shape::Text { text: t, .. } = &mut el.shape {
                if t == text {
                    return;
                }
                *t = text.to_string();
            }
            refit_text(el, base_bounds, measure);
        }
    }

    /// 提交输入。新建的文字：非空才记一条 `Add`。已有元素：记一条
    /// `Replace`（撤销回到输入前，例如刚拖出的空气泡）；纯文字被删空就
    /// 删除元素，气泡被删空保留主体（Snow Shot 的空提交保留气泡）。
    pub fn commit_text(&mut self, id: u64, text: &str) {
        let Some(edit) = self.editing.take().filter(|e| e.id == id) else {
            return;
        };
        let trimmed = text.trim();
        let measure = self.measure;
        let Some(mut el) = self.elements.iter().find(|e| e.id == id).cloned() else {
            return;
        };
        if let Shape::Text { text: t, .. } = &mut el.shape {
            *t = trimmed.to_string();
        }
        refit_text(&mut el, edit.base_bounds, measure);
        let framed = matches!(&el.shape, Shape::Text { frame, .. } if *frame != TextFrame::None);
        match edit.base {
            None => {
                self.elements.retain(|e| e.id != id);
                if !trimmed.is_empty() {
                    self.history.execute(&mut self.elements, Command::Add(el));
                }
            }
            Some(before) => {
                put_element(&mut self.elements, before.clone());
                if trimmed.is_empty() && !framed {
                    self.selected_id = self.selected_id.filter(|s| *s != id);
                    self.history
                        .execute(&mut self.elements, Command::Remove { id, el: before });
                } else if el != before {
                    self.history
                        .execute_replace(&mut self.elements, id, before, el, false);
                }
            }
        }
    }

    /// 放弃输入：新建的文字直接消失，已有元素恢复到输入前。
    pub fn discard_text(&mut self, id: u64) {
        if self.editing_id() == Some(id) {
            self.abort_text_edit();
        }
    }

    fn abort_text_edit(&mut self) {
        let Some(edit) = self.editing.take() else {
            return;
        };
        match edit.base {
            None => self.elements.retain(|e| e.id != edit.id),
            Some(before) => put_element(&mut self.elements, before),
        }
    }

    /// 把文字直接写进已有元素（等价于一次编辑 + 提交）。
    #[cfg(test)]
    pub fn set_text(&mut self, id: u64, text: &str) {
        if self.start_text_edit(id) {
            self.commit_text(id, text);
        }
    }

    /// 在 `pt` 新建一段文字（等价于一次输入 + 提交）；空文字不建。
    pub fn add_text(&mut self, pt: Point, text: &str) {
        let id = self.start_text_at(pt);
        self.commit_text(id, text);
    }

    pub fn undo(&mut self) -> bool {
        self.settle_pointer_gesture();
        self.abort_text_edit();
        self.selected_id = None;
        let did = self.history.undo(&mut self.elements);
        if did {
            self.renumber_badges();
        }
        did
    }

    pub fn redo(&mut self) -> bool {
        self.settle_pointer_gesture();
        self.abort_text_edit();
        self.selected_id = None;
        let did = self.history.redo(&mut self.elements);
        if did {
            self.renumber_badges();
        }
        did
    }

    pub fn clear(&mut self) {
        self.settle_pointer_gesture();
        self.abort_text_edit();
        let snapshot = self.elements.clone();
        self.history
            .execute(&mut self.elements, Command::Clear { snapshot });
        self.selected_id = None;
        self.draft = None;
    }

    /// 正在进行的移动 / 尾巴拖动立即按「松开」收尾，写进历史。撤销、重做、
    /// 清空、切工具都可能在按住鼠标时发生（键盘快捷键 / 工具栏），此时
    /// 元素已经按实时位移挪过了：直接丢掉拖动状态会让这段位移既不在历史
    /// 里、也撤不回去（撤销反而撤掉更早的一步，文档与历史错位）。
    /// 收尾之后随后的真实松开因 `dragging == false` 被忽略。新建中的草稿
    /// 不在这里处理，由调用方决定丢弃还是保留。
    fn settle_pointer_gesture(&mut self) {
        if self.dragging && (self.bubble_drag.is_some() || self.rotate.is_some() || self.moving) {
            // 收尾不是一次「单击」：不要因此进入文字再编辑。
            self.reedit = None;
            self.pointer_released();
            self.press_settled = true;
        } else if self.dragging && self.tool == Tool::Eraser && self.draft.is_none() {
            // 擦除拖动：已擦掉的各自有撤销记录，这里只停止继续擦。
            self.dragging = false;
            self.press_settled = true;
        }
    }

    pub fn cancel_draft(&mut self) {
        if self.dragging {
            // 按住鼠标时切工具：在真正松开前不要用新工具在按下点补按。
            self.press_settled = true;
        }
        self.settle_pointer_gesture();
        self.draft = None;
        self.dragging = false;
        self.bubble_drag = None;
        self.rotate = None;
        self.moving = false;
        self.reedit = None;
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
                font_size: self.text_font_size,
                frame: self.bubble_body,
                tails: Some(vec![BubbleTail::default_for(bounds)]),
                corner_radius: self.corner_radius,
                outline_width: self.text_outline_width,
                outline_color: self.text_outline_color,
                layout: TextLayout::default(),
                attrs: self.text_attrs,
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
            rotation: 0.0,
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
    if let Shape::Text { tails: Some(t), .. } = &mut draft.shape {
        *t = vec![BubbleTail::default_for(draft.bounds)];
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
    #[cfg(test)]
    pub fn neck_width(self) -> f64 {
        dist(self.neck_left, self.neck_right)
    }

    #[cfg(test)]
    pub fn head_width(self) -> f64 {
        dist(self.left, self.right)
    }
}

#[cfg(test)]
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

/// Arrow-head geometry shared by every arrow variant: neck half-width, head
/// length and head base half-width. Sizing the head from the stroke width is
/// what gives the straight arrow its enlarged QQ wedge; routing curve arrows
/// and both-end / open / bar heads through the same function keeps all arrows
/// the same size at a given line width instead of using two unrelated rules.
/// `span` is the shaft length, used only to cap the head on short strokes.
pub fn arrow_head_geometry(stroke: f64, span: f64) -> (f64, f64, f64) {
    let stroke = stroke.max(1.0);
    // Cap the girth against the length, or a short drag yields a head that is far
    // wider than it is long -- a T-bar rather than an arrow.
    let neck_half = ((stroke * 1.6 + 1.5).max(4.0)).min(span * 0.12);
    let head_half = neck_half * 1.85;
    let mut head_len = (neck_half * 2.4).min(span * 0.28);
    head_len = head_len.max(10.0_f64.min(span * 0.45));
    (neck_half, head_len, head_half)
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
    let (neck_half, head_len, head_half) = arrow_head_geometry(stroke, len);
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
        let tail = BubbleTail::default_for(bounds);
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
                tails: Some(vec![tail]),
                corner_radius: DEFAULT_CORNER_RADIUS,
                outline_width: 0.0,
                outline_color: 0xFF00_0000,
                layout: Default::default(),
                attrs: Default::default(),
            },
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
            rotation: 0.0,
        };
        assert_eq!(
            tail_drag_at(&el, tail.tip, 4.0, None).unwrap().kind,
            BubbleDragKind::TailTip
        );
        let handles = tail_handles(&el);
        assert_eq!(handles.len(), 3, "tip + two bases");
        for base in &handles[1..] {
            assert_eq!(
                tail_drag_at(&el, *base, 4.0, None).unwrap().kind,
                BubbleDragKind::TailBase
            );
        }
        assert!(tail_drag_at(&el, pt(500.0, 500.0), 4.0, None).is_none());
    }

    #[test]
    fn dragging_tail_tip_moves_it_and_undo_restores_it() {
        let bounds = Rect::new(0.0, 0.0, 100.0, 30.0);
        let tail = BubbleTail::default_for(bounds);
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
                tails: Some(vec![tail]),
                corner_radius: DEFAULT_CORNER_RADIUS,
                outline_width: 0.0,
                outline_color: 0xFF00_0000,
                layout: Default::default(),
                attrs: Default::default(),
            },
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
            rotation: 0.0,
        });
        // 控制点只在选中的气泡上可拖。
        s.selected_id = Some(1);
        s.pointer_pressed(tail.tip);
        s.pointer_moved(pt(tail.tip.x + 50.0, tail.tip.y + 20.0));
        s.pointer_released();
        let moved = match &s.elements[0].shape {
            Shape::Text {
                tails: Some(ts), ..
            } if ts.len() == 1 => ts[0].tip,
            _ => pt(0.0, 0.0),
        };
        assert_eq!(moved, pt(tail.tip.x + 50.0, tail.tip.y + 20.0));

        assert!(s.undo());
        let restored = match &s.elements[0].shape {
            Shape::Text {
                tails: Some(ts), ..
            } if ts.len() == 1 => ts[0].tip,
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
    fn text_bounds_follow_measured_width_not_bytes() {
        let mut s = Session::new();
        s.add_text(pt(0.0, 0.0), "你好");
        let ascii = {
            let mut t = Session::new();
            t.add_text(pt(0.0, 0.0), "abcd");
            t.elements[0].bounds.width
        };
        // 两个汉字 6 字节、四个拉丁字母 4 字节；外接框按测量宽度而不是字节。
        let cjk = s.elements[0].bounds.width;
        assert!(cjk > 0.0 && ascii > 0.0);
        assert!((cjk - 2.0 * TEXT_FONT_SIZE).abs() < 1e-6, "{cjk}");
        assert!(ascii < cjk * 1.2, "{ascii} vs {cjk}");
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
            rotation: 0.0,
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

    // ---- 主体长大后尾巴不被吞 ----

    fn assert_tail_outside(el: &Element) {
        let t = visible_tail(el).expect("bubble keeps its tail");
        let b = el.bounds;
        let inside_rect =
            t.tip.x > b.x && t.tip.x < b.x + b.width && t.tip.y > b.y && t.tip.y < b.y + b.height;
        assert!(
            !inside_rect && !text_body(el).unwrap().contains(t.tip),
            "tip {:?} swallowed by body {:?}",
            t.tip,
            b
        );
    }

    #[test]
    fn multiline_input_does_not_swallow_the_tail_of_small_bodies() {
        for body in [
            TextFrame::Diamond,
            TextFrame::ThoughtBubble,
            TextFrame::Ellipse,
            TextFrame::Rect,
        ] {
            let mut s = Session::new();
            s.bubble_body = body;
            let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
            assert_tail_outside(&s.elements[0]);
            assert!(s.start_text_edit(id));
            let text = "第一行文字\n第二行文字\n第三行文字\n第四行";
            s.update_text(id, text);
            assert!(s.elements[0].bounds.height > 60.0, "{body:?} grew");
            assert_tail_outside(&s.elements[0]);
            s.commit_text(id, text);
            assert_tail_outside(&s.elements[0]);
        }
    }

    #[test]
    fn restyle_growth_does_not_swallow_the_tail() {
        let mut s = Session::new();
        s.bubble_body = TextFrame::Diamond;
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        s.commit_text(id, "一些文字\n两行");
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        s.set_stroke_width(20.0);
        s.set_text_outline_width(8.0);
        assert_tail_outside(&s.elements[0]);
    }

    #[test]
    fn growth_keeps_a_user_placed_tail_where_it_was_when_not_swallowed() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        // 用户把尖端拖到主体右侧很远处：主体长高不会碰到它，尖端不动。
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let tip = visible_tail(&s.elements[0]).unwrap().tip;
        s.pointer_pressed(tip);
        s.pointer_moved(pt(400.0, 30.0));
        s.pointer_released();
        let placed = visible_tail(&s.elements[0]).unwrap().tip;
        assert!(s.start_text_edit(id));
        s.update_text(id, "一\n二\n三\n四");
        assert_eq!(visible_tail(&s.elements[0]).unwrap().tip, placed);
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
                tails: Some(ts),
                ..
            } if ts.len() == 1 => {
                let t = &ts[0];
                assert_eq!(*frame, TextFrame::Diamond);
                // 默认尾巴从主体下方伸出，尖端在主体外。
                assert!(t.tip.y > el.bounds.y + el.bounds.height);
                assert!(!text_body(el).unwrap().contains(t.tip));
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
                tails: Some(ts),
                ..
            } if ts.len() == 1 => {
                let t = &ts[0];
                assert_eq!(*frame, TextFrame::ThoughtBubble);
                assert!(t.tip.y > thought.bounds.y + thought.bounds.height);
                // 思考气泡画圆点轨迹，不画三角。
                let g = text_geometry(thought).unwrap();
                assert!(!g.circles.is_empty());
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

    /// B11：尾巴基部按元素内容缓存。缓存命中与直接重算一致；元素一变
    /// （移动 / 换框）就重算，不会拿到旧元素的基部。
    #[test]
    fn cached_tail_bases_follow_every_element_change() {
        let bounds = Rect::new(10.0, 10.0, 100.0, 50.0);
        let el = Element {
            id: 9,
            bounds,
            stroke: 0xFFFF_FFFF,
            stroke_width: 2.0,
            line_style: LineStyle::Solid,
            shape: Shape::Text {
                text: "hi".to_string(),
                font_size: TEXT_FONT_SIZE,
                frame: TextFrame::Rect,
                tails: Some(vec![BubbleTail::default_for(bounds)]),
                corner_radius: DEFAULT_CORNER_RADIUS,
                outline_width: 0.0,
                outline_color: 0xFF00_0000,
                layout: Default::default(),
                attrs: Default::default(),
            },
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
            rotation: 0.0,
        };
        let direct = |e: &Element| text_geometry(e).map(|g| g.bases).unwrap_or_default();
        assert_eq!(tail_bases(&el), direct(&el));
        assert_eq!(tail_bases(&el), direct(&el), "cache hit must match");
        let mut moved = el.clone();
        moved.bounds.x += 15.0;
        moved.bounds.y += 5.0;
        assert_ne!(direct(&moved), direct(&el));
        assert_eq!(tail_bases(&moved), direct(&moved));
        let mut diamond = el.clone();
        if let Shape::Text { frame, .. } = &mut diamond.shape {
            *frame = TextFrame::Diamond;
        }
        assert_eq!(tail_bases(&diamond), direct(&diamond));
        assert_eq!(tail_bases(&el), direct(&el));
    }

    #[test]
    fn diamond_bubble_tail_handles_are_draggable() {
        let bounds = Rect::new(10.0, 10.0, 100.0, 50.0);
        let tail = BubbleTail::default_for(bounds);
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
                tails: Some(vec![tail]),
                corner_radius: DEFAULT_CORNER_RADIUS,
                outline_width: 0.0,
                outline_color: 0xFF00_0000,
                layout: Default::default(),
                attrs: Default::default(),
            },
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
            rotation: 0.0,
        };
        let drag = tail_drag_at(&el, tail.tip, 8.0, None).expect("tip handle");
        assert_eq!(drag.id, el.id);
        assert_eq!(drag.kind, BubbleDragKind::TailTip);
        assert_eq!(drag.original, vec![tail]);
        let handles = tail_handles(&el);
        assert_eq!(handles.len(), 3);
        for base in &handles[1..] {
            assert_eq!(
                tail_drag_at(&el, *base, 8.0, None).map(|d| d.kind),
                Some(BubbleDragKind::TailBase)
            );
        }
    }

    #[test]
    fn stale_tail_with_no_frame_has_no_drag_handles() {
        let bounds = Rect::new(10.0, 10.0, 100.0, 50.0);
        let tail = BubbleTail::default_for(bounds);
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
                tails: Some(vec![tail]),
                corner_radius: DEFAULT_CORNER_RADIUS,
                outline_width: 0.0,
                outline_color: 0xFF00_0000,
                layout: Default::default(),
                attrs: Default::default(),
            },
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
            rotation: 0.0,
        };
        let stale = make(TextFrame::None);
        assert!(tail_drag_at(&stale, tail.tip, 8.0, None).is_none());
        assert!(tail_handles(&stale).is_empty());
        assert!(!stale.hit_test(tail.tip));
        // Rect/Ellipse/Diamond bubble bodies legitimately carry tails.
        let framed = make(TextFrame::Diamond);
        assert_eq!(
            tail_drag_at(&framed, tail.tip, 8.0, None).map(|d| d.kind),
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
                tails: None,
                corner_radius: 8.0,
                outline_width: 3.0,
                outline_color: 0xFF00_0000,
                layout: Default::default(),
                attrs: Default::default(),
            },
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
            rotation: 0.0,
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
                Shape::Text {
                    frame: f, tails, ..
                } => {
                    assert!(tails.is_none(), "{frame:?}");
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

    // ---- Snow Shot 气泡生命周期（端口自 snow-draw-engine 的 speech_bubble_*_tests） ----

    fn drag_bubble(s: &mut Session, from: Point, to: Point) -> u64 {
        s.tool = Tool::SpeechBubble;
        s.pointer_pressed(from);
        s.pointer_moved(to);
        match s.pointer_released() {
            PressKind::EditText(id) => id,
            other => panic!("expected EditText, got {other:?}"),
        }
    }

    fn text_of(s: &Session, id: u64) -> Option<String> {
        s.elements
            .iter()
            .find(|e| e.id == id)
            .and_then(|e| match &e.shape {
                Shape::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
    }

    #[test]
    fn bubble_creation_selects_it_and_requests_text_edit() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(130.0, 70.0));
        assert_eq!(s.selected_id, Some(id));
        assert!(s.start_text_edit(id));
        assert_eq!(s.editing_id(), Some(id));
    }

    #[test]
    fn committed_text_grows_body_from_top_left_and_undo_restores_empty_body() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 50.0));
        let created = s.elements.iter().find(|e| e.id == id).unwrap().clone();
        let tip = visible_tail(&created).unwrap().tip;
        assert!(s.start_text_edit(id));
        let long = "一段很长的说明文字需要自动换行并且让主体长高";
        s.update_text(id, long);
        let live = s.elements.iter().find(|e| e.id == id).unwrap().clone();
        assert_eq!(
            (live.bounds.x, live.bounds.y),
            (created.bounds.x, created.bounds.y)
        );
        assert!(
            live.bounds.height > created.bounds.height,
            "body must grow taller"
        );
        assert_eq!(
            live.bounds.width, created.bounds.width,
            "width stays, text wraps"
        );
        assert!(matches!(&live.shape, Shape::Text { layout, .. } if layout.lines.len() > 1));
        // 主体长高越过了原来的尖端：尖端跟着增长推到主体下方，而不是被吞进
        // 主体里（没被吞的尖端保持画布位置，见
        // growth_keeps_a_user_placed_tail_where_it_was_when_not_swallowed）。
        let live_tip = visible_tail(&live).unwrap().tip;
        assert_eq!(live_tip.x, tip.x, "tip x keeps its canvas position");
        assert!(
            live_tip.y > live.bounds.y + live.bounds.height,
            "tip pushed below the grown body"
        );
        assert!(!text_body(&live).unwrap().contains(live_tip));
        s.commit_text(id, long);
        assert_eq!(text_of(&s, id).as_deref(), Some(long));
        // 撤销文字提交：回到没有文字的主体（Snow Shot 同款），再撤销才删掉气泡。
        assert!(s.undo());
        let back = s.elements.iter().find(|e| e.id == id).unwrap();
        assert_eq!(text_of(&s, id).as_deref(), Some(""));
        assert_eq!(back.bounds, created.bounds);
        assert!(s.undo());
        assert!(s.elements.is_empty());
    }

    #[test]
    fn deleting_text_never_shrinks_below_the_dragged_body() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(0.0, 0.0), pt(200.0, 120.0));
        let created = s.elements[0].bounds;
        s.start_text_edit(id);
        s.update_text(
            id,
            "很多很多很多很多很多很多很多很多很多很多很多很多很多很多字",
        );
        s.update_text(id, "短");
        assert_eq!(s.elements[0].bounds, created);
    }

    #[test]
    fn empty_commit_keeps_the_bubble_but_removes_emptied_plain_text() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        s.start_text_edit(id);
        s.commit_text(id, "   ");
        assert_eq!(s.elements.len(), 1, "empty commit keeps the bubble body");

        s.add_text(pt(300.0, 300.0), "plain");
        let plain = s.elements.last().unwrap().id;
        s.set_text(plain, "");
        assert!(s.elements.iter().all(|e| e.id != plain));
        assert!(s.undo());
        assert_eq!(text_of(&s, plain).as_deref(), Some("plain"));
    }

    #[test]
    fn discarding_an_edit_restores_the_element_and_drops_new_text() {
        let mut s = Session::new();
        s.add_text(pt(10.0, 10.0), "keep");
        let id = s.elements[0].id;
        let before = s.elements[0].clone();
        s.start_text_edit(id);
        s.update_text(id, "changed and longer");
        s.discard_text(id);
        assert_eq!(s.elements[0], before);

        let fresh = s.start_text_at(pt(100.0, 100.0));
        s.update_text(fresh, "typing");
        assert_eq!(s.elements.len(), 2);
        s.discard_text(fresh);
        assert_eq!(s.elements.len(), 1);
        assert!(!s.history.can_redo());
    }

    #[test]
    fn tail_handles_only_on_the_selected_bubble() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        let tip = visible_tail(&s.elements[0]).unwrap().tip;
        s.selected_id = None;
        s.tool = Tool::Select;
        s.pointer_pressed(tip);
        assert!(
            s.bubble_drag.is_none(),
            "unselected bubble exposes no handles"
        );
        s.pointer_released();
        s.selected_id = Some(id);
        s.pointer_pressed(tip);
        assert_eq!(
            s.bubble_drag.as_ref().map(|d| d.kind),
            Some(BubbleDragKind::TailTip)
        );
        s.pointer_released();
    }

    #[test]
    fn base_drag_updates_width_and_undo_restores_it() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(170.0, 90.0));
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let el = s.elements[0].clone();
        let before = *visible_tail(&el).unwrap();
        let [b1, b2] = text_geometry(&el).unwrap().bases[0].unwrap();
        // 把基部沿底边往外拉：宽度变大。
        let outward = if b1.x < b2.x {
            pt(b1.x - 20.0, b1.y)
        } else {
            pt(b1.x + 20.0, b1.y)
        };
        s.pointer_pressed(b1);
        assert_eq!(
            s.bubble_drag.as_ref().map(|d| d.kind),
            Some(BubbleDragKind::TailBase)
        );
        s.pointer_moved(outward);
        s.pointer_released();
        let after = *visible_tail(&s.elements[0]).unwrap();
        assert!(
            after.base_width > before.base_width,
            "{after:?} vs {before:?}"
        );
        assert_eq!(after.tip, before.tip);
        assert!(s.undo());
        assert_eq!(*visible_tail(&s.elements[0]).unwrap(), before);
    }

    // ---- 拖动途中撤销 / 切工具 ----

    fn drag_rect(s: &mut Session) -> u64 {
        s.tool = Tool::Rect;
        s.pointer_pressed(pt(10.0, 10.0));
        s.pointer_moved(pt(60.0, 60.0));
        s.pointer_released();
        s.elements.last().unwrap().id
    }

    #[test]
    fn undo_mid_move_settles_the_move_first_and_undoes_only_it() {
        let mut s = Session::new();
        let id = drag_rect(&mut s);
        let original = s.elements[0].bounds;
        s.tool = Tool::Select;
        s.pointer_pressed(pt(10.0, 30.0));
        s.pointer_moved(pt(40.0, 30.0));
        assert_eq!(s.elements[0].bounds.x, original.x + 30.0);
        // 还没松开就 Ctrl+Z：撤掉的是这次拖动，元素回到原位、仍在文档里。
        assert!(s.undo());
        assert_eq!(s.elements.len(), 1);
        assert_eq!(s.elements[0].bounds, original);
        // 随后的松开什么都不做。
        s.pointer_moved(pt(80.0, 30.0));
        s.pointer_released();
        assert_eq!(s.elements[0].bounds, original);
        // 重做把这次拖动放回来，再撤销又回到原位：历史和文档一致。
        assert!(s.redo());
        assert_eq!(s.elements[0].bounds.x, original.x + 30.0);
        assert!(s.undo());
        assert_eq!(s.elements[0].bounds, original);
        assert_eq!(s.elements[0].id, id);
    }

    /// What both hosts do on every move while the button is held (see
    /// `overlay::on_move` / `pin::edit_drag`).
    fn host_drag(s: &mut Session, down: Point, to: Point) {
        if s.tool != Tool::Select && s.tool != Tool::Text {
            s.resume_press(down);
            s.pointer_moved(to);
        } else if s.is_dragging() && s.selected_id.is_some() {
            s.pointer_moved(to);
        }
    }

    #[test]
    fn eraser_held_while_moving_removes_only_the_topmost_element() {
        let mut s = Session::new();
        drag_rect(&mut s);
        drag_rect(&mut s);
        drag_rect(&mut s);
        assert_eq!(s.elements.len(), 3);
        s.tool = Tool::Eraser;
        let down = pt(30.0, 30.0);
        s.pointer_pressed(down);
        // 手抖几下再松开：以前每次移动都会在按下点补按，把叠着的三个全擦掉。
        for dx in [1.0, 2.0, 1.0, 3.0] {
            host_drag(&mut s, down, pt(30.0 + dx, 30.0));
        }
        s.pointer_released();
        assert_eq!(s.elements.len(), 2);
        assert!(s.undo());
        assert_eq!(s.elements.len(), 3);
    }

    #[test]
    fn tool_switch_mid_move_does_not_start_a_new_draft_on_the_next_move() {
        let mut s = Session::new();
        drag_rect(&mut s);
        let original = s.elements[0].bounds;
        s.tool = Tool::Select;
        let down = pt(10.0, 30.0);
        s.pointer_pressed(down);
        host_drag(&mut s, down, pt(40.0, 30.0));
        // 按住时从工具栏 / 快捷键切到矩形工具，鼠标继续拖。
        s.cancel_draft();
        s.tool = Tool::Rect;
        host_drag(&mut s, down, pt(90.0, 90.0));
        s.pointer_released();
        assert_eq!(
            s.elements.len(),
            1,
            "no rect drawn from the old press point"
        );
        assert_eq!(s.elements[0].bounds.x, original.x + 30.0);
        // 下一次真正的按下照常画矩形。
        s.pointer_pressed(pt(100.0, 100.0));
        host_drag(&mut s, pt(100.0, 100.0), pt(150.0, 150.0));
        s.pointer_released();
        assert_eq!(s.elements.len(), 2);
    }

    #[test]
    fn undo_mid_bubble_tool_move_does_not_restart_the_move_from_the_press() {
        let mut s = Session::new();
        drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        let original = s.elements[0].bounds;
        // 气泡工具按在已有气泡上：整体移动。
        let down = pt(original.x + 20.0, original.y + 15.0);
        s.pointer_pressed(down);
        host_drag(&mut s, down, pt(down.x + 30.0, down.y));
        assert!(s.undo());
        assert_eq!(s.elements[0].bounds, original);
        // 撤销后鼠标还按着继续拖：不能从按下点重新开始一次移动。
        host_drag(&mut s, down, pt(down.x + 60.0, down.y + 10.0));
        s.pointer_released();
        assert_eq!(s.elements[0].bounds, original);
    }

    #[test]
    fn undo_while_eraser_held_stops_erasing() {
        let mut s = Session::new();
        drag_rect(&mut s);
        drag_rect(&mut s);
        s.tool = Tool::Eraser;
        let down = pt(30.0, 30.0);
        s.pointer_pressed(down);
        assert_eq!(s.elements.len(), 1);
        assert!(s.undo());
        assert_eq!(s.elements.len(), 2);
        host_drag(&mut s, down, pt(31.0, 30.0));
        s.pointer_released();
        assert_eq!(
            s.elements.len(),
            2,
            "the undone erase is not redone by the held press"
        );
    }

    #[test]
    fn undo_mid_tail_drag_settles_the_tail_first() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let before = *visible_tail(&s.elements[0]).unwrap();
        s.pointer_pressed(before.tip);
        s.pointer_moved(pt(before.tip.x + 40.0, before.tip.y + 20.0));
        assert!(s.undo());
        assert_eq!(s.elements.len(), 1, "the bubble itself survives");
        assert_eq!(*visible_tail(&s.elements[0]).unwrap(), before);
        // 松开不再改尾巴。
        s.pointer_moved(pt(before.tip.x + 90.0, before.tip.y + 60.0));
        s.pointer_released();
        assert_eq!(*visible_tail(&s.elements[0]).unwrap(), before);
    }

    #[test]
    fn tool_switch_mid_move_keeps_the_move_and_records_it() {
        let mut s = Session::new();
        drag_rect(&mut s);
        let original = s.elements[0].bounds;
        s.tool = Tool::Select;
        s.pointer_pressed(pt(10.0, 30.0));
        s.pointer_moved(pt(40.0, 30.0));
        // 切工具（annotate 里先 cancel_draft）：拖到的位置保留，并有撤销记录。
        s.cancel_draft();
        s.tool = Tool::Rect;
        assert_eq!(s.elements[0].bounds.x, original.x + 30.0);
        assert!(s.undo());
        assert_eq!(s.elements[0].bounds, original);
        assert_eq!(s.elements.len(), 1);
    }

    fn tails_of(el: &Element) -> Vec<BubbleTail> {
        visible_tails(el).to_vec()
    }

    #[test]
    fn tip_dragged_into_the_body_deletes_the_tail_and_undo_restores_it() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let before = tails_of(&s.elements[0]);
        let undo_depth = s.history.undo.len();
        let tip = before[0].tip;
        s.pointer_pressed(tip);
        s.pointer_moved(pt(60.0, 35.0));
        // 删掉之后同一次拖动再拖出主体也不会复活。
        s.pointer_moved(pt(200.0, 200.0));
        s.pointer_released();
        assert!(tails_of(&s.elements[0]).is_empty());
        assert!(
            is_bubble(&s.elements[0]),
            "a tailless bubble is still a bubble"
        );
        assert_eq!(s.history.undo.len(), undo_depth + 1, "one undo step");
        assert!(s.undo());
        assert_eq!(tails_of(&s.elements[0]), before);
        assert!(s.redo());
        assert!(tails_of(&s.elements[0]).is_empty());
    }

    #[test]
    fn add_tail_handle_adds_and_drags_a_new_tail_in_one_undo_step() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(170.0, 90.0));
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let before = tails_of(&s.elements[0]);
        let undo_depth = s.history.undo.len();
        let add = add_tail_handle(&s.elements[0], None).expect("bubble shows the add handle");
        assert_eq!(add, bubble::add_tail_anchor(s.elements[0].bounds, None));
        s.pointer_pressed(add);
        assert_eq!(
            s.bubble_drag.as_ref().map(|d| (d.kind, d.index)),
            Some((BubbleDragKind::AddTail, 1))
        );
        s.pointer_moved(pt(260.0, 140.0));
        s.pointer_released();
        let after = tails_of(&s.elements[0]);
        assert_eq!(after.len(), 2);
        assert_eq!(after[0], before[0], "existing tail untouched");
        assert_eq!(after[1].tip, pt(260.0, 140.0));
        assert_eq!(s.history.undo.len(), undo_depth + 1);
        assert!(s.undo());
        assert_eq!(tails_of(&s.elements[0]), before);
        // 两条尾巴都画出来：两个基部对都在。
        assert!(s.redo());
        let g = text_geometry(&s.elements[0]).unwrap();
        assert_eq!(g.bases.len(), 2);
        assert!(g.bases.iter().all(|b| b.is_some()));
        assert_eq!(tail_handles(&s.elements[0]).len(), 6);
    }

    #[test]
    fn clicking_add_tail_without_dragging_leaves_a_downward_tail() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(170.0, 90.0));
        s.tool = Tool::SpeechBubble;
        s.selected_id = Some(id);
        let add = add_tail_handle(&s.elements[0], None).unwrap();
        s.pointer_pressed(add);
        s.pointer_released();
        let tails = tails_of(&s.elements[0]);
        assert_eq!(tails.len(), 2);
        assert_eq!(tails[1].tip, add);
        assert!(tails[1].tip.y > s.elements[0].bounds.y + s.elements[0].bounds.height);
    }

    #[test]
    fn clicking_add_tail_placed_above_leaves_an_upward_tail() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 60.0), pt(170.0, 140.0));
        s.tool = Tool::SpeechBubble;
        s.selected_id = Some(id);
        // The visible area ends just below the body: no room for "+" below.
        let b = s.elements[0].bounds;
        let view = Rect::new(0.0, 0.0, 400.0, b.y + b.height + 12.0);
        s.view = Some(view);
        let add = add_tail_handle(&s.elements[0], s.view).unwrap();
        assert_eq!(add, bubble::add_tail_anchor(b, Some(view)));
        assert!(add.y < b.y, "placed above the body");
        // Hit-testing uses the same position: the old below spot is not "+".
        let below = bubble::add_tail_anchor(b, None);
        assert_ne!(
            tail_drag_at(&s.elements[0], below, 8.0, s.view).map(|d| d.kind),
            Some(BubbleDragKind::AddTail)
        );
        assert_eq!(
            tail_drag_at(&s.elements[0], add, 8.0, s.view).map(|d| d.kind),
            Some(BubbleDragKind::AddTail)
        );
        let undo_depth = s.history.undo.len();
        s.pointer_pressed(add);
        s.pointer_released();
        let tails = tails_of(&s.elements[0]);
        assert_eq!(tails.len(), 2);
        assert_eq!(tails[1].tip, add);
        assert!(
            tails[1].tip.y < s.elements[0].bounds.y,
            "new tail points up"
        );
        assert_eq!(s.history.undo.len(), undo_depth + 1);
    }

    #[test]
    fn add_tail_handle_above_can_be_dragged() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 60.0), pt(170.0, 140.0));
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let b = s.elements[0].bounds;
        s.view = Some(Rect::new(0.0, 0.0, 400.0, b.y + b.height + 12.0));
        let add = add_tail_handle(&s.elements[0], s.view).unwrap();
        s.pointer_pressed(add);
        s.pointer_moved(pt(300.0, 10.0));
        s.pointer_released();
        let tails = tails_of(&s.elements[0]);
        assert_eq!(tails.len(), 2);
        assert_eq!(tails[1].tip, pt(300.0, 10.0));
    }

    #[test]
    fn a_tailless_bubble_can_get_a_tail_back() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let tip = tails_of(&s.elements[0])[0].tip;
        s.pointer_pressed(tip);
        s.pointer_moved(pt(60.0, 35.0));
        s.pointer_released();
        assert!(tails_of(&s.elements[0]).is_empty());
        let add = add_tail_handle(&s.elements[0], None).unwrap();
        s.pointer_pressed(add);
        s.pointer_moved(pt(150.0, 120.0));
        s.pointer_released();
        assert_eq!(tails_of(&s.elements[0]).len(), 1);
        // 拖进主体的新尾巴同样被删，且这次手势什么都不留下。
        let depth = s.history.undo.len();
        let add = add_tail_handle(&s.elements[0], None).unwrap();
        s.pointer_pressed(add);
        s.pointer_moved(pt(60.0, 35.0));
        s.pointer_released();
        assert_eq!(tails_of(&s.elements[0]).len(), 1);
        assert_eq!(s.history.undo.len(), depth, "add + delete is a no-op");
    }

    #[test]
    fn tail_handles_prefer_tips_then_bases_then_add() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(170.0, 90.0));
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        // 第二条尾巴的尖端正好放在「加尾巴」控制点上：按下抓尖端，不再加。
        let add = add_tail_handle(&s.elements[0], None).unwrap();
        s.pointer_pressed(add);
        s.pointer_released();
        let el = s.elements[0].clone();
        let drag = tail_drag_at(&el, add, 8.0, None).unwrap();
        assert_eq!((drag.kind, drag.index), (BubbleDragKind::TailTip, 1));
        let g = text_geometry(&el).unwrap();
        let [b1, _] = g.bases[0].unwrap();
        let drag = tail_drag_at(&el, b1, 8.0, None).unwrap();
        assert_eq!((drag.kind, drag.index), (BubbleDragKind::TailBase, 0));
        // 纯文字没有任何尾巴控制点。
        s.tool = Tool::Text;
        s.add_text(pt(300.0, 300.0), "hi");
        let text = s.elements.last().unwrap();
        assert!(add_tail_handle(text, None).is_none());
        assert!(
            tail_drag_at(text, bubble::add_tail_anchor(text.bounds, None), 8.0, None).is_none()
        );
    }

    #[test]
    fn growth_pushes_every_swallowed_tail_out() {
        let mut s = Session::new();
        s.bubble_body = TextFrame::Diamond;
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(90.0, 50.0));
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let add = add_tail_handle(&s.elements[0], None).unwrap();
        s.pointer_pressed(add);
        s.pointer_moved(pt(add.x + 30.0, add.y + 4.0));
        s.pointer_released();
        assert_eq!(tails_of(&s.elements[0]).len(), 2);
        assert!(s.start_text_edit(id));
        s.update_text(id, "a\nb\nc\nd\ne\nf");
        assert_eq!(tails_of(&s.elements[0]).len(), 2, "growth keeps both tails");
        assert_tail_outside(&s.elements[0]);
        let body = text_body(&s.elements[0]).unwrap();
        for t in tails_of(&s.elements[0]) {
            assert!(!body.contains(t.tip));
        }
    }

    #[test]
    fn shape_change_that_swallows_a_tip_removes_only_that_tail() {
        let bounds = Rect::new(0.0, 0.0, 120.0, 80.0);
        let mut el = Element {
            id: 1,
            bounds,
            stroke: 0xFF00_0000,
            stroke_width: 2.0,
            line_style: LineStyle::Solid,
            shape: Shape::Text {
                text: String::new(),
                font_size: TEXT_FONT_SIZE,
                frame: TextFrame::Rect,
                tails: Some(vec![
                    BubbleTail::default_for(bounds),
                    // 落在外接框角上、矩形主体里：改成矩形主体时被吞。
                    BubbleTail {
                        tip: pt(4.0, 4.0),
                        base_width: 16.0,
                    },
                ]),
                corner_radius: 0.0,
                outline_width: 0.0,
                outline_color: 0xFF00_0000,
                layout: Default::default(),
                attrs: Default::default(),
            },
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::Filled,
            rotation: 0.0,
        };
        refit_text(&mut el, bounds, default_measure());
        let tails = tails_of(&el);
        assert_eq!(tails.len(), 1);
        assert_eq!(tails[0], BubbleTail::default_for(bounds));
    }

    #[test]
    fn pin_scaling_keeps_every_tail() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(170.0, 90.0));
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let add = add_tail_handle(&s.elements[0], None).unwrap();
        s.pointer_pressed(add);
        s.pointer_released();
        let el = &s.elements[0];
        let scaled = el.scaled(2.0);
        let a = tails_of(el);
        let b = tails_of(&scaled);
        assert_eq!(b.len(), 2);
        for (a, b) in a.iter().zip(&b) {
            assert_eq!(b.tip, pt(a.tip.x * 2.0, a.tip.y * 2.0));
        }
    }

    #[test]
    fn bubble_tool_click_selects_bubble_and_restyles_it() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        s.selected_id = None;
        let count = s.elements.len();
        // 气泡工具单击已有气泡：选中，不新建。
        s.pointer_pressed(pt(60.0, 35.0));
        assert_eq!(s.pointer_released(), PressKind::Capture);
        assert_eq!(s.selected_id, Some(id));
        assert_eq!(s.elements.len(), count);
        // 改形状 / 填充 / 颜色都作用于选中的气泡。
        s.bubble_body = TextFrame::Ellipse;
        s.restyle_selected(false);
        s.fill_enabled = true;
        s.restyle_selected(false);
        s.set_stroke_color(0xFF00_AA00);
        let el = s.elements.iter().find(|e| e.id == id).unwrap();
        assert!(matches!(
            &el.shape,
            Shape::Text {
                frame: TextFrame::Ellipse,
                ..
            }
        ));
        assert!(el.fill.is_some());
        assert_eq!(el.stroke & 0x00FF_FFFF, 0x00_AA00);
        // 每次改样式各一条撤销。
        assert!(s.undo());
        assert!(s.undo());
        assert!(s.undo());
        let el = s.elements.iter().find(|e| e.id == id).unwrap();
        assert!(matches!(
            &el.shape,
            Shape::Text {
                frame: TextFrame::Rect,
                ..
            }
        ));
        assert!(el.fill.is_none());
    }

    #[test]
    fn slider_restyle_coalesces_into_one_undo_step() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let original = s.elements[0].stroke_width;
        for w in [3.0, 4.0, 5.0, 6.0] {
            s.set_stroke_width(w);
        }
        assert_eq!(s.elements[0].stroke_width, 6.0);
        assert!(s.undo());
        assert_eq!(s.elements[0].stroke_width, original);
        assert_eq!(s.elements.len(), 1);
    }

    #[test]
    fn restyle_does_not_touch_selection_under_drawing_tools() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        s.selected_id = Some(id);
        s.tool = Tool::Rect;
        let before = s.elements[0].clone();
        s.set_stroke_width(9.0);
        assert_eq!(s.elements[0], before);
    }

    #[test]
    fn second_click_on_selected_text_reedits_it() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        s.tool = Tool::Select;
        s.selected_id = None;
        s.pointer_pressed(pt(60.0, 35.0));
        assert_eq!(
            s.pointer_released(),
            PressKind::Capture,
            "first click selects"
        );
        s.pointer_pressed(pt(60.0, 35.0));
        assert_eq!(
            s.pointer_released(),
            PressKind::EditText(id),
            "second click edits"
        );
        // 拖动不算重新编辑。
        s.pointer_pressed(pt(60.0, 35.0));
        s.pointer_moved(pt(90.0, 50.0));
        assert_eq!(s.pointer_released(), PressKind::Capture);
    }

    #[test]
    fn text_tool_click_on_existing_text_reedits_instead_of_stacking() {
        let mut s = Session::new();
        s.add_text(pt(10.0, 10.0), "hello");
        let id = s.elements[0].id;
        s.tool = Tool::Text;
        assert_eq!(s.pointer_pressed(pt(14.0, 14.0)), PressKind::EditText(id));
        assert_eq!(s.pointer_pressed(pt(400.0, 400.0)), PressKind::RequestText);
    }

    #[test]
    fn plain_text_wraps_only_on_newlines_and_framed_text_starts_left() {
        let mut s = Session::new();
        s.add_text(pt(0.0, 0.0), "第一行\n第二行");
        let el = &s.elements[0];
        let p = text_placement(el).unwrap();
        assert_eq!(p.lines.len(), 2);
        assert!(p.content.is_none());
        // 默认左对齐（同 Snow Shot）：每行从元素左边开始。
        assert_eq!(p.align, TextAlign::Left);
        assert!(p.lines.iter().all(|l| (l.1 - el.bounds.x).abs() < 1e-9));

        // 带框文字左对齐时贴的是框的内容区（含内边距），不是边框本身。
        s.text_frame = TextFrame::Ellipse;
        s.add_text(pt(100.0, 100.0), "左");
        let el = s.elements.last().unwrap();
        let p = text_placement(el).unwrap();
        let (left, width) = p.content.unwrap();
        assert!((p.lines[0].1 - left).abs() < 1e-9);
        assert!(left > el.bounds.x + 1.0, "jammed against the frame");
        assert!(left + width < el.bounds.x + el.bounds.width - 1.0);

        // 明确选居中时仍然居中。
        s.set_text_align(TextAlign::Center);
        s.add_text(pt(300.0, 100.0), "居中");
        let el = s.elements.last().unwrap();
        let p = text_placement(el).unwrap();
        let (left, width) = p.content.unwrap();
        assert!((p.lines[0].1 - (left + width / 2.0)).abs() < 1e-9);
        let c = el.bounds.x + el.bounds.width / 2.0;
        assert!((p.lines[0].1 - c).abs() < 1e-6);
    }

    // ---- 输入中改样式与滑块合并撤销 ----

    #[test]
    fn slider_during_text_input_then_discard_leaves_no_ghost_text_in_undo() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        assert!(s.start_text_edit(id));
        s.update_text(id, "abc");
        s.set_stroke_width(8.0);
        // 输入中拖滑块：样式就地作用在正在编辑的气泡上。
        assert_eq!(s.elements[0].stroke_width, 8.0);
        // 右键放弃：气泡回到输入前（空、原样式）。
        s.discard_text(id);
        assert_eq!(text_of(&s, id).as_deref(), Some(""));
        assert_ne!(s.elements[0].stroke_width, 8.0);
        // 撤销只撤掉拖出的气泡本身，被放弃的文字不会冒出来。
        assert!(s.undo());
        assert!(s.elements.iter().all(|e| !matches!(
            &e.shape,
            Shape::Text { text, .. } if text == "abc"
        )));
        assert!(s.elements.is_empty());
    }

    #[test]
    fn slider_during_text_input_then_commit_is_one_undo_step() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        let empty = s.elements[0].clone();
        assert!(s.start_text_edit(id));
        s.update_text(id, "abc");
        s.set_stroke_width(8.0);
        s.set_corner_radius(12.0);
        s.commit_text(id, "abc");
        assert_eq!(text_of(&s, id).as_deref(), Some("abc"));
        assert_eq!(s.elements[0].stroke_width, 8.0);
        // 一次撤销回到刚拖出的空气泡，中间不会出现「abc + 旧样式」。
        assert!(s.undo());
        assert_eq!(s.elements[0], empty);
        assert!(s.undo());
        assert!(s.elements.is_empty());
    }

    #[test]
    fn text_tool_slider_restyles_the_text_being_edited() {
        let mut s = Session::new();
        s.tool = Tool::Text;
        let id = s.start_text_at(pt(10.0, 10.0));
        s.update_text(id, "hi");
        s.set_text_outline_width(2.0);
        let el = s.elements.iter().find(|e| e.id == id).unwrap();
        assert!(matches!(
            &el.shape,
            Shape::Text { outline_width, .. } if *outline_width == 2.0
        ));
        s.commit_text(id, "hi");
        assert_eq!(s.history.undo.len(), 1, "only the Add");
    }

    #[test]
    fn separate_slider_gestures_are_separate_undo_steps() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let radius = match &s.elements[0].shape {
            Shape::Text { corner_radius, .. } => *corner_radius,
            _ => unreachable!(),
        };
        begin_style_gesture();
        s.set_stroke_width(4.0);
        s.set_stroke_width(6.0);
        begin_style_gesture();
        s.set_corner_radius(radius + 10.0);
        assert!(s.undo());
        // 第二次拖动（圆角）单独撤销，第一次拖动（线宽）还在。
        assert_eq!(s.elements[0].stroke_width, 6.0);
        assert!(matches!(
            &s.elements[0].shape,
            Shape::Text { corner_radius, .. } if *corner_radius == radius
        ));
        assert!(s.undo());
        assert_ne!(s.elements[0].stroke_width, 6.0);
    }

    #[test]
    fn slider_dragged_back_to_the_start_leaves_no_empty_undo_step() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(110.0, 60.0));
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let depth = s.history.undo.len();
        let original = s.elements[0].stroke_width;
        begin_style_gesture();
        s.set_stroke_width(original + 3.0);
        s.set_stroke_width(original);
        assert_eq!(s.history.undo.len(), depth);
    }

    fn style_of(s: &Session, id: u64) -> (f64, TextAttrs, String) {
        match &s.elements.iter().find(|e| e.id == id).unwrap().shape {
            Shape::Text {
                font_size,
                attrs,
                text,
                ..
            } => (*font_size, *attrs, text.clone()),
            _ => unreachable!(),
        }
    }

    #[test]
    fn default_text_style_keeps_todays_look() {
        let mut s = Session::new();
        s.add_text(pt(5.0, 5.0), "abc");
        let (size, attrs, _) = style_of(&s, s.elements[0].id);
        assert_eq!(size, TEXT_FONT_SIZE);
        assert_eq!(attrs, TextAttrs::default());
        assert!(!attrs.bold && attrs.color.is_none());
        // 自动颜色：纯文字跟描边色；带填充的框按填充取黑 / 白。
        assert_eq!(element_text_argb(&s.elements[0]), s.elements[0].stroke);
        s.text_frame = TextFrame::Rect;
        s.fill_enabled = true;
        s.set_stroke_color(0xFFFF_FF00);
        s.add_text(pt(5.0, 50.0), "abc");
        let el = s.elements.last().unwrap();
        assert_eq!(element_text_argb(el) & 0x00FF_FFFF, 0);
    }

    #[test]
    fn explicit_text_colour_wins_over_auto_and_keeps_stroke_alpha() {
        let mut s = Session::new();
        s.text_frame = TextFrame::Rect;
        s.fill_enabled = true;
        s.set_alpha(50.0);
        s.set_text_color(Some(0xFF12_3456));
        s.add_text(pt(5.0, 5.0), "abc");
        let el = &s.elements[0];
        let argb = element_text_argb(el);
        assert_eq!(argb & 0x00FF_FFFF, 0x12_3456);
        assert_eq!(argb >> 24, el.stroke >> 24);
        // 回到自动。
        s.tool = Tool::Select;
        s.selected_id = Some(el.id);
        s.set_text_color(None);
        let el = &s.elements[0];
        assert_eq!(
            element_text_argb(el),
            text_argb(el.stroke, TextFrame::Rect, el.fill)
        );
    }

    #[test]
    fn new_text_and_bubbles_take_the_session_text_style() {
        let mut s = Session::new();
        s.set_text_font_size(36.0);
        s.toggle_text_bold();
        s.set_text_align(TextAlign::Right);
        s.add_text(pt(5.0, 5.0), "abc");
        let (size, attrs, _) = style_of(&s, s.elements[0].id);
        assert_eq!(size, 36.0);
        assert!(attrs.bold);
        assert_eq!(attrs.align, TextAlign::Right);
        let id = drag_bubble(&mut s, pt(100.0, 100.0), pt(260.0, 180.0));
        let (size, attrs, _) = style_of(&s, id);
        assert_eq!(size, 36.0);
        assert!(attrs.bold);
        // 字号夹在滑块范围内。
        s.set_text_font_size(500.0);
        assert_eq!(s.text_font_size, super::super::toolbar::TEXT_FONT_MAX);
        s.set_text_font_size(1.0);
        assert_eq!(s.text_font_size, super::super::toolbar::TEXT_FONT_MIN);
    }

    #[test]
    fn bigger_bold_text_measures_bigger_and_shrinks_back() {
        let mut s = Session::new();
        s.add_text(pt(5.0, 5.0), "hello 你好");
        let id = s.elements[0].id;
        let small = s.elements[0].bounds;
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        s.set_text_font_size(40.0);
        let big = s.elements[0].bounds;
        assert!(big.width > small.width && big.height > small.height);
        s.toggle_text_bold();
        let bold = s.elements[0].bounds;
        assert!(bold.width > big.width);
        // 没有尾巴的文字外接框跟着文字走：调回去框也缩回去。
        begin_style_gesture();
        s.toggle_text_bold();
        s.set_text_font_size(TEXT_FONT_SIZE);
        assert_eq!(s.elements[0].bounds, small);
        assert_eq!((small.x, small.y), (5.0, 5.0));
    }

    #[test]
    fn alignment_moves_lines_inside_the_framed_content_box() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(210.0, 130.0));
        assert!(s.start_text_edit(id));
        s.update_text(id, "这是一段比较长的说明文字需要换行\n短");
        s.commit_text(id, "这是一段比较长的说明文字需要换行\n短");
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let el = |s: &Session| s.elements.iter().find(|e| e.id == id).unwrap().clone();
        // 新气泡默认左对齐：每行贴内容区左边（已含内边距）。
        let start = text_placement(&el(&s)).unwrap();
        let (left, width) = start.content.unwrap();
        assert_eq!(start.align, TextAlign::Left);
        assert!(start.lines.iter().all(|l| (l.1 - left).abs() < 1e-9));
        let body = el(&s).bounds;
        assert!(left > body.x + 1.0, "left text jammed against the border");
        s.set_text_align(TextAlign::Center);
        let p = text_placement(&el(&s)).unwrap();
        assert!(
            p.lines
                .iter()
                .all(|l| (l.1 - (left + width / 2.0)).abs() < 1e-9)
        );
        // 对齐不改换行和垂直位置。
        let ys = |p: &TextPlacement| p.lines.iter().map(|l| l.2).collect::<Vec<_>>();
        assert_eq!(ys(&p), ys(&start));
        s.set_text_align(TextAlign::Right);
        let p = text_placement(&el(&s)).unwrap();
        assert!(p.lines.iter().all(|l| (l.1 - (left + width)).abs() < 1e-9));
        // 两次对齐各一条撤销，撤销回到左对齐。
        assert!(s.undo());
        assert!(s.undo());
        assert_eq!(text_placement(&el(&s)).unwrap(), start);
    }

    #[test]
    fn font_size_preset_is_one_undo_step_per_click_and_none_while_typing() {
        let mut s = Session::new();
        s.add_text(pt(5.0, 5.0), "abc");
        let id = s.elements[0].id;
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        let depth = s.history.undo.len();
        // 两次档位点击 = 两条撤销记录，即使中间是同一个「手势」也不合并。
        begin_style_gesture();
        s.set_text_font_size_preset(24.0);
        s.set_text_font_size_preset(42.0);
        assert_eq!(s.history.undo.len(), depth + 2);
        assert_eq!(style_of(&s, id).0, 42.0);
        assert_eq!(s.text_font_size, 42.0);
        assert!(s.undo());
        assert_eq!(style_of(&s, id).0, 24.0);
        assert!(s.undo());
        assert_eq!(style_of(&s, id).0, TEXT_FONT_SIZE);

        // 草稿打开时：只改正在输入的文字，不进历史。
        let mut s = Session::new();
        s.tool = Tool::Text;
        let id = s.start_text_at(pt(10.0, 10.0));
        s.update_text(id, "abc");
        s.set_text_font_size_preset(54.0);
        assert!(s.history.undo.is_empty());
        assert_eq!(style_of(&s, id).0, 54.0);
    }

    #[test]
    fn text_style_setting_round_trips_through_the_config_type() {
        let mut s = Session::new();
        s.text_font_size = 42.0;
        s.text_attrs = TextAttrs {
            bold: true,
            align: TextAlign::Right,
            color: Some(0x0012_34AB),
        };
        s.text_outline_width = 3.0;
        s.text_outline_color = 0x80FF_0000;
        s.text_frame = TextFrame::Diamond;
        s.bubble_body = TextFrame::ThoughtBubble;
        s.corner_radius = 12.0;
        let saved = s.text_style_setting();
        assert_eq!(saved.color, "#1234AB");
        assert_eq!(saved.outline_color, "#80FF0000");
        let mut t = Session::new();
        t.apply_text_style(&saved);
        assert_eq!(t.text_style_setting(), saved);
        assert_eq!(t.text_attrs, s.text_attrs);
        assert_eq!(
            (t.text_frame, t.bubble_body, t.text_outline_color),
            (TextFrame::Diamond, TextFrame::ThoughtBubble, 0x80FF_0000)
        );

        // 默认配置 = 今天的默认值（左对齐）。
        let mut d = Session::new();
        d.apply_text_style(&crate::config::TextStyle::default());
        assert_eq!(d.text_font_size, TEXT_FONT_SIZE);
        assert_eq!(d.text_attrs, TextAttrs::default());
        assert_eq!(d.text_attrs.align, TextAlign::Left);
        assert_eq!(
            (d.text_frame, d.bubble_body),
            (TextFrame::None, TextFrame::Rect)
        );
        assert_eq!(d.corner_radius, DEFAULT_CORNER_RADIUS);

        // 手改出来的越界 / 非法值夹回滑块范围。
        let wild = crate::config::TextStyle {
            font_size: 500.0,
            outline_width: -4.0,
            corner_radius: f64::NAN,
            color: "not a colour".into(),
            outline_color: "#zz".into(),
            ..Default::default()
        };
        d.apply_text_style(&wild);
        assert_eq!(d.text_font_size, super::super::toolbar::TEXT_FONT_MAX);
        assert_eq!(d.text_outline_width, 0.0);
        assert_eq!(d.corner_radius, DEFAULT_CORNER_RADIUS);
        assert_eq!(d.text_attrs.color, None);
        assert_eq!(d.text_outline_color, 0xFF00_0000);
    }

    /// 会话开始时记下的基准就是规范化后的当前样式：什么都不改，结束时不会把
    /// 任何一项当成「本会话改过」写回配置。
    #[test]
    fn session_text_style_base_matches_its_starting_style() {
        let mut s = Session::new();
        assert_eq!(s.text_style_base, s.text_style_setting());
        s.toggle_text_bold();
        let mut latest = crate::config::TextStyle {
            font_size: 54.0,
            ..s.text_style_base.clone()
        };
        crate::config::merge_text_style_edits(
            &mut latest,
            &s.text_style_setting(),
            &s.text_style_base,
        );
        assert_eq!(latest.font_size, 54.0, "没改字号就不碰别处写入的字号");
        assert_eq!(latest.bold, !s.text_style_base.bold);
    }

    #[test]
    fn text_style_while_typing_never_writes_the_draft_into_undo() {
        // 阶段一的规则：草稿打开时改样式只改实时元素，不进历史。
        let mut s = Session::new();
        s.tool = Tool::Text;
        let id = s.start_text_at(pt(10.0, 10.0));
        s.update_text(id, "abc");
        s.set_text_font_size(40.0);
        s.toggle_text_bold();
        s.set_text_align(TextAlign::Left);
        s.set_text_color(Some(0x00FF_0000));
        assert!(s.history.undo.is_empty(), "style writes during a draft");
        let (size, attrs, _) = style_of(&s, id);
        assert_eq!(size, 40.0);
        assert!(attrs.bold);
        // 放弃输入：元素消失，历史里没有「abc」。
        s.discard_text(id);
        assert!(s.elements.is_empty());
        assert!(!s.undo());
    }

    #[test]
    fn restyling_a_reedited_bubble_folds_into_the_commit_replace() {
        let mut s = Session::new();
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(160.0, 90.0));
        assert!(s.start_text_edit(id));
        s.commit_text(id, "旧");
        let committed = s.elements[0].clone();
        let depth = s.history.undo.len();
        assert!(s.start_text_edit(id));
        s.update_text(id, "新的文字");
        s.toggle_text_bold();
        s.set_text_font_size(30.0);
        assert_eq!(s.history.undo.len(), depth);
        // 放弃：样式和文字一起还原。
        s.discard_text(id);
        assert_eq!(s.elements[0], committed);
        // 再来一次并提交：只多一条 Replace，撤销一次回到提交前。
        assert!(s.start_text_edit(id));
        s.update_text(id, "新的文字");
        // 会话默认值仍是粗体（放弃只还原元素）；改对齐把整套样式写上去。
        s.set_text_align(TextAlign::Left);
        s.commit_text(id, "新的文字");
        assert_eq!(s.history.undo.len(), depth + 1);
        let (_, attrs, text) = style_of(&s, id);
        assert!(attrs.bold && attrs.align == TextAlign::Left && text == "新的文字");
        assert!(s.undo());
        assert_eq!(s.elements[0], committed);
    }

    #[test]
    fn selecting_text_adopts_its_text_style() {
        let mut s = Session::new();
        s.set_text_font_size(48.0);
        s.toggle_text_bold();
        s.set_text_align(TextAlign::Left);
        s.set_text_color(Some(0x0000_00FF));
        let id = drag_bubble(&mut s, pt(10.0, 10.0), pt(160.0, 90.0));
        assert!(s.start_text_edit(id));
        s.commit_text(id, "x");
        // 不选中任何元素时改的只是默认值。
        s.selected_id = None;
        s.tool = Tool::Text;
        s.set_text_font_size(20.0);
        s.toggle_text_bold();
        s.set_text_align(TextAlign::Center);
        s.set_text_color(None);
        s.tool = Tool::SpeechBubble;
        s.selected_id = None;
        s.pointer_pressed(pt(80.0, 50.0));
        s.pointer_released();
        assert_eq!(s.selected_id, Some(id));
        assert_eq!(s.text_font_size, 48.0);
        assert!(s.text_attrs.bold);
        assert_eq!(s.text_attrs.align, TextAlign::Left);
        assert_eq!(s.text_attrs.color, Some(0x0000_00FF));
    }

    #[test]
    fn pinned_scale_keeps_text_style() {
        let mut s = Session::new();
        s.set_text_font_size(30.0);
        s.toggle_text_bold();
        s.add_text(pt(5.0, 5.0), "abc");
        let scaled = s.elements[0].scaled(2.0);
        match &scaled.shape {
            Shape::Text {
                font_size, attrs, ..
            } => {
                assert_eq!(*font_size, 60.0);
                assert!(attrs.bold);
            }
            _ => unreachable!(),
        }
    }

    // ---- rotation ----------------------------------------------------------

    fn select_rect(s: &mut Session, bounds: Rect) -> u64 {
        s.tool = Tool::Rect;
        s.pointer_pressed(pt(bounds.x, bounds.y));
        s.pointer_moved(pt(bounds.x + bounds.width, bounds.y + bounds.height));
        s.pointer_released();
        let id = s.elements.last().unwrap().id;
        s.tool = Tool::Select;
        s.selected_id = Some(id);
        id
    }

    #[test]
    fn rotate_handle_drag_rotates_rect_and_is_one_undo() {
        let mut s = Session::new();
        let id = select_rect(&mut s, Rect::new(100.0, 100.0, 100.0, 40.0));
        let before = s.elements[0].clone();
        let h = rotate_handle(&before, None).unwrap();
        // 顶边中点正上方 ROTATE_HANDLE_GAP。
        assert!((h.x - 150.0).abs() < 1e-9);
        assert!((h.y - (100.0 - ROTATE_HANDLE_GAP)).abs() < 1e-9);
        s.pointer_pressed(h);
        // 拖到中心正右边：顺时针 90°。中途多次移动只按最终位置算。
        s.pointer_moved(pt(170.0, 80.0));
        s.pointer_moved(pt(260.0, 120.0));
        s.pointer_released();
        let el = &s.elements[0];
        assert_eq!(el.id, id);
        assert!((el.rotation - std::f64::consts::FRAC_PI_2).abs() < 1e-9);
        assert_eq!(el.bounds, before.bounds, "矩形旋转不改本地框");
        // 一次手势一条撤销。
        assert!(s.undo());
        assert_eq!(s.elements[0], before);
        // 再撤销撤掉的是画矩形；重做两次回到旋转后。
        assert!(s.undo());
        assert!(s.elements.is_empty());
        assert!(s.redo() && s.redo());
        assert!((s.elements[0].rotation - std::f64::consts::FRAC_PI_2).abs() < 1e-9);
    }

    #[test]
    fn rotation_without_net_change_leaves_no_history() {
        let mut s = Session::new();
        select_rect(&mut s, Rect::new(0.0, 0.0, 50.0, 50.0));
        let before = s.elements.clone();
        let h = rotate_handle(&s.elements[0], None).unwrap();
        s.pointer_pressed(h);
        s.pointer_moved(pt(60.0, 25.0));
        s.pointer_moved(h);
        s.pointer_released();
        assert_eq!(s.elements, before);
        // 撤销撤掉的是画矩形，而不是一次空旋转。
        assert!(s.undo());
        assert!(s.elements.is_empty());
    }

    #[test]
    fn shift_snaps_absolute_angle_to_fifteen_degrees() {
        let deg = std::f64::consts::PI / 180.0;
        // 原角 10°，再转 27° -> 37°，吸附到 30°。
        let d = rotation_delta(10.0 * deg, 27.0 * deg, true);
        assert!(((10.0 * deg + d) - 30.0 * deg).abs() < 1e-9);
        assert_eq!(rotation_delta(10.0 * deg, 27.0 * deg, false), 27.0 * deg);

        let mut s = Session::new();
        select_rect(&mut s, Rect::new(100.0, 100.0, 100.0, 100.0));
        let h = rotate_handle(&s.elements[0], None).unwrap();
        s.pointer_pressed(h);
        s.shift = true;
        // 中心 (150,150)；指向右上约 50°（从正上方顺时针）。
        let a = 50.0 * deg;
        s.pointer_moved(pt(150.0 + 80.0 * a.sin(), 150.0 - 80.0 * a.cos()));
        s.pointer_released();
        assert!((s.elements[0].rotation - 45.0 * deg).abs() < 1e-9);
    }

    #[test]
    fn rotated_rect_hit_test_uses_local_space() {
        let mut el = Element {
            id: 1,
            bounds: Rect::new(0.0, 45.0, 100.0, 10.0),
            stroke: 0xFFFF_0000,
            stroke_width: 2.0,
            line_style: LineStyle::Solid,
            shape: Shape::Rect,
            stroke_enabled: true,
            fill: Some(0xFFFF_0000),
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::default(),
            rotation: 0.0,
        };
        // 不旋转：横条，(50,10) 在外，(90,50) 在内。
        assert!(!el.hit_test(pt(50.0, 10.0)));
        assert!(el.hit_test(pt(90.0, 50.0)));
        el.rotation = std::f64::consts::FRAC_PI_2;
        // 转 90° 变竖条。
        assert!(el.hit_test(pt(50.0, 10.0)));
        assert!(!el.hit_test(pt(90.0, 50.0)));
    }

    #[test]
    fn point_shapes_rotate_their_points_and_keep_zero_angle() {
        let el = Element {
            id: 1,
            bounds: Rect::new(0.0, 0.0, 100.0, 0.0),
            stroke: 0xFFFF_0000,
            stroke_width: 4.0,
            line_style: LineStyle::Solid,
            shape: Shape::Line {
                start: pt(0.0, 0.0),
                end: pt(100.0, 0.0),
            },
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::default(),
            rotation: 0.0,
        };
        let r = rotated(&el, std::f64::consts::FRAC_PI_2);
        assert_eq!(r.rotation, 0.0);
        let Shape::Line { start, end } = r.shape else {
            unreachable!()
        };
        assert!((start.x - 50.0).abs() < 1e-9 && (start.y + 50.0).abs() < 1e-9);
        assert!((end.x - 50.0).abs() < 1e-9 && (end.y - 50.0).abs() < 1e-9);
        assert!((r.bounds.height - 100.0).abs() < 1e-9);
        // 0 度：原样。
        assert_eq!(rotated(&el, 0.0), el);
    }

    #[test]
    fn text_badge_and_spotlight_have_no_rotate_handle() {
        let mut s = Session::new();
        s.tool = Tool::Number;
        s.pointer_pressed(pt(50.0, 50.0));
        s.pointer_released();
        let badge = s.elements.last().unwrap().clone();
        assert!(rotate_handle(&badge, None).is_none());
        assert!(!is_rotatable(&badge));
    }

    #[test]
    fn rotate_handle_flips_below_when_no_room_above() {
        let el = Element {
            id: 1,
            bounds: Rect::new(50.0, 5.0, 40.0, 40.0),
            stroke: 0xFFFF_0000,
            stroke_width: 2.0,
            line_style: LineStyle::Solid,
            shape: Shape::Ellipse,
            stroke_enabled: true,
            fill: None,
            arrow_ends: ArrowEnds::End,
            arrow_head: ArrowHead::default(),
            rotation: 0.0,
        };
        let view = Rect::new(0.0, 0.0, 200.0, 200.0);
        let h = rotate_handle(&el, Some(view)).unwrap();
        assert!((h.y - (45.0 + ROTATE_HANDLE_GAP)).abs() < 1e-9);
    }

    #[test]
    fn normalize_rotation_wraps_to_half_open_pi() {
        use std::f64::consts::PI;
        assert!((normalize_rotation(3.0 * PI) - PI).abs() < 1e-9);
        assert!((normalize_rotation(-PI / 2.0) + PI / 2.0).abs() < 1e-9);
        assert!((normalize_rotation(2.5 * PI) - PI / 2.0).abs() < 1e-9);
    }
}
