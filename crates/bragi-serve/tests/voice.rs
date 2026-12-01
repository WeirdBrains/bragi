//! Voice through `bragi serve` against the demo inference nodes (fake voice models that answer at
//! once): the voices list, OpenAI-style multipart transcription in each reply shape, the JSON form
//! with a path, and speech as raw audio with its headers.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use bragi_core::demo::DemoNode;
use bragi_core::voice::multipart::{self, Part};
use bragi_core::{AppState, Core, PairState};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const PORT: u16 = 4877;

async fn until(core: &Core, what: &str, f: impl Fn(&AppState) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut w = core.watch();
    loop {
        let s = w.borrow_and_update().clone();
        if f(&s) {
            return;
        }
        assert!(Instant::now() < deadline, "waiting for {what}: {s:?}");
        let _ = tokio::time::timeout(Duration::from_millis(200), w.changed()).await;
    }
}

async fn linked(dir: &Path) -> (Arc<DemoNode>, Core) {
    let demo = DemoNode::start_cloud(&dir.join("demo"), Duration::from_millis(2)).await.unwrap();
    let core = Core::start(demo.app_config(&dir.join("app"), "Bragi serve voice test")).unwrap();
    demo.auto_accept(&core);
    core.pair_offer().await.unwrap();
    until(&core, "the code check", |s| matches!(s.pair, PairState::Confirm { .. })).await;
    core.pair_confirm(true).unwrap();
    until(&core, "the voice models", |s| matches!(s.pair, PairState::Linked { .. }) && !s.catalog.speakers.is_empty()).await;
    (demo, core)
}

async fn send(app: &Router, method: &str, path: &str, content_type: &str, body: Vec<u8>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let r = Request::builder()
        .method(method)
        .uri(path)
        .header("host", format!("127.0.0.1:{PORT}"))
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", content_type)
        .body(Body::from(body))
        .unwrap();
    let res = tokio::time::timeout(Duration::from_secs(60), app.clone().oneshot(r)).await.expect("answered").unwrap();
    let (parts, body) = res.into_parts();
    (parts.status, parts.headers, body.collect().await.unwrap().to_bytes().to_vec())
}

fn json_of(b: &[u8]) -> Value {
    serde_json::from_slice(b).unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(b)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voices_transcriptions_and_speech() {
    let dir = tempfile::tempdir().unwrap();
    let (_demo, core) = linked(dir.path()).await;
    let app = bragi_serve::router(core.clone(), TOKEN.into(), PORT);
    let wav = bragi_core::demo::tone_wav(3000, 440);

    let (status, _, body) = send(&app, "GET", "/v1/voices", "application/json", Vec::new()).await;
    assert_eq!(status, StatusCode::OK);
    let v = json_of(&body);
    assert_eq!(v["voices"]["transcribers"][0]["id"], "whisper-large-v3-turbo");
    assert_eq!(v["voices"]["speakers"][0]["id"], "kokoro-82m");
    let (status, _, body) = send(&app, "POST", "/v1/voices", "application/json", json!({"target": {"kind": "pool"}}).to_string().into_bytes()).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    // OpenAI's multipart form, in each reply shape.
    let form = |format: &str| {
        multipart::encode(&[
            Part::file("file", "memo.wav", "audio/wav", wav.clone()),
            Part::text("model", "whisper-large-v3-turbo"),
            Part::text("response_format", format),
        ])
    };
    let (ct, body) = form("json");
    let (status, _, out) = send(&app, "POST", "/v1/audio/transcriptions", &ct, body).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&out));
    assert_eq!(json_of(&out), json!({"text": "This is the demo transcript of a 3.0 second clip."}));
    let (ct, body) = form("verbose_json");
    let (_, _, out) = send(&app, "POST", "/v1/audio/transcriptions", &ct, body).await;
    let v = json_of(&out);
    assert_eq!(v["duration"], 3.0);
    assert_eq!(v["segments"].as_array().unwrap().len(), 2);
    assert_eq!(v["segments"][1]["end"], 3.0);
    let (ct, body) = form("text");
    let (_, headers, out) = send(&app, "POST", "/v1/audio/transcriptions", &ct, body).await;
    assert!(headers["content-type"].to_str().unwrap().starts_with("text/plain"));
    assert_eq!(String::from_utf8(out).unwrap(), "This is the demo transcript of a 3.0 second clip.");
    let (ct, body) = form("srt");
    let (status, _, _) = send(&app, "POST", "/v1/audio/transcriptions", &ct, body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (ct, body) = multipart::encode(&[Part::text("model", "x")]);
    let (status, _, _) = send(&app, "POST", "/v1/audio/transcriptions", &ct, body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no file");

    // The JSON form with a path on this machine; relative paths are refused.
    let memo = dir.path().join("memo.wav");
    std::fs::write(&memo, &wav).unwrap();
    let (status, _, out) =
        send(&app, "POST", "/v1/audio/transcriptions", "application/json", json!({"path": memo, "timestamps": true}).to_string().into_bytes()).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&out));
    let v = json_of(&out);
    assert_eq!(v["model"], "whisper-large-v3-turbo");
    assert_eq!(v["segments"].as_array().unwrap().len(), 2);
    let (status, _, _) =
        send(&app, "POST", "/v1/audio/transcriptions", "application/json", json!({"path": "memo.wav"}).to_string().into_bytes()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Speech: the audio itself, with what made it in the headers.
    let (status, headers, out) = send(
        &app,
        "POST",
        "/v1/audio/speech",
        "application/json",
        json!({"input": "Hello from Bragi.", "voice": "af_heart", "speed": 1.25}).to_string().into_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&out));
    assert_eq!(headers["content-type"], "audio/wav");
    assert_eq!(headers["x-bragi-model"], "kokoro-82m");
    assert!(headers.contains_key("x-audio-sample-rate") && headers.contains_key("x-bragi-duration-ms"));
    assert!(bragi_core::audio::duration_ms(&out).is_some());
    let (status, _, out) =
        send(&app, "POST", "/v1/audio/speech", "application/json", json!({"input": "Hi", "voice": "alloy"}).to_string().into_bytes()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a voice the model doesn't have: {}", String::from_utf8_lossy(&out));
    assert!(String::from_utf8_lossy(&out).contains("af_heart"), "the refusal names the voices there");
    let (status, _, _) = send(&app, "POST", "/v1/audio/speech", "application/json", json!({}).to_string().into_bytes()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
