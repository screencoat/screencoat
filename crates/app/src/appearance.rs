//! Brand palette, frosted-glass panel windows, theme and Dock presence.

use std::rc::Rc;

use gpui_kit::component::{ActiveTheme as _, Theme, ThemeConfig, ThemeMode};
use gpui_kit::{
    ActivationPolicy, AnyWindowHandle, App, Entity, Hsla, Render, Styled as _, Subscription,
    Window, WindowAppearance, WindowBackgroundAppearance, WindowOptions,
};
use screencoat_store::ThemePreference;

use crate::settings::AppSettings;

/// The orange of the app icon, for the tray icon and marks painted over a
/// screenshot. Everything else reads the accent from the theme (`primary`).
pub const ACCENT: u32 = 0xE89A2E;

/// How much of a panel's own colour covers the blurred desktop. Low enough to
/// read as glass, high enough to keep text legible over any wallpaper.
const PANEL_TINT: f32 = 0.84;

/// Put the brand palette into the registered light and dark themes, so every
/// later mode change loads it. Call before [`apply_theme`].
pub fn init(cx: &mut App) {
    Theme::update(cx, |theme| {
        theme.light_theme = Rc::new(branded(&theme.light_theme, false));
        theme.dark_theme = Rc::new(branded(&theme.dark_theme, true));
    });
}

fn branded(base: &ThemeConfig, dark: bool) -> ThemeConfig {
    let mut config = base.clone();
    let colors = &mut config.colors;
    // The light accent is deeper: it has to stand out on white.
    let brand = format!("#{ACCENT:06X}");
    let (accent, hover, active) = if dark {
        (brand.as_str(), "#F0AB4A", "#D4861C")
    } else {
        ("#DB7F12", "#C97310", "#B5670D")
    };
    let set = |value: &str| Some(value.to_string().into());
    colors.primary = set(accent);
    colors.primary_hover = set(hover);
    colors.primary_active = set(active);
    // White on this orange is below 3:1; near-black is above 5:1.
    colors.primary_foreground = set("#1A1206");
    colors.ring = set(accent);
    colors.selection = set(&format!("{accent}59"));
    colors.list_active = set(&format!("{accent}26"));
    colors.list_active_border = set(accent);
    colors.drag_border = set(accent);
    colors.sidebar_accent = set(&format!("{accent}33"));
    // Translucent lines and fills work on glass and on opaque surfaces.
    colors.sidebar = set(if dark { "#FFFFFF08" } else { "#00000008" });
    colors.border = set(if dark { "#FFFFFF1F" } else { "#0000001F" });
    colors.sidebar_border = colors.border.clone();
    colors.input = set(if dark { "#FFFFFF2E" } else { "#0000002E" });
    colors.secondary = set(if dark { "#FFFFFF1C" } else { "#00000014" });
    colors.secondary_hover = set(if dark { "#FFFFFF28" } else { "#0000001F" });
    colors.secondary_active = set(if dark { "#FFFFFF33" } else { "#00000029" });
    // Glass lowers the contrast, so supporting text is stronger than stock.
    colors.muted_foreground = set(if dark { "#B4B4B8" } else { "#56565A" });
    if dark {
        colors.background = set("#1C1C1E");
        colors.popover = set("#262628");
    }
    config
}

/// The background of a panel window: tinted glass, or the plain background
/// when the user turned transparency off in the system.
pub fn panel_surface(cx: &App) -> Hsla {
    let background = cx.theme().background;
    if transparency_enabled() {
        background.opacity(PANEL_TINT)
    } else {
        background
    }
}

/// Windows "Transparency effects". The macOS blur view already turns opaque by
/// itself under "Reduce transparency".
pub fn transparency_enabled() -> bool {
    #[cfg(target_os = "windows")]
    return crate::native_window::win::transparency_enabled();
    #[cfg(not(target_os = "windows"))]
    true
}

/// Open a titled panel window on system blur. The view paints
/// [`panel_surface`] itself, so a theme change recolours the glass.
pub fn open_glass_window<V: Render>(
    mut options: WindowOptions,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) -> anyhow::Result<(AnyWindowHandle, Entity<V>)> {
    options.window_background = WindowBackgroundAppearance::Blurred;
    let (handle, view) = gpui_kit::open_window(options, cx, build)?;
    handle.update(cx, |_, window, cx| {
        clear_root_background(window, cx);
        sync_title_bar(window, cx);
    })?;
    Ok((handle, view))
}

/// The window root paints the opaque theme background under every view.
pub fn clear_root_background(window: &mut Window, cx: &mut App) {
    gpui_kit::base::Root::update(window, cx, |root, _, cx| {
        root.style().background = Some(gpui_kit::transparent_black().into());
        cx.notify();
    });
}

/// GPUI colours a Windows title bar from the system theme only, so a light
/// Screencoat on a dark Windows kept a dark one. macOS follows
/// `set_window_appearance`.
fn sync_title_bar(window: &Window, cx: &App) {
    #[cfg(target_os = "windows")]
    {
        let theme = cx.theme();
        let color = |color| crate::capture_toolbar::color_to_rgb(color);
        crate::native_window::win::set_title_bar(
            window,
            theme.is_dark(),
            color(theme.background),
            color(theme.foreground),
        );
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (window, cx);
}

pub fn apply_theme(preference: ThemePreference, window: Option<&mut Window>, cx: &mut App) {
    // Theme only recolors the content; native parts such as the title bar follow
    // the NSApplication appearance, which has to be synced separately.
    cx.set_window_appearance(match preference {
        ThemePreference::System => None,
        ThemePreference::Light => Some(WindowAppearance::Light),
        ThemePreference::Dark => Some(WindowAppearance::Dark),
    });
    match preference {
        ThemePreference::System => Theme::sync_system_appearance(window, cx),
        ThemePreference::Light => Theme::change(ThemeMode::Light, window, cx),
        ThemePreference::Dark => Theme::change(ThemeMode::Dark, window, cx),
    }
    // Deferred: the change usually comes from a click in one of these windows.
    cx.defer(|cx| {
        for handle in cx.windows() {
            handle
                .update(cx, |_, window, cx| sync_title_bar(window, cx))
                .ok();
        }
    });
}

/// Re-sync the `System` theme when the OS appearance of `window` changes.
pub fn follow_system_theme(window: &Window) -> Subscription {
    window.observe_window_appearance(|window, cx| {
        if AppSettings::get(cx).general.theme == ThemePreference::System {
            Theme::sync_system_appearance(Some(window), cx);
        }
        // GPUI has just recoloured the title bar from the system theme.
        sync_title_bar(window, cx);
    })
}

/// macOS only: `Accessory` drops the Dock icon and app menu but keeps windows working.
/// The controller shows it while a panel window is open.
pub fn set_dock_visible(show: bool, cx: &mut App) {
    if !cfg!(target_os = "macos") {
        return;
    }
    cx.set_activation_policy(if show {
        ActivationPolicy::Regular
    } else {
        ActivationPolicy::Accessory
    });
}
