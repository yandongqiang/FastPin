//! 对话气泡 / 思考气泡 / 带框文字的几何与文字排版。
//!
//! 这里只有平台无关的纯函数（只依赖 `crate::geom`），预览（`annotate`）、
//! 导出（`composite`）和编辑状态机（`editor`）共用同一套结果：
//!
//! - 主体轮廓：圆角矩形、椭圆、（圆角）菱形、手绘云朵；
//! - 对话尾巴（一个气泡可以有 0 到多条）：两个基部落在主体轮廓上、关于
//!   「主体中心 → 尖端」轴对称，所有尾巴的腰与主体轮廓合成**一条**无缝
//!   闭合路径（根部没有接缝线，重叠的尾巴之间也没有内部线）；
//! - 思考尾巴：每条尾巴一串沿中心 → 尖端轴、由大到小的圆点，最后一个圆点
//!   落在尖端；
//! - 文字区：按主体形状算出安全内容框，文字在框内居中、自动换行，
//!   主体只会随文字长大（从左上角往右下长），不会缩小。
//!
//! Portions of this file are ported from Snow Draw Engine
//! (snow_draw_engine_qt/crates/snow-draw-engine-document/src/speech_bubble.rs,
//! .../speech_bubble/thought_bubble.rs, .../diamond.rs and
//! .../snow-draw-engine-editor/src/speech_bubble.rs, revision 4304778),
//! Copyright (C) 2026 mg-chao, licensed under the Apache License, Version 2.0
//! (https://www.apache.org/licenses/LICENSE-2.0).
//! Changes: adapted to FastPin's unrotated, absolute-coordinate element model
//! (tails identified by index instead of id); contours are flattened to polylines for FastPin's coverage
//! masks; the rounded diamond uses one uniform radius; the geometry cache is
//! not ported.
//! As part of FastPin, the combined work is distributed under
//! GPL-3.0-or-later.

use crate::geom::{Point, Rect};

/// 尾巴半张角上限：基部离尖端轴最多 60°。
pub const MAX_HALF_ANGLE: f64 = std::f64::consts::FRAC_PI_3;
/// 基部宽度下限，避免除零。
pub const MIN_BASE_WIDTH: f64 = 0.001;
/// 新尾巴的默认基部宽度（image px），与 Snow Shot 的 32 / zoom 一致。
pub const DEFAULT_BASE_WIDTH: f64 = 32.0;
/// 文字与主体内边缘的固定留白（image px），与 Snow Shot 相同。
pub const TEXT_PADDING: f64 = 5.0;
/// 文字工具单击放置的带框文字，自然宽度超过这里才换行。
pub const MAX_NATURAL_WIDTH: f64 = 560.0;
/// 「加尾巴」控制点在主体底边下方的距离（image px）。
pub const ADD_TAIL_OFFSET: f64 = 22.0;
/// 「加尾巴」控制点到可见区域边缘至少留的距离（image px）：圆点半径
/// （6 + 1 px 白边）加一点余量，保证整个圆点可见、可点。
pub const ADD_TAIL_MARGIN: f64 = 10.0;

const MAX_TRAIL_CIRCLES: usize = 3;

/// 主体形状。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyShape {
    Rect,
    Ellipse,
    Diamond,
    /// 思考气泡的云朵主体。
    Cloud,
}

/// 一个主体：外接框 + 形状 + 圆角（对矩形和菱形生效）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Body {
    pub bounds: Rect,
    pub shape: BodyShape,
    pub corner_radius: f64,
}

/// 一条尾巴：尖端（绝对坐标）+ 基部宽度（沿主体轮廓的弦长，image px）。
///
/// 基部的位置不存：它由主体轮廓和「中心 → 尖端」方向算出来，所以移动尖端
/// 时根部会沿轮廓滑动，改主体形状/大小时根部始终贴着新的轮廓。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BubbleTail {
    pub tip: Point,
    pub base_width: f64,
}

impl BubbleTail {
    /// 新气泡的默认尾巴：从主体底边偏左伸出，指向左下方。
    pub fn default_for(bounds: Rect) -> Self {
        Self {
            tip: Point {
                x: bounds.x + bounds.width * 0.34,
                y: bounds.y + bounds.height + (bounds.height * 0.36).clamp(20.0, 48.0),
            },
            base_width: DEFAULT_BASE_WIDTH
                .min(bounds.width / 4.0)
                .max(MIN_BASE_WIDTH),
        }
    }

    pub(crate) fn move_by(&mut self, dx: f64, dy: f64) {
        self.tip.x += dx;
        self.tip.y += dy;
    }

    pub(crate) fn scaled(&mut self, k: f64) {
        self.tip.x *= k;
        self.tip.y *= k;
        self.base_width = (self.base_width * k).max(MIN_BASE_WIDTH);
    }
}

/// 渲染/命中用的展平几何，全部是绝对坐标。
#[derive(Clone, Debug, PartialEq)]
pub struct Geometry {
    /// 闭合轮廓（不重复首点）。对话气泡是主体 + 尾巴合成的一条轮廓；
    /// 思考气泡和无尾巴主体就是主体轮廓。
    pub outline: Vec<Point>,
    /// 轮廓关于这个点是星形的，填充用它做扇形剖分。
    pub center: Point,
    /// 思考气泡尾巴的圆点（圆心，半径）。
    pub circles: Vec<(Point, f64)>,
    /// 每条尾巴的两个基部（与传入的尾巴一一对应），给控制点用；尖端藏在
    /// 主体里、画不出来的尾巴为 `None`。
    pub bases: Vec<Option<[Point; 2]>>,
}

// ---- body ------------------------------------------------------------------

impl Body {
    pub fn new(bounds: Rect, shape: BodyShape, corner_radius: f64) -> Self {
        Self {
            bounds,
            shape,
            corner_radius,
        }
    }

    pub fn center(&self) -> Point {
        Point {
            x: self.bounds.x + self.bounds.width * 0.5,
            y: self.bounds.y + self.bounds.height * 0.5,
        }
    }

    fn to_local(self, p: Point) -> Point {
        let c = self.center();
        Point {
            x: p.x - c.x,
            y: p.y - c.y,
        }
    }

    fn to_abs(self, p: Point) -> Point {
        let c = self.center();
        Point {
            x: p.x + c.x,
            y: p.y + c.y,
        }
    }

    /// 实际生效的圆角：矩形不超过短边一半；菱形（端口自 Snow Shot
    /// `speech_bubble_body_proxy` + `normalize_shape_corner_radii`）不超过短边
    /// 1/4，保证居中的半尺寸内容框仍在主体里，再按「同一条边上两端的切点
    /// 不交叉」收紧；椭圆、云朵没有圆角。
    pub fn effective_radius(&self) -> f64 {
        if !self.corner_radius.is_finite() {
            return 0.0;
        }
        let (w, h) = (self.bounds.width.max(0.0), self.bounds.height.max(0.0));
        match self.shape {
            BodyShape::Rect => self.corner_radius.clamp(0.0, w.min(h) / 2.0),
            BodyShape::Diamond => {
                let (a, b) = (w / 2.0, h / 2.0);
                if !(a > 0.0 && b > 0.0) {
                    return 0.0;
                }
                self.corner_radius
                    .clamp(0.0, w.min(h) / 4.0)
                    .min(a * b / a.hypot(b))
            }
            BodyShape::Ellipse | BodyShape::Cloud => 0.0,
        }
    }

    fn segments(&self) -> Vec<Segment> {
        body_segments(
            self.shape,
            self.bounds.width,
            self.bounds.height,
            self.effective_radius(),
        )
    }

    /// 严格在主体内部（轮廓上不算）。
    pub fn contains(&self, p: Point) -> bool {
        point_inside_body(&self.segments(), self.to_local(p))
    }

    /// 只有主体、不带尾巴的展平轮廓（绝对坐标）。
    #[cfg(test)]
    pub fn outline(&self) -> Vec<Point> {
        let segs = self.segments();
        flatten(&segs).into_iter().map(|p| self.to_abs(p)).collect()
    }
}

// ---- geometry ----------------------------------------------------------------

/// 主体 + 任意条尾巴的完整几何。尖端落在主体里面的尾巴不画（`bases`
/// 对应位置为 `None`）。
pub fn geometry(body: &Body, tails: &[BubbleTail], stroke_width: f64) -> Geometry {
    let segs = body.segments();
    let center = body.center();
    let mut g = Geometry {
        outline: Vec::new(),
        center,
        circles: Vec::new(),
        bases: vec![None; tails.len()],
    };
    if segs.is_empty() {
        return g;
    }
    let visible: Vec<(usize, LocalTail)> = tails
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            t.tip.x.is_finite()
                && t.tip.y.is_finite()
                && !point_inside_body(&segs, body.to_local(t.tip))
                && body.to_local(t.tip) != (Point { x: 0.0, y: 0.0 })
        })
        .map(|(i, t)| {
            (
                i,
                LocalTail {
                    tip: body.to_local(t.tip),
                    base_width: t.base_width.max(MIN_BASE_WIDTH),
                },
            )
        })
        .collect();
    if visible.is_empty() {
        g.outline = flatten(&segs).into_iter().map(|p| body.to_abs(p)).collect();
        return g;
    }
    if body.shape == BodyShape::Cloud {
        g.outline = flatten(&segs).into_iter().map(|p| body.to_abs(p)).collect();
        for (i, local) in &visible {
            let circles = thought_circles(&segs, local, stroke_width.max(0.0));
            let first = circles.first().map_or(local.tip, |c| c.0);
            let bases = thought_base_points(local, first);
            g.circles
                .extend(circles.into_iter().map(|(c, r)| (body.to_abs(c), r)));
            g.bases[*i] = Some(bases.map(|p| body.to_abs(p)));
        }
        return g;
    }
    let triangles: Vec<[Point; 3]> = visible
        .iter()
        .map(|(_, local)| {
            let [left, right] = tail_bases(&segs, local);
            [left, local.tip, right]
        })
        .collect();
    let outline = merged_outline(&segs, &triangles);
    g.outline = flatten(&outline)
        .into_iter()
        .map(|p| body.to_abs(p))
        .collect();
    for ((i, _), tri) in visible.iter().zip(&triangles) {
        g.bases[*i] = Some([body.to_abs(tri[0]), body.to_abs(tri[2])]);
    }
    g
}

/// 尖端是否被主体吞掉（严格落在主体轮廓内，或正好在主体中心）。这样的
/// 尾巴画不出来：用户把尖端拖进主体就删掉它（Snow Shot 同款）。
pub fn swallows(body: &Body, tip: Point) -> bool {
    body.contains(tip) || body.to_local(tip) == (Point { x: 0.0, y: 0.0 })
}

/// 「加尾巴」控制点：默认在主体底边中点再往下 `ADD_TAIL_OFFSET`。
///
/// `view` 是宿主里标注实际可见的区域（edit 坐标；截图：选区，贴图：整组
/// 画布；`None` 不限制）。下方放不下（圆点连同 `ADD_TAIL_MARGIN` 会出界）
/// 时改放到主体顶边中点上方；上下都放不下时选空间大的一边，并把圆点夹回
/// 可见区域内，保证总能点到。横向同样夹回可见区域。绘制和命中都走这里，
/// 两边位置必然一致；单击时新尾巴的尖端就是这个点，放在上方时自然朝上。
pub fn add_tail_anchor(bounds: Rect, view: Option<Rect>) -> Point {
    let x = bounds.x + bounds.width * 0.5;
    let below = bounds.y + bounds.height + ADD_TAIL_OFFSET;
    let Some(v) = view.filter(|v| v.width > 0.0 && v.height > 0.0) else {
        return Point { x, y: below };
    };
    let (top, bottom) = (v.y + ADD_TAIL_MARGIN, v.y + v.height - ADD_TAIL_MARGIN);
    let (left, right) = (v.x + ADD_TAIL_MARGIN, v.x + v.width - ADD_TAIL_MARGIN);
    let clamp = |val: f64, lo: f64, hi: f64| {
        if lo > hi {
            (lo + hi) * 0.5
        } else {
            val.clamp(lo, hi)
        }
    };
    let above = bounds.y - ADD_TAIL_OFFSET;
    let y = if below <= bottom {
        below
    } else if above >= top {
        above
    } else {
        // 上下都放不下：选主体外空间大的一边，再夹回可见区域。
        let room_below = v.y + v.height - (bounds.y + bounds.height);
        let room_above = bounds.y - v.y;
        let preferred = if room_above > room_below {
            above
        } else {
            below
        };
        clamp(preferred, top, bottom)
    };
    Point {
        x: clamp(x, left, right),
        y,
    }
}

/// 控制点是否放在了主体上方（绘制引线时决定从顶边还是底边连出）。
pub fn add_tail_above(bounds: Rect, anchor: Point) -> bool {
    anchor.y < bounds.y + bounds.height * 0.5
}

/// 在 `tip` 处新加的尾巴：基部宽度与新气泡的默认尾巴相同。
pub fn new_tail_at(bounds: Rect, tip: Point) -> BubbleTail {
    BubbleTail {
        tip,
        base_width: DEFAULT_BASE_WIDTH
            .min(bounds.width / 4.0)
            .max(MIN_BASE_WIDTH),
    }
}

/// 拖动基部控制点到 `p` 时的新基部宽度（与 Snow Shot 相同：对话尾巴按
/// 张角在真实轮廓上求弦长，思考尾巴按到尖端轴的垂距）。
pub fn base_width_from_point(body: &Body, tail: &BubbleTail, p: Point) -> f64 {
    let tip = body.to_local(tail.tip);
    let p = body.to_local(p);
    if body.shape == BodyShape::Cloud {
        let length = tip.x.hypot(tip.y).max(f64::EPSILON);
        return (2.0 * cross(tip, p).abs() / length).max(MIN_BASE_WIDTH);
    }
    if p.x == 0.0 && p.y == 0.0 {
        return tail.base_width;
    }
    let axis = tip.y.atan2(tip.x);
    let spread = wrap_angle(p.y.atan2(p.x) - axis).abs().min(MAX_HALF_ANGLE);
    base_width_at_angle(&body.segments(), axis, spread).max(MIN_BASE_WIDTH)
}

/// 点 `p` 是否落在主体 + 尾巴上（填充区、轮廓附近或思考圆点）。
pub fn hit(body: &Body, tails: &[BubbleTail], p: Point, tolerance: f64) -> bool {
    if body.bounds.contains(p) {
        return true;
    }
    let g = geometry(body, tails, 0.0);
    if point_in_polygon(&g.outline, p) {
        return true;
    }
    if g.circles
        .iter()
        .any(|(c, r)| (p.x - c.x).hypot(p.y - c.y) <= r + tolerance)
    {
        return true;
    }
    let n = g.outline.len();
    (0..n).any(|i| dist_to_segment(p, g.outline[i], g.outline[(i + 1) % n]) <= tolerance)
}

/// 主体按左上角不动长到至少 `width` × `height`（只长不缩）。
pub fn grow(bounds: Rect, width: f64, height: f64) -> Rect {
    if !width.is_finite() || !height.is_finite() {
        return bounds;
    }
    Rect::new(
        bounds.x,
        bounds.y,
        bounds.width.max(width),
        bounds.height.max(height),
    )
}

// ---- text layout ---------------------------------------------------------------

/// 一次文字测量的结果（image px）。`lines` 是排版后的每一行（软换行已拆开）。
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Measured {
    pub lines: Vec<String>,
    pub width: f64,
    pub height: f64,
    pub line_height: f64,
    /// 不可再拆的最宽片段（一个汉字 / 一个英文单词），换行宽度不能比它小。
    pub min_width: f64,
}

/// 字体：字号（image px）+ 是否粗体。测量、预览、导出共用。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Font {
    pub size: f64,
    pub bold: bool,
}

impl Font {
    #[cfg(test)]
    pub fn regular(size: f64) -> Self {
        Self { size, bold: false }
    }
}

/// 多行文字的水平对齐。带框文字 / 气泡在内容框里对齐，纯文字在外接框里
/// 对齐（单行纯文字三种对齐落点相同）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

/// 测量函数：`(文字, 字体, 换行宽度)`；`None` 表示不自动换行。
pub type MeasureFn = fn(&str, Font, Option<f64>) -> Measured;

/// 存在元素上的排版结果：预览和导出都按这些行逐行绘制，保证换行一致。
#[derive(Clone, Debug, PartialEq, Default)]
pub struct TextLayout {
    pub lines: Vec<String>,
    pub line_height: f64,
}

impl TextLayout {
    pub fn from_measured(m: &Measured) -> Self {
        Self {
            lines: m.lines.clone(),
            line_height: m.line_height,
        }
    }

    pub fn scaled(&mut self, k: f64) {
        self.line_height *= k;
    }

    pub fn block_height(&self) -> f64 {
        self.lines.len() as f64 * self.line_height
    }
}

/// 文字约束：主体至少多大、内容框多大。端口自 Snow Shot
/// `speech_bubble_text_constraints`：宽度先于换行确定，高度不反过来影响宽度。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextConstraints {
    pub body_width: f64,
    pub body_height: f64,
    pub content_width: f64,
    pub content_height: f64,
}

pub fn text_constraints(
    body: &Body,
    stroke_width: f64,
    minimum_width: f64,
    ink_reserve: f64,
    text_height: f64,
) -> TextConstraints {
    let finite = |v: f64| if v.is_finite() { v.max(0.0) } else { 0.0 };
    let w0 = finite(body.bounds.width).max(1.0);
    let h0 = finite(body.bounds.height).max(1.0);
    let padding = TEXT_PADDING + finite(stroke_width) / 2.0 + finite(ink_reserve);
    let g = finite(minimum_width).max(1.0);
    let text_height = finite(text_height).max(1.0);
    let (width, height, cw, ch) = match body.shape {
        BodyShape::Ellipse | BodyShape::Diamond | BodyShape::Cloud => {
            // 椭圆：内接矩形取 1/√2；菱形：0.5；云朵在 86% 半径的椭圆外，
            // 居中 60% 的矩形在任意长宽比下都放得进那个椭圆。
            let factor = match body.shape {
                BodyShape::Ellipse => std::f64::consts::FRAC_1_SQRT_2,
                BodyShape::Diamond => 0.5,
                _ => 0.6,
            };
            let width = w0.max((g + 2.0 * padding) / factor);
            let height = h0.max((text_height + 2.0 * padding) / factor);
            (
                width,
                height,
                width * factor - 2.0 * padding,
                height * factor - 2.0 * padding,
            )
        }
        BodyShape::Rect => {
            let radius = finite(body.corner_radius);
            let k = 1.0 - std::f64::consts::FRAC_1_SQRT_2;
            let candidate = (g + 2.0 * padding) / (1.0 - k);
            let minimum = if candidate <= 2.0 * radius {
                candidate
            } else {
                g + 2.0 * padding + 2.0 * k * radius
            };
            let width = w0.max(minimum);
            let inset = padding + k * radius.min(width / 2.0);
            let height = h0.max(text_height + 2.0 * inset);
            (width, height, width - 2.0 * inset, height - 2.0 * inset)
        }
    };
    TextConstraints {
        body_width: width,
        body_height: height,
        content_width: cw.max(1.0),
        content_height: ch.max(1.0),
    }
}

/// 主体里文字可用的内容框（以主体中心居中）。
pub fn content_rect(body: &Body, stroke_width: f64, ink_reserve: f64) -> Rect {
    let c = text_constraints(body, stroke_width, 1.0, ink_reserve, 1.0);
    let center = body.center();
    Rect::new(
        center.x - c.content_width / 2.0,
        center.y - c.content_height / 2.0,
        c.content_width,
        c.content_height,
    )
}

/// 带框文字 / 气泡的排版结果。
#[derive(Clone, Debug, PartialEq)]
pub struct Fitted {
    pub bounds: Rect,
    pub layout: TextLayout,
}

/// 把 `text` 排进主体：确定换行宽度 → 测量 → 主体按需长大。
///
/// `natural` 为 true 时（文字工具单击放置的带框文字）主体宽度跟着单行文字的
/// 自然宽度走（最多 `MAX_NATURAL_WIDTH` 再换行）；为 false 时（拖出的气泡）
/// 保持用户拖出的宽度，只在比最宽的单字还窄时变宽。
pub fn fit_text(
    body: &Body,
    stroke_width: f64,
    ink_reserve: f64,
    font: Font,
    text: &str,
    natural: bool,
    measure: MeasureFn,
) -> Fitted {
    let single = measure(text, font, None);
    let mut g = single.min_width.max(1.0);
    if natural {
        g = g.max(single.width.min(MAX_NATURAL_WIDTH));
    }
    let first = text_constraints(body, stroke_width, g, ink_reserve, single.line_height);
    let wrapped = measure(text, font, Some(first.content_width));
    let height = if text.is_empty() {
        single.line_height
    } else {
        wrapped.height
    };
    let c = text_constraints(body, stroke_width, g, ink_reserve, height);
    Fitted {
        bounds: grow(body.bounds, c.body_width, c.body_height),
        layout: if text.is_empty() {
            TextLayout {
                lines: Vec::new(),
                line_height: single.line_height,
            }
        } else {
            TextLayout::from_measured(&wrapped)
        },
    }
}

/// 无框文字：不换行，外接框就是文字本身。
pub fn fit_plain_text(origin: Point, font: Font, text: &str, measure: MeasureFn) -> Fitted {
    let m = measure(text, font, None);
    Fitted {
        bounds: Rect::new(
            origin.x,
            origin.y,
            m.width.max(1.0),
            m.height.max(m.line_height).max(1.0),
        ),
        layout: TextLayout::from_measured(&m),
    }
}

/// 对齐锚点：`(left, width)` 这一段里，左对齐取左边、居中取中点、右对齐
/// 取右边。行按锚点摆放（见 `TextAlign`）。
pub fn align_anchor(left: f64, width: f64, align: TextAlign) -> f64 {
    match align {
        TextAlign::Left => left,
        TextAlign::Center => left + width / 2.0,
        TextAlign::Right => left + width,
    }
}

/// 每一行的落点：`(行, 锚点 x, 顶边 y)`，锚点含义见 `align_anchor`。
/// 带框文字在内容框里垂直居中、按 `align` 水平对齐；无框文字从外接框顶边
/// 起排，在外接框宽度里按 `align` 对齐。
pub fn line_origins<'a>(
    bounds: Rect,
    framed: Option<(&Body, f64, f64)>,
    layout: &'a TextLayout,
    align: TextAlign,
) -> Vec<(&'a str, f64, f64)> {
    let lh = layout.line_height;
    let (x, top) = match framed {
        Some((body, stroke_width, ink)) => {
            let content = content_rect(body, stroke_width, ink);
            (
                align_anchor(content.x, content.width, align),
                content.y + (content.height - layout.block_height()) / 2.0,
            )
        }
        None => (align_anchor(bounds.x, bounds.width, align), bounds.y),
    };
    layout
        .lines
        .iter()
        .enumerate()
        .map(|(i, l)| (l.as_str(), x, top + i as f64 * lh))
        .collect()
}

/// 不依赖平台字体的近似测量：汉字等宽 1em，拉丁字符 0.55em，行高 1.33em。
/// 测试和 DirectWrite 失败时的兜底都用它。
pub fn estimate_measure(text: &str, font: Font, wrap: Option<f64>) -> Measured {
    let font_size = if font.size.is_finite() && font.size > 0.0 {
        font.size
    } else {
        1.0
    };
    let line_height = (font_size * 1.33).max(1.0);
    // 粗体字形略宽（估算放宽 5%），行高不变。
    let weight = if font.bold { 1.05 } else { 1.0 };
    let char_w = |c: char| {
        if (c as u32) >= 0x2E80 {
            font_size * weight
        } else {
            font_size * 0.55 * weight
        }
    };
    let wide = |c: char| (c as u32) >= 0x2E80;
    // 不可拆的片段：一个宽字符，或一段连续的非空白窄字符。
    let mut min_width = 0.0_f64;
    let mut run = 0.0;
    for c in text.chars() {
        if wide(c) || c.is_whitespace() {
            min_width = min_width.max(run);
            run = 0.0;
            if wide(c) {
                min_width = min_width.max(char_w(c));
            }
        } else {
            run += char_w(c);
        }
    }
    min_width = min_width.max(run);
    let limit = wrap.filter(|w| w.is_finite() && *w > 0.0);
    let mut lines: Vec<String> = Vec::new();
    for para in text.split('\n') {
        let para = para.trim_end_matches('\r');
        let mut line = String::new();
        let mut width = 0.0;
        // 以「片段」为单位贪心排行：宽字符单独成片，窄字符按空白切词。
        let mut pieces: Vec<String> = Vec::new();
        let mut word = String::new();
        for c in para.chars() {
            if wide(c) {
                if !word.is_empty() {
                    pieces.push(std::mem::take(&mut word));
                }
                pieces.push(c.to_string());
            } else if c.is_whitespace() {
                word.push(c);
                pieces.push(std::mem::take(&mut word));
            } else {
                word.push(c);
            }
        }
        if !word.is_empty() {
            pieces.push(word);
        }
        for piece in pieces {
            let pw: f64 = piece.chars().map(char_w).sum();
            if let Some(limit) = limit {
                let visible = piece.trim_end().chars().map(char_w).sum::<f64>();
                if !line.is_empty() && width + visible > limit + 1e-9 {
                    lines.push(std::mem::take(&mut line));
                    width = 0.0;
                }
            }
            line.push_str(&piece);
            width += pw;
        }
        lines.push(line);
    }
    let width = lines
        .iter()
        .map(|l| l.trim_end().chars().map(char_w).sum::<f64>())
        .fold(0.0, f64::max);
    Measured {
        height: lines.len() as f64 * line_height,
        lines,
        width,
        line_height,
        min_width,
    }
}

// ---- contour math (ported) -------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct LocalTail {
    tip: Point,
    base_width: f64,
}

#[derive(Clone, Copy, Debug)]
struct Segment {
    start: Point,
    control: Option<[Point; 2]>,
    end: Point,
}

fn pt(x: f64, y: f64) -> Point {
    Point { x, y }
}
fn subtract(a: Point, b: Point) -> Point {
    pt(a.x - b.x, a.y - b.y)
}
fn cross(a: Point, b: Point) -> f64 {
    a.x * b.y - a.y * b.x
}
fn dot(a: Point, b: Point) -> f64 {
    a.x * b.x + a.y * b.y
}
fn mix(a: Point, b: Point, t: f64) -> Point {
    pt(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
}
fn mid(a: f64, b: f64) -> f64 {
    a + (b - a) * 0.5
}
fn line(start: Point, end: Point) -> Segment {
    Segment {
        start,
        control: None,
        end,
    }
}
fn cubic(start: Point, c1: Point, c2: Point, end: Point) -> Segment {
    Segment {
        start,
        control: Some([c1, c2]),
        end,
    }
}
fn wrap_angle(a: f64) -> f64 {
    use std::f64::consts::{PI, TAU};
    (a + PI).rem_euclid(TAU) - PI
}

impl Segment {
    fn tangent(self, t: f64) -> Point {
        if let Some([c1, c2]) = self.control {
            let a = subtract(c1, self.start);
            let b = subtract(c2, c1);
            let c = subtract(self.end, c2);
            mix(mix(a, b, t), mix(b, c, t), t)
        } else {
            subtract(self.end, self.start)
        }
    }
    fn eval(self, t: f64) -> Point {
        if let Some([c1, c2]) = self.control {
            let a = mix(self.start, c1, t);
            let b = mix(c1, c2, t);
            let c = mix(c2, self.end, t);
            mix(mix(a, b, t), mix(b, c, t), t)
        } else {
            mix(self.start, self.end, t)
        }
    }
    fn split(self, t: f64) -> (Self, Self) {
        if let Some([c1, c2]) = self.control {
            let a = mix(self.start, c1, t);
            let b = mix(c1, c2, t);
            let c = mix(c2, self.end, t);
            let d = mix(a, b, t);
            let e = mix(b, c, t);
            let middle = mix(d, e, t);
            (
                cubic(self.start, a, d, middle),
                cubic(middle, e, c, self.end),
            )
        } else {
            let middle = self.eval(t);
            (line(self.start, middle), line(middle, self.end))
        }
    }
    fn interval(self, a: f64, b: f64) -> Self {
        if a <= 0.0 {
            return self.split(b).0;
        }
        let after = self.split(a).1;
        after.split((b - a) / (1.0 - a)).0
    }
    fn hull_len(self) -> f64 {
        let d = |a: Point, b: Point| (a.x - b.x).hypot(a.y - b.y);
        match self.control {
            Some([c1, c2]) => d(self.start, c1) + d(c1, c2) + d(c2, self.end),
            None => d(self.start, self.end),
        }
    }
}

/// 把首尾相接的分段展平成折线（不重复首点）。曲线大约每 2 px 一个点。
fn flatten(segments: &[Segment]) -> Vec<Point> {
    let mut out: Vec<Point> = Vec::new();
    if let Some(first) = segments.first() {
        out.push(first.start);
    }
    for s in segments {
        match s.control {
            None => out.push(s.end),
            Some(_) => {
                let n = (s.hull_len() / 2.0).ceil().clamp(2.0, 48.0) as usize;
                for i in 1..=n {
                    out.push(s.eval(i as f64 / n as f64));
                }
            }
        }
    }
    // 去掉相邻重复点和与首点重合的末点。
    out.dedup_by(|a, b| (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9);
    if out.len() > 1 {
        let (f, l) = (out[0], out[out.len() - 1]);
        if (f.x - l.x).abs() < 1e-9 && (f.y - l.y).abs() < 1e-9 {
            out.pop();
        }
    }
    out
}

fn arc_segments(center: Point, rx: f64, ry: f64, start: f64, sweep: f64) -> Vec<Segment> {
    let count = (sweep.abs() / std::f64::consts::FRAC_PI_2 - 1e-12)
        .ceil()
        .max(1.0) as usize;
    let step = sweep / count as f64;
    (0..count)
        .map(|i| {
            let a = start + step * i as f64;
            let b = a + step;
            let (sa, ca) = a.sin_cos();
            let (sb, cb) = b.sin_cos();
            let k = 4.0 / 3.0 * (step / 4.0).tan();
            cubic(
                pt(center.x + rx * ca, center.y + ry * sa),
                pt(center.x + rx * (ca - k * sa), center.y + ry * (sa + k * ca)),
                pt(center.x + rx * (cb + k * sb), center.y + ry * (sb - k * cb)),
                pt(center.x + rx * cb, center.y + ry * sb),
            )
        })
        .collect()
}

/// 以主体中心为原点的轮廓分段，顺时针（屏幕坐标 y 向下）。
fn body_segments(shape: BodyShape, width: f64, height: f64, radius: f64) -> Vec<Segment> {
    use std::f64::consts::{FRAC_PI_2, PI, TAU};
    let a = width / 2.0;
    let b = height / 2.0;
    if !(a > 0.0 && b > 0.0 && a.is_finite() && b.is_finite()) {
        return Vec::new();
    }
    match shape {
        BodyShape::Cloud => cloud_segments(width, height),
        BodyShape::Ellipse => arc_segments(pt(0.0, 0.0), a, b, -FRAC_PI_2, TAU),
        BodyShape::Diamond => {
            let p = [pt(0.0, -b), pt(a, 0.0), pt(0.0, b), pt(-a, 0.0)];
            let r = radius.clamp(0.0, a.min(b));
            if r <= 0.0 {
                return (0..4).map(|i| line(p[i], p[(i + 1) % 4])).collect();
            }
            rounded_diamond_segments(a, b, r)
        }
        BodyShape::Rect => {
            let r = radius.clamp(0.0, a.min(b));
            let entries = [pt(-a + r, -b), pt(a, -b + r), pt(a - r, b), pt(-a, b - r)];
            let exits = [pt(a - r, -b), pt(a, b - r), pt(-a + r, b), pt(-a, -b + r)];
            let centers = [
                pt(a - r, -b + r),
                pt(a - r, b - r),
                pt(-a + r, b - r),
                pt(-a + r, -b + r),
            ];
            let angles = [-FRAC_PI_2, 0.0, FRAC_PI_2, PI];
            let mut segments = Vec::with_capacity(8);
            for i in 0..4 {
                if (entries[i].x - exits[i].x).abs() > 1e-12
                    || (entries[i].y - exits[i].y).abs() > 1e-12
                {
                    segments.push(line(entries[i], exits[i]));
                }
                if r > 0.0 {
                    segments.extend(arc_segments(centers[i], r, r, angles[i], FRAC_PI_2));
                }
            }
            segments
        }
    }
}

/// 圆角菱形（端口自 Snow Shot `diamond.rs` `RoundedDiamond`）：每个尖角
/// 换成与两条边相切、半径 `r` 的圆弧。顶 / 底角的切点离顶点 `r·b/a`，
/// 左 / 右角 `r·a/b`；圆心在对称轴上，离顶点 `r / sin(半角)`。从顶角的
/// 圆弧开始顺时针：圆弧 → 边 → 圆弧 → …，调用方保证两端切点不交叉。
fn rounded_diamond_segments(a: f64, b: f64, r: f64) -> Vec<Segment> {
    let e = a.hypot(b);
    // 第 i 条边（顶点 i → i+1）的外法线（单位向量）。
    let normals = [
        pt(b / e, -a / e),
        pt(b / e, a / e),
        pt(-b / e, a / e),
        pt(-b / e, -a / e),
    ];
    // 顶点到圆心的距离：r / sin(半角)；顶 / 底角 sin = a/e，左 / 右角 b/e。
    let centers = [
        pt(0.0, -b + r * e / a),
        pt(a - r * e / b, 0.0),
        pt(0.0, b - r * e / a),
        pt(-a + r * e / b, 0.0),
    ];
    let mut segments = Vec::with_capacity(12);
    for i in 0..4 {
        let (n_in, n_out) = (normals[(i + 3) % 4], normals[i]);
        let start = n_in.y.atan2(n_in.x);
        let mut sweep = n_out.y.atan2(n_out.x) - start;
        while sweep <= 0.0 {
            sweep += std::f64::consts::TAU;
        }
        let c = centers[i];
        segments.extend(arc_segments(c, r, r, start, sweep));
        let exit = pt(c.x + r * n_out.x, c.y + r * n_out.y);
        let nc = centers[(i + 1) % 4];
        let entry = pt(nc.x + r * n_out.x, nc.y + r * n_out.y);
        if (exit.x - entry.x).abs() > 1e-12 || (exit.y - entry.y).abs() > 1e-12 {
            segments.push(line(exit, entry));
        }
    }
    segments
}

/// 手绘云朵：100 × 100 框里的 14 段三次曲线，大小不一的云团加内凹小扇贝，
/// 四个极值点贴边，轮廓关于中心是星形的（端口自 Snow Shot）。
fn cloud_segments(width: f64, height: f64) -> Vec<Segment> {
    let map = |[x, y]: [f64; 2]| pt(width * (x / 100.0 - 0.5), height * (y / 100.0 - 0.5));
    let mut start = map([47.0, 0.0]);
    [
        [[55.0, 0.0], [61.0, 4.0], [64.0, 11.5]],
        [[72.0, 5.0], [84.0, 10.0], [85.0, 24.5]],
        [[94.0, 22.0], [100.0, 30.0], [98.0, 43.5]],
        [[99.4, 46.0], [100.0, 49.0], [100.0, 52.0]],
        [[100.0, 61.0], [95.0, 68.0], [89.0, 69.0]],
        [[90.0, 80.0], [82.0, 90.0], [73.0, 87.0]],
        [[68.0, 98.0], [57.0, 100.0], [49.0, 92.0]],
        [[45.0, 97.0], [41.0, 100.0], [36.0, 100.0]],
        [[30.0, 100.0], [24.0, 96.0], [22.0, 89.0]],
        [[11.0, 93.0], [3.0, 81.0], [7.0, 69.0]],
        [[2.0, 65.0], [0.0, 60.0], [0.0, 54.0]],
        [[0.0, 45.0], [4.0, 38.0], [10.0, 36.0]],
        [[6.0, 24.0], [15.0, 12.0], [27.0, 16.0]],
        [[30.0, 5.0], [38.0, 0.0], [47.0, 0.0]],
    ]
    .into_iter()
    .map(|[a, b, end]| {
        let end = map(end);
        let segment = cubic(start, map(a), map(b), end);
        start = end;
        segment
    })
    .collect()
}

/// 用导数区间隔离三次方程的根，避免脆弱的闭式解。
fn polynomial_roots(mut c: [f64; 4]) -> Vec<f64> {
    let scale = c.iter().map(|v| v.abs()).fold(0.0, f64::max);
    if scale == 0.0 || !scale.is_finite() {
        return Vec::new();
    }
    for value in &mut c {
        *value /= scale;
    }
    let eval = |t: f64| ((c[0] * t + c[1]) * t + c[2]) * t + c[3];
    let mut divisions = vec![0.0, 1.0];
    let qa = 3.0 * c[0];
    let qb = 2.0 * c[1];
    let qc = c[2];
    if qa.abs() <= 1e-14 {
        if qb.abs() > 1e-14 {
            divisions.push(-qc / qb);
        }
    } else {
        let discriminant = qb * qb - 4.0 * qa * qc;
        if discriminant >= 0.0 {
            let root = discriminant.sqrt();
            let q = -0.5 * (qb + root.copysign(qb));
            if q != 0.0 {
                divisions.push(q / qa);
                divisions.push(qc / q);
            } else {
                divisions.push(-qb / (2.0 * qa));
            }
        }
    }
    divisions.retain(|t| t.is_finite() && (0.0..=1.0).contains(t));
    divisions.sort_by(f64::total_cmp);
    divisions.dedup_by(|a, b| (*a - *b).abs() < 1e-12);
    let mut roots = Vec::new();
    for &t in &divisions {
        if eval(t).abs() < 1e-12 {
            roots.push(t);
        }
    }
    for pair in divisions.windows(2) {
        let mut a = pair[0];
        let mut b = pair[1];
        let mut fa = eval(a);
        if fa * eval(b) >= 0.0 {
            continue;
        }
        for _ in 0..48 {
            let m = mid(a, b);
            let fm = eval(m);
            if fa * fm <= 0.0 {
                b = m;
            } else {
                a = m;
                fa = fm;
            }
        }
        roots.push(mid(a, b));
    }
    roots.sort_by(f64::total_cmp);
    roots.dedup_by(|a, b| (*a - *b).abs() < 1e-10);
    roots
}

/// 分段与直线 `from + s * direction` 的交点参数 t。
fn intersections(segment: Segment, from: Point, direction: Point) -> Vec<f64> {
    let coordinate_scale = [
        segment.start.x,
        segment.start.y,
        segment.end.x,
        segment.end.y,
        from.x,
        from.y,
        direction.x,
        direction.y,
    ]
    .into_iter()
    .map(f64::abs)
    .fold(1.0, f64::max);
    let direction = pt(
        direction.x / coordinate_scale,
        direction.y / coordinate_scale,
    );
    let value = |p: Point| {
        cross(
            pt(
                (p.x - from.x) / coordinate_scale,
                (p.y - from.y) / coordinate_scale,
            ),
            direction,
        )
    };
    let v0 = value(segment.start);
    let v3 = value(segment.end);
    if let Some([c1, c2]) = segment.control {
        let v1 = value(c1);
        let v2 = value(c2);
        polynomial_roots([
            -v0 + 3.0 * v1 - 3.0 * v2 + v3,
            3.0 * v0 - 6.0 * v1 + 3.0 * v2,
            -3.0 * v0 + 3.0 * v1,
            v0,
        ])
    } else if (v3 - v0).abs() > f64::MIN_POSITIVE {
        let t = -v0 / (v3 - v0);
        if (0.0..=1.0).contains(&t) {
            vec![t]
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    }
}

/// 中心沿 `angle` 方向到轮廓的距离。
fn ray_radius(body: &[Segment], angle: f64) -> f64 {
    let (sin, cos) = angle.sin_cos();
    let direction = pt(cos, sin);
    body.iter()
        .flat_map(|segment| {
            intersections(*segment, pt(0.0, 0.0), direction)
                .into_iter()
                .map(|t| dot(segment.eval(t), direction))
        })
        .filter(|radius| *radius > 0.0)
        .fold(f64::INFINITY, f64::min)
}

fn point_inside_body(body: &[Segment], point: Point) -> bool {
    if body.is_empty() || !point.x.is_finite() || !point.y.is_finite() {
        return false;
    }
    let distance = point.x.hypot(point.y);
    if distance == 0.0 {
        return true;
    }
    let radius = ray_radius(body, point.y.atan2(point.x));
    distance < radius - 1e-9 * radius.max(1.0)
}

fn visible_base(body: &[Segment], angle: f64, tip: Point) -> bool {
    let (sin, cos) = angle.sin_cos();
    let ray = pt(cos, sin);
    let mut visible = false;
    let mut along_flat_face = false;
    for segment in body {
        for t in intersections(*segment, pt(0.0, 0.0), ray) {
            let point = segment.eval(t);
            if dot(point, ray) <= 0.0 {
                continue;
            }
            let tangent = segment.tangent(t);
            let scale = tangent.x.abs().max(tangent.y.abs());
            if scale == 0.0 {
                continue;
            }
            let tangent = pt(tangent.x / scale, tangent.y / scale);
            let outward = pt(tangent.y, -tangent.x);
            let to_tip = subtract(tip, point);
            let normal = dot(to_tip, outward);
            // 沿平直边出去的腰会在这条边的远端才离开主体，不能用这里当基部。
            let forward = dot(to_tip, tangent);
            if segment.control.is_none()
                && normal.abs() <= 1e-12
                && ((t < 1.0 - 1e-10 && forward > 0.0) || (t > 1e-10 && forward < 0.0))
            {
                along_flat_face = true;
            }
            // 凸轮廓：落在支撑切线外侧的腰不会再穿回主体。
            visible |= normal >= -1e-12;
        }
    }
    visible && !along_flat_face
}

fn effective_half_angle(body: &[Segment], tail: &LocalTail) -> f64 {
    let axis = tail.tip.y.atan2(tail.tip.x);
    let radius = ray_radius(body, axis);
    if tail.tip.x.hypot(tail.tip.y) <= radius + 1e-9 * radius.max(1.0) {
        return 0.0;
    }
    let visible = |spread: f64| {
        visible_base(body, axis - spread, tail.tip) && visible_base(body, axis + spread, tail.tip)
    };
    let mut low = 0.0;
    let mut high = MAX_HALF_ANGLE;
    // 在真实轮廓上解弦长，而不是用中心到边界的半径去缩放角度。
    for _ in 0..36 {
        let m = mid(low, high);
        if base_width_at_angle(body, axis, m) < tail.base_width {
            low = m;
        } else {
            high = m;
        }
    }
    let requested = mid(low, high);
    if visible(requested) {
        return requested;
    }
    low = 0.0;
    high = requested;
    for _ in 0..36 {
        let m = mid(low, high);
        if visible(m) {
            low = m;
        } else {
            high = m;
        }
    }
    // 留一点余量，避开切点处的双重交点放大浮点误差。
    low * (1.0 - 1e-5)
}

fn tail_bases(body: &[Segment], tail: &LocalTail) -> [Point; 2] {
    let axis = tail.tip.y.atan2(tail.tip.x);
    let spread = effective_half_angle(body, tail);
    bases_at_angle(body, axis, spread)
}

fn base_width_at_angle(body: &[Segment], axis: f64, spread: f64) -> f64 {
    let [left, right] = bases_at_angle(body, axis, spread);
    (left.x - right.x).hypot(left.y - right.y)
}

fn bases_at_angle(body: &[Segment], axis: f64, spread: f64) -> [Point; 2] {
    [-spread, spread].map(|offset| {
        let angle = axis + offset;
        let radius = ray_radius(body, angle);
        let (sin, cos) = angle.sin_cos();
        pt(radius * cos, radius * sin)
    })
}

/// 主体轮廓 + 若干尾巴三角合成一条外轮廓：主体上被三角盖住的那段
/// （基部之间）删掉，三角的腰只保留主体外、且不被别的三角盖住的部分，
/// 按极角排序首尾相接。两条尾巴重叠时，后加的尾巴落在先加的三角里的腰
/// 不画（端口自 Snow Shot `build_geometry`，用下标代替尾巴 id）。
fn merged_outline(body: &[Segment], triangles: &[[Point; 3]]) -> Vec<Segment> {
    let mut outline = Vec::new();
    let mut candidates: Vec<(Segment, Option<usize>)> = body.iter().map(|s| (*s, None)).collect();
    for (i, triangle) in triangles.iter().enumerate() {
        candidates.push((line(triangle[0], triangle[1]), Some(i)));
        candidates.push((line(triangle[1], triangle[2]), Some(i)));
    }
    for (segment, owner) in candidates {
        if (segment.start.x - segment.end.x).hypot(segment.start.y - segment.end.y) < 1e-12 {
            continue;
        }
        let mut cuts = vec![0.0, 1.0];
        for (i, triangle) in triangles.iter().enumerate() {
            if owner != Some(i) {
                for k in 0..3 {
                    cuts.extend(intersections(
                        segment,
                        triangle[k],
                        subtract(triangle[(k + 1) % 3], triangle[k]),
                    ));
                }
            }
        }
        if owner.is_some() {
            for edge in body {
                let delta = subtract(segment.end, segment.start);
                for t in intersections(*edge, segment.start, delta) {
                    let p = edge.eval(t);
                    let scale = delta.x.abs().max(delta.y.abs());
                    if scale > 0.0 {
                        let d = pt(delta.x / scale, delta.y / scale);
                        let u = dot(subtract(p, segment.start), d) / (scale * dot(d, d));
                        if (0.0..=1.0).contains(&u) {
                            cuts.push(u);
                        }
                    }
                }
            }
        }
        cuts.sort_by(f64::total_cmp);
        cuts.dedup_by(|a, b| (*a - *b).abs() < 1e-10);
        for pair in cuts.windows(2) {
            if pair[1] - pair[0] < 1e-10 {
                continue;
            }
            let m = mid(pair[0], pair[1]);
            let middle = segment.eval(m);
            if owner.is_some() {
                // 腰在主体里面的部分不要。
                let radius = ray_radius(body, middle.y.atan2(middle.x));
                if middle.x.hypot(middle.y) <= radius + 1e-9 * radius.max(1.0) {
                    continue;
                }
            }
            let tangent = subtract(
                segment.eval((m + 1e-6).min(1.0)),
                segment.eval((m - 1e-6).max(0.0)),
            );
            let outward = pt(tangent.y, -tangent.x);
            // 被别的尾巴三角盖住的那段不要：主体上的就是尾巴根部（接缝），
            // 腰上的就是两条尾巴重叠的部分。
            let hidden = triangles.iter().enumerate().any(|(i, triangle)| {
                owner != Some(i)
                    && (triangle_covers_outward(*triangle, middle, outward)
                        || owner.is_some_and(|j| i < j) && triangle_contains(*triangle, middle))
            });
            if !hidden {
                outline.push(segment.interval(pair[0], pair[1]));
            }
        }
    }
    let angle = |p: Point| p.y.atan2(p.x).rem_euclid(std::f64::consts::TAU);
    outline.sort_by(|a, b| angle(a.start).total_cmp(&angle(b.start)));
    outline
}

/// 点在三角形内或边上（退化三角形算不包含）。
fn triangle_contains(triangle: [Point; 3], point: Point) -> bool {
    let a = subtract(triangle[1], triangle[0]);
    let b = subtract(triangle[2], triangle[0]);
    let scale =
        a.x.abs()
            .max(a.y.abs())
            .max(b.x.abs())
            .max(b.y.abs())
            .max(1.0);
    if cross(pt(a.x / scale, a.y / scale), pt(b.x / scale, b.y / scale)).abs() <= 1e-14 {
        return false;
    }
    let mut positive = false;
    let mut negative = false;
    for i in 0..3 {
        let edge = subtract(triangle[(i + 1) % 3], triangle[i]);
        let delta = subtract(point, triangle[i]);
        let scale = edge
            .x
            .abs()
            .max(edge.y.abs())
            .max(delta.x.abs())
            .max(delta.y.abs())
            .max(1.0);
        let value = cross(
            pt(edge.x / scale, edge.y / scale),
            pt(delta.x / scale, delta.y / scale),
        );
        positive |= value > 1e-12;
        negative |= value < -1e-12;
    }
    !(positive && negative)
}

fn triangle_covers_outward(triangle: [Point; 3], point: Point, outward: Point) -> bool {
    // 三角形顶点顺序 left → tip → right 在屏幕坐标里可能是任一方向，
    // 统一成正向再判断。
    let orient = cross(
        subtract(triangle[1], triangle[0]),
        subtract(triangle[2], triangle[0]),
    );
    let tri = if orient < 0.0 {
        [triangle[0], triangle[2], triangle[1]]
    } else {
        triangle
    };
    for i in 0..3 {
        let edge = subtract(tri[(i + 1) % 3], tri[i]);
        let delta = subtract(point, tri[i]);
        let scale = edge
            .x
            .abs()
            .max(edge.y.abs())
            .max(delta.x.abs())
            .max(delta.y.abs())
            .max(1.0);
        let edge = pt(edge.x / scale, edge.y / scale);
        let value = cross(edge, pt(delta.x / scale, delta.y / scale));
        if value < -1e-12 || value.abs() <= 1e-12 && cross(edge, outward) <= 0.0 {
            return false;
        }
    }
    true
}

fn segment_near_point(segment: Segment, point: Point, distance: f64, depth: u32) -> bool {
    let mut min_x = segment.start.x.min(segment.end.x);
    let mut max_x = segment.start.x.max(segment.end.x);
    let mut min_y = segment.start.y.min(segment.end.y);
    let mut max_y = segment.start.y.max(segment.end.y);
    if let Some(controls) = segment.control {
        for c in controls {
            min_x = min_x.min(c.x);
            max_x = max_x.max(c.x);
            min_y = min_y.min(c.y);
            max_y = max_y.max(c.y);
        }
    }
    if point.x < min_x - distance
        || point.x > max_x + distance
        || point.y < min_y - distance
        || point.y > max_y + distance
    {
        return false;
    }
    if segment.control.is_none() || depth >= 12 {
        return dist_to_segment(point, segment.start, segment.end) <= distance;
    }
    let (a, b) = segment.split(0.5);
    segment_near_point(a, point, distance, depth + 1)
        || segment_near_point(b, point, distance, depth + 1)
}

/// 思考尾巴圆点：间距先压缩、再缩小圆点；描边间隙是硬下限，圆点之间、
/// 圆点与主体都不会相碰（端口自 Snow Shot `thought_bubble::circles`）。
fn thought_circles(body: &[Segment], tail: &LocalTail, stroke: f64) -> Vec<(Point, f64)> {
    let distance = tail.tip.x.hypot(tail.tip.y);
    if distance <= f64::EPSILON {
        return Vec::new();
    }
    let axis = pt(tail.tip.x / distance, tail.tip.y / distance);
    let boundary = ray_radius(body, axis.y.atan2(axis.x));
    let available = (distance - boundary).max(0.0);
    let gap = (tail.base_width * 0.22)
        .min(available * 0.25)
        .max(stroke + 1.0);
    if available <= gap + stroke * 0.5 {
        return Vec::new();
    }
    let requested = tail.base_width * 0.5;
    let mut count =
        ((available / (tail.base_width + gap)).ceil() as usize).clamp(1, MAX_TRAIL_CIRCLES);
    let (weights, radius, weight_sum) = loop {
        let weights: Vec<f64> = (0..count).map(|i| 0.68_f64.powi(i as i32)).collect();
        // 终点是最后一个圆的圆心，不是它的外缘。
        let sum = 2.0 * weights.iter().sum::<f64>() - weights[count - 1];
        let radius = requested.min((available - gap * count as f64).max(0.0) / sum);
        if count == 1 || radius * weights[count - 1] > 0.75 {
            break (weights, radius, sum);
        }
        count -= 1;
    };
    let extra = (available - radius * weight_sum - gap * count as f64).max(0.0);
    let spacing = gap + extra / count as f64;
    let mut cursor = boundary + spacing;
    let mut result = Vec::with_capacity(count);
    for (i, weight) in weights.into_iter().enumerate() {
        let r = radius * weight;
        let center = if i + 1 == count {
            tail.tip
        } else {
            pt(axis.x * (cursor + r), axis.y * (cursor + r))
        };
        let clear = r > 0.25
            && !point_inside_body(body, center)
            && !body
                .iter()
                .any(|s| segment_near_point(*s, center, r + stroke + 0.5, 0));
        if clear {
            result.push((center, r));
        }
        cursor += 2.0 * r + spacing;
    }
    result
}

fn thought_base_points(tail: &LocalTail, center: Point) -> [Point; 2] {
    let length = tail.tip.x.hypot(tail.tip.y).max(f64::EPSILON);
    let offset = pt(
        -tail.tip.y / length * tail.base_width / 2.0,
        tail.tip.x / length * tail.base_width / 2.0,
    );
    [
        pt(center.x + offset.x, center.y + offset.y),
        pt(center.x - offset.x, center.y - offset.y),
    ]
}

// ---- small polygon helpers -------------------------------------------------------

/// 偶奇规则的点在多边形内判断。
pub fn point_in_polygon(poly: &[Point], p: Point) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (a, b) = (poly[i], poly[j]);
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            inside = !inside;
        }
        j = i;
    }
    inside
}

pub fn dist_to_segment(p: Point, a: Point, b: Point) -> f64 {
    let vx = b.x - a.x;
    let vy = b.y - a.y;
    let len2 = vx * vx + vy * vy;
    if len2 <= f64::EPSILON {
        return (p.x - a.x).hypot(p.y - a.y);
    }
    let t = (((p.x - a.x) * vx + (p.y - a.y) * vy) / len2).clamp(0.0, 1.0);
    (p.x - (a.x + t * vx)).hypot(p.y - (a.y + t * vy))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(shape: BodyShape, w: f64, h: f64) -> Body {
        Body::new(Rect::new(100.0, 100.0, w, h), shape, 8.0)
    }

    fn on_outline(poly: &[Point], p: Point, tol: f64) -> bool {
        let n = poly.len();
        (0..n).any(|i| dist_to_segment(p, poly[i], poly[(i + 1) % n]) <= tol)
    }

    const SHAPES: [BodyShape; 4] = [
        BodyShape::Rect,
        BodyShape::Ellipse,
        BodyShape::Diamond,
        BodyShape::Cloud,
    ];

    #[test]
    fn speech_tail_bases_sit_on_the_body_contour_for_every_shape() {
        for shape in [BodyShape::Rect, BodyShape::Ellipse, BodyShape::Diamond] {
            for tip in [
                pt(150.0, 260.0),
                pt(380.0, 130.0),
                pt(40.0, 40.0),
                pt(200.0, 20.0),
            ] {
                let b = body(shape, 200.0, 100.0);
                let tail = BubbleTail {
                    tip,
                    base_width: 30.0,
                };
                let g = geometry(&b, &[tail], 2.0);
                let [l, r] = g.bases[0].expect("visible tail");
                let outline = b.outline();
                assert!(on_outline(&outline, l, 0.6), "{shape:?} {tip:?} {l:?}");
                assert!(on_outline(&outline, r, 0.6), "{shape:?} {tip:?} {r:?}");
                // 对称：两个基部到尖端轴的角距相等。
                let c = b.center();
                let axis = (tip.y - c.y).atan2(tip.x - c.x);
                let al = wrap_angle((l.y - c.y).atan2(l.x - c.x) - axis).abs();
                let ar = wrap_angle((r.y - c.y).atan2(r.x - c.x) - axis).abs();
                assert!((al - ar).abs() < 1e-6, "{shape:?} {al} {ar}");
            }
        }
    }

    #[test]
    fn requested_base_width_is_the_chord_on_the_contour() {
        let b = body(BodyShape::Rect, 200.0, 100.0);
        let tail = BubbleTail {
            tip: pt(170.0, 260.0),
            base_width: 32.0,
        };
        let [l, r] = geometry(&b, &[tail], 2.0).bases[0].unwrap();
        assert!(((l.x - r.x).hypot(l.y - r.y) - 32.0).abs() < 0.05);
    }

    #[test]
    fn merged_outline_has_no_seam_between_the_tail_bases() {
        for shape in [BodyShape::Rect, BodyShape::Ellipse, BodyShape::Diamond] {
            let b = body(shape, 200.0, 100.0);
            let tail = BubbleTail {
                tip: pt(160.0, 270.0),
                base_width: 40.0,
            };
            let g = geometry(&b, &[tail], 2.0);
            let [l, r] = g.bases[0].unwrap();
            // 基部连线的中点在主体上，但不在合成轮廓上：根部没有横线。
            let m = pt((l.x + r.x) / 2.0, (l.y + r.y) / 2.0);
            assert!(!on_outline(&g.outline, m, 1.0), "{shape:?} seam at {m:?}");
            // 尖端在轮廓上，且是轮廓最低点。
            assert!(on_outline(&g.outline, tail.tip, 1e-6), "{shape:?}");
            let lowest = g.outline.iter().map(|p| p.y).fold(f64::MIN, f64::max);
            assert!((lowest - tail.tip.y).abs() < 1e-6);
            // 合成轮廓关于中心是星形的：填充可以从中心扇形剖分。
            let c = g.center;
            let mut last = f64::NEG_INFINITY;
            let mut wraps = 0;
            for p in &g.outline {
                let a = (p.y - c.y)
                    .atan2(p.x - c.x)
                    .rem_euclid(std::f64::consts::TAU);
                if a + 1e-9 < last {
                    wraps += 1;
                }
                last = a;
            }
            assert!(wraps <= 1, "{shape:?} outline not angularly ordered");
        }
    }

    #[test]
    fn tip_inside_the_body_draws_no_tail() {
        let b = body(BodyShape::Ellipse, 200.0, 100.0);
        let tail = BubbleTail {
            tip: b.center(),
            base_width: 32.0,
        };
        let g = geometry(&b, &[tail], 2.0);
        assert!(g.bases[0].is_none());
        assert_eq!(g.outline, b.outline());
    }

    #[test]
    fn thought_trail_shrinks_toward_the_tip_and_never_touches_the_cloud() {
        let b = body(BodyShape::Cloud, 200.0, 120.0);
        let tail = BubbleTail {
            tip: pt(120.0, 320.0),
            base_width: 32.0,
        };
        let stroke = 2.0;
        let g = geometry(&b, &[tail], stroke);
        assert!(g.circles.len() >= 2, "{:?}", g.circles);
        let last = g.circles.last().unwrap();
        assert!((last.0.x - tail.tip.x).abs() < 1e-9 && (last.0.y - tail.tip.y).abs() < 1e-9);
        for w in g.circles.windows(2) {
            assert!(w[1].1 < w[0].1, "radii must shrink: {:?}", g.circles);
            let d = (w[0].0.x - w[1].0.x).hypot(w[0].0.y - w[1].0.y);
            assert!(d > w[0].1 + w[1].1 + stroke, "circles overlap");
        }
        let outline = b.outline();
        for (c, r) in &g.circles {
            let n = outline.len();
            let nearest = (0..n)
                .map(|i| dist_to_segment(*c, outline[i], outline[(i + 1) % n]))
                .fold(f64::INFINITY, f64::min);
            assert!(nearest > r + stroke, "circle touches the cloud");
            assert!(!b.contains(*c));
        }
        // 圆点只有一个时（尖端很近）也不会碰主体。
        let near = BubbleTail {
            tip: pt(200.0, 236.0),
            base_width: 32.0,
        };
        for (c, r) in geometry(&b, &[near], stroke).circles {
            assert!(!b.contains(c) && r > 0.25);
        }
    }

    #[test]
    fn cloud_contour_touches_its_box_and_is_star_shaped() {
        let b = body(BodyShape::Cloud, 200.0, 100.0);
        let o = b.outline();
        let min_x = o.iter().map(|p| p.x).fold(f64::MAX, f64::min);
        let max_x = o.iter().map(|p| p.x).fold(f64::MIN, f64::max);
        let min_y = o.iter().map(|p| p.y).fold(f64::MAX, f64::min);
        let max_y = o.iter().map(|p| p.y).fold(f64::MIN, f64::max);
        assert!((min_x - 100.0).abs() < 0.5 && (max_x - 300.0).abs() < 0.5);
        assert!((min_y - 100.0).abs() < 0.5 && (max_y - 200.0).abs() < 0.5);
        let segs = b.segments();
        for i in 0..360 {
            let a = (i as f64).to_radians();
            let hits: usize = segs
                .iter()
                .map(|s| {
                    intersections(*s, pt(0.0, 0.0), pt(a.cos(), a.sin()))
                        .into_iter()
                        .filter(|t| dot(s.eval(*t), pt(a.cos(), a.sin())) > 0.0)
                        .count()
                })
                .sum();
            assert!(hits >= 1, "ray {i}° misses the cloud");
        }
    }

    #[test]
    fn base_drag_changes_width_only() {
        for shape in SHAPES {
            let b = body(shape, 200.0, 100.0);
            let tail = BubbleTail {
                tip: pt(170.0, 280.0),
                base_width: 20.0,
            };
            let [l, _] = geometry(&b, &[tail], 2.0).bases[0].unwrap();
            // 把基部原地拖动：宽度不变。
            let same = base_width_from_point(&b, &tail, l);
            assert!((same - 20.0).abs() < 0.2, "{shape:?} {same}");
            // 往外拖：变宽。
            let c = b.center();
            let out = pt(l.x + (l.x - c.x) * 0.0 - 30.0, l.y);
            let wider = base_width_from_point(&b, &tail, out);
            assert!(wider > same, "{shape:?} {wider} <= {same}");
        }
    }

    #[test]
    fn safe_content_rect_fits_every_contour() {
        for shape in SHAPES {
            for (w, h) in [(200.0, 100.0), (80.0, 240.0), (300.0, 40.0)] {
                let b = Body::new(Rect::new(10.0, 20.0, w, h), shape, 12.0);
                let r = content_rect(&b, 4.0, 2.0);
                for p in [
                    pt(r.x, r.y),
                    pt(r.x + r.width, r.y),
                    pt(r.x, r.y + r.height),
                    pt(r.x + r.width, r.y + r.height),
                ] {
                    assert!(b.contains(p), "{shape:?} {w}x{h} corner {p:?} outside");
                }
            }
        }
    }

    #[test]
    fn constraints_grow_body_without_height_feeding_width() {
        for shape in SHAPES {
            let b = body(shape, 90.0, 40.0);
            let short = text_constraints(&b, 2.0, 45.0, 4.0, 20.0);
            let tall = text_constraints(&b, 2.0, 45.0, 4.0, 300.0);
            assert_eq!(short.body_width, tall.body_width, "{shape:?}");
            assert_eq!(short.content_width, tall.content_width, "{shape:?}");
            assert!(tall.body_height > short.body_height);
            assert!(tall.content_height >= 300.0 - 1e-9, "{shape:?}");
            assert!(short.content_width >= 45.0 - 1e-9, "{shape:?}");
        }
    }

    #[test]
    fn fit_text_wraps_inside_and_grows_from_the_top_left() {
        for shape in SHAPES {
            let b = body(shape, 160.0, 60.0);
            let text = "这是一段比较长的说明文字，需要自动换行才能放进气泡里";
            let f = fit_text(
                &b,
                2.0,
                0.0,
                Font::regular(20.0),
                text,
                false,
                estimate_measure,
            );
            assert_eq!((f.bounds.x, f.bounds.y), (100.0, 100.0), "{shape:?}");
            assert!(f.bounds.width >= 160.0 && f.bounds.height >= 60.0);
            assert!(f.layout.lines.len() > 1, "{shape:?} did not wrap");
            let grown = Body::new(f.bounds, shape, 8.0);
            let content = content_rect(&grown, 2.0, 0.0);
            assert!(
                f.layout.block_height() <= content.height + 1e-6,
                "{shape:?}"
            );
            for l in &f.layout.lines {
                let m = estimate_measure(l, Font::regular(20.0), None);
                assert!(
                    m.width <= content.width + 1e-6,
                    "{shape:?} line {l} too wide"
                );
            }
            // 文字变短不会让主体缩回去。
            let again = Body::new(f.bounds, shape, 8.0);
            let short = fit_text(
                &again,
                2.0,
                0.0,
                Font::regular(20.0),
                "短",
                false,
                estimate_measure,
            );
            assert_eq!(short.bounds, f.bounds);
        }
    }

    #[test]
    fn natural_framed_text_stays_on_one_line() {
        let b = Body::new(Rect::new(0.0, 0.0, 1.0, 1.0), BodyShape::Rect, 8.0);
        let f = fit_text(
            &b,
            2.0,
            0.0,
            Font::regular(20.0),
            "单行带框文字",
            true,
            estimate_measure,
        );
        assert_eq!(f.layout.lines.len(), 1);
        assert!(f.bounds.width > 6.0 * 20.0);
    }

    #[test]
    fn lines_are_centered_in_the_content_box() {
        let b = body(BodyShape::Ellipse, 200.0, 120.0);
        let layout = TextLayout {
            lines: vec!["a".into(), "b".into()],
            line_height: 20.0,
        };
        let o = line_origins(b.bounds, Some((&b, 2.0, 0.0)), &layout, TextAlign::Center);
        assert_eq!(o.len(), 2);
        assert!((o[0].1 - 200.0).abs() < 1e-9);
        assert!((o[0].2 - 140.0).abs() < 1e-9 && (o[1].2 - 160.0).abs() < 1e-9);
    }

    #[test]
    fn lines_align_left_and_right_in_the_content_box() {
        let b = body(BodyShape::Rect, 200.0, 120.0);
        let layout = TextLayout {
            lines: vec!["a".into(), "bb".into()],
            line_height: 20.0,
        };
        let content = content_rect(&b, 2.0, 0.0);
        let left = line_origins(b.bounds, Some((&b, 2.0, 0.0)), &layout, TextAlign::Left);
        let right = line_origins(b.bounds, Some((&b, 2.0, 0.0)), &layout, TextAlign::Right);
        assert!(left.iter().all(|o| (o.1 - content.x).abs() < 1e-9));
        assert!(
            right
                .iter()
                .all(|o| (o.1 - (content.x + content.width)).abs() < 1e-9)
        );
        // 对齐只动水平落点，垂直位置不变。
        assert_eq!(left[1].2, right[1].2);
        // 纯文字在外接框里对齐。
        let bounds = Rect::new(10.0, 20.0, 80.0, 40.0);
        let plain = line_origins(bounds, None, &layout, TextAlign::Right);
        assert!((plain[0].1 - 90.0).abs() < 1e-9 && plain[0].2 == 20.0);
        let plain = line_origins(bounds, None, &layout, TextAlign::Left);
        assert!((plain[1].1 - 10.0).abs() < 1e-9 && (plain[1].2 - 40.0).abs() < 1e-9);
    }

    #[test]
    fn bold_measures_wider_with_the_same_line_height() {
        let regular = estimate_measure("Bold 粗体", Font::regular(20.0), None);
        let bold = estimate_measure(
            "Bold 粗体",
            Font {
                size: 20.0,
                bold: true,
            },
            None,
        );
        assert!(bold.width > regular.width);
        assert_eq!(bold.line_height, regular.line_height);
    }

    #[test]
    fn hit_covers_body_tail_and_dots() {
        let b = body(BodyShape::Rect, 200.0, 100.0);
        let tail = BubbleTail {
            tip: pt(150.0, 260.0),
            base_width: 32.0,
        };
        assert!(hit(&b, &[tail], pt(200.0, 150.0), 2.0));
        assert!(hit(&b, &[tail], pt(150.0, 250.0), 2.0));
        assert!(!hit(&b, &[tail], pt(400.0, 400.0), 2.0));
        let cloud = body(BodyShape::Cloud, 200.0, 100.0);
        let g = geometry(&cloud, &[tail], 2.0);
        let (c, _) = g.circles[0];
        assert!(hit(&cloud, &[tail], c, 0.0));
    }

    #[test]
    fn estimate_measure_wraps_cjk_per_char_and_latin_per_word() {
        let m = estimate_measure("你好世界", Font::regular(20.0), Some(45.0));
        assert_eq!(m.lines, vec!["你好", "世界"]);
        let m = estimate_measure("hello world again", Font::regular(20.0), Some(70.0));
        assert_eq!(m.lines.len(), 3, "{:?}", m.lines);
        assert!((m.min_width - 5.0 * 11.0).abs() < 1e-9);
    }

    // ---- 多条尾巴 ----

    fn strictly_inside_triangle(tri: [Point; 3], p: Point, margin: f64) -> bool {
        let orient = cross(subtract(tri[1], tri[0]), subtract(tri[2], tri[0]));
        (0..3).all(|i| {
            let a = tri[i];
            let b = tri[(i + 1) % 3];
            let e = subtract(b, a);
            let d = cross(e, subtract(p, a)) / e.x.hypot(e.y).max(1e-12);
            d * orient.signum() > margin
        })
    }

    fn triangles(g: &Geometry, tails: &[BubbleTail]) -> Vec<[Point; 3]> {
        tails
            .iter()
            .zip(&g.bases)
            .filter_map(|(t, b)| b.map(|[l, r]| [l, t.tip, r]))
            .collect()
    }

    #[test]
    fn two_tails_both_show_up_in_one_outline() {
        let bounds = Rect::new(0.0, 0.0, 160.0, 90.0);
        for shape in [BodyShape::Rect, BodyShape::Ellipse, BodyShape::Diamond] {
            let b = Body::new(bounds, shape, 8.0);
            let tails = [
                BubbleTail {
                    tip: pt(30.0, 150.0),
                    base_width: 24.0,
                },
                BubbleTail {
                    tip: pt(230.0, 20.0),
                    base_width: 24.0,
                },
            ];
            let g = geometry(&b, &tails, 2.0);
            assert_eq!(g.bases.len(), 2, "{shape:?}");
            assert!(g.bases.iter().all(|b| b.is_some()), "{shape:?}");
            for t in &tails {
                assert!(
                    g.outline
                        .iter()
                        .any(|p| (p.x - t.tip.x).hypot(p.y - t.tip.y) < 1e-6),
                    "{shape:?}: tip {:?} missing from outline",
                    t.tip
                );
            }
            // 每个基部都落在合成轮廓上（接缝处没有断开）。
            let n = g.outline.len();
            for [l, r] in g.bases.iter().flatten() {
                for q in [*l, *r] {
                    let d = (0..n)
                        .map(|i| dist_to_segment(q, g.outline[i], g.outline[(i + 1) % n]))
                        .fold(f64::INFINITY, f64::min);
                    assert!(d < 0.5, "{shape:?}: base {q:?} off the outline by {d}");
                }
            }
            // 主体内部一个都不画进轮廓：轮廓点都不在主体严格内部。
            assert!(g.outline.iter().all(|p| !b.contains(*p)), "{shape:?}");
            assert!(hit(&b, &tails, pt(230.0, 20.0), 2.0));
            assert!(hit(&b, &tails, pt(30.0, 150.0), 2.0));
            assert!(!hit(&b, &tails[..1], pt(230.0, 20.0), 2.0));
        }
    }

    #[test]
    fn overlapping_tails_merge_without_inner_edges() {
        let bounds = Rect::new(0.0, 0.0, 160.0, 90.0);
        for shape in [BodyShape::Rect, BodyShape::Ellipse, BodyShape::Diamond] {
            let b = Body::new(bounds, shape, 8.0);
            let tails = [
                BubbleTail {
                    tip: pt(60.0, 160.0),
                    base_width: 40.0,
                },
                BubbleTail {
                    tip: pt(95.0, 165.0),
                    base_width: 40.0,
                },
            ];
            let g = geometry(&b, &tails, 2.0);
            let tris = triangles(&g, &tails);
            assert_eq!(tris.len(), 2);
            // 合成后的外轮廓不会有落在另一条尾巴三角形内部的线段。
            let n = g.outline.len();
            for i in 0..n {
                let m = mix(g.outline[i], g.outline[(i + 1) % n], 0.5);
                for tri in &tris {
                    assert!(
                        !strictly_inside_triangle(*tri, m, 1e-3),
                        "{shape:?}: outline piece at {m:?} runs inside a tail"
                    );
                }
            }
            for t in &tails {
                assert!(
                    g.outline
                        .iter()
                        .any(|p| (p.x - t.tip.x).hypot(p.y - t.tip.y) < 1e-6)
                );
            }
        }
    }

    #[test]
    fn swallowed_tail_is_skipped_but_keeps_its_slot() {
        let bounds = Rect::new(0.0, 0.0, 100.0, 60.0);
        let b = Body::new(bounds, BodyShape::Rect, 0.0);
        let tails = [
            BubbleTail {
                tip: pt(50.0, 30.0),
                base_width: 20.0,
            },
            BubbleTail::default_for(bounds),
        ];
        let g = geometry(&b, &tails, 2.0);
        assert_eq!(g.bases.len(), 2);
        assert!(g.bases[0].is_none());
        assert!(g.bases[1].is_some());
        assert_eq!(g.outline, geometry(&b, &tails[1..], 2.0).outline);
        assert!(swallows(&b, pt(50.0, 30.0)));
        assert!(swallows(&b, pt(10.0, 10.0)));
        assert!(!swallows(&b, pt(50.0, 90.0)));
    }

    #[test]
    fn thought_bubble_draws_a_trail_per_tail() {
        let bounds = Rect::new(0.0, 0.0, 160.0, 100.0);
        let b = Body::new(bounds, BodyShape::Cloud, 0.0);
        let one = [BubbleTail {
            tip: pt(20.0, 170.0),
            base_width: 24.0,
        }];
        let two = [
            one[0],
            BubbleTail {
                tip: pt(240.0, 50.0),
                base_width: 24.0,
            },
        ];
        let g1 = geometry(&b, &one, 2.0);
        let g2 = geometry(&b, &two, 2.0);
        assert!(!g1.circles.is_empty());
        assert!(g2.circles.len() > g1.circles.len());
        assert_eq!(g1.outline, g2.outline, "cloud outline ignores tails");
        assert!(g2.circles.iter().any(|(c, _)| *c == pt(240.0, 50.0)));
    }

    #[test]
    fn add_tail_anchor_sits_below_the_body_and_new_tail_matches_default_width() {
        let bounds = Rect::new(10.0, 20.0, 100.0, 40.0);
        let a = add_tail_anchor(bounds, None);
        assert_eq!(a, pt(60.0, 60.0 + ADD_TAIL_OFFSET));
        assert!(!add_tail_above(bounds, a));
        let t = new_tail_at(bounds, a);
        assert_eq!(t.tip, a);
        assert_eq!(t.base_width, BubbleTail::default_for(bounds).base_width);
    }

    #[test]
    fn add_tail_anchor_stays_below_when_it_fits_in_the_view() {
        let bounds = Rect::new(10.0, 20.0, 100.0, 40.0);
        // Below: 60 + 22 = 82, + margin 10 = 92 <= 100.
        let view = Rect::new(0.0, 0.0, 200.0, 100.0);
        let a = add_tail_anchor(bounds, Some(view));
        assert_eq!(a, pt(60.0, 60.0 + ADD_TAIL_OFFSET));
        assert!(!add_tail_above(bounds, a));
    }

    #[test]
    fn add_tail_anchor_flips_above_when_below_is_clipped() {
        let bounds = Rect::new(10.0, 50.0, 100.0, 40.0);
        let view = Rect::new(0.0, 0.0, 200.0, 100.0);
        let a = add_tail_anchor(bounds, Some(view));
        assert_eq!(a, pt(60.0, 50.0 - ADD_TAIL_OFFSET));
        assert!(add_tail_above(bounds, a));
        // Exactly at the margin still counts as fitting below.
        let edge = Rect::new(0.0, 0.0, 200.0, 90.0 + ADD_TAIL_OFFSET + ADD_TAIL_MARGIN);
        assert_eq!(
            add_tail_anchor(bounds, Some(edge)),
            pt(60.0, 90.0 + ADD_TAIL_OFFSET)
        );
    }

    #[test]
    fn add_tail_anchor_clamps_inside_when_neither_side_fits() {
        let view = Rect::new(0.0, 0.0, 200.0, 100.0);
        // Body nearly fills the view; more room above (15) than below (5).
        let bounds = Rect::new(10.0, 15.0, 100.0, 80.0);
        let a = add_tail_anchor(bounds, Some(view));
        assert_eq!(a, pt(60.0, ADD_TAIL_MARGIN));
        assert!(add_tail_above(bounds, a));
        // More room below: lands at the bottom edge minus the margin.
        let bounds = Rect::new(10.0, 4.0, 100.0, 80.0);
        let a = add_tail_anchor(bounds, Some(view));
        assert_eq!(a, pt(60.0, 100.0 - ADD_TAIL_MARGIN));
        assert!(!add_tail_above(bounds, a));
        // Body centre outside the view horizontally: x is clamped too.
        let bounds = Rect::new(150.0, 10.0, 200.0, 20.0);
        let a = add_tail_anchor(bounds, Some(view));
        assert_eq!(a, pt(200.0 - ADD_TAIL_MARGIN, 30.0 + ADD_TAIL_OFFSET));
        // A degenerate view is ignored.
        let bounds = Rect::new(10.0, 50.0, 100.0, 40.0);
        assert_eq!(
            add_tail_anchor(bounds, Some(Rect::new(0.0, 0.0, 0.0, 0.0))),
            pt(60.0, 90.0 + ADD_TAIL_OFFSET)
        );
    }

    fn diamond(w: f64, h: f64, r: f64) -> Body {
        Body::new(Rect::new(100.0, 100.0, w, h), BodyShape::Diamond, r)
    }

    #[test]
    fn diamond_radius_is_capped_like_snow_shot() {
        assert_eq!(diamond(200.0, 100.0, 8.0).effective_radius(), 8.0);
        // min(w, h) / 4 = 25 caps before the edge constraint (a·b/e ≈ 44.7).
        assert_eq!(diamond(200.0, 100.0, 40.0).effective_radius(), 25.0);
        assert_eq!(diamond(40.0, 20.0, 24.0).effective_radius(), 5.0);
        assert_eq!(diamond(200.0, 100.0, -3.0).effective_radius(), 0.0);
        assert_eq!(diamond(200.0, 100.0, f64::NAN).effective_radius(), 0.0);
        assert_eq!(diamond(0.0, 100.0, 8.0).effective_radius(), 0.0);
        for shape in [BodyShape::Ellipse, BodyShape::Cloud] {
            let b = Body::new(Rect::new(0.0, 0.0, 200.0, 100.0), shape, 8.0);
            assert_eq!(b.effective_radius(), 0.0, "{shape:?}");
        }
    }

    #[test]
    fn rounded_diamond_outline_stays_in_the_sharp_diamond_and_cuts_the_tips() {
        for &(w, h, r) in &[
            (200.0, 100.0, 8.0),
            (80.0, 160.0, 20.0),
            (120.0, 120.0, 24.0),
        ] {
            let b = diamond(w, h, r);
            let r = b.effective_radius();
            let (a, bb, e) = (w / 2.0, h / 2.0, (w / 2.0f64).hypot(h / 2.0));
            let c = b.center();
            let outline = b.outline();
            assert!(outline.len() > 4);
            for p in &outline {
                let (x, y) = ((p.x - c.x).abs(), (p.y - c.y).abs());
                assert!(
                    x / a + y / bb <= 1.0 + 1e-9,
                    "{p:?} outside the sharp diamond"
                );
            }
            // The top / right tips are pulled in by r·(1/sin − 1).
            let top = outline.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
            let right = outline
                .iter()
                .map(|p| p.x)
                .fold(f64::NEG_INFINITY, f64::max);
            let top_recess = r * (e / a - 1.0);
            let right_recess = r * (e / bb - 1.0);
            assert!(
                (top - (c.y - bb + top_recess)).abs() < 0.5,
                "{w}x{h} top {top}"
            );
            assert!(
                (right - (c.x + a - right_recess)).abs() < 0.5,
                "{w}x{h} right {right}"
            );
            // Tangent points sit r·cot(half angle) from the vertex along each edge.
            let trim_top = r * bb / a;
            let t = pt(c.x + a * trim_top / e, c.y - bb + bb * trim_top / e);
            assert!(on_outline(&outline, t, 1e-6), "{w}x{h} tangent {t:?}");
            // A point just inside the old sharp tip is now outside.
            assert!(!b.contains(pt(c.x, c.y - bb + top_recess * 0.5)));
            assert!(b.contains(c));
            assert!(b.contains(pt(c.x + a * 0.5 - 1.0, c.y - bb * 0.5 + 1.0)));
        }
    }

    #[test]
    fn tails_on_a_rounded_tip_merge_into_the_outline() {
        let b = diamond(200.0, 100.0, 24.0);
        let c = b.center();
        // Straight up / right / down-left through the rounded tips, plus one
        // whose wide base straddles the arc and the straight edge.
        for (tip, bw) in [
            (pt(c.x, c.y - 140.0), 30.0),
            (pt(c.x + 220.0, c.y), 30.0),
            (pt(c.x, c.y + 120.0), 60.0),
            (pt(c.x - 230.0, c.y + 10.0), 50.0),
        ] {
            let tail = BubbleTail {
                tip,
                base_width: bw,
            };
            let g = geometry(&b, &[tail], 2.0);
            let [l, r] = g.bases[0].expect("visible tail");
            let outline = b.outline();
            assert!(on_outline(&outline, l, 0.6), "{tip:?} {l:?}");
            assert!(on_outline(&outline, r, 0.6), "{tip:?} {r:?}");
            assert!(
                g.outline.contains(&tip),
                "tip is part of the merged outline"
            );
            assert!(on_outline(&g.outline, l, 1e-6) && on_outline(&g.outline, r, 1e-6));
            assert!(hit(&b, &[tail], tip, 4.0));
        }
        // Two tails through the same rounded tip still merge into one path.
        let tails = [
            BubbleTail {
                tip: pt(c.x - 10.0, c.y - 140.0),
                base_width: 30.0,
            },
            BubbleTail {
                tip: pt(c.x + 10.0, c.y - 140.0),
                base_width: 30.0,
            },
        ];
        let g = geometry(&b, &tails, 2.0);
        assert!(g.bases.iter().all(Option::is_some));
        assert!(tails.iter().all(|t| g.outline.contains(&t.tip)));
    }

    #[test]
    fn rounded_diamond_keeps_the_half_size_content_box_inside() {
        for &(w, h) in &[(200.0, 100.0), (60.0, 180.0), (40.0, 40.0), (300.0, 24.0)] {
            let sharp = diamond(w, h, 0.0);
            let round = diamond(w, h, 24.0);
            assert_eq!(
                content_rect(&sharp, 2.0, 1.0),
                content_rect(&round, 2.0, 1.0)
            );
            let cr = content_rect(&round, 2.0, 1.0);
            for p in [
                pt(cr.x, cr.y),
                pt(cr.x + cr.width, cr.y),
                pt(cr.x, cr.y + cr.height),
                pt(cr.x + cr.width, cr.y + cr.height),
            ] {
                assert!(round.contains(p), "{w}x{h} content corner {p:?}");
            }
        }
    }

    #[test]
    fn swallowed_tip_test_follows_the_rounded_tip() {
        let b = diamond(200.0, 100.0, 24.0);
        let c = b.center();
        // Between the rounded apex and the old sharp apex: outside now.
        let e = 100.0f64.hypot(50.0);
        let recess = 24.0 * (e / 100.0 - 1.0);
        let tip = pt(c.x, c.y - 50.0 + recess * 0.5);
        assert!(!swallows(&b, tip));
        assert!(swallows(&b, pt(c.x, c.y - 10.0)));
    }
}
