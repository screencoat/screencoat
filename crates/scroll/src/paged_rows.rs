use std::{collections::VecDeque, sync::Arc};

use anyhow::{Context as _, Result, ensure};
use snapit_capture::DiskImage;

const SEGMENT_ROWS: u32 = 512;
const HOT_MEMORY_BYTES: usize = 32 * 1024 * 1024;
const CACHE_BYTES: usize = 48 * 1024 * 1024;
const CACHE_ROWS: u32 = 256;

#[derive(Clone)]
enum SegmentData {
    Memory(Vec<u8>),
    Disk(DiskImage),
}

#[derive(Clone)]
struct Segment {
    id: u64,
    start: i64,
    rows: u32,
    data: SegmentData,
}

#[derive(Clone)]
struct CachedRows {
    segment: u64,
    start: u32,
    rows: u32,
    bytes: Arc<Vec<u8>>,
}

pub struct PagedRows {
    width: u32,
    segments: Vec<Segment>,
    top: i64,
    rows: u32,
    memory_bytes: usize,
    hot_memory_bytes: usize,
    cache: VecDeque<CachedRows>,
    cache_bytes: usize,
    next_id: u64,
}

impl PagedRows {
    pub fn new(width: u32) -> Self {
        Self::with_hot_memory_bytes(width, HOT_MEMORY_BYTES)
    }

    pub(crate) fn with_hot_memory_bytes(width: u32, hot_memory_bytes: usize) -> Self {
        Self {
            width,
            segments: Vec::new(),
            top: 0,
            rows: 0,
            memory_bytes: 0,
            hot_memory_bytes,
            cache: VecDeque::new(),
            cache_bytes: 0,
            next_id: 1,
        }
    }

    pub fn len(&self) -> u32 {
        self.rows
    }

    pub fn is_empty(&self) -> bool {
        self.rows == 0
    }

    pub fn read_row(&mut self, y: i32) -> Result<Vec<u8>> {
        let offset = i64::from(y) - self.top;
        if offset < 0 || offset >= i64::from(self.rows) {
            anyhow::bail!("paged row {y} is outside the canvas");
        }
        let mut output = vec![0; self.width as usize * 4];
        self.copy_to(y, 1, &mut output)?;
        Ok(output)
    }

    pub fn read_rows(&mut self, start: i32, rows: u32) -> Result<image::RgbaImage> {
        ensure!(rows > 0, "paged row read is empty");
        let bytes = (self.width as usize)
            .checked_mul(4)
            .and_then(|stride| stride.checked_mul(rows as usize))
            .context("paged row read is too large")?;
        ensure!(bytes <= 64 * 1024 * 1024, "paged row read exceeds 64 MiB");
        let mut output = vec![0u8; bytes];
        self.copy_to(start, rows, &mut output)?;
        Ok(image::RgbaImage::from_raw(self.width, rows, output)
            .expect("the buffer holds width * rows RGBA pixels"))
    }

    pub fn write_row(&mut self, y: i32, pixels: &[u8]) -> Result<()> {
        self.write_rows(y, 1, pixels)
    }

    pub fn write_rows(&mut self, start: i32, rows: u32, pixels: &[u8]) -> Result<()> {
        let stride = self.width as usize * 4;
        ensure!(rows > 0, "paged row write is empty");
        let expected = stride
            .checked_mul(rows as usize)
            .context("paged row write is too large")?;
        ensure!(pixels.len() == expected, "paged row write size mismatch");
        let end = i64::from(start)
            .checked_add(i64::from(rows))
            .context("paged row write range overflows")?;
        ensure!(
            i64::from(start) >= self.top && end <= self.top + i64::from(self.rows),
            "paged row write is outside the canvas"
        );
        let mut index = self.segment_index(start)?;
        let mut done = 0u32;
        while done < rows {
            let (id, segment_start, segment_rows) = {
                let segment = &self.segments[index];
                (segment.id, segment.start, segment.rows)
            };
            let local = (i64::from(start) + i64::from(done) - segment_start) as u32;
            let take = (rows - done).min(segment_rows - local);
            let offset = done as usize * stride;
            let chunk = &pixels[offset..offset + take as usize * stride];
            let disk = match &mut self.segments[index].data {
                SegmentData::Memory(buf) => {
                    let dst_start = local as usize * stride;
                    buf[dst_start..dst_start + chunk.len()].copy_from_slice(chunk);
                    None
                }
                SegmentData::Disk(image) => Some(image.clone()),
            };
            if let Some(image) = disk {
                let source = image::RgbaImage::from_raw(self.width, take, chunk.to_vec())
                    .expect("the chunk holds width * take RGBA pixels");
                image
                    .write_rows_at(local, &source)
                    .context("failed to overwrite stitched rows")?;
                self.invalidate_range(id, local, take);
            }
            done += take;
            if local + take == segment_rows {
                index += 1;
            }
        }
        Ok(())
    }

    pub fn append_down(&mut self, start: i32, pixels: &[u8]) -> Result<()> {
        self.append(start, false, pixels)
    }

    pub fn prepend_up(&mut self, end: i32, pixels: &[u8]) -> Result<()> {
        self.append(end, true, pixels)
    }

    fn append(&mut self, boundary: i32, prepend: bool, pixels: &[u8]) -> Result<()> {
        let stride = self.width as usize * 4;
        if pixels.is_empty() || !pixels.len().is_multiple_of(stride) {
            anyhow::bail!("invalid paged row batch");
        }
        let count = (pixels.len() / stride) as u32;
        let expected_top = if prepend {
            i64::from(boundary) - i64::from(count)
        } else {
            i64::from(boundary)
        };
        if !self.is_empty() {
            if prepend {
                ensure!(
                    i64::from(boundary) == self.top,
                    "paged prepend is not adjacent: boundary={boundary}, top={}, rows={}",
                    self.top,
                    self.rows
                );
            } else {
                ensure!(
                    i64::from(boundary) == self.top + i64::from(self.rows),
                    "paged append is not adjacent: boundary={boundary}, top={}, rows={}",
                    self.top,
                    self.rows
                );
            }
        }
        let segment_rows = (8 * 1024 * 1024 / stride).clamp(1, SEGMENT_ROWS as usize) as u32;
        if prepend {
            let mut made = Vec::new();
            for (chunk, bytes) in pixels.chunks(stride * segment_rows as usize).enumerate() {
                let rows = (bytes.len() / stride) as u32;
                let local_start = chunk as u32 * segment_rows;
                let start = expected_top + i64::from(local_start);
                made.push(Segment {
                    id: self.next_id,
                    start,
                    rows,
                    data: SegmentData::Memory(bytes.to_vec()),
                });
                self.next_id += 1;
                self.memory_bytes += bytes.len();
            }
            self.top = expected_top;
            self.rows += count;
            made.append(&mut self.segments);
            self.segments = made;
        } else {
            if self.is_empty() {
                self.top = expected_top;
            }
            let mut remaining = pixels;
            if let Some(last) = self.segments.last_mut()
                && let SegmentData::Memory(buf) = &mut last.data
                && last.rows < segment_rows
            {
                let room_rows = (segment_rows - last.rows) as usize;
                let take_rows = room_rows.min(remaining.len() / stride);
                if take_rows > 0 {
                    let take_bytes = take_rows * stride;
                    buf.extend_from_slice(&remaining[..take_bytes]);
                    last.rows += take_rows as u32;
                    self.memory_bytes += take_bytes;
                    self.rows += take_rows as u32;
                    remaining = &remaining[take_bytes..];
                }
            }
            for bytes in remaining.chunks(stride * segment_rows as usize) {
                let rows = (bytes.len() / stride) as u32;
                let start = self.top + i64::from(self.rows);
                self.segments.push(Segment {
                    id: self.next_id,
                    start,
                    rows,
                    data: SegmentData::Memory(bytes.to_vec()),
                });
                self.next_id += 1;
                self.memory_bytes += bytes.len();
                self.rows += rows;
            }
        }
        self.spill_cold_segments(prepend)
    }

    fn spill_cold_segments(&mut self, prefer_keep_front: bool) -> Result<()> {
        while self.memory_bytes > self.hot_memory_bytes {
            let len = self.segments.len();
            let idx = if prefer_keep_front {
                (1..len)
                    .rev()
                    .find(|&i| matches!(self.segments[i].data, SegmentData::Memory(_)))
                    .or_else(|| {
                        self.segments
                            .iter()
                            .rposition(|s| matches!(s.data, SegmentData::Memory(_)))
                    })
            } else {
                (0..len.saturating_sub(1))
                    .find(|&i| matches!(self.segments[i].data, SegmentData::Memory(_)))
                    .or_else(|| {
                        self.segments
                            .iter()
                            .position(|s| matches!(s.data, SegmentData::Memory(_)))
                    })
            };
            let Some(idx) = idx else {
                break;
            };
            let rows = self.segments[idx].rows;
            let disk = DiskImage::create(self.width, rows)?;
            let SegmentData::Memory(buf) = &mut self.segments[idx].data else {
                unreachable!();
            };
            let taken = std::mem::take(buf);
            let taken_len = taken.len();
            let image = image::RgbaImage::from_raw(self.width, rows, taken)
                .context("invalid memory segment buffer")?;
            if let Err(err) = disk.write_rows_at(0, &image) {
                *buf = image.into_raw();
                return Err(err).context("failed to spill stitched segment to disk");
            }
            self.memory_bytes -= taken_len;
            self.segments[idx].data = SegmentData::Disk(disk);
        }
        while self.cache_bytes + self.memory_bytes > CACHE_BYTES {
            let Some(old) = self.cache.pop_front() else {
                break;
            };
            self.cache_bytes -= old.bytes.len();
        }
        Ok(())
    }

    pub fn trim_top(&mut self, count: u32) -> Result<()> {
        let count = count.min(self.rows);
        let stride = self.width as usize * 4;
        let mut left = count;
        let mut replacements = Vec::with_capacity(self.segments.len());
        let mut invalidated = Vec::new();
        for segment in std::mem::take(&mut self.segments) {
            if left == 0 {
                replacements.push(segment);
                continue;
            }
            let take = left.min(segment.rows);
            if take == segment.rows {
                match segment.data {
                    SegmentData::Memory(buf) => self.memory_bytes -= buf.len(),
                    SegmentData::Disk(_) => invalidated.push(segment.id),
                }
            } else {
                match segment.data {
                    SegmentData::Memory(mut buf) => {
                        let drop_bytes = take as usize * stride;
                        buf.drain(..drop_bytes);
                        self.memory_bytes -= drop_bytes;
                        replacements.push(Segment {
                            id: segment.id,
                            start: segment.start + i64::from(take),
                            rows: segment.rows - take,
                            data: SegmentData::Memory(buf),
                        });
                    }
                    SegmentData::Disk(disk) => {
                        let replacement = DiskImage::create(self.width, segment.rows - take)?;
                        let rows = disk.read_rows(take, segment.rows - take)?.into_raw();
                        let image =
                            image::RgbaImage::from_raw(self.width, segment.rows - take, rows)
                                .expect("read_rows returns width * rows RGBA pixels");
                        replacement.write_rows_at(0, &image)?;
                        invalidated.push(segment.id);
                        replacements.push(Segment {
                            id: segment.id,
                            start: segment.start + i64::from(take),
                            rows: segment.rows - take,
                            data: SegmentData::Disk(replacement),
                        });
                    }
                }
            }
            left -= take;
        }
        ensure!(left == 0, "paged trim exceeds the canvas");
        for id in invalidated {
            self.invalidate_segment(id);
        }
        self.segments = replacements;
        self.top += i64::from(count);
        self.rows -= count;
        Ok(())
    }

    pub fn trim_top_keep_origin(&mut self, count: u32) -> Result<()> {
        self.trim_top_with_origin_shift(count, 0)
    }

    pub fn trim_top_with_origin_shift(&mut self, count: u32, shift: u32) -> Result<()> {
        let count = count.min(self.rows);
        ensure!(
            shift <= count,
            "paged trim origin shift exceeds removed rows"
        );
        let origin = self.top;
        self.trim_top(count)?;
        let adjustment = i64::from(shift) - i64::from(count);
        for segment in &mut self.segments {
            segment.start += adjustment;
        }
        self.top = origin + i64::from(shift);
        Ok(())
    }

    pub fn trim_bottom(&mut self, count: u32) -> Result<()> {
        let count = count.min(self.rows);
        let stride = self.width as usize * 4;
        let mut left = count;
        let mut replacements = Vec::with_capacity(self.segments.len());
        let mut invalidated = Vec::new();
        for segment in std::mem::take(&mut self.segments).into_iter().rev() {
            if left == 0 {
                replacements.push(segment);
                continue;
            }
            let take = left.min(segment.rows);
            if take == segment.rows {
                match segment.data {
                    SegmentData::Memory(buf) => self.memory_bytes -= buf.len(),
                    SegmentData::Disk(_) => invalidated.push(segment.id),
                }
            } else {
                match segment.data {
                    SegmentData::Memory(mut buf) => {
                        let keep_rows = segment.rows - take;
                        let keep_bytes = keep_rows as usize * stride;
                        let drop_bytes = buf.len() - keep_bytes;
                        buf.truncate(keep_bytes);
                        self.memory_bytes -= drop_bytes;
                        replacements.push(Segment {
                            id: segment.id,
                            start: segment.start,
                            rows: keep_rows,
                            data: SegmentData::Memory(buf),
                        });
                    }
                    SegmentData::Disk(disk) => {
                        let replacement = DiskImage::create(self.width, segment.rows - take)?;
                        let rows = disk.read_rows(0, segment.rows - take)?.into_raw();
                        let image =
                            image::RgbaImage::from_raw(self.width, segment.rows - take, rows)
                                .expect("read_rows returns width * rows RGBA pixels");
                        replacement.write_rows_at(0, &image)?;
                        invalidated.push(segment.id);
                        replacements.push(Segment {
                            id: segment.id,
                            start: segment.start,
                            rows: segment.rows - take,
                            data: SegmentData::Disk(replacement),
                        });
                    }
                }
            }
            left -= take;
        }
        ensure!(left == 0, "paged trim exceeds the canvas");
        replacements.reverse();
        for id in invalidated {
            self.invalidate_segment(id);
        }
        self.segments = replacements;
        self.rows -= count;
        Ok(())
    }

    pub fn copy_to(&mut self, start: i32, rows: u32, output: &mut [u8]) -> Result<()> {
        let stride = self.width as usize * 4;
        if output.len() != rows as usize * stride {
            anyhow::bail!("paged output size mismatch");
        }
        let offset = i64::from(start) - self.top;
        if offset < 0 || offset + i64::from(rows) > i64::from(self.rows) {
            anyhow::bail!("paged range is outside the canvas");
        }
        let index = self.segment_index(start)?;
        let mut done = 0u32;
        let mut segment_index = index;
        while done < rows {
            let (id, segment_start, segment_rows) = {
                let segment = &self.segments[segment_index];
                (segment.id, segment.start, segment.rows)
            };
            let local = (i64::from(start) + i64::from(done) - segment_start).max(0) as u32;
            let take = match &self.segments[segment_index].data {
                SegmentData::Memory(buf) => {
                    let take = (rows - done).min(segment_rows - local);
                    let src_start = local as usize * stride;
                    let src = &buf[src_start..src_start + take as usize * stride];
                    let dst = done as usize * stride..(done + take) as usize * stride;
                    output[dst].copy_from_slice(src);
                    take
                }
                SegmentData::Disk(image) => {
                    let image = image.clone();
                    let cache_left = CACHE_ROWS - local % CACHE_ROWS;
                    let take = (rows - done).min(segment_rows - local).min(cache_left);
                    let cached = self.cached(id, &image, local)?;
                    let src = &cached.bytes[(local - cached.start) as usize * stride..]
                        [..take as usize * stride];
                    let dst = done as usize * stride..(done + take) as usize * stride;
                    output[dst].copy_from_slice(src);
                    take
                }
            };
            done += take;
            if local + take == segment_rows {
                segment_index += 1;
            }
        }
        Ok(())
    }

    pub fn assemble(&mut self) -> Result<Option<DiskImage>> {
        if self.is_empty() {
            return Ok(None);
        }
        let image = DiskImage::create(self.width, self.rows)?;
        let rows_per_batch = (8 * 1024 * 1024 / (self.width as usize * 4).max(1))
            .clamp(1, SEGMENT_ROWS as usize) as u32;
        let mut buffer = vec![0u8; self.width as usize * 4 * rows_per_batch as usize];
        let mut start = self.top;
        for offset in (0..self.rows).step_by(rows_per_batch as usize) {
            let rows = rows_per_batch.min(self.rows - offset);
            let len = rows as usize * self.width as usize * 4;
            self.copy_to(start as i32, rows, &mut buffer[..len])?;
            image.write_raw_rows_at(offset, rows, &buffer[..len])?;
            start += i64::from(rows);
        }
        Ok(Some(image))
    }

    pub fn cached_bytes(&self) -> usize {
        self.cache_bytes + self.memory_bytes
    }

    fn segment_index(&self, y: i32) -> Result<usize> {
        let y = i64::from(y);
        let index = self
            .segments
            .partition_point(|segment| segment.start <= y)
            .checked_sub(1)
            .context("missing canvas segment")?;
        let segment = self.segments.get(index).context("missing canvas segment")?;
        ensure!(
            y >= segment.start && y < segment.start + i64::from(segment.rows),
            "row {y} missing from segment {index}"
        );
        Ok(index)
    }

    fn cached(&mut self, segment_id: u64, image: &DiskImage, start: u32) -> Result<CachedRows> {
        let chunk = start / CACHE_ROWS;
        let chunk_start = chunk * CACHE_ROWS;
        let chunk_rows = CACHE_ROWS.min(image.height() - chunk_start);
        if let Some(index) = self
            .cache
            .iter()
            .position(|entry| entry.segment == segment_id && entry.start == chunk_start)
        {
            let entry = self.cache.remove(index).expect("position found this index");
            self.cache.push_back(entry.clone());
            return Ok(entry);
        }
        let bytes = image
            .read_rows(chunk_start, chunk_rows)
            .context("failed to read stitched rows")?
            .into_raw();
        self.cache_bytes += bytes.len();
        let entry = CachedRows {
            segment: segment_id,
            start: chunk_start,
            rows: chunk_rows,
            bytes: Arc::new(bytes),
        };
        self.cache.push_back(entry.clone());
        while self.cache_bytes + self.memory_bytes > CACHE_BYTES && self.cache.len() > 1 {
            let old = self
                .cache
                .pop_front()
                .expect("the loop runs only while the cache has entries");
            self.cache_bytes -= old.bytes.len();
        }
        Ok(entry)
    }

    fn invalidate_range(&mut self, segment: u64, start: u32, rows: u32) {
        let end = start.saturating_add(rows);
        self.cache.retain(|entry| {
            let keep =
                entry.segment != segment || end <= entry.start || start >= entry.start + entry.rows;
            if !keep {
                self.cache_bytes -= entry.bytes.len();
            }
            keep
        });
    }

    fn invalidate_segment(&mut self, segment: u64) {
        self.cache.retain(|entry| {
            let keep = entry.segment != segment;
            if !keep {
                self.cache_bytes -= entry.bytes.len();
            }
            keep
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(width: u32, value: u8) -> Vec<u8> {
        vec![value; width as usize * 4]
    }

    #[test]
    fn appends_prepends_overwrites_and_trims_across_segments() {
        let mut rows = PagedRows::new(3);
        let mut down = Vec::new();
        for value in 0u16..600 {
            down.extend(row(3, value as u8));
        }
        rows.append_down(0, &down).unwrap();
        let mut up = Vec::new();
        for value in (0u16..600).rev() {
            up.extend(row(3, value as u8));
        }
        rows.prepend_up(0, &up).unwrap();
        assert_eq!(rows.len(), 1200);
        for y in -600..600 {
            let expected = if y < 0 { (-y - 1) as u8 } else { y as u8 };
            assert_eq!(rows.read_row(y).unwrap(), row(3, expected), "row {y}");
        }
        rows.write_row(-343, &row(3, 201)).unwrap();
        rows.write_row(341, &row(3, 202)).unwrap();
        rows.trim_top(257).unwrap();
        rows.trim_bottom(258).unwrap();
        assert_eq!(rows.len(), 685);
        assert_eq!(rows.read_row(-343).unwrap(), row(3, 201));
        assert_eq!(rows.read_row(341).unwrap(), row(3, 202));
        let disk = rows.assemble().unwrap().unwrap();
        let output = disk.read_rows(0, 685).unwrap().into_raw();
        assert_eq!(&output[..12], row(3, 201).as_slice());
        assert_eq!(&output[684 * 12..], row(3, 202).as_slice());
    }

    #[test]
    fn batch_overwrite_crosses_segments_and_invalidates_cached_rows() {
        let mut rows = PagedRows::new(3);
        let mut pixels = Vec::new();
        for value in 0u16..600 {
            pixels.extend(row(3, value as u8));
        }
        rows.append_down(0, &pixels).unwrap();
        rows.read_row(500).unwrap();
        assert!(rows.cached_bytes() > 0);
        let mut replacement = Vec::new();
        for value in 200u16..300 {
            replacement.extend(row(3, value as u8));
        }
        rows.write_rows(500, 100, &replacement).unwrap();
        for y in 500..600 {
            assert_eq!(rows.read_row(y).unwrap(), row(3, (y - 300) as u8));
        }
        assert_eq!(rows.read_row(499).unwrap(), row(3, 243));
        assert_eq!(rows.read_row(0).unwrap(), row(3, 0));
    }

    #[test]
    fn overwrites_outside_the_canvas_are_rejected_without_panicking() {
        let mut rows = PagedRows::new(3);
        rows.append_down(0, &row(3, 7)).unwrap();
        assert!(rows.write_rows(0, 2, &row(3, 7)).is_err());
        assert!(rows.write_rows(-1, 1, &row(3, 7)).is_err());
        assert_eq!(rows.read_row(0).unwrap(), row(3, 7));
    }

    #[test]
    fn trimming_past_the_end_clamps_the_origin_shift() {
        let mut rows = PagedRows::new(3);
        rows.append_down(-10, &row(3, 7)).unwrap();
        rows.trim_top_keep_origin(100).unwrap();
        assert!(rows.is_empty());
        assert_eq!(
            rows.read_row(-10).unwrap_err().to_string(),
            "paged row -10 is outside the canvas"
        );
    }

    #[test]
    fn cache_stays_bounded_after_repeated_random_reads() {
        let mut rows = PagedRows::new(256);
        let pixels = vec![77u8; 256 * 4 * 2048];
        rows.append_down(0, &pixels).unwrap();
        for y in (0..2048).rev() {
            rows.read_row(y).unwrap();
        }
        assert!(rows.cached_bytes() <= CACHE_BYTES);
    }

    #[test]
    fn small_downward_appends_coalesce_and_spill_cold_segments_to_disk() {
        let width = 1024u32;
        let stride = width as usize * 4;
        let mut rows = PagedRows::with_hot_memory_bytes(width, 16 * 1024 * 1024);
        // 160 * 30 = 4800 rows * 4096 bytes ~= 19.6 MiB > hot_memory_bytes (16 MiB).
        for step in 0..30u32 {
            let mut batch = Vec::with_capacity(160 * stride);
            for local_y in 0..160u32 {
                let y = step * 160 + local_y;
                for _ in 0..width {
                    batch.extend_from_slice(&[(y & 0xff) as u8, ((y >> 8) & 0xff) as u8, 77, 255]);
                }
            }
            rows.append_down((step * 160) as i32, &batch).unwrap();
            assert!(rows.cached_bytes() <= CACHE_BYTES);
        }
        assert!(rows.memory_bytes <= rows.hot_memory_bytes);
        assert!(
            rows.segments
                .iter()
                .any(|seg| matches!(seg.data, SegmentData::Disk(_)))
        );
        assert!(matches!(
            rows.segments.last().unwrap().data,
            SegmentData::Memory(_)
        ));
        for y in [0i32, 511, 512, 2400, 4799] {
            let got = rows.read_row(y).unwrap();
            assert_eq!(got[0], (y as u32 & 0xff) as u8);
            assert_eq!(got[1], ((y as u32 >> 8) & 0xff) as u8);
        }
    }

    #[test]
    fn overwrite_and_read_across_spilled_disk_and_hot_memory_segments() {
        let width = 1024u32;
        let stride = width as usize * 4;
        let mut rows = PagedRows::with_hot_memory_bytes(width, 16 * 1024 * 1024);
        for step in 0..25u32 {
            let batch = vec![(step % 200) as u8; 200 * stride];
            rows.append_down((step * 200) as i32, &batch).unwrap();
        }
        assert!(matches!(rows.segments[0].data, SegmentData::Disk(_)));
        assert!(matches!(
            rows.segments.last().unwrap().data,
            SegmentData::Memory(_)
        ));
        // Warm disk cache around row 500, then overwrite across disk + memory boundary.
        let _ = rows.read_row(500).unwrap();
        let disk_end = rows
            .segments
            .iter()
            .take_while(|seg| matches!(seg.data, SegmentData::Disk(_)))
            .map(|seg| seg.rows)
            .sum::<u32>() as i32;
        let replacement = vec![222u8; 40 * stride];
        rows.write_rows(disk_end - 20, 40, &replacement).unwrap();
        assert_eq!(rows.read_row(disk_end - 20).unwrap()[0], 222);
        assert_eq!(rows.read_row(disk_end + 19).unwrap()[0], 222);
        assert!(rows.cached_bytes() <= CACHE_BYTES);
    }
}
