//! Shared floating toolbar building blocks for capture, scrolling-capture
//! annotation, scroll control bar, long-image editor and live drawing.
//!
//! Every annotation host builds its toolbar row from the same pieces: the tool
//! group ([`append_annotation_tools`]) and the style section
//! ([`render_style_section`]), shown either inline in that row (live drawing)
//! or in an on-demand [`style_card`] next to it (overlay, image editor).

use std::cell::Cell;
use std::rc::Rc;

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
    App, Bounds, ClickEvent, Div, ElementId, Entity, Hsla, InteractiveElement as _,
    IntoElement as _, MouseButton, ParentElement as _, Pixels, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, canvas, div, prelude::FluentBuilder as _,
    px, rgb,
};

use crate::annotate::{self, Tool};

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

/// Standard floating toolbar card shell styled from theme popover tokens.
pub fn toolbar_card(theme: &Theme) -> Div {
    div()
        .bg(theme.popover)
        .text_color(theme.popover_foreground)
        .border_1()
        .border_color(theme.border)
        .rounded(theme.radius)
        .shadow_md()
}

/// Consistent vertical separator used between toolbar command groups.
pub fn toolbar_divider(theme: &Theme) -> Div {
    div().w(px(1.)).h(px(16.)).bg(theme.border).mx_0p5()
}

/// Consistent `.small().ghost()` icon button used across capture toolbars.
pub fn toolbar_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    label: String,
    selected: bool,
    disabled: bool,
) -> Button {
    Button::new(id)
        .small()
        .ghost()
        .icon(icon.into())
        .tooltip(label.clone())
        .accessibility_label(label)
        .selected(selected)
        .disabled(disabled)
}

/// Appends `tools` (e.g. [`Tool::CAPTURE`]) plus Undo and Clear onto `toolbar`,
/// then the style section when the host shows it inline in the same row
/// (`inline_style`, from [`render_style_section`]).
#[expect(
    clippy::too_many_arguments,
    reason = "the row state plus one callback per button"
)]
pub fn append_annotation_tools(
    mut toolbar: Toolbar,
    id_prefix: &'static str,
    tools: &[Tool],
    current: Option<Tool>,
    can_undo: bool,
    disabled: bool,
    inline_style: Option<Div>,
    theme: &Theme,
    on_select: impl Fn(Tool, &ClickEvent, &mut Window, &mut App) + 'static,
    on_undo: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_clear: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Toolbar {
    let on_select = Rc::new(on_select);
    for &tool in tools {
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
            )
            .on_click(on_clear),
        )
        .when_some(inline_style, |toolbar, style| {
            toolbar
                .content(toolbar_divider(theme))
                .content(style.px_1())
        })
}

/// Appends the trailing OCR, Pin, Save, Cancel, and primary Copy actions.
#[expect(clippy::too_many_arguments, reason = "one callback per export button")]
pub fn append_export_actions(
    toolbar: Toolbar,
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
            )
            .on_click(on_save),
        )
        .child(
            toolbar_button(
                SharedString::from(format!("{id_prefix}-cancel")),
                IconName::Close,
                labels.cancel,
                false,
                cancel_disabled,
            )
            .on_click(on_cancel),
        )
        .child(
            Button::new(SharedString::from(format!("{id_prefix}-copy")))
                .small()
                .primary()
                .icon(IconName::Copy)
                .tooltip(labels.copy.clone())
                .accessibility_label(labels.copy)
                .disabled(export_disabled)
                .on_click(on_copy),
        )
}

/// The annotation palette as round swatches, the current colour ringed. Used
/// where a colour picker popover would not fit, e.g. the live drawing toolbar
/// whose window is exactly the size of its card.
fn render_swatch_row(
    id_prefix: &'static str,
    current: u32,
    theme: &Theme,
    on_pick: impl Fn(u32, &ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let on_pick = Rc::new(on_pick);
    h_flex()
        .gap_1p5()
        .items_center()
        .children(annotate::COLORS.map(|color| {
            let on_pick = on_pick.clone();
            let selected = current == color;
            div()
                .id(SharedString::from(format!(
                    "{id_prefix}-swatch-{color:06x}"
                )))
                .size(px(18.))
                .rounded_full()
                .border_2()
                .border_color(if selected {
                    theme.foreground
                } else {
                    theme.transparent
                })
                .p(px(2.))
                .cursor_pointer()
                .child(div().size_full().rounded_full().bg(rgb(color)))
                .on_click(move |event, window, cx| on_pick(color, event, window, cx))
        }))
}

pub type DeleteHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;
pub type ColorPickHandler = Rc<dyn Fn(u32, &ClickEvent, &mut Window, &mut App) + 'static>;

/// How a style section offers colours.
pub enum ColorControl<'a> {
    /// The palette chip; its popover needs room around the toolbar, so hosts
    /// that draw inside a large window use it (overlay, image editor).
    Picker(&'a Entity<ColorPickerState>),
    /// The palette as inline swatches, for a toolbar whose window is exactly
    /// the size of its card (live drawing): a popover would be clipped there.
    Swatches {
        current: u32,
        on_pick: ColorPickHandler,
    },
}

/// The one style section every annotation host shows for its active tool:
/// colour (unless the tool has none), the 88 px size slider and the size
/// value, which keeps a fixed width so the row does not shift while dragging.
pub fn render_style_section(
    id_prefix: &'static str,
    active_tool: Tool,
    size_value: f32,
    color: ColorControl<'_>,
    size_slider: &Entity<SliderState>,
    theme: &Theme,
) -> Div {
    let color = active_tool.uses_color().then(|| match color {
        ColorControl::Picker(state) => ColorPicker::new(state)
            .with_size(px(14.))
            .accessibility_label(t!("overlay.style").to_string())
            .featured_colors(
                annotate::COLORS
                    .into_iter()
                    .map(|color| Hsla::from(rgb(color)))
                    .collect(),
            )
            .into_any_element(),
        ColorControl::Swatches { current, on_pick } => render_swatch_row(
            id_prefix,
            current,
            theme,
            move |color, event, window, cx| on_pick(color, event, window, cx),
        )
        .into_any_element(),
    });
    let value_label = t!("overlay.size_value", value = size_value.round() as u32).to_string();
    h_flex()
        .gap_2()
        .items_center()
        .when_some(color, gpui_kit::ParentElement::child)
        .child(div().w(px(88.)).flex_none().child(Slider::new(size_slider)))
        .child(
            div()
                .min_w(px(36.))
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(value_label),
        )
}

/// The on-demand style card's content: the style section with the colour
/// picker, plus Delete while a shape is picked.
pub fn render_annotation_style_bar(
    id_prefix: &'static str,
    active_tool: Tool,
    size_value: f32,
    color_picker: &Entity<ColorPickerState>,
    size_slider: &Entity<SliderState>,
    on_delete: Option<DeleteHandler>,
    theme: &Theme,
) -> Div {
    let delete_label = t!("overlay.delete").to_string();
    h_flex()
        .h_full()
        .justify_center()
        .px_2()
        .py_1()
        .gap_2()
        .items_center()
        .child(render_style_section(
            id_prefix,
            active_tool,
            size_value,
            ColorControl::Picker(color_picker),
            size_slider,
            theme,
        ))
        .when_some(on_delete, |this, on_delete| {
            this.child(
                Button::new(SharedString::from(format!("{id_prefix}-delete")))
                    .small()
                    .ghost()
                    .icon(LucideIcon::Trash)
                    .tooltip(delete_label.clone())
                    .accessibility_label(delete_label)
                    .on_click(move |event, window, cx| on_delete(event, window, cx)),
            )
        })
}

/// The card that holds an on-demand style section next to a toolbar. It keeps
/// clicks from reaching the surface below (a selection, the editor canvas) and,
/// when `measured` is given, records its bounds so the host can place it.
pub fn style_card(
    theme: &Theme,
    measured: Option<Rc<Cell<Option<Bounds<Pixels>>>>>,
    content: Div,
) -> Div {
    toolbar_card(theme)
        .occlude()
        .cursor_default()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .when_some(measured, |card, measured| {
            card.child(
                canvas(
                    move |bounds, _, _| measured.set(Some(bounds)),
                    |_, (), _, _| (),
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
        })
        .child(content)
}
