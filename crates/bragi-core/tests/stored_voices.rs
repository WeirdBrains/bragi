//! The clone-voice screen's core through `Core` over the real Weirdnet stack (the in-memory
//! transport) and the demo node's stand-in for Ymir's `/ymir/voices/1`: a linked device stores a
//! voice of the user's own, lists, renames, disables, enables, previews and deletes it. A device
//! that is not linked gets nothing. No real network, identity or Ymir node is touched.

mod common;

use bragi_core::stored_voices::NewStoredVoice;
use bragi_core::{Core, ErrorKind};
use common::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_linked_device_manages_its_stored_voices() {
    let tmp = tempfile::tempdir().unwrap();
    let unlinked = Core::start(
        bragi_core::demo::DemoNode::start(&tmp.path().join("d0"), std::time::Duration::from_millis(5))
            .await
            .unwrap()
            .app_config(&tmp.path().join("a0"), "not linked"),
    )
    .unwrap();
    assert_eq!(unlinked.stored_voices().await.unwrap_err().kind, ErrorKind::NotPaired);

    let (core, _demo) = linked(tmp.path()).await;
    let view = core.stored_voices().await.unwrap();
    assert!(view.ready(), "{view:?}");
    assert!(view.voices.is_empty());
    assert_eq!(view.consent_version, 1);
    assert!(view.consent_text.contains("my own voice"));
    assert_eq!((view.max_voices, view.max_reference_seconds), (32, 30));

    let clip = bragi_core::demo::tone_wav(3000, 220);
    let v = core
        .add_stored_voice(NewStoredVoice {
            name: "Me reading".into(),
            description: None,
            ref_text: Some("Once upon a time.".into()),
            audio: clip,
            own_voice: true,
            statement_version: view.consent_version,
        })
        .await
        .unwrap();
    assert!(v.enabled && v.has_ref_text);
    assert_eq!(core.stored_voices().await.unwrap().voices, vec![v.clone()]);

    let v = core.rename_stored_voice(&v.id, "Me").await.unwrap();
    let v = core.edit_stored_voice(&v.id, Some("study".into()), None).await.unwrap();
    assert_eq!((v.name.as_str(), v.description.as_str()), ("Me", "study"));
    let spoken = core.preview_stored_voice("me", Some("Testing one two."), None).await.unwrap();
    assert!(bragi_core::audio::duration_ms(&spoken.audio).is_some());
    assert!(!core.disable_stored_voice("Me").await.unwrap().enabled);
    assert_eq!(core.preview_stored_voice("Me", None, None).await.unwrap_err().kind, ErrorKind::Refused);
    assert!(core.enable_stored_voice("Me", true, 1).await.unwrap().enabled);
    assert_eq!(core.delete_stored_voice("Me", true).await.unwrap(), "Me");
    assert!(core.stored_voices().await.unwrap().voices.is_empty());
}
