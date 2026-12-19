//! Annotation tools on the frozen selection: live GPUI canvas + tiny-skia bake.
//!
//! Coordinates are selection-local logical pixels. `bake` maps them onto the
//! cropped physical bitmap (`scale` = physical px per logical px). Mosaic is a
//! real block average, not a blur.

use std::{
    ops::Range,
    sync::{Arc, OnceLock},
};

use gpui_kit::{
    App, Bounds, PathBuilder, Pixels, Point, SharedString, TextAlign, TextRun, Window, fill, font,
    point, px, rgb, size,
};
use snapit_capture::{
    HdrImage, ImageSource, PixelRect, RgbaImage, WatermarkSpec, blend_hdr_srgb, f16_bits_to_f32,
    f32_to_f16_bits,
};
use snapit_store::{AnnotationConfig, AnnotationStyle, AnnotationTool};
use tiny_skia::{
    FillRule, IntSize, LineCap, LineJoin, Paint as SkiaPaint, PathBuilder as SkiaPath, Pixmap,
    Stroke, Transform,
};

pub(crate) mod input;
pub(crate) mod laser;

/// Selectable annotation colors (RGB).
pub const COLORS: [u32; 6] = [0xEF4444, 0xF59E0B, 0x22C55E, 0x3B82F6, 0xFFFFFF, 0x1F2937];
const WHITE: [u8; 4] = [255, 255, 255, 255];
/// Arrow head length = base + stroke width × per-width. A purely linear rule
/// keeps the head growing at *every* slider step; the old `max(14, width * 2)`
/// left sizes 1–7 identical, which read as "the triangle never changes".
const ARROW_HEAD_BASE: f32 = 6.0;
const ARROW_HEAD_PER_WIDTH: f32 = 1.8;
const MIN_SPAN: f32 = 2.0;
/// Extra hit-test slack so thin strokes are still easy to pick.
const HIT_SLACK: f32 = 6.0;
/// Half-diagonal slack when grabbing a resize handle on a picked annotation.
const HANDLE_HIT: f32 = 7.0;
/// Side of the square handle drawn on a picked annotation.
const HANDLE_SIZE: f32 = 7.0;
/// Bounded snapshot history; each entry is one pre-edit copy of the shapes.
const HISTORY_LIMIT: usize = 64;
/// Highlighter strokes are translucent so the text under them stays readable.
pub const HIGHLIGHT_ALPHA: f32 = 0.35;

/// 5×7 digit bitmaps (rows; low 5 bits, MSB = left).
const DIGITS: [[u8; 7]; 10] = [
    [
        0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
    ],
    [
        0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
    ],
    [
        0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
    ],
    [
        0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
    ],
    [
        0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
    ],
    [
        0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
    ],
    [
        0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
    ],
    [
        0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110,
    ],
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tool {
    #[default]
    Rect,
    Arrow,
    Line,
    Pen,
    Highlighter,
    Mosaic,
    Text,
    Step,
    /// A pointer trail that fades out by itself; it never becomes a shape.
    Laser,
}

/// Availability depends on what the canvas can render, independently of
/// whether it lives in an overlay, the scrolling bar or the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Image,
    Live,
}

impl Tool {
    // Shared controls keep their position. Surface-specific tools go last.
    const ALL: [Tool; 9] = [
        Self::Rect,
        Self::Arrow,
        Self::Line,
        Self::Pen,
        Self::Highlighter,
        Self::Text,
        Self::Step,
        Self::Mosaic,
        Self::Laser,
    ];

    pub const fn available_on(self, surface: Surface) -> bool {
        match self {
            Self::Mosaic => matches!(surface, Surface::Image),
            Self::Laser => matches!(surface, Surface::Live),
            Self::Rect
            | Self::Arrow
            | Self::Line
            | Self::Pen
            | Self::Highlighter
            | Self::Text
            | Self::Step => true,
        }
    }

    /// The native window needs its initial dimensions before the first render.
    pub const fn count_on(surface: Surface) -> usize {
        let mut count = 0;
        let mut i = 0;
        while i < Self::ALL.len() {
            if Self::ALL[i].available_on(surface) {
                count += 1;
            }
            i += 1;
        }
        count
    }

    pub fn for_surface(surface: Surface) -> impl Iterator<Item = Self> {
        Self::ALL
            .into_iter()
            .filter(move |tool| tool.available_on(surface))
    }

    pub fn key(self) -> AnnotationTool {
        match self {
            Self::Rect => AnnotationTool::Rect,
            Self::Arrow => AnnotationTool::Arrow,
            Self::Line => AnnotationTool::Line,
            Self::Pen => AnnotationTool::Pen,
            Self::Highlighter => AnnotationTool::Highlighter,
            Self::Mosaic => AnnotationTool::Mosaic,
            Self::Text => AnnotationTool::Text,
            Self::Step => AnnotationTool::Step,
            Self::Laser => AnnotationTool::Laser,
        }
    }

    /// The tool draws a trail the host animates instead of a layer shape.
    pub fn is_ephemeral(self) -> bool {
        matches!(self, Self::Laser)
    }

    pub fn uses_color(self) -> bool {
        self.key().uses_color()
    }

    pub fn size_range(self) -> (u32, u32) {
        self.key().size_range()
    }
}

/// A per-shape snapshot. `size` is a line width for strokes, a font size for
/// text, a circle radius for steps and a block size for mosaic.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub color: u32,
    pub size: f32,
}

impl Style {
    pub(crate) fn from_config(style: AnnotationStyle) -> Self {
        Self {
            color: style.color,
            size: style.size as f32,
        }
    }
}

impl Default for Style {
    fn default() -> Self {
        Self::from_config(AnnotationTool::Rect.default_style())
    }
}

/// Grab points on a picked annotation. Rectangles and mosaic blocks expose the
/// eight box handles; arrows and lines expose their two endpoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    NorthWest,
    North,
    NorthEast,
    East,
    SouthEast,
    South,
    SouthWest,
    West,
    Start,
    End,
}

/// The grab points of one shape, in a fixed buffer. Hit-testing and painting
/// ask for these on every pointer move and every frame, and a `Vec` there was
/// a heap allocation per call for at most eight entries.
pub struct Handles {
    items: [(Handle, [f32; 2]); 8],
    len: usize,
}

impl Handles {
    const fn new() -> Self {
        Self {
            items: [(Handle::NorthWest, [0.0, 0.0]); 8],
            len: 0,
        }
    }

    fn push(&mut self, handle: Handle, at: [f32; 2]) {
        if let Some(slot) = self.items.get_mut(self.len) {
            *slot = (handle, at);
            self.len += 1;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = &(Handle, [f32; 2])> {
        self.items[..self.len].iter()
    }
}

impl IntoIterator for Handles {
    type Item = (Handle, [f32; 2]);
    type IntoIter = std::iter::Take<std::array::IntoIter<(Handle, [f32; 2]), 8>>;

    fn into_iter(self) -> Self::IntoIter {
        IntoIterator::into_iter(self.items).take(self.len)
    }
}

/// What a pointer press on an annotation landed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditStart {
    /// Nothing was hit; the pick was cleared.
    None,
    /// The picked shape now follows the pointer.
    Shape,
    /// A resize handle of the picked shape is being dragged.
    Handle,
}

#[derive(Clone, Debug)]
pub enum Shape {
    Rect {
        from: [f32; 2],
        to: [f32; 2],
        style: Style,
    },
    Arrow {
        from: [f32; 2],
        to: [f32; 2],
        style: Style,
    },
    Line {
        from: [f32; 2],
        to: [f32; 2],
        style: Style,
    },
    Pen {
        points: Vec<[f32; 2]>,
        style: Style,
    },
    /// A translucent freehand stroke (see [`HIGHLIGHT_ALPHA`]).
    Highlight {
        points: Vec<[f32; 2]>,
        style: Style,
    },
    Mosaic {
        from: [f32; 2],
        to: [f32; 2],
        style: Style,
    },
    Text {
        at: [f32; 2],
        text: String,
        style: Style,
    },
    Step {
        at: [f32; 2],
        number: u32,
        style: Style,
    },
}

impl Shape {
    fn is_meaningful(&self) -> bool {
        match self {
            Self::Rect { from, to, .. } | Self::Mosaic { from, to, .. } => {
                let (w, h) = span(*from, *to);
                w >= MIN_SPAN && h >= MIN_SPAN
            }
            Self::Arrow { from, to, .. } | Self::Line { from, to, .. } => {
                length(*from, *to) >= MIN_SPAN * 2.0
            }
            Self::Pen { points, .. } | Self::Highlight { points, .. } => !points.is_empty(),
            Self::Text { text, .. } => !text.is_empty(),
            Self::Step { .. } => true,
        }
    }

    fn tool(&self) -> Tool {
        match self {
            Self::Rect { .. } => Tool::Rect,
            Self::Arrow { .. } => Tool::Arrow,
            Self::Line { .. } => Tool::Line,
            Self::Pen { .. } => Tool::Pen,
            Self::Highlight { .. } => Tool::Highlighter,
            Self::Mosaic { .. } => Tool::Mosaic,
            Self::Text { .. } => Tool::Text,
            Self::Step { .. } => Tool::Step,
        }
    }

    fn style(&self) -> Style {
        match self {
            Self::Rect { style, .. }
            | Self::Arrow { style, .. }
            | Self::Line { style, .. }
            | Self::Pen { style, .. }
            | Self::Highlight { style, .. }
            | Self::Mosaic { style, .. }
            | Self::Text { style, .. }
            | Self::Step { style, .. } => *style,
        }
    }

    fn style_mut(&mut self) -> &mut Style {
        match self {
            Self::Rect { style, .. }
            | Self::Arrow { style, .. }
            | Self::Line { style, .. }
            | Self::Pen { style, .. }
            | Self::Highlight { style, .. }
            | Self::Mosaic { style, .. }
            | Self::Text { style, .. }
            | Self::Step { style, .. } => style,
        }
    }

    /// Painted extents without the selection padding; used to keep a dragged
    /// shape inside the captured region.
    pub(crate) fn extents(&self) -> (f32, f32, f32, f32) {
        match self {
            Self::Rect { from, to, .. }
            | Self::Arrow { from, to, .. }
            | Self::Line { from, to, .. }
            | Self::Mosaic { from, to, .. } => aabb(*from, *to),
            Self::Pen { points, .. } | Self::Highlight { points, .. } => {
                let (mut x0, mut y0, mut x1, mut y1) = match points.first() {
                    Some(p) => (p[0], p[1], p[0], p[1]),
                    None => return (0.0, 0.0, 0.0, 0.0),
                };
                for p in points {
                    x0 = x0.min(p[0]);
                    y0 = y0.min(p[1]);
                    x1 = x1.max(p[0]);
                    y1 = y1.max(p[1]);
                }
                (x0, y0, x1 - x0, y1 - y0)
            }
            Self::Text { at, text, style } => {
                let ems: f32 = text
                    .chars()
                    .map(|c| if c.is_ascii() { 0.6 } else { 1.0 })
                    .sum();
                (
                    at[0],
                    at[1],
                    (ems * style.size).max(style.size),
                    style.size * 1.3,
                )
            }
            Self::Step { at, style, .. } => (
                at[0] - style.size,
                at[1] - style.size,
                style.size * 2.0,
                style.size * 2.0,
            ),
        }
    }

    pub(crate) fn shift(&mut self, dx: f32, dy: f32) {
        match self {
            Self::Rect { from, to, .. }
            | Self::Arrow { from, to, .. }
            | Self::Line { from, to, .. }
            | Self::Mosaic { from, to, .. } => {
                from[0] += dx;
                from[1] += dy;
                to[0] += dx;
                to[1] += dy;
            }
            Self::Pen { points, .. } | Self::Highlight { points, .. } => {
                for p in points {
                    p[0] += dx;
                    p[1] += dy;
                }
            }
            Self::Text { at, .. } | Self::Step { at, .. } => {
                at[0] += dx;
                at[1] += dy;
            }
        }
    }

    pub(crate) fn intersects(&self, clip: [f32; 4]) -> bool {
        let (x, y, w, h) = self.bounds();
        let pad = self.style().size.max(4.0);
        x - pad < clip[2] && x + w + pad > clip[0] && y - pad < clip[3] && y + h + pad > clip[1]
    }

    /// Grab points this shape exposes; empty for pen strokes and the tools
    /// whose geometry is a single anchor (text, step).
    pub fn handles(&self) -> Handles {
        let mut handles = Handles::new();
        match self {
            Self::Rect { from, to, .. } | Self::Mosaic { from, to, .. } => {
                let (x, y, w, h) = aabb(*from, *to);
                let (cx, cy) = (x + w / 2.0, y + h / 2.0);
                let (rx, by) = (x + w, y + h);
                handles.push(Handle::NorthWest, [x, y]);
                handles.push(Handle::North, [cx, y]);
                handles.push(Handle::NorthEast, [rx, y]);
                handles.push(Handle::East, [rx, cy]);
                handles.push(Handle::SouthEast, [rx, by]);
                handles.push(Handle::South, [cx, by]);
                handles.push(Handle::SouthWest, [x, by]);
                handles.push(Handle::West, [x, cy]);
            }
            Self::Arrow { from, to, .. } | Self::Line { from, to, .. } => {
                handles.push(Handle::Start, *from);
                handles.push(Handle::End, *to);
            }
            _ => {}
        }
        handles
    }

    /// Whether a picked shape gets the blue bounding box. Tools whose own
    /// silhouette already reads as "selected" skip it: strokes and lines have
    /// grab handles on their corners/endpoints, a filled mosaic block is its
    /// own rectangle, and a numbered badge sits under the style panel. Pen
    /// strokes and text are irregular, so they keep the frame.
    fn shows_bounds_outline(&self) -> bool {
        matches!(
            self,
            Self::Pen { .. } | Self::Highlight { .. } | Self::Text { .. }
        )
    }

    fn handle_at(&self, x: f32, y: f32) -> Option<Handle> {
        self.handles()
            .iter()
            .find(|(_, at)| length(*at, [x, y]) <= HANDLE_HIT)
            .map(|(handle, _)| *handle)
    }

    /// Move one handle to `(x, y)`. Box handles keep the opposite side fixed
    /// and stop at `MIN_SPAN`, so a rectangle never collapses into a line.
    fn drag_handle(&mut self, handle: Handle, x: f32, y: f32) {
        match self {
            Self::Rect { from, to, .. } | Self::Mosaic { from, to, .. } => {
                let (bx, by, w, h) = aabb(*from, *to);
                let (mut left, mut top, mut right, mut bottom) = (bx, by, bx + w, by + h);
                let min = MIN_SPAN;
                match handle {
                    Handle::NorthWest => {
                        left = x.min(right - min);
                        top = y.min(bottom - min);
                    }
                    Handle::North => top = y.min(bottom - min),
                    Handle::NorthEast => {
                        right = x.max(left + min);
                        top = y.min(bottom - min);
                    }
                    Handle::East => right = x.max(left + min),
                    Handle::SouthEast => {
                        right = x.max(left + min);
                        bottom = y.max(top + min);
                    }
                    Handle::South => bottom = y.max(top + min),
                    Handle::SouthWest => {
                        left = x.min(right - min);
                        bottom = y.max(top + min);
                    }
                    Handle::West => left = x.min(right - min),
                    Handle::Start | Handle::End => {}
                }
                *from = [left, top];
                *to = [right, bottom];
            }
            Self::Arrow { from, to, .. } | Self::Line { from, to, .. } => match handle {
                Handle::Start => *from = [x, y],
                Handle::End => *to = [x, y],
                _ => {}
            },
            _ => {}
        }
    }

    /// Selection-local bounding box, padded so the highlight is visible.
    fn bounds(&self) -> (f32, f32, f32, f32) {
        match self {
            Self::Rect {
                from, to, style, ..
            }
            | Self::Line {
                from, to, style, ..
            }
            | Self::Mosaic { from, to, style } => {
                let (x, y, w, h) = aabb(*from, *to);
                let pad = style.size.max(4.0) / 2.0 + 4.0;
                (x - pad, y - pad, w + pad * 2.0, h + pad * 2.0)
            }
            Self::Arrow {
                from, to, style, ..
            } => {
                let (x, y, w, h) = aabb(*from, *to);
                // The head's wings extend well past the stroke at large sizes.
                let pad = arrow_head(style.size) * 0.45 + style.size / 2.0 + 4.0;
                (x - pad, y - pad, w + pad * 2.0, h + pad * 2.0)
            }
            Self::Pen { points, style } | Self::Highlight { points, style } => {
                let (mut x0, mut y0, mut x1, mut y1) = match points.first() {
                    Some(p) => (p[0], p[1], p[0], p[1]),
                    None => return (0.0, 0.0, 0.0, 0.0),
                };
                for p in points {
                    x0 = x0.min(p[0]);
                    y0 = y0.min(p[1]);
                    x1 = x1.max(p[0]);
                    y1 = y1.max(p[1]);
                }
                let pad = style.size / 2.0 + 4.0;
                (x0 - pad, y0 - pad, x1 - x0 + pad * 2.0, y1 - y0 + pad * 2.0)
            }
            Self::Text { at, text, style } => {
                // Full-width (CJK) glyphs take about one em, ASCII about 0.6.
                let ems: f32 = text
                    .chars()
                    .map(|c| if c.is_ascii() { 0.6 } else { 1.0 })
                    .sum();
                let width = ems * style.size;
                (
                    at[0] - 4.0,
                    at[1] - 4.0,
                    width.max(style.size) + 8.0,
                    style.size * 1.3 + 8.0,
                )
            }
            Self::Step { at, style, .. } => {
                let r = style.size;
                (
                    at[0] - r - 4.0,
                    at[1] - r - 4.0,
                    r * 2.0 + 8.0,
                    r * 2.0 + 8.0,
                )
            }
        }
    }

    fn hits(&self, x: f32, y: f32) -> bool {
        match self {
            Self::Rect { from, to, style } => {
                // A rect is a hollow outline: only its four edges are pickable,
                // so clicking the empty middle deselects instead.
                let (bx, by, w, h) = aabb(*from, *to);
                let slack = (style.size / 2.0 + HIT_SLACK).max(8.0);
                let corners = [[bx, by], [bx + w, by], [bx + w, by + h], [bx, by + h]];
                corners.iter().enumerate().any(|(ix, start)| {
                    point_to_segment(x, y, *start, corners[(ix + 1) % 4]) <= slack
                })
            }
            Self::Mosaic { from, to, style } => {
                let (bx, by, w, h) = aabb(*from, *to);
                let slack = (style.size / 2.0 + HIT_SLACK).max(8.0);
                (bx - slack..=bx + w + slack).contains(&x)
                    && (by - slack..=by + h + slack).contains(&y)
            }
            Self::Arrow { from, to, style } => {
                point_to_segment(x, y, *from, *to) <= style.size / 2.0 + HIT_SLACK
                    || arrow_geometry(*from, *to, arrow_head(style.size))
                        .is_some_and(|(_, head)| point_in_triangle([x, y], *to, head[0], head[1]))
            }
            Self::Line { from, to, style } => {
                point_to_segment(x, y, *from, *to) <= style.size / 2.0 + HIT_SLACK
            }
            Self::Pen { points, style } | Self::Highlight { points, style } => {
                let slack = style.size / 2.0 + HIT_SLACK;
                points
                    .windows(2)
                    .any(|pair| point_to_segment(x, y, pair[0], pair[1]) <= slack)
                    || points.first().is_some_and(|p| length(*p, [x, y]) <= slack)
            }
            Self::Text { .. } | Self::Step { .. } => {
                let (bx, by, w, h) = self.bounds();
                (bx..=bx + w).contains(&x) && (by..=by + h).contains(&y)
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Layer {
    tool: Tool,
    /// Copy-on-write: the canvas clones the whole layer on every painted frame
    /// and the undo history holds one reference per edit, so both are refcount
    /// bumps here and pay for a copy only when a shape actually changes.
    shapes: Arc<Vec<Shape>>,
    draft: Option<Shape>,
    typing: bool,
    /// IME composition (marked text), as a byte range into the draft text.
    marked: Option<Range<usize>>,
    /// Remembered defaults for the next annotation of each tool.
    defaults: AnnotationConfig,
    /// A picked shape; color and size edits restyle it (and become its tool's
    /// default).
    selected: Option<usize>,
    /// The text annotation being re-edited. It stays in `shapes` as the
    /// pre-edit copy but is hidden from painting until the draft is committed.
    editing: Option<usize>,
    /// In-flight move/resize of the picked shape.
    shift: Option<ShapeShift>,
    /// Pre-edit copies of `shapes`, newest last, so every geometry and text
    /// edit can be undone instead of only the last new annotation.
    history: Vec<Arc<Vec<Shape>>>,
    /// The shape whose style is being edited right now. A palette click or a
    /// slider drag emits one change per pixel, and each of those must not cost
    /// its own undo step: the run shares the snapshot taken by its first edit.
    style_run: Option<usize>,
    /// Presenter layer (live screen drawing): presses always draw and never
    /// pick, and no pick chrome is painted, because everything on that canvas
    /// is broadcast. The last shape drawn stays picked, as on every layer, so
    /// the toolbar's colour and size restyle it; here the pick is invisible.
    draw_only: bool,
    /// Bumped on every history push, so a host can tell whether a gesture
    /// changed anything undoable.
    revision: u64,
    /// The next numbered step is at least this + 1 (steps continue across the
    /// layers of several displays).
    step_floor: u32,
}

/// Absolute drag state: every move rebuilds the shape from `original`, so the
/// result never drifts and clamps cleanly against the captured region.
#[derive(Clone, Debug)]
struct ShapeShift {
    index: usize,
    handle: Option<Handle>,
    origin: [f32; 2],
    original: Shape,
    /// Offset applied by the previous move. A pointer pushed past the region's
    /// edge keeps producing the same clamped offset, which must not repaint.
    applied: [f32; 2],
    moved: bool,
}

impl Layer {
    pub fn new(defaults: AnnotationConfig) -> Self {
        Self {
            defaults,
            ..Self::default()
        }
    }

    pub fn from_shapes(defaults: AnnotationConfig, shapes: Arc<Vec<Shape>>) -> Self {
        Self {
            defaults,
            shapes,
            ..Self::default()
        }
    }

    /// A presenter layer: see the `draw_only` field.
    pub fn draw_only(defaults: AnnotationConfig) -> Self {
        Self {
            defaults,
            draw_only: true,
            ..Self::default()
        }
    }

    pub fn is_draw_only(&self) -> bool {
        self.draw_only
    }

    /// Replace the remembered per-tool defaults; existing shapes keep theirs.
    /// A style run on the picked shape goes on: a presenter host restyles the
    /// picked shape and then sets the same style as the default, once per
    /// slider tick.
    pub fn set_defaults(&mut self, defaults: AnnotationConfig) {
        self.defaults = defaults;
    }

    /// Changes whenever an undoable edit lands.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Highest step number on this layer, 0 without steps.
    pub fn max_step(&self) -> u32 {
        self.shapes
            .iter()
            .filter_map(|shape| match shape {
                Shape::Step { number, .. } => Some(*number),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    }

    /// Continue numbering after `floor`, e.g. the highest step on another display.
    pub fn set_step_floor(&mut self, floor: u32) {
        self.step_floor = floor;
    }

    pub fn tool(&self) -> Tool {
        self.tool
    }

    /// The tool whose style the toolbar currently edits: the picked shape's
    /// tool when one is selected, otherwise the active drawing tool.
    pub fn active_tool(&self) -> Tool {
        self.styled_shape().map_or(self.tool, Shape::tool)
    }

    /// The shape style edits apply to: the one being drawn or typed (a text
    /// draft stays open while the user types), else the picked one.
    fn styled_shape(&self) -> Option<&Shape> {
        self.draft
            .as_ref()
            .or_else(|| self.selected.and_then(|ix| self.shapes.get(ix)))
    }

    /// Whether a style edit restyles a shape, not only the next one.
    pub fn has_styled_shape(&self) -> bool {
        self.styled_shape().is_some()
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Drop the pick. Clicking a tool button edits that tool's defaults, so
    /// the panel must not keep styling the shape that was picked before.
    pub fn deselect(&mut self) -> bool {
        self.style_run = None;
        self.selected.take().is_some()
    }

    /// Whether an annotation is picked. Picking is independent of the armed
    /// drawing tool: the outline and the grab handles follow the pick alone.
    fn shows_pick(&self) -> bool {
        !self.draw_only && self.selected.is_some()
    }

    pub fn style(&self) -> Style {
        self.styled_shape()
            .map_or_else(|| self.default_style(self.tool), Shape::style)
    }

    pub fn config(&self) -> &AnnotationConfig {
        &self.defaults
    }

    fn default_style(&self, tool: Tool) -> Style {
        Style::from_config(self.defaults.get(tool.key()))
    }

    /// Restyle the shape being drawn or typed, or else the picked one, and
    /// make the colour the default for the next shape of its tool (of the
    /// active tool when there is no such shape). Other shapes keep the style
    /// they were created with.
    pub fn set_color(&mut self, color: u32) {
        if !self.active_tool().uses_color() {
            return;
        }
        let color = color & 0x00FF_FFFF;
        if let Some(draft) = self.draft.as_mut() {
            // Not committed yet, so not an undo step of its own.
            draft.style_mut().color = color;
        } else if self.selected.is_some() && self.style().color != color {
            self.push_style_undo();
            if let Some(shape) = self.selected_mut() {
                shape.style_mut().color = color;
            }
        }
        let key = self.active_tool().key();
        let mut style = self.defaults.get(key);
        style.color = color;
        self.defaults.set(key, style);
    }

    /// Like [`Self::set_color`], for the size.
    pub fn set_size(&mut self, size: f32) {
        let (min, max) = self.size_range();
        let clamped = size.round().clamp(min as f32, max as f32);
        if let Some(draft) = self.draft.as_mut() {
            draft.style_mut().size = clamped;
        } else if self.selected.is_some() && self.style().size != clamped {
            self.push_style_undo();
            if let Some(shape) = self.selected_mut() {
                shape.style_mut().size = clamped;
            }
        }
        let key = self.active_tool().key();
        let mut style = self.defaults.get(key);
        style.size = clamped as u32;
        self.defaults.set(key, style);
    }

    /// One undo step per style gesture. A palette click and every tick of a
    /// slider drag arrive as separate changes; without this, undoing a restyle
    /// would walk back through the drag a pixel at a time, and the history
    /// would be full of steps that only differ in colour.
    fn push_style_undo(&mut self) {
        let Some(ix) = self.selected else {
            return;
        };
        if self.style_run == Some(ix) {
            return;
        }
        self.push_history();
        self.style_run = Some(ix);
    }

    pub fn size_range(&self) -> (u32, u32) {
        self.active_tool().size_range()
    }

    fn selected_mut(&mut self) -> Option<&mut Shape> {
        let ix = self.selected?;
        Arc::make_mut(&mut self.shapes).get_mut(ix)
    }

    /// Whether an annotation sits under the point, without changing the pick.
    pub fn hits_at(&self, x: f32, y: f32) -> bool {
        self.shapes.iter().rev().any(|shape| shape.hits(x, y))
    }

    /// Pick the topmost annotation under the cursor. Returns whether one was hit.
    pub fn select_at(&mut self, x: f32, y: f32) -> bool {
        let picked = self
            .shapes
            .iter()
            .enumerate()
            .rev()
            .find(|(_, shape)| shape.hits(x, y))
            .map(|(ix, _)| ix);
        if picked != self.selected {
            // A style run's snapshot belongs to the shape it started on.
            self.style_run = None;
        }
        self.selected = picked;
        self.selected.is_some()
    }

    pub fn delete_selected(&mut self) -> bool {
        let Some(ix) = self.selected.take() else {
            return false;
        };
        if ix < self.shapes.len() {
            self.snapshot();
            Arc::make_mut(&mut self.shapes).remove(ix);
            self.editing = None;
            // A press that deleted mid-drag must not keep dragging the slot
            // this shape used to occupy, which now holds its neighbour.
            self.shift = None;
            return true;
        }
        false
    }

    /// Remember the current shapes so the next mutation can be undone.
    fn snapshot(&mut self) {
        self.push_history();
        // Anything else ends a style run: the next style edit is a new step.
        self.style_run = None;
    }

    fn push_history(&mut self) {
        if self.history.len() >= HISTORY_LIMIT {
            self.history.remove(0);
        }
        self.history.push(Arc::clone(&self.shapes));
        self.revision = self.revision.wrapping_add(1);
    }

    /// Drop the snapshot just taken for an edit that changed nothing.
    fn discard_snapshot(&mut self) {
        if self.history.pop().is_some() {
            self.revision = self.revision.wrapping_sub(1);
        }
    }

    pub fn is_editing(&self) -> bool {
        self.shift.is_some()
    }

    /// Handles drawn on the picked shape (live preview only).
    pub fn selected_handles(&self) -> Handles {
        if !self.shows_pick() {
            return Handles::new();
        }
        self.selected
            .and_then(|ix| self.shapes.get(ix))
            .map(Shape::handles)
            .unwrap_or_else(Handles::new)
    }

    /// Start moving the picked shape, or the shape under the pointer. Handles
    /// take priority so a corner can be grabbed without reselecting.
    pub fn begin_edit(&mut self, x: f32, y: f32) -> EditStart {
        // A lost mouse-up would otherwise leave a stale drag behind.
        self.end_edit();
        self.commit();
        // A handle of the picked shape wins: its corner sticks out past the
        // shape and is often the only thing under the pointer.
        if let Some(ix) = self.selected
            && let Some(handle) = self.shapes.get(ix).and_then(|shape| shape.handle_at(x, y))
        {
            let original = self.shapes[ix].clone();
            self.snapshot();
            self.shift = Some(ShapeShift {
                index: ix,
                handle: Some(handle),
                origin: [x, y],
                original,
                applied: [0.0, 0.0],
                moved: false,
            });
            return EditStart::Handle;
        }
        // Otherwise take the topmost shape under the pointer, which is the one
        // the user sees. Preferring the picked shape here meant an overlap
        // dragged whichever was selected, even when another sat on top of it.
        if !self.select_at(x, y) {
            return EditStart::None;
        }
        let ix = self.selected.expect("select_at just set the pick");
        let original = self.shapes[ix].clone();
        self.snapshot();
        self.shift = Some(ShapeShift {
            index: ix,
            handle: None,
            origin: [x, y],
            original,
            applied: [0.0, 0.0],
            moved: false,
        });
        EditStart::Shape
    }

    /// Follow the pointer. `viewport` is the captured region in the same
    /// local coordinates, so a shape can never be dragged out of the image.
    /// Returns whether the shape actually moved: a pointer clamped against the
    /// edge must not repaint the canvas for nothing.
    pub fn drag_edit(&mut self, x: f32, y: f32, viewport: [f32; 2]) -> bool {
        let Some(shift) = self.shift.as_mut() else {
            return false;
        };
        let index = shift.index;
        if index >= self.shapes.len() {
            return false;
        }
        match shift.handle {
            Some(handle) => {
                let x = x.clamp(0.0, viewport[0]);
                let y = y.clamp(0.0, viewport[1]);
                let mut shape = shift.original.clone();
                shape.drag_handle(handle, x, y);
                Arc::make_mut(&mut self.shapes)[index] = shape;
                shift.moved = true;
                true
            }
            None => {
                let (ex, ey, ew, eh) = shift.original.extents();
                let dx = clamp_shift(x - shift.origin[0], ex, viewport[0] - ew);
                let dy = clamp_shift(y - shift.origin[1], ey, viewport[1] - eh);
                // The clamp pins the shape at the edge: past that point every
                // pointer move yields the offset already applied.
                if dx == shift.applied[0] && dy == shift.applied[1] {
                    return false;
                }
                shift.applied = [dx, dy];
                rebuild_shifted(
                    &mut Arc::make_mut(&mut self.shapes)[index],
                    &shift.original,
                    dx,
                    dy,
                );
                shift.moved = true;
                true
            }
        }
    }

    pub fn end_edit(&mut self) -> bool {
        let Some(shift) = self.shift.take() else {
            return false;
        };
        if !shift.moved {
            // A plain click on the picked shape must not add a history entry.
            self.discard_snapshot();
        }
        shift.moved
    }

    /// Double-clicking a text annotation reopens it in place. The original
    /// stays in `shapes` (hidden while typing) so cancelling restores it.
    pub fn begin_text_edit(&mut self, x: f32, y: f32) -> bool {
        if self.typing {
            // The first click of a double click may already have opened an
            // empty draft on top of the text the user wants to edit.
            let empty = matches!(
                self.draft,
                Some(Shape::Text { ref text, .. }) if text.is_empty()
            );
            if !empty {
                return false;
            }
            self.cancel_draft();
        }
        self.end_edit();
        self.commit();
        let Some(ix) = self
            .shapes
            .iter()
            .enumerate()
            .rev()
            .find(|(_, shape)| shape.hits(x, y))
            .map(|(ix, _)| ix)
        else {
            return false;
        };
        if !matches!(self.shapes[ix], Shape::Text { .. }) {
            return false;
        }
        self.snapshot();
        self.draft = Some(self.shapes[ix].clone());
        self.editing = Some(ix);
        self.selected = None;
        self.shift = None;
        self.typing = true;
        self.marked = None;
        true
    }

    pub fn set_tool(&mut self, tool: Tool) {
        if self.tool == tool {
            return;
        }
        self.end_edit();
        self.commit();
        self.selected = None;
        self.tool = tool;
    }

    pub fn is_typing(&self) -> bool {
        self.typing
    }

    pub fn is_dragging(&self) -> bool {
        !self.typing
            && matches!(
                self.draft,
                Some(
                    Shape::Rect { .. }
                        | Shape::Arrow { .. }
                        | Shape::Line { .. }
                        | Shape::Pen { .. }
                        | Shape::Highlight { .. }
                        | Shape::Mosaic { .. }
                )
            )
    }

    pub fn can_undo(&self) -> bool {
        self.draft.is_some() || !self.shapes.is_empty() || !self.history.is_empty()
    }

    pub fn committed(&self) -> &[Shape] {
        &self.shapes
    }

    pub fn pointer_down(&mut self, x: f32, y: f32) {
        self.end_edit();
        self.commit();
        let p = [x, y];
        self.selected = None;
        let style = self.default_style(self.tool);
        match self.tool {
            Tool::Rect => {
                self.draft = Some(Shape::Rect {
                    from: p,
                    to: p,
                    style,
                })
            }
            Tool::Arrow => {
                self.draft = Some(Shape::Arrow {
                    from: p,
                    to: p,
                    style,
                })
            }
            Tool::Line => {
                self.draft = Some(Shape::Line {
                    from: p,
                    to: p,
                    style,
                })
            }
            Tool::Pen => {
                self.draft = Some(Shape::Pen {
                    points: vec![p],
                    style,
                })
            }
            Tool::Highlighter => {
                self.draft = Some(Shape::Highlight {
                    points: vec![p],
                    style,
                })
            }
            // The host draws laser trails itself; they never enter the layer.
            Tool::Laser => {}
            Tool::Mosaic => {
                self.draft = Some(Shape::Mosaic {
                    from: p,
                    to: p,
                    style,
                })
            }
            Tool::Text => {
                self.draft = Some(Shape::Text {
                    at: p,
                    text: String::new(),
                    style,
                });
                self.typing = true;
                self.marked = None;
            }
            Tool::Step => {
                let number = self.next_step();
                self.snapshot();
                Arc::make_mut(&mut self.shapes).push(Shape::Step {
                    at: p,
                    number,
                    style,
                });
                // A stamp is finished the moment it lands: pick it like the
                // drag-drawn shapes so it can be restyled or deleted at once.
                self.style_run = None;
                self.selected = Some(self.shapes.len() - 1);
            }
        }
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) {
        match self.draft.as_mut() {
            Some(
                Shape::Rect { to, .. }
                | Shape::Arrow { to, .. }
                | Shape::Line { to, .. }
                | Shape::Mosaic { to, .. },
            ) => {
                *to = [x, y];
            }
            Some(Shape::Pen { points, .. } | Shape::Highlight { points, .. }) => {
                let p = [x, y];
                if points.last().is_none_or(|last| length(*last, p) >= 1.0) {
                    points.push(p);
                }
            }
            _ => {}
        }
    }

    pub fn pointer_up(&mut self) {
        if !self.typing {
            self.commit();
        }
    }

    pub fn insert_text(&mut self, text: &str) {
        if !self.typing {
            return;
        }
        if let Some(Shape::Text { text: buffer, .. }) = self.draft.as_mut() {
            buffer.push_str(text);
            self.marked = None;
        }
    }

    pub fn backspace(&mut self) {
        if !self.typing {
            return;
        }
        if let Some(Shape::Text { text, .. }) = self.draft.as_mut() {
            text.pop();
            self.marked = None;
        }
    }

    /// The text draft being typed.
    pub fn draft_text(&self) -> Option<&str> {
        if !self.typing {
            return None;
        }
        match self.draft.as_ref()? {
            Shape::Text { text, .. } => Some(text),
            _ => None,
        }
    }

    /// Style snapshot of the in-progress draft, for the IME caret.
    pub fn draft_style(&self) -> Option<Style> {
        self.draft.as_ref().map(Shape::style)
    }

    /// Insertion point of the text draft being typed, in selection-local
    /// coordinates.
    pub fn draft_origin(&self) -> Option<[f32; 2]> {
        if !self.typing {
            return None;
        }
        match self.draft.as_ref()? {
            Shape::Text { at, .. } => Some(*at),
            _ => None,
        }
    }

    pub fn text_length_utf16(&self) -> Option<usize> {
        Some(self.draft_text()?.encode_utf16().count())
    }

    /// Text in a UTF-16 range, plus that range adjusted to character boundaries.
    pub fn text_for_range(&self, range: Range<usize>) -> Option<(String, Range<usize>)> {
        let text = self.draft_text()?;
        let range = utf16_range_to_byte(text, range);
        Some((
            text[range.clone()].to_string(),
            byte_to_utf16(text, range.start)..byte_to_utf16(text, range.end),
        ))
    }

    pub fn marked_text_range(&self) -> Option<Range<usize>> {
        let text = self.draft_text()?;
        let marked = self.marked.as_ref()?;
        Some(byte_to_utf16(text, marked.start)..byte_to_utf16(text, marked.end))
    }

    /// IME commit or direct input: replaces `range` (defaulting to the marked
    /// text, then to the end of the draft).
    pub fn replace_text(&mut self, range: Option<Range<usize>>, new_text: &str) {
        self.splice_text(range, new_text, false);
    }

    /// IME composition in progress: replaces the marked text and marks the new
    /// text.
    pub fn replace_and_mark_text(&mut self, range: Option<Range<usize>>, new_text: &str) {
        self.splice_text(range, new_text, true);
    }

    pub fn unmark_text(&mut self) {
        self.marked = None;
    }

    fn splice_text(&mut self, range: Option<Range<usize>>, new_text: &str, mark: bool) {
        if !self.typing {
            return;
        }
        let marked = self.marked.clone();
        let Some(Shape::Text { text, .. }) = self.draft.as_mut() else {
            return;
        };
        let range = range
            .map(|range| utf16_range_to_byte(text, range))
            .or_else(|| marked.map(|range| range.start.min(text.len())..range.end.min(text.len())))
            .unwrap_or(text.len()..text.len());
        text.replace_range(range.clone(), new_text);
        self.marked = mark.then(|| range.start..range.start + new_text.len());
    }

    pub fn undo(&mut self) {
        self.selected = None;
        if let Some(shift) = self.shift.take()
            && !shift.moved
        {
            self.discard_snapshot();
        }
        if self.draft.take().is_some() {
            self.typing = false;
            self.marked = None;
            // An in-place text edit never mutated `shapes`; its snapshot is
            // still untouched, so drop it instead of leaving a no-op step.
            if self.editing.take().is_some() {
                self.discard_snapshot();
            }
            return;
        }
        if let Some(previous) = self.history.pop() {
            self.shapes = previous;
        } else {
            Arc::make_mut(&mut self.shapes).pop();
        }
        self.editing = None;
        // The run's snapshot was just consumed, so the next style edit needs
        // a fresh one or it could never be undone.
        self.style_run = None;
    }

    pub fn clear(&mut self) {
        self.shapes = Arc::default();
        self.draft = None;
        self.typing = false;
        self.marked = None;
        self.selected = None;
        self.editing = None;
        self.shift = None;
        self.history.clear();
        self.style_run = None;
    }

    /// The toolbar's Clear: remove every annotation as one undoable step. The
    /// plain [`Self::clear`] is a reset that also drops the history.
    pub fn clear_undoable(&mut self) -> bool {
        self.end_edit();
        self.cancel_draft();
        if self.shapes.is_empty() {
            return false;
        }
        self.snapshot();
        self.shapes = Arc::default();
        self.selected = None;
        self.style_run = None;
        true
    }

    /// Shift every stroke so annotations stay anchored to the frozen screen
    /// when the selection's top-left corner moves.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        for shape in Arc::make_mut(&mut self.shapes).iter_mut() {
            shape.shift(dx, dy);
        }
        for snapshot in &mut self.history {
            for shape in Arc::make_mut(snapshot).iter_mut() {
                shape.shift(dx, dy);
            }
        }
        if let Some(draft) = self.draft.as_mut() {
            draft.shift(dx, dy);
        }
        // Keep an in-flight drag anchored to the same screen pixels.
        if let Some(shift) = self.shift.as_mut() {
            shift.original.shift(dx, dy);
            shift.origin[0] += dx;
            shift.origin[1] += dy;
        }
        // A style run's snapshot was taken before this translation and must not
        // be reused as though it were a new edit step.
        self.style_run = None;
    }

    pub fn commit(&mut self) {
        self.typing = false;
        self.marked = None;
        let Some(shape) = self.draft.take() else {
            return;
        };
        if let Some(ix) = self.editing.take() {
            if ix < self.shapes.len() {
                if shape.is_meaningful() {
                    Arc::make_mut(&mut self.shapes)[ix] = shape;
                    // The shape just edited stays picked, matching a new one.
                    self.selected = Some(ix);
                } else {
                    // Emptying a text annotation removes it.
                    Arc::make_mut(&mut self.shapes).remove(ix);
                    self.selected = None;
                }
            }
            return;
        }
        if shape.is_meaningful() {
            // The last annotation is picked as soon as it is finished, so its
            // style can be tweaked or it can be deleted right away.
            self.snapshot();
            Arc::make_mut(&mut self.shapes).push(shape);
            // A new shape starts its own style run, even at an index that an
            // earlier run used.
            self.style_run = None;
            self.selected = Some(self.shapes.len() - 1);
        }
    }

    pub fn cancel_draft(&mut self) {
        self.draft = None;
        self.typing = false;
        self.marked = None;
        if self.editing.take().is_some() {
            self.discard_snapshot();
            return;
        }
        self.shift = None;
    }

    fn next_step(&self) -> u32 {
        self.max_step().max(self.step_floor) + 1
    }

    fn visible(&self) -> impl Iterator<Item = &Shape> {
        self.shapes
            .iter()
            .enumerate()
            .filter(|(ix, _)| Some(*ix) != self.editing)
            .map(|(_, shape)| shape)
            .chain(self.draft.as_ref())
    }

    pub(crate) fn needs_source(&self) -> bool {
        self.visible()
            .any(|shape| matches!(shape, Shape::Mosaic { .. }))
    }
}

fn utf16_to_byte(text: &str, offset: usize) -> usize {
    let mut used = 0;
    for (ix, ch) in text.char_indices() {
        if used >= offset {
            return ix;
        }
        used += ch.len_utf16();
    }
    text.len()
}

fn byte_to_utf16(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].encode_utf16().count()
}

fn utf16_range_to_byte(text: &str, range: Range<usize>) -> Range<usize> {
    let start = utf16_to_byte(text, range.start);
    start..utf16_to_byte(text, range.end).max(start)
}

/// Rasterize committed shapes onto a cropped RGBA bitmap.
pub fn bake(image: &mut RgbaImage, shapes: &[Shape], scale: f32) {
    if shapes.is_empty() {
        return;
    }
    let scale = scale.max(0.01);
    let Some(mut pixmap) = pixmap_from_rgba(image) else {
        return;
    };
    for shape in shapes {
        match shape {
            Shape::Mosaic { from, to, style } => {
                let (x, y, w, h) = scaled_aabb(*from, *to, scale);
                let block = (style.size * scale).round().max(2.0) as u32;
                let width = pixmap.width();
                let height = pixmap.height();
                pixelate(pixmap.data_mut(), width, height, (x, y, w, h), block);
            }
            Shape::Rect { from, to, style } => stroke_rect(&mut pixmap, *from, *to, scale, *style),
            Shape::Arrow { from, to, style } => {
                stroke_arrow(&mut pixmap, *from, *to, scale, *style)
            }
            // A straight line is a two-point pen stroke: same round caps and
            // width handling in both the baked and the live renderers.
            Shape::Line { from, to, style } => {
                stroke_pen(&mut pixmap, &[*from, *to], scale, *style)
            }
            Shape::Pen { points, style } => stroke_pen(&mut pixmap, points, scale, *style),
            Shape::Highlight { points, style } => {
                stroke_pen_alpha(&mut pixmap, points, scale, *style, HIGHLIGHT_ALPHA)
            }
            Shape::Text { at, text, style } => {
                draw_text(&mut pixmap, *at, text, scale, style.size, rgba(style.color))
            }
            Shape::Step { at, number, style } => {
                draw_step(&mut pixmap, *at, *number, scale, style.size, style.color)
            }
        }
    }
    if let Some(baked) = rgba_from_pixmap(pixmap) {
        *image = baked;
    }
}

/// Bake a bounded row range without materializing the full canvas.
pub(crate) fn bake_strip(
    source: &ImageSource,
    start: u32,
    rows: u32,
    shapes: &[Shape],
    watermark: &WatermarkSpec,
    scale: f32,
) -> anyhow::Result<RgbaImage> {
    use anyhow::ensure;
    ensure!(
        rows > 0 && start < source.height(),
        "annotation strip is out of bounds"
    );
    let rows = rows.min(source.height() - start);
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let padding = shapes
        .iter()
        .map(|shape| {
            let size = match shape {
                Shape::Text { style, .. } | Shape::Step { style, .. } => style.size * scale * 3.0,
                Shape::Rect { style, .. }
                | Shape::Arrow { style, .. }
                | Shape::Line { style, .. }
                | Shape::Pen { style, .. }
                | Shape::Highlight { style, .. } => style.size * scale * 4.0 + 32.0,
                Shape::Mosaic { .. } => 0.0,
            };
            size.ceil().max(64.0) as u32
        })
        .max()
        .unwrap_or(0);
    let output_end = start + rows;
    let mut read_start = start.saturating_sub(padding);
    let mut read_end = output_end.saturating_add(padding).min(source.height());
    // `pixelate` puts the block grid at the mosaic's own origin, so the strip
    // only has to hold the whole blocks that contain output rows.
    for shape in shapes {
        let Shape::Mosaic { from, to, style } = shape else {
            continue;
        };
        let (_, y, _, height) = scaled_aabb(*from, *to, scale);
        let block = ((style.size * scale).round().max(2.0) as u32) as i64;
        let origin = i64::from(y);
        let region_start = origin.max(0);
        let region_end = (origin + i64::from(height)).clamp(0, i64::from(source.height()));
        if region_start < i64::from(output_end) && region_end > i64::from(start) {
            let first = origin + (i64::from(start).max(region_start) - origin) / block * block;
            let last = origin + (i64::from(output_end - 1) - origin) / block * block;
            read_start = read_start.min(first.max(0) as u32);
            read_end = read_end.max((last + block).min(region_end) as u32);
        }
    }
    let mut strip = source.read_rows(read_start, read_end - read_start)?;
    let mut local_shapes = shapes.to_vec();
    for shape in &mut local_shapes {
        shape.shift(0.0, -(read_start as f32 / scale));
    }
    bake(&mut strip, &local_shapes, scale);
    if watermark.is_enabled() {
        let layer = watermark.rasterize_rows(
            source.width(),
            source.height(),
            read_start,
            read_end - read_start,
            scale,
        )?;
        layer.apply_sdr_mut(&mut strip);
    }
    let offset = start - read_start;
    Ok(image::imageops::crop_imm(&strip, 0, offset, source.width(), rows).to_image())
}

/// Bake annotations into linear HDR samples without an 8-bit intermediate.
pub fn bake_hdr(
    image: HdrImage,
    shapes: &[Shape],
    scale: f32,
) -> std::result::Result<HdrImage, String> {
    if shapes.is_empty() {
        return Ok(image);
    }
    let scale = scale.max(0.01);
    let width = image.width();
    let height = image.height();
    let reference_white = image.reference_white_nits();
    let sdr_white = image.sdr_white_nits();
    let Some(mut layer) = Pixmap::new(width, height) else {
        return Err("cannot allocate HDR annotation layer".to_string());
    };
    let bounds = PixelRect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let mut raw = image.into_bytes();
    let mut has_vector = false;
    let flush_vector = |layer: &mut Pixmap, raw: &mut [u8]| {
        blend_hdr_srgb(
            raw,
            width,
            reference_white,
            sdr_white,
            bounds,
            layer.data().as_chunks::<4>().0.iter().map(|pixel| {
                let alpha = pixel[3];
                if alpha == 0 {
                    [0, 0, 0, 0]
                } else if alpha == 255 {
                    [pixel[0], pixel[1], pixel[2], 255]
                } else {
                    [
                        ((u16::from(pixel[0]) * 255 + u16::from(alpha) / 2) / u16::from(alpha))
                            .min(255) as u8,
                        ((u16::from(pixel[1]) * 255 + u16::from(alpha) / 2) / u16::from(alpha))
                            .min(255) as u8,
                        ((u16::from(pixel[2]) * 255 + u16::from(alpha) / 2) / u16::from(alpha))
                            .min(255) as u8,
                        alpha,
                    ]
                }
            }),
        );
        layer.fill(tiny_skia::Color::TRANSPARENT);
    };
    for shape in shapes {
        if let Shape::Mosaic { from, to, style } = shape {
            if has_vector {
                flush_vector(&mut layer, &mut raw);
                has_vector = false;
            }
            let (x, y, w, h) = scaled_aabb(*from, *to, scale);
            let block = (style.size * scale).round().max(2.0) as u32;
            pixelate_hdr(&mut raw, width, height, (x, y, w, h), block);
            continue;
        }
        has_vector = true;
        match shape {
            Shape::Rect { from, to, style } => stroke_rect(&mut layer, *from, *to, scale, *style),
            Shape::Arrow { from, to, style } => stroke_arrow(&mut layer, *from, *to, scale, *style),
            Shape::Line { from, to, style } => stroke_pen(&mut layer, &[*from, *to], scale, *style),
            Shape::Pen { points, style } => stroke_pen(&mut layer, points, scale, *style),
            Shape::Highlight { points, style } => {
                stroke_pen_alpha(&mut layer, points, scale, *style, HIGHLIGHT_ALPHA)
            }
            Shape::Text { at, text, style } => {
                draw_text(&mut layer, *at, text, scale, style.size, rgba(style.color))
            }
            Shape::Step { at, number, style } => {
                draw_step(&mut layer, *at, *number, scale, style.size, style.color)
            }
            Shape::Mosaic { .. } => unreachable!(),
        }
    }
    if has_vector {
        flush_vector(&mut layer, &mut raw);
    }
    Ok(HdrImage::new(width, height, raw, reference_white).with_sdr_white(sdr_white))
}

fn pixelate_hdr(raw: &mut [u8], width: u32, height: u32, region: (i32, i32, u32, u32), block: u32) {
    for (rows, cols) in mosaic_cells(width, height, region, block) {
        let average = average_hdr(raw, width, cols.start, rows.start, cols.end, rows.end);
        for py in rows {
            for px in cols.clone() {
                let start = ((py as u32 * width + px as u32) * 6) as usize;
                for (channel, value) in average.iter().enumerate() {
                    let bits = f32_to_f16_bits(*value);
                    let at = start + channel * 2;
                    raw[at..at + 2].copy_from_slice(&bits.to_le_bytes());
                }
            }
        }
    }
}

fn average_hdr(raw: &[u8], width: u32, x0: i32, y0: i32, x1: i32, y1: i32) -> [f32; 3] {
    let mut sum = [0.0_f32; 3];
    let mut count = 0.0_f32;
    for y in y0..y1 {
        for x in x0..x1 {
            let start = ((y as u32 * width + x as u32) * 6) as usize;
            let samples = [
                f16_bits_to_f32(u16::from_le_bytes([raw[start], raw[start + 1]])),
                f16_bits_to_f32(u16::from_le_bytes([raw[start + 2], raw[start + 3]])),
                f16_bits_to_f32(u16::from_le_bytes([raw[start + 4], raw[start + 5]])),
            ];
            for (total, sample) in sum.iter_mut().zip(samples) {
                *total += sample;
            }
            count += 1.0;
        }
    }
    if count == 0.0 {
        [0.0; 3]
    } else {
        [sum[0] / count, sum[1] / count, sum[2] / count]
    }
}

/// The region pixels a mosaic samples, plus a stamp that changes whenever
/// those pixels do. The block cache keys on the stamp so a new region can
/// never inherit the previous frame's colours.
#[derive(Clone, Copy)]
pub(crate) struct MosaicSource<'a> {
    pub image: MosaicImage<'a>,
    pub stamp: u64,
    /// Shape/clip coordinates are logical; this converts them to source pixels.
    /// Full-resolution captures use their layout scale, while a downscaled
    /// preview uses `tile.width * layout_scale / snapshot.width`.
    pub pixels_per_logical_unit: f32,
    pub origin: [f32; 2],
    /// Legacy full-resolution constructors inherit the paint scale. Explicit
    /// preview constructors provide their own ratio and set this to false.
    use_layout_scale: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum MosaicImage<'a> {
    Memory(&'a RgbaImage),
    Source(&'a ImageSource),
}

impl<'a> MosaicSource<'a> {
    pub fn memory(image: &'a RgbaImage, stamp: u64) -> Self {
        Self {
            image: MosaicImage::Memory(image),
            stamp,
            pixels_per_logical_unit: 1.0,
            origin: [0.0, 0.0],
            use_layout_scale: true,
        }
    }

    pub fn source(image: &'a ImageSource, stamp: u64) -> Self {
        Self {
            image: MosaicImage::Source(image),
            stamp,
            pixels_per_logical_unit: 1.0,
            origin: [0.0, 0.0],
            use_layout_scale: true,
        }
    }

    /// A source whose logical-to-pixel ratio differs from the paint layout
    /// scale. For a preview tile pass
    /// `tile.width * layout_scale / snapshot.width`; geometry stays logical.
    pub fn source_at_with_ratio(
        image: &'a RgbaImage,
        stamp: u64,
        origin: [f32; 2],
        pixels_per_logical_unit: f32,
    ) -> Self {
        Self {
            image: MosaicImage::Memory(image),
            stamp,
            pixels_per_logical_unit: if pixels_per_logical_unit.is_finite()
                && pixels_per_logical_unit > 0.0
            {
                pixels_per_logical_unit
            } else {
                1.0
            },
            origin,
            use_layout_scale: false,
        }
    }

    fn for_paint(mut self, layout_scale: f32) -> Self {
        if self.use_layout_scale {
            self.pixels_per_logical_unit = if layout_scale.is_finite() && layout_scale > 0.0 {
                layout_scale
            } else {
                1.0
            };
            self.use_layout_scale = false;
        }
        self
    }
}

/// One block of a mosaic and the colour sampled for it.
#[derive(Clone, Copy)]
struct MosaicBlock {
    /// Local to the selection, like the shape it belongs to.
    at: [f32; 2],
    size: [f32; 2],
    color: [u8; 4],
}

/// What a set of block colours was derived from. The clip determines which
/// blocks are retained, while the *original* mosaic AABB determines their grid
/// phase. Two shapes can have the same clipped rectangle but different phases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MosaicKey {
    index: usize,
    geometry: [i64; 4],
    clip: [i64; 4],
    block: i64,
    scale: i64,
    pixels_per_logical_unit: i64,
    source_origin: [i64; 2],
    stamp: u64,
}

impl MosaicKey {
    fn new(
        index: usize,
        from: [f32; 2],
        to: [f32; 2],
        block: f32,
        scale: f32,
        clip: [f32; 4],
        source: MosaicSource<'_>,
    ) -> Self {
        let (x, y, w, h) = aabb(from, to);
        let quantise = |value: f32| (f64::from(value) * 1000.0).round() as i64;
        Self {
            index,
            geometry: [quantise(x), quantise(y), quantise(w), quantise(h)],
            clip: [
                quantise(clip[0]),
                quantise(clip[1]),
                quantise(clip[2]),
                quantise(clip[3]),
            ],
            block: quantise(block),
            scale: quantise(scale),
            pixels_per_logical_unit: quantise(source.pixels_per_logical_unit),
            source_origin: [quantise(source.origin[0]), quantise(source.origin[1])],
            stamp: source.stamp,
        }
    }
}

/// Block colours kept between painted frames. Averaging every block of a large
/// mosaic reads the whole region once per frame, and the canvas repaints on
/// every pointer move while the mosaic is dragged; the colours only change
/// when its rectangle, its block size or the source pixels do.
pub(crate) struct MosaicCache {
    entries: Vec<(MosaicKey, Arc<[MosaicBlock]>)>,
    max_bytes: usize,
    max_blocks: usize,
}

impl Default for MosaicCache {
    fn default() -> Self {
        Self::with_limits(Self::MAX_BYTES, Self::MAX_BLOCKS)
    }
}

impl MosaicCache {
    /// Enough for the mosaic being dragged plus its neighbours.
    const KEEP: usize = 4;
    /// A four-entry limit alone is not a memory bound: a single entry can hold
    /// hundreds of thousands of blocks. Keep both a byte and a block budget.
    const MAX_BYTES: usize = 4 * 1024 * 1024;
    const MAX_BLOCKS: usize = 16_384;

    fn with_limits(max_bytes: usize, max_blocks: usize) -> Self {
        Self {
            entries: Vec::new(),
            max_bytes,
            max_blocks,
        }
    }

    fn retained_bytes(&self) -> usize {
        self.entries
            .iter()
            .map(|(_, blocks)| blocks.len() * std::mem::size_of::<MosaicBlock>())
            .sum()
    }

    fn retained_blocks(&self) -> usize {
        self.entries.iter().map(|(_, blocks)| blocks.len()).sum()
    }

    fn blocks(
        &mut self,
        key: MosaicKey,
        compute: impl FnOnce() -> Vec<MosaicBlock>,
    ) -> Arc<[MosaicBlock]> {
        if let Some(ix) = self.entries.iter().position(|(hit, _)| *hit == key) {
            // Refresh the hit so the least recently painted one is evicted.
            let entry = self.entries.remove(ix);
            let blocks = Arc::clone(&entry.1);
            self.entries.push(entry);
            return blocks;
        }

        let blocks: Arc<[MosaicBlock]> = Arc::from(compute());
        let bytes = blocks.len() * std::mem::size_of::<MosaicBlock>();
        if bytes > self.max_bytes || blocks.len() > self.max_blocks {
            // Paint this frame, but never retain an entry that alone exceeds
            // the cache budget. Arc lets an uncached result use the same API.
            return blocks;
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= Self::KEEP
                || self.retained_bytes() + bytes > self.max_bytes
                || self.retained_blocks() + blocks.len() > self.max_blocks)
        {
            self.entries.remove(0);
        }
        self.entries.push((key, Arc::clone(&blocks)));
        blocks
    }

    /// Nothing on screen needs the source pixels any more, so the sampled
    /// colours can go too: a large mosaic holds a few megabytes of them.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
}

pub(crate) fn shift_shapes(shapes: &[Shape], dx: f32, dy: f32) -> Vec<Shape> {
    shapes
        .iter()
        .cloned()
        .map(|mut shape| {
            shape.shift(dx, dy);
            shape
        })
        .collect()
}

pub(crate) fn paint_layer(
    layer: &Layer,
    origin: Point<Pixels>,
    scale: f32,
    source: Option<MosaicSource<'_>>,
    mosaics: &mut MosaicCache,
    window: &mut Window,
    cx: &mut App,
) {
    paint_layer_zoomed(layer, origin, scale, 1.0, source, mosaics, window, cx);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_layer_zoomed(
    layer: &Layer,
    origin: Point<Pixels>,
    scale: f32,
    zoom: f32,
    source: Option<MosaicSource<'_>>,
    mosaics: &mut MosaicCache,
    window: &mut Window,
    cx: &mut App,
) {
    paint_layer_zoomed_clipped(
        layer,
        origin,
        scale,
        zoom,
        [
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::INFINITY,
        ],
        source,
        mosaics,
        window,
        cx,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_layer_zoomed_clipped(
    layer: &Layer,
    origin: Point<Pixels>,
    scale: f32,
    zoom: f32,
    clip: [f32; 4],
    source: Option<MosaicSource<'_>>,
    mosaics: &mut MosaicCache,
    window: &mut Window,
    cx: &mut App,
) {
    let zoom = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };
    let z = |p: [f32; 2]| [p[0] * zoom, p[1] * zoom];
    // Full-resolution sources predate the explicit preview ratio and inherit
    // the capture's layout scale. Downscaled tile sources already carry the
    // correct `tile.width * layout_scale / snapshot.width` ratio.
    let source = source.map(|source| source.for_paint(scale));
    let typing = layer.is_typing();
    // Only the draft can be last, and only a draft ever gets a caret; skip
    // counting the shapes when nothing is being typed.
    let last = if typing {
        layer.visible().count().saturating_sub(1)
    } else {
        usize::MAX
    };
    for (ix, shape) in layer.visible().enumerate() {
        if !shape.intersects(clip) {
            continue;
        }
        match shape {
            Shape::Rect { from, to, style } => {
                if let Some(bounds) = gpui_aabb(origin, z(*from), z(*to)) {
                    stroke_gpui_rect(window, bounds, px(style.size * zoom), rgb(style.color));
                }
            }
            Shape::Arrow { from, to, style } => {
                let mut scaled = *style;
                scaled.size *= zoom;
                paint_gpui_arrow(window, origin, z(*from), z(*to), scaled);
            }
            Shape::Line { from, to, style } => paint_gpui_pen(
                window,
                origin,
                &[*from, *to],
                zoom,
                px(style.size * zoom),
                rgb(style.color),
            ),
            Shape::Pen { points, style } => paint_gpui_pen(
                window,
                origin,
                points,
                zoom,
                px(style.size * zoom),
                rgb(style.color),
            ),
            Shape::Highlight { points, style } => paint_gpui_pen(
                window,
                origin,
                points,
                zoom,
                px(style.size * zoom),
                rgba_gpui(style.color, HIGHLIGHT_ALPHA),
            ),
            Shape::Mosaic { from, to, style } => {
                if let Some(source) = source {
                    let (x, y, w, h) = aabb(*from, *to);
                    let left = x.max(clip[0]);
                    let top = y.max(clip[1]);
                    let right = (x + w).min(clip[2]);
                    let bottom = (y + h).min(clip[3]);
                    if right <= left || bottom <= top {
                        continue;
                    }
                    let clip_band = quantize_mosaic_clip(clip);
                    let key = MosaicKey::new(ix, *from, *to, style.size, scale, clip_band, source);
                    let blocks = mosaics.blocks(key, || {
                        mosaic_blocks(*from, *to, style.size, source, clip_band)
                    });
                    paint_gpui_mosaic_zoomed(window, origin, &blocks, zoom);
                }
            }
            Shape::Text { at, text, style } => {
                let mut scaled = *style;
                scaled.size *= zoom;
                paint_gpui_text(
                    window,
                    cx,
                    origin,
                    z(*at),
                    text,
                    typing && ix == last,
                    !layer.draw_only,
                    scaled,
                );
            }
            Shape::Step { at, number, style } => {
                let mut scaled = *style;
                scaled.size *= zoom;
                paint_gpui_step(window, cx, origin, z(*at), *number, scaled);
            }
        }
    }
    // The picked annotation gets a live-only outline; `bake` never sees it.
    // Shapes that already show their own bounds skip it to avoid a second
    // rectangle on top of the drawing.
    let picked = layer.shows_pick();
    if picked
        && let Some(shape) = layer
            .selected
            .and_then(|ix| layer.shapes.get(ix))
            .filter(|shape| shape.shows_bounds_outline() && shape.intersects(clip))
    {
        let (x, y, w, h) = shape.bounds();
        let outline = Bounds::new(
            point(origin.x + px(x * zoom), origin.y + px(y * zoom)),
            size(px(w * zoom), px(h * zoom)),
        );
        stroke_gpui_box(window, outline, rgb(0x3B82F6), px(1.));
    }
    // Grab points for the second-pass edit; live only, like the outline. Only
    // a picked shape has any, so this doubles as the pick check.
    let handles = layer.selected_handles();
    if !handles.is_empty() {
        for (_, at) in handles {
            if at[0] < clip[0] || at[0] > clip[2] || at[1] < clip[1] || at[1] > clip[3] {
                continue;
            }
            let center = point(origin.x + px(at[0] * zoom), origin.y + px(at[1] * zoom));
            let box_ = Bounds::new(
                point(
                    center.x - px(HANDLE_SIZE / 2.0),
                    center.y - px(HANDLE_SIZE / 2.0),
                ),
                size(px(HANDLE_SIZE), px(HANDLE_SIZE)),
            );
            window.paint_quad(fill(box_, rgb(0xFFFFFF)));
            stroke_gpui_box(window, box_, rgb(0x3B82F6), px(1.));
        }
    }
}

/// Live-only rectangle outline, shared by the picked-shape highlight and the
/// text editing frame. Neither is part of the baked screenshot.
fn stroke_gpui_box(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    color: gpui_kit::Rgba,
    width: Pixels,
) {
    let mut path = PathBuilder::stroke(width);
    path.move_to(bounds.origin);
    path.line_to(point(bounds.origin.x + bounds.size.width, bounds.origin.y));
    path.line_to(point(
        bounds.origin.x + bounds.size.width,
        bounds.origin.y + bounds.size.height,
    ));
    path.line_to(point(bounds.origin.x, bounds.origin.y + bounds.size.height));
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// Editing frame around the in-progress text. Its width comes from the shaped
/// line, so CJK glyphs, emoji and an empty draft all fit; the extra room on
/// the right leaves space for the caret.
fn text_edit_box(pos: Point<Pixels>, text_width: Pixels, font_size: Pixels) -> Bounds<Pixels> {
    let pad = px(4.);
    let width = px(text_width.as_f32().max(6.0)) + pad * 2. + px(2.);
    let height = font_size * 1.25 + pad * 2.;
    Bounds::new(point(pos.x - pad, pos.y - pad), size(width, height))
}

fn paint_gpui_arrow(
    window: &mut Window,
    origin: Point<Pixels>,
    from: [f32; 2],
    to: [f32; 2],
    style: Style,
) {
    let start = gpui_pt(origin, from);
    let end = gpui_pt(origin, to);
    let Some((shaft, head)) = arrow_geometry(from, to, arrow_head(style.size)) else {
        return;
    };
    let color = rgb(style.color);
    let mut line = PathBuilder::stroke(px(style.size));
    line.move_to(start);
    line.line_to(gpui_pt(origin, shaft));
    if let Ok(path) = line.build() {
        window.paint_path(path, color);
    }
    let mut fill_head = PathBuilder::fill();
    fill_head.move_to(end);
    fill_head.line_to(gpui_pt(origin, head[0]));
    fill_head.line_to(gpui_pt(origin, head[1]));
    fill_head.close();
    if let Ok(path) = fill_head.build() {
        window.paint_path(path, color);
    }
}

fn quantize_mosaic_clip(clip: [f32; 4]) -> [f32; 4] {
    const BAND: f32 = 256.0;
    let top = if clip[1].is_finite() {
        (clip[1] / BAND).floor() * BAND
    } else {
        clip[1]
    };
    let bottom = if clip[3].is_finite() {
        (clip[3] / BAND).ceil() * BAND
    } else {
        clip[3]
    };
    [clip[0], top, clip[2], bottom]
}

fn paint_gpui_pen(
    window: &mut Window,
    origin: Point<Pixels>,
    points: &[[f32; 2]],
    zoom: f32,
    stroke: Pixels,
    color: gpui_kit::Rgba,
) {
    let scaled = |pt: [f32; 2]| [pt[0] * zoom, pt[1] * zoom];
    match points {
        [] => {}
        [only] => {
            let r = stroke / 2.;
            let center = gpui_pt(origin, scaled(*only));
            window.paint_quad(
                fill(
                    Bounds::new(point(center.x - r, center.y - r), size(r * 2., r * 2.)),
                    color,
                )
                .corner_radii(r),
            );
        }
        points => {
            let mut builder = PathBuilder::stroke(stroke);
            builder.move_to(gpui_pt(origin, scaled(points[0])));
            for point in &points[1..] {
                builder.line_to(gpui_pt(origin, scaled(*point)));
            }
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        }
    }
}

/// Sample every block of a mosaic, in painting order. Split from the painting
/// so the result can be cached: the sums touch the whole region, the quads do
/// not, and only the first has to run again when nothing moved.
///
/// Blocks that sample to the same colour and touch are emitted as one wider
/// block: flat areas of a screenshot are the common case, and a mosaic at block
/// size 4 over a large region is tens of thousands of quads to paint on every
/// pointer move otherwise. The painted pixels are identical either way.
fn mosaic_blocks(
    from: [f32; 2],
    to: [f32; 2],
    block_size: f32,
    source: MosaicSource<'_>,
    clip: [f32; 4],
) -> Vec<MosaicBlock> {
    const DISK_CHUNK_BYTES: usize = 4 * 1024 * 1024;
    let pixels_per_logical_unit = source.pixels_per_logical_unit;
    let source_height = match source.image {
        MosaicImage::Memory(image) => image.height(),
        MosaicImage::Source(image) => image.height(),
    };
    let clip = [
        clip[0] - source.origin[0],
        clip[1] - source.origin[1],
        clip[2] - source.origin[0],
        clip[3] - source.origin[1],
    ];
    let from = [from[0] - source.origin[0], from[1] - source.origin[1]];
    let to = [to[0] - source.origin[0], to[1] - source.origin[1]];
    let (x, y, w, h) = aabb(from, to);
    if w < MIN_SPAN || h < MIN_SPAN {
        return Vec::new();
    }
    let block = block_size.max(2.0);
    let mut blocks: Vec<MosaicBlock> = Vec::new();
    let vis_py_end = ((y + h).min(clip[3]) * pixels_per_logical_unit).round() as i32;
    let vis_py_end = vis_py_end.clamp(0, source_height as i32);
    let mut disk_chunk: Option<(i32, i32, RgbaImage)> = None;
    let mut row = y;
    while row < y + h {
        let bh = block.min(y + h - row);
        if row + bh <= clip[1] || row >= clip[3] {
            row += bh;
            continue;
        }
        let py_start =
            ((row * pixels_per_logical_unit).round() as i32).clamp(0, source_height as i32);
        let py_end =
            (((row + bh) * pixels_per_logical_unit).round() as i32).clamp(0, source_height as i32);
        if py_end <= py_start {
            row += bh;
            continue;
        }
        let (image, chunk_base_y) = match source.image {
            MosaicImage::Memory(image) => (image, 0),
            MosaicImage::Source(image) => {
                let need_load = !disk_chunk
                    .as_ref()
                    .is_some_and(|(s, e, _)| py_start >= *s && py_end <= *e);
                if need_load {
                    let row_bytes = (image.width() as usize * 4).max(1);
                    let max_rows = (DISK_CHUNK_BYTES / row_bytes).max(1) as i32;
                    let chunk_end = (py_start + max_rows).min(vis_py_end).max(py_end);
                    match image.read_rows(py_start as u32, (chunk_end - py_start) as u32) {
                        Ok(loaded) => {
                            disk_chunk = Some((py_start, chunk_end, loaded));
                        }
                        Err(error) => {
                            log::warn!("mosaic preview read failed: {error:#}");
                            row += bh;
                            continue;
                        }
                    }
                }
                let (chunk_start, _, loaded) = disk_chunk.as_ref().expect("disk chunk loaded");
                (loaded, *chunk_start)
            }
        };
        let mut col = x;
        while col < x + w {
            let bw = block.min(x + w - col);
            if col + bw <= clip[0] || col >= clip[2] {
                col += bw;
                continue;
            }
            let px0 = (col * pixels_per_logical_unit).round() as i32;
            let py0 = (row * pixels_per_logical_unit).round() as i32;
            let px1 = ((col + bw) * pixels_per_logical_unit).round() as i32;
            let py1 = ((row + bh) * pixels_per_logical_unit).round() as i32;
            let color = average_rgba(image, px0, py0 - chunk_base_y, px1, py1 - chunk_base_y);
            let joined = match blocks.last_mut() {
                Some(last)
                    if last.color == color
                        && last.at[1] == row
                        && last.size[1] == bh
                        && (last.at[0] + last.size[0] - col).abs() < 0.01 =>
                {
                    last.size[0] += bw;
                    true
                }
                _ => false,
            };
            if !joined {
                blocks.push(MosaicBlock {
                    at: [col, row],
                    size: [bw, bh],
                    color,
                });
            }
            col += bw;
        }
        row += bh;
    }
    for block in &mut blocks {
        block.at[0] += source.origin[0];
        block.at[1] += source.origin[1];
    }
    blocks
}

fn paint_gpui_mosaic_zoomed(
    window: &mut Window,
    origin: Point<Pixels>,
    blocks: &[MosaicBlock],
    zoom: f32,
) {
    for block in blocks {
        let bounds = Bounds::new(
            point(
                origin.x + px(block.at[0] * zoom),
                origin.y + px(block.at[1] * zoom),
            ),
            size(px(block.size[0] * zoom), px(block.size[1] * zoom)),
        );
        window.paint_quad(fill(
            bounds,
            gpui_kit::Rgba {
                r: block.color[0] as f32 / 255.0,
                g: block.color[1] as f32 / 255.0,
                b: block.color[2] as f32 / 255.0,
                a: 1.0,
            },
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_gpui_text(
    window: &mut Window,
    cx: &mut App,
    origin: Point<Pixels>,
    at: [f32; 2],
    text: &str,
    caret: bool,
    frame: bool,
    style: Style,
) {
    let pos = gpui_pt(origin, at);
    let font_size = px(style.size);
    let color = rgb(style.color);
    let shown = if text.is_empty() {
        if caret { " " } else { return }
    } else {
        text
    };
    let run = TextRun {
        len: shown.len(),
        font: font(".SystemUIFont"),
        color: color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window.text_system().shape_line(
        SharedString::from(shown.to_string()),
        font_size,
        &[run],
        None,
    );
    // The frame is drawn under the glyphs and only while this draft is being
    // edited; it is never part of the exported image. Presenter layers skip it
    // because their canvas is broadcast.
    if caret && frame {
        stroke_gpui_box(
            window,
            text_edit_box(pos, line.width(), font_size),
            rgb(0x3B82F6),
            px(1.),
        );
    }
    let _ = line.paint(pos, font_size * 1.25, TextAlign::Left, None, window, cx);
    if caret {
        let caret_x = pos.x
            + if text.is_empty() {
                px(0.)
            } else {
                line.width()
            };
        window.paint_quad(fill(
            Bounds::new(point(caret_x, pos.y), size(px(1.5), font_size * 1.2)),
            color,
        ));
    }
}

fn paint_gpui_step(
    window: &mut Window,
    cx: &mut App,
    origin: Point<Pixels>,
    at: [f32; 2],
    number: u32,
    style: Style,
) {
    let r = px(style.size);
    let color = rgb(style.color);
    let center = gpui_pt(origin, at);
    let bounds = Bounds::new(point(center.x - r, center.y - r), size(r * 2., r * 2.));
    window.paint_quad(fill(bounds, color).corner_radii(r));
    let label = number.to_string();
    let run = TextRun {
        len: label.len(),
        font: font(".SystemUIFont").bold(),
        color: rgb(0xFFFFFF).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let font_size = px((style.size * 0.9).max(8.0));
    let line = window
        .text_system()
        .shape_line(label.into(), font_size, &[run], None);
    let line_height = line.ascent + line.descent;
    let cap_height = line
        .runs
        .first()
        .map(|run| window.text_system().cap_height(run.font_id, font_size))
        .filter(|height| *height > px(0.))
        .unwrap_or(font_size * 0.72);
    let text_origin = point(
        center.x - line.width() / 2.,
        center.y + cap_height / 2. - line.ascent,
    );
    let _ = line.paint(text_origin, line_height, TextAlign::Left, None, window, cx);
}

fn stroke_gpui_rect(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    stroke: Pixels,
    color: gpui_kit::Rgba,
) {
    let mut builder = PathBuilder::stroke(stroke);
    builder.move_to(bounds.origin);
    builder.line_to(point(bounds.origin.x + bounds.size.width, bounds.origin.y));
    builder.line_to(point(
        bounds.origin.x + bounds.size.width,
        bounds.origin.y + bounds.size.height,
    ));
    builder.line_to(point(bounds.origin.x, bounds.origin.y + bounds.size.height));
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn gpui_pt(origin: Point<Pixels>, p: [f32; 2]) -> Point<Pixels> {
    point(origin.x + px(p[0]), origin.y + px(p[1]))
}

fn gpui_aabb(origin: Point<Pixels>, from: [f32; 2], to: [f32; 2]) -> Option<Bounds<Pixels>> {
    let (x, y, w, h) = aabb(from, to);
    if w < 0.5 || h < 0.5 {
        return None;
    }
    Some(Bounds::new(
        point(origin.x + px(x), origin.y + px(y)),
        size(px(w), px(h)),
    ))
}

fn stroke_style(scale: f32, width: f32) -> Stroke {
    Stroke {
        width: (width * scale).max(1.0),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    }
}

fn paint_color(color: u32) -> SkiaPaint<'static> {
    paint_color_alpha(color, 1.0)
}

fn paint_color_alpha(color: u32, alpha: f32) -> SkiaPaint<'static> {
    let [r, g, b, _] = rgba(color);
    let mut paint = SkiaPaint::default();
    paint.set_color_rgba8(r, g, b, (alpha.clamp(0.0, 1.0) * 255.0).round() as u8);
    paint.anti_alias = true;
    paint
}

/// A GPUI colour with the annotation RGB and the given opacity.
fn rgba_gpui(color: u32, alpha: f32) -> gpui_kit::Rgba {
    let mut rgba = rgb(color);
    rgba.a = alpha;
    rgba
}

fn rgba(color: u32) -> [u8; 4] {
    [(color >> 16) as u8, (color >> 8) as u8, color as u8, 255]
}

fn arrow_head(width: f32) -> f32 {
    ARROW_HEAD_BASE + width.max(0.0) * ARROW_HEAD_PER_WIDTH
}

fn stroke_rect(pixmap: &mut Pixmap, from: [f32; 2], to: [f32; 2], scale: f32, style: Style) {
    let (x, y, w, h) = scaled_aabb(from, to, scale);
    let Some(rect) =
        tiny_skia::Rect::from_xywh(x as f32, y as f32, w.max(1) as f32, h.max(1) as f32)
    else {
        return;
    };
    let mut path = SkiaPath::new();
    path.push_rect(rect);
    let Some(path) = path.finish() else {
        return;
    };
    pixmap.stroke_path(
        &path,
        &paint_color(style.color),
        &stroke_style(scale, style.size),
        Transform::identity(),
        None,
    );
}

fn stroke_arrow(pixmap: &mut Pixmap, from: [f32; 2], to: [f32; 2], scale: f32, style: Style) {
    let Some((shaft, head)) = arrow_geometry(from, to, arrow_head(style.size)) else {
        return;
    };
    let mut line = SkiaPath::new();
    line.move_to(from[0] * scale, from[1] * scale);
    line.line_to(shaft[0] * scale, shaft[1] * scale);
    if let Some(path) = line.finish() {
        pixmap.stroke_path(
            &path,
            &paint_color(style.color),
            &stroke_style(scale, style.size),
            Transform::identity(),
            None,
        );
    }
    let mut tri = SkiaPath::new();
    tri.move_to(to[0] * scale, to[1] * scale);
    tri.line_to(head[0][0] * scale, head[0][1] * scale);
    tri.line_to(head[1][0] * scale, head[1][1] * scale);
    tri.close();
    if let Some(path) = tri.finish() {
        pixmap.fill_path(
            &path,
            &paint_color(style.color),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn stroke_pen(pixmap: &mut Pixmap, points: &[[f32; 2]], scale: f32, style: Style) {
    stroke_pen_alpha(pixmap, points, scale, style, 1.0);
}

/// One path per stroke, so a translucent stroke that crosses itself is not
/// darker where it overlaps.
fn stroke_pen_alpha(
    pixmap: &mut Pixmap,
    points: &[[f32; 2]],
    scale: f32,
    style: Style,
    alpha: f32,
) {
    match points {
        [] => {}
        [only] => {
            let r = (style.size * scale / 2.0).max(1.0);
            if let Some(path) = SkiaPath::from_circle(only[0] * scale, only[1] * scale, r) {
                pixmap.fill_path(
                    &path,
                    &paint_color_alpha(style.color, alpha),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        }
        points => {
            let mut path = SkiaPath::new();
            path.move_to(points[0][0] * scale, points[0][1] * scale);
            for p in &points[1..] {
                path.line_to(p[0] * scale, p[1] * scale);
            }
            if let Some(path) = path.finish() {
                pixmap.stroke_path(
                    &path,
                    &paint_color_alpha(style.color, alpha),
                    &stroke_style(scale, style.size),
                    Transform::identity(),
                    None,
                );
            }
        }
    }
}

fn draw_step(pixmap: &mut Pixmap, at: [f32; 2], number: u32, scale: f32, radius: f32, color: u32) {
    let cx = at[0] * scale;
    let cy = at[1] * scale;
    let r = (radius * scale).max(6.0);
    if let Some(path) = SkiaPath::from_circle(cx, cy, r) {
        pixmap.fill_path(
            &path,
            &paint_color(color),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    let label = number.to_string();
    let label_size = (radius * 0.9 * scale).max(8.0);
    draw_label(pixmap, cx, cy, &label, label_size, WHITE, true);
}

fn draw_text(
    pixmap: &mut Pixmap,
    at: [f32; 2],
    text: &str,
    scale: f32,
    font_size: f32,
    color: [u8; 4],
) {
    if text.is_empty() {
        return;
    }
    let size = (font_size * scale).max(8.0);
    draw_label(
        pixmap,
        at[0] * scale,
        at[1] * scale + size * 0.8,
        text,
        size,
        color,
        false,
    );
}

fn draw_label(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    text: &str,
    size: f32,
    color: [u8; 4],
    center: bool,
) {
    if let Some(font) = annotation_font() {
        stamp_fontdue(pixmap, font, [x, y], text, size, color, center);
        return;
    }
    if text.chars().all(|c| c.is_ascii_digit()) {
        stamp_digits(pixmap, x, y, text, size, color, center);
    }
}

fn stamp_fontdue(
    pixmap: &mut Pixmap,
    font: &fontdue::Font,
    at: [f32; 2],
    text: &str,
    size: f32,
    color: [u8; 4],
    center: bool,
) {
    if !center {
        let mut x = at[0];
        let baseline = at[1];
        for ch in text.chars() {
            let (metrics, bitmap) = font.rasterize(ch, size);
            let gx = x + metrics.xmin as f32;
            let gy = baseline - metrics.height as f32 - metrics.ymin as f32;
            stamp_coverage(
                pixmap,
                gx.round() as i32,
                gy.round() as i32,
                metrics.width as u32,
                metrics.height as u32,
                &bitmap,
                color,
            );
            x += metrics.advance_width;
        }
        return;
    }

    let mut glyphs = Vec::new();
    let mut pen_x = 0.0_f32;
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for ch in text.chars() {
        let (metrics, bitmap) = font.rasterize(ch, size);
        if metrics.width > 0 && metrics.height > 0 {
            let gx_min = pen_x + metrics.xmin as f32;
            let gx_max = gx_min + metrics.width as f32;
            let gy_min = -(metrics.height as f32 + metrics.ymin as f32);
            let gy_max = -(metrics.ymin as f32);
            min_x = min_x.min(gx_min);
            max_x = max_x.max(gx_max);
            min_y = min_y.min(gy_min);
            max_y = max_y.max(gy_max);
        }
        glyphs.push((metrics, bitmap, pen_x));
        pen_x += metrics.advance_width;
    }
    if glyphs.is_empty() || !min_x.is_finite() {
        return;
    }
    let x_offset = at[0] - (min_x + max_x) / 2.0;
    let baseline = at[1] - (min_y + max_y) / 2.0;
    for (metrics, bitmap, glyph_x) in glyphs {
        let gx = x_offset + glyph_x + metrics.xmin as f32;
        let gy = baseline - metrics.height as f32 - metrics.ymin as f32;
        stamp_coverage(
            pixmap,
            gx.round() as i32,
            gy.round() as i32,
            metrics.width as u32,
            metrics.height as u32,
            &bitmap,
            color,
        );
    }
}

fn stamp_digits(
    pixmap: &mut Pixmap,
    mut x: f32,
    y: f32,
    text: &str,
    size: f32,
    color: [u8; 4],
    center: bool,
) {
    let cell = (size / 7.0).round().max(1.0) as i32;
    let digits: Vec<u8> = text
        .bytes()
        .filter_map(|b| b.is_ascii_digit().then_some(b - b'0'))
        .collect();
    if digits.is_empty() {
        return;
    }
    if center {
        x -= ((digits.len() as i32 * 6 - 1) * cell) as f32 / 2.0;
        let top = y - (7 * cell) as f32 / 2.0;
        stamp_digit_row(
            pixmap,
            x.round() as i32,
            top.round() as i32,
            &digits,
            cell,
            color,
        );
        return;
    }
    stamp_digit_row(
        pixmap,
        x.round() as i32,
        y.round() as i32,
        &digits,
        cell,
        color,
    );
}

fn stamp_digit_row(pixmap: &mut Pixmap, x: i32, y: i32, digits: &[u8], cell: i32, color: [u8; 4]) {
    for (i, digit) in digits.iter().enumerate() {
        let ox = x + i as i32 * 6 * cell;
        let glyph = DIGITS[*digit as usize];
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if bits & (1 << (4 - col)) == 0 {
                    continue;
                }
                for dy in 0..cell {
                    for dx in 0..cell {
                        put_opaque(
                            pixmap,
                            ox + col * cell + dx,
                            y + row as i32 * cell + dy,
                            color,
                        );
                    }
                }
            }
        }
    }
}

fn stamp_coverage(
    pixmap: &mut Pixmap,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    coverage: &[u8],
    color: [u8; 4],
) {
    let pw = pixmap.width();
    let ph = pixmap.height() as i32;
    let stride = pw;
    let data = pixmap.data_mut();
    for row in 0..height as i32 {
        for col in 0..width as i32 {
            let cover = coverage[(row as u32 * width + col as u32) as usize];
            if cover == 0 {
                continue;
            }
            let dest_x = x + col;
            let dest_y = y + row;
            if dest_x < 0 || dest_y < 0 || dest_x >= pw as i32 || dest_y >= ph {
                continue;
            }
            let i = ((dest_y as u32 * stride + dest_x as u32) * 4) as usize;
            blend_over(&mut data[i..i + 4], color, cover);
        }
    }
}

fn put_opaque(pixmap: &mut Pixmap, x: i32, y: i32, color: [u8; 4]) {
    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;
    if x < 0 || y < 0 || x >= w || y >= h {
        return;
    }
    let i = ((y as u32 * pixmap.width() + x as u32) * 4) as usize;
    pixmap.data_mut()[i..i + 4].copy_from_slice(&color);
}

fn blend_over(dest: &mut [u8], src: [u8; 4], cover: u8) {
    let a = src[3] as u16 * cover as u16 / 255;
    if a == 0 {
        return;
    }
    let ia = 255 - a;
    dest[0] = ((src[0] as u16 * a + dest[0] as u16 * ia) / 255) as u8;
    dest[1] = ((src[1] as u16 * a + dest[1] as u16 * ia) / 255) as u8;
    dest[2] = ((src[2] as u16 * a + dest[2] as u16 * ia) / 255) as u8;
    dest[3] = (a + dest[3] as u16 * ia / 255) as u8;
}

fn pixelate(data: &mut [u8], width: u32, height: u32, region: (i32, i32, u32, u32), block: u32) {
    for (rows, cols) in mosaic_cells(width, height, region, block) {
        let color = average_buf(data, width, cols.start, rows.start, cols.end, rows.end);
        for py in rows {
            for px in cols.clone() {
                let i = ((py as u32 * width + px as u32) * 4) as usize;
                data[i..i + 4].copy_from_slice(&color);
            }
        }
    }
}

/// The blocks of a mosaic `region`, clipped to a `width` x `height` image.
/// The grid starts at the region's origin, also when the origin is outside
/// the image, so a strip or a crop of the image gets the same blocks.
fn mosaic_cells(
    width: u32,
    height: u32,
    region: (i32, i32, u32, u32),
    block: u32,
) -> impl Iterator<Item = (Range<i32>, Range<i32>)> {
    let (x, y, w, h) = region;
    let block = block.max(2) as i32;
    let spans = move |origin: i32, len: u32, limit: u32| {
        let low = origin.max(0);
        let high = origin.saturating_add_unsigned(len).min(limit as i32);
        let skew = ((i64::from(low) - i64::from(origin)) % i64::from(block)) as i32;
        (low - skew..high)
            .step_by(block as usize)
            .map(move |cell| cell.max(low)..cell.saturating_add(block).min(high))
    };
    spans(y, h, height)
        .flat_map(move |rows| spans(x, w, width).map(move |cols| (rows.clone(), cols)))
}

fn average_buf(data: &[u8], width: u32, x0: i32, y0: i32, x1: i32, y1: i32) -> [u8; 4] {
    let mut sum = [0u64; 4];
    let mut n = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = ((y as u32 * width + x as u32) * 4) as usize;
            sum[0] += data[i] as u64;
            sum[1] += data[i + 1] as u64;
            sum[2] += data[i + 2] as u64;
            sum[3] += data[i + 3] as u64;
            n += 1;
        }
    }
    if n == 0 {
        return [0, 0, 0, 255];
    }
    [
        (sum[0] / n) as u8,
        (sum[1] / n) as u8,
        (sum[2] / n) as u8,
        (sum[3] / n) as u8,
    ]
}

fn average_rgba(image: &RgbaImage, x0: i32, y0: i32, x1: i32, y1: i32) -> [u8; 4] {
    let w = image.width() as i32;
    let h = image.height() as i32;
    let x0 = x0.clamp(0, w);
    let y0 = y0.clamp(0, h);
    let x1 = x1.clamp(x0, w);
    let y1 = y1.clamp(y0, h);
    let mut sum = [0u64; 4];
    let mut n = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let p = image.get_pixel(x as u32, y as u32).0;
            sum[0] += p[0] as u64;
            sum[1] += p[1] as u64;
            sum[2] += p[2] as u64;
            sum[3] += p[3] as u64;
            n += 1;
        }
    }
    if n == 0 {
        return [0, 0, 0, 255];
    }
    [
        (sum[0] / n) as u8,
        (sum[1] / n) as u8,
        (sum[2] / n) as u8,
        (sum[3] / n) as u8,
    ]
}

fn pixmap_from_rgba(image: &RgbaImage) -> Option<Pixmap> {
    let size = IntSize::from_wh(image.width(), image.height())?;
    let mut data = image.as_raw().clone();
    for px in data.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a != 255 {
            px[0] = ((px[0] as u16 * a as u16) / 255) as u8;
            px[1] = ((px[1] as u16 * a as u16) / 255) as u8;
            px[2] = ((px[2] as u16 * a as u16) / 255) as u8;
        }
    }
    Pixmap::from_vec(data, size)
}

fn rgba_from_pixmap(pixmap: Pixmap) -> Option<RgbaImage> {
    let width = pixmap.width();
    let height = pixmap.height();
    let mut data = pixmap.take();
    for px in data.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a > 0 && a < 255 {
            px[0] = ((px[0] as u16 * 255 + a as u16 / 2) / a as u16) as u8;
            px[1] = ((px[1] as u16 * 255 + a as u16 / 2) / a as u16) as u8;
            px[2] = ((px[2] as u16 * 255 + a as u16 / 2) / a as u16) as u8;
        }
    }
    RgbaImage::from_raw(width, height, data)
}

fn annotation_font() -> Option<&'static fontdue::Font> {
    static FONT: OnceLock<Option<fontdue::Font>> = OnceLock::new();
    FONT.get_or_init(load_font).as_ref()
}

fn load_font() -> Option<fontdue::Font> {
    const CANDIDATES: &[&str] = &[
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        r"C:\Windows\Fonts\arialuni.ttf",
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\arial.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    ];
    for path in CANDIDATES {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        if let Ok(font) = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()) {
            return Some(font);
        }
    }
    None
}

fn arrow_geometry(from: [f32; 2], to: [f32; 2], head: f32) -> Option<([f32; 2], [[f32; 2]; 2])> {
    let dx = to[0] - from[0];
    let dy = to[1] - from[1];
    let len = length(from, to);
    if len < MIN_SPAN {
        return None;
    }
    // A head longer than the drag would push the shaft past its start and turn
    // the arrow inside out. Shrink short arrows while keeping the proportions.
    let head = head.min(len * 0.8);
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;
    let back = [to[0] - ux * head, to[1] - uy * head];
    let shaft = [to[0] - ux * (head * 0.55), to[1] - uy * (head * 0.55)];
    let wing = head * 0.45;
    Some((
        shaft,
        [
            [back[0] + px * wing, back[1] + py * wing],
            [back[0] - px * wing, back[1] - py * wing],
        ],
    ))
}

fn aabb(from: [f32; 2], to: [f32; 2]) -> (f32, f32, f32, f32) {
    let x = from[0].min(to[0]);
    let y = from[1].min(to[1]);
    (x, y, (from[0] - to[0]).abs(), (from[1] - to[1]).abs())
}

fn scaled_aabb(from: [f32; 2], to: [f32; 2], scale: f32) -> (i32, i32, u32, u32) {
    let (x, y, w, h) = aabb(from, to);
    (
        (x * scale).round() as i32,
        (y * scale).round() as i32,
        (w * scale).round().max(1.0) as u32,
        (h * scale).round().max(1.0) as u32,
    )
}

fn span(from: [f32; 2], to: [f32; 2]) -> (f32, f32) {
    ((from[0] - to[0]).abs(), (from[1] - to[1]).abs())
}

/// Clamp a drag delta so a shape of size `extent` keeps its whole body inside
/// `[0, limit]`. A shape wider than the region is pinned to the near edge
/// instead of collapsing the clamp range.
fn clamp_shift(delta: f32, start: f32, max_start: f32) -> f32 {
    let low = -start;
    let high = max_start - start;
    if high >= low {
        delta.clamp(low, high)
    } else {
        low
    }
}

/// Rewrite `slot` as `original` moved by `(dx, dy)`. The result comes from the
/// original every time, so a drag cannot drift, but a freehand stroke rebuilds
/// its point list in the slot's own buffer: copying the whole stroke on every
/// pointer move was the last allocation left in the drag path.
fn rebuild_shifted(slot: &mut Shape, original: &Shape, dx: f32, dy: f32) {
    if let (
        Shape::Pen {
            points: dst,
            style: dst_style,
        },
        Shape::Pen {
            points: src,
            style: src_style,
        },
    ) = (&mut *slot, original)
    {
        *dst_style = *src_style;
        dst.clear();
        dst.extend(src.iter().map(|p| [p[0] + dx, p[1] + dy]));
        return;
    }
    *slot = original.clone();
    slot.shift(dx, dy);
}

fn length(from: [f32; 2], to: [f32; 2]) -> f32 {
    let dx = from[0] - to[0];
    let dy = from[1] - to[1];
    dx.hypot(dy)
}

fn point_to_segment(x: f32, y: f32, from: [f32; 2], to: [f32; 2]) -> f32 {
    let dx = to[0] - from[0];
    let dy = to[1] - from[1];
    let squared = dx * dx + dy * dy;
    if squared < f32::EPSILON {
        return length(from, [x, y]);
    }
    let t = (((x - from[0]) * dx + (y - from[1]) * dy) / squared).clamp(0.0, 1.0);
    length([from[0] + t * dx, from[1] + t * dy], [x, y])
}

/// Winding-order agnostic: the point is inside when all three edge cross
/// products share a sign (zero counts as inside, so the edges are pickable).
fn point_in_triangle(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let cross = |u: [f32; 2], v: [f32; 2], w: [f32; 2]| {
        (v[0] - u[0]) * (w[1] - u[1]) - (v[1] - u[1]) * (w[0] - u[0])
    };
    let sides = [cross(a, b, p), cross(b, c, p), cross(c, a, p)];
    sides.iter().all(|d| *d >= 0.0) || sides.iter().all(|d| *d <= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn solid(width: u32, height: u32, color: [u8; 4]) -> RgbaImage {
        RgbaImage::from_pixel(width, height, Rgba(color))
    }

    fn hdr_sample(width: u32, height: u32, values: &[[f32; 3]]) -> HdrImage {
        let mut raw = Vec::with_capacity(values.len() * 6);
        for value in values {
            for channel in value {
                raw.extend_from_slice(&f32_to_f16_bits(*channel).to_le_bytes());
            }
        }
        HdrImage::new(width, height, raw, 203.0)
    }

    #[test]
    fn hdr_mosaic_averages_linear_samples() {
        let image = hdr_sample(
            2,
            2,
            &[
                [1.0, 2.0, 3.0],
                [3.0, 4.0, 5.0],
                [3.0, 4.0, 5.0],
                [5.0, 6.0, 7.0],
            ],
        );
        let image = bake_hdr(
            image,
            &[Shape::Mosaic {
                from: [0.0, 0.0],
                to: [2.0, 2.0],
                style: Style {
                    color: 0,
                    size: 2.0,
                },
            }],
            1.0,
        )
        .unwrap();
        for pixel in image.as_bytes().as_chunks::<6>().0 {
            for channel in 0..3 {
                let bits = u16::from_le_bytes([pixel[channel * 2], pixel[channel * 2 + 1]]);
                assert_eq!(f16_bits_to_f32(bits), 3.0 + channel as f32);
            }
        }
    }

    #[test]
    fn hdr_step_leaves_uncovered_samples_untouched() {
        let image = hdr_sample(16, 16, &vec![[0.0; 3]; 16 * 16]);
        let before = image.as_bytes().to_vec();
        let image = bake_hdr(
            image,
            &[Shape::Step {
                at: [8.0, 8.0],
                number: 1,
                style: Style {
                    color: 0xEF4444,
                    size: 3.0,
                },
            }],
            1.0,
        )
        .unwrap();
        assert_ne!(image.as_bytes(), before);
        assert_eq!(&image.as_bytes()[..6], &before[..6]);
    }

    #[test]
    fn bake_uses_per_shape_style() {
        let bg = [10, 20, 30, 255];
        let blue = 0x3B82F6;
        let mut image = solid(48, 48, bg);
        bake(
            &mut image,
            &[Shape::Rect {
                from: [12.0, 12.0],
                to: [36.0, 36.0],
                style: Style {
                    color: blue,
                    size: 6.0,
                },
            }],
            1.0,
        );
        let stroke = image.get_pixel(12, 24).0;
        assert_eq!(&stroke[..3], &rgba(blue)[..3]);
        assert_eq!(image.get_pixel(24, 24).0, bg, "rect interior stays clear");
    }

    #[test]
    fn wider_stroke_covers_more_pixels() {
        fn stroke_pixels(width: f32) -> usize {
            let mut image = solid(48, 48, [0, 0, 0, 255]);
            bake(
                &mut image,
                &[Shape::Rect {
                    from: [12.0, 12.0],
                    to: [36.0, 36.0],
                    style: Style {
                        color: Style::default().color,
                        size: width,
                    },
                }],
                1.0,
            );
            image.pixels().filter(|p| p.0 != [0, 0, 0, 255]).count()
        }
        assert!(stroke_pixels(8.0) > stroke_pixels(2.0));
    }

    #[test]
    fn mosaic_blocks_are_sampled_once_per_geometry() {
        // Two 8 px colour fields, so a block never straddles the seam.
        let mut image = RgbaImage::new(64, 64);
        for (x, _, pixel) in image.enumerate_pixels_mut() {
            *pixel = Rgba(if x < 32 {
                [0, 0, 0, 255]
            } else {
                [255, 0, 0, 255]
            });
        }
        let source = MosaicSource::memory(&image, 1);
        let clip = [
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::INFINITY,
        ];
        let blocks = mosaic_blocks([0.0, 0.0], [64.0, 64.0], 8.0, source, clip);
        // Each row is two flat fields, so its four blocks per field merge into
        // one wide quad: 8 rows paint as 16 blocks instead of 64.
        assert_eq!(blocks.len(), 16, "flat neighbours are one block");
        assert!(
            blocks.iter().all(|block| block.size == [32.0, 8.0]),
            "a merged block spans exactly the field it sampled"
        );
        let covered: f32 = blocks
            .iter()
            .map(|block| block.size[0] * block.size[1])
            .sum();
        assert!(
            (covered - 64.0 * 64.0).abs() < 0.01,
            "the same area is painted"
        );
        assert!(
            blocks
                .iter()
                .all(|block| block.color == [0, 0, 0, 255] || block.color == [255, 0, 0, 255]),
            "each block takes the average of its own pixels"
        );

        let mut cache = MosaicCache::default();
        let mut sampled = 0;
        let key = MosaicKey::new(0, [0.0, 0.0], [64.0, 64.0], 8.0, 1.0, clip, source);
        let first = cache
            .blocks(key, || {
                sampled += 1;
                mosaic_blocks([0.0, 0.0], [64.0, 64.0], 8.0, source, clip)
            })
            .len();
        // The next frame asks for the same geometry: no pixel reads at all.
        let second = cache
            .blocks(key, || {
                sampled += 1;
                mosaic_blocks([0.0, 0.0], [64.0, 64.0], 8.0, source, clip)
            })
            .len();
        assert_eq!(first, second);
        assert_eq!(sampled, 1, "the painted frames must reuse the samples");

        // New source pixels must resample even though the rectangle is the same.
        cache.blocks(
            MosaicKey::new(
                0,
                [0.0, 0.0],
                [64.0, 64.0],
                8.0,
                1.0,
                clip,
                MosaicSource::memory(&image, 2),
            ),
            || {
                sampled += 1;
                Vec::new()
            },
        );
        assert_eq!(sampled, 2);

        // A mosaic too small to draw paints nothing rather than one block.
        assert!(mosaic_blocks([0.0, 0.0], [1.0, 1.0], 8.0, source, clip).is_empty());
    }

    #[test]
    fn mosaic_blocks_merge_only_equal_neighbours() {
        // Every 8 px block is flat but its own colour, so nothing may merge and
        // the grid stays exactly as the geometry asks for.
        let mut image = RgbaImage::new(64, 64);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            *pixel = Rgba([((x / 8) * 32) as u8, ((y / 8) * 32) as u8, 0, 255]);
        }
        let source = MosaicSource::memory(&image, 1);
        let clip = [
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::INFINITY,
        ];
        let blocks = mosaic_blocks([0.0, 0.0], [64.0, 64.0], 8.0, source, clip);
        assert_eq!(blocks.len(), 64, "distinct colours never merge");
        assert!(blocks.iter().all(|block| block.size == [8.0, 8.0]));
    }

    #[test]
    fn mosaic_cache_keeps_a_bounded_number_of_entries() {
        let mut cache = MosaicCache::default();
        for index in 0..MosaicCache::KEEP + 3 {
            cache.blocks(
                MosaicKey::new(
                    index,
                    [0.0, 0.0],
                    [16.0, 16.0],
                    8.0,
                    1.0,
                    [
                        f32::NEG_INFINITY,
                        f32::NEG_INFINITY,
                        f32::INFINITY,
                        f32::INFINITY,
                    ],
                    MosaicSource::memory(&RgbaImage::new(1, 1), 1),
                ),
                Vec::new,
            );
        }
        assert_eq!(cache.entries.len(), MosaicCache::KEEP);
    }

    #[test]
    fn mosaic_preview_uses_tile_ratio_not_retina_layout_scale() {
        // A 1280×960 snapshot at scale 2 is previewed by a 320×240 tile, so
        // one logical unit is 0.5 preview pixels (not 2). Logical x 200..600
        // must therefore sample preview x 100..300.
        let image = RgbaImage::from_fn(320, 240, |x, _| {
            if (100..300).contains(&x) {
                Rgba([40, 80, 120, 255])
            } else {
                Rgba([240, 240, 240, 255])
            }
        });
        let ratio = 320.0_f32 * 2.0 / 1280.0_f32;
        assert_eq!(ratio, 0.5);
        assert_eq!(
            MosaicSource::memory(&image, 1)
                .for_paint(2.0)
                .pixels_per_logical_unit,
            2.0,
            "full-resolution sources still inherit the Retina layout scale"
        );
        let source = MosaicSource::source_at_with_ratio(&image, 1, [0.0, 0.0], ratio);
        assert_eq!(source.for_paint(2.0).pixels_per_logical_unit, ratio);
        let clip = [200.0, 40.0, 600.0, 200.0];
        let blocks = mosaic_blocks([200.0, 40.0], [600.0, 200.0], 20.0, source, clip);

        assert_eq!(blocks.len(), 8, "one merged block per logical row");
        for (row, block) in blocks.iter().enumerate() {
            assert_eq!(block.at, [200.0, 40.0 + row as f32 * 20.0]);
            assert_eq!(block.size, [400.0, 20.0]);
            assert_eq!(block.color, [40, 80, 120, 255]);
        }
    }

    #[test]
    fn mosaic_preview_keeps_nonzero_logical_y_origin() {
        // This tile starts at logical y 480 of the snapshot. Its first 40
        // preview pixels represent logical y 480..560 at the 0.5 tile ratio.
        let image = RgbaImage::from_fn(320, 240, |_, y| {
            if y < 40 {
                Rgba([10, 20, 30, 255])
            } else {
                Rgba([200, 200, 200, 255])
            }
        });
        let source = MosaicSource::source_at_with_ratio(&image, 1, [0.0, 480.0], 0.5);
        let blocks = mosaic_blocks(
            [0.0, 480.0],
            [320.0, 560.0],
            20.0,
            source,
            [0.0, 480.0, 320.0, 560.0],
        );

        assert_eq!(blocks.len(), 4);
        for (row, block) in blocks.iter().enumerate() {
            assert_eq!(block.at, [0.0, 480.0 + row as f32 * 20.0]);
            assert_eq!(block.size, [320.0, 20.0]);
            assert_eq!(block.color, [10, 20, 30, 255]);
        }
    }

    #[test]
    fn mosaic_cache_key_includes_original_grid_phase_and_clip() {
        let image = RgbaImage::from_fn(16, 16, |x, _| Rgba([(x / 4) as u8 * 20, 0, 0, 255]));
        let source = MosaicSource::memory(&image, 1);
        let clip = [4.0, 4.0, 12.0, 12.0];
        let first_from = [0.0, 0.0];
        let first_to = [12.0, 12.0];
        let second_from = [2.0, 2.0];
        let second_to = [14.0, 14.0];
        let first_key = MosaicKey::new(0, first_from, first_to, 4.0, 1.0, clip, source);
        let second_key = MosaicKey::new(0, second_from, second_to, 4.0, 1.0, clip, source);
        assert_ne!(first_key, second_key, "the clipped rectangle is identical");

        let mut cache = MosaicCache::default();
        let mut sampled = 0;
        let first = cache.blocks(first_key, || {
            sampled += 1;
            mosaic_blocks(first_from, first_to, 4.0, source, clip)
        });
        let second = cache.blocks(second_key, || {
            sampled += 1;
            mosaic_blocks(second_from, second_to, 4.0, source, clip)
        });
        assert_eq!(sampled, 2, "different grid phases must not reuse colours");
        assert_ne!(first[1].color, second[1].color);
    }

    #[test]
    fn mosaic_cache_evicts_lru_entries_to_fit_byte_budget() {
        let block = MosaicBlock {
            at: [0.0, 0.0],
            size: [2.0, 2.0],
            color: [0, 0, 0, 255],
        };
        let block_bytes = std::mem::size_of::<MosaicBlock>();
        let image = solid(1, 1, [0, 0, 0, 255]);
        let source = MosaicSource::memory(&image, 1);
        let key = |index| {
            MosaicKey::new(
                index,
                [0.0, 0.0],
                [8.0, 8.0],
                2.0,
                1.0,
                [0.0, 0.0, 8.0, 8.0],
                source,
            )
        };
        let mut cache = MosaicCache::with_limits(block_bytes * 2, usize::MAX);
        let mut sampled = 0;
        cache.blocks(key(0), || {
            sampled += 1;
            vec![block]
        });
        cache.blocks(key(1), || {
            sampled += 1;
            vec![block]
        });
        cache.blocks(key(0), || {
            sampled += 1;
            vec![block]
        });
        cache.blocks(key(2), || {
            sampled += 1;
            vec![block]
        });

        assert_eq!(sampled, 3, "the refreshed entry must still be cached");
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.entries[0].0.index, 0);
        assert_eq!(cache.entries[1].0.index, 2);
        assert_eq!(cache.retained_bytes(), block_bytes * 2);
    }

    #[test]
    fn mosaic_cache_retains_only_visible_clip_blocks() {
        let image = RgbaImage::from_fn(64, 64, |x, y| {
            Rgba([(x / 2) as u8 * 8, (y / 2) as u8 * 8, 0, 255])
        });
        let source = MosaicSource::memory(&image, 1);
        let clip = [0.0, 0.0, 20.0, 20.0];
        let key = MosaicKey::new(0, [0.0, 0.0], [64.0, 64.0], 2.0, 1.0, clip, source);
        // The full mosaic has 1024 distinct blocks; only the visible 100 may
        // consume the cache budget.
        let mut cache = MosaicCache::with_limits(usize::MAX, 100);
        let blocks = cache.blocks(key, || {
            mosaic_blocks([0.0, 0.0], [64.0, 64.0], 2.0, source, clip)
        });

        assert_eq!(blocks.len(), 100);
        assert_eq!(cache.entries.len(), 1);
        assert!(blocks.iter().all(|block| {
            block.at[0] >= clip[0]
                && block.at[1] >= clip[1]
                && block.at[0] + block.size[0] <= clip[2]
                && block.at[1] + block.size[1] <= clip[3]
        }));
    }

    #[test]
    fn mosaic_cache_does_not_retain_oversized_entries() {
        let block = MosaicBlock {
            at: [0.0, 0.0],
            size: [2.0, 2.0],
            color: [0, 0, 0, 255],
        };
        let block_bytes = std::mem::size_of::<MosaicBlock>();
        let image = solid(1, 1, [0, 0, 0, 255]);
        let source = MosaicSource::memory(&image, 1);
        let key = MosaicKey::new(
            0,
            [0.0, 0.0],
            [8.0, 8.0],
            2.0,
            1.0,
            [0.0, 0.0, 8.0, 8.0],
            source,
        );

        for mut cache in [
            MosaicCache::with_limits(block_bytes * 2, usize::MAX),
            MosaicCache::with_limits(usize::MAX, 2),
        ] {
            let mut sampled = 0;
            for _ in 0..2 {
                let blocks = cache.blocks(key, || {
                    sampled += 1;
                    vec![block; 3]
                });
                assert_eq!(blocks.len(), 3, "the oversized frame is still painted");
                assert!(cache.entries.is_empty(), "oversized results are not cached");
            }
            assert_eq!(sampled, 2);
        }
    }

    #[test]
    fn bake_mosaic_is_block_average_not_a_blur() {
        // Two 12×12 color fields so the default mosaic block does not straddle them.
        let mut image = RgbaImage::new(24, 24);
        for y in 0..24 {
            for x in 0..24 {
                let v = if x < 12 { 0 } else { 255 };
                image.put_pixel(x, y, Rgba([v, 0, 0, 255]));
            }
        }
        bake(
            &mut image,
            &[Shape::Mosaic {
                from: [0.0, 0.0],
                to: [24.0, 24.0],
                style: Style::from_config(AnnotationTool::Mosaic.default_style()),
            }],
            1.0,
        );
        let a = image.get_pixel(0, 0).0;
        let b = image.get_pixel(11, 11).0;
        let c = image.get_pixel(12, 0).0;
        let d = image.get_pixel(23, 23).0;
        assert_eq!(a, b, "block interior must be uniform");
        assert_eq!(c, d, "block interior must be uniform");
        assert_ne!(a, c, "adjacent mosaic blocks keep distinct averages");
        assert_eq!(a, [0, 0, 0, 255]);
        assert_eq!(c, [255, 0, 0, 255]);
    }

    #[test]
    fn undo_removes_the_last_shape_and_clear_drops_the_history() {
        let mut layer = Layer::default();
        layer.pointer_down(1.0, 1.0);
        layer.pointer_move(12.0, 10.0);
        layer.pointer_up();
        assert_eq!(layer.committed().len(), 1);
        layer.undo();
        assert!(layer.committed().is_empty());
        layer.pointer_down(2.0, 2.0);
        layer.pointer_move(8.0, 9.0);
        layer.pointer_up();
        layer.clear();
        assert!(!layer.can_undo());
    }

    #[test]
    fn ime_composition_replaces_marked_text() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Text);
        layer.pointer_down(1.0, 1.0);
        layer.replace_and_mark_text(None, "ec");
        layer.replace_and_mark_text(None, "ecole");
        assert_eq!(layer.draft_text(), Some("ecole"));
        assert_eq!(layer.marked_text_range(), Some(0..5));
        // "é" is 2 bytes in UTF-8 but 1 UTF-16 unit, so offsets diverge.
        layer.replace_text(Some(0..5), "école");
        assert_eq!(layer.draft_text(), Some("école"));
        assert_eq!(layer.marked_text_range(), None);

        let (text, range) = layer.text_for_range(0..1).unwrap();
        assert_eq!(text, "é");
        assert_eq!(range, 0..1);

        layer.replace_text(None, "!");
        assert_eq!(layer.draft_text(), Some("école!"));
        layer.commit();
        assert_eq!(layer.committed().len(), 1);
        assert!(layer.draft_text().is_none());
    }

    fn rect(layer: &mut Layer, from: (f32, f32), to: (f32, f32)) {
        layer.pointer_down(from.0, from.1);
        layer.pointer_move(to.0, to.1);
        layer.pointer_up();
    }

    /// Every tool draws through the same `bake` match, and a silently skipped
    /// arm is invisible until someone exports a screenshot. Draw one shape of
    /// each toolbar tool on a noisy background, and require each shape to
    /// change the canvas when it is baked alone. A new tool fails here until
    /// the script draws it.
    #[test]
    fn every_tool_leaves_a_mark_in_the_export() {
        fn distinct(tools: impl Iterator<Item = Tool>) -> Vec<Tool> {
            let mut tools: Vec<Tool> = tools.collect();
            tools.sort_by_key(|tool| *tool as u8);
            tools.dedup();
            tools
        }
        let before = RgbaImage::from_fn(960, 640, |x, y| {
            let wave = ((x as f32 / 37.0).sin() * 26.0 + (y as f32 / 23.0).cos() * 18.0) as i32;
            let grain = ((x * 7 + y * 13) % 41) as i32 - 20;
            Rgba([
                (70 + wave + grain).clamp(0, 255) as u8,
                (120 + wave / 2 + grain).clamp(0, 255) as u8,
                (190 - wave + grain).clamp(0, 255) as u8,
                255,
            ])
        });
        let mut layer = Layer::default();

        layer.set_tool(Tool::Rect);
        layer.set_color(0xFF3B30);
        rect(&mut layer, (60.0, 70.0), (300.0, 200.0));

        layer.set_tool(Tool::Arrow);
        layer.set_color(0x34C759);
        rect(&mut layer, (520.0, 90.0), (860.0, 190.0));

        layer.set_tool(Tool::Line);
        layer.set_color(0xFFCC00);
        layer.set_size(6.0);
        rect(&mut layer, (520.0, 230.0), (860.0, 300.0));

        layer.set_tool(Tool::Pen);
        layer.set_color(0xAF52DE);
        layer.set_size(4.0);
        layer.pointer_down(60.0, 300.0);
        for step in 0..240 {
            let t = step as f32 / 10.0;
            layer.pointer_move(60.0 + step as f32 * 1.6, 380.0 + t.sin() * 40.0);
        }
        layer.pointer_up();

        layer.set_tool(Tool::Highlighter);
        layer.set_color(0xFACC15);
        layer.set_size(18.0);
        rect(&mut layer, (60.0, 440.0), (420.0, 440.0));

        layer.set_tool(Tool::Mosaic);
        layer.set_size(14.0);
        rect(&mut layer, (60.0, 480.0), (420.0, 600.0));

        layer.set_tool(Tool::Step);
        layer.set_color(0xFF9500);
        layer.set_size(18.0);
        layer.pointer_down(470.0, 470.0);
        layer.pointer_up();
        layer.pointer_down(540.0, 470.0);
        layer.pointer_up();

        layer.set_tool(Tool::Text);
        layer.set_color(0xFFFFFF);
        layer.set_size(28.0);
        layer.pointer_down(600.0, 500.0);
        layer.insert_text("SnapIt note 1");
        layer.commit();

        assert_eq!(layer.committed().len(), 9);
        for shape in layer.committed() {
            let mut image = before.clone();
            bake(&mut image, std::slice::from_ref(shape), 1.0);
            assert!(image != before, "{:?} left no mark", shape.tool());
        }
        let toolbar_tools =
            Tool::for_surface(Surface::Image).chain(Tool::for_surface(Surface::Live));
        assert_eq!(
            distinct(layer.committed().iter().map(Shape::tool)),
            distinct(toolbar_tools.filter(|tool| !tool.is_ephemeral())),
            "the script must draw every tool of the toolbars"
        );
    }

    fn highlight(points: &[[f32; 2]], size: f32) -> Shape {
        Shape::Highlight {
            points: points.to_vec(),
            style: Style {
                color: 0xFFFFFF,
                size,
            },
        }
    }

    #[test]
    fn highlighter_bakes_translucent() {
        let mut image = solid(40, 20, [0, 0, 0, 255]);
        // Crosses itself: the overlap must not get darker than the rest.
        let shape = highlight(&[[2.0, 10.0], [38.0, 10.0], [20.0, 2.0], [20.0, 18.0]], 6.0);
        bake(&mut image, &[shape], 1.0);
        let expected = (HIGHLIGHT_ALPHA * 255.0).round() as i32;
        for (x, y) in [(8, 10), (20, 10), (20, 15)] {
            let value = i32::from(image.get_pixel(x, y).0[0]);
            assert!(
                (value - expected).abs() <= 2,
                "({x}, {y}) is {value}, expected about {expected}"
            );
        }
        assert_eq!(image.get_pixel(2, 2).0, [0, 0, 0, 255]);
    }

    #[test]
    fn hdr_highlighter_is_lighter_than_a_pen_stroke() {
        let black = || hdr_sample(16, 16, &vec![[0.0; 3]; 16 * 16]);
        let points = [[0.0, 8.0], [16.0, 8.0]];
        let marked = bake_hdr(black(), &[highlight(&points, 6.0)], 1.0).unwrap();
        let pen = bake_hdr(
            black(),
            &[Shape::Pen {
                points: points.to_vec(),
                style: Style {
                    color: 0xFFFFFF,
                    size: 6.0,
                },
            }],
            1.0,
        )
        .unwrap();
        // Red channel of the centre pixel; three f16 samples per pixel, and a
        // positive f16 orders like its bits.
        let sample = |image: &HdrImage| {
            let ix = (8 * 16 + 8) * 6;
            u16::from_le_bytes([image.as_bytes()[ix], image.as_bytes()[ix + 1]])
        };
        assert!(sample(&marked) > 0, "the highlight is visible");
        assert!(sample(&marked) < sample(&pen), "and translucent");
    }

    #[test]
    fn laser_tool_never_creates_shapes_or_history() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Laser);
        rect(&mut layer, (10.0, 10.0), (60.0, 60.0));
        assert!(layer.committed().is_empty());
        assert!(!layer.can_undo());
        assert_eq!(layer.revision(), 0);
    }

    #[test]
    fn draw_only_layer_keeps_the_last_shape_picked_but_never_shows_it() {
        let mut layer = Layer::draw_only(AnnotationConfig::default());
        rect(&mut layer, (4.0, 4.0), (20.0, 20.0));
        assert_eq!(layer.selected(), Some(0), "the rectangle stays picked");
        assert!(!layer.shows_pick());
        assert!(layer.selected_handles().is_empty());
        layer.set_tool(Tool::Step);
        layer.pointer_down(40.0, 40.0);
        layer.pointer_up();
        assert_eq!(layer.selected(), Some(1), "the step is picked");
        layer.set_tool(Tool::Text);
        layer.pointer_down(60.0, 60.0);
        layer.insert_text("hi");
        layer.commit();
        assert_eq!(layer.committed().len(), 3);
        assert_eq!(layer.selected(), Some(2), "the text is picked");
        assert!(!layer.shows_pick());
        assert!(layer.selected_handles().is_empty());
    }

    #[test]
    fn style_edits_resize_the_text_being_typed() {
        let mut layer = Layer::new(AnnotationConfig::default());
        layer.set_tool(Tool::Text);
        layer.pointer_down(10.0, 10.0);
        layer.insert_text("hi");
        assert!(layer.has_styled_shape());
        layer.set_size(40.0);
        layer.set_color(0x0012_3456);
        assert_eq!(layer.style().size, 40.0, "the toolbar shows the draft");
        assert_eq!(layer.draft_style().map(|style| style.size), Some(40.0));
        layer.commit();
        assert_eq!(layer.committed()[0].style().size, 40.0);
        assert_eq!(layer.committed()[0].style().color, 0x0012_3456);
        assert_eq!(layer.config().text.size, 40);

        // Re-editing a text while the pen is armed uses the text's own range.
        layer.set_tool(Tool::Pen);
        assert!(layer.begin_text_edit(12.0, 12.0));
        assert_eq!(layer.active_tool(), Tool::Text);
        layer.set_size(60.0);
        layer.commit();
        assert_eq!(layer.committed()[0].style().size, 60.0);
    }

    #[test]
    fn restyling_the_picked_shape_sets_the_next_shapes_style_too() {
        let mut layer = Layer::new(AnnotationConfig::default());
        rect(&mut layer, (4.0, 4.0), (40.0, 40.0));
        layer.set_size(9.0);
        layer.set_color(0x0012_3456);
        assert_eq!(layer.committed()[0].style().size, 9.0);
        let next = layer.config().get(Tool::Rect.key());
        assert_eq!((next.size, next.color), (9, 0x0012_3456));
        // An older shape of another tool picked while the pen is armed sets
        // the default of its own tool.
        layer.set_tool(Tool::Pen);
        let pen = layer.config().get(Tool::Pen.key());
        assert!(layer.select_at(4.0, 20.0));
        layer.set_size(3.0);
        assert_eq!(layer.config().get(Tool::Rect.key()).size, 3);
        assert_eq!(layer.config().get(Tool::Pen.key()), pen);
    }

    #[test]
    fn draw_only_restyle_of_the_last_stroke_is_one_undo_step() {
        let mut layer = Layer::draw_only(AnnotationConfig::default());
        layer.set_tool(Tool::Pen);
        layer.pointer_down(0.0, 0.0);
        layer.pointer_move(30.0, 30.0);
        layer.pointer_up();
        let drawn = layer.style();
        let revision = layer.revision();
        // A slider drag: every tick restyles the stroke, then the host sets
        // the same size as the default.
        for size in [5.0, 6.0, 7.0] {
            layer.set_size(size);
            let mut defaults = layer.config().clone();
            let mut style = defaults.get(Tool::Pen.key());
            style.size = size as u32;
            defaults.set(Tool::Pen.key(), style);
            layer.set_defaults(defaults);
        }
        layer.set_color(0x00FF_0000);
        assert_eq!(layer.style().size, 7.0);
        assert_eq!(layer.style().color, 0x00FF_0000);
        assert_eq!(layer.revision(), revision + 1, "one undo step for the run");
        layer.undo();
        assert_eq!(layer.committed()[0].style(), drawn);
        assert_eq!(layer.committed().len(), 1);
        assert_eq!(layer.selected(), None);
    }

    #[test]
    fn step_floor_continues_numbering() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Step);
        layer.set_step_floor(4);
        layer.pointer_down(10.0, 10.0);
        layer.pointer_up();
        assert_eq!(layer.max_step(), 5);
        // A floor below the layer's own steps changes nothing.
        layer.set_step_floor(1);
        layer.pointer_down(30.0, 10.0);
        layer.pointer_up();
        assert_eq!(layer.max_step(), 6);
    }

    #[test]
    fn revision_changes_only_on_history_push() {
        let mut layer = Layer::default();
        let start = layer.revision();
        layer.pointer_down(4.0, 4.0);
        layer.pointer_move(5.0, 5.0);
        assert_eq!(layer.revision(), start, "a draft is not an edit yet");
        layer.pointer_up();
        assert_eq!(layer.revision(), start, "too small to keep");
        rect(&mut layer, (4.0, 4.0), (40.0, 40.0));
        let drawn = layer.revision();
        assert_ne!(drawn, start);
        // Clicking the shape without moving it adds no step.
        let _ = layer.begin_edit(4.0, 20.0);
        layer.end_edit();
        assert_eq!(layer.revision(), drawn);
    }

    #[test]
    fn clear_undoable_can_be_undone() {
        let mut layer = Layer::default();
        rect(&mut layer, (4.0, 4.0), (40.0, 40.0));
        rect(&mut layer, (50.0, 50.0), (90.0, 90.0));
        assert!(layer.clear_undoable());
        assert!(layer.committed().is_empty());
        assert!(layer.can_undo());
        layer.undo();
        assert_eq!(layer.committed().len(), 2);
        let mut empty = Layer::default();
        assert!(!empty.clear_undoable(), "nothing to clear");
        assert!(!empty.can_undo());
    }

    #[test]
    fn tool_lists_fit_their_hosts() {
        let image: Vec<_> = Tool::for_surface(Surface::Image).collect();
        let live: Vec<_> = Tool::for_surface(Surface::Live).collect();
        assert_eq!(image.last(), Some(&Tool::Mosaic));
        assert_eq!(live.last(), Some(&Tool::Laser));
        assert!(!live.contains(&Tool::Mosaic));
        assert!(!image.contains(&Tool::Laser));
        assert_eq!(image[..image.len() - 1], live[..live.len() - 1]);
        for key in AnnotationTool::ALL {
            assert_eq!(Tool::ALL.iter().filter(|tool| tool.key() == key).count(), 1);
            assert!(image.iter().chain(&live).any(|tool| tool.key() == key));
        }
    }

    #[test]
    fn the_last_drawn_shape_stays_picked() {
        let mut layer = Layer::default();
        rect(&mut layer, (4.0, 4.0), (20.0, 20.0));
        assert_eq!(layer.selected(), Some(0));
        rect(&mut layer, (60.0, 60.0), (80.0, 80.0));
        assert_eq!(layer.selected(), Some(1));

        // The style controls now restyle the shape just drawn, and the next
        // rectangle gets the same size.
        layer.set_size(12.0);
        assert_eq!(layer.committed()[1].style().size, 12.0);
        assert_eq!(layer.committed()[0].style(), Style::default());
        assert_eq!(layer.config().rect.size, 12);

        // Starting the next shape drops the pick, so its own drag is clean.
        layer.pointer_down(200.0, 200.0);
        assert_eq!(layer.selected(), None);
    }

    #[test]
    fn a_stamp_and_finished_text_stay_picked_too() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Step);
        layer.pointer_down(30.0, 30.0);
        assert_eq!(layer.selected(), Some(0));

        let mut layer = Layer::default();
        layer.set_tool(Tool::Text);
        layer.pointer_down(20.0, 20.0);
        layer.insert_text("hi");
        layer.commit();
        assert_eq!(layer.selected(), Some(0));
        assert_eq!(layer.committed().len(), 1);
    }

    #[test]
    fn picking_is_independent_of_the_armed_tool() {
        let mut layer = Layer::default();
        rect(&mut layer, (4.0, 4.0), (40.0, 40.0));
        assert_eq!(layer.selected(), Some(0));
        // The rectangle tool is still armed, so the handles can be grabbed.
        assert_eq!(layer.tool(), Tool::Rect);
        assert!(layer.shows_pick());
        assert!(!layer.selected_handles().is_empty());

        assert!(layer.deselect());
        assert!(!layer.shows_pick());
        assert!(!layer.deselect());

        // With another tool armed, a pick still shows its handles.
        layer.set_tool(Tool::Pen);
        assert!(layer.select_at(4.0, 20.0));
        assert!(layer.shows_pick());
        assert!(!layer.selected_handles().is_empty());
        assert!(layer.deselect());

        // Empty canvas is reported without changing the pick.
        assert!(!layer.hits_at(300.0, 300.0));
        assert!(layer.hits_at(4.0, 20.0));
        assert_eq!(layer.selected(), None);
    }

    #[test]
    fn empty_canvas_press_drops_the_pick_and_starts_a_shape() {
        let mut layer = Layer::default();
        rect(&mut layer, (4.0, 4.0), (40.0, 40.0));
        assert_eq!(layer.selected(), Some(0));
        layer.pointer_down(200.0, 200.0);
        assert_eq!(layer.selected(), None);
        assert!(layer.is_dragging());
    }

    #[test]
    fn restyling_a_picked_shape_leaves_the_others_alone() {
        let mut layer = Layer::default();
        rect(&mut layer, (4.0, 4.0), (20.0, 20.0));
        rect(&mut layer, (60.0, 60.0), (80.0, 80.0));
        assert_eq!(layer.committed().len(), 2);

        assert!(layer.select_at(5.0, 5.0));
        assert_eq!(layer.selected(), Some(0));
        layer.set_color(0x3B82F6);
        layer.set_size(12.0);

        assert_eq!(layer.committed()[0].style().color, 0x3B82F6);
        assert_eq!(layer.committed()[0].style().size, 12.0);
        assert_eq!(layer.committed()[1].style(), Style::default());
        // The restyle is the style of the next rectangle too.
        assert_eq!(
            (layer.config().rect.color, layer.config().rect.size),
            (0x3B82F6, 12)
        );

        assert!(layer.delete_selected());
        assert_eq!(layer.committed().len(), 1);
        assert_eq!(layer.selected(), None);
    }

    #[test]
    fn a_restyle_is_one_undo_step() {
        let mut layer = Layer::default();
        rect(&mut layer, (4.0, 4.0), (20.0, 20.0));
        let original = layer.committed()[0].style();
        assert_eq!(layer.selected(), Some(0));

        // A slider drag arrives as one change per tick, then a palette click.
        for size in 5..=18 {
            layer.set_size(size as f32);
        }
        layer.set_color(0x3B82F6);
        assert_eq!(layer.committed()[0].style().size, 18.0);
        assert_eq!(layer.committed()[0].style().color, 0x3B82F6);

        layer.undo();
        assert_eq!(layer.committed().len(), 1, "the shape must survive undo");
        assert_eq!(layer.committed()[0].style(), original);
    }

    #[test]
    fn a_new_gesture_starts_a_new_style_step() {
        let mut layer = Layer::default();
        rect(&mut layer, (4.0, 4.0), (104.0, 104.0));
        let original = layer.committed()[0].style();

        layer.set_size(10.0);
        // Moving the shape ends the style run: the next restyle needs its own
        // snapshot, or undo would step back past the move as well.
        assert_eq!(layer.begin_edit(4.0, 40.0), EditStart::Shape);
        layer.drag_edit(14.0, 50.0, [400.0, 400.0]);
        assert!(layer.end_edit());

        layer.set_color(0x22C55E);
        assert_eq!(layer.committed()[0].style().color, 0x22C55E);

        layer.undo();
        assert_eq!(layer.committed()[0].style().color, original.color);
        assert_eq!(layer.committed()[0].style().size, 10.0);
    }

    #[test]
    fn a_press_drags_the_topmost_annotation() {
        let mut layer = Layer::default();
        rect(&mut layer, (4.0, 4.0), (204.0, 204.0));
        rect(&mut layer, (60.0, 60.0), (140.0, 140.0));
        // Pick the big one first, away from the small one on top of it.
        assert!(layer.select_at(4.0, 100.0));
        assert_eq!(layer.selected(), Some(0));
        assert_eq!(layer.begin_edit(60.0, 100.0), EditStart::Shape);
        assert_eq!(layer.selected(), Some(1), "the overlap drags the top shape");
    }

    #[test]
    fn deleting_during_a_drag_drops_the_drag() {
        let mut layer = Layer::default();
        rect(&mut layer, (4.0, 4.0), (104.0, 104.0));
        rect(&mut layer, (200.0, 200.0), (300.0, 300.0));
        assert_eq!(layer.begin_edit(4.0, 40.0), EditStart::Shape);
        layer.drag_edit(14.0, 50.0, [400.0, 400.0]);
        assert!(layer.delete_selected());
        assert!(!layer.is_editing());

        // The neighbour moved into the deleted slot; the stale drag must not
        // follow it there.
        let neighbour = layer.committed()[0].bounds();
        layer.drag_edit(80.0, 80.0, [400.0, 400.0]);
        assert_eq!(layer.committed()[0].bounds(), neighbour);
    }

    #[test]
    fn hit_test_picks_the_topmost_shape_and_clears_on_empty_space() {
        let mut layer = Layer::default();
        rect(&mut layer, (4.0, 4.0), (40.0, 40.0));
        rect(&mut layer, (10.0, 10.0), (24.0, 24.0));
        assert!(layer.select_at(12.0, 12.0));
        assert_eq!(layer.selected(), Some(1));
        assert!(!layer.select_at(300.0, 300.0));
        assert_eq!(layer.selected(), None);
    }

    #[test]
    fn arrow_head_grows_at_every_slider_step() {
        let (min, max) = AnnotationTool::Arrow.size_range();
        let mut previous = 0.0;
        for size in min..=max {
            let head = arrow_head(size as f32);
            assert!(head > previous, "size {size} must enlarge the arrow head");
            previous = head;
        }
        // The default still looks like the old 14px head.
        let default = AnnotationTool::Arrow.default_style().size as f32;
        assert!((arrow_head(default) - 14.0).abs() < 2.0);
    }

    #[test]
    fn baked_arrow_head_follows_the_size() {
        // Both renderers derive the head from `arrow_head(style.size)`; bake
        // proves the enlarged triangle really reaches the exported bitmap.
        fn pixel(size: f32) -> [u8; 4] {
            let mut image = solid(96, 56, [0, 0, 0, 255]);
            bake(
                &mut image,
                &[Shape::Arrow {
                    from: [4.0, 20.0],
                    to: [60.0, 20.0],
                    style: Style {
                        color: 0xFFFFFF,
                        size,
                    },
                }],
                1.0,
            );
            image.get_pixel(38, 28).0
        }
        let bg = [0, 0, 0, 255];
        assert_eq!(pixel(2.0), bg, "thin arrow head must not reach (38, 28)");
        assert_ne!(pixel(12.0), bg, "thick arrow head must reach (38, 28)");
    }

    #[test]
    fn short_arrow_never_turns_inside_out() {
        let (shaft, head) = arrow_geometry([0.0, 0.0], [10.0, 0.0], arrow_head(24.0)).unwrap();
        assert!(shaft[0] > 0.0 && shaft[0] < 10.0);
        assert!(head.iter().all(|p| (0.0..=10.0).contains(&p[0])));
    }

    #[test]
    fn arrow_head_wing_is_pickable() {
        let shape = Shape::Arrow {
            from: [4.0, 20.0],
            to: [80.0, 20.0],
            style: Style {
                color: 0xFFFFFF,
                size: 24.0,
            },
        };
        // Outside the shaft's hit slack, so only the triangle can pick it.
        assert!(shape.hits(36.0, 38.5));
        assert!(!shape.hits(36.0, 50.0));
    }

    #[test]
    fn size_changes_text_and_step_in_the_baked_bitmap() {
        fn painted_pixels(shape: impl Fn(Style) -> Shape, size: f32) -> usize {
            let mut image = solid(120, 40, [0, 0, 0, 255]);
            let style = Style {
                color: 0xFFFFFF,
                size,
            };
            bake(&mut image, &[shape(style)], 1.0);
            image.pixels().filter(|p| p.0 != [0, 0, 0, 255]).count()
        }
        let text = |style| Shape::Text {
            at: [2.0, 2.0],
            text: "8".into(),
            style,
        };
        let step = |style| Shape::Step {
            at: [60.0, 20.0],
            number: 8,
            style,
        };
        assert!(
            painted_pixels(text, 32.0) > painted_pixels(text, 12.0),
            "a larger font paints more of the text"
        );
        assert!(
            painted_pixels(step, 32.0) > painted_pixels(step, 12.0),
            "a larger radius paints more of the step"
        );
    }

    #[test]
    fn only_irregular_shapes_keep_the_selection_outline() {
        let style = Style {
            color: 0xFFFFFF,
            size: 4.0,
        };
        let outlined = |shape: Shape| shape.shows_bounds_outline();
        assert!(outlined(Shape::Pen {
            points: vec![[0.0, 0.0], [10.0, 10.0]],
            style,
        }));
        assert!(outlined(highlight(&[[0.0, 0.0], [10.0, 10.0]], 4.0)));
        assert!(outlined(Shape::Text {
            at: [0.0, 0.0],
            text: "hi".into(),
            style,
        }));
        // These show their own silhouette or their grab handles instead.
        assert!(!outlined(Shape::Rect {
            from: [0.0, 0.0],
            to: [40.0, 20.0],
            style,
        }));
        assert!(!outlined(Shape::Mosaic {
            from: [0.0, 0.0],
            to: [40.0, 20.0],
            style,
        }));
        assert!(!outlined(Shape::Arrow {
            from: [0.0, 0.0],
            to: [40.0, 0.0],
            style,
        }));
        assert!(!outlined(Shape::Line {
            from: [0.0, 0.0],
            to: [40.0, 0.0],
            style,
        }));
        assert!(!outlined(Shape::Step {
            at: [20.0, 20.0],
            number: 1,
            style,
        }));
    }

    #[test]
    fn text_edit_box_fits_the_line_and_the_font() {
        let pos = point(px(20.), px(30.));
        let empty = text_edit_box(pos, px(0.), px(16.));
        assert!(
            empty.size.width > px(8.),
            "empty draft still needs a visible box"
        );

        let filled = text_edit_box(pos, px(120.), px(16.));
        assert!(filled.size.width >= px(120.));
        assert!(filled.size.width > empty.size.width);
        assert!(filled.origin.x < pos.x && filled.origin.y < pos.y);
        // The caret at the end of the line stays inside the frame.
        assert!(pos.x + px(120.) < filled.origin.x + filled.size.width);

        let larger_font = text_edit_box(pos, px(120.), px(32.));
        assert!(larger_font.size.height > filled.size.height);
    }

    #[test]
    fn line_tool_bakes_a_straight_stroke() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Line);
        layer.pointer_down(4.0, 10.0);
        layer.pointer_move(40.0, 10.0);
        layer.pointer_up();
        assert_eq!(layer.committed().len(), 1);
        let line = &layer.committed()[0];
        assert_eq!(line.tool(), Tool::Line);
        assert_eq!(
            line.style().size,
            AnnotationTool::Line.default_style().size as f32
        );
        assert!(line.hits(20.0, 10.0));
        assert!(!line.hits(20.0, 20.0));

        let mut image = solid(48, 24, [0, 0, 0, 255]);
        bake(&mut image, layer.committed(), 1.0);
        assert_ne!(image.get_pixel(20, 10).0, [0, 0, 0, 255]);
        assert_eq!(image.get_pixel(20, 20).0, [0, 0, 0, 255]);
    }

    #[test]
    fn line_click_without_drag_is_discarded_and_lines_move_with_the_selection() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Line);
        layer.pointer_down(5.0, 5.0);
        layer.pointer_up();
        assert!(layer.committed().is_empty(), "a click must not leave a dot");

        layer.pointer_down(4.0, 10.0);
        layer.pointer_move(40.0, 10.0);
        layer.pointer_up();
        assert!(layer.select_at(20.0, 10.0));
        layer.set_size(9.0);
        assert_eq!(layer.committed()[0].style().size, 9.0);
        assert_eq!(layer.config().line.size, 9);

        layer.translate(3.0, 4.0);
        let Shape::Line { from, to, .. } = &layer.committed()[0] else {
            panic!("line tool must produce a Line shape");
        };
        assert_eq!(*from, [7.0, 14.0]);
        assert_eq!(*to, [43.0, 14.0]);
    }

    #[test]
    fn dragging_a_picked_line_moves_it_and_stays_inside_the_capture() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Line);
        layer.pointer_down(10.0, 10.0);
        layer.pointer_move(30.0, 10.0);
        layer.pointer_up();

        assert!(layer.select_at(20.0, 10.0));
        assert_eq!(layer.begin_edit(20.0, 10.0), EditStart::Shape);
        // 40 wide viewport, line is 20 wide and starts at 10: at most +10.
        layer.drag_edit(75.0, 18.0, [40.0, 40.0]);
        assert!(layer.end_edit());

        let Shape::Line { from, to, .. } = &layer.committed()[0] else {
            panic!("line tool must produce a Line shape");
        };
        assert_eq!(*from, [20.0, 18.0]);
        assert_eq!(*to, [40.0, 18.0]);
    }

    #[test]
    fn a_drag_pinned_at_the_edge_reports_no_move() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Pen);
        layer.pointer_down(30.0, 30.0);
        layer.pointer_move(60.0, 30.0);
        layer.pointer_up();

        assert_eq!(layer.begin_edit(45.0, 30.0), EditStart::Shape);
        assert!(layer.drag_edit(-40.0, -40.0, [100.0, 100.0]));
        // Past the corner the clamp yields the offset already applied, so the
        // canvas must not be repainted again for the same position.
        assert!(!layer.drag_edit(-80.0, -80.0, [100.0, 100.0]));
        let (x, y, _, _) = layer.committed()[0].extents();
        assert_eq!((x, y), (0.0, 0.0), "the stroke stops at the capture edge");
        assert!(layer.end_edit());
    }

    #[test]
    fn a_plain_click_on_the_pick_adds_no_history_step() {
        let mut layer = Layer::default();
        layer.pointer_down(10.0, 10.0);
        layer.pointer_move(60.0, 50.0);
        layer.pointer_up();
        let history = layer.history.len();

        layer.select_at(10.0, 10.0);
        assert_eq!(layer.begin_edit(45.0, 10.0), EditStart::Shape);
        assert!(!layer.end_edit());
        assert_eq!(layer.history.len(), history);
    }

    #[test]
    fn corner_handle_resizes_a_rect_around_the_opposite_corner() {
        let mut layer = Layer::default();
        layer.pointer_down(10.0, 10.0);
        layer.pointer_move(60.0, 50.0);
        layer.pointer_up();

        layer.select_at(10.0, 10.0);
        assert_eq!(layer.begin_edit(10.0, 10.0), EditStart::Handle);
        layer.drag_edit(20.0, 24.0, [100.0, 100.0]);
        assert!(layer.end_edit());

        let Shape::Rect { from, to, .. } = &layer.committed()[0] else {
            panic!("rect tool must produce a Rect shape");
        };
        assert_eq!(*from, [20.0, 24.0]);
        assert_eq!(*to, [60.0, 50.0], "the opposite corner must not move");
    }

    #[test]
    fn a_handle_drag_cannot_collapse_or_escape_the_capture() {
        let mut layer = Layer::default();
        layer.pointer_down(10.0, 10.0);
        layer.pointer_move(60.0, 50.0);
        layer.pointer_up();

        layer.select_at(10.0, 10.0);
        assert_eq!(layer.begin_edit(10.0, 10.0), EditStart::Handle);
        // Way past the opposite corner and outside the viewport.
        layer.drag_edit(300.0, -40.0, [100.0, 100.0]);
        layer.end_edit();

        let Shape::Rect { from, to, .. } = &layer.committed()[0] else {
            panic!("rect tool must produce a Rect shape");
        };
        assert_eq!(*from, [58.0, 0.0], "kept MIN_SPAN and clamped to the top");
        assert_eq!(*to, [60.0, 50.0]);
    }

    #[test]
    fn double_click_text_edits_in_place_instead_of_appending() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Text);
        layer.pointer_down(10.0, 10.0);
        layer.insert_text("hi");
        layer.pointer_up();
        layer.commit();
        assert_eq!(layer.committed().len(), 1);

        assert!(layer.begin_text_edit(12.0, 12.0));
        assert_eq!(layer.draft_text(), Some("hi"));
        layer.insert_text("!");
        layer.commit();

        assert_eq!(layer.committed().len(), 1, "edit must replace, not append");
        let Shape::Text { text, .. } = &layer.committed()[0] else {
            panic!("text tool must produce a Text shape");
        };
        assert_eq!(text, "hi!");
    }

    #[test]
    fn double_click_from_the_text_tool_reopens_the_existing_text() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Text);
        layer.pointer_down(10.0, 10.0);
        layer.insert_text("old");
        layer.commit();

        // First click of the double click opens an empty draft on top.
        layer.pointer_down(12.0, 12.0);
        assert_eq!(layer.draft_text(), Some(""));
        // Second click reopens the text underneath instead of the empty draft.
        assert!(layer.begin_text_edit(12.0, 12.0));
        assert_eq!(layer.draft_text(), Some("old"));
        layer.insert_text("!");
        layer.commit();

        assert_eq!(layer.committed().len(), 1);
        let Shape::Text { text, .. } = &layer.committed()[0] else {
            panic!("text tool must produce a Text shape");
        };
        assert_eq!(text, "old!");
    }

    #[test]
    fn cancelling_a_text_edit_restores_the_original() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Text);
        layer.pointer_down(10.0, 10.0);
        layer.insert_text("keep");
        layer.pointer_up();
        layer.commit();

        assert!(layer.begin_text_edit(12.0, 12.0));
        layer.insert_text(" and drop this");
        layer.cancel_draft();

        let Shape::Text { text, .. } = &layer.committed()[0] else {
            panic!("text tool must produce a Text shape");
        };
        assert_eq!(text, "keep");
    }

    #[test]
    fn undo_reverts_a_move_and_a_text_edit() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Line);
        layer.pointer_down(10.0, 10.0);
        layer.pointer_move(30.0, 10.0);
        layer.pointer_up();

        layer.select_at(20.0, 10.0);
        layer.begin_edit(20.0, 10.0);
        layer.drag_edit(25.0, 15.0, [80.0, 80.0]);
        layer.end_edit();
        let moved = layer.committed()[0].extents();
        assert_eq!(moved, (15.0, 15.0, 20.0, 0.0));

        layer.undo();
        assert_eq!(layer.committed()[0].extents(), (10.0, 10.0, 20.0, 0.0));

        layer.set_tool(Tool::Text);
        layer.pointer_down(40.0, 40.0);
        layer.insert_text("mm");
        layer.pointer_up();
        layer.commit();
        layer.begin_text_edit(42.0, 42.0);
        layer.insert_text("!");
        layer.commit();
        layer.undo();
        let Shape::Text { text, .. } = &layer.committed()[1] else {
            panic!("text tool must produce a Text shape");
        };
        assert_eq!(text, "mm");
    }

    #[test]
    fn upward_translation_also_moves_undo_history_and_drafts() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Line);
        layer.pointer_down(10.0, 10.0);
        layer.pointer_move(30.0, 10.0);
        layer.pointer_up();
        layer.select_at(20.0, 10.0);
        layer.begin_edit(20.0, 10.0);
        layer.drag_edit(25.0, 20.0, [80.0, 80.0]);
        layer.end_edit();

        layer.translate(0.0, 100.0);
        assert_eq!(layer.committed()[0].extents(), (15.0, 120.0, 20.0, 0.0));
        layer.undo();
        assert_eq!(layer.committed()[0].extents(), (10.0, 110.0, 20.0, 0.0));

        layer.set_tool(Tool::Text);
        layer.pointer_down(40.0, 40.0);
        layer.translate(0.0, 25.0);
        assert_eq!(layer.draft_origin(), Some([40.0, 65.0]));
    }

    #[test]
    fn strip_bake_matches_full_bake_at_retina_scale() {
        let source = RgbaImage::from_fn(64, 128, |x, y| {
            image::Rgba([x as u8 * 4, y as u8 * 2, (x + y) as u8, 255])
        });
        let shapes = [
            Shape::Rect {
                from: [8.0, 20.0],
                to: [40.0, 60.0],
                style: Style::default(),
            },
            Shape::Mosaic {
                from: [4.0, 70.0],
                to: [30.0, 100.0],
                style: Style {
                    color: 0,
                    size: 4.0,
                },
            },
            Shape::Highlight {
                points: vec![[2.0, 18.0], [60.0, 22.0], [30.0, 90.0]],
                style: Style {
                    color: 0xFACC15,
                    size: 10.0,
                },
            },
        ];
        let mut full = source.clone();
        bake(&mut full, &shapes, 2.0);
        let disk = ImageSource::Memory(Arc::new(source));
        let first = bake_strip(&disk, 16, 24, &shapes, &WatermarkSpec::default(), 2.0).unwrap();
        let second = bake_strip(&disk, 80, 24, &shapes, &WatermarkSpec::default(), 2.0).unwrap();
        assert_eq!(
            first,
            image::imageops::crop_imm(&full, 0, 16, 64, 24).to_image()
        );
        assert_eq!(
            second,
            image::imageops::crop_imm(&full, 0, 80, 64, 24).to_image()
        );
    }

    #[test]
    fn strip_bake_keeps_mosaic_blocks_whole_across_boundaries() {
        let source = RgbaImage::from_fn(64, 128, |x, y| {
            image::Rgba([x as u8 * 4, y as u8 * 2, (x + y) as u8, 255])
        });
        let shapes = [Shape::Mosaic {
            from: [4.0, 20.0],
            to: [30.0, 100.0],
            style: Style::default(),
        }];
        let mut full = source.clone();
        bake(&mut full, &shapes, 1.0);
        let disk = ImageSource::Memory(Arc::new(source));

        for start in [0, 17, 32, 63, 96] {
            let strip =
                bake_strip(&disk, start, 24, &shapes, &WatermarkSpec::default(), 1.0).unwrap();
            assert_eq!(
                strip,
                image::imageops::crop_imm(&full, 0, start, 64, 24).to_image(),
                "strip starting at {start}"
            );
        }
    }

    #[test]
    fn strip_bake_keeps_the_full_image_mosaic_grid_when_the_padding_is_off_the_grid() {
        let source = RgbaImage::from_fn(96, 400, |x, y| {
            image::Rgba([x as u8 * 2, (y * 7) as u8, (x * y) as u8, 255])
        });
        let mosaic = |left: f32, right: f32, top: f32, bottom: f32, size: f32| Shape::Mosaic {
            from: [left, top],
            to: [right, bottom],
            style: Style { color: 0, size },
        };
        // Side by side: block 24 from row 20, and block 80 from row -10 (cut
        // by the image top). No strip start is on both grids, and the padded
        // start (start - 64) of most strips is on neither.
        let shapes = [
            mosaic(2.0, 40.0, 20.0, 300.0, 24.0),
            mosaic(50.0, 94.0, -10.0, 380.0, 80.0),
        ];
        let mut full = source.clone();
        bake(&mut full, &shapes, 1.0);
        let disk = ImageSource::Memory(Arc::new(source));

        for start in (0..400).step_by(13) {
            let strip =
                bake_strip(&disk, start, 24, &shapes, &WatermarkSpec::default(), 1.0).unwrap();
            let rows = strip.height();
            assert_eq!(
                strip,
                image::imageops::crop_imm(&full, 0, start, 96, rows).to_image(),
                "strip starting at {start}"
            );
        }
    }

    #[test]
    fn clipped_mosaic_blocks_match_the_same_full_frame_blocks() {
        let source = RgbaImage::from_fn(16, 16, |x, y| {
            image::Rgba([x as u8 * 16, y as u8 * 16, 0, 255])
        });
        let from = [2.0, 2.0];
        let to = [12.0, 12.0];
        let full = mosaic_blocks(
            from,
            to,
            2.0,
            MosaicSource::memory(&source, 1),
            [
                f32::NEG_INFINITY,
                f32::NEG_INFINITY,
                f32::INFINITY,
                f32::INFINITY,
            ],
        );
        let clip = [4.0, 4.0, 10.0, 10.0];
        let clipped = mosaic_blocks(from, to, 2.0, MosaicSource::memory(&source, 1), clip);
        assert!(!clipped.is_empty());
        for block in &clipped {
            assert!(block.at[0] >= clip[0] && block.at[1] >= clip[1]);
            assert!(block.at[0] + block.size[0] <= clip[2]);
            assert!(block.at[1] + block.size[1] <= clip[3]);
            assert!(full.iter().any(|candidate| {
                candidate.at == block.at
                    && candidate.size == block.size
                    && candidate.color == block.color
            }));
        }
    }

    #[test]
    fn mosaic_source_strip_uses_logical_origin_for_sampling_and_painting() {
        let source = RgbaImage::from_fn(4, 4, |_, y| image::Rgba([0, y as u8 * 60, 0, 255]));
        let blocks = mosaic_blocks(
            [0.0, 10.0],
            [4.0, 14.0],
            2.0,
            MosaicSource::source_at_with_ratio(&source, 1, [0.0, 10.0], 1.0),
            [0.0, 10.0, 4.0, 14.0],
        );
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].at, [0.0, 10.0]);
        assert_eq!(blocks[0].color, [0, 30, 0, 255]);
        assert_eq!(blocks[1].at, [0.0, 12.0]);
        assert_eq!(blocks[1].color, [0, 150, 0, 255]);
    }

    #[test]
    fn baked_step_number_is_centered_in_its_circle() {
        for number in [1, 12] {
            let mut image = RgbaImage::from_pixel(128, 128, image::Rgba([0, 0, 0, 255]));
            let shapes = [Shape::Step {
                at: [64.0, 64.0],
                number,
                style: Style {
                    color: 0xEF4444,
                    size: 20.0,
                },
            }];
            bake(&mut image, &shapes, 1.0);

            let (mut min_x, mut max_x) = (u32::MAX, 0_u32);
            let (mut min_y, mut max_y) = (u32::MAX, 0_u32);
            for (x, y, px) in image.enumerate_pixels() {
                // Digit glyphs blend toward white over the 0xEF4444 circle.
                if px.0[1] > 140 && px.0[2] > 140 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
            assert!(
                min_x <= max_x && min_y <= max_y,
                "missing digits for {number}"
            );
            let cx = (min_x + max_x) as f32 / 2.0;
            let cy = (min_y + max_y) as f32 / 2.0;
            assert!(
                (cx - 64.0).abs() <= 1.0 && (cy - 64.0).abs() <= 1.0,
                "step {number} center drifted to ({cx}, {cy})"
            );
        }
    }
}
