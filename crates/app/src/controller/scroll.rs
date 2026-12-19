use super::*;

impl Controller {
    pub fn has_scroll(&self) -> bool {
        self.scroll.is_some()
    }

    pub fn is_finishing_scroll(&self) -> bool {
        self.scroll.as_ref().is_some_and(|active| active.finishing)
    }

    pub fn can_finish_scroll(&self) -> bool {
        self.scroll.as_ref().is_some_and(|active| {
            !active.finishing && active.snapshot.status != ScrollStatus::Failed
        })
    }

    pub fn is_scroll_preview_visible(&self) -> bool {
        self.scroll
            .as_ref()
            .is_some_and(|active| active.preview_visible)
    }

    pub fn scroll_snapshot(&self) -> Option<Arc<ScrollSnapshot>> {
        self.scroll.as_ref().map(|active| active.snapshot.clone())
    }

    pub fn set_scroll_preview_range_with_follow(&mut self, start: u32, rows: u32, follow: bool) {
        if let Some(session) = self
            .scroll
            .as_ref()
            .and_then(|active| active.session.as_ref())
        {
            session.set_preview_range_with_follow(start, rows, follow);
        }
    }

    pub fn scroll_annotations(&self) -> Option<&Layer> {
        self.scroll.as_ref().map(|active| &active.annotations)
    }

    pub fn is_scroll_annotating(&self) -> bool {
        self.scroll
            .as_ref()
            .is_some_and(|active| active.annotation_mode.is_some())
    }

    pub fn scroll_annotation_state(&self) -> Option<(i64, f32, Arc<RgbaImage>, u64)> {
        let active = self.scroll.as_ref()?;
        let mode = active.annotation_mode.as_ref()?;
        Some((
            mode.origin_y,
            active.scale,
            active.snapshot.pause_frame.clone()?,
            active.snapshot.pause_revision,
        ))
    }

    pub fn start_scroll_annotation_with_tool(
        &mut self,
        tool: crate::annotate::Tool,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        if active.finishing || !active.snapshot.started {
            return;
        }
        active.annotations.deselect();
        active.annotations.set_tool(tool);
        self.start_scroll_annotation(cx);
    }

    pub fn start_scroll_annotation(&mut self, cx: &mut Context<Self>) {
        let Some((scroll_id, frame, selection)) = self
            .scroll
            .as_ref()
            .map(|active| (active.id, active.frame.clone(), active.selection))
        else {
            return;
        };
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        if active.annotation_mode.is_some() || active.finishing || !active.snapshot.started {
            return;
        }
        let direction = annotation_auto_direction(&active.snapshot, active.auto_scroll_intent);
        if direction.is_none() {
            active.auto_scroll_intent = None;
        }
        active.annotation_auto_resume = false;
        active.annotation_mode = Some(ScrollAnnotationMode {
            origin_y: active.snapshot.viewport_origin_y,
            resume_auto: direction.is_some(),
            was_paused: active.snapshot.paused,
            direction: direction.unwrap_or(active.snapshot.auto_direction),
            requested_origin: None,
        });
        active.annotations.commit();
        if let Some(session) = active.session.as_ref() {
            session.set_paused(true);
        }
        Arc::make_mut(&mut active.snapshot).paused = true;
        Arc::make_mut(&mut active.snapshot).auto_scrolling = false;
        let bar_handle = active.bar.take();
        let controller = cx.entity();
        cx.defer(move |cx| {
            if let Some(bar_handle) = bar_handle
                && let Ok(bounds) = bar_handle.update(cx, |_, window, _| {
                    let bounds = window.bounds();
                    crate::overlay::close_window(window);
                    bounds
                })
            {
                controller.update(cx, |this, _| {
                    if let Some(active) = this.scroll.as_mut()
                        && active.id == scroll_id
                    {
                        active.saved_bar_bounds = Some(bounds);
                    }
                });
            }
            let bar_origin = {
                let this = controller.read(cx);
                let still_annotating = this.scroll.as_ref().is_some_and(|active| {
                    active.id == scroll_id && active.annotation_mode.is_some()
                });
                if !still_annotating {
                    return;
                }
                this.scroll_bar_local_origin()
            };
            if let Some(frame) = frame {
                frame
                    .window
                    .update(cx, |_, window, cx| {
                        frame.view.update(cx, |view, cx| {
                            view.enter_scroll_annotation(
                                controller.clone(),
                                selection,
                                bar_origin,
                                window,
                                cx,
                            )
                        });
                    })
                    .ok();
            }
        });
        cx.notify();
    }

    pub fn finish_scroll_annotation(&mut self, cx: &mut Context<Self>) {
        self.leave_scroll_annotation(true, true, cx);
    }

    fn leave_scroll_annotation(&mut self, resume: bool, reopen_bar: bool, cx: &mut Context<Self>) {
        let Some((id, frame, bar, mode)) = self.scroll.as_mut().and_then(|active| {
            let mode = active.annotation_mode.take()?;
            active.annotations.commit();
            Some((active.id, active.frame.clone(), active.bar, mode))
        }) else {
            return;
        };
        let keep_paused = resume && !mode.resume_auto && mode.was_paused;
        if !keep_paused && let Some(active) = self.scroll.as_mut() {
            Arc::make_mut(&mut active.snapshot).paused = false;
        }
        let controller = cx.entity();
        cx.defer(move |cx| {
            controller.update(cx, |this, cx| {
                let Some(active) = this.scroll.as_mut() else {
                    return;
                };
                if active.id != id || active.annotation_mode.is_some() {
                    return;
                }
                if let Some(frame) = frame {
                    frame
                        .window
                        .update(cx, |_, window, cx| {
                            frame
                                .view
                                .update(cx, |view, cx| view.exit_scroll_annotation(window, cx));
                        })
                        .ok();
                }
                let reopen_params = (reopen_bar && active.bar.is_none() && !active.finishing)
                    .then_some((
                        active.id,
                        active.display_id,
                        active.display_bounds,
                        active.selection,
                        active.saved_bar_bounds,
                    ));
                if let Some(bar) = bar {
                    bar.update(cx, |_, window, _| window.activate_window()).ok();
                }
                let mut resume_auto_error = None;
                if !keep_paused && let Some(session) = active.session.as_ref() {
                    session.set_paused(false);
                    if resume && mode.resume_auto {
                        match session.set_auto_scroll_direction(true, mode.direction) {
                            Ok(()) => {
                                active.auto_scroll_intent = Some(mode.direction);
                                let snap = Arc::make_mut(&mut active.snapshot);
                                snap.auto_direction = mode.direction;
                                snap.auto_scrolling = true;
                            }
                            Err(err) => {
                                active.auto_scroll_intent = None;
                                Arc::make_mut(&mut active.snapshot).auto_scrolling = false;
                                resume_auto_error = Some(err);
                            }
                        }
                    }
                }
                if let Some((scroll_id, display_id, display_bounds, selection, saved_bar_bounds)) =
                    reopen_params
                {
                    this.open_scroll_bar(
                        scroll_id,
                        display_id,
                        display_bounds,
                        selection,
                        saved_bar_bounds,
                        cx,
                    );
                }
                match resume_auto_error {
                    Some(AutoScrollError::NeedsAccessibility) => {
                        log::warn!("auto-scroll resume requested without accessibility permission");
                        permissions::request(Permission::Accessibility);
                        this.open_panel(Panel::Permissions, cx);
                        this.inform(t!("scroll.accessibility_needed").to_string(), cx);
                    }
                    Some(err) => {
                        this.fail(format!("{err}"), cx);
                    }
                    None => {}
                }
                log::info!(
                    "scroll annotation finished: resume_auto={} direction={:?} keep_paused={}",
                    resume && mode.resume_auto,
                    mode.direction,
                    keep_paused
                );
                cx.notify();
            });
        });
        cx.notify();
    }

    pub fn begin_scroll_annotation(
        &mut self,
        x: f32,
        y: f32,
        double_click: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        if active.finishing
            || (active.annotation_mode.is_some() && active.snapshot.pause_frame.is_none())
        {
            return;
        }
        if active.annotation_mode.is_none()
            && active.snapshot.auto_scrolling
            && !active.annotation_auto_resume
        {
            active.annotation_auto_resume = true;
            if let Some(session) = active.session.as_ref() {
                let _ = session.set_auto_scroll(false);
            }
            Arc::make_mut(&mut active.snapshot).auto_scrolling = false;
        }
        annotate::input::press(&mut active.annotations, [x, y], double_click);
        cx.notify();
    }

    pub fn move_scroll_annotation(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        let viewport = if let Some(mode) = active.annotation_mode.as_ref() {
            [
                active.snapshot.width as f32 / active.scale,
                mode.origin_y as f32 / active.scale + active.selection.size.height.as_f32(),
            ]
        } else {
            [
                active.snapshot.width as f32 / active.scale,
                active.snapshot.height as f32 / active.scale,
            ]
        };
        if annotate::input::drag(&mut active.annotations, [x, y], viewport) {
            cx.notify();
        }
    }

    pub fn end_scroll_annotation(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        annotate::input::release(&mut active.annotations);
        if !active.annotations.is_typing() {
            Self::resume_scroll_annotation_auto(active);
        }
        cx.notify();
    }

    pub fn shift_scroll_annotation_origin(&mut self, delta: i64, cx: &mut Context<Self>) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        if delta == 0 {
            return;
        }
        let Some(mode) = active.annotation_mode.as_mut() else {
            return;
        };
        let Some(frame) = active.snapshot.pause_frame.as_ref() else {
            return;
        };
        let max_origin = (active.snapshot.height as i64 - frame.height() as i64).max(0);
        let base = mode
            .requested_origin
            .unwrap_or(active.snapshot.viewport_origin_y);
        let origin = (base + delta).clamp(0, max_origin);
        if origin == base {
            return;
        }
        mode.requested_origin = Some(origin);
        if let Some(session) = active.session.as_ref() {
            session.set_annotation_origin(origin);
        }
        cx.notify();
    }

    pub fn set_scroll_annotation_tool(
        &mut self,
        tool: crate::annotate::Tool,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        active.annotations.deselect();
        active.annotations.set_tool(tool);
        Self::resume_scroll_annotation_auto(active);
        cx.notify();
    }

    pub fn undo_scroll_annotation(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        active.annotations.undo();
        Self::resume_scroll_annotation_auto(active);
        cx.notify();
    }

    pub fn clear_scroll_annotations(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        active.annotations.clear_undoable();
        Self::resume_scroll_annotation_auto(active);
        cx.notify();
    }

    pub fn delete_scroll_annotation(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        if active.annotations.delete_selected() {
            cx.notify();
        }
    }

    pub fn set_scroll_annotation_color(&mut self, color: u32, cx: &mut Context<Self>) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        active.annotations.set_color(color);
        cx.notify();
    }

    pub fn set_scroll_annotation_size(&mut self, size: f32, cx: &mut Context<Self>) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        active.annotations.set_size(size);
        cx.notify();
    }

    pub fn persist_scroll_annotation_defaults(&self, tools: ToolSet, cx: &mut Context<Self>) {
        if let Some(defaults) = self.scroll_annotations().map(Layer::config) {
            crate::annotation_style::persist_tool_defaults(defaults, tools, cx);
        }
    }

    pub fn scroll_text_key(&mut self, key: annotate::input::TextKey<'_>, cx: &mut Context<Self>) {
        use annotate::input::TextKey;
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        annotate::input::apply_text_key(&mut active.annotations, key);
        if matches!(key, TextKey::Commit | TextKey::Cancel) {
            Self::resume_scroll_annotation_auto(active);
        }
        cx.notify();
    }

    pub fn replace_scroll_annotation_text(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(active) = self.scroll.as_mut() {
            active.annotations.replace_text(range, text);
            cx.notify();
        }
    }

    pub fn replace_and_mark_scroll_annotation_text(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(active) = self.scroll.as_mut() {
            active.annotations.replace_and_mark_text(range, text);
            cx.notify();
        }
    }

    pub fn unmark_scroll_annotation_text(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = self.scroll.as_mut() {
            active.annotations.unmark_text();
            cx.notify();
        }
    }

    pub fn scroll_annotation_scale(&self) -> Option<f32> {
        self.scroll.as_ref().map(|active| active.scale)
    }

    fn resume_scroll_annotation_auto(active: &mut ActiveScroll) {
        if active.annotation_mode.is_some() || !active.annotation_auto_resume {
            return;
        }
        active.annotation_auto_resume = false;
        if let Some(session) = active.session.as_ref()
            && session.set_auto_scroll(true).is_ok()
        {
            active.auto_scroll_intent = Some(active.snapshot.auto_direction);
            Arc::make_mut(&mut active.snapshot).auto_scrolling = true;
        }
    }

    fn sync_scroll_annotation_content(&mut self, snap: &ScrollSnapshot) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        Self::sync_scroll_annotation_shapes(
            &mut active.annotations,
            &mut active.annotation_content_shift,
            &mut active.annotation_reset_pending,
            active.scale,
            snap.content_shift,
        );
    }

    pub(super) fn sync_scroll_annotation_shapes(
        annotations: &mut Layer,
        content_shift: &mut u32,
        reset_pending: &mut bool,
        scale: f32,
        shift: u32,
    ) {
        if *reset_pending {
            if shift == 0 {
                *reset_pending = false;
                *content_shift = 0;
            }
            return;
        }
        let delta = i64::from(shift) - i64::from(*content_shift);
        if delta != 0 {
            let scale = if scale.is_finite() && scale > 0.1 {
                scale
            } else {
                1.0
            };
            annotations.translate(0.0, delta as f32 / scale);
            *content_shift = shift;
        }
    }

    pub(super) fn start_scroll(
        &mut self,
        (monitor_id, region, display_id, display_bounds, selection): (
            u32,
            snapit_capture::Region,
            Option<gpui_kit::DisplayId>,
            Bounds<Pixels>,
            Bounds<Pixels>,
        ),
        scale: f32,
        cx: &mut Context<Self>,
    ) {
        self.log_operation = Some(crate::logging::begin_scroll());
        log::info!("scroll start: display={monitor_id} region={region:?} scale={scale}");
        self.busy = Some(Busy::Capturing);
        self.last_display_id = display_id;
        let options = ScrollOptions::default().with_scale(scale);
        let Some(overlay) = self.take_recording_overlay(display_id, cx) else {
            self.busy = None;
            self.fail(
                t!(
                    "controller.scroll_start_failed",
                    error = "overlay window is gone"
                )
                .to_string(),
                cx,
            );
            self.retire_log_operation();
            return;
        };
        let scroll_id = self.workflow_serial.advance();
        let overlay_handle = overlay.window;
        let overlay_view = overlay.view.clone();
        self.scroll = Some(ActiveScroll {
            id: scroll_id,
            session: None,
            start: Some(ScrollStart::default()),
            bar: None,
            saved_bar_bounds: None,
            preview: None,
            frame: Some(overlay),
            display_id,
            display_bounds,
            selection,
            scale,
            snapshot: Arc::new(ScrollSnapshot::default()),
            annotations: Layer::new(AppSettings::get(cx).annotations.clone()),
            annotation_content_shift: 0,
            annotation_reset_pending: false,
            annotation_auto_resume: false,
            auto_scroll_intent: None,
            annotation_mode: None,
            preview_visible: true,
            finishing: false,
            pending_finish: None,
            last_warning: false,
        });
        self.sync_live_scroll_capture(cx);
        self.open_scroll_bar(scroll_id, display_id, display_bounds, selection, None, cx);
        self.open_scroll_preview(scroll_id, display_id, display_bounds, selection, cx);
        let controller = cx.entity();
        let entered = overlay_handle.update(cx, |_, window, cx| {
            overlay_view.update(cx, |view, cx| view.enter_recording(selection, window, cx));
            after_presented_frame(window, cx, move |_, cx| {
                controller.update(cx, |this, cx| {
                    if this
                        .scroll
                        .as_ref()
                        .is_some_and(|active| active.id == scroll_id)
                    {
                        let start = this
                            .scroll
                            .as_ref()
                            .and_then(|active| active.start.clone())
                            .expect("current scroll capture has a start token");
                        this.spawn_scroll(scroll_id, (monitor_id, region), options, start, cx);
                    }
                });
            });
        });
        if entered.is_err() {
            self.busy = None;
            self.finish_scroll_ui(true, cx);
            self.fail(
                t!("controller.scroll_start_failed", error = "overlay").to_string(),
                cx,
            );
            self.retire_log_operation();
        }
    }

    fn spawn_scroll(
        &mut self,
        scroll_id: OperationToken,
        (monitor_id, region): (u32, snapit_capture::Region),
        options: ScrollOptions,
        start: ScrollStart,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let session = cx
                .background_spawn(async move {
                    ScrollSession::start_with_cancel(monitor_id, region, options, start)
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(active) = this.scroll.as_mut() else {
                    if let Ok(session) = session {
                        discard_stale_scroll(session);
                    }
                    return;
                };
                if active.id != scroll_id {
                    if let Ok(session) = session {
                        discard_stale_scroll(session);
                    }
                    return;
                }
                this.busy = None;
                match session {
                    Ok(session) => {
                        let snap = session.snapshot();
                        active.start = None;
                        active.snapshot = snap;
                        active.session = Some(session);
                        let pending_finish = active.pending_finish.take();
                        cx.notify();
                        Self::tick_scroll(scroll_id, cx);
                        if let Some(action) = pending_finish {
                            this.finish_scroll(action, cx);
                        }
                    }
                    Err(err) => {
                        this.finish_scroll_ui(true, cx);
                        this.fail(
                            t!("controller.scroll_start_failed", error = format!("{err:#}"))
                                .to_string(),
                            cx,
                        );
                        this.retire_log_operation();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn tick_scroll(scroll_id: OperationToken, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(SCROLL_TICK).await;
                let keep_ticking = this.update(cx, |this, cx| {
                    let (changed, warn_changed, warn_now, frame, snap) = {
                        let Some(active) = this.scroll.as_mut() else {
                            return false;
                        };
                        if active.id != scroll_id || active.finishing {
                            return false;
                        }
                        let Some(session) = active.session.as_ref() else {
                            return false;
                        };
                        let snap = session.snapshot();
                        let warn_now = snap.warning.is_some();
                        let changed = snap.preview_revision != active.snapshot.preview_revision
                            || snap.status != active.snapshot.status
                            || snap.warning != active.snapshot.warning
                            || snap.auto_scrolling != active.snapshot.auto_scrolling
                            || snap.direction != active.snapshot.direction
                            || snap.auto_direction != active.snapshot.auto_direction
                            || snap.paused != active.snapshot.paused
                            || snap.height != active.snapshot.height
                            || snap.frame_height != active.snapshot.frame_height
                            || snap.preview_range != active.snapshot.preview_range
                            || snap.content_shift != active.snapshot.content_shift
                            || snap.viewport_origin_y != active.snapshot.viewport_origin_y
                            || snap.pause_revision != active.snapshot.pause_revision
                            || snap.pause_frame.is_some() != active.snapshot.pause_frame.is_some()
                            || snap.started != active.snapshot.started;
                        let warn_changed = warn_now != active.last_warning;
                        active.last_warning = warn_now;
                        if snap.auto_scrolling {
                            active.auto_scroll_intent = Some(snap.auto_direction);
                        } else if snap.status == ScrollStatus::ReachedEnd {
                            active.auto_scroll_intent = None;
                        }
                        active.snapshot = snap.clone();
                        if let Some(mode) = active.annotation_mode.as_mut()
                            && snap.paused
                            && snap.pause_frame.is_some()
                        {
                            mode.origin_y = snap.viewport_origin_y;
                        }
                        let frame = active.frame.clone();
                        (changed, warn_changed, warn_now, frame, snap)
                    };
                    this.sync_scroll_annotation_content(&snap);
                    if warn_changed && let Some(frame) = frame {
                        let view = frame.view.clone();
                        frame
                            .window
                            .update(cx, |_, _, cx| {
                                view.update(cx, |view, cx| view.set_live_warning(warn_now, cx));
                            })
                            .ok();
                    }
                    if changed {
                        cx.notify();
                    }
                    if snap.status == ScrollStatus::Failed {
                        let error = snap
                            .error
                            .clone()
                            .unwrap_or_else(|| "scroll capture failed".to_string());
                        this.cancel_scroll(cx);
                        this.fail(
                            t!("controller.scroll_failed", error = error).to_string(),
                            cx,
                        );
                        this.retire_log_operation();
                        return false;
                    }
                    true
                });
                if !matches!(keep_ticking, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn open_scroll_bar(
        &mut self,
        scroll_id: OperationToken,
        display_id: Option<gpui_kit::DisplayId>,
        display_bounds: Bounds<Pixels>,
        selection: Bounds<Pixels>,
        override_bounds: Option<Bounds<Pixels>>,
        cx: &mut Context<Self>,
    ) {
        let mut bar = scroll_bar_bounds(display_bounds, selection);
        if let Some(saved) = override_bounds {
            let min_x = display_bounds.origin.x;
            let max_x =
                (display_bounds.origin.x + display_bounds.size.width - bar.size.width).max(min_x);
            let min_y = display_bounds.origin.y;
            let max_y = (display_bounds.origin.y + display_bounds.size.height
                - px(crate::scroll_bar::SCROLL_BAR_EXPANDED_HEIGHT))
            .max(min_y);
            bar.origin = gpui_kit::point(
                saved.origin.x.max(min_x).min(max_x),
                saved.origin.y.max(min_y).min(max_y),
            );
        }
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bar)),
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
        let controller = cx.entity();
        cx.defer(move |cx| {
            let view_controller = controller.clone();
            let opened = open_popup(Popup::control("scroll bar"), options, cx, |options, cx| {
                cx.open_window(options, |window, cx| {
                    cx.new(|cx| ScrollBar::new(view_controller, window, cx))
                })
            })
            .map(AnyWindowHandle::from)
            .inspect_err(|err| log::error!("failed to open scroll bar: {err:#}"));
            let Ok(handle) = opened else {
                controller.update(cx, |this, cx| {
                    if this.scroll.as_ref().is_some_and(|a| a.id == scroll_id) {
                        this.cancel_scroll(cx);
                        this.fail(
                            t!("controller.scroll_start_failed", error = "scroll bar").to_string(),
                            cx,
                        );
                    }
                });
                return;
            };
            let orphaned = controller.update(cx, |this, _| match this.scroll.as_mut() {
                Some(active) if active.id == scroll_id && active.annotation_mode.is_none() => {
                    active.bar = Some(handle);
                    false
                }
                _ => true,
            });
            if orphaned {
                handle
                    .update(cx, |_, window, _| crate::overlay::close_window(window))
                    .ok();
            }
        });
    }

    fn open_scroll_preview(
        &mut self,
        scroll_id: OperationToken,
        display_id: Option<gpui_kit::DisplayId>,
        display_bounds: Bounds<Pixels>,
        selection: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let controller = cx.entity();
        cx.defer(move |cx| {
            let (bar_handle, saved_bar_bounds) = {
                let this = controller.read(cx);
                let Some(active) = this
                    .scroll
                    .as_ref()
                    .filter(|active| active.id == scroll_id && active.preview_visible)
                else {
                    return;
                };
                (active.bar, active.saved_bar_bounds)
            };
            let live_bar_bounds = bar_handle
                .and_then(|handle| handle.update(cx, |_, window, _| window.bounds()).ok());
            let bar_bounds = live_bar_bounds
                .or(saved_bar_bounds)
                .unwrap_or_else(|| scroll_bar_bounds(display_bounds, selection));
            let bounds = scroll_preview_bounds(display_bounds, selection, bar_bounds);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                focus: false,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: true,
                is_resizable: false,
                is_minimizable: false,
                display_id,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            };
            let view_controller = controller.clone();
            let opened = open_popup(
                Popup::control("scroll preview"),
                options,
                cx,
                |options, cx| {
                    cx.open_window(options, |window, cx| {
                        cx.new(|cx| ScrollPreview::new(view_controller, window, cx))
                    })
                },
            )
            .map(AnyWindowHandle::from)
            .inspect_err(|err| log::error!("failed to open scroll preview: {err:#}"));
            let Ok(handle) = opened else {
                return;
            };
            let orphaned = controller.update(cx, |this, _| match this.scroll.as_mut() {
                Some(active) if active.id == scroll_id && active.preview_visible => {
                    active.preview = Some(handle);
                    false
                }
                _ => true,
            });
            if orphaned {
                handle
                    .update(cx, |_, window, _| crate::overlay::close_window(window))
                    .ok();
            }
        });
    }

    pub fn toggle_scroll_auto(&mut self, cx: &mut Context<Self>) {
        if self.is_scroll_annotating() {
            return;
        }
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        let Some(session) = active.session.as_ref() else {
            return;
        };
        let next = !active.snapshot.auto_scrolling;
        match session.set_auto_scroll(next) {
            Ok(()) => {
                active.auto_scroll_intent = next.then_some(active.snapshot.auto_direction);
                active.snapshot = session.snapshot();
                cx.notify();
            }
            Err(AutoScrollError::NeedsAccessibility) => {
                log::warn!("auto-scroll requested without accessibility permission");
                permissions::request(Permission::Accessibility);
                self.open_panel(Panel::Permissions, cx);
                self.inform(t!("scroll.accessibility_needed").to_string(), cx);
            }
            Err(err) => {
                self.fail(format!("{err}"), cx);
            }
        }
    }

    pub fn set_scroll_auto_direction(
        &mut self,
        direction: ScrollDirection,
        cx: &mut Context<Self>,
    ) {
        if let Some(active) = self.scroll.as_mut()
            && let Some(mode) = active.annotation_mode.as_mut()
        {
            mode.resume_auto = true;
            mode.direction = direction;
            self.leave_scroll_annotation(true, true, cx);
            return;
        }
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        let Some(session) = active.session.as_ref() else {
            return;
        };
        let enabled =
            !active.snapshot.auto_scrolling || active.snapshot.auto_direction != direction;
        match session.set_auto_scroll_direction(enabled, direction) {
            Ok(()) => {
                active.auto_scroll_intent = enabled.then_some(direction);
                active.snapshot = session.snapshot();
                cx.notify();
            }
            Err(AutoScrollError::NeedsAccessibility) => {
                log::warn!("auto-scroll requested without accessibility permission");
                permissions::request(Permission::Accessibility);
                self.open_panel(Panel::Permissions, cx);
                self.inform(t!("scroll.accessibility_needed").to_string(), cx);
            }
            Err(err) => {
                self.fail(format!("{err}"), cx);
            }
        }
    }

    pub fn scroll_bar_local_origin(&self) -> Option<gpui_kit::Point<Pixels>> {
        let active = self.scroll.as_ref()?;
        let bounds = active
            .saved_bar_bounds
            .unwrap_or_else(|| scroll_bar_bounds(active.display_bounds, active.selection));
        Some(bounds.origin - active.display_bounds.origin)
    }

    pub fn set_scroll_bar_local_origin(&mut self, local: gpui_kit::Point<Pixels>) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        active.saved_bar_bounds = Some(Bounds::new(
            active.display_bounds.origin + local,
            gpui_kit::size(
                px(crate::scroll_bar::SCROLL_BAR_SIZE.0),
                px(crate::scroll_bar::SCROLL_BAR_SIZE.1),
            ),
        ));
    }

    pub fn toggle_scroll_preview(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        active.preview_visible = !active.preview_visible;
        if active.preview_visible {
            let id = active.id;
            let display_id = active.display_id;
            let display_bounds = active.display_bounds;
            let selection = active.selection;
            if active.preview.is_none() {
                self.open_scroll_preview(id, display_id, display_bounds, selection, cx);
            }
        } else if let Some(handle) = active.preview.take() {
            cx.defer(move |cx| {
                handle
                    .update(cx, |_, window, _| crate::overlay::close_window(window))
                    .ok();
            });
        }
        cx.notify();
    }

    pub fn reset_scroll(&mut self, cx: &mut Context<Self>) {
        self.leave_scroll_annotation(false, true, cx);
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        if let Some(session) = active.session.as_ref() {
            session.reset();
            active.annotations.clear();
            active.annotation_content_shift = 0;
            active.annotation_reset_pending = true;
            active.annotation_auto_resume = false;
            active.auto_scroll_intent = None;
            active.snapshot = session.snapshot();
            cx.notify();
        }
    }

    pub fn cancel_scroll(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        if active.finishing {
            return;
        }
        if let Some(start) = active.start.take() {
            start.cancel();
        }
        if let Some(session) = active.session.take() {
            discard_stale_scroll(session);
        }
        self.busy = None;
        self.finish_scroll_ui(true, cx);
        log::info!("scroll capture discarded");
        self.retire_log_operation();
        self.resume_queued_capture(cx);
    }

    pub fn finish_scroll(&mut self, action: ScrollFinishAction, cx: &mut Context<Self>) {
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        if active.finishing {
            return;
        }
        self.leave_scroll_annotation(false, false, cx);
        let Some(active) = self.scroll.as_mut() else {
            return;
        };
        if active.session.is_none() {
            if active.start.is_some() {
                active.pending_finish = Some(action);
                cx.notify();
            } else {
                self.cancel_scroll(cx);
            }
            return;
        }
        let usage = match action {
            ScrollFinishAction::Export(StillAction::Recognize) | ScrollFinishAction::Edit => {
                WatermarkUse::Skip
            }
            ScrollFinishAction::Export(action) => action.watermark(),
        };
        let watermark = match usage.resolve(cx) {
            Ok(spec) => spec,
            Err(err) => {
                if let Some(session) = active.session.take() {
                    discard_stale_scroll(session);
                }
                self.finish_scroll_ui(true, cx);
                self.fail(
                    t!("controller.watermark_failed", error = format!("{err:#}")).to_string(),
                    cx,
                );
                self.retire_log_operation();
                self.resume_queued_capture(cx);
                return;
            }
        };
        let session = active.session.take().expect("checked above");
        let mut annotations = active.annotations.clone();
        let mut annotation_content_shift = active.annotation_content_shift;
        let mut annotation_reset_pending = active.annotation_reset_pending;
        let scale = active.scale;
        let display_id = active.display_id;
        active.finishing = true;
        self.busy = Some(Busy::Encoding);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let handle = std::thread::Builder::new()
                .name("snapit-scroll-finish".into())
                .spawn(move || {
                    session.finish().map(|result| {
                        result.map(|(image, content_shift)| {
                            Self::sync_scroll_annotation_shapes(
                                &mut annotations,
                                &mut annotation_content_shift,
                                &mut annotation_reset_pending,
                                scale,
                                content_shift,
                            );
                            annotations.commit();
                            (image, Arc::new(annotations.committed().to_vec()))
                        })
                    })
                });
            let image = match handle {
                Ok(handle) => {
                    while !handle.is_finished() {
                        cx.background_executor()
                            .timer(Duration::from_millis(4))
                            .await;
                    }
                    match handle.join() {
                        Ok(res) => res,
                        Err(_) => Err(anyhow::anyhow!("scroll finish thread crashed")),
                    }
                }
                Err(err) => Err(err.into()),
            };
            this.update(cx, |this, cx| {
                let restore_app = !matches!(&image, Ok(Some(_)))
                    || matches!(
                        action,
                        ScrollFinishAction::Export(StillAction::Copy | StillAction::Pin)
                    );
                this.finish_scroll_ui(restore_app, cx);
                let hands_off_export = matches!(&image, Ok(Some(_)))
                    && matches!(action, ScrollFinishAction::Export(a) if a.asynchronous_export());
                match image {
                    Ok(Some((image, shapes))) => match action {
                        ScrollFinishAction::Edit => this.open_image_editor(
                            ImageSource::from(image),
                            None,
                            scale,
                            display_id,
                            shapes,
                            false,
                            cx,
                        ),
                        ScrollFinishAction::Export(action) => {
                            let captured =
                                Captured::new(image, None, scale, Some(shapes), watermark);
                            this.dispatch_still(action, captured, StillOrigin::Scroll, cx);
                        }
                    },
                    Ok(None) => {
                        this.fail(t!("controller.scroll_empty").to_string(), cx);
                    }
                    Err(err) => {
                        this.fail(
                            t!("controller.scroll_failed", error = format!("{err:#}")).to_string(),
                            cx,
                        );
                    }
                }
                if !hands_off_export {
                    this.retire_log_operation();
                }
                this.resume_queued_capture(cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_scroll_ui(&mut self, restore_app: bool, cx: &mut Context<Self>) {
        self.leave_scroll_annotation(false, false, cx);
        if restore_app {
            self.restore_previous_app();
        } else {
            self.pending_restore_app = None;
        }
        let windows = self
            .scroll
            .take()
            .map(|active| (active.bar, active.preview, active.frame.map(|f| f.window)));
        self.sync_live_scroll_capture(cx);
        if let Some((bar, preview, frame)) = windows {
            cx.defer(move |cx| {
                for handle in [bar, preview, frame].into_iter().flatten() {
                    handle
                        .update(cx, |_, window, _| crate::overlay::close_window(window))
                        .ok();
                }
            });
        }
        if matches!(self.busy, Some(Busy::Encoding)) && self.busy_owner.is_none() {
            self.busy = None;
        }
        cx.notify();
    }
}
