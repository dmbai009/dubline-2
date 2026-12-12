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

The native studio uses the original Graphite palette. The participants, monitor, inspector and chat panels share the upper workspace with the timeline beneath them. Drag the panel dividers or the timeline's role-column divider to resize them. The scene title opens the local scene library. Settings include the interface language and a workspace copy to another drive or folder, with the original workspace retained.

**Room** hosts or joins a native session. Send the participant the host invitation and the room code. For LAN or VPN sessions, use the host's LAN or VPN address. Outside those networks the host port must be reachable, for example through TCP port forwarding. Every participant runs Dubline 2. The invitation contains the host public key and the app encrypts room requests, scene snapshots and media using the Noise protocol.

For participants on different networks, a server operator can run `dubline-relay.exe 0.0.0.0:27851` on a reachable machine. Enter that machine's host and port in **Room > Internet relay**, then copy the new invitation and send it with the room code. Host and guest both make outbound connections. The relay forwards the encrypted room traffic and can serve multiple rooms. A relay address is configurable in the client and is not provisioned by this repository.

**Space** toggles playback, **R** records or stops, **J/K/L** seek back, pause and seek forward, and **F** toggles fullscreen. In Edit mode, the arrow keys nudge selected lines, **Shift** increases the step to one second, and **Ctrl+Z** undoes an edit. Drag across empty timeline space to select a playback/export range.

## Port status

The port was compared with the original [Dubline main at 798b875](https://github.com/dmbai009/dubline/commit/798b875) and its [project format specification](https://github.com/dmbai009/dubline/blob/main/docs/project-format.md).

| Area | Current Rust build | Remaining work |
| --- | --- | --- |
| Desktop and editor | Graphite GPU workspace, main interface labels in English, Russian and Ukrainian, scene library, layered role tracks, line drag/trim/reassignment, search, ranges and persistent local trash | Full localization coverage, remaining drag/snap behavior and complete parity with the collaborative trash and undo workflow |
| Rooms | Solo, direct and relayed native connections, claims, chat, scene swaps, moderator rights, concurrent caption edits with per-author undo, encrypted asset transfer and take upload | Provisioned relay and Porthole, peer media sharing, live remote cursors, version/reconnect UX and collaborative save barrier |
| Recording | Device selection, microphone gain, ADR cues, non-destructive takes, pin/restore history and retake comments | Hardware latency and device-loss QA, richer capture review and multi-user conflict recovery |
| Sound | Separate project and monitor mix, offsets and ducking, ordered effects, live presets, RNNoise-compatible DSP and leveling | Match original DSP and denoiser model, expose remaining editor tools and verify against listening fixtures |
| Projects | Streaming ZIP and SHA-256 checking, readers for project versions 1–15, writer for version 15 and workspace copy | Validate broad legacy fixture coverage and compatible-video preparation |
| Files | SRT, ASS, VTT, Voxalike, WAV mix and character stems, native H.264/AAC MP4 range export and whole-scene H.264 stream copy when supported | Custom codec export, advanced hardware controls and broader media coverage |
| Delivery | Cargo release build | Installer, file association, updater and Steam packaging |

Video support depends on installed Windows decoders, with H.264 MP4 as the primary format. The GPU adapter and backend selected by wgpu are reported in the status bar and Settings. UI acceleration is separate from hardware decoding and encoding.

The license is [DubLine Source License 1.0](LICENSE).
