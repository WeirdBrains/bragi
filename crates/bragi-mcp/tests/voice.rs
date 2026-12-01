//! Voice over MCP against the demo node (its voice models are fakes that answer at once): the
//! tool table, `bragi_voices_list`, `bragi_transcribe` from a project file, a data: URL and a
//! session file, and `bragi_speak` from text and from a session's answer, with `save`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use bragi_core::Core;
use bragi_mcp::{BragiTools, Options};
use serde_json::{Value, json};
use weirdnet_mcp::Server;

type Rpc = Server<BragiTools>;

fn tools(core: &Core, root: &Path, allow_writes: bool) -> BragiTools {
    let journal = root.parent().unwrap().join("undo");
    let opts = Options { allow_deletes: false, allow_writes, root: root.to_path_buf(), timeout: Duration::from_secs(60), journal };
    BragiTools::new(core.clone(), opts).unwrap()
}

async fn call(rpc: &Rpc, name: &str, args: Value) -> Value {
    rpc.handle_async(None, json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": name, "arguments": args}}))
        .await
        .expect("a reply")["result"]
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transcribe_and_speak_over_mcp() {
    let tmp = tempfile::tempdir().unwrap();
    let (_node, core) = bragi_mcp::cli::demo(&tmp.path().join("bragi")).await.unwrap();
    let root = tmp.path().join("project");
    std::fs::create_dir_all(&root).unwrap();
    let wav = bragi_core::demo::tone_wav(2000, 440);
    std::fs::write(root.join("memo.wav"), &wav).unwrap();
    std::fs::write(tmp.path().join("outside.wav"), &wav).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while core.state().catalog.speakers.is_empty() {
        assert!(std::time::Instant::now() < deadline, "the demo pool never listed its voice models");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let rpc = Arc::new(bragi_mcp::server(tools(&core, &root, false)));
    let list = rpc.handle_async(None, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).await.unwrap();
    let listed = list["result"]["tools"].as_array().unwrap();
    let find = |n: &str| listed.iter().find(|t| t["name"] == n).unwrap_or_else(|| panic!("no {n}"));
    assert_eq!(find("bragi_transcribe")["annotations"]["readOnlyHint"], true);
    assert_eq!(find("bragi_voices_list")["annotations"]["readOnlyHint"], true);
    assert_eq!(find("bragi_speak")["annotations"]["readOnlyHint"], false);

    let r = call(&rpc, "bragi_voices_list", json!({})).await;
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["structuredContent"]["transcribers"][0]["id"], "whisper-large-v3-turbo");
    assert_eq!(r["structuredContent"]["speakers"][0]["id"], "kokoro-82m");
    assert!(r["content"][0]["text"].as_str().unwrap().contains("af_heart"), "{r}");

    // Voice to text: a project file (with segments), a data: URL, nothing outside the root.
    let r = call(&rpc, "bragi_transcribe", json!({"file": "memo.wav", "timestamps": true})).await;
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["content"][0]["text"], "This is the demo transcript of a 2.0 second clip.");
    assert!(r["content"][1]["text"].as_str().unwrap().starts_with("[00:00"), "{r}");
    assert_eq!(r["structuredContent"]["model"], "whisper-large-v3-turbo");
    assert_eq!(r["structuredContent"]["segments"].as_array().unwrap().len(), 2);
    let url = format!("data:audio/wav;base64,{}", base64::engine::general_purpose::STANDARD.encode(&wav));
    let r = call(&rpc, "bragi_transcribe", json!({"file": url})).await;
    assert_eq!(r["isError"], false, "{r}");
    let r = call(&rpc, "bragi_transcribe", json!({"file": tmp.path().join("outside.wav")})).await;
    assert_eq!(r["isError"], true, "{r}");
    let r = call(&rpc, "bragi_transcribe", json!({})).await;
    assert_eq!(r["isError"], true, "{r}");

    // Text to voice: the audio itself, then a session's last answer.
    let r = call(&rpc, "bragi_speak", json!({"text": "Hello there.", "voice": "am_michael", "speed": 1.5})).await;
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["content"][1]["type"], "audio");
    assert_eq!(r["content"][1]["mimeType"], "audio/wav");
    let audio = base64::engine::general_purpose::STANDARD.decode(r["content"][1]["data"].as_str().unwrap()).unwrap();
    assert!(bragi_core::audio::duration_ms(&audio).is_some());
    assert_eq!(r["structuredContent"]["model"], "kokoro-82m");
    let r = call(&rpc, "bragi_speak", json!({"text": "Hi", "voice": "nobody"})).await;
    assert_eq!(r["isError"], true, "an unknown voice is refused before anything is made: {r}");
    let r = call(&rpc, "bragi_speak", json!({"text": "Hi", "save": "hi.wav"})).await;
    assert_eq!(r["isError"], true, "no writes without --allow-writes: {r}");

    let r = call(&rpc, "bragi_chat", json!({"prompt": "say something"})).await;
    assert_eq!(r["isError"], false, "{r}");
    let session = r["structuredContent"]["session"].as_str().unwrap().to_string();
    let rpc = Arc::new(bragi_mcp::server(tools(&core, &root, true)));
    let r = call(&rpc, "bragi_speak", json!({"session": session, "save": "answer.wav"})).await;
    assert_eq!(r["isError"], false, "{r}");
    assert!(root.join("answer.wav").is_file());
    assert!(r["structuredContent"]["saved"].as_str().unwrap().ends_with("answer.wav"));
    let r = call(&rpc, "bragi_speak", json!({"session": session, "save": "answer.wav"})).await;
    assert_eq!(r["isError"], true, "an existing file is not replaced: {r}");
    let r = call(&rpc, "bragi_speak", json!({"text": "x", "save": "../escape.wav"})).await;
    assert_eq!(r["isError"], true, "{r}");
}
