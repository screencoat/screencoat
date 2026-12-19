use super::*;

#[test]
#[ignore = "requires a Windows desktop and the GPUI renderer"]
fn only_the_grip_starts_a_toolbar_drag() {
    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::{
        AppContext as _, Context, MouseDownEvent, MouseUpEvent, PlatformInput, Render,
        WindowOptions, point,
    };

    #[derive(Default)]
    struct Probe {
        drags: Rc<Cell<usize>>,
        selected: Rc<Cell<Option<Tool>>>,
        bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    }
    impl Render for Probe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui_kit::IntoElement {
            let drags = self.drags.clone();
            let selected = self.selected.clone();
            let bounds = self.bounds.clone();
            let row = annotation_toolbar(
                Host::Selection {
                    drag: Box::new(move |_, _, _| drags.set(drags.get() + 1)),
                    multiple: None,
                },
                px(1200.),
                "probe",
                None,
                true,
                false,
                cx.theme(),
                move |tool, _, _, _| selected.set(Some(tool)),
                |_, _, _| {},
                |_, _, _| {},
            );
            div().flex().items_start().child(
                toolbar_card(cx.theme()).relative().child(row).child(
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
            let (handle, probe) =
                gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Probe::default())).unwrap();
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
                                px(Row::new(Surface::Image, 0, 1, 0.).width() - 2.)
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
                            click(PADDING + GRIP + GAP + BUTTON / 2., window, cx);
                            assert_eq!(probe.read(cx).selected.get(), Some(Tool::Rect));
                            assert_eq!(probe.read(cx).drags.get(), 0);
                            click(PADDING + GRIP / 2., window, cx);
                            assert_eq!(probe.read(cx).drags.get(), 1);
                            assert_eq!(probe.read(cx).selected.get(), Some(Tool::Rect));
                        })
                        .unwrap();
                    cx.quit();
                });
            })
            .detach();
        });
}
