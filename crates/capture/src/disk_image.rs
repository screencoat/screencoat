use std::{
    fs::{File, OpenOptions},
    io::{BufReader, BufWriter, Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result, ensure};
use image::RgbaImage;

const MAX_READ_BYTES: usize = 64 * 1024 * 1024;
const IO_CHUNK_BYTES: usize = 8 * 1024 * 1024;
static NEXT_DISK_IMAGE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub struct DiskImage {
    path: std::sync::Arc<PathBuf>,
    width: u32,
    height: u32,
}

impl DiskImage {
    pub fn create(width: u32, height: u32) -> Result<Self> {
        ensure!(width > 0 && height > 0, "disk image is empty");
        let row_bytes = width
            .checked_mul(4)
            .context("disk image row is too large")? as usize;
        let total_bytes = row_bytes
            .checked_mul(height as usize)
            .context("disk image is too large")?;
        let seq = NEXT_DISK_IMAGE.fetch_add(1, Ordering::Relaxed);
        let nonce = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "snapit-long-{}-{nonce}-{seq}.rgba",
            std::process::id()
        ));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("failed to create {}", path.display()))?;
        Self::from_created_file(path, width, height, total_bytes as u64, file)
    }

    fn from_created_file(
        path: PathBuf,
        width: u32,
        height: u32,
        total_bytes: u64,
        file: File,
    ) -> Result<Self> {
        let disk = Self {
            path: std::sync::Arc::new(path),
            width,
            height,
        };
        if let Err(err) = file.set_len(total_bytes) {
            // Close the handle before DiskImage's Drop removes the path on
            // Windows, where an open file can otherwise block deletion.
            drop(file);
            return Err(err).with_context(|| format!("failed to size {}", disk.path.display()));
        }
        Ok(disk)
    }

    pub fn from_image(image: &RgbaImage) -> Result<Self> {
        let disk = Self::create(image.width(), image.height())?;
        let mut file = OpenOptions::new()
            .write(true)
            .open(disk.path.as_path())
            .with_context(|| format!("failed to open {}", disk.path.display()))?;
        let rows_per_chunk = disk.rows_for_bytes(IO_CHUNK_BYTES);
        let row_bytes = image.width() as usize * 4;
        for y in (0..image.height()).step_by(rows_per_chunk as usize) {
            let rows = rows_per_chunk.min(image.height() - y);
            let start = y as usize * row_bytes;
            let end = start + rows as usize * row_bytes;
            file.write_all(&image.as_raw()[start..end])
                .context("failed to write disk image")?;
        }
        Ok(disk)
    }

    pub fn from_png(path: &Path) -> Result<Self> {
        let file =
            File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
        let mut decoder = png::Decoder::new(BufReader::new(file));
        decoder.set_transformations(png::Transformations::ALPHA | png::Transformations::STRIP_16);
        let mut reader = decoder
            .read_info()
            .with_context(|| format!("failed to read PNG header {}", path.display()))?;
        let info = reader.info().clone();
        let (width, height) = (info.width, info.height);
        ensure!(width > 0 && height > 0, "PNG image is empty");
        let (color_type, depth) = reader.output_color_type();
        ensure!(depth == png::BitDepth::Eight, "PNG did not decode to 8-bit");
        ensure!(
            matches!(
                color_type,
                png::ColorType::Rgba
                    | png::ColorType::Rgb
                    | png::ColorType::Grayscale
                    | png::ColorType::GrayscaleAlpha
            ),
            "unsupported PNG output format"
        );
        let disk = Self::create(info.width, info.height)?;
        let raw_output = OpenOptions::new()
            .write(true)
            .open(disk.path.as_path())
            .with_context(|| format!("failed to open {}", disk.path.display()))?;
        let mut output = BufWriter::with_capacity(IO_CHUNK_BYTES, raw_output);
        let mut rgba_row = vec![0u8; info.width as usize * 4];
        for _ in 0..info.height {
            let row = reader
                .next_row()
                .context("failed to decode PNG row")?
                .context("PNG ended before its declared height")?;
            match color_type {
                png::ColorType::Rgba => output
                    .write_all(row.data())
                    .context("failed to write decoded PNG row")?,
                png::ColorType::Rgb => {
                    for (pixel, src) in rgba_row
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(row.data().as_chunks::<3>().0)
                    {
                        pixel.copy_from_slice(&[src[0], src[1], src[2], 255]);
                    }
                    output
                        .write_all(&rgba_row)
                        .context("failed to write decoded PNG row")?;
                }
                png::ColorType::Grayscale => {
                    for (pixel, src) in rgba_row.as_chunks_mut::<4>().0.iter_mut().zip(row.data()) {
                        pixel.copy_from_slice(&[*src, *src, *src, 255]);
                    }
                    output
                        .write_all(&rgba_row)
                        .context("failed to write decoded PNG row")?;
                }
                png::ColorType::GrayscaleAlpha => {
                    for (pixel, src) in rgba_row
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(row.data().as_chunks::<2>().0)
                    {
                        pixel.copy_from_slice(&[src[0], src[0], src[0], src[1]]);
                    }
                    output
                        .write_all(&rgba_row)
                        .context("failed to write decoded PNG row")?;
                }
                png::ColorType::Indexed => unreachable!(),
            }
        }
        output
            .flush()
            .context("failed to flush decoded PNG buffer")?;
        Ok(disk)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn read_rows(&self, start: u32, rows: u32) -> Result<RgbaImage> {
        ensure!(rows > 0, "disk image read is empty");
        ensure!(
            start
                .checked_add(rows)
                .is_some_and(|end| end <= self.height),
            "disk image read is out of bounds"
        );
        let row_bytes = self.width as usize * 4;
        let len = row_bytes
            .checked_mul(rows as usize)
            .context("disk image read is too large")?;
        ensure!(
            len <= MAX_READ_BYTES,
            "disk image read is {:.2} MiB, exceeding the {:.0} MiB limit",
            len as f64 / (1024.0 * 1024.0),
            MAX_READ_BYTES as f64 / (1024.0 * 1024.0)
        );
        let mut bytes = vec![0u8; len];
        let mut file = File::open(self.path.as_path())
            .with_context(|| format!("failed to open {}", self.path.display()))?;
        file.seek(SeekFrom::Start(u64::from(start) * row_bytes as u64))
            .context("failed to seek disk image")?;
        file.read_exact(&mut bytes)
            .context("failed to read disk image")?;
        RgbaImage::from_raw(self.width, rows, bytes).context("disk image buffer size mismatch")
    }

    pub fn write_rows_at(&self, start: u32, image: &RgbaImage) -> Result<()> {
        ensure!(image.width() == self.width, "disk image width mismatch");
        self.write_raw_rows_at(start, image.height(), image.as_raw())
    }

    pub fn write_raw_rows_at(&self, start: u32, rows: u32, raw: &[u8]) -> Result<()> {
        ensure!(rows > 0, "disk image write is empty");
        ensure!(
            start
                .checked_add(rows)
                .is_some_and(|end| end <= self.height),
            "disk image write is out of bounds"
        );
        let expected_len = (self.width as usize)
            .checked_mul(4)
            .and_then(|row_bytes| row_bytes.checked_mul(rows as usize))
            .context("disk image write is too large")?;
        ensure!(
            raw.len() == expected_len,
            "disk image write byte length mismatch"
        );
        let mut file = OpenOptions::new()
            .write(true)
            .open(self.path.as_path())
            .with_context(|| format!("failed to open {}", self.path.display()))?;
        file.seek(SeekFrom::Start(
            u64::from(start) * u64::from(self.width) * 4,
        ))
        .context("failed to seek disk image")?;
        file.write_all(raw).context("failed to write disk image")?;
        Ok(())
    }

    pub fn crop_vertical(&self, top: u32, bottom: u32) -> Result<Self> {
        ensure!(
            top < bottom && bottom <= self.height,
            "disk image crop is invalid"
        );
        let cropped = Self::create(self.width, bottom - top)?;
        let rows_per_chunk = self.rows_for_bytes(IO_CHUNK_BYTES);
        let mut source_y = top;
        while source_y < bottom {
            let rows = rows_per_chunk.min(bottom - source_y);
            let image = self.read_rows(source_y, rows)?;
            cropped.write_rows_at(source_y - top, &image)?;
            source_y += rows;
        }
        Ok(cropped)
    }

    pub fn crop(&self, left: u32, top: u32, right: u32, bottom: u32) -> Result<Self> {
        ensure!(
            left < right && right <= self.width && top < bottom && bottom <= self.height,
            "disk image crop is invalid"
        );
        if left == 0 && right == self.width {
            return self.crop_vertical(top, bottom);
        }
        let crop_w = right - left;
        let crop_h = bottom - top;
        let cropped = Self::create(crop_w, crop_h)?;
        let rows_per_chunk = self.rows_for_bytes(IO_CHUNK_BYTES);
        let src_stride = self.width as usize * 4;
        let dst_stride = crop_w as usize * 4;
        let x_start = left as usize * 4;
        let x_end = x_start + dst_stride;
        let mut out_buf = Vec::with_capacity(rows_per_chunk as usize * dst_stride);
        let mut source_y = top;
        while source_y < bottom {
            let rows = rows_per_chunk.min(bottom - source_y);
            let chunk = self.read_rows(source_y, rows)?;
            let raw = chunk.as_raw();
            out_buf.clear();
            for row in 0..rows as usize {
                let off = row * src_stride;
                out_buf.extend_from_slice(&raw[off + x_start..off + x_end]);
            }
            cropped.write_raw_rows_at(source_y - top, rows, &out_buf)?;
            source_y += rows;
        }
        Ok(cropped)
    }

    #[expect(
        clippy::excessive_nesting,
        reason = "lint baseline: the per-pixel box sum nests in the row loops; move it into a function"
    )]
    pub fn thumbnail(&self, max_width: u32, max_height: u32) -> Result<RgbaImage> {
        ensure!(
            max_width > 0 && max_height > 0,
            "thumbnail bounds are empty"
        );
        let scale = (f64::from(max_width) / f64::from(self.width))
            .min(f64::from(max_height) / f64::from(self.height))
            .min(1.0);
        let width = ((f64::from(self.width) * scale).round() as u32).max(1);
        let height = ((f64::from(self.height) * scale).round() as u32).max(1);
        let mut output = vec![0u8; width as usize * height as usize * 4];
        let mut sums = vec![[0u64; 4]; width as usize];
        let row_bytes = self.width as usize * 4;
        let mut row = vec![0u8; row_bytes];
        let x_ranges: Vec<(usize, usize)> = (0..width)
            .map(|x| {
                let x0 = (u64::from(x) * u64::from(self.width) / u64::from(width)) as usize;
                let x1 = (((u64::from(x) + 1) * u64::from(self.width) / u64::from(width)) as usize)
                    .max(x0 + 1)
                    .min(self.width as usize);
                (x0, x1)
            })
            .collect();
        let file = File::open(self.path.as_path())
            .with_context(|| format!("failed to open {}", self.path.display()))?;
        let mut reader = BufReader::with_capacity(IO_CHUNK_BYTES, file);
        let mut next_row = 0u32;
        for dy in 0..height {
            sums.fill([0; 4]);
            let source_y0 = (u64::from(dy) * u64::from(self.height) / u64::from(height)) as u32;
            let source_y1 = (((u64::from(dy) + 1) * u64::from(self.height) / u64::from(height))
                as u32)
                .max(source_y0 + 1)
                .min(self.height);
            if source_y0 != next_row {
                reader
                    .seek(SeekFrom::Start(u64::from(source_y0) * row_bytes as u64))
                    .context("failed to seek disk image")?;
                next_row = source_y0;
            }
            for _source_y in source_y0..source_y1 {
                reader
                    .read_exact(&mut row)
                    .context("failed to read disk image")?;
                next_row += 1;
                for (sum, &(source_x0, source_x1)) in sums.iter_mut().zip(&x_ranges) {
                    for source_x in source_x0..source_x1 {
                        let src = source_x * 4;
                        for channel in 0..4 {
                            sum[channel] += u64::from(row[src + channel]);
                        }
                    }
                }
            }
            let row_count = u64::from(source_y1 - source_y0);
            for (x, (&sum, &(source_x0, source_x1))) in sums.iter().zip(&x_ranges).enumerate() {
                let count = (source_x1 - source_x0) as u64 * row_count;
                let dst = (dy as usize * width as usize + x) * 4;
                for channel in 0..4 {
                    output[dst + channel] = (sum[channel] / count) as u8;
                }
            }
        }
        RgbaImage::from_raw(width, height, output).context("thumbnail buffer size mismatch")
    }

    pub fn encode_png(&self, path: &Path) -> Result<()> {
        crate::atomic_write(path, |writer| {
            let mut encoder = png::Encoder::new(writer, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder
                .write_header()
                .context("failed to write PNG header")?;
            let mut stream = writer
                .stream_writer_with_size(IO_CHUNK_BYTES)
                .context("failed to create PNG stream")?;
            let mut file = File::open(self.path.as_path())
                .with_context(|| format!("failed to open {}", self.path.display()))?;
            let rows_per_chunk = self.rows_for_bytes(IO_CHUNK_BYTES);
            let row_bytes = self.width as usize * 4;
            let mut buffer = vec![0u8; rows_per_chunk as usize * row_bytes];
            let mut y = 0;
            while y < self.height {
                let rows = rows_per_chunk.min(self.height - y);
                let len = rows as usize * row_bytes;
                file.read_exact(&mut buffer[..len])
                    .context("failed to read disk image")?;
                stream
                    .write_all(&buffer[..len])
                    .context("failed to write PNG pixels")?;
                y += rows;
            }
            stream.finish().context("failed to finish PNG stream")?;
            writer.finish().context("failed to finish PNG")?;
            Ok(())
        })
        .with_context(|| format!("failed to save {}", path.display()))
    }

    fn rows_for_bytes(&self, budget: usize) -> u32 {
        ((budget / (self.width as usize * 4)).max(1) as u32).min(self.height)
    }
}

impl Drop for DiskImage {
    fn drop(&mut self) {
        if std::sync::Arc::strong_count(&self.path) != 1 {
            return;
        }
        if let Err(error) = std::fs::remove_file(self.path.as_path())
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!(
                "failed to remove disk image {}: {error}",
                self.path.display()
            );
        }
    }
}

pub fn cleanup_stale_disk_images() {
    cleanup_stale_in(&std::env::temp_dir(), Duration::from_hours(24));
}

#[expect(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "matches only the lowercase names that DiskImage itself writes"
)]
fn cleanup_stale_in(dir: &Path, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("snapit-long-") && name.ends_with(".rgba"))
            || !entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            continue;
        }
        let expired = entry
            .metadata()
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > max_age);
        if expired
            && let Err(error) = std::fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!(
                "failed to remove stale disk image {}: {error}",
                path.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> RgbaImage {
        RgbaImage::from_fn(4, 6, |x, y| {
            if (x + y) % 2 == 0 {
                image::Rgba([x as u8 * 10, y as u8 * 20, 30, 255])
            } else {
                image::Rgba([200, 100, 50, 128])
            }
        })
    }

    #[test]
    fn disk_image_round_trips_rows_and_crops() {
        let source = sample();
        let disk = DiskImage::from_image(&source).unwrap();
        assert_eq!(disk.dimensions(), (4, 6));
        assert_eq!(
            disk.read_rows(1, 3).unwrap(),
            image::imageops::crop_imm(&source, 0, 1, 4, 3).to_image()
        );
        let cropped = disk.crop_vertical(2, 5).unwrap();
        assert_eq!(cropped.dimensions(), (4, 3));
        assert_eq!(
            cropped.read_rows(0, 3).unwrap(),
            image::imageops::crop_imm(&source, 0, 2, 4, 3).to_image()
        );
    }

    #[test]
    fn disk_image_crops_2d_subregion() {
        let source = RgbaImage::from_fn(8, 6, |x, y| {
            image::Rgba([x as u8 * 25, y as u8 * 35, (x + y) as u8 * 10, 255])
        });
        let disk = DiskImage::from_image(&source).unwrap();
        let cropped = disk.crop(2, 1, 7, 5).unwrap();
        assert_eq!(cropped.dimensions(), (5, 4));
        assert_eq!(
            cropped.read_rows(0, 4).unwrap(),
            image::imageops::crop_imm(&source, 2, 1, 5, 4).to_image()
        );
        assert!(disk.crop(4, 1, 4, 5).is_err());
        assert!(disk.crop(1, 1, 9, 5).is_err());
    }

    #[test]
    fn disk_image_png_round_trips_and_replaces_an_existing_file() {
        let source = sample();
        let disk = DiskImage::from_image(&source).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.png");
        std::fs::write(&path, b"old file").unwrap();
        disk.encode_png(&path).unwrap();
        let decoded = image::open(&path).unwrap().to_rgba8();
        let streamed = DiskImage::from_png(&path).unwrap();
        assert_eq!(streamed.read_rows(0, source.height()).unwrap(), source);
        assert_eq!(decoded, source);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn disk_image_streams_png_across_multiple_chunks() {
        let source = RgbaImage::from_fn(512, 4097, |x, y| {
            image::Rgba([x as u8, y as u8, (x ^ y) as u8, 255])
        });
        let disk = DiskImage::from_image(&source).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long.png");
        disk.encode_png(&path).unwrap();
        let decoded = image::open(&path).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (512, 4097));
        assert_eq!(decoded, source);
    }

    #[test]
    fn disk_image_streams_png_beyond_the_former_scroll_height_limit() {
        let source = RgbaImage::from_fn(64, 30_047, |x, y| {
            image::Rgba([x as u8, y as u8, (x ^ y) as u8, 255])
        });
        let disk = DiskImage::from_image(&source).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unbounded-scroll.png");

        disk.encode_png(&path).unwrap();

        let streamed = DiskImage::from_png(&path).unwrap();
        assert_eq!(streamed.dimensions(), (64, 30_047));
        assert_eq!(streamed.read_rows(0, 30_047).unwrap(), source);
    }

    #[test]
    fn disk_image_rejects_oversized_reads_before_allocating() {
        let disk = DiskImage::create(4096, 5000).unwrap();
        let error = disk.read_rows(0, 5000).unwrap_err();
        assert!(error.to_string().contains("64 MiB"));
    }

    #[test]
    fn disk_image_thumbnail_fits_inside_its_bounds() {
        let disk = DiskImage::from_image(&sample()).unwrap();
        let thumbnail = disk.thumbnail(2, 2).unwrap();
        assert_eq!(thumbnail.dimensions(), (1, 2));
        assert!(thumbnail.pixels().all(|pixel| pixel[3] > 0));
    }

    #[test]
    fn disk_image_thumbnail_preserves_opaque_pixel_values() {
        let source = RgbaImage::from_pixel(8, 12, image::Rgba([40, 42, 48, 255]));
        let disk = DiskImage::from_image(&source).unwrap();

        let thumbnail = disk.thumbnail(2, 2).unwrap();

        assert_eq!(thumbnail.dimensions(), (1, 2));
        assert!(
            thumbnail
                .pixels()
                .all(|pixel| *pixel == image::Rgba([40, 42, 48, 255]))
        );
    }

    #[test]
    fn disk_image_create_removes_the_file_when_sizing_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unsized.rgba");
        drop(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .unwrap(),
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
        }
        #[cfg(windows)]
        {
            let mut permissions = std::fs::metadata(&path).unwrap().permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(&path, permissions).unwrap();
        }
        let file = OpenOptions::new().read(true).open(&path).unwrap();
        let error = DiskImage::from_created_file(path.clone(), 2, 2, 16, file)
            .err()
            .expect("read-only file cannot be sized");
        assert!(error.to_string().contains("failed to size"), "{error:#}");
        assert!(!path.exists());
    }

    #[test]
    fn disk_image_removes_its_temporary_file_on_drop() {
        let disk = DiskImage::create(2, 2).unwrap();
        let path = PathBuf::from(disk.path.as_path());
        assert!(path.exists());
        drop(disk);
        assert!(!path.exists());
    }

    #[test]
    fn disk_image_keeps_shared_file_until_the_last_owner_drops() {
        let disk = DiskImage::create(2, 2).unwrap();
        let path = PathBuf::from(disk.path.as_path());
        let clone = disk.clone();
        drop(disk);
        assert!(path.exists());
        assert_eq!(clone.read_rows(0, 2).unwrap().dimensions(), (2, 2));
        drop(clone);
        assert!(!path.exists());
    }

    #[test]
    fn stale_cleanup_removes_only_expired_managed_regular_files() {
        use std::fs::FileTimes;

        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join("snapit-long-1-1.rgba");
        let recent = dir.path().join("snapit-long-2-2.rgba");
        let unmanaged = dir.path().join("other.rgba");
        std::fs::write(&stale, b"stale").unwrap();
        std::fs::write(&recent, b"recent").unwrap();
        std::fs::write(&unmanaged, b"keep").unwrap();
        let old = SystemTime::now() - Duration::from_hours(48);
        File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_times(FileTimes::new().set_modified(old))
            .unwrap();

        cleanup_stale_in(dir.path(), Duration::from_hours(24));

        assert!(!stale.exists());
        assert!(recent.exists());
        assert!(unmanaged.exists());
    }
}
