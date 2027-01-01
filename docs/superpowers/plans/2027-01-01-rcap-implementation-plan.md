# `rcap` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build `rcap.exe`, a standalone minimalist Windows 10/11 instant-replay recorder in Rust keeping a GOP-aligned RAM buffer of hardware-encoded video and audio packets with a zero-overhead background Win32 tray daemon and an isolated `rcap.exe --settings` (`eframe`/`glow`) configuration UI.

**Architecture:** Single `.exe` operating in two modes: (1) background Win32 daemon (`Local\rcap_daemon_v1`) driving zero-copy GPU capture (`DXGI Desktop Duplication` / `WGC`) -> `ID3D11VideoProcessor` (`BGRA8` to `NV12` + scaling) -> Media Foundation Hardware Video Encoder MFT (`H.264`/`HEVC`) + WASAPI audio (`48 kHz` stereo -> AAC MFT) -> GOP-aligned RAM ring buffer -> atomic `IMFSinkWriter` stream-copy `.mp4` muxer; and (2) on-demand `rcap.exe --settings` (`Local\rcap_settings_v1`) `eframe` (`glow`) UI communicating over Named Pipe `\\.\pipe\rcap_ipc_v1`.

**Tech Stack:** Rust (`x86_64-pc-windows-msvc`), `windows` crate (D3D11, DXGI, WGC, MediaFoundation, WASAPI, Win32 Shell/UI/Pipes/Registry), `serde` + `toml`, `eframe` (`glow` backend, no `wgpu`), `png` + `embed-resource` (`[build-dependencies]` only).

**Spec:** `docs/superpowers/specs/2027-01-01-rcap-design.md` (and `plan.md`)

## Global Constraints

- Target OS & hardware baseline: Windows 10 Build `19045` (22H2) & Windows 11 (`x86_64-pc-windows-msvc`), verified on Pascal `NVIDIA GeForce GTX 1050 Ti`.
- Single standalone `rcap.exe` with zero external runtime DLLs, zero FFmpeg, zero game DLL injection, and zero resident GUI/OpenGL context in the background daemon process.
- Release profile: `lto = true`, `opt-level = "s"`, `strip = true`, `codegen-units = 1`, `panic = "abort"`, target binary size ~4–9 MB.
- Pascal compatibility: `BPictureCount = 0` across video encoders; probe `IGraphicsCaptureSession3` dynamically via COM `cast()` so missing Win11 borderless WGC API never fails on Win10 `19045`; `Auto` backend chooses `DXGI` for monitor capture on Win10 `< 22000` (no yellow border) and `WGC` for window capture.
- Unified monotonic clock (`QueryPerformanceCounter` converted via 128-bit integer math to 100-ns `hns: i64`) shared by video pacer and WASAPI audio streams; silence synthesis when WASAPI loopback render endpoint is idle.
- Privacy & safety: microphone endpoint is NOT opened when `audio.mic_enabled == false`; MP4 saves write to `<final_path>.tmp` with explicit `MF_TRANSCODE_CONTAINERTYPE = MFTranscodeContainerType_MPEG4` and rename atomically after `Finalize()`.

## Review Focus

1. **Multi-hour QPC timestamp overflow:** `(ticks * 10_000_000) / freq` overflows `i64` after ~15 minutes at 10 MHz QPC if computed in 64-bit arithmetic; must use `i128` intermediate math and pin with a 24-hour test.
2. **Odd window dimensions & `downscale_only`:** Capturing an odd-sized window (e.g., `1279x719`) breaks NV12/H.264 MFTs if dimensions are not rounded to even integers >= 64 (`width & !1`), or upscales blurrily if `downscale_only = true` is ignored.
3. **Runaway single GOP exceeding `max_ram_mb`:** If an encoder stalls keyframes, evicting only when `gop_count > 1` would allow unbounded RAM growth; buffer must enforce the hard byte ceiling even within a single oversized GOP.
4. **Oversized or truncated Named Pipe IPC frames:** A malformed frame header claiming `u32::MAX` bytes must be rejected immediately (`> 1 MiB` cap) without panicking or OOM-allocating.
5. **WASAPI non-standard mix formats & silent loopback stalls:** Audio devices running at `44100 Hz` / `96000 Hz` or `5.1`/`7.1` channel layouts or silent render endpoints must resample cleanly to `48000 Hz` stereo `i16` and synthesize silence aligned to `SessionClock`.

---

### Task 1: Project Scaffold, Embedded Icon Assets (`build.rs`), Logging (`log.rs`), Clock (`clock.rs`), and Config (`config.rs`)

**Files:**
- Modify: `.gitignore`
- Create: `Cargo.toml`
- Create: `build.rs`
- Create: `src/icon_assets.rs`
- Create: `src/log.rs`
- Create: `src/clock.rs`
- Create: `src/config.rs`
- Create: `src/lib.rs`
- Create: `src/main.rs`

**Interfaces:**
- Produces:
  - `clock::SessionClock::{new(), now_hns(&self) -> i64, ticks_to_hns(delta_ticks: i64, freq: i64) -> i64}`
  - `config::Config` (all sections from Spec §6), `Config::{load_or_default, load_from_path, save_atomic, validate, estimated_buffer_bytes, effective_max_buffer_bytes, resolve_output_dimensions, format_clip_filename, resolve_unique_clip_path, classify_reload}`
  - `config::ReloadImpact::{InPlace, PipelineRestart}`
  - `log::{init_logger, set_log_level, log_file_path}` + `log_error!`, `log_warn!`, `log_info!`, `log_debug!`
  - `icon_assets::{TrayTheme, TrayVisualState, render_tray_bgra(size: u32, theme: TrayTheme, state: TrayVisualState) -> Vec<u8>}`

- [ ] **Step 1: Initialize `Cargo.toml`, `build.rs`, module stubs, and write failing unit tests for `clock`, `config`, and `icon_assets`**
  - Pin tests for: 24-hour QPC `i128` conversion without overflow; `Config` default TOML roundtrip, partial TOML deserialization, validation bounds, RAM cap auto-formula (`1.5x * bitrate * (duration + gop)`, min `64 MiB`), `resolve_output_dimensions` with odd input `1279x719` and `downscale_only`, `strftime` + `{source}` filename sanitization & `_1`/`_2` collision avoidance, `classify_reload` (`InPlace` vs `PipelineRestart`), and `render_tray_bgra` dark vs light ring contrast and state dot colors.
- [ ] **Step 2: Run `cargo test` to verify RED failures**
- [ ] **Step 3: Implement `build.rs`, `icon_assets.rs`, `log.rs`, `clock.rs`, and `config.rs`**
- [ ] **Step 4: Run `cargo test` to verify GREEN**
- [ ] **Step 5: Commit Task 1**

---

### Task 2: GOP-Aligned Multi-Stream RAM Ring Buffer (`buffer.rs`)

**Files:**
- Create: `src/buffer.rs`
- Modify: `src/lib.rs`

**Interfaces:**
- Consumes: `config::Config`
- Produces:
  - `buffer::StreamId::{Video, AudioPrimary, AudioSecondary}`
  - `buffer::EncodedPacket { stream: StreamId, pts_hns: i64, duration_hns: i64, is_keyframe: bool, data: Arc<[u8]> }`
  - `buffer::BufferStats { buffered_seconds: f64, buffered_bytes: usize, max_bytes: usize, gop_count: usize, video_packets: usize, audio_packets: usize }`
  - `buffer::BufferSnapshot { video_packets: Vec<EncodedPacket>, audio_primary_packets: Vec<EncodedPacket>, audio_secondary_packets: Vec<EncodedPacket>, base_pts_hns: i64, duration_hns: i64 }`
  - `buffer::ReplayBuffer::{new(target_duration_hns: i64, max_bytes: usize), update_limits(&mut self, target_duration_hns: i64, max_bytes: usize), push(&mut self, pkt: EncodedPacket), clear(&mut self), stats(&self) -> BufferStats, snapshot(&self) -> Option<BufferSnapshot>}`

- [ ] **Step 1: Write failing unit tests in `src/buffer.rs`**
  - Pin tests for: dropping non-keyframes before first keyframe; GOP-boundary eviction preserving clean start keyframe; synchronized pruning of 1 and 2 audio tracks `< oldest_keyframe_pts`; `update_limits` live shrink/grow; hard byte-cap eviction across GOPs AND single runaway GOP byte ceiling; `snapshot()` `Arc<[u8]>` zero-copy isolation.
- [ ] **Step 2: Run `cargo test buffer` to verify RED**
- [ ] **Step 3: Implement `ReplayBuffer` in `src/buffer.rs`**
- [ ] **Step 4: Run `cargo test` to verify GREEN**
- [ ] **Step 5: Commit Task 2**

---

### Task 3: Hotkeys (`hotkey.rs`), Named Pipe IPC (`ipc.rs`), Autostart (`autostart.rs`), and Win32 System Tray (`tray.rs`)

**Files:**
- Create: `src/hotkey.rs`
- Create: `src/ipc.rs`
- Create: `src/autostart.rs`
- Create: `src/tray.rs`
- Modify: `src/lib.rs`

**Interfaces:**
- Consumes: `config::Config`, `icon_assets::{TrayTheme, TrayVisualState, render_tray_bgra}`, `buffer::BufferStats`
- Produces:
  - `hotkey::{HotkeySpec, parse_hotkey, format_hotkey, HotkeyAction, HotkeyManager}`
  - `ipc::{DaemonState, DaemonStatus, IpcRequest, IpcResponse, encode_frame, decode_frame, send_ipc_request_to, spawn_ipc_server_on, DEFAULT_PIPE_NAME}`
  - `autostart::{is_autostart_enabled, set_autostart_enabled}`
  - `tray::{TrayCommand, TrayWindow, detect_light_taskbar_theme, notify_clip_saved, notify_error}`

- [ ] **Step 1: Write failing tests in `hotkey.rs`, `ipc.rs`, and `autostart.rs`**
  - Pin tests for: hotkey parse/format (`"Alt+F10"`, `"Ctrl+Shift+F9"`, `"Win+Alt+M"`, empty = disabled, invalid rejected); IPC framing (`> 1 MiB` frame cap rejected, roundtrip `IpcRequest`/`IpcResponse`); live Win32 Named Pipe server/client roundtrip on a unique test pipe `\\.\pipe\rcap_test_<pid>`; autostart command quoting formatter.
- [ ] **Step 2: Run `cargo test` to verify RED**
- [ ] **Step 3: Implement `hotkey.rs`, `ipc.rs`, `autostart.rs`, and `tray.rs`**
- [ ] **Step 4: Run `cargo test` to verify GREEN**
- [ ] **Step 5: Commit Task 3**

---

### Task 4: Device Enumeration, D3D11 + `ID3D11VideoProcessor`, DXGI & WGC Video Capture, and CFR Frame Pacer (`capture/`)

**Files:**
- Create: `src/capture/mod.rs`
- Create: `src/capture/d3d.rs`
- Create: `src/capture/video_dxgi.rs`
- Create: `src/capture/video_wgc.rs`
- Create: `src/capture/pacer.rs`
- Modify: `src/lib.rs`

**Interfaces:**
- Consumes: `clock::SessionClock`, `config::{Config, CaptureBackend, SourceKind}`
- Produces:
  - `capture::{MonitorInfo, WindowInfo, AudioDeviceInfo, AudioFlow, enumerate_monitors, enumerate_capture_windows, enumerate_audio_devices, find_target_window}`
  - `capture::d3d::{D3dContext, GpuVideoProcessor, Nv12SampleSlot}`
  - `capture::{VideoCaptureSource, CaptureError, CapturedFrame, open_video_capturer}`
  - `capture::pacer::FramePacer`

- [ ] **Step 1: Write failing tests in `src/capture/`**
  - Pin tests for: `enumerate_monitors` returns >= 1 monitor on live system; `D3dContext::new` + `GpuVideoProcessor::convert_bgra_to_nv12` converts a synthetic solid-color `BGRA8` GPU texture into valid `NV12` planes at scaled even dimensions; `Auto` backend resolution logic selects `DXGI` for monitor on Win10 `19045` and `WGC` for window; `FramePacer` high-res timer cadence.
- [ ] **Step 2: Run `cargo test capture` to verify RED**
- [ ] **Step 3: Implement `capture/mod.rs`, `capture/d3d.rs`, `capture/video_dxgi.rs`, `capture/video_wgc.rs`, and `capture/pacer.rs`**
- [ ] **Step 4: Run `cargo test` to verify GREEN on live GTX 1050 Ti / Windows 10**
- [ ] **Step 5: Commit Task 4**

---

### Task 5: Hardware/Fallback Video Encoder MFT (`encode/video.rs`) and Atomic MP4 Stream-Copy Muxer (`mux.rs`)

**Files:**
- Create: `src/encode/mod.rs`
- Create: `src/encode/video.rs`
- Create: `src/mux.rs`
- Modify: `src/lib.rs`

**Interfaces:**
- Consumes: `capture::d3d::{D3dContext, Nv12SampleSlot}`, `buffer::{BufferSnapshot, EncodedPacket, StreamId}`, `config::VideoConfig`
- Produces:
  - `encode::{MfContext, SendMediaType}`
  - `encode::video::{VideoEncoder, VideoEncoderInfo}` (handles both Async Hardware MFTs with `MF_TRANSFORM_ASYNC_UNLOCK` + `IMFMediaEventGenerator` and Sync MFT fallback)
  - `mux::{MuxInput, mux_snapshot_to_mp4}`

- [ ] **Step 1: Write failing integration/unit tests in `encode/video.rs` and `mux.rs`**
  - Pin tests for: encoding 90 GPU `NV12` frames at 30 FPS (3 seconds, 1s GOP) on GTX 1050 Ti hardware H.264 MFT producing `MF_MT_MPEG_SEQUENCE_HEADER` + >= 2 keyframes + zero-copy packets; muxing those packets via `mux_snapshot_to_mp4` to `.tmp -> .mp4` and probing back via `MFCreateSourceReaderFromURL` confirming valid H.264 stream, matching resolution, and ~3s duration; verifying `.tmp` cleanup on failure.
- [ ] **Step 2: Run `cargo test` to verify RED**
- [ ] **Step 3: Implement `encode/mod.rs`, `encode/video.rs`, and `mux.rs`**
- [ ] **Step 4: Run `cargo test` to verify GREEN on GTX 1050 Ti**
- [ ] **Step 5: Commit Task 5**

---

### Task 6: WASAPI Loopback & Microphone Capture, Resampler/Mixer (`capture/audio.rs`), and AAC Encoder (`encode/audio.rs`)

**Files:**
- Create: `src/capture/audio.rs`
- Create: `src/encode/audio.rs`
- Modify: `src/capture/mod.rs`, `src/encode/mod.rs`, `src/mux.rs`

**Interfaces:**
- Consumes: `clock::SessionClock`, `config::{AudioConfig, AudioTrackMode}`, `encode::SendMediaType`
- Produces:
  - `capture::audio::{PcmFormat, AudioNormalizerResampler, mix_stereo_chunks, spawn_audio_capture}`
  - `encode::audio::AacEncoder` (48 kHz stereo `i16` -> `96/128/160/192` kbps AAC packets + finalized `SendMediaType`)

- [ ] **Step 1: Write failing unit & integration tests in `capture/audio.rs` and `encode/audio.rs`**
  - Pin tests for: `AudioNormalizerResampler` converting `44100 Hz` mono `f32`, `96000 Hz` stereo `i16`, `48000 Hz` 6-channel (5.1) `f32`, and 24-bit PCM into `48000 Hz` stereo `i16` `1024`-frame AAC blocks; gain (`0.0..=2.0`) and clipping; `Merged` vs `Separate` mixing; encoding synthetic 440 Hz sine wave through `AacEncoder` and muxing both 1-track (`Merged`) and 2-track (`Separate`) `.mp4` verified via `MFCreateSourceReaderFromURL`.
- [ ] **Step 2: Run `cargo test` to verify RED**
- [ ] **Step 3: Implement `capture/audio.rs` and `encode/audio.rs`**
- [ ] **Step 4: Run `cargo test` to verify GREEN**
- [ ] **Step 5: Commit Task 6**

---

### Task 7: Pipeline Coordinator & Fault Recovery (`pipeline.rs`), Settings Subprocess UI (`settings_ui.rs`), and CLI Entrypoint (`main.rs`)

**Files:**
- Create: `src/pipeline.rs`
- Create: `src/settings_ui.rs`
- Modify: `src/main.rs`, `src/lib.rs`

**Interfaces:**
- Consumes: all preceding modules
- Produces:
  - `pipeline::{PipelineHandle, PipelineCommand, PipelineEvents}` managing active capture/encode threads, `ReplayBuffer`, non-blocking clip-saver thread, hot-reload diffing, `TargetLost` window auto-reattach (preserving buffer), and exponential backoff recovery (`250ms..5s`).
  - `settings_ui::run_settings_app()` (`eframe` `glow` window `"rcap — Settings"` with live telemetry header + 5 configuration tabs + native Win32 folder picker + interactive hotkey recorder).
  - `main.rs` (`Local\rcap_daemon_v1` & `Local\rcap_settings_v1` single-instance mutexes, `--settings`, `--save`, `--status`, `--quit`).

- [ ] **Step 1: Write failing tests for `pipeline.rs` coordinator state transitions, hot-reload diff dispatch, non-blocking clip save, and CLI argument parsing**
- [ ] **Step 2: Run `cargo test` to verify RED**
- [ ] **Step 3: Implement `pipeline.rs`, `settings_ui.rs`, and `main.rs`**
- [ ] **Step 4: Run `cargo test` to verify GREEN**
- [ ] **Step 5: Commit Task 7**

---

### Task 8: Release Build, Resource Budget Verification, and Whole-Branch Code Review

**Files:**
- Verify: `target/release/rcap.exe`

- [ ] **Step 1: Build release executable (`cargo build --release`) and run full test suite (`cargo test`)**
- [ ] **Step 2: Verify live runtime metrics on Windows 10 + GTX 1050 Ti**
  - Check `rcap.exe` binary size (target ~4–9 MB).
  - Launch `rcap.exe` daemon in background, query `rcap.exe --status`, measure working-set RAM and CPU, trigger `rcap.exe --save` after several seconds of buffering, probe generated `.mp4` via `MFCreateSourceReaderFromURL`, launch `rcap.exe --settings` and verify clean exit & 0 MB GUI overhead in daemon, then shut down cleanly via `rcap.exe --quit`.
- [ ] **Step 3: Run fresh whole-branch subagent code review (`requesting-code-review`), address any Critical/Important findings via TDD, and run `finishing-a-development-branch`**
