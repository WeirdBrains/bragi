//! A minimal OpenAI-compatible client (LF-11): list models, test a connection and stream a chat
//! completion from any `…/v1`-style base URL, with an optional bearer key; and the audio API
//! (`/v1/audio/transcriptions`, `/v1/audio/speech`) for voice to text and back. The key is only ever
//! put in the `Authorization` header; it is never logged and never part of an error message.

use std::time::{Duration, Instant};

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use weirdnet_agent::pool::PoolEvent;
use weirdnet_agent::remote::infer::v2::Usage;
use weirdnet_agent::{CancelToken, Message};

use crate::error::{CoreError, ErrorKind, Result};

const CONNECT: Duration = Duration::from_secs(10);
const LIST_TIMEOUT: Duration = Duration::from_secs(15);

/// Where to call and with what key (already unsealed; lives only for the call).
#[derive(Clone)]
pub struct Target {
    pub base_url: String,
    pub api_key: Option<String>,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target").field("base_url", &self.base_url).field("api_key", &self.api_key.as_ref().map(|_| "…")).finish()
    }
}

/// The result of testing a connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TestReport {
    pub ok: bool,
    pub models: Vec<String>,
    pub latency_ms: u64,
    pub message: String,
}

/// Checks and normalizes a base URL: http(s) only, no credentials in it, no trailing slash.
pub fn normalize_url(url: &str) -> Result<String> {
    let u = url.trim().trim_end_matches('/');
    let rest = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://"));
    let Some(rest) = rest.filter(|r| !r.is_empty()) else {
        return Err(CoreError::new(ErrorKind::BadRequest, "the address must start with http:// or https://"));
    };
    let host = rest.split('/').next().unwrap_or_default();
    if host.contains('@') {
        return Err(CoreError::new(ErrorKind::BadRequest, "put the API key in the key field, not in the address"));
    }
    if host.is_empty() || u.contains(char::is_whitespace) || u.contains('?') || u.contains('#') {
        return Err(CoreError::new(ErrorKind::BadRequest, "that isn't a usable address"));
    }
    Ok(u.to_string())
}

/// True for plain http to a host that isn't this machine: traffic (and the key) are readable on the way.
pub fn is_insecure(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let host = rest.split('/').next().unwrap_or_default();
    let name =
        if host.starts_with('[') { host.split(']').next().unwrap_or("").trim_start_matches('[') } else { host.split(':').next().unwrap_or("") };
    !(name == "localhost" || name == "127.0.0.1" || name == "::1")
}

fn client(timeout: Option<Duration>) -> Result<reqwest::Client> {
    let mut b = reqwest::Client::builder().connect_timeout(CONNECT).user_agent(concat!("bragi/", env!("CARGO_PKG_VERSION")));
    if let Some(t) = timeout {
        b = b.timeout(t);
    }
    b.build().map_err(|e| CoreError::new(ErrorKind::Other, format!("http client: {e}")))
}

fn authed(r: reqwest::RequestBuilder, t: &Target) -> reqwest::RequestBuilder {
    match t.api_key.as_deref().filter(|k| !k.is_empty()) {
        Some(k) => r.bearer_auth(k),
        None => r,
    }
}

/// An error from a transport failure. `reqwest` errors can carry the URL; the URL has no secret
/// (see [`normalize_url`]) but is dropped anyway so messages stay short.
fn transport(e: reqwest::Error) -> CoreError {
    let what = if e.is_timeout() {
        "the endpoint timed out"
    } else if e.is_connect() {
        "couldn't connect to the endpoint"
    } else {
        "the connection to the endpoint failed"
    };
    CoreError::new(ErrorKind::Unavailable, what)
}

/// An HTTP error status as a typed error, with the API's own message when it sent one.
async fn status_error(resp: reqwest::Response) -> CoreError {
    let code = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let detail = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.pointer("/error/message").or_else(|| v.get("error")).and_then(|m| m.as_str().map(str::to_string)))
        .unwrap_or_default();
    let detail: String = detail.chars().take(300).collect();
    let (kind, head) = match code.as_u16() {
        401 | 403 => (ErrorKind::Refused, "the endpoint refused the API key".to_string()),
        404 => (ErrorKind::BadRequest, "the endpoint has no such address or model (404)".to_string()),
        413 => (ErrorKind::BadRequest, "the request is too large for the endpoint (413)".to_string()),
        429 => (ErrorKind::Busy, "the endpoint is rate limiting you (429)".to_string()),
        400..=499 => (ErrorKind::BadRequest, format!("the endpoint rejected the request ({})", code.as_u16())),
        _ => (ErrorKind::Unavailable, format!("the endpoint failed ({})", code.as_u16())),
    };
    CoreError::new(kind, if detail.is_empty() { head } else { format!("{head}: {detail}") })
}

/// `GET {base}/models`: the model ids, sorted.
pub async fn list_models(t: &Target) -> Result<Vec<String>> {
    let resp = authed(client(Some(LIST_TIMEOUT))?.get(format!("{}/models", t.base_url)), t).send().await.map_err(transport)?;
    if !resp.status().is_success() {
        return Err(status_error(resp).await);
    }
    let v: serde_json::Value =
        resp.json().await.map_err(|_| CoreError::new(ErrorKind::BadRequest, "that address answered, but not like an OpenAI-compatible API"))?;
    let data = v
        .get("data")
        .and_then(|d| d.as_array())
        .ok_or_else(|| CoreError::new(ErrorKind::BadRequest, "that address answered, but not like an OpenAI-compatible API"))?;
    let mut ids: Vec<String> = data.iter().filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(str::to_string)).collect();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// What `model` reports in a `/v1/models` listing (`json`): `weirdnet.context` and
/// `weirdnet.limits`, with `weirdnet.max_request_bytes` (a Ymir bridge on weirdnet-openai 0.2.4
/// or newer says them; 0.2.5 adds the video limits). Absent fields, other servers and unknown models give unknown limits, never a guess.
pub fn parse_model_limits(json: &serde_json::Value, model: &str) -> crate::video::ModelLimits {
    let Some(w) = json
        .get("data")
        .and_then(|d| d.as_array())
        .and_then(|d| d.iter().find(|m| m.get("id").and_then(|i| i.as_str()) == Some(model)))
        .and_then(|m| m.get("weirdnet"))
    else {
        return crate::video::ModelLimits::default();
    };
    let context = w.get("context").and_then(|c| c.as_u64()).and_then(|c| u32::try_from(c).ok());
    let mut media: weirdnet_agent::MediaLimits = w.get("limits").and_then(|l| serde_json::from_value(l.clone()).ok()).unwrap_or_default();
    if let Some(b) = w.get("max_request_bytes").and_then(|b| b.as_u64()) {
        media.max_request_bytes = Some(media.max_request_bytes.map_or(b, |m| m.min(b)));
    }
    crate::video::ModelLimits::new(context, media)
}

/// Whether `model` in a `/v1/models` listing (`json`) reads video itself: `weirdnet.video` (beside
/// `weirdnet.vision` and `weirdnet.audio`) or `weirdnet.inputs.video`, both of which a Ymir bridge
/// on weirdnet-openai 0.2.5 says. Anything else, including other servers, is no: clips go as frames.
pub fn parse_model_video(json: &serde_json::Value, model: &str) -> bool {
    json.get("data")
        .and_then(|d| d.as_array())
        .and_then(|d| d.iter().find(|m| m.get("id").and_then(|i| i.as_str()) == Some(model)))
        .and_then(|m| m.get("weirdnet"))
        .is_some_and(|w| {
            w.get("video").and_then(|v| v.as_bool()).unwrap_or(false) || w.pointer("/inputs/video").and_then(|v| v.as_bool()).unwrap_or(false)
        })
}

/// `GET {base}/models` and [`parse_model_limits`] for `model`.
pub async fn model_limits(t: &Target, model: &str) -> Result<crate::video::ModelLimits> {
    Ok(model_media(t, model).await?.0)
}

/// `GET {base}/models`: [`parse_model_limits`] and [`parse_model_video`] for `model`.
pub async fn model_media(t: &Target, model: &str) -> Result<(crate::video::ModelLimits, bool)> {
    let v = listing(t).await?;
    Ok((parse_model_limits(&v, model), parse_model_video(&v, model)))
}

/// Lists the models and says how long it took; never an error, the report carries it.
pub async fn test(t: &Target) -> TestReport {
    let start = Instant::now();
    match list_models(t).await {
        Ok(models) => {
            let message = format!("Connected; {} model{}.", models.len(), if models.len() == 1 { "" } else { "s" });
            TestReport { ok: true, models, latency_ms: start.elapsed().as_millis() as u64, message }
        }
        Err(e) => TestReport { ok: false, models: Vec::new(), latency_ms: start.elapsed().as_millis() as u64, message: e.message },
    }
}

/// What a streamed completion ended with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Finished {
    pub finish_reason: Option<String>,
    /// Tool calls the model asked for (only when the request offered tools).
    pub tool_calls: Vec<weirdnet_agent::ToolCall>,
    /// The provider's summary of the reasoning, from `reasoning_details` entries of type
    /// `reasoning.summary` (OpenRouter and providers that follow it), when it sent one.
    pub reasoning_summary: Option<String>,
}

/// Joins streamed `delta.tool_calls` fragments (an `index`, then name and argument pieces) into whole calls.
#[derive(Default)]
struct CallParts(std::collections::BTreeMap<u64, (String, String, String)>);

impl CallParts {
    fn push(&mut self, delta: &serde_json::Value) {
        for (i, c) in delta.as_array().into_iter().flatten().enumerate() {
            let e = self.0.entry(c.get("index").and_then(|x| x.as_u64()).unwrap_or(i as u64)).or_default();
            if let Some(id) = c.get("id").and_then(|x| x.as_str()) {
                e.0 = id.to_string();
            }
            if let Some(f) = c.get("function") {
                if let Some(n) = f.get("name").and_then(|x| x.as_str()) {
                    e.1.push_str(n);
                }
                if let Some(a) = f.get("arguments").and_then(|x| x.as_str()) {
                    e.2.push_str(a);
                }
            }
        }
    }

    fn finish(self) -> Vec<weirdnet_agent::ToolCall> {
        self.0
            .into_iter()
            .filter(|(_, (_, name, _))| !name.is_empty())
            .map(|(i, (id, name, args))| weirdnet_agent::ToolCall {
                id: if id.is_empty() { format!("call_{i}") } else { id },
                name,
                // A model that sends broken JSON gets an empty object; the tool reports what is missing.
                arguments: serde_json::from_str(&args).unwrap_or_else(|_| serde_json::json!({})),
            })
            .collect()
    }
}

/// OpenAI wire form of the agent's messages: tool calls as `function` objects with string
/// arguments, tool results with their `tool_call_id`.
pub fn wire_messages(messages: &[Message]) -> serde_json::Value {
    messages
        .iter()
        .map(|m| {
            let mut v = serde_json::json!({ "role": m.role, "content": m.content });
            if !m.tool_calls.is_empty() {
                v["tool_calls"] = m
                    .tool_calls
                    .iter()
                    .map(|c| serde_json::json!({ "id": c.id, "type": "function", "function": { "name": c.name, "arguments": c.arguments.to_string() } }))
                    .collect();
                if m.content.text().is_empty() {
                    v["content"] = serde_json::Value::Null;
                }
            }
            if let Some(id) = &m.tool_call_id {
                v["tool_call_id"] = serde_json::json!(id);
            }
            v
        })
        .collect()
}

/// OpenAI `tools` for the agent's tool specs.
pub fn wire_tools(tools: &[weirdnet_agent::ToolSpec]) -> serde_json::Value {
    tools
        .iter()
        .map(
            |t| serde_json::json!({ "type": "function", "function": { "name": t.name, "description": t.description, "parameters": t.input_schema } }),
        )
        .collect()
}

/// `POST {base}/chat/completions` with `stream: true`; text, reasoning and usage go to `tx` as the
/// pool's events so the shared coalescer and think-splitter handle them. Errors before any text are
/// plain errors; so is a cut-off stream (the caller keeps what arrived).
pub async fn chat_stream(
    t: &Target,
    model: &str,
    messages: &[Message],
    tx: &mpsc::UnboundedSender<PoolEvent>,
    cancel: &CancelToken,
) -> Result<Finished> {
    chat_stream_with(t, model, serde_json::json!(messages), None, tx, cancel).await
}

/// [`chat_stream`] with the messages already in wire form and, optionally, `tools` (see
/// [`wire_tools`]); the tool calls the model asks for come back in [`Finished`].
pub async fn chat_stream_with(
    t: &Target,
    model: &str,
    messages: serde_json::Value,
    tools: Option<serde_json::Value>,
    tx: &mpsc::UnboundedSender<PoolEvent>,
    cancel: &CancelToken,
) -> Result<Finished> {
    let mut body = serde_json::json!({
        "model": model,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if let Some(tools) = tools.filter(|t| t.as_array().is_some_and(|a| !a.is_empty())) {
        body["tools"] = tools;
    }
    let mut calls = CallParts::default();
    let req = authed(client(None)?.post(format!("{}/chat/completions", t.base_url)), t).json(&body);
    let resp = tokio::select! {
        r = req.send() => r.map_err(transport)?,
        _ = cancel.cancelled() => return Err(CoreError::new(ErrorKind::Cancelled, "stopped")),
    };
    if !resp.status().is_success() {
        return Err(status_error(resp).await);
    }
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    let mut out = Finished::default();
    loop {
        let chunk = tokio::select! {
            c = stream.next() => c,
            _ = cancel.cancelled() => return Err(CoreError::new(ErrorKind::Cancelled, "stopped")),
        };
        let Some(chunk) = chunk else { break };
        let chunk = chunk.map_err(|_| CoreError::new(ErrorKind::Unavailable, "the endpoint's stream was cut off"))?;
        buf.extend_from_slice(&chunk);
        while let Some(nl) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=nl).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(data) = line.trim().strip_prefix("data:") else { continue };
            let data = data.trim();
            if data == "[DONE]" {
                out.tool_calls = calls.finish();
                return Ok(out);
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(data) else { continue };
            if let Some(e) = v.get("error") {
                let m = e.get("message").and_then(|m| m.as_str()).unwrap_or("the endpoint reported an error");
                return Err(CoreError::new(ErrorKind::Other, m.chars().take(300).collect::<String>()));
            }
            if let Some(c) = v.pointer("/choices/0") {
                let d = c.get("delta");
                let reasoning = d.and_then(|d| d.get("reasoning_content").or_else(|| d.get("reasoning"))).and_then(|r| r.as_str());
                if let Some(r) = reasoning.filter(|r| !r.is_empty()) {
                    let _ = tx.send(PoolEvent::Reasoning(r.to_string()));
                }
                // `reasoning_details`: the summary goes beside the reasoning; its text entries
                // are the reasoning only when the plain fields didn't carry it already.
                for item in d.and_then(|d| d.get("reasoning_details")).and_then(|r| r.as_array()).into_iter().flatten() {
                    match item.get("type").and_then(|t| t.as_str()) {
                        Some("reasoning.summary") => {
                            if let Some(t) = item.get("summary").and_then(|t| t.as_str()).filter(|t| !t.is_empty()) {
                                out.reasoning_summary.get_or_insert_with(String::new).push_str(t);
                            }
                        }
                        Some("reasoning.text") if reasoning.is_none() => {
                            if let Some(t) = item.get("text").and_then(|t| t.as_str()).filter(|t| !t.is_empty()) {
                                let _ = tx.send(PoolEvent::Reasoning(t.to_string()));
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(text) = d.and_then(|d| d.get("content")).and_then(|c| c.as_str()).filter(|c| !c.is_empty()) {
                    let _ = tx.send(PoolEvent::Text(text.to_string()));
                }
                if let Some(tc) = d.and_then(|d| d.get("tool_calls")) {
                    calls.push(tc);
                }
                if let Some(f) = c.get("finish_reason").and_then(|f| f.as_str()) {
                    out.finish_reason = Some(f.to_string());
                }
            }
            if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
                let n = |k: &str| u.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
                let mut usage = Usage::default();
                usage.prompt_tokens = n("prompt_tokens");
                usage.completion_tokens = n("completion_tokens");
                let _ = tx.send(PoolEvent::Usage(usage));
            }
        }
    }
    // The body ended without `[DONE]`: some servers do that after the last chunk.
    if out.finish_reason.is_none() {
        return Err(CoreError::new(ErrorKind::Unavailable, "the endpoint's stream ended early"));
    }
    out.tool_calls = calls.finish();
    Ok(out)
}

/// A chat endpoint as the agent's model: each turn streams a completion with the tools offered
/// and returns the text and the tool calls (the loop is `weirdnet_agent::AgentSession`).
pub struct EndpointBackend {
    target: Target,
    model: String,
    label: String,
}

impl EndpointBackend {
    pub fn new(target: Target, model: String, label: String) -> Self {
        Self { target, model, label }
    }
}

#[async_trait::async_trait]
impl weirdnet_agent::ModelBackend for EndpointBackend {
    fn name(&self) -> String {
        format!("{}@{}", self.model, self.label)
    }

    async fn complete(
        &self,
        messages: &[Message],
        tools: &[weirdnet_agent::ToolSpec],
        deltas: &weirdnet_agent::DeltaSink,
        cancel: &CancelToken,
    ) -> std::result::Result<weirdnet_agent::ModelTurn, weirdnet_agent::ModelError> {
        use weirdnet_agent::ModelError;
        let (tx, mut rx) = mpsc::unbounded_channel::<PoolEvent>();
        let sink = deltas.clone();
        let fwd = tokio::spawn(async move {
            let mut text = String::new();
            while let Some(e) = rx.recv().await {
                if let PoolEvent::Text(t) = e {
                    sink.text(t.clone());
                    text.push_str(&t);
                }
            }
            text
        });
        let r = chat_stream_with(&self.target, &self.model, wire_messages(messages), Some(wire_tools(tools)), &tx, cancel).await;
        drop(tx);
        let text = fwd.await.unwrap_or_default();
        match r {
            Ok(f) => Ok(weirdnet_agent::ModelTurn { text, tool_calls: f.tool_calls }),
            Err(e) if e.kind == ErrorKind::Cancelled => Err(ModelError::Cancelled),
            Err(e) if e.kind == ErrorKind::Unavailable => Err(ModelError::Unavailable(e.message)),
            Err(e) => Err(ModelError::Failed(e.message)),
        }
    }
}

/// How long a transcription or speech request to an endpoint may take.
const AUDIO_TIMEOUT: Duration = Duration::from_secs(300);

async fn listing(t: &Target) -> Result<serde_json::Value> {
    let resp = authed(client(Some(LIST_TIMEOUT))?.get(format!("{}/models", t.base_url)), t).send().await.map_err(transport)?;
    if !resp.status().is_success() {
        return Err(status_error(resp).await);
    }
    resp.json().await.map_err(|_| CoreError::new(ErrorKind::BadRequest, "that address answered, but not like an OpenAI-compatible API"))
}

/// `GET {base}/models`: the transcribers and speakers it lists ([`crate::voice::parse_voice_models`]).
pub async fn voice_models(t: &Target, source: &str) -> Result<crate::voice::VoiceView> {
    Ok(crate::voice::parse_voice_models(&listing(t).await?, source))
}

/// `POST {base}/audio/transcriptions` (multipart, OpenAI's API; a Ymir bridge on weirdnet-openai
/// 0.2.5 serves it over the pool): `file`, `model`, `language`, `prompt`, and with timestamps
/// `response_format=verbose_json` and `timestamp_granularities[]=segment`.
pub async fn transcribe(
    t: &Target,
    audio: Vec<u8>,
    name: &str,
    format: &str,
    model: &str,
    opts: &crate::voice::TranscribeOptions,
) -> Result<crate::voice::TranscriptView> {
    use crate::voice::multipart::Part;
    let file_name = if crate::voice::audio_format(name, &[]) == Some(format) { name.to_string() } else { format!("audio.{format}") };
    let mut parts = vec![Part::file("file", &file_name, crate::voice::audio_mime(format), audio), Part::text("model", model)];
    if let Some(l) = opts.language.as_deref().filter(|l| !l.trim().is_empty()) {
        parts.push(Part::text("language", l));
    }
    if let Some(p) = opts.prompt.as_deref().filter(|p| !p.trim().is_empty()) {
        parts.push(Part::text("prompt", p));
    }
    parts.push(Part::text("response_format", if opts.timestamps { "verbose_json" } else { "json" }));
    if opts.timestamps {
        parts.push(Part::text("timestamp_granularities[]", "segment"));
    }
    let (content_type, body) = crate::voice::multipart::encode(&parts);
    let req = client(Some(AUDIO_TIMEOUT))?
        .post(format!("{}/audio/transcriptions", t.base_url))
        .header(reqwest::header::CONTENT_TYPE, content_type)
        .body(body);
    let resp = authed(req, t).send().await.map_err(transport)?;
    if !resp.status().is_success() {
        return Err(status_error(resp).await);
    }
    let served = header(&resp, "x-weirdnet-model").unwrap_or_else(|| model.to_string());
    let v: serde_json::Value =
        resp.json().await.map_err(|_| CoreError::new(ErrorKind::BadRequest, "the endpoint's transcription reply isn't JSON"))?;
    let mut out = crate::voice::parse_transcript(&v)?;
    out.model = served;
    Ok(out)
}

fn header(resp: &reqwest::Response, name: &str) -> Option<String> {
    resp.headers().get(name).and_then(|v| v.to_str().ok()).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// The format named by a speech reply's `Content-Type` (`audio/wav`, `audio/mpeg`, `audio/pcm;rate=…`).
fn format_of_type(content_type: &str) -> Option<weirdnet_agent::AudioFormat> {
    use weirdnet_agent::AudioFormat as F;
    let mime = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    Some(match mime.as_str() {
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => F::Wav,
        "audio/mpeg" | "audio/mp3" => F::Mp3,
        "audio/flac" | "audio/x-flac" => F::Flac,
        "audio/ogg" | "audio/opus" => F::Opus,
        "audio/pcm" | "audio/l16" => F::Pcm16,
        _ => return None,
    })
}

/// `POST {base}/audio/speech` (OpenAI's API; a Ymir bridge serves it over the pool): `model`,
/// `input`, `voice`, `instructions`, `response_format`, `speed`, and `weirdnet.language`. The
/// reply's `Content-Type`, `x-audio-sample-rate`, `x-weirdnet-audio-channels` and
/// `x-weirdnet-ignored` say what came back.
pub async fn speak(t: &Target, text: &str, model: &str, opts: &crate::voice::SpeakOptions) -> Result<crate::voice::Spoken> {
    let format = opts.format()?;
    let mut body = serde_json::json!({ "model": model, "input": text, "response_format": format.as_str() });
    if let Some(v) = opts.voice.as_deref().filter(|v| !v.trim().is_empty()) {
        body["voice"] = serde_json::json!(v);
    }
    if let Some(i) = opts.instructions.as_deref().filter(|i| !i.trim().is_empty()) {
        body["instructions"] = serde_json::json!(i);
    }
    if let Some(s) = opts.speed {
        opts.speed_per_mille()?;
        body["speed"] = serde_json::json!(s);
    }
    if let Some(l) = opts.language.as_deref().filter(|l| !l.trim().is_empty()) {
        body["weirdnet"] = serde_json::json!({ "language": l });
    }
    let resp = authed(client(Some(AUDIO_TIMEOUT))?.post(format!("{}/audio/speech", t.base_url)).json(&body), t).send().await.map_err(transport)?;
    if !resp.status().is_success() {
        return Err(status_error(resp).await);
    }
    let content_type = header(&resp, "content-type").unwrap_or_default();
    let got = format_of_type(&content_type).unwrap_or(format);
    let rate = header(&resp, "x-audio-sample-rate")
        .and_then(|r| r.parse().ok())
        .or_else(|| content_type.split(';').find_map(|p| p.trim().strip_prefix("rate=").and_then(|r| r.parse().ok())));
    let channels = header(&resp, "x-weirdnet-audio-channels").and_then(|c| c.parse().ok());
    let served = header(&resp, "x-weirdnet-model").unwrap_or_else(|| model.to_string());
    let ignored = header(&resp, "x-weirdnet-ignored")
        .map(|i| i.split(',').map(|f| f.trim().to_string()).filter(|f| !f.is_empty()).collect())
        .unwrap_or_default();
    let audio = resp.bytes().await.map_err(transport)?.to_vec();
    if audio.is_empty() {
        return Err(CoreError::new(ErrorKind::Unavailable, "the endpoint sent no audio"));
    }
    Ok(crate::voice::Spoken {
        audio,
        format: got.as_str().to_string(),
        mime: got.mime().to_string(),
        sample_rate: rate,
        channels,
        model: served,
        node: None,
        ignored,
        pieces: 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_limits_come_from_a_ymir_bridge_listing_and_nothing_else() {
        let v = serde_json::json!({"object": "list", "data": [
            {"id": "gemma", "weirdnet": {"context": 32768, "max_request_bytes": 33554432,
                "limits": {"max_images": 8, "image_tokens": 256, "image_edge": 896, "max_request_bytes": 1048576}}},
            {"id": "plain", "object": "model"}
        ]});
        let g = parse_model_limits(&v, "gemma");
        assert_eq!(g.context_tokens, Some(32_768));
        assert_eq!((g.media.max_images, g.media.image_tokens, g.media.image_edge), (Some(8), Some(256), Some(896)));
        assert_eq!(g.media.max_request_bytes, Some(1_048_576), "the smaller of the model's and the bridge's");
        assert!(parse_model_limits(&v, "plain").is_unknown(), "a server that says nothing gets nothing invented");
        assert!(parse_model_limits(&v, "missing").is_unknown());
    }

    #[test]
    fn video_capability_and_limits_come_from_the_listing() {
        let v = serde_json::json!({"object": "list", "data": [
            {"id": "qwen-vl", "weirdnet": {"vision": true, "video": true, "context": 32768, "max_request_bytes": 4194304,
                "limits": {"image_tokens": 256, "video_max_seconds": 60, "video_max_bytes": 20971520, "video_frames_per_minute": 120}}},
            {"id": "catalog-shape", "weirdnet": {"inputs": {"vision": true, "video": true}}},
            {"id": "gemma", "weirdnet": {"vision": true, "audio": true, "video": false}},
            {"id": "plain", "object": "model"}
        ]});
        assert!(parse_model_video(&v, "qwen-vl") && parse_model_video(&v, "catalog-shape"));
        assert!(!parse_model_video(&v, "gemma") && !parse_model_video(&v, "plain") && !parse_model_video(&v, "missing"));
        let q = parse_model_limits(&v, "qwen-vl").media;
        assert_eq!((q.video_max_seconds, q.video_max_bytes, q.video_frames_per_minute), (Some(60), Some(20_971_520), Some(120)));
        assert_eq!(q.video_frame_rate(), Some(2.0));
        assert_eq!(q.max_request_bytes, Some(4_194_304));
        let c = parse_model_limits(&v, "catalog-shape").media;
        assert_eq!((c.video_max_seconds, c.video_max_bytes), (None, None), "not reported, not invented");
    }

    #[test]
    fn urls() {
        assert_eq!(normalize_url(" https://api.example.com/v1/ ").unwrap(), "https://api.example.com/v1");
        assert!(normalize_url("ftp://x").is_err());
        assert!(normalize_url("https://key@host/v1").is_err());
        assert!(normalize_url("https://").is_err());
        assert!(normalize_url("https://h/v1?k=1").is_err());
        assert!(is_insecure("http://example.com/v1"));
        assert!(!is_insecure("http://localhost:8080/v1"));
        assert!(!is_insecure("http://127.0.0.1:1/v1"));
        assert!(!is_insecure("https://example.com"));
    }

    #[test]
    fn debug_hides_key() {
        let t = Target { base_url: "https://h/v1".into(), api_key: Some("sk-secret".into()) };
        assert!(!format!("{t:?}").contains("sk-secret"));
    }
}
