//! Voice over MCP: `bragi_voices_list`, `bragi_transcribe` (voice to text) and `bragi_speak` (text
//! to voice). The work is `bragi-core`'s ([`bragi_core::voice`]); this reads the arguments, finds
//! the sound (inside the project root, a `data:` URL, or a session's file) and shapes the results.

use std::path::Path;

use base64::Engine as _;
use bragi_core::voice::{self, SpeakOptions, Spoken, TranscribeOptions, TranscriptView};
use bragi_core::{CoreError, ErrorKind};
use serde_json::{Value, json};
use weirdnet_mcp::{CallToolResult, Content, Param, ParamType as T, ToolSpec};

use crate::tools::{BragiTools, bad, spec};

const ENDPOINT: Param =
    Param::optional("endpoint", T::String, "`pool` (the default: the Weirdnet's speech models) or an endpoint id from bragi_endpoints_list.");
const MODEL: Param = Param::optional("model", T::String, "The model by id. Default: the best one there for the job.");
const LANGUAGE: Param = Param::optional("language", T::String, "ISO 639-1 (`en`). Default: the model detects it.");

const LIST_PARAMS: &[Param] = &[ENDPOINT];

const TRANSCRIBE_PARAMS: &[Param] = &[
    Param::optional(
        "file",
        T::String,
        "The sound (wav, mp3, ogg/opus, flac, m4a, webm; at most 25 MiB): a path inside the project root, a base64 data: URL, or with `session` the name of that session's file (a sound or a clip's soundtrack).",
    ),
    Param::optional("session", T::String, "With `file`: transcribe a file of this Bragi session."),
    ENDPOINT,
    MODEL,
    LANGUAGE,
    Param::optional("prompt", T::String, "Words to expect (names, terms), as a hint."),
    Param::optional("timestamps", T::Boolean, "Also return timed segments. Default false."),
];

const SPEAK_PARAMS: &[Param] = &[
    Param::optional("text", T::String, "What to say (Markdown is read as plain text; code blocks are left out)."),
    Param::optional("session", T::String, "Instead of `text`: read a message of this Bragi session aloud."),
    Param::optional("message", T::String, "With `session`: the message id. Default: the last answer."),
    ENDPOINT,
    MODEL,
    Param::optional("voice", T::String, "A voice by id (see bragi_voices_list). Default: the model's."),
    Param::optional("speed", T::Number, "0.25 to 4.0. Default 1.0."),
    LANGUAGE,
    Param::optional("instructions", T::String, "How to say it (tone, pace), for the models that take it."),
    Param::optional("format", T::Enum(&["wav", "mp3", "flac", "opus", "pcm16"]), "The audio format. Default wav."),
    Param::optional(
        "save",
        T::String,
        "Also save the audio to this path inside the project root (the server must allow writes; an existing file is not replaced).",
    ),
];

/// The voice tools every server offers (read-only apart from `bragi_speak`'s optional `save`).
pub const VOICE_TOOLS: &[ToolSpec] = &[
    spec(
        "bragi_voices_list",
        "The models that turn voice into text and text into voice here (the pool's or an endpoint's), with their voices, languages and limits.",
        LIST_PARAMS,
        true,
        false,
    ),
    spec(
        "bragi_transcribe",
        "Voice to text: a sound file (or a session file's soundtrack) transcribed by a speech model; the text, its language and, if asked, timed segments.",
        TRANSCRIBE_PARAMS,
        true,
        false,
    ),
    spec(
        "bragi_speak",
        "Text to voice: text or a session's message spoken by a speech model; returns the audio, with its format, length and the model in structuredContent.",
        SPEAK_PARAMS,
        false,
        false,
    ),
];

fn opt(args: &Value, k: &str) -> Option<String> {
    weirdnet_mcp::args::opt_string(args, k).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn speed(args: &Value) -> Result<Option<f32>, CoreError> {
    match args.get("speed") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().map(|s| Some(s as f32)).ok_or_else(|| bad("`speed` must be a number")),
    }
}

/// The transcript as MCP content: the text, then (when asked for) its timed lines.
pub fn transcript_result(t: &TranscriptView) -> CallToolResult {
    let mut content = vec![Content::text(t.text.clone())];
    if !t.segments.is_empty() {
        content.push(Content::text(t.timed_lines().join("\n")));
    }
    CallToolResult::new(content).with_structured(serde_json::to_value(t).unwrap_or(Value::Null))
}

/// The speech as MCP content: a line saying what it is, then the audio.
pub fn speech_result(s: &Spoken, saved: Option<&Path>) -> CallToolResult {
    let length = s.duration_ms().map(|ms| format!(", {}", voice::seconds(ms))).unwrap_or_default();
    let mut line = format!("{} speech from {}{length}.", s.format, if s.model.is_empty() { "the model" } else { &s.model });
    if let Some(p) = saved {
        line.push_str(&format!(" Saved to {}.", p.display()));
    }
    if !s.ignored.is_empty() {
        line.push_str(&format!(" The model did not use: {}.", s.ignored.join(", ")));
    }
    let structured = json!({
        "format": s.format,
        "mime_type": s.mime,
        "bytes": s.audio.len(),
        "duration_ms": s.duration_ms(),
        "sample_rate": s.sample_rate,
        "channels": s.channels,
        "model": s.model,
        "node": s.node,
        "ignored": s.ignored,
        "pieces": s.pieces,
        "saved": saved.map(|p| p.display().to_string()),
    });
    CallToolResult::new(vec![Content::text(line), Content::audio_bytes(&s.audio, s.mime.clone())]).with_structured(structured)
}

impl BragiTools {
    pub(crate) async fn voices_list(&self, args: &Value) -> Result<CallToolResult, CoreError> {
        let target = self.target_arg(args, None)?;
        let view = self.core().voice_view(target.as_ref()).await?;
        let text = view.lines().join("\n");
        Ok(CallToolResult::new(vec![Content::text(text)]).with_structured(serde_json::to_value(&view).unwrap_or(Value::Null)))
    }

    pub(crate) async fn transcribe(&self, args: &Value) -> Result<CallToolResult, CoreError> {
        let file = opt(args, "file").ok_or_else(|| bad("give `file`: the sound to transcribe"))?;
        let target = self.target_arg(args, opt(args, "model").as_deref())?;
        let opts = TranscribeOptions {
            model: opt(args, "model"),
            language: opt(args, "language"),
            prompt: opt(args, "prompt"),
            timestamps: args.get("timestamps").and_then(Value::as_bool).unwrap_or(false),
        };
        let core = self.core();
        let t = if let Some(session) = opt(args, "session") {
            core.transcribe_chat_file(target.as_ref(), &session, &file, &opts).await?
        } else if let Some(rest) = file.strip_prefix("data:") {
            let (head, data) = rest.split_once(',').ok_or_else(|| bad("a data: URL needs a comma before its data"))?;
            let mime = head.strip_suffix(";base64").ok_or_else(|| bad("only base64 data: URLs can be transcribed"))?;
            if data.len() > voice::MAX_TRANSCRIBE_BYTES / 3 * 4 + 4 {
                return Err(bad(format!("the sound is over {} MiB (trim it)", voice::MAX_TRANSCRIBE_BYTES >> 20)));
            }
            let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).map_err(|_| bad("the data: URL is not valid base64"))?;
            let ext = match mime {
                "audio/mpeg" | "audio/mp3" => "mp3",
                "audio/ogg" | "audio/opus" => "ogg",
                "audio/flac" | "audio/x-flac" => "flac",
                "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
                "audio/webm" => "webm",
                _ => "wav",
            };
            core.transcribe(target.as_ref(), bytes, &format!("sound.{ext}"), &opts).await?
        } else {
            let path = self.resolve(&file)?;
            core.transcribe_file(target.as_ref(), &path, &opts).await?
        };
        Ok(transcript_result(&t))
    }

    pub(crate) async fn speak(&self, args: &Value) -> Result<CallToolResult, CoreError> {
        let target = self.target_arg(args, opt(args, "model").as_deref())?;
        let opts = SpeakOptions {
            model: opt(args, "model"),
            voice: opt(args, "voice"),
            instructions: opt(args, "instructions"),
            language: opt(args, "language"),
            speed: speed(args)?,
            format: opt(args, "format"),
        };
        // Checked before any speech is made, so a refused save costs nothing.
        let save = match opt(args, "save") {
            None => None,
            Some(_) if !self.options().allow_writes => {
                return Err(CoreError::new(ErrorKind::BadRequest, "this server doesn't write files (start it with --allow-writes to `save`)"));
            }
            Some(p) => Some(self.write_path(&p)?),
        };
        let core = self.core();
        let spoken = match (opt(args, "text"), opt(args, "session")) {
            (Some(text), None) => core.speak(target.as_ref(), &text, &opts).await?,
            (None, Some(session)) => {
                let message = match opt(args, "message") {
                    Some(m) => m,
                    None => core
                        .conversation(&session)?
                        .messages
                        .iter()
                        .rev()
                        .find(|m| m.role == bragi_core::Role::Assistant)
                        .map(|m| m.id.clone())
                        .ok_or_else(|| bad("that session has no answer to read aloud yet"))?,
                };
                core.speak_message(target.as_ref(), &session, &message, &opts).await?
            }
            (Some(_), Some(_)) => return Err(bad("give `text` or `session`, not both")),
            (None, None) => return Err(bad("give `text` to say, or `session` (and `message`) to read aloud")),
        };
        let saved = match save {
            Some(path) => {
                if path.exists() {
                    return Err(CoreError::new(ErrorKind::BadRequest, format!("{} already exists", path.display())));
                }
                Some(core.save_speech(&spoken, Some(&path))?)
            }
            None => None,
        };
        Ok(speech_result(&spoken, saved.as_deref()))
    }

    /// A path to write inside the project root: its folder must exist inside the root.
    fn write_path(&self, p: &str) -> Result<std::path::PathBuf, CoreError> {
        let path = Path::new(p);
        let full = if path.is_absolute() { path.to_path_buf() } else { self.root().join(path) };
        let name = full.file_name().ok_or_else(|| bad("`save` needs a file name"))?.to_os_string();
        let dir = full.parent().unwrap_or(self.root());
        let dir = dir.canonicalize().map_err(|e| CoreError::new(ErrorKind::NotFound, format!("{}: {e}", dir.display())))?;
        if !dir.starts_with(self.root()) {
            return Err(bad(format!("{p} is outside the project root; the server only writes inside it")));
        }
        Ok(dir.join(name))
    }
}
