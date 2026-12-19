use super::*;

impl ClipboardPayload {
    fn prepare(
        composition: &ExportComposition,
        dir: &std::path::Path,
        history: Result<Option<PathBuf>>,
    ) -> Result<Self, String> {
        if composition.clipboard_uses_file() {
            let history = history.unwrap_or_else(|err| {
                log::warn!("copy: history failed, encoding clipboard PNG: {err:#}");
                None
            });
            log::info!("copy: clipboard temp SDR PNG file reference");
            let path = composition.write_clipboard_png(dir, history.as_deref())?;
            return Ok(Self::ManagedFile(PendingFile::new(path)));
        }
        if composition.has_hdr_original() {
            log::info!("copy: clipboard HDR PNG (16-bit BT.2020/PQ)");
        } else {
            log::info!("copy: clipboard composed SDR PNG");
        }
        Ok(Self::Image(clipboard::ClipboardImage::screenshot(
            composition.png()?,
            composition,
        )))
    }
}

impl Controller {
    pub(crate) fn begin_pending_copy(&mut self) -> PendingCopy {
        PendingCopy {
            serial: self.next_copy_serial(),
            revision: clipboard::revision(),
        }
    }

    pub(super) fn can_publish(&self, pending: PendingCopy) -> bool {
        let current = pending.current(self.copy_serial, clipboard::revision());
        if !current {
            log::info!("copy: skipped because the clipboard changed");
        }
        current
    }

    pub(crate) fn finish_history_copy(
        &mut self,
        pending: PendingCopy,
        image: anyhow::Result<clipboard::ClipboardImage>,
        cx: &mut Context<Self>,
    ) {
        if !self.can_publish(pending) {
            return;
        }
        let message = match image.and_then(|image| image.write(pending.revision, cx)) {
            Ok(()) => {
                self.release_clipboard_file(pending.serial);
                t!("history.copied").to_string()
            }
            Err(err) => {
                log::error!("history copy failed: {err:#}");
                t!("history.copy_failed", error = err).to_string()
            }
        };
        self.inform(message.clone(), cx);
        self.notify_panel(Panel::History, message, cx);
    }

    pub(crate) fn copy_text(&mut self, text: &str, cx: &App) -> anyhow::Result<()> {
        let serial = self.next_copy_serial();
        clipboard::write_text(text, None, cx)?;
        self.release_clipboard_file(serial);
        Ok(())
    }

    pub(super) fn release_clipboard_file(&mut self, serial: OperationToken) {
        if let Some(path) = self.clear_clipboard_file(serial) {
            clipboard::remove_clipboard_file(&path);
        }
    }

    pub(crate) fn copy_history_file(
        &mut self,
        path: &Path,
        cx: &App,
    ) -> anyhow::Result<clipboard::FileCopy> {
        let serial = self.next_copy_serial();
        let kind = clipboard::copy_file_reference(path, None, cx)?;
        self.release_clipboard_file(serial);
        Ok(kind)
    }

    /// One ordering across all capture, pin, editor and history windows.
    pub(crate) fn next_copy_serial(&mut self) -> OperationToken {
        self.copy_serial.advance()
    }

    pub(super) fn copy_is_current(&self, serial: OperationToken) -> bool {
        self.copy_serial == serial
    }

    pub(super) fn clear_clipboard_file(&mut self, serial: OperationToken) -> Option<PathBuf> {
        self.copy_is_current(serial)
            .then(|| self.clipboard_file.take())
            .flatten()
    }

    pub(super) fn replace_clipboard_file(
        &mut self,
        serial: OperationToken,
        path: PathBuf,
    ) -> Option<PathBuf> {
        if !self.copy_is_current(serial) {
            return None;
        }
        self.clipboard_file.replace(path)
    }

    pub(super) fn remember_and_copy(
        &mut self,
        captured: Captured,
        editor: Option<WeakEntity<ImageEditorView>>,
        cx: &mut Context<Self>,
    ) {
        if captured.composition.clipboard_uses_file() {
            self.last_capture = Some(captured.clone());
            let history_task = HistoryStore::global(cx).update(cx, |history, cx| {
                history.can_record(cx).then(|| {
                    history.add_image_returning_path(
                        captured.composition.clone(),
                        captured.scale,
                        None,
                        cx,
                    )
                })
            });
            self.copy_image_inner(captured, history_task, editor, cx);
        } else {
            self.remember(&captured, cx);
            self.copy_image_inner(captured, None, editor, cx);
        }
    }

    pub(crate) fn copy_image(&mut self, captured: Captured, cx: &mut Context<Self>) {
        self.copy_image_inner(captured, None, None, cx);
    }

    fn copy_image_inner(
        &mut self,
        captured: Captured,
        history_task: Option<Task<Result<Option<PathBuf>>>>,
        editor: Option<WeakEntity<ImageEditorView>>,
        cx: &mut Context<Self>,
    ) {
        let busy = self.begin_busy(Busy::Encoding);
        let pending = self.begin_pending_copy();
        let copy_serial = pending.serial;
        let (width, height) = captured.clean_sdr.dimensions();
        let started = Instant::now();
        let clipboard_dir = clipboard::temp_clipboard_dir();
        cx.spawn(async move |this, cx| {
            let encoded = Instant::now();
            let history = match history_task {
                Some(task) => task.await,
                None => Ok(None),
            };
            let payload = cx.background_spawn(async move {
                let started = Instant::now();
                let result = ClipboardPayload::prepare(&captured.composition, &clipboard_dir, history);
                log::info!(target: "timing", "copy: {width}x{height} clipboard preparation {:.1} ms", ms(started.elapsed()));
                result
            }).await;
            let encode = encoded.elapsed();
            this.update(cx, |this, cx| {
                if !this.can_publish(pending) {
                    this.finish_still_export(busy, cx);
                    return;
                }
                let writing = Instant::now();
                let result = payload.and_then(|payload| {
                    payload.publish(pending.revision, cx).map_err(|error| format!("{error:#}"))
                });
                let message = match result {
                    Ok((outcome, backing)) => {
                        let previous = match backing {
                            Some(path) => this.replace_clipboard_file(copy_serial, path),
                            None => this.clear_clipboard_file(copy_serial),
                        };
                        if let Some(path) = previous {
                            clipboard::remove_clipboard_file(&path);
                        }
                        log::info!(
                            target: "timing",
                            "copy: clipboard filled as {outcome:?} {:.1} ms after the command (worker result at {:.1} ms), write {:.1} ms",
                            ms(started.elapsed()),
                            ms(encode),
                            ms(writing.elapsed())
                        );
                        let message = outcome.message(width, height);
                        this.inform(message.clone(), cx);
                        message
                    }
                    Err(err) => {
                        let message = t!("controller.copy_failed", error = err).to_string();
                        this.fail(message.clone(), cx);
                        message
                    }
                };
                if let Some(editor) = editor {
                    editor.update(cx, |view, cx| view.show_toast(message, cx)).ok();
                }
                this.finish_still_export(busy, cx);
            })
            .ok();
            log::debug!(target: "timing", "copy command handled in {:.1} ms", ms(started.elapsed()));
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_error_still_prepares_a_temporary_png() {
        let pixels = RgbaImage::from_pixel(8, 16, image::Rgba([1, 2, 3, 255]));
        let disk = snapit_capture::DiskImage::from_image(&pixels).unwrap();
        let capture = Captured::from_parts(
            ImageSource::Disk(Arc::new(disk)),
            None,
            1.0,
            None,
            WatermarkSpec::default(),
        );
        let dir = std::env::temp_dir().join(format!("snapit-fallback-{}", std::process::id()));
        let payload = ClipboardPayload::prepare(
            &capture.composition,
            &dir,
            Err(anyhow::anyhow!("history unavailable")),
        )
        .unwrap();
        let ClipboardPayload::ManagedFile(file) = payload else {
            panic!("expected temporary PNG")
        };
        let path = file.path().to_owned();
        assert_eq!(image::open(&path).unwrap().to_rgba8(), pixels);
        drop(file);
        assert!(!path.exists());
        std::fs::remove_dir(dir).unwrap();
    }
}
