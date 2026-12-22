//! Capture history as an app-wide entity: files are written off the UI thread,
//! the index is updated on it.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};
use screencoat_capture::RgbaImage;
use screencoat_store::{EntryKind, History, HistoryEntry, Limits, NewEntry};

use crate::export::ExportComposition;
use crate::settings::AppSettings;

pub struct HistoryStore {
    dir: PathBuf,
    history: Option<History>,
    error: Option<String>,
    /// Changes with every change of the index; the history window reloads on it.
    generation: u64,
    /// Changes only when pending inserts become stale: clear, history disabled.
    insert_epoch: u64,
    history_enabled: bool,
}

struct GlobalHistory(Entity<HistoryStore>);

impl Global for GlobalHistory {}

impl HistoryStore {
    pub fn init(dir: PathBuf, cx: &mut App) -> Entity<Self> {
        let history_enabled = AppSettings::get(cx).history.enabled;
        let store = cx.new(|cx| {
            let mut store = Self::open(dir, history_enabled);
            store.enforce_limits(cx);
            store
        });
        cx.set_global(GlobalHistory(store.clone()));
        cx.observe_global::<AppSettings>(move |cx| {
            HistoryStore::global(cx).update(cx, |store, cx| {
                if store.sync_history_enabled(cx) {
                    cx.notify();
                }
            });
        })
        .detach();
        store
    }

    fn open(dir: PathBuf, history_enabled: bool) -> Self {
        let (history, error) = match History::open(&dir) {
            Ok(history) => (Some(history), None),
            Err(err) => {
                log::error!("history unavailable: {err:#}");
                (None, Some(format!("{err:#}")))
            }
        };
        Self {
            dir,
            history,
            error,
            generation: 0,
            insert_epoch: 0,
            history_enabled,
        }
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalHistory>().0.clone()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn entries(&self) -> impl Iterator<Item = &HistoryEntry> {
        self.history.iter().flat_map(|history| history.entries())
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn len(&self) -> usize {
        self.history.as_ref().map_or(0, History::len)
    }

    pub fn total_bytes(&self) -> u64 {
        self.history.as_ref().map_or(0, History::total_bytes)
    }

    pub fn file_path(&self, entry: &HistoryEntry) -> PathBuf {
        self.safe_entry_path(entry, false)
    }

    pub fn thumbnail_path(&self, entry: &HistoryEntry) -> PathBuf {
        self.safe_entry_path(entry, true)
    }

    fn safe_entry_path(&self, entry: &HistoryEntry, thumbnail: bool) -> PathBuf {
        let resolved = self.history.as_ref().and_then(|history| {
            let result = if thumbnail {
                history.thumbnail_path(entry)
            } else {
                history.file_path(entry)
            };
            match result {
                Ok(path) => Some(path),
                Err(err) => {
                    log::warn!("ignoring unsafe history path for {}: {err:#}", entry.id);
                    None
                }
            }
        });
        resolved.unwrap_or_else(|| self.dir.join(".invalid-history-entry"))
    }

    pub fn pin_source(&self, entry: &HistoryEntry) -> (PathBuf, f32) {
        if entry.kind.is_media() {
            // Animations and videos are pinned as their first-frame still.
            (self.thumbnail_path(entry), 1.0)
        } else {
            (self.file_path(entry), entry.scale_factor)
        }
    }

    fn limits(cx: &App) -> Option<Limits> {
        let config = &AppSettings::get(cx).history;
        // `0` means "keep every capture"; the store expresses that as an
        // unbounded count limit rather than a special case of its own.
        let max_items = if config.max_items == 0 {
            usize::MAX
        } else {
            config.max_items
        };
        config.enabled.then(|| Limits::new(max_items, u64::MAX))
    }

    /// Track enable/disable transitions so work started before history was
    /// disabled cannot reappear if the setting is re-enabled before it finishes.
    fn sync_history_enabled(&mut self, cx: &App) -> bool {
        let enabled = AppSettings::get(cx).history.enabled;
        let changed = self.history_enabled && !enabled;
        if changed {
            self.invalidate_pending();
            log::info!("history disabled; invalidating pending inserts");
        }
        self.history_enabled = enabled;
        changed
    }

    fn invalidate_pending(&mut self) {
        self.insert_epoch = self.insert_epoch.wrapping_add(1);
        self.generation = self.generation.wrapping_add(1);
    }

    fn current_limits(&mut self, cx: &App) -> Option<Limits> {
        self.sync_history_enabled(cx);
        Self::limits(cx)
    }

    pub fn can_record(&mut self, cx: &App) -> bool {
        self.current_limits(cx).is_some() && self.history.is_some()
    }

    /// Store the same composed pixels as Copy and Save, including HDR originals.
    pub fn add_image(
        &mut self,
        composition: Arc<ExportComposition>,
        scale_factor: f32,
        ocr_text: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.add_image_returning_path(composition, scale_factor, ocr_text, cx)
            .detach();
    }

    /// Store the same composed pixels as Copy and Save, returning the committed
    /// history file path once inserted (or `None` when history is disabled/stale).
    pub fn add_image_returning_path(
        &mut self,
        composition: Arc<ExportComposition>,
        scale_factor: f32,
        ocr_text: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<PathBuf>>> {
        if !self.can_record(cx) {
            return Task::ready(Ok(None));
        }
        let epoch = self.pending_insert();
        let dir = self.dir.clone();
        let task = cx.background_spawn(async move {
            let image = composition.sdr_preview().map_err(anyhow::Error::msg)?;
            let (width, height) = composition.dimensions();
            if composition.has_hdr_original() {
                log::info!("history: storing shared HDR original (16-bit BT.2020/PQ)");
                let png = composition.png().map_err(anyhow::Error::msg)?;
                NewEntry::image_hdr(&dir, &png, &image, scale_factor, ocr_text)
            } else {
                log::info!("history: storing composed SDR original");
                NewEntry::image_from_png(
                    &dir,
                    width,
                    height,
                    |path| composition.write_png(path).map_err(anyhow::Error::msg),
                    &image,
                    scale_factor,
                    ocr_text,
                )
            }
        });
        self.insert_returning_path(task, epoch, cx)
    }

    /// The returned task finishes once `path` has been copied, so the caller
    /// may move or delete it afterwards.
    pub fn add_recording(
        &mut self,
        path: PathBuf,
        kind: EntryKind,
        preview: RgbaImage,
        scale_factor: f32,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        if self.current_limits(cx).is_none() || self.history.is_none() {
            return Task::ready(());
        }
        let epoch = self.pending_insert();
        let dir = self.dir.clone();
        let task = cx.background_spawn(async move {
            NewEntry::file(&dir, &path, kind, &preview, scale_factor)
        });
        self.insert_when_ready(task, epoch, cx)
    }

    fn insert_when_ready(
        &mut self,
        task: Task<Result<NewEntry>>,
        epoch: u64,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let task = self.insert_returning_path(task, epoch, cx);
        cx.spawn(async move |_, _| {
            let _ = task.await;
        })
    }

    fn insert_returning_path(
        &mut self,
        task: Task<Result<NewEntry>>,
        epoch: u64,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<PathBuf>>> {
        cx.spawn(async move |this, cx| {
            let entry = task.await;
            this.update(cx, |this, cx| {
                this.sync_history_enabled(cx);
                let out = this.commit(entry, epoch, Self::limits(cx));
                cx.notify();
                out
            })
            .unwrap_or(Ok(None))
        })
    }

    /// The epoch that a new insert must still match when it lands.
    fn pending_insert(&self) -> u64 {
        self.insert_epoch
    }

    /// Inserts a prepared entry, or deletes its files when the insert is stale.
    fn commit(
        &mut self,
        entry: Result<NewEntry>,
        epoch: u64,
        limits: Option<Limits>,
    ) -> Result<Option<PathBuf>> {
        match entry {
            Ok(entry)
                if insertion_is_current(
                    epoch,
                    self.insert_epoch,
                    self.history.is_some(),
                    limits,
                ) =>
            {
                let limits = limits.expect("limits checked above");
                let file_path = self.safe_entry_path(entry.entry(), false);
                let inserted = if let Some(history) = self.history.as_mut() {
                    history.insert(entry, limits).map(|_| ())
                } else {
                    Ok(())
                };
                self.generation = self.generation.wrapping_add(1);
                match inserted {
                    Ok(()) => Ok(Some(file_path)),
                    Err(err) => {
                        log::error!("failed to add history entry: {err:#}");
                        Ok(None)
                    }
                }
            }
            Ok(entry) => {
                log::info!(
                    "discarding stale history entry {} (task epoch {epoch}, current {})",
                    entry.entry().id,
                    self.insert_epoch
                );
                if let Some(history) = self.history.as_ref() {
                    history.delete_files(entry.entry());
                }
                Ok(None)
            }
            Err(err) => {
                log::error!("failed to prepare history entry: {err:#}");
                Err(err)
            }
        }
    }

    pub fn remove(&mut self, id: &str, cx: &mut Context<Self>) {
        self.sync_history_enabled(cx);
        let removed = match self.history.as_mut() {
            Some(history) => history.remove(id),
            None => Ok(None),
        };
        match removed {
            Ok(Some(_)) | Ok(None) => {}
            Err(err) => log::error!("failed to delete history entry: {err:#}"),
        }
        self.generation = self.generation.wrapping_add(1);
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.sync_history_enabled(cx);
        // Clear invalidates outstanding work even if the index write fails: a
        // task started before the user's clear must never reappear afterwards.
        self.invalidate_pending();
        if let Some(history) = self.history.as_mut()
            && let Err(err) = history.clear()
        {
            log::error!("failed to clear history: {err:#}");
        }
        cx.notify();
    }

    pub fn enforce_limits(&mut self, cx: &mut Context<Self>) {
        let Some(limits) = self.current_limits(cx) else {
            return;
        };
        if let Some(history) = self.history.as_mut() {
            match history.prune(limits) {
                Ok(pruned) if !pruned.is_empty() => {
                    log::info!("pruned {} history entries", pruned.len());
                    self.generation = self.generation.wrapping_add(1);
                    cx.notify();
                }
                Ok(_) => {}
                Err(err) => log::error!("failed to prune history: {err:#}"),
            }
        }
    }
}

fn insertion_is_current(
    epoch: u64,
    current_epoch: u64,
    history_available: bool,
    limits: Option<Limits>,
) -> bool {
    epoch == current_epoch && history_available && limits.is_some()
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let bytes = bytes as f64;
    if bytes < KB {
        format!("{bytes} B")
    } else if bytes < KB * KB {
        format!("{:.0} KB", bytes / KB)
    } else {
        format!("{:.1} MB", bytes / KB / KB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_insert_requires_current_epoch_and_enabled_history() {
        let limits = Limits::new(10, u64::MAX);
        assert!(insertion_is_current(0, 0, true, Some(limits)));
        assert!(!insertion_is_current(0, 1, true, Some(limits)));
        assert!(!insertion_is_current(0, 0, false, Some(limits)));
        // Disabled history must never fall back to an unlimited insert.
        assert!(!insertion_is_current(0, 0, true, None));
    }

    fn temp_store(tag: &str) -> (HistoryStore, PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("screencoat-history-store-{tag}-{nanos}"));
        (HistoryStore::open(dir.clone(), true), dir)
    }

    fn prepared(dir: &Path) -> NewEntry {
        NewEntry::image(dir, &RgbaImage::new(2, 2), 1.0, None).unwrap()
    }

    #[test]
    fn an_insert_keeps_another_insert_that_is_still_in_flight() {
        let (mut store, dir) = temp_store("overlap");
        let limits = Some(Limits::new(10, u64::MAX));
        // A recording starts its copy, then a quick screenshot starts and lands first.
        let slow = store.pending_insert();
        let quick = store.pending_insert();
        let slow_entry = prepared(&dir);
        let slow_file = store.file_path(slow_entry.entry());
        let quick_path = store.commit(Ok(prepared(&dir)), quick, limits).unwrap();
        let slow_path = store.commit(Ok(slow_entry), slow, limits).unwrap();
        assert!(quick_path.is_some());
        assert_eq!(slow_path, Some(slow_file.clone()));
        assert!(slow_file.exists());
        assert_eq!(store.len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clearing_history_discards_an_insert_that_is_still_in_flight() {
        let (mut store, dir) = temp_store("clear");
        let limits = Some(Limits::new(10, u64::MAX));
        let pending = store.pending_insert();
        let entry = prepared(&dir);
        let file = store.file_path(entry.entry());
        // `clear` and disabling history both invalidate pending inserts.
        store.invalidate_pending();
        assert_eq!(store.commit(Ok(entry), pending, limits).unwrap(), None);
        assert!(!file.exists());
        assert_eq!(store.len(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
