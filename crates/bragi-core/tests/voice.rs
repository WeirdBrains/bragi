//! Voice to text and text to voice through `Core`, three ways: the pool (infer/2 `Transcribe`
//! and `Speak` on the demo node), a Ymir bridge (weirdnet-openai 0.2.5's `/v1/audio/*` over a
//! pool on the memory transport serving the demo's voice models), and a plain OpenAI-style
//! server that says nothing about its models (a mock that checks what Bragi sends).

mod common;

use std::sync::{Arc, Mutex};

use bragi_core::demo::{DEMO_SPEAK_CHARS, DEMO_VOICES, SPEAK_MODEL, TRANSCRIBE_MODEL, VoiceHost, tone_wav, voice_catalog};
use bragi_core::voice::{SpeakOptions, TranscribeOptions, VoicePrefs, multipart};
use bragi_core::{Attachment, Core, EndpointInput, EndpointMode, ErrorKind, Target};
use common::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use weirdnet_agent::pool::Pool;
use weirdnet_agent::remote::catalog::{self, CatalogFeed};
use weirdnet_agent::remote::infer::{Admission, v2};
use weirdnet_agent::remote::{Authorize, Caller, MemoryDialer, RemoteError};

fn endpoint(core: &Core, url: &str, key: &str) -> Target {
    let v = core
        .add_endpoint(
            EndpointInput { name: "Voice".into(), base_url: url.into(), model: None, mode: EndpointMode::Alongside, enabled: true },
            Some(key.into()),
        )
        .unwrap();
    Target::Endpoint { id: v.id, model: String::new() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn through_the_pool_a_sound_becomes_text_and_text_becomes_speech() {
    let tmp = tempfile::tempdir().unwrap();
    let (core, _demo) = linked(tmp.path()).await;
    until(&core, "voice models", |s| !s.catalog.transcribers.is_empty() && !s.catalog.speakers.is_empty()).await;

    // Discovery: the catalog's voice models, apart from the chat rows.
    let view = core.voice_view(None).await.unwrap();
    assert_eq!(view.source, "pool");
    assert_eq!(view.transcriber(None).unwrap().id, TRANSCRIBE_MODEL);
    let speaker = view.speaker(None).unwrap();
    assert_eq!(speaker.id, SPEAK_MODEL);
    let info = speaker.speech.as_ref().unwrap();
    assert_eq!(info.presets, DEMO_VOICES.map(String::from).to_vec());
    assert_eq!((info.formats.clone(), info.max_input_chars, info.speed), (vec!["wav".to_string()], Some(DEMO_SPEAK_CHARS), true));
    assert!(core.state().catalog.models.iter().all(|m| m.id != TRANSCRIBE_MODEL && m.id != SPEAK_MODEL), "never chat rows");
    assert!(view.lines()[1].contains("kokoro-82m (warm) · voices: af_heart, am_michael"), "{:?}", view.lines());

    // Voice to text, timed.
    let wav = tone_wav(1500, 440);
    let t = core.transcribe(None, wav.clone(), "memo.wav", &TranscribeOptions { timestamps: true, ..Default::default() }).await.unwrap();
    assert_eq!(t.text, "This is the demo transcript of a 1.5 second clip.");
    assert_eq!((t.model.as_str(), t.language.as_deref(), t.duration_ms), (TRANSCRIBE_MODEL, Some("en"), Some(1500)));
    assert!(t.node.is_some());
    assert_eq!(t.timed_lines(), vec!["[00:00.0] This is the demo transcript", "[00:00.7] of a 1.5 second clip."]);
    // An audio attachment waiting in the message box, and a model that doesn't transcribe.
    let a = Attachment::from_bytes("hi.wav", &tone_wav(500, 300)).unwrap();
    assert!(core.transcribe_attachment(None, &a, &TranscribeOptions::default()).await.unwrap().text.contains("0.5 second"));
    let e = core
        .transcribe(None, wav.clone(), "memo.wav", &TranscribeOptions { model: Some("gemma-4-e4b".into()), ..Default::default() })
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::BadRequest, "{e:?}");
    assert!(core.transcribe(None, b"hello".to_vec(), "notes.txt", &TranscribeOptions::default()).await.is_err());

    // Text to voice: a WAV the shells play.
    let s = core.speak(None, "Hello there.", &SpeakOptions::default()).await.unwrap();
    assert_eq!(
        (s.format.as_str(), s.mime.as_str(), s.model.as_str(), s.sample_rate, s.channels, s.pieces),
        ("wav", "audio/wav", SPEAK_MODEL, Some(8000), Some(1), 1)
    );
    assert!(s.duration_ms().unwrap() >= 200);
    assert!(bragi_core::audio::duration_ms(&s.audio).is_some());
    // A voice the model lacks is refused with its list, before anything is sent.
    let e = core.speak(None, "Hi", &SpeakOptions { voice: Some("alloy".into()), ..Default::default() }).await.unwrap_err();
    assert!(e.kind == ErrorKind::BadRequest && e.message.contains("af_heart, am_michael"), "{e:?}");
    let e = core.speak(None, "Hi", &SpeakOptions { format: Some("mp3".into()), ..Default::default() }).await.unwrap_err();
    assert!(e.message.contains("doesn't make mp3"), "{e:?}");
    assert!(core.speak(None, "   ", &SpeakOptions::default()).await.is_err());

    // A long text goes in pieces under the model's limit and comes back as one WAV.
    let long = "This sentence is read aloud by the demo speaker. ".repeat(20);
    let s = core.speak(None, &long, &SpeakOptions { voice: Some(DEMO_VOICES[1].into()), speed: Some(2.0), ..Default::default() }).await.unwrap();
    assert!(s.pieces >= 3, "{} pieces", s.pieces);
    assert!(bragi_core::audio::duration_ms(&s.audio).unwrap() > 1000);

    // The device's voice prefs fill what a call leaves out.
    core.set_voice_prefs(&VoicePrefs::default().parse("voice=am_michael speed=1.5").unwrap()).unwrap();
    assert_eq!(core.voice_prefs().line(), "voice=am_michael speed=1.5");
    core.set_voice_prefs(&VoicePrefs::default().parse("voice=nobody").unwrap()).unwrap();
    assert!(core.speak(None, "Hi", &SpeakOptions::default()).await.unwrap_err().message.contains("no voice `nobody`"));
    core.set_voice_prefs(&VoicePrefs::default()).unwrap();

    // Reading a reply aloud: its text without Markdown; saved where asked.
    let mut h = core.send_to(None, "say something", None, vec![], Some(Target::Pool)).unwrap();
    let conv = h.conversation_id.clone();
    drain(&mut h).await;
    let c = core.conversation(&conv).unwrap();
    let reply = c.messages.iter().rev().find(|m| m.role == bragi_core::Role::Assistant).unwrap();
    let s = core.speak_message(None, &conv, &reply.id, &SpeakOptions::default()).await.unwrap();
    let saved = core.save_speech(&s, None).unwrap();
    assert!(saved.starts_with(tmp.path().join("app")) && saved.extension().unwrap() == "wav");
    assert_eq!(std::fs::read(&saved).unwrap(), s.audio);
    let file = core.save_speech(&s, Some(&tmp.path().join("reply.wav"))).unwrap();
    assert_eq!(file, tmp.path().join("reply.wav"));
    assert_eq!(core.speak_message(None, &conv, "nope", &SpeakOptions::default()).await.unwrap_err().kind, ErrorKind::NotFound);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_no_voice_models_the_pool_says_what_is_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let core = Core::start(bragi_core::Config::new(tmp.path().join("app"), "t")).unwrap();
    let view = core.voice_view(None).await.unwrap();
    assert!(!view.can_transcribe() && !view.can_speak());
    let e = core.transcribe(None, tone_wav(200, 440), "a.wav", &TranscribeOptions::default()).await.unwrap_err();
    assert!(e.kind == ErrorKind::Unavailable && e.message.contains("transcribe role"), "{e:?}");
    let e = core.speak(None, "Hi", &SpeakOptions::default()).await.unwrap_err();
    assert!(e.kind == ErrorKind::Unavailable && e.message.contains("speak role"), "{e:?}");
}

/// A pool on the memory transport whose one node serves the demo's voice models (catalog/1 and
/// infer/2), behind weirdnet-openai's bridge on a loopback port: a Ymir bridge as Bragi meets it.
async fn ymir_bridge(token: &str) -> (String, tokio::sync::oneshot::Sender<()>) {
    let dialer = MemoryDialer::new();
    let allow: Arc<dyn Authorize> = Arc::new(|_: &Caller| Ok::<(), RemoteError>(()));
    let feed = Arc::new(CatalogFeed::new(allow));
    feed.publish(voice_catalog());
    let admission = Arc::new(Admission::new(2));
    dialer.route_only("voice-node", &[catalog::PROTOCOL, v2::PROTOCOL], move |ch, protocol| {
        let (feed, admission) = (feed.clone(), admission.clone());
        tokio::spawn(async move {
            if protocol == catalog::PROTOCOL {
                let _ = catalog::serve(ch, Caller::new("bragi"), feed.as_ref()).await;
            } else {
                let _ = v2::serve(ch, Caller::new("bragi"), &VoiceHost, &admission).await;
            }
        });
    });
    let pool = Arc::new(Pool::new(Arc::new(dialer), vec!["voice-node".to_string()]));
    let bridge = weirdnet_openai::Bridge::bind(weirdnet_openai::BridgeOptions::new(0, token)).await.unwrap();
    let url = format!("http://{}/v1", bridge.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(bridge.serve(pool, async move {
        let _ = stopped.await;
    }));
    (url, stop)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ymir_bridge_endpoint_transcribes_and_speaks_with_the_same_contract() {
    let tmp = tempfile::tempdir().unwrap();
    let token = "voice-bridge-token-0123456789";
    let (url, _stop) = ymir_bridge(token).await;
    let core = Core::start(bragi_core::Config::new(tmp.path().join("app"), "t")).unwrap();
    let target = endpoint(&core, &url, token);

    // `/v1/models` `weirdnet.purpose` and `weirdnet.speech`.
    let view = core.voice_view(Some(&target)).await.unwrap();
    assert_eq!(view.transcriber(None).unwrap().id, TRANSCRIBE_MODEL);
    let speaker = view.speaker(None).unwrap();
    assert!(!speaker.by_name);
    assert_eq!(speaker.speech.as_ref().unwrap().presets, DEMO_VOICES.map(String::from).to_vec());

    // `/v1/audio/transcriptions` (multipart, verbose_json with segments).
    let t =
        core.transcribe(Some(&target), tone_wav(2000, 440), "memo.wav", &TranscribeOptions { timestamps: true, ..Default::default() }).await.unwrap();
    assert_eq!(t.text, "This is the demo transcript of a 2.0 second clip.");
    assert_eq!((t.model.as_str(), t.duration_ms, t.segments.len()), (TRANSCRIBE_MODEL, Some(2000), 2));
    assert_eq!(t.segments[1].start_ms, 1000);
    let plain = core.transcribe(Some(&target), tone_wav(2000, 440), "memo.wav", &TranscribeOptions::default()).await.unwrap();
    assert!(plain.segments.is_empty() && plain.text == t.text);

    // `/v1/audio/speech`: the WAV, its rate and channels from the headers.
    let s = core
        .speak(Some(&target), "Hello from the bridge.", &SpeakOptions { voice: Some("af_heart".into()), speed: Some(1.25), ..Default::default() })
        .await
        .unwrap();
    assert_eq!((s.format.as_str(), s.model.as_str(), s.sample_rate, s.channels), ("wav", SPEAK_MODEL, Some(8000), Some(1)));
    assert!(bragi_core::audio::duration_ms(&s.audio).unwrap() >= 200);
    // Long text in pieces through the bridge too.
    let long = "Every piece of this text is spoken on its own. ".repeat(15);
    assert!(core.speak(Some(&target), &long, &SpeakOptions::default()).await.unwrap().pieces >= 2);
    // Bragi refuses a voice the listing doesn't have; asking the bridge directly by a model it
    // doesn't list leaves the check to the bridge, which names the presets.
    let e = core.speak(Some(&target), "Hi", &SpeakOptions { voice: Some("alloy".into()), ..Default::default() }).await.unwrap_err();
    assert!(e.message.contains("af_heart"), "{e:?}");
    // A wrong key is the endpoint refusing it.
    let bad = endpoint(&core, &url, "not-the-token-at-all-xyz");
    assert_eq!(
        core.speak(Some(&bad), "Hi", &SpeakOptions { model: Some(SPEAK_MODEL.into()), ..Default::default() }).await.unwrap_err().kind,
        ErrorKind::Refused
    );
}

#[derive(Default, Clone)]
struct Got {
    paths: Vec<String>,
    form: Vec<(String, String)>,
    speech: Vec<serde_json::Value>,
}

/// An OpenAI-style server: `/v1/models` with no `weirdnet` blocks, `/v1/audio/transcriptions`
/// (reads the multipart form) and `/v1/audio/speech` (a WAV with `Content-Type: audio/wav`).
async fn openai_like() -> (String, Arc<Mutex<Got>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let got: Arc<Mutex<Got>> = Arc::default();
    let log = got.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let (head, body) = loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..p]).to_string();
                        let len = head
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                            .unwrap_or(0);
                        while buf.len() < p + 4 + len {
                            let n = sock.read(&mut tmp).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                        }
                        break (head, buf[p + 4..].to_vec());
                    }
                };
                let path = head.lines().next().unwrap_or("").split(' ').nth(1).unwrap_or("").to_string();
                let ct = head
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().starts_with("content-type:").then(|| l[13..].trim().to_string()))
                    .unwrap_or_default();
                log.lock().unwrap().paths.push(path.clone());
                let (status, kind, out): (&str, &str, Vec<u8>) = match path.as_str() {
                    "/v1/models" => {
                        ("200 OK", "application/json", br#"{"object":"list","data":[{"id":"gpt-4o"},{"id":"whisper-1"},{"id":"tts-1"}]}"#.to_vec())
                    }
                    "/v1/audio/transcriptions" => {
                        let parts = multipart::decode(&ct, &body).unwrap();
                        let mut g = log.lock().unwrap();
                        for p in &parts {
                            let v =
                                if p.name == "file" { format!("{} bytes {:?} {:?}", p.data.len(), p.file_name, p.content_type) } else { p.value() };
                            g.form.push((p.name.clone(), v));
                        }
                        ("200 OK", "application/json", br#"{"text":"hello from whisper"}"#.to_vec())
                    }
                    "/v1/audio/speech" => {
                        log.lock().unwrap().speech.push(serde_json::from_slice(&body).unwrap());
                        ("200 OK", "audio/wav", tone_wav(300, 500))
                    }
                    _ => ("404 Not Found", "application/json", br#"{"error":{"message":"no"}}"#.to_vec()),
                };
                let head = format!("HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", out.len());
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&out).await;
            });
        }
    });
    (url, got)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plain_openai_endpoint_gets_openai_requests_and_models_matched_by_name() {
    let tmp = tempfile::tempdir().unwrap();
    let (url, got) = openai_like().await;
    let core = Core::start(bragi_core::Config::new(tmp.path().join("app"), "t")).unwrap();
    let target = endpoint(&core, &url, "sk-test");

    let view = core.voice_view(Some(&target)).await.unwrap();
    assert_eq!((view.transcriber(None).unwrap().id.as_str(), view.speaker(None).unwrap().id.as_str()), ("whisper-1", "tts-1"));
    assert!(view.transcribers[0].by_name);

    let t = core
        .transcribe(
            Some(&target),
            tone_wav(400, 440),
            "voice memo.wav",
            &TranscribeOptions { language: Some("en".into()), prompt: Some("Bragi".into()), ..Default::default() },
        )
        .await
        .unwrap();
    assert_eq!((t.text.as_str(), t.model.as_str()), ("hello from whisper", "whisper-1"));
    let form = got.lock().unwrap().form.clone();
    let field = |k: &str| form.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
    assert!(field("file").contains("Some(\"voice memo.wav\") Some(\"audio/wav\")"), "{form:?}");
    assert_eq!(
        (field("model"), field("language"), field("prompt"), field("response_format")),
        ("whisper-1".into(), "en".into(), "Bragi".into(), "json".into())
    );

    // OpenAI's own voices pass through (the server says nothing about presets).
    let s =
        core.speak(Some(&target), "Hi there", &SpeakOptions { voice: Some("alloy".into()), speed: Some(1.1), ..Default::default() }).await.unwrap();
    assert_eq!((s.format.as_str(), s.model.as_str()), ("wav", "tts-1"));
    let body = got.lock().unwrap().speech[0].clone();
    assert_eq!(body["model"], "tts-1");
    assert_eq!(body["input"], "Hi there");
    assert_eq!(body["voice"], "alloy");
    assert_eq!(body["response_format"], "wav");
    assert!(body.get("weirdnet").is_none(), "nothing Weirdnet-only goes to OpenAI unless asked");
    assert!((body["speed"].as_f64().unwrap() - 1.1).abs() < 1e-6);
}
