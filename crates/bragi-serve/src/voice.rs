//! Voice for editor extensions and other local tools: voice to text and text to voice through the
//! same pool and endpoints as the app, shaped like OpenAI's audio API so its clients work as-is.
//!
//! - `GET /v1/voices` (the pool), `POST /v1/voices` `{target?}`: the speech models there, their
//!   voices, languages and limits, and this device's voice choices.
//! - `POST /v1/audio/transcriptions`: multipart (`file`, `model?`, `language?`, `prompt?`,
//!   `response_format?` = `json` | `verbose_json` | `text`, `timestamp_granularities[]?`,
//!   `target?` as JSON), or JSON `{path | audio (base64) + name, model?, language?, prompt?,
//!   timestamps?, target?}`. JSON replies are the [`TranscriptView`]; multipart ones follow
//!   `response_format` (`json`: `{text}`; `verbose_json`: with `language`, `duration` in seconds and
//!   `segments`; `text`: the text alone).
//! - `POST /v1/audio/speech`: JSON `{input, model?, voice?, speed?, response_format?,
//!   instructions?, language?, target?}`, or `{session, message?}` to read a message aloud (the
//!   last answer when `message` is left out). The reply is the audio with its own `Content-Type`,
//!   and `x-audio-sample-rate`, `x-bragi-model`, `x-bragi-duration-ms` and `x-bragi-ignored`.

use std::path::PathBuf;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use bragi_core::voice::{self, SpeakOptions, TranscribeOptions, TranscriptView};
use bragi_core::{CoreError, ErrorKind, Role, Target};
use serde::Deserialize;
use serde_json::json;

use crate::{App, core_error};

/// Largest transcription body: the 25 MiB sound as base64 in JSON, with room to spare.
pub const MAX_AUDIO_BODY: usize = 36 * 1024 * 1024;

fn bad(m: impl Into<String>) -> CoreError {
    CoreError::new(ErrorKind::BadRequest, m)
}

fn some(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct VoicesBody {
    #[serde(default)]
    target: Option<Target>,
}

async fn view(app: &App, target: Option<&Target>) -> Response {
    match app.core.voice_view(target).await {
        Ok(v) => Json(json!({"voices": v, "lines": v.lines(), "prefs": app.core.voice_prefs()})).into_response(),
        Err(e) => core_error(e),
    }
}

pub(crate) async fn voices(State(app): State<App>) -> Response {
    view(&app, None).await
}

pub(crate) async fn voices_for(State(app): State<App>, Json(b): Json<VoicesBody>) -> Response {
    view(&app, b.target.as_ref()).await
}

#[derive(Debug, Default, Deserialize)]
struct TranscribeJson {
    #[serde(default)]
    path: Option<PathBuf>,
    #[serde(default)]
    audio: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    timestamps: bool,
    #[serde(default)]
    target: Option<Target>,
}

/// What OpenAI's clients asked to get back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reply {
    Bragi,
    Json,
    Verbose,
    Text,
}

fn openai_reply(t: &TranscriptView, reply: Reply) -> Response {
    match reply {
        Reply::Bragi => Json(t).into_response(),
        Reply::Json => Json(json!({"text": t.text})).into_response(),
        Reply::Text => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], t.text.clone()).into_response(),
        Reply::Verbose => Json(json!({
            "task": "transcribe",
            "text": t.text,
            "language": t.language,
            "duration": t.duration_ms.map(|ms| ms as f64 / 1000.0),
            "segments": t.segments.iter().enumerate().map(|(i, s)| json!({
                "id": i,
                "start": s.start_ms as f64 / 1000.0,
                "end": s.end_ms as f64 / 1000.0,
                "text": s.text,
            })).collect::<Vec<_>>(),
            "model": t.model,
        }))
        .into_response(),
    }
}

pub(crate) async fn transcriptions(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let ct = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let run = async {
        if ct.to_ascii_lowercase().starts_with("multipart/") {
            let mut parts = voice::multipart::by_name(voice::multipart::decode(&ct, &body)?);
            let file = parts.remove("file").ok_or_else(|| bad("send the sound as the `file` field"))?;
            let text = |k: &str| some(parts.get(k).map(voice::multipart::Part::value));
            let reply = match text("response_format").as_deref() {
                None | Some("json") => Reply::Json,
                Some("verbose_json") => Reply::Verbose,
                Some("text") => Reply::Text,
                Some(other) => return Err(bad(format!("`response_format` is json, verbose_json or text, not `{other}`"))),
            };
            let target = match text("target") {
                Some(t) => Some(serde_json::from_str::<Target>(&t).map_err(|e| bad(format!("`target`: {e}")))?),
                None => None,
            };
            let granular = parts.keys().any(|k| k.starts_with("timestamp_granularities"));
            let opts = TranscribeOptions {
                model: text("model"),
                language: text("language"),
                prompt: text("prompt"),
                timestamps: reply == Reply::Verbose || granular,
            };
            let name = file.file_name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| "sound.wav".into());
            let t = app.core.transcribe(target.as_ref(), file.data, &name, &opts).await?;
            return Ok((t, reply));
        }
        let b: TranscribeJson = serde_json::from_slice(&body).map_err(|e| bad(format!("the body: {e}")))?;
        let opts = TranscribeOptions { model: some(b.model), language: some(b.language), prompt: some(b.prompt), timestamps: b.timestamps };
        let t = match (b.path, b.audio) {
            (Some(p), None) => {
                if !p.is_absolute() {
                    return Err(bad("`path` must be absolute"));
                }
                app.core.transcribe_file(b.target.as_ref(), &p, &opts).await?
            }
            (None, Some(a)) => {
                let bytes = base64::engine::general_purpose::STANDARD.decode(a.trim()).map_err(|_| bad("`audio` is not valid base64"))?;
                let name = some(b.name).unwrap_or_else(|| "sound.wav".into());
                app.core.transcribe(b.target.as_ref(), bytes, &name, &opts).await?
            }
            _ => return Err(bad("give `path` (a sound file on this machine) or `audio` (base64)")),
        };
        Ok((t, Reply::Bragi))
    };
    match run.await {
        Ok((t, reply)) => openai_reply(&t, reply),
        Err(e) => core_error(e),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct SpeechBody {
    #[serde(default)]
    input: Option<String>,
    #[serde(default)]
    session: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    voice: Option<String>,
    #[serde(default)]
    speed: Option<f32>,
    #[serde(default)]
    response_format: Option<String>,
    #[serde(default)]
    instructions: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    target: Option<Target>,
}

pub(crate) async fn speech(State(app): State<App>, Json(b): Json<SpeechBody>) -> Response {
    let run = async {
        // This device's voice choices fill in what the request leaves out (in the core).
        let opts = SpeakOptions {
            model: some(b.model),
            voice: some(b.voice),
            instructions: some(b.instructions),
            language: some(b.language),
            speed: b.speed,
            format: some(b.response_format),
        };
        let core = &app.core;
        match (some(b.input), some(b.session)) {
            (Some(text), None) => core.speak(b.target.as_ref(), &text, &opts).await,
            (None, Some(session)) => {
                let message = match some(b.message) {
                    Some(m) => m,
                    None => core
                        .conversation(&session)?
                        .messages
                        .iter()
                        .rev()
                        .find(|m| m.role == Role::Assistant)
                        .map(|m| m.id.clone())
                        .ok_or_else(|| bad("that session has no answer to read aloud yet"))?,
                };
                core.speak_message(b.target.as_ref(), &session, &message, &opts).await
            }
            (Some(_), Some(_)) => Err(bad("give `input` or `session`, not both")),
            (None, None) => Err(bad("give `input` (the text to say) or `session` (and `message`)")),
        }
    };
    match run.await {
        Ok(s) => {
            let mut r = Response::new(Body::from(s.audio.clone()));
            let h = r.headers_mut();
            if let Ok(v) = HeaderValue::from_str(&s.mime) {
                h.insert(header::CONTENT_TYPE, v);
            }
            let mut put = |k: &'static str, v: String| {
                if let Ok(v) = HeaderValue::from_str(&v) {
                    h.insert(k, v);
                }
            };
            if let Some(rate) = s.sample_rate {
                put("x-audio-sample-rate", rate.to_string());
            }
            if !s.model.is_empty() {
                put("x-bragi-model", s.model.clone());
            }
            if let Some(ms) = s.duration_ms() {
                put("x-bragi-duration-ms", ms.to_string());
            }
            if !s.ignored.is_empty() {
                put("x-bragi-ignored", s.ignored.join(","));
            }
            r
        }
        Err(e) => core_error(e),
    }
}
