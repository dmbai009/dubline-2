<div align="center">

<img src="assets/icon-256.png" alt="Dubline" width="160">

# Dubline 2

**Dub scenes with friends — or on your own — in a fast native Windows studio.**

![Windows](https://img.shields.io/badge/Windows%2010%20%7C%2011-Setup%20%7C%20Portable%20ZIP-0078D6)
![Languages](https://img.shields.io/badge/UI-EN%20%7C%20RU%20%7C%20UK-8B5CF6)
[![License](https://img.shields.io/badge/license-DubLine%20Source%201.0-2563EB)](LICENSE)

[**Download for Windows**](https://github.com/dmbai009/dubline-2/releases)

</div>

Dubline is a studio for voicing videos: anime episodes, game cutscenes, film clips or your own animations. Load a video with subtitles, give each character to a voice actor, and record line by line while the video plays. Invite friends into a room and everyone records their own characters at the same time from their own computer. When you're done, export the dubbed video or the audio.

Dubline 2 is the native successor of [Dubline](https://github.com/dmbai009/dubline): the same studio and the same projects, rebuilt as a fast Windows application that starts instantly, plays video on the GPU and keeps working when the network doesn't.

<p align="center"><img src="docs/images/studio.png" alt="A Dubline 2 room: three participants online, one of them recording, characters claimed by each actor, the prompter over the video and the room chat"></p>
<p align="center"><sub>A room with three actors: everyone claims their characters, records their own lines and sees the others' takes appear.</sub></p>

## What you can do

- **Dub alone or together.** Record every role yourself, or host a room where each friend claims characters and records in parallel. Takes appear for everyone as soon as they are sent.
- **Start from what you have.** Import almost any video — H.264, HEVC, AV1, VP9, VP8, MPEG-2 or MPEG-4 in MP4, MKV, WebM, MOV, AVI or TS, 8- or 10-bit and HDR, with AAC, AC-3, E-AC-3, DTS, TrueHD, Opus, FLAC and other sound — with no codec packs to install. Add SRT, ASS or VTT subtitles (also the ones built into MKV files), pick among several audio languages, bring Voxalike packs, or open a `.dubline` project.
- **Record without fuss.** Select a line, press **R**, and a countdown and the prompter tell you when to speak. Re-record, keep a history of takes, mark lines for a retake and trim takes right on the waveform.
- **Make voices sound right.** Effect chains (EQ, radio, telephone, robot, echo, cave, megaphone, pitch and more) with shared presets, automatic voice leveling and RNNoise noise reduction with a before/after preview.
- **Edit the scene.** Add, delete, move and re-time lines, reassign characters and tracks, undo and redo everything; changes from everyone in the room stay in sync.
- **Free Mode.** For podcasts, animatics or anything without subtitles: record anywhere on the timeline and edit the clips like in an audio editor. [More below.](#free-mode)
- **Mix and export.** Balance the original, background and voices, then export the dubbed video (keeping the original picture untouched), a selected fragment, a WAV mix, a WAV file per character, subtitles or a Voxalike pack.
- **Keep your work safe.** Scenes save as you go, recordings survive crashes and lost connections, and `.dubline` projects carry the whole scene to another computer.

## Free Mode

<p align="center"><img src="docs/images/free.png" alt="A Free Mode scene in a room: each participant records on their own track, clips show who recorded them"></p>
<p align="center"><sub>Free Mode in a room: each person records on a track of their own.</sub></p>

Choose **Free** when you create a scene and you get tracks instead of lines. Press **R** anywhere on the timeline to record on your track, then:

- split clips (**S**), trim their edges, move them between tracks, copy and paste them,
- delete them or delete and close the gap (**Shift+Delete**),
- set each clip's volume and fade it in and out.

Editing never changes your recordings, and everything can be undone. A video and captions are optional — the timeline grows as you record. In a room every track belongs to one person at a time, so nobody records over someone else.

## Getting started

<img src="docs/images/start.png" alt="The start screen with 'Enter as host' and 'Enter as guest'" width="520" align="right">

1. [Download](https://github.com/dmbai009/dubline-2/releases) the **Setup** (or the **Portable ZIP**, which runs from any folder) and start Dubline 2.
2. Choose **Enter as host** to work on your own projects or open a room, or **Enter as guest** to join a friend.
3. As a host, start a **new scene**: pick *Dubbing* or *Free*, then a video and subtitles if you have them.
4. Claim a character, select a line and press **R**. **Space** plays, **N** jumps to the next line.
5. Export from **Files → Export** or save the whole scene with **Files → Save project**.

The first time you join a room, Dubline offers a two-minute **sound check**: pick your microphone, set the level, make a test recording, compare noise reduction and measure your recording delay. You can run it again from **Settings**.

<br clear="right">

## Dubbing together

Everyone needs Dubline 2. The host chooses **Copy link and PIN** and sends the whole message privately. Choose **Enter as guest**, paste the message into the invitation field, check your nickname and join. A bare Cloudflare URL is missing the host key.

On a LAN or VPN the host can also copy the IPv4 address, port and access code. Paste the whole message into the same invitation field and Dubline fills in all three values. To enter them separately, choose **IP and port**. The access code includes the PIN and host key. Keep it private. For a computer name or DNS name, use **Copy link and PIN**.

How guests reach the host:

| Method | When to use it |
| --- | --- |
| **Cloudflare** (recommended) | Works over the internet with nothing to set up — Dubline creates a secure public link. |
| **Local network** | Everyone is in the same home or office network. |
| **VPN** | You already share a Radmin VPN or Hamachi network. |
| **Relay** | You run the small `dubline-relay` server on a reachable machine. |
| **Porthole / your own tunnel** | For a Steam Porthole lobby or a TCP tunnel you already use. |

Everything in a room is end-to-end encrypted. The host decides who can edit the scene, can make moderators, remove participants and pause or replay the video for everyone (**watch together**).

While others are recording you can hide Dubline to the **notification area**: it stays in the room using almost no resources and tells you when someone mentions you in the chat, asks you for a retake or starts a screening.

## Handy keys

| Key | Action |
| --- | --- |
| **Space** | Play / pause |
| **R** | Record the selected line (again to stop) |
| **N** / **Shift+N** | Next / previous line |
| **Enter** / **O** | Play the take / the original line |
| **J** · **K** · **L** | Back 3 s · stop · forward 3 s |
| **Ctrl+Z** / **Ctrl+Y** | Undo / redo |
| **F** | Video full screen |
| **F1** | All shortcuts |

## Assistant and room downloads in dev.18

In a dubbing scene, open **Settings → Personal → AI assistant · MCP**. To try local voice grouping, label several clean examples of at least two speakers and click **Analyze original**. Unlabelled subtitles can also be grouped under temporary voice names. Listen to the original and review the proposed matches before applying. Music, off-screen dialogue and overlapping speech can produce wrong matches.

For an external agent, enable MCP for this scene and use **Copy Codex config**. Other MCP clients can launch this same `dubline.exe` with the single argument `--mcp` over stdio. Start with `dubline_project`, then `dubline_lines`. Local clients under your account can read captions and request frames or short audio clips. The client may forward these to a model provider. Only connect trusted clients with participants' consent. Access is off by default, limited to the active solo or hosted dubbing scene, and ends on scene switch or exit. Enable proposals separately to review role assignment, effects, retakes and level changes. Only the user can apply a batch. Ctrl+Z undoes it.

Guests enter the studio after the first scene snapshot. The timeline and chat are available during downloads. Up to three transfers prioritize source media and takes near the playhead. Video opens when the entire file passes verification. Restart playback to include newly received takes. Two dev.18 endpoints support lossless WAV compression, byte progress, speed and ETA. Reconnecting with the same storage can resume saved partial transfers.

[Руководство по подключению и разметке](docs/mcp.md)

## Requirements

- Windows 10 or 11, 64-bit. Windows *N* editions need Microsoft's Media Feature Pack.
- A microphone; headphones are recommended so the video doesn't leak into your takes.
- No codec packs or Microsoft Store extensions: Dubline decodes video and sound itself, on the graphics card when it can (NVIDIA directly, AMD and Intel through Windows).

## Your data

Projects, recordings and media live in a folder you choose when installing (you can move it later in **Settings**). Settings stay in `%LOCALAPPDATA%\Dubline 2`. Uninstalling removes only the program and keeps your projects. Installed copies notice new releases and can update themselves.

## For developers

Dubline 2 is written in Rust: the interface uses egui with wgpu, video and sound are demuxed and decoded in the app (with NVDEC and Direct3D 11 hardware decoding, and Windows Media Foundation for encoding and as a fallback), audio plays through CPAL, rooms use the Noise protocol. It ships no Electron, browser engine or FFmpeg. The software decoders sit behind Cargo features (`sw-h264`, `sw-hevc`, `sw-av1`, …), all on by default.

You need a Windows x64 Rust toolchain with the MSVC C++ Build Tools and the Windows SDK.

```powershell
cargo test --locked
cargo run --locked --release
```

To build the Setup, its `.sha256` checksum file and the portable ZIP (with the pinned `cloudflared` and every third-party license) into `dist\` — publish all three with a release, since installed copies read the checksum file when GitHub's API is rate-limited:

```powershell
cargo run --locked --release --bin dubline-package
```

The setup installs per user without administrator rights; `--silent` installs without a window, `--projects <folder>` sets the project folder. A relay server for rooms across networks runs with `dubline-relay.exe 0.0.0.0:27851`.

How Dubline 2 compares feature by feature with the original Dubline is tracked in [docs/port-status.md](docs/port-status.md).

## License

[DubLine Source License 1.0](LICENSE) © dmbai009. Third-party components keep their own licenses, which ship with every build.
