 <div align="center">

<img src="logo.png" width="110" alt="rcap logo" />

# rcap

**Capture the moment. Not the whole session.**

A lightweight, native Windows instant replay recorder built with Rust.

[![Rust](https://img.shields.io/badge/Rust-2024-orange?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/Platform-Windows-0078D6?style=flat-square&logo=windows&logoColor=white)](https://www.microsoft.com/windows)
[![License](https://img.shields.io/badge/License-MIT-green?style=flat-square)](LICENSE)
[![Version](https://img.shields.io/badge/Version-0.1.0-blue?style=flat-square)](https://github.com/a1zt/rcap)

[**Download**](https://github.com/a1zt/rcap/releases) · [**Source Code**](https://github.com/a1zt/rcap) · [**Report a Bug**](https://github.com/a1zt/rcap/issues)

</div>

---

## ✨ Overview

**rcap** is a minimalist instant replay recorder designed to capture moments without recording entire sessions.

It continuously maintains a rolling buffer of recent footage in memory. When something worth saving happens, simply press a hotkey — rcap exports the buffered footage into an MP4 file.

No massive recordings. No unnecessary overhead. Just the moments that matter.

## 🚀 Features

- **Instant Replay** — continuously records footage into a configurable rolling buffer.
- **GPU-Accelerated Encoding** — hardware video encoding with software fallback support.
- **Flexible Capture** — capture an entire monitor or a specific window.
- **Audio Recording** — system audio and microphone support.
- **Separate Audio Tracks** — optionally keep system audio and microphone recordings separate.
- **Custom Hotkeys** — configure shortcuts for saving clips, pausing capture and muting the microphone.
- **System Tray** — control recording without keeping a window open.
- **Configurable Quality** — adjust FPS, resolution, bitrate and video codec.
- **Automatic Recovery** — handles capture interruptions and attempts to restore the pipeline.
- **Lightweight Architecture** — native Windows APIs and a background recording pipeline.

## ⚙️ Default Settings

| Setting | Default |
|---|---|
| Video codec | H.264 |
| Frame rate | 60 FPS |
| Resolution | 1080p |
| Bitrate | 15 Mbps |
| Replay buffer | 60 seconds |
| Audio bitrate | 160 Kbps |
| Save replay | `Alt + F10` |
| Pause / Resume | `Alt + F9` |

All settings can be customized through the settings interface.

## 📦 Installation

### Download a Release

1. Open the [Releases](https://github.com/a1zt/rcap/releases) page.
2. Download the latest available Windows build.
3. Run `rcap.exe`.
4. Open settings and configure your recording preferences.

### Build from Source

**Requirements:**
- Windows 10/11
- Rust toolchain (Edition 2024)
- Visual Studio C++ Build Tools

Clone the repository:

```bash
git clone https://github.com/a1zt/rcap.git
cd rcap
```

Build the release version:

```bash
cargo build --release
```

The executable will be located at:

```text
target/release/rcap.exe
```

## ⌨️ Command Line

rcap supports basic command-line controls:

| Argument | Description |
|---|---|
| `--settings`, `-s` | Open the settings window |
| `--save` | Save the current replay buffer |
| `--status` | Get the current recorder status |
| `--status output.toml` | Export status to a TOML file |
| `--quit` | Shut down the background process |

Running `rcap.exe` without arguments starts the recorder.

## 🛠️ Configuration

Configuration is stored in:

```text
%APPDATA%\rcap\config.toml
```

The configuration file uses TOML and supports:

- Capture source and backend
- Video codec, resolution and FPS
- Buffer duration and memory limit
- Audio devices and volume
- Hotkey bindings
- Output directory and filename pattern
- Notifications and autostart

## 🧱 Built With

| Technology | Purpose |
|---|---|
| [Rust](https://www.rust-lang.org/) | Core application |
| [Windows API](https://learn.microsoft.com/windows/win32/) | Native Windows integration |
| [Media Foundation](https://learn.microsoft.com/windows/win32/medfound/microsoft-media-foundation-sdk) | Media encoding |
| [Direct3D 11](https://learn.microsoft.com/windows/win32/direct3d11/atoc-dx-graphics) | GPU processing |
| [egui / eframe](https://github.com/emilk/egui) | Settings interface |

## 📋 Project Status

rcap is currently under active development.

Features, interfaces and internal implementations may change between releases.

## 📄 License

This project is licensed under the [MIT License](LICENSE).

---

<div align="center">

**Made with Rust by [a1zt](https://github.com/a1zt)**

<sub>Simple. Native. Instant.</sub>

</div>
