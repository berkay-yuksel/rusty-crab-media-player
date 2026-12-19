# Rusty Crab Media Player

## Download

**Windows 10/11 (64-bit):** download `RustyCrab-<version>-Windows-x64-Setup.exe` from the
[latest release](https://github.com/berkay-yuksel/rusty-crab-media-player/releases/latest)
and run it.

## [1.0.1] — 2026-12-18

First release. A lightweight video and music player for Windows, written
in Rust and powered by mpv.

### Playback
- Video: MP4, MKV, AVI, MOV, WebM, WMV, FLV, M4V, TS, M2TS, MPEG
- Video: HEVC / H.265 support, including 10-bit, with hardware decoding
- Audio: MP3, FLAC, WAV, OGG, Opus, M4A, AAC, WMA, APE
- Resume playback: remembers the position of files longer than 5 minutes
- Playback speed: 0.5x – 2x presets plus fine-tuning in 0.05 steps (0.25x – 4x)
- Loop video

### Playlist
- Add files or folders, drag and drop
- Select multiple videos in Explorer and open them as a single playlist
- Natural sorting (1, 2, 10), reverse, shuffle, drag rows to reorder
- Repeat playlist
- Minimize playlist to the system tray

### Subtitles
- Load subtitles from a file
- Search and download subtitles online (OpenSubtitles), with exact matches marked
- Appearance settings: size, text color, background box

### Picture
- Fit options: original size, crop to fill, stretch to fill
- Bar-free viewing for ultrawide (21:9) videos
- Control panel adapts to vertical videos

### Control panel
- Arrow-key controls: seek with left/right, volume with up/down
- Volume slider on hover, mouse-wheel volume control
- Customizable keyboard shortcuts

### Window
- Compact / picture-in-picture mode: small always-on-top window that can be pinned
- "Open with" integration with the crab icon on media files
- Files opened while the player is running are added to the current playlist

### Language
- Turkish and English interface

---

## What's next

- [ ] Improved subtitle settings
- [ ] Improved picture settings
- [ ] UI update
- [ ] Visualizer for audio-only files
- [ ] Ambient mode
- [ ] Theme support
- [ ] macOS support
- [ ] Linux support

---

## Building from source

Requirements:
- Windows 10/11 (64-bit)
- [Rust](https://rustup.rs) (stable, MSVC toolchain)
- [Inno Setup](https://jrsoftware.org/isdl.php) 6 or newer (only for building the installer)

libmpv is included in the `libs` folder; `libmpv-2.zip` is extracted automatically on the first build.

Build the app:

```
cargo build --release
```

The app is created at `target\release\RustyCrab.exe`.

Build the installer:

```
build-installer.bat
```

This builds the app and creates `installer\RustyCrab-<version>-Windows-x64-Setup.exe`.
The version is taken from `Cargo.toml`.

---

Made by [Berkay Yüksel](https://github.com/berkay-yuksel)