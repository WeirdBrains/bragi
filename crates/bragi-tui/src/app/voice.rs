//! Voice in the chat box (Ymir speech): `/transcribe` turns a sound into text in the message
//! box, `/speak` reads the last answer (or the text given) aloud into a WAV file and `/listen`
//! opens it in the system player (the terminal has no sound of its own), `/voices` lists what
//! transcribes and speaks where the chat goes, and `/voice key=value…` sets this device's
//! choices. Everything runs through `bragi-core` off the UI thread.

use std::path::PathBuf;

use bragi_core::voice::{SpeakOptions, TranscribeOptions, TranscriptView, VoicePrefs, VoiceView};
use bragi_core::{CoreError, Media};

use super::{App, Job};

impl App {
    /// `/transcribe PATH` (a sound file), or `/transcribe` alone: the newest sound attached to
    /// the next message (it is taken off). The transcript goes into the message box to edit
    /// and send.
    pub(super) fn transcribe_command(&mut self, rest: &str) {
        if self.voice_busy {
            return self.fail("Still working on the last voice request.");
        }
        let target = self.effective_target();
        let opts = TranscribeOptions::default();
        let (core, tx) = (self.core.clone(), self.jobs.0.clone());
        if rest.is_empty() {
            let Some(i) = self.attachments.iter().rposition(|a| matches!(a.media, Some(Media::Audio { .. }))) else {
                return self.fail("Attach a sound first (/attach memo.wav), or give a file: /transcribe PATH.");
            };
            let a = self.attachments.remove(i);
            self.say(format!("Transcribing {}…", a.name));
            self.voice_busy = true;
            self.core.handle().spawn(async move {
                let r = core.transcribe_attachment(target.as_ref(), &a, &opts).await.map_err(|e| e.message);
                let _ = tx.send(Job::Transcribed(r));
            });
            return;
        }
        let path = crate::code::expand(rest);
        self.say(format!("Transcribing {}…", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
        self.voice_busy = true;
        self.core.handle().spawn(async move {
            let r = core.transcribe_file(target.as_ref(), &path, &opts).await.map_err(|e| e.message);
            let _ = tx.send(Job::Transcribed(r));
        });
    }

    /// `/speak TEXT`, or `/speak` alone: the open chat's last answer, read aloud into a WAV in
    /// this device's `speech` folder.
    pub(super) fn speak_command(&mut self, rest: &str) {
        if self.voice_busy {
            return self.fail("Still working on the last voice request.");
        }
        let target = self.effective_target();
        let (core, tx) = (self.core.clone(), self.jobs.0.clone());
        let opts = SpeakOptions::default();
        let job = if rest.is_empty() {
            let Some((conv, msg)) = self.current.as_ref().and_then(|c| {
                c.messages
                    .iter()
                    .rev()
                    .find(|m| m.role == bragi_core::Role::Assistant && !m.text.trim().is_empty())
                    .map(|m| (c.id.clone(), m.id.clone()))
            }) else {
                return self.fail("Nothing to read aloud yet: open a chat with an answer, or /speak TEXT.");
            };
            self.say("Reading the last answer aloud…");
            Box::pin(async move { core.speak_message(target.as_ref(), &conv, &msg, &opts).await.and_then(|s| Ok((core.save_speech(&s, None)?, s))) })
                as std::pin::Pin<Box<dyn std::future::Future<Output = Result<(PathBuf, bragi_core::voice::Spoken), CoreError>> + Send>>
        } else {
            let text = rest.to_string();
            self.say("Speaking…");
            Box::pin(async move { core.speak(target.as_ref(), &text, &opts).await.and_then(|s| Ok((core.save_speech(&s, None)?, s))) })
        };
        self.voice_busy = true;
        self.core.handle().spawn(async move {
            let r = job.await.map_err(|e| e.message);
            let _ = tx.send(Job::Spoken(r));
        });
    }

    /// `/listen`: the last speech in the system player.
    pub(super) fn listen(&mut self) {
        let Some(path) = self.last_speech.clone() else { return self.fail("Nothing spoken yet: /speak first.") };
        match bragi_core::voice::open_externally(&path) {
            Ok(()) => self.say(format!("Opened {} in the system player.", path.display())),
            Err(e) => self.fail(e.message),
        }
    }

    /// `/voices`: what transcribes and speaks where the next message goes, and this device's choices.
    pub(super) fn voices_command(&mut self) {
        let target = self.effective_target();
        let (core, tx) = (self.core.clone(), self.jobs.0.clone());
        self.core.handle().spawn(async move {
            let r = core.voice_view(target.as_ref()).await.map_err(|e| e.message);
            let _ = tx.send(Job::Voices(r));
        });
    }

    /// `/voice key=value…` (keys: transcribe, speak, voice, speed, language; `key=` clears one),
    /// `/voice clear`, or `/voice` alone to show them.
    pub(super) fn voice_command(&mut self, rest: &str) {
        let prefs = match rest {
            "" => {
                return self.say(format!(
                    "Voice: {}. Set with /voice key=value… (keys: {}) or /voice clear.",
                    self.core.voice_prefs().line(),
                    bragi_core::voice::PREF_KEYS.join(", ")
                ));
            }
            "clear" | "reset" => VoicePrefs::default(),
            text => match self.core.voice_prefs().parse(text) {
                Ok(p) => p,
                Err(e) => return self.fail(e.message),
            },
        };
        match self.core.set_voice_prefs(&prefs) {
            Ok(()) => self.say(format!("Voice: {}.", prefs.line())),
            Err(e) => self.fail(e.message),
        }
    }

    pub(super) fn on_transcribed(&mut self, r: Result<TranscriptView, String>) {
        self.voice_busy = false;
        match r {
            Ok(t) if t.draft().is_empty() => self.say("The transcript is empty: no speech was heard."),
            Ok(t) => {
                let draft = t.draft();
                if !self.input.is_empty() && !self.input.text().ends_with(char::is_whitespace) {
                    self.input.insert(" ");
                }
                self.input.insert(&draft);
                let length = t.duration_ms.map(|ms| format!(" ({})", bragi_core::voice::seconds(ms))).unwrap_or_default();
                self.say(format!("Transcribed{length} with {}; it's in the message box to edit and send.", t.model));
            }
            Err(e) => self.fail(e),
        }
    }

    pub(super) fn on_spoken(&mut self, r: Result<(PathBuf, bragi_core::voice::Spoken), String>) {
        self.voice_busy = false;
        match r {
            Ok((path, s)) => {
                let length = s.duration_ms().map(|ms| format!(", {}", bragi_core::voice::seconds(ms))).unwrap_or_default();
                self.say(format!("Saved the speech ({}{length}) to {}; /listen plays it.", s.model, path.display()));
                self.last_speech = Some(path);
            }
            Err(e) => self.fail(e),
        }
    }

    pub(super) fn on_voices(&mut self, r: Result<VoiceView, String>) {
        match r {
            Ok(v) => self.say(format!("{} · yours: {}", v.lines().join(" · "), self.core.voice_prefs().line())),
            Err(e) => self.fail(e),
        }
    }
}
