use super::*;

impl Controller {
    pub fn reset_ocr_engine(&mut self) {
        self.ocr_engine_revision = self.ocr_engine_revision.wrapping_add(1);
        self.ocr_engine = None;
    }

    /// Prewarms the OCR backend in the background, paying Vision's one-time
    /// model compilation cost on its first call.
    #[cfg(target_os = "macos")]
    pub fn prewarm_ocr(&mut self, cx: &mut Context<Self>) {
        if self.ocr_engine.is_some() {
            return;
        }
        let options = OcrOptions::default().with_languages(settings_view::ocr_languages(
            &AppSettings::get(cx).ocr.language,
        ));
        let revision = self.ocr_engine_revision;
        cx.spawn(async move |this, cx| {
            let engine = cx
                .background_spawn(async move {
                    let engine = screencoat_ocr::engine_with(&options)?;
                    engine.prewarm()?;
                    Ok::<_, anyhow::Error>(engine)
                })
                .await;
            match engine {
                Ok(engine) => {
                    this.update(cx, |this, _| {
                        if this.ocr_engine_revision == revision {
                            this.ocr_engine.get_or_insert(Arc::from(engine));
                        }
                    })
                    .ok();
                }
                Err(err) => log::warn!("OCR prewarm failed: {err:#}"),
            }
        })
        .detach();
    }

    pub(super) fn recognize(&mut self, captured: Captured, cx: &mut Context<Self>) {
        self.last_capture = Some(captured.clone());
        let Captured {
            clean_sdr,
            composition,
            scale,
            ..
        } = captured;
        self.ocr = OcrState::Running;
        let revision = self.begin_ocr_attempt();
        let pending = self.begin_pending_copy();
        let copy_serial = pending.serial;
        self.open_panel(Panel::Ocr, cx);
        let engine = self.ocr_engine.clone();
        let options = OcrOptions::default().with_languages(settings_view::ocr_languages(
            &AppSettings::get(cx).ocr.language,
        ));
        let engine_revision = self.ocr_engine_revision;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let engine: Arc<dyn OcrEngine> = match engine {
                        Some(engine) => engine,
                        None => Arc::from(screencoat_ocr::engine_with(&options)?),
                    };
                    let blocks = screencoat_ocr::recognize_rows(
                        engine.as_ref(),
                        clean_sdr.width(),
                        clean_sdr.height(),
                        |start, rows| clean_sdr.read_rows(start, rows),
                    )?;
                    Ok::<_, anyhow::Error>((engine, blocks))
                })
                .await;
            this.update(cx, |this, cx| {
                if !this.accept_ocr_result(revision) {
                    // Superseded (or already completed): no history, clipboard,
                    // or OCR panel update for the stale attempt.
                    return;
                }
                let text = result
                    .as_ref()
                    .ok()
                    .map(|(_, blocks)| screencoat_ocr::blocks_to_text(blocks));
                HistoryStore::global(cx).update(cx, |history, cx| {
                    history.add_image(composition, scale, text.clone(), cx)
                });
                this.ocr = match result {
                    Ok((engine, _)) => {
                        let name = engine.name();
                        if this.ocr_engine_revision == engine_revision {
                            this.ocr_engine = Some(engine);
                        }
                        let text: SharedString = text.unwrap_or_default().into();
                        if !text.is_empty() && this.can_publish(pending) {
                            match clipboard::write_text(&text, pending.revision, cx) {
                                Ok(()) => this.release_clipboard_file(copy_serial),
                                Err(err) => log::warn!("OCR clipboard write failed: {err:#}"),
                            }
                        }
                        OcrState::Done { text, engine: name }
                    }
                    Err(err) => OcrState::Failed(format!("{err:#}").into()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
