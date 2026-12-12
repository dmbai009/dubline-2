# Dubline 2

Dubline 2 is a native Windows dubbing studio for recording scenes alone or with other Dubline clients. Its desktop UI uses egui and eframe with wgpu. Rust controls Windows Media Foundation for video playback and MP4 export and uses CPAL for audio devices. The application ships no Electron, WebView, browser client, JavaScript server, or FFmpeg executable.

## Build and run

Use a Windows x64 Rust toolchain with the MSVC C++ Build Tools and Windows SDK. Windows N editions may need Microsoft's Media Feature Pack.

```powershell
cargo test --locked
cargo build --locked --release
.\target\release\dubline.exe
```

Dubline 2 starts with a launcher: continue the last scene, start a new Single Player project, open a project as a single player or as a room host, change the storage folder, create a room with a chosen connection method (local network, internet relay, Radmin VPN or Hamachi detected automatically, Porthole, custom tunnel) or join a room as a guest. Open a scene from **Files**, drag a supported file onto the window, or pass a file path on the command line to skip the launcher. **Files > Save project** writes a portable `.dubline` archive. The active local scene and personal settings are stored in `%LOCALAPPDATA%\Dubline 2`.

The native studio follows the original stylesheet and themes, with Midnight as the default. Interface text comes from the original English, Russian and Ukrainian catalogs. The participants, video, inspector and chat panels share the upper workspace with the timeline beneath them. Drag a panel divider to resize it and double-click it to restore the default size. Single Player hides the participants panel, host controls and chat, as in the original. The scene title opens the scene library, which shows each scene's kind, recording progress and last change and can open, rename or delete scenes. Media and recordings that no scene references are removed automatically. Settings include the interface language and a workspace copy to another drive or folder, with the original workspace retained.

**Room** hosts or joins a native session. Send the participant the host invitation and the room code. For LAN or VPN sessions, use the host's LAN or VPN address. Outside those networks the host port must be reachable, for example through TCP port forwarding. Every participant runs Dubline 2. The invitation contains the host public key and the app encrypts room requests, scene snapshots and media using the Noise protocol.

For participants on different networks, a server operator can run `dubline-relay.exe 0.0.0.0:27851` on a reachable machine. Enter that machine's host and port in **Room > Internet relay**, then copy the new invitation and send it with the room code. Host and guest both make outbound connections. The relay forwards the encrypted room traffic and can serve multiple rooms. A relay address is configurable in the client and is not provisioned by this repository.

**Space** toggles playback, **R** records or stops, **J/K/L** seek back, pause and seek forward, and **F** toggles fullscreen. The transport sets the preview speed from 1× to 4× with the pitch preserved, mutes listening and expands the video. In Edit mode, the arrow keys nudge selected lines, **Shift** increases the step to one second, and **Ctrl+Z** undoes an edit. Drag across empty timeline space to select a playback/export range.

## Port status

The port was compared with the original [Dubline main at 798b875](https://github.com/dmbai009/dubline/commit/798b875) and its [project format specification](https://github.com/dmbai009/dubline/blob/main/docs/project-format.md).

| Area | Current Rust build | Remaining work |
| --- | --- | --- |
| Desktop and editor | Launcher, GPU workspace with the original header, participant cards, chat, video transport, prompter, record cue, toasts and background operation cards; original locale catalogs, six themes, color emoji and CJK fallback; original timeline with filters (scope, roles, line exceptions, status), search, Check scene, Next line, inline audio group with waveforms and coverage, role labels with claim, effects, rename, reorder, delete and height handles, clip waveforms and owner badges, range selection, minimap and zoom; line inspector with ownership chip, claim and release actions, role reassignment, record, take, pin, reference and delete, mic gain, take history, line preset, clip mix, trim, shift and retake notes, plus the Edit mode form and multi-line selection; scene library, line drag/trim/reassignment, take and microphone-delay dragging in Dub mode and a trash with search, bulk restore and purge | Original dialog layouts, remaining catalog coverage for dialogs and errors, and edit leases |
| Rooms | Solo, direct and relayed native connections, claims, shared Edit mode for all participants (line creation and deletion, track add, reorder, rename with merge, delete with transfer or trash, character reassignment and project mix), role voices for role owners and moderators, a shared preset library with author permissions, a shared room trash, per-author undo of caption, timing and structural edits, owner take management, moderator retake notes and releases, retake notices for take owners with an open-retakes counter, live recording status of every participant, removal with a device ban and unban, nickname changes inside a room, wrong-code throttling, quiet automatic reconnection, ping and media download progress of every guest, a host-clock offset for watch together, chat with localized system messages, Random Cast, role reset, pause for everyone, watch together with countdown and drift correction, scene swaps, moderator rights, concurrent caption edits with per-author undo, encrypted asset transfer and take upload | Room sessions list, blind mode and reveal, collaborator cursors and selections, edit leases, provisioned relay and Porthole, peer media sharing, live remote cursors, version/reconnect UX and collaborative save barrier |
| Recording | Device selection, microphone gain with a live input meter, ADR cues, non-destructive takes, pin/restore history, retake comments and a durable upload queue that retries unsent takes after outages and restarts | Take reservation before recording, hardware latency and device-loss QA |
| Sound | Separate project and monitor mix, offsets and ducking, RNNoise-compatible DSP and leveling; the effects workspace for roles, lines, several lines and shared presets with numbered effect cards, drag-and-drop ordering and palette drops, the 8 / 4 / 12 s chain limits, a processing flow with the role badge, role inheritance with per-effect exceptions, bulk actions (replace, reset, inheritance only, detach), live preset links with private variants, update-source, detach and a scene library (create, icons, rename, delete with detach, edit a shared preset for every linked line), role presets, an unsaved-changes guard and a preview of any accessible take with or without effects and loop | Match original DSP and denoiser model and verify against listening fixtures |
| Projects | Streaming ZIP and SHA-256 checking, readers for project versions 1–15, writer for version 15 and workspace copy | Validate broad legacy fixture coverage and compatible-video preparation |
| Files | SRT, ASS, VTT (with the original speaker-prefix rules, also by drag and drop), Voxalike, WAV mix and character stems, native H.264/AAC MP4 range export and whole-scene H.264 stream copy when supported | Custom codec export, advanced hardware controls and broader media coverage |
| Delivery | Cargo release build with the Dubline 2 application icon, a single running instance that receives files from later launches, an optional per-user .dubline association, a release check with an update banner, a close guard for unsent takes and running exports, and Clear all data | Installer, self-updating and Steam packaging |

Video support depends on installed Windows decoders, with H.264 MP4 as the primary format. The GPU adapter and backend selected by wgpu are reported in the status bar and Settings. UI acceleration is separate from hardware decoding and encoding.

The license is [DubLine Source License 1.0](LICENSE).
