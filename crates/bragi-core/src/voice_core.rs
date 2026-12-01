//! [`Core`]'s voice actions (Ymir speech): what can transcribe and speak where, transcribing a
//! sound (a file, an attachment, a file in a chat) and speaking text or a reply. The pool goes
//! through infer/2 `Transcribe` and `Speak` (weirdnet-agent 0.5.8 and 0.5.11) on the nodes that
//! serve the model; an endpoint through its `/v1/audio/*` API. Shells call these; see
//! [`crate::voice`] for the types.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use weirdnet_agent::CancelToken;
use weirdnet_agent::pool::Pool;
use weirdnet_agent::remote::infer::v2::{SpeakRequest, TranscribeRequest, Voice};

use crate::attach::{Attachment, Media};
use crate::core::{Core, SharedNodes};
use crate::error::{CoreError, ErrorKind, Result};
use crate::sessions::Target;
use crate::voice::{
    self, DEFAULT_SPEAK_CHARS, MAX_SPEAK_CHARS, SpeakOptions, Spoken, TranscribeOptions, TranscriptView, VoiceModel, VoicePrefs, VoiceView,
};

/// This device's voice choices, beside the other device settings.
const PREFS_FILE: &str = "voice-prefs.json";
/// Where spoken replies are saved when no place is given.
const SPEECH_DIR: &str = "speech";

/// Where a voice request goes.
enum Via {
    Pool,
    Endpoint(String),
}

fn via(target: Option<&Target>) -> Via {
    match target {
        Some(Target::Endpoint { id, .. }) => Via::Endpoint(id.clone()),
        _ => Via::Pool,
    }
}

fn bad(msg: impl Into<String>) -> CoreError {
    CoreError::new(ErrorKind::BadRequest, msg)
}

/// A pool refusal as the shells show it: an old node ("unsupported") is a node that can't do it.
fn remote(e: &weirdnet_agent::RemoteError) -> CoreError {
    match e {
        weirdnet_agent::RemoteError::Unsupported { message } => CoreError::new(ErrorKind::Unavailable, message.clone()),
        e => CoreError::from(e),
    }
}

/// Whether a failed transcription asked for timed segments the model can't give: a bad request
/// while `timestamps` was on is worth one more try without them.
fn retry_untimed(opts: &TranscribeOptions, e: &CoreError) -> bool {
    opts.timestamps && e.kind == ErrorKind::BadRequest
}

const NO_TRANSCRIBER: &str =
    "None of your nodes has a model that turns speech into text yet: a Ymir node needs one with the transcribe role (weirdnet-agent 0.5.8 or later).";
const NO_SPEAKER: &str =
    "None of your nodes has a model that speaks yet: a Ymir node needs one with the speak role (weirdnet-agent 0.5.11 or later).";

impl Core {
    fn voice_prefs_path(&self) -> PathBuf {
        self.inner.cfg.dir.join(PREFS_FILE)
    }

    /// This device's voice choices (the defaults until the user picks).
    pub fn voice_prefs(&self) -> VoicePrefs {
        voice::load_prefs(&self.voice_prefs_path())
    }

    pub fn set_voice_prefs(&self, prefs: &VoicePrefs) -> Result<()> {
        let json = serde_json::to_vec_pretty(prefs).map_err(|e| CoreError::new(ErrorKind::Storage, e.to_string()))?;
        crate::files::write_atomic(&self.voice_prefs_path(), &json)
    }

    /// The pool's voice models, from the catalog the nodes publish (no request).
    pub fn pool_voice_view(&self) -> VoiceView {
        let c = self.state().catalog;
        VoiceView { source: "pool".into(), transcribers: c.transcribers, speakers: c.speakers }
    }

    /// What can transcribe and speak at `target`: an endpoint's `/v1/models`, else the pool's catalog.
    pub async fn voice_view(&self, target: Option<&Target>) -> Result<VoiceView> {
        match via(target) {
            Via::Pool => Ok(self.pool_voice_view()),
            Via::Endpoint(id) => {
                let t = self.inner.endpoints.target(&id)?;
                crate::openai::voice_models(&t, &id).await
            }
        }
    }

    /// A pool over the nodes that serve `model` (best first), or every node when the catalog
    /// lists none for it.
    fn voice_pool(&self, model: Option<&VoiceModel>) -> Result<Pool> {
        let net = self.net()?;
        let nodes = model.map(|m| m.nodes.clone()).unwrap_or_default();
        let pool =
            if nodes.is_empty() { Pool::new(net.dialer.clone(), SharedNodes(net.nodes.clone())) } else { Pool::new(net.dialer.clone(), nodes) };
        Ok(pool.with_options(net.opts.clone()))
    }

    /// Transcribes the sound `audio` (named `name`, whose extension or first bytes say its
    /// format) at `target` (the pool when `None`). Options left unset come from
    /// [`voice_prefs`](Self::voice_prefs).
    ///
    /// Timed segments are asked for when `opts.timestamps` is set. A transcriber that can't give
    /// them (Qwen3-ASR on vLLM answers 400 "do not support verbose_json") is asked again without,
    /// and the transcript comes back untimed (no segments): the clip transcript and
    /// [`TranscriptView::timed_lines`] already read plain text.
    pub async fn transcribe(&self, target: Option<&Target>, audio: Vec<u8>, name: &str, opts: &TranscribeOptions) -> Result<TranscriptView> {
        match self.transcribe_once(target, audio.clone(), name, opts).await {
            Err(e) if retry_untimed(opts, &e) => {
                let plain = TranscribeOptions { timestamps: false, ..opts.clone() };
                self.transcribe_once(target, audio, name, &plain).await
            }
            other => other,
        }
    }

    async fn transcribe_once(&self, target: Option<&Target>, audio: Vec<u8>, name: &str, opts: &TranscribeOptions) -> Result<TranscriptView> {
        let format = voice::check_transcribe(name, &audio)?;
        let prefs = self.voice_prefs().transcribe_options();
        let opts = TranscribeOptions {
            model: opts.model.clone().or(prefs.model),
            language: opts.language.clone().or(prefs.language),
            prompt: opts.prompt.clone(),
            timestamps: opts.timestamps,
        };
        match via(target) {
            Via::Pool => {
                let view = self.pool_voice_view();
                let chosen = view.transcriber(opts.model.as_deref()).cloned();
                if chosen.is_none() && opts.model.is_none() {
                    return Err(CoreError::new(ErrorKind::Unavailable, NO_TRANSCRIBER));
                }
                let model = chosen.as_ref().map(|m| m.id.clone()).or(opts.model.clone());
                let mut req = TranscribeRequest::new(audio, format).with_timestamps(opts.timestamps);
                if let Some(m) = &model {
                    req = req.with_model(m.clone());
                }
                if let Some(l) = opts.language.as_deref().filter(|l| !l.trim().is_empty()) {
                    req = req.with_language(l);
                }
                if let Some(p) = opts.prompt.as_deref().filter(|p| !p.trim().is_empty()) {
                    req = req.with_prompt(p);
                }
                let done = self.voice_pool(chosen.as_ref())?.transcribe(req, &CancelToken::new()).await.map_err(|e| remote(&e))?;
                let mut out = TranscriptView::from(done.transcript);
                out.model = if done.model.is_empty() { model.unwrap_or_default() } else { done.model };
                out.node = Some(done.node);
                Ok(out)
            }
            Via::Endpoint(id) => {
                let t = self.inner.endpoints.target(&id)?;
                let model = match opts.model.clone() {
                    Some(m) => m,
                    None => crate::openai::voice_models(&t, &id)
                        .await?
                        .transcriber(None)
                        .map(|m| m.id.clone())
                        .ok_or_else(|| bad("this endpoint lists no model that transcribes; name one (the voice settings' transcribe model)"))?,
                };
                crate::openai::transcribe(&t, audio, name, format, &model, &opts).await
            }
        }
    }

    /// Transcribes the sound file at `path`.
    pub async fn transcribe_file(&self, target: Option<&Target>, path: &Path, opts: &TranscribeOptions) -> Result<TranscriptView> {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "audio".into());
        let meta = std::fs::metadata(path).map_err(|e| CoreError::new(ErrorKind::NotFound, format!("{}: {e}", path.display())))?;
        if meta.len() > voice::MAX_TRANSCRIBE_BYTES as u64 {
            return Err(bad(format!(
                "{name} is {} MiB; the most a transcription takes is {} MiB",
                meta.len().div_ceil(1 << 20),
                voice::MAX_TRANSCRIBE_BYTES >> 20
            )));
        }
        let audio = std::fs::read(path)?;
        self.transcribe(target, audio, &name, opts).await
    }

    /// Transcribes an audio attachment (a sound waiting in the message box), or a video's soundtrack.
    pub async fn transcribe_attachment(&self, target: Option<&Target>, a: &Attachment, opts: &TranscribeOptions) -> Result<TranscriptView> {
        let (data, name) = match &a.media {
            Some(Media::Audio { format, data }) => (data.clone(), format!("audio.{format}")),
            Some(Media::Video(v)) => match &v.audio {
                Some(wav) => (wav.clone(), "soundtrack.wav".to_string()),
                None => return Err(bad(format!("{} has no sound to transcribe", a.name))),
            },
            _ => return Err(bad(format!("{} isn't a sound", a.name))),
        };
        let audio = base64::engine::general_purpose::STANDARD.decode(data).map_err(|_| bad(format!("{}: the sound is not base64", a.name)))?;
        self.transcribe(target, audio, &name, opts).await
    }

    /// Transcribes file `file` of conversation `conversation` (an audio card in the chat) at
    /// `target`, else where that chat sends.
    pub async fn transcribe_chat_file(
        &self,
        target: Option<&Target>,
        conversation: &str,
        file: &str,
        opts: &TranscribeOptions,
    ) -> Result<TranscriptView> {
        let (card, bytes) = self.file_bytes(conversation, file)?;
        let bound = self.session_target(conversation).target;
        self.transcribe(target.or(bound.as_ref()), bytes, &card.name, opts).await
    }

    /// Speaks `text` at `target` (the pool when `None`). Options left unset come from
    /// [`voice_prefs`](Self::voice_prefs); the format is WAV unless asked. A text over the
    /// model's input limit is spoken in pieces at sentence ends and joined (WAV and raw PCM only).
    pub async fn speak(&self, target: Option<&Target>, text: &str, opts: &SpeakOptions) -> Result<Spoken> {
        let text = text.trim();
        if text.is_empty() {
            return Err(bad("there is no text to speak"));
        }
        let total = text.chars().count();
        if total > MAX_SPEAK_CHARS {
            return Err(bad(format!("that text is {total} characters; the most Bragi reads aloud at once is {MAX_SPEAK_CHARS}")));
        }
        let opts = opts.clone().or(self.voice_prefs().speak_options());
        let format = opts.format()?;
        let speed = opts.speed_per_mille()?;
        let (view, t) = match via(target) {
            Via::Pool => (self.pool_voice_view(), None),
            Via::Endpoint(id) => {
                let t = self.inner.endpoints.target(&id)?;
                (crate::openai::voice_models(&t, &id).await?, Some(t))
            }
        };
        let chosen = view.speaker(opts.model.as_deref()).cloned();
        let model = match (&chosen, &opts.model) {
            (Some(m), _) => m.id.clone(),
            (None, Some(m)) => m.clone(),
            (None, None) if t.is_none() => return Err(CoreError::new(ErrorKind::Unavailable, NO_SPEAKER)),
            (None, None) => return Err(bad("this endpoint lists no model that speaks; name one (the voice settings' speak model)")),
        };
        // What the model reports it has: refuse here with its list rather than send what it lacks.
        if let Some(info) = chosen.as_ref().and_then(|m| m.speech.as_ref()) {
            if let Some(v) = opts.voice.as_deref().filter(|v| !v.trim().is_empty())
                && !info.presets.is_empty()
                && !info.presets.iter().any(|p| p == v)
            {
                return Err(bad(format!("{model} has no voice `{v}`; its voices are {}", info.presets.join(", "))));
            }
            if !info.makes(format.as_str()) {
                return Err(bad(format!("{model} doesn't make {format}; it makes {}", info.formats.join(", "))));
            }
            if speed.is_some() && !info.speed {
                return Err(bad(format!("{model} doesn't take a speaking speed")));
            }
        }
        let max = chosen.as_ref().and_then(|m| m.speech.as_ref()).and_then(|i| i.max_input_chars).map_or(DEFAULT_SPEAK_CHARS, |n| n as usize);
        let pieces = voice::split_for_speech(text, max);
        if pieces.len() > 1 && !matches!(format, weirdnet_agent::AudioFormat::Wav) {
            return Err(bad(format!("that text is {total} characters, over {model}'s {max}; ask for wav to have it read in pieces")));
        }
        let mut out: Option<Spoken> = None;
        let mut audio = Vec::with_capacity(pieces.len());
        for piece in &pieces {
            let mut spoken = match &t {
                Some(t) => crate::openai::speak(t, piece, &model, &opts).await?,
                None => {
                    let mut req = SpeakRequest::text(piece.clone()).with_model(model.clone()).with_format(format);
                    if let Some(v) = opts.voice.as_deref().filter(|v| !v.trim().is_empty()) {
                        req = req.with_voice(Voice::preset(v));
                    }
                    if let Some(i) = opts.instructions.as_deref().filter(|i| !i.trim().is_empty()) {
                        req = req.with_instructions(i);
                    }
                    if let Some(l) = opts.language.as_deref().filter(|l| !l.trim().is_empty()) {
                        req = req.with_language(l);
                    }
                    if let Some(s) = speed {
                        req = req.with_speed(s);
                    }
                    let s = self.voice_pool(chosen.as_ref())?.speak(req, &CancelToken::new()).await.map_err(|e| remote(&e))?;
                    Spoken {
                        audio: s.audio,
                        format: s.format.as_str().to_string(),
                        mime: s.format.mime().to_string(),
                        sample_rate: s.sample_rate,
                        channels: s.channels,
                        model: if s.model.is_empty() { model.clone() } else { s.model },
                        node: Some(s.node),
                        ignored: s.meta.ignored,
                        pieces: 1,
                    }
                }
            };
            audio.push(std::mem::take(&mut spoken.audio));
            match &mut out {
                None => out = Some(spoken),
                Some(o) => voice::merge_ignored(&mut o.ignored, spoken.ignored),
            }
        }
        let mut out = out.ok_or_else(|| bad("there is no text to speak"))?;
        out.pieces = audio.len() as u32;
        out.audio = if audio.len() == 1 {
            audio.pop().unwrap_or_default()
        } else if out.format == "pcm16" {
            audio.concat()
        } else {
            voice::join_wavs(&audio)
                .ok_or_else(|| CoreError::new(ErrorKind::Other, format!("{model} sent its pieces in different formats; they can't be joined")))?
        };
        Ok(out)
    }

    /// Reads message `message` of conversation `conversation` aloud ([`voice::speakable`]: the
    /// answer without its reasoning, Markdown or code) at `target`, else where that chat sends.
    pub async fn speak_message(&self, target: Option<&Target>, conversation: &str, message: &str, opts: &SpeakOptions) -> Result<Spoken> {
        let c = self.conversation(conversation)?;
        let m = c.messages.iter().find(|m| m.id == message).ok_or_else(|| CoreError::new(ErrorKind::NotFound, "no such message in that chat"))?;
        let text = voice::speakable(&m.text);
        if text.is_empty() {
            return Err(bad("that message has nothing to read aloud"));
        }
        let bound = self.session_target(conversation).target;
        self.speak(target.or(bound.as_ref()), &text, opts).await
    }

    /// Saves speech at `dest` (a file path, or a folder for a new `speech-<time>` file), or in
    /// this device's `speech` folder when `None`. Returns where it went.
    pub fn save_speech(&self, spoken: &Spoken, dest: Option<&Path>) -> Result<PathBuf> {
        let name = spoken.file_name(&format!("speech-{}", crate::history::now_ms()));
        let path = match dest {
            None => self.inner.cfg.dir.join(SPEECH_DIR).join(name),
            Some(d) if d.is_dir() => d.join(name),
            Some(d) => d.to_path_buf(),
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::files::write_atomic(&path, &spoken.audio)?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_timestamp_request_is_retried_once_without_them() {
        let timed = TranscribeOptions { timestamps: true, ..Default::default() };
        let plain = TranscribeOptions::default();
        let refused = CoreError::new(ErrorKind::BadRequest, "Currently do not support verbose_json for qwen3-asr-1.7b");
        assert!(retry_untimed(&timed, &refused));
        // Nothing to drop when segments weren't asked for; other failures are not the timestamps' fault.
        assert!(!retry_untimed(&plain, &refused));
        assert!(!retry_untimed(&timed, &CoreError::new(ErrorKind::Unavailable, "no node")));
    }
}
