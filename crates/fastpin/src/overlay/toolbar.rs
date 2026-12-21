//! Overlay toolbar catalog and placement. Ported from C# OverlayToolbarCatalog / ToolbarAnchor.

use crate::config::{PanelPosition, ToolbarPosition};
use crate::geom::{Point, Rect};

pub const COLOR: &str = "color";
pub const SELECT: &str = "select";
pub const RECT: &str = "rect";
pub const ELLIPSE: &str = "ellipse";
/// The shape tool button and the two shape kinds it exposes on the second row.
pub const SHAPE: &str = "shape";
pub const SHAPE_RECT: &str = "shapeRect";
pub const SHAPE_ELLIPSE: &str = "shapeEllipse";
pub const LINE: &str = "line";
pub const HIGHLIGHTER: &str = "highlighter";
pub const SPOTLIGHT: &str = "spotlight";
/// Spotlight cutout kind selectors on the second row when the spotlight tool is active.
pub const SPOTLIGHT_RECT: &str = "spotlightRect";
pub const SPOTLIGHT_ELLIPSE: &str = "spotlightEllipse";
pub const SPOTLIGHT_CIRCLE: &str = "spotlightCircle";
pub const ERASER: &str = "eraser";
/// The bar's arrow button (ARROW_GROUP icon) and the three arrow tool ids it
/// selects. The three variants are chosen on the properties row, not a picker.
pub const ARROW_GROUP: &str = "arrowGroup";
pub const ARROW: &str = "arrow";
pub const POLYLINE_ARROW: &str = "polylineArrow";
pub const CURVE_ARROW: &str = "curveArrow";
pub const LINE_SOLID: &str = "lineSolid";
pub const LINE_DASHED: &str = "lineDashed";
pub const LINE_CLOUD: &str = "lineCloud";
pub const PEN: &str = "pen";
pub const TEXT: &str = "text";
/// SnowShot 对话气泡：拖出主体 → 输入文字 → 尾巴可拖、可加（选中后底部的 +）、
/// 尖端拖进主体即删。
pub const SPEECH_BUBBLE: &str = "speechBubble";
pub const MOSAIC: &str = "mosaic";
pub const NUMBER: &str = "number";
pub const UNDO: &str = "undo";
pub const REDO: &str = "redo";
pub const CLEAR: &str = "clear";
/// 统一识别入口：先输出纯文本，再由识别结果窗口按需触发表格 / 公式 /
/// Markdown / 翻译。保留老 id 作为别名，历史配置中的按钮不会失效。
pub const OCR: &str = "ocr";
pub const TRANSLATE: &str = "translate";
pub const TABLE: &str = "table";
pub const LATEX: &str = "latex";
pub const BARCODE: &str = "barcode";
pub const LONG_CAPTURE: &str = "longCapture";
/// 录选区（或与选区重合的窗口）；在遮罩上点它先结束截图再开始录屏。
pub const RECORD: &str = "record";
pub const PIN: &str = "pin";
pub const SAVE: &str = "save";
pub const COMPLETE: &str = "complete";
pub const CANCEL: &str = "cancel";
pub const COPY: &str = "copy";

// ---- second-row property buttons -------------------------------------------
pub const PROP_STROKE: &str = "propStroke";
pub const PROP_FILL: &str = "propFill";
pub const PROP_ARROW_START: &str = "propArrowStart";
pub const PROP_ARROW_END: &str = "propArrowEnd";
pub const PROP_ARROW_BOTH: &str = "propArrowBoth";
pub const PROP_ARROW_NONE: &str = "propArrowNone";
pub const PROP_HEAD_FILLED: &str = "propHeadFilled";
pub const PROP_HEAD_OPEN: &str = "propHeadOpen";
pub const PROP_HEAD_BAR: &str = "propHeadBar";
/// Bubble styles offered inline on the number row.
pub const PROP_BADGE_FILLED: &str = "propBadgeFilled";
pub const PROP_BADGE_HOLLOW: &str = "propBadgeHollow";
pub const PROP_BADGE_SQUARE: &str = "propBadgeSquare";
/// 文字边框形态。
pub const PROP_TEXT_NONE: &str = "propTextNone";
pub const PROP_TEXT_RECT: &str = "propTextRect";
pub const PROP_TEXT_ELLIPSE: &str = "propTextEllipse";
pub const PROP_TEXT_DIAMOND: &str = "propTextDiamond";
/// 云朵（思考）气泡主体，只出现在气泡工具里。
pub const PROP_TEXT_THOUGHT: &str = "propTextThought";
/// 文字轮廓颜色按钮：弹出第二个色板，只写 `Session.text_outline_color`。
pub const PROP_TEXT_OUTLINE_COLOR: &str = "propTextOutlineColor";
/// 文字样式按钮（文字 / 气泡行）：弹出字号、粗体、对齐、文字颜色。
pub const PROP_TEXT_STYLE: &str = "propTextStyle";
/// 文字样式弹窗里的按钮。它们不提交正在输入的文字：样式直接作用在草稿上。
pub const PROP_TEXT_BOLD: &str = "propTextBold";
pub const PROP_TEXT_ALIGN_LEFT: &str = "propTextAlignLeft";
pub const PROP_TEXT_ALIGN_CENTER: &str = "propTextAlignCenter";
pub const PROP_TEXT_ALIGN_RIGHT: &str = "propTextAlignRight";
/// 「自动」文字颜色：纯文字跟描边色，带填充的框按填充亮度取黑 / 白。
pub const PROP_TEXT_COLOR_AUTO: &str = "propTextColorAuto";
/// 字号档位按钮（同 Snow Shot 的 S / M / L / XL）。滑块仍在，档位只是快捷值。
pub const PROP_TEXT_SIZE_S: &str = "propTextSizeS";
pub const PROP_TEXT_SIZE_M: &str = "propTextSizeM";
pub const PROP_TEXT_SIZE_L: &str = "propTextSizeL";
pub const PROP_TEXT_SIZE_XL: &str = "propTextSizeXl";
/// 档位按钮：id、按钮上的字、字号（image px）。
pub const TEXT_SIZE_PRESETS: [(&str, &str, f64); 4] = [
    (PROP_TEXT_SIZE_S, "S", 24.0),
    (PROP_TEXT_SIZE_M, "M", 30.0),
    (PROP_TEXT_SIZE_L, "L", 42.0),
    (PROP_TEXT_SIZE_XL, "XL", 54.0),
];

/// 档位按钮对应的字号；不是档位 id 时为 `None`。
pub fn text_size_preset(id: &str) -> Option<f64> {
    TEXT_SIZE_PRESETS
        .iter()
        .find(|(pid, _, _)| *pid == id)
        .map(|(_, _, size)| *size)
}

/// Stroke width range of the draggable slider, in image px.
pub const STROKE_MIN: f64 = 1.0;
pub const STROKE_MAX: f64 = 20.0;

/// Number bubble radius range, in image px (`BADGE_RADIUS` sits inside it).
pub const BADGE_MIN_RADIUS: f64 = 8.0;
pub const BADGE_MAX_RADIUS: f64 = 40.0;

/// Corner radius range for framed text / rectangular bubble bodies, in image px.
pub const CORNER_MIN: f64 = 0.0;
pub const CORNER_MAX: f64 = 24.0;

/// Glyph outline width range for text annotations, in image px. 0 disables it.
pub const TEXT_OUTLINE_MIN: f64 = 0.0;
pub const TEXT_OUTLINE_MAX: f64 = 6.0;

/// Font size range of the text-style slider, in image px. The old fixed size
/// (`editor::TEXT_FONT_SIZE` = 20) sits inside it.
pub const TEXT_FONT_MIN: f64 = 10.0;
pub const TEXT_FONT_MAX: f64 = 72.0;

pub const CUSTOMIZABLE: &[&str] = &[
    COLOR,
    SELECT,
    SHAPE,
    ARROW_GROUP,
    ARROW,
    CURVE_ARROW,
    PEN,
    HIGHLIGHTER,
    TEXT,
    SPEECH_BUBBLE,
    MOSAIC,
    SPOTLIGHT,
    ERASER,
    NUMBER,
    UNDO,
    REDO,
    CLEAR,
    OCR,
    TRANSLATE,
    BARCODE,
    LONG_CAPTURE,
    RECORD,
    PIN,
    SAVE,
    LINE_SOLID,
    LINE_DASHED,
    LINE_CLOUD,
];

pub const PHASE1_ITEMS: &[&str] = &[
    SELECT,
    SHAPE,
    ARROW_GROUP,
    PEN,
    HIGHLIGHTER,
    MOSAIC,
    SPOTLIGHT,
    ERASER,
    TEXT,
    SPEECH_BUBBLE,
    NUMBER,
    COLOR,
    LINE_SOLID,
    LINE_DASHED,
    LINE_CLOUD,
    UNDO,
    REDO,
    CLEAR,
    OCR,
    TRANSLATE,
    BARCODE,
    LONG_CAPTURE,
    RECORD,
    PIN,
    SAVE,
    COMPLETE,
    CANCEL,
];

pub const BTN: f64 = 36.0;
pub const ICON: f32 = 20.0;
/// The colour button's swatch is smaller than the svg icons so it doesn't
/// look oversized next to them.
pub const SWATCH_ICON: f32 = 16.0;
pub const PAD: f64 = 4.0;
pub const ITEM_GAP: f64 = 2.0;
pub const H: f64 = 44.0;
pub const ANCHOR_GAP: f64 = 8.0;
pub const SWATCH: f64 = 22.0;
pub const SWATCH_GAP: f64 = 6.0;

// ---- slider geometry --------------------------------------------------------
/// The properties popup has a 1 px border; children start inside it.
pub const BORDER: f64 = 1.0;
pub const ROW_GAP: f64 = 6.0;
/// Height of one label + slider + readout row. Matches the track's hit area so
/// the popup's reserved height never clips it.
pub const SLIDER_ROW_H: f64 = TRACK_HIT_H;

/// Width of the second-row stroke-width slider cell.
pub const SLIDER_W: f64 = 132.0;
/// Visible track length; the knob (KNOB px) travels inside it.
pub const SLIDER_TRACK_W: f64 = 84.0;
pub const SLIDER_READOUT_W: f64 = 40.0;
pub const TRACK_H: f64 = 6.0;
pub const TRACK_HIT_H: f64 = 28.0;
pub const KNOB: f64 = 12.0;

/// Alpha row of the colour popup: label, track, percentage readout.
pub const ALPHA_LABEL_W: f64 = 30.0;
pub const ALPHA_TRACK_W: f64 = 116.0;
pub const ALPHA_READOUT_W: f64 = 36.0;

pub fn alpha_row_width() -> f64 {
    ALPHA_LABEL_W + ROW_GAP + ALPHA_TRACK_W + ROW_GAP + ALPHA_READOUT_W
}

/// The colour popup grew a second row for the alpha slider; the swatch row
/// stays centred on the bar button.
pub fn swatches_size(n: usize) -> (f64, f64) {
    let n = n as f64;
    let swatches = PAD * 2.0 + n * SWATCH + (n - 1.0).max(0.0) * SWATCH_GAP;
    (
        swatches.max(PAD * 2.0 + alpha_row_width()),
        PAD * 2.0 + SWATCH + ROW_GAP + SLIDER_ROW_H,
    )
}

/// Width of the 「自动」 chip at the head of the text-colour swatch row.
pub const TEXT_AUTO_W: f64 = 36.0;
/// Width of one font-size preset chip (S / M / L / XL).
pub const TEXT_PRESET_W: f64 = 30.0;
/// Gap between the alignment buttons and the preset chips.
pub const TEXT_PRESET_GAP: f64 = 10.0;

/// Width of the popup's first row: bold + three alignments, then the four
/// font-size preset chips.
pub fn text_style_button_row_width() -> f64 {
    let presets = TEXT_SIZE_PRESETS.len() as f64;
    4.0 * BTN
        + 3.0 * ITEM_GAP
        + TEXT_PRESET_GAP
        + presets * TEXT_PRESET_W
        + (presets - 1.0) * ITEM_GAP
}

/// The text-style popup: a button row (bold + three alignments + font-size
/// presets), the font size slider row (same geometry as the alpha row, so
/// `alpha_track_x` maps its track) and the text-colour row (「自动」 + palette).
pub fn text_style_size(n_swatches: usize) -> (f64, f64) {
    let n = n_swatches as f64;
    let buttons = text_style_button_row_width();
    let colors = TEXT_AUTO_W + n * (SWATCH + SWATCH_GAP);
    let inner = buttons.max(alpha_row_width()).max(colors);
    (
        PAD * 2.0 + inner,
        PAD * 2.0 + BTN + ROW_GAP + SLIDER_ROW_H + ROW_GAP + SWATCH,
    )
}

/// Window-local x of the alpha track's left edge inside its popup.
pub fn alpha_track_x(popup_x: f64) -> f64 {
    popup_x + BORDER + PAD + ALPHA_LABEL_W + ROW_GAP
}

/// Pointer x mapped onto a track. The knob's own width is excluded so the
/// centre of the knob reaches both ends exactly.
pub fn slider_fraction(x: f64, track_x: f64, track_w: f64) -> f64 {
    let usable = (track_w - KNOB).max(1.0);
    ((x - track_x - KNOB * 0.5) / usable).clamp(0.0, 1.0)
}

pub fn width_for_fraction(f: f64) -> f64 {
    (STROKE_MIN + (STROKE_MAX - STROKE_MIN) * f.clamp(0.0, 1.0))
        .round()
        .clamp(STROKE_MIN, STROKE_MAX)
}

pub fn fraction_for_width(width: f64) -> f64 {
    (width.clamp(STROKE_MIN, STROKE_MAX) - STROKE_MIN) / (STROKE_MAX - STROKE_MIN)
}

pub fn alpha_for_fraction(f: f64) -> u8 {
    (f.clamp(0.0, 1.0) * 100.0).round() as u8
}

pub fn badge_radius_for_fraction(f: f64) -> f64 {
    (BADGE_MIN_RADIUS + (BADGE_MAX_RADIUS - BADGE_MIN_RADIUS) * f.clamp(0.0, 1.0))
        .round()
        .clamp(BADGE_MIN_RADIUS, BADGE_MAX_RADIUS)
}

pub fn fraction_for_badge_radius(radius: f64) -> f64 {
    (radius.clamp(BADGE_MIN_RADIUS, BADGE_MAX_RADIUS) - BADGE_MIN_RADIUS)
        / (BADGE_MAX_RADIUS - BADGE_MIN_RADIUS)
}

pub fn corner_radius_for_fraction(f: f64) -> f64 {
    (CORNER_MIN + (CORNER_MAX - CORNER_MIN) * f.clamp(0.0, 1.0))
        .round()
        .clamp(CORNER_MIN, CORNER_MAX)
}

pub fn fraction_for_corner_radius(radius: f64) -> f64 {
    (radius.clamp(CORNER_MIN, CORNER_MAX) - CORNER_MIN) / (CORNER_MAX - CORNER_MIN)
}

pub fn outline_width_for_fraction(f: f64) -> f64 {
    (TEXT_OUTLINE_MIN + (TEXT_OUTLINE_MAX - TEXT_OUTLINE_MIN) * f.clamp(0.0, 1.0))
        .round()
        .clamp(TEXT_OUTLINE_MIN, TEXT_OUTLINE_MAX)
}

pub fn font_size_for_fraction(f: f64) -> f64 {
    (TEXT_FONT_MIN + (TEXT_FONT_MAX - TEXT_FONT_MIN) * f.clamp(0.0, 1.0))
        .round()
        .clamp(TEXT_FONT_MIN, TEXT_FONT_MAX)
}

pub fn fraction_for_font_size(size: f64) -> f64 {
    (size.clamp(TEXT_FONT_MIN, TEXT_FONT_MAX) - TEXT_FONT_MIN) / (TEXT_FONT_MAX - TEXT_FONT_MIN)
}

pub fn fraction_for_outline_width(width: f64) -> f64 {
    (width.clamp(TEXT_OUTLINE_MIN, TEXT_OUTLINE_MAX) - TEXT_OUTLINE_MIN)
        / (TEXT_OUTLINE_MAX - TEXT_OUTLINE_MIN)
}

/// Centre of button `index` on a bar drawn at `bar`.
pub fn item_center_x(bar: Rect, index: usize) -> f64 {
    bar.x + PAD + index as f64 * (BTN + ITEM_GAP) + BTN / 2.0
}

/// The colour popup hangs above the bar, centred on its button. It flips below
/// only when there is no room above -- which happens when the selection fills
/// the monitor and `place_toolbar` has already clamped the bar to the top edge.
pub fn place_swatches(
    button_center_x: f64,
    bar: Rect,
    popup_width: f64,
    popup_height: f64,
    monitor: Rect,
    gap: f64,
) -> Point {
    let max_x = (monitor.x + monitor.width - popup_width).max(monitor.x);
    let x = (button_center_x - popup_width / 2.0).clamp(monitor.x, max_x);
    let above = bar.y - gap - popup_height;
    let y = if above >= monitor.y {
        above
    } else {
        bar.y + bar.height + gap
    };
    Point { x, y }
}

pub fn bar_size(n: usize) -> (f64, f64) {
    let n = n as f64;
    let w = PAD * 2.0 + n * BTN + (n - 1.0).max(0.0) * ITEM_GAP;
    (w, H)
}

/// Every svg the toolbar can request, including sub-tool icons that are not
/// themselves entries in `PHASE1_ITEMS` (the two shape kinds on the properties
/// row). Keeping this explicit means `AssetSource::list` stays complete even
/// when a button only appears on the second row.
pub const TOOLBAR_ICONS: &[&str] = &[
    "toolbar/select.svg",
    "toolbar/rect.svg",
    "toolbar/ellipse.svg",
    "toolbar/diamond.svg",
    "toolbar/shape.svg",
    "toolbar/arrowGroup.svg",
    "toolbar/number.svg",
    "toolbar/lineSolid.svg",
    "toolbar/lineDashed.svg",
    "toolbar/lineCloud.svg",
    "toolbar/arrow.svg",
    "toolbar/polylineArrow.svg",
    "toolbar/curveArrow.svg",
    "toolbar/line.svg",
    "toolbar/pen.svg",
    "toolbar/highlighter.svg",
    "toolbar/mosaic.svg",
    "toolbar/spotlight.svg",
    "toolbar/spotlightCircle.svg",
    "toolbar/eraser.svg",
    "toolbar/text.svg",
    "toolbar/speechBubble.svg",
    "toolbar/undo.svg",
    "toolbar/redo.svg",
    "toolbar/clear.svg",
    "toolbar/ocr.svg",
    "toolbar/translate.svg",
    "toolbar/table.svg",
    "toolbar/latex.svg",
    "toolbar/barcode.svg",
    "toolbar/longCapture.svg",
    "toolbar/pin.svg",
    "toolbar/save.svg",
    "toolbar/complete.svg",
    "toolbar/cancel.svg",
    "toolbar/propStroke.svg",
    "toolbar/propTextStyle.svg",
    "toolbar/propTextBold.svg",
    "toolbar/propAlignLeft.svg",
    "toolbar/propAlignCenter.svg",
    "toolbar/propAlignRight.svg",
    "toolbar/propFill.svg",
    "toolbar/propWidth1.svg",
    "toolbar/propWidth2.svg",
    "toolbar/propWidth4.svg",
    "toolbar/propWidth8.svg",
    "toolbar/propArrowStart.svg",
    "toolbar/propArrowEnd.svg",
    "toolbar/propArrowBoth.svg",
    "toolbar/propArrowNone.svg",
    "toolbar/propHeadFilled.svg",
    "toolbar/propHeadOpen.svg",
    "toolbar/propHeadBar.svg",
    "toolbar/propBadgeFilled.svg",
    "toolbar/propBadgeHollow.svg",
    "toolbar/propBadgeSquare.svg",
    "toolbar/propAlphaMinus.svg",
    "toolbar/propAlphaPlus.svg",
];

pub fn icon_path(id: &str) -> Option<&'static str> {
    Some(match id {
        SELECT => "toolbar/select.svg",
        RECT => "toolbar/rect.svg",
        ELLIPSE => "toolbar/ellipse.svg",
        SHAPE => "toolbar/shape.svg",
        ARROW_GROUP => "toolbar/arrowGroup.svg",
        SHAPE_RECT => "toolbar/rect.svg",
        SHAPE_ELLIPSE => "toolbar/ellipse.svg",
        ARROW => "toolbar/arrow.svg",
        POLYLINE_ARROW => "toolbar/polylineArrow.svg",
        CURVE_ARROW => "toolbar/curveArrow.svg",
        LINE => "toolbar/line.svg",
        LINE_SOLID => "toolbar/lineSolid.svg",
        LINE_DASHED => "toolbar/lineDashed.svg",
        LINE_CLOUD => "toolbar/lineCloud.svg",
        PEN => "toolbar/pen.svg",
        HIGHLIGHTER => "toolbar/highlighter.svg",
        MOSAIC => "toolbar/mosaic.svg",
        SPOTLIGHT => "toolbar/spotlight.svg",
        SPOTLIGHT_RECT => "toolbar/rect.svg",
        SPOTLIGHT_ELLIPSE => "toolbar/ellipse.svg",
        SPOTLIGHT_CIRCLE => "toolbar/spotlightCircle.svg",
        ERASER => "toolbar/eraser.svg",
        TEXT => "toolbar/text.svg",
        SPEECH_BUBBLE => "toolbar/speechBubble.svg",
        NUMBER => "toolbar/number.svg",
        UNDO => "toolbar/undo.svg",
        REDO => "toolbar/redo.svg",
        CLEAR => "toolbar/clear.svg",
        OCR => "toolbar/ocr.svg",
        TRANSLATE => "toolbar/translate.svg",
        TABLE => "toolbar/table.svg",
        LATEX => "toolbar/latex.svg",
        BARCODE => "toolbar/barcode.svg",
        LONG_CAPTURE => "toolbar/longCapture.svg",
        RECORD => "toolbar/record.svg",
        PIN => "toolbar/pin.svg",
        SAVE => "toolbar/save.svg",
        COMPLETE => "toolbar/complete.svg",
        CANCEL => "toolbar/cancel.svg",
        PROP_STROKE => "toolbar/propStroke.svg",
        PROP_FILL => "toolbar/propFill.svg",
        PROP_ARROW_START => "toolbar/propArrowStart.svg",
        PROP_ARROW_END => "toolbar/propArrowEnd.svg",
        PROP_ARROW_BOTH => "toolbar/propArrowBoth.svg",
        PROP_ARROW_NONE => "toolbar/propArrowNone.svg",
        PROP_HEAD_FILLED => "toolbar/propHeadFilled.svg",
        PROP_HEAD_OPEN => "toolbar/propHeadOpen.svg",
        PROP_HEAD_BAR => "toolbar/propHeadBar.svg",
        PROP_BADGE_FILLED => "toolbar/propBadgeFilled.svg",
        PROP_BADGE_HOLLOW => "toolbar/propBadgeHollow.svg",
        PROP_BADGE_SQUARE => "toolbar/propBadgeSquare.svg",
        PROP_TEXT_NONE => "toolbar/text.svg",
        PROP_TEXT_RECT => "toolbar/rect.svg",
        PROP_TEXT_ELLIPSE => "toolbar/ellipse.svg",
        PROP_TEXT_DIAMOND => "toolbar/diamond.svg",
        PROP_TEXT_THOUGHT => "toolbar/lineCloud.svg",
        PROP_TEXT_OUTLINE_COLOR => "toolbar/propStroke.svg",
        PROP_TEXT_STYLE => "toolbar/propTextStyle.svg",
        PROP_TEXT_BOLD => "toolbar/propTextBold.svg",
        PROP_TEXT_ALIGN_LEFT => "toolbar/propAlignLeft.svg",
        PROP_TEXT_ALIGN_CENTER => "toolbar/propAlignCenter.svg",
        PROP_TEXT_ALIGN_RIGHT => "toolbar/propAlignRight.svg",
        _ => return None,
    })
}

/// The three line-style buttons only make sense for closed shapes (rect/ellipse).
pub fn is_line_style(id: &str) -> bool {
    matches!(id, LINE_SOLID | LINE_DASHED | LINE_CLOUD)
}

/// Hover label. Every `PHASE1_ITEMS` entry needs one; the rest are unreachable
/// until they ship, so they fall back to the id.
pub fn label(id: &str) -> &'static str {
    match id {
        SELECT => "选择",
        RECT => "矩形",
        ELLIPSE => "椭圆",
        SHAPE => "形状",
        ARROW_GROUP => "箭头",
        SHAPE_RECT => "矩形",
        SHAPE_ELLIPSE => "椭圆",
        ARROW => "箭头",
        POLYLINE_ARROW => "折线箭头",
        CURVE_ARROW => "曲线箭头",
        LINE => "直线",
        PEN => "画笔",
        HIGHLIGHTER => "荧光笔",
        MOSAIC => "马赛克",
        SPOTLIGHT => "聚光灯",
        SPOTLIGHT_RECT => "矩形",
        SPOTLIGHT_ELLIPSE => "椭圆",
        SPOTLIGHT_CIRCLE => "圆形",
        ERASER => "橡皮擦",
        TEXT => "文字",
        SPEECH_BUBBLE => "对话气泡（选中后拖底部的 + 加尾巴，尾巴尖拖进气泡删除）",
        NUMBER => "序号",
        COLOR => "颜色",
        LINE_SOLID => "实线",
        LINE_DASHED => "虚线",
        LINE_CLOUD => "云线",
        UNDO => "撤销",
        REDO => "重做",
        CLEAR => "清空",
        OCR | TABLE => "识别",
        TRANSLATE => "翻译",
        LATEX => "识别",
        BARCODE => "条码/二维码",
        LONG_CAPTURE => "长截图",
        RECORD => "录屏",
        PIN => "钉住",
        SAVE => "另存为",
        COMPLETE => "完成",
        CANCEL => "取消",
        PROP_STROKE => "线框开关",
        PROP_FILL => "内部填充",
        PROP_ARROW_START => "起点箭头",
        PROP_ARROW_END => "终点箭头",
        PROP_ARROW_BOTH => "两端箭头",
        PROP_ARROW_NONE => "无箭头",
        PROP_HEAD_FILLED => "实心箭头",
        PROP_HEAD_OPEN => "开口箭头",
        PROP_HEAD_BAR => "线条箭头",
        PROP_BADGE_FILLED => "实心圆",
        PROP_BADGE_HOLLOW => "空心圆",
        PROP_BADGE_SQUARE => "方形",
        // 这些按钮改新建标注的默认值，也作用到选中的文字 / 气泡上
        // （`Session::restyle_selected`）。纯文字不会被加上边框，带框文字
        // 也不会被「无边框」去掉框。
        PROP_TEXT_NONE => "无边框（只作用于新建文字）",
        PROP_TEXT_RECT => "矩形边框（作用于新建和选中的带框文字 / 气泡）",
        PROP_TEXT_ELLIPSE => "椭圆边框（作用于新建和选中的带框文字 / 气泡）",
        PROP_TEXT_DIAMOND => "菱形边框（作用于新建和选中的带框文字 / 气泡）",
        PROP_TEXT_THOUGHT => "云朵气泡（作用于新建和选中的气泡）",
        PROP_TEXT_OUTLINE_COLOR => "文字轮廓颜色（作用于新建和选中的文字）",
        // 文字样式作用于正在输入 / 选中的文字，同时是之后新建的默认值。
        PROP_TEXT_STYLE => "文字样式：字号、粗体、对齐、颜色",
        PROP_TEXT_BOLD => "粗体",
        PROP_TEXT_ALIGN_LEFT => "左对齐",
        PROP_TEXT_ALIGN_CENTER => "居中",
        PROP_TEXT_ALIGN_RIGHT => "右对齐",
        PROP_TEXT_COLOR_AUTO => "自动文字颜色（跟描边色，填充时取黑 / 白）",
        PROP_TEXT_SIZE_S => "小号字 24px",
        PROP_TEXT_SIZE_M => "中号字 30px",
        PROP_TEXT_SIZE_L => "大号字 42px",
        PROP_TEXT_SIZE_XL => "特大号字 54px",
        _ => "",
    }
}

pub fn is_visible(id: &str, hidden: &[String]) -> bool {
    if id == COPY {
        return false;
    }
    // 矩形/圆形属于常驻形状工具：设置页不再提供开关，旧配置里的隐藏值也
    // 必须忽略，避免升级后工具栏少一块。
    if id == RECT || id == ELLIPSE || id == COMPLETE || id == CANCEL {
        return true;
    }
    !CUSTOMIZABLE.contains(&id) || !hidden.iter().any(|h| h == id)
}

/// A hairline separates the drawing tools from history, history from export
/// actions, and those from 完成/取消.
pub fn starts_group(id: &str) -> bool {
    matches!(id, UNDO | OCR | COMPLETE)
}

/// Centre of the gap before slot `index`. The separator is painted there
/// instead of taking a slot of its own, so `bar_size` and the click mapping
/// stay exactly as they were.
pub fn separator_x(index: usize) -> f64 {
    PAD + index as f64 * (BTN + ITEM_GAP) - ITEM_GAP / 2.0
}

/// Prefer below the selection; flip above if it would leave `monitor`; clamp inside.
/// 旧版固定「跟随选区」定位，现由 `place_toolbar_with_policy` 取代；保留
/// 供外部脚本/测试对照，暂不参与运行时布局。
#[cfg(test)]
pub fn place_toolbar(
    selection: Rect,
    toolbar_width: f64,
    toolbar_height: f64,
    monitor: Rect,
    gap: f64,
) -> Point {
    place_toolbar_with_policy(
        selection,
        toolbar_width,
        toolbar_height,
        monitor,
        gap,
        ToolbarPosition::FollowSelection,
        None,
    )
}

/// Position-policy aware toolbar placement. `remembered` is a stored top-left
/// corner in the same coordinate space as the other arguments; it is only used
/// by [`ToolbarPosition::Remember`] and ignored by every other policy.
///
/// `Top` / `Bottom` pin the bar to the monitor edge (with a small margin) while
/// keeping the original x (centred on the selection, clamped). `Remember` uses
/// the stored corner verbatim, clamped; with no stored corner it falls back to
/// the original follow-selection rule.
pub fn place_toolbar_with_policy(
    selection: Rect,
    toolbar_width: f64,
    toolbar_height: f64,
    monitor: Rect,
    gap: f64,
    policy: ToolbarPosition,
    remembered: Option<(f64, f64)>,
) -> Point {
    let default_x = selection.x + selection.width / 2.0 - toolbar_width / 2.0;
    let below = selection.y + selection.height + gap;
    let above = selection.y - gap - toolbar_height;
    let default_y = if below + toolbar_height <= monitor.y + monitor.height {
        below
    } else {
        above
    };

    let (x, y) = match policy {
        ToolbarPosition::FollowSelection => (default_x, default_y),
        // `gap` is the caller's scaled ANCHOR_GAP, so the edge margin follows
        // the display scale instead of a hard-coded physical pixel count.
        ToolbarPosition::Top => (default_x, monitor.y + gap),
        ToolbarPosition::Bottom => (default_x, monitor.y + monitor.height - toolbar_height - gap),
        ToolbarPosition::Remember => remembered.unwrap_or((default_x, default_y)),
    };
    let max_x = (monitor.x + monitor.width - toolbar_width).max(monitor.x);
    let max_y = (monitor.y + monitor.height - toolbar_height).max(monitor.y);
    Point {
        x: x.clamp(monitor.x, max_x),
        y: y.clamp(monitor.y, max_y),
    }
}

/// Where the panel's vertical edge anchors.
#[derive(Debug)]
pub enum PanelY {
    /// Top edge at `bar.bottom + gap`.
    BelowBar,
    /// Bottom edge at `bar.y - gap`; the caller bottom-anchors because the
    /// content height is unknown before layout.
    AboveBar,
    /// Explicit top edge (beside the selection).
    Top(f64),
}

/// Where the OCR/translate panel goes relative to the toolbar.
pub struct PanelPlacement {
    pub x: f64,
    pub y: PanelY,
    pub body_max_h: f64,
}

/// Places the panel so it stays on the monitor and, whenever possible, off the
/// selection — the user compares the recognized text against it. It keeps to
/// the toolbar's side of the selection first; when that side is too short it
/// moves beside the selection; only when neither works (selection fills the
/// monitor) does it take the roomier side and overlap. The body scrolls, so
/// shrinking max_h to fit loses no text.
/// Eight loose parameters mirror the geometry this places against; bundling
/// them into a struct would only rename the same fields at every call site.
/// Kept as the default-policy baseline for the layout tests; production calls
/// `place_panel_with_policy`.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub fn place_panel(
    bar: Rect,
    selection: Rect,
    panel_w: f64,
    chrome: f64,
    body_limit: (f64, f64),
    monitor: Rect,
    gap: f64,
    margin: f64,
) -> PanelPlacement {
    place_panel_with_policy(
        bar,
        selection,
        panel_w,
        chrome,
        body_limit,
        monitor,
        gap,
        margin,
        PanelPosition::FollowSelection,
        None,
    )
}

/// Position-policy aware panel placement. `remembered` is a stored top-left
/// corner in the same coordinate space as the other arguments; only
/// [`PanelPosition::Remember`] reads it. `Left` / `Right` pin x to the monitor
/// edge and anchor y near the bar / selection; `Remember` uses the stored
/// corner; everything else (including Remember without a stored corner) keeps
/// the original follow-selection rule. Every result is clamped into `monitor`.
#[allow(clippy::too_many_arguments)]
pub fn place_panel_with_policy(
    bar: Rect,
    selection: Rect,
    panel_w: f64,
    chrome: f64,
    body_limit: (f64, f64),
    monitor: Rect,
    gap: f64,
    margin: f64,
    policy: PanelPosition,
    remembered: Option<(f64, f64)>,
) -> PanelPlacement {
    let (body_min, body_max) = body_limit;
    let mon_l = monitor.x + margin;
    let mon_t = monitor.y + margin;
    let mon_r = monitor.x + monitor.width - margin;
    let mon_b = monitor.y + monitor.height - margin;
    let clamp_x = |x: f64| x.clamp(mon_l, (mon_r - panel_w).max(mon_l));
    let fit = |room: f64| (room - chrome).clamp(body_min, body_max);

    // Remember: the stored corner wins. Keep at least the minimum body on screen
    // by clamping y before deriving the body height from the remaining room.
    if policy == PanelPosition::Remember
        && let Some((x, y)) = remembered
    {
        let min_room = chrome + body_min;
        let y = y.clamp(mon_t, (mon_b - min_room).max(mon_t));
        return PanelPlacement {
            x: clamp_x(x),
            y: PanelY::Top(y),
            body_max_h: fit(mon_b - y),
        };
    }

    // Left / Right: fixed horizontal edge. y hugs the toolbar when it sits
    // below the selection, otherwise the selection's top; clamped so the
    // minimum body still fits inside the monitor.
    if matches!(policy, PanelPosition::Left | PanelPosition::Right) {
        let x = if policy == PanelPosition::Left {
            mon_l
        } else {
            (mon_r - panel_w).max(mon_l)
        };
        let bar_below_sel = bar.y + bar.height / 2.0 >= selection.y + selection.height / 2.0;
        let wanted_y = if bar_below_sel {
            bar.y + bar.height + gap
        } else {
            selection.y.max(mon_t)
        };
        let min_room = chrome + body_min;
        let y = wanted_y.clamp(mon_t, (mon_b - min_room).max(mon_t));
        return PanelPlacement {
            x: clamp_x(x),
            y: PanelY::Top(y),
            body_max_h: fit(mon_b - y),
        };
    }

    let room_below = mon_b - (bar.y + bar.height + gap);
    let room_above = bar.y - gap - mon_t;
    let bar_below_sel = bar.y + bar.height / 2.0 >= selection.y + selection.height / 2.0;
    let need = chrome + body_min;

    // The toolbar's side of the selection: the panel cannot cover it there.
    // The toolbar itself is already clamped to the monitor by its own
    // (narrower) width; the wider panel clamps x on its own.
    if bar_below_sel && room_below >= need {
        return PanelPlacement {
            x: clamp_x(bar.x),
            y: PanelY::BelowBar,
            body_max_h: fit(room_below),
        };
    }
    if !bar_below_sel && room_above >= need {
        return PanelPlacement {
            x: clamp_x(bar.x),
            y: PanelY::AboveBar,
            body_max_h: fit(room_above),
        };
    }

    // Beside the selection (right first), kept inside its vertical span so the
    // panel cannot hit the toolbar either, which sits outside that span.
    let right_x = selection.x + selection.width + gap;
    let left_x = selection.x - gap - panel_w;
    let top = selection.y.max(mon_t);
    let vroom = (selection.y + selection.height).min(mon_b) - top;
    let beside = if right_x + panel_w <= mon_r {
        Some(right_x)
    } else if left_x >= mon_l {
        Some(left_x)
    } else {
        None
    };
    if let (Some(x), true) = (beside, vroom >= need) {
        return PanelPlacement {
            x,
            y: PanelY::Top(top),
            body_max_h: fit(vroom),
        };
    }

    // The selection fills the monitor: overlap is unavoidable, take the
    // roomier side of the toolbar.
    let (y, room) = if room_below >= room_above {
        (PanelY::BelowBar, room_below)
    } else {
        (PanelY::AboveBar, room_above)
    };
    PanelPlacement {
        x: clamp_x(bar.x),
        y,
        body_max_h: fit(room),
    }
}

// ---- second row layout ------------------------------------------------------

/// One cell of the properties row: an icon button, the draggable width
/// slider, the number bubble size slider, the text corner-radius slider or
/// the glyph outline-width slider (all sliders are track + px readout).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropCell {
    Btn(&'static str),
    WidthSlider,
    BadgeSizeSlider,
    CornerSlider,
    OutlineWidthSlider,
}

impl PropCell {
    pub fn width(self) -> f64 {
        match self {
            Self::Btn(_) => BTN,
            Self::WidthSlider
            | Self::BadgeSizeSlider
            | Self::CornerSlider
            | Self::OutlineWidthSlider => SLIDER_W,
        }
    }
}

/// Offset of cell `index` from the row's left border, mirroring the flex
/// layout (`px(PAD)`, `gap(ITEM_GAP)`). Callers add `BORDER` for the popup's
/// 1 px frame.
pub fn prop_cell_x(cells: &[PropCell], index: usize) -> f64 {
    PAD + cells
        .iter()
        .take(index)
        .map(|c| c.width() + ITEM_GAP)
        .sum::<f64>()
}

/// X of the painted group divider before cell `index`, i.e. the middle of the
/// gap that flex leaves there. The line is drawn, not laid out, so the slots
/// and the hit test stay exactly where `prop_cell_x` puts them.
pub fn prop_group_separator_x(cells: &[PropCell], index: usize) -> f64 {
    prop_cell_x(cells, index) - ITEM_GAP / 2.0
}

/// Same chrome as the main bar (padding, gap, height), but the cells differ.
pub fn props_size(cells: &[PropCell]) -> (f64, f64) {
    if cells.is_empty() {
        return (0.0, 0.0);
    }
    let inner: f64 =
        cells.iter().map(|c| c.width()).sum::<f64>() + (cells.len() - 1) as f64 * ITEM_GAP;
    (PAD * 2.0 + inner, H)
}

/// Places the second row centred under (or above) the first, clamped to the
/// monitor. `below` mirrors which side of the selection the first row took.
pub fn place_second_row(
    bar: Rect,
    row_width: f64,
    row_height: f64,
    monitor: Rect,
    below: bool,
    gap: f64,
) -> Point {
    let max_x = (monitor.x + monitor.width - row_width).max(monitor.x);
    let x = (bar.x + bar.width / 2.0 - row_width / 2.0).clamp(monitor.x, max_x);
    let y = if below {
        bar.y + bar.height + gap
    } else {
        bar.y - gap - row_height
    };
    let max_y = (monitor.y + monitor.height - row_height).max(monitor.y);
    Point {
        x,
        y: y.clamp(monitor.y, max_y),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The old C# hidden set is only a test fixture; shipping defaults hide
    /// nothing, so no production code needs this constant.
    const DEFAULT_HIDDEN: &[&str] = &[ELLIPSE, TEXT, REDO];

    fn hidden(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn complete_and_cancel_are_always_visible() {
        let hidden = hidden(&[COMPLETE, CANCEL, SAVE]);
        assert!(is_visible(COMPLETE, &hidden));
        assert!(is_visible(CANCEL, &hidden));
        assert!(!is_visible(SAVE, &hidden));
    }

    #[test]
    fn copy_is_never_on_the_bar() {
        assert!(!is_visible(COPY, &hidden(DEFAULT_HIDDEN)));
        assert!(!is_visible(COPY, &[]));
    }

    /// An empty list is the shipped default: nothing hidden.
    #[test]
    fn an_empty_list_hides_nothing() {
        for id in PHASE1_ITEMS {
            assert!(is_visible(id, &[]), "{id}");
        }
    }

    #[test]
    fn shape_subbuttons_are_not_customizable() {
        // 真正渲染矩形/圆形的是第二行属性条里的两个形状按钮；它们从不经过显隐列表。
        for id in [RECT, ELLIPSE, SHAPE_RECT, SHAPE_ELLIPSE] {
            assert!(!CUSTOMIZABLE.contains(&id), "{id} 不应出现在设置页");
            assert!(!PHASE1_ITEMS.contains(&id), "{id} 不应出现在截屏工具栏");
        }
    }

    #[test]
    fn default_hidden_matches_csharp() {
        let hidden = hidden(DEFAULT_HIDDEN);
        assert!(is_visible(ELLIPSE, &hidden), "矩形/圆形常驻显示");
        assert!(is_visible(RECT, &hidden), "矩形/圆形常驻显示");
        assert!(!is_visible(TEXT, &hidden));
        assert!(!is_visible(REDO, &hidden));
        assert!(is_visible(COLOR, &hidden));
        assert!(is_visible(SELECT, &hidden));
        assert!(is_visible(RECT, &hidden));
        assert!(is_visible(UNDO, &hidden));
        assert!(is_visible(SAVE, &hidden));
    }

    #[test]
    fn toolbar_prefers_below_selection() {
        let pos = place_toolbar(
            Rect::new(100.0, 80.0, 200.0, 120.0),
            200.0,
            40.0,
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            8.0,
        );
        assert_eq!(pos.x, 100.0);
        assert_eq!(pos.y, 208.0);
    }

    #[test]
    fn toolbar_flips_above_when_below_does_not_fit() {
        let pos = place_toolbar(
            Rect::new(100.0, 1000.0, 200.0, 60.0),
            400.0,
            40.0,
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            8.0,
        );
        assert_eq!(pos.y, 1000.0 - 8.0 - 40.0);
    }

    #[test]
    fn toolbar_clamps_into_monitor() {
        let pos = place_toolbar(
            Rect::new(10.0, 10.0, 40.0, 20.0),
            400.0,
            40.0,
            Rect::new(0.0, 0.0, 500.0, 80.0),
            8.0,
        );
        assert!(pos.x >= 0.0);
        assert!(pos.x + 400.0 <= 500.0);
        assert!(pos.y >= 0.0);
        assert!(pos.y + 40.0 <= 80.0);
    }

    #[test]
    fn toolbar_policy_top_and_bottom_pin_to_monitor_edges() {
        let mon = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let sel = Rect::new(1500.0, 500.0, 200.0, 100.0);
        let top = place_toolbar_with_policy(sel, 400.0, 40.0, mon, 8.0, ToolbarPosition::Top, None);
        assert_eq!(top.y, ANCHOR_GAP);
        assert_eq!(top.x, 1500.0 + 100.0 - 200.0);
        let bottom =
            place_toolbar_with_policy(sel, 400.0, 40.0, mon, 8.0, ToolbarPosition::Bottom, None);
        assert_eq!(bottom.y, 1080.0 - 40.0 - ANCHOR_GAP);
        assert_eq!(bottom.x, top.x);
    }

    #[test]
    fn toolbar_policy_remember_uses_stored_corner_and_clamps() {
        let mon = Rect::new(100.0, 50.0, 500.0, 300.0);
        let sel = Rect::new(0.0, 0.0, 10.0, 10.0);
        let pos = place_toolbar_with_policy(
            sel,
            400.0,
            40.0,
            mon,
            8.0,
            ToolbarPosition::Remember,
            Some((-1000.0, 900.0)),
        );
        assert_eq!(pos.x, mon.x);
        assert_eq!(pos.y, mon.y + mon.height - 40.0);
        // No stored corner: Remember falls back to the original follow rule.
        let fallback =
            place_toolbar_with_policy(sel, 400.0, 40.0, mon, 8.0, ToolbarPosition::Remember, None);
        let original = place_toolbar(sel, 400.0, 40.0, mon, 8.0);
        assert_eq!((fallback.x, fallback.y), (original.x, original.y));
    }

    #[test]
    fn panel_prefers_below_toolbar() {
        let p = place_panel(
            Rect::new(100.0, 208.0, 538.0, 44.0),
            Rect::new(100.0, 80.0, 200.0, 120.0),
            320.0,
            80.0,
            (48.0, 260.0),
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            8.0,
            4.0,
        );
        assert!(matches!(p.y, PanelY::BelowBar));
        assert_eq!(p.x, 100.0);
        assert_eq!(p.body_max_h, 260.0);
    }

    #[test]
    fn panel_keeps_toolbar_side_instead_of_roomier_side() {
        // The toolbar sits above a bottom-heavy selection; below the bar is
        // roomier but the panel would cover the selection from its top edge.
        let p = place_panel(
            Rect::new(100.0, 148.0, 538.0, 44.0),
            Rect::new(100.0, 200.0, 800.0, 800.0),
            320.0,
            80.0,
            (48.0, 260.0),
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            8.0,
            4.0,
        );
        assert!(matches!(p.y, PanelY::AboveBar));
        // room above = 148 - 8 - 4 = 136; body = 136 - 80 chrome = 56.
        assert_eq!(p.body_max_h, 56.0);
    }

    #[test]
    fn panel_moves_beside_selection_when_no_vertical_room() {
        // The selection nearly fills the monitor: the toolbar clamps above it
        // with no room on either side, but 1120 px remain on the right.
        let p = place_panel(
            Rect::new(100.0, 8.0, 538.0, 44.0),
            Rect::new(100.0, 60.0, 800.0, 980.0),
            320.0,
            80.0,
            (48.0, 260.0),
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            8.0,
            4.0,
        );
        assert!(matches!(p.y, PanelY::Top(60.0)));
        assert_eq!(p.x, 100.0 + 800.0 + 8.0);
        assert_eq!(p.body_max_h, 260.0);
    }

    #[test]
    fn panel_beside_falls_back_to_the_left() {
        // The selection hugs the right edge; beside must go left.
        let p = place_panel(
            Rect::new(100.0, 8.0, 538.0, 44.0),
            Rect::new(1500.0, 60.0, 380.0, 980.0),
            320.0,
            80.0,
            (48.0, 260.0),
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            8.0,
            4.0,
        );
        assert!(matches!(p.y, PanelY::Top(_)));
        assert_eq!(p.x, 1500.0 - 8.0 - 320.0);
    }

    #[test]
    fn panel_overlaps_only_when_selection_fills_the_monitor() {
        // Full-screen selection: no vertical room and no side room, so it
        // takes the roomier side of the toolbar (above) and overlaps.
        let p = place_panel(
            Rect::new(100.0, 1032.0, 538.0, 44.0),
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            320.0,
            80.0,
            (48.0, 260.0),
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            8.0,
            4.0,
        );
        assert!(matches!(p.y, PanelY::AboveBar));
        assert_eq!(p.body_max_h, 260.0);
    }

    #[test]
    fn panel_shrinks_body_to_fit() {
        // Short monitor: below the bar is 396 - 234 = 162 px, which fits the
        // minimum but not the full body: 162 - 80 chrome = 82 px.
        let p = place_panel(
            Rect::new(100.0, 182.0, 462.0, 44.0),
            Rect::new(100.0, 20.0, 800.0, 150.0),
            320.0,
            80.0,
            (48.0, 260.0),
            Rect::new(0.0, 0.0, 1920.0, 400.0),
            8.0,
            4.0,
        );
        assert!(matches!(p.y, PanelY::BelowBar));
        assert_eq!(p.body_max_h, 82.0);
    }

    #[test]
    fn panel_clamps_into_monitor() {
        // A heavily hidden toolbar can be far narrower than the 320 px panel
        // (2 visible buttons = 82 px). Clamped to the monitor's right edge, its
        // x would push the panel off-screen; the panel slides left on its own.
        let p = place_panel(
            Rect::new(1218.0, 208.0, 82.0, 44.0),
            Rect::new(900.0, 80.0, 200.0, 120.0),
            320.0,
            80.0,
            (48.0, 260.0),
            Rect::new(800.0, 0.0, 500.0, 1080.0),
            8.0,
            4.0,
        );
        assert!(matches!(p.y, PanelY::BelowBar));
        assert_eq!(p.x, 976.0);
        assert!(p.x >= 804.0);
        assert!(p.x + 320.0 <= 1296.0);
    }

    #[test]
    fn panel_policy_left_and_right_pin_to_monitor_edges() {
        let mon = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let bar = Rect::new(100.0, 208.0, 538.0, 44.0);
        let sel = Rect::new(100.0, 80.0, 200.0, 120.0);
        let left = place_panel_with_policy(
            bar,
            sel,
            320.0,
            80.0,
            (48.0, 260.0),
            mon,
            8.0,
            4.0,
            PanelPosition::Left,
            None,
        );
        assert_eq!(left.x, 4.0);
        assert!(matches!(left.y, PanelY::Top(_)));
        let right = place_panel_with_policy(
            bar,
            sel,
            320.0,
            80.0,
            (48.0, 260.0),
            mon,
            8.0,
            4.0,
            PanelPosition::Right,
            None,
        );
        assert_eq!(right.x, 1920.0 - 4.0 - 320.0);
        assert_eq!(left.body_max_h, right.body_max_h);

        // A panel wider than its monitor still clamps to the left margin.
        let narrow = Rect::new(0.0, 0.0, 400.0, 1080.0);
        let cramped = place_panel_with_policy(
            bar,
            sel,
            600.0,
            80.0,
            (48.0, 260.0),
            narrow,
            8.0,
            4.0,
            PanelPosition::Right,
            None,
        );
        assert_eq!(cramped.x, 4.0);
    }

    #[test]
    fn panel_policy_remember_uses_stored_corner_and_clamps() {
        let mon = Rect::new(100.0, 50.0, 500.0, 300.0);
        let bar = Rect::new(0.0, 0.0, 100.0, 40.0);
        let sel = Rect::new(0.0, 0.0, 10.0, 10.0);
        let p = place_panel_with_policy(
            bar,
            sel,
            320.0,
            80.0,
            (48.0, 260.0),
            mon,
            8.0,
            4.0,
            PanelPosition::Remember,
            Some((-1000.0, 900.0)),
        );
        assert_eq!(p.x, 104.0);
        let y = match p.y {
            PanelY::Top(y) => y,
            other => panic!("remembered corner is a top edge, got {other:?}"),
        };
        // mon bottom 346; leave room for chrome + min body (128) above it.
        assert_eq!(y, 218.0);
        assert!(p.body_max_h >= 48.0);
        assert!(p.x + 320.0 <= 100.0 + 500.0 - 4.0);
    }

    #[test]
    fn bar_size_matches_phase1_layout() {
        assert_eq!(bar_size(12), (462.0, 44.0));
        assert_eq!(bar_size(1), (44.0, 44.0));
        assert_eq!(bar_size(0), (8.0, 44.0));
    }

    /// COLOR is painted from state; every other item has an svg asset. No
    /// button uses a text glyph any more.
    #[test]
    fn every_phase1_item_has_a_svg_icon_except_the_colour_swatch() {
        for id in PHASE1_ITEMS {
            assert_eq!(icon_path(id).is_some(), *id != COLOR, "{id}");
        }
    }

    #[test]
    fn swatches_hang_above_the_bar_centred_on_their_button() {
        let mon = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let bar = Rect::new(500.0, 600.0, bar_size(15).0, H);
        let (w, h) = swatches_size(8);
        let cx = item_center_x(bar, 6);
        let p = place_swatches(cx, bar, w, h, mon, ANCHOR_GAP);
        assert_eq!(p.x, cx - w / 2.0);
        assert_eq!(p.y, bar.y - ANCHOR_GAP - h);
    }

    /// Selection filling the monitor clamps the bar to the top edge, and a popup
    /// above it would be off screen.
    #[test]
    fn swatches_flip_below_when_there_is_no_room_above() {
        let mon = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let bar = Rect::new(500.0, 0.0, bar_size(15).0, H);
        let (w, h) = swatches_size(8);
        let p = place_swatches(item_center_x(bar, 6), bar, w, h, mon, ANCHOR_GAP);
        assert_eq!(p.y, bar.y + bar.height + ANCHOR_GAP);
    }

    #[test]
    fn speech_bubble_tool_does_not_reuse_the_text_icon() {
        let bubble = icon_path(SPEECH_BUBBLE).expect("bubble icon");
        assert_ne!(bubble, icon_path(TEXT).expect("text icon"));
        assert!(TOOLBAR_ICONS.contains(&bubble));
    }

    #[test]
    fn diamond_prop_button_uses_its_own_icon() {
        let diamond = icon_path(PROP_TEXT_DIAMOND).expect("diamond prop icon");
        assert_ne!(
            diamond,
            icon_path(PROP_TEXT_RECT).expect("rect icon"),
            "not the rectangle icon"
        );
        assert!(TOOLBAR_ICONS.contains(&diamond));
    }

    #[test]
    fn swatches_stay_inside_the_monitor_horizontally() {
        let mon = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let bar = Rect::new(1800.0, 600.0, bar_size(15).0, H);
        let (w, h) = swatches_size(8);
        let right = place_swatches(1915.0, bar, w, h, mon, ANCHOR_GAP);
        assert_eq!(right.x, mon.width - w);
        let left = place_swatches(5.0, bar, w, h, mon, ANCHOR_GAP);
        assert_eq!(left.x, mon.x);
    }

    /// Every second-row button must have a served svg and a Chinese tooltip.
    #[test]
    fn every_prop_button_has_a_served_icon_and_label() {
        use crate::overlay::ToolbarAssets;
        use gpui::AssetSource;
        let ids = [
            PROP_STROKE,
            PROP_FILL,
            PROP_ARROW_START,
            PROP_ARROW_END,
            PROP_ARROW_BOTH,
            PROP_ARROW_NONE,
            PROP_HEAD_FILLED,
            PROP_HEAD_OPEN,
            PROP_HEAD_BAR,
            PROP_BADGE_FILLED,
            PROP_BADGE_HOLLOW,
            PROP_BADGE_SQUARE,
            PROP_TEXT_DIAMOND,
            SHAPE_RECT,
            SHAPE_ELLIPSE,
        ];
        for id in ids {
            let path = icon_path(id).unwrap_or_else(|| panic!("{id} has no icon"));
            assert!(!label(id).is_empty(), "{id} has no label");
            assert!(
                ToolbarAssets.load(path).ok().flatten().is_some(),
                "{path} is not served"
            );
        }
    }

    #[test]
    fn second_row_sits_under_the_bar_and_stays_on_the_monitor() {
        let mon = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let bar = Rect::new(500.0, 600.0, bar_size(20).0, H);
        let cells = [PropCell::Btn(PROP_FILL), PropCell::WidthSlider];
        let (w, h) = props_size(&cells);
        assert_eq!(w, PAD * 2.0 + BTN + SLIDER_W + ITEM_GAP);
        let p = place_second_row(bar, w, h, mon, true, ANCHOR_GAP);
        assert_eq!(p.y, bar.y + bar.height + ANCHOR_GAP);
        assert_eq!(p.x, bar.x + bar.width / 2.0 - w / 2.0);
        // Toolbar clamped to the bottom edge: the row flips/clamps inside.
        let bar = Rect::new(1800.0, 1036.0, H, H);
        let p = place_second_row(bar, w, h, mon, true, ANCHOR_GAP);
        assert!(p.x >= mon.x && p.x + w <= mon.x + mon.width);
        assert!(p.y >= mon.y && p.y + h <= mon.y + mon.height);
    }

    #[test]
    fn width_slider_maps_the_track_ends_and_clamps() {
        let (tx, tw) = (100.0, SLIDER_TRACK_W);
        // Left end of the usable track is the minimum, right end the maximum.
        assert_eq!(width_for_fraction(slider_fraction(tx, tx, tw)), STROKE_MIN);
        assert_eq!(
            width_for_fraction(slider_fraction(tx + tw, tx, tw)),
            STROKE_MAX
        );
        // Beyond either end still clamps.
        assert_eq!(
            width_for_fraction(slider_fraction(tx - 80.0, tx, tw)),
            STROKE_MIN
        );
        assert_eq!(
            width_for_fraction(slider_fraction(tx + tw + 80.0, tx, tw)),
            STROKE_MAX
        );
        // The midpoint rounds to a whole pixel inside the range.
        let mid = width_for_fraction(slider_fraction(tx + tw / 2.0, tx, tw));
        assert!(
            (STROKE_MIN..=STROKE_MAX).contains(&mid) && mid.fract() == 0.0,
            "{mid}"
        );
    }

    #[test]
    fn stroke_width_and_badge_radius_roundtrip_through_fractions() {
        for w in [1.0, 2.0, 7.0, 20.0] {
            assert_eq!(width_for_fraction(fraction_for_width(w)), w);
        }
        for r in [8.0, 12.0, 27.0, 40.0] {
            assert_eq!(badge_radius_for_fraction(fraction_for_badge_radius(r)), r);
        }
        assert_eq!(alpha_for_fraction(-1.0), 0);
        assert_eq!(alpha_for_fraction(0.55), 55);
        assert_eq!(alpha_for_fraction(9.0), 100);
    }

    #[test]
    fn corner_radius_roundtrips_through_fractions() {
        for r in [0.0, 1.0, 8.0, 12.0, 24.0] {
            assert_eq!(corner_radius_for_fraction(fraction_for_corner_radius(r)), r);
        }
        assert_eq!(corner_radius_for_fraction(0.0), CORNER_MIN);
        assert_eq!(corner_radius_for_fraction(1.0), CORNER_MAX);
        assert_eq!(fraction_for_corner_radius(CORNER_MIN), 0.0);
        assert_eq!(fraction_for_corner_radius(CORNER_MAX), 1.0);
        assert_eq!(corner_radius_for_fraction(-1.0), CORNER_MIN);
        assert_eq!(corner_radius_for_fraction(9.0), CORNER_MAX);
        assert_eq!(fraction_for_corner_radius(100.0), 1.0);
    }

    #[test]
    fn outline_width_roundtrips_through_fractions() {
        for w in [0.0, 1.0, 3.0, 6.0] {
            assert_eq!(outline_width_for_fraction(fraction_for_outline_width(w)), w);
        }
        assert_eq!(outline_width_for_fraction(-1.0), TEXT_OUTLINE_MIN);
        assert_eq!(outline_width_for_fraction(9.0), TEXT_OUTLINE_MAX);
        assert_eq!(fraction_for_outline_width(-1.0), 0.0);
        assert_eq!(fraction_for_outline_width(100.0), 1.0);
        assert_eq!(PropCell::OutlineWidthSlider.width(), SLIDER_W);
    }

    #[test]
    fn the_colour_popup_grew_a_row_for_the_alpha_slider() {
        let (w, h) = swatches_size(8);
        assert!(h > SWATCH + PAD * 2.0, "popup must be taller than one row");
        assert!(w >= PAD * 2.0 + alpha_row_width());
        assert!(alpha_track_x(10.0) > 10.0);
        // Every slider row fits inside the popup height.
        assert!(h >= PAD * 2.0 + SWATCH + ROW_GAP + SLIDER_ROW_H);
    }

    /// Three style buttons plus the inline size slider fit one row without
    /// clipping: 3 buttons, 3 gaps and the slider cell.
    #[test]
    fn the_number_row_fits_three_styles_and_a_size_slider() {
        let cells = [
            PropCell::Btn(PROP_BADGE_FILLED),
            PropCell::Btn(PROP_BADGE_HOLLOW),
            PropCell::Btn(PROP_BADGE_SQUARE),
            PropCell::BadgeSizeSlider,
        ];
        let (w, h) = props_size(&cells);
        assert_eq!(w, PAD * 2.0 + 3.0 * BTN + SLIDER_W + 3.0 * ITEM_GAP);
        assert_eq!(h, H);
        // The slider cell ends exactly on the row's right padding edge.
        let cell_x = prop_cell_x(&cells, 3);
        assert!(cell_x > 3.0 * (BTN + ITEM_GAP));
        assert_eq!(cell_x + SLIDER_W + PAD, w);
    }

    #[test]
    fn every_phase1_item_has_a_label() {
        for id in PHASE1_ITEMS {
            assert!(!label(id).is_empty(), "{id}");
        }
        assert_eq!(label(SAVE), "另存为");
    }

    /// OCR / 表格 / 公式三个老 id 现在共享「识别」标签，且表格 / 公式
    /// 不再作为独立工具栏按钮出现（它们移入识别结果窗口按需触发）。
    #[test]
    fn recognition_entries_share_one_label() {
        assert_eq!(label(OCR), "识别");
        assert_eq!(label(TABLE), "识别");
        assert_eq!(label(LATEX), "识别");
        assert!(!PHASE1_ITEMS.contains(&TABLE));
        assert!(!PHASE1_ITEMS.contains(&LATEX));
        assert!(PHASE1_ITEMS.contains(&OCR));
    }

    /// The settings page renders one checkbox per CUSTOMIZABLE id; a duplicate
    /// would draw the same box twice and confuse the hidden-item list.
    #[test]
    fn customizable_has_no_duplicates() {
        let mut seen = Vec::new();
        for id in CUSTOMIZABLE {
            assert!(!seen.contains(id), "duplicate customizable id {id}");
            seen.push(id);
        }
    }

    #[test]
    fn separators_land_in_the_gap_without_moving_any_slot() {
        for i in 1..PHASE1_ITEMS.len() {
            let prev_right = PAD + (i - 1) as f64 * (BTN + ITEM_GAP) + BTN;
            let next_left = PAD + i as f64 * (BTN + ITEM_GAP);
            let x = separator_x(i);
            assert!(x > prev_right && x < next_left, "slot {i}: {x}");
        }
        // The groups the separators separate, left to right.
        assert!(starts_group(UNDO));
        assert!(starts_group(OCR));
        assert!(starts_group(COMPLETE));
        assert!(!starts_group(SELECT));
        assert!(!starts_group(SAVE));
        // Purely painted: the bar width is still the slot formula.
        assert_eq!(bar_size(12), (462.0, 44.0));
    }

    /// The shape row paints one divider between rect+ellipse and the rest, in
    /// the gap, without changing the row width or any cell offset.
    #[test]
    fn shape_row_divider_sits_in_the_gap() {
        let cells = [
            PropCell::Btn(SHAPE_RECT),
            PropCell::Btn(SHAPE_ELLIPSE),
            PropCell::Btn(PROP_STROKE),
            PropCell::Btn(PROP_FILL),
            PropCell::WidthSlider,
            PropCell::Btn(LINE_SOLID),
            PropCell::Btn(LINE_DASHED),
            PropCell::Btn(LINE_CLOUD),
        ];
        let ellipse_right = prop_cell_x(&cells, 2) - ITEM_GAP;
        let rest_left = prop_cell_x(&cells, 2);
        let x = prop_group_separator_x(&cells, 2);
        assert!(x > ellipse_right && x < rest_left, "{x}");
        // The row still measures exactly its cells plus padding and gaps.
        assert_eq!(
            props_size(&cells).0,
            prop_cell_x(&cells, cells.len()) - ITEM_GAP + PAD
        );
    }

    #[test]
    fn font_size_slider_round_trips_and_covers_the_old_default() {
        assert_eq!(font_size_for_fraction(0.0), TEXT_FONT_MIN);
        assert_eq!(font_size_for_fraction(1.0), TEXT_FONT_MAX);
        assert_eq!(font_size_for_fraction(-3.0), TEXT_FONT_MIN);
        for size in [10.0, 20.0, 36.0, 72.0] {
            assert_eq!(font_size_for_fraction(fraction_for_font_size(size)), size);
        }
        assert!((TEXT_FONT_MIN..=TEXT_FONT_MAX).contains(&crate::overlay::editor::TEXT_FONT_SIZE));
    }

    #[test]
    fn text_style_popup_fits_its_three_rows() {
        let (w, h) = text_style_size(8);
        assert!(w >= PAD * 2.0 + TEXT_AUTO_W + 8.0 * SWATCH);
        assert!(w >= PAD * 2.0 + alpha_row_width());
        assert!(w >= PAD * 2.0 + 4.0 * BTN + 4.0 * TEXT_PRESET_W);
        assert!(w >= PAD * 2.0 + text_style_button_row_width());
        assert_eq!(
            h,
            PAD * 2.0 + BTN + ROW_GAP + SLIDER_ROW_H + ROW_GAP + SWATCH
        );
        for id in [
            PROP_TEXT_STYLE,
            PROP_TEXT_BOLD,
            PROP_TEXT_ALIGN_LEFT,
            PROP_TEXT_ALIGN_CENTER,
            PROP_TEXT_ALIGN_RIGHT,
        ] {
            let icon = icon_path(id).expect("text style icon");
            assert!(TOOLBAR_ICONS.contains(&icon), "{icon}");
            assert!(!label(id).is_empty());
        }
        assert!(!label(PROP_TEXT_COLOR_AUTO).is_empty());
    }

    #[test]
    fn font_size_presets_match_snow_shot_and_sit_inside_the_slider() {
        let sizes: Vec<f64> = TEXT_SIZE_PRESETS.iter().map(|p| p.2).collect();
        assert_eq!(sizes, vec![24.0, 30.0, 42.0, 54.0]);
        for (id, text, size) in TEXT_SIZE_PRESETS {
            assert_eq!(text_size_preset(id), Some(size));
            assert!((TEXT_FONT_MIN..=TEXT_FONT_MAX).contains(&size));
            assert!(!text.is_empty() && !label(id).is_empty());
        }
        assert_eq!(text_size_preset(PROP_TEXT_BOLD), None);
    }

    #[test]
    fn frame_hints_no_longer_claim_new_elements_only() {
        for id in [
            PROP_TEXT_NONE,
            PROP_TEXT_RECT,
            PROP_TEXT_ELLIPSE,
            PROP_TEXT_DIAMOND,
            PROP_TEXT_THOUGHT,
            PROP_TEXT_OUTLINE_COLOR,
        ] {
            assert!(!label(id).contains("仅新建生效"), "{id}");
        }
    }
}
