//! Pinned captures: borderless, always-on-top image windows.

use std::{cell::Cell, ops::Range, path::PathBuf, rc::Rc, sync::Arc};

use crate::history_image::HistoryImage;
use anyhow::Context as _;
use gpui_kit::component::{
    ActiveTheme as _, native_menu::NativeMenu, scroll::ScrollableElement as _,
};
use gpui_kit::{
    App, AppContext as _, Bounds, Context, DisplayId, FocusHandle, InteractiveElement as _,
    IntoElement, KeyBinding, MouseButton, MouseDownEvent, ObjectFit, ParentElement as _, Pixels,
    Point, Render, ScrollEvent, ScrollHandle, SharedString, Size, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, Window, WindowBackgroundAppearance, WindowBounds, WindowKind,
    WindowOptions, actions, canvas, div, img, point, prelude::FluentBuilder as _, px, size,
};

use screencoat_capture::ImageSource;

use crate::controller::{Captured, Controller};
use crate::export::ExportComposition;
use crate::native_window::{Popup, open_popup};
use crate::tiles::{TILE_OVERSCAN, TileCache, TileHost, visible_tile_range};

const CONTEXT: &str = "ScreencoatPin";
const ZOOM_RANGE: (f32, f32) = (0.1, 5.0);
const MIN_OPACITY: f32 = 0.2;
/// Pins opened away from their selection start at most this share of the display.
const MAX_INITIAL_SHARE: f32 = 0.6;
const MIN_SIDE: f32 = 24.;
actions!(
    screencoat_pin,
    [
        ClosePin, CopyPin, SavePin, ZoomIn, ZoomOut, ResetZoom, Opacity100, Opacity80, Opacity60,
        Opacity40
    ]
);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", ClosePin, Some(CONTEXT)),
        KeyBinding::new(crate::shortcut!("w"), ClosePin, Some(CONTEXT)),
        KeyBinding::new(crate::shortcut!("c"), CopyPin, Some(CONTEXT)),
        KeyBinding::new(crate::shortcut!("s"), SavePin, Some(CONTEXT)),
        KeyBinding::new(crate::shortcut!("="), ZoomIn, Some(CONTEXT)),
        KeyBinding::new(crate::shortcut!("-"), ZoomOut, Some(CONTEXT)),
        KeyBinding::new(crate::shortcut!("0"), ResetZoom, Some(CONTEXT)),
    ]);
}

/// Where a pin appears: over the selection it was made from, or centered.
pub struct Placement {
    pub display_id: Option<DisplayId>,
    pub bounds: Bounds<Pixels>,
}

pub(crate) fn image_source(
    composition: &ExportComposition,
) -> std::result::Result<Arc<ImageSource>, String> {
    // A pin shows SDR; for an HDR capture this skips the slow HDR
    // composition (see `ExportComposition::sdr_image`).
    composition.sdr_image()
}

pub fn open(
    captured: Captured,
    image: Arc<ImageSource>,
    placement: Option<Placement>,
    cx: &mut App,
) {
    log::info!(
        "pin image: {}x{} source={} scale={:.2}",
        image.width(),
        image.height(),
        if image.is_disk() { "disk" } else { "memory" },
        captured.scale
    );
    let natural = size(
        px(image.width() as f32 / captured.scale),
        px(image.height() as f32 / captured.scale),
    );
    let display_size = display_id_size(placement.as_ref().and_then(|p| p.display_id), cx);
    let is_tall =
        natural.height > display_size.height * 0.8 && natural.height > natural.width * 1.5;
    let (display_id, bounds, zoom, scrollable) = match placement {
        Some(placement) => {
            if is_tall {
                let win_h = placement.bounds.size.height.min(display_size.height * 0.75);
                let bounds = Bounds::new(
                    placement.bounds.origin,
                    size(
                        placement.bounds.size.width.max(px(MIN_SIDE)),
                        win_h.max(px(MIN_SIDE)),
                    ),
                );
                (placement.display_id, bounds, 1.0, true)
            } else {
                (placement.display_id, placement.bounds, 1.0, false)
            }
        }
        None => {
            if is_tall {
                let zoom = ((display_size.width * 0.55) / natural.width).clamp(0.25, 1.0);
                let win_w = (natural.width * zoom).max(px(MIN_SIDE));
                let win_h = (natural.height * zoom)
                    .min(display_size.height * 0.75)
                    .max(px(MIN_SIDE));
                (
                    None,
                    Bounds::centered(None, size(win_w, win_h), cx),
                    zoom,
                    true,
                )
            } else {
                let zoom = ((display_size.width / natural.width)
                    .min(display_size.height / natural.height)
                    * MAX_INITIAL_SHARE)
                    .min(1.0);
                let size = scaled(natural, zoom);
                (None, Bounds::centered(None, size, cx), zoom, false)
            }
        }
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: false,
        is_minimizable: false,
        display_id,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let opened = open_popup(Popup::control("pin"), options, cx, |options, cx| {
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| PinView::new(captured, image, natural, zoom, scrollable, window, cx))
        })
    });
    if let Err(err) = opened {
        log::error!("failed to open pin window: {err:#}");
    }
}

fn display_id_size(display_id: Option<DisplayId>, cx: &App) -> Size<Pixels> {
    display_id
        .and_then(|id| cx.displays().into_iter().find(|d| d.id() == id))
        .or_else(|| cx.primary_display())
        .map(|d| d.bounds().size)
        .unwrap_or_else(|| size(px(1440.), px(900.)))
}

/// Pin an image file, e.g. from history. The history index carries the HDR bit,
/// while callers that only have a path retain the old metadata-based detection.
pub fn open_file(path: PathBuf, scale: f32, cx: &mut App) {
    open_file_with_hdr(path, scale, false, cx);
}

pub(crate) fn open_file_with_hdr(path: PathBuf, scale: f32, hdr: bool, cx: &mut App) {
    let load = cx.background_spawn(async move {
        let context = || t!("pin.read_failed", path = path.display()).to_string();
        let loaded = HistoryImage::load(&path, hdr).with_context(context)?;
        let image = Arc::new(loaded.source());
        let captured = match loaded {
            HistoryImage::Hdr { png, preview } => {
                Captured::frozen(Arc::new(png), preview, scale, true)
            }
            HistoryImage::Sdr(_) => {
                Captured::from_parts(image.clone(), None, scale, None, Default::default())
            }
        };
        Ok::<_, anyhow::Error>((captured, image))
    });
    cx.spawn(async move |cx| {
        let loaded = load.await;
        cx.update(|cx| match loaded {
            Ok((captured, image)) => open(captured, image, None, cx),
            Err(err) => Controller::global(cx)
                .update(cx, |controller, cx| controller.fail(format!("{err:#}"), cx)),
        })
    })
    .detach();
}

fn scaled(natural: Size<Pixels>, zoom: f32) -> Size<Pixels> {
    size(
        (natural.width * zoom).max(px(MIN_SIDE)),
        (natural.height * zoom).max(px(MIN_SIDE)),
    )
}

pub struct PinView {
    captured: Captured,
    image: Arc<ImageSource>,
    cache: TileCache,
    requested_tile_range: Rc<Cell<Option<(usize, usize)>>>,
    viewport_geometry: Rc<Cell<Option<(f32, Pixels)>>>,
    natural: Size<Pixels>,
    zoom: f32,
    opacity: f32,
    scrollable: bool,
    scroll_handle: ScrollHandle,
    focus_handle: FocusHandle,
}

impl TileHost for PinView {
    const NAME: &'static str = "pin";
    fn cache(&mut self) -> &mut TileCache {
        &mut self.cache
    }
    fn source(&self) -> Arc<ImageSource> {
        self.image.clone()
    }
}

impl PinView {
    fn new(
        captured: Captured,
        image: Arc<ImageSource>,
        natural: Size<Pixels>,
        zoom: f32,
        scrollable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let (width, height) = image.dimensions();
        let mut view = Self {
            captured,
            image,
            cache: TileCache::new(width, height),
            requested_tile_range: Rc::new(Cell::new(None)),
            viewport_geometry: Rc::new(Cell::new(None)),
            natural,
            zoom,
            opacity: 1.0,
            scrollable,
            scroll_handle: ScrollHandle::new(),
            focus_handle,
        };
        let initial_range = visible_tile_range(
            width,
            height,
            view.captured.scale,
            zoom,
            0.0..window.viewport_size().height.as_f32(),
            TILE_OVERSCAN,
        );
        view.set_tile_range(initial_range, cx);
        view
    }

    fn render_tile_range(&self, window: &Window) -> Range<usize> {
        let visible = if self.scrollable {
            let (visible_top, last_offset) = self
                .viewport_geometry
                .get()
                .unwrap_or((0.0, self.scroll_handle.offset().y));
            let offset_delta = self.scroll_handle.offset().y - last_offset;
            let visible_top = visible_top - offset_delta.as_f32();
            let height = self.scroll_handle.bounds().size.height.as_f32();
            let height = if height > 0.0 {
                height
            } else {
                window.viewport_size().height.as_f32()
            };
            visible_top..visible_top + height
        } else {
            0.0..window.viewport_size().height.as_f32()
        };
        visible_tile_range(
            self.image.width(),
            self.image.height(),
            self.captured.scale,
            self.zoom,
            visible,
            TILE_OVERSCAN,
        )
    }

    fn request_tile_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let key = (range.start, range.end);
        if self.requested_tile_range.get() == Some(key) {
            return;
        }
        self.requested_tile_range.set(Some(key));
        let view = cx.entity().downgrade();
        cx.defer(move |cx| {
            view.update(cx, |this, cx| this.set_tile_range(range, cx))
                .ok();
        });
    }

    /// Zoom around `anchor` (window coordinates): the point of the picture
    /// under it stays put. The wheel anchors at the pointer, the keyboard at
    /// the window's centre.
    fn set_zoom(
        &mut self,
        zoom: f32,
        anchor: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let zoom = zoom.clamp(ZOOM_RANGE.0, ZOOM_RANGE.1);
        if (zoom - self.zoom).abs() < f32::EPSILON {
            return;
        }
        let ratio = zoom / self.zoom;
        let viewport = window.viewport_size();
        let anchor = anchor.unwrap_or_else(|| point(viewport.width / 2., viewport.height / 2.));
        self.zoom = zoom;
        let mut next = scaled(self.natural, zoom);
        let shift = if self.scrollable {
            let max_h = window
                .display(cx)
                .map(|d| d.bounds().size.height)
                .unwrap_or_else(|| display_id_size(None, cx).height)
                * 0.85;
            next.height = next.height.min(max_h).max(px(MIN_SIDE));
            // A tall pin keeps its top edge and scrolls instead, so the
            // content under the anchor stays put vertically too.
            let offset = self.scroll_handle.offset();
            let y = crate::geometry::zoom_origin(offset.y, anchor.y, ratio);
            self.scroll_handle
                .set_offset(point(offset.x, y.min(px(0.))));
            point(
                crate::geometry::zoom_origin(px(0.), anchor.x, ratio),
                px(0.),
            )
        } else {
            point(
                crate::geometry::zoom_origin(px(0.), anchor.x, ratio),
                crate::geometry::zoom_origin(px(0.), anchor.y, ratio),
            )
        };
        crate::native_window::move_and_resize(window, shift, next, cx);
        cx.notify();
    }

    fn set_opacity(&mut self, opacity: f32, cx: &mut Context<Self>) {
        self.opacity = opacity.clamp(MIN_OPACITY, 1.0);
        cx.notify();
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        if event.click_count >= 2 {
            crate::overlay::close_window(window);
        } else {
            // Drag from anywhere on the pin, on every platform (GPUI's own
            // window move does nothing on Windows).
            crate::native_window::begin_drag(window);
        }
    }

    fn on_right_click(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        let opacity = |percent: u8| (self.opacity * 100.).round() as u8 == percent;
        NativeMenu::new()
            .menu(t!("pin.copy").to_string(), Box::new(CopyPin))
            .menu(t!("pin.save").to_string(), Box::new(SavePin))
            .separator()
            .submenu(
                t!("pin.opacity").to_string(),
                NativeMenu::new()
                    .menu_with_check("100%", opacity(100), Box::new(Opacity100))
                    .menu_with_check("80%", opacity(80), Box::new(Opacity80))
                    .menu_with_check("60%", opacity(60), Box::new(Opacity60))
                    .menu_with_check("40%", opacity(40), Box::new(Opacity40)),
            )
            .submenu(
                t!("pin.zoom").to_string(),
                NativeMenu::new()
                    .menu(t!("pin.zoom_in").to_string(), Box::new(ZoomIn))
                    .menu(t!("pin.zoom_out").to_string(), Box::new(ZoomOut))
                    .menu_with_check(
                        t!("pin.reset_zoom").to_string(),
                        (self.zoom - 1.0).abs() < 0.01,
                        Box::new(ResetZoom),
                    ),
            )
            .separator()
            .menu(t!("pin.close").to_string(), Box::new(ClosePin))
            .show(event.position, window, cx);
    }

    /// Scroll zooms; for tall scrollable pins, plain scroll moves through the
    /// image while Cmd/Ctrl+scroll zooms and Alt+scroll changes opacity.
    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(window.line_height()).y.as_f32();
        if delta == 0. {
            return;
        }
        if event.modifiers.alt {
            self.set_opacity(self.opacity + delta * 0.002, cx);
            cx.stop_propagation();
        } else if !self.scrollable || event.modifiers.platform || event.modifiers.control {
            self.set_zoom(
                self.zoom * (delta * 0.005).exp(),
                Some(event.position),
                window,
                cx,
            );
            cx.stop_propagation();
        }
    }

    fn copy(&mut self, _: &CopyPin, _: &mut Window, cx: &mut Context<Self>) {
        let captured = self.captured.clone();
        Controller::global(cx).update(cx, |controller, cx| controller.copy_image(captured, cx));
    }

    fn save(&mut self, _: &SavePin, _: &mut Window, cx: &mut Context<Self>) {
        let captured = self.captured.clone();
        Controller::global(cx).update(cx, |controller, cx| controller.save_image(captured, cx));
    }
}

impl Render for PinView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let border = theme.border;
        let background = theme.background;
        let render_range = self.render_tile_range(window);
        self.request_tile_range(render_range.clone(), cx);
        self.start_tile_worker(cx);

        let content_w = if self.scrollable {
            self.natural.width * self.zoom
        } else {
            window.viewport_size().width
        };
        let content_h = self.natural.height * self.zoom;
        let scale = self.captured.scale;
        let zoom = self.zoom;
        let tile_elements = |range: Range<usize>| {
            range
                .filter_map(|id| {
                    self.cache.tiles.get(id).map(|tile| {
                        let tile_h = px((tile.height as f32 / scale) * zoom);
                        div()
                            .id(SharedString::from(format!("pin-tile-{id}")))
                            .absolute()
                            .left_0()
                            .top(px((tile.y as f32 / scale) * zoom))
                            .w(content_w)
                            .h(tile_h)
                            .bg(background)
                            .when_some(self.cache.images.get(&id), |tile, render| {
                                tile.child(
                                    img(render.clone()).size_full().object_fit(ObjectFit::Fill),
                                )
                            })
                    })
                })
                .collect::<Vec<_>>()
        };

        let viewport_geometry = self.viewport_geometry.clone();
        let scroll_handle = self.scroll_handle.clone();
        let scrollable = self.scrollable;
        let retry_label = t!("permission.recheck").to_string();
        let error_elements = |range: Range<usize>| {
            range
                .filter_map(|id| {
                    let tile = self.cache.tiles.get(id)?;
                    let error = self.cache.error(id)?;
                    let message = format!("{error}\n{retry_label}");
                    Some(
                        div()
                            .id(SharedString::from(format!("pin-tile-error-{id}")))
                            .absolute()
                            .left_0()
                            .top(px((tile.y as f32 / scale) * zoom))
                            .w(content_w)
                            .h(px((tile.height as f32 / scale) * zoom))
                            .bg(background)
                            .border_1()
                            .border_color(theme.danger)
                            .overflow_hidden()
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.retry_tile(id, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(
                                div()
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .gap_1()
                                    .p_2()
                                    .text_xs()
                                    .text_color(theme.danger)
                                    .child(message),
                            ),
                    )
                })
                .collect::<Vec<_>>()
        };
        let geometry = || {
            let viewport_geometry = viewport_geometry.clone();
            let scroll_handle = scroll_handle.clone();
            div().absolute().inset_0().child(canvas(
                move |bounds, _, _cx| {
                    let viewport = scroll_handle.bounds();
                    let visible_top = if scrollable {
                        (viewport.top() - bounds.top()).as_f32()
                    } else {
                        0.0
                    };
                    viewport_geometry.set(Some((visible_top, scroll_handle.offset().y)));
                },
                |_, _, _, _| {},
            ))
        };

        div()
            .id("pin")
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .opacity(self.opacity)
            .cursor_move()
            .on_action(
                cx.listener(|_, _: &ClosePin, window, _| crate::overlay::close_window(window)),
            )
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(|this, _: &ZoomIn, window, cx| {
                this.set_zoom(this.zoom * 1.25, None, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, window, cx| {
                this.set_zoom(this.zoom / 1.25, None, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ResetZoom, window, cx| this.set_zoom(1.0, None, window, cx)),
            )
            .on_action(cx.listener(|this, _: &Opacity100, _, cx| this.set_opacity(1.0, cx)))
            .on_action(cx.listener(|this, _: &Opacity80, _, cx| this.set_opacity(0.8, cx)))
            .on_action(cx.listener(|this, _: &Opacity60, _, cx| this.set_opacity(0.6, cx)))
            .on_action(cx.listener(|this, _: &Opacity40, _, cx| this.set_opacity(0.4, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_click))
            .on_scroll(cx.listener(Self::on_scroll))
            .when(self.scrollable, |this| {
                let content = div()
                    .id("pin-content")
                    .relative()
                    .w(content_w)
                    .h(content_h)
                    .children(tile_elements(render_range.clone()))
                    .child(geometry())
                    .children(error_elements(render_range.clone()));
                this.child(
                    div()
                        .id("pin-scroll-wrap")
                        .size_full()
                        .relative()
                        .child(
                            div()
                                .id("pin-scroll")
                                .size_full()
                                .overflow_y_scroll()
                                .track_scroll(&self.scroll_handle)
                                .child(content),
                        )
                        .vertical_scrollbar(&self.scroll_handle),
                )
            })
            .when(!self.scrollable, |this| {
                this.child(
                    div()
                        .relative()
                        .size_full()
                        .overflow_hidden()
                        .children(tile_elements(render_range.clone()))
                        .child(geometry())
                        .children(error_elements(render_range.clone())),
                )
            })
            .when_some(self.cache.layout_error.as_ref(), |this, error| {
                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(background)
                        .flex()
                        .items_center()
                        .justify_center()
                        .p_4()
                        .text_sm()
                        .text_color(theme.danger)
                        .child(error.clone()),
                )
            })
            .child(div().absolute().inset_0().border_1().border_color(border))
    }
}
