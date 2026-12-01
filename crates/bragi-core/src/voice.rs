//! Voice to text and text to voice (Ymir speech): what every shell shares about transcribing a
//! sound and speaking a reply. [`Core`](crate::Core)'s calls are in `voice_core.rs`; this holds
//! the types, the device's voice preferences and the pure helpers.
//!
//! - **Voice to text** (speech to text): a model whose catalog/1 purpose is `transcribe`
//!   (weirdnet-agent 0.5.8) through the pool's infer/2 `Transcribe`, or `POST
//!   /v1/audio/transcriptions` (multipart) on an OpenAI-compatible endpoint (a Ymir bridge on
//!   weirdnet-openai 0.2.5, or any server with OpenAI's audio API). [`TranscriptView`] is the
//!   text, its language and length, and timed [`Segment`]s when the model times them.
//! - **Text to voice** (text to speech): a model whose purpose is `speak` (weirdnet-agent 0.5.11,
//!   with its [`SpeechProfile`]: preset voices, formats, speed, limits) through infer/2 `Speak`, or
//!   `POST /v1/audio/speech`. [`Spoken`] is the audio file, WAV unless asked otherwise (the format
//!   every shell plays: [`crate::audio`]). A reply longer than the model's input limit is spoken in
//!   pieces at sentence ends and the WAVs joined ([`split_for_speech`], [`join_wavs`]).
//! - **Discovery**: [`VoiceView`] lists the transcribers and speakers the pool's catalog or an
//!   endpoint's `/v1/models` reports (`weirdnet.purpose`, `weirdnet.speech`). A server that says
//!   nothing about purposes (OpenAI itself) gets its models matched by name (`whisper`,
//!   `transcribe`, `tts`), marked [`VoiceModel::by_name`].
//!
//! Nothing is faked: a voice, format or feature the model doesn't report is refused by the model
//! with a message that names what it has (never remapped here).

use serde::{Deserialize, Serialize};
use weirdnet_agent::SpeechProfile;

use crate::catalog::ModelStatus;
use crate::error::{CoreError, ErrorKind, Result};

/// Largest sound a transcription takes, in bytes of the file: OpenAI's limit, and under the
/// 32 MiB a Weirdnet stream message carries.
pub const MAX_TRANSCRIBE_BYTES: usize = 25 * 1024 * 1024;
/// Most characters spoken in one go when the model reports no input limit.
pub const DEFAULT_SPEAK_CHARS: usize = 4000;
/// Most characters one speak call takes in all (pieces included).
pub const MAX_SPEAK_CHARS: usize = 100_000;

fn bad(msg: impl Into<String>) -> CoreError {
    CoreError::new(ErrorKind::BadRequest, msg)
}

/// What a speaking model does, as shells show it (weirdnet-agent's [`SpeechProfile`], flattened:
/// lists empty when not reported).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SpeechInfo {
    /// Its preset voices by name; empty: none reported (requests without a voice get its default).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<String>,
    /// Output formats (`wav`, `pcm16`, `mp3`, `opus`, `flac`), the default first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub formats: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    /// Takes a speaking speed.
    #[serde(default)]
    pub speed: bool,
    /// Takes style instructions.
    #[serde(default)]
    pub instructions: bool,
    /// Designs a voice from a description.
    #[serde(default)]
    pub design: bool,
    /// Clones a voice from a reference clip.
    #[serde(default)]
    pub clone: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    /// Longest input in characters one request may carry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_chars: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
}

impl From<&SpeechProfile> for SpeechInfo {
    fn from(p: &SpeechProfile) -> Self {
        Self {
            presets: p.presets.clone().unwrap_or_default(),
            formats: p.formats.iter().map(|f| f.as_str().to_string()).collect(),
            languages: p.languages.clone().unwrap_or_default(),
            speed: p.speed,
            instructions: p.instructions,
            design: p.design,
            clone: p.clone.is_some(),
            sample_rate: p.sample_rate,
            max_input_chars: p.max_input_chars,
            max_output_seconds: p.max_output_seconds,
            license: p.license.clone(),
        }
    }
}

impl SpeechInfo {
    /// `voices: a, b · wav, mp3 · speed` for a list row.
    pub fn line(&self) -> String {
        let mut parts = Vec::new();
        if !self.presets.is_empty() {
            parts.push(format!("voices: {}", self.presets.join(", ")));
        }
        if !self.formats.is_empty() {
            parts.push(self.formats.join(", "));
        }
        if !self.languages.is_empty() {
            parts.push(format!("languages: {}", self.languages.join(", ")));
        }
        let features: Vec<&str> =
            [(self.speed, "speed"), (self.instructions, "instructions"), (self.design, "voice design"), (self.clone, "voice cloning")]
                .into_iter()
                .filter_map(|(on, name)| on.then_some(name))
                .collect();
        if !features.is_empty() {
            parts.push(features.join(", "));
        }
        if let Some(n) = self.max_input_chars {
            parts.push(format!("up to {n} characters"));
        }
        parts.join(" · ")
    }

    /// Whether it produces `format` (unknown formats: whatever is asked is left to the model).
    pub fn makes(&self, format: &str) -> bool {
        self.formats.is_empty() || self.formats.iter().any(|f| f == format)
    }
}

/// A model that transcribes or speaks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceModel {
    pub id: String,
    /// Its best state across the pool's nodes (`None`: an endpoint, which doesn't say).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ModelStatus>,
    #[serde(default)]
    pub replicas: u32,
    /// The pool's nodes that serve it, best first (empty for an endpoint).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
    /// A speaker's profile, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speech: Option<SpeechInfo>,
    /// Picked by its name (`whisper-1`, `tts-1`): the server says nothing about what its models do.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_name: bool,
}

impl VoiceModel {
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into(), status: None, replicas: 0, nodes: Vec::new(), speech: None, by_name: false }
    }

    /// `kokoro-82m (warm) · voices: af_heart · wav` for lists.
    pub fn line(&self) -> String {
        let mut s = self.id.clone();
        if let Some(st) = self.status {
            s.push_str(&format!(" ({})", status_name(st)));
        }
        if self.by_name {
            s.push_str(" (by name)");
        }
        if let Some(info) = self.speech.as_ref().map(SpeechInfo::line).filter(|l| !l.is_empty()) {
            s.push_str(" · ");
            s.push_str(&info);
        }
        s
    }
}

fn status_name(s: ModelStatus) -> &'static str {
    match s {
        ModelStatus::Warm => "warm",
        ModelStatus::Busy => "busy",
        ModelStatus::Loading => "loading",
        ModelStatus::Loadable => "loadable",
    }
}

fn rank(s: Option<ModelStatus>) -> u8 {
    match s {
        Some(ModelStatus::Warm) | None => 0,
        Some(ModelStatus::Busy) => 1,
        Some(ModelStatus::Loading) => 2,
        Some(ModelStatus::Loadable) => 3,
    }
}

/// The voice models one place offers: the pool (`source` `pool`) or one endpoint (its id).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct VoiceView {
    pub source: String,
    /// Speech-to-text models, best first.
    pub transcribers: Vec<VoiceModel>,
    /// Text-to-speech models, best first.
    pub speakers: Vec<VoiceModel>,
}

fn pick<'a>(models: &'a [VoiceModel], wanted: Option<&str>) -> Option<&'a VoiceModel> {
    match wanted.filter(|w| !w.trim().is_empty()) {
        Some(w) => models.iter().find(|m| m.id == w),
        None => models.iter().min_by_key(|m| (rank(m.status), std::cmp::Reverse(m.replicas))),
    }
}

impl VoiceView {
    pub fn can_transcribe(&self) -> bool {
        !self.transcribers.is_empty()
    }

    pub fn can_speak(&self) -> bool {
        !self.speakers.is_empty()
    }

    /// The transcriber to use: `wanted` when listed, else the best one.
    pub fn transcriber(&self, wanted: Option<&str>) -> Option<&VoiceModel> {
        pick(&self.transcribers, wanted)
    }

    /// The speaker to use: `wanted` when listed, else the best one.
    pub fn speaker(&self, wanted: Option<&str>) -> Option<&VoiceModel> {
        pick(&self.speakers, wanted)
    }

    /// Two lines for a status view or `/voices`.
    pub fn lines(&self) -> Vec<String> {
        let list = |m: &[VoiceModel]| if m.is_empty() { "none".to_string() } else { m.iter().map(VoiceModel::line).collect::<Vec<_>>().join("; ") };
        vec![format!("Voice to text: {}", list(&self.transcribers)), format!("Text to voice: {}", list(&self.speakers))]
    }
}

/// This device's voice choices (kept beside the other device settings). Empty fields: the
/// best model the pool or endpoint has, and the model's own default voice and pace.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct VoicePrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcribe_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speak_model: Option<String>,
    /// A preset voice of the speaking model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    /// 1.0 is the model's pace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f32>,
    /// ISO 639-1 (`en`), for both directions; the model detects it when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// The keys [`VoicePrefs::parse`] takes.
pub const PREF_KEYS: &[&str] = &["transcribe", "speak", "voice", "speed", "language"];

impl VoicePrefs {
    /// Applies `key=value …` (keys: [`PREF_KEYS`]; `key=` clears one) to these prefs.
    pub fn parse(&self, text: &str) -> Result<Self> {
        let mut p = self.clone();
        for word in text.split_whitespace() {
            let (k, v) = word.split_once('=').ok_or_else(|| bad(format!("`{word}`: use key=value (keys: {})", PREF_KEYS.join(", "))))?;
            let v = v.trim();
            let text = (!v.is_empty()).then(|| v.to_string());
            match k {
                "transcribe" | "stt" => p.transcribe_model = text,
                "speak" | "tts" => p.speak_model = text,
                "voice" => p.voice = text,
                "language" | "lang" => p.language = text,
                "speed" => {
                    p.speed = match text {
                        None => None,
                        Some(s) => {
                            Some(check_speed(s.parse::<f32>().map_err(|_| bad(format!("speed `{s}` is not a number (1.0 is the model's pace)")))?)?)
                        }
                    }
                }
                _ => return Err(bad(format!("unknown key `{k}` (keys: {})", PREF_KEYS.join(", ")))),
            }
        }
        Ok(p)
    }

    /// `speak=kokoro-82m voice=af_heart speed=1.1` (what is set), or `defaults`.
    pub fn line(&self) -> String {
        let mut parts = Vec::new();
        let mut add = |k: &str, v: &Option<String>| {
            if let Some(v) = v {
                parts.push(format!("{k}={v}"));
            }
        };
        add("transcribe", &self.transcribe_model);
        add("speak", &self.speak_model);
        add("voice", &self.voice);
        add("speed", &self.speed.map(|s| format!("{s}")));
        add("language", &self.language);
        if parts.is_empty() { "defaults".into() } else { parts.join(" ") }
    }

    pub fn transcribe_options(&self) -> TranscribeOptions {
        TranscribeOptions { model: self.transcribe_model.clone(), language: self.language.clone(), ..Default::default() }
    }

    pub fn speak_options(&self) -> SpeakOptions {
        SpeakOptions {
            model: self.speak_model.clone(),
            voice: self.voice.clone(),
            speed: self.speed,
            language: self.language.clone(),
            ..Default::default()
        }
    }
}

fn check_speed(s: f32) -> Result<f32> {
    if s.is_finite() && s > 0.0 && s <= 4.0 { Ok(s) } else { Err(bad("speed must be above 0 and at most 4 (1.0 is the model's pace)")) }
}

/// How to transcribe.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TranscribeOptions {
    /// A transcriber by id; `None`: the best one there.
    #[serde(default)]
    pub model: Option<String>,
    /// The spoken language (ISO 639-1); `None`: the model detects it.
    #[serde(default)]
    pub language: Option<String>,
    /// Text to guide it (names, terms).
    #[serde(default)]
    pub prompt: Option<String>,
    /// Ask for timed segments.
    #[serde(default)]
    pub timestamps: bool,
}

/// A timed piece of a transcript, in milliseconds from the start.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Segment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// A transcript and where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TranscriptView {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<Segment>,
    /// The model that transcribed it, when the server said.
    #[serde(default)]
    pub model: String,
    /// The pool node that did it (pool only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
}

impl TranscriptView {
    /// One `[00:03] text` line per segment (the video soundtrack's labels), or the text.
    pub fn timed_lines(&self) -> Vec<String> {
        if self.segments.is_empty() {
            return vec![self.text.trim().to_string()];
        }
        self.segments.iter().map(|s| format!("{} {}", crate::video::label(s.start_ms), s.text.trim())).collect()
    }

    /// The text to drop into a message box.
    pub fn draft(&self) -> String {
        self.text.trim().to_string()
    }
}

impl From<weirdnet_agent::remote::infer::v2::Transcript> for TranscriptView {
    fn from(t: weirdnet_agent::remote::infer::v2::Transcript) -> Self {
        Self {
            text: t.text,
            language: t.language,
            duration_ms: t.duration_ms,
            segments: t.segments.into_iter().map(|s| Segment { start_ms: s.start_ms, end_ms: s.end_ms, text: s.text }).collect(),
            model: String::new(),
            node: None,
        }
    }
}

/// How to speak.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SpeakOptions {
    /// A speaker by id; `None`: the best one there.
    #[serde(default)]
    pub model: Option<String>,
    /// One of the model's preset voices; `None`: its default.
    #[serde(default)]
    pub voice: Option<String>,
    /// Style instructions (models that take them).
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    /// 1.0 is the model's pace.
    #[serde(default)]
    pub speed: Option<f32>,
    /// `wav` (the default, what the shells play), `mp3`, `flac`, `opus` or `pcm16`.
    #[serde(default)]
    pub format: Option<String>,
}

impl SpeakOptions {
    /// The format asked for (`wav` when unset), checked.
    pub fn format(&self) -> Result<weirdnet_agent::AudioFormat> {
        match self.format.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
            None => Ok(weirdnet_agent::AudioFormat::Wav),
            Some(f) => weirdnet_agent::AudioFormat::parse(f).ok_or_else(|| bad(format!("format `{f}` is not one of wav, mp3, flac, opus or pcm16"))),
        }
    }

    /// The speed as weirdnet-agent's per mille (1.0 → 1000), checked.
    pub fn speed_per_mille(&self) -> Result<Option<u32>> {
        self.speed.map(|s| check_speed(s).map(|s| (s * 1000.0).round() as u32)).transpose()
    }

    /// Fields set here over `base` (the device's prefs).
    pub fn or(self, base: SpeakOptions) -> Self {
        Self {
            model: self.model.or(base.model),
            voice: self.voice.or(base.voice),
            instructions: self.instructions.or(base.instructions),
            language: self.language.or(base.language),
            speed: self.speed.or(base.speed),
            format: self.format.or(base.format),
        }
    }
}

/// Speech: a whole audio file and where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Spoken {
    #[serde(with = "b64")]
    pub audio: Vec<u8>,
    /// `wav`, `pcm16`, `mp3`, `opus` or `flac`.
    pub format: String,
    pub mime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<u16>,
    #[serde(default)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// Request fields the model did not use (as its node named them).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignored: Vec<String>,
    /// How many requests it took (a long text is spoken in pieces).
    #[serde(default)]
    pub pieces: u32,
}

mod b64 {
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD.decode(s).map_err(serde::de::Error::custom)
    }
}

impl Spoken {
    /// Its length, for WAV (what the shells play); `None` for other formats.
    pub fn duration_ms(&self) -> Option<u64> {
        if self.format == "wav" { crate::audio::duration_ms(&self.audio) } else { None }
    }

    /// The file extension for its format.
    pub fn extension(&self) -> &str {
        match self.format.as_str() {
            "pcm16" => "pcm",
            "opus" => "ogg",
            f => f,
        }
    }

    /// `speech.wav`-style name.
    pub fn file_name(&self, stem: &str) -> String {
        format!("{stem}.{}", self.extension())
    }
}

/// The audio format of a file for a transcription request, from its name, else its first bytes:
/// `wav`, `mp3`, `flac`, `ogg`, `opus`, `m4a`, `webm` or `aac`.
pub fn audio_format(name: &str, bytes: &[u8]) -> Option<&'static str> {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let by_name = match ext.as_str() {
        "wav" | "wave" => Some("wav"),
        "mp3" | "mpga" | "mpeg" => Some("mp3"),
        "flac" => Some("flac"),
        "ogg" | "oga" => Some("ogg"),
        "opus" => Some("opus"),
        "m4a" | "mp4" => Some("m4a"),
        "webm" => Some("webm"),
        "aac" => Some("aac"),
        _ => None,
    };
    by_name.or_else(|| {
        if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
            Some("wav")
        } else if bytes.starts_with(b"ID3") || (bytes.len() > 2 && bytes[0] == 0xFF && bytes[1] & 0xE0 == 0xE0 && bytes[1] & 0x06 != 0) {
            Some("mp3")
        } else if bytes.starts_with(b"fLaC") {
            Some("flac")
        } else if bytes.starts_with(b"OggS") {
            Some("ogg")
        } else if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
            Some("webm")
        } else if bytes.len() > 8 && &bytes[4..8] == b"ftyp" {
            Some("m4a")
        } else {
            None
        }
    })
}

/// The MIME type for a transcription upload of `format`.
pub fn audio_mime(format: &str) -> &'static str {
    match format {
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" | "opus" => "audio/ogg",
        "m4a" => "audio/mp4",
        "webm" => "audio/webm",
        "aac" => "audio/aac",
        _ => "application/octet-stream",
    }
}

/// Checks a sound before it is sent to be transcribed; returns its format.
pub fn check_transcribe(name: &str, bytes: &[u8]) -> Result<&'static str> {
    if bytes.is_empty() {
        return Err(bad(format!("{name} is empty; there is nothing to transcribe")));
    }
    if bytes.len() > MAX_TRANSCRIBE_BYTES {
        return Err(bad(format!(
            "{name} is {} MiB; the most a transcription takes is {} MiB",
            bytes.len().div_ceil(1 << 20),
            MAX_TRANSCRIBE_BYTES >> 20
        )));
    }
    audio_format(name, bytes).ok_or_else(|| bad(format!("{name} isn't a sound file Bragi can tell (wav, mp3, flac, ogg, opus, m4a, webm or aac)")))
}

/// A reply as it should be read aloud: the visible answer (no reasoning), Markdown marks gone,
/// links as their text, code blocks left out (and said so), lines joined.
pub fn speakable(text: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
    let (_, answer) = crate::think::split(text);
    let mut out = String::new();
    let mut in_code = false;
    let push_break = |out: &mut String| {
        let t = out.trim_end().len();
        out.truncate(t);
        if !out.is_empty() {
            if !out.ends_with(['.', '!', '?', ':', ';']) {
                out.push('.');
            }
            out.push(' ');
        }
    };
    for ev in Parser::new_ext(&answer, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS) {
        match ev {
            Event::Start(Tag::CodeBlock(_)) => {
                in_code = true;
                push_break(&mut out);
                out.push_str("(A code block is left out.) ");
            }
            Event::End(TagEnd::CodeBlock) => in_code = false,
            Event::Text(t) | Event::Code(t) if !in_code => out.push_str(&t),
            Event::SoftBreak => out.push(' '),
            Event::HardBreak => push_break(&mut out),
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::TableCell | TagEnd::TableRow) => push_break(&mut out),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` in pieces of at most `max` characters, cut at sentence ends where it can be, else at
/// spaces, else anywhere.
pub fn split_for_speech(text: &str, max: usize) -> Vec<String> {
    let max = max.max(1);
    let mut pieces = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        if rest.chars().count() <= max {
            pieces.push(rest.to_string());
            break;
        }
        let limit = rest.char_indices().nth(max).map_or(rest.len(), |(i, _)| i);
        let head = &rest[..limit];
        let cut = head
            .char_indices()
            .filter(|(i, c)| matches!(c, '.' | '!' | '?' | ';' | '\n') && head[i + c.len_utf8()..].starts_with(char::is_whitespace))
            .map(|(i, c)| i + c.len_utf8())
            .next_back()
            .or_else(|| head.rfind(char::is_whitespace).filter(|i| *i > 0))
            .unwrap_or(limit);
        pieces.push(rest[..cut].trim().to_string());
        rest = rest[cut..].trim_start();
    }
    pieces.retain(|p| !p.is_empty());
    pieces
}

/// The `fmt ` chunk (format, channels, rate, bits) and the `data` bytes of a PCM WAV.
fn wav_parts(w: &[u8]) -> Option<([u8; 16], &[u8])> {
    if w.len() < 12 || &w[..4] != b"RIFF" || &w[8..12] != b"WAVE" {
        return None;
    }
    let (mut fmt, mut data) = (None, None);
    let mut at = 12;
    while at + 8 <= w.len() {
        let id = &w[at..at + 4];
        let len = u32::from_le_bytes([w[at + 4], w[at + 5], w[at + 6], w[at + 7]]) as usize;
        let body = at + 8;
        let end = body.saturating_add(len).min(w.len());
        if id == b"fmt " && end - body >= 16 {
            let mut f = [0u8; 16];
            f.copy_from_slice(&w[body..body + 16]);
            fmt = Some(f);
        } else if id == b"data" {
            data = Some(&w[body..end]);
        }
        at = body.saturating_add(len + (len & 1));
    }
    Some((fmt?, data?))
}

/// WAVs of one format (the same encoding, channels, rate and bits) as one WAV; `None` when they
/// aren't all WAV or differ.
pub fn join_wavs(parts: &[Vec<u8>]) -> Option<Vec<u8>> {
    let mut fmt = None;
    let mut data = Vec::new();
    for p in parts {
        let (f, d) = wav_parts(p)?;
        if fmt.is_some_and(|x| x != f) {
            return None;
        }
        fmt = Some(f);
        data.extend_from_slice(d);
    }
    let fmt = fmt?;
    let mut w = Vec::with_capacity(44 + data.len());
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&fmt);
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data.len() as u32).to_le_bytes());
    w.extend_from_slice(&data);
    Some(w)
}

/// The voice models in an OpenAI-compatible `/v1/models` listing (`json`) from endpoint `source`:
/// those whose `weirdnet.purpose` is `transcribe` or `speak` (a Ymir bridge, weirdnet-openai
/// 0.2.5, with `weirdnet.speech`). When no model has a `weirdnet` block (OpenAI and other
/// servers), models are matched by name and marked [`VoiceModel::by_name`].
pub fn parse_voice_models(json: &serde_json::Value, source: &str) -> VoiceView {
    let mut view = VoiceView { source: source.to_string(), ..Default::default() };
    let data = json.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default();
    let reported = data.iter().any(|m| m.get("weirdnet").is_some_and(|w| w.is_object()));
    for m in &data {
        let Some(id) = m.get("id").and_then(|i| i.as_str()) else { continue };
        if reported {
            let Some(w) = m.get("weirdnet") else { continue };
            let mut v = VoiceModel::new(id);
            v.replicas = w.get("replicas").and_then(|r| r.as_u64()).unwrap_or(0) as u32;
            v.status = w.get("state").and_then(|s| s.as_str()).map(|s| match s {
                "warm" => ModelStatus::Warm,
                "busy" => ModelStatus::Busy,
                "loading" => ModelStatus::Loading,
                _ => ModelStatus::Loadable,
            });
            match w.get("purpose").and_then(|p| p.as_str()) {
                Some("transcribe") => view.transcribers.push(v),
                Some("speak") => {
                    v.speech = w.get("speech").and_then(|s| serde_json::from_value::<SpeechProfile>(s.clone()).ok()).map(|p| SpeechInfo::from(&p));
                    view.speakers.push(v);
                }
                _ => {}
            }
        } else {
            let lower = id.to_ascii_lowercase();
            let mut v = VoiceModel::new(id);
            v.by_name = true;
            if lower.contains("whisper") || lower.contains("transcribe") || lower.contains("stt") {
                view.transcribers.push(v);
            } else if lower.contains("tts") || lower.contains("speech") {
                view.speakers.push(v);
            }
        }
    }
    view
}

/// A transcription reply (`json` or `verbose_json`) as a transcript.
pub fn parse_transcript(json: &serde_json::Value) -> Result<TranscriptView> {
    let text = json.get("text").and_then(|t| t.as_str()).ok_or_else(|| bad("the endpoint's transcription reply has no text"))?;
    let ms = |v: &serde_json::Value| v.as_f64().filter(|s| s.is_finite() && *s >= 0.0).map(|s| (s * 1000.0).round() as u64);
    let segments = json
        .get("segments")
        .and_then(|s| s.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    Some(Segment {
                        start_ms: ms(s.get("start")?)?,
                        end_ms: ms(s.get("end")?)?,
                        text: s.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(TranscriptView {
        text: text.to_string(),
        language: json.get("language").and_then(|l| l.as_str()).map(str::to_string),
        duration_ms: json.get("duration").and_then(ms),
        segments,
        model: String::new(),
        node: None,
    })
}

/// `multipart/form-data` bodies: what a transcription upload is (OpenAI's API), written here so
/// no HTTP client feature is needed, and read back by `bragi serve` and the test servers.
pub mod multipart {
    use super::{Result, bad};

    /// One field: text, or a file with its name and type.
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct Part {
        pub name: String,
        pub file_name: Option<String>,
        pub content_type: Option<String>,
        pub data: Vec<u8>,
    }

    impl Part {
        pub fn text(name: &str, value: &str) -> Self {
            Self { name: name.into(), data: value.as_bytes().to_vec(), ..Default::default() }
        }

        pub fn file(name: &str, file_name: &str, content_type: &str, data: Vec<u8>) -> Self {
            Self { name: name.into(), file_name: Some(file_name.into()), content_type: Some(content_type.into()), data }
        }

        /// The value as text (lossy).
        pub fn value(&self) -> String {
            String::from_utf8_lossy(&self.data).into_owned()
        }
    }

    fn quoted(s: &str) -> String {
        s.chars().filter(|c| !c.is_control() && *c != '"' && *c != '\\').collect()
    }

    /// The body and its `Content-Type` (with a boundary that appears in no part).
    pub fn encode(parts: &[Part]) -> (String, Vec<u8>) {
        let mut seed = [0u8; 12];
        let _ = getrandom::fill(&mut seed);
        let mut boundary = format!("bragi-{}", seed.iter().map(|b| format!("{b:02x}")).collect::<String>());
        while parts.iter().any(|p| p.data.windows(boundary.len()).any(|w| w == boundary.as_bytes())) {
            boundary.push('x');
        }
        let mut body = Vec::new();
        for p in parts {
            body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"", quoted(&p.name)).as_bytes());
            if let Some(f) = &p.file_name {
                body.extend_from_slice(format!("; filename=\"{}\"", quoted(f)).as_bytes());
            }
            body.extend_from_slice(b"\r\n");
            if let Some(t) = &p.content_type {
                body.extend_from_slice(format!("Content-Type: {}\r\n", quoted(t)).as_bytes());
            }
            body.extend_from_slice(b"\r\n");
            body.extend_from_slice(&p.data);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        (format!("multipart/form-data; boundary={boundary}"), body)
    }

    fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
        hay.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|p| p + from)
    }

    fn param(header: &str, key: &str) -> Option<String> {
        header.split(';').map(str::trim).find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            k.trim().eq_ignore_ascii_case(key).then(|| v.trim().trim_matches('"').to_string())
        })
    }

    /// The parts of a body sent with `content_type` (`multipart/form-data; boundary=…`).
    pub fn decode(content_type: &str, body: &[u8]) -> Result<Vec<Part>> {
        if !content_type.trim_start().to_ascii_lowercase().starts_with("multipart/form-data") {
            return Err(bad("send the audio as multipart/form-data"));
        }
        let boundary = param(content_type, "boundary").filter(|b| !b.is_empty()).ok_or_else(|| bad("the multipart body has no boundary"))?;
        let delim = format!("--{boundary}");
        let mut parts = Vec::new();
        let mut at = find(body, delim.as_bytes(), 0).ok_or_else(|| bad("the multipart body has no parts"))? + delim.len();
        loop {
            if body.get(at..at + 2) == Some(b"--") {
                return Ok(parts);
            }
            at = find(body, b"\r\n", at).ok_or_else(|| bad("a multipart part is cut off"))? + 2;
            let head_end = find(body, b"\r\n\r\n", at).ok_or_else(|| bad("a multipart part has no end to its headers"))?;
            let head = String::from_utf8_lossy(&body[at..head_end]).into_owned();
            let next = find(body, format!("\r\n{delim}").as_bytes(), head_end + 4).ok_or_else(|| bad("a multipart part is cut off"))?;
            let mut part = Part { data: body[head_end + 4..next].to_vec(), ..Default::default() };
            for line in head.lines() {
                let Some((k, v)) = line.split_once(':') else { continue };
                if k.trim().eq_ignore_ascii_case("content-disposition") {
                    part.name = param(v, "name").unwrap_or_default();
                    part.file_name = param(v, "filename");
                } else if k.trim().eq_ignore_ascii_case("content-type") {
                    part.content_type = Some(v.trim().to_string());
                }
            }
            parts.push(part);
            at = next + 2 + delim.len();
        }
    }

    /// The parts as `name → part` (the last of a name wins).
    pub fn by_name(parts: Vec<Part>) -> std::collections::BTreeMap<String, Part> {
        parts.into_iter().map(|p| (p.name.clone(), p)).collect()
    }
}

/// `voice-prefs.json`, read leniently (missing or unreadable: the defaults).
pub(crate) fn load_prefs(path: &std::path::Path) -> VoicePrefs {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Groups `ignored` field names from several pieces without repeats, in first-seen order.
pub(crate) fn merge_ignored(into: &mut Vec<String>, more: impl IntoIterator<Item = String>) {
    for f in more {
        if !into.contains(&f) {
            into.push(f);
        }
    }
}

/// Opens the sound file at `path` in the system player (detached; Bragi doesn't wait for it), for
/// a shell with no sound of its own (the terminal app). Only a sound file on this device is opened.
pub fn open_externally(path: &std::path::Path) -> Result<()> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if !path.is_file() || audio_format(&format!("x.{ext}"), &[]).is_none() && !matches!(ext.as_str(), "pcm") {
        return Err(CoreError::new(ErrorKind::NotFound, "that sound isn't on this device"));
    }
    let (program, args) = crate::video_play::system_open_command(path);
    std::process::Command::new(&program)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| CoreError::new(ErrorKind::Unavailable, format!("couldn't start {program}: {e}")))
}

/// How the shells show a duration such as `3.2 s`.
pub fn seconds(ms: u64) -> String {
    format!("{:.1} s", ms as f64 / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_are_read_without_markdown_reasoning_or_code() {
        let s = speakable("<think>hmm</think>## Title\nSome **bold** and a [link](https://x.y).\n\n```rust\nfn x() {}\n```\n- one\n- two");
        assert_eq!(s, "Title. Some bold and a link. (A code block is left out.) one. two.");
    }

    #[test]
    fn long_text_splits_at_sentence_ends() {
        let text = "One two three. Four five six! Seven eight nine ten eleven twelve.";
        let pieces = split_for_speech(text, 32);
        assert_eq!(pieces, vec!["One two three. Four five six!", "Seven eight nine ten eleven", "twelve."]);
        assert!(pieces.iter().all(|p| p.chars().count() <= 32));
        assert_eq!(split_for_speech("short", 100), vec!["short"]);
        assert_eq!(split_for_speech("abcdefgh", 3), vec!["abc", "def", "gh"]);
        assert!(split_for_speech("  ", 10).is_empty());
    }

    #[test]
    fn wavs_of_one_format_join() {
        let a = crate::demo::tone_wav(100, 440);
        let b = crate::demo::tone_wav(200, 440);
        let joined = join_wavs(&[a.clone(), b]).unwrap();
        assert_eq!(crate::audio::duration_ms(&joined), Some(300));
        assert!(join_wavs(&[a, b"not a wav".to_vec()]).is_none());
        assert!(join_wavs(&[]).is_none());
    }

    #[test]
    fn audio_formats_by_name_and_by_bytes() {
        assert_eq!(audio_format("a.WAV", b""), Some("wav"));
        assert_eq!(audio_format("memo", &crate::demo::tone_wav(10, 440)), Some("wav"));
        assert_eq!(audio_format("x", b"fLaC...."), Some("flac"));
        assert_eq!(audio_format("x", b"OggS...."), Some("ogg"));
        assert_eq!(audio_format("x.txt", b"hello"), None);
        assert!(check_transcribe("e.wav", b"").unwrap_err().message.contains("empty"));
        assert!(check_transcribe("n.txt", b"hello").unwrap_err().message.contains("sound file"));
    }

    #[test]
    fn multipart_round_trips() {
        let wav = crate::demo::tone_wav(50, 300);
        let (ct, body) =
            multipart::encode(&[multipart::Part::file("file", "a \"b\".wav", "audio/wav", wav.clone()), multipart::Part::text("model", "whisper")]);
        let parts = multipart::by_name(multipart::decode(&ct, &body).unwrap());
        assert_eq!(parts["file"].data, wav);
        assert_eq!(parts["file"].file_name.as_deref(), Some("a b.wav"));
        assert_eq!(parts["file"].content_type.as_deref(), Some("audio/wav"));
        assert_eq!(parts["model"].value(), "whisper");
        assert!(multipart::decode("application/json", &body).is_err());
    }

    #[test]
    fn models_listings_name_transcribers_and_speakers() {
        let ymir = serde_json::json!({"data": [
            {"id": "gemma", "weirdnet": {"purpose": "chat"}},
            {"id": "whisper-large-v3", "weirdnet": {"purpose": "transcribe", "state": "warm", "replicas": 1}},
            {"id": "kokoro-82m", "weirdnet": {"purpose": "speak", "state": "loadable", "speech": {"presets": ["af_heart"], "formats": ["wav", "mp3"], "speed": true, "max_input_chars": 500}}},
        ]});
        let v = parse_voice_models(&ymir, "e1");
        assert_eq!(v.transcribers.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["whisper-large-v3"]);
        let k = v.speaker(None).unwrap();
        let info = k.speech.as_ref().unwrap();
        assert_eq!((info.presets.clone(), info.max_input_chars, info.speed), (vec!["af_heart".to_string()], Some(500), true));
        assert_eq!(k.line(), "kokoro-82m (loadable) · voices: af_heart · wav, mp3 · speed · up to 500 characters");

        let openai = serde_json::json!({"data": [{"id": "gpt-4o"}, {"id": "whisper-1"}, {"id": "tts-1"}, {"id": "gpt-4o-mini-transcribe"}]});
        let v = parse_voice_models(&openai, "oa");
        assert_eq!(v.transcribers.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["whisper-1", "gpt-4o-mini-transcribe"]);
        assert!(v.speakers[0].by_name && v.speakers[0].id == "tts-1");
        assert!(v.speaker(Some("nope")).is_none());
    }

    #[test]
    fn transcripts_parse_plain_and_verbose() {
        let t = parse_transcript(&serde_json::json!({"text": "hi"})).unwrap();
        assert_eq!((t.text.as_str(), t.segments.len()), ("hi", 0));
        let t = parse_transcript(&serde_json::json!({"text": "a b", "language": "en", "duration": 2.5, "segments": [{"start": 0.0, "end": 1.2, "text": "a"}, {"start": 1.2, "end": 2.5, "text": " b"}]})).unwrap();
        assert_eq!(t.duration_ms, Some(2500));
        assert_eq!(t.segments[1], Segment { start_ms: 1200, end_ms: 2500, text: " b".into() });
        assert_eq!(t.timed_lines(), vec!["[00:00.0] a", "[00:01.2] b"]);
        assert!(parse_transcript(&serde_json::json!({"nope": 1})).is_err());
    }

    #[test]
    fn prefs_parse_and_check() {
        let p = VoicePrefs::default().parse("speak=kokoro voice=af_heart speed=1.25 language=en").unwrap();
        assert_eq!(p.line(), "speak=kokoro voice=af_heart speed=1.25 language=en");
        assert_eq!(p.speak_options().speed_per_mille().unwrap(), Some(1250));
        assert_eq!(p.parse("voice=").unwrap().voice, None);
        assert!(p.parse("speed=0").is_err() && p.parse("color=red").is_err() && p.parse("voice").is_err());
        assert_eq!(VoicePrefs::default().line(), "defaults");
        assert!(SpeakOptions { format: Some("aiff".into()), ..Default::default() }.format().is_err());
        assert_eq!(SpeakOptions::default().format().unwrap(), weirdnet_agent::AudioFormat::Wav);
    }
}
