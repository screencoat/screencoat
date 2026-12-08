//! Live screen drawing ("Draw on Screen"): annotate the live desktop, e.g.
//! while streaming, without taking a screenshot first.
//!
//! - [`LiveSession`] owns the mode, the armed tool and its style, one
//!   [`LiveCanvas`] window per display and the floating [`LiveToolbar`].
//! - In [`LiveMode::Drawing`] the canvases take the pointer; in
//!   [`LiveMode::PassThrough`] they are click-through and the strokes stay on
//!   screen while the user works in other apps.
//! - Each canvas owns a draw-only [`Layer`] (nothing is ever picked, so no
//!   handles or outlines reach the broadcast) and the laser trails, which fade
//!   on their own and never become shapes.
//!
//! The canvases are ordinary on-screen content: they are never excluded from
//! capture, so OBS and SnapIt's own recordings and screenshots include them.
//! Only the toolbar is kept out of captures.
//!
//! Re-entrancy: the session pushes changes into canvases with `update`, so a
//! canvas never updates the session synchronously; it defers (`cx.defer`).
//! Windows are opened and closed in deferred callbacks as well.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{ActiveTheme as _, IconName, toolbar::Toolbar};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Context, CursorStyle, DisplayId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Global,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Render, ScrollDelta,
    ScrollEvent, Size, StatefulInteractiveElement as _, Styled as _, Subscription, UTF16Selection,
    WeakEntity, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind,
    WindowOptions, canvas, div, point, prelude::FluentBuilder as _, px, size,
};
use snapit_store::{AnnotationConfig, AnnotationStyle};

use crate::annotate::input::{self, Press};
use crate::annotate::laser::LaserTrails;
use crate::annotate::{self, Layer, Style, Tool};
use crate::annotation_style::{StyleControls, StyleEvent, persist_tool_defaults};
use crate::capture_toolbar;
use crate::native_window::{self, FocusTarget};
use crate::settings::AppSettings;

/// The toolbar card's size in logical px, a first guess: the toolbar measures
/// its row and fits the window to it (see `LiveToolbar::fit_window`).
pub const LIVE_TOOLBAR_SIZE: (f32, f32) = (686., 34.);
/// Transparent room around the card inside the toolbar window: its shadow on
/// the sides and above, and below it the tooltips, which GPUI draws inside
/// the window. Only the card and its shadow take the mouse, unless the pointer
/// is on the card (see `LiveToolbar::apply_hit_area`).
const CARD_INSET_X: f32 = 6.;
const CARD_INSET_TOP: f32 = 2.;
const CARD_INSET_BOTTOM: f32 = 40.;
/// The card's shadow below it, inside `CARD_INSET_BOTTOM`.
const CARD_SHADOW_BELOW: f32 = 6.;
/// The card's distance from the top of the display.
const TOOLBAR_MARGIN: f32 = 12.;
const CANVAS_CONTEXT: &str = "SnapItLiveCanvas";
/// Display changes arrive in bursts (resolution, arrangement, wake); one
/// reconcile after they settle.
const RECONCILE_DELAY: Duration = Duration::from_millis(300);
/// Touchpad and precise-wheel scrolling that counts as one wheel notch.
const WHEEL_PIXELS_PER_NOTCH: f32 = 40.;
/// Undo groups kept across all displays.
const EDIT_LOG_LIMIT: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveMode {
    /// The canvases take the pointer and the keyboard.
    Drawing,
    /// The canvases are click-through; strokes stay visible.
    PassThrough,
}

impl LiveMode {
    pub fn toggled(self) -> Self {
        match self {
            Self::Drawing => Self::PassThrough,
            Self::PassThrough => Self::Drawing,
        }
    }

    pub fn is_drawing(self) -> bool {
        self == Self::Drawing
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveEvent {
    ModeChanged(LiveMode),
    /// A canvas took focus and was raised; topmost control windows of other
    /// features (the recording bar) should go back above it.
    CanvasActivated,
    /// The toolbar has presented its first frame: a recording that started
    /// before live drawing can now leave it out while keeping the canvases.
    ToolbarShown,
    /// Every window is closing; the owner drops the session.
    Closed,
}

struct CanvasSlot {
    display_id: DisplayId,
    bounds: Bounds<Pixels>,
    window: WindowHandle<LiveCanvas>,
    view: Entity<LiveCanvas>,
}

pub struct LiveSession {
    mode: LiveMode,
    tool: Tool,
    /// Per-tool styles; written to config.toml for the tools the user changed.
    defaults: AnnotationConfig,
    canvases: Vec<CanvasSlot>,
    toolbar: Option<ToolbarWindow>,
    /// Undo groups, oldest first: the displays one edit (or one Clear) touched.
    edit_log: Vec<Vec<DisplayId>>,
    /// Who had the keyboard before Drawing took it.
    focus_target: Option<FocusTarget>,
    /// Scroll capture is running: Drawing is refused, and on Windows the
    /// canvases are kept out of the stitched frames.
    scroll_capture: bool,
    reconcile_generation: u64,
    closed: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<LiveEvent> for LiveSession {}

impl LiveSession {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe_displays({
                let this = cx.weak_entity();
                move |event, cx| {
                    log::info!("live annotation: display event {event:?}");
                    this.update(cx, |this, cx| this.schedule_reconcile(cx)).ok();
                }
            }),
            cx.on_system_wake({
                let this = cx.weak_entity();
                move |cx| {
                    this.update(cx, |this, cx| {
                        log::info!("live annotation: system woke, pass-through");
                        this.set_mode(LiveMode::PassThrough, cx);
                        this.schedule_reconcile(cx);
                    })
                    .ok();
                }
            }),
        ];
        Self {
            mode: LiveMode::PassThrough,
            tool: Tool::Pen,
            defaults: AppSettings::get(cx).annotations.clone(),
            canvases: Vec::new(),
            toolbar: None,
            edit_log: Vec::new(),
            focus_target: None,
            scroll_capture: false,
            reconcile_generation: 0,
            closed: false,
            _subscriptions: subscriptions,
        }
    }

    /// Open one canvas per display and the toolbar, then start drawing.
    pub fn open(&mut self, cx: &mut Context<Self>) {
        let session = cx.entity();
        let displays: Vec<_> = cx
            .displays()
            .iter()
            .map(|display| (display.id(), display.bounds()))
            .collect();
        log::info!(
            "live annotation: start on {} display(s) {displays:?}",
            displays.len()
        );
        cx.defer(move |cx| {
            for (display_id, bounds) in displays {
                open_canvas(&session, display_id, bounds, None, cx);
            }
            let toolbar = open_toolbar(&session, cx);
            let toolbar_window = toolbar.as_ref().map(|toolbar| toolbar.window);
            session.update(cx, |this, cx| {
                this.toolbar = toolbar;
                this.set_mode(LiveMode::Drawing, cx);
            });
            if let Some(window) = toolbar_window {
                window
                    .update(cx, |_, window, cx| {
                        native_window::after_presented_frame(window, cx, move |_, cx| {
                            session.update(cx, |_, cx| cx.emit(LiveEvent::ToolbarShown));
                        });
                    })
                    .ok();
            }
        });
    }

    /// The canvases' capture window numbers: SnapIt's own recordings and HDR
    /// screenshots leave the process's windows out, except these. Always empty
    /// on Windows, where the canvases are captured like any other window.
    pub fn kept_window_numbers(&self, cx: &mut Context<Self>) -> Vec<u32> {
        self.canvases
            .iter()
            .filter_map(|slot| {
                slot.window
                    .update(cx, |_, window, _| {
                        native_window::capture_window_number(window)
                    })
                    .ok()
                    .flatten()
            })
            .collect()
    }

    pub fn mode(&self) -> LiveMode {
        self.mode
    }

    pub fn style(&self) -> Style {
        Style::from_config(self.defaults.get(self.tool.key()))
    }

    /// The hotkey and the tray: Drawing ↔ PassThrough. Never closes.
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.set_mode(self.mode.toggled(), cx);
    }

    pub fn set_mode(&mut self, mode: LiveMode, cx: &mut Context<Self>) {
        let mode = if self.scroll_capture {
            LiveMode::PassThrough
        } else {
            mode
        };
        if self.closed {
            return;
        }
        let was = self.mode;
        if mode.is_drawing() && !was.is_drawing() {
            self.focus_target = FocusTarget::current();
        }
        self.mode = mode;
        for slot in &self.canvases {
            slot.window
                .update(cx, |canvas, window, cx| canvas.apply_mode(mode, window, cx))
                .ok();
        }
        if mode.is_drawing() {
            self.activate_canvas_under_cursor(cx);
        } else if was.is_drawing() {
            match self.focus_target.take() {
                Some(target) => target.restore(),
                None => native_window::resign_focus(),
            }
        }
        if mode != was {
            log::info!("live annotation: mode {was:?} -> {mode:?}");
            cx.emit(LiveEvent::ModeChanged(mode));
        }
        cx.notify();
    }

    /// Scroll capture forces pass-through and refuses Drawing until it ends.
    /// The strokes would otherwise be stitched into the long image: macOS
    /// already leaves SnapIt's windows out of scroll frames, Windows needs the
    /// canvases excluded from capture for the duration (which also hides them
    /// from OBS meanwhile).
    pub fn set_scroll_capture(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.scroll_capture == active {
            return;
        }
        self.scroll_capture = active;
        log::info!("live annotation: scroll capture {active}");
        for slot in &self.canvases {
            slot.window
                .update(cx, |_, window, _| set_canvas_excluded(window, active))
                .ok();
        }
        if active {
            self.set_mode(LiveMode::PassThrough, cx);
        }
        cx.notify();
    }

    /// Run `f` once every canvas has presented its current content, e.g. a
    /// committed text without its caret, before a screenshot freezes the
    /// screen. A canvas that never presents (hidden, closing) cannot hold the
    /// capture back for more than a moment.
    pub fn when_presented(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut App) + 'static) {
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;

        const FALLBACK: Duration = Duration::from_millis(250);
        let pending = Rc::new(Cell::new(self.canvases.len()));
        let f = Rc::new(RefCell::new(Some(f)));
        let run = {
            let f = f.clone();
            move |cx: &mut App| {
                let f = f.borrow_mut().take();
                if let Some(f) = f {
                    f(cx);
                }
            }
        };
        if self.canvases.is_empty() {
            cx.defer(run);
            return;
        }
        for slot in &self.canvases {
            let pending = pending.clone();
            let run = run.clone();
            slot.window
                .update(cx, |_, window, cx| {
                    native_window::after_presented_frame(window, cx, move |_, cx| {
                        pending.set(pending.get().saturating_sub(1));
                        if pending.get() == 0 {
                            run(cx);
                        }
                    });
                })
                .ok();
        }
        cx.spawn(async move |_, cx: &mut AsyncApp| {
            cx.background_executor().timer(FALLBACK).await;
            cx.update(|cx| run(cx));
        })
        .detach();
    }

    /// macOS: keep the toolbar out of the frozen screenshot. Windows keeps it
    /// out of every capture already (`WDA_EXCLUDEFROMCAPTURE`).
    pub fn set_toolbar_hidden(&mut self, hidden: bool, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if let Some(toolbar) = &self.toolbar {
            toolbar
                .window
                .update(cx, |_, window, _| {
                    native_window::macos::set_alpha(window, if hidden { 0.0 } else { 1.0 })
                })
                .ok();
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (hidden, cx);
    }

    /// Before a screenshot: commit drafts and end gestures (no caret or
    /// half-drawn shape in the frozen frame), and stop taking the pointer
    /// without handing focus back, since the capture overlay takes it next.
    /// Returns whether the canvases repaint, so the caller can wait a frame.
    pub fn prepare_for_capture(&mut self, cx: &mut Context<Self>) -> bool {
        let mut repaint = false;
        for slot in &self.canvases {
            repaint |= slot
                .window
                .update(cx, |canvas, window, cx| {
                    let changed = canvas.finish_gesture(cx);
                    canvas.apply_mode(LiveMode::PassThrough, window, cx);
                    changed
                })
                .unwrap_or(false);
        }
        if self.mode.is_drawing() {
            self.mode = LiveMode::PassThrough;
            log::info!("live annotation: mode Drawing -> PassThrough (capture)");
            cx.emit(LiveEvent::ModeChanged(LiveMode::PassThrough));
        }
        cx.notify();
        repaint
    }

    /// The app that had focus before Drawing, for the capture overlay to hand
    /// focus back to when it closes. Taking it leaves pass-through alone.
    pub fn take_focus_target(&mut self) -> Option<FocusTarget> {
        self.focus_target.take()
    }

    pub fn set_tool(&mut self, tool: Tool, cx: &mut Context<Self>) {
        if !Tool::LIVE.contains(&tool) {
            return;
        }
        self.tool = tool;
        for slot in &self.canvases {
            slot.view.update(cx, |canvas, cx| canvas.set_tool(tool, cx));
        }
        // Picking a tool means the user wants to draw with it.
        if !self.mode.is_drawing() {
            self.set_mode(LiveMode::Drawing, cx);
        }
        cx.notify();
    }

    /// The toolbar's colour restyles the last stroke (see `restyle_picked`)
    /// and becomes the tool's default.
    fn set_color(&mut self, color: u32, cx: &mut Context<Self>) {
        let color = color & 0x00FF_FFFF;
        self.restyle_picked(|layer| layer.set_color(color), cx);
        let key = self.tool.key();
        let style = self.defaults.get(key);
        self.set_style(AnnotationStyle { color, ..style }, cx);
    }

    /// The toolbar's size restyles the last stroke (see `restyle_picked`)
    /// and becomes the tool's default.
    fn set_size(&mut self, size: f32, cx: &mut Context<Self>) {
        self.restyle_picked(|layer| layer.set_size(size), cx);
        let key = self.tool.key();
        let (min, max) = key.size_range();
        let style = self.defaults.get(key);
        self.set_style(
            AnnotationStyle {
                size: (size.round() as u32).clamp(min, max),
                ..style
            },
            cx,
        );
    }

    /// The canvas's mouse wheel: `notches` steps of the active tool's size.
    /// It goes through the toolbar's style controls, so it is saved like a
    /// slider move and comes back here as `set_size`.
    pub fn nudge_size(&mut self, notches: i32, cx: &mut Context<Self>) {
        let current = self.style().size;
        match &self.toolbar {
            Some(toolbar) => toolbar
                .style_controls
                .update(cx, |controls, cx| controls.nudge_size(current, notches, cx)),
            None => {
                let size = crate::annotation_style::wheel_size(self.tool.key(), current, notches);
                self.set_size(size, cx);
            }
        }
    }

    /// The last shape drawn with a line width stays picked on its display
    /// (invisibly: the canvas is broadcast), so the toolbar's colour and size
    /// fix it as well as setting up the next one. Only one display holds a
    /// pick: see `note_edit`.
    fn restyle_picked(&mut self, restyle: impl Fn(&mut Layer), cx: &mut Context<Self>) {
        for slot in &self.canvases {
            slot.view
                .update(cx, |canvas, cx| canvas.restyle_picked(&restyle, cx));
        }
    }

    fn set_style(&mut self, style: AnnotationStyle, cx: &mut Context<Self>) {
        let key = self.tool.key();
        if self.defaults.get(key) == style {
            return;
        }
        self.defaults.set(key, style);
        let defaults = self.defaults.clone();
        for slot in &self.canvases {
            let defaults = defaults.clone();
            slot.view
                .update(cx, |canvas, cx| canvas.set_defaults(defaults, cx));
        }
        cx.notify();
    }

    pub fn can_undo(&self, cx: &App) -> bool {
        self.canvases
            .iter()
            .any(|slot| slot.view.read(cx).layer.can_undo())
    }

    /// Undo the latest edit on any display.
    pub fn undo(&mut self, cx: &mut Context<Self>) {
        let undoable: Vec<DisplayId> = self
            .canvases
            .iter()
            .filter(|slot| slot.view.read(cx).layer.can_undo())
            .map(|slot| slot.display_id)
            .collect();
        let mut targets = pop_undo_group(&mut self.edit_log, |id| undoable.contains(&id));
        if targets.is_empty() {
            // Shapes that were never logged (e.g. a text commit on a display
            // that has since been rebuilt): fall back to any display with
            // something to undo.
            targets.extend(undoable.first().copied());
        }
        for slot in &self.canvases {
            if targets.contains(&slot.display_id) {
                slot.view.update(cx, |canvas, cx| canvas.undo(cx));
            }
        }
        cx.notify();
    }

    /// Clear every display as one undo step.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        let mut cleared = Vec::new();
        for slot in &self.canvases {
            if slot.view.update(cx, |canvas, cx| canvas.clear(cx)) {
                cleared.push(slot.display_id);
            }
        }
        if !cleared.is_empty() {
            push_edit(&mut self.edit_log, cleared);
        }
        cx.notify();
    }

    fn note_edit(&mut self, display_id: DisplayId, cx: &mut Context<Self>) {
        push_edit(&mut self.edit_log, vec![display_id]);
        // The newest shape is the one the toolbar restyles: a pick left on
        // another display goes.
        for slot in &self.canvases {
            if slot.display_id != display_id {
                slot.view.update(cx, |canvas, _| canvas.layer.deselect());
            }
        }
        cx.notify();
    }

    /// The highest step number on any display but `except`, so numbering
    /// continues across displays.
    fn step_floor(&self, except: gpui_kit::EntityId, cx: &App) -> u32 {
        self.canvases
            .iter()
            .filter(|slot| slot.view.entity_id() != except)
            .map(|slot| slot.view.read(cx).layer.max_step())
            .max()
            .unwrap_or(0)
    }

    /// Close every window. The strokes are gone with them: live drawing is
    /// ephemeral by design.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        if self.mode.is_drawing() {
            self.set_mode(LiveMode::PassThrough, cx);
        }
        self.closed = true;
        if let Some(toolbar) = self.toolbar.take() {
            // Through the style controls, never the toolbar view: the
            // toolbar's own Close button calls this while that view is
            // being updated.
            let pending = toolbar
                .style_controls
                .update(cx, |controls, _| controls.take_pending());
            persist_tool_defaults(&self.defaults, pending, cx);
            cx.defer(move |cx| {
                toolbar
                    .window
                    .update(cx, |_, window, _| native_window::close_window(window))
                    .ok();
            });
        }
        let windows: Vec<_> = self.canvases.drain(..).map(|slot| slot.window).collect();
        cx.defer(move |cx| {
            for window in windows {
                window
                    .update(cx, |_, window, _| native_window::close_window(window))
                    .ok();
            }
        });
        log::info!("live annotation: stopped");
        cx.emit(LiveEvent::Closed);
        cx.notify();
    }

    /// The canvas under the pointer takes the keyboard; the others only take
    /// the pointer.
    fn activate_canvas_under_cursor(&mut self, cx: &mut Context<Self>) {
        let under = native_window::display_under_cursor();
        let Some(slot) = self
            .canvases
            .iter()
            .find(|slot| Some(slot.display_id) == under)
            .or_else(|| self.canvases.first())
        else {
            return;
        };
        #[cfg(target_os = "macos")]
        native_window::activate_app_single_window();
        slot.window
            .update(cx, |canvas, window, cx| {
                window.activate_window();
                canvas.focus_handle.focus(window, cx);
            })
            .ok();
    }

    /// Keep the toolbar above the canvases after one was activated (Windows
    /// brings an activated topmost window to the top of the topmost band).
    fn raise_controls(&mut self, cx: &mut Context<Self>) {
        if let Some(toolbar) = &self.toolbar {
            toolbar
                .window
                .update(cx, |_, window, _| native_window::raise_topmost(window))
                .ok();
        }
        cx.emit(LiveEvent::CanvasActivated);
    }

    fn schedule_reconcile(&mut self, cx: &mut Context<Self>) {
        self.reconcile_generation = self.reconcile_generation.wrapping_add(1);
        let generation = self.reconcile_generation;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor().timer(RECONCILE_DELAY).await;
            this.update(cx, |this, cx| {
                if this.reconcile_generation == generation {
                    this.reconcile_displays(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Match the canvases to the connected displays: close the ones whose
    /// display is gone, reopen moved or resized ones with their strokes, and
    /// open canvases on new displays.
    fn reconcile_displays(&mut self, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        let displays: Vec<_> = cx
            .displays()
            .iter()
            .map(|display| (display.id(), display.bounds()))
            .collect();
        let plan = reconcile_plan(
            self.canvases
                .iter()
                .map(|slot| (slot.display_id, slot.bounds)),
            &displays,
        );
        if plan.is_noop() {
            return;
        }
        log::info!("live annotation: reconcile displays {displays:?}: {plan:?}");
        self.set_mode(LiveMode::PassThrough, cx);
        let mut reopen = Vec::new();
        let mut close = Vec::new();
        self.canvases.retain(|slot| {
            if plan.keep.contains(&slot.display_id) {
                return true;
            }
            if let Some(bounds) = plan.moved_bounds(slot.display_id) {
                reopen.push((
                    slot.display_id,
                    bounds,
                    Some(slot.view.read(cx).layer.clone()),
                ));
            }
            close.push(slot.window);
            false
        });
        reopen.extend(plan.added.iter().map(|&(id, bounds)| (id, bounds, None)));
        let session = cx.entity();
        cx.defer(move |cx| {
            for window in close {
                window
                    .update(cx, |_, window, _| native_window::close_window(window))
                    .ok();
            }
            for (display_id, bounds, layer) in reopen {
                open_canvas(&session, display_id, bounds, layer, cx);
            }
        });
        cx.notify();
    }

    fn add_canvas(&mut self, slot: CanvasSlot, cx: &mut Context<Self>) {
        let mode = self.mode;
        slot.window
            .update(cx, |canvas, window, cx| canvas.apply_mode(mode, window, cx))
            .ok();
        self.canvases.push(slot);
        cx.notify();
    }
}

/// Record one undo group, dropping the oldest past the limit.
fn push_edit(log: &mut Vec<Vec<DisplayId>>, group: Vec<DisplayId>) {
    if log.len() >= EDIT_LOG_LIMIT {
        log.remove(0);
    }
    log.push(group);
}

/// Pop the newest undo group that still has something to undo, and return
/// the displays in it that do. Groups whose displays were all undone by other
/// means (or are gone) are discarded on the way.
fn pop_undo_group(
    log: &mut Vec<Vec<DisplayId>>,
    can_undo: impl Fn(DisplayId) -> bool,
) -> Vec<DisplayId> {
    while let Some(group) = log.pop() {
        let targets: Vec<_> = group.into_iter().filter(|id| can_undo(*id)).collect();
        if !targets.is_empty() {
            return targets;
        }
    }
    Vec::new()
}

/// What a display change means for the canvases.
#[derive(Debug, Default, PartialEq)]
struct ReconcilePlan {
    keep: Vec<DisplayId>,
    moved: Vec<(DisplayId, Bounds<Pixels>)>,
    removed: Vec<DisplayId>,
    added: Vec<(DisplayId, Bounds<Pixels>)>,
}

impl ReconcilePlan {
    fn is_noop(&self) -> bool {
        self.moved.is_empty() && self.removed.is_empty() && self.added.is_empty()
    }

    fn moved_bounds(&self, id: DisplayId) -> Option<Bounds<Pixels>> {
        self.moved
            .iter()
            .find(|(moved, _)| *moved == id)
            .map(|(_, bounds)| *bounds)
    }
}

fn reconcile_plan(
    canvases: impl IntoIterator<Item = (DisplayId, Bounds<Pixels>)>,
    displays: &[(DisplayId, Bounds<Pixels>)],
) -> ReconcilePlan {
    let mut plan = ReconcilePlan::default();
    let mut seen = Vec::new();
    for (id, bounds) in canvases {
        seen.push(id);
        match displays.iter().find(|(display, _)| *display == id) {
            Some((_, now)) if *now == bounds => plan.keep.push(id),
            Some((_, now)) => plan.moved.push((id, *now)),
            None => plan.removed.push(id),
        }
    }
    plan.added = displays
        .iter()
        .filter(|(id, _)| !seen.contains(id))
        .copied()
        .collect();
    plan
}

fn open_canvas(
    session: &Entity<LiveSession>,
    display_id: DisplayId,
    bounds: Bounds<Pixels>,
    layer: Option<Layer>,
    cx: &mut App,
) {
    let (tool, defaults, excluded) = {
        let session = session.read(cx);
        (
            session.tool,
            session.defaults.clone(),
            session.scroll_capture,
        )
    };
    let layer = layer.unwrap_or_else(|| Layer::draw_only(defaults.clone()));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        focus: false,
        // macOS orders a shown window front before GPUI applies the
        // transparent background, flashing the screen white; the canvas is
        // pre-placed at zero alpha instead and revealed after its first frame.
        show: !cfg!(target_os = "macos"),
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: Some(display_id),
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let weak = session.downgrade();
    let opened = cx.open_window(options, move |window, cx| {
        cx.new(|cx| LiveCanvas::new(weak, display_id, layer, tool, defaults, window, cx))
    });
    let window = match opened {
        Ok(window) => window,
        Err(err) => {
            log::error!("live annotation: failed to open the canvas on {display_id:?}: {err:#}");
            return;
        }
    };
    let Ok(view) = window.entity(cx) else {
        return;
    };
    window
        .update(cx, |_, window, cx| {
            native_window::remove_window_border(window);
            native_window::set_click_through(window, true);
            if excluded {
                set_canvas_excluded(window, true);
            }
            #[cfg(target_os = "macos")]
            {
                use crate::native_window::{level, macos};
                macos::pre_place(window, cx, level::LIVE_CANVAS);
                macos::set_collection_behavior(window);
                native_window::after_presented_frame(window, cx, |window, _| {
                    macos::reveal_passive(window, level::LIVE_CANVAS);
                });
            }
            // Alt+F4 on an active canvas must not tear down one display.
            window.on_window_should_close(cx, |_, _| false);
        })
        .ok();
    let slot = CanvasSlot {
        display_id,
        bounds,
        window,
        view,
    };
    let orphan = session.update(cx, |session, cx| {
        if session.closed {
            return Some(slot.window);
        }
        session.add_canvas(slot, cx);
        None
    });
    if let Some(window) = orphan {
        window
            .update(cx, |_, window, _| native_window::close_window(window))
            .ok();
    }
}

/// Windows: keep a canvas out of captures while scroll capture stitches
/// frames. Canvases are content otherwise and must never stay excluded.
fn set_canvas_excluded(window: &mut Window, excluded: bool) {
    if excluded {
        native_window::exclude_from_capture(window);
    } else {
        native_window::include_in_capture(window);
    }
}

/// Where the toolbar went last on each display, for the rest of the app run.
#[derive(Default)]
struct ToolbarPlacements(HashMap<String, Point<Pixels>>);

impl Global for ToolbarPlacements {}

fn display_key(display: &dyn gpui_kit::PlatformDisplay) -> String {
    display
        .uuid()
        .map(|uuid| uuid.to_string())
        .unwrap_or_else(|_| format!("{:?}", display.id()))
}

/// The card's offset inside the toolbar window.
fn card_offset() -> Point<Pixels> {
    point(px(CARD_INSET_X), px(CARD_INSET_TOP))
}

/// The toolbar window's size for a card of `card` size.
fn toolbar_window_size(card: Size<Pixels>) -> Size<Pixels> {
    size(
        card.width + px(2. * CARD_INSET_X),
        card.height + px(CARD_INSET_TOP + CARD_INSET_BOTTOM),
    )
}

/// The toolbar window with its card at the top centre of the display under
/// the pointer, or where the user left it.
fn toolbar_bounds(display: &dyn gpui_kit::PlatformDisplay, cx: &App) -> Bounds<Pixels> {
    let card = size(px(LIVE_TOOLBAR_SIZE.0), px(LIVE_TOOLBAR_SIZE.1));
    let visible = display.visible_bounds();
    let remembered = cx
        .try_global::<ToolbarPlacements>()
        .and_then(|placements| placements.0.get(&display_key(display)).copied())
        .map(|offset| display.bounds().origin + offset + card_offset());
    let origin = remembered.unwrap_or_else(|| {
        point(
            visible.origin.x + (visible.size.width - card.width) / 2.,
            visible.origin.y + px(TOOLBAR_MARGIN),
        )
    });
    // Keep the card fully inside the usable area, e.g. after a resolution
    // change; the transparent room around it may stick out.
    let max_x = visible.origin.x + (visible.size.width - card.width).max(px(0.));
    let max_y = visible.origin.y + (visible.size.height - card.height).max(px(0.));
    let card_origin = point(
        origin.x.clamp(visible.origin.x, max_x),
        origin.y.clamp(visible.origin.y, max_y),
    );
    Bounds::new(card_origin - card_offset(), toolbar_window_size(card))
}

/// The toolbar's window and its style controls. The window root is gpui-kit's
/// `Root` (tooltips, the theme's font) with a transparent background, so the
/// card is all that shows.
#[derive(Clone)]
struct ToolbarWindow {
    window: AnyWindowHandle,
    style_controls: Entity<StyleControls>,
}

fn open_toolbar(session: &Entity<LiveSession>, cx: &mut App) -> Option<ToolbarWindow> {
    let under = native_window::display_under_cursor();
    let displays = cx.displays();
    let display = displays
        .iter()
        .find(|display| Some(display.id()) == under)
        .cloned()
        .or_else(|| cx.primary_display())?;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(toolbar_bounds(display.as_ref(), cx))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: false,
        is_minimizable: false,
        display_id: Some(display.id()),
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let session = session.clone();
    let (window, view) = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| LiveToolbar::new(session, window, cx))
    })
    .inspect_err(|err| log::error!("live annotation: failed to open the toolbar: {err:#}"))
    .ok()?;
    window
        .update(cx, |_, window, cx| {
            gpui_kit::base::Root::update(window, cx, |root, _, cx| {
                root.style().background = Some(gpui_kit::transparent_black().into());
                cx.notify();
            });
        })
        .ok();
    Some(ToolbarWindow {
        window,
        style_controls: view.read(cx).style_controls.clone(),
    })
}

pub struct LiveCanvas {
    session: WeakEntity<LiveSession>,
    display_id: DisplayId,
    layer: Layer,
    laser: LaserTrails,
    laser_style: Style,
    focus_handle: FocusHandle,
    drawing: bool,
    /// The layer revision the session last heard about.
    seen_revision: u64,
    /// When the pending laser repaint timer fires.
    wake_at: Option<Instant>,
    /// Mouse-wheel notches not yet turned into a size step (high-resolution
    /// wheels and touchpads send fractions of a notch).
    wheel_pending: f32,
    size: [f32; 2],
    _subscriptions: Vec<Subscription>,
}

impl LiveCanvas {
    fn new(
        session: WeakEntity<LiveSession>,
        display_id: DisplayId,
        mut layer: Layer,
        tool: Tool,
        defaults: AnnotationConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        layer.set_tool(tool);
        let laser_style = Style::from_config(defaults.get(Tool::Laser.key()));
        layer.set_defaults(defaults);
        let size = window.bounds().size;
        let subscriptions = vec![cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && this.drawing {
                let session = this.session.clone();
                cx.defer(move |cx| {
                    session
                        .update(cx, |session, cx| session.raise_controls(cx))
                        .ok();
                });
            }
        })];
        Self {
            session,
            display_id,
            seen_revision: layer.revision(),
            layer,
            laser: LaserTrails::default(),
            laser_style,
            focus_handle: cx.focus_handle(),
            drawing: false,
            wake_at: None,
            wheel_pending: 0.0,
            size: [size.width.as_f32(), size.height.as_f32()],
            _subscriptions: subscriptions,
        }
    }

    fn apply_mode(&mut self, mode: LiveMode, window: &mut Window, cx: &mut Context<Self>) {
        let drawing = mode.is_drawing();
        if !drawing {
            self.finish_gesture(cx);
        }
        if self.drawing != drawing {
            self.drawing = drawing;
            native_window::set_click_through(window, !drawing);
        }
        cx.notify();
    }

    /// Commit the text being typed and end any stroke or laser trail. Returns
    /// whether that changed what is on screen.
    fn finish_gesture(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = input::release(&mut self.layer);
        if self.layer.is_typing() {
            self.layer.commit();
            changed = true;
        }
        changed |= self.laser.end();
        self.after_edit(cx);
        if changed {
            cx.notify();
        }
        changed
    }

    fn set_tool(&mut self, tool: Tool, cx: &mut Context<Self>) {
        self.laser.end();
        self.layer.set_tool(tool);
        self.after_edit(cx);
        cx.notify();
    }

    fn restyle_picked(&mut self, restyle: &impl Fn(&mut Layer), cx: &mut Context<Self>) {
        if self.layer.selected().is_none() {
            return;
        }
        restyle(&mut self.layer);
        self.after_edit(cx);
        cx.notify();
    }

    fn set_defaults(&mut self, defaults: AnnotationConfig, cx: &mut Context<Self>) {
        self.laser_style = Style::from_config(defaults.get(Tool::Laser.key()));
        self.layer.set_defaults(defaults);
        cx.notify();
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        self.layer.undo();
        self.seen_revision = self.layer.revision();
        cx.notify();
    }

    fn clear(&mut self, cx: &mut Context<Self>) -> bool {
        self.laser.clear();
        let cleared = self.layer.clear_undoable();
        // Logged by the session as part of one Clear group.
        self.seen_revision = self.layer.revision();
        cx.notify();
        cleared
    }

    /// Tell the session about an undoable edit on this display.
    fn after_edit(&mut self, cx: &mut Context<Self>) {
        let revision = self.layer.revision();
        if revision == self.seen_revision {
            return;
        }
        self.seen_revision = revision;
        let session = self.session.clone();
        let display_id = self.display_id;
        cx.defer(move |cx| {
            session
                .update(cx, |session, cx| session.note_edit(display_id, cx))
                .ok();
        });
    }

    fn with_session(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut LiveSession, &mut Context<LiveSession>) + 'static,
    ) {
        let session = self.session.clone();
        cx.defer(move |cx| {
            session.update(cx, f).ok();
        });
    }

    fn local(position: Point<Pixels>) -> [f32; 2] {
        [position.x.as_f32(), position.y.as_f32()]
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.drawing {
            return;
        }
        self.focus_handle.focus(window, cx);
        let at = Self::local(event.position);
        if self.layer.tool() == Tool::Step
            && let Some(session) = self.session.upgrade()
        {
            let floor = session.read(cx).step_floor(cx.entity_id(), cx);
            self.layer.set_step_floor(floor);
        }
        if input::press(&mut self.layer, at, event.click_count >= 2) == Press::Ephemeral {
            self.laser.begin(at, Instant::now());
        }
        self.after_edit(cx);
        cx.stop_propagation();
        cx.notify();
    }

    /// While drawing, the wheel changes the active tool's size like the
    /// toolbar's slider (so it restyles the last stroke too). Wheel up is
    /// bigger.
    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.drawing {
            return;
        }
        cx.stop_propagation();
        let notches = match event.delta {
            ScrollDelta::Lines(lines) => lines.y / native_window::wheel_lines_per_notch(),
            ScrollDelta::Pixels(pixels) => pixels.y.as_f32() / WHEEL_PIXELS_PER_NOTCH,
        };
        let (steps, pending) = wheel_steps(self.wheel_pending, notches);
        self.wheel_pending = pending;
        if steps != 0 {
            self.with_session(cx, move |session, cx| session.nudge_size(steps, cx));
        }
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.drawing {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            // The release happened outside this window.
            let ended = self.laser.end() | input::release(&mut self.layer);
            if ended {
                self.after_edit(cx);
                cx.notify();
            }
            return;
        }
        let at = Self::local(event.position);
        let changed = if self.laser.is_drawing() {
            self.laser.extend(at, Instant::now())
        } else {
            input::drag(&mut self.layer, at, self.size)
        };
        if changed {
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let ended = self.laser.end() | input::release(&mut self.layer);
        if ended {
            self.after_edit(cx);
            cx.notify();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        if self.layer.is_typing() {
            if let Some(key) = input::text_key(stroke) {
                input::apply_text_key(&mut self.layer, key);
                self.after_edit(cx);
            } else if input::is_undo_key(stroke) {
                // Undo while typing drops the draft on this display only.
                self.layer.undo();
            } else {
                return;
            }
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if input::is_undo_key(stroke) {
            self.with_session(cx, |session, cx| session.undo(cx));
            cx.stop_propagation();
        } else if input::is_plain(stroke) && stroke.key == "escape" {
            // Esc never clears or closes: it hands the screen back.
            self.with_session(cx, |session, cx| {
                session.set_mode(LiveMode::PassThrough, cx)
            });
            cx.stop_propagation();
        }
    }

    /// Repaint while a laser trail fades; while points are merely held, one
    /// timer for when the oldest starts fading; nothing when idle.
    fn schedule_laser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.laser.prune(now);
        match self.laser.next_change(now) {
            Some(delay) if delay.is_zero() => window.request_animation_frame(),
            Some(delay) => {
                let due = now + delay;
                if self.wake_at.is_some_and(|at| at <= due && at > now) {
                    return;
                }
                self.wake_at = Some(due);
                cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                    cx.background_executor().timer(delay).await;
                    this.update(cx, |this, cx| {
                        if this.wake_at == Some(due) {
                            this.wake_at = None;
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
            }
            None => self.wake_at = None,
        }
    }
}

impl Render for LiveCanvas {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.schedule_laser(window, cx);
        let layer = self.layer.clone();
        let laser = self.laser.clone();
        let laser_style = self.laser_style;
        let typing = layer.is_typing();
        let focus = self.focus_handle.clone();
        let entity = cx.entity();
        div()
            .id("live-canvas")
            .key_context(CANVAS_CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .when(self.drawing, |this| {
                this.cursor(if typing {
                    CursorStyle::IBeam
                } else {
                    CursorStyle::Crosshair
                })
            })
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        let mut mosaics = annotate::MosaicCache::default();
                        annotate::paint_layer(
                            &layer,
                            bounds.origin,
                            1.0,
                            None,
                            &mut mosaics,
                            window,
                            cx,
                        );
                        laser.paint(bounds.origin, laser_style, Instant::now(), window);
                        if typing {
                            window.handle_input(
                                &focus,
                                ElementInputHandler::new(bounds, entity),
                                cx,
                            );
                        }
                    },
                )
                .size_full(),
            )
    }
}

impl EntityInputHandler for LiveCanvas {
    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        actual_range: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        input::ime_text_for_range(&self.layer, range_utf16, actual_range)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        input::ime_selection(&self.layer)
    }

    fn marked_text_range(
        &self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        self.layer.marked_text_range()
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.layer.unmark_text();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.layer.replace_text(range_utf16, text);
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        _: Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.layer.replace_and_mark_text(range_utf16, new_text);
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        input::ime_caret_bounds(&self.layer, element_bounds.origin, 1.0)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

pub struct LiveToolbar {
    session: Entity<LiveSession>,
    style_controls: Entity<StyleControls>,
    /// The row's laid-out bounds from the last frame.
    measured: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The window size the row last asked for, so it is corrected only once
    /// per change.
    fitted: Option<Size<Pixels>>,
    /// Whether the pointer is on the card.
    card_hovered: bool,
    /// The part of the window that last took the mouse (`None`: all of it).
    hit_area: Option<Option<Bounds<Pixels>>>,
    _subscriptions: Vec<Subscription>,
}

impl LiveToolbar {
    fn new(session: Entity<LiveSession>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        native_window::exclude_from_capture(window);
        native_window::make_non_activating(window);
        native_window::remove_window_border(window);
        native_window::remove_window_shadow(window);
        #[cfg(target_os = "macos")]
        crate::native_window::macos::set_collection_behavior(window);
        let (defaults, tool) = {
            let session = session.read(cx);
            (session.defaults.clone(), session.tool)
        };
        let style_controls = cx.new(|cx| StyleControls::new(&defaults, tool, window, cx));
        let subscriptions = vec![
            cx.observe(&session, |_, _, cx| cx.notify()),
            cx.subscribe(
                &style_controls,
                |this, _, event: &StyleEvent, cx| match *event {
                    StyleEvent::Color(color) => this
                        .session
                        .update(cx, |session, cx| session.set_color(color, cx)),
                    StyleEvent::Size(size) => this
                        .session
                        .update(cx, |session, cx| session.set_size(size, cx)),
                    StyleEvent::Persist(tools) => {
                        let defaults = this.session.read(cx).defaults.clone();
                        persist_tool_defaults(&defaults, tools, cx);
                    }
                },
            ),
            cx.observe_window_bounds(window, |_, window, cx| {
                remember_toolbar_position(window, cx)
            }),
        ];
        Self {
            session,
            style_controls,
            measured: Rc::new(Cell::new(None)),
            fitted: None,
            card_hovered: false,
            hit_area: None,
            _subscriptions: subscriptions,
        }
    }

    /// Size the window to the row it laid out: `LIVE_TOOLBAR_SIZE` is only a
    /// guess, and the card has to sit at the same offset from every edge.
    fn fit_window(&mut self, window: &mut Window) {
        let Some(row) = self.measured.get() else {
            return;
        };
        // The card's 1 px border on each side.
        let wanted = toolbar_window_size(size(
            (row.size.width + px(2.)).ceil(),
            (row.size.height + px(2.)).ceil(),
        ));
        let current = window.bounds().size;
        if self.fitted != Some(wanted) && current != wanted {
            log::info!(
                "live annotation: toolbar row {:?} -> window {:?} (was {:?})",
                row.size,
                wanted,
                current
            );
            window.resize(wanted);
        }
        self.fitted = Some(wanted);
        self.apply_hit_area(wanted, row.size.height + px(2.), window);
    }

    /// Windows gives the whole window rectangle the mouse, transparent room
    /// included. Only the card and its shadow take it, then, and the tooltip
    /// room below only while the pointer is on the card, where the tooltips
    /// come from.
    fn apply_hit_area(
        &mut self,
        window_size: Size<Pixels>,
        card_height: Pixels,
        window: &mut Window,
    ) {
        let area = (!self.card_hovered).then(|| {
            Bounds::new(
                point(px(0.), px(0.)),
                size(
                    window_size.width,
                    px(CARD_INSET_TOP) + card_height + px(CARD_SHADOW_BELOW),
                ),
            )
        });
        if self.hit_area != Some(area) {
            self.hit_area = Some(area);
            native_window::set_hit_area(window, area);
        }
    }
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

fn remember_toolbar_position(window: &mut Window, cx: &mut App) {
    let Some(display) = window.display(cx) else {
        return;
    };
    let offset = window.bounds().origin - display.bounds().origin;
    let key = display_key(display.as_ref());
    cx.default_global::<ToolbarPlacements>()
        .0
        .insert(key, offset);
}

/// A button label naming the live drawing shortcut too, when one is bound.
fn with_shortcut(label: impl Into<String>, cx: &App) -> String {
    let label = label.into();
    let keys = crate::hotkey::label(&AppSettings::get(cx).hotkeys.live_annotation);
    if keys.is_empty() {
        label
    } else {
        format!("{label} · {keys}")
    }
}

impl Render for LiveToolbar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (mode, tool, style) = {
            let session = self.session.read(cx);
            (session.mode, session.tool, session.style())
        };
        let can_undo = self.session.read(cx).can_undo(cx);
        self.style_controls.update(cx, |controls, cx| {
            controls.sync(tool, style, true, window, cx)
        });
        let entity = cx.entity();
        window.on_next_frame(move |window, cx| {
            entity.update(cx, |this, _| this.fit_window(window));
        });
        let theme = cx.theme().clone();

        let grip = div()
            .id("live-move")
            .h(px(24.))
            .w(px(14.))
            .flex()
            .items_center()
            .justify_center()
            .text_color(theme.muted_foreground)
            .cursor(CursorStyle::OpenHand)
            .child(gpui_kit::component::Icon::new(LucideIcon::GripVertical).size_3p5())
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                cx.stop_propagation();
                native_window::begin_drag(window);
            });
        // The pointer is a tool like the drawing ones, first in their group:
        // it is click-through, and its highlight is the only mode indicator.
        let toolbar = Toolbar::new("live-tools").content(grip).child(
            capture_toolbar::toolbar_button(
                "live-pointer",
                LucideIcon::MousePointer2,
                with_shortcut(t!("live.tool.pointer"), cx),
                !mode.is_drawing(),
                false,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.session.update(cx, |session, cx| {
                    session.set_mode(LiveMode::PassThrough, cx)
                });
            })),
        );
        let select_session = self.session.clone();
        let undo_session = self.session.clone();
        let clear_session = self.session.clone();
        let toolbar = capture_toolbar::append_annotation_tools(
            toolbar,
            "live",
            &Tool::LIVE,
            mode.is_drawing().then_some(tool),
            can_undo,
            false,
            Some(StyleControls::render_inline(
                &self.style_controls,
                "live-style",
                tool,
                style.size,
                &theme,
                cx,
            )),
            &theme,
            move |tool, _, _, cx| {
                select_session.update(cx, |session, cx| session.set_tool(tool, cx));
            },
            move |_, _, cx| undo_session.update(cx, |session, cx| session.undo(cx)),
            move |_, _, cx| clear_session.update(cx, |session, cx| session.clear(cx)),
        )
        .content(capture_toolbar::toolbar_divider(&theme))
        .child(
            capture_toolbar::toolbar_button(
                "live-close",
                IconName::Close,
                t!("live.stop").to_string(),
                false,
                false,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.session.update(cx, |session, cx| session.close(cx));
            })),
        );

        let measured = self.measured.clone();
        // The same card and row as every other annotation toolbar, at a fixed
        // offset in a transparent window that `fit_window` keeps at the row's
        // size plus the room for the shadow and tooltips.
        let card = capture_toolbar::toolbar_card(&theme)
            .id("live-toolbar")
            .flex_none()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if this.card_hovered != *hovered {
                    this.card_hovered = *hovered;
                    cx.notify();
                }
            }))
            .child(
                div().relative().flex_none().child(toolbar).child(
                    canvas(
                        move |bounds, _, _| measured.set(Some(bounds)),
                        |_, _, _, _| (),
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                ),
            );
        div()
            .size_full()
            .flex()
            .items_start()
            .pl(px(CARD_INSET_X))
            .pt(px(CARD_INSET_TOP))
            .child(card)
    }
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

    fn id(value: u64) -> DisplayId {
        DisplayId::new(value)
    }

    fn bounds(x: f32, width: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(0.)), size(px(width), px(900.)))
    }

    #[test]
    fn modes_toggle_both_ways() {
        assert_eq!(LiveMode::Drawing.toggled(), LiveMode::PassThrough);
        assert_eq!(LiveMode::PassThrough.toggled(), LiveMode::Drawing);
        assert!(LiveMode::Drawing.is_drawing());
        assert!(!LiveMode::PassThrough.is_drawing());
    }

    #[test]
    fn undo_follows_the_latest_edit_across_displays() {
        let mut log = Vec::new();
        push_edit(&mut log, vec![id(1)]);
        push_edit(&mut log, vec![id(2)]);
        push_edit(&mut log, vec![id(1)]);
        assert_eq!(pop_undo_group(&mut log, |_| true), [id(1)]);
        assert_eq!(pop_undo_group(&mut log, |_| true), [id(2)]);
        assert_eq!(pop_undo_group(&mut log, |_| true), [id(1)]);
        assert!(pop_undo_group(&mut log, |_| true).is_empty());
    }

    #[test]
    fn undo_skips_displays_with_nothing_left() {
        let mut log = vec![vec![id(1)], vec![id(2)], vec![id(3)]];
        // Display 3 was unplugged and display 2 already undone by hand.
        assert_eq!(
            pop_undo_group(&mut log, |display| display == id(1)),
            [id(1)]
        );
        assert!(log.is_empty());
    }

    #[test]
    fn a_clear_on_several_displays_is_one_undo_step() {
        let mut log = Vec::new();
        push_edit(&mut log, vec![id(1)]);
        push_edit(&mut log, vec![id(1), id(2)]);
        assert_eq!(pop_undo_group(&mut log, |_| true), [id(1), id(2)]);
        assert_eq!(log.len(), 1);
    }

    #[test]
    fn the_edit_log_is_bounded() {
        let mut log = Vec::new();
        for ix in 0..EDIT_LOG_LIMIT as u64 + 10 {
            push_edit(&mut log, vec![id(ix)]);
        }
        assert_eq!(log.len(), EDIT_LOG_LIMIT);
        assert_eq!(log[0], [id(10)]);
    }

    #[test]
    fn reconcile_keeps_moves_drops_and_adds_canvases() {
        let canvases = [
            (id(1), bounds(0., 1440.)),
            (id(2), bounds(1440., 1920.)),
            (id(3), bounds(3360., 1280.)),
        ];
        let displays = [
            (id(1), bounds(0., 1440.)),
            (id(2), bounds(1440., 2560.)),
            (id(4), bounds(4000., 800.)),
        ];
        let plan = reconcile_plan(canvases, &displays);
        assert_eq!(plan.keep, [id(1)]);
        assert_eq!(plan.moved, [(id(2), bounds(1440., 2560.))]);
        assert_eq!(plan.removed, [id(3)]);
        assert_eq!(plan.added, [(id(4), bounds(4000., 800.))]);
        assert!(!plan.is_noop());
        assert!(reconcile_plan(canvases[..1].to_vec(), &displays[..1]).is_noop());
    }
}
