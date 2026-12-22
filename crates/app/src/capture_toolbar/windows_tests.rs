use super::*;
use gpui_kit::{Bounds, canvas};
use std::cell::Cell;

#[test]
#[ignore = "requires a Windows desktop and the GPUI renderer"]
fn only_the_grip_starts_a_toolbar_drag() {
    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::{
        AppContext as _, Context, MouseDownEvent, MouseUpEvent, PlatformInput, Render,
        WindowOptions, point,
    };

    struct Probe {
        color: Rc<Cell<Option<u32>>>,
        picker: Entity<ColorPickerState>,
        slider: Entity<SliderState>,
        drags: Rc<Cell<usize>>,
        selected: Rc<Cell<Option<Tool>>>,
        bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    }
    impl Render for Probe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui_kit::IntoElement {
            let drags = self.drags.clone();
            let selected = self.selected.clone();
            let bounds = self.bounds.clone();
            let color = self.color.clone();
            let tool = selected.get().unwrap_or(Tool::Rect);
            let style = render_style_section(
                "probe",
                tool,
                4.,
                annotate::COLORS[1],
                Rc::new(move |value, _, _, _| color.set(Some(value))),
                &self.slider,
                StyleHost::Image {
                    picker: &self.picker,
                    delete: selected.get().map(|_| {
                        Box::new(|_: &ClickEvent, _: &mut Window, _: &mut App| {}) as DeleteHandler
                    }),
                },
                cx.theme(),
            );
            let row = annotation_toolbar(
                Host::Selection {
                    drag: Box::new(move |_, _, _| drags.set(drags.get() + 1)),
                    multiple: None,
                },
                Some(style),
                px(1200.),
                "probe",
                Some(tool),
                true,
                false,
                cx.theme(),
                move |tool, _, _, _| selected.set(Some(tool)),
                |_, _, _| {},
                |_, _, _| {},
            );
            div().flex().items_start().child(
                toolbar_card(cx.theme(), None).relative().child(row).child(
                    canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| ())
                        .absolute()
                        .inset_0()
                        .size_full(),
                ),
            )
        }
    }

    gpui_kit::application()
        .with_assets(crate::assets::AppAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            let options = WindowOptions {
                show: false,
                focus: false,
                ..Default::default()
            };
            let (handle, probe) = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| Probe {
                    drags: Default::default(),
                    selected: Default::default(),
                    bounds: Default::default(),
                    color: Default::default(),
                    picker: cx.new(|cx| ColorPickerState::new(window, cx)),
                    slider: cx.new(|_| SliderState::new().min(1.).max(20.).default_value(4.)),
                })
            })
            .unwrap();
            // Windows defers the initial client size until a hidden window
            // receives a resize. Dispatch input only after GPUI processes it.
            handle
                .update(cx, |_, window, _| {
                    window.resize(gpui_kit::size(px(900.), px(150.)))
                })
                .unwrap();
            cx.spawn(async move |cx| {
                for _ in 0..50 {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(10))
                        .await;
                    if handle
                        .update(cx, |_, window, _| window.viewport_size().width > px(0.))
                        .unwrap()
                    {
                        break;
                    }
                }
                cx.update(|cx| {
                    handle
                        .update(cx, |_, window, cx| {
                            window.draw(cx).clear(cx);
                            let bounds = probe.read(cx).bounds.get().unwrap();
                            assert_eq!(bounds.size.height, px(HEIGHT - 2.));
                            assert_eq!(
                                bounds.size.width,
                                px(
                                    Row::new(Surface::Image, 0, 2, IMAGE_STYLE_WIDTH + GAP).width()
                                        - 2.
                                )
                            );
                            let click = |x: f32, window: &mut Window, cx: &mut App| {
                                let position =
                                    bounds.origin + point(px(x), bounds.size.height / 2.);
                                window.dispatch_event(
                                    PlatformInput::MouseDown(MouseDownEvent {
                                        button: MouseButton::Left,
                                        position,
                                        click_count: 1,
                                        ..Default::default()
                                    }),
                                    cx,
                                );
                                window.draw(cx).clear(cx);
                                window.dispatch_event(
                                    PlatformInput::MouseUp(MouseUpEvent {
                                        button: MouseButton::Left,
                                        position,
                                        click_count: 1,
                                        ..Default::default()
                                    }),
                                    cx,
                                );
                            };
                            // The controls must work before the first tool click.
                            let start = bounds.size.width.as_f32() - PADDING - IMAGE_STYLE_WIDTH;
                            click(start + STYLE_GAP + SWATCH / 2., window, cx);
                            assert_eq!(probe.read(cx).color.get(), Some(annotate::COLORS[0]));
                            let slider = probe.read(cx).slider.clone();
                            let initial = slider.read(cx).value();
                            let track = start + COLOR_SLOT + STYLE_GAP * 2.;
                            let target = track + SLIDER_WIDTH * 0.75;
                            click(target, window, cx);
                            let expected = slider.read(cx).value();
                            assert_ne!(slider.read(cx).value(), initial);
                            click(PADDING + GRIP + GAP + BUTTON / 2., window, cx);
                            assert_eq!(probe.read(cx).selected.get(), Some(Tool::Rect));
                            assert_eq!(probe.read(cx).drags.get(), 0);
                            click(PADDING + GRIP / 2., window, cx);
                            assert_eq!(probe.read(cx).drags.get(), 1);
                            assert_eq!(probe.read(cx).selected.get(), Some(Tool::Rect));
                            // Picking a shape enables Delete. Mosaic also replaces
                            // the palette. Neither may move the row or its slider.
                            for tool in [Tool::Rect, Tool::Mosaic] {
                                probe.update(cx, |probe, cx| {
                                    probe.selected.set(Some(tool));
                                    cx.notify();
                                });
                                window.draw(cx).clear(cx);
                                assert_eq!(probe.read(cx).bounds.get(), Some(bounds));
                                click(track + SLIDER_WIDTH * 0.25, window, cx);
                                assert_ne!(slider.read(cx).value(), expected);
                                click(target, window, cx);
                                assert_eq!(slider.read(cx).value(), expected);
                            }
                        })
                        .unwrap();
                    cx.quit();
                });
            })
            .detach();
        });
}
