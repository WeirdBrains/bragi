//! Settings, Your voices: the clone-voice screen. Stored voices live on your inference nodes
//! (Ymir's `/ymir/voices/1`); this device keeps no copy. Add one (record, or a WAV by its path,
//! what is said in it, a name and the node's consent statement: your own voice only), then
//! rename, disable and enable, delete (asked first) and preview it. The core does the work
//! (`bragi_core::stored_voices`); the same flow as the Flutter app.

use bragi_core::stored_voices::{NewStoredVoice, StoredVoice, StoredVoices, probe_wav};

use super::*;

/// What the card shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    List,
    Add,
    Rename(String, String),
    Delete(String, String),
    /// Enabling again asks for consent again.
    Enable(String, String),
}

#[derive(Default)]
pub(super) struct Voices {
    pub open: bool,
    pub list: Option<StoredVoices>,
    pub loading: bool,
    pub busy: bool,
    pub mode: Mode,
    pub error: Option<String>,
    pub note: Option<String>,
    /// The clip to add, and what it is (or why it can't be used).
    pub clip: Option<Vec<u8>>,
    pub clip_note: Option<(bool, String)>,
    pub own_voice: bool,
    pub recorder: Option<crate::record::Recorder>,
}

/// What a clip is against the node's limits: `(usable, sentence)`.
pub(super) fn clip_note(audio: &[u8], l: Option<&StoredVoices>) -> (bool, String) {
    match probe_wav(audio) {
        Err(e) => (false, e.message),
        Ok((rate, channels, _, ms)) => {
            let max_s = l.map_or(0, |l| l.max_reference_seconds);
            let max_b = l.map_or(0, |l| l.max_reference_bytes);
            if max_s > 0 && ms > u64::from(max_s) * 1000 {
                (false, format!("The clip is {:.1} s; this node keeps up to {max_s} s.", ms as f64 / 1000.0))
            } else if max_b > 0 && audio.len() as u64 > max_b {
                (false, format!("The clip is {} KB; this node keeps up to {} KB.", audio.len() / 1024, max_b / 1024))
            } else {
                let ch = if channels == 1 { "mono".to_string() } else { format!("{channels} channels") };
                (true, format!("Clip: {:.1} s, {rate} Hz, {ch}.", ms as f64 / 1000.0))
            }
        }
    }
}

/// The note under a voice's name.
pub(super) fn voice_note(v: &StoredVoice) -> String {
    let mut parts = vec![format!("{:.1} s", v.duration_ms as f64 / 1000.0), if v.has_ref_text { "transcript" } else { "no transcript" }.to_string()];
    if v.use_count > 0 {
        parts.push(format!("used {} times", v.use_count));
    }
    if !v.enabled {
        parts.push("disabled".into());
    }
    let details = parts.join(" · ");
    if v.description.is_empty() { details } else { format!("{} · {details}", v.description) }
}

impl BragiView {
    pub fn open_stored_voices(&mut self, open: bool, cx: &mut Context<Self>) {
        self.voices.open = open;
        self.voices.mode = Mode::List;
        if open {
            self.voices.note = None;
            self.voices_reload(cx);
        } else if let Some(r) = self.voices.recorder.take() {
            drop(r.stop());
        }
        cx.notify();
    }

    pub fn voices_reload(&mut self, cx: &mut Context<Self>) {
        let core = self.core.clone();
        self.voices.loading = true;
        let job = self.core.handle().spawn(async move { core.stored_voices().await });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let r = job.await;
            let _ = this.update(cx, |v, cx| {
                v.voices.loading = false;
                match r {
                    Ok(Ok(l)) => {
                        v.voices.list = Some(l);
                        v.voices.error = None;
                    }
                    Ok(Err(e)) => v.voices.error = Some(e.message),
                    Err(e) => v.voices.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Runs one change on the node, then shows its sentence and the list again.
    fn voices_change(&mut self, job: tokio::task::JoinHandle<bragi_core::Result<String>>, cx: &mut Context<Self>) {
        self.voices.busy = true;
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let r = job.await;
            let _ = this.update(cx, |v, cx| {
                v.voices.busy = false;
                match r {
                    Ok(Ok(note)) => {
                        v.voices.note = Some(note);
                        v.voices.error = None;
                        v.voices.mode = Mode::List;
                        v.voices.clip = None;
                        v.voices.clip_note = None;
                        v.voices.own_voice = false;
                        v.voices_reload(cx);
                    }
                    Ok(Err(e)) => v.voices.error = Some(e.message),
                    Err(e) => v.voices.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn voices_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        match &mode {
            Mode::Add => {
                self.voice_name.update(cx, |i, cx| i.set_text("", cx));
                self.voice_text.update(cx, |i, cx| i.set_text("", cx));
                self.voice_path.update(cx, |i, cx| i.set_text("", cx));
                self.voices.clip = None;
                self.voices.clip_note = None;
                self.voices.own_voice = false;
            }
            Mode::Rename(_, name) => self.voice_name.update(cx, |i, cx| i.set_text(name, cx)),
            Mode::Enable(..) => self.voices.own_voice = false,
            _ => {}
        }
        self.voices.error = None;
        self.voices.mode = mode;
        cx.notify();
    }

    pub(super) fn voices_take(&mut self, audio: Vec<u8>, cx: &mut Context<Self>) {
        self.voices.clip_note = Some(clip_note(&audio, self.voices.list.as_ref()));
        self.voices.clip = Some(audio);
        cx.notify();
    }

    /// Record, or stop: the take is the clip to add.
    pub fn voices_record(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = self.voices.recorder.take() {
            let take = r.stop();
            if take.is_empty() {
                self.voices.error = Some("Nothing was recorded.".into());
                return cx.notify();
            }
            return self.voices_take(take.wav(), cx);
        }
        match crate::record::Recorder::start() {
            Ok(r) => {
                self.voices.recorder = Some(r);
                self.voices.error = None;
                cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_millis(250)).await;
                        let go = this
                            .update(cx, |v, cx| {
                                cx.notify();
                                v.voices.recorder.is_some()
                            })
                            .unwrap_or(false);
                        if !go {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(e) => self.voices.error = Some(e),
        }
        cx.notify();
    }

    /// Reads the WAV at the typed path.
    pub fn voices_load_path(&mut self, cx: &mut Context<Self>) {
        let path = self.voice_path.read(cx).text().trim().to_string();
        if path.is_empty() {
            return;
        }
        match std::fs::read(&path) {
            Ok(b) => self.voices_take(b, cx),
            Err(e) => {
                self.voices.error = Some(format!("{path}: {e}"));
                cx.notify();
            }
        }
    }

    pub(super) fn voices_can_store(&self, cx: &App) -> bool {
        self.voices.clip_note.as_ref().is_some_and(|(ok, _)| *ok)
            && self.voices.own_voice
            && self.voices.recorder.is_none()
            && !self.voices.busy
            && !self.voice_name.read(cx).text().trim().is_empty()
    }

    pub fn voices_store(&mut self, cx: &mut Context<Self>) {
        if !self.voices_can_store(cx) {
            return;
        }
        let Some(audio) = self.voices.clip.clone() else { return };
        let text = self.voice_text.read(cx).text().trim().to_string();
        let new = NewStoredVoice {
            name: self.voice_name.read(cx).text().trim().to_string(),
            description: None,
            ref_text: (!text.is_empty()).then_some(text),
            audio,
            own_voice: self.voices.own_voice,
            statement_version: self.voices.list.as_ref().map_or(0, |l| l.consent_version),
        };
        let core = self.core.clone();
        let job = self.core.handle().spawn(async move { core.add_stored_voice(new).await.map(|v| format!("Stored {}.", v.name)) });
        self.voices_change(job, cx);
    }

    pub fn voices_rename(&mut self, cx: &mut Context<Self>) {
        let Mode::Rename(id, _) = self.voices.mode.clone() else { return };
        let name = self.voice_name.read(cx).text().trim().to_string();
        let core = self.core.clone();
        let job = self.core.handle().spawn(async move { core.rename_stored_voice(&id, &name).await.map(|v| format!("Renamed to {}.", v.name)) });
        self.voices_change(job, cx);
    }

    pub fn voices_disable(&mut self, id: &str, cx: &mut Context<Self>) {
        let (core, id) = (self.core.clone(), id.to_string());
        let job = self.core.handle().spawn(async move {
            core.disable_stored_voice(&id).await.map(|v| format!("{} is disabled: nothing speaks with it until you enable it.", v.name))
        });
        self.voices_change(job, cx);
    }

    pub fn voices_enable(&mut self, cx: &mut Context<Self>) {
        let Mode::Enable(id, _) = self.voices.mode.clone() else { return };
        if !self.voices.own_voice {
            return;
        }
        let version = self.voices.list.as_ref().map_or(0, |l| l.consent_version);
        let core = self.core.clone();
        let job =
            self.core.handle().spawn(async move { core.enable_stored_voice(&id, true, version).await.map(|v| format!("{} is enabled.", v.name)) });
        self.voices_change(job, cx);
    }

    pub fn voices_delete(&mut self, cx: &mut Context<Self>) {
        let Mode::Delete(id, _) = self.voices.mode.clone() else { return };
        let core = self.core.clone();
        let job = self.core.handle().spawn(async move { core.delete_stored_voice(&id, true).await });
        self.voices_change(job, cx);
    }

    /// A short sample spoken with the voice, on the app's player.
    pub fn voices_preview(&mut self, id: &str, name: &str, cx: &mut Context<Self>) {
        let key = format!("stored-voice:{id}");
        self.deck.start("stored-voices", &key);
        self.player = None;
        self.voices.note = Some(format!("Speaking a sample with {name}…"));
        self.voices.error = None;
        let (core, id, name) = (self.core.clone(), id.to_string(), name.to_string());
        let job = self.core.handle().spawn(async move {
            let s = core.preview_stored_voice(&id, None, None).await?;
            let file = s.file_name("preview");
            let model = s.model.clone();
            Ok::<_, bragi_core::CoreError>((bragi_core::audio::decode(s.audio, &file)?, model))
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let r = job.await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(Ok((pcm, model))) => {
                        if v.deck.is("stored-voices", &key) {
                            v.player = Some(crate::audio::Player::open("stored-voices", &key, pcm));
                            v.tick_audio(cx);
                        }
                        v.voices.note = Some(format!("Playing a sample of {name} ({model})."));
                    }
                    Ok(Err(e)) => {
                        v.deck.stop();
                        v.voices.note = None;
                        v.voices.error = Some(e.message);
                    }
                    Err(e) => {
                        v.deck.stop();
                        v.voices.note = None;
                        v.voices.error = Some(e.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The Settings row that opens the card.
    pub(super) fn stored_voices_section(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = self.theme;
        div().flex().flex_col().gap(px(8.)).child(div().text_size(px(11.)).text_color(rgb(t.text_secondary)).child("YOUR VOICES")).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.))
                .p(px(12.))
                .rounded(px(8.))
                .bg(rgb(t.surface))
                .child(
                    div().flex_1().flex().flex_col().child(div().text_size(px(14.)).child("Your voices")).child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(t.text_secondary))
                            .child("Clone your own voice for speech. Kept on your inference nodes, not on this device."),
                    ),
                )
                .child(self.button("open-stored-voices", "Open", false).on_click(cx.listener(|v, _, _, cx| v.open_stored_voices(true, cx)))),
        )
    }

    fn voices_footer(&self, t: Theme) -> Vec<gpui::AnyElement> {
        let mut out = Vec::new();
        if let Some(n) = &self.voices.note {
            out.push(div().id("voices-note").text_size(px(12.)).text_color(rgb(t.success)).child(n.clone()).into_any_element());
        }
        if let Some(e) = &self.voices.error {
            out.push(div().id("voices-error").text_size(px(12.)).text_color(rgb(t.error)).child(e.clone()).into_any_element());
        }
        out
    }

    pub(super) fn stored_voices_overlay(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.voices.open {
            return None;
        }
        let t = self.theme;
        let small = |s: String| div().text_size(px(12.)).text_color(rgb(t.text_secondary)).child(s);
        let row_end = || div().flex().flex_row().gap(px(8.)).justify_end();
        let card = match self.voices.mode.clone() {
            Mode::List => {
                let mut c = self.card("Your voices");
                match &self.voices.list {
                    None if self.voices.loading => c = c.child(small("Asking your inference nodes…".into())),
                    None => {}
                    Some(l) if !l.ready() => {
                        c =
                            c.child(div().id("voices-unavailable").text_size(px(13.)).child(
                                l.reason.clone().unwrap_or_else(|| format!("None of your inference nodes keeps voices right now ({}).", l.store)),
                            ))
                    }
                    Some(l) => {
                        c = c.child(small(format!(
                            "{} of {} voices, on {}. They stay on your inference nodes; this device keeps no copy.",
                            l.voices.len(),
                            l.max_voices,
                            l.node
                        )));
                        if l.voices.is_empty() {
                            c = c.child(
                                div().text_size(px(13.)).child("No voices yet. Add your own: a few seconds of you speaking, and what you said."),
                            );
                        }
                        let mut list = div().id("voices-list").flex().flex_col().gap(px(6.)).overflow_y_scroll().max_h(px(360.));
                        for (i, voice) in l.voices.iter().enumerate() {
                            let (id, name) = (voice.id.clone(), voice.name.clone());
                            let mut r = div().flex().flex_row().items_center().gap(px(6.)).p(px(8.)).rounded(px(6.)).bg(rgb(t.background)).child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_size(px(14.)).child(voice.name.clone()))
                                    .child(small(voice_note(voice))),
                            );
                            if voice.enabled {
                                let (pid, pname) = (id.clone(), name.clone());
                                r = r.child(
                                    self.button(SharedString::from(format!("voice-preview-{i}")), "Preview", false)
                                        .on_click(cx.listener(move |v, _, _, cx| v.voices_preview(&pid, &pname, cx))),
                                );
                            }
                            let (rid, rname) = (id.clone(), name.clone());
                            r = r.child(
                                self.button(SharedString::from(format!("voice-rename-{i}")), "Rename", false)
                                    .on_click(cx.listener(move |v, _, _, cx| v.voices_mode(Mode::Rename(rid.clone(), rname.clone()), cx))),
                            );
                            r = if voice.enabled {
                                let did = id.clone();
                                r.child(
                                    self.button(SharedString::from(format!("voice-disable-{i}")), "Disable", false)
                                        .on_click(cx.listener(move |v, _, _, cx| v.voices_disable(&did, cx))),
                                )
                            } else {
                                let (eid, ename) = (id.clone(), name.clone());
                                r.child(
                                    self.button(SharedString::from(format!("voice-enable-{i}")), "Enable", false)
                                        .on_click(cx.listener(move |v, _, _, cx| v.voices_mode(Mode::Enable(eid.clone(), ename.clone()), cx))),
                                )
                            };
                            r = r.child(
                                self.button(SharedString::from(format!("voice-delete-{i}")), "Delete", false)
                                    .on_click(cx.listener(move |v, _, _, cx| v.voices_mode(Mode::Delete(id.clone(), name.clone()), cx))),
                            );
                            list = list.child(r);
                        }
                        c = c.child(list);
                    }
                }
                let can_add = self.voices.list.as_ref().is_some_and(|l| l.ready() && (l.max_voices == 0 || (l.voices.len() as u64) < l.max_voices));
                let mut actions = row_end()
                    .child(self.button("voices-refresh", "Refresh", false).on_click(cx.listener(|v, _, _, cx| v.voices_reload(cx))))
                    .child(self.button("voices-close", "Close", false).on_click(cx.listener(|v, _, _, cx| v.open_stored_voices(false, cx))));
                if can_add {
                    actions = actions
                        .child(self.button("add-voice", "Add your voice", true).on_click(cx.listener(|v, _, _, cx| v.voices_mode(Mode::Add, cx))));
                }
                c.children(self.voices_footer(t)).child(actions)
            }
            Mode::Add => {
                let l = self.voices.list.clone().unwrap_or_default();
                let rec_label = match &self.voices.recorder {
                    Some(r) => format!("Stop · {}", r.status().0),
                    None if self.voices.clip.is_some() => "Record again".into(),
                    None => "Record".into(),
                };
                let mut c = self
                    .card("Add your voice")
                    .child(small(format!(
                        "Record {} of you speaking clearly, or give the path of a WAV. It is sent to {} and kept there, encrypted; not on this device.",
                        if l.max_reference_seconds > 0 { format!("up to {} s", l.max_reference_seconds) } else { "a few seconds".into() },
                        if l.node.is_empty() { "your inference node".into() } else { l.node.clone() },
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                self.button("voice-record", rec_label, self.voices.recorder.is_some())
                                    .on_click(cx.listener(|v, _, _, cx| v.voices_record(cx))),
                            )
                            .child(div().flex_1().child(self.field(&self.voice_path)))
                            .child(self.button("voice-load", "Use file", false).on_click(cx.listener(|v, _, _, cx| v.voices_load_path(cx)))),
                    );
                if let Some((ok, note)) = &self.voices.clip_note {
                    c = c.child(div().id("voice-clip").text_size(px(12.)).text_color(rgb(if *ok { t.success } else { t.error })).child(note.clone()));
                }
                c = c
                    .child(small(
                        "What you say in the clip, word for word (some speech models need it to clone a voice; all do better with it)".into(),
                    ))
                    .child(self.field(&self.voice_text))
                    .child(small("Name".into()))
                    .child(self.field(&self.voice_name))
                    .child(
                        div()
                            .id("voice-consent")
                            .flex()
                            .flex_row()
                            .gap(px(8.))
                            .cursor_pointer()
                            .child(div().text_size(px(13.)).child(if self.voices.own_voice { "☑" } else { "☐" }))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_size(px(13.)).child("This is my own voice"))
                                    .child(small(l.consent_text.clone())),
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.voices.own_voice = !v.voices.own_voice;
                                cx.notify();
                            })),
                    )
                    .child(small("Only your own voice can be stored. Your linked devices can speak with it; guests can't.".into()));
                let can = self.voices_can_store(cx);
                c.children(self.voices_footer(t)).child(
                    row_end()
                        .child(self.button("voice-add-cancel", "Cancel", false).on_click(cx.listener(|v, _, _, cx| v.voices_mode(Mode::List, cx))))
                        .child(
                            self.button("voice-save", if self.voices.busy { "Storing…" } else { "Store voice" }, can)
                                .opacity(if can { 1.0 } else { 0.5 })
                                .on_click(cx.listener(|v, _, _, cx| v.voices_store(cx))),
                        ),
                )
            }
            Mode::Rename(_, name) => self.card(&format!("Rename {name}")).child(self.field(&self.voice_name)).children(self.voices_footer(t)).child(
                row_end()
                    .child(self.button("voice-rename-cancel", "Cancel", false).on_click(cx.listener(|v, _, _, cx| v.voices_mode(Mode::List, cx))))
                    .child(self.button("voice-rename-ok", "Rename", true).on_click(cx.listener(|v, _, _, cx| v.voices_rename(cx)))),
            ),
            Mode::Delete(_, name) => self
                .card(&format!("Delete {name}?"))
                .child(
                    div()
                        .id("voice-delete-confirm")
                        .text_size(px(13.))
                        .child("The voice and its clip are deleted on every node that holds it. This can't be undone."),
                )
                .children(self.voices_footer(t))
                .child(
                    row_end()
                        .child(self.button("voice-delete-cancel", "Cancel", false).on_click(cx.listener(|v, _, _, cx| v.voices_mode(Mode::List, cx))))
                        .child(
                            self.button("voice-delete-ok", "Delete", true).bg(rgb(t.error)).on_click(cx.listener(|v, _, _, cx| v.voices_delete(cx))),
                        ),
                ),
            Mode::Enable(_, name) => {
                let statement = self.voices.list.as_ref().map(|l| l.consent_text.clone()).unwrap_or_default();
                self.card(&format!("Use {name} again?"))
                    .child(
                        div()
                            .id("voice-enable-consent")
                            .flex()
                            .flex_row()
                            .gap(px(8.))
                            .cursor_pointer()
                            .child(div().text_size(px(13.)).child(if self.voices.own_voice { "☑" } else { "☐" }))
                            .child(div().flex().flex_col().child(div().text_size(px(13.)).child("This is my own voice")).child(small(statement)))
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.voices.own_voice = !v.voices.own_voice;
                                cx.notify();
                            })),
                    )
                    .children(self.voices_footer(t))
                    .child(
                        row_end()
                            .child(
                                self.button("voice-enable-cancel", "Cancel", false)
                                    .on_click(cx.listener(|v, _, _, cx| v.voices_mode(Mode::List, cx))),
                            )
                            .child(
                                self.button("voice-enable-ok", "Enable", self.voices.own_voice)
                                    .opacity(if self.voices.own_voice { 1.0 } else { 0.5 })
                                    .on_click(cx.listener(|v, _, _, cx| v.voices_enable(cx))),
                            ),
                    )
            }
        };
        Some(self.modal("stored-voices", card).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clip_is_checked_against_the_node() {
        let wav = bragi_core::demo::tone_wav(2000, 440);
        let (ok, note) = clip_note(&wav, None);
        assert!(ok, "{note}");
        assert_eq!(note, "Clip: 2.0 s, 8000 Hz, mono.");
        let l = StoredVoices { max_reference_seconds: 1, ..StoredVoices::default() };
        let (ok, note) = clip_note(&wav, Some(&l));
        assert!(!ok && note.contains("up to 1 s"), "{note}");
        assert!(!clip_note(b"nothing like a wav, at all, not even close to one", None).0);
    }

    #[test]
    fn a_voice_row_says_what_it_is() {
        let mut v = StoredVoice { name: "Narrator".into(), duration_ms: 4200, has_ref_text: true, enabled: true, ..StoredVoice::default() };
        assert_eq!(voice_note(&v), "4.2 s · transcript");
        v.enabled = false;
        v.use_count = 3;
        v.description = "warm".into();
        assert_eq!(voice_note(&v), "warm · 4.2 s · transcript · used 3 times · disabled");
    }
}
