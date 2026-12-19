//! App-wide workflow: freeze → select → copy / save / recognize / record.
//!
//! The controller is a global entity so the tray, hotkeys, OCR panel, overlays
//! and the recording bar all drive the same state machine.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Context, Entity, Global, Pixels,
    SharedString, Subscription, Task, TitlebarOptions, WeakEntity, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions, px, size,
};
use snapit_capture::{HdrImage, ImageSource, RgbaImage, WatermarkSpec};
use snapit_ocr::{OcrEngine, OcrOptions};
use snapit_recorder::{ClickEffect, RecordFormat, RecordOptions, Recorder, RecorderStart};
use snapit_scroll::{
    AutoScrollError, ScrollDirection, ScrollOptions, ScrollSession, ScrollSnapshot, ScrollStart,
    ScrollStatus,
};
use snapit_store::{EntryKind, ImageFormat as SaveFormat, WatermarkTarget};

use crate::annotate::{self, Layer, Shape};
use crate::annotation_style::ToolSet;
use crate::appearance;
use crate::clipboard;
use crate::export::{ExportComposition, WatermarkUse};
use crate::history_store::HistoryStore;
use crate::history_view::HistoryView;
use crate::hotkey::HotkeyAction;
use crate::image_editor::ImageEditorView;
use crate::live_annotate::{LiveEvent, LiveSession};
use crate::native_window::{Popup, open_popup};
use crate::ocr_view::OcrView;
use crate::overlay::{OverlayView, after_presented_frame};
use crate::permission_view::PermissionView;
use crate::permissions::{self, Permission};
use crate::pin;
use crate::recording_bar::{BAR_SIZE, RecordingBar};
use crate::scroll_bar::{ScrollBar, ScrollPreview, scroll_bar_bounds, scroll_preview_bounds};
use crate::session::{self, CaptureIntent, CaptureSession, SessionCommand, SessionSlot};
use crate::settings::AppSettings;
use crate::settings_view::{self, SettingsPage, SettingsView};
use crate::update_view::UpdateView;

const RECORDING_TICK: Duration = Duration::from_millis(250);
const SCROLL_TICK: Duration = Duration::from_millis(16);

/// Issued on the UI thread. A job keeps its token across awaits and may
/// only complete the operation that still owns it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OperationToken(u64);

impl OperationToken {
    fn advance(&mut self) -> Self {
        self.0 = self.0.wrapping_add(1);
        *self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollFinishAction {
    Export(StillAction),
    Edit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StillAction {
    Copy,
    Save,
    Pin,
    Recognize,
}

impl StillAction {
    pub(crate) fn watermark(self) -> WatermarkUse {
        match self {
            Self::Recognize => WatermarkUse::History,
            Self::Copy | Self::Save | Self::Pin => {
                WatermarkUse::Export(WatermarkTarget::Screenshot)
            }
        }
    }

    fn from_command(command: SessionCommand) -> Option<Self> {
        match command {
            SessionCommand::Copy => Some(Self::Copy),
            SessionCommand::Save => Some(Self::Save),
            SessionCommand::Pin => Some(Self::Pin),
            SessionCommand::Recognize => Some(Self::Recognize),
            SessionCommand::Edit
            | SessionCommand::Cancel
            | SessionCommand::Scroll
            | SessionCommand::Record(_) => None,
        }
    }

    fn asynchronous_export(self) -> bool {
        matches!(self, Self::Copy | Self::Save)
    }
}

pub(crate) enum StillOrigin {
    Selection(Option<pin::Placement>),
    Scroll,
    Editor(WeakEntity<ImageEditorView>),
}

#[derive(Clone, Debug, Default)]
pub enum OcrState {
    #[default]
    Idle,
    Running,
    Done {
        text: SharedString,
        engine: &'static str,
    },
    Failed(SharedString),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Busy {
    Capturing,
    Encoding,
}

struct ActiveSelection {
    session: Entity<CaptureSession>,
    /// `slot` keys each overlay to the session frame that fills it.
    overlays: Vec<OverlayWindow>,
    _subscription: Subscription,
}

#[derive(Clone)]
struct OverlayWindow {
    slot: usize,
    window: AnyWindowHandle,
    view: Entity<OverlayView>,
}

/// Live screen drawing while it runs. It coexists with captures, recordings
/// and scroll capture, so it is deliberately not part of `is_busy`.
struct ActiveLive {
    session: Entity<LiveSession>,
    _subscription: Subscription,
}

/// What a global shortcut does, given what is running. Live drawing comes
/// first: its shortcut toggles drawing and must never stop a recording or
/// finish a scroll capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HotkeyRoute {
    Live,
    /// Stop the recording, then run the action.
    StopRecording,
    /// Finish the scroll capture; `queue` runs the action afterwards.
    FinishScroll {
        queue: bool,
    },
    Capture,
}

fn hotkey_route(action: HotkeyAction, recording: bool, scrolling: bool) -> HotkeyRoute {
    if action == HotkeyAction::LiveAnnotation {
        HotkeyRoute::Live
    } else if recording {
        HotkeyRoute::StopRecording
    } else if scrolling {
        HotkeyRoute::FinishScroll {
            queue: action != HotkeyAction::Scroll,
        }
    } else {
        HotkeyRoute::Capture
    }
}

mod copies;
mod ocr;
mod recording;
mod scroll;

enum RecordingPhase {
    Starting(RecorderStart),
    Capturing(Recorder),
    Encoding,
}

impl RecordingPhase {
    fn recorder(&self) -> Option<&Recorder> {
        match self {
            Self::Capturing(recorder) => Some(recorder),
            _ => None,
        }
    }

    fn start(&self) -> Option<RecorderStart> {
        match self {
            Self::Starting(start) => Some(start.clone()),
            _ => None,
        }
    }
}

struct ActiveRecording {
    /// Distinguishes delayed callbacks from an older recording session.
    id: OperationToken,
    phase: RecordingPhase,
    bar: Option<AnyWindowHandle>,
    /// The recorded display's overlay, kept on screen as the region highlight.
    frame: Option<AnyWindowHandle>,
    /// Kept here so the bar can name the container while the encoder owns the
    /// `Recorder`.
    format: RecordFormat,
    /// Where the `.part` file is renamed once encoding finishes.
    dest: PathBuf,
    /// The file the recorder is writing; removed if encoding fails.
    part: PathBuf,
    /// The live drawing canvases the recorder keeps (macOS window numbers).
    kept_windows: Vec<u32>,
}

struct ScrollAnnotationMode {
    origin_y: i64,
    resume_auto: bool,
    was_paused: bool,
    direction: ScrollDirection,
    requested_origin: Option<i64>,
}

struct ActiveScroll {
    id: OperationToken,
    session: Option<ScrollSession>,
    start: Option<ScrollStart>,
    bar: Option<AnyWindowHandle>,
    saved_bar_bounds: Option<Bounds<Pixels>>,
    preview: Option<AnyWindowHandle>,
    frame: Option<OverlayWindow>,
    display_id: Option<gpui_kit::DisplayId>,
    display_bounds: Bounds<Pixels>,
    selection: Bounds<Pixels>,
    scale: f32,
    snapshot: Arc<ScrollSnapshot>,
    annotations: Layer,
    annotation_content_shift: u32,
    annotation_reset_pending: bool,
    annotation_auto_resume: bool,
    auto_scroll_intent: Option<ScrollDirection>,
    annotation_mode: Option<ScrollAnnotationMode>,
    preview_visible: bool,
    finishing: bool,
    pending_finish: Option<ScrollFinishAction>,
    last_warning: bool,
}

fn annotation_auto_direction(
    snapshot: &ScrollSnapshot,
    intent: Option<ScrollDirection>,
) -> Option<ScrollDirection> {
    if snapshot.paused || snapshot.status == ScrollStatus::ReachedEnd {
        None
    } else if snapshot.auto_scrolling {
        Some(snapshot.auto_direction)
    } else {
        intent
    }
}

/// A cropped selection with one frozen composition shared by every export.
#[derive(Clone)]
pub struct Captured {
    pub clean_sdr: Arc<ImageSource>,
    pub composition: Arc<ExportComposition>,
    pub scale: f32,
}

impl Captured {
    pub(crate) fn from_parts(
        image: impl Into<ImageSource>,
        hdr: Option<HdrImage>,
        layout_scale: f32,
        shapes: Option<Arc<Vec<Shape>>>,
        watermark: WatermarkSpec,
    ) -> Self {
        Self::new(image, hdr, layout_scale, shapes, watermark)
    }

    fn new(
        image: impl Into<ImageSource>,
        hdr: Option<HdrImage>,
        layout_scale: f32,
        shapes: Option<Arc<Vec<Shape>>>,
        watermark: WatermarkSpec,
    ) -> Self {
        let scale = if layout_scale.is_finite() {
            layout_scale.max(0.1)
        } else {
            1.0
        };
        let clean_sdr = Arc::new(image.into());
        let composition = Arc::new(ExportComposition::new(
            clean_sdr.clone(),
            hdr.map(Arc::new),
            shapes.unwrap_or_default(),
            Arc::new(watermark),
            scale,
        ));
        Self {
            clean_sdr,
            composition,
            scale,
        }
    }

    pub fn frozen(png: Arc<Vec<u8>>, preview: Arc<RgbaImage>, scale: f32, hdr: bool) -> Self {
        Self {
            clean_sdr: Arc::new(ImageSource::Memory(preview.clone())),
            composition: Arc::new(ExportComposition::frozen(png, preview, hdr)),
            scale: scale.max(0.1),
        }
    }
}

use crate::managed_file::Pending as PendingFile;

#[derive(Clone, Copy)]
pub(crate) struct PendingCopy {
    serial: OperationToken,
    revision: Option<i64>,
}

impl PendingCopy {
    fn current(self, latest: OperationToken, revision: Option<i64>) -> bool {
        self.serial == latest && (self.revision.is_none() || self.revision == revision)
    }
}

enum ClipboardPayload {
    Image(clipboard::ClipboardImage),
    /// Temp-dir PNG file owned by this copy: removed when superseded/replaced/failed.
    ManagedFile(PendingFile),
}

#[derive(Debug)]
enum CopyOutcome {
    Image,
    File(clipboard::FileCopy),
}

impl CopyOutcome {
    fn message(&self, width: u32, height: u32) -> String {
        match self {
            Self::File(clipboard::FileCopy::PathText) => t!("history.copied_path").to_string(),
            _ => t!("controller.copy_done", width = width, height = height).to_string(),
        }
    }
}

impl ClipboardPayload {
    /// Return the path that must remain alive after a successful write.
    fn publish(
        self,
        revision: Option<i64>,
        cx: &App,
    ) -> anyhow::Result<(CopyOutcome, Option<PathBuf>)> {
        match self {
            Self::Image(image) => {
                image.write(revision, cx)?;
                Ok((CopyOutcome::Image, None))
            }
            Self::ManagedFile(file) => {
                let kind = clipboard::copy_file_reference(file.path(), revision, cx)?;
                Ok((CopyOutcome::File(kind), Some(file.keep())))
            }
        }
    }
}

/// The app's singleton windows (settings / history / OCR results / permissions / update).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Ocr,
    Settings,
    History,
    Permissions,
    Update,
}

impl Panel {
    const COUNT: usize = 5;
    const ALL: [Self; Self::COUNT] = [
        Self::Ocr,
        Self::Settings,
        Self::History,
        Self::Permissions,
        Self::Update,
    ];
}

fn panel_title(panel: Panel) -> String {
    let key = match panel {
        Panel::Ocr => "controller.panel.ocr",
        Panel::Settings => "controller.panel.settings",
        Panel::History => "controller.panel.history",
        Panel::Permissions => "controller.panel.permissions",
        Panel::Update => "controller.panel.update",
    };
    t!(key).to_string()
}

#[derive(Default)]
struct PanelSlot {
    handle: Option<AnyWindowHandle>,
    pending: bool,
}

#[derive(Default)]
pub struct Controller {
    busy: Option<Busy>,
    /// Identifies the async operation allowed to release `busy`. Recording and
    /// scrolling own it directly and therefore leave this empty.
    busy_serial: OperationToken,
    busy_owner: Option<OperationToken>,
    panels: [PanelSlot; Panel::COUNT],
    settings_view: Option<WeakEntity<SettingsView>>,
    pending_settings_page: Option<SettingsPage>,
    selection: Option<ActiveSelection>,
    /// macOS: overlays already hidden with `orderOut` but whose GPUI teardown
    /// (~37 ms on the main thread) is deferred until the command's clipboard or
    /// file write has landed. Empty on Windows, where overlays are removed
    /// synchronously.
    pending_close: Vec<AnyWindowHandle>,
    recording: Option<ActiveRecording>,
    scroll: Option<ActiveScroll>,
    image_editors: Vec<AnyWindowHandle>,
    watermark_editor: Option<AnyWindowHandle>,
    workflow_serial: OperationToken,
    log_operation: Option<u64>,
    ocr: OcrState,
    ocr_revision: usize,
    ocr_engine_revision: u64,
    ocr_engine: Option<Arc<dyn OcrEngine>>,
    last_capture: Option<Captured>,
    clipboard_file: Option<PathBuf>,
    /// Only the newest screenshot or history copy may publish, replace the managed file,
    /// or announce completion. Older workers clean up only their own output.
    copy_serial: OperationToken,
    /// Screen the user last captured/recorded on. Panel windows (and their
    /// notifications) open there instead of always landing on the primary
    /// display in a multi-monitor setup.
    last_display_id: Option<gpui_kit::DisplayId>,
    /// Capture requested from the permission panel once access is granted.
    pending_capture: Option<CaptureIntent>,
    /// Action pressed while a recording was stopping. Encoding keeps `busy`
    /// set for seconds, so it is started once the container is finalised.
    queued_capture: Option<CaptureIntent>,
    /// macOS: PID of the other application that held focus before capture
    /// began so closing the overlay returns focus instead of raising open
    /// SnapIt windows in the background.
    pending_restore_app: Option<i32>,
    /// The user chose to capture without element snapping for this run.
    element_permission_acknowledged: bool,
    live: Option<ActiveLive>,
}

struct GlobalController(Entity<Controller>);

impl Global for GlobalController {}

impl Controller {
    pub fn init(cx: &mut App) -> Entity<Self> {
        let controller = cx.new(|_| Self {
            busy: None,
            busy_serial: OperationToken::default(),
            busy_owner: None,
            panels: Default::default(),
            settings_view: None,
            pending_settings_page: None,
            selection: None,
            pending_close: Vec::new(),
            recording: None,
            scroll: None,
            image_editors: Vec::new(),
            watermark_editor: None,
            workflow_serial: OperationToken::default(),
            log_operation: None,
            ocr: OcrState::Idle,
            ocr_revision: 0,
            ocr_engine_revision: 0,
            ocr_engine: None,
            last_capture: None,
            clipboard_file: None,
            copy_serial: OperationToken::default(),
            last_display_id: None,
            pending_capture: None,
            queued_capture: None,
            pending_restore_app: None,
            element_permission_acknowledged: false,
            live: None,
        });
        cx.set_global(GlobalController(controller.clone()));
        cx.on_window_closed(|cx, window_id| {
            // A window can close while this controller is mid-update, so
            // recompute after that update returns.
            cx.defer(move |cx| {
                Controller::global(cx).update(cx, |controller, cx| {
                    // Forget the slot: a closed panel must be recreated rather
                    // than "reactivated" through a handle that no longer has a
                    // window behind it.
                    for slot in &mut controller.panels {
                        if slot
                            .handle
                            .is_some_and(|handle| handle.window_id() == window_id)
                        {
                            slot.handle = None;
                        }
                    }
                    controller
                        .image_editors
                        .retain(|handle| handle.window_id() != window_id);
                    if controller
                        .watermark_editor
                        .is_some_and(|handle| handle.window_id() == window_id)
                    {
                        controller.watermark_editor = None;
                    }
                    controller.sync_dock_visible(cx);
                });
            });
        })
        .detach();
        #[cfg(target_os = "macos")]
        controller.update(cx, |controller, cx| controller.prewarm_ocr(cx));
        controller
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalController>().0.clone()
    }

    pub fn ocr(&self) -> &OcrState {
        &self.ocr
    }

    pub fn ocr_revision(&self) -> usize {
        self.ocr_revision
    }

    /// Whether a capture, recording or scroll capture is running. Live drawing
    /// is not: it runs alongside all of them.
    pub fn is_busy(&self) -> bool {
        self.busy.is_some()
            || self.selection.is_some()
            || self.recording.is_some()
            || self.scroll.is_some()
    }

    /// Start an owned async phase and return the token its completion must use.
    /// A late callback can never clear a newer operation's busy state.
    fn begin_busy(&mut self, state: Busy) -> OperationToken {
        let owner = self.busy_serial.advance();
        self.busy = Some(state);
        self.busy_owner = Some(owner);
        owner
    }

    fn finish_busy(&mut self, owner: OperationToken) -> bool {
        if self.busy_owner != Some(owner) {
            return false;
        }
        self.busy_owner = None;
        self.busy = None;
        true
    }

    /// Hand the capture/selection phase over to recording or scrolling, which
    /// manage `busy` directly. Any older callback keeps its stale token but can
    /// no longer release the new workflow.
    fn handoff_busy(&mut self) {
        self.busy_owner = None;
    }

    /// Clear the busy phase that a recording set directly. A Copy or Save that
    /// started meanwhile owns `busy` and releases it on its own completion.
    fn release_recording_busy(&mut self) {
        if self.busy_owner.is_none() {
            self.busy = None;
        }
    }

    fn retire_log_operation(&mut self) {
        if let Some(id) = self.log_operation.take() {
            crate::logging::retire_operation(id);
        }
    }

    fn retire_log_operation_after_update(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.log_operation.take() {
            cx.defer(move |_| {
                crate::logging::retire_operation(id);
            });
        }
    }

    /// Release a selection/capture only if no export replaced its owner.
    fn finish_selection_busy(&mut self, capture_busy: Option<OperationToken>) {
        if capture_busy.is_some_and(|owner| self.busy_owner == Some(owner))
            && let Some(owner) = capture_busy
        {
            self.finish_busy(owner);
        }
    }

    fn begin_ocr_attempt(&mut self) -> usize {
        self.ocr_revision += 1;
        self.ocr_revision
    }

    /// Claim an OCR result before any history or clipboard side effect. The
    /// revision advances immediately so duplicate/late completions are rejected.
    fn accept_ocr_result(&mut self, revision: usize) -> bool {
        if self.ocr_revision != revision {
            return false;
        }
        self.ocr_revision += 1;
        true
    }

    /// Hotkey entry point: start a capture, or stop an ongoing recording.
    ///
    /// Any capture shortcut still stops a recording (it is the only global way
    /// out of fullscreen capture), but the pressed action is no longer
    /// swallowed: it runs once the encoder has flushed. Pressing the GIF
    /// shortcut while a GIF is recording therefore starts the next one instead
    /// of just stopping. The live drawing shortcut is routed first and never
    /// stops anything (see [`hotkey_route`]).
    pub fn on_hotkey(&mut self, action: HotkeyAction, cx: &mut Context<Self>) {
        let route = hotkey_route(action, self.recording.is_some(), self.scroll.is_some());
        let intent = match action {
            HotkeyAction::Screenshot => Some(CaptureIntent::Choose),
            HotkeyAction::Scroll => Some(CaptureIntent::Scroll),
            HotkeyAction::Ocr => Some(CaptureIntent::Recognize),
            HotkeyAction::Gif => Some(CaptureIntent::Record(last_animation_format(cx))),
            HotkeyAction::Video => Some(CaptureIntent::Record(RecordFormat::Mp4)),
            HotkeyAction::LiveAnnotation => None,
        };
        match (route, intent) {
            (HotkeyRoute::Live, _) | (_, None) => self.toggle_live_annotation(cx),
            (HotkeyRoute::StopRecording, Some(intent)) => {
                self.queued_capture = Some(intent);
                self.stop_recording(cx);
            }
            (HotkeyRoute::FinishScroll { queue }, Some(intent)) => {
                if queue {
                    self.queued_capture = Some(intent);
                }
                self.finish_scroll(ScrollFinishAction::Export(StillAction::Copy), cx);
            }
            (HotkeyRoute::Capture, Some(intent)) => self.start_capture(intent, cx),
        }
    }

    pub fn is_live_annotating(&self) -> bool {
        self.live.is_some()
    }

    /// The live drawing shortcut, `--draw` and the tray: start live drawing
    /// in Drawing mode, or switch it between Drawing and pass-through. Only a
    /// capture selection on screen refuses it.
    pub fn toggle_live_annotation(&mut self, cx: &mut Context<Self>) {
        if self.selection.is_some() {
            self.hint_busy(cx);
            return;
        }
        if let Some(live) = &self.live {
            live.session.update(cx, |live, cx| live.toggle(cx));
            return;
        }
        let session = cx.new(LiveSession::new);
        let subscription = cx.subscribe(&session, |this, _, event: &LiveEvent, cx| {
            this.on_live_event(*event, cx)
        });
        let scrolling = self.scroll.is_some();
        session.update(cx, |live, cx| {
            live.set_scroll_capture(scrolling, cx);
            live.open(cx);
        });
        self.live = Some(ActiveLive {
            session,
            _subscription: subscription,
        });
        crate::tray::set_live_annotation(true, cx);
        cx.notify();
    }

    /// The tray's "Stop Drawing on Screen": close every canvas.
    pub fn stop_live_annotation(&mut self, cx: &mut Context<Self>) {
        if let Some(live) = &self.live {
            live.session.update(cx, |live, cx| live.close(cx));
        }
    }

    fn on_live_event(&mut self, event: LiveEvent, cx: &mut Context<Self>) {
        match event {
            LiveEvent::ModeChanged(_) => {}
            LiveEvent::CanvasActivated => self.raise_control_windows(cx),
            LiveEvent::ToolbarShown => self.refresh_recording_kept_windows(cx),
            LiveEvent::Closed => {
                self.live = None;
                crate::tray::set_live_annotation(false, cx);
            }
        }
        cx.notify();
    }

    /// Windows raises an activated topmost window above every other topmost
    /// one; put the recording / scroll outline and their bars back on top of
    /// the live drawing canvas. macOS orders them by level instead.
    fn raise_control_windows(&mut self, cx: &mut Context<Self>) {
        let mut windows = Vec::new();
        if let Some(active) = &self.recording {
            windows.extend([active.frame, active.bar].into_iter().flatten());
        }
        if let Some(active) = &self.scroll {
            windows.extend(active.frame.as_ref().map(|frame| frame.window));
            windows.extend([active.bar, active.preview].into_iter().flatten());
        }
        for handle in windows {
            handle
                .update(cx, |_, window, _| {
                    crate::native_window::raise_topmost(window)
                })
                .ok();
        }
    }

    /// The live drawing canvases' window numbers, which SnapIt's own macOS
    /// recordings and HDR screenshots keep while leaving its other windows
    /// out. Read at the time of use: a canvas reopens when its display changes.
    fn live_kept_window_numbers(&mut self, cx: &mut Context<Self>) -> Vec<u32> {
        let Some(live) = &self.live else {
            return Vec::new();
        };
        live.session
            .update(cx, |live, cx| live.kept_window_numbers(cx))
    }

    /// Live drawing opened during a recording, or while its recorder started:
    /// keep the canvases and leave the toolbar out. On macOS the recorder
    /// fixes the list of excluded windows when it starts, so windows opened
    /// later would be recorded. Windows needs nothing (the list stays empty).
    fn refresh_recording_kept_windows(&mut self, cx: &mut Context<Self>) {
        let kept = self.live_kept_window_numbers(cx);
        let Some(active) = self.recording.as_mut() else {
            return;
        };
        let Some(recorder) = active.phase.recorder() else {
            // Still starting: checked again once the recorder is ready.
            return;
        };
        if kept == active.kept_windows {
            return;
        }
        log::info!(
            "live annotation: recording keep-list {:?} -> {kept:?}",
            active.kept_windows
        );
        recorder.refresh_kept_windows(kept.clone());
        active.kept_windows = kept;
    }

    /// Let scroll capture start or end around the live drawing canvases.
    fn sync_live_scroll_capture(&mut self, cx: &mut Context<Self>) {
        let scrolling = self.scroll.is_some();
        if let Some(live) = &self.live {
            live.session
                .update(cx, |live, cx| live.set_scroll_capture(scrolling, cx));
        }
    }

    pub fn start_capture(&mut self, intent: CaptureIntent, cx: &mut Context<Self>) {
        if self.is_busy() {
            self.hint_busy(cx);
            return;
        }
        let element_snap = AppSettings::get(cx).capture.element_snap_enabled();
        let missing = permissions::missing(element_snap);
        if missing.is_empty() {
            self.start_capture_now(intent, cx);
            return;
        }
        for permission in &missing {
            // Accessibility is non-blocking: avoid re-prompting once the user
            // chose to capture without element snapping.
            if *permission == Permission::Accessibility && self.element_permission_acknowledged {
                continue;
            }
            permissions::request(*permission);
        }
        let blocking = missing.contains(&Permission::ScreenRecording)
            || (missing.contains(&Permission::Accessibility)
                && !self.element_permission_acknowledged);
        if !blocking {
            self.start_capture_now(intent, cx);
            return;
        }
        self.pending_capture = Some(intent);
        self.open_panel(Panel::Permissions, cx);
    }

    /// A second capture request while one is running used to disappear without
    /// a trace. The selection overlay already has a toast, so use it; encoding
    /// and recording have no suitable surface and fall back to the log.
    fn hint_busy(&mut self, cx: &mut Context<Self>) {
        let text = t!("controller.busy").to_string();
        let Some(overlay) = self
            .selection
            .as_ref()
            .and_then(|active| active.overlays.first())
        else {
            log::info!("{text}");
            return;
        };
        overlay
            .view
            .update(cx, |view, cx| view.show_toast(text, cx));
    }

    /// Run the action a hotkey asked for while a recording was encoding. Only
    /// called on the success path; `fail` clears the queue on any error.
    fn resume_queued_capture(&mut self, cx: &mut Context<Self>) {
        // Copy/Save may still be encoding. Keep the request queued until that
        // operation releases its owned busy phase instead of consuming it with
        // a rejected start_capture call.
        if self.is_busy() || self.queued_capture.is_none() {
            return;
        }
        if let Some(intent) = self.queued_capture.take() {
            self.start_capture(intent, cx);
        }
    }

    /// Prompt for missing permissions on launch. `--background` launches stay
    /// silent in the tray and only get guided when a capture starts.
    pub fn check_permissions_on_launch(&mut self, show_panel: bool, cx: &mut Context<Self>) {
        if !show_panel {
            return;
        }
        let missing = permissions::missing(AppSettings::get(cx).capture.element_snap_enabled());
        if missing.is_empty() {
            return;
        }
        for permission in &missing {
            permissions::request(*permission);
        }
        self.open_panel(Panel::Permissions, cx);
    }

    pub fn pending_capture(&self) -> Option<CaptureIntent> {
        self.pending_capture
    }

    pub fn clear_pending_capture(&mut self) {
        self.pending_capture = None;
    }

    /// Continue a capture paused by the permission panel. Screen Recording is
    /// required; Accessibility can be skipped for this run.
    pub fn continue_pending_capture(&mut self, cx: &mut Context<Self>) {
        if !permissions::screen_recording_granted() {
            permissions::request(Permission::ScreenRecording);
            cx.notify();
            return;
        }
        if !permissions::accessibility_granted() {
            self.element_permission_acknowledged = true;
        }
        let Some(intent) = self.pending_capture.take() else {
            return;
        };
        self.start_capture_now(intent, cx);
    }

    /// Screenshots of live drawing are what-you-see: the strokes stay on
    /// screen and are frozen with it. Drafts are committed and the canvases
    /// stop taking the pointer first, and when that changed pixels (a caret,
    /// a half-drawn shape) the freeze waits for the canvases to present.
    fn start_capture_now(&mut self, intent: CaptureIntent, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let Some(live) = self.live.as_ref().map(|live| live.session.clone()) else {
            self.freeze_and_capture(intent, None, cx);
            return;
        };
        let (repaint, focus) = live.update(cx, |live, cx| {
            (live.prepare_for_capture(cx), live.take_focus_target())
        });
        let restore_app = focus.and_then(|focus| focus.pid());
        log::info!(
            "live annotation: capture includes the strokes (repaint={repaint} restore_app={restore_app:?})"
        );
        if !repaint {
            self.freeze_and_capture(intent, restore_app, cx);
            return;
        }
        let controller = cx.entity();
        live.update(cx, |live, cx| {
            live.when_presented(cx, move |cx| {
                controller.update(cx, |this, cx| {
                    this.freeze_and_capture(intent, restore_app, cx)
                });
            });
        });
    }

    /// `restore_app`: who had focus before live drawing took it, since SnapIt
    /// itself is frontmost in that case.
    fn freeze_and_capture(
        &mut self,
        intent: CaptureIntent,
        restore_app: Option<i32>,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy() {
            return;
        }
        self.pending_restore_app = crate::overlay::frontmost_other_app().or(restore_app);
        self.workflow_serial.advance();
        self.log_operation = Some(crate::logging::begin_capture());
        log::info!("capture start: intent={intent:?}");
        let capture_busy = self.begin_busy(Busy::Capturing);
        cx.notify();

        // Start the freeze on a worker first: the BGRA conversion runs on the
        // same thread, so the overlay only waits for one background round trip
        // while window creation overlaps the capture.
        let started = Instant::now();
        let hdr_started = Instant::now();
        let hdr = snapit_capture::hdr_candidates();
        let hdr_ms = ms(hdr_started.elapsed());
        log::info!("HDR candidates: {:?} ({} ms)", hdr, hdr_ms);
        let keep = self.live_kept_window_numbers(cx);
        if self.live.is_some() {
            log::info!("live annotation: HDR capture keeps canvases {keep:?}");
        }
        self.set_live_toolbar_hidden(true, cx);
        let capture = cx.background_spawn(async move {
            let capture_started = Instant::now();
            let shots = session::capture_shots(&hdr, &keep)?;
            let captured = capture_started.elapsed();
            let convert_started = Instant::now();
            let frames = shots
                .into_iter()
                .map(|mut shot| {
                    let image = shot
                        .take_bgra()
                        .map(session::render_bgra)
                        .unwrap_or_else(|| session::render_image(shot.image()));
                    session::CapturedFrame::new(shot, image)
                })
                .collect::<Vec<_>>();
            log::info!(
                target: "timing",
                "freeze: {} displays, capture {:.1} ms, BGRA {:.1} ms",
                frames.len(),
                ms(captured),
                ms(convert_started.elapsed())
            );
            Ok::<_, anyhow::Error>(frames)
        });
        // Only macOS can pre-place overlays without them reaching the screen:
        // the window stays hidden and is revealed after the first frozen frame.
        // A Windows window with `show: true` is visible before its first
        // (transparent) frame is presented, which flashes the desktop, so
        // Windows opens overlays once the freeze is ready instead.
        let placed = cfg!(target_os = "macos")
            .then(|| self.open_overlays(intent, None, cx))
            .flatten();
        let pre_placed = started.elapsed();

        cx.spawn(async move |this, cx| {
            let frames = capture.await;
            let frozen = started.elapsed();
            this.update(cx, |this, cx| {
                this.set_live_toolbar_hidden(false, cx);
                if !this.finish_busy(capture_busy) {
                    // A newer workflow owns the app now. Tear down only this
                    // capture's pre-placed overlays, never the new selection.
                    this.abort_capture(placed.as_ref(), cx);
                    this.finish_pending_close(cx);
                    return;
                }
                let frames = match frames {
                    Ok(frames) => frames,
                    Err(err) => {
                        this.abort_capture(placed.as_ref(), cx);
                        this.fail(
                            t!("controller.capture_failed", error = format!("{err:#}")).to_string(),
                            cx,
                        );
                        this.retire_log_operation();
                        return;
                    }
                };
                match placed {
                    Some(session) => {
                        log::info!(
                            target: "timing",
                            "capture: {:.1} ms to a frozen frame (hdr {hdr_ms:.1} ms on main, overlays pre-placed at {:.1} ms)",
                            ms(frozen),
                            ms(pre_placed)
                        );
                        this.reveal_overlays(&session, frames, cx)
                    }
                    None => {
                        let opening = Instant::now();
                        if let Some(session) = this.open_overlays(intent, Some(frames), cx) {
                            let opened = opening.elapsed();
                            let activating = Instant::now();
                            this.activate_overlays(&session, cx);
                            log::info!(
                                target: "timing",
                                "capture: {:.1} ms to a frozen frame (hdr {hdr_ms:.1} ms), overlays opened in {:.1} ms, activated in {:.1} ms",
                                ms(frozen),
                                ms(opened),
                                ms(activating.elapsed())
                            );
                        }
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_live_toolbar_hidden(&self, hidden: bool, cx: &mut Context<Self>) {
        if let Some(live) = &self.live {
            live.session
                .update(cx, |live, cx| live.set_toolbar_hidden(hidden, cx));
        }
    }

    fn restore_previous_app(&mut self) {
        if let Some(pid) = self.pending_restore_app.take() {
            crate::overlay::restore_frontmost_app(pid);
        }
    }

    /// Drop a pre-placed capture session whose freeze failed.
    fn abort_capture(&mut self, session: Option<&Entity<CaptureSession>>, cx: &mut Context<Self>) {
        if self
            .selection
            .as_ref()
            .is_some_and(|active| Some(&active.session) == session)
        {
            self.restore_previous_app();
            self.close_selection(cx);
            self.finish_pending_close(cx);
        }
    }

    /// Place one overlay window per display. `frames` is `None` when the
    /// freeze is still running; the windows stay empty and transparent until
    /// it lands.
    fn open_overlays(
        &mut self,
        intent: CaptureIntent,
        frames: Option<Vec<session::CapturedFrame>>,
        cx: &mut Context<Self>,
    ) -> Option<Entity<CaptureSession>> {
        let displays = cx.displays();
        if displays.is_empty() {
            self.busy = None;
            self.fail(t!("controller.overlay_failed").to_string(), cx);
            self.retire_log_operation();
            return None;
        }
        let slots: Vec<_> = displays
            .iter()
            .map(|display| SessionSlot::new(Some(display.id()), display.bounds()))
            .collect();
        let window_snap = AppSettings::get(cx).capture.window_snap;
        let element_snap = AppSettings::get(cx).capture.element_snap_enabled();
        let annotation_defaults = AppSettings::get(cx).annotations.clone();
        let session = cx.new(|_| {
            CaptureSession::new(
                slots,
                intent,
                window_snap,
                element_snap,
                annotation_defaults,
            )
        });
        // macOS keeps a window created with `show: false` hidden, so the
        // pre-placed overlays are ordered front at zero alpha once the window
        // exists: GPUI warms the surface during the freeze without exposing
        // the opaque default background AppKit paints before GPUI applies
        // `window_background`. Windows passes the frames up front and shows an
        // already-drawn window.
        #[cfg(target_os = "macos")]
        let warmed = frames.is_none();
        #[cfg(not(target_os = "macos"))]
        let warmed = false;
        if let Some(frames) = frames {
            session.update(cx, |session, cx| session.set_frames(frames, cx));
        }
        let subscription = cx.subscribe(&session, |this, _, command: &SessionCommand, cx| {
            this.handle_command(*command, cx)
        });

        let mut overlays = Vec::with_capacity(displays.len());
        for (slot, placed) in session.read(cx).slots().to_vec().into_iter().enumerate() {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(placed.bounds())),
                titlebar: None,
                focus: false,
                show: !warmed,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                display_id: placed.display_id(),
                // Until the frozen frame is drawn, the live screen shows
                // through instead of a black or stale window.
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            };
            let session = session.clone();
            let opened = open_popup(
                Popup::layer("selection overlay"),
                options,
                cx,
                |options, cx| {
                    gpui_kit::open_window(options, cx, |window, cx| {
                        cx.new(|cx| OverlayView::new(session, slot, window, cx))
                    })
                },
            );
            match opened {
                Ok((window, view)) => {
                    #[cfg(target_os = "macos")]
                    if warmed {
                        window
                            .update(cx, |_, window, cx| crate::overlay::pre_place(window, cx))
                            .ok();
                    }
                    overlays.push(OverlayWindow { slot, window, view });
                }
                Err(err) => log::error!("failed to open overlay window: {err:#}"),
            }
        }

        if overlays.is_empty() {
            self.busy = None;
            self.fail(t!("controller.overlay_failed").to_string(), cx);
            self.retire_log_operation();
            return None;
        }
        self.selection = Some(ActiveSelection {
            session: session.clone(),
            overlays,
            _subscription: subscription,
        });
        cx.notify();
        Some(session)
    }

    /// Fill a pre-placed session with the freeze, then show it.
    fn reveal_overlays(
        &mut self,
        session: &Entity<CaptureSession>,
        frames: Vec<session::CapturedFrame>,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self
            .selection
            .as_ref()
            .filter(|active| &active.session == session)
            .map(|active| active.session.clone())
        else {
            return;
        };
        let filling = Instant::now();
        session.update(cx, |session, cx| session.set_frames(frames, cx));
        let set_frames = filling.elapsed();
        let activating = Instant::now();
        self.activate_overlays(&session, cx);
        log::info!(
            target: "timing",
            "overlays: set_frames {:.1} ms, activate call {:.1} ms",
            ms(set_frames),
            ms(activating.elapsed())
        );
    }

    /// Show and focus the overlays of the current session. A display that
    /// failed to freeze has no frame, so its window is closed instead.
    fn activate_overlays(&mut self, session: &Entity<CaptureSession>, cx: &mut Context<Self>) {
        let Some(active) = self
            .selection
            .as_ref()
            .filter(|active| &active.session == session)
        else {
            return;
        };
        let overlays = active.overlays.clone();
        let mut kept = Vec::with_capacity(overlays.len());
        for overlay in overlays {
            if session.read(cx).frame(overlay.slot).is_none() {
                overlay
                    .window
                    .update(cx, |_, window, _| crate::overlay::close_window(window))
                    .ok();
                continue;
            }
            overlay
                .window
                .update(cx, |_, window, cx| {
                    overlay
                        .view
                        .update(cx, |view, cx| view.activate(window, cx));
                })
                .ok();
            kept.push(overlay);
        }
        #[cfg(not(target_os = "macos"))]
        cx.activate(true);
        if kept.is_empty() {
            self.close_selection(cx);
            self.finish_pending_close(cx);
            self.fail(t!("controller.overlay_failed").to_string(), cx);
            self.retire_log_operation();
            return;
        }
        if let Some(active) = self.selection.as_mut() {
            active.overlays = kept;
        }
        cx.notify();
    }

    fn handle_command(&mut self, command: SessionCommand, cx: &mut Context<Self>) {
        let started = Instant::now();
        let Some(active) = self.selection.as_ref() else {
            return;
        };
        let capture_busy = self.busy_owner;
        let action = StillAction::from_command(command);
        let watermark = match action
            .map_or(WatermarkUse::Skip, StillAction::watermark)
            .resolve(cx)
        {
            Ok(spec) => spec,
            Err(err) => {
                self.fail(
                    t!("controller.watermark_failed", error = format!("{err:#}")).to_string(),
                    cx,
                );
                return;
            }
        };
        let multi = active.session.read(cx).multi_selection();
        let composed = active.session.read(cx).is_composed();
        let edit_mode = command == SessionCommand::Edit;
        let bake = action.is_some_and(|action| action != StillAction::Recognize);
        let needs_pixels = action.is_some() || edit_mode;
        let (image, record_target, live_scale) = active.session.update(cx, |session, _| {
            if bake || edit_mode {
                session.finish_annotations();
            }
            let hdr = if needs_pixels {
                session.export_hdr()
            } else {
                None
            };
            let image = needs_pixels
                .then(|| session.crop_selections())
                .flatten()
                .map(|(image, _bounds, scale)| {
                    let shapes = ((bake || edit_mode)
                        && !multi
                        && !session.annotations().committed().is_empty())
                    .then(|| Arc::new(session.annotations().committed().to_vec()));
                    Captured::new(image, hdr, scale, shapes, watermark.clone())
                });
            let record_target = session.selected_frame().map(|(frame, bounds)| {
                (
                    frame.monitor_id(),
                    frame.to_region(bounds),
                    frame.display_id(),
                    frame.display_bounds(),
                    bounds,
                )
            });
            let live_scale = if !composed
                && !multi
                && matches!(command, SessionCommand::Record(_) | SessionCommand::Scroll)
            {
                session
                    .selection_pixel_dimensions()
                    .map(|(_, _, scale)| scale)
            } else {
                None
            };
            (image, record_target, live_scale)
        });
        if let Some((_, _, display_id, _, _)) = record_target.as_ref() {
            self.last_display_id = *display_id;
        }
        let exported = started.elapsed();
        // A record or scroll command keeps the active overlay: it becomes the
        // live indicator outline instead of closing and opening another window.
        let live_target = record_target.zip(live_scale);
        if live_target.is_none() {
            if matches!(
                command,
                SessionCommand::Cancel | SessionCommand::Copy | SessionCommand::Pin
            ) || image.is_none()
            {
                self.restore_previous_app();
            } else if matches!(command, SessionCommand::Recognize | SessionCommand::Edit) {
                self.pending_restore_app = None;
            }
            self.close_selection(cx);
        } else {
            // Recording/scrolling set their own busy phase synchronously.
            self.handoff_busy();
        }
        log::info!(
            target: "timing",
            "command {command:?}: bake+crop {:.1} ms, overlays closed at {:.1} ms",
            ms(exported),
            ms(started.elapsed())
        );

        let async_still = action.is_some_and(StillAction::asynchronous_export) && image.is_some();
        match (command, image) {
            (SessionCommand::Cancel, _) => {}
            (SessionCommand::Edit, Some(captured)) => {
                let display_id = record_target
                    .filter(|_| !multi)
                    .and_then(|(_, _, display_id, _, _)| display_id);
                let image = (*captured.clean_sdr).clone();
                let hdr = captured.composition.hdr_source().cloned();
                let shapes = captured.composition.shapes().clone();
                self.open_image_editor(image, hdr, captured.scale, display_id, shapes, true, cx);
            }
            (SessionCommand::Scroll, _) if let Some((target, scale)) = live_target => {
                self.start_scroll(target, scale, cx);
            }
            (SessionCommand::Record(format), _) if let Some((target, _)) = live_target => {
                self.start_recording(target, format, cx);
            }
            (_, Some(captured)) => {
                let action = action.expect("still command");
                let placement = record_target.filter(|_| !multi).map(
                    |(_, _, display_id, display_bounds, bounds)| pin::Placement {
                        display_id,
                        bounds: Bounds::new(display_bounds.origin + bounds.origin, bounds.size),
                    },
                );
                self.dispatch_still(action, captured, StillOrigin::Selection(placement), cx);
            }
            (_, None) => self.fail(t!("controller.selection_empty").to_string(), cx),
        }
        // Copy/Save replace the capture owner with an Encoding owner. Cancel,
        // Pin, Recognize, and rejected commands explicitly release the capture
        // phase; closing the selection itself is not a state transition.
        if live_target.is_none() {
            self.finish_selection_busy(capture_busy);
            if !async_still {
                self.retire_log_operation();
            }
        }
        // Copy and Save flush the hidden overlays from their async completion
        // (after the clipboard/file write). Every other command has no such
        // late work, so release the overlays now rather than leaking them.
        if !async_still {
            self.finish_pending_close(cx);
        }
        cx.notify();
    }

    fn close_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = self.selection.take() {
            for overlay in active.overlays {
                #[cfg(target_os = "macos")]
                {
                    // Hide now so the selection disappears instantly, but keep
                    // the handle: tearing down a fullscreen GPUI layer on the
                    // main thread costs ~37 ms and would block the clipboard
                    // write. `finish_pending_close` runs once the command lands.
                    overlay
                        .window
                        .update(cx, |_, window, _| crate::overlay::hide(window))
                        .ok();
                    self.pending_close.push(overlay.window);
                }
                #[cfg(not(target_os = "macos"))]
                overlay
                    .window
                    .update(cx, |_, window, _| crate::overlay::close_window(window))
                    .ok();
            }
        }
    }

    /// Destroy overlays hidden by `close_selection`. Called after the
    /// clipboard/file write so the ~37 ms teardown no longer delays the user's
    /// command. Idempotent: the queue is drained on the first call.
    fn finish_pending_close(&mut self, cx: &mut Context<Self>) {
        for handle in self.pending_close.drain(..) {
            handle
                .update(cx, |_, window, _| crate::overlay::close_window(window))
                .ok();
        }
    }

    /// Keep a capture for "pin last capture" and auto-save it to history.
    pub(crate) fn remember(&mut self, captured: &Captured, cx: &mut Context<Self>) {
        self.last_capture = Some(captured.clone());
        HistoryStore::global(cx).update(cx, |history, cx| {
            history.add_image(captured.composition.clone(), captured.scale, None, cx)
        });
    }

    pub(crate) fn dispatch_still(
        &mut self,
        action: StillAction,
        captured: Captured,
        origin: StillOrigin,
        cx: &mut Context<Self>,
    ) {
        match action {
            StillAction::Copy => {
                let editor = match origin {
                    StillOrigin::Editor(view) => Some(view),
                    _ => None,
                };
                self.remember_and_copy(captured, editor, cx);
            }
            StillAction::Recognize => self.recognize(captured, cx),
            StillAction::Save => {
                self.remember(&captured, cx);
                self.save_image(captured, cx);
            }
            StillAction::Pin => {
                self.remember(&captured, cx);
                let placement = match origin {
                    StillOrigin::Selection(placement) => placement,
                    _ => None,
                };
                self.open_pin_async(captured, placement, cx);
            }
        }
    }

    fn open_pin_async(
        &mut self,
        captured: Captured,
        placement: Option<pin::Placement>,
        cx: &mut Context<Self>,
    ) {
        let controller = cx.entity();
        let workflow = self.workflow_serial;
        cx.spawn(async move |this, cx| {
            let composition = captured.composition.clone();
            let image = cx
                .background_spawn(async move { pin::image_source(&composition) })
                .await;
            this.update(cx, |this, cx| {
                // `controller` and `this` are the same entity, which is leased
                // for this update. Reading it here panics with
                // "cannot read Controller while it is already being updated".
                if this.workflow_serial != workflow {
                    return;
                }
                match image {
                    Ok(image) => {
                        let controller = controller.clone();
                        cx.defer(move |cx| {
                            if controller.read(cx).workflow_serial == workflow {
                                pin::open(captured, image, placement, cx);
                            }
                        });
                    }
                    Err(err) => {
                        this.finish_pending_close(cx);
                        this.fail(t!("controller.pin_failed", error = err).to_string(), cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Pin the most recent capture of this session, else the newest image in history.
    pub fn pin_last(&mut self, cx: &mut Context<Self>) {
        if let Some(captured) = self.last_capture.clone() {
            self.open_pin_async(captured, None, cx);
            return;
        }
        let latest = {
            let store = HistoryStore::global(cx).read(cx);
            store.entries().next().map(|entry| {
                let (path, scale) = store.pin_source(entry);
                (path, scale, entry.hdr)
            })
        };
        match latest {
            Some((path, scale, hdr)) => pin::open_file_with_hdr(path, scale, hdr, cx),
            None => self.fail(t!("controller.pin_nothing").to_string(), cx),
        }
    }

    // Also called for superseded copies and cancelled save dialogs.
    fn finish_still_export(&mut self, busy: OperationToken, cx: &mut Context<Self>) {
        if self.finish_busy(busy) {
            self.retire_log_operation();
        }
        self.finish_pending_close(cx);
        if self.busy.is_none() {
            self.resume_queued_capture(cx);
        }
    }

    pub(crate) fn save_image(&mut self, captured: Captured, cx: &mut Context<Self>) {
        let busy = self.begin_busy(Busy::Encoding);
        let Captured { composition, .. } = captured;
        let capture = &AppSettings::get(cx).capture;
        let (format, quality) = (capture.image_format, capture.jpeg_quality);
        let name = format!("SnapIt {}.{}", timestamp(), format.extension());
        #[cfg(target_os = "macos")]
        crate::overlay::activate_app_single_window();
        #[cfg(not(target_os = "macos"))]
        cx.activate(true);
        let path = cx.prompt_for_new_path(&save_dir(cx), Some(&name));
        cx.spawn(async move |this, cx| {
            let Some(mut path) = await_path(path, &this, cx).await else {
                // Save dialog dismissed: nothing will follow to flush the
                // hidden overlays, so release them and the busy phase here.
                this.update(cx, |this, cx| {
                    this.restore_previous_app();
                    this.finish_still_export(busy, cx);
                })
                .ok();
                return;
            };
            let format = SaveFormat::from_path(&path).unwrap_or_else(|| {
                path.set_extension(format.extension());
                format
            });
            log::info!("save image: format={format:?} path={}", path.display());
            let saved = cx
                .background_spawn(async move {
                    let writing = Instant::now();
                    let hdr_available = composition.has_hdr_original();
                    let branch = match (format, hdr_available) {
                        (SaveFormat::Png, true) => "HDR PNG (16-bit + cICP)",
                        (SaveFormat::Png, false) => "SDR PNG (8-bit)",
                        (SaveFormat::Jpg, _) => "JPEG (8-bit)",
                    };
                    log::info!("save branch: {branch} hdr_available={hdr_available}");
                    let result = match (format, hdr_available) {
                        (SaveFormat::Png, true) | (SaveFormat::Png, false) => {
                            composition.write_png(&path).map_err(anyhow::Error::msg)
                        }
                        (SaveFormat::Jpg, _) => composition
                            .write_jpeg(&path, quality)
                            .map_err(anyhow::Error::msg),
                    };
                    log::info!(
                        "save result: {} ({:.1} ms) {}",
                        if result.is_ok() { "ok" } else { "FAILED" },
                        ms(writing.elapsed()),
                        if let Err(err) = &result {
                            format!("error={err:#}")
                        } else {
                            String::new()
                        }
                    );
                    result.map(|_| path)
                })
                .await;
            this.update(cx, |this, cx| {
                match saved {
                    Ok(path) => this.inform(
                        t!("controller.save_done", path = path.display()).to_string(),
                        cx,
                    ),
                    Err(err) => this.fail(
                        t!("controller.save_failed", error = format!("{err:#}")).to_string(),
                        cx,
                    ),
                }
                this.restore_previous_app();
                this.finish_still_export(busy, cx);
            })
            .ok();
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn open_image_editor(
        &mut self,
        image: ImageSource,
        hdr: Option<Arc<HdrImage>>,
        scale: f32,
        display_id: Option<gpui_kit::DisplayId>,
        shapes: Arc<Vec<Shape>>,
        initial_crop_mode: bool,
        cx: &mut Context<Self>,
    ) {
        self.open_image_editor_inner(
            image,
            hdr,
            scale,
            display_id,
            shapes,
            initial_crop_mode,
            false,
            cx,
        );
    }

    pub(crate) fn open_image_editor_from_history(
        &mut self,
        image: ImageSource,
        scale: f32,
        display_id: Option<gpui_kit::DisplayId>,
        cx: &mut Context<Self>,
    ) {
        self.open_image_editor_inner(
            image,
            None,
            scale,
            display_id,
            Arc::new(Vec::new()),
            true,
            true,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn open_image_editor_inner(
        &mut self,
        image: ImageSource,
        hdr: Option<Arc<HdrImage>>,
        scale: f32,
        display_id: Option<gpui_kit::DisplayId>,
        shapes: Arc<Vec<Shape>>,
        initial_crop_mode: bool,
        already_recorded: bool,
        cx: &mut Context<Self>,
    ) {
        // The editor does not read the controller while it is constructed, so
        // open it synchronously and handle failure before this update returns.
        // Deferring used to silently lose the image after teardown.
        self.pending_restore_app = None;
        match crate::image_editor::open(
            image,
            hdr,
            scale,
            display_id,
            shapes,
            initial_crop_mode,
            already_recorded,
            cx,
        ) {
            Ok(handle) => {
                self.image_editors.push(handle);
                self.sync_dock_visible(cx);
                #[cfg(target_os = "macos")]
                crate::overlay::activate_app_single_window();
                #[cfg(not(target_os = "macos"))]
                cx.activate(true);
            }
            Err(err) => {
                log::error!("failed to open scroll editor: {err:#}");
                self.fail(
                    t!(
                        "controller.scroll_failed",
                        error = format!("editor: {err:#}")
                    )
                    .to_string(),
                    cx,
                );
            }
        }
    }

    pub fn open_watermark_editor(
        &mut self,
        target: snapit_store::WatermarkTarget,
        template_id: Option<String>,
        initial_preset: snapit_store::WatermarkPreset,
        display_id: Option<gpui_kit::DisplayId>,
        cx: &mut Context<Self>,
    ) {
        let previous = self.watermark_editor.take();
        let controller = cx.entity();
        cx.defer(move |cx| {
            if let Some(prev) = previous {
                prev.update(cx, |_, window, _| crate::overlay::close_window(window))
                    .ok();
            }
            match crate::watermark_editor::open_window(
                target,
                template_id,
                initial_preset,
                display_id,
                cx,
            ) {
                Ok(handle) => {
                    controller.update(cx, |this, cx| {
                        this.pending_restore_app = None;
                        this.watermark_editor = Some(handle);
                        this.sync_dock_visible(cx);
                    });
                    #[cfg(target_os = "macos")]
                    crate::overlay::activate_app_single_window();
                    #[cfg(not(target_os = "macos"))]
                    cx.activate(true);
                }
                Err(err) => {
                    log::error!("failed to open watermark editor: {err:#}");
                }
            }
        });
    }

    /// macOS: the Dock icon is visible only while a panel or editor window is open.
    fn sync_dock_visible(&self, cx: &mut App) {
        let open = cx.windows();
        let any_panel = self.panels.iter().any(|slot| {
            slot.handle.is_some_and(|handle| {
                open.iter()
                    .any(|window| window.window_id() == handle.window_id())
            })
        });
        let any_editor = self.image_editors.iter().any(|handle| {
            open.iter()
                .any(|window| window.window_id() == handle.window_id())
        });
        let has_watermark_editor = self.watermark_editor.is_some_and(|handle| {
            open.iter()
                .any(|window| window.window_id() == handle.window_id())
        });
        appearance::set_dock_visible(any_panel || any_editor || has_watermark_editor, cx);
    }

    /// Retitle open panels after the UI language changes.
    pub fn refresh_titles(&self, cx: &mut App) {
        for (panel, slot) in Panel::ALL.into_iter().zip(&self.panels) {
            let Some(handle) = slot.handle else {
                continue;
            };
            let title = panel_title(panel);
            handle
                .update(cx, |_, window, _| window.set_window_title(&title))
                .ok();
        }
        let editor_title = t!("image_editor.title").to_string();
        for handle in &self.image_editors {
            handle
                .update(cx, |_, window, _| window.set_window_title(&editor_title))
                .ok();
        }
        if let Some(handle) = self.watermark_editor {
            let watermark_title = t!("settings.watermark.editor.title").to_string();
            handle
                .update(cx, |_, window, _| window.set_window_title(&watermark_title))
                .ok();
        }
    }

    /// Focus Settings directly on `page`, opening it if needed.
    pub fn open_settings_page(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        let live: Vec<_> = cx
            .windows()
            .iter()
            .map(|window| window.window_id())
            .collect();
        let slot = &mut self.panels[Panel::Settings as usize];
        if slot
            .handle
            .is_some_and(|handle| !live.contains(&handle.window_id()))
        {
            slot.handle = None;
            self.settings_view = None;
        }
        if let Some(handle) = slot.handle.take()
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            slot.handle = Some(handle);
            self.pending_restore_app = None;
            if let Some(view) = self.settings_view.as_ref().and_then(WeakEntity::upgrade) {
                view.update(cx, |view, cx| view.select_page(page, cx));
            }
            #[cfg(target_os = "macos")]
            crate::overlay::activate_app_single_window();
            #[cfg(not(target_os = "macos"))]
            cx.activate(true);
            cx.notify();
            return;
        }
        self.pending_settings_page = Some(page);
        self.open_panel(Panel::Settings, cx);
    }

    /// Focus `panel`'s window, opening it if needed.
    pub fn open_panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        // Trust the live window list, not the slot: a window that was closed a
        // moment ago can still leave its handle behind, and "reactivating" it
        // would silently drop the open request (no panel, no refresh).
        let live: Vec<_> = cx
            .windows()
            .iter()
            .map(|window| window.window_id())
            .collect();
        let slot = &mut self.panels[panel as usize];
        if slot
            .handle
            .is_some_and(|handle| !live.contains(&handle.window_id()))
        {
            slot.handle = None;
            if panel == Panel::Settings {
                self.settings_view = None;
            }
        }
        if let Some(handle) = slot.handle.take()
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            slot.handle = Some(handle);
            self.pending_restore_app = None;
            #[cfg(target_os = "macos")]
            crate::overlay::activate_app_single_window();
            #[cfg(not(target_os = "macos"))]
            cx.activate(true);
            // The panel keeps the previous run's content; tell its view the
            // controller changed so a repeated capture refreshes in place
            // instead of waiting for the next result to land.
            cx.notify();
            return;
        }
        if slot.pending {
            return;
        }
        slot.pending = true;
        let controller = cx.entity();
        let display_id = self.last_display_id;
        let initial_settings_page = (panel == Panel::Settings)
            .then(|| self.pending_settings_page.take())
            .flatten()
            .unwrap_or_default();
        // `open_window` renders immediately and the views read the controller,
        // so it must run after this update has released the controller.
        cx.defer(move |cx| {
            let opened = open_panel_window(
                panel,
                controller.clone(),
                display_id,
                initial_settings_page,
                cx,
            )
            .inspect_err(|err| log::error!("failed to open {panel:?} window: {err:#}"))
            .ok();
            controller.update(cx, |this, cx| {
                this.pending_restore_app = None;
                let slot = &mut this.panels[panel as usize];
                slot.pending = false;
                if let Some((handle, settings_view)) = opened {
                    slot.handle = Some(handle);
                    if panel == Panel::Settings {
                        this.settings_view = settings_view;
                    }
                } else {
                    slot.handle = None;
                }
                this.sync_dock_visible(cx);
            });
            #[cfg(target_os = "macos")]
            crate::overlay::activate_app_single_window();
            #[cfg(not(target_os = "macos"))]
            cx.activate(true);
        });
    }

    // A panel may still be handling the initiating event. Defer until GPUI
    // returns its window to the app, and never activate it to show feedback.
    fn notify_panel(&self, panel: Panel, text: String, cx: &mut Context<Self>) {
        use gpui_kit::component::WindowExt as _;
        if let Some(handle) = self.panels[panel as usize].handle {
            cx.defer(move |cx| {
                handle
                    .update(cx, |_, window, cx| window.push_notification(text, cx))
                    .ok();
            });
        }
    }

    pub(crate) fn inform(&mut self, text: String, cx: &mut Context<Self>) {
        log::info!("{text}");
        cx.notify();
    }

    pub(crate) fn fail(&mut self, text: String, cx: &mut Context<Self>) {
        log::error!("{text}");
        if let Some(active) = &self.selection {
            for overlay in &active.overlays {
                let view = overlay.view.clone();
                let message = text.clone();
                cx.defer(move |cx| view.update(cx, |view, cx| view.show_toast(message, cx)));
            }
        } else if let Some(window) = cx.active_window()
            && let Some(panel) = Panel::ALL
                .into_iter()
                .find(|p| self.panels[*p as usize].handle == Some(window))
        {
            self.notify_panel(panel, text, cx);
        }
        // Never chain a queued follow-up action onto a failed capture.
        self.queued_capture = None;
        cx.notify();
    }
}

/// Await a `prompt_for_new_path` answer; `None` when cancelled or failed.
async fn await_path<E>(
    prompt: impl Future<Output = Result<Result<Option<PathBuf>>, E>>,
    this: &WeakEntity<Controller>,
    cx: &mut AsyncApp,
) -> Option<PathBuf> {
    match prompt.await {
        Ok(Ok(path)) => path,
        Ok(Err(err)) => {
            this.update(cx, |this, cx| {
                this.fail(
                    t!("controller.save_dialog_failed", error = format!("{err:#}")).to_string(),
                    cx,
                )
            })
            .ok();
            None
        }
        Err(_) => None,
    }
}

fn open_panel_window(
    panel: Panel,
    controller: Entity<Controller>,
    display_id: Option<gpui_kit::DisplayId>,
    initial_settings_page: SettingsPage,
    cx: &mut App,
) -> Result<(AnyWindowHandle, Option<WeakEntity<SettingsView>>)> {
    let (window_size, min_size) = match panel {
        Panel::Ocr => (size(px(480.), px(420.)), size(px(360.), px(280.))),
        Panel::Settings => (size(px(860.), px(640.)), size(px(620.), px(440.))),
        Panel::History => (size(px(640.), px(640.)), size(px(480.), px(360.))),
        Panel::Permissions => (size(px(520.), px(360.)), size(px(420.), px(280.))),
        Panel::Update => (size(px(520.), px(460.)), size(px(420.), px(360.))),
    };
    // `WindowBounds::centered` hardcodes `None` for the display, which resolves
    // to the primary screen. Centre on the display we were told about and pass
    // the same id to the window, otherwise panels and their notifications show
    // up on the wrong monitor.
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            display_id,
            window_size,
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some(panel_title(panel).into()),
            ..Default::default()
        }),
        window_min_size: Some(min_size),
        display_id,
        ..Default::default()
    };
    let opened = match panel {
        Panel::Ocr => {
            let handle = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| OcrView::new(controller, window, cx))
            })?
            .0;
            (handle, None)
        }
        Panel::Settings => {
            let (handle, view) = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| SettingsView::new_with_page(initial_settings_page, window, cx))
            })?;
            (handle, Some(view.downgrade()))
        }
        Panel::History => {
            let handle = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| HistoryView::new(window, cx))
            })?
            .0;
            (handle, None)
        }
        Panel::Permissions => {
            let handle = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| PermissionView::new(controller, window, cx))
            })?
            .0;
            (handle, None)
        }
        Panel::Update => {
            let handle = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| UpdateView::new(window, cx))
            })?
            .0;
            (handle, None)
        }
    };
    Ok(opened)
}

fn discard_stale_recorder(recorder: Result<Recorder>, path: PathBuf) {
    match recorder {
        Ok(recorder) => {
            if let Err(err) = std::thread::Builder::new()
                .name("snapit-stale-recorder".into())
                .spawn(move || {
                    if let Err(err) = recorder.discard() {
                        log::warn!("failed to discard stale recorder: {err:#}");
                    }
                })
            {
                log::warn!("failed to start stale-recorder cleanup: {err:#}");
            }
        }
        Err(_) => {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn discard_stale_scroll(session: ScrollSession) {
    if let Err(err) = std::thread::Builder::new()
        .name("snapit-scroll-discard".into())
        .spawn(move || session.discard())
    {
        log::warn!("failed to start scroll-discard thread: {err:#}");
    }
}

fn timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H.%M.%S").to_string()
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

pub fn last_animation_format(cx: &App) -> RecordFormat {
    match AppSettings::get(cx).recording.animation_format.as_str() {
        "apng" => RecordFormat::Apng,
        _ => RecordFormat::Gif,
    }
}

/// History kind for a finished recording, so GIFs and videos can sit side by
/// side in the list.
fn entry_kind(format: RecordFormat) -> EntryKind {
    match format {
        RecordFormat::Gif => EntryKind::Gif,
        RecordFormat::Apng => EntryKind::Apng,
        RecordFormat::Mp4 => EntryKind::Mp4,
    }
}

/// Localized name of a container, for the bar and for notifications.
pub fn format_label(format: RecordFormat) -> String {
    match format {
        RecordFormat::Gif => t!("format.gif").to_string(),
        RecordFormat::Apng => t!("format.apng").to_string(),
        RecordFormat::Mp4 => t!("format.mp4").to_string(),
    }
}

/// The configured save directory if it still exists, else the platform default.
pub fn save_dir(cx: &App) -> PathBuf {
    AppSettings::get(cx)
        .capture
        .save_dir
        .clone()
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(default_save_dir)
}

/// Where a recording is written while it runs, and the name it takes once the
/// encoder finishes. The `.part` file already sits in the final directory, so
/// publishing it is a rename instead of a copy out of the temp directory. A
/// save directory that cannot be written falls back to the temp directory.
static NEXT_RECORDING_FILE: AtomicU64 = AtomicU64::new(0);

fn recording_paths(cx: &App, format: RecordFormat) -> (PathBuf, PathBuf) {
    let extension = format.extension();
    let serial = NEXT_RECORDING_FILE.fetch_add(1, Ordering::Relaxed) + 1;
    let millis = chrono::Local::now().format("%Y-%m-%d %H.%M.%S%.3f");
    let name = format!(
        "SnapIt {millis}-{}-{serial}.{extension}",
        std::process::id()
    );
    let paths_in = |dir: PathBuf| {
        let dest = dir.join(&name);
        (dest.with_extension(format!("{extension}.part")), dest)
    };
    let (part, dest) = paths_in(save_dir(cx));
    // AVAssetWriter refuses to open an existing file, so probe writability
    // with a throwaway sibling instead of the recording path itself.
    let probe = part.with_extension("probe");
    let writable = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    std::fs::remove_file(&probe).ok();
    if writable {
        (part, dest)
    } else {
        log::warn!(
            "cannot record into {}; using the temporary directory",
            part.display()
        );
        paths_in(std::env::temp_dir())
    }
}

fn default_save_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    ["Pictures", "Desktop"]
        .iter()
        .map(|dir| home.join(dir))
        .find(|dir| dir.is_dir())
        .unwrap_or(home)
}

fn move_file(from: &Path, to: &Path) -> Result<()> {
    match std::fs::hard_link(from, to) {
        Ok(()) => {
            std::fs::remove_file(from)
                .with_context(|| format!("failed to remove {}", from.display()))?;
            return Ok(());
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!(
                "refusing to overwrite existing recording {}: {err}",
                to.display()
            );
        }
        Err(_) => {}
    }
    let mut source =
        std::fs::File::open(from).with_context(|| format!("failed to open {}", from.display()))?;
    if !crate::managed_file::create(to, |mut destination| {
        std::io::copy(&mut source, &mut destination)
            .with_context(|| format!("failed to write {}", to.display()))?;
        destination
            .sync_all()
            .with_context(|| format!("failed to flush {}", to.display()))?;
        Ok(())
    })? {
        bail!("refusing to overwrite existing recording {}", to.display());
    }
    std::fs::remove_file(from).with_context(|| format!("failed to remove {}", from.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_live_drawing_shortcut_never_stops_a_recording_or_scroll() {
        for (recording, scrolling) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(
                hotkey_route(HotkeyAction::LiveAnnotation, recording, scrolling),
                HotkeyRoute::Live
            );
        }
    }

    #[test]
    fn hotkeys_stop_a_recording_or_finish_a_scroll_before_capturing() {
        assert_eq!(
            hotkey_route(HotkeyAction::Screenshot, false, false),
            HotkeyRoute::Capture
        );
        assert_eq!(
            hotkey_route(HotkeyAction::Gif, true, false),
            HotkeyRoute::StopRecording
        );
        assert_eq!(
            hotkey_route(HotkeyAction::Ocr, false, true),
            HotkeyRoute::FinishScroll { queue: true }
        );
        assert_eq!(
            hotkey_route(HotkeyAction::Scroll, false, true),
            HotkeyRoute::FinishScroll { queue: false }
        );
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("snapit-controller-{tag}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn annotation_resumes_auto_scroll_stopped_by_control_interaction() {
        for direction in [ScrollDirection::Up, ScrollDirection::Down] {
            let snapshot = ScrollSnapshot {
                status: ScrollStatus::StoppedByUser,
                auto_direction: direction,
                ..ScrollSnapshot::default()
            };
            assert_eq!(
                annotation_auto_direction(&snapshot, Some(direction)),
                Some(direction)
            );
        }
    }

    #[test]
    fn annotation_does_not_revive_cleared_paused_or_finished_auto_scroll() {
        let snapshot = ScrollSnapshot::default();
        assert_eq!(annotation_auto_direction(&snapshot, None), None);
        assert_eq!(
            annotation_auto_direction(
                &ScrollSnapshot {
                    paused: true,
                    ..ScrollSnapshot::default()
                },
                Some(ScrollDirection::Down),
            ),
            None
        );
        assert_eq!(
            annotation_auto_direction(
                &ScrollSnapshot {
                    status: ScrollStatus::ReachedEnd,
                    ..ScrollSnapshot::default()
                },
                Some(ScrollDirection::Down),
            ),
            None
        );
    }

    #[test]
    fn annotation_uses_the_live_auto_scroll_direction() {
        let snapshot = ScrollSnapshot {
            auto_scrolling: true,
            auto_direction: ScrollDirection::Up,
            ..ScrollSnapshot::default()
        };
        assert_eq!(
            annotation_auto_direction(&snapshot, Some(ScrollDirection::Down)),
            Some(ScrollDirection::Up)
        );
    }

    #[test]
    fn upward_stitching_moves_annotations_in_logical_coordinates_once() {
        let mut annotations = Layer::default();
        annotations.set_tool(crate::annotate::Tool::Line);
        annotations.pointer_down(10.0, 10.0);
        annotations.pointer_move(30.0, 10.0);
        annotations.pointer_up();
        let mut content_shift = 0;
        let mut reset_pending = false;

        Controller::sync_scroll_annotation_shapes(
            &mut annotations,
            &mut content_shift,
            &mut reset_pending,
            2.0,
            200,
        );
        Controller::sync_scroll_annotation_shapes(
            &mut annotations,
            &mut content_shift,
            &mut reset_pending,
            2.0,
            200,
        );
        assert_eq!(content_shift, 200);
        assert_eq!(
            annotations.committed()[0].extents(),
            (10.0, 110.0, 20.0, 0.0)
        );

        Controller::sync_scroll_annotation_shapes(
            &mut annotations,
            &mut content_shift,
            &mut reset_pending,
            2.0,
            260,
        );
        assert_eq!(
            annotations.committed()[0].extents(),
            (10.0, 140.0, 20.0, 0.0)
        );

        Controller::sync_scroll_annotation_shapes(
            &mut annotations,
            &mut content_shift,
            &mut reset_pending,
            2.0,
            200,
        );
        assert_eq!(
            annotations.committed()[0].extents(),
            (10.0, 110.0, 20.0, 0.0)
        );
    }

    #[test]
    fn reset_ignores_stale_content_shifts_before_the_new_origin() {
        let mut annotations = Layer::default();
        annotations.set_tool(crate::annotate::Tool::Line);
        annotations.pointer_down(10.0, 10.0);
        annotations.pointer_move(30.0, 10.0);
        annotations.pointer_up();
        let mut content_shift = 400;
        let mut reset_pending = true;

        Controller::sync_scroll_annotation_shapes(
            &mut annotations,
            &mut content_shift,
            &mut reset_pending,
            1.0,
            900,
        );
        assert!(reset_pending);
        assert_eq!(content_shift, 400);
        assert_eq!(
            annotations.committed()[0].extents(),
            (10.0, 10.0, 20.0, 0.0)
        );

        Controller::sync_scroll_annotation_shapes(
            &mut annotations,
            &mut content_shift,
            &mut reset_pending,
            1.0,
            0,
        );
        assert!(!reset_pending);
        assert_eq!(content_shift, 0);
        assert_eq!(
            annotations.committed()[0].extents(),
            (10.0, 10.0, 20.0, 0.0)
        );
    }

    #[test]
    fn cancel_releases_capture_busy_for_the_next_capture() {
        let mut controller = Controller::default();
        let first = controller.begin_busy(Busy::Capturing);
        assert!(controller.is_busy());

        controller.finish_selection_busy(Some(first));
        assert!(!controller.is_busy());

        let second = controller.begin_busy(Busy::Capturing);
        assert_ne!(first, second);
        assert!(controller.finish_busy(second));
        assert!(!controller.is_busy());
    }

    #[test]
    fn an_export_holds_busy_until_its_own_completion() {
        let mut controller = Controller::default();
        let capture = controller.begin_busy(Busy::Capturing);
        let copy = controller.begin_busy(Busy::Encoding);

        // Closing the selection must not release the copy that replaced it.
        controller.finish_selection_busy(Some(capture));
        assert_eq!(controller.busy, Some(Busy::Encoding));
        assert!(controller.is_busy());
        assert!(!controller.finish_busy(capture));
        assert!(controller.finish_busy(copy));
        assert!(!controller.is_busy());

        let next = controller.begin_busy(Busy::Capturing);
        assert!(controller.finish_busy(next));
    }

    #[test]
    fn stale_completion_cannot_release_a_new_capture() {
        let mut controller = Controller::default();
        let old_capture = controller.begin_busy(Busy::Capturing);
        let new_capture = controller.begin_busy(Busy::Capturing);

        // A delayed Cancel/failure from the old selection cannot clear the new
        // capture's busy state.
        controller.finish_selection_busy(Some(old_capture));
        assert!(!controller.finish_busy(old_capture));
        assert_eq!(controller.busy, Some(Busy::Capturing));
        assert_eq!(controller.busy_owner, Some(new_capture));
        assert!(controller.finish_busy(new_capture));
    }

    #[test]
    fn stale_export_completion_cannot_release_a_newer_export() {
        let mut controller = Controller::default();
        let old_save = controller.begin_busy(Busy::Encoding);
        let new_copy = controller.begin_busy(Busy::Encoding);

        assert!(!controller.finish_busy(old_save));
        assert_eq!(controller.busy, Some(Busy::Encoding));
        assert_eq!(controller.busy_owner, Some(new_copy));
        assert!(controller.finish_busy(new_copy));
        assert!(!controller.is_busy());
    }

    #[test]
    fn recording_handoff_detaches_the_selection_busy_owner() {
        let mut controller = Controller::default();
        let capture = controller.begin_busy(Busy::Capturing);
        controller.handoff_busy();
        controller.busy = Some(Busy::Capturing); // recording owns the phase now

        assert!(!controller.finish_busy(capture));
        assert_eq!(controller.busy, Some(Busy::Capturing));
    }

    fn test_recording(encoding: bool) -> ActiveRecording {
        ActiveRecording {
            id: OperationToken(1),
            phase: if encoding {
                RecordingPhase::Encoding
            } else {
                RecordingPhase::Starting(RecorderStart::default())
            },
            bar: None,
            frame: None,
            format: RecordFormat::Mp4,
            dest: PathBuf::from("SnapIt.mp4"),
            part: PathBuf::from("SnapIt.mp4.part"),
            kept_windows: Vec::new(),
        }
    }

    #[test]
    fn a_save_from_a_pin_during_a_recording_keeps_stop_and_cancel_available() {
        let mut controller = Controller {
            recording: Some(test_recording(false)),
            ..Controller::default()
        };
        // The pin's save panel stays open while the recording runs.
        let save = controller.begin_busy(Busy::Encoding);
        assert!(!controller.is_encoding_recording());
        assert!(controller.finish_busy(save));
    }

    #[test]
    fn a_copy_that_ends_while_a_recording_encodes_keeps_the_recording_encoding() {
        let mut controller = Controller {
            recording: Some(test_recording(true)),
            busy: Some(Busy::Encoding), // set by stop_recording, no owner
            ..Controller::default()
        };
        let copy = controller.begin_busy(Busy::Encoding);
        assert!(controller.finish_busy(copy));
        assert!(controller.is_encoding_recording());
    }

    #[test]
    fn a_recording_releases_only_its_own_busy_phase() {
        let mut controller = Controller {
            recording: Some(test_recording(true)),
            busy: Some(Busy::Encoding), // set by stop_recording, no owner
            ..Controller::default()
        };
        controller.release_recording_busy();
        assert_eq!(controller.busy, None);

        // A Save from a pin is still open when the recording finishes.
        let save = controller.begin_busy(Busy::Encoding);
        controller.release_recording_busy();
        assert_eq!(controller.busy, Some(Busy::Encoding));
        assert!(controller.finish_busy(save));
        assert_eq!(controller.busy, None);
    }

    #[test]
    fn path_fallback_does_not_claim_that_image_pixels_were_copied() {
        let message = CopyOutcome::File(clipboard::FileCopy::PathText).message(30, 40);
        assert_eq!(message, t!("history.copied_path").to_string());
        assert_ne!(message, CopyOutcome::Image.message(30, 40));
    }

    #[test]
    fn only_durable_exports_require_the_selected_watermark() {
        for command in [
            SessionCommand::Copy,
            SessionCommand::Save,
            SessionCommand::Pin,
        ] {
            let action = StillAction::from_command(command).unwrap();
            assert_eq!(
                action.watermark(),
                WatermarkUse::Export(WatermarkTarget::Screenshot)
            );
        }
        assert_eq!(
            StillAction::from_command(SessionCommand::Recognize)
                .unwrap()
                .watermark(),
            WatermarkUse::History
        );
        assert_eq!(StillAction::from_command(SessionCommand::Edit), None);
    }

    #[test]
    fn newer_copy_suppresses_ocr_clipboard_but_preserves_the_result() {
        let mut controller = Controller::default();
        let ocr = controller.begin_ocr_attempt();
        let automatic = controller.next_copy_serial();
        let manual = controller.next_copy_serial();
        assert!(controller.accept_ocr_result(ocr));
        assert!(!controller.copy_is_current(automatic));
        assert!(controller.copy_is_current(manual));
    }

    #[test]
    fn stale_copy_cannot_replace_or_delete_the_current_backing_file() {
        let dir = temp_dir("copy-owner");
        let old_path = dir.join("snapit-copy-old.png");
        let new_path = dir.join("snapit-copy-new.png");
        std::fs::write(&old_path, b"old").unwrap();
        std::fs::write(&new_path, b"new").unwrap();
        let mut controller = Controller::default();

        let previous = controller.next_copy_serial();
        assert!(
            controller
                .replace_clipboard_file(previous, old_path.clone())
                .is_none()
        );
        let old = controller.next_copy_serial();
        let new = controller.next_copy_serial();
        assert!(controller.copy_is_current(new));
        assert!(!controller.copy_is_current(old));
        assert!(controller.clear_clipboard_file(old).is_none());
        assert!(
            controller
                .replace_clipboard_file(old, dir.join("snapit-copy-stale.png"))
                .is_none()
        );
        assert_eq!(controller.clipboard_file, Some(old_path.clone()));
        assert!(old_path.exists());

        assert_eq!(
            controller.replace_clipboard_file(new, new_path.clone()),
            Some(old_path.clone())
        );
        clipboard::remove_clipboard_file(&old_path);
        assert!(!old_path.exists());
        assert_eq!(std::fs::read(&new_path).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn explicit_history_file_copy_releases_previous_managed_temp() {
        let dir = temp_dir("shared-copy-owner");
        let temp_path = dir.join("snapit-copy-temp.png");
        let history_path = dir.join("history.png");
        std::fs::write(&temp_path, b"temp").unwrap();
        std::fs::write(&history_path, b"history").unwrap();
        let mut controller = Controller::default();

        let temp_serial = controller.next_copy_serial();
        assert!(
            controller
                .replace_clipboard_file(temp_serial, temp_path.clone())
                .is_none()
        );
        let shared_serial = controller.next_copy_serial();
        // Shared history files are never stored in `clipboard_file`; they only
        // clear any prior managed temp file.
        assert_eq!(
            controller.clear_clipboard_file(shared_serial),
            Some(temp_path.clone())
        );
        clipboard::remove_clipboard_file(&temp_path);
        assert!(controller.clipboard_file.is_none());
        assert!(!temp_path.exists());
        assert_eq!(std::fs::read(&history_path).unwrap(), b"history");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dropped_copy_removes_only_the_unpublished_file() {
        let dir = temp_dir("pending-copy");
        let path = dir.join("copy.png");
        std::fs::write(&path, b"copy").unwrap();
        drop(ClipboardPayload::ManagedFile(PendingFile::new(
            path.clone(),
        )));
        assert!(!path.exists());
        std::fs::write(&path, b"copy").unwrap();
        let published = PendingFile::new(path).keep();
        assert_eq!(std::fs::read(&published).unwrap(), b"copy");
        std::fs::remove_file(published).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn pending_copy_requires_both_the_original_clipboard_and_the_latest_request() {
        let serial = OperationToken(1);
        let pending = PendingCopy {
            serial,
            revision: Some(5),
        };
        assert!(pending.current(serial, Some(5)));
        assert!(!pending.current(serial, Some(6)));
        assert!(!pending.current(OperationToken(2), Some(5)));
    }

    #[test]
    fn out_of_order_ocr_completion_records_only_the_latest_attempt() {
        let mut controller = Controller::default();
        let old = controller.begin_ocr_attempt();
        let new = controller.begin_ocr_attempt();
        let mut history_entries = 0;

        // The newer worker finishes first; the older result then arrives late.
        for revision in [new, old, new] {
            if controller.accept_ocr_result(revision) {
                history_entries += 1;
            }
        }
        assert_eq!(history_entries, 1);
    }

    #[test]
    fn publishing_a_recording_never_replaces_an_existing_file() {
        let dir = temp_dir("publish");
        let part = dir.join("recording.gif.part");
        let dest = dir.join("recording.gif");
        std::fs::write(&part, b"new recording").unwrap();
        std::fs::write(&dest, b"user file").unwrap();

        assert!(move_file(&part, &dest).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"user file");
        assert_eq!(std::fs::read(&part).unwrap(), b"new recording");

        std::fs::remove_file(&dest).unwrap();
        move_file(&part, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new recording");
        assert!(!part.exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
