//! Transcripts for clips (V5): when a clip's sound doesn't go as audio (the model doesn't hear),
//! the pool's speech-to-text model (the demo's fake whisper) transcribes it with timestamps, and
//! the lines go to the model between the frames, so sight and speech line up.

mod common;

use bragi_core::demo::{TRANSCRIBE_MODEL, WARM_MODEL, tone_wav};
use bragi_core::video::{AudioPref, FakeSource, Frame, FrameSource, ModelLimits, Probe, VideoPrefs};
use bragi_core::{Media, Result, clip_sound_for_transcript};
use common::*;

/// The fake clip, with a soundtrack the demo transcriber can time (a real WAV).
struct Speaking(FakeSource);

impl FrameSource for Speaking {
    fn probe(&self) -> Result<Probe> {
        self.0.probe()
    }
    fn frame_at(&self, at_ms: u64, width: u32, height: u32) -> Result<Frame> {
        self.0.frame_at(at_ms, width, height)
    }
    fn scenes(&self, threshold: f32) -> Result<Vec<(u64, f32)>> {
        self.0.scenes(threshold)
    }
    fn audio(&self, _start_ms: u64, len_ms: u64) -> Result<Vec<u8>> {
        Ok(tone_wav(len_ms as u32, 440))
    }
}

fn texts(a: &bragi_core::Attachment) -> Vec<String> {
    let json = serde_json::to_value(bragi_core::attach::content("", std::slice::from_ref(a))).unwrap();
    json.as_array().unwrap().iter().map(|p| p.get("text").and_then(|t| t.as_str()).map_or_else(|| "<image>".to_string(), str::to_string)).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clip_the_model_cant_hear_goes_with_its_timed_transcript_between_the_frames() {
    let tmp = tempfile::tempdir().unwrap();
    let (core, _demo) = linked(tmp.path()).await;
    until(&core, "voice models", |s| !s.catalog.transcribers.is_empty()).await;
    core.set_video_override(WARM_MODEL, ModelLimits::parse("image_tokens=256 max_images=4").unwrap()).unwrap();
    assert!(core.can_transcribe_at(None).await);

    // The range 2 s to 6 s: the transcript's times are from the start of the clip, like the frames'.
    let prefs = VideoPrefs { range: Some((2_000, 6_000)), ..VideoPrefs::default() };
    // As for a model that doesn't hear (the demo's warm model takes audio).
    let plan = bragi_core::VideoPlan { audio_ok: false, ..core.video_plan(None, WARM_MODEL).await.unwrap() };
    let source = Speaking(FakeSource::new(10_000, true));
    let mut a = core.attach_video_source("talk.mp4", &source, WARM_MODEL, &plan, &prefs, 0).unwrap();
    let (start, wav) = clip_sound_for_transcript(&a, &source, &prefs).unwrap().expect("its sound");
    assert_eq!(start, 2_000);
    assert!(core.transcribe_clip_sound(None, &mut a, start, wav).await.unwrap());

    let Some(Media::Video(v)) = &a.media else { panic!("a video") };
    assert!(v.summary.contains("sound as a transcript"), "{}", v.summary);
    let t = v.transcript.as_ref().unwrap();
    assert_eq!(t.model, TRANSCRIBE_MODEL);
    assert_eq!(t.segments.iter().map(|s| s.start_ms).collect::<Vec<_>>(), [2_000, 4_000]);
    let times: Vec<u64> = v.frames.iter().map(|f| f.at_ms).collect();
    assert!(times.len() >= 2, "{times:?}");

    // Each line goes before the first frame at or after when it was said, in time order.
    let parts = texts(&a);
    let said_at = |needle: &str| parts.iter().position(|p| p.contains(needle)).unwrap_or_else(|| panic!("{needle} in {parts:?}"));
    let first = said_at("[00:02.0] said: This is the demo transcript");
    let second = said_at("[00:04.0] said: of a 4.0 second clip.");
    let label = |ms: u64| parts.iter().position(|p| *p == bragi_core::video::label(ms)).unwrap();
    for &t in &times {
        if t <= 2_000 {
            assert!(label(t) < first, "{parts:?}");
        }
        if t > 2_000 && t <= 4_000 {
            assert!(first < label(t) && label(t) < second, "{parts:?}");
        }
        if t > 4_000 {
            assert!(second < label(t), "{parts:?}");
        }
    }
    // It keeps through a save and a reload (synced with the message).
    let back: bragi_core::video::Sampled = serde_json::from_str(&v.to_json()).unwrap();
    assert_eq!(back.transcript, v.transcript);

    // Sound off, or sound that already goes as audio: nothing to transcribe.
    let off = VideoPrefs { audio: AudioPref::Off, ..prefs.clone() };
    let b = core.attach_video_source("talk.mp4", &source, WARM_MODEL, &plan, &off, 0).unwrap();
    assert!(clip_sound_for_transcript(&b, &source, &off).unwrap().is_none());
    let silent = FakeSource::new(10_000, false);
    let c = core.attach_video_source("quiet.mp4", &silent, WARM_MODEL, &plan, &prefs, 0).unwrap();
    assert!(clip_sound_for_transcript(&c, &silent, &prefs).unwrap().is_none());
    assert!(clip_sound_for_transcript(&a, &source, &prefs).unwrap().is_none(), "already transcribed");
}
