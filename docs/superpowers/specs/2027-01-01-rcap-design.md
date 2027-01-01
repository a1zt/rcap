# `rcap` — Design Specification

**Date:** 2027-01-01
**Target Platform:** Windows 10 (1903+, verified on Build 19045 / 22H2) & Windows 11 (`x86_64-pc-windows-msvc`)
**Binary / Crate Name:** `rcap` (`rcap.exe`)

---

## 1. Intent and Why

`rcap` is a minimalist, native Windows instant-replay recorder written in Rust. It runs quietly in the system tray, continuously keeping the last `N` seconds of **already hardware-compressed** video and audio packets in a GOP-aligned RAM ring buffer. Pressing a global hotkey immediately muxes that RAM buffer into a standard `.mp4` file on disk.

Why `rcap` exists:
- Existing tools (OBS Replay Buffer, GeForce Experience / NVIDIA App, Medal, Xbox Game Bar) either bundle heavy runtimes/overlays/accounts, hook game processes with injected DLLs that trigger or conflict with anti-cheats, or consume hundreds of megabytes of idle RAM for resident Chromium/Qt GUIs.
- `rcap` ships as **one standalone `.exe`** with zero external DLLs, zero FFmpeg, zero game DLL injection, and **0 MB of resident GUI overhead** while running in the background (the `egui` settings UI runs in a short-lived `rcap.exe --settings` subprocess that exits completely on window close).
- **Everything is user-configurable** via `%APPDATA%\rcap\config.toml` and the `--settings` GUI, with live hot-reload in the background daemon.

---

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- **Flexible video capture:** Capture any monitor or any specific window/game, with user-selectable capture backend (`Auto`, `DXGI`, `WGC`) and toggleable cursor capture.
- **Flexible audio capture:** System audio (WASAPI Loopback) and microphone (WASAPI Capture), each independently toggleable with device selection, gain (`0%–200%`), and track mode (`Merged` 1-track stereo or `Separate` 2-track stereo).
- **Full configurability with hot-reload:** Every parameter (source, backend, duration, FPS, resolution/scaling, codec, rate control, video/audio bitrates, GOP length, memory cap, audio devices/volumes/tracks, hotkeys, output directory, filename template, notifications, autostart, logging) is configurable in `config.toml` and in the `egui` settings UI, taking effect immediately without manually restarting the daemon.
- **Minimal resource footprint:**
  - Zero-copy GPU path: capture `ID3D11Texture2D` (`BGRA8`) → GPU `ID3D11VideoProcessor` (`NV12` + scaling) → Media Foundation Hardware Encoder MFT (`H.264` / `HEVC`).
  - 0 B/s disk I/O during continuous buffering; disk writes occur only when saving a clip.
  - Non-blocking clip save: hotkey snapshot clones packet handles (`Arc<[u8]>`) in < 1 ms so ongoing capture/encoding drops zero frames while muxing `.mp4` to disk.
- **Resilience:** Graceful recovery from `DXGI_ERROR_DEVICE_REMOVED` / `ACCESS_LOST` (Alt-Tab, resolution change, sleep/wake, GPU driver reset), audio device unplug, and target window closure (preserving the existing RAM buffer when a game closes or crashes so the user can still save the replay).

### Non-Goals (v1)
- Cross-platform support (Linux / macOS).
- Direct vendor C SDK integrations (raw NVENC / AMF / OneVPL SDKs) — Media Foundation hardware MFTs unify NVIDIA, AMD, and Intel GPUs in v1.
- Per-process WASAPI audio loopback isolation (v1 captures the selected render endpoint via standard WASAPI loopback).

### Anti-Goals
- **No DLL injection or graphics API hooking** (`Present` hooks) into target games/processes.
- **No resident GUI framework, WebView, or OpenGL/GPU UI context** inside the background tray daemon process.
- **No cloud accounts, telemetry, in-game overlays, or built-in video editor.**

---

## 3. Constraints and Resource Budgets

- **OS & Hardware Baseline:**
  - Windows 10 `10.0.19045` (22H2) and Windows 11 (`x86_64-pc-windows-msvc`).
  - Must work cleanly on Pascal-generation GPUs (verified baseline: **NVIDIA GeForce GTX 1050 Ti**) as well as newer NVIDIA, AMD, and Intel GPUs:
    - Pascal NVENC supports H.264 and HEVC hardware MFTs, **without** HEVC B-frames → B-frames are disabled (`BPictureCount = 0`) across video encoders.
    - Windows 10 Build `19045` supports `IGraphicsCaptureSession2::IsCursorCaptureEnabled`, **not** `IGraphicsCaptureSession3::IsBorderRequired` (added in Win11 / build 20348+). Consequently, WGC draws a yellow border on Windows 10, whereas `DXGI Desktop Duplication` captures full monitors on Windows 10 with **no yellow border**.
- **Target Resource Budgets:**
  - **Daemon RAM (excluding packet buffer):** ~20–40 MB.
  - **Packet buffer RAM:** `~(video_bitrate_mbps + audio_bitrate_mbps) / 8 * duration_s` nominal (e.g., 15 Mbps × 60 s ≈ 112.5 MB), strictly bounded by a configurable/derived hard byte ceiling.
  - **CPU during idle/buffering:** < 1–2% (event-driven + hardware MFT).
  - **Disk I/O during buffering:** 0 B/s.
  - **Release binary size (`rcap.exe`):** ~4–9 MB single executable (`lto = true`, `opt-level = "s"`, `strip = true`, `codegen-units = 1`, `panic = "abort"`, using `eframe` with `glow` OpenGL backend rather than `wgpu`).

---

## 4. Approaches Considered

### 4.1 Core Media Pipeline
1. **Native Windows APIs via `windows` crate (Chosen):**
   D3D11 + WGC & DXGI Desktop Duplication + `ID3D11VideoProcessor` + Media Foundation HW MFTs + WASAPI + `IMFSinkWriter`. Produces a single compact `.exe` with zero external DLLs and true GPU zero-copy texture passing via `IMFDXGIDeviceManager`. Trade-off: requires careful `unsafe` COM lifecycle and async MFT event handling.
2. **Bundled FFmpeg / `ffmpeg-next` (Rejected):**
   Adds 50–100+ MB of binaries/DLLs, codec licensing constraints, and extra surface copies unless heavily customized.
3. **Direct Vendor SDKs — NVENC + AMF + Intel VPL (Deferred):**
   Requires maintaining three separate encoding backends from day one. Deferred unless Media Foundation MFTs prove insufficient for a future feature.

### 4.2 Settings UI (`rcap.exe --settings`)
1. **`eframe` / `egui` (`glow` backend) in an isolated subprocess (Chosen):**
   Fast, clean immediate-mode UI suitable for full configurability (dropdowns, sliders, hotkey recorder, live RAM meter, status telemetry). Using `glow` relies on Windows' built-in `opengl32.dll` and avoids the ~8–12 MB binary bloat of `wgpu`/`naga`. Running inside `rcap.exe --settings` guarantees the OS reclaims **100%** of GUI/font/GL memory the instant the settings window closes.
2. **Raw Win32 Common Controls (Rejected):**
   Smaller binary (~2 MB), but high boilerplate cost for DPI-aware tabs, sliders, key-capture widgets, and dynamic forms across all settings.

---

## 5. System Architecture and Component Design

### 5.1 Process Modes, Single-Instance Locks, and IPC
- `rcap.exe` (default, `#![windows_subsystem = "windows"]`):
  - Acquires named Win32 mutex `Local\rcap_daemon_v1`.
  - If already held by another process, sends an `OpenSettings` request (or spawns `rcap.exe --settings`) and exits `0`.
- `rcap.exe --settings`:
  - Acquires named Win32 mutex `Local\rcap_settings_v1`.
  - If already held, locates the existing `"rcap — Settings"` window via `FindWindowW` and brings it to foreground (`SetForegroundWindow`), then exits `0`.
  - Otherwise runs the `eframe` native window, reads/writes `%APPDATA%\rcap\config.toml`, and talks to the daemon over a Win32 Named Pipe.
- **IPC Protocol (`\\.\pipe\rcap_ipc_v1`):**
  - Framing: 4-byte little-endian payload length (`u32`, capped at 1 MiB) followed by UTF-8 TOML-serialized `IpcRequest` / `IpcResponse` (reusing `serde` + `toml` with zero extra serialization dependencies).
  - Operations:
    - `GetStatus` → returns daemon state (`Buffering`, `Paused`, `TargetLost`, `Reinitializing`, `Error`), active video/audio summary (resolved backend, resolution, FPS, MFT encoder name), live buffer metrics (`buffered_seconds`, `buffered_bytes`, `max_bytes`, `gop_count`), mic mute state, and last saved file path/timestamp.
    - `ReloadConfig` → instructs daemon to reload `config.toml` and diff-apply changes.
    - `SaveClip` → triggers immediate replay save (same action as save hotkey / tray menu).
    - `SetPaused { paused: bool }` → pauses or resumes capture.
    - `SetMicMuted { muted: bool }` → toggles runtime microphone mute.
    - `Shutdown` → cleanly stops pipeline, removes tray icon, and exits daemon.

### 5.2 Unified Monotonic Clock (`clock.rs`)
- Wraps `QueryPerformanceCounter` and `QueryPerformanceFrequency`.
- Anchors `qpc_origin` when a capture pipeline session starts.
- Converts any QPC tick `q` to Media Foundation 100-ns units (`hns: i64`, where `1_000_000_000 ns / 100 = 10_000_000 hns = 1 s`) using 128-bit integer arithmetic:
  `((q - qpc_origin) as i128 * 10_000_000 / freq as i128) as i64`.
- Shared across video frame pacer and all WASAPI audio capture threads so audio and video never drift over multi-hour runs.

### 5.3 Video Capture, Frame Pacing, and GPU Color/Scale Conversion
- **D3D11 Device Setup:**
  - Created on the `IDXGIAdapter1` owning the target monitor (or primary hardware adapter for window capture) with `D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT`.
  - Enables `ID3D10Multithread::SetMultithreadProtected(true)`.
  - Registers device with `IMFDXGIDeviceManager` (`MFCreateDXGIDeviceManager` + `ResetDevice`).
- **Capture Backends (`capture/video.rs`):**
  1. **DXGI Desktop Duplication (`IDXGIOutputDuplication`):**
     - Supports full-monitor capture with zero yellow border on both Windows 10 and Windows 11.
     - Optional cursor rendering onto the captured frame (`DXGI_OUTDUPL_POINTER_POSITION` / `GetFramePointerShape`) when `capture_cursor = true`.
  2. **Windows Graphics Capture (`WGC`):**
     - Supports both `HMONITOR` and specific `HWND` (`IGraphicsCaptureItemInterop`).
     - Probes `IGraphicsCaptureSession2` to set `IsCursorCaptureEnabled(config.capture.cursor)`.
     - Probes `IGraphicsCaptureSession3` via COM `cast()` to call `SetIsBorderRequired(false)` when supported (Windows 11+), silently skipping on Windows 10 `19045`.
  3. **`Auto` Backend Selection:**
     - Target = `Window` → uses `WGC`.
     - Target = `Monitor` → uses `DXGI` on Windows 10 (build `< 22000`, avoiding permanent yellow border) and `WGC` (with border disabled) or `DXGI` fallback on Windows 11; automatically falls back to the alternate backend if initialization fails.
- **CFR Frame Pacer:**
  - Driven by a high-resolution waitable timer (`CreateWaitableTimerExW` with `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) at `10_000_000 / fps` hns intervals.
  - Waits until the first valid frame texture arrives; thereafter, each tick snapshots the latest captured `BGRA8` GPU texture (repeating the last texture when the desktop is static, and dropping excess intermediate frames on 144/240 Hz monitors). This guarantees constant-frame-rate timing and exact GOP keyframe spacing even on a static desktop.
- **GPU Preprocessing (`ID3D11VideoProcessor`):**
  - Converts `DXGI_FORMAT_B8G8R8A8_UNORM` (`BGRA8`) → `DXGI_FORMAT_NV12` (`NV12`) and scales to the session output dimensions entirely on the GPU.
  - Output dimensions are always rounded to even integers (`width & !1`, `height & !1`). If a captured window is resized mid-session, `ID3D11VideoProcessor` scales/letterboxes into the active encoder canvas without crashing the MFT (or triggers a clean session reset if configured to follow native window size).
  - Uses a ring pool of `NV12` `ID3D11Texture2D` surfaces (e.g., 6–8 textures) wrapped in `IMFSample` (`MFCreateDXGISurfaceBuffer`) so in-flight async encoder inputs are never overwritten.

### 5.4 Hardware Video Encoding (`encode/video.rs`)
- Discovers hardware encoder MFTs via `MFTEnumEx` (`MFT_CATEGORY_VIDEO_ENCODER`, `MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCHRONOUS | MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER`) filtered to the active adapter LUID (`MFT_ENUM_HARDWARE_URL_Attribute` / `MF_TRANSFORM_ADAPTER_LUID`) for `MFVideoFormat_H264` or `MFVideoFormat_HEVC`.
- Optional software fallback (`MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER`) controlled by `video.allow_software_fallback` (default `true`, surfaced in UI status).
- Handles **both Asynchronous MFTs** (unlocking `MF_TRANSFORM_ASYNC_UNLOCK = 1` and driving `IMFMediaEventGenerator` `METransformNeedInput` / `METransformHaveOutput` events, as required by NVIDIA NVENC / AMD AMF / Intel QSV HW MFTs) **and Synchronous MFTs** (fallback).
- Binds `MFT_MESSAGE_SET_D3D_MANAGER` with the shared `IMFDXGIDeviceManager` for zero-copy GPU encoding.
- `ICodecAPI` & media-type settings:
  - `AVEncCommonRateControlMode`: `CBR` (default) or `UnconstrainedVBR`.
  - `AVEncCommonMeanBitRate`: `video.bitrate_mbps * 1_000_000` (and `AVEncCommonMaxBitRate` for VBR).
  - `AVEncCommonLowLatency = true`.
  - `AVEncMPVDefaultBPictureCount = 0` (ensures `PTS == DTS`, Pascal HEVC compatibility, zero reorder latency, and clean GOP cuts).
  - `AVEncMPVGOPSize = video.fps * video.gop_seconds` (plus `MF_MT_MAX_KEYFRAME_SPACING`).
  - Input type: `MFVideoFormat_NV12`, progressive, target `fps` and even `(width, height)`.
- Caches finalized output `IMFMediaType` (which holds `MF_MT_MPEG_SEQUENCE_HEADER` SPS/PPS or VPS/SPS/PPS) after `METransformOutputTypeChanged` / `GetOutputCurrentType`.
- Marks packets where `MFSampleExtension_CleanPoint != 0` as `is_keyframe = true`, and supports forcing an on-demand IDR via `AVEncVideoForceKeyFrame`.

### 5.5 Audio Capture, Resampling, Mixing, and AAC Encoding
- **WASAPI Capture (`capture/audio.rs`):**
  - **System Audio:** `IMMDeviceEnumerator` (`eRender`, default or specific endpoint ID) opened in shared mode with `AUDCLNT_STREAMFLAGS_LOOPBACK`.
  - **Microphone:** `IMMDeviceEnumerator` (`eCapture`, default or specific endpoint ID) opened in shared mode. When `audio.mic_enabled == false`, the microphone endpoint is **not opened** at all (so Windows does not show the active-microphone privacy indicator unless enabled).
  - Driven by a 10 ms high-resolution waitable timer loop per stream (or event callback for mic + 10 ms deadline): drains all available WASAPI packets, and whenever a render loopback endpoint produces no frames during silence, synthesizes zero PCM frames aligned to `SessionClock` so the audio timeline never stalls or drifts.
- **Canonical Format Normalization & Mixing:**
  - Converts device mix format (`f32` / `i16` / `i24` / `i32`, mono / stereo / 5.1 / 7.1, arbitrary sample rate 44.1 / 48 / 96 / 192 kHz) into **48,000 Hz, 2-channel stereo `f32`**, applies configured gain (`0.0..=2.0`, or `0.0` when runtime mic-muted), and clamps/soft-clips to `[-1.0, 1.0]` before converting to `i16` PCM frames (`1024` frames = 1 AAC frame = `21.333 ms`).
  - **Track Modes:**
    - `Merged` (default): sums normalized system + mic stereo buffers (if both enabled; single source passthrough if one enabled) into 1 AAC encoder stream.
    - `Separate`: feeds 2 independent AAC encoder streams (Track 1 = System Audio, Track 2 = Microphone) when both are enabled; if only one source is enabled, writes 1 track for that source; if both are disabled, writes video-only `.mp4`.
- **AAC Encoding (`encode/audio.rs`):**
  - Uses Windows Media Foundation AAC Encoder MFT (`MFAudioFormat_AAC`, 48,000 Hz, 2 channels, 16-bit PCM input, configurable `96 / 128 / 160 / 192` kbps output).
  - Caches finalized output `IMFMediaType` (including `MF_MT_USER_DATA` / `AudioSpecificConfig`) for stream-copy muxing.

### 5.6 GOP-Aligned Ring Buffer (`buffer.rs`)
- Packet representation:
  - `StreamId`: `Video`, `AudioPrimary`, `AudioSecondary`.
  - `EncodedPacket { stream: StreamId, pts_hns: i64, duration_hns: i64, is_keyframe: bool, data: Arc<[u8]> }`.
- Data structure:
  - Video packets grouped or indexed by GOP boundaries (each GOP starts at `is_keyframe == true`); audio packets stored in per-stream `VecDeque<EncodedPacket>`.
  - Tracks running `total_bytes: usize` across all stored packets in `O(1)`.
- **Eviction Rules (on every push):**
  1. **Duration rule:** While there are at least 2 keyframes and `(latest_video_pts - second_oldest_keyframe_pts) >= target_duration_hns`, evict the oldest GOP (everything before `second_oldest_keyframe_pts`) and evict all audio packets with `pts_hns < new_oldest_keyframe_pts`.
  2. **Hard byte-cap rule:** While `total_bytes > max_buffer_bytes` and more than 1 GOP exists, evict the oldest GOP + corresponding audio packets. If a single runaway GOP still exceeds `max_buffer_bytes`, drop oldest non-keyframe tail or reset at next keyframe so RAM usage can never grow unbounded.
- **Zero-Stall Snapshot (`snapshot()`):**
  - Cloning a snapshot copies only the active `IMFMediaType` descriptors and `Vec<EncodedPacket>` (`Arc<[u8]>` refcount increments) starting at the earliest keyframe covering up to `target_duration_hns`.
  - Critical section takes microseconds; disk muxing runs on a dedicated saver worker thread.

### 5.7 Atomic MP4 Stream-Copy Muxer (`mux.rs`)
- Triggered on a background worker (bounded queue / debounce guard so mashing `Alt+F10` doesn't saturate disk concurrently).
- Creates destination directory if missing, resolves filename template (collision-safe: appends `_1`, `_2` if target `.mp4` already exists), and opens `<final_path>.tmp`.
- Initializes `IMFSinkWriter` via `MFCreateSinkWriterFromURL` with `IMFAttributes` explicitly setting `MF_TRANSCODE_CONTAINERTYPE = MFTranscodeContainerType_MPEG4` (required because the temporary filename ends in `.tmp`, not `.mp4`).
- Calls `AddStream(&compressed_output_media_type)` for Video and each active Audio stream **without** re-encoding (stream-copy passthrough).
- Calls `BeginWriting()`, rebases all packet timestamps by subtracting `base_pts = first_video_keyframe.pts_hns` (`new_pts = packet.pts_hns - base_pts`, skipping any packet with `new_pts < 0`), reconstructs `IMFSample` buffers (preserving `MFSampleExtension_CleanPoint` on keyframes), writes samples interleaved in non-decreasing `new_pts` order, and calls `Finalize()`.
- Atomically renames `<final_path>.tmp` → `<final_path>` (`std::fs::rename`). On any mux error, deletes `<final_path>.tmp` and emits an error notification/log.

### 5.8 Win32 System Tray, Hotkeys, and Theme-Adaptive Icon
- Hidden message-only / top-level Win32 window (`WndProc`) drives both `Shell_NotifyIconW` and `RegisterHotKey` on the main thread with **0% CPU** (`GetMessageW` blocks completely when idle).
- **Theme-adaptive tray icon:**
  - Embeds [logo.png](file:///C:/Users/aizt/Documents/Github/rcap/rcap/logo.png) and generates crisp 16×16 / 24×24 / 32×32 `HICON` variants Adapted to `SystemUsesLightTheme` (re-evaluated on `WM_SETTINGCHANGE`):
    - Dark taskbar: white `rc` ring; Light taskbar: dark slate `#1E1E1E` `rc` ring.
    - Center dot state indicator: bright orange-red (`#F04E1F`) = buffering active; gray = paused / target window waiting; amber/red badge = error.
- **Tray Context Menu:**
  - `Save Replay (<hotkey>)`
  - `Pause Buffering` / `Resume Buffering`
  - `Mute Microphone` / `Unmute Microphone` (shown/enabled when mic is active)
  - `Open Output Folder`
  - `Settings...` (also triggered on tray icon double-click)
  - `Exit`

---

## 6. Complete Configuration Schema (`%APPDATA%\rcap\config.toml`)

Every setting below is editable in `config.toml` and in the `rcap.exe --settings` (`egui`) window:

```toml
[capture]
# "monitor" or "window"
source_kind = "monitor"
# Monitor device name (e.g. "\\\\.\\DISPLAY1") or empty for primary monitor
monitor_id = ""
# Window match rules when source_kind = "window"
window_exe = ""
window_title = ""
# "auto" | "dxgi" | "wgc"
backend = "auto"
cursor = true
# Automatically re-attach when target window reopens
auto_reattach_window = true

[video]
# "h264" | "hevc"
codec = "h264"
fps = 60
# "native" | "2160p" | "1440p" | "1080p" | "720p" | "custom"
resolution_preset = "1080p"
custom_width = 1920
custom_height = 1080
# Only downscale (never upscale smaller windows/monitors above native)
downscale_only = true
# "cbr" | "vbr"
rate_control = "cbr"
bitrate_mbps = 15
gop_seconds = 1
allow_software_fallback = true

[buffer]
duration_seconds = 60
# 0 = auto-calculate (1.5x nominal bitrate * (duration + gop_seconds), min 64 MB)
max_ram_mb = 0

[audio]
system_enabled = true
# "" = default render device, or WASAPI endpoint ID string
system_device_id = ""
system_volume = 1.0

mic_enabled = false
# "" = default capture device, or WASAPI endpoint ID string
mic_device_id = ""
mic_volume = 1.0

# "merged" (1 stereo track) | "separate" (2 stereo tracks: system + mic)
track_mode = "merged"
# Per-track AAC bitrate in kbps: 96 | 128 | 160 | 192
bitrate_kbps = 160

[hotkeys]
save = "Alt+F10"
pause_toggle = "Alt+F9"
mic_mute_toggle = ""

[output]
directory = "" # empty resolves to "%USERPROFILE%\\Videos\\rcap"
# Supports strftime (%Y, %m, %d, %H, %M, %S) and {source}
filename_pattern = "rcap_%Y-%m-%d_%H-%M-%S"
# "sound" | "toast" | "both" | "none"
notification = "sound"

[system]
autostart = false
# "off" | "error" | "warn" | "info" | "debug"
log_level = "error"
```

### Hot-Reload Semantics on `ReloadConfig`
- **In-place (no pipeline restart, buffer preserved):** `hotkeys.*`, `output.*`, `system.*`, `audio.system_volume`, `audio.mic_volume`, `buffer.duration_seconds` (adjusts eviction horizon immediately!), `buffer.max_ram_mb`.
- **Pipeline restart (rebuilds capture/encoder cleanly):** `capture.*`, `video.*`, and structural `audio.*` fields (`system_enabled`, `system_device_id`, `mic_enabled`, `mic_device_id`, `track_mode`, `bitrate_kbps`).

---

## 7. Settings Subprocess UI (`rcap.exe --settings`)

Built with `eframe` (`glow` backend), single compact window (~560×640 logical px, native Windows dark/light theme follow):
- **Live Header Bar:** Daemon status pill (`Buffering` / `Paused` / `Waiting for window` / `Error`), active encoder & resolution summary, live buffer gauge (`48.0 / 60.0 s — 91 / 114 MB`), and **`Save Replay Now`** + **`Pause/Resume`** buttons.
- **5 Sections / Tabs:**
  1. **Source:** Monitor vs Window radio, monitor dropdown (with resolution & refresh rate), running windows dropdown + `[Refresh]` (displays `exe_name — Window Title`), capture backend (`Auto`, `DXGI`, `WGC`), capture cursor checkbox, auto-reattach checkbox.
  2. **Video & Buffer:** Duration presets (`15s, 30s, 60s, 120s, 300s`) + custom seconds input; FPS (`30`, `60`, custom); Resolution (`Native`, `1440p`, `1080p`, `720p`, `Custom`) + `Downscale only`; Codec (`H.264`, `HEVC`); Rate control (`CBR`, `VBR`); Bitrate slider/input (`1–100 Mbps`); GOP (`1 s`, `2 s`); RAM Cap (`Auto` or manual MB) + **live calculated RAM estimate**.
  3. **Audio:** System audio toggle, device selector, volume slider (`0–200%`); Microphone toggle, device selector, volume slider (`0–200%`); Track mode (`1 Merged Track (Discord/Web)` vs `2 Separate Tracks (Editing)`); AAC bitrate (`96 / 128 / 160 / 192 kbps`).
  4. **Hotkeys & Output:** Interactive key-bind recorder buttons (with `[Clear]` button) for `Save`, `Pause/Resume`, and `Mic Mute`; Output directory path + `[Browse...]` + `[Open Folder]`; Filename pattern input with live preview (`rcap_2027-01-01_22-10-00.mp4`); Save notification selector (`Sound`, `Windows Toast`, `Both`, `None`).
  5. **System:** Launch `rcap` at Windows startup checkbox (syncs `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\rcap`); Log level selector + `[Open Log File]`.
- **Save / Apply Behavior:** Atomic write to `%APPDATA%\rcap\config.toml.tmp` → rename to `config.toml`, then sends `IpcRequest::ReloadConfig` to the daemon and displays confirmation or validation error inline.

---

## 8. Proposed Module Layout

```text
Cargo.toml
build.rs               # Embeds Windows application icon (.ico generated from logo.png) + DPI/ComCtl manifest
src/
  main.rs              # CLI dispatch (daemon vs --settings), single-instance mutexes, COM/MF init
  config.rs            # Config structs, validation, defaults, RAM estimator, atomic load/save
  clock.rs             # QPC monotonic clock (100-ns hns conversion)
  ipc.rs               # Named Pipe server (daemon) and client (--settings), TOML-framed messages
  hotkey.rs            # String <-> Win32 MOD_*/VK_* parser, RegisterHotKey manager
  tray.rs              # Win32 hidden window, Shell_NotifyIconW, adaptive icon renderer, context menu, notifications
  autostart.rs         # HKCU\...\Run registry read/write
  buffer.rs            # GOP-aligned multi-stream RAM ring buffer + O(1) byte cap + fast snapshot
  mux.rs               # IMFSinkWriter MP4 stream-copy muxer (.tmp -> atomic rename)
  pipeline.rs          # Session coordinator: hot-reload diffing, health monitor, error backoff & recovery
  capture/
    mod.rs             # Monitor, visible Window, and WASAPI device enumeration
    d3d.rs             # ID3D11Device, IMFDXGIDeviceManager, ID3D11VideoProcessor (BGRA->NV12 + scale/letterbox)
    video_dxgi.rs      # IDXGIOutputDuplication capture + optional pointer compositing
    video_wgc.rs       # Windows.Graphics.Capture (monitor & window, dynamic Win10/Win11 API probing)
    pacer.rs           # High-resolution CFR frame pacer
    audio.rs           # WASAPI loopback & mic capture, silence generator, resampler (to 48 kHz stereo), mixer
  encode/
    mod.rs             # Shared MF helpers (IMFSample / IMFMediaBuffer wrappers)
    video.rs           # Async & Sync Media Foundation H.264/HEVC MFT driver
    audio.rs           # Media Foundation AAC MFT driver (1 or 2 instances)
  settings_ui.rs       # eframe/egui (glow) settings application
```

---

## 9. What Is Left to the Builder

- Exact crate versions and minimal `windows` feature flags in `Cargo.toml`.
- Exact pixel layout, spacing, and color accents inside the `egui` settings panels.
- Internal channel capacities and backoff timing constants (e.g., `250 ms → 500 ms → 1 s → 2 s → 5 s` on `DXGI_ERROR_DEVICE_REMOVED`).
- Choice of pure-Rust native folder-picker Win32 `IFileOpenDialog` (`FOS_PICKFOLDERS` via `windows` crate — zero extra crate needed!) vs an external dialog crate.
