//! The SV5 part of the desktop scenario: Settings, Your voices, against the demo node's stand-in
//! for Ymir's `/ymir/voices/1` (owner-only, in memory). Record (the stand-in microphone), the
//! transcript, a name and consent, then list, preview, rename, disable, enable and delete.
//! Nothing leaves the machine, and no real node is touched.

use super::stored_voices::Mode;
use super::*;

fn e<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn voices(v: &BragiView) -> usize {
    v.voices.list.as_ref().map_or(0, |l| l.voices.len())
}

pub(super) async fn run(this: &WeakEntity<BragiView>, cx: &mut gpui::AsyncApp, pause: Duration) -> Result<(), String> {
    let step = |name: &str| println!("bragi-scenario: {name}");
    let shot = async |cx: &mut gpui::AsyncApp, name: &str| {
        println!("bragi-scenario: screenshot {name}");
        cx.background_executor().timer(pause).await;
    };
    this.update(cx, |v, cx| {
        if !v.settings_open {
            v.toggle_settings(cx);
        }
        v.open_stored_voices(true, cx);
    })
    .map_err(e)?;
    wait_for(this, cx, "the stored voices", |v| v.voices.list.as_ref().is_some_and(|l| l.ready())).await?;
    step("stored voices listed");
    shot(cx, "40-voices-empty").await;

    // Add: record a take (the stand-in microphone), what is said, a name, consent.
    this.update(cx, |v, cx| {
        v.voices_mode(Mode::Add, cx);
        v.voices_record(cx);
    })
    .map_err(e)?;
    cx.background_executor().timer(Duration::from_millis(1500)).await;
    shot(cx, "41-voice-recording").await;
    this.update(cx, |v, cx| {
        v.voices_record(cx);
        v.voice_text.update(cx, |i, cx| i.set_text("The quick brown fox jumps over the lazy dog.", cx));
        v.voice_name.update(cx, |i, cx| i.set_text("My voice", cx));
        v.voices.own_voice = true;
        cx.notify();
    })
    .map_err(e)?;
    wait_for(this, cx, "a usable clip", |v| v.voices.clip_note.as_ref().is_some_and(|(ok, _)| *ok)).await?;
    shot(cx, "42-voice-add").await;
    this.update(cx, |v, cx| v.voices_store(cx)).map_err(e)?;
    wait_for(this, cx, "the stored voice", |v| voices(v) == 1 && v.voices.mode == Mode::List).await?;
    step("voice stored");
    shot(cx, "43-voices-list").await;

    // Preview, rename, disable, enable (consent again), delete (asked first).
    let (id, name) = this
        .update(cx, |v, _| v.voices.list.as_ref().and_then(|l| l.voices.first()).map(|x| (x.id.clone(), x.name.clone())))
        .map_err(e)?
        .ok_or("no voice")?;
    this.update(cx, |v, cx| v.voices_preview(&id, &name, cx)).map_err(e)?;
    wait_for(this, cx, "the preview", |v| v.voices.note.as_deref().is_some_and(|n| n.starts_with("Playing"))).await?;
    step("voice previewed");
    shot(cx, "44-voice-preview").await;
    this.update(cx, |v, cx| {
        v.voices_mode(Mode::Rename(id.clone(), name.clone()), cx);
        v.voice_name.update(cx, |i, cx| i.set_text("Narrator", cx));
        v.voices_rename(cx);
    })
    .map_err(e)?;
    wait_for(this, cx, "the new name", |v| v.voices.list.as_ref().is_some_and(|l| l.voices.iter().any(|x| x.name == "Narrator"))).await?;
    this.update(cx, |v, cx| v.voices_disable(&id, cx)).map_err(e)?;
    wait_for(this, cx, "disabled", |v| v.voices.list.as_ref().is_some_and(|l| l.voices.iter().all(|x| !x.enabled))).await?;
    step("voice renamed and disabled");
    shot(cx, "45-voice-disabled").await;
    this.update(cx, |v, cx| {
        v.voices_mode(Mode::Enable(id.clone(), "Narrator".into()), cx);
        v.voices.own_voice = true;
        cx.notify();
    })
    .map_err(e)?;
    shot(cx, "46-voice-enable").await;
    this.update(cx, |v, cx| v.voices_enable(cx)).map_err(e)?;
    wait_for(this, cx, "enabled", |v| v.voices.list.as_ref().is_some_and(|l| l.voices.iter().all(|x| x.enabled))).await?;
    this.update(cx, |v, cx| v.voices_mode(Mode::Delete(id.clone(), "Narrator".into()), cx)).map_err(e)?;
    shot(cx, "47-voice-delete").await;
    this.update(cx, |v, cx| v.voices_delete(cx)).map_err(e)?;
    wait_for(this, cx, "deleted", |v| voices(v) == 0 && v.voices.mode == Mode::List).await?;
    step("voice deleted");
    this.update(cx, |v, cx| {
        v.open_stored_voices(false, cx);
        if v.settings_open {
            v.toggle_settings(cx);
        }
    })
    .map_err(e)?;
    Ok(())
}
