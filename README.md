# Dubline 2

Dubline 2 is a native Windows dubbing studio for recording scenes alone or with other Dubline clients. Its desktop UI uses egui and eframe with wgpu. Rust controls Windows Media Foundation for video playback and MP4 export and uses CPAL for audio devices. The application ships no Electron, WebView, browser client, JavaScript server, or FFmpeg executable.

## Build and run

Use a Windows x64 Rust toolchain with the MSVC C++ Build Tools and Windows SDK. Windows N editions may need Microsoft's Media Feature Pack.

```powershell
cargo test --locked
cargo build --locked --release
.\target\release\dubline.exe
```

Open a scene from **Files**, drag a supported file onto the window, or pass a file path on the command line. **Files > Save project** writes a portable `.dubline` archive. The active local scene and personal settings are stored in `%LOCALAPPDATA%\Dubline 2`.

**Room** hosts or joins a native session. Send the participant the host invitation and the room code. For LAN or VPN sessions, use the host's LAN or VPN address. Outside those networks the host port must be reachable, for example through TCP port forwarding. Every participant runs Dubline 2. The invitation contains the host public key and the app encrypts room requests, scene snapshots and media using the Noise protocol.

**Space** toggles playback, **R** records or stops, **J/K/L** seek back, pause and seek forward, and **F** toggles fullscreen. In Edit mode, the arrow keys nudge selected lines, **Shift** increases the step to one second, and **Ctrl+Z** undoes an edit. Drag across empty timeline space to select a playback/export range.

## Port status

The port was compared with the original [Dubline main at 798b875](https://github.com/dmbai009/dubline/commit/798b875) and its [project format specification](https://github.com/dmbai009/dubline/blob/main/docs/project-format.md).

| Area | Current Rust build | Remaining work |
| --- | --- | --- |
| Desktop and editor | Native GPU UI, scene monitor, role tracks, line selection and editing, search, local range, undo/redo | UI localization and advanced timeline gestures, scene library and richer persistence |
| Rooms | Solo, host/join, claims, chat, encrypted media transfer and take upload | Managed internet relay/Porthole, moderators, cursors, peer sharing, version/reconnect UX and collaborative save barrier |
| Recording | Device selection, microphone gain, ADR cues, non-destructive takes, pin/restore history and retake comments | Hardware latency and device-loss QA, richer capture review and multi-user conflict recovery |
| Sound | Separate project and monitor mix, offsets and ducking, ordered effects, live presets, RNNoise-compatible DSP and leveling | Match original DSP and denoiser model, expose remaining editor tools and verify against listening fixtures |
| Projects | Streaming ZIP and SHA-256 checking, readers for project versions 1–15, writer for version 15 | Validate broad legacy fixture coverage, compatible-video preparation and workspace migration |
| Files | SRT, ASS, VTT, Voxalike, WAV mix and character stems, native H.264/AAC MP4 with range selection | Original-quality stream copy, custom codec export, advanced hardware controls and broad media matrix |
| Delivery | Cargo release build | Installer, file association, updater and Steam packaging |

Video support depends on installed Windows decoders, with H.264 MP4 as the primary format. The GPU adapter and backend selected by wgpu are reported in the status bar and Settings. UI acceleration is separate from hardware decoding and encoding.

The license is [DubLine Source License 1.0](LICENSE).
