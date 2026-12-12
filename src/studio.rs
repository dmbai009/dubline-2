use anyhow::{Context as _, Result, ensure};
use crossbeam_channel::{Receiver, Sender, unbounded};
use crate::{
    archive::{self, Store},
    audio::{self, Capture, Mixer, Output},
    editor,
    media::{self, Acceleration, Preview, VideoInfo, VideoOptions},
    model::{self, Chain, Effect, EffectKind, Line, Mix, Preset, Scene, Take},
    relay::Published,
    room::{Edit, Guest, Host, Snapshot},
    subtitles::{self, Format},
    voxalike,
    workspace::{self, Entry as SceneEntry, Library},
};
use eframe::egui::{
    self, Color32, Context, FontId, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, Ui, Vec2,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use uuid::Uuid;

mod dialogs;
mod effects;
mod fonts;
mod header;
mod i18n;
mod inspector;
mod launcher;
mod layout;
mod live;
mod native;
mod overlays;
mod panels;
mod prompt;
mod viewer;
mod waves;
mod theme;
mod timeline;
mod widgets;
use dialogs::{DialogState, VideoExport, VideoQuality};
use effects::FxScope;
use layout::Locale;
use panels::StudioLayout;
use theme::{Palette, Theme};
use timeline::Drag;

const SUBTITLE_EXTENSIONS: [&str; 4] = ["srt", "ass", "ssa", "vtt"];
const MINT: Color32 = Color32::from_rgb(113, 236, 199);
const LAVENDER: Color32 = Color32::from_rgb(170, 164, 252);
const SECONDARY: Color32 = Color32::from_rgb(162, 169, 176);
const ACCENT_TEXT: Color32 = Color32::from_rgb(251, 154, 74);
const RECORD: Color32 = Color32::from_rgb(239, 68, 68);

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Preferences {
    name: String,
    input: String,
    output: String,
    mic_gain: f32,
    preroll: f64,
    adr_volume: f32,
    zoom: f32,
    workspace: Option<PathBuf>,
    /// A storage move chosen during a room, applied at the next launch.
    pending_workspace: Option<PathBuf>,
    /// Media cache limit in gigabytes (`cache.limit`).
    cache_gb: f32,
    /// Upload speed limit in MB/s, 0 for none (`cache.uploadLimit`).
    upload_limit: u32,
    active_scene: Option<String>,
    locale: Locale,
    layout: StudioLayout,
    captions: bool,
    caption_size: f32,
    theme: Theme,
    acceleration: Acceleration,
    visual_countdown: bool,
    adr_cues: bool,
    hide_my_takes: bool,
    /// Shows collaborators' pointers on the timeline in Edit mode (`cursor.show`).
    show_cursors: bool,
    check_recordings: bool,
    monitor_mix: Option<Mix>,
    monitor_volume: f32,
    relay_address: String,
    device: String,
    check_updates: bool,
    dismissed_update: String,
    /// The invitation of the last hosted room, reused when the room opens again soon after
    /// a restart so that guests can come back.
    room_identity: Option<crate::room::Identity>,
    room_identity_used: u64,
    /// Height of one subtitle lane on the timeline (compact lanes are shorter).
    lane_height: f32,
    /// Whether the timeline's Audio group is expanded.
    audio_open: bool,
    /// Interface zoom (Ctrl+= / Ctrl+- / Ctrl+0 and Settings → Interface).
    ui_zoom: f32,
    /// Inspector sections the user folded.
    folded: BTreeSet<String>,
    /// Position and size of the popped-out video window: x, y, width, height in points.
    video_window: Option<[f32; 4]>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            name: "Director".into(),
            input: String::new(),
            output: String::new(),
            mic_gain: 1.0,
            preroll: 1.0,
            adr_volume: 0.25,
            zoom: timeline::ZOOM_DEFAULT,
            workspace: None,
            pending_workspace: None,
            cache_gb: 2.0,
            upload_limit: 0,
            active_scene: None,
            locale: Locale::Russian,
            layout: StudioLayout::new(),
            captions: true,
            caption_size: 20.0,
            theme: Theme::Dark,
            acceleration: Acceleration::Auto,
            visual_countdown: true,
            adr_cues: true,
            hide_my_takes: false,
            show_cursors: true,
            check_recordings: true,
            monitor_mix: None,
            monitor_volume: 1.0,
            relay_address: String::new(),
            device: Uuid::new_v4().to_string(),
            check_updates: true,
            dismissed_update: String::new(),
            room_identity: None,
            room_identity_used: 0,
            lane_height: timeline::LANE_DEFAULT,
            audio_open: false,
            ui_zoom: 1.0,
            folded: BTreeSet::new(),
            video_window: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Window {
    None,
    Room,
    Audio,
    Settings,
    Effects,
    Characters,
    Trash,
    Scenes,
    Files,
    Connection,
    Help,
    Review,
}

struct Recording {
    key: String,
    input: Capture,
    line: u64,
    previous: Option<String>,
    start: f64,
    stop: f64,
    clock: Instant,
}

struct Playback {
    output: Output,
    start: f64,
    until: f64,
    update_position: bool,
}

struct RenderTask {
    description: String,
    progress: f32,
    cancel: Arc<AtomicBool>,
}

enum Event {
    NewScene(Result<Scene>),
    Output(u64, Result<Mixer>, f64, f64, bool),
    VideoExported(Result<String>, bool),
    LocalVideo(Result<PathBuf>),
    Joined(Result<(Guest, Snapshot)>),
    /// A guest poll answer with its round trip in milliseconds.
    GuestSnapshot(u64, Result<(crate::room::PollAnswer, u32)>),
    /// What the live room session of guest generation `0` reports.
    Live(u64, crate::room::LinkEvent),
    Download(Option<f32>),
    WorkspaceCopied(Result<PathBuf>),
    /// Whether the project storage folder still accepts files: `Some(reason)` when not.
    Storage(Option<String>),
    MoveProgress(u64, u64),
    Operation(Result<String>),
    Progress(f32),
    Wave(String, Result<waves::Wave>),
    Rejoined(u64, Result<Guest>),
    Garbage(usize),
    Release(Option<crate::desktop::Release>),
    UpdateReady(Result<PathBuf>),
    /// A take upload finished: its `upload_id` and the outcome.
    Uploaded(String, Result<()>),
    /// A background job panicked: the message for the person and the task it served.
    Panicked(String, Option<usize>),
    FxPreview(u64, Result<Mixer>),
    Tools(crate::desktop::NetworkTools),
    EditSent(String, Result<()>),
}

pub struct Studio {
    ctx: Context,
    gpu: String,
    settings_path: PathBuf,
    store: Store,
    library: Library,
    prefs: Preferences,
    scene: Scene,
    library_entries: Vec<SceneEntry>,
    scene_title: String,
    workspace_moving: bool,
    /// Why the chosen project storage folder cannot be used right now.
    storage_problem: Option<String>,
    storage_checked: Instant,
    host: Option<Host>,
    published: Option<Published>,
    /// The Cloudflare quick tunnel of a hosted room.
    tunnel: Option<crate::tunnel::Tunnel>,
    host_revision: u64,
    guest: Option<Guest>,
    guest_pending: bool,
    guest_revision: u64,
    guest_generation: u64,
    last_poll: Instant,
    /// This guest's live room session; polling takes over when the host has none.
    room_link: Option<live::Live>,
    /// The host refused live sessions (an older release): poll it instead.
    live_refused: bool,
    /// This guest's presence as the background poll sends it.
    poll_presence: Arc<std::sync::Mutex<crate::room::Presence>>,
    /// Since when the open scene has changes not yet saved to the library.
    unsaved: Option<Instant>,
    /// Since when the preferences have changes not yet saved.
    unsaved_prefs: Option<Instant>,
    /// The preferences as last written, to skip writing them again unchanged.
    prefs_written: std::cell::RefCell<Vec<u8>>,
    /// Other participants' selections and timeline pointers.
    remote_presence: Vec<(String, crate::room::Presence)>,
    /// This participant's timeline pointer in Edit mode.
    pointer: Option<crate::room::Cursor>,
    /// Media cache size and when it was measured.
    cache_size: Option<(Instant, u64)>,
    /// The room's sessions as the host lists them, and the open one (guests).
    room_sessions: (Vec<SceneEntry>, Option<String>),
    /// When the host last published its session list.
    sessions_published: Instant,
    /// This guest's server for sharing room media with other participants.
    peer_server: Option<crate::room::PeerServer>,
    peer_announced: Instant,
    /// Guest edits not yet confirmed by the host, oldest first (`editor.pending`).
    edit_queue: std::collections::VecDeque<(String, Edit)>,
    edit_in_flight: bool,
    edit_retry: Option<Instant>,
    participants: Vec<String>,
    moderators: BTreeSet<String>,
    messages: Vec<crate::room::Message>,
    message: String,
    invite_address: String,
    invite_input: String,
    invite_code: String,
    port: u16,
    info: Option<VideoInfo>,
    preview: Preview,
    texture: Option<TextureHandle>,
    /// Counts replacements of `scene`, for data derived from it ([`timeline::Derived`]).
    scene_generation: u64,
    derived: std::cell::RefCell<timeline::Derived>,
    /// Pixels of the frame last uploaded to `texture`.
    uploaded: Option<Arc<[u8]>>,
    logo: Option<TextureHandle>,
    preview_failed: bool,
    position: f64,
    range: Option<(f64, f64)>,
    playback: Option<Playback>,
    prepared: Option<Mixer>,
    /// Decoded sources and processed takes shared by playback, previews and exports.
    mix_cache: audio::MixCache,
    play_serial: u64,
    playback_pending: bool,
    recording: Option<Recording>,
    /// Takes the room has not accepted yet, oldest first, kept on disk.
    pending: crate::recovery::PendingTakes,
    /// Takes this guest delivered recently: upload id, line and the take it replaced.
    delivered: Vec<(String, u64, Option<String>)>,
    /// The list of unsent takes is open.
    unsent_open: bool,
    selected: BTreeSet<u64>,
    selected_role: Option<String>,
    draft: Option<Line>,
    draft_base: Option<Line>,
    undo: Vec<Scene>,
    redo: Vec<Scene>,
    role_name: String,
    rename_role: Option<(String, String)>,
    filter: String,
    show_search: bool,
    focus_search: bool,
    trash: Vec<Line>,
    clip_drag: Option<Drag>,
    only_missing: bool,
    window: Window,
    dialogs: DialogState,
    local_video: Option<PathBuf>,
    effect_draft: Option<effects::FxDraft>,
    monitor: Option<Mix>,
    mix_draft: Option<(bool, Mix)>,
    input_devices: Vec<String>,
    output_devices: Vec<String>,
    fullscreen: bool,
    timeline_drag: Option<f64>,
    status: String,
    error: bool,
    task: Option<RenderTask>,
    overlays: overlays::Overlays,
    launch: launcher::LauncherState,
    launching: bool,
    launch_after_open: bool,
    tl: timeline::TimelineView,
    waves: waves::Waves,
    prompt: Option<prompt::Prompt>,
    operation: Option<u64>,
    expanded: bool,
    rate: f64,
    muted: bool,
    pause_serial: Option<u64>,
    notice_serial: Option<u64>,
    live: BTreeMap<String, u64>,
    banned: usize,
    offline: u32,
    removed: bool,
    sent_recording: Option<u64>,
    release: Option<crate::desktop::Release>,
    close_confirmed: bool,
    meter: std::collections::VecDeque<f32>,
    /// The take being sent now.
    upload_in_flight: Option<String>,
    /// The last save of the scene failed: closing asks first.
    save_failed: std::cell::Cell<bool>,
    last_upload: Instant,
    upload_failures: u32,
    ping: Option<u32>,
    download: Option<f32>,
    clock_offset: i64,
    peers: BTreeMap<String, crate::room::PeerStatus>,
    data_dir: PathBuf,
    watch: Option<crate::room::Watch>,
    watch_left: bool,
    watch_started: Option<u64>,
    native: native::Native,
    events: Sender<Event>,
    queue: Receiver<Event>,
}

/// Describes the GPU adapter and backend that render the interface.
pub fn adapter_description(cc: &eframe::CreationContext<'_>) -> String {
    cc.wgpu_render_state
        .as_ref()
        .map(|state| {
            let info = state.adapter.get_info();
            format!("{} · {:?} · {:?}", info.name, info.backend, info.device_type)
        })
        .unwrap_or_else(|| "GPU adapter unavailable".into())
}

/// Where settings, the crash log and unsent takes live.
pub fn data_dir() -> Result<PathBuf> {
    Ok(match std::env::var_os("DUBLINE_DATA_DIR") {
        Some(path) => PathBuf::from(path),
        None => std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("XDG_DATA_HOME"))
            .map(PathBuf::from)
            .unwrap_or(std::env::current_dir()?)
            .join("Dubline 2"),
    })
}

impl Studio {
    pub fn new(ctx: Context, gpu: String, open: Option<PathBuf>) -> Result<Self> {
        Self::new_at(ctx, gpu, open, data_dir()?)
    }

    fn new_at(
        ctx: Context,
        gpu: String,
        open: Option<PathBuf>,
        data: PathBuf,
    ) -> Result<Self> {
        fs::create_dir_all(&data)?;
        let settings_path = data.join("settings.json");
        // A settings file cut off by a crash falls back to the copy made before the last save,
        // so the chosen storage folder is not forgotten.
        let read = |path: &Path| fs::read(path).ok().and_then(|bytes| serde_json::from_slice::<Preferences>(&bytes).ok());
        let mut prefs: Preferences = read(&settings_path)
            .or_else(|| read(&settings_path.with_extension("json.bak")))
            .unwrap_or_default();
        // A chosen folder that is gone (disconnected drive, offline share) must not stop the
        // app: work from the default folder and say so.
        let mut storage_problem = None;
        let store = match &prefs.workspace {
            Some(chosen) => match Store::new(chosen.clone()).and_then(|store| {
                workspace::check_writable(store.root())?;
                Ok(store)
            }) {
                Ok(store) => store,
                Err(error) => {
                    storage_problem = Some(format!("{error:#}"));
                    Store::new(data.join("workspace"))?
                }
            },
            None => Store::new(data.join("workspace"))?,
        };
        let library = Library::open(&store)?;
        let record = prefs
            .active_scene
            .as_deref()
            .and_then(|id| library.read(id).ok());
        let (scene, trash) = if let Some(record) = record {
            (record.scene, record.trash)
        } else {
            prefs.active_scene = Some(Uuid::new_v4().to_string());
            (
                workspace::read_legacy(&store)
                    .unwrap_or_else(|_| Scene::new(prefs.locale.t("Untitled scene").into())),
                Vec::new(),
            )
        };
        let context = ctx.clone();
        let preview = Preview::new(move || context.request_repaint());
        let (events, queue) = unbounded();
        layout::apply_style(&ctx, prefs.theme);
        let logo = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png"))
            .ok()
            .map(|icon| {
                ctx.load_texture(
                    "dubline-logo",
                    egui::ColorImage::from_rgba_unmultiplied(
                        [icon.width as usize, icon.height as usize],
                        &icon.rgba,
                    ),
                    egui::TextureOptions::LINEAR,
                )
            });
        let mut app = Self {
            ctx,
            gpu,
            settings_path,
            store,
            library,
            monitor: prefs.monitor_mix.clone(),
            prefs,
            scene,
            library_entries: Vec::new(),
            scene_title: String::new(),
            workspace_moving: false,
            storage_problem,
            storage_checked: Instant::now(),
            host: None,
            published: None,
            tunnel: None,
            host_revision: 0,
            guest: None,
            guest_revision: 0,
            guest_generation: 0,
            guest_pending: false,
            last_poll: Instant::now(),
            room_link: None,
            live_refused: false,
            poll_presence: Default::default(),
            unsaved: None,
            unsaved_prefs: None,
            prefs_written: Default::default(),
            remote_presence: Vec::new(),
            pointer: None,
            cache_size: None,
            room_sessions: (Vec::new(), None),
            sessions_published: Instant::now() - Duration::from_secs(60),
            peer_server: None,
            peer_announced: Instant::now() - Duration::from_secs(60),
            edit_queue: Default::default(),
            edit_in_flight: false,
            edit_retry: None,
            participants: Vec::new(),
            moderators: BTreeSet::new(),
            messages: Vec::new(),
            message: String::new(),
            invite_address: local_address(),
            invite_input: String::new(),
            invite_code: String::new(),
            port: 27850,
            info: None,
            preview,
            texture: None,
            uploaded: None,
            scene_generation: 0,
            derived: Default::default(),
            logo,
            preview_failed: false,
            position: 0.0,
            range: None,
            playback: None,
            prepared: None,
            mix_cache: audio::MixCache::default(),
            play_serial: 0,
            playback_pending: false,
            recording: None,
            pending: crate::recovery::PendingTakes::open(&data),
            delivered: Vec::new(),
            unsent_open: false,
            selected: BTreeSet::new(),
            selected_role: None,
            draft: None,
            draft_base: None,
            undo: Vec::new(),
            redo: Vec::new(),
            role_name: String::new(),
            rename_role: None,
            filter: String::new(),
            show_search: false,
            focus_search: false,
            trash,
            clip_drag: None,
            only_missing: false,
            window: Window::None,
            dialogs: DialogState::default(),
            local_video: None,
            effect_draft: None,
            mix_draft: None,
            input_devices: Vec::new(),
            output_devices: Vec::new(),
            fullscreen: false,
            timeline_drag: None,
            status: "Ready".into(),
            error: false,
            task: None,
            overlays: overlays::Overlays::default(),
            launch: launcher::LauncherState::default(),
            launching: open.is_none(),
            launch_after_open: false,
            tl: timeline::TimelineView::default(),
            waves: waves::Waves::default(),
            prompt: None,
            operation: None,
            expanded: false,
            rate: 1.0,
            muted: false,
            pause_serial: None,
            notice_serial: None,
            live: BTreeMap::new(),
            banned: 0,
            offline: 0,
            removed: false,
            sent_recording: None,
            release: None,
            close_confirmed: false,
            meter: std::collections::VecDeque::new(),
            upload_in_flight: None,
            save_failed: std::cell::Cell::new(false),
            last_upload: Instant::now(),
            upload_failures: 0,
            ping: None,
            download: None,
            clock_offset: 0,
            peers: BTreeMap::new(),
            data_dir: data.clone(),
            watch: None,
            watch_left: false,
            watch_started: None,
            native: native::Native::default(),
            events,
            queue,
        };
        app.tl.audio_open = app.prefs.audio_open;
        if let Some(path) = open {
            app.open_path(path);
        } else {
            app.reload_video();
        }
        crate::room::set_upload_limit(app.prefs.upload_limit);
        if let Ok(exe) = std::env::current_exe() {
            crate::install::clean_old_files(&exe);
        }
        // Takes a crash cut off are repaired before anything collects files.
        app.recover_recordings();
        if let Some(log) = crate::recovery::take_crash_notice(&data) {
            let lang = app.prefs.locale;
            app.overlays.toast(lang.tf("crash.previous", &[("path", &log.display())]));
        }
        // A storage move chosen during a room runs now that no room is open.
        if let Some(parent) = app.prefs.pending_workspace.clone() {
            app.move_workspace(parent);
        } else {
            app.collect_garbage();
        }
        if app.prefs.check_updates {
            app.job_or(|| Event::Release(crate::desktop::newer_release().ok().flatten()), |_| Event::Release(None));
        }
        if let Some(problem) = app.storage_problem.clone() {
            let lang = app.prefs.locale;
            app.failure(anyhow::anyhow!(lang.tf("storage.error.unavailable", &[("message", &problem)])));
        }
        Ok(app)
    }

    /// What others see of this participant: selection and, in Edit mode, the pointer.
    fn own_presence(&self) -> crate::room::Presence {
        let mut selection: Vec<u64> = if self.selected.is_empty() {
            self.draft.as_ref().map(|line| line.id).into_iter().collect()
        } else {
            self.selected.iter().copied().collect()
        };
        selection.truncate(2_000);
        // Edit leases: the line whose fields the inspector changes and the clips being dragged.
        let mut editing = Vec::new();
        if self.scene.editor_mode == "edit" {
            if let Some(draft) = &self.draft
                && let Some(line) = self.scene.lines.iter().find(|line| line.id == draft.id)
                && (draft.caption != line.caption || draft.start != line.start || draft.end != line.end || draft.character != line.character)
            {
                editing.push(draft.id);
            }
            if let Some(drag) = &self.clip_drag {
                editing.extend(drag.lines());
            }
        }
        // Save barrier readiness (`snapshot.reason.*`).
        let busy = if self.recording.is_some() {
            Some("recording")
        } else if !self.edit_queue.is_empty() {
            Some("pending")
        } else if self.upload_in_flight.is_some() || self.room_has_unsent() {
            Some("upload")
        } else if self.clip_drag.is_some() || self.tl.take_drag.is_some() {
            Some("gesture")
        } else if !editing.is_empty() {
            Some("draft")
        } else {
            None
        };
        crate::room::Presence {
            selection,
            cursor: self.pointer.clone().filter(|_| self.scene.editor_mode == "edit"),
            editing,
            busy: busy.map(str::to_owned),
        }
    }

    /// Downloads the release setup in the background (`Install update`).
    pub(super) fn download_update(&mut self) {
        let Some(asset) = self.release.as_ref().and_then(|release| release.setup.clone()) else { return };
        let cancel = self.begin("Downloading update");
        let (tx, ctx) = (self.events.clone(), self.ctx.clone());
        self.job(move || {
            let progress = |value: f32| {
                if !cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(Event::Progress(value.clamp(0.0, 1.0)));
                    ctx.request_repaint();
                }
            };
            Event::UpdateReady(crate::desktop::download_setup(&asset, &progress))
        });
    }

    /// Hands the downloaded setup to its silent update mode and closes Dubline 2.
    fn install_update(&mut self, setup: &Path) {
        let Ok(exe) = std::env::current_exe() else { return };
        let Some(dir) = exe.parent() else { return };
        if let Err(error) = self.persist() {
            self.failure(error);
            return;
        }
        match std::process::Command::new(setup)
            .args(["--silent", "--update", "--wait", "--run", "--dir"])
            .arg(dir)
            .spawn()
        {
            Ok(_) => {
                self.close_confirmed = true;
                self.recording = None;
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(error) => self.failure(error.into()),
        }
    }

    /// Sends the oldest queued room edit.
    fn flush_edits(&mut self) {
        if self.edit_in_flight || self.edit_retry.is_some_and(|at| at > Instant::now()) {
            return;
        }
        let (Some(guest), Some((id, edit))) = (self.guest.clone(), self.edit_queue.front().cloned()) else {
            return;
        };
        self.edit_in_flight = true;
        let failed = id.clone();
        self.job_or(move || Event::EditSent(id.clone(), guest.edit_once(edit, id)), move |error| Event::EditSent(failed, Err(error)));
    }

    fn guest(&self) -> bool {
        self.guest.is_some()
    }

    /// Whether takes of the room open now still wait to be sent.
    fn room_has_unsent(&self) -> bool {
        self.guest() && self.pending.next(self.room_sessions.1.as_deref(), &self.invite_input).is_some()
    }
    fn local(&self) -> bool {
        self.host.is_none() && self.guest.is_none()
    }

    fn can_moderate(&self) -> bool {
        !self.guest() || self.moderators.contains(&self.prefs.name)
    }
    fn duration(&self) -> f64 {
        self.info.map(|video| video.duration).unwrap_or_else(|| {
            self.scene
                .lines
                .iter()
                .map(|line| line.end)
                .fold(10.0, f64::max)
        })
    }
    fn status(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.error = false;
        self.status = self.prefs.locale.t(&message).to_owned();
        if !matches!(message.as_str(), "Room updated" | "Ready" | "Recording")
            && self.task.is_none()
            && self.operation.is_none()
        {
            self.overlays.toast(self.status.clone());
        }
    }
    fn failure(&mut self, error: anyhow::Error) {
        self.error = true;
        self.status = format!("{error:#}");
        // Keyed room refusals: `key|name`.
        if let Some(name) = self.status.split("editor.locked|").nth(1) {
            self.status = self.prefs.locale.tf("editor.locked", &[("name", &name.trim())]);
        }
        if self.task.is_none() && self.operation.is_none() {
            self.overlays.toast(self.status.clone());
        }
    }

    /// Runs `run` in the background for the task open now, if any: should it panic, that
    /// task is released.
    fn job(&self, run: impl FnOnce() -> Event + Send + 'static) {
        let task = self.task.as_ref().map(|task| Arc::as_ptr(&task.cancel) as usize);
        self.job_or(run, move |error| Event::Panicked(format!("{error:#}"), task));
    }

    /// Runs `run` in the background. A panic in it becomes `failed(error)`, so that the job's
    /// owner hears back and releases what it holds (a task, an upload, a poll).
    fn job_or(
        &self,
        run: impl FnOnce() -> Event + Send + 'static,
        failed: impl FnOnce(anyhow::Error) -> Event + Send + 'static,
    ) {
        let tx = self.events.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let event = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|payload| {
                failed(anyhow::anyhow!("Internal error: {}", crate::recovery::panic_message(payload.as_ref())))
            });
            let _ = tx.send(event);
            ctx.request_repaint();
        });
    }

    fn save_prefs(&self) -> Result<()> {
        let bytes = serde_json::to_vec(&self.prefs)?;
        if *self.prefs_written.borrow() == bytes {
            return Ok(());
        }
        // The last readable settings stay next to the new ones.
        if fs::read(&self.settings_path).ok().is_some_and(|bytes| serde_json::from_slice::<Preferences>(&bytes).is_ok()) {
            let _ = fs::copy(&self.settings_path, self.settings_path.with_extension("json.bak"));
        }
        archive::atomic_write(&self.settings_path, |file| Ok(file.write_all(&bytes)?))?;
        *self.prefs_written.borrow_mut() = bytes;
        Ok(())
    }

    /// Saves the preferences once a gesture (zooming with the wheel, resizing) settles.
    pub(super) fn save_prefs_later(&mut self) {
        self.unsaved_prefs = Some(Instant::now());
        self.ctx.request_repaint_after(PREFS_SETTLE);
    }

    /// Saves the open scene now (closing, switching scenes, rooms, updates).
    fn persist(&mut self) -> Result<()> {
        self.unsaved = None;
        if self.guest() {
            return Ok(());
        }
        let result = (|| {
            let id = self
                .prefs
                .active_scene
                .clone()
                .context("No active scene")?;
            self.library.save(&id, &self.scene, &self.trash)?;
            self.note_saved(&id);
            self.save_prefs()
        })();
        self.save_failed.set(result.is_err());
        result
    }

    /// Keeps the room scene on disk before the room acknowledges a guest's take.
    fn install_saver(&self) {
        let Some(host) = &self.host else { return };
        let (library, id) = (self.library.clone(), self.prefs.active_scene.clone());
        host.set_saver(id.map(|id| -> crate::room::Saver { Arc::new(move |scene: &Scene, trash: &[Line]| library.save(&id, scene, trash)) }));
    }

    /// Saves the open scene within [`SAVE_DELAY`]: edits in quick succession share one write.
    fn persist_soon(&mut self) {
        if self.guest() {
            return;
        }
        if self.unsaved.is_none() {
            self.unsaved = Some(Instant::now());
        }
        self.ctx.request_repaint_after(SAVE_DELAY);
    }

    /// Writes changes that waited for [`persist_soon`](Self::persist_soon) or
    /// [`save_prefs_later`](Self::save_prefs_later) once they are due, or now with `all`.
    fn save_pending(&mut self, all: bool) {
        if let Some(since) = self.unsaved {
            if all || since.elapsed() >= SAVE_DELAY {
                if let Err(error) = self.persist() {
                    self.failure(error);
                }
            } else {
                self.ctx.request_repaint_after(SAVE_DELAY.saturating_sub(since.elapsed()));
            }
        }
        if let Some(since) = self.unsaved_prefs {
            if all || since.elapsed() >= PREFS_SETTLE {
                self.unsaved_prefs = None;
                let _ = self.save_prefs();
            } else {
                self.ctx.request_repaint_after(PREFS_SETTLE.saturating_sub(since.elapsed()));
            }
        }
    }

    /// Keeps the in-memory session list current after saving `id`, so that the room's list
    /// is published without reading every scene file again.
    fn note_saved(&mut self, id: &str) {
        let scene = &self.scene;
        let entry = SceneEntry {
            id: id.to_owned(),
            title: scene.title.clone(),
            modified: model::timestamp_ms(),
            kind: scene.kind.clone(),
            lines: scene.lines.len(),
            recorded: scene.lines.iter().filter(|line| line.take.asset.is_some()).count(),
            takes: scene
                .lines
                .iter()
                .map(|line| {
                    usize::from(line.take.asset.is_some())
                        + line.take_history.iter().filter(|take| take.asset.is_some()).count()
                })
                .sum(),
        };
        self.library_entries.retain(|existing| existing.id != id);
        self.library_entries.insert(0, entry);
    }

    /// Reads the scene library again (after changes outside [`persist`](Self::persist)).
    fn refresh_library(&mut self) {
        self.save_pending(true);
        match self.library.list() {
            Ok(entries) => self.library_entries = entries,
            Err(error) => self.failure(error),
        }
    }

    fn switch_document(&mut self, id: String, scene: Scene, trash: Vec<Line>) -> Result<()> {
        ensure!(
            !self.guest() && self.recording.is_none() && !self.workspace_moving,
            "Close the current operation before switching scenes"
        );
        if !self.scene.lines.is_empty() || self.scene.media.video.is_some() {
            self.persist()?;
        }
        self.library.save(&id, &scene, &trash)?;
        if let Some(host) = &self.host {
            self.host_revision = host.replace(self.host_revision, scene.clone())?;
            host.set_trash(trash.clone());
            let snapshot = host.snapshot();
            self.host_revision = snapshot.revision;
        }
        self.prefs.active_scene = Some(id);
        self.install_saver();
        self.scene = scene;
        self.scene_generation += 1;
        self.local_video = None;
        self.trash = trash;
        self.selected.clear();
        self.selected_role = None;
        self.draft = None;
        self.draft_base = None;
        self.undo.clear();
        self.redo.clear();
        self.clip_drag = None;
        self.invalidate_mix();
        self.reload_video();
        self.save_prefs()
    }

    fn reload_video(&mut self) {
        self.stop();
        self.position = 0.0;
        self.range = None;
        self.preview_failed = false;
        self.texture = None;
        self.info = None;
        let path = self
            .scene
            .media
            .video
            .as_deref()
            .and_then(|key| self.store.path(key).ok());
        if let Some(path) = &path {
            match media::probe(path) {
                Ok(info) => self.info = Some(info),
                Err(error) => self.failure(error),
            }
        }
        self.preview.load(self.local_video.clone().or(path));
    }

    fn set_scene(&mut self, scene: Scene, remember: bool) -> Result<()> {
        scene.validate()?;
        workspace::validate_trash(&self.trash)?;
        if let Some(host) = &self.host {
            self.host_revision = host.replace(self.host_revision, scene.clone())?;
        }
        if remember {
            self.undo.push(self.scene.clone());
            if self.undo.len() > 40 {
                self.undo.remove(0);
            }
            self.redo.clear();
        }
        let video_changed = self.scene.media.video != scene.media.video;
        if self.scene != scene {
            self.invalidate_mix();
        }
        self.scene = scene;
        self.scene_generation += 1;
        self.selected
            .retain(|id| self.scene.lines.iter().any(|line| line.id == *id));
        if video_changed {
            self.local_video = None;
            self.reload_video();
        }
        self.persist_soon();
        Ok(())
    }

    fn edit_scene(&mut self, update: impl FnOnce(&mut Scene) -> Result<()>) {
        let mut scene = self.scene.clone();
        match update(&mut scene).and_then(|()| self.set_scene(scene, true)) {
            Ok(()) => {}
            Err(error) => self.failure(error),
        }
    }

    fn take_snapshot(&mut self, snapshot: Snapshot) {
        let current_line = self.draft.as_ref().map(|draft| draft.id);
        let untouched = self
            .draft
            .as_ref()
            .is_some_and(|draft| self.scene.lines.iter().any(|line| line == draft));
        let video_changed = snapshot.scene.media.video != self.scene.media.video;
        let changed = snapshot.scene != self.scene;
        if changed {
            self.invalidate_mix();
        }
        self.host_revision = if self.host.is_some() {
            snapshot.revision
        } else {
            self.host_revision
        };
        self.guest_revision = if self.guest() {
            snapshot.revision
        } else {
            self.guest_revision
        };
        self.notice_arrivals(&snapshot);
        self.scene = snapshot.scene;
        self.scene_generation += 1;
        self.participants = snapshot.participants;
        self.room_sessions = (snapshot.sessions.clone(), snapshot.active_session.clone());
        self.moderators = snapshot.moderators;
        self.messages = snapshot.chat;
        self.trash = snapshot.trash;
        self.apply_signals(snapshot.signals);
        if untouched {
            self.draft = current_line
                .and_then(|id| self.scene.lines.iter().find(|line| line.id == id).cloned());
            self.draft_base = self.draft.clone();
        }
        if video_changed {
            self.local_video = None;
            self.reload_video();
        }
        if changed {
            self.persist_soon();
        }
    }

    fn edit_room(&mut self, edit: Edit) {
        if self.guest.is_some() {
            // Edits wait in order while the connection is down and replay once afterwards.
            self.edit_queue.push_back((Uuid::new_v4().to_string(), edit));
            self.save_edit_queue();
            self.flush_edits();
            return;
        }
        if let Some(host) = &self.host {
            match host.apply(edit) {
                Ok(()) => {
                    let snapshot = host.snapshot();
                    self.take_snapshot(snapshot);
                }
                Err(error) => self.failure(error),
            }
            return;
        }
        match edit {
            Edit::UpdateLine { expected, line } => self.edit_scene(|scene| {
                let row = scene
                    .lines
                    .iter_mut()
                    .find(|row| row.id == line.id)
                    .context("Line was deleted")?;
                ensure!(
                    *row == expected,
                    "The line changed. Review it before saving"
                );
                *row = line;
                Ok(())
            }),
            Edit::ClaimRole { role, release } => {
                let author = self.prefs.name.clone();
                self.edit_scene(|scene| {
                    if release {
                        scene.role_claims.remove(&role);
                    } else {
                        scene.role_claims.insert(role, author);
                    }
                    Ok(())
                });
            }
            Edit::ClaimLine { id, release } => {
                let author = self.prefs.name.clone();
                self.edit_scene(|scene| {
                    let row = scene
                        .lines
                        .iter_mut()
                        .find(|row| row.id == id)
                        .context("Line was deleted")?;
                    row.claimed_by = (!release).then_some(author);
                    Ok(())
                });
            }
            Edit::Chat(_) => {}
            Edit::PatchLines(patches) => self.edit_scene(|scene| editor::apply(scene, &patches)),
            Edit::UndoCaptionEdit => self.undo_edit(false),
            Edit::SetEditMode(edit) => self.edit_scene(|scene| {
                scene.editor_mode = if edit { "edit".into() } else { "dub".into() };
                Ok(())
            }),
            Edit::ProtectTimings(enabled) => self.edit_scene(|scene| {
                scene.protect_timings = enabled;
                Ok(())
            }),
            Edit::ActorAudio { noise, delay } => {
                let actor = self.prefs.name.clone();
                self.edit_scene(|scene| {
                    scene.noise_reduction.actors.insert(actor.clone(), noise);
                    scene.take_latency.insert(actor, delay);
                    Ok(())
                });
            }
            Edit::SetModerator { .. }
            | Edit::DisconnectParticipant(_)
            | Edit::RandomCast
            | Edit::ResetClaims
            | Edit::ForcePause
            | Edit::WatchStart { .. }
            | Edit::WatchSync { .. }
            | Edit::WatchStop
            | Edit::Recording(_)
            | Edit::UnbanAll => {}
            Edit::BlindMode(enabled) => self.edit_scene(|scene| {
                scene.blind_mode = enabled;
                Ok(())
            }),
            Edit::BlindPreference(_) => {}
            Edit::RevealTakes => self.edit_scene(|scene| {
                for line in scene.lines.iter_mut().filter(|line| line.take.asset.is_some()) {
                    line.take.blind_revealed = true;
                }
                Ok(())
            }),
            Edit::Rename(name) => self.prefs.name = name,
            Edit::Scene(op) => {
                self.scene_op(op);
            }
        }
    }

    /// Applies a structural change: through the room when connected, locally otherwise.
    /// Returns the id of a line created locally.
    fn scene_op(&mut self, op: editor::SceneOp) -> Option<u64> {
        if self.guest.is_some() || self.host.is_some() {
            self.edit_room(Edit::Scene(op));
            return None;
        }
        let mut scene = self.scene.clone();
        let mut trash = self.trash.clone();
        match editor::apply_op(&mut scene, &mut trash, op) {
            Ok(created) => {
                let previous = std::mem::replace(&mut self.trash, trash);
                match self.set_scene(scene, true) {
                    Ok(()) => {
                        self.refresh_draft();
                        created
                    }
                    Err(error) => {
                        self.trash = previous;
                        self.failure(error);
                        None
                    }
                }
            }
            Err(error) => {
                self.failure(error);
                None
            }
        }
    }

    fn removed_dialog(&mut self, ctx: &Context) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let modal = egui::Modal::new(egui::Id::unique("removed-from-room"))
            .backdrop_color(Color32::from_rgba_unmultiplied(5, 5, 10, 191))
            .frame(egui::Frame::new().fill(palette.panel).stroke(Stroke::new(1.0, palette.border)).corner_radius(14).inner_margin(24))
            .show(ctx, |ui| {
                ui.set_width(392.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new(lang.tr("kicked.title")).font(layout::bold(18.0)).color(palette.text));
                    ui.add_space(8.0);
                    ui.label(RichText::new(lang.tr("kicked.help")).color(palette.secondary));
                    ui.add_space(12.0);
                    ui.add(widgets::CssButton::new(widgets::Kind::Outline, lang.tr("close"))).clicked()
                })
                .inner
            });
        if modal.inner || modal.should_close() {
            self.removed = false;
        }
    }

    /// The host's clock in epoch milliseconds (local clock plus the measured offset).
    fn host_now(&self) -> u64 {
        let local = crate::model::timestamp_ms() as i64;
        if self.guest() { (local + self.clock_offset).max(0) as u64 } else { local as u64 }
    }

    fn watching(&self) -> bool {
        self.watch.is_some() && !self.watch_left
    }

    fn host_command(&mut self, command: header::HostCommand) {
        use header::HostCommand;
        use prompt::{Prompt, PromptAction};
        let lang = self.prefs.locale;
        match command {
            HostCommand::WatchStart => {
                if self.info.is_none() {
                    self.overlays.toast(lang.tr("error.noScene"));
                } else {
                    self.ask(Prompt::confirm(lang.tr("host.watchConfirm").into(), PromptAction::WatchStart));
                }
            }
            HostCommand::WatchStop => self.edit_room(Edit::WatchStop),
            HostCommand::RandomCast => {
                self.ask(Prompt::confirm(lang.tr("randomCast.confirm").into(), PromptAction::RandomCast))
            }
            HostCommand::PauseEveryone => {
                let others: Vec<String> = self.live.keys().filter(|name| **name != self.prefs.name).cloned().collect();
                if others.is_empty() {
                    self.edit_room(Edit::ForcePause);
                } else {
                    self.ask(Prompt::confirm(lang.tf("host.pauseConfirm", &[("names", &others.join(", "))]), PromptAction::ForcePause));
                }
            }
            HostCommand::ResetRoles => {
                self.ask(Prompt::confirm(lang.tr("confirm.reset").into(), PromptAction::ResetRoles))
            }
            HostCommand::Reveal => self.edit_room(Edit::RevealTakes),
        }
    }

    fn submit_editor_lines(&mut self, lines: &[(&Line, Line)]) -> Result<()> {
        let patches: Vec<_> = lines
            .iter()
            .map(|(current, edit)| editor::Patch::line(current, edit))
            .filter(|patch| patch.expected != patch.value)
            .collect();
        if patches.is_empty() {
            return Ok(());
        }
        if let Some(guest) = self.guest.clone() {
            self.job(move || {
                Event::Operation(
                    guest
                        .edit(Edit::PatchLines(patches))
                        .map(|()| "Room updated".into()),
                )
            });
        } else if let Some(host) = &self.host {
            host.apply(Edit::PatchLines(patches))?;
            let snapshot = host.snapshot();
            self.take_snapshot(snapshot);
        } else {
            let mut scene = self.scene.clone();
            editor::apply(&mut scene, &patches)?;
            self.set_scene(scene, true)?;
        }
        Ok(())
    }

    fn open_path(&mut self, path: PathBuf) {
        self.open_files(path, None);
    }

    /// What dropping these files does (`None`: nothing that can be opened).
    fn drop_plan(&self, paths: &[PathBuf]) -> Option<(&'static str, PathBuf, Option<PathBuf>)> {
        let kind = |path: &PathBuf| archive::extension(path).unwrap_or_default();
        let subtitles = paths.iter().find(|path| SUBTITLE_EXTENSIONS.contains(&kind(path).as_str())).cloned();
        if let Some(video) = paths.iter().find(|path| archive::VIDEO_EXTENSIONS.contains(&kind(path).as_str())) {
            let key = if subtitles.is_some() { "drop.videoSubtitles" } else { "drop.video" };
            return Some((key, video.clone(), subtitles));
        }
        if let Some(path) = paths.iter().find(|path| matches!(kind(path).as_str(), "dubline" | "zip")) {
            let key = if kind(path) == "dubline" { "drop.project" } else { "drop.pack" };
            return Some((key, path.clone(), None));
        }
        subtitles.map(|path| ("drop.subtitles", path, None))
    }

    /// Opens dropped files: a project, a pack, a video (with subtitles dropped beside it)
    /// or subtitles for the current scene.
    fn open_dropped(&mut self, paths: Vec<PathBuf>) {
        match self.drop_plan(&paths) {
            Some((_, path, subtitles)) => self.open_files(path, subtitles),
            None => self.overlays.toast(self.prefs.locale.tr("drop.unsupported")),
        }
    }

    /// The overlay shown while files are dragged over the window.
    fn drop_overlay(&self, ctx: &Context) {
        let hovered: Vec<PathBuf> = ctx.input(|input| input.raw.hovered_files.iter().filter_map(|file| file.path.clone()).collect());
        let any = ctx.input(|input| !input.raw.hovered_files.is_empty());
        if !any {
            return;
        }
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let busy = self.guest() || self.recording.is_some() || self.task.is_some();
        let (title, detail, ok) = if busy {
            (lang.tr("drop.busy").to_owned(), String::new(), false)
        } else if hovered.is_empty() {
            (lang.tr("drop.title").to_owned(), String::new(), true)
        } else {
            match self.drop_plan(&hovered) {
                Some((key, path, subtitles)) => {
                    let name = |path: &Path| path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                    let mut detail = name(&path);
                    if let Some(subtitles) = &subtitles {
                        detail = format!("{detail} + {}", name(subtitles));
                    }
                    (lang.tr(key).to_owned(), detail, true)
                }
                None => (lang.tr("drop.unsupported").to_owned(), String::new(), false),
            }
        };
        let screen = ctx.content_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop-overlay")));
        painter.rect_filled(screen, 0, Color32::from_black_alpha(150));
        let card = Rect::from_center_size(screen.center(), Vec2::new(460.0_f32.min(screen.width() - 40.0), 150.0));
        let accent = if ok { palette.accent } else { palette.warning };
        painter.rect(card, 16, palette.panel, Stroke::new(2.0, accent), egui::StrokeKind::Inside);
        painter.text(card.center_top() + Vec2::new(0.0, 38.0), egui::Align2::CENTER_CENTER, if ok { "⬇" } else { "⚠" }, FontId::proportional(28.0), accent);
        painter.text(card.center() + Vec2::new(0.0, 8.0), egui::Align2::CENTER_CENTER, title, layout::bold(16.0), palette.text);
        if !detail.is_empty() {
            let galley = painter.layout(detail, FontId::proportional(12.0), palette.secondary, card.width() - 40.0);
            painter.galley(Pos2::new(card.center().x - galley.size().x / 2.0, card.center().y + 30.0), galley, palette.secondary);
        }
        ctx.request_repaint();
    }

    fn open_files(&mut self, path: PathBuf, subtitles: Option<PathBuf>) {
        if self.guest() || self.recording.is_some() || self.task.is_some() {
            return;
        }
        self.launching = false;
        let store = self.store.clone();
        let ext = archive::extension(&path).unwrap_or_default();
        if matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt") {
            self.import_subtitles(&path);
            return;
        }
        let cancel = self.begin("Importing scene");
        let (tx, ctx) = (self.events.clone(), self.ctx.clone());
        let acceleration = self.prefs.acceleration;
        self.job(move || {
            let progress = |value: f32| {
                ensure!(!cancel.load(Ordering::Relaxed), "Import canceled");
                let _ = tx.send(Event::Progress(value));
                ctx.request_repaint();
                Ok(())
            };
            Event::NewScene((|| {
                let mut scene = match ext.as_str() {
                    "dubline" => archive::open(&path, &store)?,
                    "zip" => voxalike::import(&path, &store)?,
                    ext if archive::VIDEO_EXTENSIONS.contains(&ext) => {
                        let info = media::probe(&path)?;
                        let mut scene = Scene::new(
                            path.file_stem()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                        );
                        // Large videos get a light working copy; exports keep the original.
                        if fs::metadata(&path)?.len() > WORKING_COPY_ABOVE {
                            scene.media.video = Some(working_video(&store, &path, info, acceleration, &progress)?);
                            scene.media.original_video = Some(store.add(&path, false)?);
                            scene.media.original_video_name =
                                path.file_name().map(|name| name.to_string_lossy().chars().take(200).collect());
                        } else {
                            scene.media.video = Some(store.add(&path, false)?);
                        }
                        scene.media.video_has_audio = Some(info.has_audio);
                        scene.media.audio_tracks = extract_audio_tracks(&store, &path)?;
                        // Subtitles dropped with the video, or those an MKV carries
                        // (`error.noEmbeddedSubtitles`).
                        let embedded = if let Some(path) = &subtitles {
                            Some(read_subtitles(path)?)
                        } else if ext == "mkv" {
                            match crate::mkv::embedded_subtitles(&path).unwrap_or(None) {
                                Some((text, format)) => Some(subtitles::parse(&text, format)?),
                                None => None,
                            }
                        } else {
                            None
                        };
                        if let Some(lines) = embedded {
                            for (index, mut line) in lines.into_iter().enumerate() {
                                ensure!(line.end <= info.duration + 0.25, "A subtitle extends past the scene video");
                                line.id = index as u64 + 1;
                                if !scene.roles.contains(&line.character) {
                                    scene.roles.push(line.character.clone());
                                }
                                scene.lines.push(line);
                            }
                        }
                        if scene.roles.is_empty() {
                            scene.roles.push("Character".into());
                        }
                        scene
                    }
                    _ => anyhow::bail!("Choose a video, .dubline project, or Voxalike ZIP"),
                };
                if let Some(video) = &scene.media.video {
                    let info = media::probe(&store.path(video)?)?;
                    ensure!(
                        scene
                            .lines
                            .iter()
                            .all(|line| line.end <= info.duration + 0.25),
                        "A subtitle extends past the scene video"
                    );
                    if scene.media.video_has_audio.is_none() {
                        scene.media.video_has_audio = Some(info.has_audio);
                    }
                }
                Ok(scene)
            })())
        });
    }

    fn subtitles(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Subtitles", &["srt", "ass", "ssa", "vtt"])
            .pick_file()
        else {
            return;
        };
        self.import_subtitles(&path);
    }

    fn import_subtitles(&mut self, path: &Path) {
        let result = read_subtitles(path);
        match result {
            Ok(lines) => {
                let duration = self.info.map(|info| info.duration);
                self.edit_scene(|scene| {
                    let mut next_id = scene.next_id();
                    if scene.lines.is_empty() && scene.roles == ["Character"] {
                        scene.roles.clear();
                    }
                    for mut line in lines {
                        ensure!(
                            duration.is_none_or(|duration| line.end <= duration + 0.25),
                            "A subtitle extends past the scene video"
                        );
                        if !scene.roles.contains(&line.character) {
                            scene.roles.push(line.character.clone());
                        }
                        line.id = next_id;
                        next_id += 1;
                        scene.lines.push(line);
                    }
                    Ok(())
                });
            }
            Err(error) => self.failure(error),
        }
    }

    fn begin(&mut self, description: &str) -> Arc<AtomicBool> {
        let cancel = Arc::new(AtomicBool::new(false));
        self.task = Some(RenderTask {
            description: description.into(),
            progress: 0.0,
            cancel: cancel.clone(),
        });
        cancel
    }

    fn save_project(&mut self) {
        self.save_project_checked(false);
    }

    /// Saves the project; a host first waits for participants whose changes are in flight.
    pub(in crate::studio) fn save_project_checked(&mut self, force: bool) {
        if self.host.is_some() && !force {
            let lang = self.prefs.locale;
            let busy: Vec<String> = self
                .remote_presence
                .iter()
                .filter_map(|(name, presence)| presence.busy.as_ref().map(|reason| format!("{name}: {}", lang.tr(&format!("snapshot.reason.{reason}")))))
                .collect();
            if !busy.is_empty() {
                let mut prompt = prompt::Prompt::confirm(
                    format!("{}\n\n{}", lang.tr("snapshot.notReady"), busy.join("\n")),
                    prompt::PromptAction::SaveAnyway,
                );
                prompt.confirm_key = "snapshot.force";
                prompt.cancel_key = "snapshot.cancel";
                prompt.third = Some("snapshot.retry");
                self.ask(prompt);
                return;
            }
        }
        let Some(path) = rfd::FileDialog::new()
            .set_file_name("Scene.dubline")
            .add_filter("Dubline project", &["dubline"])
            .save_file()
        else {
            return;
        };
        let (scene, store) = (self.scene.clone(), self.store.clone());
        self.begin("Saving project");
        self.job(move || {
            Event::Operation(
                archive::save(&path, &scene, &store).map(|()| format!("Saved {}", path.display())),
            )
        });
    }

    fn export_subtitles(&mut self, format: Format) {
        let ext = format.extension();
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(format!("Subtitles.{ext}"))
            .add_filter("Subtitles", &[ext])
            .save_file()
        else {
            return;
        };
        match subtitles::serialize(&self.scene.lines, format).and_then(|text| {
            archive::atomic_write(&path, |file| Ok(file.write_all(text.as_bytes())?))
        }) {
            Ok(()) => self.status(format!("Saved {}", path.display())),
            Err(error) => self.failure(error),
        }
    }

    fn export_pack(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_file_name("Voxalike.zip")
            .add_filter("Voxalike", &["zip"])
            .save_file()
        else {
            return;
        };
        let (scene, store) = (self.scene.clone(), self.store.clone());
        self.begin("Exporting Voxalike pack");
        self.job(move || {
            Event::Operation(
                voxalike::export(&path, &store, &scene)
                    .map(|()| format!("Saved {}", path.display())),
            )
        });
    }

    fn export_media(&mut self, video: Option<VideoExport>, stems: bool, selected: bool) {
        // `blind.exportConfirm`: takes hidden by Blind Mode join the export only on request.
        let hidden = self
            .scene
            .lines
            .iter()
            .filter(|line| line.take.asset.is_some() && !self.can_hear(line, &line.take))
            .count();
        if hidden > 0 {
            let lang = self.prefs.locale;
            self.ask(prompt::Prompt::confirm(
                lang.tf("blind.exportConfirm", &[("n", &hidden)]),
                prompt::PromptAction::ExportBlind(video, stems, selected),
            ));
            return;
        }
        self.export_media_with(video, stems, selected, true);
    }

    pub(in crate::studio) fn export_media_with(&mut self, video: Option<VideoExport>, stems: bool, selected: bool, include_hidden: bool) {
        let (ext, label) = if video.is_some() {
            ("mp4", "Video")
        } else if stems {
            ("zip", "Character stems")
        } else {
            ("wav", "Audio mix")
        };
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(format!("{label}.{ext}"))
            .add_filter(label, &[ext])
            .save_file()
        else {
            return;
        };
        let duration = self.duration();
        let (from, to) = if selected {
            self.range.unwrap_or((0.0, duration))
        } else {
            (0.0, duration)
        };
        let scene = if include_hidden {
            self.scene.clone()
        } else {
            self.listening_scene()
        };
        let store = self.store.clone();
        let cache = self.mix_cache.clone();
        let acceleration = self.prefs.acceleration;
        let cancel = self.begin(&format!("Exporting {label}"));
        let (tx, ctx) = (self.events.clone(), self.ctx.clone());
        self.job(move || {
            let progress = |progress: f32| {
                ensure!(!cancel.load(Ordering::Relaxed), "Export canceled");
                let _ = tx.send(Event::Progress(progress));
                ctx.request_repaint();
                Ok(())
            };
            let result = (|| {
                if stems {
                    export_stems(&path, &scene, &store, &cache, duration, progress)?;
                } else {
                    let mut mixer = Mixer::prepare_cached(&scene, &store, None, None, &cache)?;
                    if let Some(video) = video {
                        let asset = if video.quality == VideoQuality::Original {
                            scene
                                .media
                                .original_video
                                .as_deref()
                                .or(scene.media.video.as_deref())
                        } else {
                            scene.media.video.as_deref()
                        }
                        .context("Import scene video first")?;
                        let source = store.path(asset)?;
                        let info = media::probe(&source)?;
                        media::export(
                            &path,
                            &source,
                            &mut mixer,
                            video.options(info, from, to, selected, acceleration),
                            progress,
                        )?;
                    } else {
                        archive::atomic_write(&path, |file| {
                            mixer.output_wav(file, from, to, progress)
                        })?;
                    }
                }
                Ok(format!("Saved {}", path.display()))
            })();
            match video {
                Some(options) => Event::VideoExported(result, options.signal),
                None => Event::Operation(result),
            }
        });
    }

    fn stop(&mut self) {
        self.play_serial += 1;
        self.playback = None;
        self.playback_pending = false;
    }

    fn invalidate_mix(&mut self) {
        self.prepared = None;
        if self.playback_pending {
            self.stop();
        }
    }

    fn queue_play(
        &mut self,
        from: f64,
        until: f64,
        update: bool,
        setup: impl FnOnce() -> Result<Mixer> + Send + 'static,
    ) {
        self.stop();
        self.playback_pending = true;
        let serial = self.play_serial;
        self.job_or(move || Event::Output(serial, setup(), from, until, update), move |error| Event::Output(serial, Err(error), from, until, update));
    }

    /// Where playback starts and stops: the selected range or the playhead to the end.
    fn play_span(&self) -> (f64, f64) {
        self
            .range
            .map(|(start, end)| {
                (
                    if (start..end).contains(&self.position) {
                        self.position
                    } else {
                        start
                    },
                    end,
                )
            })
            .unwrap_or((
                if self.position < self.duration() {
                    self.position
                } else {
                    0.0
                },
                self.duration(),
            ))
    }

    fn play(&mut self) {
        let (from, until) = self.play_span();
        if let Some(mixer) = self.prepared.clone() {
            self.stop();
            match Output::start_at(mixer, from, until, &self.prefs.output, self.rate) {
                Ok(output) => {
                    output.set_volume(if self.muted { 0.0 } else { self.prefs.monitor_volume });
                    self.playback = Some(Playback {
                        output,
                        start: from,
                        until,
                        update_position: true,
                    })
                }
                Err(error) => self.failure(error),
            }
        } else {
            let (scene, store, monitor, cache) = (
                self.listening_scene(),
                self.store.clone(),
                self.monitor.clone(),
                self.mix_cache.clone(),
            );
            self.queue_play(from, until, true, move || {
                Mixer::prepare_cached(&scene, &store, monitor.as_ref(), None, &cache)
            });
        }
    }

    fn reference(&mut self, line: &Line) {
        let (store, cache) = (self.store.clone(), self.mix_cache.clone());
        if let Some(asset) = &line.reference {
            let asset = asset.clone();
            self.queue_play(
                0.0,
                (line.end - line.start + 0.5).max(0.5),
                false,
                move || Mixer::reference_cached(&store.path(&asset)?, 0.0, &cache),
            );
            return;
        }
        let Some((asset, offset)) = self
            .scene
            .original_audio()
            .map(|asset| (asset, self.scene.mix.original.offset))
            .or_else(|| {
                self.scene
                    .backing_audio()
                    .map(|asset| (asset, self.scene.mix.backing.offset))
            })
        else {
            self.status("No original/reference audio");
            return;
        };
        let asset = asset.to_owned();
        let end = (line.end + 0.5).min(self.duration());
        self.queue_play((line.start - 0.5).max(0.0), end, false, move || {
            Mixer::reference_cached(&store.path(&asset)?, offset, &cache)
        });
    }

    fn can_hear(&self, line: &Line, take: &Take) -> bool {
        let author = take
            .recorded_by
            .as_deref()
            .or(line.claimed_by.as_deref())
            .or(self
                .scene
                .role_claims
                .get(&line.character)
                .map(String::as_str));
        // `canHearLine`: Blind Mode hides other people's takes until a reveal.
        self.local()
            || author.is_none_or(|name| name == self.prefs.name)
            || take.blind_revealed
            || (!self.scene.blind_mode
                && !take.hidden
                && !author.is_some_and(|name| self.scene.blind_players.iter().any(|player| player == name)))
    }

    fn listening_scene(&self) -> Scene {
        let mut scene = self.scene.clone();
        for line in &mut scene.lines {
            if !self.can_hear(line, &line.take) {
                line.take.asset = None;
            }
        }
        scene
    }

    fn audition(&mut self, line: Line, take: Take) {
        if !self.can_hear(&line, &take) {
            self.status(self.prefs.locale.choose((
                "This take is hidden",
                "Этот дубль скрыт",
                "Цей дубль приховано",
            )));
            return;
        }
        let (scene, store, cache) = (self.scene.clone(), self.store.clone(), self.mix_cache.clone());
        let length = take.duration.unwrap_or(line.end - line.start).max(0.1) + 1.0;
        self.queue_play(0.0, length, false, move || {
            Mixer::take_cached(&scene, &store, &line, &take, &cache)
        });
    }

    fn toggle_play(&mut self) {
        if self.watching() && self.host.is_none() {
            return;
        }
        if self.recording.is_some() {
            self.stop_recording();
            return;
        }
        if self.playback.is_some() || self.playback_pending {
            self.stop();
        } else {
            self.play();
        }
    }

    fn select(&mut self, id: u64, multiple: bool) {
        if !multiple {
            self.selected.clear();
        }
        if !self.selected.insert(id) && multiple {
            self.selected.remove(&id);
        }
        if let Some(line) = self.scene.lines.iter().find(|line| line.id == id) {
            self.draft = Some(line.clone());
            self.draft_base = self.draft.clone();
            self.selected_role = Some(line.character.clone());
        }
    }

    /// Moves the playhead; playback continues from the new position, as in the original.
    fn seek(&mut self, time: f64) {
        if self.recording.is_some() {
            return;
        }
        // Playback of the current mix moves on the open device: no gap from reopening it.
        let live = self.prepared.is_some()
            && self.playback.as_ref().is_some_and(|playback| playback.update_position);
        if live {
            self.position = time.clamp(0.0, self.duration());
            self.preview.request(self.position);
            let (from, until) = self.play_span();
            if let Some(playback) = &mut self.playback {
                playback.output.seek(from, until);
                playback.start = from;
                playback.until = until;
            }
            return;
        }
        let resume = self.playback.as_ref().is_some_and(|playback| playback.update_position)
            || self.playback_pending;
        self.stop();
        self.position = time.clamp(0.0, self.duration());
        self.preview.request(self.position);
        if resume {
            self.play();
        }
    }

    /// Applies the room-wide pause and watch-together signals of a snapshot.
    fn apply_signals(&mut self, signals: crate::room::Signals) {
        if self.pause_serial.is_some_and(|serial| serial != signals.pause) {
            self.recording = None;
            self.stop();
        }
        self.pause_serial = Some(signals.pause);
        let seen = self.notice_serial;
        for notice in signals.notices.iter().filter(|notice| seen.is_some_and(|seen| notice.serial > seen)) {
            if notice.to == self.prefs.name {
                let (role, number) = self
                    .scene
                    .lines
                    .iter()
                    .find(|line| line.id == notice.line)
                    .map(|line| (line.character.clone(), self.line_numbers().get(&line.id).copied().unwrap_or(0)))
                    .unwrap_or_default();
                let text = self.prefs.locale.tf(
                    "retake.notice",
                    &[("by", &notice.by), ("id", &number), ("role", &role), ("comment", &notice.comment)],
                );
                self.overlays.toast_action(text, self.prefs.locale.tr("retake.open").into(), notice.line);
            }
        }
        self.notice_serial = Some(signals.notices.last().map_or(0, |notice| notice.serial).max(seen.unwrap_or(0)));
        self.live = signals.recording.clone();
        self.peers = signals.peers.clone();
        self.banned = signals.banned;
        let previous = self.watch.as_ref().map(|watch| watch.serial);
        match &signals.watch {
            Some(watch) if previous != Some(watch.serial) => {
                self.watch_left = false;
                self.watch_started = None;
                self.recording = None;
                self.stop();
                self.position = watch.position.clamp(0.0, self.duration());
                self.preview.request(self.position);
            }
            None if previous.is_some() => {
                if !self.watch_left {
                    self.stop();
                }
                self.watch_left = false;
                self.watch_started = None;
            }
            _ => {}
        }
        self.watch = signals.watch;
    }

    /// Follows the host's screening: countdown, synchronized start and drift correction.
    fn follow_watch(&mut self, ctx: &Context) {
        let Some(watch) = self.watch.clone() else {
            return;
        };
        if self.watch_left {
            return;
        }
        let now = self.host_now();
        if now < watch.at {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        let host = self.host.is_some();
        if host && self.watch_started == Some(watch.serial) {
            return;
        }
        let expected = (watch.position
            + if watch.playing {
                (now - watch.at) as f64 / 1000.0 * watch.rate
            } else {
                0.0
            })
        .min(self.duration());
        if self.rate != watch.rate {
            self.rate = watch.rate;
            self.stop();
        }
        let playing = self.playback.is_some() || self.playback_pending;
        if watch.playing {
            if !playing {
                self.position = expected;
                self.play();
            } else if !self.playback_pending && (self.position - expected).abs() > 0.75 {
                self.seek(expected);
            }
        } else if playing {
            self.stop();
            self.position = expected;
            self.preview.request(expected);
        }
        self.watch_started = Some(watch.serial);
    }

    fn start_recording(&mut self) {
        if self.recording.is_some() {
            self.stop_recording();
            return;
        }
        if self.scene.editor_mode == "edit" {
            self.status(self.prefs.locale.t("Switch to Dub mode to record"));
            return;
        }
        let Some(line) = self
            .draft
            .as_ref()
            .and_then(|draft| self.scene.lines.iter().find(|line| line.id == draft.id))
            .cloned()
        else {
            self.status("Select a line to record");
            return;
        };
        let owner = line
            .claimed_by
            .as_ref()
            .or_else(|| self.scene.role_claims.get(&line.character));
        if self.guest() && owner != Some(&self.prefs.name) {
            self.status("Claim the role or line first");
            return;
        }
        self.stop();
        match Capture::start(&self.store, &self.prefs.input, self.prefs.mic_gain) {
            Ok((key, input)) => {
                let preroll = if self.prefs.adr_cues {
                    self.prefs.preroll.max(3.0)
                } else {
                    self.prefs.preroll
                };
                let start = (line.start - preroll).max(0.0);
                let clock = Instant::now();
                self.position = start;
                if self.prefs.adr_cues && self.prefs.adr_volume > 0.0 && line.start - start >= 0.25
                {
                    let output = self.prefs.output.clone();
                    let cue_len = line.start - start;
                    let volume = self.prefs.adr_volume;
                    // Native callback playback is opened on its own thread because cpal streams
                    // are thread-local. Capture uses the independent input clock.
                    std::thread::spawn(move || {
                        let _ = play_cues(&output, cue_len, volume);
                    });
                }
                // What the recording is for, so that a crash in the middle can still place it.
                let note = serde_json::json!({
                    "line": line.id,
                    "previous": line.take.id,
                    "start": start,
                    "author": self.prefs.name,
                    "caption": line.caption,
                    "character": line.character,
                    "guest": self.guest(),
                    "scene": if self.guest() { self.room_sessions.1.clone() } else { self.prefs.active_scene.clone() },
                    "invite": if self.guest() { self.invite_input.trim().to_owned() } else { String::new() },
                });
                if let Ok(path) = audio::partial_note(&self.store, &key) {
                    let _ = fs::write(path, note.to_string());
                }
                self.recording = Some(Recording {
                    key,
                    input,
                    line: line.id,
                    previous: line.take.id,
                    start,
                    stop: (line.end + 0.25).min(self.duration()),
                    clock,
                });
                self.status("Recording");
            }
            Err(error) => self.failure(error),
        }
    }

    fn stop_recording(&mut self) {
        let Some(recording) = self.recording.take() else {
            return;
        };
        let note = audio::partial_note(&self.store, &recording.key).ok();
        match recording.input.finish(
            recording.key,
            &self.store,
            &self.prefs.name,
            recording.start,
            recording.clock,
        ) {
            Ok((mut take, partial)) => {
                if let Some(note) = note {
                    let _ = fs::remove_file(note);
                }
                take.upload_id = Some(Uuid::new_v4().to_string());
                if !self.prefs.check_recordings {
                    take.quality = None;
                }
                let (line, previous) = (recording.line, recording.previous);
                if self.guest.is_some() {
                    let entry = self.pending_entry(line, previous, take, None);
                    if let Err(error) = self.pending.push(entry, self.upload_in_flight.as_deref()) {
                        self.failure(error.context("The take could not be kept for sending"));
                    }
                    self.send_pending(true);
                } else {
                    match self.place_take(line, previous.clone(), take.clone()) {
                        Ok(()) => self.status(if partial {
                            "Saved captured audio with a device interruption"
                        } else {
                            "Take saved"
                        }),
                        // Never drop a recording: it waits in the unsent takes.
                        Err(error) => self.keep_unplaced(line, previous, take, &error),
                    }
                }
                self.draft = self
                    .scene
                    .lines
                    .iter()
                    .find(|row| row.id == line)
                    .cloned();
            }
            Err(error) => self.failure(error),
        }
    }

    /// Installs a take recorded here on `line` of the local or hosted scene.
    fn place_take(&mut self, line: u64, previous: Option<String>, take: Take) -> Result<()> {
        if let Some(host) = &self.host {
            // Through the room, whatever its revision: guests move it all the time.
            host.install_take(line, previous.as_deref(), take)?;
            let snapshot = host.snapshot();
            self.take_snapshot(snapshot);
            return Ok(());
        }
        let mut scene = self.scene.clone();
        let row = scene
            .lines
            .iter_mut()
            .find(|row| row.id == line)
            .context("Line was deleted")?;
        ensure!(row.take.id == previous, "The active take changed during recording");
        let mut take = take;
        model::preserve_take_mix(&row.take, &mut take);
        row.install_take(take)?;
        self.set_scene(scene, true)
    }

    /// A pending-take record for a take of `line` in the room or scene open now.
    fn pending_entry(&self, line: u64, previous: Option<String>, take: Take, held: Option<String>) -> crate::recovery::PendingTake {
        let row = self.scene.lines.iter().find(|row| row.id == line);
        let upload_id = take.upload_id.clone().filter(|id| Uuid::parse_str(id).is_ok()).unwrap_or_else(|| Uuid::new_v4().to_string());
        crate::recovery::PendingTake {
            upload_id: upload_id.clone(),
            scene: if self.guest() { self.room_sessions.1.clone() } else { self.prefs.active_scene.clone() },
            invite: if self.guest() { self.invite_input.trim().to_owned() } else { String::new() },
            line,
            previous,
            take: Take { upload_id: Some(upload_id), ..take },
            recorded_at: model::timestamp_ms(),
            caption: row.map(|row| row.caption.clone()).unwrap_or_default(),
            character: row.map(|row| row.character.clone()).unwrap_or_default(),
            held,
        }
    }

    /// Keeps a take that could not be installed among the unsent takes.
    fn keep_unplaced(&mut self, line: u64, previous: Option<String>, take: Take, error: &anyhow::Error) {
        let reason = format!("{error:#}");
        let entry = self.pending_entry(line, previous, take, Some(reason.clone()));
        let _ = self.pending.push(entry, None);
        let lang = self.prefs.locale;
        self.failure(anyhow::anyhow!(lang.tf("unsent.kept", &[("reason", &reason)])));
    }

    /// Sends the oldest unsent take of this room, one at a time (`now`: without waiting for
    /// the retry interval).
    fn send_pending(&mut self, now: bool) {
        let Some(guest) = self.guest.clone() else { return };
        if self.upload_in_flight.is_some()
            || self.recording.is_some()
            || self.scene.editor_mode == "edit"
            || (!now && self.last_upload.elapsed() < Duration::from_secs(5))
        {
            return;
        }
        let Some(mut entry) = self.pending.next(self.room_sessions.1.as_deref(), &self.invite_input).cloned() else {
            return;
        };
        // A take recorded over this guest's own earlier take of the line follows it once the
        // room has installed that one.
        if let Some(row) = self.scene.lines.iter().find(|row| row.id == entry.line)
            && let Some(sent) = row.take.upload_id.as_ref()
            && *sent != entry.upload_id
            && self.delivered.iter().any(|(id, line, previous)| id == sent && *line == entry.line && *previous == entry.previous)
        {
            entry.previous = row.take.id.clone();
            let previous = entry.previous.clone();
            let _ = self.pending.update(&entry.upload_id, |item| item.previous = previous);
        }
        self.upload_in_flight = Some(entry.upload_id.clone());
        self.last_upload = Instant::now();
        let store = self.store.clone();
        let (id, failed) = (entry.upload_id.clone(), entry.upload_id.clone());
        self.job_or(
            move || Event::Uploaded(id, guest.upload(&store, entry.line, entry.previous, entry.take)),
            move |error| Event::Uploaded(failed, Err(error)),
        );
    }

    fn poll(&mut self) {
        // Notice a storage folder that went away (unplugged drive, offline share) before an
        // import or a recording runs into it.
        let chosen = self.prefs.workspace.as_deref().is_none_or(|path| path == self.store.root());
        if chosen && !self.workspace_moving && self.storage_checked.elapsed() > Duration::from_secs(10) {
            self.storage_checked = Instant::now();
            let root = self.store.root().to_path_buf();
            self.job_or(
                move || Event::Storage(workspace::check_writable(&root).err().map(|error| format!("{error:#}"))),
                |error| Event::Storage(Some(format!("{error:#}"))),
            );
        }
        // Edit mode holds a finished take locally until the room is back in Dub mode.
        let held = self.scene.editor_mode == "edit";
        if held && self.guest() && self.room_has_unsent() && self.upload_failures == 0 {
            self.upload_failures = 1;
            self.overlays.toast(self.prefs.locale.tr("toast.takeQueued"));
        }
        self.send_pending(false);
        if let Some(snapshot) = self
            .host
            .as_ref()
            .and_then(|host| host.since(self.host_revision))
        {
            self.take_snapshot(snapshot);
        }
        if !self.edit_queue.is_empty() {
            self.flush_edits();
            self.ctx.request_repaint_after(Duration::from_millis(500));
        }
        let own = self.own_presence();
        if let Some(host) = &self.host {
            self.remote_presence = host.presence(Some(own.clone()));
            self.peers = host.peers();
            if self.sessions_published.elapsed() > Duration::from_secs(5) {
                self.sessions_published = Instant::now();
                self.prefs.room_identity_used = model::timestamp_ms();
                // The list is kept current in memory as scenes are saved.
                let mut entries = self.library_entries.clone();
                entries.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.id.cmp(&b.id)));
                host.set_sessions(entries, self.prefs.active_scene.clone());
            }
        }
        *self.poll_presence.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = own.clone();
        // Guests keep a live session that pushes room updates; they poll only hosts without.
        if let Some(guest) = self.guest.clone()
            && self.room_link.is_none()
            && !self.live_refused
            && !self.guest_pending
        {
            let (store, events, ctx) = (self.store.clone(), self.events.clone(), self.ctx.clone());
            self.room_link = Some(live::Live::start(&guest, store, self.guest_generation, events, ctx));
        }
        if let Some(live) = &self.room_link {
            live.set_presence(own);
            live.set_activity(self.download.map(|fraction| (fraction * 100.0) as u8));
            // Offer the media this guest holds to the others (refreshed while the room runs).
            if let (Some(server), Some(guest)) = (&self.peer_server, &self.guest)
                && self.peer_announced.elapsed() > Duration::from_secs(20)
            {
                self.peer_announced = Instant::now();
                let assets: Vec<String> = self
                    .scene
                    .asset_refs()
                    .into_iter()
                    .filter(|name| self.scene.media.original_video.as_deref() != Some(*name))
                    .map(str::to_owned)
                    .collect();
                let (offer, guest, store) = (server.offer(), guest.clone(), self.store.clone());
                std::thread::spawn(move || guest.announce(offer.share(&store, assets)));
            }
            return;
        }
        // Guests poll in the background and wake the window only when something it shows
        // changed (or every few seconds for the ping and the host clock).
        if let Some(guest) = self.guest.clone()
            && !self.guest_pending
        {
            self.guest_pending = true;
            let fast = self.scene.editor_mode == "edit";
            let delay = guest_interval(fast, &self.remote_presence).saturating_sub(self.last_poll.elapsed());
            let (generation, revision, store) = (
                self.guest_generation,
                self.guest_revision,
                self.store.clone(),
            );
            let (ping, activity) = (self.ping, self.download.map(|fraction| (fraction * 100.0) as u8));
            let (events, ctx) = (self.events.clone(), self.ctx.clone());
            let (known_presence, known_peers) = (self.remote_presence.clone(), self.peers.clone());
            let inputs = self.poll_presence.clone();
            // Offer the media this guest holds to the others (refreshed while the room runs).
            let offer = self.peer_server.as_ref().filter(|_| self.peer_announced.elapsed() > Duration::from_secs(20)).map(|server| {
                let assets: Vec<String> = self
                    .scene
                    .asset_refs()
                    .into_iter()
                    .filter(|name| self.scene.media.original_video.as_deref() != Some(*name))
                    .map(str::to_owned)
                    .collect();
                (server.offer(), assets)
            });
            if offer.is_some() {
                self.peer_announced = Instant::now();
            }
            self.job_or(move || {
                Event::GuestSnapshot(
                    generation,
                    (|| {
                        std::thread::sleep(delay);
                        let mut peer = offer.map(|(offer, assets)| offer.share(&store, assets));
                        let mut ping = ping;
                        let patience = Instant::now() + Duration::from_secs(3);
                        loop {
                            let started = Instant::now();
                            let own = inputs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                            let answer = guest.poll_full(revision, ping, activity, Some(own), peer.take())?;
                            let rtt = started.elapsed().as_millis().min(60_000) as u32;
                            let shown = |peers: &BTreeMap<String, crate::room::PeerStatus>| -> Vec<(String, Option<u8>)> {
                                peers.iter().map(|(name, status)| (name.clone(), status.activity)).collect()
                            };
                            let changed = answer.snapshot.is_some()
                                || answer.presence != known_presence
                                || (!answer.peers.is_empty() && shown(&answer.peers) != shown(&known_peers))
                                || Instant::now() >= patience;
                            if !changed {
                                ping = Some(rtt);
                                std::thread::sleep(guest_interval(fast, &answer.presence).saturating_sub(started.elapsed()));
                                continue;
                            }
                            if let Some(snapshot) = &answer.snapshot {
                                let report = |fraction: f32| {
                                    let _ = events.send(Event::Download(Some(fraction)));
                                    ctx.request_repaint();
                                };
                                let result = guest.sync_progress(&store, &snapshot.scene, &report);
                                let _ = events.send(Event::Download(None));
                                result?;
                            }
                            return Ok((answer, rtt));
                        }
                    })(),
                )
            }, move |error| Event::GuestSnapshot(generation, Err(error)));
        }
    }

    fn process_events(&mut self) {
        while let Ok(event) = self.queue.try_recv() {
            match event {
                Event::NewScene(result) => {
                    self.task = None;
                    self.dialogs.saved_packs = None;
                    match result.and_then(|scene| {
                        self.switch_document(Uuid::new_v4().to_string(), scene, Vec::new())
                    }) {
                        Ok(()) => {
                            self.selected.clear();
                            self.selected_role = None;
                            self.draft = None;
                            self.draft_base = None;
                            self.status("Scene loaded");
                            if std::mem::take(&mut self.launch_after_open) && self.host.is_none() {
                                self.start_host();
                            }
                        }
                        Err(error) => self.failure(error),
                    }
                }
                Event::LocalVideo(result) => {
                    self.task = None;
                    match result {
                        Ok(path) => self.set_local_video(Some(path)),
                        Err(error) => self.failure(error),
                    }
                }
                Event::VideoExported(result, signal) => {
                    self.task = None;
                    match result {
                        Ok(message) => {
                            if signal {
                                let output = self.prefs.output.clone();
                                std::thread::spawn(move || {
                                    let _ = play_cues(&output, 0.4, 0.3);
                                });
                            }
                            self.status(message);
                        }
                        Err(error) => self.failure(error),
                    }
                }
                Event::Output(serial, result, from, until, update)
                    if serial == self.play_serial =>
                {
                    self.playback_pending = false;
                    let output = result.and_then(|mixer| {
                        if update {
                            self.prepared = Some(mixer.clone());
                        }
                        Output::start_at(mixer, from, until, &self.prefs.output, if update { self.rate } else { 1.0 })
                    });
                    match output {
                        Ok(output) => {
                            output.set_volume(if self.muted { 0.0 } else { self.prefs.monitor_volume });
                            self.playback = Some(Playback {
                                output,
                                start: from,
                                until,
                                update_position: update,
                            })
                        }
                        Err(error) => self.failure(error),
                    }
                }
                Event::Joined(result) => match result {
                    Ok((guest, snapshot)) => {
                        self.task = None;
                        self.launching = false;
                        self.guest = Some(guest);
                        self.room_link = None;
                        self.live_refused = false;
                        self.peer_server = crate::room::PeerServer::start(self.store.clone()).ok();
                        self.peer_announced = Instant::now() - Duration::from_secs(60);
                        self.guest_generation += 1;
                        let hidden = snapshot.scene.blind_players.contains(&self.prefs.name);
                        if !snapshot.version.is_empty() && snapshot.version != env!("CARGO_PKG_VERSION") {
                            let lang = self.prefs.locale;
                            self.overlays.toast(lang.tf(
                                "guestVersion.message",
                                &[("guest", &env!("CARGO_PKG_VERSION")), ("host", &snapshot.version)],
                            ));
                        }
                        self.take_snapshot(snapshot);
                        // Takes and edits left from an earlier visit to this scene go out now.
                        if self.room_has_unsent() {
                            self.upload_failures = 1;
                            self.last_upload = Instant::now() - Duration::from_secs(10);
                        }
                        self.restore_edit_queue();
                        if hidden != self.prefs.hide_my_takes {
                            self.edit_room(Edit::BlindPreference(self.prefs.hide_my_takes));
                        }
                        self.status("Connected to room");
                    }
                    Err(error) => {
                        self.task = None;
                        if self.launching {
                            let message = format!("{error:#}");
                            self.launch.error = if message.contains("Incompatible Dubline room protocol") {
                                let lang = self.prefs.locale;
                                let host = message.split("(host ").nth(1).and_then(|rest| rest.split(')').next()).unwrap_or("?");
                                format!(
                                    "{}. {}",
                                    lang.tr("guestVersion.title"),
                                    lang.tf("guestVersion.message", &[("guest", &env!("CARGO_PKG_VERSION")), ("host", &host)])
                                )
                            } else {
                                message
                            };
                        }
                        self.failure(error);
                    }
                },
                Event::GuestSnapshot(generation, result) if generation == self.guest_generation => {
                    self.guest_pending = false;
                    self.last_poll = Instant::now();
                    match result {
                        Ok((answer, rtt)) => {
                            let crate::room::PollAnswer { snapshot, time, presence, peers } = answer;
                            self.remote_presence = presence;
                            if self.offline > 0 {
                                self.offline = 0;
                                self.overlays.toast(self.prefs.locale.tr("conn.restored"));
                            }
                            // Host clock offset, assuming a symmetric round trip.
                            let local = crate::model::timestamp_ms() as i64;
                            let offset = time as i64 + i64::from(rtt / 2) - local;
                            self.clock_offset = if self.ping.is_none() { offset } else { (self.clock_offset * 3 + offset) / 4 };
                            self.ping = Some(rtt);
                            if let Some(snapshot) = snapshot {
                                self.take_snapshot(snapshot);
                            }
                            // Current status from hosts that send it outside the revision.
                            if !peers.is_empty() {
                                self.peers = peers;
                            }
                        }
                        Err(error) => {
                            let message = format!("{error:#}");
                            if message.contains(crate::room::REMOVED) {
                                self.removed = true;
                                self.leave_room();
                            } else if message.contains("session expired") && !self.invite_input.is_empty() {
                                // The host forgot this guest after a long outage: join again.
                                self.offline += 1;
                                self.rejoin();
                            } else {
                                self.offline += 1;
                                if self.offline == 3 {
                                    self.overlays.toast(self.prefs.locale.tr("conn.lost"));
                                }
                            }
                        }
                    }
                }
                Event::Live(generation, event) if generation == self.guest_generation => self.live_event(event),
                Event::MoveProgress(done, total) => {
                    if let Some(task) = &mut self.task {
                        task.progress = if total == 0 { 1.0 } else { done as f32 / total as f32 };
                        task.description = format!("storage.moving|{}|{}", done >> 20, total >> 20);
                    }
                }
                Event::Storage(problem) => {
                    if problem.is_some() && self.storage_problem.is_none() {
                        let lang = self.prefs.locale;
                        let message = problem.clone().unwrap_or_default();
                        self.overlays.toast(lang.tf("storage.error.unavailable", &[("message", &message)]));
                    }
                    let chosen = self.prefs.workspace.as_deref().is_none_or(|path| path == self.store.root());
                    if chosen {
                        self.storage_problem = problem;
                    }
                }
                Event::WorkspaceCopied(result) => {
                    self.workspace_moving = false;
                    self.task = None;
                    let lang = self.prefs.locale;
                    let old_root = self.store.root().to_path_buf();
                    match result.and_then(|path| {
                        let store = Store::new(path.clone())?;
                        let library = Library::open(&store)?;
                        let previous = self.prefs.workspace.replace(path);
                        self.prefs.pending_workspace = None;
                        if let Err(error) = self.save_prefs() {
                            self.prefs.workspace = previous;
                            return Err(error);
                        }
                        // Takes that reached the old folder during the copy move along too.
                        let leftovers = workspace::finish_move(&old_root, store.root());
                        if let Some(host) = &self.host {
                            host.set_store(store.clone());
                        }
                        if self.peer_server.is_some() {
                            self.peer_server = crate::room::PeerServer::start(store.clone()).ok();
                        }
                        self.store = store;
                        self.library = library;
                        self.install_saver();
                        self.storage_problem = None;
                        self.invalidate_mix();
                        self.reload_video();
                        Ok(leftovers)
                    }) {
                        Ok(leftovers) => {
                            if leftovers.is_empty() {
                                self.status(lang.t("Workspace moved"));
                            } else {
                                let paths: Vec<String> = leftovers.iter().take(3).map(|path| path.display().to_string()).collect();
                                self.overlays.toast(lang.tf("storage.leftovers", &[("paths", &paths.join(", "))]));
                            }
                        }
                        Err(error) => {
                            let message = format!("{error:#}");
                            match message.split(':').next().filter(|key| key.starts_with("storage.error.")) {
                                Some(key) => self.failure(anyhow::anyhow!(lang.tr(key))),
                                None => self.failure(anyhow::anyhow!(lang.tf("storage.error.io", &[("message", &message)]))),
                            }
                        }
                    }
                }
                Event::Operation(result) => {
                    self.task = None;
                    match result {
                        Ok(message) => self.status(message),
                        Err(error) => self.failure(error),
                    }
                }
                Event::Rejoined(generation, result) if generation == self.guest_generation => {
                    self.guest_pending = false;
                    match result {
                        Ok(guest) => {
                            self.guest = Some(guest);
                            self.guest_revision = 0;
                            self.room_link = None;
                        }
                        Err(error) => {
                            if format!("{error:#}").contains(crate::room::REMOVED) {
                                self.removed = true;
                                self.leave_room();
                            }
                        }
                    }
                }
                Event::Rejoined(..) | Event::Garbage(_) => {}
                Event::Download(fraction) => self.download = fraction,
                Event::FxPreview(serial, result) => self.fx_preview_ready(serial, result),
                Event::Tools(tools) => self.launch.tools = Some(tools),
                Event::UpdateReady(result) => {
                    self.task = None;
                    match result {
                        Ok(setup) => self.install_update(&setup),
                        Err(error) => self.failure(error),
                    }
                }
                Event::EditSent(id, result) => {
                    self.edit_in_flight = false;
                    match result {
                        Ok(()) => {
                            self.edit_retry = None;
                            if self.edit_queue.front().is_some_and(|(front, _)| *front == id) {
                                self.edit_queue.pop_front();
                                self.save_edit_queue();
                            }
                            self.status("Room updated");
                        }
                        // The host refused it: dropping it keeps the queue moving.
                        Err(error) if error.downcast_ref::<crate::room::Refused>().is_some() => {
                            if self.edit_queue.front().is_some_and(|(front, _)| *front == id) {
                                self.edit_queue.pop_front();
                                self.save_edit_queue();
                            }
                            self.failure(error);
                        }
                        Err(_) => self.edit_retry = Some(Instant::now() + Duration::from_secs(2)),
                    }
                    self.flush_edits();
                }
                Event::Uploaded(id, result) => {
                    if self.upload_in_flight.as_deref() == Some(id.as_str()) {
                        self.upload_in_flight = None;
                    }
                    let lang = self.prefs.locale;
                    match result {
                        Ok(()) => {
                            if self.upload_failures > 0 {
                                self.overlays.toast(lang.tr("toast.takeSent"));
                            } else {
                                self.status("Take uploaded");
                            }
                            self.upload_failures = 0;
                            if let Some(item) = self.pending.remove(&id) {
                                self.delivered.push((id, item.line, item.previous));
                                if self.delivered.len() > 64 {
                                    self.delivered.remove(0);
                                }
                            }
                            // The next take goes at once.
                            self.last_upload = Instant::now() - Duration::from_secs(10);
                        }
                        Err(error) => {
                            let message = format!("{error:#}");
                            // This guest's own earlier take of the line moved it: the take
                            // follows once the room's update arrives.
                            let own = message.contains("changed while you were recording")
                                && self.pending.get(&id).is_some_and(|item| {
                                    self.delivered.iter().any(|(_, line, previous)| *line == item.line && *previous == item.previous)
                                });
                            // Rejections by the room will not succeed on a retry: the take is
                            // kept, held, for the person to decide.
                            let permanent = !own
                                && ["changed while you were recording", "Claim this role", "Line is unavailable", "Invalid take", "Invalid recording", crate::room::REMOVED]
                                    .iter()
                                    .any(|reason| message.contains(reason));
                            if permanent {
                                self.overlays.toast(lang.tf("unsent.kept", &[("reason", &message)]));
                                let _ = self.pending.update(&id, |item| item.held = Some(message.clone()));
                                self.upload_failures = 0;
                            } else {
                                if self.upload_failures == 0 && !own {
                                    self.overlays.toast(lang.tr("toast.takeQueued"));
                                }
                                self.upload_failures += 1;
                            }
                        }
                    }
                }
                Event::Panicked(message, task) => {
                    // Release the task the failed job served, which would otherwise wait forever.
                    if task.is_some() && self.task.as_ref().map(|task| Arc::as_ptr(&task.cancel) as usize) == task {
                        self.task = None;
                        self.workspace_moving = false;
                    }
                    self.failure(anyhow::anyhow!(message));
                }
                Event::Release(version) => {
                    self.release = version.filter(|release| release.version != self.prefs.dismissed_update);
                }
                Event::Wave(key, result) => {
                    self.waves.states.insert(
                        key,
                        match result {
                            Ok(wave) => waves::WaveState::Ready(Arc::new(wave)),
                            Err(_) => waves::WaveState::Failed,
                        },
                    );
                }
                Event::Progress(progress) => {
                    if let Some(task) = &mut self.task {
                        task.progress = progress;
                    }
                }
                _ => {}
            }
        }
    }
}

/// How often a guest polls: faster in Edit mode with collaborators so cursors move smoothly.
fn guest_interval(edit: bool, others: &[(String, crate::room::Presence)]) -> Duration {
    Duration::from_millis(if edit && !others.is_empty() { 150 } else { 450 })
}

/// `dd.mm.yyyy hh:mm` in local time for a millisecond timestamp.
pub(crate) fn local_date(stamp: u64) -> String {
    let seconds = (stamp / 1000) as i64 + panels::local_offset();
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{day:02}.{month:02}.{year} {:02}:{:02}", time / 3600, time % 3600 / 60)
}

fn local_address() -> String {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .ok()
        .and_then(|socket| {
            socket.connect("192.0.2.1:9").ok()?;
            socket.local_addr().ok().map(|local| local.ip().to_string())
        })
        .unwrap_or_else(|| "127.0.0.1".into())
}

fn read_subtitles(path: &Path) -> Result<Vec<Line>> {
    let format =
        Format::from_extension(&archive::extension(path).context("Missing subtitle extension")?)?;
    ensure!(
        fs::metadata(path)?.len() <= 20 * 1024 * 1024,
        "Subtitle file is too large"
    );
    subtitles::parse(&fs::read_to_string(path)?, format)
}

fn play_cues(output: &str, length: f64, gain: f32) -> Result<()> {
    // The beeps are generated in memory and played directly.
    let samples = (0..(length * f64::from(audio::RATE)) as u64)
        .map(|i| {
            let t = i as f64 / f64::from(audio::RATE);
            let pulse = [3.0, 2.0, 1.0]
                .map(|before: f64| before.min(length))
                .iter()
                .map(|before| t - (length - before))
                .find(|phase| (0.0..0.065).contains(phase));
            let value = pulse
                .map(|p| {
                    (p as f32 * 880.0 * std::f32::consts::TAU).sin() * gain * (1.0 - p as f32 / 0.065)
                })
                .unwrap_or(0.0);
            [value, value]
        })
        .collect();
    let playback = Output::start(Mixer::samples(samples)?, 0.0, length, output)?;
    let deadline = Instant::now() + Duration::from_secs_f64(length + 1.0);
    while !playback.done() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}

fn export_stems(
    path: &Path,
    scene: &Scene,
    store: &Store,
    cache: &audio::MixCache,
    duration: f64,
    progress: impl Fn(f32) -> Result<()>,
) -> Result<()> {
    let roles: Vec<_> = scene
        .roles
        .iter()
        .filter(|role| {
            scene
                .lines
                .iter()
                .any(|line| &line.character == *role && line.take.asset.is_some())
        })
        .collect();
    ensure!(!roles.is_empty(), "No recorded roles to export");
    archive::atomic_write(path, |file| {
        let mut zip = zip::ZipWriter::new(file);
        for (index, role) in roles.iter().enumerate() {
            let mut temp = tempfile::tempfile()?;
            let mut mixer = Mixer::prepare_cached(scene, store, None, Some(role), cache)?;
            mixer.output_wav(&mut temp, 0.0, duration, |p| {
                progress((index as f32 + p) / roles.len() as f32)
            })?;
            let stem: String = role
                .chars()
                .filter(|&char| !char.is_control() && !"/\\:*?\"<>|".contains(char))
                .take(72)
                .collect();
            zip.start_file(
                format!("{:02} {}.wav", index + 1, stem.trim()),
                archive::options(true, temp.metadata()?.len()),
            )?;
            use std::io::{Seek, SeekFrom};
            temp.seek(SeekFrom::Start(0))?;
            std::io::copy(&mut temp, &mut zip)?;
        }
        zip.start_file("timeline.tsv", archive::options(true, 0))?;
        writeln!(zip, "line\trole\tstart\tend\ttake_start\tcaption")?;
        let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        for line in scene.lines.iter().filter(|line| line.take.asset.is_some()) {
            writeln!(
                zip,
                "{}\t{}\t{:.3}\t{:.3}\t{:.3}\t{}",
                line.id,
                quote(&line.character),
                line.start,
                line.end,
                line.take.audio_start.unwrap_or(line.start),
                quote(&line.caption)
            )?;
        }
        zip.finish()?;
        Ok(())
    })
}

impl eframe::App for Studio {
    fn on_exit(&mut self) {
        // Edits and preferences waiting for their delayed save reach the disk.
        self.save_pending(true);
    }

    fn logic(&mut self, ctx: &Context, frame: &mut eframe::Frame) {
        self.native_logic(ctx, frame);
        self.process_events();
        let dropped: Vec<PathBuf> = ctx.input(|input| {
            input.raw.dropped_files.iter().map(|file| file.path().to_owned()).collect()
        });
        if !dropped.is_empty() {
            self.open_dropped(dropped);
        }
        self.follow_watch(ctx);
        if let Some(request) = crate::desktop::incoming() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            if let Some(path) = request {
                self.open_path(path);
            }
        }
        // Closing with a take, export or save in progress asks first.
        if ctx.input(|input| input.viewport().close_requested()) && !self.close_confirmed {
            // Unsent takes and edits, and a scene the disk refused, count as unsaved work.
            let saved = self.persist().is_ok();
            let busy = self.recording.is_some()
                || self.room_has_unsent()
                || self.upload_in_flight.is_some()
                || !self.edit_queue.is_empty()
                || self.task.is_some()
                || !saved;
            if busy {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                let lang = self.prefs.locale;
                let mut reasons = Vec::new();
                if self.recording.is_some() || self.room_has_unsent() || self.upload_in_flight.is_some() || self.task.is_some() {
                    reasons.push(lang.tr("unload.pendingTakes").to_owned());
                }
                if !self.edit_queue.is_empty() {
                    reasons.push(lang.tf("unload.pendingEdits", &[("n", &self.edit_queue.len())]));
                }
                if !saved {
                    reasons.push(lang.tr("unload.saveFailed").to_owned());
                }
                let mut prompt = prompt::Prompt::confirm(
                    format!("{}\n\n{}", reasons.join("\n"), lang.choose(("Close Dubline anyway?", "Всё равно закрыть Dubline?", "Усе одно закрити Dubline?"))),
                    prompt::PromptAction::CloseAnyway,
                );
                prompt.danger = true;
                self.ask(prompt);
            } else {
                // Settings waiting for their debounce go to disk too.
                self.save_pending(true);
            }
        }
        let recording = self.recording.as_ref().map(|recording| recording.line);
        if recording != self.sent_recording && (self.host.is_some() || self.guest()) {
            self.sent_recording = recording;
            self.edit_room(Edit::Recording(recording));
        }
        if self.removed {
            self.removed_dialog(ctx);
        }
        if self.host.is_some() || self.guest() {
            self.poll();
            // Room events wake the window (the host's waker, guest poll answers); this
            // only keeps clocks and the published session list going.
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        self.save_pending(false);
        if let Some(result) = self.preview.frame() {
            match result {
                // The reader answers requests within one video frame with the same frame:
                // it is uploaded once.
                Ok(frame) if self.texture.is_some() && self.uploaded.as_ref().is_some_and(|last| Arc::ptr_eq(last, &frame.rgba)) => {}
                Ok(frame) => {
                    // Video frames are opaque, so their pixels are already premultiplied.
                    let image = egui::ColorImage::from_rgba_premultiplied(
                        [frame.width, frame.height],
                        &frame.rgba,
                    );
                    self.uploaded = Some(frame.rgba.clone());
                    if let Some(texture) = &mut self.texture {
                        texture.set(image, egui::TextureOptions::LINEAR);
                    } else {
                        self.texture =
                            Some(ctx.load_texture("video", image, egui::TextureOptions::LINEAR));
                    }
                }
                Err(error) if !self.preview_failed => {
                    self.preview_failed = true;
                    self.failure(error);
                }
                Err(_) => {}
            }
        }
        if let Some(recording) = &mut self.recording {
            self.position =
                (recording.start + recording.clock.elapsed().as_secs_f64()).min(recording.stop);
            self.preview.request(self.position);
            if self.position >= recording.stop {
                self.stop_recording();
            }
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if let Some(playback) = &self.playback {
            if playback.update_position {
                self.position =
                    (playback.start + playback.output.elapsed().as_secs_f64()).min(playback.until);
                self.preview.request(self.position);
            }
            if let Some(error) = playback.output.error() {
                self.failure(anyhow::anyhow!("{error}"));
                self.stop();
            } else if playback.output.done() {
                self.stop();
            }
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.launching {
            self.launcher(ui);
            self.overlays(&ctx);
            self.drop_overlay(&ctx);
            widgets::stock_focus_ring(&ctx);
            return;
        }
        self.shortcut_key(&ctx);
        if !self.workspace_moving
            && !ctx.egui_wants_keyboard_input()
            && self.window == Window::None
            && self.prompt.is_none()
        {
            self.guarded_hotkeys(&ctx);
        }
        if self.fullscreen && !self.native.popped {
            let rect = ui.max_rect();
            self.video(ui, rect);
            return;
        }
        if self.workspace_moving {
            ui.add_enabled_ui(false, |ui| self.workspace(ui));
        } else {
            self.workspace(ui);
            self.dialogs(&ctx);
            self.prompt_dialog(&ctx);
        }
        self.overlays(&ctx);
        self.drop_overlay(&ctx);
        self.video_window(&ctx);
        widgets::stock_focus_ring(&ctx);
    }
}

impl Studio {
    fn open_scene_dialog(&mut self) {
        if self.task.is_none()
            && self.recording.is_none()
            && let Some(path) = rfd::FileDialog::new()
                .add_filter(
                    "Video, project or pack",
                    &["mp4", "webm", "mkv", "dubline", "zip"],
                )
                .pick_file()
        {
            self.open_path(path);
        }
    }

    fn roles(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        ui.label(RichText::new(lang.t("Characters")).strong().size(17.0));
        let recorded = self
            .scene
            .lines
            .iter()
            .filter(|line| line.take.asset.is_some() && !line.needs_retake)
            .count();
        ui.add(
            egui::ProgressBar::new(
                (recorded as f32 / self.scene.lines.len().max(1) as f32).clamp(0.0, 1.0),
            )
            .fill(MINT.gamma_multiply(0.55))
            .text(format!("{recorded} / {} ready", self.scene.lines.len())),
        );
        ui.add(
            egui::TextEdit::singleline(&mut self.filter)
                .hint_text(lang.t("Find a caption or role"))
                .desired_width(f32::INFINITY),
        );
        ui.checkbox(&mut self.only_missing, lang.t("Needs recording"));
        ui.separator();
        ui.add_enabled_ui(!self.guest(), |ui| {
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 44.0).max(70.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.role_name)
                        .hint_text(lang.t("New role"))
                        .desired_width(width),
                );
                if ui.button(lang.t("Add")).clicked() {
                    let name = self.role_name.trim().to_owned();
                    if !name.is_empty() && !self.scene.roles.contains(&name) {
                        self.edit_scene(|scene| {
                            scene.roles.push(name.clone());
                            Ok(())
                        });
                        self.selected_role = Some(name);
                        self.role_name.clear();
                    }
                }
            });
        });
        if let Some((role, mut proposed)) = self.rename_role.take() {
            let mut completed = false;
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut proposed).char_limit(40));
                if ui.button(lang.t("Rename")).clicked() {
                    let to = proposed.trim();
                    let mut scene = self.scene.clone();
                    match editor::rename_role(&mut scene, &role, to)
                        .and_then(|()| self.set_scene(scene, true))
                    {
                        Ok(()) => {
                            for line in self.trash.iter_mut().filter(|line| line.character == role)
                            {
                                line.character = to.into();
                            }
                            let _ = self.persist();
                            self.selected_role = Some(to.to_owned());
                            self.refresh_draft();
                            completed = true;
                        }
                        Err(error) => self.failure(error),
                    }
                }
                completed |= ui.small_button(lang.t("Cancel")).clicked();
            });
            if !completed {
                self.rename_role = Some((role, proposed));
            }
        }
        let roles = self.scene.roles.clone();
        egui::ScrollArea::vertical()
            .id_salt("roles-list")
            .show(ui, |ui| {
                for (index, role) in roles.iter().enumerate() {
                    let total = self
                        .scene
                        .lines
                        .iter()
                        .filter(|line| line.character == *role)
                        .count();
                    let ready = self
                        .scene
                        .lines
                        .iter()
                        .filter(|line| {
                            line.character == *role
                                && line.take.asset.is_some()
                                && !line.needs_retake
                        })
                        .count();
                    let owner = self.scene.role_claims.get(role).cloned();
                    let color = role_color(index);
                    let selected = self.selected_role.as_ref() == Some(role);
                    let response = ui.selectable_label(
                        selected,
                        RichText::new(format!("{role} · {ready}/{total}")).color(color),
                    );
                    if response.clicked() {
                        self.selected_role = (!selected).then(|| role.clone());
                    }
                    response.context_menu(|ui| {
                        if ui.button(lang.t("Role effects…")).clicked() {
                            ui.close();
                            self.open_effects(FxScope::Role(role.clone()));
                        }
                        if !self.guest() && ui.button(lang.t("Rename")).clicked() {
                            ui.close();
                            self.rename_role = Some((role.clone(), role.clone()));
                        }
                        if !self.guest() && index > 0 && ui.button(lang.t("Move up")).clicked() {
                            ui.close();
                            self.edit_scene(|scene| {
                                scene.roles.swap(index, index - 1);
                                Ok(())
                            });
                        }
                        if !self.guest()
                            && index + 1 < roles.len()
                            && ui.button(lang.t("Move down")).clicked()
                        {
                            ui.close();
                            self.edit_scene(|scene| {
                                scene.roles.swap(index, index + 1);
                                Ok(())
                            });
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(owner.as_deref().unwrap_or(lang.t("Unassigned")))
                                .small()
                                .color(SECONDARY),
                        );
                        if !self.local()
                            && ui
                                .small_button(if owner.is_some() {
                                    lang.t("Release")
                                } else {
                                    lang.t("Claim")
                                })
                                .clicked()
                        {
                            self.edit_room(Edit::ClaimRole {
                                role: role.clone(),
                                release: owner.is_some(),
                            });
                        }
                    });
                }
            });
    }

    fn select_range(&mut self, id: u64) {
        let first = self.draft.as_ref();
        let last = self.scene.lines.iter().find(|line| line.id == id);
        if let (Some(first), Some(last)) = (first, last) {
            let (start, end) = (first.start.min(last.start), first.end.max(last.end));
            let a = self
                .scene
                .roles
                .iter()
                .position(|role| role == &first.character);
            let b = self
                .scene
                .roles
                .iter()
                .position(|role| role == &last.character);
            if let (Some(a), Some(b)) = (a, b) {
                self.selected = self
                    .scene
                    .lines
                    .iter()
                    .filter(|line| {
                        (line.end > start && line.start < end)
                            && self
                                .scene
                                .roles
                                .iter()
                                .position(|role| role == &line.character)
                                .is_some_and(|index| (a.min(b)..=a.max(b)).contains(&index))
                    })
                    .map(|line| line.id)
                    .collect();
            }
        } else {
            self.select(id, false);
        }
    }

    fn add_line(&mut self) {
        let role = self
            .selected_role
            .clone()
            .or_else(|| editor::track_order(&self.scene).first().cloned())
            .unwrap_or_else(|| "Character".into());
        let duration = self.duration();
        let start = self.position.min((duration - 0.1).max(0.0));
        let id = self.scene.next_id().max(
            self.trash
                .iter()
                .map(|line| line.id.saturating_add(1))
                .max()
                .unwrap_or(1),
        );
        let line = Line {
            id,
            character: role,
            caption: String::new(),
            start,
            end: (start + 2.0).min(duration).max(start + 0.1),
            ..Line::default()
        };
        if let Some(created) = self.scene_op(editor::SceneOp::CreateLine(line)) {
            self.select(created, false);
        } else if self.host.is_some() {
            if let Some(newest) = self.scene.lines.iter().map(|line| line.id).max() {
                self.select(newest, false);
            }
        }
    }

    fn hotkeys(&mut self, ctx: &Context) {
        // Plain letter keys only: Ctrl/Alt combinations belong to other commands.
        let plain = |key: egui::Key| ctx.input(|i| i.key_pressed(key) && !i.modifiers.command && !i.modifiers.alt);
        if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
            self.toggle_play();
        }
        if plain(egui::Key::R) {
            self.start_recording();
        }
        if plain(egui::Key::J) {
            self.seek(self.position - 3.0);
        }
        if plain(egui::Key::K) {
            self.stop();
        }
        if plain(egui::Key::L) {
            self.seek(self.position + 3.0);
        }
        if plain(egui::Key::F) {
            self.toggle_fullscreen();
        }
        // The recording loop: N / Shift+N walk the lines, Enter plays the take, O the original.
        if plain(egui::Key::N) {
            self.step_line(!ctx.input(|i| i.modifiers.shift));
        }
        if plain(egui::Key::Enter) {
            self.play_selected(false);
        }
        if plain(egui::Key::O) {
            self.play_selected(true);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F8) && !i.modifiers.command && !i.modifiers.alt) {
            self.next_issue(!ctx.input(|i| i.modifiers.shift));
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.fullscreen {
                self.toggle_fullscreen();
            } else {
                self.range = None;
            }
        }
        if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::F)) {
            self.show_search = true;
            self.focus_search = true;
        }
        let editing = self.scene.editor_mode == "edit" && self.recording.is_none();
        let step: f64 = ctx.input(|i| if i.modifiers.shift { 1.0 } else { 0.1 });
        let delta = ctx.input(|i| {
            if i.modifiers.alt || i.modifiers.command {
                0.0
            } else if i.key_pressed(egui::Key::ArrowLeft) {
                -step
            } else if i.key_pressed(egui::Key::ArrowRight) {
                step
            } else {
                0.0
            }
        });
        if delta != 0.0 {
            if editing && !self.scene.protect_timings && !self.selected.is_empty() {
                self.nudge_selection(delta, None);
            } else {
                // `help.keys`: ← / → seek 3 s like J / L.
                self.seek(self.position + 3.0_f64.copysign(delta));
            }
        }
        if editing
            && ctx
                .input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace))
            && !self.selected.is_empty()
        {
            self.delete_lines(self.selected.clone());
        }
        if editing {
            let direction = ctx.input(|i| {
                if i.modifiers.alt && i.key_pressed(egui::Key::ArrowUp) {
                    -1
                } else if i.modifiers.alt && i.key_pressed(egui::Key::ArrowDown) {
                    1
                } else {
                    0
                }
            });
            if direction != 0
                && let Some(role) = self.draft.as_ref().map(|line| &line.character)
                && let Some(index) = self.scene.roles.iter().position(|name| name == role)
                && let Some(target) = index
                    .checked_add_signed(direction)
                    .and_then(|index| self.scene.roles.get(index))
            {
                self.nudge_selection(0., Some(target.clone()));
            }
        }
        if self.recording.is_none() {
            if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Z)) {
                self.undo_edit(ctx.input(|i| i.modifiers.shift));
            } else if ctx.input(|i| i.modifiers.command && !i.modifiers.shift && i.key_pressed(egui::Key::Y)) {
                self.undo_edit(true);
            }
        }
    }

    /// The selected line as it is in the scene now.
    fn current_line(&self) -> Option<Line> {
        let id = self.draft.as_ref()?.id;
        self.scene.lines.iter().find(|line| line.id == id).cloned()
    }

    /// N / Shift+N: selects the next or previous line that the timeline shows, seeks to its
    /// pre-roll and scrolls it into view. In a room's Dub mode an actor walks their own lines.
    fn step_line(&mut self, forward: bool) {
        if self.recording.is_some() || self.watching() && self.host.is_none() {
            return;
        }
        let me = self.prefs.name.clone();
        let mut lines: Vec<&Line> = self.scene.lines.iter().filter(|line| self.line_visible(line)).collect();
        if !self.local() && self.scene.editor_mode != "edit" && lines.iter().any(|line| self.line_owner(line).as_deref() == Some(me.as_str())) {
            lines.retain(|line| self.line_owner(line).as_deref() == Some(me.as_str()));
        }
        lines.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
        let index = self.draft.as_ref().and_then(|draft| lines.iter().position(|line| line.id == draft.id));
        let target = match index {
            Some(index) if forward => lines.get(index + 1),
            Some(index) => index.checked_sub(1).and_then(|index| lines.get(index)),
            None if forward => lines.iter().find(|line| line.start > self.position + 0.01).or(lines.first()),
            None => lines.iter().rev().find(|line| line.start < self.position - 0.01).or(lines.last()),
        };
        let Some((id, start)) = target.map(|line| (line.id, line.start)) else {
            return;
        };
        self.reveal_line(id);
        self.seek((start - self.prefs.preroll).max(0.0));
    }

    /// Enter plays the selected line's take, O its original voice.
    fn play_selected(&mut self, original: bool) {
        if self.recording.is_some() || self.watching() && self.host.is_none() {
            return;
        }
        let Some(line) = self.current_line() else {
            self.overlays.toast(self.prefs.locale.tr("inspector.empty"));
            return;
        };
        if original {
            self.reference(&line);
        } else if line.take.asset.is_some() {
            self.audition(line.clone(), line.take.clone());
        } else {
            self.overlays.toast(self.prefs.locale.tr("keys.noTake"));
        }
    }

    /// Whether a line still needs attention: no take, marked for retake, or a clipped take.
    fn line_issue(line: &Line) -> bool {
        line.take.asset.is_none()
            || line.needs_retake
            || line.take.quality.as_ref().is_some_and(|quality| quality.warnings.iter().any(|warning| warning == "clipped"))
    }

    /// F8 / Shift+F8: the next or previous line that needs attention, wrapping around.
    fn next_issue(&mut self, forward: bool) {
        if self.recording.is_some() {
            return;
        }
        let mut lines: Vec<&Line> = self.scene.lines.iter().filter(|line| Self::line_issue(line)).collect();
        lines.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
        let key = self
            .current_line()
            .map(|line| (line.start, line.id))
            .unwrap_or((self.position, if forward { 0 } else { u64::MAX }));
        let after = |line: &&&Line| (line.start, line.id) > key;
        let before = |line: &&&Line| (line.start, line.id) < key;
        let target = if forward {
            lines.iter().find(after).or(lines.first())
        } else {
            lines.iter().rev().find(before).or(lines.last())
        };
        let Some((id, start)) = target.map(|line| (line.id, line.start)) else {
            self.overlays.toast(self.prefs.locale.tr("review.ready"));
            return;
        };
        self.reveal_line(id);
        self.seek((start - self.prefs.preroll).max(0.0));
    }

    fn undo_edit(&mut self, redo: bool) {
        if self.guest() || self.host.is_some() {
            if redo {
                return;
            }
            let lang = self.prefs.locale;
            let (done, nothing) = (lang.tr("editor.undone").to_owned(), lang.tr("editor.undoNothing").to_owned());
            let localize = move |result: Result<()>| -> Result<String> {
                match result {
                    Ok(()) => Ok(done.clone()),
                    Err(error) if format!("{error:#}").contains(crate::room::NOTHING_TO_UNDO) => Err(anyhow::anyhow!(nothing.clone())),
                    Err(error) => Err(error),
                }
            };
            if let Some(guest) = self.guest.clone() {
                self.job(move || Event::Operation(localize(guest.edit(Edit::UndoCaptionEdit))));
            } else if let Some(host) = &self.host {
                let result = localize(host.apply(Edit::UndoCaptionEdit));
                let snapshot = host.snapshot();
                self.take_snapshot(snapshot);
                match result {
                    Ok(message) => self.overlays.toast(message),
                    Err(error) => self.overlays.toast(format!("{error:#}")),
                }
                self.refresh_draft();
            }
            return;
        }
        let before = self.scene.clone();
        let mut history = if redo { &mut self.redo } else { &mut self.undo };
        let Some(next) = history.pop() else {
            if !redo {
                self.overlays.toast(self.prefs.locale.tr("editor.undoNothing"));
            }
            return;
        };
        let what = change_kind(&before, &next);
        match self.set_scene(next.clone(), false) {
            Ok(()) => {
                if redo {
                    self.undo.push(before);
                } else {
                    self.redo.push(before);
                }
                self.refresh_draft();
                let lang = self.prefs.locale;
                let what = lang.tr(what);
                let (text, label, action) = if redo {
                    (lang.tf("undo.redone", &[("what", &what)]), lang.tr("undo.undo"), overlays::ToastAction::Undo)
                } else {
                    (lang.tf("undo.undone", &[("what", &what)]), lang.tr("undo.redo"), overlays::ToastAction::Redo)
                };
                self.overlays.toast_history(text, label.to_owned(), action);
            }
            Err(error) => {
                history = if redo { &mut self.redo } else { &mut self.undo };
                history.push(next);
                self.failure(error);
            }
        }
    }

    fn delete_lines(&mut self, ids: BTreeSet<u64>) {
        if self.scene.protect_timings || self.scene.editor_mode != "edit" || self.recording.is_some() {
            return;
        }
        self.scene_op(editor::SceneOp::DeleteLines(ids.into_iter().collect()));
        self.refresh_draft();
    }

    fn trash_dialog(&mut self, ui: &mut Ui) {
        use widgets::{CssButton, Kind};
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let active: BTreeSet<_> = self.scene.lines.iter().map(|line| line.id).collect();
        let deleted: Vec<Line> = self.trash.iter().rev().filter(|line| !active.contains(&line.id)).cloned().collect();
        ui.label(RichText::new(lang.tr("trash.help")).size(12.0).color(palette.secondary));
        let query_id = egui::Id::unique("trash-query");
        let selected_id = egui::Id::unique("trash-selected");
        let mut query = ui.data(|data| data.get_temp::<String>(query_id)).unwrap_or_default();
        let mut selected = ui.data(|data| data.get_temp::<BTreeSet<u64>>(selected_id)).unwrap_or_default();
        selected.retain(|id| deleted.iter().any(|line| line.id == *id));
        if ui
            .add(egui::TextEdit::singleline(&mut query).hint_text(lang.tr("trash.filter")).desired_width(f32::INFINITY).margin(Vec2::new(10.0, 7.0)))
            .changed()
        {
            ui.data_mut(|data| data.insert_temp(query_id, query.clone()));
        }
        let needle = query.trim().to_lowercase();
        let found: Vec<&Line> = deleted
            .iter()
            .filter(|line| needle.is_empty() || format!("{}\n{}", line.caption, line.character).to_lowercase().contains(&needle))
            .collect();
        if deleted.is_empty() {
            ui.vertical_centered(|ui| ui.label(RichText::new(lang.tr("trash.empty")).size(12.0).color(palette.muted)));
        } else {
            let mut all = !found.is_empty() && found.iter().all(|line| selected.contains(&line.id));
            if widgets::toggle(ui, &mut all, lang.tr("trash.selectAll"), true).changed() {
                for line in &found {
                    if all {
                        selected.insert(line.id);
                    } else {
                        selected.remove(&line.id);
                    }
                }
            }
            egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                if found.is_empty() {
                    ui.label(RichText::new(lang.tr("trash.nothingFound")).color(palette.muted));
                }
                for line in &found {
                    let on = selected.contains(&line.id);
                    let response = egui::Frame::new()
                        .fill(palette.raised)
                        .stroke(Stroke::new(1.0, if on { palette.accent } else { palette.border }))
                        .corner_radius(6)
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let mut check = on;
                                ui.checkbox(&mut check, "");
                                ui.label(RichText::new(format!("#{}", line.id)).font(layout::bold(12.0)).color(palette.text));
                                ui.label(RichText::new(&line.character).font(layout::semibold(12.0)).color(palette.accent_text));
                                let meta = format!("{}{}", clock(line.start), if line.take.asset.is_some() { " · 🎙" } else { "" });
                                let width = (ui.available_width() - 80.0).max(20.0);
                                widgets::label_in(ui, [width, 18.0], egui::Label::new(RichText::new(&line.caption).size(12.0).color(palette.secondary)).truncate());
                                ui.label(RichText::new(meta).size(11.0).color(palette.muted));
                                check
                            })
                            .inner
                        });
                    let clicked = response.response.interact(Sense::click()).clicked();
                    if response.inner != on || clicked {
                        if on {
                            selected.remove(&line.id);
                        } else {
                            selected.insert(line.id);
                        }
                    }
                }
            });
        }
        let can_restore = self.scene.editor_mode == "edit" && self.can_moderate() && !self.scene.protect_timings;
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(can_restore, |ui| {
                if ui
                    .add_enabled(!selected.is_empty(), CssButton::new(Kind::Play, lang.tf("trash.restore", &[("n", &selected.len())])))
                    .clicked()
                {
                    action = Some((false, selected.iter().copied().collect::<Vec<_>>()));
                }
                if ui
                    .add_enabled(!deleted.is_empty(), CssButton::new(Kind::Outline, lang.tf("trash.restoreAll", &[("n", &deleted.len())])))
                    .clicked()
                {
                    action = Some((false, deleted.iter().map(|line| line.id).collect()));
                }
            });
            if !self.guest()
                && ui
                    .add_enabled(!selected.is_empty(), CssButton::new(Kind::Delete, lang.tf("trash.purge", &[("n", &selected.len())])))
                    .clicked()
            {
                action = Some((true, selected.iter().copied().collect()));
            }
        });
        if !can_restore {
            ui.label(RichText::new(lang.tr(if self.scene.editor_mode != "edit" { "help.mode" } else { "help.moderator" })).size(11.0).color(palette.muted));
        }
        match action {
            Some((false, ids)) => {
                self.scene_op(editor::SceneOp::RestoreLines(ids));
                selected.clear();
            }
            Some((true, ids)) => {
                let takes = deleted.iter().filter(|line| ids.contains(&line.id) && line.take.asset.is_some()).count();
                let mut prompt = prompt::Prompt::confirm(
                    lang.tf("trash.purgeConfirm", &[("n", &ids.len()), ("takes", &takes)]),
                    prompt::PromptAction::PurgeTrash(ids),
                );
                prompt.danger = true;
                self.ask(prompt);
                selected.clear();
            }
            None => {}
        }
        ui.data_mut(|data| data.insert_temp(selected_id, selected));
    }

    fn scene_library(&mut self, ui: &mut Ui) {
        use widgets::{CssButton, Kind};
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        ui.label(RichText::new(lang.tr("sessions.help")).size(12.0).color(palette.secondary));
        let can = !self.guest();
        if !can {
            ui.label(RichText::new(lang.tr("sessions.onlyHost")).size(11.0).color(palette.muted));
        }
        let busy = self.task.is_some() || self.recording.is_some();
        if can && ui.add_enabled(!busy, CssButton::new(Kind::Outline, lang.tr("sessions.new"))).clicked() {
            self.window = Window::Files;
        }
        let mut open = None;
        let mut rename = None;
        let mut delete = None;
        // Guests see the host's sessions; only the host switches them.
        let (entries, open_id) = if can {
            (self.library_entries.clone(), self.prefs.active_scene.clone())
        } else {
            self.room_sessions.clone()
        };
        if entries.is_empty() {
            ui.label(RichText::new(lang.tr("sessions.empty")).color(palette.muted));
        }
        egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            for entry in &entries {
                let active = open_id.as_deref() == Some(&entry.id);
                let (fill, stroke) = if active {
                    (palette.accent_soft, palette.accent.gamma_multiply(0.55))
                } else {
                    (palette.raised, palette.border)
                };
                egui::Frame::new()
                    .fill(fill)
                    .stroke(Stroke::new(1.0, stroke))
                    .corner_radius(6)
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.set_max_width((ui.available_width() - 250.0).max(120.0));
                                ui.horizontal(|ui| {
                                    ui.add(egui::Label::new(RichText::new(&entry.title).font(layout::bold(13.0)).color(palette.text)).truncate());
                                    if active {
                                        widgets::tag(ui, lang.tr("sessions.active"), palette.accent_soft, palette.accent_text);
                                    }
                                });
                                let kind = lang.tr(if entry.kind == "pack" { "sessions.kind.pack" } else { "sessions.kind.custom" });
                                ui.label(
                                    RichText::new(format!(
                                        "{kind} · {} · {}",
                                        lang.tf("sessions.progress", &[("recorded", &entry.recorded), ("total", &entry.lines)]),
                                        lang.tf("sessions.updated", &[("date", &local_date(entry.modified))])
                                    ))
                                    .size(11.0)
                                    .color(palette.secondary),
                                );
                            });
                            if !can {
                                return;
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.add_enabled_ui(can && !busy, |ui| {
                                    if ui.add_enabled(!active, CssButton::new(Kind::Delete, lang.tr("sessions.delete"))).clicked() {
                                        delete = Some(entry.clone());
                                    }
                                    if ui.add(CssButton::new(Kind::Outline, lang.tr("sessions.rename"))).clicked() {
                                        rename = Some(entry.clone());
                                    }
                                    if !active && ui.add(CssButton::new(Kind::Play, lang.tr("sessions.open"))).clicked() {
                                        open = Some(entry.id.clone());
                                    }
                                });
                            });
                        });
                    });
            }
        });
        if let Some(id) = open {
            match self
                .library
                .read(&id)
                .and_then(|document| self.switch_document(id, document.scene, document.trash))
            {
                Ok(()) => self.window = Window::None,
                Err(error) => self.failure(error),
            }
        }
        if let Some(entry) = rename {
            let mut prompt = prompt::Prompt::confirm(lang.tr("sessions.renamePrompt").into(), prompt::PromptAction::RenameScene(entry.id.clone()));
            prompt.text = Some(entry.title.clone());
            prompt.max = 200;
            self.ask(prompt);
        }
        if let Some(entry) = delete {
            let retained = lang.tr(if entry.kind == "pack" { "sessions.deleteRetained.pack" } else { "sessions.deleteRetained.custom" });
            let mut prompt = prompt::Prompt::confirm(
                lang.tf("sessions.deleteConfirm", &[("title", &entry.title), ("takes", &entry.takes), ("retained", &retained)]),
                prompt::PromptAction::DeleteScene(entry.id),
            );
            prompt.danger = true;
            self.ask(prompt);
        }
    }

    /// Media the current scene, its undo steps, the room's undo and the unsent takes need.
    fn active_media(&self) -> BTreeSet<String> {
        let mut keep = workspace::references(&self.scene, &self.trash);
        for scene in self.undo.iter().chain(&self.redo) {
            keep.extend(workspace::references(scene, &[]));
        }
        if let Some(host) = &self.host {
            keep.extend(host.undo_assets());
        }
        keep.extend(self.pending.assets().cloned());
        if let Some(recording) = &self.recording {
            keep.insert(recording.key.clone());
        }
        keep
    }

    /// Where guest edits not yet confirmed by the host wait across restarts.
    fn edit_queue_path(&self) -> PathBuf {
        self.data_dir.join("edit-queue.json")
    }

    /// The room an edit queue belongs to: the host's scene, or the invitation.
    fn room_key(&self) -> String {
        self.room_sessions.1.clone().unwrap_or_else(|| self.invite_input.trim().to_owned())
    }

    /// Writes the queue of the room open now next to those of other rooms.
    fn save_edit_queue(&self) {
        if !self.guest() {
            return;
        }
        let path = self.edit_queue_path();
        let mut queues: BTreeMap<String, Vec<(String, Edit)>> =
            fs::read(&path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        let key = self.room_key();
        if self.edit_queue.is_empty() {
            queues.remove(&key);
        } else {
            queues.insert(key, self.edit_queue.iter().cloned().collect());
        }
        let _ = if queues.is_empty() {
            fs::remove_file(&path).map_err(anyhow::Error::from)
        } else {
            archive::atomic_write(&path, |file| Ok(serde_json::to_writer(file, &queues)?))
        };
    }

    /// Puts back the edits left unconfirmed when this room was last open; they replay once
    /// (the host recognizes each by its operation id).
    fn restore_edit_queue(&mut self) {
        let Ok(bytes) = fs::read(self.edit_queue_path()) else { return };
        let Ok(mut queues) = serde_json::from_slice::<BTreeMap<String, Vec<(String, Edit)>>>(&bytes) else { return };
        let Some(saved) = queues.remove(&self.room_key()) else { return };
        for entry in saved.into_iter().rev() {
            if !self.edit_queue.iter().any(|(id, _)| *id == entry.0) {
                self.edit_queue.push_front(entry);
            }
        }
        self.save_edit_queue();
        self.flush_edits();
    }

    /// Trims the media cache to its limit (`clear`: to nothing).
    pub(super) fn collect_garbage_to(&self, clear: bool) {
        let keep = self.active_media();
        let limit = if clear { 0 } else { (f64::from(self.prefs.cache_gb.clamp(0.25, 20.0)) * f64::from(1u32 << 30)) as u64 };
        let (store, library) = (self.store.clone(), self.library.clone());
        self.job_or(move || Event::Garbage(workspace::collect_garbage(&store, &library, &keep, limit).unwrap_or(0)), |_| Event::Garbage(0));
    }

    fn collect_garbage(&self) {
        self.collect_garbage_to(false);
    }

    fn choose_workspace(&mut self) {
        let lang = self.prefs.locale;
        if self.task.is_some() || self.recording.is_some() || self.workspace_moving {
            self.overlays.toast(lang.tr("storage.error.busy"));
            return;
        }
        let Some(path) = rfd::FileDialog::new().pick_folder() else {
            return;
        };
        // A folder that already holds Dubline projects can be used as it is.
        let existing = [path.clone(), workspace::destination_for(&path)].into_iter().find(|dir| workspace::is_workspace(dir));
        if let Some(dir) = existing {
            if fs::canonicalize(&dir).ok() == fs::canonicalize(self.store.root()).ok() {
                return;
            }
            let mut prompt = prompt::Prompt::confirm(
                lang.tf("storage.useExisting", &[("path", &dir.display())]),
                prompt::PromptAction::UseWorkspace(dir),
            );
            prompt.confirm_key = "storage.useExistingConfirm";
            self.ask(prompt);
            return;
        }
        // Say at once when the folder cannot hold projects (offline network share, read-only).
        if let Err(error) = workspace::check_writable(&workspace::destination_for(&path)) {
            self.failure(anyhow::anyhow!(lang.tf("storage.error.unwritable", &[("message", &format!("{error:#}"))])));
            return;
        }
        self.move_workspace(path);
    }

    /// Switches to a folder that already holds Dubline projects; nothing is copied and the
    /// current folder stays as it is. Opens the most recent scene there.
    fn use_workspace(&mut self, dir: PathBuf) -> Result<()> {
        ensure!(
            self.host.is_none() && !self.guest() && self.recording.is_none() && self.task.is_none() && !self.workspace_moving,
            "Close the room and finish the current operation first"
        );
        self.persist()?;
        workspace::check_writable(&dir)?;
        let store = Store::new(dir.clone())?;
        let library = Library::open(&store)?;
        let newest = library.list()?.into_iter().find_map(|entry| library.read(&entry.id).ok().map(|document| (entry.id, document)));
        let previous = self.prefs.workspace.replace(dir.clone());
        let previous_scene = self.prefs.active_scene.clone();
        let (id, scene, trash) = match newest {
            Some((id, document)) => (id, document.scene, document.trash),
            None => (Uuid::new_v4().to_string(), Scene::new(self.prefs.locale.t("Untitled scene").into()), Vec::new()),
        };
        self.prefs.active_scene = Some(id);
        if let Err(error) = self.save_prefs() {
            self.prefs.workspace = previous;
            self.prefs.active_scene = previous_scene;
            return Err(error);
        }
        self.store = store;
        self.library = library;
        self.storage_problem = None;
        self.scene = scene;
        self.trash = trash;
        self.local_video = None;
        self.selected.clear();
        self.selected_role = None;
        self.draft = None;
        self.draft_base = None;
        self.undo.clear();
        self.redo.clear();
        self.invalidate_mix();
        self.reload_video();
        if let Ok(entries) = self.library.list() {
            self.library_entries = entries;
        }
        let lang = self.prefs.locale;
        self.overlays.toast(lang.tf("storage.switched", &[("path", &dir.display())]));
        Ok(())
    }

    /// Sends a held take again, or places a take recorded here on its line now.
    fn retry_unsent(&mut self, id: &str) {
        let Some(entry) = self.pending.get(id).cloned() else { return };
        // Sent or placed over the take the line has now: the person asked for it.
        let current = self.scene.lines.iter().find(|line| line.id == entry.line).map(|line| line.take.id.clone());
        if self.guest() {
            if !entry.belongs_to(self.room_sessions.1.as_deref(), &self.invite_input) {
                return;
            }
            let previous = current.unwrap_or(entry.previous.clone());
            let _ = self.pending.update(id, |item| {
                item.held = None;
                item.previous = previous;
            });
            self.send_pending(true);
            return;
        }
        if entry.scene.is_none() || entry.scene != self.prefs.active_scene || !entry.invite.is_empty() {
            return;
        }
        let Some(previous) = current else {
            self.failure(anyhow::anyhow!("Line was deleted"));
            return;
        };
        match self.place_take(entry.line, previous, entry.take.clone()) {
            Ok(()) => {
                self.pending.remove(id);
                self.status("Take saved");
            }
            Err(error) => self.failure(error),
        }
    }

    /// Whether an unsent take can be sent or placed from here right now.
    fn unsent_actionable(&self, entry: &crate::recovery::PendingTake) -> bool {
        let line = self.scene.lines.iter().any(|line| line.id == entry.line);
        if self.guest() {
            line && entry.belongs_to(self.room_sessions.1.as_deref(), &self.invite_input)
        } else {
            line && entry.invite.is_empty() && entry.scene.is_some() && entry.scene == self.prefs.active_scene
        }
    }

    /// Saves the recording of an unsent take as a WAV file the person chooses.
    fn export_unsent(&mut self, id: &str) {
        let Some(asset) = self.pending.get(id).and_then(|entry| entry.take.asset.clone()) else { return };
        let Some(path) = rfd::FileDialog::new().set_file_name("Take.wav").add_filter("WAV", &["wav"]).save_file() else {
            return;
        };
        match self.store.path(&asset).and_then(|source| Ok(fs::copy(source, &path)?)) {
            Ok(_) => self.status(format!("Saved {}", path.display())),
            Err(error) => self.failure(error),
        }
    }

    /// Recordings a crash interrupted become unsent takes, held for the person to place.
    fn recover_recordings(&mut self) {
        let lang = self.prefs.locale;
        let recovered = audio::recover_partials(&self.store);
        let count = recovered.len();
        for recording in recovered {
            let note: serde_json::Value = recording
                .note
                .as_deref()
                .and_then(|bytes| serde_json::from_slice(bytes).ok())
                .unwrap_or_default();
            let upload_id = Uuid::new_v4().to_string();
            let start = note["start"].as_f64();
            let take = Take {
                asset: Some(recording.key),
                id: Some(Uuid::new_v4().to_string()),
                upload_id: Some(upload_id.clone()),
                created_at: Some(model::timestamp_ms()),
                duration: Some(recording.duration),
                recorded_by: note["author"].as_str().map(str::to_owned).or_else(|| Some(self.prefs.name.clone())),
                audio_start: start,
                recorded_start: start,
                ..Take::default()
            };
            let text = |key: &str| note[key].as_str().unwrap_or_default().to_owned();
            let entry = crate::recovery::PendingTake {
                upload_id,
                scene: note["scene"].as_str().map(str::to_owned),
                invite: text("invite"),
                line: note["line"].as_u64().unwrap_or(0),
                previous: note["previous"].as_str().map(str::to_owned),
                take,
                recorded_at: model::timestamp_ms(),
                caption: text("caption"),
                character: text("character"),
                // Localized when shown.
                held: Some("unsent.recovered".into()),
            };
            let _ = self.pending.push(entry, None);
        }
        if count > 0 {
            self.unsent_open = true;
            self.overlays.toast(lang.tf("unsent.recoveredToast", &[("n", &count)]));
        }
    }

    /// Moves project data to `<parent>/Dubline`, then removes it from the old folder.
    fn move_workspace(&mut self, parent: PathBuf) {
        if let Err(error) = self.persist() {
            self.failure(error);
            return;
        }
        self.workspace_moving = true;
        let cancel = self.begin("Moving project data");
        self.stop();
        let source = self.store.clone();
        let (tx, ctx) = (self.events.clone(), self.ctx.clone());
        self.job_or(move || {
            let progress = |done: u64, total: u64| {
                ensure!(!cancel.load(Ordering::Relaxed), "Import canceled");
                let _ = tx.send(Event::MoveProgress(done, total));
                ctx.request_repaint();
                Ok(())
            };
            Event::WorkspaceCopied(workspace::copy_workspace(&source, &parent, &progress))
        }, |error| Event::WorkspaceCopied(Err(error)));
    }

    fn refresh_draft(&mut self) {
        let id = self.draft.as_ref().map(|line| line.id);
        self.draft = id.and_then(|id| self.scene.lines.iter().find(|line| id == line.id).cloned());
        self.draft_base = self.draft.clone();
    }

    fn toggle_fullscreen(&mut self) {
        self.fullscreen = !self.fullscreen;
        let window = if self.native.popped { native::video_viewport() } else { egui::ViewportId::ROOT };
        self.ctx
            .send_viewport_cmd_to(window, egui::ViewportCommand::Fullscreen(self.fullscreen));
    }
}

/// Names what differs between two versions of a scene, as a locale key (`undo.kind.*`),
/// so that "Undone: …" says which edit was reversed.
fn change_kind(before: &Scene, after: &Scene) -> &'static str {
    let ids = |scene: &Scene| scene.lines.iter().map(|line| line.id).collect::<BTreeSet<_>>();
    if ids(before) != ids(after) {
        return "undo.kind.lines";
    }
    for line in &before.lines {
        let Some(other) = after.lines.iter().find(|other| other.id == line.id) else { continue };
        if line == other {
            continue;
        }
        return if line.take.asset != other.take.asset {
            "undo.kind.take"
        } else if line.take != other.take || line.take_history != other.take_history {
            "undo.kind.takeSettings"
        } else if line.start != other.start || line.end != other.end {
            "undo.kind.timing"
        } else if line.character != other.character {
            "undo.kind.role"
        } else if line.caption != other.caption {
            "undo.kind.caption"
        } else if line.needs_retake != other.needs_retake || line.retake_comment != other.retake_comment {
            "undo.kind.retake"
        } else {
            "undo.kind.line"
        };
    }
    if before.roles != after.roles || before.role_claims != after.role_claims {
        "undo.kind.roles"
    } else if before.mix != after.mix {
        "undo.kind.mix"
    } else if before.role_effects != after.role_effects || before.voice_presets != after.voice_presets {
        "undo.kind.voice"
    } else if before.editor_mode != after.editor_mode {
        "undo.kind.mode"
    } else if before.media != after.media {
        "undo.kind.media"
    } else {
        "undo.kind.scene"
    }
}

fn role_color(index: usize) -> Color32 {
    [
        LAVENDER,
        Color32::from_rgb(118, 189, 246),
        Color32::from_rgb(244, 162, 211),
        Color32::from_rgb(248, 201, 133),
        Color32::from_rgb(158, 223, 161),
    ][index % 5]
}

fn clock(seconds: f64) -> String {
    let millis = (seconds.max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}.{:03}",
        millis / 60_000,
        millis / 1000 % 60,
        millis % 1000
    )
}

fn transport_clock(seconds: f64) -> String {
    let second = seconds.max(0.0).floor() as u64;
    if second >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            second / 3600,
            (second / 60) % 60,
            second % 60
        )
    } else {
        format!("{:02}:{:02}", second / 60, second % 60)
    }
}

impl Studio {
    /// Starts the automatic Cloudflare tunnel of the hosted room.
    pub(super) fn start_tunnel(&mut self) {
        let Some(host) = &self.host else { return };
        match crate::tunnel::Tunnel::start(host.port) {
            Ok(tunnel) => self.tunnel = Some(tunnel),
            Err(error) => self.failure(error),
        }
    }

    fn tunnel_controls(&mut self, ui: &mut Ui) {
        use crate::tunnel::Status;
        use widgets::{CssButton, Kind};
        let Some(host) = &self.host else { return };
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let public_key = host.public_key.clone();
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| ui.label(
            RichText::new(lang.choose((
                "Dubline creates a secure public link automatically. Cloudflare may be unavailable for some networks or regions.",
                "Dubline сам создаёт безопасную публичную ссылку. Cloudflare может быть недоступен в некоторых сетях или регионах.",
                "Dubline сам створює безпечне публічне посилання. Cloudflare може бути недоступний у деяких мережах або регіонах.",
            )))
            .size(12.0)
            .color(palette.secondary),
        ));
        if crate::tunnel::cloudflared().is_none() {
            ui.label(RichText::new("cloudflared.exe").color(palette.danger));
            if ui.add(CssButton::new(Kind::Outline, lang.choose(("Open / install", "Открыть / установить", "Відкрити / встановити")))).clicked() {
                crate::desktop::open_tool("cloudflared");
            }
            return;
        }
        let mut ready = None;
        ui.horizontal_wrapped(|ui| match self.tunnel.as_ref().map(|tunnel| (tunnel.status(), tunnel.invitation(&public_key))) {
            None => {
                if ui.add(CssButton::new(Kind::Play, lang.choose(("Create public link", "Создать публичную ссылку", "Створити публічне посилання")))).clicked() {
                    self.start_tunnel();
                }
            }
            Some((Status::Connecting, _)) => {
                ui.spinner();
                ui.label(lang.choose(("Creating a public link…", "Создаём публичную ссылку…", "Створюємо публічне посилання…")));
                ui.ctx().request_repaint_after(Duration::from_millis(300));
            }
            Some((Status::Ready(url), invitation)) => {
                ready = Some((url, invitation));
            }
            Some((Status::Failed(error), _)) => {
                ui.label(RichText::new(error).color(palette.danger));
                if ui.add(CssButton::new(Kind::Outline, lang.choose(("Try again", "Повторить", "Повторити")))).clicked() {
                    self.tunnel = None;
                    self.start_tunnel();
                }
            }
        });
        if let Some((url, invitation)) = ready {
            ui.label(RichText::new(lang.tr("desktop.status.ready")).color(palette.success).strong());
            ui.add(egui::Label::new(RichText::new(url).monospace().size(11.5).color(palette.secondary)).wrap());
            ui.add_space(4.0);
            self.share_buttons(ui, invitation);
            if ui.add(CssButton::new(Kind::Outline, lang.tr("desktop.cloudflareOff"))).clicked() {
                self.tunnel = None;
            }
        }
    }

    fn relay_controls(&mut self, ui: &mut Ui) {
        let Some(host) = &self.host else {
            return;
        };
        let lang = self.prefs.locale;
        let secondary = self.prefs.theme.palette().secondary;
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(lang.choose((
                        "Guests connect through your Dubline relay server. Enter its address and connect.",
                        "Гости подключаются через ваш сервер-ретранслятор Dubline. Укажите его адрес и подключитесь.",
                        "Гості підключаються через ваш сервер-ретранслятор Dubline. Вкажіть його адресу й підключіться.",
                    )))
                    .color(secondary),
                )
                .wrap(),
            );
        });
        let public_key = host.public_key.clone();
        let port = host.port;
        let mut relay_invitation = None;
        ui.add_enabled(
            self.published.is_none(),
            egui::TextEdit::singleline(&mut self.prefs.relay_address)
                .hint_text(lang.t("Relay host:port"))
                .desired_width(f32::INFINITY),
        );
        ui.horizontal_wrapped(|ui| {
            if let Some(published) = &self.published {
                let ready = published.ready();
                if ready {
                    relay_invitation = Some(published.invitation(&public_key));
                }
                if !ready {
                    ui.label(lang.t("Waiting for relay"));
                    ui.ctx().request_repaint_after(Duration::from_millis(500));
                }
                if ui.add(widgets::CssButton::new(widgets::Kind::Outline, lang.t("Stop relay"))).clicked() {
                    self.published = None;
                }
            } else if ui
                .add_enabled(
                    !self.prefs.relay_address.trim().is_empty(),
                    widgets::CssButton::new(widgets::Kind::Play, lang.t("Enable relay")),
                )
                .clicked()
            {
                match Published::start(self.prefs.relay_address.trim().to_owned(), port) {
                    Ok(published) => {
                        self.published = Some(published);
                        let _ = self.save_prefs();
                    }
                    Err(error) => self.failure(error),
                }
            }
        });
        if self.published.is_some() {
            self.share_buttons(ui, relay_invitation);
        }
    }

    fn room_dialog(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        if self.host.is_some() {
            self.connection_card(ui);
        } else if !self.guest() {
            ui.horizontal(|ui| {
                ui.label(lang.t("Nickname"));
                ui.add(egui::TextEdit::singleline(&mut self.prefs.name).char_limit(16));
            });
            ui.horizontal(|ui| {
                ui.label(lang.t("Listen port"));
                ui.add(egui::DragValue::new(&mut self.port));
                if ui
                    .add_enabled(self.task.is_none(), egui::Button::new(lang.t("Host room")))
                    .clicked()
                {
                    self.start_host();
                }
            });
            ui.separator();
            ui.add(
                egui::TextEdit::singleline(&mut self.invite_input)
                    .hint_text(lang.t("Host invitation"))
                    .desired_width(f32::INFINITY),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.invite_code)
                    .hint_text(lang.t("Room code"))
                    .password(true),
            );
            if ui
                .add_enabled(self.task.is_none(), egui::Button::new(lang.t("Join room")))
                .clicked()
            {
                self.join_room();
            }
            return;
        }
        ui.separator();
        ui.label(RichText::new(self.participants.join(" · ")).color(MINT));
        egui::ScrollArea::vertical()
            .id_salt("chat-history")
            .max_height(150.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for message in &self.messages {
                    ui.label(format!("{}  {}", message.author, message.text));
                }
            });
        ui.horizontal(|ui| {
            let input = ui.add(
                egui::TextEdit::singleline(&mut self.message)
                    .hint_text(lang.t("Message… (Enter)"))
                    .char_limit(1000),
            );
            if (input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                || ui.add(widgets::CssButton::new(widgets::Kind::Outline, lang.t("Send"))).clicked()
            {
                let text = std::mem::take(&mut self.message);
                if !text.trim().is_empty() {
                    self.edit_room(Edit::Chat(text));
                }
            }
        });
        let guest = self.guest();
        if ui
            .add_enabled(
                self.recording.is_none(),
                widgets::CssButton::new(
                    widgets::Kind::Delete,
                    if guest { lang.t("Leave room") } else { lang.t("Close room") },
                ),
            )
            .clicked()
        {
            self.leave_room();
        }
    }

    /// Opens a room for the current scene on `self.port`.
    pub(super) fn start_host(&mut self) -> bool {
        // Soon after a restart the room keeps its invitation, so guests can come back.
        let now = model::timestamp_ms();
        let recent = now.saturating_sub(self.prefs.room_identity_used) < 24 * 3_600_000;
        let identity = self.prefs.room_identity.clone().filter(|_| recent);
        match Host::start_as(
            self.port,
            self.prefs.name.clone(),
            self.scene.clone(),
            self.trash.clone(),
            self.store.clone(),
            identity.as_ref(),
        ) {
            Ok(host) => {
                self.prefs.room_identity = Some(host.identity().clone());
                self.prefs.room_identity_used = now;
                if self.prefs.hide_my_takes {
                    let _ = host.apply(Edit::BlindPreference(true));
                }
                let ctx = self.ctx.clone();
                host.set_waker(move || ctx.request_repaint());
                let snapshot = host.snapshot();
                self.host = Some(host);
                self.install_saver();
                self.take_snapshot(snapshot);
                self.refresh_library();
                let _ = self.save_prefs();
                self.status("Room open");
                true
            }
            Err(error) => {
                self.failure(error);
                false
            }
        }
    }

    /// Joins the room in `invite_input` with `invite_code` in the background.
    pub(super) fn join_room(&mut self) {
        let (invite, code, name, store) = (
            self.invite_input.trim().to_owned(),
            self.invite_code.trim().to_owned(),
            self.prefs.name.clone(),
            self.store.clone(),
        );
        let device = self.prefs.device.clone();
        self.begin("Joining room");
        self.job(move || {
            Event::Joined((|| {
                let guest = Guest::join_as(&invite, &code, &name, &device)?;
                let snapshot = guest.poll(0)?.context("Room snapshot is missing")?;
                guest.sync(&store, &snapshot.scene)?;
                Ok((guest, snapshot))
            })())
        });
    }

    /// Rejoins the current room with the same invitation after the session expired.
    fn rejoin(&mut self) {
        let (invite, code, name, device) = (
            self.invite_input.trim().to_owned(),
            self.invite_code.trim().to_owned(),
            self.prefs.name.clone(),
            self.prefs.device.clone(),
        );
        let generation = self.guest_generation;
        self.guest_pending = true;
        self.job_or(
            move || Event::Rejoined(generation, Guest::join_as(&invite, &code, &name, &device)),
            move |error| Event::Rejoined(generation, Err(error)),
        );
    }

    /// Handles what the live room session reports.
    fn live_event(&mut self, event: crate::room::LinkEvent) {
        use crate::room::LinkEvent;
        let reached = |studio: &mut Self| {
            if studio.offline > 0 {
                studio.offline = 0;
                studio.overlays.toast(studio.prefs.locale.tr("conn.restored"));
            }
        };
        match event {
            LinkEvent::Snapshot(snapshot) => {
                reached(self);
                self.take_snapshot(snapshot);
            }
            LinkEvent::Presence(presence) => self.remote_presence = presence,
            LinkEvent::Peers(peers) => {
                if !peers.is_empty() {
                    self.peers = peers;
                }
            }
            LinkEvent::Clock { ping, offset } => {
                reached(self);
                self.clock_offset = if self.ping.is_none() { offset } else { (self.clock_offset * 3 + offset) / 4 };
                self.ping = Some(ping);
            }
            LinkEvent::Lost(_) => {
                self.offline += 1;
                if self.offline == 3 {
                    self.overlays.toast(self.prefs.locale.tr("conn.lost"));
                }
            }
            LinkEvent::Ended(message) => {
                self.room_link = None;
                if message.contains(crate::room::REMOVED) {
                    self.removed = true;
                    self.leave_room();
                } else if !self.invite_input.is_empty() {
                    // The host forgot this guest after a long outage: join again.
                    self.offline += 1;
                    self.rejoin();
                }
            }
            LinkEvent::Unsupported => {
                self.room_link = None;
                self.live_refused = true;
            }
        }
    }

    /// Closes the hosted room or leaves the joined one.
    pub(super) fn leave_room(&mut self) {
        self.save_pending(true);
        self.room_link = None;
        self.live_refused = false;
        let guest = self.guest();
        self.remote_presence.clear();
        // Unconfirmed edits stay on disk and replay when this room is joined again.
        self.edit_queue.clear();
        if self.host.is_some() {
            // A room closed on purpose does not reopen with the same invitation.
            self.prefs.room_identity = None;
            let _ = self.save_prefs();
        }
        self.edit_in_flight = false;
        self.peer_server = None;
        if guest {
            // Room media stays cached up to the limit.
            self.collect_garbage();
        }
        self.ping = None;
        self.download = None;
        self.peers.clear();
            self.host = None;
            self.published = None;
            self.tunnel = None;
            if let Some(guest) = self.guest.take() {
                std::thread::spawn(move || {
                    let _ = guest.leave();
                });
            }
            self.guest_generation += 1;
            self.guest_pending = false;
            self.guest_revision = 0;
            self.host_revision = 0;
            self.participants.clear();
            self.moderators.clear();
            self.messages.clear();
            if guest {
                let record = self
                    .prefs
                    .active_scene
                    .as_deref()
                    .and_then(|id| self.library.read(id).ok());
                self.scene_generation += 1;
                (self.scene, self.trash) = record
                    .map(|document| (document.scene, document.trash))
                    .unwrap_or_else(|| {
                        (
                            workspace::read_legacy(&self.store).unwrap_or_else(|_| {
                                Scene::new(self.prefs.locale.t("Untitled scene").into())
                            }),
                            Vec::new(),
                        )
                    });
                self.reload_video();
                self.selected.clear();
                self.draft = None;
                self.draft_base = None;
                self.monitor = None;
            }
        self.status("Room closed");
    }

    fn audio_dialog(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let before = self.monitor.clone();
        let monitor = self.monitor.is_some();
        ui.horizontal(|ui| {
            if ui
                .selectable_label(!monitor, lang.t("Project mix"))
                .clicked()
            {
                self.monitor = None;
                self.invalidate_mix();
            }
            if ui
                .selectable_label(monitor, lang.t("Personal monitoring"))
                .clicked()
                && self.monitor.is_none()
            {
                self.monitor = Some(self.scene.mix.clone());
                self.invalidate_mix();
            }
            if monitor && ui.small_button(lang.t("Reset")).clicked() {
                self.monitor = Some(self.scene.mix.clone());
                self.mix_draft = None;
                self.invalidate_mix();
            }
        });
        let monitor = self.monitor.is_some();
        let mut mix = self
            .mix_draft
            .take()
            .filter(|(personal, _)| *personal == monitor)
            .map(|(_, mix)| mix)
            .unwrap_or_else(|| self.monitor.as_ref().unwrap_or(&self.scene.mix).clone());
        let mut applied = false;
        ui.add_enabled_ui(monitor || !self.guest(), |ui| {
            for (name, channel, offset) in [
                ("Original", &mut mix.original, true),
                ("Background / M&E", &mut mix.backing, true),
                ("Dub", &mut mix.dub, false),
            ] {
                ui.horizontal_wrapped(|ui| {
                    ui.label(name);
                    widgets::slider(ui, &mut channel.volume, 0.0..=1.5, 2, "");
                    ui.checkbox(&mut channel.muted, lang.t("Mute"));
                    ui.checkbox(&mut channel.solo, lang.t("Solo"));
                    if offset {
                        ui.add(
                            egui::DragValue::new(&mut channel.offset)
                                .speed(0.01)
                                .range(-43_200.0..=43_200.0)
                                .suffix(" s"),
                        );
                    }
                });
            }
            ui.checkbox(&mut mix.auto_duck_enabled, lang.t("Auto-duck source audio"));
            ui.add_enabled_ui(mix.auto_duck_enabled, |ui| {
                ui.horizontal(|ui| {
                    widgets::slider(ui, &mut mix.auto_duck_amount, 0.0..=0.8, 2, "");
                    ui.label(lang.t("Depth"));
                });
            });
            ui.checkbox(&mut mix.normalize_voices, lang.t("Level voices"));
            if ui.button(lang.t("Apply mix")).clicked() {
                applied = true;
                if monitor {
                    self.monitor = Some(mix.clone());
                    self.invalidate_mix();
                } else {
                    self.edit_scene(|scene| {
                        scene.mix = mix.clone();
                        Ok(())
                    });
                }
            }
        });
        if self.monitor != before {
            self.prefs.monitor_mix = self.monitor.clone();
            if let Err(error) = self.save_prefs() {
                self.failure(error);
            }
        }
        self.mix_draft = (!applied).then_some((monitor, mix));
        if !self.guest() && !monitor {
            ui.separator();
            for (name, backing) in [("Original", false), ("Background", true)] {
                ui.horizontal(|ui| {
                    if ui.button(format!("Import {name}…")).clicked()
                        && let Some(path) = rfd::FileDialog::new()
                            .add_filter("Audio", archive::AUDIO_EXTENSIONS)
                            .pick_file()
                    {
                        match self.store.add(&path, false) {
                            Ok(asset) => self.edit_scene(|scene| {
                                if backing {
                                    scene.media.backing = Some(asset);
                                } else {
                                    scene.media.original = Some(asset);
                                }
                                Ok(())
                            }),
                            Err(error) => self.failure(error),
                        }
                    }
                    let present = if backing {
                        self.scene.media.backing.is_some()
                    } else {
                        self.scene.media.original.is_some()
                    };
                    if present && ui.small_button(lang.t("Remove")).clicked() {
                        self.edit_scene(|scene| {
                            if backing {
                                scene.media.backing = scene.media.base_backing.clone();
                            } else {
                                scene.media.original = None;
                            }
                            Ok(())
                        });
                    }
                });
            }
        }
    }

    fn refresh_devices(&mut self) {
        self.input_devices = audio::audio_devices(true);
        self.output_devices = audio::audio_devices(false);
    }
}

/// Separates the audio streams of a multilingual video into project tracks
/// (`media.extractAudioTracks`); a single stream keeps playing from the video.
fn extract_audio_tracks(store: &Store, video: &Path) -> Result<Vec<model::AudioTrack>> {
    let streams = media::audio_streams(video).unwrap_or_default();
    if streams.len() < 2 {
        return Ok(Vec::new());
    }
    let dir = tempfile::tempdir()?;
    let mut tracks = Vec::new();
    for (index, stream) in streams.into_iter().enumerate() {
        let out = dir.path().join(format!("track_{index}.m4a"));
        media::extract_audio_stream(video, stream.stream, &out)?;
        tracks.push(model::AudioTrack {
            index,
            asset: store.add(&out, false)?,
            label: stream.label,
            language: stream.language,
            codec: stream.codec,
        });
    }
    Ok(tracks)
}

/// Videos above this size are imported with a working copy (`import.js`).
const WORKING_COPY_ABOVE: u64 = 300 * 1024 * 1024;
/// Longest time an edit waits before the scene is saved to the library.
const SAVE_DELAY: Duration = Duration::from_secs(1);
/// Preferences changed by a continuous gesture are saved once it rests this long.
const PREFS_SETTLE: Duration = Duration::from_millis(600);

/// A 720p working copy within the 300 MB video budget (`video-proxy.createVideoProxy`).
fn working_video(
    store: &Store,
    path: &Path,
    info: media::VideoInfo,
    acceleration: media::Acceleration,
    progress: &dyn Fn(f32) -> Result<()>,
) -> Result<String> {
    ensure!(info.duration > 0.0 && info.duration <= 86_400.0, "Cannot determine video duration");
    let budget = WORKING_COPY_ABOVE as f64;
    let bitrate = ((budget * 0.78 * 8.0 / info.duration) - 96_000.0).clamp(64_000.0, 1_200_000.0) as u32;
    let factor = (1280.0 / f64::from(info.width)).min(720.0 / f64::from(info.height)).min(1.0);
    let width = ((f64::from(info.width) * factor) as u32).max(2) & !1;
    let height = ((f64::from(info.height) * factor) as u32).max(2) & !1;
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("dub_video.mp4");
    let mut mixer = if info.has_audio {
        Mixer::reference(path, 0.0)?
    } else {
        Mixer::prepare(&Scene::new(String::new()), store, None, None)?
    };
    let mut options = media::VideoOptions {
        from: 0.0,
        to: info.duration,
        width,
        height,
        fps: (info.fps.round() as u32).clamp(1, 60),
        bitrate,
        acceleration,
        copy_video: false,
    };
    for attempt in 0..2 {
        media::export(&out, path, &mut mixer, options, |value| progress(value))?;
        if fs::metadata(&out)?.len() <= WORKING_COPY_ABOVE {
            break;
        }
        ensure!(attempt == 0, "The working copy exceeds the video limit");
        options.bitrate = (f64::from(bitrate) * 0.65) as u32;
    }
    let copy = media::probe(&out)?;
    ensure!((copy.duration - info.duration).abs() <= 0.25, "Working copy and original have different timing");
    store.add(&out, false)
}

#[cfg(test)]
mod reliability_tests {
    use super::*;
    use crate::room::Host;

    fn studio(dir: &Path) -> Result<Studio> {
        fs::create_dir_all(dir)?;
        fs::write(dir.join("settings.json"), r#"{"check_updates":false,"name":"Bob"}"#)?;
        Studio::new_at(Context::default(), "test".into(), None, dir.to_path_buf())
    }

    fn recording(store: &Store) -> Result<String> {
        let (name, mut temp) = store.allocate("wav", true)?;
        {
            let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
            let mut writer = hound::WavWriter::new(temp.as_file_mut(), spec)?;
            for index in 0..4_800 {
                writer.write_sample(((index % 100) as i16 - 50) * 100)?;
            }
            writer.finalize()?;
        }
        store.commit(&name, temp)?;
        Ok(name)
    }

    fn scene() -> Scene {
        let mut scene = Scene::new("Studio".into());
        scene.roles.push("Narrator".into());
        for id in [1, 2] {
            scene.lines.push(Line { id, character: "Narrator".into(), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
        }
        scene
    }

    /// Processes events until `done` holds.
    fn wait(app: &mut Studio, done: impl Fn(&Studio) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(app) {
            assert!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(10));
            app.process_events();
        }
    }

    fn queue_take(app: &mut Studio, line: u64) -> Result<String> {
        let asset = recording(&app.store)?;
        let take = Take { asset: Some(asset), upload_id: Some(Uuid::new_v4().to_string()), ..Take::default() };
        let entry = app.pending_entry(line, None, take, None);
        let id = entry.upload_id.clone();
        app.pending.push(entry, app.upload_in_flight.as_deref())?;
        Ok(id)
    }

    #[test]
    fn two_takes_reach_the_host_when_the_second_fails_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        let invite = host.invite("127.0.0.1");
        let guest = Guest::join(&invite, &host.code, "Bob")?;
        guest.edit(Edit::ClaimRole { role: "Narrator".into(), release: false })?;
        let mut app = studio(&dir.path().join("guest"))?;
        app.guest = Some(guest);
        app.invite_input = invite;
        let first = queue_take(&mut app, 1)?;
        let second = queue_take(&mut app, 2)?;
        app.send_pending(true);
        assert_eq!(app.upload_in_flight.as_deref(), Some(first.as_str()), "One take at a time, oldest first");
        wait(&mut app, |app| app.upload_in_flight.is_none());
        assert!(app.pending.get(&first).is_none() && app.pending.get(&second).is_some());
        // The room refuses the second one for now (Edit mode), then accepts it.
        host.apply(Edit::SetEditMode(true))?;
        app.send_pending(true);
        wait(&mut app, |app| app.upload_in_flight.is_none());
        let waiting = app.pending.get(&second).context("The failed take stays queued")?;
        assert!(waiting.held.is_none() && app.upload_failures == 1);
        host.apply(Edit::SetEditMode(false))?;
        app.send_pending(true);
        wait(&mut app, |app| app.upload_in_flight.is_none());
        assert!(app.pending.is_empty());
        let lines = host.snapshot().scene.lines;
        assert_eq!(lines[0].take.upload_id.as_deref(), Some(first.as_str()));
        assert_eq!(lines[1].take.upload_id.as_deref(), Some(second.as_str()));
        assert!(!dir.path().join("guest").join("pending-takes").read_dir()?.any(|_| true));
        Ok(())
    }

    #[test]
    fn an_unsent_take_follows_its_scene_to_a_restarted_host() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let scene_id = Uuid::new_v4().to_string();
        let host_store = Store::new(dir.path().join("host"))?;
        let first_host = Host::start(0, "Alice".into(), scene(), host_store.clone())?;
        first_host.set_sessions(Vec::new(), Some(scene_id.clone()));
        let old_invite = first_host.invite("127.0.0.1");
        let guest = Guest::join(&old_invite, &first_host.code, "Bob")?;
        guest.edit(Edit::ClaimRole { role: "Narrator".into(), release: false })?;
        let mut app = studio(&dir.path().join("guest"))?;
        app.guest = Some(guest.clone());
        app.invite_input = old_invite.clone();
        app.take_snapshot(guest.poll(0)?.context("snapshot")?);
        let id = queue_take(&mut app, 1)?;
        let claimed = first_host.snapshot().scene;
        drop(first_host);
        drop(app);
        // The host comes back with a new invitation; the guest restarts and joins it.
        let host = Host::start(0, "Alice".into(), claimed, host_store)?;
        host.set_sessions(Vec::new(), Some(scene_id.clone()));
        let invite = host.invite("127.0.0.1");
        assert_ne!(invite, old_invite);
        let guest = Guest::join(&invite, &host.code, "Bob")?;
        let mut app = studio(&dir.path().join("guest"))?;
        assert!(app.pending.get(&id).is_some(), "The take survived the restart");
        app.guest = Some(guest.clone());
        app.invite_input = invite;
        app.take_snapshot(guest.poll(0)?.context("snapshot")?);
        assert!(app.room_has_unsent());
        app.send_pending(true);
        wait(&mut app, |app| app.upload_in_flight.is_none());
        assert!(app.pending.is_empty());
        assert_eq!(host.snapshot().scene.lines[0].take.upload_id.as_deref(), Some(id.as_str()));
        Ok(())
    }

    #[test]
    fn a_job_that_panics_releases_what_it_held() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        app.upload_in_flight = Some("upload".into());
        app.job_or(|| panic!("upload exploded"), |error| Event::Uploaded("upload".into(), Err(error)));
        wait(&mut app, |app| app.upload_in_flight.is_none());
        app.guest_pending = true;
        let generation = app.guest_generation;
        app.job_or(|| panic!("poll exploded"), move |error| Event::GuestSnapshot(generation, Err(error)));
        wait(&mut app, |app| !app.guest_pending);
        app.begin("Exporting");
        app.job(|| panic!("export exploded"));
        wait(&mut app, |app| app.task.is_none());
        assert!(app.error && app.status.contains("export exploded"));
        // A task whose job never answers is let go by a second Cancel.
        let cancel = app.begin("Stuck");
        assert!(!cancel.swap(true, Ordering::Relaxed));
        assert!(cancel.swap(true, Ordering::Relaxed), "The second press sees the first");
        Ok(())
    }

    #[test]
    fn the_host_keeps_its_take_when_guests_move_the_revision() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        app.scene = scene();
        let host = Host::start(0, "Alice".into(), app.scene.clone(), app.store.clone())?;
        app.host_revision = host.snapshot().revision;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        app.host = Some(host);
        app.install_saver();
        // A guest changes the room between the last poll and the end of the take.
        guest.edit(Edit::Chat("one moment".into()))?;
        let take = Take { asset: Some(recording(&app.store)?), id: Some("take".into()), ..Take::default() };
        app.place_take(1, None, take)?;
        assert_eq!(app.scene.lines[0].take.id.as_deref(), Some("take"));
        let saved = app.library.read(app.prefs.active_scene.as_deref().context("scene")?)?;
        assert_eq!(saved.scene.lines[0].take.id.as_deref(), Some("take"));
        // A take that cannot go on its line is kept, not dropped.
        let late = Take { asset: Some(recording(&app.store)?), id: Some("late".into()), ..Take::default() };
        let error = app.place_take(1, None, late.clone()).expect_err("the line has a newer take");
        app.keep_unplaced(1, None, late, &error);
        let kept = &app.pending.items()[0];
        assert!(kept.held.is_some() && kept.take.asset.is_some());
        assert!(app.active_media().contains(kept.take.asset.as_ref().context("asset")?));
        Ok(())
    }

    #[test]
    fn collection_keeps_undo_and_unsent_takes_and_stops_on_unreadable_scenes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        let undone = recording(&app.store)?;
        let unsent = recording(&app.store)?;
        let orphan = recording(&app.store)?;
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        for name in [&undone, &unsent, &orphan] {
            fs::File::options().write(true).open(app.store.path(name)?)?.set_modified(old)?;
        }
        let mut before = scene();
        before.lines[0].take = Take { asset: Some(undone.clone()), id: Some("undone".into()), ..Take::default() };
        app.undo.push(before);
        let entry = app.pending_entry(2, None, Take { asset: Some(unsent.clone()), ..Take::default() }, Some("held".into()));
        app.pending.push(entry, None)?;
        // An unreadable scene stops collection altogether.
        fs::write(app.store.root().join("scenes").join(format!("{}.json", Uuid::new_v4())), b"{\"scene\":")?;
        assert!(workspace::collect_garbage(&app.store, &app.library, &app.active_media(), 0).is_err());
        assert!(app.store.path(&orphan)?.exists());
        for file in fs::read_dir(app.store.root().join("scenes"))? {
            let path = file?.path();
            if fs::read(&path)?.len() < 20 {
                fs::remove_file(path)?;
            }
        }
        assert_eq!(workspace::collect_garbage(&app.store, &app.library, &app.active_media(), 0)?, 1);
        assert!(app.store.path(&undone)?.exists() && app.store.path(&unsent)?.exists());
        assert!(!app.store.path(&orphan)?.exists());
        // Deleted recordings wait in the recycle folder.
        let recycled: Vec<_> = fs::read_dir(app.store.root().join(workspace::RECYCLE))?.flatten().collect();
        assert_eq!(recycled.len(), 1);
        Ok(())
    }

    #[test]
    fn unconfirmed_edits_survive_leaving_and_replay_on_return() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        let invite = host.invite("127.0.0.1");
        let guest = Guest::join(&invite, &host.code, "Bob")?;
        let mut app = studio(&dir.path().join("guest"))?;
        app.guest = Some(guest.clone());
        app.invite_input = invite;
        app.take_snapshot(guest.poll(0)?.context("snapshot")?);
        // The host is unreachable for this edit: it waits in the queue and on disk.
        app.edit_in_flight = true;
        app.edit_room(Edit::ClaimRole { role: "Narrator".into(), release: false });
        assert_eq!(app.edit_queue.len(), 1);
        app.leave_room();
        assert!(app.edit_queue.is_empty());
        let deadline = Instant::now() + Duration::from_secs(5);
        while host.snapshot().participants.len() > 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        app.guest = Some(Guest::join(&app.invite_input, &host.code, "Bob")?);
        drop(guest);
        app.edit_in_flight = false;
        app.restore_edit_queue();
        assert_eq!(app.edit_queue.len(), 1, "The edit is back for the same room");
        wait(&mut app, |app| app.edit_queue.is_empty());
        assert_eq!(host.snapshot().scene.role_claims.get("Narrator").map(String::as_str), Some("Bob"));
        assert!(!app.edit_queue_path().exists());
        Ok(())
    }

    #[test]
    fn a_guest_follows_the_room_over_its_live_session() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        let invite = host.invite("127.0.0.1");
        let guest = Guest::join(&invite, &host.code, "Bob")?;
        let mut app = studio(&dir.path().join("guest"))?;
        app.guest = Some(guest);
        app.invite_input = invite;
        app.poll();
        assert!(app.room_link.is_some(), "The guest opened a live session instead of polling");
        wait(&mut app, |app| app.participants.contains(&"Bob".to_owned()) && app.ping.is_some());
        host.apply(Edit::Chat("pushed".into()))?;
        wait(&mut app, |app| app.messages.iter().any(|message| message.text == "pushed"));
        app.edit_room(Edit::ClaimRole { role: "Narrator".into(), release: false });
        wait(&mut app, |app| app.edit_queue.is_empty() && app.scene.role_claims.get("Narrator").is_some());
        assert_eq!(host.snapshot().scene.role_claims.get("Narrator").map(String::as_str), Some("Bob"));
        assert!(!app.guest_pending, "No poll ran");
        Ok(())
    }

    #[test]
    fn settings_fall_back_to_the_copy_made_before_the_last_save() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let chosen = dir.path().join("Projects");
        let app = studio(dir.path())?;
        let mut prefs = serde_json::to_value(&app.prefs)?;
        prefs["workspace"] = serde_json::json!(chosen);
        fs::write(dir.path().join("settings.json"), prefs.to_string())?;
        drop(app);
        let app = studio_keep(dir.path())?;
        app.save_prefs()?;
        // A crash cut the settings file off.
        fs::write(dir.path().join("settings.json"), b"{\"name\":\"Bo")?;
        let app = studio_keep(dir.path())?;
        assert_eq!(app.prefs.workspace.as_deref(), Some(chosen.as_path()));
        Ok(())
    }

    fn studio_keep(dir: &Path) -> Result<Studio> {
        Studio::new_at(Context::default(), "test".into(), None, dir.to_path_buf())
    }
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    /// Times studio frames of a 1000-line scene without a window:
    /// `cargo test --release --lib studio_frame_time -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn studio_frame_time() -> Result<()> {
        let data = tempfile::tempdir()?;
        fs::write(data.path().join("settings.json"), br#"{"check_updates":false}"#)?;
        let ctx = Context::default();
        let mut studio = Studio::new_at(ctx.clone(), String::new(), None, data.path().to_path_buf())?;
        studio.launching = false;
        let mut scene = Scene::new("Benchmark".into());
        scene.roles = (0..8).map(|index| format!("Role {index}")).collect();
        for index in 0..1000u64 {
            let start = index as f64 * 1.7;
            scene.lines.push(Line {
                id: index + 1,
                character: format!("Role {}", index % 8),
                start,
                end: start + 1.2 + (index % 3) as f64,
                caption: format!("Caption number {index} with a few words"),
                ..Line::default()
            });
        }
        studio.set_scene(scene, false)?;
        studio.prefs.zoom = 30.0;
        let input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 900.0))),
            ..Default::default()
        };
        let mut frame = |studio: &mut Studio| {
            let output = ctx.run_ui(input(), |ui| studio.workspace(ui));
            ctx.tessellate(output.shapes, output.pixels_per_point).len()
        };
        for _ in 0..10 {
            frame(&mut studio);
        }
        let output = ctx.run_ui(input(), |ui| studio.workspace(ui));
        let vertices: usize = ctx
            .tessellate(output.shapes, output.pixels_per_point)
            .iter()
            .map(|primitive| match &primitive.primitive {
                epaint::Primitive::Mesh(mesh) => mesh.vertices.len(),
                _ => 0,
            })
            .sum();
        println!("vertices per frame: {vertices}");
        // Median and fastest frame: the median is robust against other load on the machine.
        let mut measure = |studio: &mut Studio, label: &str| {
            let mut times: Vec<Duration> = (0..300)
                .map(|_| {
                    let started = Instant::now();
                    frame(studio);
                    started.elapsed()
                })
                .collect();
            times.sort();
            println!("{label}: median {:?}, fastest {:?}", times[times.len() / 2], times[0]);
        };
        measure(&mut studio, "studio frame with 1000 lines");
        studio.select(500, false);
        measure(&mut studio, "studio frame with a selected line");
        studio.selected = (1..=400).collect();
        measure(&mut studio, "studio frame with 400 selected lines");
        Ok(())
    }
}
