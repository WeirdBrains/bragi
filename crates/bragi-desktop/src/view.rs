//! The window: draws `bragi-core`'s [`AppState`] and the current conversation, and turns
//! clicks and keys into `Core` actions. No behaviour lives here.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use bragi_core::demo::{DemoNode, Faults};
use bragi_core::files::{FileKind, FileOrigin};
use bragi_core::{
    AppState, Attachment, ChatEvent, ChatFile, ChatMessage, Choice, Config, Conversation, ConversationSummary, Core, LinkCheck, MessageState,
    ModelStatus, NodeSearch, PairState, Role, Target, Transport,
};
use gpui::{
    App, Bounds, Context, Entity, Focusable, Image, ImageFormat, KeyBinding, MouseButton, ObjectFit, ScrollHandle, SharedString, Task, WeakEntity,
    Window, WindowBounds, WindowDecorations, WindowOptions, actions, div, img, prelude::*, px, rgb, size,
};

use crate::markdown;
use crate::text_input::{self, TextInput, TextInputEvent};
use crate::theme::Theme;

mod delete;
mod endpoints;
mod models;
mod models_scenario;
mod on_device;
mod react;
mod settings_scenario;
mod stored_voices;
mod stored_voices_scenario;
mod themes;
mod training;
mod upload;
mod upload_scenario;
mod voice;
mod wake;

actions!(bragi, [Quit, Stop, ChatPageUp, ChatPageDown, ChatTop, ChatBottom]);

/// The picker's emoji beyond the quick bar.
const EXTRA_REACTIONS: [&str; 20] =
    ["🙏", "👏", "🔥", "😮", "😢", "😡", "🚀", "✅", "❌", "💡", "👀", "🙌", "💯", "🤯", "😅", "🥳", "😍", "🤝", "⭐", "💀"];

/// The process exit code: 0 ok, 1 the scenario failed.
static EXIT: AtomicU8 = AtomicU8::new(0);

/// The tallest an open Thinking section grows before it scrolls, in pixels.
const THINKING_MAX_HEIGHT: f32 = 480.;
/// How many reasoning pages an open, finished Thinking section lays out at first.
const THINKING_FIRST_PAGES: usize = 3;
/// How many more pages "Show more" adds.
const THINKING_MORE_PAGES: usize = 8;

pub struct Launch {
    pub home: Option<PathBuf>,
    pub demo: bool,
    pub scenario: bool,
    /// Also serve the local API (`bragi serve`) on this loopback port, from this app's core.
    pub serve: Option<u16>,
}

struct Streaming {
    request_id: String,
    conversation: String,
}

/// An agent task's approval card, waiting for the user.
struct Card {
    request_id: String,
    ask: u64,
    summary: String,
    tier: String,
}

/// A reply's text, whether it was parsed while streaming, and its parsed Markdown.
type ParsedReply = (String, bool, Rc<bragi_core::markdown::Document>);
/// A message's file cards and what they were read from (its text and attachment lengths).
type FileCards = ((usize, usize), Rc<Vec<ChatFile>>);

pub struct BragiView {
    core: Core,
    theme: Theme,
    state: AppState,
    conversations: Vec<ConversationSummary>,
    current: Option<Conversation>,
    model: Option<String>,
    streaming: Option<Streaming>,
    prompt: Entity<TextInput>,
    link_input: Entity<TextInput>,
    link_check: Option<LinkCheck>,
    /// The link code was just copied (the Copy button says so for a moment).
    copied: bool,
    /// Files chosen for the next message, the path box that adds one, and agent mode.
    attachments: Vec<Attachment>,
    attach_input: Entity<TextInput>,
    attach_open: bool,
    /// The video limits chip for the model the next message goes to, the editor for this
    /// device's override (`context=8192 image_tokens=256`), and a clip being sampled (LF-43).
    video_limits: Option<bragi_core::video::LimitsView>,
    video_limits_open: bool,
    video_limits_input: Entity<TextInput>,
    video_busy: bool,
    agent: bool,
    card: Option<Card>,
    notice: Option<String>,
    /// Thinking sections the user opened or closed, by conversation and message index (the
    /// default: open while the model reasons, closed once the answer starts).
    thinking_flipped: std::collections::HashSet<(String, usize)>,
    /// Open Thinking sections the reader asked to show more pages of, by conversation and
    /// message index: how many pages they show (a long reasoning is laid out a page at a time).
    thinking_pages: std::collections::HashMap<(String, usize), usize>,
    /// When the streaming answer's first reasoning arrived, for the live elapsed time.
    thinking_since: Option<Instant>,
    scroll: ScrollHandle,
    /// Follow the newest text; false once the reader scrolls up.
    stick: bool,
    /// A scroll gesture moved the list: re-read whether it sits at the bottom on the next frame.
    recheck: bool,
    /// The scrollbar thumb is being dragged.
    dragging: bool,
    /// The message whose extra-emoji picker is open.
    react_picker: Option<String>,
    close_only: bool,
    /// The monospace family for code, and the code block or message just copied ("Copied").
    mono: SharedString,
    copied_block: Option<SharedString>,
    /// Each shown reply's parsed Markdown, by message key, kept until its text changes.
    markdown: RefCell<HashMap<String, ParsedReply>>,
    /// Each shown message's file cards, by `<conversation>/<message id>`, kept until its text
    /// changes, and the image previews, by `<conversation>/<file id>` (`None`: not a picture
    /// this toolkit draws).
    files: RefCell<HashMap<String, FileCards>>,
    previews: RefCell<HashMap<String, Option<Arc<Image>>>>,
    /// The audio clip playing or paused (one at a time, in the chat on screen), the file being
    /// decoded for it, and the timer that redraws the time while it plays.
    deck: bragi_core::audio::Deck,
    player: Option<crate::audio::Player>,
    audio_loading: Option<String>,
    audio_tick: Option<Task<()>>,
    /// The clip playing inline (one media clip at a time with the audio files: the same
    /// `deck`), the one being opened, why a clip can't play inline (by file id), and the timer
    /// that moves the picture (LF-43, V2).
    video: Option<crate::video::VideoPlayback>,
    video_opening: Option<String>,
    video_fallbacks: HashMap<String, bragi_core::video_play::Fallback>,
    video_tick: Option<Task<()>>,
    /// The player put the window fullscreen (and puts it back when it leaves fullscreen).
    video_window_fullscreen: bool,
    /// What is being read aloud (`<message id>#speech`) or transcribed (`chip:<name>`,
    /// `file:<id>`) right now.
    voice_busy: Option<String>,
    /// A microphone recording in progress (the Record button).
    recorder: Option<crate::record::Recorder>,
    /// Deleting history (see `delete`): the delete waiting to be confirmed, the typed word Clear
    /// all history wants, the last delete while it can be undone, and the Settings view.
    confirm: Option<delete::Confirm>,
    confirm_input: Entity<TextInput>,
    deleted: Option<bragi_core::Deleted>,
    settings_open: bool,
    /// Hide the history sidebar (remembered in the profile).
    sidebar_collapsed: bool,
    /// The Theme screen (see `themes`) and its name/path and hex boxes.
    themes_open: bool,
    themes: themes::Themes,
    theme_input: Entity<TextInput>,
    hex_input: Entity<TextInput>,
    /// The Models screen (see `models`).
    models_open: bool,
    models: models::Models,
    models_query: Entity<TextInput>,
    models_scroll: ScrollHandle,
    /// The Training toggle on the Models screen (see `training`).
    training: training::Training,
    /// The upload dialog's name and license fields.
    upload_name: Entity<TextInput>,
    upload_license: Entity<TextInput>,
    upload_rollout: Entity<TextInput>,
    /// The new rollout version's share, in percent (0 to 100).
    upload_canary: Entity<TextInput>,
    /// Settings, Your voices (see `stored_voices`): the card, and its name, transcript and path boxes.
    voices: stored_voices::Voices,
    voice_name: Entity<TextInput>,
    voice_text: Entity<TextInput>,
    voice_path: Entity<TextInput>,
    /// Unfinished uploads (Resume), as `bragi-core` keeps them.
    models_pending: Vec<bragi_core::PendingUpload>,
    /// Endpoints, links, folders and the target picker (see `endpoints`).
    prefs: endpoints::Prefs,
    fields: endpoints::Fields,
    _tasks: Vec<Task<()>>,
}

/// Under a tiling window manager the title bar offers close only.
fn tiling_wm() -> bool {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
    ["hyprland", "sway", "i3", "niri", "river", "bspwm", "qtile", "awesome", "dwm"].iter().any(|w| desktop.contains(w))
        || std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
        || std::env::var_os("SWAYSOCK").is_some()
        || std::env::var_os("I3SOCK").is_some()
}

/// Applies a delta at its offset (a continued or restarted answer lines up by offset).
fn splice(text: &mut String, offset: u64, delta: &str) {
    let keep: String = text.chars().take(offset as usize).collect();
    *text = keep + delta;
}

impl BragiView {
    fn new(core: Core, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let theme = Theme::from_palette(&core.appearance().palette());
        let prompt = cx.new(|cx| TextInput::new("Ask anything…", theme, cx));
        let link_input = cx.new(|cx| TextInput::new("Link code or node address", theme, cx));
        let attach_input = cx.new(|cx| TextInput::new("Path of a text, image, audio or video file…", theme, cx));
        let video_limits_input = cx.new(|cx| TextInput::new("context=8192 image_tokens=256 max_images=8", theme, cx));
        cx.subscribe_in(&video_limits_input, window, |this, _, ev: &TextInputEvent, _, cx| {
            if let TextInputEvent::Submit { .. } = ev {
                this.save_video_limits(false, cx);
            }
        })
        .detach();
        let confirm_input = cx.new(|cx| TextInput::new(delete::CLEAR_WORD, theme, cx));
        cx.subscribe_in(&confirm_input, window, |this, _, ev: &TextInputEvent, _, cx| match ev {
            TextInputEvent::Submit { .. } => this.confirm_delete(false, cx),
            TextInputEvent::Cancel => this.cancel_confirm(cx),
            _ => cx.notify(),
        })
        .detach();
        cx.subscribe_in(&attach_input, window, |this, _, ev: &TextInputEvent, _, cx| {
            if let TextInputEvent::Submit { .. } = ev {
                this.attach_typed(cx);
            }
        })
        .detach();
        cx.subscribe_in(&prompt, window, |this, _, ev: &TextInputEvent, window, cx| match ev {
            TextInputEvent::Submit { .. } => this.send(window, cx),
            TextInputEvent::Cancel => this.stop(cx),
            _ => {}
        })
        .detach();
        let mut w = core.watch();
        let follow = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                let s = w.borrow_and_update().clone();
                if this.update(cx, |v, cx| v.on_state(s, cx)).is_err() {
                    return;
                }
                if w.changed().await.is_err() {
                    return;
                }
            }
        });
        let state = core.state();
        let conversations = core.conversations(0, 100).unwrap_or_default();
        window.focus(&prompt.focus_handle(cx), cx);
        let fields = endpoints::Fields::new(theme, cx);
        for input in [&fields.name, &fields.url, &fields.key, &fields.model] {
            cx.subscribe_in(input, window, |this, _, ev: &TextInputEvent, _, cx| match ev {
                TextInputEvent::Submit { .. } => this.form_save(cx),
                TextInputEvent::Cancel => this.close_form(cx),
                _ => {}
            })
            .detach();
        }
        let models_query = cx.new(|cx| TextInput::new("Search Hugging Face (GGUF), such as deepseek or qwen", theme, cx));
        cx.subscribe_in(&models_query, window, |this, _, ev: &TextInputEvent, _, cx| {
            if let TextInputEvent::Submit { .. } = ev {
                this.models_search(cx);
            }
        })
        .detach();
        let upload_name = cx.new(|cx| TextInput::new("my-model-q4_k_m", theme, cx));
        let upload_license = cx.new(|cx| TextInput::new("mit", theme, cx));
        let upload_rollout = cx.new(|cx| TextInput::new("support", theme, cx));
        let upload_canary = cx.new(|cx| TextInput::new("0", theme, cx));
        let voice_name = cx.new(|cx| TextInput::new("My voice", theme, cx));
        let voice_text = cx.new(|cx| TextInput::new("What you say in the clip", theme, cx));
        let voice_path = cx.new(|cx| TextInput::new("Path of a WAV file…", theme, cx));
        let theme_input = cx.new(|cx| TextInput::new("Name or path", theme, cx));
        cx.subscribe_in(&theme_input, window, |this, _, ev: &TextInputEvent, _, cx| match ev {
            TextInputEvent::Submit { .. } => this.theme_ask_submit(cx),
            TextInputEvent::Cancel => this.theme_ask_cancel(cx),
            _ => {}
        })
        .detach();
        let hex_input = cx.new(|cx| TextInput::new("#rrggbb", theme, cx));
        cx.subscribe_in(&hex_input, window, |this, _, ev: &TextInputEvent, _, cx| {
            if let TextInputEvent::Changed = ev {
                this.hex_changed(cx);
            }
        })
        .detach();
        let sidebar_collapsed = core.appearance().preference().sidebar_collapsed;
        let mut this = Self {
            core,
            theme,
            state,
            conversations,
            current: None,
            model: None,
            streaming: None,
            prompt,
            link_input,
            link_check: None,
            copied: false,
            mono: markdown::pick_mono(&cx.text_system().all_font_names()),
            copied_block: None,
            markdown: RefCell::default(),
            files: RefCell::default(),
            previews: RefCell::default(),
            deck: bragi_core::audio::Deck::default(),
            player: None,
            audio_loading: None,
            audio_tick: None,
            video: None,
            video_opening: None,
            video_fallbacks: HashMap::new(),
            video_tick: None,
            video_window_fullscreen: false,
            voice_busy: None,
            recorder: None,
            attachments: Vec::new(),
            attach_input,
            attach_open: false,
            video_limits: None,
            video_limits_open: false,
            video_limits_input,
            video_busy: false,
            agent: false,
            card: None,
            notice: None,
            thinking_flipped: Default::default(),
            thinking_pages: Default::default(),
            thinking_since: None,
            scroll: ScrollHandle::new(),
            stick: true,
            recheck: false,
            dragging: false,
            react_picker: None,
            close_only: tiling_wm(),
            confirm: None,
            confirm_input,
            deleted: None,
            settings_open: false,
            sidebar_collapsed,
            themes_open: false,
            themes: themes::Themes::default(),
            theme_input,
            hex_input,
            models_open: false,
            models: models::Models { serve: true, ..Default::default() },
            models_query,
            models_scroll: ScrollHandle::new(),
            training: training::Training::default(),
            upload_name,
            upload_license,
            upload_rollout,
            upload_canary,
            voices: stored_voices::Voices::default(),
            voice_name,
            voice_text,
            voice_path,
            models_pending: Vec::new(),
            prefs: endpoints::Prefs::default(),
            fields,
            _tasks: vec![follow],
        };
        this.refresh_prefs();
        this
    }

    fn on_state(&mut self, s: AppState, cx: &mut Context<Self>) {
        if let Some(m) = &self.model
            && s.catalog.model(m).is_none()
        {
            self.model = None;
        }
        let old_pool = self.state.pool.as_ref().map(|p| p.id.clone());
        // The on-device model became ready or stopped being: the picker changes with it.
        let picker_changed = self.state.on_device.ready() != s.on_device.ready();
        self.state = s;
        if picker_changed {
            self.refresh_prefs();
        }
        if old_pool != self.state.pool.as_ref().map(|p| p.id.clone()) && old_pool.is_some() {
            self.current = None;
            self.reload();
        }
        // History from another device arrives with a state wake-up; redraw it unless an answer
        // is streaming in (that has its own redraws).
        if self.streaming.is_none() && self.state.online {
            self.reload();
        }
        cx.notify();
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
        if let Err(e) = self.core.appearance().set_sidebar_collapsed(self.sidebar_collapsed) {
            self.notice = Some(e.message);
        }
        cx.notify();
    }

    fn model(&self) -> Option<String> {
        self.model.clone().or_else(|| self.state.catalog.default_model().map(str::to_string))
    }

    fn reload(&mut self) {
        self.conversations = self.core.conversations(0, 100).unwrap_or_default();
        self.refresh_prefs();
        if let Some(c) = &self.current {
            self.current = self.core.conversation(&c.id).ok();
        }
    }

    // ---- actions (buttons, keys and the scenario all come here) ----------------------------

    pub fn show_code(&mut self, cx: &mut Context<Self>) {
        let core = self.core.clone();
        let job = self.core.handle().spawn(async move { core.pair_offer().await });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let r = job.await;
            let _ = this.update(cx, |v, cx| {
                v.copied = false;
                match r {
                    // Also on stdout, so the code is never stuck in the window.
                    Ok(Ok(link)) => println!("bragi: link code: {link}"),
                    Ok(Err(e)) => v.notice = Some(e.message),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Puts the link code on the clipboard and says so for two seconds.
    pub fn copy_code(&mut self, cx: &mut Context<Self>) {
        let PairState::Offering { link, .. } = &self.state.pair else { return };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone()));
        self.copied = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |v, cx| {
                v.copied = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Copies `text` (a code block, or a whole reply as its raw Markdown); its button says
    /// "Copied" for a moment.
    pub fn copy_text(&mut self, id: SharedString, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        self.copied_block = Some(id.clone());
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |v, cx| {
                if v.copied_block.as_ref() == Some(&id) {
                    v.copied_block = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// A reply's Markdown, parsed once per text (streaming text is parsed tolerantly).
    fn parsed(&self, key: &str, text: &str, streaming: bool) -> Rc<bragi_core::markdown::Document> {
        let mut cache = self.markdown.borrow_mut();
        if let Some((t, s, doc)) = cache.get(key)
            && t == text
            && *s == streaming
        {
            return doc.clone();
        }
        let doc = Rc::new(if streaming { bragi_core::markdown::parse_streaming(text) } else { bragi_core::markdown::parse(text) });
        cache.insert(key.to_string(), (text.to_string(), streaming, doc.clone()));
        doc
    }

    pub fn confirm_code(&mut self, matches: bool, cx: &mut Context<Self>) {
        if let Err(e) = self.core.pair_confirm(matches) {
            self.notice = Some(e.message);
        }
        cx.notify();
    }

    pub fn new_chat(&mut self, cx: &mut Context<Self>) {
        self.core.dismiss_node_search();
        self.current = None;
        self.settings_open = false;
        self.models_open = false;
        self.themes_open = false;
        cx.notify();
    }

    pub fn open(&mut self, id: &str, cx: &mut Context<Self>) {
        self.current = self.core.conversation(id).ok();
        self.settings_open = false;
        self.models_open = false;
        self.themes_open = false;
        self.jump_to_latest();
        cx.notify();
    }

    /// Go to the newest message and follow it again.
    fn jump_to_latest(&mut self) {
        self.stick = true;
        self.scroll.scroll_to_bottom();
    }

    /// New text arrived: stay at the bottom unless the reader scrolled up.
    fn follow_bottom(&mut self) {
        if self.stick {
            self.scroll.scroll_to_bottom();
        }
    }

    fn at_bottom(&self) -> bool {
        self.scroll.max_offset().y <= px(0.) || self.scroll.offset().y <= -self.scroll.max_offset().y + px(4.)
    }

    /// Scroll the list by `dy` (positive moves down); `None` goes to an end.
    fn scroll_by(&mut self, dy: Option<f32>, to_top: bool, cx: &mut Context<Self>) {
        let max = self.scroll.max_offset().y;
        let mut o = self.scroll.offset();
        o.y = match dy {
            Some(d) => (o.y - px(d)).clamp(-max, px(0.)),
            None if to_top => px(0.),
            None => -max,
        };
        self.scroll.set_offset(o);
        self.recheck = true;
        cx.notify();
    }

    fn page(&self) -> f32 {
        (self.scroll.bounds().size.height.as_f32() * 0.9).max(80.)
    }

    /// Put the list where the scrollbar was grabbed.
    fn drag_to(&mut self, y: gpui::Pixels, cx: &mut Context<Self>) {
        let b = self.scroll.bounds();
        let max = self.scroll.max_offset().y;
        if b.size.height <= px(0.) || max <= px(0.) {
            return;
        }
        let frac = ((y - b.origin.y) / b.size.height).clamp(0., 1.);
        self.scroll.set_offset(gpui::point(self.scroll.offset().x, -max * frac));
        self.recheck = true;
        cx.notify();
    }

    /// Marks the open conversation for training, or withdraws it.
    pub fn set_training(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(c) = &self.current else { return };
        let id = c.id.clone();
        match self.core.set_training(&id, on) {
            Ok(()) => {
                self.current = self.core.conversation(&id).ok();
                self.notice = Some(if on {
                    "Marked for training: your Ymir nodes may export this chat as training data, on your own devices, without system prompts, attachments, tool results or reasoning. Click again to withdraw it.".into()
                } else {
                    "This chat is no longer used for training.".into()
                });
            }
            Err(e) => self.notice = Some(e.message),
        }
        cx.notify();
    }

    /// Toggles a reaction on a message of the open conversation (the same one again removes it).
    pub fn react(&mut self, message: &str, emoji: &str, cx: &mut Context<Self>) {
        self.react_picker = None;
        let Some(c) = &self.current else { return };
        match self.core.react(&c.id, message, emoji) {
            Ok(_) => self.current = self.core.conversation(&c.id).ok(),
            Err(e) => self.notice = Some(e.message),
        }
        cx.notify();
    }

    pub fn toggle_react_picker(&mut self, message: &str, cx: &mut Context<Self>) {
        self.react_picker = if self.react_picker.as_deref() == Some(message) { None } else { Some(message.to_string()) };
        cx.notify();
    }

    pub fn pick_model(&mut self, id: &str, cx: &mut Context<Self>) {
        self.core.dismiss_node_search();
        self.model = Some(id.to_string());
        cx.notify();
    }

    pub fn set_prompt(&mut self, text: &str, cx: &mut Context<Self>) {
        self.prompt.update(cx, |p, cx| p.set_text(text, cx));
    }

    pub fn toggle_attach(&mut self, cx: &mut Context<Self>) {
        self.attach_open = !self.attach_open;
        cx.notify();
    }

    pub fn toggle_agent(&mut self, cx: &mut Context<Self>) {
        self.agent = !self.agent;
        cx.notify();
    }

    /// Adds the file named in the path box to the next message.
    /// Save on a file card: the system save dialog, starting in Downloads.
    pub fn save_file(&mut self, file: &ChatFile, cx: &mut Context<Self>) {
        let Some(conv) = self.current.as_ref().map(|c| c.id.clone()) else { return };
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        let dir = [home.join("Downloads"), home].into_iter().find(|d| d.is_dir()).unwrap_or_else(|| PathBuf::from("."));
        let rx = cx.prompt_for_new_path(&dir, Some(&file.name));
        let id = file.id.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let picked = rx.await;
            let _ = this.update(cx, |v, cx| {
                match picked {
                    Ok(Ok(Some(dest))) => v.save_file_to(&conv, &id, &dest, cx),
                    Ok(Err(e)) => v.notice = Some(format!("No save dialog could open ({e}).")),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Play or pause on an audio file's card. Another clip stops first; the file is decoded
    /// off the UI thread.
    pub fn play_file(&mut self, file: &ChatFile, cx: &mut Context<Self>) {
        let Some(conv) = self.current.as_ref().map(|c| c.id.clone()) else { return };
        if self.deck.is(&conv, &file.id) {
            if let Some(p) = &mut self.player {
                p.toggle();
                self.tick_audio(cx);
            }
            cx.notify();
            return;
        }
        self.deck.start(&conv, &file.id);
        self.player = None;
        self.video = None;
        let bytes = match self.core.file_bytes(&conv, &file.id) {
            Ok((_, b)) => b,
            Err(e) => {
                self.deck.stop();
                self.notice = Some(e.message);
                cx.notify();
                return;
            }
        };
        let (name, id) = (file.name.clone(), file.id.clone());
        let job = cx.background_executor().spawn(async move { bragi_core::audio::decode(bytes, &name) });
        self.audio_loading = Some(id.clone());
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let r = job.await;
            let _ = this.update(cx, |v, cx| {
                if v.audio_loading.as_deref() == Some(id.as_str()) {
                    v.audio_loading = None;
                }
                // Another clip, or another chat, since.
                if !v.deck.is(&conv, &id) {
                    return;
                }
                match r {
                    Ok(pcm) => {
                        v.player = Some(crate::audio::Player::open(&conv, &id, pcm));
                        v.tick_audio(cx);
                    }
                    Err(e) => {
                        v.deck.stop();
                        v.notice = Some(e.message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Play or pause the clip of attachment `key` (`<message id>#a<n>`) inline. Another clip
    /// (audio or video) stops first. The soundtrack is read and decoded off the UI thread; when the
    /// clip can't play here the card says why and offers the system player.
    pub fn play_video(&mut self, key: &str, sampled: &bragi_core::video::Sampled, then_seek: Option<u64>, cx: &mut Context<Self>) {
        let Some(conv) = self.current.as_ref().map(|c| c.id.clone()) else { return };
        if let Some(v) = self.video.as_mut().filter(|v| v.key == key && v.conversation == conv) {
            match then_seek {
                Some(ms) => v.seek(ms),
                None => v.toggle(),
            }
            self.tick_video(cx);
            return cx.notify();
        }
        let clip = match self.core.playable_clip(sampled) {
            Ok(p) => p,
            Err(why) => {
                self.video_fallbacks.insert(key.to_string(), why);
                return cx.notify();
            }
        };
        let Some(bin) = bragi_core::video::Ffmpeg::locate() else {
            self.video_fallbacks.insert(key.to_string(), bragi_core::video_play::Fallback::NoDecoder);
            return cx.notify();
        };
        self.deck.start(&conv, key);
        self.player = None;
        self.video = None;
        self.video_fallbacks.remove(key);
        self.video_opening = Some(key.to_string());
        let (path, key) = (clip.clone(), key.to_string());
        let job = cx.background_executor().spawn(async move {
            use bragi_core::video::FrameSource as _;
            let probe = bragi_core::video::FfmpegCli::open(bin.clone(), &path)?.probe()?;
            let sound = match bragi_core::video_play::soundtrack(&bin, &path)? {
                Some(wav) => Some(bragi_core::audio::decode(wav, "soundtrack.wav")?),
                None => None,
            };
            Ok::<_, bragi_core::CoreError>((bin, probe, sound))
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let r = job.await;
            let _ = this.update(cx, |v, cx| {
                if v.video_opening.as_deref() == Some(key.as_str()) {
                    v.video_opening = None;
                }
                if !v.deck.is(&conv, &key) {
                    return;
                }
                match r {
                    Ok((bin, probe, sound)) => {
                        let (fps, width) = bragi_core::video_play::decode_shape(probe.fps, probe.width);
                        let decode_path = clip.clone();
                        let start: crate::video::StartDecode = Box::new(move |at| {
                            bragi_core::video_play::Decoder::start(&bin, &decode_path, at, fps, width).map(crate::video::Feed::Ffmpeg)
                        });
                        let has_sound = sound.is_some();
                        let pcm = sound.unwrap_or_else(|| bragi_core::video_play::silence(probe.duration_ms));
                        let device = !std::env::var("BRAGI_AUDIO").is_ok_and(|x| x == "null");
                        let mut p = crate::video::VideoPlayback::open(&conv, &key, pcm, has_sound, device, start);
                        if let Some(ms) = then_seek {
                            p.seek(ms);
                        }
                        v.video = Some(p);
                        v.tick_video(cx);
                    }
                    Err(e) => {
                        v.deck.stop();
                        v.video_fallbacks.insert(key.clone(), bragi_core::video_play::Fallback::CantDecode(e.message));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Moves the picture along while a clip plays (about 15 times a second).
    fn tick_video(&mut self, cx: &mut Context<Self>) {
        if self.video_tick.is_some() {
            return;
        }
        self.video_tick = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(66)).await;
                let go = this
                    .update(cx, |v, cx| {
                        let Some(p) = v.video.as_mut() else {
                            v.video_tick = None;
                            return false;
                        };
                        p.tick(Instant::now());
                        if let Some(why) = p.fallback.clone() {
                            v.video_fallbacks.insert(p.key.clone(), why);
                        }
                        cx.notify();
                        let go = p.playing();
                        if !go {
                            v.video_tick = None;
                        }
                        go
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            }
        }));
    }

    pub fn seek_video(&mut self, fraction: f64, cx: &mut Context<Self>) {
        if let Some(p) = self.video.as_mut() {
            p.seek(bragi_core::audio::seek_ms(fraction, p.duration_ms));
            p.tick(Instant::now());
            cx.notify();
        }
    }

    /// The clip fills the window, or back to its card.
    pub fn fullscreen_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.video.as_mut() {
            p.toggle_fullscreen();
            self.sync_window_fullscreen(window);
            cx.notify();
        }
    }

    /// Puts the window fullscreen with the player, and back when the player leaves fullscreen
    /// (Escape, the button, a fallback, another chat), unless the user made it fullscreen.
    fn sync_window_fullscreen(&mut self, window: &mut Window) {
        let want = self.video.as_ref().is_some_and(|p| p.fullscreen);
        match crate::video::window_fullscreen(want, self.video_window_fullscreen, window.is_fullscreen()) {
            Some(on) => {
                window.toggle_fullscreen();
                self.video_window_fullscreen = on;
            }
            None if !want => self.video_window_fullscreen = false,
            None => {}
        }
    }

    pub fn mute_video(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.video.as_mut() {
            p.toggle_mute(!std::env::var("BRAGI_AUDIO").is_ok_and(|x| x == "null"));
            cx.notify();
        }
    }

    /// The clip in the system player (`xdg-open`, `open`, `start`).
    pub fn open_video_externally(&mut self, sampled: &bragi_core::video::Sampled, cx: &mut Context<Self>) {
        let r = self
            .core
            .playable_clip(sampled)
            .map_err(|why| why.message())
            .and_then(|p| bragi_core::video_play::open_externally(&p).map_err(|e| e.message));
        if let Some(p) = self.video.as_mut().filter(|p| p.playing()) {
            p.toggle();
        }
        self.notice = Some(match r {
            Ok(()) => "Opened in the system player.".into(),
            Err(e) => e,
        });
        cx.notify();
    }

    /// A click on the seek bar of file `id`, at `fraction` of its length.
    pub fn seek_file(&mut self, id: &str, fraction: f64, cx: &mut Context<Self>) {
        if let Some(p) = self.player.as_mut().filter(|p| p.file == id) {
            p.seek(bragi_core::audio::seek_ms(fraction, p.duration_ms));
            cx.notify();
        }
    }

    /// Redraws the time while a clip plays.
    fn tick_audio(&mut self, cx: &mut Context<Self>) {
        if self.audio_tick.is_some() {
            return;
        }
        self.audio_tick = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let go = this
                    .update(cx, |v, cx| {
                        cx.notify();
                        let go = v.player.as_ref().is_some_and(|p| p.playing());
                        if !go {
                            v.audio_tick = None;
                        }
                        go
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            }
        }));
    }

    /// Saves file `id` of conversation `conv` at `dest` (a file path, or a folder) and says where.
    pub fn save_file_to(&mut self, conv: &str, id: &str, dest: &Path, cx: &mut Context<Self>) {
        self.notice = Some(match self.core.save_file(conv, id, dest) {
            Ok(at) => format!("Saved to {}", at.display()),
            Err(e) => e.message,
        });
        cx.notify();
    }

    pub fn attach_typed(&mut self, cx: &mut Context<Self>) {
        let path = self.attach_input.read(cx).text().trim().to_string();
        self.attach_path(&path, cx);
    }

    pub fn attach_path(&mut self, path: &str, cx: &mut Context<Self>) {
        let path = match path.strip_prefix("~/") {
            Some(rest) => std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest)).unwrap_or_else(|| PathBuf::from(path)),
            None => PathBuf::from(path),
        };
        // A video is sampled off the UI thread for the model the message goes to, sized from the
        // pool's or the endpoint's limits (LF-43).
        if bragi_core::video::is_video_path(&path) {
            return self.attach_video(path, cx);
        }
        let attached = Attachment::from_path(&path);
        match attached {
            Ok(a) => {
                self.attachments.push(a);
                self.attach_input.update(cx, |i, cx| i.set_text("", cx));
                self.attach_open = false;
                self.notice = None;
            }
            Err(e) => self.notice = Some(e.message),
        }
        cx.notify();
    }

    /// Where a clip for the next message goes and the model it is sized for: an endpoint's model
    /// when the chat goes to an endpoint, else the picked model or the pool's default.
    fn video_target(&self) -> Result<(Option<Target>, String), String> {
        let target = match &self.current {
            Some(c) => self.core.session_target(&c.id).target,
            None => self.prefs.new_target.clone(),
        };
        if let Some(Target::Endpoint { model, .. }) = &target {
            return if model.is_empty() {
                Err("Pick the endpoint's model first: a video is sampled for the model it goes to.".into())
            } else {
                Ok((target.clone(), model.clone()))
            };
        }
        self.model().map(|m| (target, m)).ok_or_else(|| "Pick a model first: a video is sampled for the model it goes to.".into())
    }

    fn attach_video(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.video_busy || self.attachments.iter().any(|a| matches!(a.media, Some(bragi_core::Media::Video(_)))) {
            self.notice = Some("One video per message.".into());
            return cx.notify();
        }
        let (target, model) = match self.video_target() {
            Ok(t) => t,
            Err(e) => {
                self.notice = Some(e);
                return cx.notify();
            }
        };
        let history: Vec<&str> = self.current.as_ref().map(|c| c.messages.iter().map(|m| m.text.as_str()).collect()).unwrap_or_default();
        let reserved = bragi_core::video::history_tokens(history);
        let core = self.core.clone();
        let job = self.core.handle().spawn(async move {
            let plan = core.video_plan(target.as_ref(), &model).await?;
            let prefs = core.video_prefs();
            let core2 = core.clone();
            let model2 = model.clone();
            let (path2, prefs2) = (path.clone(), prefs.clone());
            let a = tokio::task::spawn_blocking(move || core2.attach_video_file(&path2, &model2, &plan, &prefs2, reserved))
                .await
                .map_err(|e| bragi_core::CoreError::new(bragi_core::ErrorKind::Other, e.to_string()))??;
            // A model that can't hear gets what was said, between the frames.
            let (a, note) = core.add_clip_transcript(target.as_ref(), a, &path, &prefs).await;
            let view = core.video_limits_view(target.as_ref(), &model).await.ok();
            Ok::<_, bragi_core::CoreError>((a, view, note))
        });
        self.video_busy = true;
        self.notice = Some("Reading frames…".into());
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let r = job.await.map_err(|e| e.to_string()).and_then(|r| r.map_err(|e| e.message));
            let _ = this.update(cx, |v, cx| {
                v.video_busy = false;
                match r {
                    Ok((a, view, note)) => {
                        v.attachments.push(a);
                        v.attach_input.update(cx, |i, cx| i.set_text("", cx));
                        v.attach_open = false;
                        v.notice = note;
                        if view.is_some() {
                            v.video_limits = view;
                        }
                    }
                    Err(e) => {
                        v.notice = Some(e);
                        v.open_video_limits(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the video limits editor for the model the next message goes to, with this device's
    /// override in it and the chip above it.
    pub fn open_video_limits(&mut self, cx: &mut Context<Self>) {
        let (target, model) = match self.video_target() {
            Ok(t) => t,
            Err(e) => {
                self.notice = Some(e);
                return cx.notify();
            }
        };
        let core = self.core.clone();
        let job = self.core.handle().spawn(async move { core.video_limits_view(target.as_ref(), &model).await });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let r = job.await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(Ok(view)) => {
                        let text = view.user.to_text();
                        v.video_limits_input.update(cx, |i, cx| i.set_text(&text, cx));
                        v.video_limits = Some(view);
                        v.video_limits_open = true;
                    }
                    Ok(Err(e)) => v.notice = Some(e.message),
                    Err(e) => v.notice = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Saves the editor's limits for the model (`clear`: removes them). Says which values are
    /// ignored because the override only tightens what the model reports.
    pub fn save_video_limits(&mut self, clear: bool, cx: &mut Context<Self>) {
        let Some(view) = self.video_limits.clone() else { return };
        let user = if clear {
            bragi_core::video::ModelLimits::default()
        } else {
            match bragi_core::video::ModelLimits::parse(self.video_limits_input.read(cx).text()) {
                Ok(l) => l,
                Err(e) => {
                    self.notice = Some(e.message);
                    return cx.notify();
                }
            }
        };
        if let Err(e) = self.core.set_video_override(&view.model, user) {
            self.notice = Some(e.message);
            return cx.notify();
        }
        let ignored = view.ignored(&user);
        let next = bragi_core::video::LimitsView::new(view.model.clone(), view.reported, user);
        self.notice = Some(if clear {
            format!("Cleared your video limits for {}.", view.model)
        } else if ignored.is_empty() {
            format!("Saved your video limits for {}.", view.model)
        } else {
            format!("Saved. {} can only tighten what {} reports, so it is ignored.", ignored.join(", "), view.model)
        });
        if clear {
            self.video_limits_input.update(cx, |i, cx| i.set_text("", cx));
        }
        self.video_limits = Some(next);
        cx.notify();
    }

    pub fn detach(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.attachments.len() {
            self.attachments.remove(index);
        }
        cx.notify();
    }

    pub fn answer_card(&mut self, choice: Choice, cx: &mut Context<Self>) {
        if let Some(c) = self.card.take() {
            self.core.approve(&c.request_id, c.ask, choice);
        }
        cx.notify();
    }

    pub fn send(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.core.dismiss_node_search();
        if self.streaming.is_some() {
            return;
        }
        let text = self.prompt.read(cx).text().to_string();
        let conv = self.current.as_ref().map(|c| c.id.clone());
        let files = std::mem::take(&mut self.attachments);
        let sent = if self.agent {
            self.core.send_agent(conv.as_deref(), &text, None, None, files.clone())
        } else {
            let target = if conv.is_none() { self.prefs.new_target.clone() } else { None };
            self.core.send_to(conv.as_deref(), &text, self.model(), files.clone(), target)
        };
        match sent {
            Err(e) => {
                self.attachments = files;
                self.notice = Some(e.message);
            }
            Ok(h) => {
                self.prompt.update(cx, |p, cx| p.set_text("", cx));
                self.follow(h, cx);
            }
        }
        cx.notify();
    }

    /// Escape (or ■ Stop): leaves a fullscreen clip first, otherwise stops the answer.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if self.video.as_mut().is_some_and(|p| p.exit_fullscreen()) {
            return cx.notify();
        }
        if let Some(s) = &self.streaming {
            self.core.cancel(&s.request_id);
        }
        cx.notify();
    }

    pub fn continue_answer(&mut self, cx: &mut Context<Self>) {
        let Some(c) = &self.current else { return };
        match self.core.continue_answer(&c.id, self.model.clone()) {
            Ok(h) => self.follow(h, cx),
            Err(e) => self.notice = Some(e.message),
        }
        cx.notify();
    }

    pub fn link_device(&mut self, cx: &mut Context<Self>) {
        let link = self.link_input.read(cx).text().to_string();
        // A node address (`/ip4/…/tcp/4848/p2p/…`, from `ymirctl pool addresses`) rather than a code:
        // dial that node from now on.
        self.core.dismiss_node_search();
        if bragi_core::is_node_address(&link) {
            // Progress and the outcome come as the core's node search (drawn below the chat, not
            // in red); only a refused address is an error.
            self.notice = self.core.add_node(&link).err().map(|e| e.message);
            self.link_input.update(cx, |i, cx| i.set_text("", cx));
            cx.notify();
            return;
        }
        let core = self.core.clone();
        let job = self.core.handle().spawn(async move { core.pair_accept(&link).await });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let r = job.await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(Ok(check)) => v.link_check = Some(check),
                    Ok(Err(e)) => v.notice = Some(e.message),
                    Err(e) => v.notice = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn link_confirm(&mut self, matches: bool, cx: &mut Context<Self>) {
        self.link_check = None;
        let core = self.core.clone();
        let job = self.core.handle().spawn(async move { core.pair_accept_confirm(matches).await });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let r = job.await;
            let _ = this.update(cx, |v, cx| {
                v.notice = Some(match r {
                    Ok(Ok(())) if matches => "Linked.".into(),
                    Ok(Ok(())) => "Cancelled.".into(),
                    Ok(Err(e)) => e.message,
                    Err(e) => e.to_string(),
                });
                v.link_input.update(cx, |i, cx| i.set_text("", cx));
                cx.notify();
            });
        })
        .detach();
    }

    fn follow(&mut self, mut h: bragi_core::ChatHandle, cx: &mut Context<Self>) {
        self.streaming = Some(Streaming { request_id: h.request_id.clone(), conversation: h.conversation_id.clone() });
        self.current = self.core.conversation(&h.conversation_id).ok();
        self.reload();
        self.jump_to_latest();
        self.thinking_since = None;
        // Redraws the Thinking section's elapsed time while the model reasons.
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                let going = this.update(cx, |v, cx| {
                    if v.thinking_since.is_some() {
                        cx.notify();
                    }
                    v.streaming.is_some()
                });
                if !matches!(going, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            while let Some(ev) = h.events.recv().await {
                let end = matches!(ev, ChatEvent::Done { .. } | ChatEvent::Error { .. });
                let alive = this.update(cx, |v, cx| {
                    v.on_chat(&h.request_id, &h.conversation_id, ev);
                    cx.notify();
                });
                if alive.is_err() || end {
                    break;
                }
            }
            let _ = this.update(cx, |v, cx| {
                v.streaming = None;
                v.thinking_since = None;
                v.card = None;
                v.reload();
                v.follow_bottom();
                cx.notify();
            });
        })
        .detach();
    }

    fn on_chat(&mut self, request_id: &str, conversation: &str, ev: ChatEvent) {
        let Some(c) = self.current.as_mut().filter(|c| c.id == conversation) else { return };
        let Some(last) = c.messages.last_mut().filter(|m| m.role == Role::Assistant) else { return };
        match ev {
            ChatEvent::Delta { offset, text } => {
                splice(&mut last.text, offset, &text);
                self.follow_bottom();
            }
            ChatEvent::Reasoning { offset, text } => {
                self.thinking_since.get_or_insert_with(Instant::now);
                splice(&mut last.reasoning, offset, &text);
                self.scroll.scroll_to_bottom();
            }
            ChatEvent::Thought { elapsed_ms } => {
                // A continued answer adds to the time already spent.
                last.thinking_ms = Some(elapsed_ms);
                self.thinking_since = None;
            }
            ChatEvent::Started { node, model, .. } => {
                last.node = Some(node);
                last.model = Some(model);
            }
            ChatEvent::Meta { cache_hit, standin, .. } => {
                last.cache_hit = cache_hit;
                last.standin = standin;
            }
            ChatEvent::Resumed { node, .. } => {
                last.node = Some(node);
                last.resumes += 1;
            }
            ChatEvent::Tool { tool, state: bragi_core::ToolState::Started, .. } => {
                if !last.tools.contains(&tool) {
                    last.tools.push(tool);
                }
            }
            ChatEvent::Approval { ask, summary, tier, .. } => {
                self.card = Some(Card { request_id: request_id.to_string(), ask, summary, tier });
            }
            ChatEvent::Notice { text } => self.notice = Some(text),
            ChatEvent::Retry { attempt, .. } => self.notice = Some(format!("No node answered; trying again ({attempt})…")),
            ChatEvent::Error { kind, message, .. } if kind != bragi_core::ErrorKind::Cancelled => self.notice = Some(message),
            _ => {}
        }
    }

    // ---- drawing ---------------------------------------------------------------------------

    fn title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let control = |id: &'static str, label: &'static str, hover: u32| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .w(px(32.))
                .h(px(24.))
                .rounded(px(6.))
                .text_color(rgb(t.text_secondary))
                .hover(move |s| s.bg(rgb(hover)).text_color(rgb(t.text_primary)))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(label)
        };
        let mut controls = div().flex().flex_row().gap(px(2.));
        if !self.close_only {
            controls = controls
                .child(control("min", "—", t.surface_variant).on_click(|_, window, _| window.minimize_window()))
                .child(control("max", "□", t.surface_variant).on_click(|_, window, _| window.zoom_window()));
        }
        controls = controls.child(control("close", "×", t.error).on_click(cx.listener(|_, _, _, cx| cx.quit())));
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(36.))
            .px(px(12.))
            .bg(rgb(t.surface))
            .border_b_1()
            .border_color(rgb(t.border))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        div()
                            .id("toggle-sidebar")
                            .px(px(8.))
                            .h(px(24.))
                            .rounded(px(6.))
                            .flex()
                            .items_center()
                            .text_size(px(13.))
                            .text_color(rgb(t.text_secondary))
                            .hover(|s| s.bg(rgb(t.surface_variant)).text_color(rgb(t.text_primary)))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|v, _, _, cx| v.toggle_sidebar(cx)))
                            .child(if self.sidebar_collapsed { "☰ History" } else { "‹ History" }),
                    )
                    .child(div().text_color(rgb(t.accent)).text_size(px(15.)).child("ᛒ Bragi"))
                    .child(div().text_color(rgb(t.text_secondary)).text_size(px(12.)).child(match (&self.state.pair, &self.state.pool) {
                        (PairState::Linked { device, .. }, Some(p)) => format!("{device} · {}", p.name),
                        (PairState::Linked { device, .. }, None) => format!("{device} · on your Weirdnet"),
                        _ => "not linked".to_string(),
                    })),
            )
            .child(controls)
    }

    fn button(&self, id: impl Into<gpui::ElementId>, label: impl Into<SharedString>, primary: bool) -> gpui::Stateful<gpui::Div> {
        let t = self.theme;
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .px(px(14.))
            .h(px(32.))
            .rounded(px(8.))
            .text_size(px(13.))
            .bg(rgb(if primary { t.accent } else { t.surface_variant }))
            .text_color(rgb(if primary { t.background } else { t.text_primary }))
            .cursor_pointer()
            .hover(|s| s.opacity(0.85))
            .child(label.into())
    }

    fn qr(&self, link: &str) -> impl IntoElement {
        let mut grid = div().flex().flex_col().p(px(10.)).bg(rgb(0xFFFFFF)).rounded(px(8.));
        if let Ok(code) = qrcode::QrCode::new(link.as_bytes()) {
            let w = code.width();
            let colors = code.to_colors();
            let cell = (220.0 / w as f32).floor().max(2.0);
            for row in colors.chunks(w) {
                let mut r = div().flex().flex_row();
                for c in row {
                    let dark = *c == qrcode::Color::Dark;
                    r = r.child(div().w(px(cell)).h(px(cell)).bg(rgb(if dark { 0x000000 } else { 0xFFFFFF })));
                }
                grid = grid.child(r);
            }
        }
        grid
    }

    /// Chat is shown when this device is linked, or when an OpenAI endpoint (or on-device model)
    /// can answer and a link is not in progress. The setup page is only for a new device with neither.
    fn shows_chat(&self) -> bool {
        match &self.state.pair {
            PairState::Linked { .. } => true,
            PairState::Offering { .. } | PairState::Confirm { .. } | PairState::Waiting { .. } => false,
            PairState::Unpaired | PairState::Failed { .. } => self.core.can_chat_without_link(),
        }
    }

    fn pairing(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let card = div().flex().flex_col().items_center().gap(px(14.)).p(px(28.)).w(px(520.)).rounded(px(14.)).bg(rgb(t.surface));
        let title = |s: &str| div().text_size(px(20.)).text_color(rgb(t.text_primary)).child(s.to_string());
        let note = |s: String| div().text_size(px(13.)).text_color(rgb(t.text_secondary)).text_center().child(s);
        let card = match &self.state.pair {
            PairState::Unpaired | PairState::Failed { .. } => {
                let mut c = card.child(title("Connect Bragi")).child(note(
                    "Chat through an OpenAI-compatible API, or link to your Ymir / Weirdnet cloud. You can add the other later in Settings.".into(),
                ));
                if let PairState::Failed { message } = &self.state.pair {
                    c = c.child(div().text_size(px(13.)).text_color(rgb(t.error)).child(message.clone()));
                }
                c.child(self.button("connect-openai", "Connect OpenAI", true).on_click(cx.listener(|v, _, _, cx| v.openai_form(cx))))
                    .child(self.button("show-code", "Link Ymir", false).on_click(cx.listener(|v, _, _, cx| v.show_code(cx))))
            }
            PairState::Offering { link, .. } => card
                .child(title("Open this code on your other device"))
                .child(self.qr(link))
                .child(div().id("link-code").w_full().text_size(px(10.)).text_color(rgb(t.text_secondary)).child(link.clone()))
                .child(
                    self.button("copy-code", if self.copied { "Copied" } else { "Copy code" }, true)
                        .on_click(cx.listener(|v, _, _, cx| v.copy_code(cx))),
                )
                .child(note("It works for two minutes.".into())),
            PairState::Confirm { sas } => card
                .child(title("Do both screens show this code?"))
                .child(div().text_size(px(40.)).text_color(rgb(t.accent)).child(format!("{} {}", &sas[..3], &sas[3..])))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(10.))
                        .child(self.button("codes-match", "They match", true).on_click(cx.listener(|v, _, _, cx| v.confirm_code(true, cx))))
                        .child(self.button("codes-differ", "They don't", false).on_click(cx.listener(|v, _, _, cx| v.confirm_code(false, cx)))),
                ),
            PairState::Waiting { sas } => card.child(title("Confirm on the other device")).child(note(format!("Code {sas}. Waiting for it…"))),
            PairState::Linked { .. } => card.child(title("Linked")),
        };
        div().flex().flex_1().items_center().justify_center().child(card)
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let list = div().id("conversations").flex().flex_col().gap(px(2.)).flex_1().overflow_y_scroll().children(self.history_tree(cx));
        let link_box = match &self.link_check {
            Some(check) => div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().text_size(px(12.)).text_color(rgb(t.text_secondary)).child(format!("{} shows {}?", check.device, check.sas)))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(6.))
                        .child(self.button("link-yes", "Match", true).on_click(cx.listener(|v, _, _, cx| v.link_confirm(true, cx))))
                        .child(self.button("link-no", "Cancel", false).on_click(cx.listener(|v, _, _, cx| v.link_confirm(false, cx)))),
                ),
            None => div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().text_size(px(11.)).text_color(rgb(t.text_secondary)).child("LINK A DEVICE"))
                .child(
                    div()
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(rgb(t.background))
                        .text_size(px(12.))
                        .overflow_hidden()
                        .child(self.link_input.clone()),
                )
                .child(self.button("link-go", "Link", false).on_click(cx.listener(|v, _, _, cx| v.link_device(cx)))),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .flex_none()
            .w(px(240.))
            .p(px(10.))
            .bg(rgb(t.surface))
            .border_r_1()
            .border_color(rgb(t.border))
            .child(self.button("new-chat", "+ New chat", false).on_click(cx.listener(|v, _, _, cx| v.new_chat(cx))))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(div().flex_1().text_size(px(11.)).text_color(rgb(t.text_secondary)).child("HISTORY"))
                    .child(
                        div()
                            .id("hide-sidebar")
                            .px(px(6.))
                            .text_size(px(12.))
                            .text_color(rgb(t.text_secondary))
                            .hover(|s| s.text_color(rgb(t.accent)))
                            .cursor_pointer()
                            .on_click(cx.listener(|v, _, _, cx| v.toggle_sidebar(cx)))
                            .child("Hide"),
                    )
                    .child(
                        div()
                            .id("new-folder")
                            .px(px(6.))
                            .text_size(px(12.))
                            .text_color(rgb(t.text_secondary))
                            .hover(|s| s.text_color(rgb(t.accent)))
                            .cursor_pointer()
                            .on_click(cx.listener(|v, _, _, cx| v.folder_form(None, None, cx)))
                            .child("+ Folder"),
                    ),
            )
            .child(list)
            .child(link_box)
            .child(self.button("open-models", "Models", self.models_open).on_click(cx.listener(|v, _, _, cx| v.toggle_models(cx))))
            .child(self.button("open-themes", "Theme", self.themes_open).on_click(cx.listener(|v, _, _, cx| v.toggle_themes(cx))))
            .child(self.button("open-settings", "Settings", self.settings_open).on_click(cx.listener(|v, _, _, cx| v.toggle_settings(cx))))
    }

    fn models(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let picked = self.model();
        let mut row = div()
            .id("models")
            .flex()
            .flex_none()
            .flex_row()
            .gap(px(8.))
            .items_center()
            .px(px(16.))
            .py(px(10.))
            .overflow_x_scroll()
            .border_b_1()
            .border_color(rgb(t.border));
        if self.state.catalog.models.is_empty() {
            row = row.child(div().text_size(px(13.)).text_color(rgb(t.text_secondary)).child("Looking for your inference nodes…"));
        }
        for m in &self.state.catalog.models {
            let selected = picked.as_deref() == Some(m.id.as_str());
            let (dot, label) = match m.status {
                ModelStatus::Warm => (0x4CD07D, "warm"),
                ModelStatus::Loading => (t.accent, "loading"),
                ModelStatus::Busy => (0xFF9F43, "busy"),
                ModelStatus::Loadable => (t.text_secondary, "loads on use"),
            };
            let speed = m.tokens_per_sec.map(|s| format!(" · {s:.0} tok/s")).unwrap_or_default();
            let on = if self.state.catalog.nodes.len() > 1 {
                format!(" · {} of {} nodes", m.nodes.len(), self.state.catalog.nodes.len())
            } else {
                String::new()
            };
            let from = m.origin_tag().map(|o| format!(" · {o}")).unwrap_or_default();
            let id = m.id.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!("model-{}", m.id)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .flex_none()
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(14.))
                    .border_1()
                    .border_color(rgb(if selected { t.accent } else { t.border }))
                    .bg(rgb(if selected { t.surface_variant } else { t.surface }))
                    .cursor_pointer()
                    .on_click(cx.listener(move |v, _, _, cx| v.pick_model(&id, cx)))
                    .child(div().w(px(8.)).h(px(8.)).rounded(px(4.)).bg(rgb(dot)))
                    .child(div().text_size(px(13.)).text_color(rgb(t.text_primary)).child(m.id.clone()))
                    .child(div().text_size(px(11.)).text_color(rgb(t.text_secondary)).child(format!("{label}{speed}{on}{from}"))),
            );
        }
        row
    }

    /// The collapsible Thinking section above an answer: the model's whole reasoning, streaming
    /// live, with the time it took. Open while the model reasons, closed once the answer starts;
    /// a click flips it. Folded, the title adds a one-line headline (the provider's summary, else
    /// the reasoning's first line); open, it shows every word of the reasoning, a page at a time
    /// in a scrolling box so a long one stays fast.
    fn thinking(&self, index: usize, m: &ChatMessage, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if m.role != Role::Assistant || m.reasoning.trim().is_empty() {
            return None;
        }
        let t = self.theme;
        let streaming = m.state == MessageState::Streaming;
        let reasoning_now = streaming && m.text.is_empty() && m.thinking_ms.is_none();
        let conversation = self.current.as_ref().map(|c| c.id.clone()).unwrap_or_default();
        let key = (conversation, index);
        let open = reasoning_now != self.thinking_flipped.contains(&key);
        let elapsed = match (reasoning_now, self.thinking_since) {
            (true, Some(since)) => since.elapsed().as_millis() as u64,
            _ => m.thinking_ms.unwrap_or(0),
        };
        let mut title = format!("{} {}", if open { "▾" } else { "▸" }, bragi_core::think::label(elapsed, !reasoning_now));
        if !open && let Some(h) = bragi_core::think::headline(m.reasoning_summary.as_deref(), &m.reasoning) {
            title = format!("{title} · {h}");
        }
        let header = div()
            .id(SharedString::from(format!("thinking-{index}")))
            .text_size(px(12.))
            .text_color(rgb(t.text_secondary))
            .cursor_pointer()
            .hover(|s| s.opacity(0.8))
            .child(title)
            .on_click(cx.listener(move |v, _, _, cx| {
                if !v.thinking_flipped.remove(&key) {
                    v.thinking_flipped.insert(key.clone());
                }
                cx.notify();
            }));
        Some(div().flex().flex_col().gap(px(4.)).child(header).when(open, |d| {
            d.child(
                div()
                    .id(SharedString::from(format!("thinking-text-{index}")))
                    .max_h(px(THINKING_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .pl(px(10.))
                    .border_l_2()
                    .border_color(rgb(t.border))
                    .text_size(px(13.))
                    .line_height(px(19.))
                    .text_color(rgb(t.text_secondary))
                    .child(self.reasoning_pages(index, m, cx)),
            )
        }))
    }

    /// The reasoning through the same Markdown renderer as the answer (no Copy button: thinking
    /// is not part of the answer), one [`bragi_core::think::pages`] page per parsed document so
    /// a streaming reasoning only re-parses its last page. A finished long reasoning shows its
    /// first pages and a "Show more" line for the rest; every page is there, nothing is cut.
    fn reasoning_pages(&self, index: usize, m: &ChatMessage, cx: &mut Context<Self>) -> gpui::AnyElement {
        let conv = self.current.as_ref().map(|c| c.id.clone()).unwrap_or_default();
        let live = m.state == MessageState::Streaming && m.thinking_ms.is_none();
        let text = m.reasoning.trim();
        let pages = bragi_core::think::pages(text, bragi_core::think::PAGE_BYTES);
        let key = (conv.clone(), index);
        let shown = if live { pages.len() } else { self.thinking_pages.get(&key).copied().unwrap_or(THINKING_FIRST_PAGES).min(pages.len()) };
        let weak = cx.entity().downgrade();
        let on_copy: markdown::OnCopy = Rc::new(move |id, text, cx| {
            let _ = weak.update(cx, |v, cx| v.copy_text(id, text, cx));
        });
        let style = markdown::Style { theme: self.theme, mono: self.mono.clone(), copied: self.copied_block.clone(), on_copy };
        let mut col = div().flex().flex_col();
        for (p, page) in pages.iter().enumerate().take(shown) {
            let page_key = format!("think-{conv}-{index}-{p}");
            // Only the page still growing parses as streaming; the others are cached whole.
            let doc = self.parsed(&page_key, page, live && p + 1 == pages.len());
            col = col.child(markdown::render(&doc, &style, &page_key));
        }
        if shown < pages.len() {
            let rest: usize = pages[shown..].iter().map(|p| p.chars().count()).sum();
            let t = self.theme;
            let more = |id: String, label: String, to: usize| {
                let key = key.clone();
                div()
                    .id(SharedString::from(id))
                    .text_size(px(12.))
                    .text_color(rgb(t.accent))
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.8))
                    .child(label)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.thinking_pages.insert(key.clone(), to);
                        cx.notify();
                    }))
            };
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(16.))
                    .pt(px(6.))
                    .child(more(format!("thinking-more-{index}"), format!("Show more ({rest} more characters)"), shown + THINKING_MORE_PAGES))
                    .child(more(format!("thinking-all-{index}"), "Show all".into(), pages.len())),
            );
        }
        col.into_any_element()
    }

    fn bubble(&self, i: usize, m: &ChatMessage, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = self.theme;
        let mine = m.role == Role::User;
        let meta = match (m.role, m.state) {
            (Role::User, _) => None,
            (_, MessageState::Streaming) => Some(format!("{} · answering…", m.model.clone().unwrap_or_default())),
            (_, MessageState::Stopped) => Some(format!("{} · stopped", m.model.clone().unwrap_or_default())),
            (_, MessageState::Failed) => Some(format!("{} · cut off", m.model.clone().unwrap_or_default())),
            (_, MessageState::Complete) => m.model.clone(),
        };
        // What the pool did: served from the cache, answered by a stand-in, moved between nodes.
        let flags: Vec<String> = [
            m.cache_hit.then(|| "cached".to_string()),
            m.standin.as_ref().map(|s| format!("stand-in {s}")),
            (m.resumes > 0).then(|| if m.resumes == 1 { "moved to another node".to_string() } else { format!("moved nodes {}×", m.resumes) }),
            m.agent.then(|| if m.tools.is_empty() { "agent task".to_string() } else { format!("agent task · used {}", m.tools.join(", ")) }),
            // A turn made in the terminal app's code mode (same conversation).
            (m.mode == bragi_core::Mode::Code).then(|| "code mode".to_string()),
        ]
        .into_iter()
        .flatten()
        .collect();
        let meta = match (meta, flags.is_empty()) {
            (Some(s), false) => Some(format!("{s} · {}", flags.join(" · "))),
            (None, false) if m.role == Role::Assistant => Some(flags.join(" · ")),
            (meta, _) => meta,
        };
        let files = self.message_files(m);
        div().flex().flex_row().when(mine, |d| d.justify_end()).child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .max_w(px(620.))
                .when(!mine, |d| d.w_full())
                .px(px(14.))
                .py(px(10.))
                .rounded(px(12.))
                .bg(rgb(if mine { t.selection } else { t.surface }))
                .children(meta.map(|s| div().text_size(px(11.)).text_color(rgb(t.text_secondary)).child(s)))
                .children(
                    files
                        .is_empty()
                        .then(|| {
                            m.attachments.iter().map(|a| {
                                div()
                                    .px(px(8.))
                                    .py(px(3.))
                                    .rounded(px(6.))
                                    .bg(rgb(t.surface_variant))
                                    .text_size(px(12.))
                                    .text_color(rgb(t.text_secondary))
                                    .child(format!("attached: {}", a.label()))
                            })
                        })
                        .into_iter()
                        .flatten(),
                )
                .children(self.thinking(i, m, cx))
                .child(self.message_text(i, m, cx))
                .children(m.attachments.iter().enumerate().filter_map(|(n, a)| match &a.media {
                    Some(bragi_core::Media::Video(v)) if !m.id.is_empty() => Some(self.video_card(m, n, &a.name, v, cx)),
                    _ => None,
                }))
                .children(files.iter().filter(|f| !is_video_file(m, &f.id)).map(|f| self.file_card(m, f, cx))),
        )
    }

    /// Message `m`'s file cards (none while it streams or isn't saved).
    fn message_files(&self, m: &ChatMessage) -> Rc<Vec<ChatFile>> {
        if m.id.is_empty() || m.state == MessageState::Streaming {
            return Rc::default();
        }
        let conv = self.current.as_ref().map(|c| c.id.as_str()).unwrap_or("");
        let key = format!("{conv}/{}", m.id);
        let stamp = (m.text.len(), m.attachments.len());
        let mut cache = self.files.borrow_mut();
        if let Some((s, f)) = cache.get(&key)
            && *s == stamp
        {
            return f.clone();
        }
        let f = Rc::new(bragi_core::files::describe(m));
        cache.insert(key, (stamp, f.clone()));
        f
    }

    /// A picture file's preview, decoded once.
    fn preview(&self, m: &ChatMessage, f: &ChatFile) -> Option<Arc<Image>> {
        let conv = self.current.as_ref().map(|c| c.id.as_str()).unwrap_or("");
        self.previews
            .borrow_mut()
            .entry(format!("{conv}/{}", f.id))
            .or_insert_with(|| {
                let format = ImageFormat::from_mime_type(&f.mime)?;
                let (_, bytes) = bragi_core::files::message_bytes(m, &f.id).ok()?;
                Some(Arc::new(Image::from_bytes(format, bytes)))
            })
            .clone()
    }

    /// A file in the chat: its name, type and size, a preview (the first lines of a text file,
    /// or the picture), and Save.
    fn file_card(&self, m: &ChatMessage, f: &ChatFile, cx: &mut Context<Self>) -> gpui::Div {
        let t = self.theme;
        let icon = match f.kind {
            FileKind::Text => "▤",
            FileKind::Image => "▣",
            FileKind::Audio => "♪",
        };
        let from = if f.origin == FileOrigin::Reply { "from the answer" } else { "attached" };
        let line = format!("{} · {} · {from}", f.mime, bragi_core::files::human_size(f.size));
        let file = f.clone();
        let head = div()
            .flex()
            .flex_row()
            .gap(px(8.))
            .items_center()
            .child(div().text_size(px(16.)).text_color(rgb(t.text_secondary)).child(icon))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .child(div().text_size(px(13.)).text_color(rgb(t.text_primary)).child(f.path.clone().unwrap_or_else(|| f.name.clone())))
                    .child(div().text_size(px(11.)).text_color(rgb(t.text_secondary)).child(line)),
            )
            .child(
                self.button(SharedString::from(format!("save-{}", f.id)), "Save", false)
                    .on_click(cx.listener(move |v, _, _, cx| v.save_file(&file, cx))),
            );
        let preview = if f.kind == FileKind::Image { self.preview(m, f) } else { None };
        let player = (f.kind == FileKind::Audio).then(|| self.audio_row(f, cx));
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .mt(px(4.))
            .p(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(t.border))
            .bg(rgb(t.background))
            .child(head)
            .children(
                f.preview
                    .clone()
                    .map(|p| div().font_family(self.mono.clone()).text_size(px(12.)).line_height(px(17.)).text_color(rgb(t.text_secondary)).child(p)),
            )
            .children(preview.map(|i| img(i).max_w(px(320.)).max_h(px(220.)).object_fit(ObjectFit::Contain)))
            .children(player)
    }

    /// A clip in the chat: the inline player (picture, Play/Pause, a seek bar, elapsed / total,
    /// Mute, Fullscreen, System player) or why it can't play here, then the frames the model saw (a click
    /// plays from there).
    fn video_card(&self, m: &ChatMessage, n: usize, name: &str, v: &bragi_core::video::Sampled, cx: &mut Context<Self>) -> gpui::Div {
        let t = self.theme;
        let key = format!("{}#a{n}", m.id);
        let conv = self.current.as_ref().map(|c| c.id.as_str()).unwrap_or("");
        let mine = self.video.as_ref().filter(|p| p.key == key && p.conversation == conv);
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .mt(px(4.))
            .p(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(t.border))
            .bg(rgb(t.background))
            .child(div().text_size(px(13.)).text_color(rgb(t.text_primary)).child(bragi_core::video_play::bubble(name, v)));
        let picture = mine.and_then(|p| p.frame.as_ref().map(|(_, i)| i.clone())).or_else(|| self.video_thumb(&key, v, 0));
        if let Some(i) = picture {
            card = card.child(img(i).max_w(px(480.)).max_h(px(270.)).object_fit(ObjectFit::Contain));
        }
        card = card.child(self.video_controls(&key, v, false, cx));
        // The frames the model saw; a click plays from there.
        let mut strip = div().flex().flex_row().flex_wrap().gap(px(4.));
        for (i, f) in v.frames.iter().enumerate() {
            let (k2, s2, at) = (key.clone(), v.clone(), f.at_ms);
            let thumb = self.video_thumb(&key, v, i);
            strip = strip.child(
                div()
                    .id(SharedString::from(format!("vframe-{key}-{i}")))
                    .flex()
                    .flex_col()
                    .items_center()
                    .cursor_pointer()
                    .children(thumb.map(|im| img(im).w(px(72.)).h(px(40.)).object_fit(ObjectFit::Cover)))
                    .child(div().text_size(px(10.)).text_color(rgb(t.text_secondary)).child(bragi_core::video::label(at)))
                    .on_click(cx.listener(move |view, _, _, cx| view.play_video(&k2, &s2, Some(at), cx))),
            );
        }
        card.child(div().text_size(px(11.)).text_color(rgb(t.text_secondary)).child("Frames the model saw")).child(strip)
    }

    /// A clip's controls: Play/Pause, the seek bar, elapsed / total, Mute, Fullscreen and System
    /// player, or why it can't play here. The card and the fullscreen player share them.
    fn video_controls(&self, key: &str, v: &bragi_core::video::Sampled, fullscreen: bool, cx: &mut Context<Self>) -> gpui::Div {
        const STEPS: usize = 48;
        // The fullscreen copy of the controls draws over the card's: its own element ids.
        let tag = if fullscreen { "fs-" } else { "" };
        let t = self.theme;
        let conv = self.current.as_ref().map(|c| c.id.as_str()).unwrap_or("");
        let mine = self.video.as_ref().filter(|p| p.key == key && p.conversation == conv);
        let (playing, pos, total) = match mine {
            Some(p) => (p.playing(), p.position_ms(), p.duration_ms),
            None => (false, 0, v.duration_ms),
        };
        let fallback = self.video_fallbacks.get(key);
        let label = if self.video_opening.as_deref() == Some(key) {
            "…"
        } else if playing {
            "❚❚ Pause"
        } else {
            "▶ Play"
        };
        let sampled = v.clone();
        let external = v.clone();
        let mut controls = div().flex().flex_row().gap(px(10.)).items_center();
        if fallback.is_none() {
            let filled = (bragi_core::audio::progress(pos, total) * STEPS as f64).round() as usize;
            let k2 = key.to_string();
            controls = controls.child(
                self.button(SharedString::from(format!("{tag}vplay-{key}")), label, false)
                    .on_click(cx.listener(move |view, _, _, cx| view.play_video(&k2, &sampled, None, cx))),
            );
            if mine.is_some() {
                controls = controls.child(div().flex().flex_row().flex_1().min_w(px(80.)).h(px(16.)).items_center().children((0..STEPS).map(|k| {
                    div()
                        .id(SharedString::from(format!("{tag}vseek-{key}-{k}")))
                        .flex_1()
                        .h(px(16.))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .child(div().w_full().h(px(4.)).bg(rgb(if k < filled { t.accent } else { t.border })))
                        .on_click(cx.listener(move |view, _, _, cx| view.seek_video((k as f64 + 0.5) / STEPS as f64, cx)))
                })));
            }
            controls = controls.child(div().text_size(px(12.)).text_color(rgb(t.text_secondary)).child(bragi_core::audio::times(pos, total)));
            if let Some(p) = mine.filter(|p| p.has_sound) {
                controls = controls.child(
                    self.button(SharedString::from(format!("{tag}vmute-{key}")), if p.muted { "Unmute" } else { "Mute" }, false)
                        .on_click(cx.listener(|view, _, _, cx| view.mute_video(cx))),
                );
            }
            if mine.is_some() {
                let (id, text) = if fullscreen { ("vfull-exit", "Exit fullscreen (Esc)") } else { ("vfull", "⛶ Fullscreen") };
                controls = controls.child(
                    self.button(SharedString::from(format!("{tag}{id}-{key}")), text, false)
                        .on_click(cx.listener(|view, _, window, cx| view.fullscreen_video(window, cx))),
                );
            }
        } else if let Some(why) = fallback {
            controls = controls.child(div().flex_1().text_size(px(12.)).text_color(rgb(t.warning)).child(why.message()));
        }
        if bragi_core::video_play::clip_available(v) {
            controls = controls.child(
                self.button(SharedString::from(format!("{tag}vopen-{key}")), "Open in system player", fallback.is_some())
                    .on_click(cx.listener(move |view, _, _, cx| view.open_video_externally(&external, cx))),
            );
        }
        controls
    }

    /// The clip playing fullscreen: the picture filling the window over the chat, the controls
    /// under it. Escape or Exit fullscreen comes back to the card.
    fn video_fullscreen(&self, cx: &mut Context<Self>) -> Option<gpui::Stateful<gpui::Div>> {
        let conv = self.current.as_ref()?;
        let p = self.video.as_ref().filter(|p| p.fullscreen && p.conversation == conv.id)?;
        let (id, n) = p.key.rsplit_once("#a")?;
        let n: usize = n.parse().ok()?;
        let m = conv.messages.iter().find(|m| m.id == id)?;
        let Some(bragi_core::Media::Video(v)) = m.attachments.get(n)?.media.as_ref() else { return None };
        let picture = p.frame.as_ref().map(|(_, i)| i.clone()).or_else(|| self.video_thumb(&p.key, v, 0));
        Some(
            div()
                .id("video-fullscreen")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .flex_col()
                .bg(rgb(0x000000))
                .occlude()
                .p(px(12.))
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h(px(0.))
                        .items_center()
                        .justify_center()
                        .children(picture.map(|i| img(i).size_full().object_fit(ObjectFit::Contain))),
                )
                .child(self.video_controls(&p.key, v, true, cx)),
        )
    }

    /// Frame `i` of a clip as a picture, decoded once.
    fn video_thumb(&self, key: &str, v: &bragi_core::video::Sampled, i: usize) -> Option<Arc<Image>> {
        use base64::Engine as _;
        let conv = self.current.as_ref().map(|c| c.id.as_str()).unwrap_or("");
        self.previews
            .borrow_mut()
            .entry(format!("{conv}/{key}/f{i}"))
            .or_insert_with(|| {
                let f = v.frames.get(i)?;
                let format = ImageFormat::from_mime_type(&f.mime)?;
                let bytes = base64::engine::general_purpose::STANDARD.decode(&f.data).ok()?;
                Some(Arc::new(Image::from_bytes(format, bytes)))
            })
            .clone()
    }

    /// An audio file's player: Play/Pause, a seek bar (a click goes there) and elapsed / total.
    fn audio_row(&self, f: &ChatFile, cx: &mut Context<Self>) -> gpui::Div {
        const STEPS: usize = 48;
        let t = self.theme;
        let conv = self.current.as_ref().map(|c| c.id.as_str()).unwrap_or("");
        let mine = self.player.as_ref().filter(|p| p.file == f.id && p.conversation == conv);
        let (playing, pos, total) = match mine {
            Some(p) => (p.playing(), p.position_ms(), p.duration_ms),
            None => (false, 0, f.duration_ms.unwrap_or(0)),
        };
        let label = if self.audio_loading.as_deref() == Some(f.id.as_str()) {
            "…"
        } else if playing {
            "❚❚ Pause"
        } else {
            "▶ Play"
        };
        let filled = (bragi_core::audio::progress(pos, total) * STEPS as f64).round() as usize;
        let file = f.clone();
        let bar = div().flex().flex_row().flex_1().min_w(px(80.)).h(px(16.)).items_center().children((0..STEPS).map(|k| {
            let id = f.id.clone();
            div()
                .id(SharedString::from(format!("seek-{}-{k}", f.id)))
                .flex_1()
                .h(px(16.))
                .flex()
                .items_center()
                .cursor_pointer()
                .child(div().w_full().h(px(4.)).bg(rgb(if k < filled { t.accent } else { t.border })))
                .on_click(cx.listener(move |v, _, _, cx| v.seek_file(&id, (k as f64 + 0.5) / STEPS as f64, cx)))
        }));
        div()
            .flex()
            .flex_row()
            .gap(px(10.))
            .items_center()
            .child(
                self.button(SharedString::from(format!("play-{}", f.id)), label, false)
                    .on_click(cx.listener(move |v, _, _, cx| v.play_file(&file, cx))),
            )
            .child(bar)
            .child(div().text_size(px(12.)).text_color(rgb(t.text_secondary)).child(bragi_core::audio::times(pos, total)))
            .child({
                let file = f.clone();
                let busy = self.transcribing_now(&format!("file:{}", f.id));
                self.button(SharedString::from(format!("to-text-{}", f.id)), if busy { "…" } else { "To text" }, false)
                    .on_click(cx.listener(move |v, _, _, cx| v.transcribe_file(&file, cx)))
            })
            .children(mine.map(|p| div().text_size(px(11.)).text_color(rgb(t.text_secondary)).child(p.output.clone())))
    }

    /// The message list, filling the space between the header and the composer: a scrollbar on
    /// its right edge and a "jump to latest" button when the reader is above the newest text.
    fn message_area(&self, body: impl IntoElement, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let max = self.scroll.max_offset().y.as_f32();
        let view = self.scroll.bounds().size.height.as_f32();
        let mut area = div()
            .id("message-area")
            .relative()
            .flex_1()
            .min_h(px(0.))
            .overflow_hidden()
            .on_mouse_move(cx.listener(|v, e: &gpui::MouseMoveEvent, _, cx| {
                if v.dragging && e.pressed_button == Some(MouseButton::Left) {
                    v.drag_to(e.position.y, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _, _, _| {
                    v.dragging = false;
                }),
            )
            .child(body);
        if max > 0. && view > 0. {
            let total = max + view;
            let thumb = (view * view / total).max(28.);
            let top = (-self.scroll.offset().y.as_f32() / max).clamp(0., 1.) * (view - thumb);
            area = area.child(
                div()
                    .id("scrollbar")
                    .absolute()
                    .top(px(0.))
                    .bottom(px(0.))
                    .right(px(0.))
                    .w(px(12.))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, e: &gpui::MouseDownEvent, _, cx| {
                            v.dragging = true;
                            v.drag_to(e.position.y, cx);
                        }),
                    )
                    .child(div().absolute().top(px(top)).right(px(3.)).w(px(6.)).h(px(thumb)).rounded(px(3.)).bg(rgb(t.text_secondary)).opacity(0.5)),
            );
        }
        if !self.stick && max > 0. {
            area = area.child(div().absolute().bottom(px(12.)).left(px(0.)).right(px(0.)).flex().justify_center().child(
                self.button("jump-latest", "↓ Jump to latest", true).on_click(cx.listener(|v, _, _, cx| {
                    v.jump_to_latest();
                    cx.notify();
                })),
            ));
        }
        area
    }

    /// A user's message as typed; a reply as Markdown, with a Copy button for its raw text.
    fn message_text(&self, i: usize, m: &ChatMessage, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let text = div().text_size(px(14.)).line_height(px(21.)).text_color(rgb(t.text_primary));
        if m.text.is_empty() {
            // Nothing from the model yet: say so, until reasoning or text arrives.
            let waiting = m.state == MessageState::Streaming && m.reasoning.trim().is_empty();
            return text.child(if waiting { "Waiting for a reply…" } else { "…" }).into_any_element();
        }
        if m.role == Role::User {
            return text.child(m.text.clone()).into_any_element();
        }
        let conv = self.current.as_ref().map(|c| c.id.as_str()).unwrap_or("");
        let key = format!("{conv}-{i}");
        let doc = self.parsed(&key, &m.text, m.state == MessageState::Streaming);
        let weak = cx.entity().downgrade();
        let on_copy: markdown::OnCopy = Rc::new(move |id, text, cx| {
            let _ = weak.update(cx, |v, cx| v.copy_text(id, text, cx));
        });
        let style = markdown::Style { theme: t, mono: self.mono.clone(), copied: self.copied_block.clone(), on_copy };
        let copy_id = SharedString::from(format!("msg-{key}"));
        let copied = self.copied_block.as_ref() == Some(&copy_id);
        let raw = m.text.clone();
        let copy = div()
            .id(SharedString::from(format!("copy-{key}")))
            .px(px(8.))
            .py(px(2.))
            .rounded(px(5.))
            .text_size(px(11.))
            .text_color(rgb(t.text_secondary))
            .cursor_pointer()
            .hover(|h| h.bg(rgb(t.surface_variant)).text_color(rgb(t.text_primary)))
            .on_click(cx.listener(move |v, _, _, cx| v.copy_text(copy_id.clone(), raw.clone(), cx)))
            .child(if copied { "Copied" } else { "Copy" });
        let speak = self.can_speak().then(|| {
            let id = m.id.clone();
            div()
                .id(SharedString::from(format!("speak-{key}")))
                .px(px(8.))
                .py(px(2.))
                .rounded(px(5.))
                .text_size(px(11.))
                .text_color(rgb(t.text_secondary))
                .cursor_pointer()
                .hover(|h| h.bg(rgb(t.surface_variant)).text_color(rgb(t.text_primary)))
                .on_click(cx.listener(move |v, _, _, cx| v.read_aloud(&id, cx)))
                .child(self.read_aloud_label(&m.id))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(text.child(markdown::render(&doc, &style, &key)))
            .when(m.state != MessageState::Streaming, |d| d.child(div().flex().flex_row().justify_end().gap(px(4.)).children(speak).child(copy)))
            .into_any_element()
    }

    fn chat(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let mut body =
            div().id("messages").track_scroll(&self.scroll).flex().flex_col().gap(px(12.)).p(px(16.)).size_full().overflow_y_scroll().on_scroll(
                cx.listener(|v, _, _, cx| {
                    v.recheck = true;
                    cx.notify();
                }),
            );
        match &self.current {
            Some(c) => {
                for (i, m) in c.messages.iter().enumerate() {
                    let bubble = self.bubble(i, m, cx);
                    body = body.child(self.message_row(i, m, bubble, cx));
                }
            }
            None => {
                body = body.child(
                    div().flex().flex_1().items_center().justify_center().text_color(rgb(t.text_secondary)).child("Ask your own cloud something."),
                )
            }
        }
        let streaming = self.streaming.as_ref().is_some_and(|s| self.current.as_ref().is_some_and(|c| c.id == s.conversation));
        let can_continue = self.streaming.is_none() && self.current.as_ref().is_some_and(|c| c.continuable());
        let mut bar = div()
            .flex()
            .flex_row()
            .gap(px(8.))
            .items_center()
            .p(px(12.))
            .child(self.button("attach", "Attach", false).on_click(cx.listener(|v, _, _, cx| v.toggle_attach(cx))))
            .child({
                let label = self.recorder.as_ref().map_or_else(|| "Record".to_string(), |r| format!("Stop · {}", r.status().0));
                self.button("record", label, self.recorder.is_some()).on_click(cx.listener(|v, _, _, cx| v.toggle_record(cx)))
            })
            .child(
                self.button("agent", if self.agent { "Agent: on" } else { "Agent: off" }, self.agent)
                    .on_click(cx.listener(|v, _, _, cx| v.toggle_agent(cx))),
            )
            .child(div().flex_1().px(px(12.)).py(px(9.)).rounded(px(8.)).bg(rgb(t.surface)).text_size(px(14.)).child(self.prompt.clone()));
        // The open chat's training consent (Ymir's training plan P2): off unless turned on.
        if let Some(c) = &self.current {
            let on = c.training;
            bar = bar.child(
                self.button("training", if on { "Training: on" } else { "Training: off" }, on)
                    .on_click(cx.listener(move |v, _, _, cx| v.set_training(!on, cx))),
            );
        }
        if can_continue {
            bar = bar.child(self.button("continue", "Continue", false).on_click(cx.listener(|v, _, _, cx| v.continue_answer(cx))));
        }
        bar = if streaming {
            bar.child(self.button("stop", "■ Stop", false).on_click(cx.listener(|v, _, _, cx| v.stop(cx))))
        } else {
            bar.child(self.button("send", "Send", true).on_click(cx.listener(|v, _, window, cx| v.send(window, cx))))
        };
        // Files chosen for the next message, the path box, and an agent task's approval card.
        let mut above = div().flex().flex_col().gap(px(8.)).px(px(12.)).border_t_1().border_color(rgb(t.border));
        let mut any = false;
        if !self.attachments.is_empty() {
            any = true;
            let mut chips = div().flex().flex_row().gap(px(6.)).pt(px(8.));
            for (i, a) in self.attachments.iter().enumerate() {
                chips = chips.child(
                    div()
                        .id(SharedString::from(format!("chip-{i}")))
                        .px(px(10.))
                        .py(px(4.))
                        .rounded(px(12.))
                        .bg(rgb(t.surface_variant))
                        .text_size(px(12.))
                        .cursor_pointer()
                        .on_click(cx.listener(move |v, _, _, cx| v.detach(i, cx)))
                        .child(format!("{} ×", a.label())),
                );
                if Self::transcribable(a) {
                    let busy = self.transcribing_now(&format!("chip:{}", a.name));
                    chips = chips.child(
                        div()
                            .id(SharedString::from(format!("chip-text-{i}")))
                            .px(px(10.))
                            .py(px(4.))
                            .rounded(px(12.))
                            .text_size(px(12.))
                            .text_color(rgb(t.text_secondary))
                            .cursor_pointer()
                            .hover(|h| h.bg(rgb(t.surface_variant)).text_color(rgb(t.text_primary)))
                            .on_click(cx.listener(move |v, _, _, cx| v.transcribe_chip(i, cx)))
                            .child(if busy { "Transcribing…" } else { "To text" }),
                    );
                }
            }
            above = above.child(chips);
        }
        let has_video = self.attachments.iter().any(|a| matches!(a.media, Some(bragi_core::Media::Video(_))));
        if let Some(view) = self.video_limits.as_ref().filter(|_| has_video || self.video_limits_open) {
            any = true;
            let open = self.video_limits_open;
            above = above.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.))
                    .items_center()
                    .pt(px(8.))
                    .child(
                        div()
                            .id("video-chip")
                            .flex_1()
                            .text_size(px(12.))
                            .text_color(rgb(if view.ready() { t.text_secondary } else { t.error }))
                            .child(view.chip()),
                    )
                    .child(self.button("video-limits", if open { "Close" } else { "Limits" }, false).on_click(cx.listener(move |v, _, _, cx| {
                        if open {
                            v.video_limits_open = false;
                            cx.notify();
                        } else {
                            v.open_video_limits(cx);
                        }
                    }))),
            );
            if open {
                above = above.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.))
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .px(px(12.))
                                .py(px(8.))
                                .rounded(px(8.))
                                .bg(rgb(t.surface))
                                .text_size(px(13.))
                                .child(self.video_limits_input.clone()),
                        )
                        .child(self.button("video-limits-save", "Save", true).on_click(cx.listener(|v, _, _, cx| v.save_video_limits(false, cx))))
                        .child(self.button("video-limits-clear", "Clear", false).on_click(cx.listener(|v, _, _, cx| v.save_video_limits(true, cx)))),
                );
                above = above.child(div().text_size(px(11.)).text_color(rgb(t.text_secondary)).child(format!(
                    "Reported: {}. Yours fill what isn't reported and can only tighten what is. Keys: {}.",
                    view.reported.describe(),
                    bragi_core::video::OVERRIDE_KEYS.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", ")
                )));
            }
        }
        if self.attach_open {
            any = true;
            above = above.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.))
                    .items_center()
                    .pt(px(8.))
                    .child(
                        div().flex_1().px(px(12.)).py(px(8.)).rounded(px(8.)).bg(rgb(t.surface)).text_size(px(13.)).child(self.attach_input.clone()),
                    )
                    .child(self.button("attach-add", "Add file", true).on_click(cx.listener(|v, _, _, cx| v.attach_typed(cx)))),
            );
        }
        if let Some(card) = &self.card {
            any = true;
            above = above.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(10.))
                    .items_center()
                    .mt(px(8.))
                    .p(px(10.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(rgb(t.accent))
                    .bg(rgb(t.surface))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(div().text_size(px(13.)).text_color(rgb(t.text_primary)).child(card.summary.clone()))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(t.text_secondary))
                                    .child(format!("the node asks to {} · only you can say yes", card.tier)),
                            ),
                    )
                    .child(self.button("allow-once", "Allow once", true).on_click(cx.listener(|v, _, _, cx| v.answer_card(Choice::Once, cx))))
                    .child(
                        self.button("allow-task", "Allow for this task", false)
                            .on_click(cx.listener(|v, _, _, cx| v.answer_card(Choice::ThisTask, cx))),
                    )
                    .child(self.button("deny", "Deny", false).on_click(cx.listener(|v, _, _, cx| v.answer_card(Choice::Deny, cx)))),
            );
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_hidden()
            .when(!self.models_open, |d| d.child(self.models(cx)))
            .children(if self.models_open { None } else { self.target_bar(cx) })
            .when(self.settings_open, |d| d.child(self.settings(cx)))
            .when(self.themes_open, |d| d.child(self.themes_screen(cx)))
            .when(self.models_open, |d| d.child(self.models_screen(cx)))
            .when(!self.settings_open && !self.models_open && !self.themes_open, |d| d.child(self.message_area(body, cx)))
            .children(self.undo_bar(cx))
            .children(self.notice.clone().filter(|_| !self.models_open).map(|n| {
                div().px(px(16.)).py(px(6.)).text_size(px(12.)).text_color(rgb(if n.starts_with("Saved to ") { t.success } else { t.error })).child(n)
            }))
            .children(self.state.node_search.line().map(|line| {
                let color = match &self.state.node_search {
                    NodeSearch::Found { .. } => t.success,
                    s if s.is_problem() => t.warning,
                    _ => t.text_secondary,
                };
                div().px(px(16.)).py(px(6.)).text_size(px(12.)).text_color(rgb(color)).child(line)
            }))
            .children((any && !self.models_open).then_some(above.flex_none().max_h(px(220.)).overflow_hidden()))
            .when(!self.models_open, |d| d.child(div().flex_none().border_t_1().border_color(rgb(t.border)).child(bar)))
    }
}

impl Render for BragiView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        // A clip stops when the chat on screen changes.
        if self.deck.shown(self.current.as_ref().map(|c| c.id.as_str())) {
            self.player = None;
            self.audio_loading = None;
            self.video = None;
            self.video_opening = None;
        }
        self.sync_window_fullscreen(window);
        if std::mem::take(&mut self.recheck) {
            self.stick = self.at_bottom();
        }
        let main = if self.shows_chat() {
            div()
                .flex()
                .flex_row()
                .flex_1()
                .min_h(px(0.))
                .children((!self.sidebar_collapsed).then(|| self.sidebar(cx).into_any_element()))
                .child(self.chat(cx))
        } else {
            div().flex().flex_1().min_h(px(0.)).child(self.pairing(cx))
        };
        div()
            .key_context("Bragi")
            .on_action(cx.listener(|v, _: &Stop, _, cx| v.stop(cx)))
            .on_action(cx.listener(|_, _: &Quit, _, cx| cx.quit()))
            .on_action(cx.listener(|v, _: &ChatPageUp, _, cx| {
                let d = v.page();
                v.scroll_by(Some(-d), false, cx)
            }))
            .on_action(cx.listener(|v, _: &ChatPageDown, _, cx| {
                let d = v.page();
                v.scroll_by(Some(d), false, cx)
            }))
            .on_action(cx.listener(|v, _: &ChatTop, _, cx| v.scroll_by(None, true, cx)))
            .on_action(cx.listener(|v, _: &ChatBottom, _, cx| v.scroll_by(None, false, cx)))
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(t.background))
            .text_color(rgb(t.text_primary))
            .relative()
            .child(self.title_bar(cx))
            .child(main)
            .children(self.confirm_card(cx))
            .children(self.prefs_overlay(cx))
            .children(self.models_overlay(cx))
            .children(self.upload_overlay(cx))
            .children(self.video_fullscreen(cx))
    }
}

// ---- the shared scenario ---------------------------------------------------------------------

async fn wait_for(this: &WeakEntity<BragiView>, cx: &mut gpui::AsyncApp, what: &str, f: impl Fn(&BragiView) -> bool) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let ok = this.read_with(cx, |v, _| f(v)).map_err(|e| e.to_string())?;
        if ok {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(format!("timed out waiting for {what}"));
        }
        cx.background_executor().timer(Duration::from_millis(50)).await;
    }
}

/// The demo nodes' scripted trouble, for the scenario.
static FAULTS: std::sync::OnceLock<Arc<Faults>> = std::sync::OnceLock::new();
static DEMO: std::sync::OnceLock<Arc<DemoNode>> = std::sync::OnceLock::new();

fn last_assistant(v: &BragiView) -> Option<ChatMessage> {
    v.current.as_ref().and_then(|c| c.messages.last().cloned()).filter(|m| m.role == Role::Assistant)
}

/// Pair, list models, chat, cancel, continue: the same steps the Flutter app's test plays.
async fn scenario(this: WeakEntity<BragiView>, cx: &mut gpui::AsyncApp) -> Result<(), String> {
    let pause = Duration::from_millis(std::env::var("BRAGI_SCENARIO_PAUSE_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(800));
    let step = |name: &str| println!("bragi-scenario: {name}");
    let shot = async |cx: &mut gpui::AsyncApp, name: &str| {
        println!("bragi-scenario: screenshot {name}");
        cx.background_executor().timer(pause).await;
    };
    step("start");
    shot(cx, "01-unpaired").await;
    this.update(cx, |v, cx| v.show_code(cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the code", |v| matches!(v.state.pair, PairState::Offering { .. } | PairState::Confirm { .. })).await?;
    // Copy puts the offered code on the clipboard (when the demo peer has not already moved on).
    let copied = this
        .update(cx, |v, cx| {
            let PairState::Offering { link, .. } = v.state.pair.clone() else { return None };
            v.copy_code(cx);
            Some((link, cx.read_from_clipboard().and_then(|i| i.text())))
        })
        .map_err(|e| e.to_string())?;
    if let Some((link, got)) = copied {
        if got.as_deref() != Some(link.as_str()) {
            return Err("the Copy button did not put the link code on the clipboard".into());
        }
        step("copied the link code");
    }
    shot(cx, "02-code").await;
    wait_for(&this, cx, "the check", |v| matches!(v.state.pair, PairState::Confirm { .. })).await?;
    shot(cx, "03-check").await;
    this.update(cx, |v, cx| v.confirm_code(true, cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "linked", |v| matches!(v.state.pair, PairState::Linked { .. })).await?;
    step("paired");
    wait_for(&this, cx, "the models", |v| v.state.catalog.models.len() >= 2).await?;
    step("models listed");
    shot(cx, "04-models").await;
    this.update(cx, |v, cx| v.set_prompt("What does Bragi do?", cx)).map_err(|e| e.to_string())?;
    press_send(&this, cx)?;
    wait_for(&this, cx, "the answer", |v| v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete)).await?;
    step("chatted");
    shot(cx, "05-answer").await;
    this.update(cx, |v, cx| v.set_prompt("Tell me more about cancel.", cx)).map_err(|e| e.to_string())?;
    press_send(&this, cx)?;
    wait_for(&this, cx, "some text", |v| last_assistant(v).is_some_and(|m| m.text.split(' ').count() > 8)).await?;
    shot(cx, "06-streaming").await;
    this.update(cx, |v, cx| v.stop(cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "stopped", |v| v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Stopped)).await?;
    step("cancelled");
    shot(cx, "07-stopped").await;
    let partial = this.read_with(cx, |v, _| last_assistant(v).map(|m| m.text).unwrap_or_default()).map_err(|e| e.to_string())?;
    this.update(cx, |v, cx| v.continue_answer(cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the rest", |v| v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete)).await?;
    let full = this.read_with(cx, |v, _| last_assistant(v).map(|m| m.text).unwrap_or_default()).map_err(|e| e.to_string())?;
    let model = this.read_with(cx, |v, _| last_assistant(v).and_then(|m| m.model)).map_err(|e| e.to_string())?.unwrap_or_default();
    if !(full.starts_with(&partial) && full == bragi_core::demo::answer_for(&model, "Tell me more about cancel.")) {
        return Err(format!("the continued answer is wrong: {full:?}"));
    }
    step("continued");
    shot(cx, "08-continued").await;

    // B2: a model that is not warm anywhere (a stand-in answers), the same question twice (the
    // second is a cache hit), and a node dying mid-answer (another finishes it).
    let faults = FAULTS.get().ok_or("no demo nodes")?.clone();
    this.update(cx, |v, cx| {
        v.new_chat(cx);
        v.pick_model(bragi_core::demo::COLD_MODEL, cx);
        v.set_prompt("Why is the first answer from a stand-in?", cx)
    })
    .map_err(|e| e.to_string())?;
    press_send(&this, cx)?;
    wait_for(&this, cx, "the stand-in's answer", |v| v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete))
        .await?;
    if this.read_with(cx, |v, _| last_assistant(v).and_then(|m| m.standin)).map_err(|e| e.to_string())?.is_none() {
        return Err("the stand-in's answer is not flagged".into());
    }
    step("stand-in");
    shot(cx, "09-standin").await;
    this.update(cx, |v, cx| {
        v.new_chat(cx);
        v.pick_model(bragi_core::demo::WARM_MODEL, cx);
        v.set_prompt("What does a pool of nodes give me?", cx)
    })
    .map_err(|e| e.to_string())?;
    for round in 0..2 {
        press_send(&this, cx)?;
        wait_for(&this, cx, "the answer", |v| v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete)).await?;
        if round == 0 {
            this.update(cx, |v, cx| v.set_prompt("What does a pool of nodes give me?", cx)).map_err(|e| e.to_string())?;
        }
    }
    if !this.read_with(cx, |v, _| last_assistant(v).is_some_and(|m| m.cache_hit)).map_err(|e| e.to_string())? {
        return Err("the repeated question is not a cache hit".into());
    }
    step("cache hit");
    shot(cx, "10-cached").await;
    faults.die_next_answer_after(14);
    this.update(cx, |v, cx| {
        v.new_chat(cx);
        v.set_prompt("Keep going even if a node dies.", cx)
    })
    .map_err(|e| e.to_string())?;
    press_send(&this, cx)?;
    wait_for(&this, cx, "the answer", |v| v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete)).await?;
    let (text, moved) = this.read_with(cx, |v, _| last_assistant(v).map(|m| (m.text, m.resumes)).unwrap_or_default()).map_err(|e| e.to_string())?;
    if moved != 1 || text != bragi_core::demo::answer_for(bragi_core::demo::WARM_MODEL, "Keep going even if a node dies.") {
        return Err(format!("failover: moved {moved} times, text {text:?}"));
    }
    step("failover");
    shot(cx, "11-failover").await;

    // B4: the user's other device (a second core, linked to the same demo identity) starts a
    // conversation; after a sync pass it is in this window's list, and can be opened and read.
    let demo = DEMO.get().ok_or("no demo node")?.clone();
    let core = this.read_with(cx, |v, _| v.core.clone()).map_err(|e| e.to_string())?;
    let handle = core.handle().clone();
    let job = handle.spawn(async move { demo.play_other_device(&core).await });
    let id = job.await.map_err(|e| e.to_string())?.map_err(|e| e.message)?;
    wait_for(&this, cx, "the other device's conversation in the list", |v| v.conversations.iter().any(|c| c.id == id)).await?;
    step("history from another device");
    shot(cx, "12-other-device").await;
    this.update(cx, |v, cx| v.open(&id, cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "it opened", |v| v.current.as_ref().is_some_and(|c| c.id == id && c.messages.len() == 2)).await?;
    shot(cx, "13-other-device-opened").await;

    // B5: a text file attached to a question (the model reads it inline), then agent mode: a task
    // on the node asks to use a tool, the user allows it once, and the answer says what it used.
    let notes = std::env::temp_dir().join(format!("bragi-scenario-notes-{}.md", std::process::id()));
    std::fs::write(&notes, "# Notes\n- buy milk\n- write the B5 milestone\n").map_err(|e| e.to_string())?;
    this.update(cx, |v, cx| {
        v.new_chat(cx);
        v.pick_model(bragi_core::demo::WARM_MODEL, cx);
        v.toggle_attach(cx);
        v.attach_input.update(cx, |i, cx| i.set_text(&notes.display().to_string(), cx));
    })
    .map_err(|e| e.to_string())?;
    shot(cx, "14-attach-path").await;
    this.update(cx, |v, cx| {
        v.attach_typed(cx);
        v.set_prompt("What is on my list?", cx)
    })
    .map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the file chip", |v| v.attachments.len() == 1).await?;
    shot(cx, "15-attached").await;
    press_send(&this, cx)?;
    wait_for(&this, cx, "the answer", |v| v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete)).await?;
    let text = this.read_with(cx, |v, _| last_assistant(v).map(|m| m.text).unwrap_or_default()).map_err(|e| e.to_string())?;
    if !text.contains("I read bragi-scenario-notes-") || !text.contains("(3 lines)") {
        return Err(format!("the attachment did not reach the model: {text:?}"));
    }
    step("attachment");
    shot(cx, "16-attachment-answer").await;
    let _ = std::fs::remove_file(&notes);

    // LF-12: files in a chat. The text file is a card on its message; a picture is a card with
    // its preview; a file an answer writes is a card that saves.
    let cards = this
        .read_with(cx, |v, _| v.current.as_ref().map(|c| bragi_core::files::describe(&c.messages[0]).len()).unwrap_or(0))
        .map_err(|e| e.to_string())?;
    if cards != 1 {
        return Err(format!("the attached file has {cards} cards"));
    }
    let chart = std::env::temp_dir().join(format!("bragi-scenario-chart-{}.png", std::process::id()));
    std::fs::write(&chart, include_bytes!("../assets/demo-chart.png")).map_err(|e| e.to_string())?;
    this.update(cx, |v, cx| {
        v.new_chat(cx);
        v.attach_path(&chart.display().to_string(), cx);
        v.set_prompt("What does this chart show?", cx)
    })
    .map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the image chip", |v| v.attachments.len() == 1).await?;
    press_send(&this, cx)?;
    wait_for(&this, cx, "the answer", |v| v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete)).await?;
    let _ = std::fs::remove_file(&chart);
    // One frame draws the card, which decodes the preview.
    cx.background_executor().timer(Duration::from_millis(300)).await;
    let (text, preview) = this
        .read_with(cx, |v, _| {
            let c = v.current.as_ref();
            let id = c.and_then(|c| bragi_core::files::describe(&c.messages[0]).first().map(|f| format!("{}/{}", c.id, f.id)));
            let preview = id.is_some_and(|id| v.previews.borrow().get(&id).is_some_and(|p| p.is_some()));
            (last_assistant(v).map(|m| m.text).unwrap_or_default(), preview)
        })
        .map_err(|e| e.to_string())?;
    if !text.contains("I can see 1 image(s)") || !preview {
        return Err(format!("the image: answer {text:?}, preview {preview}"));
    }
    step("image card");
    shot(cx, "16b-image-card").await;
    this.update(cx, |v, cx| {
        v.new_chat(cx);
        v.set_prompt(&format!("Write hello world {}", bragi_core::demo::FILE_TRIGGER), cx)
    })
    .map_err(|e| e.to_string())?;
    press_send(&this, cx)?;
    wait_for(&this, cx, "the file card", |v| {
        v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete && bragi_core::files::describe(&m).len() == 1)
    })
    .await?;
    let saved = tempfile::tempdir().map_err(|e| e.to_string())?;
    this.update(cx, |v, cx| {
        let conv = v.current.as_ref().map(|c| c.id.clone()).unwrap_or_default();
        let id = last_assistant(v).and_then(|m| bragi_core::files::describe(&m).first().map(|f| f.id.clone())).unwrap_or_default();
        v.save_file_to(&conv, &id, saved.path(), cx)
    })
    .map_err(|e| e.to_string())?;
    let (name, body) = bragi_core::demo::DEMO_FILE;
    let got = std::fs::read_to_string(saved.path().join(name)).map_err(|e| format!("the saved file: {e}"))?;
    if got != body {
        return Err(format!("the saved file is wrong: {got:?}"));
    }
    step("reply file saved");
    shot(cx, "16c-reply-file").await;

    // Audio files play on their card: Play/Pause, a seek bar and the time; one clip at a time;
    // it stops when the chat changes. (BRAGI_AUDIO=null: a wall clock, no sound card.)
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let (low, high) = (dir.path().join("low tone.wav"), dir.path().join("high tone.wav"));
    std::fs::write(&low, bragi_core::demo::tone_wav(3000, 330)).map_err(|e| e.to_string())?;
    std::fs::write(&high, bragi_core::demo::tone_wav(2000, 660)).map_err(|e| e.to_string())?;
    this.update(cx, |v, cx| {
        v.new_chat(cx);
        v.attach_path(&low.display().to_string(), cx);
        v.attach_path(&high.display().to_string(), cx);
        v.set_prompt("Listen to these", cx)
    })
    .map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the sound chips", |v| v.attachments.len() == 2).await?;
    press_send(&this, cx)?;
    wait_for(&this, cx, "the answer", |v| v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete)).await?;
    let clips = this
        .read_with(cx, |v, _| v.current.as_ref().map(|c| bragi_core::files::describe(&c.messages[0])).unwrap_or_default())
        .map_err(|e| e.to_string())?;
    let lengths: Vec<Option<u64>> = clips.iter().map(|f| f.duration_ms).collect();
    if clips.len() != 2 || lengths != [Some(3000), Some(2000)] {
        return Err(format!("the sound cards: {lengths:?}"));
    }
    step("audio cards");
    shot(cx, "16d-audio-cards").await;
    this.update(cx, |v, cx| v.play_file(&clips[0], cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the first clip to play", |v| v.player.as_ref().is_some_and(|p| p.file == clips[0].id && p.position_ms() > 300)).await?;
    this.update(cx, |v, cx| v.seek_file(&clips[0].id, 0.5, cx)).map_err(|e| e.to_string())?;
    let at = this.read_with(cx, |v, _| v.player.as_ref().map(|p| p.position_ms()).unwrap_or(0)).map_err(|e| e.to_string())?;
    if !(1500..2200).contains(&at) {
        return Err(format!("seeking to the middle went to {at} ms"));
    }
    step("audio playing");
    shot(cx, "16e-audio-playing").await;
    this.update(cx, |v, cx| v.play_file(&clips[0], cx)).map_err(|e| e.to_string())?;
    let paused = this.read_with(cx, |v, _| v.player.as_ref().map(|p| (p.playing(), p.position_ms()))).map_err(|e| e.to_string())?;
    cx.background_executor().timer(Duration::from_millis(300)).await;
    let later = this.read_with(cx, |v, _| v.player.as_ref().map(|p| (p.playing(), p.position_ms()))).map_err(|e| e.to_string())?;
    if paused.is_none_or(|p| p.0) || paused != later {
        return Err(format!("pause: {paused:?} then {later:?}"));
    }
    step("audio paused");
    shot(cx, "16f-audio-paused").await;
    // The other clip: the first one stops.
    this.update(cx, |v, cx| v.play_file(&clips[1], cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the second clip", |v| v.player.as_ref().is_some_and(|p| p.file == clips[1].id && p.playing())).await?;
    // Another chat: it stops.
    this.update(cx, |v, cx| v.new_chat(cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the clip to stop with the chat", |v| v.player.is_none() && v.deck.clip().is_none()).await?;
    step("audio stops with the chat");

    // The microphone (the stand-in with BRAGI_AUDIO=null): Record, Stop, a sound in the message
    // box, and To text.
    this.update(cx, |v, cx| {
        v.new_chat(cx);
        v.toggle_record(cx)
    })
    .map_err(|e| e.to_string())?;
    cx.background_executor().timer(Duration::from_millis(1200)).await;
    shot(cx, "16g-recording").await;
    this.update(cx, |v, cx| v.toggle_record(cx)).map_err(|e| e.to_string())?;
    let name = this.read_with(cx, |v, _| v.attachments.first().map(|a| a.name.clone())).map_err(|e| e.to_string())?;
    // At least a second; the screenshot can take a while on a loaded machine.
    if !name.as_deref().is_some_and(|n| n.starts_with("recording-00m0") && !n.starts_with("recording-00m00s")) {
        return Err(format!("the recording: {name:?}"));
    }
    this.update(cx, |v, cx| v.transcribe_chip(0, cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the recording's transcript", |v| v.voice_busy.is_none() && v.attachments.is_empty()).await?;
    let draft = this.update(cx, |v, cx| v.prompt.read(cx).text().to_string()).map_err(|e| e.to_string())?;
    if !draft.starts_with("This is the demo transcript of a ") {
        return Err(format!("the recording's transcript: {draft:?}"));
    }
    this.update(cx, |v, cx| v.set_prompt("", cx)).map_err(|e| e.to_string())?;
    step("microphone to text");

    // Voice: a sound in the message box to text (in its place), then the answer read aloud on the
    // same player.
    this.update(cx, |v, cx| {
        v.new_chat(cx);
        v.attach_path(&low.display().to_string(), cx)
    })
    .map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the sound chip", |v| v.attachments.len() == 1).await?;
    this.update(cx, |v, cx| v.transcribe_chip(0, cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the transcript in the message box", |v| v.voice_busy.is_none() && v.attachments.is_empty()).await?;
    let draft = this.update(cx, |v, cx| v.prompt.read(cx).text().to_string()).map_err(|e| e.to_string())?;
    if draft != "This is the demo transcript of a 3.0 second clip." {
        return Err(format!("the transcript: {draft:?}"));
    }
    step("voice to text");
    press_send(&this, cx)?;
    wait_for(&this, cx, "the answer", |v| v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete)).await?;
    let answer = this.read_with(cx, |v, _| last_assistant(v).map(|m| m.id.clone()).unwrap_or_default()).map_err(|e| e.to_string())?;
    this.update(cx, |v, cx| v.read_aloud(&answer, cx)).map_err(|e| e.to_string())?;
    let key = voice::speech_key(&answer);
    wait_for(&this, cx, "the answer read aloud", |v| v.player.as_ref().is_some_and(|p| p.file == key && p.playing())).await?;
    step("read aloud");
    shot(cx, "16g-read-aloud").await;
    this.update(cx, |v, cx| v.read_aloud(&answer, cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the reading to pause", |v| v.player.as_ref().is_some_and(|p| !p.playing())).await?;
    drop(dir);

    this.update(cx, |v, cx| {
        v.new_chat(cx);
        v.toggle_agent(cx);
        v.set_prompt("Find my notes about groceries.", cx)
    })
    .map_err(|e| e.to_string())?;
    press_send(&this, cx)?;
    wait_for(&this, cx, "the approval card", |v| v.card.is_some()).await?;
    step("approval card");
    shot(cx, "17-approval").await;
    this.update(cx, |v, cx| v.answer_card(bragi_core::Choice::Once, cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the task", |v| v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete)).await?;
    let (text, tools) = this.read_with(cx, |v, _| last_assistant(v).map(|m| (m.text, m.tools)).unwrap_or_default()).map_err(|e| e.to_string())?;
    if !text.contains("2 notes mention") || tools != ["notes.search"] {
        return Err(format!("agent task: {text:?} {tools:?}"));
    }
    step("agent task");
    shot(cx, "18-agent-answer").await;
    // Reactions: add two, turn one off again with the same click, see the pills and the picker.
    let id = this.read_with(cx, |v, _| last_assistant(v).map(|m| m.id).unwrap_or_default()).map_err(|e| e.to_string())?;
    this.update(cx, |v, cx| {
        v.react(&id, "👍", cx);
        v.react(&id, "🎉", cx);
        v.react(&id, "🎉", cx);
        v.react(&id, "🤔", cx);
    })
    .map_err(|e| e.to_string())?;
    let got = this.read_with(cx, |v, _| last_assistant(v).map(|m| m.reactions).unwrap_or_default()).map_err(|e| e.to_string())?;
    if got != ["👍", "🤔"] {
        return Err(format!("reactions: {got:?}"));
    }
    step("reactions");
    shot(cx, "19-reactions").await;
    this.update(cx, |v, cx| v.toggle_react_picker(&id, cx)).map_err(|e| e.to_string())?;
    shot(cx, "20-reaction-picker").await;
    this.update(cx, |v, cx| v.toggle_react_picker(&id, cx)).map_err(|e| e.to_string())?;

    settings_scenario::run(&this, cx, pause).await?;
    models_scenario::run(&this, cx, pause).await?;
    stored_voices_scenario::run(&this, cx, pause).await?;

    // A node address pasted into Link a device: the placeholder fits the field, progress is
    // not red, a node that never answers turns into advice, and a found one says so and clears.
    shot(cx, "19-link-field").await;
    let demo = DEMO.get().ok_or("no demo node")?.clone();
    let second = demo.siblings().first().cloned().ok_or("no second demo node")?;
    let gone = second.address();
    second.stop();
    wait_for(&this, cx, "the stopped node gone", |v| v.state.catalog.nodes.len() == 1).await?;
    this.update(cx, |v, cx| {
        v.core.set_node_search_limit(Duration::from_secs(4));
        v.link_input.update(cx, |i, cx| i.set_text(&gone, cx));
        v.link_device(cx);
    })
    .map_err(|e| e.to_string())?;
    wait_for(&this, cx, "looking", |v| matches!(v.state.node_search, NodeSearch::Looking { .. }) && v.notice.is_none()).await?;
    step("looking for the node");
    shot(cx, "20-node-looking").await;
    wait_for(&this, cx, "the advice", |v| v.state.node_search.is_problem()).await?;
    step("node not found: advice");
    shot(cx, "21-node-not-found").await;
    let first = demo.address();
    this.update(cx, |v, cx| {
        v.link_input.update(cx, |i, cx| i.set_text(&first, cx));
        v.link_device(cx);
    })
    .map_err(|e| e.to_string())?;
    wait_for(&this, cx, "connected", |v| matches!(v.state.node_search, NodeSearch::Found { .. })).await?;
    step("node found");
    shot(cx, "22-node-found").await;
    wait_for(&this, cx, "the line cleared", |v| v.state.node_search == NodeSearch::Idle).await?;
    step("node line cleared");
    shot(cx, "23-node-cleared").await;
    // A long chat: it opens at the newest message, then the reader scrolls to the middle; the
    // composer stays put and "jump to latest" shows.
    this.update(cx, |v, cx| {
        if let Some(c) = v.current.as_mut() {
            let seed = c.messages.clone();
            for i in 0..40 {
                let mut m = seed[i % seed.len()].clone();
                m.text = format!("Message {i}. {}", m.text);
                c.messages.push(m);
            }
        }
        v.jump_to_latest();
        cx.notify();
    })
    .map_err(|e| e.to_string())?;
    cx.background_executor().timer(Duration::from_millis(300)).await;
    this.update(cx, |v, cx| {
        let half = v.scroll.max_offset().y.as_f32() / 2.;
        v.scroll_by(Some(-half), false, cx);
    })
    .map_err(|e| e.to_string())?;
    cx.background_executor().timer(Duration::from_millis(300)).await;
    let (stuck, max) = this.read_with(cx, |v, _| (v.stick, v.scroll.max_offset().y.as_f32())).map_err(|e| e.to_string())?;
    if stuck || max <= 0. {
        return Err(format!("the long chat did not scroll up (stick {stuck}, max {max})"));
    }
    step("scrolled to the middle");
    shot(cx, "24-scrolled-middle").await;
    // Markdown: a reply with a heading, a list, a table and a code block renders as such while it
    // streams (a half-open fence is code already) and when done; Copy gives the raw Markdown.
    this.update(cx, |v, cx| {
        v.new_chat(cx);
        if v.agent {
            v.toggle_agent(cx);
        }
        v.pick_model(bragi_core::demo::WARM_MODEL, cx);
        v.set_prompt("Show me some Markdown.", cx)
    })
    .map_err(|e| e.to_string())?;
    press_send(&this, cx)?;
    wait_for(&this, cx, "a half-open fence", |v| last_assistant(v).is_some_and(|m| m.text.contains("fn main()"))).await?;
    let streaming = this.read_with(cx, |v, _| last_assistant(v).map(|m| m.text).unwrap_or_default()).map_err(|e| e.to_string())?;
    if !bragi_core::markdown::parse_streaming(&streaming).blocks.iter().any(|b| matches!(b, bragi_core::markdown::Block::Code { closed: false, .. }))
    {
        return Err(format!("a half-open fence did not render as code: {streaming:?}"));
    }
    shot(cx, "25-markdown-streaming").await;
    wait_for(&this, cx, "the answer", |v| v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete)).await?;
    let text = this.read_with(cx, |v, _| last_assistant(v).map(|m| m.text).unwrap_or_default()).map_err(|e| e.to_string())?;
    let doc = bragi_core::markdown::parse(&text);
    use bragi_core::markdown::Block as B;
    let has = |f: fn(&B) -> bool| doc.blocks.iter().any(f);
    if !(has(|b| matches!(b, B::Heading { .. }))
        && has(|b| matches!(b, B::List { .. }))
        && has(|b| matches!(b, B::Table { .. }))
        && has(|b| matches!(b, B::Code { closed: true, .. }))
        && has(|b| matches!(b, B::Paragraph { spans } if spans.iter().any(|s| s.bold && s.text == "4"))))
    {
        return Err(format!("the Markdown reply did not parse into every block: {doc:?}"));
    }
    let key = this
        .read_with(cx, |v, _| v.current.as_ref().map(|c| format!("{}-{}", c.id, c.messages.len() - 1)))
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let code = doc.code_blocks()[0].to_string();
    let got = this
        .update(cx, |v, cx| {
            v.copy_text(SharedString::from(format!("msg-{key}")), text.clone(), cx);
            let whole = cx.read_from_clipboard().and_then(|i| i.text());
            v.copy_text(SharedString::from(format!("{key}-code")), code.clone(), cx);
            (whole, cx.read_from_clipboard().and_then(|i| i.text()))
        })
        .map_err(|e| e.to_string())?;
    if got.0.as_deref() != Some(text.as_str()) || got.1.as_deref() != Some(code.as_str()) {
        return Err("Copy did not give the raw Markdown and the code".into());
    }
    step("markdown");
    shot(cx, "26-markdown").await;
    // The model's reasoning streams in an open Thinking section, which closes when the answer starts.
    let prompt = format!("{} which node answers?", bragi_core::demo::THINK_PROMPT);
    this.update(cx, |v, cx| {
        if v.agent {
            v.toggle_agent(cx);
        }
        v.new_chat(cx);
        v.pick_model(bragi_core::demo::WARM_MODEL, cx);
        v.set_prompt(&prompt, cx)
    })
    .map_err(|e| e.to_string())?;
    press_send(&this, cx)?;
    wait_for(&this, cx, "the reasoning", |v| last_assistant(v).is_some_and(|m| m.reasoning.split(' ').count() > 5 && m.text.is_empty())).await?;
    step("thinking");
    shot(cx, "27-thinking").await;
    wait_for(&this, cx, "the answer", |v| v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete)).await?;
    let (text, reasoning, ms) =
        this.read_with(cx, |v, _| last_assistant(v).map(|m| (m.text, m.reasoning, m.thinking_ms)).unwrap_or_default()).map_err(|e| e.to_string())?;
    let want = bragi_core::demo::reasoning_for(&prompt).unwrap_or_default();
    if text != bragi_core::demo::answer_for(bragi_core::demo::WARM_MODEL, &prompt) || reasoning.trim() != want || ms.is_none() {
        return Err(format!("thinking: {text:?} {reasoning:?} {ms:?}"));
    }
    step("thought");
    shot(cx, "28-thought").await;
    // A click opens the closed section again.
    this.update(cx, |v, cx| {
        if let Some(c) = &v.current {
            v.thinking_flipped.insert((c.id.clone(), c.messages.len() - 1));
        }
        cx.notify();
    })
    .map_err(|e| e.to_string())?;
    shot(cx, "29-thought-opened").await;
    // A long reasoning (t71u): kept whole after the answer, folded to a headline, opened a few
    // pages at a time in a scrolling box, and "Show all" lays out every page.
    let long = format!("{} is it prime?", bragi_core::demo::THINK_LONG_PROMPT);
    this.update(cx, |v, cx| v.set_prompt(&long, cx)).map_err(|e| e.to_string())?;
    press_send(&this, cx)?;
    wait_for(&this, cx, "the long answer", |v| {
        v.streaming.is_none() && last_assistant(v).is_some_and(|m| m.state == MessageState::Complete && m.thinking_ms.is_some())
    })
    .await?;
    let kept = this.read_with(cx, |v, _| last_assistant(v).map(|m| m.reasoning).unwrap_or_default()).map_err(|e| e.to_string())?;
    if kept.trim() != bragi_core::demo::long_reasoning().trim() {
        return Err(format!("long thinking not kept whole: {} of {} bytes", kept.trim().len(), bragi_core::demo::long_reasoning().trim().len()));
    }
    step("long thought kept whole");
    shot(cx, "29-long-thought").await;
    // Opened: the first pages in the scrolling box, with "Show more"; then "Show all". A long
    // reasoning takes a moment to lay out in a debug build, so each shot waits for it.
    this.update(cx, |v, cx| {
        if let Some(c) = &v.current {
            v.thinking_flipped.insert((c.id.clone(), c.messages.len() - 1));
        }
        cx.notify();
    })
    .map_err(|e| e.to_string())?;
    cx.background_executor().timer(pause * 2).await;
    shot(cx, "29-long-thought-opened").await;
    this.update(cx, |v, cx| {
        if let Some(c) = &v.current {
            v.thinking_pages.insert((c.id.clone(), c.messages.len() - 1), usize::MAX);
        }
        cx.notify();
    })
    .map_err(|e| e.to_string())?;
    cx.background_executor().timer(pause * 2).await;
    shot(cx, "29-long-thought-all").await;
    // Delete from the history: a question and its answer (asked, then undone), a conversation
    // from the list, then everything from Settings behind the typed word.
    let target = this.read_with(cx, |v, _| v.conversations.last().map(|c| c.id.clone())).map_err(|e| e.to_string())?.ok_or("no conversations")?;
    this.update(cx, |v, cx| v.open(&target, cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the first conversation", |v| v.current.as_ref().is_some_and(|c| c.messages.len() == 4)).await?;
    let question = this.read_with(cx, |v, _| v.current.as_ref().map(|c| c.messages[2].id.clone())).map_err(|e| e.to_string())?.unwrap_or_default();
    this.update(cx, |v, cx| v.ask_delete_message(&question, cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the confirm card", |v| matches!(v.confirm, Some(delete::Confirm::Message { has_reply: true, .. }))).await?;
    shot(cx, "30-delete-confirm").await;
    this.update(cx, |v, cx| v.confirm_delete(true, cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the delete", |v| v.deleted.is_some() && v.current.as_ref().is_some_and(|c| c.messages.len() == 2)).await?;
    step("deleted a message and its answer");
    shot(cx, "31-deleted-undo").await;
    this.update(cx, |v, cx| v.undo_delete(cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the undo", |v| v.current.as_ref().is_some_and(|c| c.messages.len() == 4 && c.messages[2].id == question)).await?;
    step("undone");
    // Training consent: off until clicked, on after, withdrawn by the next click.
    if this.read_with(cx, |v, _| v.current.as_ref().is_some_and(|c| c.training)).map_err(|e| e.to_string())? {
        return Err("a chat was marked for training without being asked".into());
    }
    this.update(cx, |v, cx| v.set_training(true, cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the training mark", |v| v.current.as_ref().is_some_and(|c| c.training)).await?;
    shot(cx, "31b-training-on").await;
    this.update(cx, |v, cx| v.set_training(false, cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the withdrawal", |v| v.current.as_ref().is_some_and(|c| !c.training)).await?;
    step("training consent on and off");
    let before = this.read_with(cx, |v, _| v.conversations.len()).map_err(|e| e.to_string())?;
    this.update(cx, |v, cx| v.ask_delete_conversation(&target, cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the confirm card", |v| matches!(v.confirm, Some(delete::Confirm::Conversation { .. }))).await?;
    this.update(cx, |v, cx| v.confirm_delete(false, cx)).map_err(|e| e.to_string())?;
    wait_for(&this, cx, "the conversation gone", |v| v.conversations.len() == before - 1 && v.current.is_none()).await?;
    step("deleted a conversation");
    this.update(cx, |v, cx| {
        v.toggle_settings(cx);
        v.ask_clear(cx);
    })
    .map_err(|e| e.to_string())?;
    shot(cx, "32-clear-confirm").await;
    // Not without the word.
    this.update(cx, |v, cx| v.confirm_delete(false, cx)).map_err(|e| e.to_string())?;
    if this.read_with(cx, |v, _| v.conversations.is_empty() || v.confirm.is_none()).map_err(|e| e.to_string())? {
        return Err("Clear all history went ahead without the typed word".into());
    }
    this.update(cx, |v, cx| {
        v.confirm_input.update(cx, |i, cx| i.set_text(delete::CLEAR_WORD, cx));
        v.confirm_delete(false, cx)
    })
    .map_err(|e| e.to_string())?;
    wait_for(&this, cx, "all history gone", |v| v.conversations.is_empty() && v.confirm.is_none()).await?;
    step("cleared all history");
    shot(cx, "33-cleared").await;
    Ok(())
}

/// Presses Send (it needs the window).
fn press_send(this: &WeakEntity<BragiView>, cx: &mut gpui::AsyncApp) -> Result<(), String> {
    let handle = cx.update(|cx| cx.windows().first().copied()).ok_or("no window")?;
    let this = this.clone();
    handle
        .update(cx, |_, window, cx| {
            let _ = this.update(cx, |v, cx| v.send(window, cx));
        })
        .map_err(|e| e.to_string())
}

// ---- start-up --------------------------------------------------------------------------------

fn default_home() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("bragi")
}

/// Serves the local API from the app's own core, so an editor and the app share one node.
fn start_serve(core: &Core, home: &std::path::Path, port: u16) {
    let token = match bragi_serve::load_or_create_token(home) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("bragi: serve: {e:#}");
            return;
        }
    };
    let c = core.clone();
    core.handle().spawn(async move {
        match bragi_serve::bind(std::net::SocketAddr::from(([127, 0, 0, 1], port))).await {
            Ok(l) => {
                eprintln!("bragi: serving the local API on http://127.0.0.1:{port}");
                if let Err(e) = bragi_serve::serve(c, token, l, std::future::pending()).await {
                    eprintln!("bragi: serve: {e:#}");
                }
            }
            Err(e) => eprintln!("bragi: serve: {e:#}"),
        }
    });
}

fn label() -> String {
    let host = std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()).unwrap_or_default();
    if host.is_empty() { "Bragi desktop".into() } else { format!("Bragi on {host}") }
}

pub fn run(launch: Launch) -> std::process::ExitCode {
    // The demo: an in-process inference node with a test identity, and a throwaway profile
    // unless --home names one.
    let mut _scratch = None;
    let mut _runtime = None;
    let mut demo: Option<Arc<DemoNode>> = None;
    let core = if launch.demo {
        let home = match launch.home.clone() {
            Some(h) => h,
            None => {
                let d = tempfile::tempdir().expect("a temp dir");
                let p = d.path().to_path_buf();
                _scratch = Some(d);
                p
            }
        };
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("a runtime");
        // Two inference nodes of one user, so the pool has something to merge and fail over.
        let node = rt.block_on(DemoNode::start_cloud(&home.join("demo"), Duration::from_millis(45))).expect("the demo nodes");
        let _ = FAULTS.set(node.faults.clone());
        let _ = DEMO.set(node.clone());
        let core = {
            let _g = rt.enter();
            Core::start(node.app_config(&home.join("app"), "Bragi desktop (demo)")).expect("bragi-core")
        };
        node.auto_accept_after(&core, Duration::from_millis(1500));
        demo = Some(node);
        _runtime = Some(rt);
        core
    } else {
        let home = launch.home.clone().unwrap_or_else(default_home);
        let mut cfg = Config::new(home, label());
        cfg.transport = Transport::Internet;
        match Core::start(cfg) {
            Ok(c) => {
                // API keys go to the OS keychain when one is running; otherwise the sealed file.
                c.use_os_keychain();
                c
            }
            Err(e) => {
                eprintln!("bragi: {e}");
                return std::process::ExitCode::FAILURE;
            }
        }
    };
    let play = launch.scenario;
    let app = gpui_platform::application();
    if let Some(port) = launch.serve {
        start_serve(&core, &launch.home.clone().unwrap_or_else(default_home), port);
    }
    let for_app = core.clone();
    app.run(move |cx: &mut App| {
        let mut keys = text_input::bindings();
        keys.push(KeyBinding::new("escape", Stop, Some("Bragi")));
        // The text field's own Home/End win while it has focus; these reach the list otherwise.
        keys.push(KeyBinding::new("pageup", ChatPageUp, Some("Bragi")));
        keys.push(KeyBinding::new("pagedown", ChatPageDown, Some("Bragi")));
        keys.push(KeyBinding::new("home", ChatTop, Some("Bragi")));
        keys.push(KeyBinding::new("end", ChatBottom, Some("Bragi")));
        keys.push(KeyBinding::new("ctrl-home", ChatTop, Some("Bragi")));
        keys.push(KeyBinding::new("ctrl-end", ChatBottom, Some("Bragi")));
        keys.push(KeyBinding::new("ctrl-q", Quit, None));
        cx.bind_keys(keys);
        let bounds = Bounds::centered(None, size(px(1100.), px(720.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some("bragi".into()),
            window_min_size: Some(size(px(560.), px(400.))),
            window_decorations: Some(if cfg!(target_os = "linux") { WindowDecorations::Client } else { WindowDecorations::Server }),
            titlebar: (!cfg!(target_os = "linux")).then(|| gpui::TitlebarOptions {
                title: None,
                appears_transparent: true,
                traffic_light_position: Some(gpui::point(px(12.), px(12.))),
            }),
            ..Default::default()
        };
        let core2 = for_app.clone();
        let opened = cx.open_window(options, move |window, cx| cx.new(|cx| BragiView::new(core2, window, cx)));
        let Ok(handle) = opened else {
            eprintln!("bragi: cannot open a window");
            EXIT.store(1, Ordering::SeqCst);
            cx.quit();
            return;
        };
        let _ = handle.update(cx, |_, window, _| window.set_window_title("Bragi"));
        if play {
            let view = handle.entity(cx).expect("the view").downgrade();
            cx.spawn(async move |cx| {
                let result = scenario(view, cx).await;
                match result {
                    Ok(()) => println!("bragi-scenario: passed"),
                    Err(e) => {
                        println!("bragi-scenario: FAILED: {e}");
                        EXIT.store(1, Ordering::SeqCst);
                    }
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        }
        cx.activate(true);
    });
    core.shutdown();
    drop(demo);
    std::process::ExitCode::from(EXIT.load(Ordering::SeqCst))
}

/// Whether file card `id` of message `m` is a clip (drawn by its video card instead).
fn is_video_file(m: &ChatMessage, id: &str) -> bool {
    id.strip_prefix(&format!("{}#a", m.id))
        .and_then(|n| n.parse::<usize>().ok())
        .and_then(|n| m.attachments.get(n))
        .is_some_and(|a| matches!(a.media, Some(bragi_core::Media::Video(_))))
}

#[cfg(test)]
mod tests {
    use super::splice;

    #[test]
    fn a_delta_lands_at_its_offset() {
        let mut t = "héllo world".to_string();
        splice(&mut t, 6, "there");
        assert_eq!(t, "héllo there");
        splice(&mut t, 20, "!");
        assert_eq!(t, "héllo there!");
    }
}
