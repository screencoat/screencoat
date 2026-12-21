//! Preserve original HDR bytes for pins and stream SDR history files to disk.
use anyhow::Result;
use screencoat_capture::{DiskImage, ImageSource, RgbaImage};
use std::{path::Path, sync::Arc};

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
        if hdr_hint || screencoat_capture::is_hdr_png(path)? {
            let png = std::fs::read(path)?;
            if let Some(preview) = screencoat_capture::decode_hdr_png_preview(&png)? {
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
