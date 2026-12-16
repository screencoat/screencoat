//! Host-agnostic pointer, keyboard and IME handling for an annotation
//! [`Layer`].
//!
//! Every view that hosts a layer (the capture overlay, scroll annotation, the
//! image editor, the live drawing canvas) maps its window events to
//! layer-local logical points and calls these, so the press order, the text
//! keys and the IME answers stay the same everywhere.

use std::ops::Range;

use gpui_kit::{Bounds, Keystroke, Pixels, Point, UTF16Selection, point, px, size};

use super::{EditStart, Layer};

/// What a press on existing annotations landed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// Empty space: the pick was cleared.
    None,
    /// A shape was picked and is now being dragged.
    Shape,
    /// A resize handle of the picked shape is being dragged.
    Handle,
    /// A text annotation was reopened for editing.
    Text,
}

/// What a press started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// An existing annotation was picked, grabbed or reopened.
    Picked(Pick),
    /// Empty canvas: a new shape (or text draft) was started with the armed tool.
    Draw,
    /// The armed tool is ephemeral (the laser): the host tracks the gesture
    /// itself and the layer only finished whatever was in progress.
    Ephemeral,
}

/// Pick an annotation, grab one of its handles, or reopen a text annotation
/// for editing. Picking is independent of the armed tool. A double click on
/// text reopens it; otherwise a handle of the picked shape wins (its corner can
/// stick out past the shape or sit under a newer shape), then the topmost shape
/// under the pointer. A picked shape starts moving right away, so
/// press-and-drag works in one gesture.
pub fn pick(layer: &mut Layer, at: [f32; 2], double_click: bool) -> Pick {
    if double_click && layer.begin_text_edit(at[0], at[1]) {
        return Pick::Text;
    }
    match layer.begin_edit(at[0], at[1]) {
        EditStart::Handle => Pick::Handle,
        EditStart::Shape => Pick::Shape,
        EditStart::None => Pick::None,
    }
}

/// A primary-button press: pick first, and only draw on empty canvas. A
/// draw-only layer never picks, and an ephemeral tool never draws into the
/// layer.
pub fn press(layer: &mut Layer, at: [f32; 2], double_click: bool) -> Press {
    if !layer.is_draw_only() && !layer.tool().is_ephemeral() {
        let picked = pick(layer, at, double_click);
        if picked != Pick::None {
            return Press::Picked(picked);
        }
    }
    // Also commits an open text draft and ends a stale gesture.
    layer.pointer_down(at[0], at[1]);
    if layer.tool().is_ephemeral() {
        Press::Ephemeral
    } else {
        Press::Draw
    }
}

/// Follow the pointer: move or resize the picked shape (kept inside
/// `viewport`), or extend the shape being drawn. Returns whether anything
/// changed, so the host only repaints when it must.
pub fn drag(layer: &mut Layer, at: [f32; 2], viewport: [f32; 2]) -> bool {
    if layer.is_editing() {
        layer.drag_edit(at[0], at[1], viewport)
    } else if layer.is_dragging() {
        layer.pointer_move(at[0], at[1]);
        true
    } else {
        false
    }
}

/// Finish the gesture started by [`press`]. Returns whether anything was in
/// progress. A text draft stays open for typing.
pub fn release(layer: &mut Layer) -> bool {
    if layer.is_editing() {
        layer.end_edit();
        true
    } else if layer.is_dragging() {
        layer.pointer_up();
        true
    } else {
        false
    }
}

/// A key press that edits the open text draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKey<'a> {
    Backspace,
    Commit,
    Cancel,
    Insert(&'a str),
}

/// No modifier at all, the way tool and delete keys must be pressed.
pub fn is_plain(stroke: &Keystroke) -> bool {
    let modifiers = &stroke.modifiers;
    !modifiers.control
        && !modifiers.platform
        && !modifiers.function
        && !modifiers.alt
        && !modifiers.shift
}

/// Backspace or Delete without modifiers: removes the picked shape.
pub fn is_delete_key(stroke: &Keystroke) -> bool {
    is_plain(stroke) && matches!(stroke.key.as_str(), "backspace" | "delete")
}

/// Cmd+Z on macOS, Ctrl+Z elsewhere, for hosts without a key binding for
/// undo (the live drawing canvas).
pub fn is_undo_key(stroke: &Keystroke) -> bool {
    let modifiers = &stroke.modifiers;
    let secondary = if cfg!(target_os = "macos") {
        modifiers.platform && !modifiers.control
    } else {
        modifiers.control && !modifiers.platform
    };
    secondary && !modifiers.alt && !modifiers.shift && stroke.key == "z"
}

/// Classify a key press while a text draft is open. Shortcuts (Ctrl / Cmd /
/// Fn) are left to the host's key bindings, and control characters are never
/// typed into the annotation.
pub fn text_key(stroke: &Keystroke) -> Option<TextKey<'_>> {
    let modifiers = &stroke.modifiers;
    if modifiers.control || modifiers.platform || modifiers.function {
        return None;
    }
    match stroke.key.as_str() {
        "backspace" | "delete" => Some(TextKey::Backspace),
        "enter" => Some(TextKey::Commit),
        "escape" => Some(TextKey::Cancel),
        _ => stroke
            .key_char
            .as_deref()
            .filter(|text| !text.is_empty() && text.chars().all(|c| !c.is_control()))
            .map(TextKey::Insert),
    }
}

pub fn apply_text_key(layer: &mut Layer, key: TextKey<'_>) {
    match key {
        TextKey::Backspace => layer.backspace(),
        TextKey::Commit => layer.commit(),
        TextKey::Cancel => layer.cancel_draft(),
        TextKey::Insert(text) => layer.insert_text(text),
    }
}

/// `EntityInputHandler::text_for_range` for the open text draft.
pub fn ime_text_for_range(
    layer: &Layer,
    range_utf16: Range<usize>,
    actual_range: &mut Option<Range<usize>>,
) -> Option<String> {
    let (text, range) = layer.text_for_range(range_utf16)?;
    *actual_range = Some(range);
    Some(text)
}

/// `EntityInputHandler::selected_text_range`: the caret always sits at the end
/// of the draft.
pub fn ime_selection(layer: &Layer) -> Option<UTF16Selection> {
    let end = layer.text_length_utf16()?;
    Some(UTF16Selection {
        range: end..end,
        reversed: false,
    })
}

/// `EntityInputHandler::bounds_for_range`: where the IME candidate window
/// anchors, given the window position of the layer's origin and the host zoom.
pub fn ime_caret_bounds(layer: &Layer, origin: Point<Pixels>, zoom: f32) -> Option<Bounds<Pixels>> {
    let at = layer.draft_origin()?;
    let font_size = layer.draft_style().map_or(16.0, |style| style.size) * zoom;
    Some(Bounds::new(
        point(origin.x + px(at[0] * zoom), origin.y + px(at[1] * zoom)),
        size(px(1.), px(font_size)),
    ))
}

#[cfg(test)]
mod tests {
    use snapit_store::AnnotationConfig;

    use super::*;
    use crate::annotate::Tool;

    fn rect(layer: &mut Layer, from: [f32; 2], to: [f32; 2]) {
        layer.set_tool(Tool::Rect);
        assert_eq!(press(layer, from, false), Press::Draw);
        assert!(drag(layer, to, [400.0, 400.0]));
        assert!(release(layer));
    }

    fn keystroke(key: &'static str, key_char: Option<&str>) -> Keystroke {
        let mut stroke = Keystroke::parse(key).expect("valid keystroke");
        stroke.key_char = key_char.map(str::to_string);
        stroke
    }

    #[test]
    fn a_press_on_empty_canvas_draws_with_the_armed_tool() {
        let mut layer = Layer::default();
        rect(&mut layer, [10.0, 10.0], [60.0, 50.0]);
        assert_eq!(layer.committed().len(), 1);
        assert!(!release(&mut layer), "nothing left in progress");
    }

    #[test]
    fn the_picked_shapes_handle_wins_over_a_newer_shape_on_top() {
        let mut layer = Layer::default();
        rect(&mut layer, [0.0, 0.0], [100.0, 100.0]);
        // Drawn from far away back towards the first one, so the press that
        // starts it lands on empty canvas.
        rect(&mut layer, [150.0, 150.0], [97.0, 97.0]);
        // Pick the older rectangle by its left edge.
        assert!(layer.select_at(0.0, 50.0));
        let older = layer.selected();
        // Its bottom-right handle sits on the newer rectangle's border, where
        // a plain topmost-shape pick would grab the newer one.
        let mut topmost = layer.clone();
        assert!(topmost.select_at(100.0, 100.0));
        assert_ne!(topmost.selected(), older);
        assert_eq!(
            press(&mut layer, [100.0, 100.0], false),
            Press::Picked(Pick::Handle)
        );
        assert_eq!(layer.selected(), older);
        assert!(release(&mut layer));
    }

    #[test]
    fn a_double_click_reopens_text_instead_of_drawing() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Text);
        assert_eq!(press(&mut layer, [20.0, 20.0], false), Press::Draw);
        apply_text_key(&mut layer, TextKey::Insert("Hi"));
        apply_text_key(&mut layer, TextKey::Commit);
        assert_eq!(layer.committed().len(), 1);
        assert_eq!(
            press(&mut layer, [22.0, 26.0], true),
            Press::Picked(Pick::Text)
        );
        assert!(layer.is_typing());
        assert_eq!(layer.draft_text(), Some("Hi"));
    }

    #[test]
    fn a_draw_only_layer_draws_over_existing_shapes() {
        let mut layer = Layer::draw_only(AnnotationConfig::default());
        rect(&mut layer, [0.0, 0.0], [100.0, 100.0]);
        assert_eq!(layer.selected(), Some(0), "the last stroke stays picked");
        let first = format!("{:?}", layer.committed()[0]);
        // A press right on the first rectangle's edge (even while it is
        // picked) starts a second one instead of moving it.
        rect(&mut layer, [0.0, 50.0], [40.0, 90.0]);
        assert_eq!(layer.committed().len(), 2);
        assert_eq!(format!("{:?}", layer.committed()[0]), first);
        assert_eq!(layer.selected(), Some(1));
    }

    #[test]
    fn the_laser_never_reaches_the_layer() {
        let mut layer = Layer::draw_only(AnnotationConfig::default());
        layer.set_tool(Tool::Text);
        press(&mut layer, [10.0, 10.0], false);
        apply_text_key(&mut layer, TextKey::Insert("Hi"));
        let revision = layer.revision();
        layer.set_tool(Tool::Laser);
        assert_eq!(press(&mut layer, [50.0, 50.0], false), Press::Ephemeral);
        assert!(!layer.is_typing(), "the open text draft was committed");
        assert_eq!(layer.committed().len(), 1);
        assert!(!drag(&mut layer, [80.0, 80.0], [400.0, 400.0]));
        assert!(!release(&mut layer));
        assert_eq!(layer.committed().len(), 1);
        assert_eq!(layer.revision(), revision + 1, "only the text commit");
    }

    #[test]
    fn drag_reports_no_change_when_nothing_is_in_progress() {
        let mut layer = Layer::default();
        assert!(!drag(&mut layer, [5.0, 5.0], [100.0, 100.0]));
    }

    #[test]
    fn text_keys_ignore_shortcuts_and_control_characters() {
        assert_eq!(text_key(&keystroke("enter", None)), Some(TextKey::Commit));
        assert_eq!(text_key(&keystroke("escape", None)), Some(TextKey::Cancel));
        assert_eq!(
            text_key(&keystroke("backspace", None)),
            Some(TextKey::Backspace)
        );
        assert_eq!(
            text_key(&keystroke("a", Some("a"))),
            Some(TextKey::Insert("a"))
        );
        assert_eq!(text_key(&keystroke("ctrl-a", Some("a"))), None);
        assert_eq!(text_key(&keystroke("tab", Some("\t"))), None);
    }

    #[test]
    fn undo_uses_the_platform_modifier() {
        let (undo, other) = if cfg!(target_os = "macos") {
            ("cmd-z", "ctrl-z")
        } else {
            ("ctrl-z", "cmd-z")
        };
        assert!(is_undo_key(&keystroke(undo, None)));
        assert!(!is_undo_key(&keystroke(other, None)));
        assert!(!is_undo_key(&keystroke("z", Some("z"))));
        let redo = if cfg!(target_os = "macos") {
            "cmd-shift-z"
        } else {
            "ctrl-shift-z"
        };
        assert!(!is_undo_key(&keystroke(redo, None)));
    }

    #[test]
    fn delete_needs_a_plain_key() {
        assert!(is_delete_key(&keystroke("delete", None)));
        assert!(is_delete_key(&keystroke("backspace", None)));
        assert!(!is_delete_key(&keystroke("shift-delete", None)));
    }

    #[test]
    fn the_ime_caret_follows_the_draft_and_the_zoom() {
        let mut layer = Layer::default();
        layer.set_tool(Tool::Text);
        press(&mut layer, [10.0, 20.0], false);
        let at = layer.draft_origin().expect("text draft");
        let caret = ime_caret_bounds(&layer, point(px(100.0), px(50.0)), 2.0).unwrap();
        assert_eq!(caret.origin.x, px(100.0 + at[0] * 2.0));
        assert_eq!(caret.origin.y, px(50.0 + at[1] * 2.0));
        let font = layer.draft_style().unwrap().size;
        assert_eq!(caret.size.height, px(font * 2.0));
        assert_eq!(ime_selection(&layer).unwrap().range, 0..0);
    }
}
