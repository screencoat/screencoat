//! Native window flags SnapIt sets beyond what GPUI exposes: macOS window
//! levels and pre-placement, click-through, capture exclusion, the caption
//! drag of titlebar-less windows, non-activating control windows, the display
//! under the pointer, and handing focus back to another app.
//!
//! Every helper takes a GPUI `Window` and reaches the platform handle through
//! `raw-window-handle`; all of them are no-ops when the handle is unavailable.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::{App, Bounds, DisplayId, Pixels, Point, Size, Window};

/// macOS window levels, lowest first. GPUI's `PopUp` default (pins, the
/// recording bar, the scroll bar, the live drawing toolbar) sits at 101,
/// between the recording outline and the selection overlay.
#[cfg(target_os = "macos")]
pub mod level {
    /// The selection overlay (including scroll annotation) sits above pins.
    pub const OVERLAY: isize = 102;
    /// The recording / scroll outline drops below the control bars.
    pub const RECORDING_OUTLINE: isize = 100;
    /// Live drawing canvases stay under the recording outline, so strokes
    /// outside the recorded region are dimmed like the rest of the screen,
    /// and under every SnapIt control.
    pub const LIVE_CANVAS: isize = 99;
}

/// Run after the window has presented a frame with its current content.
pub(crate) fn after_presented_frame(
    window: &mut Window,
    _cx: &mut App,
    callback: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    let pending = Rc::new(RefCell::new(Some(callback)));
    window.on_next_frame(move |window, _cx| {
        let pending = pending.clone();
        window.on_next_frame(move |window, cx| {
            if let Some(callback) = pending.borrow_mut().take() {
                callback(window, cx);
            }
        });
        #[cfg(target_os = "macos")]
        macos::request_native_display(window, _cx);
    });
    #[cfg(target_os = "macos")]
    macos::request_native_display(window, _cx);
}

/// The number ScreenCaptureKit knows this window by, for the keep-lists of
/// SnapIt's own recordings and HDR screenshots. Only macOS needs one: Windows
/// capture includes every window that is not excluded with
/// `WDA_EXCLUDEFROMCAPTURE`.
pub(crate) fn capture_window_number(window: &Window) -> Option<u32> {
    #[cfg(target_os = "macos")]
    return macos::window_number(window);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        None
    }
}

/// Keep a control window out of the recording.
///
/// Windows honours `WDA_EXCLUDEFROMCAPTURE` for Desktop Duplication. The macOS
/// recorder drops the process's own windows through ScreenCaptureKit, so it
/// needs no per-window call.
pub(crate) fn exclude_from_capture(window: &mut Window) {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
        };

        let Some(hwnd) = win::hwnd(window) else {
            return;
        };
        if unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) } == 0 {
            log::debug!("display affinity is not available on this Windows version");
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// Let pointer events fall through to whatever is underneath. macOS has a window
/// flag for this. On Windows only a *layered* window with `WS_EX_TRANSPARENT` is
/// skipped by hit-testing; `WS_EX_TRANSPARENT` alone still takes the clicks.
pub(crate) fn make_click_through(window: &mut Window) {
    set_click_through(window, true);
}

/// Switch pointer pass-through on or off without activating the window, as
/// the live drawing canvases do on every mode change.
pub(crate) fn set_click_through(window: &mut Window, click_through: bool) {
    #[cfg(target_os = "macos")]
    macos::set_ignores_mouse_events(window, click_through);
    #[cfg(target_os = "windows")]
    win::set_pass_through(window, click_through, false);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = (window, click_through);
}

/// Undo [`make_click_through`]. On Windows the frame change also activates the
/// window, which is what the scroll-annotation hand-off relies on.
pub(crate) fn make_interactive_window(window: &mut Window) {
    #[cfg(target_os = "macos")]
    macos::set_ignores_mouse_events(window, false);
    #[cfg(target_os = "windows")]
    win::set_pass_through(window, false, true);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = window;
}

/// Let a recording outline appear in other apps' captures again after
/// [`exclude_from_capture`] (Windows `WDA_NONE`; a no-op elsewhere).
pub(crate) fn include_in_capture(window: &mut Window) {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_NONE};

        if let Some(hwnd) = win::hwnd(window) {
            unsafe { SetWindowDisplayAffinity(hwnd, WDA_NONE) };
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// A control window (the live drawing toolbar) that takes clicks without
/// taking focus, so typing in another window is never interrupted.
pub(crate) fn make_non_activating(window: &mut Window) {
    #[cfg(target_os = "macos")]
    macos::make_non_activating(window);
    #[cfg(target_os = "windows")]
    win::make_non_activating(window);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = window;
}

/// Bring a topmost control window back above other topmost windows, e.g. the
/// live drawing toolbar after a canvas was activated. macOS orders windows by
/// level instead, so this is a no-op there.
pub(crate) fn raise_topmost(window: &mut Window) {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
        };

        if let Some(hwnd) = win::hwnd(window) {
            unsafe {
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                )
            };
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// Drop the 1 px system border and the rounded corners Windows 11 draws
/// around a display-sized transparent window; they would show in OBS.
pub(crate) fn remove_window_border(window: &mut Window) {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Graphics::Dwm::{
            DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_WINDOW_CORNER_PREFERENCE,
            DWMWCP_DONOTROUND, DwmSetWindowAttribute,
        };

        let Some(hwnd) = win::hwnd(window) else {
            return;
        };
        let color = DWMWA_COLOR_NONE;
        let corners = DWMWCP_DONOTROUND;
        // Older Windows versions reject the attributes; there is nothing to
        // remove there.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR as u32,
                (&raw const color).cast(),
                size_of_val(&color) as u32,
            );
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&raw const corners).cast(),
                size_of_val(&corners) as u32,
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// Drop the shadow Windows draws around a popup window: around a window with
/// transparent room beside its content it shows as a grey box.
pub(crate) fn remove_window_shadow(window: &mut Window) {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Graphics::Dwm::{
            DWMNCRP_DISABLED, DWMWA_NCRENDERING_POLICY, DwmSetWindowAttribute,
        };

        let Some(hwnd) = win::hwnd(window) else {
            return;
        };
        let policy = DWMNCRP_DISABLED;
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_NCRENDERING_POLICY as u32,
                (&raw const policy).cast(),
                size_of_val(&policy) as u32,
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// Limit the part of the window that takes the mouse (and is shown) to
/// `area`, in window coordinates; `None` gives the whole window back. Windows
/// gives a window every click on its rectangle, transparent pixels included,
/// so a window with transparent room beside its content sets the content as
/// its region. Nothing to do elsewhere: macOS hit-tests a window that is not
/// opaque by its pixels.
pub(crate) fn set_hit_area(window: &mut Window, area: Option<Bounds<Pixels>>) {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::{POINT, RECT};
        use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, CreateRectRgn, SetWindowRgn};
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;

        let Some(hwnd) = win::hwnd(window) else {
            return;
        };
        let scale = window.scale_factor();
        let device = |value: Pixels| (value.as_f32() * scale).round() as i32;
        unsafe {
            let region = match area {
                None => std::ptr::null_mut(),
                Some(area) => {
                    // The region is relative to the window rectangle, which
                    // includes GPUI's invisible resize borders.
                    let mut frame = RECT {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    };
                    let mut client = POINT { x: 0, y: 0 };
                    GetWindowRect(hwnd, &mut frame);
                    ClientToScreen(hwnd, &mut client);
                    let (dx, dy) = (client.x - frame.left, client.y - frame.top);
                    CreateRectRgn(
                        dx + device(area.left()),
                        dy + device(area.top()),
                        dx + device(area.right()),
                        dy + device(area.bottom()),
                    )
                }
            };
            // The system owns the region from here on.
            SetWindowRgn(hwnd, region, 1);
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (window, area);
}

/// How many lines one mouse-wheel notch scrolls, as GPUI reports wheel
/// deltas: the Windows mouse setting (3 by default); 1 elsewhere.
pub(crate) fn wheel_lines_per_notch() -> f32 {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SPI_GETWHEELSCROLLLINES, SystemParametersInfoW,
        };

        let mut lines: u32 = 3;
        let ok = unsafe {
            SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, (&raw mut lines).cast(), 0)
        };
        // 0 turns wheel scrolling off; "one screen at a time" is u32::MAX,
        // which GPUI multiplies in just the same.
        if ok != 0 && lines > 0 {
            return lines as f32;
        }
        3.0
    }
    #[cfg(not(target_os = "windows"))]
    1.0
}

/// Move the window's top-left corner by `shift` and give its content `size`
/// (logical px) in one step, e.g. to zoom around the pointer: GPUI's own
/// resize keeps a corner fixed and has no move. Like GPUI's resize, it is
/// applied right after the current update, so the window's resize and move
/// handling does not run inside it.
pub(crate) fn move_and_resize(
    window: &mut Window,
    shift: Point<Pixels>,
    size: Size<Pixels>,
    cx: &mut App,
) {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::{POINT, RECT};
        use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetClientRect, GetWindowRect, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };

        let Some(hwnd) = win::hwnd(window) else {
            return;
        };
        let scale = window.scale_factor();
        let device = |value: Pixels| (value.as_f32() * scale).round() as i32;
        let empty = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let (mut frame, mut client) = (empty, empty);
        let mut origin = POINT { x: 0, y: 0 };
        let measured = unsafe {
            GetWindowRect(hwnd, &mut frame) != 0
                && GetClientRect(hwnd, &mut client) != 0
                && ClientToScreen(hwnd, &mut origin) != 0
        };
        if !measured {
            window.resize(size);
            return;
        }
        // The frame around the content: GPUI's invisible resize borders,
        // measured rather than assumed.
        let left = origin.x - frame.left;
        let top = origin.y - frame.top;
        let right = frame.right - (origin.x + client.right);
        let bottom = frame.bottom - (origin.y + client.bottom);
        let x = origin.x + device(shift.x) - left;
        let y = origin.y + device(shift.y) - top;
        let width = device(size.width) + left + right;
        let height = device(size.height) + top + bottom;
        let hwnd = hwnd as isize;
        cx.spawn(async move |_: &mut gpui_kit::AsyncApp| unsafe {
            SetWindowPos(
                hwnd as _,
                std::ptr::null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        })
        .detach();
    }
    #[cfg(target_os = "macos")]
    macos::move_and_resize(window, shift, size, cx);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (shift, cx);
        window.resize(size);
    }
}

/// The display under the mouse pointer, as a GPUI display id.
pub(crate) fn display_under_cursor() -> Option<DisplayId> {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint};
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

        let mut point = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return None;
        }
        // GPUI's Windows display ids are the HMONITOR values.
        let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONULL) };
        (!monitor.is_null()).then(|| DisplayId::new(monitor as u64))
    }
    #[cfg(target_os = "macos")]
    {
        macos::display_under_cursor()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

/// Whatever had keyboard focus in another app, so it can get it back after
/// SnapIt took focus for a while (live drawing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FocusTarget {
    #[cfg(target_os = "windows")]
    hwnd: isize,
    #[cfg(target_os = "macos")]
    pid: i32,
}

impl FocusTarget {
    /// The foreground window or app, unless it is SnapIt itself.
    pub(crate) fn current() -> Option<Self> {
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::System::Threading::GetCurrentProcessId;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetForegroundWindow, GetWindowThreadProcessId,
            };

            let hwnd = unsafe { GetForegroundWindow() };
            if hwnd.is_null() {
                return None;
            }
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            (pid != unsafe { GetCurrentProcessId() }).then_some(Self {
                hwnd: hwnd as isize,
            })
        }
        #[cfg(target_os = "macos")]
        {
            frontmost_other_app().map(|pid| Self { pid })
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            None
        }
    }

    /// The macOS app to hand focus back to, in the form the capture overlay
    /// keeps it (`None` on other platforms).
    pub(crate) fn pid(self) -> Option<i32> {
        #[cfg(target_os = "macos")]
        {
            Some(self.pid)
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    /// Hand focus back. Only works while SnapIt is in the foreground, which it
    /// is whenever it took the focus in the first place.
    pub(crate) fn restore(self) {
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, SetForegroundWindow};

            let hwnd = self.hwnd as *mut std::ffi::c_void;
            if unsafe { IsWindow(hwnd) } != 0 {
                unsafe { SetForegroundWindow(hwnd) };
            }
        }
        #[cfg(target_os = "macos")]
        restore_frontmost_app(self.pid);
    }
}

/// Give up keyboard focus when there is no app to hand it back to: macOS
/// deactivates SnapIt so the next app in line becomes active. On Windows the
/// activation simply stays until the user clicks elsewhere.
pub(crate) fn resign_focus() {
    #[cfg(target_os = "macos")]
    macos::deactivate_app();
}

/// Prepare a window that covers the recorded display: keep it out of the
/// capture and let pointer events reach the app being recorded.
///
/// Never use this on a window whose pixels are meant to be captured (it also
/// hides the window from other capture apps on Windows).
pub(crate) fn make_recording_window(window: &mut Window) {
    exclude_from_capture(window);
    make_click_through(window);
}

/// Move a titlebar-less window with the system drag loop. Call it from a left
/// mouse-down handler.
pub(crate) fn begin_drag(window: &mut Window) {
    #[cfg(target_os = "macos")]
    window.start_window_move();
    #[cfg(target_os = "windows")]
    win::caption_drag(window);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = window;
}

/// PID of the frontmost other application (when SnapIt itself is not frontmost).
pub fn frontmost_other_app() -> Option<i32> {
    #[cfg(target_os = "macos")]
    {
        macos::frontmost_other_app()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Activates SnapIt alone (on macOS, without NSApplicationActivateAllWindows) so
/// settings/history/editor windows already open in the background are not pulled
/// to the front along with it.
#[cfg(target_os = "macos")]
pub fn activate_app_single_window() {
    macos::activate_app_single_window();
}

/// After a capture/recording ends, hands focus back to the previously frontmost
/// app, so AppKit does not automatically promote another open SnapIt window to
/// key window on top of the window the user was working in.
pub fn restore_frontmost_app(pid: i32) {
    #[cfg(target_os = "macos")]
    macos::restore_frontmost_app(pid);
    #[cfg(not(target_os = "macos"))]
    let _ = pid;
}

/// Removes the window from the screen immediately without destroying the GPUI
/// window. On Copy/Save, destroying a fullscreen overlay costs ~37 ms on the
/// main thread (Metal layer + renderer drop), which would sit in front of the
/// clipboard write. `orderOut` makes the overlay vanish instantly, and detaching
/// the delegate and tracking areas keeps later resign-key or mouse events from
/// reaching the detached window; the real `remove_window` runs once the write
/// has finished.
#[cfg(target_os = "macos")]
pub fn hide(window: &mut Window) {
    macos::hide(window);
}

/// Closes and destroys the window. On macOS `Window::remove_window()` defers the
/// native `[NSWindow close]` to the next foreground task; meanwhile AppKit can
/// still send mouse-tracking or resign-key callbacks to a `WindowId` GPUI has
/// already removed (logging `window not found` errors). So first synchronously
/// detach the delegate/firstResponder/trackingAreas and `orderOut:`, then call
/// `remove_window()`.
pub fn close_window(window: &mut Window) {
    #[cfg(target_os = "macos")]
    macos::hide(window);
    window.remove_window();
}

#[cfg(target_os = "windows")]
pub(crate) mod win {
    use gpui_kit::Window;

    pub fn hwnd(window: &Window) -> Option<*mut std::ffi::c_void> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return None;
        };
        Some(handle.hwnd.get() as *mut std::ffi::c_void)
    }

    /// Toggle hit-test pass-through. Only layered windows honour
    /// `WS_EX_TRANSPARENT` for hit-testing, so pass-through adds
    /// `WS_EX_LAYERED` with a fully opaque layer alpha (DirectComposition
    /// content shows unchanged). Taking the pointer back drops the layered
    /// style as well: a plain window takes every click, while a layered one
    /// may let clicks on its transparent pixels fall through. `activate` keeps
    /// the old interactive hand-off, which activates through the frame change.
    pub fn set_pass_through(window: &mut Window, pass_through: bool, activate: bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, SWP_FRAMECHANGED, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetLayeredWindowAttributes, SetWindowLongPtrW,
            SetWindowPos, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
        };

        let Some(hwnd) = hwnd(window) else {
            return;
        };
        let pass = (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE) as isize;
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            if pass_through {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | pass);
                // A layered window stays invisible until its attributes are set.
                SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            } else {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style & !pass);
            }
            let mut flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER;
            if pass_through || !activate {
                flags |= SWP_NOACTIVATE;
            }
            SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, flags);
        }
    }

    /// GPUI answers `WM_MOUSEACTIVATE` with `MA_ACTIVATE`, so every click
    /// activates the window. The control windows that must not steal focus get
    /// a window procedure in front of GPUI's that answers `MA_NOACTIVATE` and
    /// forwards everything else.
    pub fn make_non_activating(window: &mut Window) {
        use std::collections::HashMap;
        use std::sync::{Mutex, OnceLock};

        use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CallWindowProcW, GWL_EXSTYLE, GWLP_WNDPROC, GetWindowLongPtrW, MA_NOACTIVATE,
            SetWindowLongPtrW, WM_MOUSEACTIVATE, WM_NCDESTROY, WNDPROC, WS_EX_NOACTIVATE,
        };

        /// Original window procedures by window handle.
        fn originals() -> &'static Mutex<HashMap<isize, isize>> {
            static ORIGINALS: OnceLock<Mutex<HashMap<isize, isize>>> = OnceLock::new();
            ORIGINALS.get_or_init(Default::default)
        }

        unsafe extern "system" fn proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if msg == WM_MOUSEACTIVATE {
                return MA_NOACTIVATE as LRESULT;
            }
            let original = {
                let mut map = originals().lock().unwrap_or_else(|err| err.into_inner());
                if msg == WM_NCDESTROY {
                    map.remove(&(hwnd as isize))
                } else {
                    map.get(&(hwnd as isize)).copied()
                }
            };
            let Some(original) = original else {
                return 0;
            };
            let original: WNDPROC = unsafe { std::mem::transmute(original) };
            unsafe { CallWindowProcW(original, hwnd, msg, wparam, lparam) }
        }

        let Some(hwnd) = hwnd(window) else {
            return;
        };
        let mut map = originals().lock().unwrap_or_else(|err| err.into_inner());
        if map.contains_key(&(hwnd as isize)) {
            return;
        }
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_NOACTIVATE as isize);
            let ours = proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;
            let original = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, ours as usize as isize);
            if original != 0 {
                map.insert(hwnd as isize, original);
            }
        }
    }

    /// The window has no titlebar, so the drag has to start as a caption drag.
    pub fn caption_drag(window: &mut Window) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            HTCAPTION, SendMessageW, WM_NCLBUTTONDOWN,
        };

        let Some(hwnd) = hwnd(window) else {
            return;
        };
        unsafe {
            ReleaseCapture();
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as usize, 0);
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use std::sync::{Once, OnceLock};

    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
    use objc2::{ffi, msg_send, sel};
    use objc2_foundation::NSRect;

    use gpui_kit::{App, Window};

    type ConstrainFn =
        unsafe extern "C-unwind" fn(&AnyObject, Sel, NSRect, *mut AnyObject) -> NSRect;

    static ORIGINAL: OnceLock<Imp> = OnceLock::new();

    /// Display-sized frames are returned unchanged so AppKit does not push them
    /// below the menu bar; small windows (pins/recording bar) still go through the
    /// original constraint. While the window is being created it is not on screen
    /// yet and `screen` is nil, so the frame must also be matched against the full
    /// size of every screen; otherwise the original constraint would already shift
    /// the fullscreen frame down at this step and the whole overlay would sit low.
    unsafe extern "C-unwind" fn constrain_frame_rect(
        this: &AnyObject,
        selector: Sel,
        frame: NSRect,
        screen: *mut AnyObject,
    ) -> NSRect {
        let full = unsafe { is_full_screen_frame(frame, screen) };
        if full {
            return frame;
        }
        match ORIGINAL.get() {
            Some(&imp) => unsafe {
                std::mem::transmute::<Imp, ConstrainFn>(imp)(this, selector, frame, screen)
            },
            None => frame,
        }
    }

    unsafe fn is_full_screen_frame(frame: NSRect, screen: *mut AnyObject) -> bool {
        let full = |screen_frame: NSRect| {
            (frame.size.width - screen_frame.size.width).abs() < 1.0
                && (frame.size.height - screen_frame.size.height).abs() < 1.0
        };
        if !screen.is_null() {
            return full(unsafe { msg_send![screen, frame] });
        }
        let Some(class) = AnyClass::get(c"NSScreen") else {
            return false;
        };
        let screens: *mut AnyObject = unsafe { msg_send![class, screens] };
        let count: usize = unsafe { msg_send![screens, count] };
        for index in 0..count {
            let screen: *mut AnyObject = unsafe { msg_send![screens, objectAtIndex: index] };
            if full(unsafe { msg_send![screen, frame] }) {
                return true;
            }
        }
        false
    }

    fn native_view_and_window(window: &Window) -> Option<(*mut AnyObject, *mut AnyObject)> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return None;
        };
        unsafe {
            let view = handle.ns_view.as_ptr().cast::<AnyObject>();
            let native_window: *mut AnyObject = msg_send![view, window];
            (!native_window.is_null()).then_some((view, native_window))
        }
    }

    fn native_window(window: &Window) -> Option<*mut AnyObject> {
        native_view_and_window(window).map(|(_, native_window)| native_window)
    }

    unsafe fn remove_tracking_areas(view: *mut AnyObject) {
        if view.is_null() {
            return;
        }
        let areas: *mut AnyObject = unsafe { msg_send![view, trackingAreas] };
        if areas.is_null() {
            return;
        }
        let count: usize = unsafe { msg_send![areas, count] };
        let mut list = Vec::with_capacity(count);
        for index in 0..count {
            let area: *mut AnyObject = unsafe { msg_send![areas, objectAtIndex: index] };
            if !area.is_null() {
                list.push(area);
            }
        }
        for area in list {
            unsafe {
                let _: () = msg_send![view, removeTrackingArea: area];
            }
        }
    }

    unsafe fn detach_native_window(native_window: *mut AnyObject, ns_view: *mut AnyObject) {
        unsafe {
            // The delegate must be cleared before orderOut; otherwise hiding the
            // window fires windowDidResignKey and delivers activate_callback to a
            // GPUI WindowId that is about to be, or has already been, removed.
            let _: () = msg_send![native_window, setDelegate: std::ptr::null_mut::<AnyObject>()];
            let _: Bool =
                msg_send![native_window, makeFirstResponder: std::ptr::null_mut::<AnyObject>()];
            let _: () = msg_send![native_window, setIgnoresMouseEvents: Bool::YES];
            remove_tracking_areas(ns_view);
            let content_view: *mut AnyObject = msg_send![native_window, contentView];
            if !content_view.is_null() {
                remove_tracking_areas(content_view);
                let subviews: *mut AnyObject = msg_send![content_view, subviews];
                if !subviews.is_null() {
                    let count: usize = msg_send![subviews, count];
                    let mut list = Vec::with_capacity(count);
                    for index in 0..count {
                        let subview: *mut AnyObject = msg_send![subviews, objectAtIndex: index];
                        if !subview.is_null() {
                            list.push(subview);
                        }
                    }
                    for subview in list {
                        remove_tracking_areas(subview);
                    }
                }
            }
            let _: () = msg_send![native_window, orderOut: std::ptr::null_mut::<AnyObject>()];
        }
    }

    /// Pre-placed windows are ordered front at zero alpha: GPUI can build the
    /// surface and draw the transparent first frame during the freeze, while
    /// AppKit's opaque default background never shows. When GPUI creates a window
    /// it calls `orderFront` before applying `window_background`, so a plain
    /// `show: true` flashes the whole screen white. A zero-alpha window also takes
    /// no part in screenshot compositing, so the frozen frame still contains only
    /// the real desktop, and it blocks stray clicks during the freeze.
    ///
    /// A `CAMetalLayer` that has never presented a frame is opaque black by
    /// default, so `reveal` would flash one black frame as soon as alpha is
    /// restored. Clearing the layer background to transparent here means that what
    /// shows through when the window comes to the front is the desktop itself.
    pub(crate) fn request_native_display(window: &Window, cx: &mut App) {
        let Some((native_view, native_window)) = native_view_and_window(window) else {
            return;
        };
        // GPUI's frame source can remain stopped for a window created hidden.
        // Run its AppKit display callback after the current update releases App.
        let _native_window =
            unsafe { Retained::retain(native_window) }.expect("live overlay window");
        cx.foreground_executor()
            .spawn(async move {
                unsafe {
                    let _: () = msg_send![
                        native_view,
                        displayLayer: std::ptr::null_mut::<AnyObject>()
                    ];
                }
            })
            .detach();
    }

    pub fn pre_place(window: &mut Window, cx: &mut App, level: isize) {
        let Some(native_window) = native_window(window) else {
            return;
        };
        unsafe {
            let occlusion: usize = msg_send![native_window, occlusionState];
            log::info!(target: "timing", "overlay pre-place: occlusion={occlusion}");
            let _: () = msg_send![native_window, setLevel: level];
            let _: () = msg_send![native_window, setAlphaValue: 0.0f64];
            let _: () = msg_send![native_window, setIgnoresMouseEvents: Bool::YES];
            clear_layer_background(native_window);
            let _: () = msg_send![
                native_window,
                orderFront: std::ptr::null_mut::<AnyObject>()
            ];
        }
        request_native_display(window, cx);
    }

    pub fn set_window_level(window: &mut Window, level: isize) {
        let Some(native_window) = native_window(window) else {
            return;
        };
        unsafe {
            let _: () = msg_send![native_window, setLevel: level];
        }
    }

    /// Show a pre-placed window without making it key or activating SnapIt
    /// (live drawing canvases in pass-through).
    pub fn reveal_passive(window: &mut Window, level: isize) {
        let Some(native_window) = native_window(window) else {
            return;
        };
        unsafe {
            let _: () = msg_send![native_window, setLevel: level];
            let _: () = msg_send![native_window, setAlphaValue: 1.0f64];
            let _: () = msg_send![
                native_window,
                orderFront: std::ptr::null_mut::<AnyObject>()
            ];
        }
    }

    /// See [`super::move_and_resize`]. Cocoa frames grow upwards from the
    /// bottom-left corner, so the top edge is the one kept, then shifted.
    pub fn move_and_resize(
        window: &mut Window,
        shift: gpui_kit::Point<gpui_kit::Pixels>,
        size: gpui_kit::Size<gpui_kit::Pixels>,
        cx: &mut App,
    ) {
        use objc2_foundation::{NSPoint, NSSize};

        let Some(native_window) = native_window(window) else {
            return;
        };
        let Some(native_window) = (unsafe { Retained::retain(native_window) }) else {
            return;
        };
        let frame: NSRect = unsafe { msg_send![&*native_window, frame] };
        let content: NSRect = unsafe { msg_send![&*native_window, contentRectForFrameRect: frame] };
        let width = size.width.as_f32() as f64;
        let height = size.height.as_f32() as f64;
        let top = content.origin.y + content.size.height - shift.y.as_f32() as f64;
        let content = NSRect::new(
            NSPoint::new(content.origin.x + shift.x.as_f32() as f64, top - height),
            NSSize::new(width, height),
        );
        cx.spawn(async move |_: &mut gpui_kit::AsyncApp| unsafe {
            let frame: NSRect = msg_send![&*native_window, frameRectForContentRect: content];
            let _: () = msg_send![&*native_window, setFrame: frame, display: Bool::YES];
        })
        .detach();
    }

    pub fn set_alpha(window: &mut Window, alpha: f64) {
        let Some(native_window) = native_window(window) else {
            return;
        };
        unsafe {
            let _: () = msg_send![native_window, setAlphaValue: alpha];
        }
    }

    /// Follow the user across Spaces and over full-screen apps, and stay out
    /// of Cmd-` cycling. The previous value is logged, since GPUI's defaults
    /// for its panels are not documented.
    pub fn set_collection_behavior(window: &mut Window) {
        const CAN_JOIN_ALL_SPACES: usize = 1 << 0;
        const STATIONARY: usize = 1 << 4;
        const IGNORES_CYCLE: usize = 1 << 6;
        const FULL_SCREEN_AUXILIARY: usize = 1 << 8;
        let Some(native_window) = native_window(window) else {
            return;
        };
        unsafe {
            let previous: usize = msg_send![native_window, collectionBehavior];
            let level: isize = msg_send![native_window, level];
            let next = CAN_JOIN_ALL_SPACES | STATIONARY | IGNORES_CYCLE | FULL_SCREEN_AUXILIARY;
            log::info!(
                "live annotation: window level={level} collectionBehavior {previous:#x} -> {next:#x}"
            );
            let _: () = msg_send![native_window, setCollectionBehavior: next];
        }
    }

    /// A panel that takes clicks without activating SnapIt
    /// (`NSWindowStyleMaskNonactivatingPanel`) and only becomes key when a
    /// control needs the keyboard.
    pub fn make_non_activating(window: &mut Window) {
        const NONACTIVATING_PANEL: usize = 1 << 7;
        let Some(native_window) = native_window(window) else {
            return;
        };
        unsafe {
            let mask: usize = msg_send![native_window, styleMask];
            let _: () = msg_send![native_window, setStyleMask: mask | NONACTIVATING_PANEL];
            let responds: Bool = msg_send![
                native_window,
                respondsToSelector: sel!(setBecomesKeyOnlyIfNeeded:)
            ];
            if responds.as_bool() {
                let _: () = msg_send![native_window, setBecomesKeyOnlyIfNeeded: Bool::YES];
            }
            log::info!("live annotation: toolbar style mask {mask:#x} -> nonactivating");
        }
    }

    /// The window server number, which ScreenCaptureKit reports as `windowID`.
    pub fn window_number(window: &Window) -> Option<u32> {
        let native_window = native_window(window)?;
        let number: isize = unsafe { msg_send![native_window, windowNumber] };
        u32::try_from(number).ok().filter(|number| *number > 0)
    }

    /// Resign activation so the next app in line gets the keyboard back.
    pub fn deactivate_app() {
        let Some(app_class) = AnyClass::get(c"NSApplication") else {
            return;
        };
        unsafe {
            let app: *mut AnyObject = msg_send![app_class, sharedApplication];
            if !app.is_null() {
                let _: () = msg_send![app, deactivate];
            }
        }
    }

    pub fn display_under_cursor() -> Option<gpui_kit::DisplayId> {
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct CGPoint {
            x: f64,
            y: f64,
        }
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            fn CGEventCreate(source: *const std::ffi::c_void) -> *mut std::ffi::c_void;
            fn CGEventGetLocation(event: *mut std::ffi::c_void) -> CGPoint;
            fn CGGetDisplaysWithPoint(
                point: CGPoint,
                max_displays: u32,
                displays: *mut u32,
                count: *mut u32,
            ) -> i32;
        }
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFRelease(cf: *const std::ffi::c_void);
        }
        unsafe {
            let event = CGEventCreate(std::ptr::null());
            if event.is_null() {
                return None;
            }
            // Global display coordinates, the space CGDisplayBounds uses.
            let point = CGEventGetLocation(event);
            CFRelease(event);
            let mut display = 0u32;
            let mut count = 0u32;
            let status = CGGetDisplaysWithPoint(point, 1, &mut display, &mut count);
            // GPUI's macOS display ids are the CGDirectDisplayIDs.
            (status == 0 && count > 0).then(|| gpui_kit::DisplayId::new(u64::from(display)))
        }
    }

    pub fn set_ignores_mouse_events(window: &mut Window, ignores: bool) {
        let Some(native_window) = native_window(window) else {
            return;
        };
        unsafe {
            let _: () = msg_send![native_window, setIgnoresMouseEvents: Bool::new(ignores)];
        }
    }

    pub fn frontmost_other_app() -> Option<i32> {
        let workspace_class = AnyClass::get(c"NSWorkspace")?;
        unsafe {
            let workspace: *mut AnyObject = msg_send![workspace_class, sharedWorkspace];
            if workspace.is_null() {
                return None;
            }
            let app: *mut AnyObject = msg_send![workspace, frontmostApplication];
            if app.is_null() {
                return None;
            }
            let pid: i32 = msg_send![app, processIdentifier];
            (pid > 0 && pid != std::process::id() as i32).then_some(pid)
        }
    }

    pub fn activate_app_single_window() {
        // NSApplicationActivateIgnoringOtherApps = 1 << 1; deliberately omit
        // NSApplicationActivateAllWindows (1 << 0) so other background panels are
        // not pulled to the front.
        const ACTIVATE_IGNORING_OTHER_APPS: usize = 1 << 1;
        let Some(app_class) = AnyClass::get(c"NSRunningApplication") else {
            return;
        };
        unsafe {
            let app: *mut AnyObject = msg_send![app_class, currentApplication];
            if !app.is_null() {
                let _: Bool = msg_send![app, activateWithOptions: ACTIVATE_IGNORING_OTHER_APPS];
            }
        }
    }

    pub fn restore_frontmost_app(pid: i32) {
        const ACTIVATE_IGNORING_OTHER_APPS: usize = 1 << 1;
        let Some(app_class) = AnyClass::get(c"NSRunningApplication") else {
            return;
        };
        unsafe {
            let app: *mut AnyObject =
                msg_send![app_class, runningApplicationWithProcessIdentifier: pid];
            if !app.is_null() {
                let _: Bool = msg_send![app, activateWithOptions: ACTIVATE_IGNORING_OTHER_APPS];
            }
        }
    }

    unsafe fn clear_layer_background(native_window: *mut AnyObject) {
        let content_view: *mut AnyObject = unsafe { msg_send![native_window, contentView] };
        if content_view.is_null() {
            return;
        }
        let layer: *mut AnyObject = unsafe { msg_send![content_view, layer] };
        if layer.is_null() {
            return;
        }
        let Some(color_class) = AnyClass::get(c"NSColor") else {
            return;
        };
        let clear: *mut AnyObject = unsafe { msg_send![color_class, clearColor] };
        let cg_color: *mut AnyObject = unsafe { msg_send![clear, CGColor] };
        unsafe {
            let _: () = msg_send![layer, setBackgroundColor: cg_color];
            let _: () = msg_send![layer, setOpaque: Bool::NO];
        }
    }

    /// Removes the window from the screen and detaches its event callbacks,
    /// keeping the GPUI state for a later `remove_window` to destroy. `orderOut`
    /// is synchronous and nearly free; the expensive part is the 37 ms GPUI spends
    /// releasing the fullscreen layer.
    pub fn hide(window: &mut Window) {
        let Some((ns_view, native_window)) = native_view_and_window(window) else {
            return;
        };
        unsafe {
            detach_native_window(native_window, ns_view);
        }
    }

    /// Brings the window to the front and makes it key immediately. GPUI's
    /// `activate_window` hands activation to the async executor, and the
    /// pre-placed transparent overlay only needs keyboard input once the frozen
    /// frame has been written; ordering it front synchronously guarantees key
    /// focus from the first frame, so no keystrokes are lost between app
    /// activation and rendering. The window only becomes visible once alpha is
    /// restored to 1.
    pub fn reveal(window: &mut Window, level: isize) {
        let Some(native_window) = native_window(window) else {
            return;
        };
        activate_app_single_window();
        unsafe {
            let _: () = msg_send![native_window, setLevel: level];
            let _: () = msg_send![native_window, setAlphaValue: 1.0f64];
            let _: () = msg_send![native_window, setIgnoresMouseEvents: Bool::NO];
            let _: () = msg_send![
                native_window,
                makeKeyAndOrderFront: std::ptr::null_mut::<AnyObject>()
            ];
        }
    }

    /// GPUI creates overlays as titled panels, which AppKit pushes below the menu
    /// bar by default; switching them to borderless asynchronously and moving them
    /// back to fullscreen then flickers. Replacing GPUIPanel's
    /// constrainFrameRect:toScreen: keeps the fullscreen frame from being pushed
    /// down from creation onward (the titled panel has no chrome left, and level
    /// 101 covers the menu bar), so no asynchronous style change is needed.
    pub fn install() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| unsafe {
            let Some(class) = AnyClass::get(c"GPUIPanel") else {
                log::warn!("constrain override: GPUIPanel class not found");
                return;
            };
            let selector = sel!(constrainFrameRect:toScreen:);
            let Some(method) = class.instance_method(selector) else {
                log::warn!("constrain override: constrainFrameRect method not found");
                return;
            };
            let _ = ORIGINAL.set(method.implementation());
            let types = ffi::method_getTypeEncoding(method);
            let imp = std::mem::transmute::<ConstrainFn, Imp>(constrain_frame_rect as ConstrainFn);
            ffi::class_replaceMethod(
                class as *const AnyClass as *mut AnyClass,
                selector,
                imp,
                types,
            );
            log::info!("constrain override installed on GPUIPanel");
        });
    }
}
