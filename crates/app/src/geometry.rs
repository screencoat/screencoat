//! Logical viewport coordinates, independent of monitor scale.
use gpui_kit::{Bounds, Pixels, Size, point, px};

/// Rescale a content origin around the point that must remain stationary.
pub(crate) fn zoom_origin(origin: Pixels, anchor: Pixels, ratio: f32) -> Pixels {
    anchor - (anchor - origin) * ratio
}

pub(crate) enum BarPlacement {
    Recording,
    Scroll { expanded_height: Pixels },
}

/// Selection is display-local. Return a global window origin for GPUI.
/// Reserve the expanded scroll controls and leave the sides for the preview.
pub(crate) fn bar_bounds(
    display: Bounds<Pixels>,
    selection: Bounds<Pixels>,
    bar: Size<Pixels>,
    placement: BarPlacement,
) -> Bounds<Pixels> {
    let gap = px(8.);
    let height = match placement {
        BarPlacement::Recording => bar.height,
        BarPlacement::Scroll { expanded_height } => expanded_height.max(bar.height),
    };
    let sides = matches!(placement, BarPlacement::Recording);
    let right = selection.origin.x + selection.size.width;
    let bottom = selection.origin.y + selection.size.height;
    let aligned = if right >= bar.width {
        right - bar.width
    } else {
        selection.origin.x
    };
    let inside = bottom - gap - height;
    let (x, y) = if bottom + gap + height <= display.size.height {
        (aligned, bottom + gap)
    } else if selection.origin.y >= bar.height + gap {
        (aligned, selection.origin.y - gap - bar.height)
    } else if sides && right + gap + bar.width <= display.size.width {
        (right + gap, inside)
    } else if sides && selection.origin.x >= bar.width + gap {
        (selection.origin.x - gap - bar.width, inside)
    } else {
        (aligned, inside)
    };
    let x = x.min(display.size.width - bar.width).max(px(0.));
    let y = y.min(display.size.height - height).max(px(0.));
    Bounds::new(display.origin + point(x, y), bar)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::size;
    #[test]
    fn small_display_does_not_push_controls_past_its_origin() {
        let display = Bounds::new(point(px(-100.), px(10.)), size(px(100.), px(40.)));
        let selection = Bounds::new(point(px(0.), px(0.)), display.size);
        let bar = size(px(312.), px(44.));
        assert_eq!(
            bar_bounds(display, selection, bar, BarPlacement::Recording).origin,
            display.origin
        );
    }
    #[test]
    fn tall_recording_uses_free_space_on_the_side() {
        let display = Bounds::new(point(px(-1000.), px(20.)), size(px(1000.), px(800.)));
        let selection = Bounds::new(point(px(0.), px(0.)), size(px(500.), px(800.)));
        let bar = bar_bounds(
            display,
            selection,
            size(px(312.), px(44.)),
            BarPlacement::Recording,
        );
        assert_eq!(bar.origin, point(px(-492.), px(768.)));
    }
}
