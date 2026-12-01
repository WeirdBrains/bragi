//! Video attachments, phase 1 of `docs/design/video.md` (LF-43, V1): a clip becomes a short list of
//! timestamped frames plus, when the model can take it, its soundtrack. The frames and sound travel as
//! the image and audio parts that already exist, so storage, sync and routing don't change;
//! [`crate::Media::Video`] only groups them so a shell can draw one video instead of N pictures.
//!
//! **There is no default frame count, frame size or soundtrack length.** The plan comes from the
//! limits the model reports ([`ModelLimits`], from Ymir's catalog) and the user's own per-model
//! override for limits nobody reported. When the limits needed to plan are missing, sampling is
//! refused with a message that names them ([`Refusal`]); single images keep working.
//!
//! Decoding is behind [`FrameSource`]: [`FfmpegCli`] runs a bundled or installed `ffmpeg`/`ffprobe`
//! in a child process (`-protocol_whitelist file,pipe`, a time limit, killed on timeout), and the
//! tests use [`FakeSource`]. The generic half of this module (probe, `FrameSource`, the planner and
//! the hardened ffmpeg runner) is meant for a `weirdnet-media` crate; it lives here, marked as such,
//! until the Weirdnet lead publishes one.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

pub use weirdnet_agent::MediaLimits;

use crate::error::{CoreError, ErrorKind, Result};

/// Tokens one frame is counted at for a model that reads video itself but reports no image cost
/// ([`ModelLimits::for_video_model`]): about a 448-pixel frame for the Qwen-VL family (32-pixel
/// merged patches, 14 x 14 = 196) with room to spare. Ymir 0.25 reports the real cost.
pub const VIDEO_FRAME_TOKENS: u32 = 256;
/// Longest edge, in pixels, of the frames sampled for such a model.
pub const VIDEO_FRAME_EDGE: u32 = 448;
/// Largest clip read from disk. A limit on what is *read*; what travels is bounded by the plan.
pub const MAX_CLIP_BYTES: u64 = 500 * 1024 * 1024;
/// Largest clip copied into its message for linked devices ([`VideoPrefs::store_clip`]). Larger
/// clips keep only the path; the other devices show the frames and say the clip isn't there.
pub const MAX_STORED_CLIP_BYTES: u64 = 25 * 1024 * 1024;
/// Longest clip, in milliseconds (10 minutes).
pub const MAX_CLIP_MS: u64 = 10 * 60 * 1000;
/// Scene changes closer than this to a frame already chosen are the same moment (hybrid mode).
const DEDUP_MS: u64 = 250;
/// JPEG quality for frames, as ffmpeg's `-q:v` (2 best .. 31 worst); about quality 80.
const JPEG_Q: &str = "4";

fn bad(msg: impl Into<String>) -> CoreError {
    CoreError::new(ErrorKind::BadRequest, msg)
}

fn unavailable(msg: impl Into<String>) -> CoreError {
    CoreError::new(ErrorKind::Unavailable, msg)
}

/// What a model can take for video: its context window (catalog/1 `context`) and its media and
/// request limits (`weirdnet-agent` [`MediaLimits`], catalog/1 `limits`), as reported or as the
/// user set them for that model. Every field is **absent when unknown**; nothing is ever filled
/// with a guess. Stored per model in `video-limits.json` with the `MediaLimits` field names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLimits {
    /// The context window a request must fit, in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u32>,
    #[serde(flatten)]
    pub media: MediaLimits,
}

fn lower(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

impl ModelLimits {
    pub fn new(context_tokens: Option<u32>, media: MediaLimits) -> Self {
        Self { context_tokens, media }
    }

    /// The reported limits with the user's override: the override fills what wasn't reported and
    /// may tighten what was, never loosen it ([`MediaLimits::tightest`]: fewer images, a smaller
    /// edge, higher token costs, fewer bytes).
    pub fn with_override(self, user: &ModelLimits) -> ModelLimits {
        ModelLimits { context_tokens: lower(self.context_tokens, user.context_tokens), media: self.media.tightest(user.media) }
    }

    /// Nothing known at all.
    pub fn is_unknown(&self) -> bool {
        self.context_tokens.is_none() && self.media.is_unknown()
    }

    /// What planning frames needs and is not known, in words for the user.
    pub fn missing(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.media.image_tokens.is_none() && self.media.image_patch.is_none() {
            out.push("image cost");
        }
        if self.context_tokens.is_none() {
            out.push("context size");
        }
        out
    }

    /// The image cost is neither reported nor set: what [`for_video_model`](Self::for_video_model)
    /// fills in for a model that reads video itself.
    pub fn image_cost_unknown(&self) -> bool {
        self.media.image_tokens.is_none() && self.media.image_patch.is_none()
    }

    /// For a model that reads video itself (`video`) and reports its video limits, but whose image
    /// cost nobody reported (a video model is often not marked for images, so Ymir before 0.25
    /// reports no `image_tokens` for it): its frames are sized from its video limits instead of
    /// refusing. Each frame is taken at
    /// [`VIDEO_FRAME_EDGE`] pixels on its longer edge (or the model's smaller edge) and counted at
    /// [`VIDEO_FRAME_TOKENS`] tokens, and no more frames than the model reads from a whole clip
    /// (`video_frames_per_minute` over `video_max_seconds`) are sent. Anything reported or set by
    /// the user is kept as is; a model that doesn't read video is unchanged.
    pub fn for_video_model(self, video: bool) -> ModelLimits {
        let m = &self.media;
        let video_limits = m.video_max_seconds.is_some() || m.video_frames_per_minute.is_some();
        if !video || !video_limits || !self.image_cost_unknown() {
            return self;
        }
        let mut out = self;
        out.media.image_tokens = Some(VIDEO_FRAME_TOKENS);
        out.media.image_edge = lower(out.media.image_edge, Some(VIDEO_FRAME_EDGE));
        if let (None, Some(per_min), Some(secs)) = (out.media.max_images, out.media.video_frames_per_minute, out.media.video_max_seconds) {
            let n = (u64::from(per_min) * u64::from(secs)).div_ceil(60).clamp(1, u64::from(u32::MAX));
            out.media.max_images = Some(n as u32);
        }
        out
    }
}

/// The fields a user can set for a model, as typed in the shells (`context=8192 image_tokens=256`),
/// with what each one means.
pub const OVERRIDE_KEYS: &[(&str, &str)] = &[
    ("context", "context tokens a request must fit"),
    ("image_tokens", "tokens one image costs (or at most, with image_patch)"),
    ("image_patch", "pixels per side of one image token patch"),
    ("image_edge", "longest image side the model reads, in pixels"),
    ("max_images", "images one request may carry"),
    ("audio_seconds", "longest sound one request may carry"),
    ("audio_tokens_per_minute", "tokens one minute of sound costs"),
    ("max_request_bytes", "largest request the server takes, in bytes"),
    ("video_seconds", "longest clip the model takes whole, in seconds"),
    ("video_bytes", "largest clip the model takes whole, in bytes"),
    ("video_frames_per_minute", "frames per minute the model reads from a whole clip"),
];

impl ModelLimits {
    /// The known fields as `(key, value)`, keys from [`OVERRIDE_KEYS`].
    pub fn fields(&self) -> Vec<(&'static str, u64)> {
        let m = &self.media;
        let all = [
            ("context", self.context_tokens.map(u64::from)),
            ("image_tokens", m.image_tokens.map(u64::from)),
            ("image_patch", m.image_patch.map(u64::from)),
            ("image_edge", m.image_edge.map(u64::from)),
            ("max_images", m.max_images.map(u64::from)),
            ("audio_seconds", m.audio_max_seconds.map(u64::from)),
            ("audio_tokens_per_minute", m.audio_tokens_per_minute.map(u64::from)),
            ("max_request_bytes", m.max_request_bytes),
            ("video_seconds", m.video_max_seconds.map(u64::from)),
            ("video_bytes", m.video_max_bytes),
            ("video_frames_per_minute", m.video_frames_per_minute.map(u64::from)),
        ];
        all.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))).collect()
    }

    /// As the shells' editor text: `context=8192 image_tokens=256`; empty when nothing is known.
    pub fn to_text(&self) -> String {
        self.fields().iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
    }

    /// In words: `context 8192, image_tokens 256`, or `nothing`.
    pub fn describe(&self) -> String {
        let f = self.fields();
        if f.is_empty() { "nothing".into() } else { f.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ") }
    }

    /// Parses the editor text: `key=value` pairs separated by spaces or commas, keys from
    /// [`OVERRIDE_KEYS`], whole numbers above zero. Empty text is an empty override (clears it).
    pub fn parse(text: &str) -> Result<ModelLimits> {
        let mut out = ModelLimits::default();
        for pair in text.split(|c: char| c.is_whitespace() || c == ',').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').ok_or_else(|| bad(format!("`{pair}` isn't key=value (keys: {})", keys())))?;
            let n: u64 = v.trim().parse().ok().filter(|n| *n > 0).ok_or_else(|| bad(format!("{k} must be a whole number above 0")))?;
            let small = || u32::try_from(n).map_err(|_| bad(format!("{k} is too large")));
            let m = &mut out.media;
            match k.trim() {
                "context" => out.context_tokens = Some(small()?),
                "image_tokens" => m.image_tokens = Some(small()?),
                "image_patch" => m.image_patch = Some(small()?),
                "image_edge" => m.image_edge = Some(small()?),
                "max_images" => m.max_images = Some(small()?),
                "audio_seconds" => m.audio_max_seconds = Some(small()?),
                "audio_tokens_per_minute" => m.audio_tokens_per_minute = Some(small()?),
                "max_request_bytes" => m.max_request_bytes = Some(n),
                "video_seconds" => m.video_max_seconds = Some(small()?),
                "video_bytes" => m.video_max_bytes = Some(n),
                "video_frames_per_minute" => m.video_frames_per_minute = Some(small()?),
                other => return Err(bad(format!("no limit `{other}` (keys: {})", keys()))),
            }
        }
        Ok(out)
    }
}

fn keys() -> String {
    OVERRIDE_KEYS.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", ")
}

/// A model's video limits for the shells' chip and settings: what is reported (by the pool or
/// the endpoint), what the user set, and what a clip is planned with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitsView {
    pub model: String,
    pub reported: ModelLimits,
    pub user: ModelLimits,
    pub effective: ModelLimits,
    /// The model reads video itself (catalog/1 `inputs.video`, or an endpoint's `/v1/models`
    /// `weirdnet.video`), so a clip may go whole (V4, [`whole_clip`]).
    pub video: bool,
}

impl LimitsView {
    pub fn new(model: impl Into<String>, reported: ModelLimits, user: ModelLimits) -> Self {
        Self { model: model.into(), effective: reported.with_override(&user), reported, user, video: false }
    }

    /// With whether the model reads video itself: then a missing image cost is estimated from its
    /// video limits ([`ModelLimits::for_video_model`]) rather than blocking video.
    pub fn with_video(mut self, video: bool) -> Self {
        self.video = video;
        self.effective = self.reported.with_override(&self.user).for_video_model(video);
        self
    }

    /// The image cost is the estimate for a video model, not a reported or user number.
    pub fn estimated(&self) -> bool {
        self.effective != self.reported.with_override(&self.user)
    }

    /// What the chip says about sending clips whole: empty for a model that doesn't read video,
    /// else the limits a whole clip must fit, or which of them are missing (then clips go as frames).
    pub fn whole_note(&self) -> String {
        if !self.video {
            return String::new();
        }
        let m = &self.effective.media;
        match (m.video_max_seconds, m.video_max_bytes) {
            (Some(s), Some(b)) => format!(" · whole clips up to {s} s and {}", size_label(b)),
            (s, b) => {
                let mut missing = Vec::new();
                if s.is_none() {
                    missing.push("video_seconds");
                }
                if b.is_none() {
                    missing.push("video_bytes");
                }
                format!(
                    " · reads video, but its {} {} reported: clips go as frames",
                    join_and(&missing),
                    if missing.len() == 1 { "isn't" } else { "aren't" }
                )
            }
        }
    }

    /// Whether a clip can be planned for this model.
    pub fn ready(&self) -> bool {
        self.effective.missing().is_empty()
    }

    /// The one-line chip: `video ready (context 32768, image_tokens 256 · yours: image_tokens)`
    /// or `video needs image cost: set limits for gemma`.
    pub fn chip(&self) -> String {
        let yours = self.user.fields();
        let yours =
            if yours.is_empty() { String::new() } else { format!(" · yours: {}", yours.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", ")) };
        let whole = self.whole_note();
        let estimated = if self.estimated() { " · frame cost estimated" } else { "" };
        if self.ready() {
            format!("video ready ({}{yours}{estimated}){whole}", self.effective.describe())
        } else {
            format!("video needs {}: set limits for {}{yours}{whole}", join_and(&self.effective.missing()), self.model)
        }
    }

    /// Saving `user` would loosen nothing: a value above a reported one is ignored when planning
    /// (the override only tightens), so the shells say which ones.
    pub fn ignored(&self, user: &ModelLimits) -> Vec<&'static str> {
        let after = self.reported.with_override(user).fields();
        user.fields().into_iter().filter(|(k, v)| after.iter().any(|(a, av)| a == k && av != v)).map(|(k, _)| k).collect()
    }
}

/// Why a clip can't be sampled for this model, in words a shell shows as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The limits needed to plan frames aren't reported and the user hasn't set them.
    MissingLimits { model: String, missing: Vec<&'static str> },
    /// The model has room for fewer than two frames of a clip longer than a couple of seconds.
    NoRoom { model: String, frames: u32 },
}

impl Refusal {
    pub fn message(&self) -> String {
        match self {
            Refusal::MissingLimits { model, missing } => format!(
                "{model}'s {} {} reported, so Bragi can't size the frames for it. Images alone still work. \
                 Set limits for this model (context tokens, tokens per image, max images) to attach video.",
                join_and(missing),
                if missing.len() == 1 { "isn't" } else { "aren't" }
            ),
            Refusal::NoRoom { model, frames } => format!(
                "{model} has room for only {frames} frame{} of this clip. Pick a model with a longer context, a shorter clip, or a trimmed range.",
                if *frames == 1 { "" } else { "s" }
            ),
        }
    }

    pub fn into_error(self) -> CoreError {
        bad(self.message())
    }
}

fn join_and(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [a] => (*a).to_string(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// The user's explicit per-model limits for models that don't report them, kept on this device
/// (`video.limits.<model>`). Shown in the attach chip as a user setting, never used as a default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitOverrides(pub BTreeMap<String, ModelLimits>);

impl LimitOverrides {
    /// The overrides in `path`; none when the file isn't there.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| CoreError::new(ErrorKind::Storage, format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(CoreError::new(ErrorKind::Storage, format!("{}: {e}", path.display()))),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| CoreError::new(ErrorKind::Other, e.to_string()))?;
        crate::files::write_atomic(path, &bytes)
    }

    pub fn get(&self, model: &str) -> ModelLimits {
        self.0.get(model).copied().unwrap_or_default()
    }

    /// Sets (or with all fields empty, clears) the override for `model`.
    pub fn set(&mut self, model: &str, limits: ModelLimits) {
        if limits.is_unknown() {
            self.0.remove(model);
        } else {
            self.0.insert(model.to_string(), limits);
        }
    }
}

/// How the frame times are chosen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// As many evenly spaced frames as the budget allows.
    #[default]
    Uniform,
    /// Frames at scene changes, topped up uniformly.
    Scene,
    /// A uniform backbone with half the budget, scene changes with the rest.
    Hybrid,
}

/// What happens to the soundtrack.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioPref {
    /// As audio when the model takes it, else a transcript when the pool can make one.
    #[default]
    Auto,
    Transcript,
    Off,
}

/// The user's video preferences. None of them sets a frame count or size; they only narrow what the
/// model's limits allow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoPrefs {
    #[serde(default)]
    pub mode: Mode,
    /// A ceiling in frames per second.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f32>,
    /// May only lower the model's limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_frames: Option<u32>,
    /// The scene detector's threshold (a detector setting, not a count).
    #[serde(default = "scene_threshold")]
    pub scene_threshold: f32,
    /// May only lower the model's size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_edge: Option<u32>,
    #[serde(default)]
    pub audio: AudioPref,
    /// Start and end in milliseconds; the whole clip when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<(u64, u64)>,
    /// Keep the clip itself with the message for playback.
    #[serde(default = "yes")]
    pub keep_original: bool,
    /// Also copy the clip into the message (up to [`MAX_STORED_CLIP_BYTES`]) so linked devices can
    /// play it; it syncs and is deleted with the message. Off unless the user turns it on, and only
    /// with `keep_original`.
    #[serde(default)]
    pub store_clip: bool,
}

fn scene_threshold() -> f32 {
    0.3
}

fn yes() -> bool {
    true
}

impl Default for VideoPrefs {
    fn default() -> Self {
        Self {
            mode: Mode::Uniform,
            fps: None,
            max_frames: None,
            scene_threshold: scene_threshold(),
            max_edge: None,
            audio: AudioPref::Auto,
            range: None,
            keep_original: true,
            store_clip: false,
        }
    }
}

/// What a probe of the clip found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Probe {
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    /// Frames per second, when the container says.
    pub fps: Option<f32>,
    pub has_audio: bool,
}

impl Probe {
    /// The time of the clip's last decodable frame: one frame before its end (the container's
    /// rate, else 100 ms). A seek after it finds no frame, so planned frames stop there.
    pub fn last_frame_ms(&self) -> u64 {
        let frame = self.fps.filter(|f| *f > 0.0).map_or(100, |f| (1000.0 / f64::from(f)).ceil() as u64);
        self.duration_ms.saturating_sub(frame)
    }
}

/// ffmpeg decoded nothing at `at_ms` (a seek past the last frame, or a damaged stretch).
pub fn no_frame(name: &str, at_ms: u64) -> CoreError {
    bad(format!("ffmpeg returned no frame of {name} at {}; the clip may end early or be damaged there", label(at_ms)))
}

/// One decoded frame, encoded for the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// A decoder. `FfmpegCli` on desktops; platform decoders on phones; [`FakeSource`] in tests.
/// (To move to `weirdnet-media`.)
pub trait FrameSource {
    fn probe(&self) -> Result<Probe>;
    /// The frame at `at_ms`, scaled to fit `width` x `height`.
    fn frame_at(&self, at_ms: u64, width: u32, height: u32) -> Result<Frame>;
    /// Scene changes above `threshold` as `(ms, score)`, in time order.
    fn scenes(&self, threshold: f32) -> Result<Vec<(u64, f32)>>;
    /// The soundtrack from `start_ms` for `len_ms`, as mono 16 kHz WAV.
    fn audio(&self, start_ms: u64, len_ms: u64) -> Result<Vec<u8>>;
}

/// The frame budget for one clip: how many frames, how large, and how much sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub frames: u32,
    /// The size frames are scaled to (aspect kept, even sizes).
    pub width: u32,
    pub height: u32,
    /// What one frame costs, in tokens.
    pub frame_tokens: u32,
    /// Milliseconds of soundtrack to send as audio; `None` sends none.
    pub audio_ms: Option<u64>,
}

/// What the budget needs to know about the clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clip {
    /// The length of the chosen range.
    pub len_ms: u64,
    pub width: u32,
    pub height: u32,
    pub has_audio: bool,
}

/// Rough token count of `text`, for the budget.
fn text_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(4)
}

/// Video file extensions the attach paths hand to [`sample`] (the content is still probed; the
/// extension only picks the path).
pub const VIDEO_EXTENSIONS: &[&str] = &["mp4", "m4v", "mov", "webm", "mkv", "avi"];

/// Whether `path` names a video by its extension.
pub fn is_video_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| VIDEO_EXTENSIONS.iter().any(|v| v.eq_ignore_ascii_case(e)))
}

/// Tokens the prompt and `history` take, roughly, for `reserved` in [`sample`].
pub fn history_tokens<'a>(history: impl IntoIterator<Item = &'a str>) -> u32 {
    history.into_iter().map(text_tokens).sum::<u64>().min(u64::from(u32::MAX)) as u32
}

/// A frame's timestamp label, `[00:07.5]`.
pub fn label(ms: u64) -> String {
    let s = ms / 1000;
    format!("[{:02}:{:02}.{}]", s / 60, s % 60, (ms % 1000) / 100)
}

impl Budget {
    /// The budget for `clip` (the chosen range) for `model`, given its limits, the user's
    /// preferences, and `reserved` tokens kept for the prompt and history (a quarter of the context
    /// is kept for the reply on top). `audio_ok` says the model takes audio parts. Refuses when the
    /// limits that planning needs are missing.
    pub fn from_limits(
        model: &str,
        limits: &ModelLimits,
        prefs: &VideoPrefs,
        clip: Clip,
        reserved: u32,
        audio_ok: bool,
    ) -> std::result::Result<Budget, Refusal> {
        let media = &limits.media;
        // Frames at the model's own edge (or the user's smaller one), else the clip's size.
        let (width, height) = fit(clip.width, clip.height, lower(media.image_edge, prefs.max_edge));
        let (Some(context), Some(frame_tokens)) = (limits.context_tokens, media.image_cost(width, height)) else {
            return Err(Refusal::MissingLimits { model: model.to_string(), missing: limits.missing() });
        };
        // A quarter of the window stays free for the answer (a share of what the model reports,
        // not a frame count), and `reserved` for the prompt and the history.
        let mut room = u64::from(context).saturating_sub(u64::from(context) / 4).saturating_sub(u64::from(reserved));
        // The leading line about the clip.
        room = room.saturating_sub(text_tokens("Video \"a-long-file-name.mp4\", 00:00, 000 frames sampled, with sound."));
        // Sound as audio only when the model takes it and says how long and what it costs.
        let audio_ms = match (prefs.audio, audio_ok && clip.has_audio, media.audio_max_seconds, media.audio_tokens_per_minute) {
            (AudioPref::Auto, true, Some(max_s), Some(per_min)) => {
                let ms = clip.len_ms.min(u64::from(max_s) * 1000);
                // Leave at least half the room for frames: shorten the sound first.
                let ms = ms.min(room / 2 * 60_000 / u64::from(per_min.max(1)));
                (ms > 0).then_some(ms)
            }
            _ => None,
        };
        if let Some(cost) = audio_ms.and_then(|ms| media.audio_cost(ms)) {
            room = room.saturating_sub(cost);
        }
        let per_frame = u64::from(frame_tokens.max(1)) + text_tokens(&label(0));
        let mut frames = room / per_frame;
        if let Some(m) = media.max_images {
            frames = frames.min(u64::from(m));
        }
        if let Some(m) = prefs.max_frames {
            frames = frames.min(u64::from(m));
        }
        if let Some(fps) = prefs.fps.filter(|f| *f > 0.0) {
            frames = frames.min(((clip.len_ms as f64 / 1000.0) * f64::from(fps)).floor().max(1.0) as u64);
        }
        let frames = frames.min(u64::from(u32::MAX)) as u32;
        if frames == 0 || (frames < 2 && clip.len_ms > 2_000) {
            return Err(Refusal::NoRoom { model: model.to_string(), frames });
        }
        // No more frames than the model reads from the clip itself: its frames per minute over
        // the clip's length (at least one). 120 a minute is 8 frames for a 4 s clip.
        let frames = match media.video_frames_per_minute.filter(|f| *f > 0) {
            Some(per_min) => frames.min((u64::from(per_min) * clip.len_ms).div_ceil(60_000).clamp(1, u64::from(u32::MAX)) as u32),
            None => frames,
        };
        Ok(Budget { frames, width, height, frame_tokens, audio_ms })
    }
}

/// Evenly spread times inside `[start, end)`: the middle of each of `n` equal slices.
fn uniform(start: u64, end: u64, n: u32) -> Vec<u64> {
    let len = end.saturating_sub(start);
    if n == 0 || len == 0 {
        return if n == 0 { Vec::new() } else { vec![start] };
    }
    let n = u64::from(n).min(len);
    (0..n).map(|i| start + (2 * i + 1) * len / (2 * n)).collect()
}

/// Sorted, unique, inside `[start, end)`.
fn tidy(mut times: Vec<u64>, start: u64, end: u64) -> Vec<u64> {
    times.retain(|t| *t >= start && *t < end.max(start + 1));
    times.sort_unstable();
    times.dedup();
    times
}

/// Adds uniform times to `times` until it has `n`, skipping ones within [`DEDUP_MS`] of a chosen one.
fn top_up(mut times: Vec<u64>, start: u64, end: u64, n: u32) -> Vec<u64> {
    let mut k = n;
    while (times.len() as u32) < n && k <= n.saturating_mul(4).max(4) {
        for t in uniform(start, end, k) {
            if times.len() as u32 >= n {
                break;
            }
            if !times.iter().any(|c| c.abs_diff(t) < DEDUP_MS) {
                times.push(t);
            }
        }
        k += 1;
    }
    tidy(times, start, end)
}

/// The frame times for `range` with `n` frames. `scenes` are the detector's `(ms, score)` hits (only
/// used by `Scene` and `Hybrid`). Always sorted, unique and inside the range; never more than `n`.
pub fn plan_frames(mode: Mode, range: (u64, u64), n: u32, scenes: &[(u64, f32)]) -> Vec<u64> {
    let (start, end) = range;
    if n == 0 {
        return Vec::new();
    }
    let strongest = |k: usize, near: &[u64]| -> Vec<u64> {
        let mut hits: Vec<(u64, f32)> = scenes.iter().copied().filter(|(t, _)| *t > start && *t < end).collect();
        hits.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let mut out: Vec<u64> = Vec::new();
        for (t, _) in hits {
            if out.len() >= k {
                break;
            }
            if !out.iter().chain(near).any(|c| c.abs_diff(t) < DEDUP_MS) {
                out.push(t);
            }
        }
        out
    };
    let times = match mode {
        Mode::Uniform => uniform(start, end, n),
        Mode::Scene => {
            let mut t = vec![start];
            t.extend(strongest(n as usize - 1, &[start]));
            top_up(t, start, end, n)
        }
        Mode::Hybrid => {
            let backbone = uniform(start, end, n.div_ceil(2));
            let mut t = backbone.clone();
            t.extend(strongest((n as usize).saturating_sub(backbone.len()), &backbone));
            top_up(t, start, end, n)
        }
    };
    let mut times = tidy(times, start, end);
    times.truncate(n as usize);
    times
}

/// `w` x `h` scaled to fit `edge` on its longer side (even sizes, as encoders want); unchanged when
/// it fits already or there is no edge.
pub fn fit(w: u32, h: u32, edge: Option<u32>) -> (u32, u32) {
    let even = |x: u32| (x.max(2) / 2) * 2;
    match edge {
        Some(e) if w.max(h) > e && e > 0 => {
            let (w, h) = (u64::from(w), u64::from(h));
            let e = u64::from(e);
            if w >= h { (even(e as u32), even((h * e / w).max(2) as u32)) } else { (even((w * e / h).max(2) as u32), even(e as u32)) }
        }
        _ => (even(w), even(h)),
    }
}

/// One sampled frame, kept with the message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoFrame {
    pub at_ms: u64,
    pub mime: String,
    /// Base64.
    pub data: String,
}

/// What a clip became: what the model sees, grouped for the chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sampled {
    /// The leading line: `Video "name.mp4", 00:42, 6 frames sampled, with sound.`
    pub summary: String,
    pub duration_ms: u64,
    pub frames: Vec<VideoFrame>,
    /// The soundtrack as WAV (base64), when it goes as audio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<String>,
    /// The original clip on the device it was attached on (`keep_original`), for the player.
    /// Never sent to a model; on another device it is usually not there, and the player says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<PathBuf>,
    /// A copy of the clip kept with the message ([`VideoPrefs::store_clip`]), so a linked device
    /// can play it. Never sent to a model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored: Option<StoredClip>,
    /// Native video (V4): the clip goes to the model whole, as a `video_url` part, instead of the
    /// frames (decided at attach by [`whole_clip`]; the frames stay for the player, later turns
    /// and the fallback). Only the newest message's clip goes whole, read from `clip` (or the
    /// stored copy) when it is sent; when it isn't there any more, or the server refuses it, the
    /// frames go instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whole: Option<Whole>,
    /// What was said in the soundtrack, for a model that can't hear it (V5): made by the pool's
    /// or the endpoint's speech-to-text model when the sound doesn't go as audio, and sent as
    /// timed lines between the frames (and beside a whole clip), so sight and speech line up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<Box<ClipTranscript>>,
}

/// A clip's soundtrack as text ([`Sampled::transcript`]). Segment times are from the start of the
/// clip, like the frames' `at_ms`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ClipTranscript {
    /// The model that transcribed it.
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<crate::voice::Segment>,
}

impl ClipTranscript {
    /// One `[00:03.2] said: text` line for a segment.
    pub fn line(s: &crate::voice::Segment) -> String {
        format!("{} said: {}", label(s.start_ms), s.text.trim())
    }

    /// The whole transcript as text for a model: timed lines, or the untimed text.
    pub fn block(&self) -> String {
        let segs: Vec<_> = self.segments.iter().filter(|s| !s.text.trim().is_empty()).collect();
        if segs.is_empty() {
            return format!("Said in the clip: {}", self.text.trim());
        }
        let mut out = String::from("Said in the clip:");
        for s in segs {
            out.push('\n');
            out.push_str(&Self::line(s));
        }
        out
    }

    /// Nothing was said.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.segments.iter().all(|s| s.text.trim().is_empty())
    }
}

/// What a clip's leading line says once its sound goes as a transcript.
pub const SOUND_AS_TRANSCRIPT: &str = "sound as a transcript";

/// A clip's bytes stored with its message ([`VideoPrefs::store_clip`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredClip {
    /// The container's file extension (`mp4`, `webm`, …), one of the video extensions.
    pub ext: String,
    /// BLAKE3 of the bytes, hex: the name of the copy a device plays, and its check.
    pub hash: String,
    pub size: u64,
    /// The bytes, base64.
    pub data: String,
}

impl StoredClip {
    /// A copy of the clip at `path`: `None` when it isn't a video file or is over
    /// [`MAX_STORED_CLIP_BYTES`].
    pub fn read(path: &Path) -> Result<Option<StoredClip>> {
        use base64::Engine as _;
        let ext = match path.extension().and_then(|e| e.to_str()) {
            Some(e) if is_video_path(path) => e.to_ascii_lowercase(),
            _ => return Ok(None),
        };
        let storage = |e: std::io::Error| CoreError::new(ErrorKind::Storage, format!("{}: {e}", path.display()));
        if std::fs::metadata(path).map_err(storage)?.len() > MAX_STORED_CLIP_BYTES {
            return Ok(None);
        }
        let bytes = std::fs::read(path).map_err(storage)?;
        if bytes.len() as u64 > MAX_STORED_CLIP_BYTES {
            return Ok(None);
        }
        Ok(Some(StoredClip {
            ext,
            hash: blake3::hash(&bytes).to_hex().to_string(),
            size: bytes.len() as u64,
            data: base64::engine::general_purpose::STANDARD.encode(&bytes),
        }))
    }

    /// The file name its copy is played from: `<hash>.<ext>`, or `None` when the record is not
    /// one this device wrote the way it expects (it came from another device: checked, never trusted).
    pub fn file_name(&self) -> Option<String> {
        let ext_ok = VIDEO_EXTENSIONS.iter().any(|v| v.eq_ignore_ascii_case(&self.ext));
        let hash_ok = self.hash.len() == 64 && self.hash.bytes().all(|b| b.is_ascii_hexdigit());
        (ext_ok && hash_ok && self.size <= MAX_STORED_CLIP_BYTES)
            .then(|| format!("{}.{}", self.hash.to_ascii_lowercase(), self.ext.to_ascii_lowercase()))
    }

    /// Writes the copy into `dir` (once: a copy already there with the right size is reused) and
    /// returns its path. Refuses bytes that don't match the hash.
    pub fn materialize(&self, dir: &Path) -> Result<PathBuf> {
        use base64::Engine as _;
        let name = self.file_name().ok_or_else(|| bad("the stored clip is damaged"))?;
        let path = dir.join(name);
        if std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == self.size) {
            // Played again: the startup prune keeps what was played lately.
            if let Ok(f) = std::fs::File::options().append(true).open(&path) {
                let _ = f.set_modified(std::time::SystemTime::now());
            }
            return Ok(path);
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(&self.data).map_err(|_| bad("the stored clip is damaged (not base64)"))?;
        if bytes.len() as u64 != self.size || !blake3::hash(&bytes).to_hex().eq_ignore_ascii_case(&self.hash) {
            return Err(bad("the stored clip is damaged (its check doesn't match)"));
        }
        std::fs::create_dir_all(dir).map_err(|e| CoreError::new(ErrorKind::Storage, format!("{}: {e}", dir.display())))?;
        crate::files::write_atomic(&path, &bytes)?;
        Ok(path)
    }
}

impl Sampled {
    /// As JSON, the way a shell hands a sampled clip back ([`crate::Attachment::from_media`] with kind `video`).
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

fn clock(ms: u64) -> String {
    let s = ms / 1000;
    format!("{:02}:{:02}", s / 60, s % 60)
}

/// Samples the clip `name` read by `source` for `model`: probe, budget, plan, extract, label.
/// `reserved` is the tokens kept for the prompt, history and reply; `audio_ok` says the model takes
/// audio. Refusals come back as [`ErrorKind::BadRequest`] errors with the message to show.
pub fn sample(
    name: &str,
    source: &dyn FrameSource,
    model: &str,
    limits: &ModelLimits,
    prefs: &VideoPrefs,
    reserved: u32,
    audio_ok: bool,
) -> Result<Sampled> {
    let probe = source.probe()?;
    let (start, end, budget, times) = planned(name, &probe, model, limits, prefs, reserved, audio_ok, || match prefs.mode {
        Mode::Uniform => Ok(Vec::new()),
        Mode::Scene | Mode::Hybrid => source.scenes(prefs.scene_threshold),
    })?;
    let (w, h) = (budget.width, budget.height);
    let mut frames = Vec::with_capacity(times.len());
    for t in times {
        let f = source.frame_at(t, w, h)?;
        if f.bytes.len() > crate::attach::MAX_IMAGE_BYTES {
            return Err(bad(format!("a frame of {name} is over {} KiB; set a smaller frame size", crate::attach::MAX_IMAGE_BYTES / 1024)));
        }
        frames.push(VideoFrame { at_ms: t, mime: f.mime, data: STANDARD.encode(&f.bytes) });
    }
    let mut audio = match budget.audio_ms {
        Some(ms) => {
            let wav = source.audio(start, ms)?;
            (!wav.is_empty() && wav.len() <= crate::attach::MAX_AUDIO_BYTES).then(|| STANDARD.encode(&wav))
        }
        None => None,
    };
    // The request limit: drop frames evenly, then the sound, until it fits.
    if let Some(max) = limits.media.max_request_bytes {
        let size =
            |f: &[VideoFrame], a: &Option<String>| f.iter().map(|x| x.data.len() as u64).sum::<u64>() + a.as_ref().map_or(0, |a| a.len() as u64);
        while size(&frames, &audio) > max && frames.len() > 1 {
            let keep = frames.len() - 1;
            let picks = uniform(0, frames.len() as u64, keep as u32);
            frames = picks.into_iter().filter_map(|i| frames.get(i as usize).cloned()).collect();
        }
        if size(&frames, &audio) > max {
            audio = None;
        }
        if size(&frames, &audio) > max {
            return Err(bad(format!("even one frame of {name} is bigger than this pool takes in a request ({} KiB)", max / 1024)));
        }
    }
    let sound = if !probe.has_audio {
        "no sound"
    } else if audio.is_some() {
        "with sound"
    } else if prefs.audio == AudioPref::Off {
        "sound off"
    } else {
        "sound not included"
    };
    let n = frames.len();
    let summary = format!(
        "Video \"{}\", {}, {n} frame{} sampled, {sound}.",
        crate::attach::clean_name(name),
        clock(end - start),
        if n == 1 { "" } else { "s" }
    );
    Ok(Sampled { summary, duration_ms: probe.duration_ms, frames, audio, clip: None, stored: None, whole: None, transcript: None })
}

/// The range, budget and frame times [`sample`] works from.
#[allow(clippy::too_many_arguments)]
fn planned(
    name: &str,
    probe: &Probe,
    model: &str,
    limits: &ModelLimits,
    prefs: &VideoPrefs,
    reserved: u32,
    audio_ok: bool,
    scenes: impl FnOnce() -> Result<Vec<(u64, f32)>>,
) -> Result<(u64, u64, Budget, Vec<u64>)> {
    let (start, end) = clip_range(name, probe, prefs.range)?;
    let clip = Clip { len_ms: end - start, width: probe.width, height: probe.height, has_audio: probe.has_audio };
    let budget = Budget::from_limits(model, limits, prefs, clip, reserved, audio_ok).map_err(Refusal::into_error)?;
    let scenes = scenes()?;
    // Never after the last decodable frame: a seek there finds nothing.
    let last = probe.last_frame_ms().max(start);
    let times = plan_frames(prefs.mode, (start, end), budget.frames, &scenes).into_iter().map(|t| t.min(last)).collect();
    let times = tidy(times, start, end);
    Ok((start, end, budget, times))
}

/// What a platform decoder (Android's `MediaMetadataRetriever`, iOS's `AVAssetImageGenerator`) is
/// asked for: the frame times and size [`sample`] reads for this clip and model. The phone decodes
/// those frames itself and hands them back in a [`ProvidedSource`], so the plan is the core's on
/// every platform. Phones have no scene detector, so scene and hybrid plans are uniform there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FramePlan {
    pub times_ms: Vec<u64>,
    pub width: u32,
    pub height: u32,
    /// What one frame costs, in tokens.
    pub frame_tokens: u32,
}

/// The [`FramePlan`] for the clip `name` with `probe`, for `model` (refusals as in [`sample`]).
pub fn plan(name: &str, probe: &Probe, model: &str, limits: &ModelLimits, prefs: &VideoPrefs, reserved: u32) -> Result<FramePlan> {
    let prefs = phone_prefs(prefs);
    let (_, _, budget, times_ms) = planned(name, probe, model, limits, &prefs, reserved, false, || Ok(Vec::new()))?;
    Ok(FramePlan { times_ms, width: budget.width, height: budget.height, frame_tokens: budget.frame_tokens })
}

/// The settings a phone samples with: uniform spacing, since phones have no scene detector
/// (the plan and the sampling of its frames must agree).
pub fn phone_prefs(prefs: &VideoPrefs) -> VideoPrefs {
    VideoPrefs { mode: Mode::Uniform, ..prefs.clone() }
}

/// Frames a platform decoder already made for a [`FramePlan`] (phones), as a [`FrameSource`]:
/// `frame_at` answers with the frame nearest the time asked, at whatever size it was decoded (the
/// decoder was asked for the plan's). No scene changes and no soundtrack.
#[derive(Debug, Clone)]
pub struct ProvidedSource {
    pub probe: Probe,
    pub frames: Vec<(u64, Frame)>,
}

impl FrameSource for ProvidedSource {
    fn probe(&self) -> Result<Probe> {
        Ok(self.probe)
    }

    fn frame_at(&self, at_ms: u64, _width: u32, _height: u32) -> Result<Frame> {
        self.frames
            .iter()
            .min_by_key(|(t, _)| t.abs_diff(at_ms))
            .map(|(_, f)| f.clone())
            .ok_or_else(|| bad("the phone's decoder gave no frames for this clip"))
    }

    fn scenes(&self, _threshold: f32) -> Result<Vec<(u64, f32)>> {
        Ok(Vec::new())
    }

    fn audio(&self, _start_ms: u64, _len_ms: u64) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }
}

/// The part of the clip to read: the whole of it, or `range` clamped to it. Refuses clips with no
/// length, longer than [`MAX_CLIP_MS`], and empty or backwards ranges.
pub fn clip_range(name: &str, probe: &Probe, range: Option<(u64, u64)>) -> Result<(u64, u64)> {
    if probe.duration_ms == 0 {
        return Err(bad(format!("{name} has no length; it can't be read as a video")));
    }
    if probe.duration_ms > MAX_CLIP_MS {
        return Err(bad(format!("{name} is {}; the longest clip is {} (trim it)", clock(probe.duration_ms), clock(MAX_CLIP_MS))));
    }
    let (start, end) = match range {
        Some((s, e)) if s < e => (s.min(probe.duration_ms), e.min(probe.duration_ms)),
        Some(_) => return Err(bad("the clip's range ends before it starts")),
        None => (0, probe.duration_ms),
    };
    if end <= start {
        return Err(bad("the clip's range is empty"));
    }
    Ok((start, end))
}

/// The most frames one [`extract`] call returns (`bragi_video_frames`).
pub const MAX_TOOL_FRAMES: u32 = 64;
/// The most frame bytes (base64) one [`extract`] call returns: under the 64 MiB line Bragi's own
/// MCP client reads (`mcp_servers::MAX_STDIO_LINE`); clients on weirdnet-mcp's 4 MiB default ask
/// for fewer or smaller frames.
pub const MAX_TOOL_BYTES: u64 = 32 * 1024 * 1024;

/// Frames asked for by count rather than by a model's limits (`bragi_video_frames` without a
/// model). The count is the caller's: Bragi never picks one.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameRequest {
    pub count: u32,
    /// The longest side; `None` keeps the clip's size.
    pub max_edge: Option<u32>,
    pub mode: Mode,
    pub scene_threshold: f32,
    pub range: Option<(u64, u64)>,
}

impl FrameRequest {
    pub fn new(count: u32) -> Self {
        Self { count, max_edge: None, mode: Mode::Uniform, scene_threshold: scene_threshold(), range: None }
    }
}

/// `req.count` frames of the clip `name` read by `source`, planned like [`sample`]'s (uniform,
/// scene or hybrid, inside the range), each at most [`crate::attach::MAX_IMAGE_BYTES`] and all
/// together at most [`MAX_TOOL_BYTES`]. Returns the probe with them.
pub fn extract(name: &str, source: &dyn FrameSource, req: &FrameRequest) -> Result<(Probe, Vec<VideoFrame>)> {
    if req.count == 0 || req.count > MAX_TOOL_FRAMES {
        return Err(bad(format!("ask for 1 to {MAX_TOOL_FRAMES} frames")));
    }
    let probe = source.probe()?;
    let (start, end) = clip_range(name, &probe, req.range)?;
    let scenes = match req.mode {
        Mode::Uniform => Vec::new(),
        Mode::Scene | Mode::Hybrid => source.scenes(req.scene_threshold)?,
    };
    let (w, h) = fit(probe.width, probe.height, req.max_edge);
    let mut frames = Vec::new();
    let mut total = 0u64;
    let last = probe.last_frame_ms().max(start);
    let times = tidy(plan_frames(req.mode, (start, end), req.count, &scenes).into_iter().map(|t| t.min(last)).collect(), start, end);
    for t in times {
        let f = source.frame_at(t, w, h)?;
        if f.bytes.len() > crate::attach::MAX_IMAGE_BYTES {
            return Err(bad(format!("a frame of {name} is over {} KiB; ask for a smaller max_edge", crate::attach::MAX_IMAGE_BYTES / 1024)));
        }
        let data = STANDARD.encode(&f.bytes);
        total += data.len() as u64;
        if total > MAX_TOOL_BYTES {
            return Err(bad(format!("those frames come to over {} MiB; ask for fewer or a smaller max_edge", MAX_TOOL_BYTES >> 20)));
        }
        frames.push(VideoFrame { at_ms: t, mime: f.mime, data });
    }
    Ok((probe, frames))
}

/// A source with generated frames, for tests: no ffmpeg.
#[derive(Debug, Clone)]
pub struct FakeSource {
    pub probe: Probe,
    pub scenes: Vec<(u64, f32)>,
}

impl FakeSource {
    pub fn new(duration_ms: u64, has_audio: bool) -> Self {
        Self { probe: Probe { duration_ms, width: 1920, height: 1080, fps: Some(30.0), has_audio }, scenes: Vec::new() }
    }
}

impl FrameSource for FakeSource {
    fn probe(&self) -> Result<Probe> {
        Ok(self.probe)
    }

    fn frame_at(&self, at_ms: u64, width: u32, height: u32) -> Result<Frame> {
        // Like ffmpeg: nothing after the last frame.
        if at_ms > self.probe.last_frame_ms() {
            return Err(no_frame("the fake clip", at_ms));
        }
        let mut bytes = vec![0xFF, 0xD8, 0xFF];
        bytes.extend(format!("{at_ms}@{width}x{height}").into_bytes());
        Ok(Frame { mime: "image/jpeg".into(), bytes })
    }

    fn scenes(&self, threshold: f32) -> Result<Vec<(u64, f32)>> {
        Ok(self.scenes.iter().copied().filter(|(_, s)| *s > threshold).collect())
    }

    fn audio(&self, _start_ms: u64, len_ms: u64) -> Result<Vec<u8>> {
        let mut wav = b"RIFF\0\0\0\0WAVE".to_vec();
        wav.extend(std::iter::repeat_n(0u8, (len_ms / 100) as usize));
        Ok(wav)
    }
}

/// `ffmpeg` and `ffprobe`, found in this order: `BRAGI_FFMPEG` (the ffmpeg binary; ffprobe beside
/// it), the copies beside Bragi's executable (or in `Contents/Helpers` of the macOS app bundle), then
/// `PATH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ffmpeg {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_string() }
}

impl Ffmpeg {
    pub fn locate() -> Option<Ffmpeg> {
        Self::locate_from(
            std::env::var_os("BRAGI_FFMPEG").map(PathBuf::from),
            std::env::current_exe().ok().as_deref(),
            std::env::var_os("PATH").as_deref(),
        )
    }

    /// [`Ffmpeg::locate`] with its inputs given: `BRAGI_FFMPEG`, Bragi's executable and `PATH`.
    pub fn locate_from(bragi_ffmpeg: Option<PathBuf>, current_exe: Option<&Path>, path: Option<&std::ffi::OsStr>) -> Option<Ffmpeg> {
        let pair = |dir: &Path| {
            let (f, p) = (dir.join(exe("ffmpeg")), dir.join(exe("ffprobe")));
            (f.is_file() && p.is_file()).then_some(Ffmpeg { ffmpeg: f, ffprobe: p })
        };
        if let Some(f) = bragi_ffmpeg.filter(|p| p.is_file()) {
            let probe = f.parent().map(|d| d.join(exe("ffprobe"))).filter(|p| p.is_file())?;
            return Some(Ffmpeg { ffmpeg: f, ffprobe: probe });
        }
        // The bundled build (scripts/build-ffmpeg.sh): beside the executable in the archives and on
        // Windows, Bragi.app/Contents/Helpers beside Contents/MacOS on macOS.
        if let Some(dir) = current_exe.and_then(Path::parent)
            && let Some(found) = pair(dir).or_else(|| pair(&dir.join("..").join("Helpers")))
        {
            return Some(found);
        }
        std::env::split_paths(path?).find_map(|d| pair(&d))
    }

    /// The sentence a shell shows where video attach is unavailable.
    pub fn missing_message() -> &'static str {
        "Video needs ffmpeg: install it from your package manager, or set BRAGI_FFMPEG to an ffmpeg binary with ffprobe beside it."
    }
}

/// Containers that can point at other files or the network; refused even though the protocol
/// whitelist would stop them reading anything.
const REFUSED_FORMATS: &[&str] = &["concat", "hls", "dash", "tty", "lavfi", "ffmetadata", "sdp", "rtp", "rtsp", "image2", "txt"];

/// `ffmpeg` and `ffprobe` in child processes, one file, hardened: input only as `file:` through
/// `-protocol_whitelist file,pipe`, no stdin, a time limit, killed on timeout.
/// (To move to `weirdnet-media`.)
#[derive(Debug, Clone)]
pub struct FfmpegCli {
    pub bin: Ffmpeg,
    pub path: PathBuf,
    /// The time limit for each child.
    pub timeout: Duration,
}

impl FfmpegCli {
    /// For the clip at `path`, refusing files over [`MAX_CLIP_BYTES`].
    pub fn open(bin: Ffmpeg, path: &Path) -> Result<Self> {
        let meta = std::fs::metadata(path).map_err(|e| CoreError::new(ErrorKind::Storage, format!("{}: {e}", path.display())))?;
        if !meta.is_file() {
            return Err(bad(format!("{} is not a file", path.display())));
        }
        if meta.len() > MAX_CLIP_BYTES {
            return Err(bad(format!(
                "{} is {} MiB; the largest clip read is {} MiB (trim it)",
                path.display(),
                meta.len() >> 20,
                MAX_CLIP_BYTES >> 20
            )));
        }
        let path = std::fs::canonicalize(path).map_err(|e| CoreError::new(ErrorKind::Storage, format!("{}: {e}", path.display())))?;
        // 60 s plus up to the longest clip's length.
        Ok(Self { bin, path, timeout: Duration::from_secs(60 + MAX_CLIP_MS / 1000) })
    }

    fn input(&self) -> String {
        format!("file:{}", self.path.display())
    }

    fn ffmpeg(&self) -> Command {
        let mut c = Command::new(&self.bin.ffmpeg);
        c.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-protocol_whitelist", "file,pipe"]);
        c
    }
}

/// Runs `cmd` with no stdin, collecting stdout, and kills it after `timeout`.
pub fn run_limited(mut cmd: Command, timeout: Duration) -> Result<Vec<u8>> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| unavailable(format!("couldn't start ffmpeg: {e}")))?;
    let mut out = child.stdout.take().ok_or_else(|| unavailable("ffmpeg gave no output"))?;
    let mut err = child.stderr.take().ok_or_else(|| unavailable("ffmpeg gave no output"))?;
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = out.read_to_end(&mut b);
        b
    });
    let err_reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = (&mut err).take(64 * 1024).read_to_end(&mut b);
        b
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(bad("reading the clip took too long and was stopped"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(unavailable(format!("ffmpeg: {e}"))),
        }
    };
    let stdout = reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    if !status.success() {
        let why = String::from_utf8_lossy(&stderr);
        let why = why.lines().next().unwrap_or("").trim();
        return Err(bad(format!("the clip can't be read as a video{}", if why.is_empty() { String::new() } else { format!(" ({why})") })));
    }
    Ok(stdout)
}

/// A probe from `ffprobe -of json -show_format -show_streams` output.
pub fn parse_probe(json: &[u8]) -> Result<Probe> {
    let unreadable = || bad("the file can't be read as a video");
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|_| unreadable())?;
    let format = v.get("format").ok_or_else(unreadable)?;
    let names = format.get("format_name").and_then(|n| n.as_str()).unwrap_or("");
    if names.split(',').any(|n| REFUSED_FORMATS.contains(&n)) || names.ends_with("_pipe") {
        return Err(bad("this file is not a video container"));
    }
    let streams = v.get("streams").and_then(|s| s.as_array()).ok_or_else(unreadable)?;
    let video = streams
        .iter()
        .find(|s| {
            s.get("codec_type").and_then(|t| t.as_str()) == Some("video")
                && s.get("disposition").and_then(|d| d.get("attached_pic")).and_then(|a| a.as_i64()) != Some(1)
        })
        .ok_or_else(|| bad("the file has no video track"))?;
    let num = |x: Option<&serde_json::Value>| -> Option<f64> {
        let x = x?;
        x.as_f64().or_else(|| x.as_str().and_then(|s| s.parse().ok()))
    };
    let secs = num(format.get("duration")).or_else(|| num(video.get("duration"))).unwrap_or(0.0);
    let width = video.get("width").and_then(|w| w.as_u64()).unwrap_or(0) as u32;
    let height = video.get("height").and_then(|h| h.as_u64()).unwrap_or(0) as u32;
    if width == 0 || height == 0 {
        return Err(bad("the video track has no picture size"));
    }
    let fps = video.get("avg_frame_rate").and_then(|r| r.as_str()).and_then(|r| {
        let (a, b) = r.split_once('/')?;
        let (a, b): (f32, f32) = (a.parse().ok()?, b.parse().ok()?);
        (b > 0.0 && a > 0.0).then_some(a / b)
    });
    let has_audio = streams.iter().any(|s| s.get("codec_type").and_then(|t| t.as_str()) == Some("audio"));
    Ok(Probe { duration_ms: (secs * 1000.0).round().max(0.0) as u64, width, height, fps, has_audio })
}

/// Scene hits from ffmpeg's `metadata=print:file=-` output (`pts_time:` then `lavfi.scene_score=`).
pub fn parse_scenes(text: &str) -> Vec<(u64, f32)> {
    let mut out = Vec::new();
    let mut at: Option<u64> = None;
    for line in text.lines() {
        if let Some(t) = line.split_whitespace().find_map(|w| w.strip_prefix("pts_time:")).and_then(|t| t.parse::<f64>().ok()) {
            at = Some((t * 1000.0).round().max(0.0) as u64);
        } else if let (Some(t), Some(score)) = (at, line.trim().strip_prefix("lavfi.scene_score=").and_then(|s| s.parse::<f32>().ok())) {
            out.push((t, score));
            at = None;
        }
    }
    out
}

impl FrameSource for FfmpegCli {
    fn probe(&self) -> Result<Probe> {
        let mut c = Command::new(&self.bin.ffprobe);
        c.args(["-hide_banner", "-loglevel", "error", "-protocol_whitelist", "file,pipe", "-of", "json", "-show_format", "-show_streams"]);
        c.arg(self.input());
        parse_probe(&run_limited(c, Duration::from_secs(30))?)
    }

    fn frame_at(&self, at_ms: u64, width: u32, height: u32) -> Result<Frame> {
        let mut c = self.ffmpeg();
        c.args(["-ss", &format!("{}.{:03}", at_ms / 1000, at_ms % 1000), "-i"]);
        c.arg(self.input());
        c.args(["-an", "-sn", "-dn", "-map_metadata", "-1", "-frames:v", "1", "-vf", &format!("scale={width}:{height}")]);
        c.args(["-c:v", "mjpeg", "-q:v", JPEG_Q, "-f", "image2pipe", "pipe:1"]);
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "the clip".into());
        let bytes = match run_limited(c, self.timeout) {
            Ok(b) => b,
            // ffmpeg's own words here are about its encoder (mjpeg "Non full-range YUV…") when
            // the seek found no frame; say what happened instead.
            Err(e) if e.message.starts_with("the clip can't be read as a video") => {
                tracing::debug!("ffmpeg at {at_ms} ms: {}", e.message);
                return Err(no_frame(&name, at_ms));
            }
            Err(e) => return Err(e),
        };
        if !bytes.starts_with(&[0xFF, 0xD8]) {
            return Err(no_frame(&name, at_ms));
        }
        Ok(Frame { mime: "image/jpeg".into(), bytes })
    }

    fn scenes(&self, threshold: f32) -> Result<Vec<(u64, f32)>> {
        let mut c = self.ffmpeg();
        c.arg("-i").arg(self.input());
        c.args(["-an", "-sn", "-dn", "-vf", &format!("select='gt(scene,{threshold})',metadata=print:file=-"), "-f", "null", "-"]);
        Ok(parse_scenes(&String::from_utf8_lossy(&run_limited(c, self.timeout)?)))
    }

    fn audio(&self, start_ms: u64, len_ms: u64) -> Result<Vec<u8>> {
        let secs = |ms: u64| format!("{}.{:03}", ms / 1000, ms % 1000);
        let mut c = self.ffmpeg();
        c.args(["-ss", &secs(start_ms), "-t", &secs(len_ms), "-i"]);
        c.arg(self.input());
        c.args(["-vn", "-sn", "-dn", "-map_metadata", "-1", "-ac", "1", "-ar", "16000", "-f", "wav", "pipe:1"]);
        run_limited(c, self.timeout)
    }
}

// ---- Native video (V4) ----

/// How a clip that goes whole travels (Native video V4, `docs/design/video.md`): what it was
/// checked against when it was attached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Whole {
    /// `video/mp4`, `video/webm`, … (from the file's extension).
    pub mime: String,
    /// The clip's size in bytes (the file, before base64).
    pub bytes: u64,
    /// The request limit the clip was checked against, in bytes of the request: the model's
    /// `max_request_bytes` (and, through the pool, the link's message limit).
    pub max_request_bytes: u64,
}

/// The MIME type a clip goes with, from its extension (one of [`VIDEO_EXTENSIONS`]).
pub fn video_mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        _ => return None,
    })
}

/// The bytes a clip of `bytes` takes in a request as a `data:{mime};base64,` URL.
pub fn data_url_len(mime: &str, bytes: u64) -> u64 {
    ("data:".len() + mime.len() + ";base64,".len()) as u64 + bytes.div_ceil(3) * 4
}

/// `12.5 MiB`, `640 KiB`, `900 bytes`.
pub fn size_label(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{} KiB", bytes.div_ceil(1024))
    } else {
        format!("{bytes} bytes")
    }
}

/// What [`whole_clip`] decides from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WholeCheck<'a> {
    /// The model reads video itself (catalog/1 `inputs.video`, `/v1/models` `weirdnet.video`).
    pub takes_video: bool,
    /// The model's limits with the user's override.
    pub limits: &'a ModelLimits,
    /// The largest request that can carry it: the model's `max_request_bytes`, through the pool
    /// no more than the link's message limit. `None` when nobody says.
    pub max_request_bytes: Option<u64>,
    /// The whole clip's length.
    pub duration_ms: u64,
    /// The clip's size on disk.
    pub bytes: u64,
    /// Its MIME type ([`video_mime`]); `None` for a container Bragi can't name.
    pub mime: Option<&'a str>,
    /// The user picked a range: the model must see only that, so the frames go.
    pub trimmed: bool,
    /// The clip stays on this device (`keep_original`), so it can be read when the message is sent.
    pub kept: bool,
}

/// Whether a clip goes to the model whole (`Ok`) or as its frames (`Err`, saying why). It goes
/// whole only when the model reads video, the clip is on this device and not trimmed, and its
/// length, size and request size are all within limits the model (or the user's override)
/// reports. **A missing limit means frames**: nothing is guessed.
pub fn whole_clip(c: &WholeCheck) -> std::result::Result<Whole, String> {
    let m = &c.limits.media;
    if !c.takes_video {
        return Err("the model doesn't read video itself".into());
    }
    if c.trimmed {
        return Err("only part of the clip was picked".into());
    }
    if !c.kept {
        return Err("the clip isn't kept on this device".into());
    }
    let Some(mime) = c.mime else { return Err("Bragi can't name the clip's format".into()) };
    let (Some(secs), Some(max_bytes)) = (m.video_max_seconds, m.video_max_bytes) else {
        let missing: Vec<&str> = [m.video_max_seconds.is_none().then_some("video_seconds"), m.video_max_bytes.is_none().then_some("video_bytes")]
            .into_iter()
            .flatten()
            .collect();
        return Err(format!("the model's {} {} reported", join_and(&missing), if missing.len() == 1 { "isn't" } else { "aren't" }));
    };
    if let Err(which) = m.check_video(c.duration_ms, c.bytes) {
        return Err(match which {
            "video_max_seconds" => format!("it is longer than the {secs} s the model takes whole"),
            _ => format!("it is bigger than the {} the model takes whole", size_label(max_bytes)),
        });
    }
    let Some(cap) = c.max_request_bytes else { return Err("the server's request size isn't reported".into()) };
    let need = data_url_len(mime, c.bytes);
    if need > cap {
        return Err(format!("as base64 it is {}, over the {} a request takes", size_label(need), size_label(cap)));
    }
    Ok(Whole { mime: mime.into(), bytes: c.bytes, max_request_bytes: cap })
}

/// The server turned a whole clip down: catalog/1 routing said send frames
/// ([`weirdnet_agent::remote::catalog::VIDEO_FALLBACK`]), the model doesn't take video, the
/// request was too large (HTTP 413, the link's message limit), or the request carrying it was
/// refused as malformed. The frames go instead.
pub fn whole_refused(e: &CoreError) -> bool {
    let m = e.message.as_str();
    (e.kind == ErrorKind::BadRequest
        && (m.contains(weirdnet_agent::remote::catalog::VIDEO_FALLBACK)
            || m.contains("take video")
            || m.contains("video_url")
            || m.contains("(413)")
            || m.contains("too large")))
        || m.contains("-byte limit")
}

impl Sampled {
    /// It goes to the model whole.
    pub fn sends_whole(&self) -> bool {
        self.whole.is_some()
    }

    /// How it goes, for the chip before sending and the bubble after: `whole clip (12.5 MiB)` or
    /// `6 frames`.
    pub fn send_label(&self) -> String {
        match &self.whole {
            Some(w) => format!("whole clip ({})", size_label(w.bytes)),
            None => {
                let n = self.frames.len();
                format!("{n} frame{}", if n == 1 { "" } else { "s" })
            }
        }
    }

    /// The leading line when it goes whole: `Video "name.mp4", 00:42, sent whole.`
    pub fn whole_summary(&self, name: &str) -> String {
        format!("Video \"{}\", {}, sent whole.", crate::attach::clean_name(name), clock(self.duration_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_clip_round_trips_is_capped_and_never_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("Clip.MP4");
        std::fs::write(&clip, b"not really a movie").unwrap();
        let st = StoredClip::read(&clip).unwrap().unwrap();
        assert_eq!((st.ext.as_str(), st.size), ("mp4", 18));
        assert_eq!(st.hash, blake3::hash(b"not really a movie").to_hex().to_string());
        let cache = dir.path().join("cache");
        let out = st.materialize(&cache).unwrap();
        assert_eq!(out, cache.join(format!("{}.mp4", st.hash)));
        assert_eq!(std::fs::read(&out).unwrap(), b"not really a movie");
        assert_eq!(st.materialize(&cache).unwrap(), out, "written once, then reused");

        let notes = dir.path().join("notes.txt");
        std::fs::write(&notes, b"x").unwrap();
        assert_eq!(StoredClip::read(&notes).unwrap(), None, "only video files");
        let big = dir.path().join("big.webm");
        std::fs::File::create(&big).unwrap().set_len(MAX_STORED_CLIP_BYTES + 1).unwrap();
        assert_eq!(StoredClip::read(&big).unwrap(), None, "over the cap: path only");
        assert!(StoredClip::read(&dir.path().join("gone.mp4")).is_err());

        // From another device: a name that escapes the cache, a hash that doesn't match, or not base64.
        let escape = StoredClip { ext: "mp4/../../x".into(), ..st.clone() };
        assert_eq!(escape.file_name(), None);
        assert!(escape.materialize(&cache).is_err());
        let bad_hash = StoredClip { hash: "../".repeat(21) + "a", ..st.clone() };
        assert_eq!(bad_hash.file_name(), None);
        let other = StoredClip { hash: "0".repeat(64), ..st.clone() };
        assert!(other.materialize(&cache).unwrap_err().message.contains("check"));
        assert!(!cache.join(format!("{}.mp4", "0".repeat(64))).exists(), "nothing written");
        let junk = StoredClip { data: "%%%".into(), hash: "1".repeat(64), ..st.clone() };
        assert!(junk.materialize(&cache).is_err());
        let huge = StoredClip { size: MAX_STORED_CLIP_BYTES + 1, ..st.clone() };
        assert_eq!(huge.file_name(), None);
    }

    #[test]
    fn a_stored_clip_rides_in_the_message_but_never_goes_to_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("a.webm");
        std::fs::write(&clip, b"WEBMDATA-not-for-the-model").unwrap();
        let stored = StoredClip::read(&clip).unwrap();
        let s = Sampled {
            summary: "Video".into(),
            duration_ms: 1_000,
            frames: vec![VideoFrame { at_ms: 0, mime: "image/jpeg".into(), data: "AAAA".into() }],
            audio: None,
            clip: Some(clip.clone()),
            stored: stored.clone(),
            whole: None,
            transcript: None,
        };
        let back: Sampled = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!(back.stored, stored, "it syncs with the message");
        let old: Sampled = serde_json::from_str(r#"{"summary":"","duration_ms":1,"frames":[]}"#).unwrap();
        assert_eq!(old.stored, None, "messages from before read as before");
        let a = crate::attach::Attachment::from_video("a.webm", s);
        let sent = serde_json::to_string(&crate::attach::content("hi", &[a])).unwrap();
        let data = &stored.unwrap().data;
        assert!(!sent.contains(data.as_str()), "the clip itself is never sent");
    }

    #[test]
    fn locate_order_env_then_beside_exe_then_helpers_then_path() {
        let root = tempfile::tempdir().unwrap();
        let mk = |dir: &Path| {
            std::fs::create_dir_all(dir).unwrap();
            for n in ["ffmpeg", "ffprobe"] {
                std::fs::write(dir.join(exe(n)), b"").unwrap();
            }
            dir.to_path_buf()
        };
        let app = root.path().join("Bragi.app/Contents");
        let bragi = app.join("MacOS").join(exe("bragi"));
        std::fs::create_dir_all(app.join("MacOS")).unwrap();
        let on_path = mk(&root.path().join("usr/bin"));
        let path = std::env::join_paths([on_path.clone()]).unwrap();
        let found = |env: Option<PathBuf>| Ffmpeg::locate_from(env, Some(&bragi), Some(&path)).map(|f| f.ffmpeg);

        assert_eq!(found(None), Some(on_path.join(exe("ffmpeg"))));
        let helpers = mk(&app.join("Helpers"));
        assert_eq!(found(None), Some(app.join("MacOS").join("..").join("Helpers").join(exe("ffmpeg"))));
        assert!(found(None).unwrap().starts_with(&app) && helpers.is_dir());
        mk(&app.join("MacOS"));
        assert_eq!(found(None), Some(app.join("MacOS").join(exe("ffmpeg"))));
        let custom = mk(&root.path().join("custom"));
        assert_eq!(found(Some(custom.join(exe("ffmpeg")))), Some(custom.join(exe("ffmpeg"))));
        // BRAGI_FFMPEG without ffprobe beside it finds nothing rather than mixing builds.
        let lone = root.path().join("lone");
        std::fs::create_dir_all(&lone).unwrap();
        std::fs::write(lone.join(exe("ffmpeg")), b"").unwrap();
        assert_eq!(found(Some(lone.join(exe("ffmpeg")))), None);
        assert_eq!(Ffmpeg::locate_from(None, None, None), None);
    }

    fn limits(context: u32, image: u32) -> ModelLimits {
        ModelLimits::new(Some(context), MediaLimits::new().with_image_tokens(image))
    }

    fn clip(len_ms: u64, has_audio: bool) -> Clip {
        Clip { len_ms, width: 1920, height: 1080, has_audio }
    }

    #[test]
    fn missing_limits_refuse_and_name_what_is_missing() {
        let e = Budget::from_limits("m", &ModelLimits::default(), &VideoPrefs::default(), clip(42_000, false), 0, false).unwrap_err();
        assert_eq!(e, Refusal::MissingLimits { model: "m".into(), missing: vec!["image cost", "context size"] });
        let msg = e.message();
        assert!(msg.contains("image cost and context size aren't reported") && msg.contains("Images alone still work"), "{msg}");
        let only_cost = ModelLimits::new(None, MediaLimits::new().with_image_tokens(256));
        let e = Budget::from_limits("m", &only_cost, &VideoPrefs::default(), clip(42_000, false), 0, false).unwrap_err();
        assert!(e.message().contains("context size isn't reported"), "{}", e.message());
        let patches_only = ModelLimits::new(Some(8192), MediaLimits::new().with_image_patch(16).with_image_edge(512));
        assert!(patches_only.missing().is_empty(), "a patch size is an image cost too");
    }

    #[test]
    fn the_override_fills_gaps_and_only_tightens() {
        let reported = ModelLimits::new(Some(8192), MediaLimits::new().with_max_images(16).with_image_tokens(256));
        let user = ModelLimits::new(Some(32_768), MediaLimits::new().with_image_tokens(128).with_max_images(4).with_image_edge(768));
        let m = reported.with_override(&user);
        assert_eq!(m.context_tokens, Some(8192), "the user can't raise the context");
        assert_eq!(
            (m.media.image_tokens, m.media.max_images, m.media.image_edge),
            (Some(256), Some(4), Some(768)),
            "costs only go up, counts only down"
        );
    }

    #[test]
    fn the_budget_comes_from_the_limits() {
        let b = Budget::from_limits("m", &limits(8192, 256), &VideoPrefs::default(), clip(60_000, false), 2048, false).unwrap();
        assert!(b.frames > 2 && u64::from(b.frames) * 256 <= 8192 - 2048, "{b:?}");
        assert_eq!((b.width, b.height, b.frame_tokens), (1920, 1080, 256), "no edge reported: the clip's size");
        let capped = ModelLimits::new(Some(8192), MediaLimits::new().with_image_tokens(256).with_max_images(5));
        assert_eq!(Budget::from_limits("m", &capped, &VideoPrefs::default(), clip(60_000, false), 0, false).unwrap().frames, 5);
        let prefs = VideoPrefs { max_frames: Some(3), ..VideoPrefs::default() };
        assert_eq!(Budget::from_limits("m", &limits(8192, 256), &prefs, clip(60_000, false), 0, false).unwrap().frames, 3);
        let prefs = VideoPrefs { fps: Some(0.1), ..VideoPrefs::default() };
        assert_eq!(Budget::from_limits("m", &limits(100_000, 256), &prefs, clip(60_000, false), 0, false).unwrap().frames, 6);
    }

    #[test]
    fn patch_costs_follow_the_frame_size() {
        // 16 px patches at a 512 px edge: a 1920x1080 frame becomes 512x288, 32 x 18 = 576 tokens.
        let l = ModelLimits::new(Some(32_768), MediaLimits::new().with_image_patch(16).with_image_edge(512));
        let b = Budget::from_limits("m", &l, &VideoPrefs::default(), clip(60_000, false), 0, false).unwrap();
        assert_eq!((b.width, b.height, b.frame_tokens), (512, 288, 576));
        // A smaller edge from the user makes frames cheaper, so more fit.
        let prefs = VideoPrefs { max_edge: Some(256), ..VideoPrefs::default() };
        let small = Budget::from_limits("m", &l, &prefs, clip(60_000, false), 0, false).unwrap();
        assert!(small.frame_tokens < b.frame_tokens && small.frames > b.frames, "{small:?} vs {b:?}");
    }

    #[test]
    fn too_little_room_refuses_instead_of_sending_one_poor_frame() {
        let e = Budget::from_limits("tiny", &limits(400, 256), &VideoPrefs::default(), clip(30_000, false), 0, false).unwrap_err();
        assert!(matches!(e, Refusal::NoRoom { frames: 1, .. }), "{e:?}");
        assert!(e.message().contains("room for only 1 frame"), "{}", e.message());
        // A clip of two seconds or less may go as one frame.
        assert_eq!(Budget::from_limits("tiny", &limits(400, 256), &VideoPrefs::default(), clip(1_500, false), 0, false).unwrap().frames, 1);
    }

    #[test]
    fn sound_goes_as_audio_only_with_reported_audio_limits() {
        let mut l = limits(32_768, 256);
        let b = Budget::from_limits("m", &l, &VideoPrefs::default(), clip(60_000, true), 0, true).unwrap();
        assert_eq!(b.audio_ms, None, "no audio limits reported");
        l.media = l.media.with_audio_max_seconds(30).with_audio_tokens_per_minute(1500);
        let b = Budget::from_limits("m", &l, &VideoPrefs::default(), clip(60_000, true), 0, true).unwrap();
        assert_eq!(b.audio_ms, Some(30_000));
        let off = VideoPrefs { audio: AudioPref::Off, ..VideoPrefs::default() };
        assert_eq!(Budget::from_limits("m", &l, &off, clip(60_000, true), 0, true).unwrap().audio_ms, None);
        assert_eq!(
            Budget::from_limits("m", &l, &VideoPrefs::default(), clip(60_000, true), 0, false).unwrap().audio_ms,
            None,
            "model takes no audio"
        );
    }

    fn check_times(t: &[u64], range: (u64, u64), n: u32) {
        assert!(t.len() as u32 <= n, "{t:?}");
        assert!(t.windows(2).all(|w| w[0] < w[1]), "sorted and unique: {t:?}");
        assert!(t.iter().all(|x| *x >= range.0 && *x < range.1), "inside: {t:?}");
    }

    #[test]
    fn uniform_spreads_across_the_whole_clip() {
        let t = plan_frames(Mode::Uniform, (0, 60_000), 6, &[]);
        assert_eq!(t, vec![5_000, 15_000, 25_000, 35_000, 45_000, 55_000]);
        let t = plan_frames(Mode::Uniform, (10_000, 20_000), 2, &[]);
        assert_eq!(t, vec![12_500, 17_500]);
        assert_eq!(plan_frames(Mode::Uniform, (0, 5), 10, &[]).len(), 5, "never more frames than milliseconds");
        assert!(plan_frames(Mode::Uniform, (0, 1000), 0, &[]).is_empty());
    }

    #[test]
    fn scene_keeps_the_first_frame_and_the_strongest_changes() {
        let scenes = [(3_000, 0.9), (3_100, 0.8), (20_000, 0.4), (40_000, 0.7), (59_000, 0.35)];
        let t = plan_frames(Mode::Scene, (0, 60_000), 3, &scenes);
        assert_eq!(t, vec![0, 3_000, 40_000]);
        // Fewer changes than the budget: topped up uniformly.
        let t = plan_frames(Mode::Scene, (0, 60_000), 8, &scenes[..1]);
        assert_eq!(t.len(), 8);
        assert!(t.contains(&0) && t.contains(&3_000));
        check_times(&t, (0, 60_000), 8);
    }

    #[test]
    fn hybrid_mixes_a_backbone_with_changes_without_near_duplicates() {
        let scenes = [(10_100, 0.9), (33_000, 0.8)];
        let t = plan_frames(Mode::Hybrid, (0, 60_000), 6, &scenes);
        check_times(&t, (0, 60_000), 6);
        assert_eq!(t.len(), 6);
        assert!(t.contains(&33_000) && !t.contains(&10_100), "10.1 s is within 250 ms of the backbone's 10 s: {t:?}");
    }

    #[test]
    fn times_are_always_sorted_unique_and_inside() {
        let scenes: Vec<(u64, f32)> = (0..50).map(|i| (i * 997 % 30_000, (i % 7) as f32 / 7.0)).collect();
        for mode in [Mode::Uniform, Mode::Scene, Mode::Hybrid] {
            for n in [1, 2, 3, 7, 16, 64] {
                for range in [(0, 30_000), (1_000, 1_200), (29_000, 30_000), (0, 3)] {
                    check_times(&plan_frames(mode, range, n, &scenes), range, n);
                }
            }
        }
    }

    #[test]
    fn video_paths_by_extension() {
        assert!(is_video_path(Path::new("/x/clip.MP4")) && is_video_path(Path::new("a.webm")));
        assert!(!is_video_path(Path::new("a.png")) && !is_video_path(Path::new("mp4")));
        assert_eq!(history_tokens(["abcd", "abcde"]), 3);
    }

    #[test]
    fn labels_and_fit() {
        assert_eq!(label(7_500), "[00:07.5]");
        assert_eq!(label(125_040), "[02:05.0]");
        assert_eq!(fit(1920, 1080, Some(768)), (768, 432));
        assert_eq!(fit(1080, 1920, Some(768)), (432, 768));
        assert_eq!(fit(640, 480, Some(768)), (640, 480));
        assert_eq!(fit(641, 481, None), (640, 480));
    }

    #[test]
    fn sampling_labels_frames_and_counts_the_sound() {
        let src = FakeSource::new(42_000, true);
        let l = ModelLimits::new(Some(32_768), MediaLimits::new().with_image_tokens(256).with_max_images(6).with_image_edge(768));
        let s = sample("dir/clip.mp4", &src, "m", &l, &VideoPrefs::default(), 1024, false).unwrap();
        assert_eq!(s.summary, "Video \"clip.mp4\", 00:42, 6 frames sampled, sound not included.");
        assert_eq!(s.frames.len(), 6);
        assert_eq!(s.frames[0].at_ms, 3_500);
        let first = STANDARD.decode(&s.frames[0].data).unwrap();
        assert!(first.ends_with(b"3500@768x432"));
        assert!(s.audio.is_none());

        let with_audio = ModelLimits::new(l.context_tokens, l.media.with_audio_max_seconds(30).with_audio_tokens_per_minute(1500));
        let s = sample("clip.mp4", &src, "m", &with_audio, &VideoPrefs::default(), 1024, true).unwrap();
        assert!(s.summary.ends_with("with sound.") && s.audio.is_some(), "{}", s.summary);

        let quiet = FakeSource::new(42_000, false);
        assert!(sample("q.mp4", &quiet, "m", &l, &VideoPrefs::default(), 0, true).unwrap().summary.ends_with("no sound."));
    }

    #[test]
    fn a_phone_decodes_the_cores_plan_and_sampling_uses_its_frames() {
        let src = FakeSource::new(42_000, true);
        let l = ModelLimits::new(Some(32_768), MediaLimits::new().with_image_tokens(256).with_max_images(6).with_image_edge(768));
        // The plan is what `sample` would read: the same times and size.
        let p = plan("clip.mp4", &src.probe, "m", &l, &VideoPrefs::default(), 1024).unwrap();
        assert_eq!(p.times_ms, [3_500, 10_500, 17_500, 24_500, 31_500, 38_500]);
        assert_eq!((p.width, p.height, p.frame_tokens), (768, 432, 256));
        // Scene plans are uniform on phones (no detector).
        let scene = VideoPrefs { mode: Mode::Scene, ..VideoPrefs::default() };
        assert_eq!(plan("clip.mp4", &src.probe, "m", &l, &scene, 1024).unwrap().times_ms, p.times_ms);
        // Refusals are the same as sampling's.
        assert!(plan("c.mp4", &src.probe, "m", &ModelLimits::default(), &VideoPrefs::default(), 0).unwrap_err().message.contains("aren't reported"));

        // The phone's frames, a few ms off the plan (decoders snap to a nearby frame).
        let frames = p.times_ms.iter().map(|t| (t + 3, Frame { mime: "image/jpeg".into(), bytes: format!("phone {t}").into_bytes() })).collect();
        let phone = ProvidedSource { probe: src.probe, frames };
        let s = sample("clip.mp4", &phone, "m", &l, &VideoPrefs::default(), 1024, false).unwrap();
        assert_eq!(s.frames.len(), 6);
        assert_eq!(s.frames.iter().map(|f| f.at_ms).collect::<Vec<_>>(), p.times_ms, "labelled with the planned times");
        assert_eq!(STANDARD.decode(&s.frames[1].data).unwrap(), b"phone 10500");
        assert!(s.audio.is_none() && s.summary.ends_with("sound not included."), "{}", s.summary);
        let empty = ProvidedSource { probe: src.probe, frames: Vec::new() };
        assert!(sample("clip.mp4", &empty, "m", &l, &VideoPrefs::default(), 1024, false).is_err());
    }

    #[test]
    fn sampling_refuses_long_empty_and_unknown() {
        let l = limits(32_768, 256);
        let e = sample("long.mp4", &FakeSource::new(MAX_CLIP_MS + 1, false), "m", &l, &VideoPrefs::default(), 0, false).unwrap_err();
        assert!(e.message.contains("trim it"), "{}", e.message);
        assert!(sample("z.mp4", &FakeSource::new(0, false), "m", &l, &VideoPrefs::default(), 0, false).is_err());
        let e = sample("c.mp4", &FakeSource::new(10_000, false), "m", &ModelLimits::default(), &VideoPrefs::default(), 0, false).unwrap_err();
        assert_eq!(e.kind, ErrorKind::BadRequest);
        assert!(e.message.contains("aren't reported"), "{}", e.message);
    }

    #[test]
    fn the_request_limit_drops_frames_evenly() {
        let src = FakeSource::new(60_000, false);
        let l = ModelLimits::new(Some(32_768), MediaLimits::new().with_image_tokens(256).with_max_images(10).with_max_request_bytes(100));
        let s = sample("c.mp4", &src, "m", &l, &VideoPrefs::default(), 0, false).unwrap();
        let size: usize = s.frames.iter().map(|f| f.data.len()).sum();
        assert!(size <= 100 && !s.frames.is_empty() && s.frames.len() < 10, "{} frames, {size} bytes", s.frames.len());
    }

    #[test]
    fn a_range_spends_the_budget_on_that_part() {
        let src = FakeSource::new(60_000, false);
        let prefs = VideoPrefs { range: Some((10_000, 20_000)), ..VideoPrefs::default() };
        let l = ModelLimits::new(Some(32_768), MediaLimits::new().with_image_tokens(256).with_max_images(4));
        let s = sample("c.mp4", &src, "m", &l, &prefs, 0, false).unwrap();
        assert!(s.frames.iter().all(|f| (10_000..20_000).contains(&f.at_ms)));
        assert!(s.summary.contains("00:10,"), "{}", s.summary);
    }

    #[test]
    fn overrides_round_trip_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("video-limits.json");
        let mut o = LimitOverrides::load(&path).unwrap();
        assert_eq!(o.get("m"), ModelLimits::default());
        o.set("m", limits(8192, 256));
        o.save(&path).unwrap();
        assert_eq!(LimitOverrides::load(&path).unwrap().get("m"), limits(8192, 256));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"context_tokens\": 8192") && text.contains("\"image_tokens\": 256") && !text.contains("max_images"), "{text}");
        o.set("m", ModelLimits::default());
        assert!(o.0.is_empty());
    }

    #[test]
    fn probe_output_is_parsed_and_non_videos_are_refused() {
        let ok = br#"{"streams":[{"codec_type":"video","width":1280,"height":720,"avg_frame_rate":"30000/1001"},{"codec_type":"audio"}],
            "format":{"format_name":"mov,mp4,m4a,3gp,3g2,mj2","duration":"42.5"}}"#;
        let p = parse_probe(ok).unwrap();
        assert_eq!((p.duration_ms, p.width, p.height, p.has_audio), (42_500, 1280, 720, true));
        assert!((p.fps.unwrap() - 29.97).abs() < 0.01);
        let concat = br#"{"streams":[{"codec_type":"video","width":2,"height":2}],"format":{"format_name":"concat","duration":"1"}}"#;
        assert!(parse_probe(concat).unwrap_err().message.contains("not a video container"));
        let audio_only = br#"{"streams":[{"codec_type":"audio"}],"format":{"format_name":"wav","duration":"3"}}"#;
        assert!(parse_probe(audio_only).unwrap_err().message.contains("no video track"));
        let cover = br#"{"streams":[{"codec_type":"video","width":500,"height":500,"disposition":{"attached_pic":1}}],"format":{"format_name":"mp3","duration":"3"}}"#;
        assert!(parse_probe(cover).is_err(), "an mp3's cover art is not a video");
        assert!(parse_probe(b"not json").is_err());
    }

    #[test]
    fn scene_output_is_parsed() {
        let text = "frame:0    pts:1001  pts_time:1.001\nlavfi.scene_score=0.512\nframe:1 pts:9009 pts_time:9.009\nlavfi.scene_score=0.33\n";
        assert_eq!(parse_scenes(text), vec![(1_001, 0.512), (9_009, 0.33)]);
    }

    #[test]
    fn extract_takes_the_callers_count_and_size_and_refuses_too_much() {
        let src = FakeSource::new(60_000, false);
        let mut req = FrameRequest::new(4);
        req.max_edge = Some(640);
        let (probe, frames) = extract("clip.mp4", &src, &req).unwrap();
        assert_eq!(probe.duration_ms, 60_000);
        assert_eq!(frames.len(), 4);
        assert_eq!(frames.iter().map(|f| f.at_ms).collect::<Vec<_>>(), [7_500, 22_500, 37_500, 52_500], "evenly spread, like sample");
        assert!(frames.windows(2).all(|w| w[0].at_ms < w[1].at_ms));
        let first = STANDARD.decode(&frames[0].data).unwrap();
        assert!(String::from_utf8_lossy(&first).ends_with("@640x360"), "scaled to the edge, aspect kept");
        req.range = Some((30_000, 40_000));
        let (_, frames) = extract("clip.mp4", &src, &req).unwrap();
        assert!(frames.iter().all(|f| (30_000..40_000).contains(&f.at_ms)));
        assert!(extract("clip.mp4", &src, &FrameRequest::new(0)).is_err());
        assert!(extract("clip.mp4", &src, &FrameRequest::new(MAX_TOOL_FRAMES + 1)).is_err());
        assert!(extract("long.mp4", &FakeSource::new(MAX_CLIP_MS + 1, false), &FrameRequest::new(2)).is_err());
    }

    #[test]
    fn the_override_text_parses_round_trips_and_says_what_is_ignored() {
        let user = ModelLimits::parse("context=8192, image_tokens=256 max_images=6").unwrap();
        assert_eq!(user.context_tokens, Some(8192));
        assert_eq!((user.media.image_tokens, user.media.max_images), (Some(256), Some(6)));
        assert_eq!(ModelLimits::parse(&user.to_text()).unwrap(), user);
        assert!(ModelLimits::parse("").unwrap().is_unknown(), "empty text clears");
        assert!(ModelLimits::parse("frames=8").unwrap_err().message.contains("no limit `frames`"));
        assert!(ModelLimits::parse("context=0").is_err());
        assert!(ModelLimits::parse("context").is_err());

        let reported = ModelLimits::new(Some(32_768), MediaLimits::new().with_max_images(4));
        let view = LimitsView::new("gemma", reported, ModelLimits::default());
        assert!(!view.ready());
        assert_eq!(view.chip(), "video needs image cost: set limits for gemma");
        let view = LimitsView::new("gemma", reported, user);
        assert!(view.ready());
        assert_eq!(view.effective.context_tokens, Some(8192), "tightened");
        assert_eq!(view.effective.media.max_images, Some(4), "never loosened");
        assert_eq!(view.ignored(&user), ["max_images"]);
        assert!(view.chip().starts_with("video ready (context 8192, image_tokens 256, max_images 4 · yours: "), "{}", view.chip());
    }

    /// qwen3-vl-8b on Ymir 0.24: reads video (vision false), reports its context and video limits
    /// but no image cost. Its frames are sized from the video limits instead of refusing.
    #[test]
    fn a_video_model_without_an_image_cost_is_sized_from_its_video_limits() {
        let video_limits = MediaLimits::new().with_video_max_seconds(60).with_video_max_bytes(50_000_000).with_video_frames_per_minute(120);
        let reported = ModelLimits::new(Some(32_768), video_limits);
        assert_eq!(reported.missing(), ["image cost"]);

        let sized = reported.for_video_model(true);
        assert!(sized.missing().is_empty(), "{sized:?}");
        assert_eq!(sized.media.image_tokens, Some(VIDEO_FRAME_TOKENS));
        assert_eq!(sized.media.image_edge, Some(VIDEO_FRAME_EDGE));
        assert_eq!(sized.media.max_images, Some(120), "120 a minute over 60 s");
        assert_eq!(sized.media.video_max_seconds, Some(60), "the rest as reported");

        // Not for a model that doesn't read video, one with no video limits, or a known cost.
        assert_eq!(reported.for_video_model(false), reported);
        let bare = ModelLimits::new(Some(32_768), MediaLimits::new());
        assert_eq!(bare.for_video_model(true), bare);
        let costed = ModelLimits::new(Some(32_768), video_limits.with_image_tokens(64).with_max_images(8));
        assert_eq!(costed.for_video_model(true), costed);
        // A smaller edge or frame count the model reports or the user sets is kept.
        let tight = ModelLimits::new(Some(32_768), video_limits.with_image_edge(256).with_max_images(10)).for_video_model(true);
        assert_eq!((tight.media.image_edge, tight.media.max_images), (Some(256), Some(10)));

        // The chip is ready and says the frame cost is an estimate; a clip plans frames.
        let view = LimitsView::new("qwen3-vl-8b", reported, ModelLimits::default()).with_video(true);
        assert!(view.ready() && view.estimated(), "{view:?}");
        assert!(view.chip().contains("frame cost estimated") && view.chip().contains("whole clips up to 60 s"), "{}", view.chip());
        assert!(!LimitsView::new("qwen3-vl-8b", reported, ModelLimits::default()).ready(), "without video it still needs a cost");
        let src = FakeSource::new(4_000, false);
        let s = sample("clip.mp4", &src, "qwen3-vl-8b", &sized, &VideoPrefs::default(), 100, false).unwrap();
        assert!(!s.frames.is_empty() && s.frames.len() <= 120, "{}", s.summary);
    }

    /// The 4 s clip from the qwen3-vl-8b run (24 fps, 640x360, last frame at 3.958 s): Bragi 0.19.0
    /// planned 94 frames from the context budget and the last at 3.978 s, after the last frame,
    /// so ffmpeg found nothing and the attach failed. Now the frames stop at the last frame and
    /// follow the model's frames per minute (120 a minute: 8 frames).
    #[test]
    fn a_four_second_clip_is_planned_inside_its_frames_and_the_models_rate() {
        let mut src = FakeSource::new(4_000, false);
        src.probe = Probe { duration_ms: 4_000, width: 640, height: 360, fps: Some(24.0), has_audio: false };
        assert_eq!(src.probe.last_frame_ms(), 3_958);
        let qwen = ModelLimits::new(
            Some(32_768),
            MediaLimits::new().with_video_max_seconds(60).with_video_max_bytes(50_000_000).with_video_frames_per_minute(120),
        )
        .for_video_model(true);
        let s = sample("weirdnet-test.mp4", &src, "qwen3-vl-8b", &qwen, &VideoPrefs::default(), 100, false).unwrap();
        assert_eq!(s.frames.len(), 8, "120 a minute over 4 s: {}", s.summary);
        assert!(s.frames.iter().all(|f| f.at_ms <= 3_958), "{:?}", s.frames.iter().map(|f| f.at_ms).collect::<Vec<_>>());
        assert_eq!(s.summary, "Video \"weirdnet-test.mp4\", 00:04, 8 frames sampled, no sound.");

        // Without a rate, the context budget and max_images still bound it, and the frames still
        // stop at the last one (the dense plan reaches past it without the clamp).
        let dense = ModelLimits::new(Some(32_768), MediaLimits::new().with_image_tokens(64).with_max_images(200));
        let s = sample("weirdnet-test.mp4", &src, "m", &dense, &VideoPrefs::default(), 100, false).unwrap();
        assert!(s.frames.len() > 90, "{}", s.frames.len());
        assert!(s.frames.iter().all(|f| f.at_ms <= 3_958));
        let capped = ModelLimits::new(Some(32_768), MediaLimits::new().with_image_tokens(64).with_max_images(5).with_video_frames_per_minute(120));
        assert_eq!(sample("c.mp4", &src, "m", &capped, &VideoPrefs::default(), 100, false).unwrap().frames.len(), 5, "max_images is lower");
        let tight = ModelLimits::new(Some(2_000), MediaLimits::new().with_image_tokens(256).with_video_frames_per_minute(120));
        assert_eq!(sample("c.mp4", &src, "m", &tight, &VideoPrefs::default(), 100, false).unwrap().frames.len(), 5, "the context is lower");

        // The phone plan and the frame tool stop there too.
        let plan = plan("weirdnet-test.mp4", &src.probe, "qwen3-vl-8b", &qwen, &VideoPrefs::default(), 100).unwrap();
        assert!(plan.times_ms.len() == 8 && plan.times_ms.iter().all(|t| *t <= 3_958), "{:?}", plan.times_ms);
        let (_, frames) = extract("weirdnet-test.mp4", &src, &FrameRequest::new(MAX_TOOL_FRAMES)).unwrap();
        assert!(frames.iter().all(|f| f.at_ms <= 3_958));

        // A seek that finds no frame says so, not ffmpeg's encoder message.
        let e = src.frame_at(3_978, 448, 252).unwrap_err();
        assert!(e.message.contains("returned no frame") && e.message.contains("[00:03.9]"), "{}", e.message);
    }

    /// Ymir 0.25 reports qwen3-vl-8b's own image cost (`preprocessor_config.json`: 32 px patches,
    /// at most 16384 tokens per image) and marks it for images. Bragi's estimate for a video model
    /// without a cost then steps aside: frames are sized by the patches, and the chip says nothing
    /// about an estimate.
    #[test]
    fn a_reported_image_cost_wins_over_the_video_model_estimate() {
        let video_limits = MediaLimits::new().with_video_max_seconds(60).with_video_max_bytes(50_000_000).with_video_frames_per_minute(120);
        let ymir_025 = ModelLimits::new(Some(32_768), video_limits.with_image_patch(32).with_image_tokens(16_384));
        assert!(ymir_025.missing().is_empty());
        assert_eq!(ymir_025.for_video_model(true), ymir_025, "nothing is estimated");
        assert_eq!(ymir_025.media.image_cost(640, 360), Some(240), "20 x 12 patches of 32 px");
        assert_eq!(ymir_025.media.image_cost(8192, 8192), Some(16_384), "capped at the reported most");
        let view = LimitsView::new("qwen3-vl-8b", ymir_025, ModelLimits::default()).with_video(true);
        assert!(view.ready() && !view.estimated(), "{view:?}");
        assert!(!view.chip().contains("estimated"), "{}", view.chip());

        // The 4 s clip: 8 frames (120 a minute), at the clip's own size (no edge reported), each
        // costing the patches it has.
        let mut src = FakeSource::new(4_000, false);
        src.probe = Probe { duration_ms: 4_000, width: 640, height: 360, fps: Some(24.0), has_audio: false };
        let s = sample("weirdnet-test.mp4", &src, "qwen3-vl-8b", &ymir_025, &VideoPrefs::default(), 100, false).unwrap();
        assert_eq!(s.frames.len(), 8);
        let first = STANDARD.decode(&s.frames[0].data).unwrap();
        assert!(first.ends_with(b"@640x360"), "{}", String::from_utf8_lossy(&first));
        let budget = Budget::from_limits(
            "qwen3-vl-8b",
            &ymir_025,
            &VideoPrefs::default(),
            Clip { len_ms: 4_000, width: 640, height: 360, has_audio: false },
            100,
            false,
        )
        .unwrap();
        assert_eq!((budget.frame_tokens, budget.frames), (240, 8));
        // A user override may still tighten the reported cost; the estimate never replaces it.
        let user = ModelLimits::parse("image_edge=448").unwrap();
        let tightened = ymir_025.with_override(&user).for_video_model(true);
        assert_eq!((tightened.media.image_patch, tightened.media.image_edge, tightened.media.image_tokens), (Some(32), Some(448), Some(16_384)));
    }

    /// Real ffmpeg against a clip made at test time (no fixture checked in); run with `--ignored`
    /// where ffmpeg is installed.
    #[test]
    #[ignore]
    fn ffmpeg_reads_a_generated_clip_and_refuses_hostile_files() {
        let Some(bin) = Ffmpeg::locate() else { return };
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("clip.mp4");
        let status = Command::new(&bin.ffmpeg)
            .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=duration=3:size=320x240:rate=10"])
            .args(["-f", "lavfi", "-i", "sine=duration=3", "-shortest", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status()
            .unwrap();
        assert!(status.success());
        let src = FfmpegCli::open(bin.clone(), &clip).unwrap();
        let p = src.probe().unwrap();
        assert!(p.has_audio && (2_900..=3_100).contains(&p.duration_ms), "{p:?}");
        let f = src.frame_at(1_000, 160, 120).unwrap();
        assert!(f.bytes.starts_with(&[0xFF, 0xD8]));
        assert!(src.audio(0, 1_000).unwrap().starts_with(b"RIFF"));

        let text = dir.path().join("notes.mp4");
        std::fs::write(&text, "just text").unwrap();
        assert!(FfmpegCli::open(bin.clone(), &text).unwrap().probe().is_err());
        let truncated = dir.path().join("cut.mp4");
        std::fs::write(&truncated, &std::fs::read(&clip).unwrap()[..200]).unwrap();
        assert!(FfmpegCli::open(bin.clone(), &truncated).unwrap().probe().is_err());
        let playlist = dir.path().join("list.mp4");
        std::fs::write(&playlist, format!("ffconcat version 1.0\nfile '{}'\n", clip.display())).unwrap();
        assert!(FfmpegCli::open(bin, &playlist).unwrap().probe().is_err());
    }

    /// Real ffmpeg on a 4 s, 24 fps, 640x360 H.264 clip like the qwen3-vl-8b run's: a seek past
    /// the last frame says "no frame", and a qwen3-vl-like plan samples 8 frames that all decode.
    /// Run with `--ignored` where ffmpeg is installed.
    #[test]
    #[ignore]
    fn ffmpeg_samples_a_four_second_clip_up_to_its_last_frame() {
        let Some(bin) = Ffmpeg::locate() else { return };
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("weirdnet-test.mp4");
        let status = Command::new(&bin.ffmpeg)
            .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:size=640x360:rate=24:duration=4"])
            .args(["-f", "lavfi", "-i", "color=c=red:size=80x80:rate=24:duration=4"])
            .args(["-filter_complex", "[0][1]overlay=x='40+t*120':y=140", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status()
            .unwrap();
        assert!(status.success());
        let src = FfmpegCli::open(bin, &clip).unwrap();
        let p = src.probe().unwrap();
        assert_eq!((p.duration_ms, p.last_frame_ms()), (4_000, 3_958), "{p:?}");
        let e = src.frame_at(3_978, 448, 252).unwrap_err();
        assert!(e.message.contains("returned no frame") && !e.message.contains("mjpeg"), "{}", e.message);
        let qwen = ModelLimits::new(
            Some(32_768),
            MediaLimits::new().with_video_max_seconds(60).with_video_max_bytes(50_000_000).with_video_frames_per_minute(120),
        )
        .for_video_model(true);
        let s = sample("weirdnet-test.mp4", &src, "qwen3-vl-8b", &qwen, &VideoPrefs::default(), 100, false).unwrap();
        assert_eq!(s.frames.len(), 8, "{}", s.summary);
        let dense = ModelLimits::new(Some(32_768), MediaLimits::new().with_image_tokens(64).with_max_images(200));
        let s = sample("weirdnet-test.mp4", &src, "m", &dense, &VideoPrefs::default(), 100, false).unwrap();
        assert!(s.frames.len() > 90 && s.frames.iter().all(|f| f.at_ms <= 3_958), "{}", s.frames.len());
    }

    // ---- Native video (V4) ----

    fn video_limits(secs: Option<u32>, bytes: Option<u64>) -> ModelLimits {
        let mut m = MediaLimits::new().with_image_tokens(256);
        if let Some(s) = secs {
            m = m.with_video_max_seconds(s);
        }
        if let Some(b) = bytes {
            m = m.with_video_max_bytes(b);
        }
        ModelLimits::new(Some(32_768), m)
    }

    fn check(limits: &ModelLimits) -> WholeCheck<'_> {
        WholeCheck {
            takes_video: true,
            limits,
            max_request_bytes: Some(1_000_000),
            duration_ms: 30_000,
            bytes: 300_000,
            mime: Some("video/mp4"),
            trimmed: false,
            kept: true,
        }
    }

    #[test]
    fn a_clip_goes_whole_only_within_every_reported_limit() {
        let l = video_limits(Some(60), Some(500_000));
        let w = whole_clip(&check(&l)).unwrap();
        assert_eq!(w, Whole { mime: "video/mp4".into(), bytes: 300_000, max_request_bytes: 1_000_000 });

        let why = |c: WholeCheck| whole_clip(&c).unwrap_err();
        assert!(why(WholeCheck { takes_video: false, ..check(&l) }).contains("doesn't read video"));
        assert!(why(WholeCheck { trimmed: true, ..check(&l) }).contains("part of the clip"));
        assert!(why(WholeCheck { kept: false, ..check(&l) }).contains("isn't kept"));
        assert!(why(WholeCheck { mime: None, ..check(&l) }).contains("format"));
        assert!(why(WholeCheck { duration_ms: 60_001, ..check(&l) }).contains("longer than the 60 s"));
        assert!(whole_clip(&WholeCheck { duration_ms: 60_000, ..check(&l) }).is_ok(), "exactly the limit fits");
        assert!(why(WholeCheck { bytes: 500_001, ..check(&l) }).contains("bigger than"));
        assert!(why(WholeCheck { max_request_bytes: None, ..check(&l) }).contains("request size isn't reported"));
        // 300 000 bytes are 400 000 as base64, plus the `data:` prefix.
        assert!(why(WholeCheck { max_request_bytes: Some(400_000), ..check(&l) }).contains("over the"));
        assert!(whole_clip(&WholeCheck { max_request_bytes: Some(data_url_len("video/mp4", 300_000)), ..check(&l) }).is_ok());

        // A missing limit means frames, never a guess, and the reason names it.
        let none = video_limits(None, None);
        assert_eq!(why(check(&none)), "the model's video_seconds and video_bytes aren't reported");
        let no_bytes = video_limits(Some(60), None);
        assert_eq!(why(check(&no_bytes)), "the model's video_bytes isn't reported");
        let no_secs = video_limits(None, Some(500_000));
        assert_eq!(why(check(&no_secs)), "the model's video_seconds isn't reported");
    }

    #[test]
    fn data_url_size_mime_and_labels() {
        assert_eq!(data_url_len("video/mp4", 0), "data:video/mp4;base64,".len() as u64);
        assert_eq!(data_url_len("video/mp4", 3), 22 + 4);
        assert_eq!(data_url_len("video/mp4", 4), 22 + 8);
        let part = weirdnet_agent::ContentPart::video_bytes(&[1, 2, 3, 4], "video/mp4");
        let weirdnet_agent::ContentPart::VideoUrl { video_url } = part else { panic!("a video part") };
        assert_eq!(video_url.url.len() as u64, data_url_len("video/mp4", 4));
        assert_eq!(video_url.data_len(), Some(4));
        for (name, mime) in [
            ("a.MP4", Some("video/mp4")),
            ("a.m4v", Some("video/mp4")),
            ("a.mov", Some("video/quicktime")),
            ("a.webm", Some("video/webm")),
            ("a.mkv", Some("video/x-matroska")),
            ("a.avi", Some("video/x-msvideo")),
            ("a.gif", None),
            ("a", None),
        ] {
            assert_eq!(video_mime(Path::new(name)), mime, "{name}");
        }
        assert_eq!(size_label(900), "900 bytes");
        assert_eq!(size_label(3000), "3 KiB");
        assert_eq!(size_label(13_107_200), "12.5 MiB");
    }

    #[test]
    fn video_limits_are_override_keys_that_only_tighten() {
        let user = ModelLimits::parse("video_seconds=30 video_bytes=1000 video_frames_per_minute=60").unwrap();
        assert_eq!((user.media.video_max_seconds, user.media.video_max_bytes, user.media.video_frames_per_minute), (Some(30), Some(1000), Some(60)));
        assert_eq!(ModelLimits::parse(&user.to_text()).unwrap(), user, "round trip");
        let reported = video_limits(Some(60), Some(500));
        let eff = reported.with_override(&user);
        assert_eq!((eff.media.video_max_seconds, eff.media.video_max_bytes, eff.media.video_frames_per_minute), (Some(30), Some(500), Some(60)));
        let view = LimitsView::new("m", reported, user);
        assert_eq!(view.ignored(&user), vec!["video_bytes"], "a looser number than reported is ignored");
        assert!(ModelLimits::parse("video_seconds=0").is_err());
        assert!(OVERRIDE_KEYS.iter().any(|(k, _)| *k == "video_seconds"));
    }

    #[test]
    fn the_chip_says_whether_clips_go_whole() {
        let reported = limits(32_768, 256);
        let plain = LimitsView::new("m", reported, ModelLimits::default());
        assert_eq!(plain.whole_note(), "");
        let reads = plain.clone().with_video(true);
        assert!(reads.chip().ends_with("reads video, but its video_seconds and video_bytes aren't reported: clips go as frames"), "{}", reads.chip());
        let full = LimitsView::new("m", video_limits(Some(60), Some(20 * 1024 * 1024)), ModelLimits::default()).with_video(true);
        assert!(full.chip().ends_with(" · whole clips up to 60 s and 20.0 MiB"), "{}", full.chip());
    }

    #[test]
    fn refusals_that_send_the_frames_instead() {
        let bad = |m: &str| CoreError::new(ErrorKind::BadRequest, m);
        assert!(whole_refused(&bad(&format!("`gemma` does not take video, or {}", weirdnet_agent::remote::catalog::VIDEO_FALLBACK))));
        assert!(whole_refused(&bad(&format!("no model in the pool takes video; {}", weirdnet_agent::remote::catalog::VIDEO_FALLBACK))));
        assert!(whole_refused(&bad("the request is too large for the endpoint (413): over 4194304 bytes")));
        assert!(whole_refused(&CoreError::new(ErrorKind::Other, "protocol error: message of 40000000 bytes is over the 33554432-byte limit")));
        assert!(!whole_refused(&bad("the endpoint has no such address or model (404)")));
        assert!(!whole_refused(&CoreError::new(ErrorKind::Unavailable, "the endpoint failed (500)")));
        assert!(!whole_refused(&CoreError::new(ErrorKind::Refused, "the endpoint refused the API key")));
    }

    #[test]
    fn a_whole_clip_is_labelled_and_old_messages_read_as_frames() {
        let mut s = Sampled {
            summary: "Video".into(),
            duration_ms: 42_000,
            frames: vec![VideoFrame { at_ms: 0, mime: "image/jpeg".into(), data: "AAAA".into() }; 6],
            audio: None,
            clip: None,
            stored: None,
            whole: None,
            transcript: None,
        };
        assert_eq!(s.send_label(), "6 frames");
        assert_eq!(crate::video_play::bubble("c.mp4", &s), "video  c.mp4  0:42  6 frames  no sound sent");
        s.whole = Some(Whole { mime: "video/mp4".into(), bytes: 13_107_200, max_request_bytes: 33_554_432 });
        assert_eq!(s.send_label(), "whole clip (12.5 MiB)");
        assert_eq!(crate::video_play::bubble("c.mp4", &s), "video  c.mp4  0:42  whole clip (12.5 MiB)");
        assert_eq!(s.whole_summary("dir/c.mp4"), "Video \"c.mp4\", 00:42, sent whole.");
        let back: Sampled = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!(back.whole, s.whole, "it syncs with the message");
        let old: Sampled = serde_json::from_str(r#"{"summary":"","duration_ms":1,"frames":[]}"#).unwrap();
        assert_eq!(old.whole, None, "messages from before V4 go as frames");
        // In a later turn the clip goes as its frames: `content` never carries a video part.
        let a = crate::attach::Attachment::from_video("c.mp4", s);
        let sent = serde_json::to_string(&crate::attach::content("hi", &[a])).unwrap();
        assert!(!sent.contains("video_url") && sent.contains("image_url"));
    }
}
