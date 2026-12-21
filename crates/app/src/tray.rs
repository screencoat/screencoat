//! Resident tray icon, created on the GPUI main thread after launch.

use anyhow::{Context as _, Result};
use gpui_kit::{App, Global};
use screencoat_recorder::RecordFormat;
use screencoat_store::Hotkeys;
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuItem, PredefinedMenuItem},
};

use crate::{
    controller::{Controller, Panel},
    hotkey::{self, HotkeyAction},
    session::CaptureIntent,
    settings::AppSettings,
};

const ICON_SIZE: u32 = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayCommand {
    Screenshot,
    Scroll,
    Animation,
    Video,
    Ocr,
    /// Start live screen drawing, or stop it while it runs.
    LiveAnnotation,
    Pin,
    History,
    Settings,
    Update,
    Quit,
}

impl TrayCommand {
    const ITEMS: [(Self, &'static str); 11] = [
        (Self::Screenshot, "screenshot"),
        (Self::Scroll, "scroll"),
        (Self::Animation, "animation"),
        (Self::Video, "video"),
        (Self::Ocr, "ocr"),
        (Self::LiveAnnotation, "live-annotation"),
        (Self::Pin, "pin"),
        (Self::History, "history"),
        (Self::Settings, "settings"),
        (Self::Update, "update"),
        (Self::Quit, "quit"),
    ];

    const TOP_LEVEL: [Self; 11] = [
        Self::Screenshot,
        Self::Scroll,
        Self::Animation,
        Self::Video,
        Self::Ocr,
        Self::LiveAnnotation,
        Self::Pin,
        Self::History,
        Self::Settings,
        Self::Update,
        Self::Quit,
    ];

    fn from_id(id: &str) -> Option<Self> {
        Self::ITEMS
            .iter()
            .find(|(_, key)| *key == id)
            .map(|(command, _)| *command)
    }

    fn label(self) -> String {
        match self {
            Self::Screenshot => t!("action.screenshot").to_string(),
            Self::Scroll => t!("action.scroll").to_string(),
            Self::Animation => t!("action.gif").to_string(),
            Self::Video => t!("action.video").to_string(),
            Self::Ocr => t!("action.ocr").to_string(),
            Self::LiveAnnotation => t!("action.live_annotation").to_string(),
            Self::Pin => t!("action.pin").to_string(),
            Self::History => t!("action.history").to_string(),
            Self::Settings => t!("action.settings").to_string(),
            Self::Update => t!("action.check_updates").to_string(),
            Self::Quit => t!("action.quit").to_string(),
        }
    }

    fn hotkey_action(self) -> Option<HotkeyAction> {
        match self {
            Self::Screenshot => Some(HotkeyAction::Screenshot),
            Self::Scroll => Some(HotkeyAction::Scroll),
            Self::Animation => Some(HotkeyAction::Gif),
            Self::Video => Some(HotkeyAction::Video),
            Self::Ocr => Some(HotkeyAction::Ocr),
            Self::LiveAnnotation => Some(HotkeyAction::LiveAnnotation),
            _ => None,
        }
    }
}

type BuiltTray = (TrayIcon, Vec<(TrayCommand, MenuItem)>);

struct TrayService {
    /// Dropping this removes the status item, so it must outlive the app.
    _icon: TrayIcon,
    /// Every entry, so the menu can be re-labelled after a settings change.
    items: Vec<(TrayCommand, MenuItem)>,
    /// Live drawing is running: its entry reads "Stop Drawing on Screen".
    live_annotation: bool,
}

impl Global for TrayService {}

/// Re-label the menu after shortcuts or the language change.
pub fn refresh(cx: &App) {
    let Some(service) = cx.try_global::<TrayService>() else {
        return;
    };
    let hotkeys = &AppSettings::get(cx).hotkeys;
    for (command, item) in &service.items {
        item.set_text(item_text(*command, hotkeys, service.live_annotation));
    }
}

/// Switch the live drawing entry between start and stop. The controller
/// reports the state; the tray never reads it back.
pub fn set_live_annotation(active: bool, cx: &mut App) {
    if !cx.has_global::<TrayService>() {
        return;
    }
    let service = cx.global_mut::<TrayService>();
    service.live_annotation = active;
    refresh(cx);
}

fn item_text(command: TrayCommand, hotkeys: &Hotkeys, live_annotation: bool) -> String {
    if command == TrayCommand::LiveAnnotation && live_annotation {
        return t!("action.live_annotation_stop").to_string();
    }
    match command.hotkey_action() {
        Some(action) => menu_label(action, action.binding(hotkeys)),
        None => command.label(),
    }
}

fn menu_label(action: HotkeyAction, binding: &str) -> String {
    let keys = hotkey::label(binding);
    if keys.is_empty() {
        action.label()
    } else {
        format!("{}   {keys}", action.label())
    }
}

/// Create the tray after launch, on the GPUI main thread.
pub fn init(cx: &mut App) {
    // `Application::run` already finished launching; defer one tick so macOS is
    // pumping events before NSStatusItem is created (fullscreen apps otherwise
    // glitch — see tray-icon's macOS notes).
    cx.defer(|cx| {
        let hotkeys = AppSettings::get(cx).hotkeys.clone();
        match attach(&hotkeys) {
            Ok((icon, items)) => {
                cx.set_global(TrayService {
                    _icon: icon,
                    items,
                    live_annotation: false,
                });
                log::info!("tray icon ready");
            }
            Err(err) => log::error!("tray icon unavailable: {err:#}"),
        }
    });
}

/// Menu ids arrive on the event bus (see `events::install`); resolve and run
/// them here, on the GPUI main thread.
pub(crate) fn dispatch_menu(id: &str, cx: &mut App) {
    let Some(command) = TrayCommand::from_id(id) else {
        log::debug!("ignoring unknown tray menu id: {id}");
        return;
    };
    handle(command, cx);
}

fn handle(command: TrayCommand, cx: &mut App) {
    match command {
        TrayCommand::Screenshot => Controller::global(cx).update(cx, |controller, cx| {
            controller.start_capture(CaptureIntent::Choose, cx)
        }),
        TrayCommand::Scroll => Controller::global(cx).update(cx, |controller, cx| {
            controller.start_capture(CaptureIntent::Scroll, cx)
        }),
        TrayCommand::Animation => Controller::global(cx).update(cx, |controller, cx| {
            controller.start_capture(
                CaptureIntent::Record(crate::controller::last_animation_format(cx)),
                cx,
            )
        }),
        TrayCommand::Video => Controller::global(cx).update(cx, |controller, cx| {
            controller.start_capture(CaptureIntent::Record(RecordFormat::Mp4), cx)
        }),
        TrayCommand::Ocr => Controller::global(cx).update(cx, |controller, cx| {
            controller.start_capture(CaptureIntent::Recognize, cx)
        }),
        TrayCommand::LiveAnnotation => Controller::global(cx).update(cx, |controller, cx| {
            if controller.is_live_annotating() {
                controller.stop_live_annotation(cx)
            } else {
                controller.toggle_live_annotation(cx)
            }
        }),
        TrayCommand::Pin => {
            Controller::global(cx).update(cx, |controller, cx| controller.pin_last(cx))
        }
        TrayCommand::History => Controller::global(cx).update(cx, |controller, cx| {
            controller.open_panel(Panel::History, cx)
        }),
        TrayCommand::Settings => Controller::global(cx).update(cx, |controller, cx| {
            controller.open_panel(Panel::Settings, cx)
        }),
        TrayCommand::Update => crate::updater::check(true, cx),
        TrayCommand::Quit => cx.quit(),
    }
}

fn attach(hotkeys: &Hotkeys) -> Result<BuiltTray> {
    let menu = Menu::new();
    let mut items = Vec::new();
    for command in TrayCommand::TOP_LEVEL {
        // Separators before the "act on a capture" group and before Quit.
        if matches!(command, TrayCommand::Pin | TrayCommand::Quit) {
            menu.append(&PredefinedMenuItem::separator())
                .context("failed to build tray menu")?;
        }
        let id = TrayCommand::ITEMS
            .iter()
            .find_map(|(candidate, id)| (*candidate == command).then_some(*id))
            .expect("top-level tray command has an id");
        let item = MenuItem::with_id(id, item_text(command, hotkeys, false), true, None);
        items.push((command, item.clone()));
        menu.append(&item).context("failed to build tray menu")?;
    }

    let (rgba, width, height) = tray_icon_rgba();
    let icon = Icon::from_rgba(rgba, width, height).context("invalid tray icon")?;
    let builder = TrayIconBuilder::new()
        .with_tooltip("Screencoat")
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(true)
        .with_autosave_name("dev.screencoat.tray");
    let icon = with_platform_icon(builder, icon)
        .build()
        .context("failed to create tray icon")?;
    Ok((icon, items))
}

fn with_platform_icon(builder: TrayIconBuilder, icon: Icon) -> TrayIconBuilder {
    #[cfg(target_os = "macos")]
    let builder = builder.with_icon_templated(icon);
    #[cfg(not(target_os = "macos"))]
    let builder = builder.with_icon(icon);
    builder
}

fn tray_icon_rgba() -> (Vec<u8>, u32, u32) {
    // macOS only reads the alpha channel of a template icon; Windows draws the
    // pixels as-is, where white disappears on a light taskbar.
    let ink: u32 = if cfg!(target_os = "macos") {
        0xFFFFFF
    } else {
        crate::appearance::ACCENT
    };
    let [_, r, g, b] = ink.to_be_bytes();
    // `assets/screencoat-tray-template.svg` on the 32 px grid: a pane over the
    // outline of a screen, with a clear gap between the two.
    let screen = |x, y| rounded_coverage(x, y, [3., 5., 22., 20.], 4.5);
    let inside = |x, y| rounded_coverage(x, y, [6., 8., 19., 17.], 1.5);
    let gap = |x, y| rounded_coverage(x, y, [10., 10., 31., 29.], 5.5);
    let pane = |x, y| rounded_coverage(x, y, [12., 12., 29., 27.], 3.5);
    let mut rgba = Vec::with_capacity((ICON_SIZE * ICON_SIZE * 4) as usize);
    for row in 0..ICON_SIZE {
        for column in 0..ICON_SIZE {
            let (x, y) = (column as f32 + 0.5, row as f32 + 0.5);
            let outline = (screen(x, y) - inside(x, y)).max(0.) * (1. - gap(x, y));
            let alpha = pane(x, y).max(outline);
            rgba.extend_from_slice(&[r, g, b, (alpha * 255.).round() as u8]);
        }
    }
    (rgba, ICON_SIZE, ICON_SIZE)
}

/// How much of the pixel at (`x`, `y`) a rounded rectangle covers, from its
/// signed distance.
fn rounded_coverage(x: f32, y: f32, [left, top, right, bottom]: [f32; 4], radius: f32) -> f32 {
    let dx = (left + radius - x).max(x - right + radius);
    let dy = (top + radius - y).max(y - bottom + radius);
    let outside = dx.max(0.).hypot(dy.max(0.)) + dx.max(dy).min(0.);
    (0.5 - (outside - radius)).clamp(0., 1.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_icon_is_valid_rgba() {
        let (rgba, width, height) = tray_icon_rgba();
        assert_eq!(width, height);
        assert_eq!(rgba.len(), (width * height * 4) as usize);
        let alpha = |x: u32, y: u32| rgba[((y * width + x) * 4 + 3) as usize];
        assert_eq!(alpha(20, 20), 255, "pane");
        assert_eq!(alpha(10, 6), 255, "screen outline");
        assert_eq!(alpha(8, 12), 0, "inside of the screen");
        assert_eq!(alpha(0, 0), 0, "corner");
        assert!(Icon::from_rgba(rgba, width, height).is_ok());
    }

    #[test]
    fn animation_is_one_command_without_format_choices() {
        assert!(TrayCommand::TOP_LEVEL.contains(&TrayCommand::Animation));
        assert_eq!(
            TrayCommand::from_id("animation"),
            Some(TrayCommand::Animation)
        );
        assert_eq!(TrayCommand::from_id("gif"), None);
        assert_eq!(TrayCommand::from_id("apng"), None);
    }

    #[test]
    fn live_label_switches_with_state() {
        let hotkeys = Hotkeys::default();
        let start = item_text(TrayCommand::LiveAnnotation, &hotkeys, false);
        assert!(start.starts_with(&HotkeyAction::LiveAnnotation.label()));
        assert!(start.contains(&hotkey::label(&hotkeys.live_annotation)));
        assert_eq!(
            item_text(TrayCommand::LiveAnnotation, &hotkeys, true),
            t!("action.live_annotation_stop")
        );
        // Other entries ignore the live state.
        assert_eq!(
            item_text(TrayCommand::History, &hotkeys, true),
            TrayCommand::History.label()
        );
        assert_eq!(
            TrayCommand::from_id("live-annotation"),
            Some(TrayCommand::LiveAnnotation)
        );
    }

    #[test]
    fn menu_ids_round_trip() {
        for command in TrayCommand::TOP_LEVEL {
            let id = TrayCommand::ITEMS
                .iter()
                .find_map(|(candidate, id)| (*candidate == command).then_some(*id))
                .expect("top-level tray command has an id");
            assert_eq!(TrayCommand::from_id(id), Some(command));
        }
        assert_eq!(TrayCommand::from_id("nope"), None);
    }
}
