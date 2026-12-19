//! One sequential worker follows the latest visible range in each pin or editor.
use crate::session;
use anyhow::{Context as _, Result, ensure};
use gpui_kit::{AsyncApp, Context, RenderImage, Task, WeakEntity};
use snapit_capture::ImageSource;
use std::{collections::HashMap, ops::Range, sync::Arc, time::Instant};

pub(crate) const TILE_OVERSCAN: usize = 1;
const TILE_BYTES: usize = 16 * 1024 * 1024;
const MAX_TILE_ROWS: u32 = 2048;
const MAX_TILE_ATTEMPTS: u8 = 3;

#[derive(Clone, Copy)]
pub(crate) struct Tile {
    pub(crate) id: usize,
    pub(crate) y: u32,
    pub(crate) height: u32,
}

#[derive(Debug, PartialEq, Eq)]
struct TileFailure {
    revision: u64,
    error: String,
    attempts: u8,
}

#[derive(Default)]
struct TileLoadState {
    failures: HashMap<usize, TileFailure>,
}

impl TileLoadState {
    fn can_attempt(&self, tile_id: usize, revision: u64) -> bool {
        self.failures.get(&tile_id).is_none_or(|failure| {
            failure.revision != revision || failure.attempts < MAX_TILE_ATTEMPTS
        })
    }

    fn fail(&mut self, tile_id: usize, revision: u64, error: String) {
        let failure = self.failures.entry(tile_id).or_insert_with(|| TileFailure {
            revision,
            error: String::new(),
            attempts: 0,
        });
        if failure.revision == revision {
            failure.attempts = failure.attempts.saturating_add(1);
        } else {
            failure.revision = revision;
            failure.attempts = 1;
        }
        failure.error = error;
    }

    fn loaded(&mut self, tile_id: usize) {
        self.failures.remove(&tile_id);
    }

    fn retry(&mut self, tile_id: usize) -> bool {
        self.failures.remove(&tile_id).is_some()
    }

    fn retain(&mut self, visible: &Range<usize>) {
        self.failures.retain(|tile_id, _| visible.contains(tile_id));
    }

    fn error(&self, tile_id: usize, revision: u64) -> Option<&str> {
        self.failures
            .get(&tile_id)
            .filter(|failure| failure.revision == revision && failure.attempts >= MAX_TILE_ATTEMPTS)
            .map(|failure| failure.error.as_str())
    }
}

fn tile_rows(width: u32) -> Result<u32> {
    ensure!(width > 0, "tile width is zero");
    let row_bytes = (width as usize)
        .checked_mul(4)
        .context("tile row is too large")?;
    ensure!(
        row_bytes <= TILE_BYTES,
        "tile row is {:.2} MiB, exceeding the {:.0} MiB tile budget",
        row_bytes as f64 / (1024.0 * 1024.0),
        TILE_BYTES as f64 / (1024.0 * 1024.0)
    );
    Ok((TILE_BYTES / row_bytes).clamp(1, MAX_TILE_ROWS as usize) as u32)
}

fn describe_tiles(width: u32, height: u32) -> Result<Vec<Tile>> {
    if width == 0 || height == 0 {
        return Ok(Vec::new());
    }
    let rows = tile_rows(width)?;
    let count = height.div_ceil(rows) as usize;
    Ok((0..count)
        .map(|id| {
            let y = id as u32 * rows;
            Tile {
                id,
                y,
                height: rows.min(height - y),
            }
        })
        .collect())
}

fn build_tile(image: &ImageSource, tile: Tile) -> Result<Arc<RenderImage>> {
    let rows = image.read_rows(tile.y, tile.height)?;
    Ok(session::render_image(&rows))
}

pub(crate) fn visible_tile_range(
    image_width: u32,
    image_height: u32,
    scale: f32,
    zoom: f32,
    visible: Range<f32>,
    overscan: usize,
) -> Range<usize> {
    if image_width == 0
        || image_height == 0
        || !scale.is_finite()
        || scale <= 0.0
        || !zoom.is_finite()
        || zoom <= 0.0
    {
        return 0..0;
    }
    let display_height = image_height as f32 / scale * zoom;
    let start = visible.start.clamp(0.0, display_height) * scale / zoom;
    let end = visible.end.clamp(0.0, display_height) * scale / zoom;
    if !start.is_finite() || !end.is_finite() || end <= start {
        return 0..0;
    }

    let rows = match tile_rows(image_width) {
        Ok(rows) => rows as usize,
        Err(_) => return 0..0,
    };
    let count = image_height.div_ceil(rows as u32) as usize;
    let first = (start.floor() as usize / rows).min(count);
    let end = (end.ceil() as usize).div_ceil(rows).min(count);
    first.saturating_sub(overscan)..end.saturating_add(overscan).min(count)
}

/// Removes the tiles outside `visible` and returns their images. GPUI keeps a
/// painted image in the window's sprite atlas until `drop_image`, so the
/// caller frees the returned images.
#[must_use]
fn retain_visible_tiles<T>(cache: &mut HashMap<usize, T>, visible: &Range<usize>) -> Vec<T> {
    cache
        .extract_if(|tile_id, _| !visible.contains(tile_id))
        .map(|(_, image)| image)
        .collect()
}

#[derive(Default)]
pub(crate) struct TileCache {
    pub(crate) tiles: Vec<Tile>,
    pub(crate) range: Range<usize>,
    pub(crate) images: HashMap<usize, Arc<RenderImage>>,
    pub(crate) layout_error: Option<String>,
    loads: TileLoadState,
    revision: u64,
    task: Option<Task<()>>,
    active: bool,
    opened_at: Option<Instant>,
}

impl TileCache {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        let mut cache = Self {
            opened_at: Some(Instant::now()),
            ..Self::default()
        };
        match describe_tiles(width, height) {
            Ok(tiles) => cache.tiles = tiles,
            Err(err) => {
                log::error!("failed to describe image tiles: {err:#}");
                cache.layout_error = Some(format!("{err:#}"));
            }
        }
        cache
    }

    pub(crate) fn error(&self, id: usize) -> Option<&str> {
        self.loads.error(id, self.revision)
    }

    fn next(&self) -> Option<(u64, Tile)> {
        self.tiles[self.range.clone()]
            .iter()
            .copied()
            .find(|tile| {
                self.loads.can_attempt(tile.id, self.revision)
                    && !self.images.contains_key(&tile.id)
            })
            .map(|tile| (self.revision, tile))
    }

    fn complete(
        &mut self,
        revision: u64,
        id: usize,
        result: Result<Arc<RenderImage>>,
        host: &str,
    ) -> bool {
        if self.revision != revision || !self.range.contains(&id) {
            return false;
        }
        match result {
            Ok(render) => {
                self.images.insert(id, render);
                self.loads.loaded(id);
                if let Some(start) = self.opened_at.take() {
                    log::info!(
                        "timing: {host}: first tile {:.1} ms after the window",
                        start.elapsed().as_secs_f64() * 1000.0
                    );
                }
            }
            Err(err) => {
                log::warn!("failed to load {host} tile {id}: {err:#}");
                self.loads.fail(id, revision, format!("{err:#}"));
            }
        }
        true
    }
}

pub(crate) trait TileHost: Sized + 'static {
    const NAME: &'static str;
    fn cache(&mut self) -> &mut TileCache;
    fn source(&self) -> Arc<ImageSource>;

    fn set_tile_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let cache = self.cache();
        let start = range.start.min(cache.tiles.len());
        let range = start..range.end.clamp(start, cache.tiles.len());
        if range == cache.range {
            return;
        }
        cache.range = range;
        cache.revision = cache.revision.wrapping_add(1);
        // Initial cache is empty. Later updates are deferred outside window updates.
        for image in retain_visible_tiles(&mut cache.images, &cache.range) {
            cx.drop_image(image, None);
        }
        cache.loads.retain(&cache.range);
        cx.notify();
        self.start_tile_worker(cx);
    }

    fn retry_tile(&mut self, id: usize, cx: &mut Context<Self>) {
        let cache = self.cache();
        if cache.range.contains(&id) && cache.loads.retry(id) {
            cx.notify();
            self.start_tile_worker(cx);
        }
    }

    fn start_tile_worker(&mut self, cx: &mut Context<Self>) {
        let cache = self.cache();
        if cache.active || cache.next().is_none() {
            return;
        }
        cache.active = true;
        let image = self.source();
        self.cache().task = Some(cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                loop {
                    let next = this.update(cx, |view, _| {
                        let cache = view.cache();
                        let next = cache.next();
                        cache.active = next.is_some();
                        next
                    });
                    let Ok(Some((revision, tile))) = next else {
                        break;
                    };
                    let image = image.clone();
                    let result = cx
                        .background_executor()
                        .spawn(async move { build_tile(&image, tile) })
                        .await;
                    if this
                        .update(cx, |view, cx| {
                            if view.cache().complete(revision, tile.id, result, Self::NAME) {
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            },
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_failure_cannot_consume_retries_in_a_new_viewport() {
        let mut cache = TileCache::new(1024, 5000);
        cache.range = 0..2;
        let (revision, tile) = cache.next().unwrap();
        cache.revision += 1;
        assert!(!cache.complete(revision, tile.id, Err(anyhow::anyhow!("stale")), "test"));
        assert!(cache.loads.failures.is_empty());
    }
    #[test]
    fn tile_descriptors_keep_source_offsets_without_pixels() {
        let tiles = describe_tiles(1024, 4113).unwrap();
        assert_eq!(tiles.len(), 3);
        assert_eq!((tiles[0].id, tiles[0].y, tiles[0].height), (0, 0, 2048));
        assert_eq!((tiles[1].id, tiles[1].y, tiles[1].height), (1, 2048, 2048));
        assert_eq!((tiles[2].id, tiles[2].y, tiles[2].height), (2, 4096, 17));
        assert!(describe_tiles(0, 4096).unwrap().is_empty());
        assert!(describe_tiles(1024, 0).unwrap().is_empty());
    }

    #[test]
    fn ultrawide_tiles_stay_within_read_and_tile_budgets() {
        for width in [65_536, 65_537, 100_000, 1_000_000, TILE_BYTES as u32 / 4] {
            let rows = tile_rows(width).unwrap();
            if width > 65_536 {
                assert!(rows < 256);
            }
            let tiles = describe_tiles(width, 1025).unwrap();
            let mut next_y = 0;
            for tile in tiles {
                assert_eq!(tile.y, next_y);
                assert!(tile.height > 0);
                let bytes = tile.height as usize * width as usize * 4;
                assert!(bytes <= TILE_BYTES);
                assert!(bytes <= 64 * 1024 * 1024);
                next_y += tile.height;
            }
            assert_eq!(next_y, 1025);
        }

        let too_wide = TILE_BYTES as u32 / 4 + 1;
        let error = tile_rows(too_wide).unwrap_err();
        assert!(error.to_string().contains("tile budget"));
        assert!(describe_tiles(too_wide, 1).is_err());
        assert!(visible_tile_range(too_wide, 1, 1.0, 1.0, 0.0..1.0, 0).is_empty());
    }

    #[test]
    fn tile_failures_are_bounded_and_revision_scoped() {
        let mut loads = TileLoadState::default();
        for attempt in 1..=MAX_TILE_ATTEMPTS {
            assert!(loads.can_attempt(2, 11));
            loads.fail(2, 11, format!("failure {attempt}"));
        }
        assert!(!loads.can_attempt(2, 11));
        assert_eq!(loads.error(2, 11), Some("failure 3"));
        assert!(loads.error(2, 12).is_none());
        assert!(loads.can_attempt(2, 12));

        loads.fail(2, 12, "new revision".to_string());
        let failure = loads.failures.get(&2).unwrap();
        assert_eq!(failure.revision, 12);
        assert_eq!(failure.attempts, 1);
        assert!(loads.retry(2));
        assert!(!loads.retry(2));
        assert!(loads.can_attempt(2, 12));

        loads.fail(2, 12, "transient".to_string());
        loads.loaded(2);
        assert!(loads.error(2, 12).is_none());
        loads.fail(7, 12, "offscreen".to_string());
        loads.retain(&(1..3));
        assert!(!loads.failures.contains_key(&7));
    }

    #[test]
    fn tile_range_uses_half_open_visible_boundaries() {
        assert_eq!(
            visible_tile_range(1024, 6144, 1.0, 1.0, 0.0..4096.0, 0),
            0..2
        );
        assert_eq!(
            visible_tile_range(1024, 6144, 1.0, 1.0, 2048.0..2049.0, 0),
            1..2
        );
        assert_eq!(
            visible_tile_range(1024, 6144, 1.0, 1.0, 4096.0..5000.0, 0),
            2..3
        );
    }

    #[test]
    fn tile_range_adds_bounded_overscan_and_clamps_to_image_edges() {
        assert_eq!(
            visible_tile_range(1024, 10_000, 1.0, 1.0, 4200.0..4300.0, TILE_OVERSCAN),
            1..4
        );
        assert_eq!(
            visible_tile_range(1024, 5000, 1.0, 1.0, 4900.0..6000.0, TILE_OVERSCAN),
            1..3
        );
        assert_eq!(
            visible_tile_range(1024, 10_000, 1.0, 1.0, 0.0..100.0, TILE_OVERSCAN),
            0..2
        );
    }

    #[test]
    fn tile_range_maps_zoom_and_ignores_invalid_geometry() {
        assert_eq!(
            visible_tile_range(1024, 6000, 2.0, 0.5, 0.0..1000.0, 0),
            0..2
        );
        assert_eq!(
            visible_tile_range(1024, 6000, 2.0, 0.5, 1400.0..1600.0, 0),
            2..3
        );
        for range in [
            visible_tile_range(1024, 0, 1.0, 1.0, 0.0..100.0, 1),
            visible_tile_range(1024, 6000, 0.0, 1.0, 0.0..100.0, 1),
            visible_tile_range(1024, 6000, 1.0, f32::NAN, 0.0..100.0, 1),
            visible_tile_range(1024, 6000, 1.0, 1.0, f32::NAN..100.0, 1),
            visible_tile_range(1024, 6000, 1.0, 1.0, 100.0..100.0, 1),
            visible_tile_range(1024, 6000, 1.0, 1.0, -100.0..-10.0, 1),
            visible_tile_range(1024, 6000, 1.0, 1.0, 7000.0..8000.0, 1),
        ] {
            assert!(range.is_empty());
        }
    }

    #[test]
    fn eviction_releases_tiles_outside_the_visible_range() {
        let retained = Arc::new(());
        let evicted = Arc::new(());
        let retained_weak = Arc::downgrade(&retained);
        let evicted_weak = Arc::downgrade(&evicted);
        let mut cache = HashMap::from([(1, evicted), (3, retained), (5, Arc::new(()))]);

        drop(retain_visible_tiles(&mut cache, &(2..4)));

        assert_eq!(cache.len(), 1);
        assert!(cache.contains_key(&3));
        assert!(retained_weak.upgrade().is_some());
        assert!(evicted_weak.upgrade().is_none());
    }

    #[test]
    fn tiles_split_long_images_at_the_byte_budget() {
        for width in [1, 512, 1024, 2048, 4096] {
            let rows = tile_rows(width).unwrap();
            assert!((1..=MAX_TILE_ROWS).contains(&rows));
            assert!(rows as usize * width as usize * 4 <= TILE_BYTES);
        }

        let tiles = describe_tiles(4096, 2300).unwrap();
        let heights: Vec<u32> = tiles.iter().map(|tile| tile.height).collect();
        assert_eq!(heights, vec![1024, 1024, 252]);
        assert_eq!(tiles[1].y, 1024);
        assert!(describe_tiles(0, 2300).unwrap().is_empty());
        assert!(describe_tiles(4096, 0).unwrap().is_empty());
    }

    #[test]
    fn visible_tiles_include_overscan_and_clamp_to_content() {
        assert_eq!(
            visible_tile_range(4096, 5000, 1.0, 1.0, 1024.0..2049.0, 1),
            0..4
        );
        assert_eq!(
            visible_tile_range(4096, 5000, 2.0, 0.5, -100.0..10000.0, 0),
            0..5
        );
        assert_eq!(
            visible_tile_range(4096, 5000, 1.0, 1.0, 100.0..100.0, 1),
            0..0
        );
    }

    #[test]
    fn cache_drops_tiles_outside_the_visible_range() {
        let mut cache = HashMap::new();
        for id in 0..5 {
            cache.insert(
                id,
                Arc::new(RenderImage::new(vec![image::Frame::new(
                    image::RgbaImage::new(1, 1),
                )])),
            );
        }
        let mut expected: Vec<_> = [0, 3, 4].iter().map(|id| cache[id].id).collect();
        expected.sort_unstable();

        let mut evicted: Vec<_> = retain_visible_tiles(&mut cache, &(1..3))
            .iter()
            .map(|image| image.id)
            .collect();
        evicted.sort_unstable();
        let mut ids: Vec<_> = cache.keys().copied().collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![1, 2]);
        assert_eq!(evicted, expected);
    }
}
