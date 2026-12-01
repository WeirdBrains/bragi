//! Voice for the Flutter app: which speech models are there (`voice_view`), a sound waiting in
//! the message box or an audio card transcribed into the message box (`transcribe_attachment`,
//! `transcribe_chat_file`), and an answer or a text spoken as WAV for the app's own player
//! (`speak_message`, `speak_text`). The work is bragi-core's ([`bragi_core::voice`]).

use bragi_core::voice::{SpeakOptions, Spoken, TranscribeOptions, TranscriptView, VoiceView};
use bragi_core::{Core, Target};

use super::bragi::{AttachmentView, TargetView, attachments, core, err, target_of};

/// The speech models at a target, as the app shows them.
#[derive(Debug, Clone, Default)]
pub struct VoiceSummaryView {
    pub can_transcribe: bool,
    pub can_speak: bool,
    /// The model that would transcribe and the one that would speak (empty: none).
    pub transcriber: String,
    pub speaker: String,
    /// The speaker's voices.
    pub voices: Vec<String>,
    /// One line per model, as `/voices` prints them.
    pub lines: Vec<String>,
}

/// A transcript, and the text to put in the message box.
#[derive(Debug, Clone)]
pub struct TranscriptOut {
    pub text: String,
    pub draft: String,
    pub language: Option<String>,
    pub duration_ms: Option<u64>,
    pub model: String,
    /// `[00:01.2] text` per segment, when the model gave them.
    pub timed: Vec<String>,
}

/// Speech: the audio (WAV unless asked) and what made it.
#[derive(Debug, Clone)]
pub struct SpeechOut {
    pub audio: Vec<u8>,
    pub format: String,
    pub mime: String,
    /// A file name to load it under (`speech.wav`).
    pub name: String,
    pub duration_ms: Option<u64>,
    pub model: String,
    pub ignored: Vec<String>,
}

pub(crate) fn summary(v: &VoiceView) -> VoiceSummaryView {
    let speaker = v.speaker(None);
    VoiceSummaryView {
        can_transcribe: v.can_transcribe(),
        can_speak: v.can_speak(),
        transcriber: v.transcriber(None).map(|m| m.id.clone()).unwrap_or_default(),
        speaker: speaker.map(|m| m.id.clone()).unwrap_or_default(),
        voices: speaker.and_then(|m| m.speech.as_ref()).map(|s| s.presets.clone()).unwrap_or_default(),
        lines: v.lines(),
    }
}

pub(crate) fn transcript(t: TranscriptView) -> TranscriptOut {
    TranscriptOut {
        draft: t.draft(),
        timed: if t.segments.is_empty() { Vec::new() } else { t.timed_lines() },
        text: t.text,
        language: t.language,
        duration_ms: t.duration_ms,
        model: t.model,
    }
}

pub(crate) fn speech(s: Spoken) -> SpeechOut {
    SpeechOut {
        name: s.file_name("speech"),
        duration_ms: s.duration_ms(),
        format: s.format,
        mime: s.mime,
        model: s.model,
        ignored: s.ignored,
        audio: s.audio,
    }
}

fn target(t: Option<TargetView>) -> Result<Option<Target>, String> {
    t.as_ref().map(target_of).transpose()
}

async fn run<T: Send + 'static>(core: &Core, f: impl std::future::Future<Output = bragi_core::Result<T>> + Send + 'static) -> Result<T, String> {
    core.handle().spawn(f).await.map_err(|e| e.to_string())?.map_err(err)
}

/// What transcribes and speaks at `target` (the pool when absent).
pub async fn voice_view(target: Option<TargetView>) -> Result<VoiceSummaryView, String> {
    let (core, t) = (core()?, self::target(target)?);
    let c = core.clone();
    let v = run(&core, async move { c.voice_view(t.as_ref()).await }).await?;
    Ok(summary(&v))
}

/// Transcribes a sound waiting in the message box (or a clip's soundtrack).
pub async fn transcribe_attachment(attachment: AttachmentView, target: Option<TargetView>) -> Result<TranscriptOut, String> {
    let (core, t) = (core()?, self::target(target)?);
    let a = attachments(vec![attachment])?.pop().ok_or("no attachment")?;
    let c = core.clone();
    run(&core, async move { c.transcribe_attachment(t.as_ref(), &a, &TranscribeOptions::default()).await }).await.map(transcript)
}

/// Transcribes file `file` (an audio card) of `conversation`, where that chat sends.
pub async fn transcribe_chat_file(conversation: String, file: String) -> Result<TranscriptOut, String> {
    let core = core()?;
    let c = core.clone();
    run(&core, async move { c.transcribe_chat_file(None, &conversation, &file, &TranscribeOptions::default()).await }).await.map(transcript)
}

/// Speaks answer `message` of `conversation` (as WAV, for the app's player), where that chat sends.
pub async fn speak_message(conversation: String, message: String) -> Result<SpeechOut, String> {
    let core = core()?;
    let c = core.clone();
    let opts = SpeakOptions { format: Some("wav".into()), ..SpeakOptions::default() };
    run(&core, async move { c.speak_message(None, &conversation, &message, &opts).await }).await.map(speech)
}

/// Speaks `text` at `target` (the pool when absent), as WAV.
pub async fn speak_text(text: String, target: Option<TargetView>) -> Result<SpeechOut, String> {
    let (core, t) = (core()?, self::target(target)?);
    let c = core.clone();
    let opts = SpeakOptions { format: Some("wav".into()), ..SpeakOptions::default() };
    run(&core, async move { c.speak(t.as_ref(), &text, &opts).await }).await.map(speech)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bragi_core::voice::{SpeechInfo, VoiceModel};

    #[test]
    fn the_view_names_the_models_and_voices() {
        let mut speaker = VoiceModel::new("kokoro-82m");
        speaker.speech = Some(SpeechInfo { presets: vec!["af_heart".into()], ..SpeechInfo::default() });
        let v = VoiceView { source: "pool".into(), transcribers: vec![VoiceModel::new("whisper")], speakers: vec![speaker] };
        let s = summary(&v);
        assert!(s.can_transcribe && s.can_speak);
        assert_eq!((s.transcriber.as_str(), s.speaker.as_str()), ("whisper", "kokoro-82m"));
        assert_eq!(s.voices, ["af_heart"]);
        assert!(!summary(&VoiceView::default()).can_speak);
    }

    #[test]
    fn speech_reads_back_with_a_name_and_length() {
        let audio = bragi_core::demo::tone_wav(1500, 440);
        let s = speech(Spoken { audio, format: "wav".into(), mime: "audio/wav".into(), model: "kokoro-82m".into(), ..Spoken::default() });
        assert_eq!(s.name, "speech.wav");
        assert_eq!(s.duration_ms, Some(1500));
    }
}
