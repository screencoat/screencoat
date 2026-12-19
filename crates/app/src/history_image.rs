//! Preserve original HDR bytes for pins and stream SDR history files to disk.
use anyhow::{Context as _, Result, bail};
use snapit_capture::{DiskImage, ImageSource, RgbaImage};
use std::{
    fs::File,
    io::{Read as _, Seek as _, SeekFrom},
    path::Path,
    sync::Arc,
};

pub(crate) enum HistoryImage {
    Hdr {
        png: Vec<u8>,
        preview: Arc<RgbaImage>,
    },
    Sdr(Arc<DiskImage>),
}

impl HistoryImage {
    pub(crate) fn load(path: &Path, hdr_hint: bool) -> Result<Self> {
        // Older history entries can lack the HDR flag. Verify metadata before
        // allocating an entire file, even for an explicitly false flag.
        if hdr_hint || png_has_hdr_cicp(path)? {
            let png = std::fs::read(path)?;
            if let Some(preview) = snapit_capture::decode_hdr_png_preview(&png)? {
                log::info!(
                    "history: HDR PNG -> SDR preview {}x{}",
                    preview.width(),
                    preview.height()
                );
                return Ok(Self::Hdr {
                    png,
                    preview: Arc::new(preview),
                });
            }
        }
        let disk = DiskImage::from_png(path)?;
        log::info!(
            "history: SDR PNG -> disk image {}x{}",
            disk.width(),
            disk.height()
        );
        Ok(Self::Sdr(Arc::new(disk)))
    }
    pub(crate) fn source(&self) -> ImageSource {
        match self {
            Self::Hdr { preview, .. } => ImageSource::Memory(preview.clone()),
            Self::Sdr(disk) => ImageSource::Disk(disk.clone()),
        }
    }
}

/// Inspect only PNG metadata so ordinary history files never need to be read
/// into memory merely to discover whether they use SnapIt's HDR cICP profile.
fn png_has_hdr_cicp(path: &Path) -> Result<bool> {
    let mut file = File::open(path)?;
    let mut signature = [0u8; 8];
    file.read_exact(&mut signature)?;
    if signature != [137, 80, 78, 71, 13, 10, 26, 10] {
        bail!("invalid PNG signature");
    }
    loop {
        let mut header = [0u8; 8];
        file.read_exact(&mut header)
            .context("PNG ended before its chunk header")?;
        let len = u32::from_be_bytes(header[..4].try_into().expect("four bytes"));
        let kind = &header[4..];
        if kind == b"cICP" {
            if len != 4 {
                return Ok(false);
            }
            let mut cicp = [0u8; 4];
            file.read_exact(&mut cicp)?;
            let mut crc = [0u8; 4];
            file.read_exact(&mut crc)?;
            return Ok(cicp == [9, 16, 0, 1]);
        }
        if kind == b"IDAT" || kind == b"IEND" {
            return Ok(false);
        }
        file.seek(SeekFrom::Current(i64::from(len) + 4))?;
    }
}
