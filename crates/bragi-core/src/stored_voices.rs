//! Stored cloned voices: what the clone-voice screen shows and does (Ymir's stored voices, design
//! `docs/design/stored-voices.md` in `WeirdBrains/ymir`, milestone SV5). A stored voice is a short
//! WAV of the user's own voice, its transcript, a name and the user's consent ("this is my own
//! voice"), kept encrypted on the user's Ymir inference nodes, which copy it between them. Bragi
//! records or picks the clip, sends it once, and from then on names the voice instead of sending it.
//!
//! TEMPORARY: a minimal client for Ymir's `/ymir/voices/1` (Ymir `ymir_core::voices_net`, Ymir
//! 0.28.0; speaking with a stored voice over it, `Op::Speak`, since Ymir 0.29.0). Ymir's crate is
//! not published, so the few wire types are mirrored here, kept to what Bragi sends and reads.
//! Speaking with a stored voice moves to infer/2 `Voice::Stored` once Weirdnet has it (asked of the
//! Weirdnet lead as W1); managing voices stays on this protocol.
//!
//! - The protocol admits the owner's linked devices only (the roster); a guest never sees a voice.
//! - Any inference node that holds the store answers; one that holds none (a model node, a node
//!   with `[voices] store = "off"`, an older Ymir) is passed over for the next.
//! - Nothing here writes a clip or a transcript to this device's disk: a recording or a picked file
//!   is read into memory, sent, and dropped. The nodes never send a clip back; a preview is speech
//!   made with the voice.
//! - Consent is the user's own voice only, confirmed against the statement the node serves
//!   ([`StoredVoices::consent_text`], [`StoredVoices::consent_version`]).

use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use weirdnet_agent::remote::infer::v2::SpeakRequest;
use weirdnet_agent::remote::{Channel, Dialer, RemoteError};
use weirdnet_agent::speech::AudioFormat;

use crate::error::{CoreError, ErrorKind, Result};
use crate::voice::Spoken;

/// Ymir's protocol id.
pub const VOICES_PROTOCOL: &str = "/ymir/voices/1";
/// The longest name; Ymir's rule (letters, digits, spaces and `_ . -`).
pub const NAME_MAX: usize = 64;
/// The longest description.
pub const DESCRIPTION_MAX: usize = 200;
/// The largest clip any node takes (infer/2's own reference limit); a node may take less.
pub const MAX_CLIP_BYTES: usize = 30 * 1024 * 1024;
/// What a preview says when the user gives no text.
pub const PREVIEW_TEXT: &str = "Hello, this is how my stored voice sounds.";

/// One stored voice, as the screen lists it. The clip and the transcript never come back.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StoredVoice {
    /// `voice_` and 16 characters.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// False when its consent was withdrawn (disabled): kept, but refused until enabled again.
    pub enabled: bool,
    pub duration_ms: u64,
    pub bytes: u64,
    pub has_ref_text: bool,
    pub use_count: u64,
    #[serde(default)]
    pub last_used_at: Option<i64>,
}

impl StoredVoice {
    /// `Dad · 18.4 s · transcript · used 3 times` (`· disabled` when it is).
    pub fn line(&self) -> String {
        let mut parts = vec![self.name.clone(), format!("{:.1} s", self.duration_ms as f64 / 1000.0)];
        parts.push(if self.has_ref_text { "transcript".into() } else { "no transcript".into() });
        parts.push(match self.use_count {
            0 => "not used yet".into(),
            1 => "used once".into(),
            n => format!("used {n} times"),
        });
        if !self.enabled {
            parts.push("disabled".into());
        }
        parts.join(" · ")
    }
}

/// The screen's whole view: the voices, where they came from, the caps and the consent statement.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StoredVoices {
    /// The node that answered (its device name), empty when none did.
    pub node: String,
    /// `ready`, `unavailable`, `off`, or `none` (no node of the user's holds voices).
    pub store: String,
    /// Why the store is not ready, in the node's words.
    #[serde(default)]
    pub reason: Option<String>,
    pub voices: Vec<StoredVoice>,
    pub max_voices: u64,
    pub max_reference_seconds: u32,
    pub max_reference_bytes: u64,
    pub max_ref_text_chars: u64,
    /// The statement the screen shows next to the consent box, and its version (sent back on add).
    pub consent_text: String,
    pub consent_version: u32,
}

impl StoredVoices {
    pub fn ready(&self) -> bool {
        self.store == "ready"
    }
}

/// A voice to store: the clip (a 16-bit PCM WAV; the shells convert other recordings first), what
/// it says, a name, and the user's confirmation that it is their own voice.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewStoredVoice {
    pub name: String,
    pub description: Option<String>,
    pub ref_text: Option<String>,
    pub audio: Vec<u8>,
    /// The user ticked "this is my own voice" next to the statement of `statement_version`.
    pub own_voice: bool,
    pub statement_version: u32,
}

/// Checks a name as Ymir does: 1 to 64 letters, digits, spaces and `_ . -`, not shaped like an id.
pub fn check_name(name: &str) -> Result<String> {
    let n = name.trim();
    if n.is_empty() {
        return Err(bad("give the voice a name"));
    }
    if n.chars().count() > NAME_MAX {
        return Err(bad(format!("a voice's name is at most {NAME_MAX} characters")));
    }
    if !n.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '.' | '-')) {
        return Err(bad("a voice's name has letters, digits, spaces and _ . - only"));
    }
    if n.starts_with("voice_") {
        return Err(bad("a voice's name can't start with `voice_` (that is how ids look)"));
    }
    Ok(n.to_string())
}

/// What a clip is, from its WAV header: `(sample rate, channels, bits, duration ms)`. Only PCM WAV
/// is sent; the shells convert anything else first.
pub fn probe_wav(b: &[u8]) -> Result<(u32, u16, u16, u64)> {
    let not = || bad("the clip must be a WAV (16-bit PCM): record again, or convert the file first");
    if b.len() < 44 || &b[..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err(not());
    }
    let (mut i, mut fmt, mut data) = (12usize, None, None);
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let len = u32::from_le_bytes([b[i + 4], b[i + 5], b[i + 6], b[i + 7]]) as usize;
        let body = i + 8;
        if id == b"fmt " && body + 16 <= b.len() {
            let u16at = |o: usize| u16::from_le_bytes([b[body + o], b[body + o + 1]]);
            let rate = u32::from_le_bytes([b[body + 4], b[body + 5], b[body + 6], b[body + 7]]);
            fmt = Some((u16at(0), u16at(2), rate, u16at(14)));
        } else if id == b"data" {
            data = Some(len.min(b.len().saturating_sub(body)));
            break;
        }
        i = body + len + (len & 1);
    }
    let ((format, channels, rate, bits), data) = (fmt.ok_or_else(not)?, data.ok_or_else(not)?);
    if format != 1 || bits != 16 || channels == 0 || rate == 0 {
        return Err(bad("the clip must be 16-bit PCM WAV: convert it first"));
    }
    let ms = data as u64 * 1000 / (u64::from(rate) * u64::from(channels) * 2);
    Ok((rate, channels, bits, ms))
}

fn bad(msg: impl Into<String>) -> CoreError {
    CoreError::new(ErrorKind::BadRequest, msg)
}

/// A node's answer `code: message` as the shells show it: the message, with the kind its code means.
fn node_error(m: &str) -> CoreError {
    let (code, msg) = m.split_once(": ").unwrap_or(("", m));
    let kind = match code {
        "voice-not-found" => ErrorKind::NotFound,
        "voice-store-unavailable" | "voice-not-synced" => ErrorKind::Unavailable,
        "voice-consent-withdrawn" | "guest-voice" | "refused" => ErrorKind::Refused,
        c if c.starts_with("voice-") || c.starts_with("model-") => ErrorKind::BadRequest,
        _ if m.starts_with("refused") => ErrorKind::Refused,
        _ => ErrorKind::Other,
    };
    CoreError::new(kind, if kind == ErrorKind::Other { m.to_string() } else { msg.to_string() })
}

/// Whether a node's failure is worth trying the next node for (it holds no voices, has not
/// received this one yet, is older, or is unreachable).
fn try_next(e: &CoreError) -> bool {
    matches!(e.kind, ErrorKind::Unavailable | ErrorKind::Other | ErrorKind::Busy)
}

/// Ymir's wire types (`ymir_core::voices`, `ymir_core::voices_net`), as Bragi sends and reads them.
pub(crate) mod wire {
    use serde::{Deserialize, Serialize};
    use weirdnet_agent::remote::infer::v2::SpeakRequest;
    use weirdnet_agent::speech::AudioFormat;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum VoiceCall {
        List,
        Get { voice: String },
        Edit { voice: String, edit: Edit },
        Disable { voice: String },
        Enable { voice: String, consent: ConsentInput },
        Remove { voice: String },
    }

    #[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
    pub struct Edit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ref_text: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct ConsentInput {
        pub confirmed: bool,
        pub basis: String,
        pub statement_version: u32,
    }

    impl ConsentInput {
        pub fn own_voice(version: u32) -> Self {
            Self { confirmed: true, basis: "self".into(), statement_version: version }
        }
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct VoiceAddJob {
        pub name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ref_text: Option<String>,
        pub consent: ConsentInput,
        pub bytes: u64,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct StoredRef {
        pub reference: String,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub enum Op {
        Call(VoiceCall),
        Add {
            job: VoiceAddJob,
            #[serde(with = "super::bytes")]
            audio: Vec<u8>,
        },
        Speak {
            request: Box<SpeakRequest>,
            stored: StoredRef,
        },
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cert: Option<Vec<u8>>,
        pub op: Op,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub enum Reply {
        Done(Box<VoiceReply>),
        Failed(String),
        Spoken {
            reply: Box<SpeechReply>,
            #[serde(with = "super::bytes")]
            audio: Vec<u8>,
        },
    }

    #[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
    pub struct VoiceReply {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub list: Option<VoiceList>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub voice: Option<VoiceView>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub removed: Option<Removed>,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Removed {
        pub id: String,
        pub name: String,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct VoiceList {
        pub voices: Vec<VoiceView>,
        pub limits: Limits,
        pub consent_statement: ConsentStatement,
        pub store: StoreStatus,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Limits {
        pub max_voices: u64,
        pub max_total_bytes: u64,
        pub max_reference_seconds: u32,
        pub max_reference_bytes: u64,
        pub max_ref_text_chars: u64,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct ConsentStatement {
        pub version: u32,
        pub text: String,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct StoreStatus {
        pub state: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
        pub voices: u64,
        pub total_bytes: u64,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct AudioInfo {
        pub format: String,
        pub duration_ms: u64,
        pub bytes: u64,
        pub sample_rate: u32,
        pub channels: u16,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct CreatedBy {
        pub device: String,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Consent {
        pub confirmed: bool,
        pub basis: String,
        pub statement_version: u32,
        pub at: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub withdrawn_at: Option<i64>,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct VoiceView {
        pub id: String,
        pub name: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        pub description: String,
        pub clone: bool,
        pub stored: bool,
        /// `ready` or `disabled`.
        pub state: String,
        pub created_at: i64,
        pub updated_at: i64,
        pub created_by: CreatedBy,
        pub audio: AudioInfo,
        pub has_ref_text: bool,
        pub consent: Consent,
        pub use_count: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_used_at: Option<i64>,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct UsedVoice {
        pub id: String,
        pub name: String,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct SpeechReply {
        pub bytes: u64,
        pub format: AudioFormat,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sample_rate: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub channels: Option<u16>,
        pub model: String,
        pub node: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub served_by: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub ignored: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub voice: Option<UsedVoice>,
    }

    impl VoiceView {
        pub fn view(&self) -> super::StoredVoice {
            super::StoredVoice {
                id: self.id.clone(),
                name: self.name.clone(),
                description: self.description.clone(),
                enabled: self.state == "ready",
                duration_ms: self.audio.duration_ms,
                bytes: self.audio.bytes,
                has_ref_text: self.has_ref_text,
                use_count: self.use_count,
                last_used_at: self.last_used_at,
            }
        }
    }
}

/// A byte string on the wire (CBOR major type 2), as Ymir sends clips and audio.
mod bytes {
    use serde::de::{Deserializer, SeqAccess, Visitor};
    use serde::ser::Serializer;

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(v)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Vec<u8>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("bytes")
            }
            fn visit_bytes<E>(self, v: &[u8]) -> Result<Vec<u8>, E> {
                Ok(v.to_vec())
            }
            fn visit_byte_buf<E>(self, v: Vec<u8>) -> Result<Vec<u8>, E> {
                Ok(v)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Vec<u8>, A::Error> {
                let mut out = Vec::new();
                while let Some(b) = a.next_element::<u8>()? {
                    out.push(b);
                }
                Ok(out)
            }
        }
        d.deserialize_byte_buf(V)
    }
}

/// The user's other devices to ask, `(peer id, device name)`, in order, and how.
pub struct Nodes<'a> {
    pub dialer: &'a dyn Dialer,
    pub cert: Option<Vec<u8>>,
    pub nodes: Vec<(String, String)>,
    /// The node that answered last, asked first next time.
    pub last: Option<&'a Mutex<Option<String>>>,
}

impl Nodes<'_> {
    fn order(&self) -> Vec<(String, String)> {
        let first = self.last.and_then(|m| m.lock().unwrap_or_else(|e| e.into_inner()).clone());
        let mut v = self.nodes.clone();
        if let Some(p) = first
            && let Some(i) = v.iter().position(|(peer, _)| *peer == p)
        {
            let n = v.remove(i);
            v.insert(0, n);
        }
        v
    }

    fn remember(&self, peer: &str) {
        if let Some(m) = self.last {
            *m.lock().unwrap_or_else(|e| e.into_inner()) = Some(peer.to_string());
        }
    }

    /// One request to one node: its reply, or why it failed (in words for node `label`).
    async fn one(&self, peer: &str, label: &str, op: wire::Op) -> Result<wire::Reply> {
        let unsupported = |e: RemoteError| match e {
            RemoteError::Unsupported { .. } | RemoteError::Protocol { .. } | RemoteError::Closed => {
                CoreError::new(ErrorKind::Unavailable, format!("{label} runs no Ymir with stored voices ({VOICES_PROTOCOL}, Ymir 0.28.0 or later)"))
            }
            RemoteError::Refused { message } => CoreError::new(ErrorKind::Refused, format!("{label} refused this device: {message}")),
            e => CoreError::new(ErrorKind::Other, format!("{label}: {e}")),
        };
        let mut ch: Channel = self.dialer.open(peer, VOICES_PROTOCOL).await.map_err(unsupported)?;
        ch.send_cbor(&wire::Request { cert: self.cert.clone(), op }).await.map_err(unsupported)?;
        match ch.recv_cbor::<wire::Reply>().await {
            Ok(Some(wire::Reply::Failed(m))) => Err(node_error(&m)),
            Ok(Some(r)) => Ok(r),
            Ok(None) => Err(unsupported(RemoteError::Closed)),
            Err(e) => Err(unsupported(e)),
        }
    }

    /// `op` on the first node that can answer: its device name and its reply. A final answer (the
    /// voice is unknown, the name is taken, ...) stops there.
    pub(crate) async fn ask(&self, op: wire::Op) -> Result<(String, wire::Reply)> {
        let mut last = CoreError::new(ErrorKind::Unavailable, "none of your other devices is a Ymir inference node that holds stored voices");
        for (peer, label) in self.order() {
            match self.one(&peer, &label, op.clone()).await {
                Ok(r) => {
                    self.remember(&peer);
                    return Ok((label, r));
                }
                Err(e) if try_next(&e) => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    async fn call(&self, call: wire::VoiceCall) -> Result<(String, wire::VoiceReply)> {
        match self.ask(wire::Op::Call(call)).await? {
            (label, wire::Reply::Done(r)) => Ok((label, *r)),
            (label, _) => Err(CoreError::new(ErrorKind::Other, format!("{label} answered something else"))),
        }
    }

    async fn voice(&self, call: wire::VoiceCall) -> Result<StoredVoice> {
        let (label, r) = self.call(call).await?;
        r.voice.map(|v| v.view()).ok_or_else(|| CoreError::new(ErrorKind::Other, format!("{label} sent no voice")))
    }

    /// The voices, from the first node that holds them (`store: "none"` when no node does).
    pub async fn list(&self) -> Result<StoredVoices> {
        match self.call(wire::VoiceCall::List).await {
            Ok((node, r)) => {
                let l = r.list.ok_or_else(|| CoreError::new(ErrorKind::Other, format!("{node} sent no list")))?;
                Ok(StoredVoices {
                    node,
                    store: l.store.state,
                    reason: l.store.reason,
                    voices: l.voices.iter().map(wire::VoiceView::view).collect(),
                    max_voices: l.limits.max_voices,
                    max_reference_seconds: l.limits.max_reference_seconds,
                    max_reference_bytes: l.limits.max_reference_bytes,
                    max_ref_text_chars: l.limits.max_ref_text_chars,
                    consent_text: l.consent_statement.text,
                    consent_version: l.consent_statement.version,
                })
            }
            Err(e) if e.kind == ErrorKind::Unavailable => Ok(StoredVoices { store: "none".into(), reason: Some(e.message), ..Default::default() }),
            Err(e) => Err(e),
        }
    }

    /// Stores `new` (checked here first: a name, consent, a PCM WAV within the cap).
    pub async fn add(&self, new: NewStoredVoice) -> Result<StoredVoice> {
        let name = check_name(&new.name)?;
        if !new.own_voice {
            return Err(bad("confirm this is your own voice: only your own voice can be stored"));
        }
        if new.audio.len() > MAX_CLIP_BYTES {
            return Err(bad(format!("the clip is over {} MiB", MAX_CLIP_BYTES >> 20)));
        }
        probe_wav(&new.audio)?;
        let description = new.description.map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
        if description.as_ref().is_some_and(|d| d.chars().count() > DESCRIPTION_MAX) {
            return Err(bad(format!("a description is at most {DESCRIPTION_MAX} characters")));
        }
        let job = wire::VoiceAddJob {
            name,
            description,
            ref_text: new.ref_text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()),
            consent: wire::ConsentInput::own_voice(new.statement_version),
            bytes: new.audio.len() as u64,
        };
        let (label, r) = self.ask(wire::Op::Add { job, audio: new.audio }).await?;
        match r {
            wire::Reply::Done(r) => r.voice.map(|v| v.view()).ok_or_else(|| CoreError::new(ErrorKind::Other, format!("{label} sent no voice"))),
            _ => Err(CoreError::new(ErrorKind::Other, format!("{label} sent no voice"))),
        }
    }

    pub async fn rename(&self, voice: &str, name: &str) -> Result<StoredVoice> {
        let name = check_name(name)?;
        self.voice(wire::VoiceCall::Edit { voice: voice.into(), edit: wire::Edit { name: Some(name), ..Default::default() } }).await
    }

    /// Replaces the description and/or the transcript (`Some("")` clears neither: Ymir keeps what it has).
    pub async fn edit(&self, voice: &str, description: Option<String>, ref_text: Option<String>) -> Result<StoredVoice> {
        let edit = wire::Edit { name: None, description, ref_text };
        self.voice(wire::VoiceCall::Edit { voice: voice.into(), edit }).await
    }

    /// Withdraws consent: the voice stays but is refused until enabled again.
    pub async fn disable(&self, voice: &str) -> Result<StoredVoice> {
        self.voice(wire::VoiceCall::Disable { voice: voice.into() }).await
    }

    /// Confirms again that it is the user's own voice, against the statement of `version`.
    pub async fn enable(&self, voice: &str, own_voice: bool, version: u32) -> Result<StoredVoice> {
        if !own_voice {
            return Err(bad("confirm this is your own voice to use it again"));
        }
        self.voice(wire::VoiceCall::Enable { voice: voice.into(), consent: wire::ConsentInput::own_voice(version) }).await
    }

    /// Deletes for good, on every node (`confirmed`: the user said yes to that).
    pub async fn delete(&self, voice: &str, confirmed: bool) -> Result<String> {
        if !confirmed {
            return Err(bad("deleting a stored voice is permanent: confirm it first"));
        }
        let (label, r) = self.call(wire::VoiceCall::Remove { voice: voice.into() }).await?;
        r.removed.map(|r| r.name).ok_or_else(|| CoreError::new(ErrorKind::Other, format!("{label} did not say it deleted it")))
    }

    /// Speech made with the stored voice (a preview), as a WAV the shells play. `model`: a speaker
    /// that clones (`None`: the node's pick).
    pub async fn preview(&self, voice: &str, text: Option<&str>, model: Option<&str>) -> Result<Spoken> {
        let text = text.map(str::trim).filter(|t| !t.is_empty()).unwrap_or(PREVIEW_TEXT);
        let mut request = SpeakRequest::text(text).with_format(AudioFormat::Wav);
        if let Some(m) = model.filter(|m| !m.is_empty()) {
            request = request.with_model(m);
        }
        let op = wire::Op::Speak { request: Box::new(request), stored: wire::StoredRef { reference: voice.into() } };
        match self.ask(op).await? {
            (_, wire::Reply::Spoken { reply, audio }) => Ok(Spoken {
                mime: reply.format.mime().to_string(),
                format: reply.format.as_str().to_string(),
                audio,
                sample_rate: reply.sample_rate,
                channels: reply.channels,
                model: reply.model,
                node: Some(reply.served_by.unwrap_or(reply.node)),
                ignored: reply.ignored,
                pieces: 1,
            }),
            (label, _) => Err(CoreError::new(
                ErrorKind::Unavailable,
                format!("{label} runs a Ymir older than 0.29.0, which cannot speak with a stored voice for this device (update Ymir there)"),
            )),
        }
    }
}

/// The demo nodes' and tests' stand-in for Ymir's side: voices in memory (the clip kept only to
/// check it), the same rules for names and consent, and a tone for speech.
#[derive(Default)]
pub struct StandIn {
    voices: Vec<(wire::VoiceView, usize)>,
    next: u64,
}

pub(crate) const STAND_IN_STATEMENT: &str = "I confirm this is my own voice, and I will not use a clone of it to deceive anyone.";

impl StandIn {
    fn find(&mut self, r: &str) -> std::result::Result<usize, String> {
        let r = r.trim().to_lowercase();
        self.voices.iter().position(|(v, _)| v.id == r || v.name.to_lowercase() == r).ok_or_else(|| "voice-not-found: no such voice".to_string())
    }

    fn handle(&mut self, op: wire::Op) -> wire::Reply {
        use wire::{Reply, VoiceCall, VoiceReply};
        let done = |r: VoiceReply| Reply::Done(Box::new(r));
        let one = |v: &wire::VoiceView| done(VoiceReply { voice: Some(v.clone()), ..Default::default() });
        let r = (|| -> std::result::Result<Reply, String> {
            Ok(match op {
                wire::Op::Call(VoiceCall::List) => done(VoiceReply {
                    list: Some(wire::VoiceList {
                        voices: self.voices.iter().map(|(v, _)| v.clone()).collect(),
                        limits: wire::Limits {
                            max_voices: 32,
                            max_total_bytes: 256 << 20,
                            max_reference_seconds: 30,
                            max_reference_bytes: 30 << 20,
                            max_ref_text_chars: 2000,
                        },
                        consent_statement: wire::ConsentStatement { version: 1, text: STAND_IN_STATEMENT.into() },
                        store: wire::StoreStatus {
                            state: "ready".into(),
                            reason: None,
                            voices: self.voices.len() as u64,
                            total_bytes: self.voices.iter().map(|(v, _)| v.audio.bytes).sum(),
                        },
                    }),
                    ..Default::default()
                }),
                wire::Op::Call(VoiceCall::Get { voice }) => {
                    let i = self.find(&voice)?;
                    one(&self.voices[i].0)
                }
                wire::Op::Call(VoiceCall::Edit { voice, edit }) => {
                    let i = self.find(&voice)?;
                    if let Some(n) = edit.name {
                        let n = check_name(&n).map_err(|e| format!("voice-bad-name: {}", e.message))?;
                        if self.voices.iter().enumerate().any(|(j, (v, _))| j != i && v.name.eq_ignore_ascii_case(&n)) {
                            return Err(format!("voice-name-taken: a voice named `{n}` exists"));
                        }
                        self.voices[i].0.name = n;
                    }
                    if let Some(d) = edit.description {
                        self.voices[i].0.description = d;
                    }
                    if let Some(t) = edit.ref_text {
                        self.voices[i].0.has_ref_text = !t.trim().is_empty();
                    }
                    one(&self.voices[i].0)
                }
                wire::Op::Call(VoiceCall::Disable { voice }) => {
                    let i = self.find(&voice)?;
                    self.voices[i].0.state = "disabled".into();
                    self.voices[i].0.consent.withdrawn_at = Some(1);
                    one(&self.voices[i].0)
                }
                wire::Op::Call(VoiceCall::Enable { voice, consent }) => {
                    let i = self.find(&voice)?;
                    if !consent.confirmed || consent.basis != "self" || consent.statement_version != 1 {
                        return Err("voice-needs-consent: confirm it is your own voice".into());
                    }
                    self.voices[i].0.state = "ready".into();
                    self.voices[i].0.consent.withdrawn_at = None;
                    one(&self.voices[i].0)
                }
                wire::Op::Call(VoiceCall::Remove { voice }) => {
                    let i = self.find(&voice)?;
                    let (v, _) = self.voices.remove(i);
                    done(VoiceReply { removed: Some(wire::Removed { id: v.id, name: v.name }), ..Default::default() })
                }
                wire::Op::Add { job, audio } => {
                    if !job.consent.confirmed || job.consent.basis != "self" || job.consent.statement_version != 1 {
                        return Err("voice-needs-consent: confirm it is your own voice".into());
                    }
                    if job.bytes != audio.len() as u64 {
                        return Err("voice-bad-audio: the clip is not the length the request says".into());
                    }
                    let name = check_name(&job.name).map_err(|e| format!("voice-bad-name: {}", e.message))?;
                    if self.voices.iter().any(|(v, _)| v.name.eq_ignore_ascii_case(&name)) {
                        return Err(format!("voice-name-taken: a voice named `{name}` exists"));
                    }
                    let (rate, channels, _, ms) = probe_wav(&audio).map_err(|e| format!("voice-bad-audio: {}", e.message))?;
                    if ms > 30_000 {
                        return Err("voice-too-long: a clip is at most 30 s".into());
                    }
                    self.next += 1;
                    let v = wire::VoiceView {
                        id: format!("voice_demo{:012}", self.next),
                        name,
                        description: job.description.unwrap_or_default(),
                        clone: true,
                        stored: true,
                        state: "ready".into(),
                        created_at: 1,
                        updated_at: 1,
                        created_by: wire::CreatedBy { device: "demo".into() },
                        audio: wire::AudioInfo { format: "wav".into(), duration_ms: ms, bytes: audio.len() as u64, sample_rate: rate, channels },
                        has_ref_text: job.ref_text.is_some_and(|t| !t.trim().is_empty()),
                        consent: wire::Consent { confirmed: true, basis: "self".into(), statement_version: 1, at: 1, withdrawn_at: None },
                        use_count: 0,
                        last_used_at: None,
                    };
                    self.voices.push((v.clone(), audio.len()));
                    one(&v)
                }
                wire::Op::Speak { request, stored } => {
                    let i = self.find(&stored.reference)?;
                    if self.voices[i].0.state != "ready" {
                        return Err(format!(
                            "voice-consent-withdrawn: the voice `{}` is disabled; confirm it is your own voice again",
                            self.voices[i].0.name
                        ));
                    }
                    if request.voice.is_some() {
                        return Err("voice-conflict: a stored voice or a voice of its own, not both".into());
                    }
                    self.voices[i].0.use_count += 1;
                    let audio = crate::demo::tone_wav(400, 523);
                    let reply = wire::SpeechReply {
                        bytes: audio.len() as u64,
                        format: AudioFormat::Wav,
                        sample_rate: Some(8000),
                        channels: Some(1),
                        model: crate::demo::CLONE_MODEL.into(),
                        node: "demo".into(),
                        served_by: None,
                        ignored: Vec::new(),
                        voice: Some(wire::UsedVoice { id: self.voices[i].0.id.clone(), name: self.voices[i].0.name.clone() }),
                    };
                    Reply::Spoken { reply: Box::new(reply), audio }
                }
            })
        })();
        r.unwrap_or_else(Reply::Failed)
    }
}

/// Refuses one `/ymir/voices/1` stream as Ymir does for a caller the roster does not admit.
pub(crate) async fn refuse(mut ch: Channel, why: String) {
    let _ = ch.recv_cbor::<wire::Request>().await;
    let _ = ch.send_cbor(&wire::Reply::Failed(format!("refused: only the owner's linked devices may use the stored voices ({why})"))).await;
}

/// Answers one `/ymir/voices/1` stream from `state` (the caller was admitted by the roster).
pub(crate) async fn serve_stand_in(mut ch: Channel, state: &Mutex<StandIn>) {
    let Ok(Some(req)) = ch.recv_cbor::<wire::Request>().await else { return };
    let reply = state.lock().unwrap_or_else(|e| e.into_inner()).handle(req.op);
    let _ = ch.send_cbor(&reply).await;
}

/// The way to the user's other devices, and those devices (peer id, label).
type Reach = (std::sync::Arc<crate::core::Net>, Vec<(String, String)>);

impl crate::core::Core {
    /// The user's other devices, in roster order, and the way to them, for `/ymir/voices/1`.
    fn stored_voice_nodes(&self) -> Result<Reach> {
        let net = self.net()?;
        let me = net.node.peer_id().to_string();
        let nodes = net.identity.roster().active().filter(|c| c.peer_id != me).map(|c| (c.peer_id.clone(), c.label.clone())).collect();
        Ok((net, nodes))
    }

    async fn with_stored_voices<T>(&self, f: impl AsyncFnOnce(&Nodes<'_>) -> Result<T>) -> Result<T> {
        let (net, nodes) = self.stored_voice_nodes()?;
        let cert = Some(weirdnet_agent::pool::encode_cert(&net.identity.our_cert()));
        let n = Nodes { dialer: &*net.dialer, cert, nodes, last: Some(&self.inner.stored_voices_node) };
        f(&n).await
    }

    /// The clone-voice screen's view: the stored voices on the user's inference nodes, the caps and
    /// the consent statement (`store: "none"` with the reason when no node holds voices).
    pub async fn stored_voices(&self) -> Result<StoredVoices> {
        self.with_stored_voices(async |n| n.list().await).await
    }

    /// Stores a voice of the user's own: the clip goes to one inference node, which copies it to the others.
    pub async fn add_stored_voice(&self, new: NewStoredVoice) -> Result<StoredVoice> {
        self.with_stored_voices(async move |n| n.add(new).await).await
    }

    pub async fn rename_stored_voice(&self, voice: &str, name: &str) -> Result<StoredVoice> {
        self.with_stored_voices(async |n| n.rename(voice, name).await).await
    }

    /// Changes the description and/or the transcript (the clip cannot change).
    pub async fn edit_stored_voice(&self, voice: &str, description: Option<String>, ref_text: Option<String>) -> Result<StoredVoice> {
        self.with_stored_voices(async move |n| n.edit(voice, description, ref_text).await).await
    }

    /// Withdraws consent: kept, refused until enabled.
    pub async fn disable_stored_voice(&self, voice: &str) -> Result<StoredVoice> {
        self.with_stored_voices(async |n| n.disable(voice).await).await
    }

    pub async fn enable_stored_voice(&self, voice: &str, own_voice: bool, statement_version: u32) -> Result<StoredVoice> {
        self.with_stored_voices(async |n| n.enable(voice, own_voice, statement_version).await).await
    }

    /// Deletes for good (`confirmed`: the user said yes); returns its name.
    pub async fn delete_stored_voice(&self, voice: &str, confirmed: bool) -> Result<String> {
        self.with_stored_voices(async |n| n.delete(voice, confirmed).await).await
    }

    /// Speech in the stored voice, to hear how it sounds (a WAV the shells play).
    pub async fn preview_stored_voice(&self, voice: &str, text: Option<&str>, model: Option<&str>) -> Result<Spoken> {
        self.with_stored_voices(async |n| n.preview(voice, text, model).await).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use weirdnet_agent::remote::MemoryDialer;

    use super::*;

    fn wav(ms: u32) -> Vec<u8> {
        crate::demo::tone_wav(ms, 440)
    }

    #[test]
    fn names_follow_ymirs_rule() {
        assert_eq!(check_name("  Dad ").unwrap(), "Dad");
        assert_eq!(check_name("Reading-voice_2.0").unwrap(), "Reading-voice_2.0");
        for n in ["", "   ", "voice_abc", "a/b", "emoji 🎤"] {
            assert_eq!(check_name(n).unwrap_err().kind, ErrorKind::BadRequest, "{n}");
        }
        assert!(check_name(&"x".repeat(NAME_MAX + 1)).is_err());
    }

    #[test]
    fn only_16_bit_pcm_wav_is_sent() {
        let (rate, ch, bits, ms) = probe_wav(&wav(1500)).unwrap();
        assert_eq!((rate, ch, bits, ms), (8000, 1, 16, 1500));
        assert!(probe_wav(b"ID3 not a wav at all, an mp3 maybe, long enough to have a header").is_err());
        let mut eight = wav(500);
        eight[34] = 8;
        assert!(probe_wav(&eight).unwrap_err().message.contains("16-bit"));
    }

    #[test]
    fn a_nodes_code_becomes_a_kind_and_its_words() {
        let e = node_error("voice-not-found: no such voice");
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::NotFound, "no such voice"));
        assert_eq!(node_error("voice-consent-withdrawn: the voice `Dad` is disabled").kind, ErrorKind::Refused);
        assert_eq!(node_error("voice-name-taken: a voice named `Dad` exists").kind, ErrorKind::BadRequest);
        assert_eq!(node_error("voice-store-unavailable: this node holds no stored voices").kind, ErrorKind::Unavailable);
        assert_eq!(node_error("refused: only the owner's linked devices may use the stored voices (x)").kind, ErrorKind::Refused);
        assert_eq!(node_error("something odd").kind, ErrorKind::Other);
    }

    #[test]
    fn the_wire_shapes_are_ymirs() {
        // Externally tagged ops and replies, `kind`-tagged calls, consent `self`: the same serde model Ymir's
        // `voices_net` uses (shown as JSON; the protocol carries it as CBOR).
        let req = wire::Request { cert: None, op: wire::Op::Call(wire::VoiceCall::List) };
        assert_eq!(serde_json::to_value(&req).unwrap(), serde_json::json!({"op": {"Call": {"kind": "list"}}}));
        let en = wire::Op::Call(wire::VoiceCall::Enable { voice: "Dad".into(), consent: wire::ConsentInput::own_voice(1) });
        assert_eq!(
            serde_json::to_value(&en).unwrap(),
            serde_json::json!({"Call": {"kind": "enable", "voice": "Dad", "consent": {"confirmed": true, "basis": "self", "statement_version": 1}}})
        );
        let sp = wire::Op::Speak { request: Box::new(SpeakRequest::text("hi")), stored: wire::StoredRef { reference: "Dad".into() } };
        let v = serde_json::to_value(&sp).unwrap();
        assert_eq!(v["Speak"]["stored"], serde_json::json!({"reference": "Dad"}));
        assert!(v["Speak"]["request"].get("voice").is_none(), "no voice of its own, no clip");
        let failed: wire::Reply = serde_json::from_value(serde_json::json!({"Failed": "voice-not-found: no such voice"})).unwrap();
        assert_eq!(failed, wire::Reply::Failed("voice-not-found: no such voice".into()));
    }

    fn stand_in(d: &MemoryDialer, peer: &str) -> Arc<Mutex<StandIn>> {
        let state: Arc<Mutex<StandIn>> = Arc::default();
        let s = state.clone();
        d.route(peer, move |ch, _| {
            let s = s.clone();
            tokio::spawn(async move { serve_stand_in(ch, &s).await });
        });
        state
    }

    #[tokio::test]
    async fn a_node_without_voices_is_passed_over_and_the_one_that_answers_is_asked_first() {
        let d = MemoryDialer::new();
        d.route_only("model-node", &["/weirdnet/models/1"], |_, _| {});
        stand_in(&d, "inf");
        let last = Mutex::new(None);
        let n =
            Nodes { dialer: &d, cert: None, nodes: vec![("model-node".into(), "m1".into()), ("inf".into(), "alien-blue".into())], last: Some(&last) };
        let l = n.list().await.unwrap();
        assert_eq!((l.node.as_str(), l.store.as_str(), l.consent_version), ("alien-blue", "ready", 1));
        assert!(l.consent_text.contains("my own voice"));
        assert_eq!(last.lock().unwrap().as_deref(), Some("inf"));
        assert_eq!(n.order()[0].0, "inf");
        // No node with voices at all: the screen says so, it is not an error.
        let none = Nodes { dialer: &d, cert: None, nodes: vec![("model-node".into(), "m1".into())], last: None };
        let l = none.list().await.unwrap();
        assert_eq!(l.store, "none");
        assert!(l.reason.unwrap().contains("m1 runs no Ymir with stored voices"));
    }

    #[tokio::test]
    async fn add_list_rename_disable_enable_preview_and_delete() {
        let d = MemoryDialer::new();
        stand_in(&d, "inf");
        let n = Nodes { dialer: &d, cert: None, nodes: vec![("inf".into(), "alien-blue".into())], last: None };
        let new = || NewStoredVoice {
            name: "Dad".into(),
            description: Some("living room".into()),
            ref_text: Some("The quick brown fox.".into()),
            audio: wav(2000),
            own_voice: true,
            statement_version: 1,
        };
        // Checked here first: consent, a WAV, a name.
        assert!(n.add(NewStoredVoice { own_voice: false, ..new() }).await.unwrap_err().message.contains("own voice"));
        assert!(n.add(NewStoredVoice { audio: b"not audio".to_vec(), ..new() }).await.unwrap_err().message.contains("WAV"));
        assert!(n.add(NewStoredVoice { name: "voice_x".into(), ..new() }).await.is_err());
        let v = n.add(new()).await.unwrap();
        assert_eq!((v.name.as_str(), v.enabled, v.has_ref_text, v.duration_ms), ("Dad", true, true, 2000));
        // The node's own rules come back in its words.
        let e = n.add(new()).await.unwrap_err();
        assert!(e.kind == ErrorKind::BadRequest && e.message.contains("exists"), "{e:?}");
        let e = n.add(NewStoredVoice { statement_version: 9, ..new() }).await.unwrap_err();
        assert!(e.message.contains("own voice"), "{e:?}");
        assert_eq!(n.list().await.unwrap().voices.len(), 1);
        let v = n.rename(&v.id, "Papa").await.unwrap();
        assert_eq!(v.name, "Papa");
        assert!(v.line().starts_with("Papa · 2.0 s · transcript · not used yet"), "{}", v.line());
        let s = n.preview("papa", None, None).await.unwrap();
        assert_eq!((s.format.as_str(), s.mime.as_str(), s.model.as_str()), ("wav", "audio/wav", crate::demo::CLONE_MODEL));
        assert_eq!(&s.audio[..4], b"RIFF");
        let v = n.disable("Papa").await.unwrap();
        assert!(!v.enabled && v.line().ends_with("disabled"));
        let e = n.preview("Papa", Some("hi"), None).await.unwrap_err();
        assert!(e.kind == ErrorKind::Refused && e.message.contains("disabled"), "{e:?}");
        assert!(n.enable("Papa", false, 1).await.is_err());
        assert!(n.enable("Papa", true, 1).await.unwrap().enabled);
        assert_eq!(n.list().await.unwrap().voices[0].use_count, 1);
        assert!(n.delete("Papa", false).await.unwrap_err().message.contains("permanent"));
        assert_eq!(n.delete("Papa", true).await.unwrap(), "Papa");
        assert_eq!(n.delete("Papa", true).await.unwrap_err().kind, ErrorKind::NotFound);
        assert!(n.list().await.unwrap().voices.is_empty());
    }

    #[tokio::test]
    async fn a_device_the_roster_refuses_is_told_so() {
        let d = MemoryDialer::new();
        d.route("inf", |ch, _| {
            tokio::spawn(refuse(ch, "not-a-linked-device".into()));
        });
        let n = Nodes { dialer: &d, cert: None, nodes: vec![("inf".into(), "alien-blue".into())], last: None };
        let e = n.list().await.unwrap_err();
        assert!(e.kind == ErrorKind::Refused && e.message.contains("linked devices"), "{e:?}");
    }
}
