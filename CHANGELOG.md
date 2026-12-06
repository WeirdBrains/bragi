# Changelog

All notable changes to Bragi are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and Bragi uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Your voices (Ymir's stored voices, SV5): a clone-voice screen in Settings, in the desktop app and the Flutter app (phone and computer). Record your voice (or pick a WAV: give its path on the desktop), type what you said, name it and tick "This is my own voice" under the node's consent statement; the voice is stored on your Ymir inference nodes, encrypted, and never on this device. Then list, preview (a short sample spoken with it), rename, disable and enable (consent again) and delete (asked first). A clip that is not a 16-bit PCM WAV, or is longer or larger than the node keeps, is refused before anything is sent. `bragi-core::stored_voices` is a temporary client for Ymir's owner-only `/ymir/voices/1` (preview needs Ymir 0.29.0); the bridge has `stored_voices`, `stored_voice_check_clip`, `stored_voice_add`, `stored_voice_rename`, `stored_voice_edit`, `stored_voice_disable`, `stored_voice_enable`, `stored_voice_delete` and `stored_voice_preview`. The demo nodes serve a stand-in.

### Fixed

- A speech-to-text model that can't give timed segments no longer fails the request. Qwen3-ASR on vLLM answers 400 "do not support verbose_json"; `Core::transcribe` now asks again once without timestamps and returns the plain text with no segments. The video soundtrack transcript reads it as untimed lines (`Said in the clip: ...`), and `bragi serve`'s `verbose_json` reply carries empty `segments`.

## [0.21.0] - 2026-12-01

### Added

- A video's sound as a transcript (V5): when a clip's sound can't go as audio (the model doesn't hear, or the request is too large) and the pool or endpoint has a speech-to-text model, the soundtrack is transcribed with timestamps when the clip is attached. The model gets each `[00:03.2] said: …` line between the frames at the time it was said (or after a whole clip), so sight and speech line up, and the clip's line says `sound as a transcript`. The transcript is kept and synced with the message. In the desktop app, the terminal app, the Flutter app on a computer, MCP and `bragi serve`; with `video.audio = transcript` the desktop says why when there is none. Phones send no soundtrack, so they get none.
- Record from the microphone. Desktop: a Record button by the message box (Stop shows the time so far, up to 10 minutes) records the default input as a 16 kHz mono WAV and attaches it as `recording-00m03s.wav`; "To text" on it gives the transcript. Flutter app (phone and computer): a microphone button asks for permission, records a 16 kHz mono WAV and attaches it the same way. `bragi-core::record` holds the shared take (resampling, level, WAV). Android asks for `RECORD_AUDIO`; iOS and macOS say why in `NSMicrophoneUsageDescription`. The terminal app has no recording yet.

## [0.20.0] - 2026-12-01

### Added

- A Ymir / Weirdnet link is optional. The first-run page offers Connect OpenAI (API key, optional base URL, model) as well as Link Ymir, and is shown only when there is no link and no OpenAI connection. Chat, history and the target picker work with only an OpenAI-compatible endpoint; history stays on the device until it is later linked.
- Voice to text and text to voice (Ymir's speech models): `bragi-core` finds the models that transcribe and speak in catalog/1 (`Purpose::Transcribe`/`Speak` and their `SpeechProfile`: voices, languages, formats, speed, input limit) and in an endpoint's `/v1/models` (`weirdnet.purpose`/`weirdnet.speech`, or by name), and calls the pool (`Pool::transcribe`/`speak`) or the endpoint's OpenAI audio API (`/v1/audio/transcriptions` multipart, `/v1/audio/speech`). A voice, format or speed the model doesn't have is refused before anything is sent; a long text is spoken in pieces at sentence ends and joined; Markdown is read as plain text and code blocks are left out; reasoning is never read. Voice choices (models, voice, speed, language) are kept per device in `voice-prefs.json`.
  - Desktop: "Read aloud" under each answer plays on the chat's own player (one clip at a time, Pause to stop); "To text" on a sound waiting in the message box, and on an audio card, puts the transcript in the message box to edit and send.
  - Phone and Flutter app: a Read aloud button beside Copy plays the answer on the chat's clip player; "To text" on a sound waiting in the message box, and on an audio card, puts the transcript in the message box. The bridge has `voice_view`, `transcribe_attachment`, `transcribe_chat_file`, `speak_message` and `speak_text`.
  - Terminal app: `/transcribe [PATH]` (a file, or the attached sound), `/speak [TEXT]` (the last answer, or TEXT, saved as a WAV), `/listen` (opens it in the system player), `/voices` and `/voice [k=v… | clear]`.
  - MCP: `bragi_voices_list`, `bragi_transcribe` (a project file, a data: URL, or a session's file) and `bragi_speak` (text or a session's answer, returned as audio content; `save` with `--allow-writes`).
  - `bragi serve`: `GET|POST /v1/voices`, `POST /v1/audio/transcriptions` (OpenAI's multipart form with `json`, `verbose_json` or `text` replies, or JSON with a path or base64) and `POST /v1/audio/speech` (the audio itself, with `x-bragi-model`, `x-audio-sample-rate` and `x-bragi-duration-ms`).
  - The demo node serves a fake transcriber and speaker, so every shell can be tried without a GPU.

### Changed

- Android release signing: `app/android/app/build.gradle.kts` also reads the `BRAGI_ANDROID_KEYSTORE`, `BRAGI_ANDROID_KEYSTORE_PASSWORD`, `BRAGI_ANDROID_KEY_ALIAS` and `BRAGI_ANDROID_KEY_PASSWORD` environment variables when there is no `key.properties`. A release upload key now exists and its secrets are set, so the next release's apks and `aab` are signed with it; docs/RELEASES.md covers backup, rotation and Play App Signing.
- `scripts/testflight-ios.sh` archives the iOS app, and uploads it to TestFlight, from a Mac signed in to the owning Apple Developer team (by hand; docs/RELEASES.md).
- weirdnet-openai 0.2.5 as a bragi-core test-only dependency, so the voice tests run Bragi against the real Ymir bridge.

## [0.19.1] - 2026-11-29

### Fixed

- A clip attached to a model whose video limits Bragi plans from (`/v1/code/chat` with `video.path`, and every shell's attach) no longer fails with ffmpeg's "Non full-range YUV is non-standard" message: frame times stop at the clip's last decodable frame (one frame before its end), where a seek used to find nothing. The phone plan and the frame tool stop there too.
- The frames sampled from a clip follow the model's `video_frames_per_minute` over the clip's length (8 for a 4 s clip at 120 a minute), still within `max_images` and the context budget; 0.19.0 planned 94 for qwen3-vl-8b from the context alone.
- A model whose image cost is reported (Ymir 0.25 publishes Qwen-VL's from its `preprocessor_config.json`: 32 px patches, at most 16384 tokens per image) is planned with that cost; the estimate for a video model without one (0.19.0) applies only when nothing is reported or set, and the chip no longer says "frame cost estimated" then.
- When ffmpeg returns no frame at a time, the error says so ("ffmpeg returned no frame of clip.mp4 at [00:03.9]; the clip may end early or be damaged there") instead of ffmpeg's encoder message.

## [0.19.0] - 2026-11-29

### Added

- The whole thinking stays with the answer and opens whole, in the desktop app, the terminal app and the phone apps. Folded, the thinking line reads "Thought for 12s · " and a one-line headline: the provider's reasoning summary when there is one, else the thinking's first line. Opened, long thinking scrolls in its own box and is drawn a page at a time (the desktop shows the first pages and "Show more"/"Show all", the phone builds pages as they scroll into view, the terminal caches its wrapped pages), so a long thought stays fast.
- A provider's reasoning summary (OpenRouter `reasoning_details` of type `reasoning.summary`) is kept beside the whole reasoning, in history and through sync (`reasoning_summary`, absent when there is none; older records read as before).
- `bragi serve`'s `/v1/chat/completions` passes `image_url`, `input_audio` and `video_url` parts through to the model (they were dropped and only the text went). The model picked must read them; a remote image URL is refused, as the pool never fetches one.

### Fixed

- A video model that reports its video limits but no image cost (qwen3-vl-8b on Ymir 0.24, which is not marked for images) no longer refuses a clip with "image cost isn't reported": its frames are sized from its video limits (448 px frames counted at 256 tokens, no more than its frames per minute over its longest clip). The limits chip says "frame cost estimated". A reported or user-set cost still wins.
- Choosing a model for a clip that goes whole asks for one that reads video, not images, and the catalog counts a model's video input when it checks what it reads.
- A continued answer from an endpoint keeps the thinking already shown instead of overwriting it, and thinking that resumes after a tool call or after some answer text starts a new paragraph instead of running into the last one.

## [0.18.0] - 2026-11-28

### Added

- Native video (V4): a clip goes whole, as one `video_url` part, to a model that reads video (catalog/1 `inputs.video` from weirdnet-agent 0.5.10, or an endpoint's `/v1/models` `weirdnet.video`) when it fits every limit the model reports: `video_max_seconds`, `video_max_bytes` and the request size (an endpoint's `max_request_bytes`, or the pool's link limit). A missing limit, a trimmed range, a clip not kept on the device or a model without video sends the frames as before, and so does a server that turns the clip down (the frames hint, a 413), once, saying so. The attach chip and the bubble say "whole clip (12.5 MiB)" or "6 frames" in every shell; the limits chip says how long and large a whole clip may be; the per-model override takes `video_seconds`, `video_bytes` and `video_frames_per_minute`. Later turns send the earlier clip's frames, never the clip again.

### Removed

- Intel (x86_64) macOS: the macOS release is Apple Silicon only (`bragi-VERSION-aarch64-apple-darwin.zip`, `.dmg` and `.tar.gz`), no longer a universal build (the shared release rules dropped Intel Macs on 2026-11-27). Earlier releases keep their universal files.

### Changed

- A Ymir server's link code (`weirdnet-ymir://link/…`) is now linked cert-only by default, in every app: the server gets a certificate and a service grant (as an inference node; `bragi-tui link CODE --server model` for a model-only node) and never your identity seed. `bragi-tui link CODE --full-identity` opts out and sends the seed. A Ymir older than 0.8.0 can't take a cert-only link; the link fails and keeps nothing.
- weirdnet-agent 0.5.11, weirdnet-backends 0.4.11 and weirdnet-model 0.5.5 (the Ymir fencing and speech fixes, and the Transcribe/Voxtral additions; nothing in Bragi's behavior changes).
- weirdnet-agent 0.5.10 (the `video_url` part, `inputs.video` and the video limits). An endpoint's HTTP 413 now says the request is too large.

## [0.17.0] - 2026-11-27

### Added

- The Release workflow bundles the LGPL ffmpeg: each desktop job builds ffmpeg and ffprobe with `scripts/build-ffmpeg.sh` (FFmpeg 9.0.2 from the pinned, checksummed tarball) on its runner and packs them with Bragi: the Linux tarballs and zips (`bin/`, notices in `share/doc/ffmpeg/`), the macOS app (`Contents/Helpers`, universal: one build per arch joined with `lipo`) and tarball, and the Windows zip and installers (beside `bragi.exe`; built statically in MSYS2). Each job checks the bundle is there. The deb, rpm and Arch packages still recommend the distro's ffmpeg instead.
- The desktop release builds have the on-device model's engine (the `on-device` Cargo feature, llama.cpp built for the baseline CPU, not `-march=native`), in the desktop and terminal-only binaries and so in every package: Linux x86_64 and ARM64; macOS universal, with llama.cpp's Metal backend (its shaders embedded, so the model runs on the Mac's GPU); Windows x86_64 (MSVC) and ARM64 (clang-cl and Ninja from Visual Studio, since ggml's ARM CPU backend needs `GGML_NATIVE` under MSVC proper). The workflow checks the engine is in each binary (and that the macOS slices link Metal), checks no runner path (the checkout, the cargo registry, the home folder) is in it, and runs clippy with the feature. `scripts/dist-linux.sh`, `scripts/dist-macos.sh` and `scripts/dist-windows.ps1` take `BRAGI_FEATURES` (default `on-device`; empty, or `none` on Windows, builds without); llama.cpp's `__FILE__` paths are remapped (`-ffile-prefix-map`, `/d1trimfile` for MSVC, `-fmacro-prefix-map` for clang-cl). bragi-core's new `build.rs` links clang's runtime (`libclang_rt.osx`/`ios`) on Apple targets with the feature, for the `@available` checks in llama.cpp's Metal code. The deb and rpm packages depend on libstdc++.
- The Android and iOS apps have the on-device model's engine: the Flutter build hook (`app/hook/build.dart`) builds the bridge with `on-device` for phones (other Flutter targets don't; the `on_device` user-define overrides it), with llama.cpp from Flutter's own NDK and minimum API on Android and the static libc++ (a Flutter apk ships no `libc++_shared.so`), and Metal on iOS. The Release workflow checks every apk's and the ipa's bridge has the engine, needs no `libc++_shared.so` (Android) or links Metal (iOS), and has no runner path. New app dependency `code_assets` (for the hook).

### Fixed

- The phone apps' Rust bridge no longer contains build paths: the hook now remaps them itself (`--remap-path-prefix`, `-ffile-prefix-map`), because the `RUSTFLAGS` in `dist-android.sh`/`dist-ios.sh` never reached the hook's trimmed environment.

## [0.16.1] - 2026-11-27

### Fixed

- The release builds of 0.16.0 failed, so it shipped no files; 0.16.1 is the same app with the builds fixed: the terminal-only `bragi` (the Linux `bragi-tui` packages, the BSDs) compiles again, the iOS app builds with Xcode 26 (video_player_avfoundation 2.12.5 needs the iOS 26 SDK), and the macOS dmg is sized from the app so it no longer runs out of space.

## [0.16.0] - 2026-11-27

### Added

- The optional on-device model (B4): Settings → **On-device model** in the desktop and the Flutter app, and `/on-device [on|off|use ID|get ID|stop|remove ID]` in the terminal app. Off by default, per device (`on-device.json`). Turning it on downloads nothing: each model (weirdnet-model's catalog: Gemma 4 E2B on phones, E4B elsewhere) downloads only after its consent card (what, how big, from where, where it is saved and the free disk) gets an OK, into `<data dir>/models`, resuming a stopped download and checking the SHA-256. A downloaded, chosen model shows in the target picker as **On this device**; chats bound to it run in-process (text only) with stop, and a chat or completion for the pool falls back to it when no node and no fallback endpoint can answer. `bragi mcp` takes `endpoint: "device"`. The engine (llama.cpp through weirdnet-model's `llama` feature) is in builds with the new `on-device` Cargo feature of bragi-core, bragi-desktop, bragi-tui and bragi-bridge; without it the setting says the build has no on-device engine.
- Stored clips, polish (LF-43): the Flutter app's Settings → Video → **Play clips on all my devices** switch (bridge `video_store_clip`, `set_video_store_clip`, `video_stored_clip_max_mib`). The copies played from `<data dir>/clips` are cleaned up: deleting a message or a conversation removes its copies, Clear all history empties the folder, and each start drops copies not played for 30 days, half-written ones and then the least recently played until the folder is under 1 GiB (a copy is written again from its message when played).
- Video follow-ups (LF-43): the desktop player's **Fullscreen** (the picture and controls fill the window; Escape or **Exit fullscreen** comes back, and the window leaves fullscreen only if the player put it there). Opt-in **stored clips**: with Settings → Video → **Play clips on all my devices** in the desktop or `/store-clips on` in the terminal app (this device's `video-prefs.json`, `video.store_clip`), a clip of up to 25 MiB is copied into its message, syncs with it and is deleted with it, so linked devices play it without the original (the copy is checked against its BLAKE3 hash and written to `<data dir>/clips`; it is never sent to a model). An LGPL ffmpeg for the bundles: `scripts/build-ffmpeg.sh` builds FFmpeg 9.0.2 from the pinned, checksummed tarball with `--disable-gpl --disable-nonfree` and only what Bragi runs; the Linux tarballs, the macOS app (`Contents/Helpers`, which Bragi now searches) and the Windows zip and installer carry it when `BRAGI_FFMPEG_DIR` (or `dist/ffmpeg/<triple>`) has a build. The deb and rpm packages recommend the distro's ffmpeg, the Arch package lists it in `optdepends`, and the Nix package uses nixpkgs' `ffmpeg-headless`. New `THIRD_PARTY_NOTICES.md` with the LGPL notice, source and exact configure line, shipped in every package.
- The VS Code extension does the rest of what the apps do with a chat (LF-40): files, the selection, images and sound attached in the panel (`/v1/code/chat` takes `attachments`); reactions and deleting a message with undo; opening a chat from history and chat folders; and showing a link code for another device. New `bragi serve` routes: `GET /v1/sessions/{id}`, `…/messages/{id}/react`, `DELETE …/messages/{id}`, `/v1/undo`, `/v1/folders…`, `/v1/sessions/{id}/folder`, `/v1/link/offer…`. `docs/design/extension-parity.md` has nothing left open.
- Agent mode and outside MCP servers in the VS Code extension (LF-40): `bragi serve` manages the MCP servers (`GET|POST /v1/mcp-servers`, `PUT|DELETE /v1/mcp-servers/{id}`, `…/enabled`, `…/test`, `…/always-allow`; secrets go in once and never come back) and answers approval cards (`POST /v1/agent/approve`); `/v1/code/chat` takes `agent` and `folder`, and its approval events say whether "always allow" applies. The extension adds a server's scope, edit, test and taking back "always allow", and the chat panel's **Agent** switch with approval cards (allow once, for this task, always, deny).
- Video in the phone app (LF-43, V3): attach a clip from the gallery or files with the video button; the limits chip under the composer opens a sheet for this device's override. On Android and iOS the platform decodes the frames Bragi plans for the model (no ffmpeg on phones; no sound from phone clips yet); a Flutter build on a computer uses ffmpeg. The message shows a video card that plays the clip inline (Play/Pause, a seek bar, elapsed / total, Mute) with the frames the model saw beneath it (tap one to play from there), and otherwise says why and offers **Open in system player**. A clip and an audio file never play at once, and leaving the chat stops it. New dependency: `video_player`.
- Video in the VS Code extension (LF-43, V2): attach a clip from the chat panel (**Video…**, the Explorer's context menu, a drop, or **Bragi: Attach Video to Chat…**) on the Bragi target; `bragi serve` samples it with the same limits and override as the app (`video` on `POST /v1/code/chat`, which streams a `video` event with the frames; `POST /v1/video/limits` and `/v1/video/limits/set`). The panel shows the limits chip with **Limits…** for the override, plays the clip with the webview's `<video>` (mp4, m4v, mov, webm, ogv) with the frames the model saw beneath it, and otherwise says why and offers **Open in system player**.
- Video player, V2 slice 2 (LF-43): the desktop plays an attached clip inline (ffmpeg decodes up to 15 fps at up to 960 px; the picture follows the sound, or a silent clock, and drops frames that come late), with Play/Pause, a seek bar, elapsed / total, Mute and the frames the model saw (click one to play from there). When it can't play inline (no ffmpeg, the clip isn't on this device, ffmpeg can't read it, or decoding falls behind) the card says why and offers **Open in system player**. A clip and an audio file never play at once. The terminal app shows a video bubble (`video  clip.mp4  0:42  12 frames  sound sent`) and adds `/frames` (the times and labels of the frames sent) and `/play` (the system player). The original clip is remembered by its path when `keep_original` is on, so playing works on the device that attached it.
- Video, V2 slice 1 (LF-43): a clip is sampled off the UI thread, sized from the endpoint's `/v1/models` limits when the chat goes to an endpoint. Each model's video limits show in a chip (`video ready (…)` or `video needs image cost: set limits for MODEL`), and this device's override is set with `/video-limits key=value …` / `/video-limits clear` in the terminal app or the Limits editor in the desktop composer (keys `context`, `image_tokens`, `image_patch`, `image_edge`, `max_images`, `audio_seconds`, `audio_tokens_per_minute`, `max_request_bytes`); it fills what isn't reported and only tightens what is, and says which values it ignored.
- `bragi mcp`: `bragi_video_probe` (length, size, frame rate, sound) and `bragi_video_frames` (frames as images, each after a `[mm:ss.s]` text block, times in `structuredContent`; a `count` of 1 to 64 or sized for `model`), and a `video` input on `bragi_chat`. Clips inside the project root or as base64 `data:` URLs.
- Bragi starts stdio MCP servers with a 64 MiB line cap (weirdnet-mcp's default is 4 MiB), so tool results with many images arrive. weirdnet-mcp 0.6.1 → 0.6.2.
- Video attachments, phase 1 (LF-43): `/attach clip.mp4` in the terminal app and the desktop's attach box sample the clip with ffmpeg into timestamped frames (and the soundtrack, when the model takes audio and reports its limits) sized from the model's reported limits: the pool's catalog (context and `MediaLimits`: per-image cost or patch size, edge, images per request, audio length, request bytes; weirdnet-agent 0.5.7). The core also reads an OpenAI-compatible endpoint's `weirdnet.context`/`weirdnet.limits`/`weirdnet.max_request_bytes` from `/v1/models` (`Core::endpoint_video_limits`); the terminal app and the desktop don't use it yet. There is no default frame count: when nothing reports the limits, the attach refuses and names what is missing, and a per-model override (`video-limits.json`) can set them; it fills missing fields and can only tighten reported ones. weirdnet-agent 0.5.6 → 0.5.7, weirdnet-backends → 0.4.8. Needs `ffmpeg` and `ffprobe` (`BRAGI_FFMPEG`, beside the executable, or `PATH`). No player yet: the chat shows the first frame.

### Changed

- weirdnet-model 0.5.3 → 0.5.4 (additive: transcription purpose, Voxtral Mini 3B, reported model limits); Bragi's Models screen API is unchanged.

## [0.15.1] - 2026-11-26

### Changed

- Device sync pulls the roster, conversations and wake cards from each device in one session (weirdnet-sync 0.8.5 `pull_types_shared`: one hello and roster catch-up instead of one per type). A type a device refuses fails alone; works with devices on 0.7.1 to 0.8.4. weirdnet-sync 0.8.4 → 0.8.5.

## [0.15.0] - 2026-11-26

### Added

- Wake-ups (B4, weirdnet-push 0.1.1): each device makes a wake handle and key and shares them, sealed as `bragi.wake`, only with your linked devices (never with cert-only servers). A wake carries no message content, and stale or repeated wakes are refused. Settings, Wake-ups: on by default with an off switch (off withdraws the card and forgets the key). "Wake through your relay" is opt-in and off by default: it keeps a connection to your home relay on `/weirdnet/wake/1` so linked devices can wake this one without Google or Apple push, and it asks first because it uses more battery. On Android it runs as a foreground service with a quiet notification, so F-Droid builds can be woken too. In the desktop window, the Android app and `bragi-tui wake [status|on|off|relay on|off]`. APNs and FCM delivery are not wired yet.
- An F-Droid build recipe that passes `fdroid lint`, with the store text and icon in fastlane metadata. F-Droid builds have no QR camera (its scanner needs Google ML Kit, which is not free software) and pair with a desktop by typed code.

## [0.14.0] - 2026-11-26

### Fixed

- A Ymir inference server linked cert-only (`--server inference`) can read your conversations again: they are sealed under a key for conversations alone while such a server is linked, and chats from before the link are re-sealed for it after a sync pass that reached every device (and moved back once no such server is left). Every Bragi device that shares conversations with one needs this release.

### Changed

- weirdnet-sync 0.8.4, weirdnet-net 0.8.3, weirdnet-agent 0.5.6 and weirdnet-backends 0.4.7.

## [0.13.0] - 2026-11-26

### Added

- A Training view on the Models screen, in both shells (desktop: a Training toggle; Flutter: the Training button): each of your Ymir model nodes' training runs (status, base, adapter, dataset and its license, loss) and resumable jobs (state, attempt, last checkpoint), and the versioned rollouts on your inference nodes with each version's share of new conversations, which one is the canary and the run that trained it. A read only; it needs Ymir 0.16.0 (`/ymir/train-status/1`) on the model nodes, and devices without it are counted, not shown. `Core::training_overview` and `bragi_core::models::training` in the core, `training_overview` in the bridge.

## [0.12.0] - 2026-11-25

### Added

- The Flutter app uploads a model from this device to one of your model nodes, like the desktop dialog (Models, then Upload a model): the file is read and hashed first, then sent with its name, license, the base for an adapter, whether the node keeps it after a restart (`node.toml`), copies to other nodes and an optional rollout on an inference node with its share of new conversations in percent (presets or typed, 0 to 100). Progress with Cancel; sending it again resumes, and the Models screen lists unfinished uploads with Resume and Forget. A phone often can't hold a multi-GB model, so the dialog also shows the same upload as a `ymirctl models upload` command for a computer that has the file (it warns above 4 GB on a phone). Bridge: `models_inspect_upload`, `models_upload`, `upload_command`, `models_pending_uploads`, `models_forget_upload`, `models_inference_nodes`, `upload_percent_presets` and the `uploaded` event; `UploadSpec::ymirctl_command` in `bragi-core`.

## [0.11.0] - 2026-11-25

### Added

- The model picker (desktop and terminal) tags a model you uploaded or trained with where it came from and its license (`upload, MIT`, `train`), straight from the pool catalog, without asking each node (Ymir's model-upload U8; needs Ymir 0.15.3 on the inference node, which fills catalog/1's `origin` and `license`). Hub models carry no tag, as on the Models screen. `ModelInfo.origin`, `license` and `origin_tag()` in `bragi-core`.

### Changed

- weirdnet-agent 0.5.4 and weirdnet-backends 0.4.5.

## [0.10.0] - 2026-11-25

### Changed

- The desktop Upload dialog's rollout share is a percentage now (Ymir's decision 8, 2026-11-25; needs Ymir 0.15.0 on the inference node): presets 0, 1, 5, 10, 20, 50 and 100%, or any whole percentage from 0 to 100 typed in. It replaces the 0/1/5/10 weight choice. The upload is added at weight 0, then given exactly that share; the other versions share the rest. An inference node on an older Ymir keeps it at weight 0 and the dialog says why and shows the `ymirctl` commands. `RolloutAsk.percent` (was `weight`; unfinished uploads saved by 0.8.0 and 0.9.0 still read).
- Copying an upload on to other nodes: a node that can't copy it from the node it went to (it can't reach that node, or runs an older Ymir) now gets the file from this device instead, as `ymirctl models upload --node all` does, and its result line says so. A node that refuses (no space, a name in use) is still reported as it is.

## [0.9.0] - 2026-11-25

### Added

- Copy an upload on to other model nodes (Ymir's model-upload plan, U6; needs Ymir 0.14.0 on them): the desktop Upload dialog has "Also copy to" for the other ready nodes. The file is sent once from this device; the others copy it from the node it went to, node to node, and each saves it in its own `node.toml` (unless "Keep it" is off). A node without room after what it keeps free is left out before anything is copied, and the result says so per node. `UploadSpec.copy_to` and `UploadedView.copies` in `bragi-core`.

## [0.8.0] - 2026-11-25

### Added

- Add an upload to a rollout (Ymir's model-upload plan, U4 follow-up; needs Ymir 0.13.0 on the inference node): the desktop Upload dialog takes an optional rollout name, the inference node that runs the rollout and a canary weight (0, 1, 5 or 10%). After the upload, Bragi adds the model as the rollout's next version over Ymir's `/ymir/rollouts/1`, saved in that node's `node.toml`, and shows the result. Raising a version above 10% stays with `ymirctl models rollout weight --eval`. If the node refuses or runs an older Ymir, the dialog says why and shows the `ymirctl` command instead. `bragi-core` has a small, temporary copy of the rollouts wire types (`models/ymir_rollouts.rs`), and the demo nodes answer rollouts too.

## [0.7.0] - 2026-11-25

### Added

- Upload a model from this device (Ymir's model-upload plan, U4; needs Ymir 0.12.0 on the model node): the desktop Models screen has an Upload dialog for a GGUF model or LoRA adapter. It shows what the file is before anything is sent (model or adapter, format, architecture, size), then takes the node, the name, an optional license, an adapter's base (one the node serves) and whether to keep it in the node's `node.toml` (on by default). Progress shows with Cancel; the node keeps what was sent, and the screen lists unfinished uploads with Resume and Forget, also after Bragi restarts. The node's refusals are shown with what to do: no space left after the free space its owner keeps (`upload_keep_free`), a name in use, an adapter for a base it doesn't serve, a Ymir too old to take uploads. An adapter for llama.cpp says it is used from the base's next start. The result shows the `ymirctl` commands that add it to a rollout. `bragi-core` has the logic (`Core::models_inspect_upload`, `models_upload`, `models_pending_uploads`, `models_forget_upload`) and the bridge passes the new event through; the Flutter dialog comes later.

### Changed

- `weirdnet-agent` 0.5.2, `weirdnet-backends` 0.4.4 and `weirdnet-model` 0.5.3. A node's stored models now carry their origin, base and license.

## [0.6.0] - 2026-11-24

### Added

- Ymir rollouts (Ymir's training plan P4b): the versions of a rollout (`support@2`, `support@3`) are folded under its name in the model list, so the picker shows one row, and picking the name lets the pool choose a version for each conversation. The terminal app lists the versions after the name so one can be pinned; a pinned version keeps its nodes and context limit.

## [0.5.0] - 2026-11-24

### Added

- Cert-only links for Ymir servers (Ymir's M10): `bragi-tui link CODE --server inference|model` links a server shown by `ymirctl pool link --cert-only` with a certificate and a service grant signed with your identity, never the identity seed. An inference server also gets the keys for the pool's conversations; a model server gets no data keys. `Core::pair_accept_confirm_server` does the same for the other shells.

### Changed

- `weirdnet-sync` 0.7.1 and `weirdnet-device-link` 0.4.2, so Bragi syncs with servers linked cert-only (including roster-only model nodes).

## [0.4.0] - 2026-11-24

### Added

- The conversation history sidebar can be hidden, and the choice is remembered. In the terminal app: F10, Ctrl-B when it is hidden, or `/sidebar`. In the desktop window: History in the title bar, or Hide on the sidebar. On a wide Flutter layout (a tablet or a desktop window), the same Hide control folds the bar away; on a phone the history stays in the drawer.
- A device can be linked to more than one Ymir pool and can switch which one chats go to. Each pool keeps its own identity, history and node addresses. Settings lists them, and can add, rename, switch or forget a pool. The terminal app also has `bragi pool list|add|switch|rename|remove` (and `/pool` in the app). Adding a pool shows the same link code as the first pairing.

## [0.3.0] - 2026-11-24

### Added

- Training consent per chat (Ymir's training plan P2): a chat is used for training only when you mark it. The phone and desktop apps have a cap button in the chat's top bar (it asks first and says what is left out), the GPUI desktop app a Training button next to Agent, and the terminal app `/train` and `/train off` (the chat's title shows `· training`). It syncs to your linked devices as Ymir's `{conversation}/train` record, and your Ymir nodes export only marked chats (`ymirctl context export --training`), on your own devices, without system prompts, attachments, tool results or reasoning. Withdrawing it takes the chat out of later exports.

### Fixed

- `set_theme_preference` in the bridge keeps any other preference by updating the two it sets (clippy's `needless_update`).

## [0.2.1] - 2026-11-23

0.2.0 was tagged but its Release workflow failed, so it has no release artifacts or GitHub release; 0.2.1 is the first release with everything listed under 0.2.0.

### Fixed

- A shell command that runs out of time or is stopped now ends at once with everything it started, on every Linux: the process group gets SIGKILL directly instead of through the `kill` program, whose `kill -KILL -PID` form fails in procps-ng 4 (Ubuntu 24.04).
- macOS: the `bragi` binary inside Bragi.app is ad-hoc signed as well as the app, so `codesign --verify` passes now that the app opens through the `bragi-app` launcher.
- Release workflow: the Linux package check lists the desktop tarball alone (`bragi-[0-9]*`), not the terminal-only `bragi-tui` tarball too.

## [0.2.0] - 2026-11-23

### Changed

- Chat and code are modes of one conversation in the terminal app, not separate screens. Tab (or Shift-Tab, `/chat`, `/code`, `/mode`) switches; the conversation, its transcript, the draft and the code context stay. A plan made in chat goes to the model with the next code request, and code turns (the ask, the answer with its Thinking, shell runs) are saved in the conversation, so chat sees them too. Code turns are marked `code` in the transcript (and on desktop and phone, which show the same conversations). The header shows which mode you are in. Ctrl-B now moves between the message box and the chats (Tab used to). Older conversations open as chat turns; nothing needs migrating.
- `bragi` is now the terminal app as well: `bragi` with no arguments, or `bragi PATH`, runs it in the same program (no hand-off to another binary), and `bragi --help` lists everything. The desktop window opens with `bragi desktop` (the desktop entry, the macOS app and the Windows Start menu shortcut do this for you). A build without the window (BSD, servers) is the same `bragi`, terminal app only. `bragi serve` and `bragi mcp` are unchanged. `bragi-tui` still works as a thin alias (a symlink to `bragi` on Linux and macOS, a small program on Windows) for one release, then goes.
- The packages keep the `bragi-tui` name for the terminal-only build: it installs `bragi` (no GUI libraries) and `bragi-tui` links to it.

### Added

- The desktop link: `bragi linker pair` shares this computer's project folders with Bragi on a phone. It shows a QR code (and a code to type) that pins the desktop's key and expires after five minutes or one use. Paired phones read and write files there, gather code context, apply and undo changes, and run shell commands as you with output streamed back and a stop button. They connect directly over the LAN or VPN or through the Weirdnet relay, end-to-end encrypted either way. Nothing outside the shared folders is reachable. `bragi linker devices`, `revoke`, `roots` and `confirm` manage it. See [docs/desktop-link.md](docs/desktop-link.md).
- Code mode in the phone app. A Chat/Code toggle switches what the message box sends in the same conversation. A project is a shared folder on a paired desktop (or a local folder on a computer). You pick files and folders for the context, review the proposed changes hunk by hunk, apply and undo them, and run shell commands with streamed output and a stop button. **Pair with desktop** scans the desktop's QR code with the camera or takes the typed code, and sets the route (Auto, Direct only, Weirdnet first). Up and Down on a hardware keyboard walk the prompt history (the chat's, or the project's), and a bell lists past notifications.
- The terminal app keeps a prompt history: Up and Down at the first or last line of the message box walk back through what you sent (and give back what you were typing), shell style, without repeats in a row. Chat has one history; code mode has one per project folder. Up to 1000 entries are kept in the profile.
- Past notifications: every toast is kept (up to 200, in the profile) and listed newest first in a window opened with F9, `/notifications` or the bell in the header, which shows how many are new. A toast under the pointer stays until the pointer leaves.
- Shell commands from the terminal app: `!cmd` or `/shell cmd` runs in the project folder, and its output and exit status are kept in the conversation. Esc stops a running command.
- `/root DIR` in code mode makes a missing folder (or fills an empty one) with a starter `README.md` and `.gitignore`; existing files are never touched. A suggestion can be asked with no files in the context (to create them).
- Folders, not only files: `/attach DIR` sends a folder's text files as one attachment (respecting `.gitignore` and the size limits), and the file picker's filter matches folders too.
- In the terminal app, every list takes the mouse: themes, the file picker and the notifications as well as chats, models and settings. A click picks a row; a click on the picked row (or a double click) uses it, and the wheel scrolls.
- A Models screen on the desktop and phone apps: search the Hugging Face Hub with a fit badge for each of your Ymir nodes, pull a model to one node, the best-fitting node or all of them with progress and cancel, see what each node has, and remove with a confirm. It runs over Weirdnet with this device's identity; nodes accept it only from devices linked to their owner.
- See and save the files in a chat, on desktop and phone. Each file attached to a message (text, image or audio) and each file an answer writes (a code block that names its file, such as ```` ```python hello.py ````, or an embedded image) gets a card under its message with its name, type and size, a preview (the first lines of a text file, or the picture), and Save. On desktop, Save opens the system save dialog. On the phone, it opens the system save sheet.
- Audio files in a chat play on their card, on desktop and phone. Each card has Play/Pause, a seek bar and the elapsed and total time, and the total shows before the clip loads. Only one clip plays at a time, and it stops when you switch chats. Phones play through the system player and audio session, so calls and other apps pause it. The desktop plays through the system audio output; with no sound device, the controls still work, silently. On Linux the desktop app now needs ALSA (libasound).
- `bragi-tui`, Bragi in a terminal, locally or over SSH. It links with a code, QR code or node address, and has sessions in nested folders, OpenAI-compatible endpoints in Settings, and a picker for where chats go and the model. Chat streams with stop and continue, replies render as Markdown with highlighted code, and the Thinking section folds open. It takes text, image and audio attachments and shows node status. Keyboard shortcuts are listed on a help screen, and copying goes through OSC 52.
- Code suggestions and rewrites in the terminal app. It takes files and folders as context (respecting `.gitignore`) and rewrites a file or line range. Each hunk of the diff (unified or side by side) can be accepted or rejected, the write can be undone, and `bragi-tui code` does the same from scripts.
- The terminal app has a new look, themed with weirdnet-themes: Bragi's own palette by default, light and dark, any of the crate's themes with `--theme`, and `NO_COLOR` and ASCII fallbacks. It has rounded panes, bubbles for your messages, a status bar, windows over a dimmed screen, toasts, a styled diff view and a QR code beside the link code.
- `bragi-tui` ships in the Linux, macOS and Windows downloads, and as its own deb, rpm and Arch package without GUI libraries.
- `bragi serve`: a local API on 127.0.0.1 for editors and other local tools (token-protected), also
  available from the desktop app with `bragi --serve`, and as the headless `bragi-serve` binary.
- A VS Code and Cursor extension (`editors/vscode`): inline code suggestions, rewrites with a diff
  to accept or reject, and a chat panel that uses the editor's context.
- Rewrites in the editor extension are reviewed hunk by hunk: Accept and Reject over each hunk, Accept All and Reject All, and the editor's undo takes an accepted hunk back. The hunks come from `bragi serve` (new `/v1/code/hunks` and `/v1/code/apply` routes), the same `bragi_core::code` hunks the terminal app reviews.

### Fixed

- The phone app's theme editor no longer rebuilds during a build when it opens, and its Saved message stays in view however far the colours are scrolled.
- Code mode in the terminal app no longer clears itself: every ask, answer and shell run stays in one scrollable transcript, and each answer's Thinking is kept, folded to its title line, and opens with a click (Ctrl-K still opens or folds them all).
- Thinking from an agent task is kept with its answer in the history.
- Code mode fits its prompt to the model's context window: files that don't fit are left out (and named), and a "request exceeds the available context size" refusal is retried once with fewer files or shown as a plain message instead of raw JSON.

## [0.1.1] - 2026-11-21

### Added

- Replies render as Markdown on the desktop and the phone: bold, italic and strikethrough, headings, lists and task lists, quotes, tables, links (opened in your browser, address shown on hover), rules, inline code, and code blocks with highlighting, their language and a Copy button. It renders as the answer streams, without flicker or broken half-open code blocks. Each reply has a Copy button for its raw Markdown. Raw HTML stays text and images are never fetched.
- A Thinking section above each answer from a reasoning model, on desktop and phone. The model's reasoning streams into it live with the time it takes, it folds away when the answer starts, and you can open it again. Before anything arrives, the reply says it is waiting. Reasoning comes from servers that send it apart from the answer (llama.cpp, vLLM) or from a `<think>` block at the start of the text (Qwen3 and similar). It is kept with the message and is not sent back to the model.
- Delete from your history: a single message (hover or long-press it; deleting a question asks whether to delete its answer too), a whole conversation from the history list, or all history from Settings behind a typed confirm. Message and conversation deletes can be undone for a few seconds.
- Deletes reach your other linked devices with the next sync, and each device removes the deleted messages, their attachments and older versions from its own stored history. Deleted messages are never sent to a model again.
- Emoji reactions on any message, the model's replies too, on desktop and phone: a quick bar (👍 👎 ❤️ 😂 🎉 🤔) and a picker (hover on desktop, long-press on the phone), shown as small pills under the message. Click a reaction again to remove it. They are saved with the conversation, sync to your other devices and go when their message is deleted. The next turn tells the model about them in a short note, such as "[The user reacted to this reply with 👎]". They are not part of Copy.

### Fixed

- Links carry node addresses, so Bragi finds inference nodes that discovery misses.
- Paste a node address into Link a device on desktop and mobile; it is kept and dialed at once.
- A clearer message when no inference node is found, saying what to check.
- Desktop has a Copy button for the link code and Ctrl+Shift+V to paste one.
- The Link a device node notice clears itself or times out with advice, and its placeholder fits.
- The chat scrolls with a fixed composer, sticks to the latest message and offers Jump to latest.

## [0.1.0] - 2026-11-20

### Added

- Chat with the models on your own [Ymir](https://github.com/WeirdBrains/ymir) cloud, with streaming, stop and continue.
- Device linking with link codes and QR codes, and history that syncs between your devices.
- Desktop app for Linux, macOS and Windows, and a phone app for Android and iOS.
- Bragi and Ymir accept each other's link codes.
