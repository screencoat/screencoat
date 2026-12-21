//! Eager Win32 clipboard formats. Prepare buffers before clearing the clipboard.
use anyhow::{Context as _, Result, ensure};
use std::{io, os::windows::ffi::OsStrExt, path::Path, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HGLOBAL},
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
            SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT},
    },
    UI::{
        Shell::DROPFILES,
        WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE},
    },
};

/// Opaque screenshots use padded BGR24. Transparent images need a V5 alpha mask.
/// PNG remains the lossless representation, including alpha and HDR.
pub(super) fn dib(image: &image::RgbaImage) -> Result<Vec<u8>> {
    let (width, height) = image.dimensions();
    ensure!(width > 0 && height > 0, "empty screenshot");
    let alpha = image
        .as_raw()
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[3] != 255);
    let header = if alpha { 124usize } else { 40 };
    let stride = (width as usize * if alpha { 4 } else { 3 }).next_multiple_of(4);
    let len = stride
        .checked_mul(height as usize)
        .context("bitmap overflow")?;
    let size = u32::try_from(len)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(header + len)?;
    bytes.resize(header + len, 0);
    bytes[..4].copy_from_slice(&(header as u32).to_le_bytes());
    bytes[4..8].copy_from_slice(&i32::try_from(width)?.to_le_bytes());
    bytes[8..12].copy_from_slice(&i32::try_from(height)?.to_le_bytes());
    bytes[12..14].copy_from_slice(&1u16.to_le_bytes());
    bytes[14..16].copy_from_slice(&(if alpha { 32u16 } else { 24 }).to_le_bytes());
    bytes[20..24].copy_from_slice(&size.to_le_bytes());
    if alpha {
        bytes[16..20].copy_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
        for (field, value) in bytes[40..60].as_chunks_mut::<4>().0.iter_mut().zip(
            [
                0x00ff0000u32,
                0x0000ff00,
                0x000000ff,
                0xff000000,
                0x73524742,
            ], // RGBA, LCS_sRGB
        ) {
            field.copy_from_slice(&value.to_le_bytes());
        }
        bytes[108..112].copy_from_slice(&4u32.to_le_bytes()); // LCS_GM_IMAGES
    }
    for (row, dest) in image
        .as_raw()
        .rchunks_exact(width as usize * 4)
        .zip(bytes[header..].chunks_exact_mut(stride))
    {
        if alpha {
            for (p, out) in row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dest.as_chunks_mut::<4>().0.iter_mut())
            {
                *out = [p[2], p[1], p[0], p[3]];
            }
            continue;
        }
        for (pixel, bgr) in row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dest.as_chunks_mut::<3>().0.iter_mut())
        {
            bgr.copy_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
    }
    Ok(bytes)
}

pub(super) fn history_dib(bytes: &[u8]) -> Result<Vec<u8>> {
    // Tall history entries may normally be read in strips. Bound the extra decode.
    let reader = image::ImageReader::with_format(io::Cursor::new(bytes), image::ImageFormat::Png);
    let (w, h) = reader.into_dimensions()?;
    ensure!(
        u64::from(w) * u64::from(h) <= 32 * 1024 * 1024,
        "history bitmap exceeds preview budget"
    );
    let image = match screencoat_capture::decode_hdr_png_preview(bytes)? {
        Some(image) => image,
        None => image::load_from_memory_with_format(bytes, image::ImageFormat::Png)?.into_rgba8(),
    };
    dib(&image)
}

struct Block(HGLOBAL);
impl Drop for Block {
    fn drop(&mut self) {
        // Only unpublished blocks remain owned by us.
        unsafe {
            GlobalFree(self.0);
        }
    }
}
impl Block {
    fn new(bytes: &[u8]) -> Result<Self> {
        // SAFETY: the movable allocation is locked only while filling its exact length.
        unsafe {
            let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if handle.is_null() {
                return Err(io::Error::last_os_error()).context("GlobalAlloc");
            }
            let block = Self(handle);
            let dest = GlobalLock(handle);
            if dest.is_null() {
                return Err(io::Error::last_os_error()).context("GlobalLock");
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dest.cast(), bytes.len());
            GlobalUnlock(handle);
            Ok(block)
        }
    }

    fn publish(self, format: u32) -> Result<()> {
        // SAFETY: caller holds the open clipboard. Ownership transfers only on success.
        if unsafe { SetClipboardData(format, self.0) }.is_null() {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("SetClipboardData({format})"));
        }
        std::mem::forget(self);
        Ok(())
    }
}

struct Owner(windows_sys::Win32::Foundation::HWND);
impl Drop for Owner {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

struct ClipboardLock;
impl Drop for ClipboardLock {
    fn drop(&mut self) {
        if unsafe { CloseClipboard() } == 0 {
            log::warn!("CloseClipboard failed: {}", io::Error::last_os_error());
        }
    }
}

fn with_clipboard<T>(expected: Option<i64>, write: impl FnOnce() -> Result<T>) -> Result<T> {
    // EmptyClipboard requires an owner for subsequent writes. The overlay may
    // already be closed, so use a message-only window on this thread.
    unsafe {
        let owner = CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            null_mut(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            null_mut(),
            null_mut(),
        );
        if owner.is_null() {
            return Err(io::Error::last_os_error()).context("clipboard owner");
        }
        let owner = Owner(owner);
        let mut retries = 4;
        loop {
            if OpenClipboard(owner.0) != 0 {
                let _lock = ClipboardLock;
                // Allocation and OpenClipboard retries may have taken time.
                super::ensure_current(expected)?;
                let result = if EmptyClipboard() == 0 {
                    Err(io::Error::last_os_error()).context("EmptyClipboard")
                } else {
                    write()
                };
                break result;
            }
            if retries == 0 {
                break Err(io::Error::last_os_error()).context("OpenClipboard");
            }
            retries -= 1;
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

pub(super) fn write_screenshot(
    png: &[u8],
    bitmap: Option<&[u8]>,
    expected: Option<i64>,
) -> Result<()> {
    let format = unsafe { RegisterClipboardFormatW(windows_sys::w!("PNG")) };
    let (id, name) = if bitmap.is_some_and(|b| b.starts_with(&124u32.to_le_bytes())) {
        (CF_DIBV5, "CF_DIBV5")
    } else {
        (CF_DIB, "CF_DIB")
    };
    write_image(format, png, "PNG", id.into(), bitmap, name, expected)
}

pub(super) fn write_gif(gif: &[u8], preview: Option<&[u8]>, expected: Option<i64>) -> Result<()> {
    let format = unsafe { RegisterClipboardFormatW(windows_sys::w!("GIF")) };
    let png = unsafe { RegisterClipboardFormatW(windows_sys::w!("PNG")) };
    write_image(format, gif, "GIF", png, preview, "PNG", expected)
}

fn write_image(
    format: u32,
    bytes: &[u8],
    name: &str,
    fallback_format: u32,
    fallback_bytes: Option<&[u8]>,
    fallback_name: &str,
    expected: Option<i64>,
) -> Result<()> {
    ensure!(format != 0, "cannot register {name} clipboard format");
    let original = Block::new(bytes)?;
    let fallback = fallback_bytes.and_then(|bytes| {
        if fallback_format == 0 {
            log::warn!("clipboard: failed to register {fallback_name}");
            return None;
        }
        Block::new(bytes)
            .map_err(|e| log::warn!("clipboard: {fallback_name} allocation failed: {e:#}"))
            .ok()
    });
    with_clipboard(expected, || {
        original.publish(format)?;
        if let Some(block) = fallback {
            match block.publish(fallback_format) {
                Ok(()) => log::info!("clipboard: {name} and {fallback_name} published"),
                Err(err) => log::warn!("clipboard: {name} only, {fallback_name} failed: {err:#}"),
            }
        } else {
            log::info!("clipboard: {name} published");
        }
        Ok(())
    })
}

pub(super) fn copy_file_reference(path: &Path, expected: Option<i64>) -> Result<super::FileCopy> {
    let header = size_of::<DROPFILES>();
    let mut bytes = vec![0; header];
    bytes[..4].copy_from_slice(&(header as u32).to_le_bytes());
    let wide = std::mem::offset_of!(DROPFILES, fWide);
    bytes[wide..wide + 4].copy_from_slice(&1i32.to_le_bytes());
    bytes.extend(
        path.as_os_str()
            .encode_wide()
            .chain([0, 0])
            .flat_map(u16::to_le_bytes),
    );
    let file = Block::new(&bytes);
    let fallback = text_block(path.as_os_str());
    if file.is_err() && fallback.is_err() {
        anyhow::bail!("cannot allocate file or path clipboard data");
    }
    // A failed CF_HDROP must not open a second clipboard transaction.
    with_clipboard(expected, || {
        match file.and_then(|block| block.publish(CF_HDROP.into())) {
            Ok(()) => Ok(super::FileCopy::File),
            Err(err) => {
                log::warn!("clipboard file reference failed, copying path: {err:#}");
                fallback?.publish(CF_UNICODETEXT.into())?;
                Ok(super::FileCopy::PathText)
            }
        }
    })
}

fn text_block(text: &std::ffi::OsStr) -> Result<Block> {
    let bytes: Vec<_> = text
        .encode_wide()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    Block::new(&bytes)
}

pub(super) fn copy_text(text: &std::ffi::OsStr, expected: Option<i64>) -> Result<()> {
    let block = text_block(text)?;
    with_clipboard(expected, || block.publish(CF_UNICODETEXT.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dib_preserves_orientation_channels_and_padding() {
        let pixels = image::RgbaImage::from_raw(1, 2, vec![1, 2, 3, 255, 4, 5, 6, 255]).unwrap();
        let data = dib(&pixels).unwrap();
        assert_eq!(&data[12..16], &[1, 0, 24, 0]);
        assert_eq!(&data[40..], &[6, 5, 4, 0, 3, 2, 1, 0]);
    }

    #[test]
    fn transparent_bitmap_has_explicit_alpha_and_bottom_up_bgra() {
        let pixels = image::RgbaImage::from_raw(1, 2, vec![1, 2, 3, 128, 4, 5, 6, 0]).unwrap();
        let data = dib(&pixels).unwrap();
        assert_eq!(&data[..4], &124u32.to_le_bytes());
        assert_eq!(&data[52..56], &0xff000000u32.to_le_bytes());
        assert_eq!(&data[124..], &[6, 5, 4, 0, 3, 2, 1, 128]);
    }

    #[test]
    fn history_bitmap_matches_capture_for_all_row_alignments() {
        for width in 1..=4 {
            let pixels = image::RgbaImage::from_fn(width, 3, |x, y| {
                image::Rgba([x as u8, y as u8, 77, 255])
            });
            let png = screencoat_capture::encode_png(&pixels).unwrap();
            let data = history_dib(&png).unwrap();
            assert_eq!(data, dib(&pixels).unwrap());
            assert_eq!(
                data.len(),
                40 + (width as usize * 3).next_multiple_of(4) * 3
            );
        }
    }

    #[test]
    #[ignore = "writes the Windows clipboard, run in an isolated window station"]
    fn native_screenshot_round_trip() {
        use windows_sys::Win32::System::{
            DataExchange::{GetClipboardData, IsClipboardFormatAvailable},
            Ole::CF_BITMAP,
        };
        let pixels = image::RgbaImage::from_pixel(5, 3, image::Rgba([1, 2, 3, 255]));
        let png = screencoat_capture::encode_png(&pixels).unwrap();
        let data = history_dib(&png).unwrap();
        write_screenshot(&png, Some(&data), None).unwrap();
        // Reopen after the temporary owner window has gone away.
        unsafe {
            assert_ne!(OpenClipboard(null_mut()), 0);
            assert_ne!(IsClipboardFormatAvailable(CF_BITMAP.into()), 0);
            assert!(!GetClipboardData(CF_BITMAP.into()).is_null());
            let format = RegisterClipboardFormatW(windows_sys::w!("PNG"));
            for (id, expected) in [(format, &png), (CF_DIB.into(), &data)] {
                let handle = GetClipboardData(id);
                assert!(!handle.is_null());
                assert!(windows_sys::Win32::System::Memory::GlobalSize(handle) >= expected.len());
                let ptr = GlobalLock(handle);
                assert!(!ptr.is_null());
                assert_eq!(
                    std::slice::from_raw_parts(ptr.cast::<u8>(), expected.len()),
                    expected
                );
                GlobalUnlock(handle);
            }
            assert_ne!(CloseClipboard(), 0);
        }
    }
}
