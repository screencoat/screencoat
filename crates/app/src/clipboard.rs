//! Clipboard helpers shared by screenshots, history and finished recordings.

use std::path::Path;

use gpui_kit::App;
#[cfg(not(windows))]
use gpui_kit::{ClipboardItem, Image, ImageFormat};

#[cfg(windows)]
mod win;

pub(crate) fn revision() -> Option<i64> {
    #[cfg(windows)]
    {
        let n = unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() };
        (n != 0).then_some(i64::from(n))
    }
    #[cfg(target_os = "macos")]
    {
        use objc2::{
            msg_send,
            runtime::{AnyClass, AnyObject},
        };
        let class = AnyClass::get(c"NSPasteboard")?;
        let board: *mut AnyObject = unsafe { msg_send![class, generalPasteboard] };
        if board.is_null() {
            return None;
        }
        let count: isize = unsafe { msg_send![board, changeCount] };
        Some(count as i64)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    None
}

fn ensure_current(expected: Option<i64>) -> anyhow::Result<()> {
    anyhow::ensure!(
        expected.is_none() || expected == revision(),
        "clipboard changed during copy"
    );
    Ok(())
}

pub(crate) fn write_text(text: &str, expected: Option<i64>, _cx: &App) -> anyhow::Result<()> {
    #[cfg(not(windows))]
    ensure_current(expected)?;
    #[cfg(windows)]
    {
        win::copy_text(std::ffi::OsStr::new(text), expected)
    }
    #[cfg(not(windows))]
    {
        _cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        Ok(())
    }
}

pub(crate) enum ClipboardImage {
    #[cfg(not(windows))]
    Encoded(Image),
    #[cfg(windows)]
    Gif {
        bytes: Vec<u8>,
        preview: Option<Vec<u8>>,
    },
    #[cfg(windows)]
    Png {
        png: std::sync::Arc<Vec<u8>>,
        dib: Option<Vec<u8>>,
    },
}

impl ClipboardImage {
    pub(crate) fn screenshot(
        png: std::sync::Arc<Vec<u8>>,
        composition: &crate::export::ExportComposition,
    ) -> Self {
        #[cfg(windows)]
        {
            let dib = composition
                .sdr_preview()
                .and_then(|image| win::dib(&image).map_err(|e| e.to_string()));
            Self::Png {
                png,
                dib: bitmap_or_warn(dib),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = composition;
            Self::Encoded(Image::from_bytes(
                ImageFormat::Png,
                std::sync::Arc::unwrap_or_clone(png),
            ))
        }
    }

    pub(crate) fn write(self, expected: Option<i64>, _cx: &App) -> anyhow::Result<()> {
        #[cfg(not(windows))]
        ensure_current(expected)?;
        match self {
            #[cfg(not(windows))]
            Self::Encoded(image) => {
                _cx.write_to_clipboard(ClipboardItem::new_image(&image));
                Ok(())
            }
            #[cfg(windows)]
            Self::Png { png, dib } => win::write_screenshot(&png, dib.as_deref(), expected),
            #[cfg(windows)]
            Self::Gif { bytes, preview } => win::write_gif(&bytes, preview.as_deref(), expected),
        }
    }
}

#[cfg(windows)]
fn bitmap_or_warn<E: std::fmt::Display>(result: Result<Vec<u8>, E>) -> Option<Vec<u8>> {
    result
        .map_err(|error| log::warn!("clipboard: PNG only, bitmap unavailable: {error}"))
        .ok()
}

/// Prepare history images on the worker. Keep animations in their original format.
pub(crate) fn read_image_file(
    path: &Path,
    kind: screencoat_store::EntryKind,
) -> anyhow::Result<ClipboardImage> {
    use screencoat_store::EntryKind;
    let bytes = std::fs::read(path)?;
    #[cfg(windows)]
    match kind {
        EntryKind::Png | EntryKind::Apng => {
            let dib = (kind == EntryKind::Png)
                .then(|| bitmap_or_warn(win::history_dib(&bytes)))
                .flatten();
            Ok(ClipboardImage::Png {
                png: std::sync::Arc::new(bytes),
                dib,
            })
        }
        EntryKind::Gif => {
            // Keep GPUI's first-frame PNG fallback, prepared off the UI thread.
            let preview = image::load_from_memory_with_format(&bytes, image::ImageFormat::Gif)
                .map_err(anyhow::Error::from)
                .and_then(|image| screencoat_capture::encode_png(&image.into_rgba8()))
                .map_err(|err| log::warn!("clipboard: GIF preview failed: {err:#}"))
                .ok();
            Ok(ClipboardImage::Gif { bytes, preview })
        }
        EntryKind::Mp4 => anyhow::bail!("video requires a file reference"),
    }
    #[cfg(not(windows))]
    {
        let format = match kind {
            EntryKind::Png | EntryKind::Apng => ImageFormat::Png,
            EntryKind::Gif => ImageFormat::Gif,
            EntryKind::Mp4 => anyhow::bail!("video requires a file reference"),
        };
        Ok(ClipboardImage::Encoded(Image::from_bytes(format, bytes)))
    }
}

/// Fallback temp directory for disk-backed clipboard PNGs when history is
/// disabled or a copy does not record a history entry (e.g. from a pin).
pub(crate) fn temp_clipboard_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("screencoat").join("clipboard")
}

/// Remove one file generated by a copy task without touching any newer task's
/// clipboard backing file. Missing files are already clean.
pub(crate) fn remove_clipboard_file(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!(
            "failed to remove clipboard image {}: {error}",
            path.display()
        );
    }
}

/// Keep the file currently referenced by the pasteboard across restarts. Only
/// older leftovers are eligible for age-based cleanup, and the newest managed
/// file is always retained (even when its timestamp cannot be read).
pub(crate) fn cleanup_clipboard_files(dir: &Path) {
    cleanup_clipboard_files_at(dir, std::time::SystemTime::now());
}

fn cleanup_clipboard_files_at(dir: &Path, now: std::time::SystemTime) {
    const MAX_AGE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 60 * 60);

    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut newest: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
    let mut managed = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.starts_with("screencoat-copy-")
                    && name.ends_with(".png")
                    && entry.file_type().is_ok_and(|kind| kind.is_file())
            })
        {
            continue;
        }
        let modified = std::fs::metadata(&path)
            .ok()
            .and_then(|meta| meta.modified().ok());
        if let Some(modified) = modified
            && newest.as_ref().is_none_or(|(latest, latest_path)| {
                modified > *latest || (modified == *latest && path < *latest_path)
            })
        {
            newest = Some((modified, path.clone()));
        }
        managed.push((path, modified));
    }
    // If every timestamp failed, retain one deterministic file rather than
    // risking the pasteboard's only target.
    if newest.is_none()
        && let Some((path, _)) = managed.iter().min_by(|a, b| a.0.cmp(&b.0))
    {
        newest = Some((std::time::UNIX_EPOCH, path.clone()));
    }
    for (path, modified) in managed {
        if newest.as_ref().is_some_and(|(_, latest)| latest == &path) {
            continue;
        }
        let expired = modified
            .is_some_and(|modified| now.duration_since(modified).is_ok_and(|age| age > MAX_AGE));
        if expired && let Err(error) = std::fs::remove_file(&path) {
            log::warn!(
                "failed to remove stale clipboard image {}: {error}",
                path.display()
            );
        }
    }
}

/// What actually ended up on the clipboard, so callers can describe it honestly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileCopy {
    /// A real file reference (`fileURL` / `CF_HDROP`): paste inserts the file.
    File,
    /// Only the path as text, because the native file reference failed.
    PathText,
}

/// Put a file on the clipboard so Finder / Explorer / chat apps paste the file
/// itself. Both platform backends ignore `ClipboardEntry::ExternalPaths` on
/// write, so the pasteboard (`fileURL`) / clipboard (`CF_HDROP`) is filled
/// directly. Returns `PathText` when only the path text could be written.
pub(crate) fn copy_file_reference(
    path: &Path,
    expected: Option<i64>,
    cx: &App,
) -> anyhow::Result<FileCopy> {
    #[cfg(not(windows))]
    ensure_current(expected)?;
    #[cfg(target_os = "macos")]
    let native = copy_file_reference_macos(path);
    #[cfg(windows)]
    {
        let _ = cx;
        win::copy_file_reference(path, expected)
    }
    // Unsupported targets are rejected by `main.rs`, but keep the function total
    // so adding a platform cannot turn into a missing-return type error.
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let native: anyhow::Result<()> = Err(anyhow::anyhow!(
        "no native file-reference clipboard backend"
    ));

    #[cfg(not(windows))]
    match native {
        Ok(()) => Ok(FileCopy::File),
        Err(err) => {
            log::warn!("clipboard file reference failed, copying the path as text: {err:#}");
            cx.write_to_clipboard(ClipboardItem::new_string(path.display().to_string()));
            Ok(FileCopy::PathText)
        }
    }
}

#[cfg(target_os = "macos")]
fn copy_file_reference_macos(path: &Path) -> anyhow::Result<()> {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::{NSArray, NSString, NSURL};

    // Spawning `osascript` for this took ~230 ms per copy and ran on the main
    // thread, which delayed every MP4 completion. The pasteboard API is a
    // sub-millisecond call and needs no extra dependency.
    let class = AnyClass::get(c"NSPasteboard")
        .ok_or_else(|| anyhow::anyhow!("NSPasteboard unavailable"))?;
    let pasteboard: *mut AnyObject = unsafe { msg_send![class, generalPasteboard] };
    anyhow::ensure!(!pasteboard.is_null(), "no general pasteboard");
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let objects = NSArray::from_retained_slice(&[url]);
    unsafe {
        let _: isize = msg_send![pasteboard, clearContents];
        let written: Bool = msg_send![pasteboard, writeObjects: &*objects];
        anyhow::ensure!(
            written == Bool::YES,
            "NSPasteboard refused {}",
            path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::FileTimes;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn test_now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    fn test_dir() -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "screencoat-clipboard-test-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn file_with_age(dir: &Path, name: &str, age: Duration) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, b"png").unwrap();
        let modified = test_now() - age;
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(modified))
            .unwrap();
        path
    }

    #[cfg(windows)]
    #[test]
    fn apng_keeps_the_original_stream_without_a_static_bitmap() {
        let dir = test_dir();
        let path = dir.join("animation.png");
        let bytes = b"animation stream";
        std::fs::write(&path, bytes).unwrap();
        let ClipboardImage::Png { png, dib } =
            read_image_file(&path, screencoat_store::EntryKind::Apng).unwrap()
        else {
            panic!("expected PNG");
        };
        assert_eq!(png.as_slice(), bytes);
        assert!(dib.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn startup_keeps_newest_clipboard_file_and_recent_other_instance_files() {
        let dir = test_dir();
        let expired = file_with_age(
            &dir,
            "screencoat-copy-1-1-0.png",
            Duration::from_secs(30 * 86400),
        );
        let newest = file_with_age(&dir, "screencoat-copy-2-2-0.png", Duration::from_secs(60));
        let other_instance =
            file_with_age(&dir, "screencoat-copy-99-3-0.png", Duration::from_secs(120));
        let unmanaged = file_with_age(&dir, "other.png", Duration::from_secs(30 * 86400));

        cleanup_clipboard_files_at(&dir, test_now());

        assert!(!expired.exists());
        assert!(
            newest.exists(),
            "the newest file may back a persistent fileURL"
        );
        assert!(
            other_instance.exists(),
            "recent files may belong to another instance"
        );
        assert!(unmanaged.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn age_cleanup_keeps_the_newest_file_even_when_it_is_expired() {
        let dir = test_dir();
        let expired = file_with_age(
            &dir,
            "screencoat-copy-1.png",
            Duration::from_secs(30 * 86400),
        );
        let newest = file_with_age(
            &dir,
            "screencoat-copy-2.png",
            Duration::from_secs(10 * 86400),
        );

        cleanup_clipboard_files_at(&dir, test_now());

        assert!(!expired.exists());
        assert!(newest.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn startup_does_not_remove_recent_files_on_a_timestamp_tie() {
        let dir = test_dir();
        let first = file_with_age(&dir, "screencoat-copy-b.png", Duration::ZERO);
        let second = file_with_age(&dir, "screencoat-copy-a.png", Duration::ZERO);
        let times = FileTimes::new().set_modified(test_now() - Duration::from_secs(60));
        for path in [&first, &second] {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(times)
                .unwrap();
        }

        cleanup_clipboard_files_at(&dir, test_now());

        assert!(
            first.exists() && second.exists(),
            "recent files are not expired"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
