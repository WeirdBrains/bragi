//! Attachments: files that ride with a prompt. Text files go inline in the user's message (a
//! fenced block per file, named); the text is kept with the message so later turns, and other
//! devices, still see what the model saw. Images (PNG, JPEG, GIF, WebP) and audio (WAV, MP3) go as
//! content parts of the message (`image_url` with a data URL, `input_audio`) and are kept with it
//! the same way; they are small ones only, since they travel inside the request. Other binaries and
//! files too big for a message are refused with a clear error; bigger files need content roots
//! (`weirdnet-net` `content`), which the infer/2 request has no field for yet (LF-12).

use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use weirdnet_agent::{Content, ContentPart, Modalities};

use crate::error::{CoreError, ErrorKind, Result};

/// Largest attachment, in bytes of text.
pub const MAX_BYTES: usize = 256 * 1024;
/// Most attachments on one message.
pub const MAX_PER_MESSAGE: usize = 5;

/// Largest image attachment, in bytes of the file.
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
/// Largest audio attachment, in bytes of the file.
pub const MAX_AUDIO_BYTES: usize = 10 * 1024 * 1024;

/// An image or a sound attached to a message, base64 as the model gets it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Media {
    /// `mime` is `image/png`, `image/jpeg`, `image/gif` or `image/webp`.
    Image { mime: String, data: String },
    /// `format` is `wav` or `mp3`.
    Audio { format: String, data: String },
    /// A clip sampled into timestamped frames and maybe its soundtrack ([`crate::video`]). It goes
    /// to the model as plain image and audio parts; this only groups them for the chat.
    Video(crate::video::Sampled),
}

impl Media {
    /// What a model needs to read it.
    pub fn needs(&self) -> Modalities {
        match self {
            Media::Image { .. } => Modalities::VISION,
            Media::Audio { .. } => Modalities::AUDIO,
            // A clip that goes whole needs a model that reads video (it may not be marked for
            // images: qwen3-vl-8b on Ymir 0.24); its frames go only if the server turns it down.
            Media::Video(v) if v.whole.is_some() => Modalities::VIDEO,
            Media::Video(v) => {
                if v.audio.is_some() {
                    Modalities::VISION.union(Modalities::AUDIO)
                } else {
                    Modalities::VISION
                }
            }
        }
    }

    /// The content parts the model gets. A video is its leading line, then a `[00:07.5]` label
    /// and the image for each frame (with what was said before it, when the sound went as a
    /// transcript), then the soundtrack.
    fn parts(&self) -> Vec<ContentPart> {
        match self {
            Media::Image { mime, data } => vec![ContentPart::image(format!("data:{mime};base64,{data}"))],
            Media::Audio { format, data } => vec![ContentPart::audio(data.clone(), format.clone())],
            Media::Video(v) => {
                let mut parts = Vec::with_capacity(3 * v.frames.len() + 3);
                parts.push(ContentPart::text(v.summary.clone()));
                // A transcript's timed lines go between the frames, each before the first frame
                // at or after the time it was said, so the model reads sight and speech in order.
                let said = v.transcript.as_ref().filter(|t| !t.is_empty());
                let segs: Vec<_> = said.map(|t| t.segments.iter().filter(|s| !s.text.trim().is_empty()).collect()).unwrap_or_default();
                let mut next = 0;
                let mut said_until = |at: Option<u64>, parts: &mut Vec<ContentPart>| {
                    let start = next;
                    while next < segs.len() && at.is_none_or(|t| segs[next].start_ms < t) {
                        next += 1;
                    }
                    if next > start {
                        let lines: Vec<String> = segs[start..next].iter().map(|s| crate::video::ClipTranscript::line(s)).collect();
                        parts.push(ContentPart::text(lines.join("\n")));
                    }
                };
                for f in &v.frames {
                    said_until(Some(f.at_ms), &mut parts);
                    parts.push(ContentPart::text(crate::video::label(f.at_ms)));
                    parts.push(ContentPart::image(format!("data:{};base64,{}", f.mime, f.data)));
                }
                said_until(None, &mut parts);
                if let Some(t) = said.filter(|_| segs.is_empty()) {
                    parts.push(ContentPart::text(t.block()));
                }
                if let Some(wav) = &v.audio {
                    parts.push(ContentPart::audio(wav.clone(), "wav"));
                }
                parts
            }
        }
    }

    /// What it is, for messages: `image` or `audio`.
    pub fn kind(&self) -> &'static str {
        match self {
            Media::Image { .. } => "image",
            Media::Audio { .. } => "audio",
            Media::Video(_) => "video",
        }
    }
}

/// A file attached to a message: text in `text`, or an image or sound in `media` (then `text` is empty).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// The file's name, without a directory.
    pub name: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<Media>,
}

/// The kind of media in `bytes`, from its first bytes: `(image mime | audio format, is_image)`.
fn sniff(bytes: &[u8]) -> Option<(&'static str, bool)> {
    let riff = |kind: &[u8]| bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == kind;
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("image/png", true))
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("image/jpeg", true))
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(("image/gif", true))
    } else if riff(b"WEBP") {
        Some(("image/webp", true))
    } else if riff(b"WAVE") {
        Some(("wav", false))
    } else if bytes.starts_with(b"ID3") || (bytes.len() > 2 && bytes[0] == 0xFF && bytes[1] & 0xE0 == 0xE0 && bytes[1] & 0x06 != 0) {
        Some(("mp3", false))
    } else {
        None
    }
}

fn bad(msg: impl Into<String>) -> CoreError {
    CoreError::new(ErrorKind::BadRequest, msg)
}

/// A file name that is safe to show and to put in a prompt: no directories, no control characters.
pub(crate) fn clean_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let s: String = base.chars().filter(|c| !c.is_control()).take(80).collect();
    if s.trim().is_empty() { "attachment".into() } else { s }
}

impl Attachment {
    pub fn from_bytes(name: &str, bytes: &[u8]) -> Result<Self> {
        let name = clean_name(name);
        if let Some((what, image)) = sniff(bytes) {
            let max = if image { MAX_IMAGE_BYTES } else { MAX_AUDIO_BYTES };
            if bytes.len() > max {
                return Err(bad(format!(
                    "{name} is {} KiB; the most a message takes is {} KiB for {}",
                    bytes.len().div_ceil(1024),
                    max / 1024,
                    if image { "an image" } else { "audio" }
                )));
            }
            let data = STANDARD.encode(bytes);
            let media = if image { Media::Image { mime: what.into(), data } } else { Media::Audio { format: what.into(), data } };
            return Ok(Self { name, text: String::new(), media: Some(media) });
        }
        if bytes.len() > MAX_BYTES {
            return Err(bad(format!("{name} is {} KiB; the most a message takes is {} KiB of text", bytes.len().div_ceil(1024), MAX_BYTES / 1024)));
        }
        if bytes.contains(&0) {
            return Err(bad(format!(
                "{name} is not a text file (other binaries can't be attached; images are PNG, JPEG, GIF or WebP, audio is WAV or MP3)"
            )));
        }
        let text = String::from_utf8(bytes.to_vec()).map_err(|_| {
            bad(format!("{name} is not UTF-8 text (other binaries can't be attached; images are PNG, JPEG, GIF or WebP, audio is WAV or MP3)"))
        })?;
        Ok(Self { name, text, media: None })
    }

    /// How a shell names it: `notes.md (3 lines)`, `shot.png (image)`, `hi.wav (audio)`, and a
    /// clip with how it goes: `clip.mp4 (video, whole clip (12.5 MiB))`, `clip.mp4 (video, 6 frames)`.
    pub fn label(&self) -> String {
        match &self.media {
            Some(Media::Video(v)) => format!("{} (video, {})", self.name, v.send_label()),
            Some(m) => format!("{} ({})", self.name, m.kind()),
            None => format!("{} ({} lines)", self.name, self.text.lines().count()),
        }
    }

    /// A sampled clip as one attachment ([`crate::video::sample`]).
    pub fn from_video(name: &str, sampled: crate::video::Sampled) -> Self {
        Self { name: clean_name(name), text: String::new(), media: Some(Media::Video(sampled)) }
    }

    /// An attachment back from its parts (a shell hands them over as strings): `kind` is `image` or
    /// `audio`, `kind_type` the image's MIME type or the audio's format, `data` the base64. The
    /// same limits as [`from_bytes`](Self::from_bytes) apply.
    pub fn from_media(name: &str, kind: &str, kind_type: &str, data: &str) -> Result<Self> {
        let name = clean_name(name);
        if kind == "video" {
            // A sampled clip travels between shell and core as its JSON (`Sampled`).
            let sampled: crate::video::Sampled = serde_json::from_str(data).map_err(|_| bad(format!("{name} is not the video it was said to be")))?;
            if sampled.frames.is_empty() || sampled.frames.iter().any(|f| f.data.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4) {
                return Err(bad(format!("{name}: a video needs frames, each under {} KiB", MAX_IMAGE_BYTES / 1024)));
            }
            return Ok(Self::from_video(&name, sampled));
        }
        let bytes = STANDARD.decode(data).map_err(|_| bad(format!("{name}: the data is not base64")))?;
        let attached = Self::from_bytes(&name, &bytes)?;
        match (&attached.media, kind) {
            (Some(Media::Image { mime, .. }), "image") if mime == kind_type => Ok(attached),
            (Some(Media::Audio { format, .. }), "audio") if format == kind_type => Ok(attached),
            _ => Err(bad(format!("{name} is not the {kind} it was said to be"))),
        }
    }

    /// Reads `path` (at most [`MAX_BYTES`]) as an attachment. A folder is read with
    /// [`from_folder`](Self::from_folder).
    pub fn from_path(path: &Path) -> Result<Self> {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let meta = std::fs::metadata(path).map_err(|e| CoreError::new(ErrorKind::Storage, format!("{}: {e}", path.display())))?;
        if meta.is_dir() {
            return Self::from_folder(path);
        }
        if !meta.is_file() {
            return Err(bad(format!("{} is not a file", path.display())));
        }
        if meta.len() as usize > MAX_AUDIO_BYTES.max(MAX_IMAGE_BYTES) {
            return Err(bad(format!("{name} is {} KiB; that is more than a message takes", meta.len().div_ceil(1024))));
        }
        let bytes = std::fs::read(path).map_err(|e| CoreError::new(ErrorKind::Storage, format!("{}: {e}", path.display())))?;
        Self::from_bytes(&name, &bytes)
    }
}

impl Attachment {
    /// A folder as one text attachment named `name/`: the text files under it that git would
    /// track (`.gitignore` respected; binaries and likely secrets skipped), each under a
    /// `==> path <==` line, up to [`MAX_BYTES`] in all. Files that didn't fit are named at the end.
    pub fn from_folder(dir: &Path) -> Result<Self> {
        use crate::code::context::{Limits, gather};
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dir.display().to_string());
        let limits = Limits { max_files: 200, max_file_bytes: MAX_BYTES, max_total_bytes: MAX_BYTES - 4096 };
        let g = gather(dir, &[std::path::PathBuf::from(".")], limits)?;
        if g.files.is_empty() {
            return Err(bad(format!("{name}/ has no text files to attach")));
        }
        let mut text = String::new();
        for f in &g.files {
            text.push_str(&format!("==> {} <==\n{}{}\n", f.path, f.text, if f.text.ends_with('\n') { "" } else { "\n" }));
        }
        if !g.skipped.is_empty() {
            let names: Vec<String> = g.skipped.iter().take(20).map(|(p, why)| format!("{p} ({why})")).collect();
            let more = g.skipped.len().saturating_sub(names.len());
            text.push_str(&format!("[left out: {}{}]\n", names.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }));
        }
        Ok(Attachment { name: format!("{name}/"), text, media: None })
    }
}

/// The message the model gets: the text of [`render`], then each image or sound as a content part.
/// Plain text when nothing is media.
pub fn content(prompt: &str, attachments: &[Attachment]) -> Content {
    let text = render(prompt, attachments);
    let media: Vec<ContentPart> = attachments.iter().filter_map(|a| a.media.as_ref()).flat_map(Media::parts).collect();
    if media.is_empty() {
        return Content::Text(text);
    }
    let mut parts = Vec::with_capacity(media.len() + 1);
    if !text.is_empty() {
        parts.push(ContentPart::text(text));
    }
    parts.extend(media);
    Content::Parts(parts)
}

/// [`content`] with the clip sent whole (Native video V4): the video attachment that goes whole
/// ([`crate::video::Sampled::whole`]) becomes its leading line and one `video_url` part with
/// `data_url` (`data:video/...;base64,...`) instead of its frames and soundtrack. Other
/// attachments are as in [`content`].
pub fn content_whole(prompt: &str, attachments: &[Attachment], data_url: &str) -> Content {
    let text = render(prompt, attachments);
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(ContentPart::text(text));
    }
    let mut sent = false;
    for a in attachments {
        match &a.media {
            Some(Media::Video(v)) if v.whole.is_some() && !sent => {
                sent = true;
                parts.push(ContentPart::text(v.whole_summary(&a.name)));
                parts.push(ContentPart::video(data_url));
                if let Some(t) = v.transcript.as_ref().filter(|t| !t.is_empty()) {
                    parts.push(ContentPart::text(t.block()));
                }
            }
            Some(m) => parts.extend(m.parts()),
            None => {}
        }
    }
    Content::Parts(parts)
}

/// What a model needs to read `attachments`: text unless some are images or sound.
pub fn needs(attachments: &[Attachment]) -> Modalities {
    attachments.iter().filter_map(|a| a.media.as_ref()).fold(Modalities::TEXT, |n, m| n.union(m.needs()))
}

/// The message the model gets: each text attachment as a named, fenced block, then the prompt.
/// Images and sound are named in a line (`[attached image: name]`) and sent as parts by [`content`].
pub fn render(prompt: &str, attachments: &[Attachment]) -> String {
    if attachments.is_empty() {
        return prompt.to_string();
    }
    let mut out = String::new();
    for a in attachments {
        if let Some(m) = &a.media {
            out.push_str(&format!("[attached {}: {}]\n", m.kind(), a.name));
            continue;
        }
        // A fence longer than any run of backticks in the file, so the file can't close it.
        let longest = a.text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(longest.max(2) + 1);
        out.push_str(&format!("[attached file: {}]\n{fence}\n{}{}{fence}\n\n", a.name, a.text, if a.text.ends_with('\n') { "" } else { "\n" }));
    }
    out.push_str(prompt);
    out
}

/// Checks a list of attachments before a send.
pub fn check(attachments: &[Attachment]) -> Result<()> {
    if attachments.len() > MAX_PER_MESSAGE {
        return Err(bad(format!("at most {MAX_PER_MESSAGE} files per message")));
    }
    // A video is one attachment, and one per message: the frame budget is per request.
    if attachments.iter().filter(|a| matches!(a.media, Some(Media::Video(_)))).count() > 1 {
        return Err(bad("one video per message"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_taken_and_binaries_and_big_files_are_refused() {
        let a = Attachment::from_bytes("/home/me/notes.md", b"# hi\n").unwrap();
        assert_eq!(a.name, "notes.md");
        assert!(Attachment::from_bytes("x.png", &[0x89, b'P', 0, 1]).is_err(), "not a whole PNG header");
        assert!(Attachment::from_bytes("x.bin", &[0x80, 0x81, 0x82]).is_err());
        let big = vec![b'a'; MAX_BYTES + 1];
        assert!(Attachment::from_bytes("big.txt", &big).unwrap_err().message.contains("KiB"));
        assert_eq!(Attachment::from_bytes("\n\u{7}", b"x").unwrap().name, "attachment");
    }

    // A 1x1 PNG, and the first bytes of a WAV, an MP3 and a JPEG.
    const PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, b'I', b'H', b'D', b'R', 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1f, 0x15,
        0xc4, 0x89,
    ];
    fn wav() -> Vec<u8> {
        [b"RIFF".as_slice(), &[36, 0, 0, 0], b"WAVEfmt ", &[0; 16]].concat()
    }

    #[test]
    fn images_and_sound_become_content_parts_and_text_stays_text() {
        let img = Attachment::from_bytes("dir/shot.png", PNG).unwrap();
        assert_eq!((img.name.as_str(), img.text.as_str()), ("shot.png", ""));
        assert!(matches!(&img.media, Some(Media::Image { mime, .. }) if mime == "image/png"));
        let snd = Attachment::from_bytes("hi.wav", &wav()).unwrap();
        assert!(matches!(&snd.media, Some(Media::Audio { format, .. }) if format == "wav"));
        let mp3 = Attachment::from_bytes("a.mp3", b"ID3\x03\0\0\0\0\0\0").unwrap();
        assert!(matches!(&mp3.media, Some(Media::Audio { format, .. }) if format == "mp3"));
        assert!(matches!(Attachment::from_bytes("p.jpg", &[0xff, 0xd8, 0xff, 0xe0, 0]).unwrap().media, Some(Media::Image { .. })));

        let file = Attachment::from_bytes("n.txt", b"hello\n").unwrap();
        assert_eq!(needs(std::slice::from_ref(&file)), Modalities::TEXT);
        assert_eq!(content("hi", std::slice::from_ref(&file)), Content::Text(render("hi", std::slice::from_ref(&file))));

        let all = [file, img.clone(), snd];
        assert_eq!(needs(&all), Modalities::new(true, true));
        let Content::Parts(parts) = content("what is this?", &all) else { panic!("parts") };
        assert_eq!(parts.len(), 3, "text, image, audio");
        let ContentPart::Text { text } = &parts[0] else { panic!("text first") };
        assert!(
            text.contains("[attached file: n.txt]") && text.contains("[attached image: shot.png]") && text.contains("[attached audio: hi.wav]"),
            "{text}"
        );
        assert!(text.ends_with("what is this?"));
        let ContentPart::ImageUrl { image_url } = &parts[1] else { panic!("image") };
        assert!(image_url.url.starts_with("data:image/png;base64,iVBORw0KGgo"), "{}", image_url.url);
        assert!(matches!(&parts[2], ContentPart::InputAudio { input_audio } if input_audio.format == "wav" && !input_audio.data.is_empty()));
        assert!(Content::Parts(parts).check().is_ok());
        // Only media, no words.
        let Content::Parts(only) = content("", &[img]) else { panic!("parts") };
        assert_eq!(only.len(), 2);
    }

    #[test]
    fn big_media_is_refused() {
        let mut big = PNG.to_vec();
        big.resize(MAX_IMAGE_BYTES + 1, 0);
        assert!(Attachment::from_bytes("big.png", &big).unwrap_err().message.contains("image"));
        let mut big = wav();
        big.resize(MAX_AUDIO_BYTES + 1, 0);
        assert!(Attachment::from_bytes("big.wav", &big).unwrap_err().message.contains("audio"));
    }

    #[test]
    fn render_fences_the_file_so_it_cannot_close_the_fence() {
        let a = Attachment { name: "a.md".into(), text: "```rust\nfn main() {}\n```\n".into(), media: None };
        let r = render("what is this?", std::slice::from_ref(&a));
        assert!(r.starts_with("[attached file: a.md]\n````\n```rust"), "{r}");
        assert!(r.ends_with("````\n\nwhat is this?"), "{r}");
        assert_eq!(render("hi", &[]), "hi");
    }

    #[test]
    fn a_folder_attaches_as_one_text_file_respecting_gitignore() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("proj");
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        std::fs::write(root.join(".gitignore"), "out/\n").unwrap();
        std::fs::create_dir_all(root.join("out")).unwrap();
        std::fs::write(root.join("out/junk.txt"), "junk").unwrap();
        std::fs::write(root.join("src/a.rs"), "fn a() {}\n").unwrap();
        std::fs::write(root.join("src/deep/b.rs"), "fn b() {}").unwrap();
        std::fs::write(root.join(".env"), "TOKEN=x").unwrap();
        std::fs::write(root.join("blob.bin"), [0u8, 1]).unwrap();
        let a = Attachment::from_path(&root).unwrap();
        assert_eq!(a.name, "proj/");
        assert!(a.media.is_none());
        assert!(a.text.contains("==> src/a.rs <==\nfn a() {}\n") && a.text.contains("==> src/deep/b.rs <==\nfn b() {}\n"), "{}", a.text);
        assert!(!a.text.contains("junk") && !a.text.contains("TOKEN"));
        assert!(a.text.contains("blob.bin (binary)"), "{}", a.text);
        assert!(a.text.len() <= MAX_BYTES);
        let empty = d.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(Attachment::from_path(&empty).unwrap_err().message.contains("no text files"));
    }

    #[test]
    fn a_transcript_goes_between_the_frames_or_after_them_untimed_and_beside_a_whole_clip() {
        use crate::video::{ClipTranscript, Sampled, VideoFrame};
        use crate::voice::Segment;
        let frame = |at_ms| VideoFrame { at_ms, mime: "image/jpeg".into(), data: "AAAA".into() };
        let seg = |start_ms, text: &str| Segment { start_ms, end_ms: start_ms + 500, text: text.into() };
        let mut v = Sampled {
            summary: "Video \"t.mp4\", 00:06, 3 frames sampled, sound as a transcript.".into(),
            duration_ms: 6_000,
            frames: vec![frame(0), frame(2_000), frame(4_000)],
            audio: None,
            clip: None,
            stored: None,
            whole: None,
            transcript: Some(Box::new(ClipTranscript {
                model: "w".into(),
                text: "hi there bye".into(),
                segments: vec![seg(0, "hi"), seg(1_000, "there"), seg(2_000, " "), seg(5_000, "bye")],
            })),
        };
        let texts = |v: &Sampled| -> Vec<String> {
            Media::Video(v.clone())
                .parts()
                .iter()
                .map(|p| serde_json::to_value(p).unwrap()["text"].as_str().unwrap_or("<media>").to_string())
                .collect()
        };
        assert_eq!(
            texts(&v),
            [
                v.summary.as_str(),
                "[00:00.0]",
                "<media>",
                "[00:00.0] said: hi\n[00:01.0] said: there",
                "[00:02.0]",
                "<media>",
                "[00:04.0]",
                "<media>",
                "[00:05.0] said: bye"
            ]
        );
        // Untimed: the text after the frames. Nothing said: nothing added.
        v.transcript.as_mut().unwrap().segments.clear();
        assert_eq!(texts(&v).last().unwrap(), "Said in the clip: hi there bye");
        v.transcript.as_mut().unwrap().text = "  ".into();
        assert_eq!(texts(&v).len(), 7);
        // Beside a whole clip, as one block.
        v.transcript = Some(Box::new(ClipTranscript { model: "w".into(), text: "hi".into(), segments: vec![seg(1_500, "hi")] }));
        v.whole = Some(crate::video::Whole { mime: "video/mp4".into(), bytes: 4, max_request_bytes: 1 << 20 });
        let c = content_whole("what?", &[Attachment::from_video("t.mp4", v)], "data:video/mp4;base64,AQIDBA==");
        let json = serde_json::to_string(&c).unwrap();
        assert!(json.contains("Said in the clip:\\n[00:01.5] said: hi"), "{json}");
    }

    #[test]
    fn a_whole_clip_goes_as_one_video_part_beside_the_other_attachments() {
        let frames = vec![crate::video::VideoFrame { at_ms: 0, mime: "image/jpeg".into(), data: "AAAA".into() }; 3];
        let v = crate::video::Sampled {
            summary: "Video \"c.mp4\", 00:10, 3 frames sampled, with sound.".into(),
            duration_ms: 10_000,
            frames,
            audio: Some("UklGRg==".into()),
            clip: None,
            stored: None,
            whole: Some(crate::video::Whole { mime: "video/mp4".into(), bytes: 4, max_request_bytes: 1 << 20 }),
            transcript: None,
        };
        let clip = Attachment::from_video("c.mp4", v);
        let notes = Attachment::from_bytes("notes.md", b"# hi\n").unwrap();
        let img = Attachment::from_bytes("shot.png", PNG).unwrap();
        assert_eq!(clip.label(), "c.mp4 (video, whole clip (4 bytes))");
        let url = "data:video/mp4;base64,AQIDBA==";
        let Content::Parts(parts) = content_whole("what?", &[notes, clip.clone(), img], url) else { panic!("parts") };
        let videos: Vec<_> = parts.iter().filter(|p| matches!(p, ContentPart::VideoUrl { .. })).collect();
        assert_eq!(videos, vec![&ContentPart::video(url)]);
        assert_eq!(parts.iter().filter(|p| matches!(p, ContentPart::ImageUrl { .. })).count(), 1, "the picture, not the frames");
        assert!(!parts.iter().any(|p| matches!(p, ContentPart::InputAudio { .. })), "the sound is in the clip");
        assert!(matches!(&parts[0], ContentPart::Text { text } if text.contains("[attached file: notes.md]") && text.ends_with("what?")));
        assert!(parts.iter().any(|p| matches!(p, ContentPart::Text { text } if text == "Video \"c.mp4\", 00:10, sent whole.")));
        assert!(Content::Parts(parts.clone()).check().is_ok(), "a data:video URL passes weirdnet-agent's check");
        let needs = parts.iter().fold(Modalities::TEXT, |n, p| n.union(p.needs()));
        assert!(needs.video && needs.vision);
        // A clip that goes whole asks only for a model that reads video.
        assert_eq!(clip.media.as_ref().unwrap().needs(), Modalities::VIDEO);
        // The frames version is unchanged.
        let Content::Parts(frames) = content("what?", &[clip]) else { panic!("parts") };
        assert_eq!(frames.iter().filter(|p| matches!(p, ContentPart::ImageUrl { .. })).count(), 3);
        assert!(!frames.iter().any(|p| matches!(p, ContentPart::VideoUrl { .. })));
    }
}
