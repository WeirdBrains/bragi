//! Stored cloned voices for the Flutter app's clone-voice screen: list the voices your inference
//! nodes hold, add one (a recorded or picked WAV, its transcript, a name and the node's consent
//! statement, for your own voice only), rename, edit, disable and enable, delete and preview.
//! The work is bragi-core's ([`bragi_core::stored_voices`]); the voices live on the nodes, never
//! here.

use bragi_core::Core;
use bragi_core::stored_voices::{NewStoredVoice, StoredVoice, StoredVoices, probe_wav};
use flutter_rust_bridge::frb;

use super::bragi::{core, err};
use super::voice::{SpeechOut, speech};

/// One stored voice, as the list shows it.
#[derive(Debug, Clone, Default)]
pub struct StoredVoiceView {
    pub id: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub duration_ms: u64,
    pub bytes: u64,
    pub has_ref_text: bool,
    pub use_count: u64,
    /// Unix seconds.
    pub last_used_at: Option<i64>,
    /// `Name  12.3 s  transcript  used 2 times` (and `disabled`), as `ymirctl voice list` prints it.
    pub line: String,
}

/// The voices on the node that answered, its limits and the consent statement to show before adding.
#[derive(Debug, Clone, Default)]
pub struct StoredVoicesView {
    /// The node's label (empty: none answered).
    pub node: String,
    /// `ready`, `locked`, `needs-key`, `none` (no inference node holds voices) …
    pub store: String,
    pub reason: Option<String>,
    /// Whether voices can be added and used now.
    pub ready: bool,
    pub voices: Vec<StoredVoiceView>,
    pub max_voices: u64,
    pub max_reference_seconds: u32,
    pub max_reference_bytes: u64,
    pub max_ref_text_chars: u64,
    pub consent_text: String,
    pub consent_version: u32,
}

/// A voice to add: a WAV (16-bit PCM), what is said in it, a name, and the consent the user gave.
#[derive(Debug, Clone, Default)]
pub struct NewStoredVoiceForm {
    pub name: String,
    pub description: Option<String>,
    pub ref_text: Option<String>,
    pub audio: Vec<u8>,
    /// The user ticked "this is my own voice" (the only consent a stored voice accepts).
    pub own_voice: bool,
    /// The version of the consent statement shown ([`StoredVoicesView::consent_version`]).
    pub statement_version: u32,
}

/// What a clip is, read here before anything is sent.
#[derive(Debug, Clone, Default)]
pub struct VoiceClipView {
    pub ok: bool,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub channels: u16,
    /// Why it can't be used (not a 16-bit PCM WAV, too long or too large for the node).
    pub error: Option<String>,
}

pub(crate) fn voice_view(v: StoredVoice) -> StoredVoiceView {
    StoredVoiceView {
        line: v.line(),
        id: v.id,
        name: v.name,
        description: v.description,
        enabled: v.enabled,
        duration_ms: v.duration_ms,
        bytes: v.bytes,
        has_ref_text: v.has_ref_text,
        use_count: v.use_count,
        last_used_at: v.last_used_at,
    }
}

pub(crate) fn voices_view(v: StoredVoices) -> StoredVoicesView {
    StoredVoicesView {
        ready: v.ready(),
        node: v.node,
        store: v.store,
        reason: v.reason,
        voices: v.voices.into_iter().map(voice_view).collect(),
        max_voices: v.max_voices,
        max_reference_seconds: v.max_reference_seconds,
        max_reference_bytes: v.max_reference_bytes,
        max_ref_text_chars: v.max_ref_text_chars,
        consent_text: v.consent_text,
        consent_version: v.consent_version,
    }
}

/// Reads a clip's WAV header and checks it against the node's limits (`max_seconds`, `max_bytes`;
/// 0: no limit known).
pub(crate) fn clip_view(audio: &[u8], max_seconds: u32, max_bytes: u64) -> VoiceClipView {
    match probe_wav(audio) {
        Err(e) => VoiceClipView { error: Some(err(e)), ..VoiceClipView::default() },
        Ok((sample_rate, channels, _, duration_ms)) => {
            let error = if max_seconds > 0 && duration_ms > u64::from(max_seconds) * 1000 {
                Some(format!("the clip is {:.1} s; this node keeps up to {max_seconds} s", duration_ms as f64 / 1000.0))
            } else if max_bytes > 0 && audio.len() as u64 > max_bytes {
                Some(format!("the clip is {} KB; this node keeps up to {} KB", audio.len() / 1024, max_bytes / 1024))
            } else {
                None
            };
            VoiceClipView { ok: error.is_none(), duration_ms, sample_rate, channels, error }
        }
    }
}

async fn run<T: Send + 'static>(core: &Core, f: impl std::future::Future<Output = bragi_core::Result<T>> + Send + 'static) -> Result<T, String> {
    core.handle().spawn(f).await.map_err(|e| e.to_string())?.map_err(err)
}

/// The stored voices on your inference nodes (the one that answered last first).
pub async fn stored_voices() -> Result<StoredVoicesView, String> {
    let core = core()?;
    let c = core.clone();
    run(&core, async move { c.stored_voices().await }).await.map(voices_view)
}

/// Whether `audio` can be stored, before it is sent.
#[frb(sync)]
pub fn stored_voice_check_clip(audio: Vec<u8>, max_seconds: u32, max_bytes: u64) -> VoiceClipView {
    clip_view(&audio, max_seconds, max_bytes)
}

/// Adds a voice. Refused unless `own_voice` is set: a stored voice is your own.
pub async fn stored_voice_add(form: NewStoredVoiceForm) -> Result<StoredVoiceView, String> {
    let core = core()?;
    let c = core.clone();
    let new = NewStoredVoice {
        name: form.name,
        description: form.description.filter(|d| !d.trim().is_empty()),
        ref_text: form.ref_text.filter(|t| !t.trim().is_empty()),
        audio: form.audio,
        own_voice: form.own_voice,
        statement_version: form.statement_version,
    };
    run(&core, async move { c.add_stored_voice(new).await }).await.map(voice_view)
}

/// Renames voice `voice` (its id or name).
pub async fn stored_voice_rename(voice: String, name: String) -> Result<StoredVoiceView, String> {
    let core = core()?;
    let c = core.clone();
    run(&core, async move { c.rename_stored_voice(&voice, &name).await }).await.map(voice_view)
}

/// Changes a voice's description or transcript (`None`: unchanged; empty: cleared).
pub async fn stored_voice_edit(voice: String, description: Option<String>, ref_text: Option<String>) -> Result<StoredVoiceView, String> {
    let core = core()?;
    let c = core.clone();
    run(&core, async move { c.edit_stored_voice(&voice, description, ref_text).await }).await.map(voice_view)
}

/// Stops the voice being used, until it is enabled again.
pub async fn stored_voice_disable(voice: String) -> Result<StoredVoiceView, String> {
    let core = core()?;
    let c = core.clone();
    run(&core, async move { c.disable_stored_voice(&voice).await }).await.map(voice_view)
}

/// Enables a voice again, with the consent given anew.
pub async fn stored_voice_enable(voice: String, own_voice: bool, statement_version: u32) -> Result<StoredVoiceView, String> {
    let core = core()?;
    let c = core.clone();
    run(&core, async move { c.enable_stored_voice(&voice, own_voice, statement_version).await }).await.map(voice_view)
}

/// Deletes a voice on every node that holds it (the app has asked first). The node's answer.
pub async fn stored_voice_delete(voice: String) -> Result<String, String> {
    let core = core()?;
    let c = core.clone();
    run(&core, async move { c.delete_stored_voice(&voice, true).await }).await
}

/// A short sample spoken with the voice, as WAV for the app's player.
pub async fn stored_voice_preview(voice: String, text: Option<String>) -> Result<SpeechOut, String> {
    let core = core()?;
    let c = core.clone();
    run(&core, async move { c.preview_stored_voice(&voice, text.as_deref(), None).await }).await.map(speech)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(ms: u32) -> Vec<u8> {
        bragi_core::demo::tone_wav(ms, 440)
    }

    #[test]
    fn a_clip_is_read_and_checked_against_the_limits() {
        let c = clip_view(&wav(2000), 30, 0);
        assert!(c.ok, "{c:?}");
        assert_eq!((c.duration_ms, c.channels), (2000, 1));
        let long = clip_view(&wav(2000), 1, 0);
        assert!(!long.ok && long.error.as_deref().unwrap().contains("up to 1 s"), "{long:?}");
        let big = clip_view(&wav(2000), 0, 1000);
        assert!(!big.ok && big.error.as_deref().unwrap().contains("KB"), "{big:?}");
        let not = clip_view(b"not a wav at all, nothing like one, really not", 30, 0);
        assert!(!not.ok && not.error.as_deref().unwrap().contains("WAV"), "{not:?}");
    }

    #[test]
    fn the_views_carry_the_voice_and_the_statement() {
        let v = StoredVoice { id: "v1".into(), name: "Narrator".into(), enabled: true, duration_ms: 1200, ..StoredVoice::default() };
        let view = voice_view(v.clone());
        assert_eq!((view.id.as_str(), view.name.as_str()), ("v1", "Narrator"));
        assert!(view.line.contains("Narrator"));
        let list = StoredVoices {
            node: "inf1".into(),
            store: "ready".into(),
            voices: vec![v],
            consent_text: "mine".into(),
            consent_version: 2,
            ..StoredVoices::default()
        };
        let l = voices_view(list);
        assert!(l.ready);
        assert_eq!((l.voices.len(), l.consent_version, l.consent_text.as_str()), (1, 2, "mine"));
    }
}
