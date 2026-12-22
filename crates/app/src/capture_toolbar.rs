//! Shared floating toolbar building blocks for capture, scrolling-capture
//! annotation, scroll control bar and live drawing.
//!
//! Every annotation host shows the same swatches and size slider. Image
//! overlays can also host the custom colour popover and delete a picked shape.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _, Sizable as _, Theme,
    button::{Button, ButtonVariants as _},
    color_picker::{ColorPicker, ColorPickerState},
    h_flex,
    slider::{Slider, SliderState},
    toolbar::Toolbar,
};
use gpui_kit::{
    App, ClickEvent, Div, ElementId, Entity, Hsla, InteractiveElement as _, MouseButton, ObjectFit,
    ParentElement as _, Pixels, RenderImage, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, Window, div, img, prelude::FluentBuilder as _, px, rgb,
};

use crate::annotate::{self, Surface, Tool};

/// How a tool appears on a toolbar: element-id slug, icon and label key.
#[derive(Clone, Copy, Debug)]
pub struct ToolDescriptor {
    pub slug: &'static str,
    pub icon: LucideIcon,
    pub label_key: &'static str,
}

/// Exhaustive, so a new [`Tool`] cannot ship without its toolbar button.
pub fn descriptor(tool: Tool) -> ToolDescriptor {
    let (slug, icon, label_key) = match tool {
        Tool::Rect => ("rect", LucideIcon::Square, "overlay.tool.rect"),
        Tool::Arrow => ("arrow", LucideIcon::ArrowUpRight, "overlay.tool.arrow"),
        Tool::Line => ("line", LucideIcon::Minus, "overlay.tool.line"),
        Tool::Pen => ("pen", LucideIcon::Pencil, "overlay.tool.pen"),
        Tool::Highlighter => (
            "highlighter",
            LucideIcon::Highlighter,
            "overlay.tool.highlighter",
        ),
        Tool::Mosaic => ("mosaic", LucideIcon::Grid3x3, "overlay.tool.mosaic"),
        Tool::Text => ("text", LucideIcon::Type, "overlay.tool.text"),
        Tool::Step => ("step", LucideIcon::ListOrdered, "overlay.tool.step"),
        Tool::Laser => ("laser", LucideIcon::WandSparkles, "overlay.tool.laser"),
    };
    ToolDescriptor {
        slug,
        icon,
        label_key,
    }
}

/// Localized tooltips and accessibility labels for the trailing export actions.
pub struct ExportActionLabels {
    pub ocr: String,
    pub pin: String,
    pub save: String,
    pub cancel: String,
    pub copy: String,
}

impl ExportActionLabels {
    /// Standard screenshot overlay labels.
    pub fn overlay() -> Self {
        Self {
            ocr: t!("overlay.ocr").to_string(),
            pin: t!("overlay.pin").to_string(),
            save: t!("overlay.save").to_string(),
            cancel: t!("overlay.cancel").to_string(),
            copy: t!("overlay.copy").to_string(),
        }
    }

    /// Scrolling-capture bar labels (copy/save/cancel carry scroll shortcut hints).
    pub fn scroll() -> Self {
        Self {
            ocr: t!("overlay.ocr").to_string(),
            pin: t!("overlay.pin").to_string(),
            save: t!("scroll.save_hint").to_string(),
            cancel: t!("scroll.cancel_hint").to_string(),
            copy: t!("scroll.copy_hint").to_string(),
        }
    }
}

/// Converts a GPUI `Hsla` color into an opaque `0xRRGGBB` annotation color.
pub fn color_to_rgb(color: Hsla) -> u32 {
    let rgba = color.to_rgb();
    let channel = |value: f32| (value.clamp(0., 1.) * 255.).round() as u32;
    (channel(rgba.r) << 16) | (channel(rgba.g) << 8) | channel(rgba.b)
}

pub const HEIGHT: f32 = 40.;
const BUTTON: f32 = 28.;
const GAP: f32 = 2.;
const GRIP: f32 = 20.;
const PADDING: f32 = 5.;
const DIVIDER: f32 = 5.;
const SWATCH: f32 = 18.;
const SWATCH_GAP: f32 = 2.;
const SWATCHES: f32 = (SWATCH + SWATCH_GAP) * annotate::COLORS.len() as f32 - SWATCH_GAP;
const COLOR_SLOT: f32 = SWATCHES + STYLE_GAP + PICKER;
const STYLE_GAP: f32 = 6.;
const SLIDER_WIDTH: f32 = 76.;
const VALUE_WIDTH: f32 = 36.;
const PICKER: f32 = 20.;
const DELETE: f32 = 24.;
const LIVE_STYLE_WIDTH: f32 = SWATCHES + SLIDER_WIDTH + VALUE_WIDTH + 4. * STYLE_GAP;
pub const IMAGE_STYLE_WIDTH: f32 = LIVE_STYLE_WIDTH + PICKER + DELETE + 2. * STYLE_GAP;

/// Width budget shared by the renderer and the native windows. Count the
/// dividers and grip separately so narrow screens shrink only the buttons.
#[derive(Clone, Copy)]
pub struct Row {
    buttons: usize,
    fixed: f32,
}

impl Row {
    // The shared tools, Undo and Clear are counted once. Only the trailing
    // workflow commands and the leading pointer vary between surfaces.
    pub const SELECTION: Self = Self::new(Surface::Image, 3 + 5, 4, 0.);
    pub const SCROLL: Self = Self::new(Surface::Image, 4 + 5, 4, 8. + GAP);
    pub const LIVE: Self = Self::new(Surface::Live, 2, 3, LIVE_STYLE_WIDTH + GAP);

    const fn new(surface: Surface, actions: usize, dividers: usize, extra: f32) -> Self {
        Self {
            buttons: Tool::count_on(surface) + 2 + actions,
            fixed: 2. + PADDING * 2. + GRIP + dividers as f32 * (DIVIDER + GAP) + extra,
        }
    }

    pub const fn width(self) -> f32 {
        self.fixed + self.buttons as f32 * (BUTTON + GAP)
    }

    /// Only wrap the style section if it would shrink the primary actions.
    pub fn image_layout(self, available: Pixels) -> (Pixels, bool) {
        let expanded = px(self.width() + DIVIDER + 2. * GAP + IMAGE_STYLE_WIDTH);
        if expanded <= available {
            (expanded, true)
        } else {
            (px(self.width()).min(available), false)
        }
    }

    fn button(self, available: Pixels) -> Pixels {
        let fit = (available.as_f32() - self.fixed) / self.buttons as f32 - GAP;
        px(fit.floor().clamp(16., BUTTON))
    }
}

const CARD_RADIUS: f32 = 10.;

/// The surface of every floating bar: tinted glass over `backdrop`, the
/// blurred screenshot under the card. A bar in its own window has nothing to
/// blur, so it stays almost opaque to be legible over any desktop.
pub fn toolbar_card(theme: &Theme, backdrop: Option<Arc<RenderImage>>) -> Div {
    let card = div()
        .text_color(theme.popover_foreground)
        .border_1()
        .border_color(theme.popover_foreground.opacity(0.22))
        .rounded(px(CARD_RADIUS))
        .shadow_md();
    let Some(backdrop) = backdrop else {
        return card.bg(theme.popover.opacity(0.96));
    };
    // Inside the 1 px border.
    let radius = px(CARD_RADIUS - 1.);
    card.child(
        img(backdrop)
            .absolute()
            .inset_0()
            .size_full()
            .rounded(radius)
            .object_fit(ObjectFit::Fill),
    )
    .child(
        div()
            .absolute()
            .inset_0()
            .rounded(radius)
            .bg(theme.popover.opacity(0.68)),
    )
}

/// Consistent vertical separator used between toolbar command groups.
pub fn toolbar_divider(theme: &Theme) -> Div {
    div()
        .w(px(1.))
        .h(px(22.))
        .bg(theme.popover_foreground.opacity(0.25))
        .mx(px((DIVIDER - 1.) / 2.))
}

/// Button dimensions come from the parent toolbar.
pub fn toolbar_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    label: String,
    selected: bool,
    disabled: bool,
    theme: &Theme,
) -> Button {
    let accent = theme.primary.opacity(0.38);
    Button::new(id)
        .ghost()
        .icon(icon.into())
        .tooltip(label.clone())
        .accessibility_label(label)
        .selected(selected)
        .when(selected, |button| button.bg(accent))
        .disabled(disabled)
}

pub type DragHandler = Box<dyn Fn(&gpui_kit::MouseDownEvent, &mut Window, &mut App)>;

/// Only the grip initiates movement. The host knows whether that means
/// moving a native window or repositioning a row inside a frozen overlay.
pub enum Host {
    Selection {
        drag: DragHandler,
        multiple: Option<usize>,
    },
    Scroll {
        drag: DragHandler,
        status: Hsla,
    },
    Live {
        pointer: Box<Button>,
    },
}

fn grip(theme: &Theme, drag: DragHandler) -> Div {
    div()
        .w(px(GRIP))
        .h(px(HEIGHT - 2.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme.popover_foreground.opacity(0.8))
        .cursor(gpui_kit::CursorStyle::OpenHand)
        .child(Icon::new(LucideIcon::GripVertical).size_5())
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            drag(event, window, cx);
        })
}

/// One ordered annotation row. Each host adds its own workflow commands after it.
#[allow(clippy::too_many_arguments)]
pub fn annotation_toolbar(
    host: Host,
    inline_style: Option<Div>,
    available: Pixels,
    id_prefix: &'static str,
    current: Option<Tool>,
    can_undo: bool,
    disabled: bool,
    theme: &Theme,
    on_select: impl Fn(Tool, &ClickEvent, &mut Window, &mut App) + 'static,
    on_undo: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_clear: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Toolbar {
    let button = match &host {
        Host::Selection { .. } => Row::SELECTION.button(available),
        Host::Scroll { .. } => Row::SCROLL.button(available),
        Host::Live { .. } => Row::LIVE.button(available),
    };
    let mut toolbar = Toolbar::new(SharedString::from(format!("{id_prefix}-tools")))
        .with_size(button)
        .min_h_0()
        .p_0()
        .gap(px(GAP))
        .h(px(HEIGHT - 2.))
        .px(px(PADDING));

    let surface = match host {
        Host::Selection { drag, multiple } => {
            toolbar = toolbar.content(grip(theme, drag));
            if let Some(count) = multiple {
                return toolbar
                    .content(
                        div()
                            .px_2()
                            .text_sm()
                            .child(t!("overlay.multi_selected", count = count).to_string()),
                    )
                    .content(toolbar_divider(theme));
            }
            Surface::Image
        }
        Host::Scroll { drag, status } => {
            toolbar = toolbar
                .content(grip(theme, drag))
                .content(div().size(px(8.)).flex_none().rounded_full().bg(status));
            Surface::Image
        }
        Host::Live { pointer } => {
            toolbar = toolbar
                .content(grip(
                    theme,
                    Box::new(|_, window, _| crate::native_window::begin_drag(window)),
                ))
                .child(*pointer);
            Surface::Live
        }
    };
    let on_select = Rc::new(on_select);
    for tool in Tool::for_surface(surface) {
        let on_select = on_select.clone();
        let spec = descriptor(tool);
        let label = t!(spec.label_key).to_string();
        toolbar = toolbar.child(
            toolbar_button(
                SharedString::from(format!("{id_prefix}-{}", spec.slug)),
                spec.icon,
                label,
                current == Some(tool),
                disabled,
                theme,
            )
            .on_click(move |event, window, cx| on_select(tool, event, window, cx)),
        );
    }
    toolbar
        .content(toolbar_divider(theme))
        .child(
            toolbar_button(
                SharedString::from(format!("{id_prefix}-undo")),
                LucideIcon::Undo2,
                t!("overlay.undo").to_string(),
                false,
                disabled || !can_undo,
                theme,
            )
            .on_click(on_undo),
        )
        .child(
            toolbar_button(
                SharedString::from(format!("{id_prefix}-clear")),
                LucideIcon::Eraser,
                t!("overlay.clear").to_string(),
                false,
                disabled || !can_undo,
                theme,
            )
            .on_click(on_clear),
        )
        .when_some(inline_style, |toolbar, style| {
            toolbar.content(toolbar_divider(theme)).content(style)
        })
}

/// Appends OCR, Pin and Save, then Cancel and the primary Copy as the closing
/// pair. `row` and `available` size Copy like the rest of the toolbar.
#[allow(clippy::too_many_arguments)]
pub fn append_export_actions(
    toolbar: Toolbar,
    row: Row,
    available: Pixels,
    theme: &Theme,
    id_prefix: &'static str,
    labels: ExportActionLabels,
    export_disabled: bool,
    cancel_disabled: bool,
    on_ocr: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_pin: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_save: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_copy: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Toolbar {
    toolbar
        .child(
            toolbar_button(
                SharedString::from(format!("{id_prefix}-ocr")),
                LucideIcon::ScanText,
                labels.ocr,
                false,
                export_disabled,
                theme,
            )
            .on_click(on_ocr),
        )
        .child(
            toolbar_button(
                SharedString::from(format!("{id_prefix}-pin")),
                LucideIcon::Pin,
                labels.pin,
                false,
                export_disabled,
                theme,
            )
            .on_click(on_pin),
        )
        .child(
            toolbar_button(
                SharedString::from(format!("{id_prefix}-save")),
                LucideIcon::Save,
                labels.save,
                false,
                export_disabled,
                theme,
            )
            .on_click(on_save),
        )
        .content(toolbar_divider(theme))
        .child(
            toolbar_button(
                SharedString::from(format!("{id_prefix}-cancel")),
                IconName::Close,
                labels.cancel,
                false,
                cancel_disabled,
                theme,
            )
            .on_click(on_cancel),
        )
        // `child` would turn it into a ghost button like the others.
        .content(
            Button::new(SharedString::from(format!("{id_prefix}-copy")))
                .primary()
                .compact()
                .with_size(row.button(available))
                .icon(IconName::Copy)
                .tooltip(labels.copy.clone())
                .accessibility_label(labels.copy)
                .disabled(export_disabled)
                .on_click(on_copy),
        )
}

/// The same six shortcuts in every annotation surface.
fn render_swatch_row(
    id_prefix: &'static str,
    current: u32,
    theme: &Theme,
    on_pick: ColorPickHandler,
) -> Div {
    h_flex()
        .gap(px(SWATCH_GAP))
        .items_center()
        .children(annotate::COLORS.map(|color| {
            let on_pick = on_pick.clone();
            let selected = current == color;
            div()
                .id(SharedString::from(format!(
                    "{id_prefix}-swatch-{color:06x}"
                )))
                .size(px(SWATCH))
                .rounded_full()
                .border_2()
                .border_color(if selected {
                    theme.foreground
                } else {
                    theme.transparent
                })
                .p(px(1.))
                .cursor_pointer()
                .child(
                    div()
                        .size_full()
                        .rounded_full()
                        .bg(rgb(color))
                        .border_1()
                        .border_color(theme.popover_foreground.opacity(0.20)),
                )
                .on_click(move |event, window, cx| on_pick(color, event, window, cx))
        }))
}

pub type DeleteHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;
pub type ColorPickHandler = Rc<dyn Fn(u32, &ClickEvent, &mut Window, &mut App) + 'static>;

/// The native live toolbar cannot display a picker popover outside its
/// client area. On an image the overlay spans the display and has room.
pub enum StyleHost<'a> {
    Live,
    Image {
        picker: &'a Entity<ColorPickerState>,
        delete: Option<DeleteHandler>,
    },
}

#[allow(clippy::too_many_arguments)]
pub fn render_style_section(
    id_prefix: &'static str,
    active_tool: Tool,
    size_value: f32,
    color: u32,
    on_pick: ColorPickHandler,
    size_slider: &Entity<SliderState>,
    host: StyleHost<'_>,
    theme: &Theme,
) -> Div {
    let image = matches!(host, StyleHost::Image { .. });
    let (picker, delete) = match host {
        StyleHost::Live => (None, None),
        StyleHost::Image { picker, delete } => (Some(picker), delete),
    };
    let uses_color = active_tool.uses_color();
    let value_label = t!("overlay.size_value", value = size_value.round() as u32).to_string();
    let delete_label = t!("overlay.delete").to_string();
    // Each slot keeps its position when a tool changes or a shape is picked.
    let colors_width = if image { COLOR_SLOT } else { SWATCHES };
    let colors = h_flex()
        .w(px(colors_width))
        .flex_none()
        .gap(px(STYLE_GAP))
        .when(uses_color, |row| {
            row.child(render_swatch_row(id_prefix, color, theme, on_pick))
                .when_some(picker, |row, picker| {
                    // A preset is already ringed in its swatch; the button then
                    // offers "another colour" instead of a seventh swatch.
                    let preset = annotate::COLORS.contains(&color);
                    row.child(
                        ColorPicker::new(picker)
                            .when(preset, |picker| picker.icon(LucideIcon::Palette))
                            .with_size(px(PICKER))
                            .accessibility_label(t!("overlay.style").to_string())
                            .featured_colors(
                                annotate::COLORS
                                    .into_iter()
                                    .map(|color| Hsla::from(rgb(color)))
                                    .collect(),
                            ),
                    )
                })
        })
        .when(!uses_color, |row| {
            row.justify_center()
                .text_sm()
                .child(t!("overlay.block_size").to_string())
        });
    h_flex()
        .h(px(30.))
        .rounded(px(7.))
        .bg(theme.popover_foreground.opacity(0.07))
        .gap(px(STYLE_GAP))
        .items_center()
        .flex_none()
        .px(px(STYLE_GAP))
        .child(colors)
        .child(
            div().w(px(SLIDER_WIDTH)).flex_none().child(
                Slider::new(size_slider)
                    .text_color(theme.primary)
                    .accessibility_label(t!("overlay.size").to_string()),
            ),
        )
        .child(
            div()
                .w(px(VALUE_WIDTH))
                .flex_none()
                .text_xs()
                .text_color(theme.popover_foreground)
                .child(value_label),
        )
        .when(image, |row| {
            row.child(
                Button::new(SharedString::from(format!("{id_prefix}-delete")))
                    .with_size(px(DELETE))
                    .ghost()
                    .icon(LucideIcon::Trash)
                    .tooltip(delete_label.clone())
                    .accessibility_label(delete_label)
                    .disabled(delete.is_none())
                    .when_some(delete, |button, on_delete| {
                        button.on_click(move |event, window, cx| on_delete(event, window, cx))
                    }),
            )
        })
}

/// Keep input on the wrapped style row from reaching the canvas.
pub fn style_card(theme: &Theme, backdrop: Option<Arc<RenderImage>>, content: Div) -> Div {
    toolbar_card(theme, backdrop)
        .occlude()
        .cursor_default()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_controls_wrap_only_when_the_full_row_would_overflow() {
        for row in [Row::SELECTION, Row::SCROLL] {
            let (wide, inline) = row.image_layout(px(1200.));
            assert!(inline && wide <= px(1200.));
            assert!(row.image_layout(wide).1);
            let (narrow, inline) = row.image_layout(wide - px(1.));
            assert!(!inline);
            assert_eq!(narrow, px(row.width()));
        }
    }

    #[test]
    fn rows_fit_narrow_displays_and_keep_the_same_button_size_on_desktop() {
        for row in [Row::SELECTION, Row::SCROLL, Row::LIVE] {
            assert_eq!(row.button(px(1280.)), px(BUTTON));
            for width in [600., 640., 720., 768., 800.] {
                let button = row.button(px(width)).as_f32();
                assert!(row.fixed + row.buttons as f32 * (button + GAP) <= width);
            }
        }
    }
}

#[cfg(all(test, windows))]
mod windows_tests;
