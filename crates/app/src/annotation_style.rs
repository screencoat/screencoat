//! Annotation style controls shared by every view that hosts an annotation
//! layer: one colour picker plus one size slider per tool, kept in sync with
//! the host's layer, and a debounced write of the defaults the user changed.
//!
//! The host owns the layer; this component only reports what the user did
//! ([`StyleEvent`]) and when the edited defaults should be saved.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::{
    Theme,
    color_picker::{ColorPickerEvent, ColorPickerState},
    slider::{SliderEvent, SliderState, SliderValue},
};
use gpui_kit::{
    App, AppContext as _, AsyncApp, Context, Div, Entity, EventEmitter, Hsla, Modifiers,
    ScrollDelta, Subscription, WeakEntity, Window, rgb,
};
use snapit_store::{AnnotationConfig, AnnotationTool};

use crate::annotate::{Style, Tool};
use crate::capture_toolbar::{self, ColorControl, ColorPickHandler, DeleteHandler};
use crate::native_window;
use crate::settings::AppSettings;

/// Palette and slider drags emit a change per frame; only the settled value is
/// written to config.toml.
const PERSIST_DELAY: Duration = Duration::from_millis(250);

/// A set of annotation tools, such as the ones whose defaults changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToolSet(u32);

impl ToolSet {
    pub fn insert(&mut self, tool: AnnotationTool) {
        self.0 |= 1 << tool.index();
    }

    pub fn contains(self, tool: AnnotationTool) -> bool {
        self.0 & (1 << tool.index()) != 0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn iter(self) -> impl Iterator<Item = AnnotationTool> {
        AnnotationTool::ALL
            .into_iter()
            .filter(move |tool| self.contains(*tool))
    }
}

/// What the user did with the controls. The host applies `Color` / `Size` to
/// its layer (a picked shape or the active tool's default) and writes the
/// listed tools' defaults on `Persist`, usually with [`persist_tool_defaults`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StyleEvent {
    Color(u32),
    Size(f32),
    Persist(ToolSet),
}

pub struct StyleControls {
    color_picker: Entity<ColorPickerState>,
    /// One slider per tool, indexed by [`AnnotationTool::index`]. Ranges stay
    /// fixed, so switching tools never rebuilds a `SliderState` (which would
    /// drop an in-flight Release).
    size_sliders: Vec<Entity<SliderState>>,
    /// Last values pushed into the controls, so `sync` only writes on change.
    color_shown: u32,
    size_shown: [f32; AnnotationTool::COUNT],
    /// The host's active tool as of the last `sync`; slider events for other
    /// tools are ignored.
    active: AnnotationTool,
    /// Mouse-wheel notches not yet turned into a size step (high-resolution
    /// wheels and touchpads send fractions of a notch).
    wheel_pending: f32,
    /// Tools whose defaults changed since the last `Persist`.
    edited: ToolSet,
    /// Invalidates queued debounced writes when a newer edit arrives.
    persist_generation: u64,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<StyleEvent> for StyleControls {}

impl StyleControls {
    pub fn new(
        defaults: &AnnotationConfig,
        tool: Tool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let color = defaults.get(tool.key()).color;
        let color_picker =
            cx.new(|cx| ColorPickerState::new(window, cx).default_value(Hsla::from(rgb(color))));
        let mut subscriptions =
            vec![
                cx.subscribe(&color_picker, |this, _, event: &ColorPickerEvent, cx| {
                    let ColorPickerEvent::Change(Some(color)) = event else {
                        return;
                    };
                    this.choose_color(capture_toolbar::color_to_rgb(*color), cx);
                }),
            ];
        let mut size_sliders = Vec::with_capacity(AnnotationTool::COUNT);
        let mut size_shown = [0.0; AnnotationTool::COUNT];
        for key in AnnotationTool::ALL {
            let (min, max) = key.size_range();
            let value = defaults.get(key).size as f32;
            size_shown[key.index()] = value;
            let state = cx.new(|_| {
                SliderState::new()
                    .min(min as f32)
                    .max(max as f32)
                    .step(1.)
                    .default_value(value)
            });
            subscriptions.push(
                cx.subscribe(&state, move |this, _, event: &SliderEvent, cx| {
                    let (value, release) = match event {
                        SliderEvent::Change(SliderValue::Single(value)) => (*value, false),
                        SliderEvent::Release(SliderValue::Single(value)) => (*value, true),
                        _ => return,
                    };
                    if this.active != key {
                        return;
                    }
                    this.size_shown[key.index()] = value;
                    cx.emit(StyleEvent::Size(value));
                    this.note_edit(cx);
                    if release {
                        this.flush(cx);
                    } else {
                        // Keyboard/a11y changes never emit Release; the
                        // debounce still saves them a moment later.
                        this.schedule_persist(cx);
                    }
                }),
            );
            size_sliders.push(state);
        }
        Self {
            color_picker,
            size_sliders,
            color_shown: color,
            size_shown,
            active: tool.key(),
            wheel_pending: 0.0,
            edited: ToolSet::default(),
            persist_generation: 0,
            _subscriptions: subscriptions,
        }
    }

    /// Keep the palette chip and the active tool's slider in sync with what the
    /// host is editing. Call it from the host's `render`. `set_value` emits no
    /// change event and preserves the slider's drag state, so this is safe
    /// during a drag.
    #[expect(
        clippy::float_cmp,
        reason = "change detection: any other value must reach the slider"
    )]
    pub fn sync(&mut self, tool: Tool, style: Style, window: &mut Window, cx: &mut Context<Self>) {
        self.active = tool.key();
        let ix = self.active.index();
        if self.color_shown != style.color {
            self.color_shown = style.color;
            let color = Hsla::from(rgb(style.color));
            self.color_picker
                .update(cx, |state, cx| state.set_value(color, window, cx));
        }
        if self.size_shown[ix] != style.size {
            self.size_shown[ix] = style.size;
            self.size_sliders[ix].update(cx, |state, cx| state.set_value(style.size, window, cx));
        }
    }

    /// The compact style strip for the active tool: colour picker (unless the
    /// tool has no colour), size slider, value and an optional Delete button.
    pub fn render_bar(
        &self,
        id_prefix: &'static str,
        tool: Tool,
        size_value: f32,
        on_delete: Option<DeleteHandler>,
        theme: &Theme,
    ) -> Div {
        capture_toolbar::render_annotation_style_bar(
            id_prefix,
            tool,
            size_value,
            &self.color_picker,
            &self.size_sliders[tool.key().index()],
            on_delete,
            theme,
        )
    }

    /// The same style section inline in a toolbar row, with the palette as
    /// swatches instead of the picker popover (live drawing, whose window is
    /// exactly the size of its toolbar).
    pub fn render_inline(
        this: &Entity<Self>,
        id_prefix: &'static str,
        tool: Tool,
        size_value: f32,
        theme: &Theme,
        cx: &App,
    ) -> Div {
        let controls = this.read(cx);
        let on_pick: ColorPickHandler = {
            let this = this.clone();
            Rc::new(move |color, _, _, cx| {
                this.update(cx, |controls, cx| controls.choose_color(color, cx));
            })
        };
        capture_toolbar::render_style_section(
            id_prefix,
            tool,
            size_value,
            ColorControl::Swatches {
                current: controls.color_shown,
                on_pick,
            },
            &controls.size_sliders[tool.key().index()],
            theme,
        )
    }

    /// A colour picked outside the colour picker, e.g. from a row of swatches.
    /// Persists like a picker change.
    fn choose_color(&mut self, color: u32, cx: &mut Context<Self>) {
        self.color_shown = color;
        cx.emit(StyleEvent::Color(color));
        self.note_edit(cx);
        self.schedule_persist(cx);
    }

    /// The mouse wheel while annotating (see [`wheel_changes_size`]): change
    /// the active tool's size from `current`, the host's style, by the whole
    /// notches turned so far. Wheel up is bigger. Saved like a slider change;
    /// the host's next [`Self::sync`] moves the slider.
    #[expect(
        clippy::float_cmp,
        reason = "change detection: an equal size means the clamp absorbed the wheel step"
    )]
    pub fn wheel_size(&mut self, current: f32, delta: ScrollDelta, cx: &mut Context<Self>) {
        let notches = match delta {
            ScrollDelta::Lines(lines) => lines.y / native_window::wheel_lines_per_notch(),
            ScrollDelta::Pixels(pixels) => pixels.y.as_f32() / WHEEL_PIXELS_PER_NOTCH,
        };
        let (steps, pending) = wheel_steps(self.wheel_pending, notches);
        self.wheel_pending = pending;
        if steps == 0 {
            return;
        }
        let value = wheel_size(self.active, current, steps);
        if value == current {
            return;
        }
        cx.emit(StyleEvent::Size(value));
        self.note_edit(cx);
        self.schedule_persist(cx);
    }

    /// Close the colour picker's popover, e.g. when the hosting toolbar goes away.
    pub fn close_picker(&self, cx: &mut App) {
        self.color_picker
            .update(cx, |state, cx| state.set_open(false, cx));
    }

    /// Ask the host to save every pending default now (slider release). A
    /// no-op when nothing changed. The event reaches the host after its current
    /// update, so exit paths use [`Self::take_pending`] instead.
    pub fn flush(&mut self, cx: &mut Context<Self>) {
        let edited = self.take_pending();
        if !edited.is_empty() {
            cx.emit(StyleEvent::Persist(edited));
        }
    }

    /// Hand the pending edits to the host synchronously and cancel any queued
    /// debounced write. Hosts call this right before they leave an annotation
    /// mode or close, while they can still tell which layer the edits belong to.
    pub fn take_pending(&mut self) -> ToolSet {
        self.persist_generation = self.persist_generation.wrapping_add(1);
        std::mem::take(&mut self.edited)
    }

    /// Every edit sets its tool's default, a restyled picked shape's too.
    fn note_edit(&mut self, _cx: &mut Context<Self>) {
        self.edited.insert(self.active);
    }

    /// Debounce palette/slider drags. Every queued write carries a generation
    /// so a newer edit (or the slider Release) cancels the earlier one.
    fn schedule_persist(&mut self, cx: &mut Context<Self>) {
        self.persist_generation = self.persist_generation.wrapping_add(1);
        if self.edited.is_empty() {
            return;
        }
        let generation = self.persist_generation;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor().timer(PERSIST_DELAY).await;
            this.update(cx, |this, cx| {
                if this.persist_generation == generation {
                    this.flush(cx);
                }
            })
            .ok();
        })
        .detach();
    }
}

/// Touchpad and precise-wheel scrolling that counts as one wheel notch.
const WHEEL_PIXELS_PER_NOTCH: f32 = 40.;

/// Whether a wheel event over an annotation view changes the size: Alt+wheel
/// does in every view, the plain wheel too where it has nothing to scroll
/// (`view_scrolls`: the image editor and scroll annotation scroll with it).
/// Other modifiers keep their meaning (Ctrl zooms, Shift scrolls sideways).
pub fn wheel_changes_size(modifiers: Modifiers, view_scrolls: bool) -> bool {
    if modifiers.control || modifiers.platform || modifiers.shift || modifiers.function {
        return false;
    }
    modifiers.alt || !view_scrolls
}

/// Whole wheel notches in `pending + notches` and what is left over for the
/// next event. Turning the wheel the other way drops the leftover.
fn wheel_steps(pending: f32, notches: f32) -> (i32, f32) {
    let pending = if pending * notches < 0.0 {
        0.0
    } else {
        pending
    };
    let total = pending + notches;
    let steps = total.trunc();
    (steps as i32, total - steps)
}

/// The size `notches` mouse-wheel notches away from `current`, inside the
/// tool's range. A notch is a 24th of the range, at least 1, so every tool
/// crosses its range in about the same number of notches.
pub fn wheel_size(tool: AnnotationTool, current: f32, notches: i32) -> f32 {
    let (min, max) = tool.size_range();
    let step = ((max - min) as f32 / 24.0).round().max(1.0);
    (current.round() + notches as f32 * step).clamp(min as f32, max as f32)
}

/// Write only the listed tools' defaults, so two annotation views open at the
/// same time never overwrite each other's edits to other tools.
pub fn persist_tool_defaults(defaults: &AnnotationConfig, tools: ToolSet, cx: &mut App) {
    if tools.is_empty() {
        return;
    }
    AppSettings::update(cx, |config| {
        for tool in tools.iter() {
            config.annotations.set(tool, defaults.get(tool));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_fractions_add_up_and_a_reversal_drops_them() {
        assert_eq!(wheel_steps(0.0, 1.0), (1, 0.0));
        assert_eq!(wheel_steps(0.0, -2.0), (-2, 0.0));
        let (steps, pending) = wheel_steps(0.0, 0.5);
        assert_eq!((steps, pending), (0, 0.5));
        assert_eq!(wheel_steps(pending, 0.75), (1, 0.25));
        assert_eq!(wheel_steps(0.5, -0.25), (0, -0.25), "reversal");
    }

    #[test]
    fn alt_wheel_sizes_everywhere_the_plain_wheel_where_nothing_scrolls() {
        let plain = Modifiers::default();
        let alt = Modifiers {
            alt: true,
            ..Modifiers::default()
        };
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        assert!(wheel_changes_size(plain, false));
        assert!(!wheel_changes_size(plain, true));
        assert!(wheel_changes_size(alt, true));
        assert!(wheel_changes_size(alt, false));
        assert!(!wheel_changes_size(ctrl, false), "Ctrl zooms");
    }

    #[test]
    fn wheel_notches_cross_every_range_in_similar_steps() {
        assert_eq!(wheel_size(AnnotationTool::Pen, 4.0, 1), 5.0);
        assert_eq!(wheel_size(AnnotationTool::Pen, 4.0, -2), 2.0);
        assert_eq!(wheel_size(AnnotationTool::Pen, 1.0, -1), 1.0, "clamped");
        assert_eq!(wheel_size(AnnotationTool::Pen, 24.0, 3), 24.0, "clamped");
        assert_eq!(wheel_size(AnnotationTool::Text, 20.0, 1), 23.0);
        assert_eq!(wheel_size(AnnotationTool::Highlighter, 12.0, -1), 10.0);
    }

    #[test]
    fn tool_set_tracks_membership() {
        let mut set = ToolSet::default();
        assert!(set.is_empty());
        set.insert(AnnotationTool::Pen);
        set.insert(AnnotationTool::Step);
        set.insert(AnnotationTool::Pen);
        assert!(set.contains(AnnotationTool::Pen));
        assert!(set.contains(AnnotationTool::Step));
        assert!(!set.contains(AnnotationTool::Rect));
        assert_eq!(
            set.iter().collect::<Vec<_>>(),
            [AnnotationTool::Pen, AnnotationTool::Step]
        );
    }

    #[test]
    fn every_tool_fits_in_a_tool_set() {
        let mut set = ToolSet::default();
        for tool in AnnotationTool::ALL {
            set.insert(tool);
        }
        assert_eq!(set.iter().count(), AnnotationTool::COUNT);
    }
}
