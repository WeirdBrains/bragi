//! Voice in the desktop app: an answer read aloud on the chat's own player (one clip at a time,
//! on the same deck as the audio cards), and a sound (waiting in the message box, or an audio card
//! in the chat) transcribed into the message box to edit and send. Every step is one `Core` call;
//! the speech models are the pool's, or the endpoint's when the chat talks to one.

use bragi_core::voice::{SpeakOptions, TranscribeOptions, TranscriptView};

use super::*;

/// The deck key of an answer's speech.
pub(super) fn speech_key(message: &str) -> String {
    format!("{message}#speech")
}

impl BragiView {
    /// Whether a chat here can be read aloud: the pool has a speech model, or the chat talks to
    /// an endpoint (whose models are only asked when it is used).
    pub(super) fn can_speak(&self) -> bool {
        if !self.state.catalog.speakers.is_empty() {
            return true;
        }
        let Some(conv) = self.current.as_ref() else { return false };
        matches!(self.core.session_target(&conv.id).target, Some(Target::Endpoint { .. }))
    }

    /// Read aloud, pause or go on with answer `message` of the chat on screen. Another clip stops
    /// first; the speech is made once per click and decoded off the UI thread.
    pub fn read_aloud(&mut self, message: &str, cx: &mut Context<Self>) {
        let Some(conv) = self.current.as_ref().map(|c| c.id.clone()) else { return };
        let key = speech_key(message);
        if self.deck.is(&conv, &key) {
            if let Some(p) = &mut self.player {
                p.toggle();
                self.tick_audio(cx);
            }
            return cx.notify();
        }
        self.deck.start(&conv, &key);
        self.player = None;
        self.video = None;
        self.voice_busy = Some(key.clone());
        let (core, msg, c) = (self.core.clone(), message.to_string(), conv.clone());
        // WAV whatever the voice settings say: what this player decodes.
        let opts = SpeakOptions { format: Some("wav".into()), ..SpeakOptions::default() };
        let job = self.core.handle().spawn(async move {
            let spoken = core.speak_message(None, &c, &msg, &opts).await?;
            let name = spoken.file_name("speech");
            let model = spoken.model.clone();
            Ok::<_, bragi_core::CoreError>((bragi_core::audio::decode(spoken.audio, &name)?, model))
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let r = job.await;
            let _ = this.update(cx, |v, cx| {
                if v.voice_busy.as_deref() == Some(key.as_str()) {
                    v.voice_busy = None;
                }
                if !v.deck.is(&conv, &key) {
                    return;
                }
                match r {
                    Ok(Ok((pcm, model))) => {
                        v.player = Some(crate::audio::Player::open(&conv, &key, pcm));
                        v.notice = (!model.is_empty()).then(|| format!("Read aloud by {model}"));
                        v.tick_audio(cx);
                    }
                    Ok(Err(e)) => {
                        v.deck.stop();
                        v.notice = Some(e.message);
                    }
                    Err(e) => {
                        v.deck.stop();
                        v.notice = Some(e.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The Read aloud button under an answer: what it says while it is made, plays or waits.
    pub(super) fn read_aloud_label(&self, message: &str) -> &'static str {
        let key = speech_key(message);
        let conv = self.current.as_ref().map(|c| c.id.as_str()).unwrap_or("");
        if self.voice_busy.as_deref() == Some(key.as_str()) {
            "Reading…"
        } else if self.player.as_ref().is_some_and(|p| p.file == key && p.conversation == conv && p.playing()) {
            "Pause"
        } else {
            "Read aloud"
        }
    }

    /// Transcribes sound `index` waiting in the message box into the message box, in its place.
    pub fn transcribe_chip(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(a) = self.attachments.get(index).cloned() else { return };
        let key = format!("chip:{}", a.name);
        let core = self.core.clone();
        let job = self.core.handle().spawn(async move { core.transcribe_attachment(None, &a, &TranscribeOptions::default()).await });
        self.transcribing(key, job, Some(index), cx);
    }

    /// Transcribes audio card `file` of the chat on screen into the message box.
    pub fn transcribe_file(&mut self, file: &ChatFile, cx: &mut Context<Self>) {
        let Some(conv) = self.current.as_ref().map(|c| c.id.clone()) else { return };
        let key = format!("file:{}", file.id);
        let (core, id) = (self.core.clone(), file.id.clone());
        let job = self.core.handle().spawn(async move { core.transcribe_chat_file(None, &conv, &id, &TranscribeOptions::default()).await });
        self.transcribing(key, job, None, cx);
    }

    fn transcribing(
        &mut self,
        key: String,
        job: tokio::task::JoinHandle<bragi_core::Result<TranscriptView>>,
        chip: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if self.voice_busy.is_some() {
            return;
        }
        self.voice_busy = Some(key.clone());
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let r = job.await;
            let _ = this.update(cx, |v, cx| {
                if v.voice_busy.as_deref() == Some(key.as_str()) {
                    v.voice_busy = None;
                }
                match r {
                    Ok(Ok(t)) => {
                        let draft = t.draft();
                        let before = v.prompt.read(cx).text().trim_end().to_string();
                        let text = if before.is_empty() { draft } else { format!("{before} {draft}") };
                        v.set_prompt(&text, cx);
                        if let Some(i) = chip
                            && v.attachments.get(i).is_some_and(|a| key == format!("chip:{}", a.name))
                        {
                            v.attachments.remove(i);
                        }
                        let by = if t.model.is_empty() { String::new() } else { format!(" by {}", t.model) };
                        v.notice = Some(format!("Transcribed{by} into the message box: edit it, then send."));
                    }
                    Ok(Err(e)) => v.notice = Some(e.message),
                    Err(e) => v.notice = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Record from the microphone, or stop: the take becomes a sound in the message box, to send
    /// as it is or turn into text with "To text". Nothing is recorded until this is pressed.
    pub fn toggle_record(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = self.recorder.take() {
            let take = r.stop();
            if take.is_empty() {
                self.notice = Some("Nothing was recorded.".into());
                return cx.notify();
            }
            let name = bragi_core::record::file_name(take.duration_ms());
            match Attachment::from_bytes(&name, &take.wav()) {
                Ok(a) => {
                    self.attachments.push(a);
                    self.notice = Some(format!(
                        "Recorded {}: send it as a sound, or To text puts it in the message box.",
                        bragi_core::audio::clock(take.duration_ms())
                    ));
                }
                Err(e) => self.notice = Some(e.message),
            }
            return cx.notify();
        }
        match crate::record::Recorder::start() {
            Ok(r) => {
                self.recorder = Some(r);
                self.notice = None;
                self.tick_record(cx);
            }
            Err(e) => self.notice = Some(e),
        }
        cx.notify();
    }

    /// Redraws the Record button's time while recording, and stops at the longest take.
    fn tick_record(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let go = this
                    .update(cx, |v, cx| {
                        let full = v.recorder.as_ref().is_some_and(|r| r.status().2);
                        if full {
                            v.toggle_record(cx);
                        }
                        cx.notify();
                        v.recorder.is_some()
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            }
        })
        .detach();
    }

    /// Whether a sound waiting in the message box can be transcribed (a sound, or a clip with one).
    pub(super) fn transcribable(a: &Attachment) -> bool {
        match &a.media {
            Some(bragi_core::Media::Audio { .. }) => true,
            Some(bragi_core::Media::Video(v)) => v.audio.is_some(),
            _ => false,
        }
    }

    /// A transcription is running for `key` (`chip:<name>` or `file:<id>`).
    pub(super) fn transcribing_now(&self, key: &str) -> bool {
        self.voice_busy.as_deref() == Some(key)
    }
}
