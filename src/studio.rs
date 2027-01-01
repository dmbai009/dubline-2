use anyhow::{Context as _, Result, ensure};
use crossbeam_channel::{Receiver, Sender, unbounded};
use crate::{
    archive::{self, Store},
    audio::{self, Capture, Mixer, Output},
    editor,
    free::{self, FreeOp, FreeRecording},
    media::{self, Acceleration, Preview, PreviewFrame, VideoInfo, VideoOptions},
    model::{self, Chain, Clip, EditorMode, Effect, EffectKind, Line, Mix, Preset, Scene, SceneKind, Take},
    relay::Published,
    room::{Edit, Error as RoomError, Guest, Host, Snapshot},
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

mod assistant;
mod dialogs;
mod diagnostics;
mod effects;
mod entry;
#[cfg(test)]
mod flow_tests;
#[cfg(test)]
mod free_tests;
#[cfg(test)]
mod screening_tests;
mod fonts;
mod header;
mod i18n;
mod import;
#[cfg(test)]
pub(crate) use import::import_space;
mod inspector;
mod launcher;
mod layout;
mod live;
mod mentions;
mod native;
mod notify;
mod overlays;
mod panels;
mod pending;
mod prompt;
mod session;
mod setup;
mod sharing;
#[cfg(test)]
mod storage_tests;
mod viewer;
mod waves;
mod theme;
mod timeline;
mod widgets;
use dialogs::{DialogState, VideoExport, VideoQuality};
use effects::FxScope;
use layout::Locale;
use panels::StudioLayout;
use session::{GuestSession, HostSession, Session};
use theme::{Palette, Theme};
use timeline::Drag;

const SUBTITLE_EXTENSIONS: [&str; 4] = ["srt", "ass", "ssa", "vtt"];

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
    /// Whether the participant agreed to share room media with other participants
    /// (`dubline_p2p_consent_v1`).
    p2p_consent: sharing::Consent,
    /// Sharing room media with other participants, once agreed (`dubline_p2p`).
    p2p: bool,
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
    /// Height of one Free track on the timeline.
    track_height: f32,
    /// Clip edges snap to other clips, the playhead and the ruler on the Free timeline.
    free_snap: bool,
    /// Whether the timeline's Audio group is expanded.
    audio_open: bool,
    /// Interface zoom (Ctrl+= / Ctrl+- / Ctrl+0 and Settings → Interface).
    ui_zoom: f32,
    /// Inspector sections the user folded.
    folded: BTreeSet<String>,
    /// Position and size of the popped-out video window: x, y, width, height in points.
    video_window: Option<[f32; 4]>,
    /// Hiding in the notification area.
    tray: notify::TrayPrefs,
    /// Which notifications show.
    notifications: notify::NotifyPrefs,
    /// Host or guest at the start.
    start: entry::StartPrefs,
    /// The audio setup: whether it was done, and the voice settings it chose.
    audio_setup: setup::SetupPrefs,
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
            p2p_consent: sharing::Consent::Undecided,
            p2p: false,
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
            track_height: timeline::free::TRACK_DEFAULT,
            free_snap: true,
            audio_open: false,
            ui_zoom: 1.0,
            folded: BTreeSet::new(),
            video_window: None,
            tray: notify::TrayPrefs::default(),
            notifications: notify::NotifyPrefs::default(),
            start: entry::StartPrefs::default(),
            audio_setup: setup::SetupPrefs::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Window {
    None,
    Room,
    Settings,
    Effects,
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
    /// The headphone signal is independent of the file written by Capture.
    monitor: Option<Output>,
    /// The line recorded into (0 for a Free recording).
    line: u64,
    /// The Free track recorded on.
    free: Option<String>,
    previous: Option<String>,
    start: f64,
    stop: f64,
    clock: Instant,
    /// Set when the recording ends, so that the rest of its countdown stays silent.
    cues: Arc<AtomicBool>,
}

enum RecordTarget {
    Line(u64),
    Free(Option<String>, f64),
}

struct Playback {
    output: Output,
    start: f64,
    until: f64,
    update_position: bool,
}

/// The playhead, the selected range and what plays: an open output, the mix prepared
/// for it, or an output being prepared in the background.
struct Transport {
    position: f64,
    range: Option<(f64, f64)>,
    playback: Option<Playback>,
    /// The scene's mix, ready to play again without preparing it.
    prepared: Option<Mixer>,
    /// Counts starts and stops, so that an output prepared for an earlier start is dropped.
    serial: u64,
    /// An output is being prepared.
    pending: bool,
    /// An asset arrived while preparing output. It may play once, but must
    /// not become the reusable mix for the next start.
    stale: bool,
    /// A recording waits for its listening mix. No microphone is open yet.
    arming: Option<(RecordTarget, Arc<AtomicBool>)>,
    rate: f64,
}

impl Default for Transport {
    fn default() -> Self {
        Self { position: 0.0, range: None, playback: None, prepared: None, serial: 0, pending: false, stale: false, arming: None, rate: 1.0 }
    }
}

impl Transport {
    fn stop(&mut self) {
        if let Some((_, cancel)) = self.arming.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.serial += 1;
        self.playback = None;
        self.pending = false;
    }

    fn playing(&self) -> bool {
        self.playback.is_some() || self.pending
    }

    /// Forgets the prepared mix after the scene changed; a start being prepared is dropped.
    fn invalidate(&mut self) {
        self.prepared = None;
        if self.pending || self.arming.is_some() {
            self.stop();
        }
    }

    /// Where playback starts and stops: the selected range or the playhead to the end.
    fn span(&self, duration: f64) -> (f64, f64) {
        self.span_in(self.range, duration)
    }

    fn span_in(&self, range: Option<(f64, f64)>, duration: f64) -> (f64, f64) {
        match range {
            Some((start, end)) => (if (start..end).contains(&self.position) { self.position } else { start }, end),
            None => (if self.position < duration { self.position } else { 0.0 }, duration),
        }
    }

    /// Moves the playhead of the scene's mix while it plays, on the open device without a
    /// gap. False when nothing of the kind plays.
    fn seek_playing(&mut self, time: f64, duration: f64) -> bool {
        let live = self.prepared.is_some() && self.playback.as_ref().is_some_and(|playback| playback.update_position);
        if live {
            self.position = time.clamp(0.0, duration);
            let (from, until) = self.span(duration);
            if let Some(playback) = &mut self.playback {
                playback.output.seek(from, until);
                playback.start = from;
                playback.until = until;
            }
        }
        live
    }
}

struct RenderTask {
    description: TaskLabel,
    progress: f32,
    cancel: Arc<AtomicBool>,
    /// The file the task writes, shown in Explorer from its notification.
    output: Option<PathBuf>,
    /// The scene that was open when it began ([`Studio::draft_scene`]).
    scene: String,
}

/// What a running task says it does.
#[derive(Clone, Debug, PartialEq)]
enum TaskLabel {
    Import(import::Stage),
    /// A locale key.
    Key(String),
    /// Moving project data, in megabytes.
    Moving { done: u64, total: u64 },
    VerifyingMove { done: u64, total: u64 },
}

impl TaskLabel {
    fn text(&self, lang: Locale) -> String {
        match self {
            TaskLabel::Key(key) => lang.tr_or(key).to_owned(),
            TaskLabel::Import(_) => lang.tr("task.importingScene").to_owned(),
            TaskLabel::Moving { done, total } => lang.tf("storage.moving", &[("done", done), ("total", total)]),
            TaskLabel::VerifyingMove { done, total } => lang.tf("storage.verifying", &[("done", done), ("total", total)]),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CacheAction { Scan, Trim, Clear }

enum Event {
    /// What the job of the task begun with this cancel flag brings: it counts only while the
    /// task runs and nobody cancelled it.
    TaskResult(Arc<AtomicBool>, Box<Event>),
    NewScene(Result<Scene>),
    /// An audio track left out of an import because it cannot be decoded.
    CodecNotice(media::Unsupported),
    /// A playback mix is ready: the play request it answers, the span to play and whether it
    /// drives the transport position (and so plays at the chosen rate).
    Output { serial: u64, mixer: Result<Mixer>, from: f64, until: f64, update_position: bool },
    RecordMix(u64, Result<Mixer>),
    LocalVideo(Result<PathBuf>),
    Joined(Arc<AtomicBool>, Result<(Guest, Snapshot)>),
    JoinProgress(Arc<AtomicBool>, f32),
    /// A guest poll answer with its round trip in milliseconds.
    GuestSnapshot(u64, Result<(crate::room::PollAnswer, u32)>),
    /// What the live room session of guest generation `0` reports.
    Live(u64, crate::room::LinkEvent),
    Download(u64, Option<live::Progress>),
    MediaFailed(u64, String),
    /// Files the host was missing arrived after the scene that uses them.
    MediaArrived(u64),
    WorkspaceCopied(Result<PathBuf>),
    WorkspaceVerified(Vec<PathBuf>),
    /// Whether the project storage folder still accepts files: `Some(reason)` when not.
    Storage(Option<String>),
    MoveProgress(u64, u64),
    Operation(Arc<AtomicBool>, Result<String>, bool),
    Progress(Arc<AtomicBool>, f32),
    ImportProgress(import::Stage, f32),
    Wave(String, u64, Result<waves::Wave>),
    Rejoined(u64, Result<Guest>),
    CacheFinished(Uuid, CacheAction, Result<Option<u64>>),
    Release(Option<crate::desktop::Release>),
    UpdateReady(Result<PathBuf>),
    /// A take upload finished: its `upload_id` and the outcome.
    Uploaded(String, Result<()>),
    /// A background job panicked: the message for the person and the task it served.
    Panicked(String, Option<usize>),
    FxPreview(u64, Result<Mixer>),
    Tools(crate::desktop::NetworkTools),
    EditSent(u64, String, Result<()>),
    DiagnosticReport(Result<()>),
}

pub struct Studio {
    assistant: assistant::Assistant,
    ctx: Context,
    gpu: String,
    diagnostic_log: diagnostics::History,
    settings_path: PathBuf,
    store: Store,
    library: Library,
    prefs: Preferences,
    /// The scene opened last, when its file could not be read: it stays the one to open at
    /// the next start until another scene is opened or made.
    unread_scene: Option<String>,
    scene: Scene,
    library_entries: Vec<SceneEntry>,
    scene_title: String,
    workspace_moving: bool,
    /// Why the chosen project storage folder cannot be used right now.
    storage_problem: Option<String>,
    storage_checked: Instant,
    /// Alone, hosting or joined, with what only that mode needs.
    session: Session,
    /// Counts joins and leaves, so that answers of an earlier visit are ignored.
    guest_generation: u64,
    /// Since when the open scene has changes not yet saved to the library.
    unsaved: Option<Instant>,
    /// The open scene changed since the last try to save it.
    edited: bool,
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
    cache_job: Option<Uuid>,
    pending_trim: Option<CacheAction>,
    /// The room's sessions as the host lists them, and the open one (guests).
    room_sessions: (Vec<SceneEntry>, Option<String>),
    participants: Vec<String>,
    moderators: BTreeSet<String>,
    messages: Vec<crate::room::Message>,
    message: String,
    mentions: Option<mentions::Picker>,
    invite_address: String,
    invite_input: String,
    invite_code: String,
    port: u16,
    info: Option<VideoInfo>,
    preview: Preview,
    texture: Option<TextureHandle>,
    /// The preview on the GPU, once egui renders with wgpu: decoded frames go up as they
    /// are instead of as RGBA in `texture`.
    display: Option<crate::display::Display>,
    /// Whether the GPU preview was set up already (or found unavailable).
    display_checked: bool,
    /// Counts replacements of `scene`, for data derived from it ([`timeline::Derived`]).
    scene_generation: u64,
    derived: std::cell::RefCell<timeline::Derived>,
    /// Pixels of the frame last uploaded to `texture`.
    uploaded: Option<Arc<[u8]>>,
    logo: Option<TextureHandle>,
    preview_failed: bool,
    /// Codecs that could not be decoded, shown with their Store packages.
    codec_problems: Vec<media::Unsupported>,
    /// The playhead and what plays.
    transport: Transport,
    /// Decoded sources and processed takes shared by playback, previews and exports.
    mix_cache: audio::MixCache,
    recording: Option<Recording>,
    /// Takes the room has not accepted yet, oldest first, kept on disk.
    pending: crate::recovery::PendingTakes,
    /// Free clips this participant is changing now (an edit lease the room shows others):
    /// set it while a clip gesture or dialog is open, clear it when it ends.
    pub(crate) free_leases: Vec<String>,
    /// Free clips copied for pasting; their recordings are kept while they wait here.
    pub(crate) free_clipboard: Vec<Clip>,
    /// The list of unsent takes is open.
    unsent_open: bool,
    /// Background sources the person agreed to hear as a line's Original.
    reference_backing: BTreeSet<String>,
    selected: BTreeSet<u64>,
    selected_role: Option<String>,
    draft: Option<Line>,
    draft_base: Option<Line>,
    /// Unsaved inspector edits, private to this visit and scoped to a scene and line.
    line_drafts: BTreeMap<(String, u64), (Line, Line)>,
    retake_drafts: BTreeMap<(String, u64), inspector::RetakeDraft>,
    retake_dirty: Option<Instant>,
    filter: String,
    show_search: bool,
    focus_search: bool,
    /// A text field had the focus at the end of the last pass: egui takes it away as Escape
    /// arrives, before the shortcuts are looked at.
    typing: bool,
    trash: Vec<Line>,
    clip_drag: Option<Drag>,
    window: Window,
    dialogs: DialogState,
    local_video: Option<PathBuf>,
    effect_draft: Option<effects::FxDraft>,
    monitor: Option<Mix>,
    /// The volume of an audio channel being changed: personal or not, the channel, the volume.
    mix_draft: Option<(bool, String, f32)>,
    input_devices: Vec<String>,
    output_devices: Vec<String>,
    fullscreen: bool,
    status: String,
    error: bool,
    task: Option<RenderTask>,
    overlays: overlays::Overlays,
    launch: launcher::LauncherState,
    launching: bool,
    /// The start screen: host or guest, and which page.
    entry: entry::EntryState,
    /// The audio setup and its offer.
    setup: setup::SetupState,
    launch_after_open: bool,
    tl: timeline::TimelineView,
    /// Selection and gestures of the Free timeline.
    free_view: timeline::free::FreeView,
    waves: waves::Waves,
    prompt: Option<prompt::Prompt>,
    operation: Option<u64>,
    expanded: bool,
    muted: bool,
    pause_serial: Option<u64>,
    notice_serial: Option<u64>,
    live: BTreeMap<String, u64>,
    banned: usize,
    offline: u32,
    removed: bool,
    /// The question whether to share room media with other participants, while open.
    consent: Option<sharing::ConsentPrompt>,
    sent_recording: Option<u64>,
    /// Where this participant told the room it records in a Free scene.
    sent_free_recording: Option<FreeRecording>,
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
    download: Option<live::Progress>,
    clock_offset: i64,
    peers: BTreeMap<String, crate::room::PeerStatus>,
    data_dir: PathBuf,
    watch: Option<crate::room::Watch>,
    watch_left: bool,
    watch_started: Option<u64>,
    native: native::Native,
    /// The notification area and notifications.
    background: notify::Background,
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

/// Reads saved preferences. A value this version cannot read (written by a newer version, or
/// damaged) falls back to its default alone, so that the rest is kept: the chosen storage
/// folder above all.
fn read_preferences(bytes: &[u8]) -> Option<Preferences> {
    let saved: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if let Ok(prefs) = Preferences::deserialize(&saved) {
        return Some(prefs);
    }
    let mut merged = serde_json::to_value(Preferences::default()).ok()?;
    for (key, value) in saved.as_object()? {
        let mut candidate = merged.clone();
        candidate[key] = value.clone();
        if Preferences::deserialize(&candidate).is_ok() {
            merged = candidate;
        }
    }
    Preferences::deserialize(&merged).ok()
}

/// The scene opened last with its trash. When it cannot be read, an empty scene under a new
/// identifier stands in, so that nothing is written over its file, and the reason comes along
/// unless the scene was simply never saved. A folder of scenes that is away says nothing about
/// what was in it.
fn last_scene(store: &Store, library: &Library, prefs: &mut Preferences) -> (Scene, Vec<Line>, Option<(String, anyhow::Error)>) {
    let mut problem = None;
    if let Some(id) = prefs.active_scene.take() {
        match library.read(&id) {
            Ok(document) => {
                prefs.active_scene = Some(id);
                return (document.scene, document.trash, None);
            }
            Err(error)
                if error.downcast_ref::<std::io::Error>().is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                    && store.root().join("scenes").is_dir() => {}
            Err(error) => problem = Some((id, error)),
        }
    }
    prefs.active_scene = Some(Uuid::new_v4().to_string());
    let scene = workspace::read_legacy(store).unwrap_or_else(|_| Scene::new(prefs.locale.tr("studio.untitledScene").into()));
    (scene, Vec::new(), problem)
}

/// Retrying these takes only helps after the person restores the recording.
#[derive(Debug)]
enum RecordingProblem {
    Missing,
    Damaged,
}

impl RecordingProblem {
    fn key(&self) -> &'static str {
        match self {
            Self::Missing => "unsent.missing",
            Self::Damaged => "unsent.damaged",
        }
    }
}

impl std::fmt::Display for RecordingProblem {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.key())
    }
}

impl std::error::Error for RecordingProblem {}

/// Check the local WAV in the upload job, before hashing it or contacting the room.
/// A missing drive or a read error can clear by itself and stays retryable.
fn recording_here(store: &Store, name: Option<&str>) -> Result<()> {
    use std::io::{BufReader, ErrorKind, Seek};
    let path = store.path(name.ok_or(RecordingProblem::Missing)?).map_err(|_| RecordingProblem::Damaged)?;
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound && store.root().is_dir() => return Err(RecordingProblem::Missing.into()),
        Err(error) => return Err(error.into()),
    };
    let size = file.metadata()?.len();
    let mut input = BufReader::new(file);
    let header = hound::WavReader::new(&mut input).map(|wav| (wav.spec(), wav.duration()));
    let start = input.stream_position()?;
    let (spec, frames) = match header {
        Ok(info) => info,
        // hound also reports an incomplete header at EOF as an I/O error.
        Err(hound::Error::IoError(error)) if start < size => return Err(error.into()),
        Err(_) => return Err(RecordingProblem::Damaged.into()),
    };
    ensure!(
        frames > 0 && spec.channels == 1 && spec.bits_per_sample == 16
            && (8_000..=192_000).contains(&spec.sample_rate)
            && u64::from(frames) * 2 <= size.saturating_sub(start),
        RecordingProblem::Damaged
    );
    Ok(())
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
        let read = |path: &Path| fs::read(path).ok().and_then(|bytes| read_preferences(&bytes));
        let mut prefs: Preferences = read(&settings_path)
            .or_else(|| read(&settings_path.with_extension("json.bak")))
            .unwrap_or_default();
        // Earlier storage moves saved the long form of the path (`\\?\D:\…`), which Media
        // Foundation takes for a network address.
        prefs.workspace = prefs.workspace.map(|path| archive::simplified(&path));
        prefs.pending_workspace = prefs.pending_workspace.map(|path| archive::simplified(&path));
        // A chosen folder that is gone (disconnected drive, offline share) must not stop the
        // app: work from the default folder and say so.
        let mut storage_problem = None;
        let store = match &prefs.workspace {
            // The check comes first: its error names the folder.
            Some(chosen) => match workspace::check_writable(chosen).and_then(|()| Store::new(chosen.clone())) {
                Ok(store) => store,
                Err(error) => {
                    storage_problem = Some(format!("{error:#}"));
                    Store::new(data.join("workspace"))?
                }
            },
            None => Store::new(data.join("workspace"))?,
        };
        let library = Library::open(&store)?;
        let chosen_scene = prefs.active_scene.clone();
        let (scene, trash, unread) = last_scene(&store, &library, &mut prefs);
        // The scene of a storage folder that is away now is not forgotten either.
        let unread_scene = chosen_scene.filter(|id| storage_problem.is_some() && prefs.active_scene.as_ref() != Some(id));
        let context = ctx.clone();
        media::set_acceleration(prefs.acceleration);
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
        let entry = entry::EntryState::new(&prefs.start);
        setup::clean_leftovers(&data);
        let mut app = Self {
            ctx,
            gpu,
            diagnostic_log: diagnostics::History::default(),
            assistant: assistant::Assistant::default(),
            settings_path,
            store,
            library,
            monitor: prefs.monitor_mix.clone(),
            prefs,
            unread_scene,
            scene,
            library_entries: Vec::new(),
            scene_title: String::new(),
            workspace_moving: false,
            storage_problem,
            storage_checked: Instant::now(),
            session: Session::default(),
            guest_generation: 0,
            unsaved: None,
            edited: false,
            unsaved_prefs: None,
            prefs_written: Default::default(),
            remote_presence: Vec::new(),
            pointer: None,
            cache_size: None,
            cache_job: None,
            pending_trim: None,
            room_sessions: (Vec::new(), None),
            participants: Vec::new(),
            moderators: BTreeSet::new(),
            messages: Vec::new(),
            message: String::new(),
            mentions: None,
            invite_address: local_address(),
            invite_input: String::new(),
            invite_code: String::new(),
            port: 27850,
            info: None,
            preview,
            texture: None,
            display: None,
            display_checked: false,
            uploaded: None,
            scene_generation: 0,
            derived: Default::default(),
            logo,
            preview_failed: false,
            codec_problems: Vec::new(),
            transport: Transport::default(),
            mix_cache: audio::MixCache::default(),
            recording: None,
            pending: crate::recovery::PendingTakes::open(&data),
            free_leases: Vec::new(),
            free_clipboard: Vec::new(),
            unsent_open: false,
            reference_backing: BTreeSet::new(),
            selected: BTreeSet::new(),
            selected_role: None,
            draft: None,
            draft_base: None,
            line_drafts: BTreeMap::new(),
            retake_drafts: inspector::RetakeDraft::load(&data),
            retake_dirty: None,
            filter: String::new(),
            show_search: false,
            focus_search: false,
            typing: false,
            trash,
            clip_drag: None,
            window: Window::None,
            dialogs: DialogState::default(),
            local_video: None,
            effect_draft: None,
            mix_draft: None,
            input_devices: Vec::new(),
            output_devices: Vec::new(),
            fullscreen: false,
            status: String::new(),
            error: false,
            task: None,
            overlays: overlays::Overlays::default(),
            launch: launcher::LauncherState::default(),
            launching: open.is_none(),
            entry,
            setup: setup::SetupState::default(),
            launch_after_open: false,
            free_view: timeline::free::FreeView::default(),
            tl: timeline::TimelineView::default(),
            waves: waves::Waves::default(),
            prompt: None,
            operation: None,
            expanded: false,
            muted: false,
            pause_serial: None,
            notice_serial: None,
            live: BTreeMap::new(),
            banned: 0,
            offline: 0,
            removed: false,
            consent: None,
            sent_recording: None,
            sent_free_recording: None,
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
            background: notify::Background::default(),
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
        app.confirm_installed_takes();
        if let Some(log) = crate::recovery::take_crash_notice(&data) {
            let lang = app.prefs.locale;
            app.overlays.toast(lang.tf("crash.previous", &[("path", &log.display())]));
        }
        // A storage move chosen during a room runs now that no room is open, unless a file
        // is being opened: then it waits for the next start.
        if let Some(parent) = app.prefs.pending_workspace.clone()
            && app.storage_problem.is_none()
            && app.task.is_none()
        {
            app.move_workspace(parent);
        } else {
            app.collect_garbage();
        }
        if app.prefs.check_updates {
            app.job_or(|| Event::Release(crate::desktop::newer_release().ok().flatten()), |_| Event::Release(None));
        }
        if let Some((id, error)) = unread {
            app.scene_unread(id, &error);
        }
        if let Some(problem) = app.storage_problem.clone() {
            let lang = app.prefs.locale;
            app.failure(anyhow::anyhow!(lang.tf("storage.error.unavailable", &[("message", &problem)])));
        }
        Ok(app)
    }

    /// Says that the scene opened last could not be read, and keeps it for the next start.
    fn scene_unread(&mut self, id: String, error: &anyhow::Error) {
        let path = self.store.root().join("scenes").join(format!("{id}.json"));
        self.unread_scene = Some(id);
        let text = self.prefs.locale.tf("error.sceneUnread", &[("path", &path.display()), ("message", &format!("{error:#}"))]);
        self.failure(anyhow::anyhow!(text));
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
        if self.scene.editor_mode == EditorMode::Edit {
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
        } else if self.session.queued_edits() > 0 {
            Some("pending")
        } else if self.room_has_unsent() {
            Some("upload")
        } else if self.clip_drag.is_some() || self.tl.take_drag.is_some() || self.free_view.gesture.is_some() {
            Some("gesture")
        } else if !editing.is_empty() || !self.free_leases.is_empty() || self.has_scene_drafts() {
            Some("draft")
        } else {
            None
        };
        crate::room::Presence {
            selection,
            // A Free timeline shows everyone's pointers in any mode.
            cursor: self.pointer.clone().filter(|_| self.scene.editor_mode == EditorMode::Edit || self.scene.free()),
            editing,
            clips: self.free_leases.clone(),
            busy: busy.map(str::to_owned),
        }
    }

    /// Downloads the release setup in the background (`Install update`).
    pub(super) fn download_update(&mut self) {
        let Some(asset) = self.release.as_ref().and_then(|release| release.setup.clone()) else { return };
        let cancel = self.begin("task.downloadingUpdate");
        let (tx, ctx) = (self.events.clone(), self.ctx.clone());
        self.job(move || {
            let progress = |value: f32| {
                ensure!(!cancel.load(Ordering::Relaxed), "Download canceled");
                let _ = tx.send(Event::Progress(cancel.clone(), value.clamp(0.0, 1.0)));
                ctx.request_repaint();
                Ok(())
            };
            Event::UpdateReady(crate::desktop::download_setup(&asset, &progress))
        });
    }

    /// Installs the downloaded update, which closes Dubline 2: like any other close it asks
    /// first when something would be lost.
    fn offer_update(&mut self, setup: PathBuf) {
        if let Err(error) = self.persist() {
            self.failure(error);
            return;
        }
        let mut reasons = self.unfinished_work(true).unwrap_or_default();
        if self.session.host().is_some() && self.participants.len() > 1 {
            reasons.push(self.prefs.locale.tr("update.closesRoom").to_owned());
        }
        if reasons.is_empty() {
            self.install_update(&setup);
        } else {
            self.ask_to_close(&reasons, prompt::PromptAction::InstallUpdate(setup));
        }
    }

    /// Why closing now should ask first (`saved`: the scene is on disk). Unsent takes and
    /// edits, and a scene the disk refused, count as unsaved work.
    fn unfinished_work(&self, saved: bool) -> Option<Vec<String>> {
        let drafts = !self.line_drafts.is_empty() || self.retake_dirty.is_some();
        let takes = self.recording.is_some() || self.room_has_unsent() || self.upload_in_flight.is_some() || self.task.is_some();
        let edits = self.session.queued_edits();
        let lang = self.prefs.locale;
        let reasons: Vec<String> = [
            drafts.then(|| lang.tr("editor.unsavedDrafts").to_owned()),
            takes.then(|| lang.tr("unload.pendingTakes").to_owned()),
            (edits > 0).then(|| lang.tf("unload.pendingEdits", &[("n", &edits)])),
            (!saved).then(|| lang.tr("unload.saveFailed").to_owned()),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!reasons.is_empty()).then_some(reasons)
    }

    fn ask_to_close(&mut self, reasons: &[String], action: prompt::PromptAction) {
        let question = format!("{}\n\n{}", reasons.join("\n"), self.prefs.locale.tr("unload.closeAnyway"));
        let mut prompt = prompt::Prompt::confirm(question, action);
        prompt.danger = true;
        self.ask(prompt);
        // The question needs the window, also when it comes while the studio is hidden.
        self.restore_window();
    }

    /// Hands the downloaded setup to its silent update mode and closes Dubline 2.
    fn install_update(&mut self, setup: &Path) {
        let Ok(exe) = std::env::current_exe() else { return };
        let Some(dir) = exe.parent() else { return };
        self.stop_recording();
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
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(error) => self.failure(error.into()),
        }
    }

    /// Sends the oldest queued room edit.
    fn flush_edits(&mut self) {
        let Some(session) = self.session.joined_mut() else { return };
        if session.awaiting_snapshot || session.edit_in_flight || session.edit_retry.is_some_and(|at| at > Instant::now()) {
            return;
        }
        let Some((id, edit)) = session.edit_queue.front().cloned() else {
            return;
        };
        session.edit_in_flight = true;
        let guest = session.guest.for_scene(self.room_sessions.1.clone());
        let generation = self.guest_generation;
        let failed = id.clone();
        self.job_or(move || Event::EditSent(generation, id.clone(), guest.edit_once(edit, id)), move |error| Event::EditSent(generation, failed, Err(error)));
    }

    fn guest(&self) -> bool {
        self.session.joined().is_some()
    }

    /// Whether takes of the room open now still wait to be sent.
    fn room_has_unsent(&self) -> bool {
        self.guest() && self.pending.next(self.room_sessions.1.as_deref(), &self.invite_input).is_some()
    }
    fn local(&self) -> bool {
        matches!(self.session, Session::Local { .. })
    }

    fn can_moderate(&self) -> bool {
        !self.guest() || self.moderators.contains(&self.prefs.name)
    }
    fn duration(&self) -> f64 {
        // A Free timeline is as long as its video or its clips, and grows while recording.
        if self.scene.free() {
            let recording = self.recording.as_ref().map(|recording| self.transport.position.max(recording.start));
            return free::timeline_length_for_end(self.free_index().end, self.info.map(|video| video.duration), recording);
        }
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
        self.status = self.prefs.locale.tr_or(&message).to_owned();
        if !matches!(message.as_str(), "status.roomUpdated" | "status.recording")
            && self.task.is_none()
            && self.operation.is_none()
        {
            self.overlays.toast(self.status.clone());
        }
    }
    fn failure(&mut self, error: anyhow::Error) {
        self.diagnostic_log.error(&error);
        self.error = true;
        let space = error.chain().find_map(|cause| cause.downcast_ref::<workspace::NoSpace>().copied());
        self.status = match (RoomError::find(&error), space) {
            (Some(RoomError::Locked { by }), _) => self.prefs.locale.tf("editor.locked", &[("name", by)]),
            (Some(RoomError::NothingToUndo), _) => self.prefs.locale.tr("editor.undoNothing").to_owned(),
            (Some(RoomError::TrackClaimed { by }), _) => self.prefs.locale.tf("free.trackClaimed", &[("name", by)]),
            (Some(RoomError::TrackUnavailable), _) => self.prefs.locale.tr("free.trackUnavailable").to_owned(),
            (Some(RoomError::Overlap), _) => self.prefs.locale.tr("free.overlap").to_owned(),
            (Some(RoomError::ClipUnavailable), _) => self.prefs.locale.tr("free.clipUnavailable").to_owned(),
            (Some(RoomError::NotYours), _) => self.prefs.locale.tr("free.notYours").to_owned(),
            (Some(RoomError::AlreadyRecording), _) => self.prefs.locale.tr("free.alreadyRecording").to_owned(),
            _ if error.is::<audio::NoMicrophoneInput>() => self.prefs.locale.tr("record.noInput").to_owned(),
            (_, Some(space)) => self.prefs.locale.tf(
                "space.notEnough",
                &[("needed", &workspace::size_text(space.needed)), ("free", &workspace::size_text(space.free))],
            ),
            _ => match error.downcast_ref::<crate::room::UnverifiedRecording>() {
                Some(asset) => self.prefs.locale.tf("files.verifyRecording", &[("file", &asset.0)]),
                None => format!("{error:#}"),
            },
        };
        if self.task.is_none() && self.operation.is_none() {
            self.overlays.toast(self.status.clone());
        }
    }

    /// Runs `run` in the background for the task open now, if any: should it panic, that
    /// task is released.
    fn job(&self, run: impl FnOnce() -> Event + Send + 'static) {
        let owner = self.task.as_ref().map(|task| task.cancel.clone());
        let task = owner.as_ref().map(|cancel| Arc::as_ptr(cancel) as usize);
        self.job_or(
            move || match (run(), owner) {
                (event @ (Event::NewScene(_) | Event::LocalVideo(_) | Event::UpdateReady(_)), Some(owner)) => {
                    Event::TaskResult(owner, Box::new(event))
                }
                (event, _) => event,
            },
            move |error| Event::Panicked(format!("{error:#}"), task),
        );
    }

    /// Whether the result of the task begun with `owner` still counts. A task that was
    /// cancelled ends here; one given up earlier leaves its successor alone.
    fn accept_result(&mut self, owner: &Arc<AtomicBool>) -> bool {
        let current = self.task.as_ref().is_some_and(|task| Arc::ptr_eq(&task.cancel, owner));
        let cancelled = owner.load(Ordering::Relaxed);
        if current && cancelled {
            self.diagnostic_log.finish("cancelled");
            self.task = None;
            self.launch_after_open = false;
            self.dialogs.importing_form = false;
            self.status("media.transfer.state.cancelled");
        }
        current && !cancelled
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
        if self.dialogs.cleared {
            return Ok(());
        }
        media::set_acceleration(self.prefs.acceleration);
        let mut bytes = serde_json::to_vec(&self.prefs)?;
        if let Some(unread) = &self.unread_scene {
            let mut prefs = serde_json::to_value(&self.prefs)?;
            prefs["active_scene"] = unread.as_str().into();
            bytes = serde_json::to_vec(&prefs)?;
        }
        if *self.prefs_written.borrow() == bytes {
            return Ok(());
        }
        // The last readable settings stay next to the new ones.
        if fs::read(&self.settings_path).ok().is_some_and(|bytes| read_preferences(&bytes).is_some()) {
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
        self.edited = false;
        if self.guest() || self.dialogs.cleared {
            return Ok(());
        }
        if self.unread_scene.is_some() {
            // Nothing was made in the empty scene that stands in for the unreadable one.
            return self.save_prefs();
        }
        let result = (|| {
            let id = self
                .prefs
                .active_scene
                .clone()
                .context("No active scene")?;
            let entry = if let Some(host) = self.session.host() {
                host.save_document(&id, &self.library)?
            } else {
                self.library.save(&id, &self.scene, &self.trash)?;
                SceneEntry::of(&id, &self.scene, model::timestamp_ms())
            };
            self.note_saved(entry);
            self.save_prefs()
        })();
        self.save_failed.set(result.is_err());
        if result.is_err() {
            self.unsaved = Some(Instant::now());
            self.ctx.request_repaint_after(SAVE_RETRY);
        }
        result
    }

    /// Keeps the room scene on disk before the room acknowledges a guest's take.
    fn scene_saver(&self, id: String) -> crate::room::Saver {
        let library = self.library.clone();
        Arc::new(move |scene, trash| library.save(&id, scene, trash))
    }

    /// Saves the open scene within [`SAVE_DELAY`]: edits in quick succession share one write.
    fn persist_soon(&mut self) {
        if self.guest() {
            return;
        }
        // The first edit after a refused save does not wait for the next try of that one.
        if !std::mem::replace(&mut self.edited, true) || self.unsaved.is_none() {
            self.unsaved = Some(Instant::now());
        }
        self.ctx.request_repaint_after(SAVE_DELAY);
    }

    /// Writes changes that waited for [`persist_soon`](Self::persist_soon) or
    /// [`save_prefs_later`](Self::save_prefs_later) once they are due, or now with `all`.
    fn save_pending(&mut self, all: bool) {
        if let Some(since) = self.retake_dirty {
            if all || since.elapsed() >= SAVE_DELAY {
                self.save_retake_drafts();
            } else {
                self.ctx.request_repaint_after(SAVE_DELAY.saturating_sub(since.elapsed()));
            }
        }
        if let Some(since) = self.unsaved {
            // A refused save is tried again now and then; the person was told the first time.
            // More work that does not reach the disk is worth a word again, once the last
            // message is gone.
            let failed = self.save_failed.get();
            let retry = failed && !self.edited;
            let delay = if retry { SAVE_RETRY } else { SAVE_DELAY };
            let tell = all || !failed || !retry && self.overlays.toast.is_none();
            if all || since.elapsed() >= delay {
                if let Err(error) = self.persist()
                    && tell
                {
                    self.failure(error);
                }
            } else {
                self.ctx.request_repaint_after(delay.saturating_sub(since.elapsed()));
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
    fn note_saved(&mut self, entry: SceneEntry) {
        self.library_entries.retain(|existing| existing.id != entry.id);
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

    /// Starts a new, empty scene of `kind` and opens it (in the room too, when hosting).
    /// Its kind never changes afterwards.
    pub(crate) fn new_scene(&mut self, kind: SceneKind) -> Result<()> {
        let mut scene = Scene::with_kind(self.prefs.locale.tr("studio.untitledScene").into(), kind);
        self.starter_track(&mut scene);
        self.switch_document(Uuid::new_v4().to_string(), scene, Vec::new())?;
        self.selected.clear();
        self.draft = None;
        Ok(())
    }

    /// A Free scene starts with one track, held by whoever made it.
    pub(crate) fn starter_track(&self, scene: &mut Scene) {
        if scene.free() && scene.tracks.is_empty() {
            let mut track = model::FreeTrack::new(free::new_id(), free::next_track_name(scene, self.prefs.locale.tr("free.track")));
            track.claimed_by = Some(self.prefs.name.clone()).filter(|name| model::nickname(name));
            scene.tracks.push(track);
        }
    }

    fn switch_document(&mut self, id: String, scene: Scene, trash: Vec<Line>) -> Result<()> {
        ensure!(
            !self.guest() && self.recording.is_none() && !self.workspace_moving,
            "Close the current operation before switching scenes"
        );
        if self.local() {
            if !self.scene.lines.is_empty() || self.scene.media.video.is_some() || self.scene.free() {
                self.persist()?;
            }
            self.library.save(&id, &scene, &trash)?;
        } else {
            let saver = self.scene_saver(id.clone());
            let session = self.session.hosting_mut().context("No hosted room")?;
            let (revision, previous) = session.host.replace_document(scene.clone(), trash.clone(), id.clone(), saver)?;
            session.revision = revision;
            session.sessions_published = Instant::now() - Duration::from_secs(60);
            if let Some(entry) = previous {
                self.note_saved(entry);
            }
            self.unsaved = None;
            self.edited = false;
        }
        self.note_saved(SceneEntry::of(&id, &scene, model::timestamp_ms()));
        self.prefs.active_scene = Some(id);
        self.unread_scene = None;
        self.assistant = assistant::Assistant::default();
        self.scene = scene;
        self.trash = trash;
        self.waves.retain_scene(&self.scene);
        self.confirm_installed_takes();
        self.scene_generation += 1;
        self.local_video = None;
        self.selected.clear();
        self.selected_role = None;
        self.draft = None;
        self.draft_base = None;
        self.reset_timeline();
        self.invalidate_mix();
        self.reload_video();
        self.save_prefs()
    }

    fn reload_video(&mut self) {
        self.stop();
        self.transport.position = 0.0;
        self.transport.range = None;
        self.preview_failed = false;
        self.texture = None;
        if let Some(display) = &mut self.display {
            display.clear();
        }
        self.info = None;
        self.load_video();
    }

    /// A newly downloaded video must not reset a guest's playhead, selection,
    /// recording or audio playback.
    fn load_video(&mut self) {
        let path = self
            .scene
            .media
            .video
            .as_deref()
            .and_then(|key| self.store.path(key).ok())
            // A video the host is missing was announced already and is still being asked for.
            .filter(|path| !self.guest() || path.is_file());
        if let Some(path) = &path {
            match media::probe(path) {
                Ok(info) => self.info = Some(info),
                Err(error) => self.failure(error),
            }
        }
        self.preview.load(self.local_video.clone().or(path));
    }

    fn refresh_media(&mut self, installed: Option<&str>) {
        if let Some(name) = installed {
            self.waves.states.remove(name);
        } else {
            self.waves.media_arrived();
        }
        // Leave an in-flight playback or microphone start alone. Future starts
        // will include recordings that were absent from the previous mix.
        self.transport.prepared = None;
        self.transport.stale = true;
        if self.info.is_none() && self.local_video.is_none()
            && (installed.is_none() || self.scene.media.video.as_deref() == installed)
            && self.scene.media.video.as_deref().and_then(|name| self.store.path(name).ok()).is_some_and(|path| path.is_file())
            && !self.preview_failed
        {
            self.load_video();
            self.preview_failed = self.info.is_none();
            self.preview.request(self.transport.position);
        }
    }

    /// Shows a new state of the scene and its trash, whoever changed it.
    fn adopt(&mut self, scene: Scene, trash: Vec<Line>) {
        let current_line = self.draft.as_ref().map(|draft| draft.id);
        let untouched = self
            .draft
            .as_ref()
            .is_some_and(|draft| self.scene.lines.iter().any(|line| line == draft));
        let video_changed = scene.media.video != self.scene.media.video;
        let changed = scene != self.scene || trash != self.trash;
        if scene != self.scene {
            self.assistant.changed();
            self.reconcile_timeline_drag(&scene);
            self.invalidate_mix();
            self.waves.retain_scene(&scene);
        }
        self.scene = scene;
        self.trash = trash;
        self.scene_generation += 1;
        if self.scene.free() {
            self.reconcile_free_selection();
        }
        self.selected.retain(|id| self.scene.lines.iter().any(|line| line.id == *id));
        if untouched {
            self.draft = current_line.and_then(|id| self.scene.lines.iter().find(|line| line.id == id).cloned());
            self.draft_base = self.draft.clone();
        }
        if video_changed {
            self.local_video = None;
            self.reload_video();
        }
        if changed {
            if !self.guest() {
                self.unread_scene = None;
            }
            self.persist_soon();
        }
    }

    /// The rules and undo history of the scene when no room is open. It starts afresh when
    /// the scene changed some other way: another scene opened, a room closed.
    fn document(&mut self) -> Option<&mut crate::room::State> {
        let generation = self.scene_generation;
        let Session::Local { document } = &mut self.session else { return None };
        if document.as_ref().is_some_and(|(seen, _)| *seen != generation) {
            *document = None;
        }
        let (name, scene, trash) = (&self.prefs.name, &self.scene, &self.trash);
        Some(&mut document.get_or_insert_with(|| (generation, crate::room::State::new(name.clone(), scene.clone(), trash.clone()))).1)
    }

    /// Changes the scene with the room's rules: through the room when one is open (a
    /// guest's edit waits in the queue and reports later), as the host of a room of one
    /// otherwise. Every change of the scene goes through here.
    fn apply_edit(&mut self, edit: Edit) -> Result<()> {
        let edit = self.rebased(edit);
        if let Some(session) = self.session.joined_mut() {
            // Edits wait in order while the connection is down and replay once afterwards.
            session.edit_queue.push_back((Uuid::new_v4().to_string(), edit));
            self.save_edit_queue();
            self.flush_edits();
            return Ok(());
        }
        if let Some(host) = self.session.host() {
            host.apply(edit)?;
            let snapshot = host.snapshot();
            self.take_snapshot(snapshot);
            return Ok(());
        }
        let name = self.prefs.name.clone();
        let Some(document) = self.document() else { return Ok(()) };
        document.edit(&name, edit, true)?;
        let (scene, trash) = (document.scene().clone(), document.trash().to_vec());
        self.adopt(scene, trash);
        if let Session::Local { document: Some((generation, _)) } = &mut self.session {
            *generation = self.scene_generation;
        }
        Ok(())
    }

    /// Whether the author has a step to undo (or redo). A guest's history lives with the
    /// host, so the guest may always try.
    fn can_undo(&self, redo: bool) -> bool {
        match &self.session {
            Session::Joined(session) => !redo || session.guest.can_redo(),
            Session::Hosting(session) => session.host.can_undo(redo),
            Session::Local { document } => document.as_ref().is_some_and(|(generation, document)| {
                *generation == self.scene_generation
                    && if redo { document.can_redo(&self.prefs.name) } else { document.can_undo(&self.prefs.name) }
            }),
        }
    }

    fn take_snapshot(&mut self, snapshot: Snapshot) {
        let switched = self.guest() && self.room_sessions.1 != snapshot.active_session;
        if switched {
            // Finish against the previous scene, before its id, lines and tracks change.
            self.pause_guest_work();
            self.draft = None;
            self.draft_base = None;
            self.selected.clear();
            self.selected_role = None;
            self.reset_timeline();
            self.stop();
            self.transport.range = None;
            self.transport.position = 0.0;
            self.preview.request(0.0);
            if self.close_scene_questions() {
                self.overlays.toast(self.prefs.locale.tr("editor.cancelled"));
            }
        }
        match &mut self.session {
            Session::Hosting(session) => session.revision = snapshot.revision,
            Session::Joined(session) => {
                session.shows(snapshot.revision);
                session.awaiting_snapshot = false;
            }
            Session::Local { .. } => {}
        }
        // A restarted host counts its pauses and retake requests from the beginning again.
        let latest = snapshot.signals.notices.last().map_or(0, |notice| notice.serial);
        self.notice_serial = self.notice_serial.map(|seen| if seen > latest { 0 } else { seen });
        self.pause_serial = self.pause_serial.map(|seen| seen.min(snapshot.signals.pause));
        self.notice_room(&snapshot);
        self.notice_arrivals(&snapshot);
        self.participants = snapshot.participants;
        self.room_sessions = (snapshot.sessions.clone(), snapshot.active_session.clone());
        self.moderators = snapshot.moderators;
        self.messages = snapshot.chat;
        self.adopt(snapshot.scene, snapshot.trash);
        self.confirm_installed_takes();
        self.apply_signals(snapshot.signals);
        if switched {
            self.restore_edit_queue();
        }
    }

    /// Closes the questions and effects of the scene that goes away: they name lines and roles
    /// the next one may have too. Returns whether there were any.
    fn close_scene_questions(&mut self) -> bool {
        let asked = self.prompt.take_if(|prompt| prompt.action.about_scene()).is_some();
        let open = asked || self.effect_draft.is_some();
        if open {
            self.fx_close(None);
        }
        open
    }

    /// Keep unsent work with its original scene across a switch or forced disconnect.
    fn pause_guest_work(&mut self) {
        let Some(session) = self.session.joined_mut() else { return };
        session.awaiting_snapshot = true;
        if !session.edit_queue.is_empty() {
            self.save_edit_queue();
        }
        self.stop_recording();
        if let Some(session) = self.session.joined_mut() {
            session.edit_queue.clear();
            session.confirmed.clear();
            session.edit_in_flight = false;
            session.edit_retry = None;
            session.delivered.clear();
        }
    }

    fn request_rename(&mut self, next: String) {
        if self.prefs.name == next { return; }
        match self.apply_edit(Edit::Rename(next.clone())) {
            Err(error) => self.failure(error),
            Ok(()) if self.guest() => {} // Save only after the room accepts the nickname.
            Ok(()) => self.accept_rename(next),
        }
    }

    fn accept_rename(&mut self, name: String) {
        self.prefs.name = name;
        self.dialogs.nickname.clone_from(&self.prefs.name);
        if let Err(error) = self.save_prefs() {
            self.failure(error);
        }
    }

    fn edit_room(&mut self, edit: Edit) {
        if let Err(error) = self.apply_edit(edit) {
            self.failure(error);
        }
    }

    /// Applies a structural change. Returns the id of a line it created, unless a guest's
    /// change is still on its way to the host.
    fn scene_op(&mut self, op: editor::SceneOp) -> Option<u64> {
        let before: BTreeSet<u64> = match &op {
            editor::SceneOp::CreateLine(_) if !self.guest() => self.scene.lines.iter().map(|line| line.id).collect(),
            _ => BTreeSet::new(),
        };
        let creates = matches!(op, editor::SceneOp::CreateLine(_)) && !self.guest();
        match self.apply_edit(Edit::Scene(op)) {
            Ok(()) => {
                self.refresh_draft();
                creates.then(|| self.scene.lines.iter().map(|line| line.id).find(|id| !before.contains(id))).flatten()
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
        self.apply_edit(Edit::PatchLines(patches))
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
        // A room opens only for the scene it was asked for, never for one opened later.
        let start_room = std::mem::take(&mut self.launch_after_open);
        if self.guest() || self.recording.is_some() || self.task.is_some() {
            self.overlays.toast(self.prefs.locale.tr("drop.busy"));
            return;
        }
        self.launching = false;
        let store = self.store.clone();
        let ext = archive::extension(&path).unwrap_or_default();
        if matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt") {
            self.import_subtitles(&path);
            return;
        }
        // Several embedded subtitle tracks: let the import form offer the choice.
        if subtitles.is_none() && archive::is_matroska(&path)
            && crate::mkv::subtitle_tracks(&path).is_ok_and(|tracks| tracks.len() > 1)
        {
            self.dialogs.open_video_form(path, start_room);
            self.window = Window::Files;
            return;
        }
        self.launch_after_open = start_room;
        let cancel = self.begin("task.importingScene");
        let (tx, ctx) = (self.events.clone(), self.ctx.clone());
        let acceleration = self.prefs.acceleration;
        self.job(move || {
            let progress = |stage, value| {
                ensure!(!cancel.load(Ordering::Relaxed), "Import canceled");
                let _ = tx.send(Event::ImportProgress(stage, value));
                ctx.request_repaint();
                Ok(())
            };
            Event::NewScene((|| {
                let mut scene = match ext.as_str() {
                    "dubline" => return archive::open_checked_cancellable(&path, &store, &cancel),
                    "zip" => return voxalike::import_checked(&path, &store, &cancel, || Ok(())),
                    ext if archive::VIDEO_EXTENSIONS.contains(&ext) => {
                        let notice = |problem| {
                            let _ = tx.send(Event::CodecNotice(problem));
                            ctx.request_repaint();
                        };
                        import::import_video(&store, &path, import::VideoImport {
                                // Subtitles dropped together with the video replace embedded ones.
                                lines: match &subtitles {
                                    Some(path) => Some(read_subtitles(path)?),
                                    None => None,
                                },
                                ..import::VideoImport::default()
                            }, acceleration, &progress, &notice)?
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
        if self.scene.protect_timings {
            self.failure(anyhow::anyhow!(self.prefs.locale.tr("editor.timingsProtected")));
            return;
        }
        let result = read_subtitles(path);
        match result {
            Ok(lines) => {
                let duration = self.info.map(|info| info.duration);
                if lines.iter().any(|line| duration.is_some_and(|duration| line.end > duration + 0.25)) {
                    self.failure(anyhow::anyhow!("A subtitle extends past the scene video"));
                } else if !lines.is_empty() {
                    self.edit_room(Edit::ImportLines(lines));
                }
            }
            Err(error) => self.failure(error),
        }
    }

    fn begin(&mut self, description: &str) -> Arc<AtomicBool> {
        self.diagnostic_log.start(description);
        let cancel = Arc::new(AtomicBool::new(false));
        // How the task ends is read from here: an older message is not its outcome.
        self.error = false;
        self.status.clear();
        self.task = Some(RenderTask {
            description: TaskLabel::Key(description.into()),
            progress: 0.0,
            cancel: cancel.clone(),
            output: None,
            scene: self.draft_scene(),
        });
        cancel
    }

    /// Remembers the file the task begun now writes.
    fn task_output(&mut self, path: &Path) {
        if let Some(task) = &mut self.task {
            task.output = Some(path.to_owned());
        }
    }

    fn save_project(&mut self) {
        self.save_project_checked(false);
    }

    /// Saves the project; a host first waits for participants whose changes are in flight.
    pub(in crate::studio) fn save_project_checked(&mut self, force: bool) {
        self.save_project_to(None, force);
    }

    // Recheck after the native picker closes. A guest can start recording or
    // finish an edit while the UI thread is blocked in that dialog.
    fn save_project_to(&mut self, path: Option<PathBuf>, force: bool) {
        let room = self.session.host().map(|host| host.save_state());
        if !force {
            let lang = self.prefs.locale;
            let mut reasons = BTreeMap::new();
            if let Some((snapshot, guests)) = &room {
                for (name, presence) in guests {
                    if let Some(reason) = presence.busy.as_deref() {
                        reasons.insert(name.as_str(), reason);
                    }
                }
                let signals = &snapshot.signals;
                for name in signals.recording.keys().chain(signals.free_recording.keys()) {
                    reasons.insert(name.as_str(), "recording");
                }
            }
            let own = self.own_presence();
            if let Some(reason) = own.busy.as_deref() {
                reasons.insert(self.prefs.name.as_str(), reason);
            }
            let busy: Vec<_> = reasons.into_iter()
                .map(|(name, reason)| format!("{name}: {}", lang.tr(&format!("snapshot.reason.{reason}"))))
                .collect();
            if !busy.is_empty() {
                let mut prompt = prompt::Prompt::confirm(
                    format!("{}\n\n{}", lang.tr("snapshot.notReady"), busy.join("\n")),
                    prompt::PromptAction::SaveAnyway(path),
                );
                prompt.confirm_key = "snapshot.force";
                prompt.cancel_key = "snapshot.cancel";
                prompt.third = Some("snapshot.retry");
                self.ask(prompt);
                return;
            }
        }
        let Some(path) = path else {
            drop(room);
            if let Some(chosen) = rfd::FileDialog::new()
                .set_file_name("Scene.dubline")
                .add_filter("Dubline project", &["dubline"])
                .save_file()
            {
                self.save_project_to(Some(chosen), force);
            }
            return;
        };
        let scene = room.map_or_else(|| self.scene.clone(), |(snapshot, _)| snapshot.scene);
        let (store, lang) = (self.store.clone(), self.prefs.locale);
        if !self.export_destination(&path) { return; }
        let cancel = self.begin("task.savingProject");
        let guest = self.session.guest().cloned();
        self.task_output(&path);
        self.job(move || {
            Event::Operation(
                cancel.clone(),
                guest.as_ref().map_or(Ok(()), |guest| guest.check_export(&store, &scene, true, &cancel))
                    .and_then(|()| archive::save_cancellable(&path, &scene, &store, &cancel))
                    .map(|()| lang.tf("status.saved", &[("path", &path.display())])),
                false,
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
        self.export_subtitles_to(format, &path);
    }

    fn export_subtitles_to(&mut self, format: Format, path: &Path) {
        if !self.export_destination(path) { return; }
        let snapshot = self.session.host().map(|host| host.snapshot());
        let scene = snapshot.as_ref().map_or(&self.scene, |snapshot| &snapshot.scene);
        match subtitles::serialize(&scene.lines, format).and_then(|text| {
            archive::atomic_write(path, |file| Ok(file.write_all(text.as_bytes())?))
        }) {
            Ok(()) => self.status(self.prefs.locale.tf("status.saved", &[("path", &path.display())])),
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
        self.export_pack_to(path);
    }

    fn export_pack_to(&mut self, path: PathBuf) {
        if !self.export_destination(&path) { return; }
        let scene = self.session.host().map_or_else(|| self.scene.clone(), |host| host.snapshot().scene);
        let (store, lang) = (self.store.clone(), self.prefs.locale);
        let cancel = self.begin("task.exportingPack");
        self.task_output(&path);
        self.job(move || {
            Event::Operation(
                cancel.clone(),
                voxalike::export_cancellable(&path, &store, &scene, &cancel)
                    .map(|()| lang.tf("status.saved", &[("path", &path.display())])),
                false,
            )
        });
    }

    // Exports belong to the user. Keep even a brand new file outside managed folders.
    fn export_destination(&mut self, path: &Path) -> bool {
        if workspace::managed_destination(self.store.root(), path) {
            self.failure(anyhow::anyhow!("{}", self.prefs.locale.tr("files.protectedAsset")));
            return false;
        }
        true
    }

    fn refresh_export_snapshot(&mut self) {
        if let Some(snapshot) = self.session.hosting().and_then(|session| session.host.since(session.revision)) {
            self.take_snapshot(snapshot);
        }
    }

    fn export_media(&mut self, video: Option<VideoExport>, stems: bool, selected: bool) {
        if !self.confirm_blind_export(video, stems, selected) {
            // A hidden take may arrive during the file picker. Including it requires
            // the explicit choice in the Blind Mode dialog.
            self.export_media_with(video, stems, selected, false);
        }
    }

    /// Returns true if the export must wait for the user's choice.
    fn confirm_blind_export(&mut self, video: Option<VideoExport>, stems: bool, selected: bool) -> bool {
        self.refresh_export_snapshot();
        // `blind.exportConfirm`: takes hidden by Blind Mode join the export only on request.
        let hidden = self
            .scene
            .lines
            .iter()
            .filter(|line| line.take.asset.is_some() && !self.can_hear(line, &line.take))
            .count()
            + self.scene.clips.iter().filter(|clip| !free::can_hear(&self.scene, clip, &self.prefs.name, self.local())).count();
        if hidden > 0 {
            let lang = self.prefs.locale;
            let mut prompt = prompt::Prompt::confirm(
                lang.tf("blind.exportConfirm", &[("n", &hidden)]),
                prompt::PromptAction::ExportBlind(video, stems, selected),
            );
            prompt.confirm_key = "blind.exportAll";
            prompt.third = Some("blind.exportAudible");
            self.ask(prompt);
            return true;
        }
        false
    }

    pub(in crate::studio) fn export_media_with(&mut self, video: Option<VideoExport>, stems: bool, selected: bool, include_hidden: bool) {
        let dialog = match video {
            // The file type that keeps the picture as it is comes first.
            Some(video) => {
                let types = self.video_file_types(video.quality);
                let dialog = rfd::FileDialog::new().set_file_name(format!("Video.{}", types[0].0.extension()));
                types.into_iter().fold(dialog, |dialog, (format, name)| dialog.add_filter(name, &[format.extension()]))
            }
            None => {
                let (label, ext) = if stems { ("Character stems", "zip") } else { ("Audio mix", "wav") };
                rfd::FileDialog::new().set_file_name(format!("{label}.{ext}")).add_filter(label, &[ext])
            }
        };
        let Some(path) = dialog.save_file() else {
            return;
        };
        self.export_media_to(path, video, stems, selected, include_hidden);
    }

    fn export_media_to(&mut self, path: PathBuf, video: Option<VideoExport>, stems: bool, selected: bool, include_hidden: bool) {
        let task = if video.is_some() { "task.exportingVideo" } else if stems { "task.exportingStems" } else { "task.exportingMix" };
        if !self.export_destination(&path) { return; }
        self.refresh_export_snapshot();
        // A Free scene exports up to its last sound (or the end of its video).
        let duration = if self.scene.free() { free::export_length(&self.scene, self.info.map(|video| video.duration)) } else { self.duration() };
        let (from, to) = if selected {
            let Some(range) = self.transport.range else {
                self.failure(anyhow::anyhow!("{}", self.prefs.locale.tr("files.rangeLost")));
                return;
            };
            range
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
        let lang = self.prefs.locale;
        let guest = self.session.guest().cloned();
        let cancel = self.begin(task);
        self.task_output(&path);
        let (tx, ctx) = (self.events.clone(), self.ctx.clone());
        self.job(move || {
            let progress = |progress: f32| {
                ensure!(!cancel.load(Ordering::Relaxed), "Export canceled");
                let _ = tx.send(Event::Progress(cancel.clone(), progress));
                ctx.request_repaint();
                Ok(())
            };
            let result = (|| {
                if let Some(guest) = &guest {
                    guest.check_export(&store, &scene, false, &cancel)?;
                }
                if stems {
                    export_stems(&path, &scene, &store, &cache, duration, &cancel, progress)?;
                } else {
                    let mut mixer = Mixer::prepare_cancellable(&scene, &store, None, None, &cache, &cancel)?;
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
                        ensure!(from < info.duration, "{}", lang.tf("files.videoEnd", &[("time", &clock(info.duration))]));
                        let options = video.options(info, from, if selected { to } else { info.duration }, acceleration);
                        workspace::ensure_space(archive::parent(&path), media::video_bytes(&options, fs::metadata(&source)?.len()))?;
                        media::export(&path, &source, &mut mixer, options, progress)?;
                    } else {
                        audio::check_range(from, to)?;
                        workspace::ensure_space(archive::parent(&path), audio::wav_bytes(to - from))?;
                        archive::atomic_write_cancellable(&path, &cancel, |file| {
                            mixer.output_wav(file, from, to, progress)
                        })?;
                    }
                }
                Ok(lang.tf("status.saved", &[("path", &path.display())]))
            })();
            Event::Operation(cancel, result, video.is_some_and(|options| options.signal))
        });
    }

    fn stop(&mut self) {
        if self.transport.arming.is_some() && self.status == self.prefs.locale.tr("tracks.buffering") {
            self.status.clear();
        }
        if self.transport.playback.as_ref().is_some_and(|p| p.update_position) && !self.background.hidden {
            self.preview.request(self.transport.position);
        }
        self.transport.stop();
    }

    fn invalidate_mix(&mut self) {
        if self.transport.arming.is_some() {
            self.status("record.prepareCancelled");
        }
        self.transport.invalidate();
    }

    fn queue_play(
        &mut self,
        from: f64,
        until: f64,
        update_position: bool,
        setup: impl FnOnce() -> Result<Mixer> + Send + 'static,
    ) {
        self.stop();
        self.transport.pending = true;
        self.transport.stale = false;
        let serial = self.transport.serial;
        self.job_or(
            move || Event::Output { serial, mixer: setup(), from, until, update_position },
            move |error| Event::Output { serial, mixer: Err(error), from, until, update_position },
        );
    }

    /// Where playback starts and stops: the selected range or the playhead to the end. A
    /// screening plays the whole scene for everyone, whatever is selected here.
    fn play_span(&self) -> (f64, f64) {
        self.transport.span_in(self.transport.range.filter(|_| !self.watching()), self.duration())
    }

    fn play(&mut self) {
        let (from, until) = self.play_span();
        if self.watching() {
            // The room hears of the start before the output reports its position.
            self.transport.position = from;
        }
        if let Some(mixer) = self.transport.prepared.clone() {
            self.stop();
            match Output::start_at(mixer, from, until, &self.prefs.output, self.transport.rate) {
                Ok(output) => {
                    output.set_volume(if self.muted { 0.0 } else { self.prefs.monitor_volume });
                    self.transport.playback = Some(Playback {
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
                self.playable(self.listening_scene()),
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
        let Some(reference) = self.scene.reference(line, self.duration()) else {
            self.status("reference.unavailable");
            return;
        };
        // `reference.useBacking`: the Background may hold only music, so it stands in for
        // the original voice only once the person agrees (per scene source).
        if reference.backing && !self.reference_backing.contains(&reference.asset) {
            self.ask(prompt::Prompt::confirm(
                self.prefs.locale.tr("reference.useBacking").to_owned(),
                prompt::PromptAction::ReferenceBacking(line.id, reference.asset),
            ));
            return;
        }
        if self.awaiting_file(&reference.asset) {
            return;
        }
        let (store, cache) = (self.store.clone(), self.mix_cache.clone());
        let (from, to, offset) = (reference.from, reference.to, reference.offset);
        self.queue_play(from, to, false, move || Mixer::reference_cached(&store.path(&reference.asset)?, offset, &cache));
    }

    fn can_hear(&self, line: &Line, take: &Take) -> bool {
        let author = take.recorded_by.as_deref().or_else(|| self.scene.owner(line));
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
        scene.clips.retain(|clip| free::can_hear(&self.scene, clip, &self.prefs.name, self.local()));
        scene
    }

    /// In a room, `scene` without the files the host is missing: the rest plays without them.
    fn playable(&self, mut scene: Scene) -> Scene {
        if !self.guest() {
            return scene;
        }
        let missing = |name: &str| self.session.guest().is_some_and(|guest| guest.needs_media(&self.store, name));
        if scene.original_audio().is_some_and(missing) {
            (scene.media.original, scene.media.original_track) = (None, -1);
        }
        if scene.backing_audio().is_some_and(missing) {
            (scene.media.backing, scene.media.backing_track) = (None, -1);
        }
        for line in &mut scene.lines {
            line.take.asset.take_if(|name| missing(name));
        }
        scene.clips.retain(|clip| !missing(&clip.asset));
        scene
    }

    fn awaiting_file(&mut self, name: &str) -> bool {
        if self.session.guest().is_some_and(|guest| guest.needs_media(&self.store, name)) {
            self.status("media.transfer.pendingFile");
            return true;
        }
        false
    }

    fn audition(&mut self, line: Line, take: Take) {
        if !self.can_hear(&line, &take) {
            self.status("status.takeHidden");
            return;
        }
        if take.asset.as_deref().is_some_and(|name| self.awaiting_file(name)) {
            return;
        }
        let (scene, store, cache) = (self.scene.clone(), self.store.clone(), self.mix_cache.clone());
        let length = take.duration.unwrap_or(line.end - line.start).max(0.1) + 1.0;
        self.queue_play(0.0, length, false, move || {
            Mixer::take_cached(&scene, &store, &line, &take, &cache)
        });
    }

    fn toggle_play(&mut self) {
        if self.transport.arming.is_some() {
            self.stop();
            return;
        }
        if self.watching() && self.session.host().is_none() {
            return;
        }
        if self.recording.is_some() {
            self.stop_recording();
            return;
        }
        if self.transport.playing() {
            self.stop();
        } else {
            self.play();
        }
        self.watch_sync();
    }

    fn select(&mut self, id: u64, multiple: bool) {
        if self.transport.arming.is_some() {
            self.stop();
        }
        if !multiple {
            self.selected.clear();
        }
        let mut id = id;
        if !self.selected.insert(id) && multiple {
            self.selected.remove(&id);
            // What acts on the selection starts from its current line, never from one left out.
            let Some(other) = self.selected.last().copied() else {
                self.draft = None;
                self.draft_base = None;
                return;
            };
            id = other;
        }
        if let Some(line) = self.scene.lines.iter().find(|line| line.id == id) {
            let (base, draft) = self.line_draft(line);
            self.draft = Some(draft);
            self.draft_base = Some(base);
            self.selected_role = Some(line.character.clone());
        }
    }

    /// Moves the playhead; playback continues from the new position, as in the original. The
    /// host of a screening takes everyone along, except during its countdown: nothing plays
    /// yet, and telling the room so would call the screening off.
    fn seek(&mut self, time: f64) {
        if self.recording.is_some() {
            return;
        }
        let watching = self.watching();
        let countdown = watching && self.watch.as_ref().is_some_and(|watch| watch.playing && self.host_now() < watch.at);
        let range = self.transport.range.take_if(|_| watching);
        // Playback of the current mix moves on the open device: no gap from reopening it.
        let moved = self.transport.seek_playing(time, self.duration());
        if range.is_some() {
            self.transport.range = range;
        }
        if moved {
            self.preview.request(self.transport.position);
            if !countdown {
                self.watch_sync();
            }
            return;
        }
        let resume = self.transport.playback.as_ref().is_some_and(|playback| playback.update_position)
            || self.transport.pending;
        self.stop();
        self.transport.position = time.clamp(0.0, self.duration());
        self.preview.request(self.transport.position);
        if resume {
            self.play();
        }
        if !countdown {
            self.watch_sync();
        }
    }

    /// Applies the room-wide pause and watch-together signals of a snapshot.
    fn apply_signals(&mut self, signals: crate::room::Signals) {
        if self.pause_serial.is_some_and(|serial| serial != signals.pause) {
            self.stop_recording();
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
        // Where others record in a Free scene; a mark seen before keeps its first sighting.
        let seen = std::mem::take(&mut self.free_view.recordings);
        self.free_view.recordings = signals
            .free_recording
            .iter()
            .filter(|(name, _)| **name != self.prefs.name)
            .map(|(name, mark)| {
                let at = seen.get(name).filter(|(old, _)| old == mark).map_or_else(Instant::now, |(_, at)| *at);
                (name.clone(), (mark.clone(), at))
            })
            .collect();
        self.peers = signals.peers.clone();
        self.banned = signals.banned;
        let previous = self.watch.as_ref().map(|watch| watch.serial);
        match &signals.watch {
            Some(watch) if previous != Some(watch.serial) => {
                self.watch_left = false;
                self.watch_started = None;
                self.stop_recording();
                self.stop();
                self.transport.position = watch.position.clamp(0.0, self.duration());
                self.preview.request(self.transport.position);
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
        let host = self.session.host().is_some();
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
        if self.transport.rate != watch.rate {
            self.transport.rate = watch.rate;
            self.stop();
        }
        let playing = self.transport.playing();
        let drifted = (self.transport.position - expected).abs() > 0.75;
        // Past its end the screening rests on the last picture: playing there would begin again
        // at the start. A participant a moment behind still hears the end.
        let resting = !watch.playing || expected >= self.duration();
        if !resting {
            if !playing {
                self.transport.position = expected;
                self.play();
            } else if !self.transport.pending && drifted {
                self.seek(expected);
            }
        } else if !playing || !watch.playing || drifted {
            if playing {
                self.stop();
            }
            if self.transport.position != expected {
                self.transport.position = expected;
                self.preview.request(expected);
            }
        }
        self.watch_started = Some(watch.serial);
    }

    /// Use the same audible sources and mix as normal playback, except for the
    /// take being replaced. Removing it before mixing also removes its ducking.
    fn recording_scene(&self, target: &RecordTarget) -> Scene {
        let mut scene = self.listening_scene();
        if let RecordTarget::Line(id) = target {
            scene.lines.retain(|line| line.id != *id);
        }
        self.playable(scene)
    }

    fn prepare_recording(&mut self, target: RecordTarget) {
        self.stop();
        let scene = self.recording_scene(&target);
        let (store, mix, cache) = (self.store.clone(), self.monitor.clone(), self.mix_cache.clone());
        let serial = self.transport.serial;
        let cancel = Arc::new(AtomicBool::new(false));
        self.transport.arming = Some((target, cancel.clone()));
        self.error = false;
        self.status = self.prefs.locale.tr("tracks.buffering").to_owned();
        self.job_or(
            move || Event::RecordMix(serial, Mixer::prepare_cancellable(&scene, &store, mix.as_ref(), None, &cache, &cancel)),
            move |error| Event::RecordMix(serial, Err(error)),
        );
    }

    fn recording_ready(&mut self, mixer: Result<Mixer>) {
        let Some((target, _)) = self.transport.arming.take() else { return };
        if self.recording.is_some() || self.background.hidden || self.task.is_some() || self.watching() && self.session.host().is_none() {
            self.status("record.prepareCancelled");
            return;
        }
        let volume = if self.muted { 0.0 } else { self.prefs.monitor_volume };
        let monitor = mixer.and_then(|mix| Output::recording_monitor(mix, &self.prefs.output, volume));
        let monitor = match monitor {
            Ok(output) => output,
            // A missing speaker or broken source must not disable microphone capture.
            Err(error) => {
                self.overlays.toast(format!("{} {error}", self.prefs.locale.tr("record.monitorFailed")));
                None
            }
        };
        match target {
            RecordTarget::Line(id) => {
                let Some(line) = self.scene.lines.iter().find(|line| line.id == id).cloned() else { return };
                if self.draft.as_ref().map(|draft| draft.id) != Some(id)
                    || self.scene.editor_mode != EditorMode::Dub
                    || self.guest() && !crate::permissions::owns(&self.scene, &line, &self.prefs.name)
                {
                    self.status("record.prepareCancelled");
                    return;
                }
                self.capture_line(line, monitor);
            }
            RecordTarget::Free(track, position) => {
                if self.scene.free() && self.transport.position == position {
                    self.capture_free(track, monitor);
                } else {
                    self.status("record.prepareCancelled");
                }
            }
        }
    }

    fn start_recording(&mut self) {
        if self.recording.is_some() || self.transport.arming.is_some() {
            self.stop_recording();
            return;
        }
        if self.scene.free() {
            // On the track in focus when this participant may record there.
            let me = self.prefs.name.clone();
            let focused = self.free_view.track.clone().filter(|id| {
                free::track(&self.scene, id).is_some_and(|track| track.deleted.is_none() && track.claimed_by.as_deref().is_none_or(|holder| holder == me))
                    && self.track_recorder(id).is_none()
            });
            self.start_free_recording(focused);
            return;
        }
        if self.scene.editor_mode == EditorMode::Edit {
            self.status("status.switchToDub");
            return;
        }
        let Some(line) = self
            .draft
            .as_ref()
            .and_then(|draft| self.scene.lines.iter().find(|line| line.id == draft.id))
            .cloned()
        else {
            self.status("status.selectLine");
            return;
        };
        if self.guest() && !crate::permissions::owns(&self.scene, &line, &self.prefs.name) {
            self.status("status.claimFirst");
            return;
        }
        if line.take.asset.is_some() && line.take_history.len() == model::MAX_HISTORY && line.take_history.iter().all(|take| take.pinned) {
            self.status("takeHistory.full");
            return;
        }
        self.prepare_recording(RecordTarget::Line(line.id));
    }

    fn capture_line(&mut self, line: Line, mut monitor: Option<Output>) {
        let preroll = if self.prefs.adr_cues { self.prefs.preroll.max(3.0) } else { self.prefs.preroll };
        let timing = audio::LineTiming::new(&line, preroll, self.duration());
        match Capture::start_line(&self.store, &self.prefs.input, self.prefs.mic_gain, timing) {
            Ok((key, input)) => {
                let (start, stop) = (timing.start, timing.stop);
                let clock = Instant::now();
                if let Some(output) = &mut monitor {
                    output.seek(start, stop);
                }
                self.transport.position = start;
                let cues = Arc::new(AtomicBool::new(false));
                if self.prefs.adr_cues && self.prefs.adr_volume > 0.0 && line.start - start >= 0.25
                {
                    let output = self.prefs.output.clone();
                    let cue_len = line.start - start;
                    let volume = self.prefs.adr_volume;
                    let ended = cues.clone();
                    // Native callback playback is opened on its own thread because cpal streams
                    // are thread-local. Capture uses the independent input clock.
                    std::thread::spawn(move || {
                        let _ = play_cues(&output, cue_len, volume, &ended);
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
                    monitor,
                    free: None,
                    line: line.id,
                    previous: line.take.id,
                    start,
                    stop,
                    clock,
                    cues,
                });
                self.status("status.recording");
            }
            Err(error) => self.failure(error),
        }
    }

    fn retire_recording_note(&self, key: &str) {
        if let Ok(note) = audio::partial_note(&self.store, key) {
            let _ = fs::remove_file(note);
        }
    }

    /// Keep the recovery marker through the WAV rename and the subsequent
    /// scene/queue write. In a room the host already saves during installation.
    fn commit_recording(&mut self, key: &str) {
        if self.local() && let Err(error) = self.persist() {
            self.failure(error);
            return;
        }
        self.retire_recording_note(key);
    }

    fn queue_recording(&mut self, entry: crate::recovery::PendingTake) -> Result<()> {
        let key = entry.take.asset.clone();
        self.pending.push(entry, self.upload_in_flight.as_deref())?;
        if let Some(key) = key { self.retire_recording_note(&key); }
        Ok(())
    }

    fn stop_recording(&mut self) {
        if self.transport.arming.is_some() {
            self.stop();
        }
        let Some(recording) = self.recording.take() else {
            return;
        };
        drop(recording.monitor);
        recording.cues.store(true, Ordering::Relaxed);
        self.preview.request(self.transport.position);
        match recording.input.finish(
            recording.key.clone(),
            &self.store,
            &self.prefs.name,
            recording.start,
            recording.clock,
        ) {
            Ok((mut take, partial)) => {
                take.upload_id = Some(Uuid::new_v4().to_string());
                if !self.prefs.check_recordings {
                    take.quality = None;
                }
                if let Some(track) = recording.free {
                    self.finish_free_recording(track, recording.start, take, partial);
                    return;
                }
                let (line, previous) = (recording.line, recording.previous);
                if self.guest() {
                    let entry = self.pending_entry(line, previous, take, None);
                    if let Err(error) = self.queue_recording(entry) {
                        self.failure(error.context("The take could not be kept for sending"));
                    } else if partial {
                        self.status("status.takeSavedInterrupted");
                    }
                    self.send_pending(true);
                } else {
                    match self.place_take(line, previous.clone(), take.clone()) {
                        Ok(()) => {
                            self.status(if partial { "status.takeSavedInterrupted" } else { "status.takeSaved" });
                            self.commit_recording(&recording.key);
                        }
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

    /// Starts recording a Free scene at the playhead on `track`: by default the track this
    /// participant holds, else the first free one, else a new track they hold. The recording
    /// stops by itself before the next clip of someone else on the track, or after
    /// [`free::MAX_RECORDING`]; the timeline grows with it.
    pub(crate) fn start_free_recording(&mut self, track: Option<String>) {
        if self.recording.is_some() {
            return;
        }
        if self.transport.arming.is_some() {
            self.stop();
            return;
        }
        self.prepare_recording(RecordTarget::Free(track, self.transport.position));
    }

    fn capture_free(&mut self, track: Option<String>, mut monitor: Option<Output>) {
        let name = self.prefs.name.clone();
        let track = match track.or_else(|| free::recording_track(&self.scene, &name)) {
            Some(track) => track,
            None => {
                let id = free::new_id();
                let title = free::next_track_name(&self.scene, self.prefs.locale.tr("free.track"));
                if let Err(error) = self.apply_edit(Edit::Free(FreeOp::AddTrack { id: id.clone(), name: title, claim: true })) {
                    self.failure(error);
                    return;
                }
                id
            }
        };
        let position = self.transport.position.max(0.0);
        // A guest's new track may still be on its way to the host: the room checks it then.
        let known = free::track(&self.scene, &track).is_some();
        if known && let Err(error) = free::can_record_at(&self.scene, &track, position, &name) {
            self.failure(error);
            return;
        }
        self.stop();
        match Capture::start_limited(&self.store, &self.prefs.input, self.prefs.mic_gain, free::MAX_RECORDING as u64) {
            Ok((key, input)) => {
                let latency = self.scene.take_latency.get(&name).copied().unwrap_or(0.0) / 1000.0;
                // Where the recording goes, so that a crash in the middle can still place it.
                let note = serde_json::json!({
                    "track": track,
                    "start": position,
                    "freeStart": position - latency,
                    "author": name,
                    "guest": self.guest(),
                    "scene": if self.guest() { self.room_sessions.1.clone() } else { self.prefs.active_scene.clone() },
                    "invite": if self.guest() { self.invite_input.trim().to_owned() } else { String::new() },
                });
                if let Ok(path) = audio::partial_note(&self.store, &key) {
                    let _ = fs::write(path, note.to_string());
                }
                let stop = if known { free::recording_limit(&self.scene, &track, position, &name) } else { position + free::MAX_RECORDING };
                self.transport.position = position;
                let clock = Instant::now();
                if let Some(output) = &mut monitor {
                    output.seek(position, stop);
                }
                self.recording = Some(Recording {
                    key,
                    input,
                    monitor,
                    line: 0,
                    free: Some(track),
                    previous: None,
                    start: position,
                    stop,
                    clock,
                    cues: Arc::default(),
                });
                self.status("status.recording");
            }
            Err(error) => self.failure(error),
        }
    }

    /// Places a finished Free recording where it was recorded: through the room for a guest
    /// (it waits among the unsent takes until the host has it), at once otherwise. One that
    /// cannot be placed is kept among the unsent takes for placing by hand.
    fn finish_free_recording(&mut self, track: String, position: f64, take: Take, partial: bool) {
        let name = self.prefs.name.clone();
        let latency = self.scene.take_latency.get(&name).copied().unwrap_or(0.0) / 1000.0;
        let start = take.audio_start.unwrap_or(position) - latency;
        let Some(asset) = take.asset.clone() else { return };
        let clip = free::recorded_clip(&track, asset, take.duration.unwrap_or(0.0), start, &name, take.upload_id.clone(), take.quality.clone());
        if self.guest() {
            let entry = self.pending_clip_entry(clip, take, None);
            if let Err(error) = self.queue_recording(entry) {
                self.failure(error.context("The take could not be kept for sending"));
            } else if partial {
                self.status("status.takeSavedInterrupted");
            }
            self.send_pending(true);
            return;
        }
        match self.apply_edit(Edit::Free(FreeOp::InstallClip(Box::new(clip.clone())))) {
            Ok(()) => {
                // The new clip is in hand at once.
                if let Some(placed) = self.scene.clips.iter().find(|placed| placed.upload_id.is_some() && placed.upload_id == clip.upload_id) {
                    self.free_view.clips = BTreeSet::from([placed.id.clone()]);
                    self.free_view.track = Some(placed.track.clone());
                }
                self.status(if partial { "status.takeSavedInterrupted" } else { "status.takeSaved" });
                self.commit_recording(&clip.asset);
            }
            Err(error) => {
                let reason = format!("{error:#}");
                let entry = self.pending_clip_entry(clip, take, Some(reason.clone()));
                if let Err(error) = self.queue_recording(entry) {
                    self.failure(error);
                    return;
                }
                self.failure(anyhow::anyhow!(self.prefs.locale.tf("unsent.kept", &[("reason", &reason)])));
            }
        }
    }

    /// A pending-take record for a Free recording of the room or scene open now.
    fn pending_clip_entry(&self, clip: Clip, take: Take, held: Option<String>) -> crate::recovery::PendingTake {
        let upload_id = clip.upload_id.clone().filter(|id| Uuid::parse_str(id).is_ok()).unwrap_or_else(|| Uuid::new_v4().to_string());
        let track = free::track(&self.scene, &clip.track).map(|track| track.name.clone()).unwrap_or_default();
        crate::recovery::PendingTake {
            upload_id: upload_id.clone(),
            scene: if self.guest() { self.room_sessions.1.clone() } else { self.prefs.active_scene.clone() },
            invite: if self.guest() { self.invite_input.trim().to_owned() } else { String::new() },
            line: 0,
            previous: None,
            take: Take { upload_id: Some(upload_id.clone()), asset: Some(clip.asset.clone()), ..take },
            recorded_at: model::timestamp_ms(),
            caption: String::new(),
            character: track,
            held,
            clip: Some(Clip { upload_id: Some(upload_id), ..clip }),
        }
    }

    /// Places an unsent Free recording by hand: on `track` from timeline second `start`,
    /// then sends it (a guest) or installs it (alone or hosting).
    pub(crate) fn place_unsent_clip(&mut self, id: &str, track: String, start: f64) {
        let Some(entry) = self.pending.get(id).cloned() else { return };
        if entry.clip.is_none() {
            return;
        }
        let moved = self.pending.update(id, |item| {
            if let Some(clip) = &mut item.clip {
                clip.track = track;
                clip.start = start.max(0.0);
            }
        });
        if let Err(error) = moved {
            self.failure(error);
            return;
        }
        self.retry_unsent(id);
    }

    /// Installs a take recorded here on `line` of the local or hosted scene.
    fn place_take(&mut self, line: u64, previous: Option<String>, take: Take) -> Result<()> {
        // Through the room when hosting, whatever its revision: guests move it all the time.
        self.apply_edit(Edit::InstallTake { line, previous, take: Box::new(take) })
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
            clip: None,
        }
    }

    /// Keeps a take that could not be installed among the unsent takes.
    fn keep_unplaced(&mut self, line: u64, previous: Option<String>, take: Take, error: &anyhow::Error) {
        let reason = format!("{error:#}");
        let entry = self.pending_entry(line, previous, take, Some(reason.clone()));
        if let Err(error) = self.queue_recording(entry) {
            self.failure(error);
            return;
        }
        let lang = self.prefs.locale;
        self.failure(anyhow::anyhow!(lang.tf("unsent.kept", &[("reason", &reason)])));
    }

    fn pending_here(&self, item: &crate::recovery::PendingTake) -> bool {
        if self.guest() {
            item.belongs_to(self.room_sessions.1.as_deref(), &self.invite_input)
        } else {
            item.invite.is_empty() && item.scene.is_some() && item.scene == self.prefs.active_scene
        }
    }

    /// An accepted take can reach us through a snapshot before (or instead of)
    /// the upload reply. Acknowledging it here also works while Edit pauses uploads.
    fn confirm_installed_takes(&mut self) {
        let confirmed: Vec<_> = self.pending.items().iter()
            .filter(|item| self.pending_here(item) && item.installed_in(&self.scene))
            .map(|item| item.upload_id.clone())
            .collect();
        if !confirmed.is_empty() && self.local() && let Err(error) = self.persist() {
            self.failure(error);
            return;
        }
        for id in confirmed {
            self.finish_upload(&id);
        }
    }

    fn finish_upload(&mut self, id: &str) {
        if self.upload_in_flight.as_deref() == Some(id) {
            self.upload_in_flight = None;
        }
        let Some(item) = self.pending.remove(id) else { return };
        if let Some(key) = &item.take.asset { self.retire_recording_note(key); }
        if !self.pending_here(&item) {
            return;
        }
        if let Some(session) = self.session.joined_mut() {
            session.delivered.push((item.upload_id, item.line, item.previous));
            if session.delivered.len() > 64 {
                session.delivered.remove(0);
            }
        }
        self.upload_failures = 0;
        self.last_upload = Instant::now() - Duration::from_secs(10);
    }

    /// Keep the entry and its file for recovery while letting later takes through.
    fn hold_unusable_recording(&mut self, id: &str, problem: &RecordingProblem) {
        let reason = self.prefs.locale.tr(problem.key());
        if let Err(error) = self.pending.hold(id, problem.key()) {
            self.failure(error);
        } else {
            self.overlays.toast(self.prefs.locale.tf("unsent.kept", &[("reason", &reason)]));
        }
        self.notice_upload(Some(reason));
        self.upload_failures = 0;
        self.last_upload = Instant::now() - Duration::from_secs(10);
    }

    /// Sends the oldest unsent take of this room, one at a time (`now`: without waiting for
    /// the retry interval).
    fn send_pending(&mut self, now: bool) {
        self.send_queued_take(now, None);
    }

    fn send_queued_take(&mut self, now: bool, requested: Option<&str>) {
        let Some(session) = self.session.joined() else { return };
        // Free scenes take recordings in either mode.
        if session.awaiting_snapshot || self.upload_in_flight.is_some()
            || self.recording.is_some()
            || self.scene.editor_mode == EditorMode::Edit && !self.scene.free()
            || (!now && self.last_upload.elapsed() < Duration::from_secs(5))
        {
            return;
        }
        let next = match requested {
            Some(id) => self.pending.get(id).filter(|entry| entry.held.is_none() && self.pending_here(entry)),
            None => self.pending.next(self.room_sessions.1.as_deref(), &self.invite_input),
        };
        let Some(mut entry) = next.cloned() else {
            return;
        };
        let guest = session.guest.for_scene(entry.scene.clone().or_else(|| self.room_sessions.1.clone()));
        if let Some(clip) = entry.clip.clone() {
            // The new track or claim it needs goes to the host first.
            if self.session.queued_edits() > 0 {
                return;
            }
            self.upload_in_flight = Some(entry.upload_id.clone());
            self.last_upload = Instant::now();
            let store = self.store.clone();
            let (id, failed) = (entry.upload_id.clone(), entry.upload_id.clone());
            self.job_or(
                move || Event::Uploaded(id, recording_here(&store, Some(&clip.asset)).and_then(|()| guest.upload_clip(&store, clip))),
                move |error| Event::Uploaded(failed, Err(error)),
            );
            return;
        }
        // A take recorded over this guest's own earlier take of the line follows it once the
        // room has installed that one.
        if let Some(row) = self.scene.lines.iter().find(|row| row.id == entry.line)
            && let Some(sent) = row.take.upload_id.as_ref()
            && *sent != entry.upload_id
            && self.session.joined().is_some_and(|session| {
                session.delivered.iter().any(|(id, line, previous)| id == sent && *line == entry.line && *previous == entry.previous)
            })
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
            move || {
                let here = recording_here(&store, entry.take.asset.as_deref());
                Event::Uploaded(id, here.and_then(|()| guest.upload(&store, entry.line, entry.previous, entry.take)))
            },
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
        let held = self.scene.editor_mode == EditorMode::Edit && !self.scene.free();
        if held && self.guest() && self.room_has_unsent() && self.upload_failures == 0 {
            self.upload_failures = 1;
            self.overlays.toast(self.prefs.locale.tr("toast.takeQueued"));
        }
        self.send_pending(false);
        if let Some(snapshot) = self.session.hosting().and_then(|session| session.host.since(session.revision)) {
            self.take_snapshot(snapshot);
        }
        if self.session.queued_edits() > 0 {
            self.flush_edits();
            self.ctx.request_repaint_after(Duration::from_millis(500));
        }
        let own = self.own_presence();
        if let Some(session) = self.session.hosting_mut() {
            self.remote_presence = session.host.presence(Some(own.clone()));
            self.peers = session.host.peers();
            if session.sessions_published.elapsed() > Duration::from_secs(5) {
                session.sessions_published = Instant::now();
                self.prefs.room_identity_used = model::timestamp_ms();
                // The list is kept current in memory as scenes are saved.
                let mut entries = self.library_entries.clone();
                entries.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.id.cmp(&b.id)));
                session.host.set_sessions(entries, self.prefs.active_scene.clone());
            }
        }
        let Some(session) = self.session.joined_mut() else { return };
        *session.poll_presence.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = own.clone();
        session.downloads.seek(self.transport.position);
        // Media this guest holds, offered to the others (refreshed while the room runs).
        let offer = (session.peer_announced.elapsed() > Duration::from_secs(20)).then(|| {
            self.scene
                .asset_refs()
                .into_iter()
                .filter(|name| self.scene.media.original_video.as_deref() != Some(*name))
                .map(str::to_owned)
                .collect::<Vec<String>>()
        });
        // Guests keep a live session that pushes room updates; they poll only hosts without.
        if session.link.is_none() && !session.live_refused && !session.polling {
            let (store, events, ctx) = (self.store.clone(), self.events.clone(), self.ctx.clone());
            session.link = Some(live::Live::start(&session.guest, store, self.guest_generation, events, ctx, session.downloads.0.clone()));
        }
        if let Some(live) = &session.link {
            live.set_presence(own);
            live.set_activity(self.download.as_ref().map(live::Progress::percent));
            if let (Some(server), Some(assets)) = (&session.peer_server, offer) {
                session.peer_announced = Instant::now();
                let (offer, guest, store) = (server.offer(), session.guest.clone(), self.store.clone());
                std::thread::spawn(move || {
                    let held = assets.into_iter().filter(|name| !guest.needs_media(&store, name)).collect();
                    guest.announce(offer.share(&store, held));
                });
            }
            return;
        }
        // Guests poll in the background and wake the window only when something it shows
        // changed (or every few seconds for the ping and the host clock).
        if !session.polling {
            session.polling = true;
            let guest = session.guest.clone();
            // Free scenes are edited together in any mode, like Edit mode.
            let fast = self.scene.editor_mode == EditorMode::Edit || self.scene.free();
            let delay = guest_interval(fast, &self.remote_presence).saturating_sub(session.last_poll.elapsed());
            let (generation, revision, store) = (self.guest_generation, session.revision, self.store.clone());
            let (ping, activity) = (self.ping, self.download.as_ref().map(live::Progress::percent));
            let gate = session.downloads.0.clone();
            let (events, ctx) = (self.events.clone(), self.ctx.clone());
            let (known_presence, known_peers) = (self.remote_presence.clone(), self.peers.clone());
            let inputs = session.poll_presence.clone();
            let offer = session.peer_server.as_ref().zip(offer).map(|(server, assets)| (server.offer(), assets));
            if offer.is_some() {
                session.peer_announced = Instant::now();
            }
            self.job_or(move || {
                Event::GuestSnapshot(
                    generation,
                    (|| {
                        std::thread::sleep(delay);
                        let mut peer = offer.map(|(offer, assets)| {
                            let held = assets.into_iter().filter(|name| !guest.needs_media(&store, name)).collect();
                            offer.share(&store, held)
                        });
                        let mut ping = ping;
                        let patience = Instant::now() + Duration::from_secs(3);
                        loop {
                            let started = Instant::now();
                            let own = inputs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                            let mut answer = guest.poll_full(revision, ping, activity, Some(own), peer.take())?;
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
                            if let Some(snapshot) = answer.snapshot.take() {
                                live::admit(&gate, &guest, &store, generation, &events, &ctx, snapshot);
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
            let event = match event {
                Event::TaskResult(owner, event) => {
                    if !self.accept_result(&owner) {
                        continue;
                    }
                    *event
                }
                event => event,
            };
            match event {
                Event::DiagnosticReport(result) => self.report_written(result),
                Event::NewScene(result) => {
                    self.task = None;
                    let start_room = std::mem::take(&mut self.launch_after_open);
                    let from_form = std::mem::take(&mut self.dialogs.importing_form);
                    self.dialogs.saved_packs = None;
                    match result.and_then(|mut scene| {
                        self.starter_track(&mut scene);
                        self.switch_document(Uuid::new_v4().to_string(), scene, Vec::new())
                    }) {
                        Ok(()) => {
                            self.diagnostic_log.finish("completed");
                            if from_form {
                                self.dialogs.form = Default::default();
                            }
                            self.selected.clear();
                            self.selected_role = None;
                            self.draft = None;
                            self.draft_base = None;
                            self.status("status.sceneLoaded");
                            if start_room && self.session.host().is_none() {
                                self.start_host();
                            }
                        }
                        Err(error) => {
                            self.diagnostic_log.finish("failed");
                            self.note_codec_problem(&error);
                            self.failure(error);
                        }
                    }
                }
                Event::CodecNotice(problem) => {
                    if !self.codec_problems.contains(&problem) {
                        self.codec_problems.push(problem);
                    }
                }
                Event::LocalVideo(result) => {
                    let task = self.task.take();
                    let obsolete = task.is_some_and(|task| task.scene != self.draft_scene());
                    self.diagnostic_log.finish(if result.is_err() { "failed" } else if obsolete { "cancelled" } else { "completed" });
                    match result {
                        // It belongs to a scene that is not open any more.
                        Ok(_) if obsolete => self.status("media.transfer.state.cancelled"),
                        Ok(path) => {
                            self.set_local_video(Some(path));
                            self.status("media.transfer.state.ready");
                        }
                        Err(error) => self.failure(error),
                    }
                }
                Event::Operation(owner, result, signal)
                    if self.task.as_ref().is_some_and(|task| Arc::ptr_eq(&task.cancel, &owner)) => {
                    self.diagnostic_log.finish(if result.is_ok() { "completed" } else if owner.load(Ordering::Relaxed) { "cancelled" } else { "failed" });
                    self.task = None;
                    match result {
                        Ok(message) => {
                            if signal {
                                let output = self.prefs.output.clone();
                                std::thread::spawn(move || {
                                    let _ = play_cues(&output, 0.4, 0.3, &AtomicBool::new(false));
                                });
                            }
                            self.status(message);
                        }
                        Err(error) => self.failure(error),
                    }
                }
                Event::RecordMix(serial, mixer) if serial == self.transport.serial => self.recording_ready(mixer),
                Event::Output { serial, mixer, from, until, update_position } if serial == self.transport.serial => {
                    self.transport.pending = false;
                    let output = mixer.and_then(|mixer| {
                        if update_position && !self.transport.stale {
                            self.transport.prepared = Some(mixer.clone());
                        }
                        let rate = if update_position { self.transport.rate } else { 1.0 };
                        Output::start_at(mixer, from, until, &self.prefs.output, rate)
                    });
                    match output {
                        Ok(output) => {
                            output.set_volume(if self.muted { 0.0 } else { self.prefs.monitor_volume });
                            self.transport.playback = Some(Playback {
                                output,
                                start: from,
                                until,
                                update_position,
                            })
                        }
                        Err(error) => self.failure(error),
                    }
                }
                Event::JoinProgress(attempt, fraction) => {
                    if let Some(task) = &mut self.task && Arc::ptr_eq(&task.cancel, &attempt) {
                        task.progress = fraction;
                    }
                }
                Event::Joined(attempt, result) if attempt.load(Ordering::Relaxed)
                    || self.task.as_ref().is_none_or(|task| !Arc::ptr_eq(&task.cancel, &attempt)) => {
                    if let Ok((guest, _)) = result {
                        std::thread::spawn(move || { let _ = guest.leave(); });
                    }
                    if self.task.as_ref().is_some_and(|task| Arc::ptr_eq(&task.cancel, &attempt)) {
                        self.task = None;
                        self.status("media.transfer.state.cancelled");
                    }
                }
                Event::Joined(_, result) => match result.and_then(|(guest, snapshot)| {
                    // Local work ends in the local scene, while that is still the open one.
                    self.stop_recording();
                    if self.unsaved.is_some() && let Err(error) = self.persist() {
                        std::thread::spawn(move || { let _ = guest.leave(); });
                        return Err(error);
                    }
                    Ok((guest, snapshot))
                }) {
                    Ok((guest, snapshot)) => {
                        self.task = None;
                        self.launching = false;
                        self.reset_timeline();
                        self.session = Session::Joined(Box::new(GuestSession::new(guest)));
                        self.joined_sharing();
                        self.guest_generation += 1;
                        if let Some(session) = self.session.joined() {
                            session.downloads.begin(session.guest.clone(), self.store.clone(), self.guest_generation,
                                self.events.clone(), self.ctx.clone(), snapshot.clone());
                        }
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
                        // Named scenes were restored by take_snapshot on the scene change.
                        if self.room_sessions.1.is_none() {
                            self.restore_edit_queue();
                        }
                        if hidden != self.prefs.hide_my_takes {
                            self.edit_room(Edit::BlindPreference(self.prefs.hide_my_takes));
                        }
                        self.entered_room(true);
                        self.status("status.connectedToRoom");
                    }
                    Err(error) => {
                        self.task = None;
                        if self.launching {
                            self.launch.error = match RoomError::find(&error) {
                                Some(RoomError::Incompatible { host }) => {
                                    let lang = self.prefs.locale;
                                    format!(
                                        "{}. {}",
                                        lang.tr("guestVersion.title"),
                                        lang.tf("guestVersion.message", &[("guest", &env!("CARGO_PKG_VERSION")), ("host", host)])
                                    )
                                }
                                _ => format!("{error:#}"),
                            };
                        }
                        self.failure(error);
                    }
                },
                Event::GuestSnapshot(generation, result) if generation == self.guest_generation => {
                    if let Some(session) = self.session.joined_mut() {
                        session.polling = false;
                        session.last_poll = Instant::now();
                    }
                    match result {
                        Ok((answer, rtt)) => {
                            let crate::room::PollAnswer { snapshot, time, presence, peers } = answer;
                            self.remote_presence = presence;
                            if self.offline > 0 {
                                self.diagnostic_log.restored += 1;
                                self.offline = 0;
                                self.overlays.toast(self.prefs.locale.tr("conn.restored"));
                                self.notice_restored();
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
                            self.diagnostic_log.poll_failed(&error);
                            let reason = RoomError::find(&error);
                            if reason == Some(&RoomError::Removed) {
                                self.removed_from_room();
                            } else if reason == Some(&RoomError::Expired) && !self.invite_input.is_empty() {
                                // The host forgot this guest after a long outage: join again.
                                self.offline += 1;
                                self.rejoin();
                            } else {
                                self.offline += 1;
                                if self.offline == 3 {
                                    self.overlays.toast(self.prefs.locale.tr("conn.lost"));
                                    self.notice_lost();
                                }
                            }
                        }
                    }
                }
                Event::Live(generation, event) if generation == self.guest_generation => self.live_event(event),
                Event::MoveProgress(done, total) => {
                    if let Some(task) = &mut self.task {
                        task.progress = if total == 0 { 1.0 } else { done as f32 / total as f32 };
                        task.description = if matches!(task.description, TaskLabel::VerifyingMove { .. }) {
                            TaskLabel::VerifyingMove { done: done >> 20, total: total >> 20 }
                        } else {
                            TaskLabel::Moving { done: done >> 20, total: total >> 20 }
                        };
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
                    let lang = self.prefs.locale;
                    let old_root = self.store.root().to_path_buf();
                    match result.and_then(|path| {
                        ensure!(self.local(), "Close the room before moving projects");
                        let store = Store::new(path.clone())?;
                        let library = Library::open(&store)?;
                        let previous = self.prefs.workspace.replace(path);
                        self.prefs.pending_workspace = None;
                        if let Err(error) = self.save_prefs() {
                            self.prefs.workspace = previous;
                            return Err(error);
                        }
                        self.store = store;
                        self.library = library;
                        self.reset_cache_scan();
                        self.storage_problem = None;
                        Ok(self.store.root().to_path_buf())
                    }) {
                        Ok(new_root) => {
                            // The switch is committed. Verify large files off the UI thread
                            // before removing any originals, including late arrivals.
                            if let Some(task) = &mut self.task {
                                task.description = TaskLabel::VerifyingMove { done: 0, total: 0 };
                                task.progress = 0.0;
                            }
                            let (tx, ctx) = (self.events.clone(), self.ctx.clone());
                            let fallback = old_root.clone();
                            let active = self.active_media();
                            self.job_or(move || {
                                Event::WorkspaceVerified(workspace::finish_move_with_progress(&old_root, &new_root, &active, |done, total| {
                                    let _ = tx.send(Event::MoveProgress(done, total));
                                    ctx.request_repaint();
                                }))
                            }, move |_| Event::WorkspaceVerified(vec![fallback]));
                        }
                        Err(error) => {
                            self.workspace_moving = false;
                            self.task = None;
                            match error.chain().find_map(|cause| cause.downcast_ref::<workspace::StorageError>()) {
                                Some(problem) => self.failure(anyhow::anyhow!(lang.tr(problem.key()))),
                                None => self.failure(anyhow::anyhow!(lang.tf("storage.error.io", &[("message", &format!("{error:#}"))]))),
                            }
                        }
                    }
                }
                Event::WorkspaceVerified(leftovers) => {
                    self.workspace_moving = false;
                    self.task = None;
                    self.invalidate_mix();
                    self.reload_video();
                    if leftovers.is_empty() {
                        self.status("status.workspaceMoved");
                    } else {
                        let paths: Vec<String> = leftovers.iter().take(3).map(|path| path.display().to_string()).collect();
                        self.failure(anyhow::anyhow!(self.prefs.locale.tf("storage.leftovers", &[("paths", &paths.join(", "))])));
                    }
                }
                Event::Rejoined(generation, result) if generation == self.guest_generation => {
                    let session = self.session.joined_mut();
                    match (result, session) {
                        (Ok(guest), Some(session)) => {
                            self.guest_generation += 1;
                            session.guest = guest;
                            session.polling = false;
                            session.revision = 0;
                            session.link = None;
                            session.downloads = live::Downloads::reconnecting();
                            self.download = None;
                            session.awaiting_snapshot = true;
                            session.confirmed.clear();
                            session.edit_in_flight = false;
                            session.edit_retry = None;
                            session.peer_announced = Instant::now() - Duration::from_secs(60);
                            self.apply_sharing();
                        }
                        (Ok(_), None) => {}
                        (Err(error), session) => {
                            self.diagnostic_log.poll_failed(&error);
                            if let Some(session) = session {
                                session.polling = false;
                            }
                            if RoomError::find(&error) == Some(&RoomError::Removed) {
                                self.removed_from_room();
                            }
                        }
                    }
                }
                Event::Rejoined(..) => {}
                Event::CacheFinished(id, action, result) => {
                    if self.cache_job == Some(id) {
                        self.cache_job = None;
                        match result {
                            Ok(size) => self.cache_size = size.map(|bytes| (Instant::now(), bytes)),
                            Err(error) if action == CacheAction::Clear => self.failure(error),
                            Err(error) => self.diagnostic_log.error(&error),
                        }
                        if let Some(next) = self.pending_trim.take() {
                            self.run_cache_job(next);
                        }
                    }
                }
                Event::Download(generation, progress) if generation == self.guest_generation => {
                    if let Some(name) = progress.as_ref().and_then(|p| p.installed.as_deref()) {
                        self.refresh_media(Some(name));
                    }
                    if let (Some(previous), Some(current)) = (&self.download, &progress)
                        && previous.started == current.started && previous.transfer.files_total > current.transfer.files_total
                    {
                        // Files already cached were verified before any new transfer started.
                        self.refresh_media(None);
                    }
                    self.download = progress;
                }
                Event::MediaFailed(generation, message) if generation == self.guest_generation => {
                    // Told once, however often a reconnection or a new update finds it again.
                    if self.session.joined_mut().is_some_and(|session| !session.media_told.insert(message.clone())) {
                        continue;
                    }
                    let label = self.prefs.locale.tr("media.transfer.state.failed");
                    self.diagnostic_log.media_failures += 1;
                    self.failure(anyhow::anyhow!("{label}: {message}"));
                }
                Event::MediaArrived(generation) if generation == self.guest_generation => {
                    if let Some(session) = self.session.joined_mut() {
                        session.media_told.clear();
                    }
                    self.refresh_media(None);
                }
                Event::FxPreview(serial, result) => self.fx_preview_ready(serial, result),
                Event::Tools(tools) => self.launch.tools = Some(tools),
                Event::UpdateReady(result) => {
                    self.task = None;
                    match result {
                        Ok(setup) => self.offer_update(setup),
                        Err(error) => self.failure(error),
                    }
                }
                Event::EditSent(generation, id, result) if generation == self.guest_generation => {
                    let Some(session) = self.session.joined_mut() else { continue };
                    if session.edit_queue.front().is_none_or(|(front, _)| *front != id) {
                        continue;
                    }
                    session.edit_in_flight = false;
                    let undo = matches!(session.edit_queue.front(), Some((_, Edit::UndoCaptionEdit | Edit::Redo)));
                    // These replies reject the session or scene, not the edit itself.
                    let answered = result.as_ref().err().is_none_or(|error| {
                        !matches!(RoomError::find(error), None | Some(RoomError::Expired | RoomError::SceneChanged))
                    });
                    let completed = if answered { session.edit_queue.pop_front() } else { None };
                    match result {
                        Ok(()) => {
                            session.edit_retry = None;
                            match completed {
                                Some((_, Edit::Rename(name))) => self.accept_rename(name),
                                Some((id, edit)) => session.confirm(id, edit),
                                None => {}
                            }
                            self.save_edit_queue();
                            if undo {
                                self.undo_result(Ok(()));
                            } else {
                                self.status("status.roomUpdated");
                            }
                        }
                        // The host refused it: dropping it keeps the queue moving.
                        Err(error) if answered => {
                            match completed {
                                Some((_, Edit::UpdateLine { expected, line })) => self.restore_rejected_draft(expected, line),
                                Some((_, Edit::PatchLines(patches))) if patches.len() == 1 => {
                                    let patch = &patches[0];
                                    let as_line = |fields: &editor::Fields| Line {
                                        id: patch.id,
                                        character: fields.character.clone(),
                                        caption: fields.caption.clone(),
                                        start: fields.start,
                                        end: fields.end,
                                        ..Line::default()
                                    };
                                    self.restore_rejected_draft(as_line(&patch.expected), as_line(&patch.value));
                                }
                                _ => {}
                            }
                            self.save_edit_queue();
                            if undo {
                                self.undo_result(Err(error));
                            } else {
                                self.failure(error);
                            }
                        }
                        Err(_) => session.edit_retry = Some(Instant::now() + Duration::from_secs(2)),
                    }
                    self.flush_edits();
                }
                Event::Uploaded(id, result) => {
                    if self.upload_in_flight.as_deref() == Some(id.as_str()) {
                        self.upload_in_flight = None;
                    }
                    // A snapshot may already have confirmed this job. Late errors
                    // must not mark the next upload as failed.
                    let Some(item) = self.pending.get(&id) else { continue };
                    if !self.pending_here(item) {
                        if result.is_ok() {
                            self.pending.remove(&id);
                        }
                        continue;
                    }
                    let lang = self.prefs.locale;
                    match result {
                        Ok(()) => {
                            // A quick upload must not hide that the microphone was lost.
                            let interrupted = lang.tr("status.takeSavedInterrupted");
                            if self.upload_failures > 0 {
                                self.overlays.toast(lang.tr("toast.takeSent"));
                            } else if self.overlays.toast.as_ref().is_none_or(|toast| toast.text != interrupted) {
                                self.status("status.takeUploaded");
                            }
                            self.finish_upload(&id);
                        }
                        Err(error) => {
                            self.diagnostic_log.error(&error);
                            // A folder that is away as a whole comes back with everything in
                            // it: until then the other takes go first.
                            if let Some(problem) = error.downcast_ref::<RecordingProblem>() {
                                if self.storage_problem.is_none() || matches!(problem, RecordingProblem::Damaged) {
                                    self.hold_unusable_recording(&id, problem);
                                    continue;
                                }
                                if self.pending.send_last(&id) {
                                    self.last_upload = Instant::now() - Duration::from_secs(10);
                                }
                            }
                            let message = format!("{error:#}");
                            let reason = RoomError::find(&error);
                            // This guest's own earlier take of the line moved it: the take
                            // follows once the room's update arrives.
                            let own = reason == Some(&RoomError::TakeChanged) && self.upload_failures < 3
                                && self.pending.get(&id).zip(self.session.joined()).is_some_and(|(item, session)| {
                                    session.delivered.iter().any(|(_, line, previous)| *line == item.line && *previous == item.previous)
                                });
                            // Rejections by the room will not succeed on a retry: the take is
                            // kept, held, for the person to decide.
                            let permanent = !own && reason.is_some_and(RoomError::keeps_take);
                            if permanent {
                                self.overlays.toast(lang.tf("unsent.kept", &[("reason", &message)]));
                                let _ = self.pending.update(&id, |item| item.held = Some(message.clone()));
                                self.upload_failures = 0;
                                self.notice_upload(Some(&message));
                            } else {
                                if self.upload_failures == 0 && !own {
                                    self.overlays.toast(lang.tr("toast.takeQueued"));
                                }
                                self.upload_failures += 1;
                                // Still not sent after a few tries: worth a word.
                                if self.upload_failures == 4 {
                                    self.notice_upload(None);
                                }
                            }
                        }
                    }
                }
                Event::Panicked(message, task) => {
                    // Release the task the failed job served, which would otherwise wait forever.
                    if task.is_some() && self.task.as_ref().map(|task| Arc::as_ptr(&task.cancel) as usize) == task {
                        self.diagnostic_log.finish("failed");
                        self.task = None;
                        self.workspace_moving = false;
                    }
                    self.failure(anyhow::anyhow!(message));
                }
                Event::Release(version) => {
                    self.release = version.filter(|release| release.version != self.prefs.dismissed_update);
                }
                Event::Wave(key, request, result) => self.waves.finish(key, request, result),
                Event::ImportProgress(stage, progress) => {
                    if let Some(task) = &mut self.task {
                        task.description = TaskLabel::Import(stage);
                        task.progress = progress.min(0.99);
                    }
                }
                Event::Progress(owner, progress) => {
                    if let Some(task) = &mut self.task && Arc::ptr_eq(&task.cancel, &owner) {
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
    let seconds = (stamp / 1000) as i64;
    let seconds = seconds + panels::local_offset_at(seconds);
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
    subtitles::parse(&subtitles::decode_text(&fs::read(path)?), format)
}

/// Plays the three beeps that end a countdown of `length` seconds, until `ended` is set.
fn play_cues(output: &str, length: f64, gain: f32, ended: &AtomicBool) -> Result<()> {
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
    if ended.load(Ordering::Relaxed) {
        return Ok(());
    }
    let playback = Output::start(Mixer::samples(samples)?, 0.0, length, output)?;
    let deadline = Instant::now() + Duration::from_secs_f64(length + 1.0);
    while !playback.done() && Instant::now() < deadline && !ended.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}

/// What a stem archive of `roles` stems lasting `duration` may take at most.
pub(crate) fn stems_bytes(roles: usize, duration: f64) -> u64 {
    roles as u64 * (audio::wav_bytes(duration) + 1024) + (1 << 20)
}

pub(crate) fn export_stems(
    path: &Path,
    scene: &Scene,
    store: &Store,
    cache: &audio::MixCache,
    duration: f64,
    cancel: &AtomicBool,
    progress: impl Fn(f32) -> Result<()>,
) -> Result<()> {
    audio::check_range(0.0, duration)?;
    if scene.free() {
        return export_track_stems(path, scene, store, cache, duration, cancel, progress);
    }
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
    // Stems are stored uncompressed when that is smaller; each is built in a temporary file.
    workspace::ensure_space(archive::parent(path), stems_bytes(roles.len(), duration))?;
    workspace::ensure_space(&std::env::temp_dir(), audio::wav_bytes(duration))?;
    archive::atomic_write_cancellable(path, cancel, |file| {
        let mut zip = zip::ZipWriter::new(file);
        for (index, role) in roles.iter().enumerate() {
            let mut temp = tempfile::tempfile()?;
            let mut mixer = Mixer::prepare_cancellable(scene, store, None, Some(role), cache, cancel)?;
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
            std::io::copy(&mut archive::Cancellable(temp, cancel), &mut zip)?;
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

/// A stem name safe for any file system.
fn stem_name(name: &str) -> String {
    let stem: String = name.chars().filter(|&char| !char.is_control() && !"/\\:*?\"<>|".contains(char)).take(72).collect();
    stem.trim().to_owned()
}

/// Stems of a Free scene: one WAV per track with clips, in track order, and the clips.
fn export_track_stems(
    path: &Path,
    scene: &Scene,
    store: &Store,
    cache: &audio::MixCache,
    duration: f64,
    cancel: &AtomicBool,
    progress: impl Fn(f32) -> Result<()>,
) -> Result<()> {
    let tracks: Vec<&model::FreeTrack> = free::live_tracks(scene).filter(|track| free::clips_on(scene, &track.id).next().is_some()).collect();
    ensure!(!tracks.is_empty(), "No recorded tracks to export");
    workspace::ensure_space(archive::parent(path), stems_bytes(tracks.len(), duration))?;
    workspace::ensure_space(&std::env::temp_dir(), audio::wav_bytes(duration))?;
    archive::atomic_write_cancellable(path, cancel, |file| {
        let mut zip = zip::ZipWriter::new(file);
        for (index, track) in tracks.iter().enumerate() {
            let mut temp = tempfile::tempfile()?;
            let mut mixer = Mixer::prepare_cancellable(scene, store, None, Some(&track.id), cache, cancel)?;
            mixer.output_wav(&mut temp, 0.0, duration, |p| progress((index as f32 + p) / tracks.len() as f32))?;
            zip.start_file(format!("{:02} {}.wav", index + 1, stem_name(&track.name)), archive::options(true, temp.metadata()?.len()))?;
            use std::io::{Seek, SeekFrom};
            temp.seek(SeekFrom::Start(0))?;
            std::io::copy(&mut archive::Cancellable(temp, cancel), &mut zip)?;
        }
        zip.start_file("timeline.tsv", archive::options(true, 0))?;
        writeln!(zip, "track\tstart\tend\tsource_in\tsource_out\tgain\trecorded_by")?;
        let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        for track in &tracks {
            for clip in free::clips_on(scene, &track.id) {
                writeln!(
                    zip,
                    "{}\t{:.3}\t{:.3}\t{:.3}\t{:.3}\t{:.3}\t{}",
                    quote(&track.name),
                    clip.start,
                    clip.end(),
                    clip.source_in,
                    clip.source_out,
                    clip.gain,
                    quote(&clip.recorded_by)
                )?;
            }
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
        self.background_logic(ctx, frame);
        self.process_events();
        self.poll_assistant();
        self.notice_task();
        // While hidden no pass reads input, so what the last one saw is still there.
        let dropped: Vec<PathBuf> = if self.background.hidden {
            Vec::new()
        } else {
            ctx.input(|input| input.raw.dropped_files.iter().map(|file| file.path().to_owned()).collect())
        };
        if !dropped.is_empty() {
            self.open_dropped(dropped);
        }
        if !self.background.hidden || self.prefs.tray.watch_audio {
            self.follow_watch(ctx);
        }
        if let Some(request) = crate::desktop::incoming() {
            self.restore_window();
            if let Some(path) = request {
                self.open_path(path);
            }
        }
        let close = ctx.input(|input| input.viewport().close_requested()) && !self.close_confirmed;
        if close && !std::mem::take(&mut self.background.quitting) && self.close_hides() {
            // The room and the work in progress carry on in the notification area.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_to_tray();
        } else if close {
            // Closing with a take, export or save in progress asks first.
            let saved = self.persist().is_ok();
            if let Some(reasons) = self.unfinished_work(saved) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.ask_to_close(&reasons, prompt::PromptAction::CloseAnyway);
            } else {
                // Settings waiting for their debounce go to disk too.
                self.save_pending(true);
            }
        }
        let recording = self.recording.as_ref().filter(|recording| recording.free.is_none()).map(|recording| recording.line);
        if recording != self.sent_recording && (self.session.host().is_some() || self.guest()) {
            self.sent_recording = recording;
            self.edit_room(Edit::Recording(recording));
        }
        let free_recording = self.recording.as_ref().and_then(|recording| {
            recording.free.clone().map(|track| FreeRecording { track, start: recording.start })
        });
        if free_recording != self.sent_free_recording && (self.session.host().is_some() || self.guest()) {
            self.sent_free_recording = free_recording.clone();
            self.edit_room(Edit::Free(FreeOp::Recording(free_recording)));
        }
        if self.removed {
            self.removed_dialog(ctx);
        }
        if self.session.host().is_some() || self.guest() {
            self.poll();
            // Room events wake the window (the host's waker, guest poll answers); this
            // only keeps clocks and the published session list going, and retries uploads,
            // which hidden can wait a little longer.
            ctx.request_repaint_after(Duration::from_secs(if self.background.hidden { 5 } else { 1 }));
        }
        self.save_pending(false);
        // With wgpu the GPU converts decoded frames itself; without (or before), RGBA.
        if !self.display_checked
            && let Some(render_state) = frame.wgpu_render_state()
        {
            self.display_checked = true;
            self.display = crate::display::Display::new(render_state, egui::Id::unique("video-preview"));
            self.preview.set_planes(self.display.is_some());
        }
        // Hidden, the decoder is let go and no frame goes to the GPU.
        let frame = if self.background.hidden { None } else { self.preview.frame() };
        if let Some(result) = frame {
            match result {
                // The display sends a frame up once, however often the reader hands it out.
                Ok(PreviewFrame::Planes(frame)) => match &mut self.display {
                    Some(display) => {
                        display.show(frame);
                        self.texture = None;
                        self.uploaded = None;
                    }
                    None => self.preview.set_planes(false),
                },
                // The reader answers requests within one video frame with the same frame:
                // it is uploaded once.
                Ok(PreviewFrame::Rgba(frame)) if self.texture.is_some() && self.uploaded.as_ref().is_some_and(|last| Arc::ptr_eq(last, &frame.rgba)) => {}
                Ok(PreviewFrame::Rgba(frame)) => {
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
                    self.note_codec_problem(&error);
                    self.failure(error);
                }
                Err(_) => {}
            }
        }
        if let Some(recording) = &mut self.recording {
            if let Some(error) = recording.monitor.as_ref().and_then(Output::error) {
                recording.monitor = None;
                self.overlays.toast(format!("{} {error}", self.prefs.locale.tr("record.monitorFailed")));
            }
            self.transport.position =
                (recording.start + recording.clock.elapsed().as_secs_f64()).min(recording.stop);
            self.preview.request_playing(self.transport.position);
            // Without its microphone the recording would run on while nothing is kept.
            if self.transport.position >= recording.stop || recording.input.line_finished() || recording.input.failed() {
                self.stop_recording();
            }
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if let Some(playback) = &self.transport.playback {
            if playback.update_position {
                self.transport.position =
                    (playback.start + playback.output.elapsed().as_secs_f64()).min(playback.until);
                if !self.background.hidden {
                    self.preview.request_playing(self.transport.position);
                }
            }
            if let Some(error) = playback.output.error() {
                self.failure(anyhow::anyhow!("{error}"));
                self.stop();
            } else if playback.output.done() {
                self.stop();
            }
            // The device plays on its own; hidden, only its end and the screening are watched.
            ctx.request_repaint_after(Duration::from_millis(if self.background.hidden { 250 } else { 16 }));
        }
        self.sync_tray();
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.interface(ui);
    }
}

impl Studio {
    /// One frame of the whole interface, keyboard included.
    fn interface(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let typed = std::mem::take(&mut self.typing);
        if self.launching {
            self.entry_screen(ui);
            self.new_scene_dialog(&ctx);
            self.prompt_dialog(&ctx);
            self.audio_setup_frame(&ctx);
            self.codec_help(&ctx);
            self.overlays(&ctx);
            self.drop_overlay(&ctx);
            widgets::stock_focus_ring(&ctx);
            return;
        }
        self.shortcut_key(&ctx);
        if !self.workspace_moving && !ctx.text_edit_focused() && !self.dialog_open() {
            self.main_hotkeys(&ctx, typed);
        }
        if self.fullscreen && !self.native.popped {
            self.viewer(ui);
            // Keep anything that blocks the player's shortcuts visible and dismissible.
            self.dialogs(&ctx);
            self.prompt_dialog(&ctx);
            if self.setup.wizard.is_some() {
                self.audio_setup_frame(&ctx);
            }
            widgets::stock_focus_ring(&ctx);
            self.typing = ctx.text_edit_focused();
            return;
        }
        if self.workspace_moving {
            ui.add_enabled_ui(false, |ui| self.workspace(ui));
        } else {
            self.workspace(ui);
            self.dialogs(&ctx);
            self.new_scene_dialog(&ctx);
            self.prompt_dialog(&ctx);
            self.consent_dialog(&ctx);
            self.audio_setup_frame(&ctx);
        }
        self.codec_help(&ctx);
        self.overlays(&ctx);
        self.drop_overlay(&ctx);
        // Leaving the video window out of the pass that hides the studio closes it, so that
        // no window of Dubline is drawn while hidden; it comes back with the studio.
        if !self.background.hidden {
            self.video_window(&ctx);
        }
        widgets::stock_focus_ring(&ctx);
        self.typing = ctx.text_edit_focused();
    }

    /// Whether a dialog or a question lies over the studio: no key goes past it. In full
    /// screen those that wait for the workspace are not shown.
    fn dialog_open(&self) -> bool {
        let covered = self.fullscreen && !self.native.popped;
        self.window != Window::None
            || self.prompt.is_some()
            || self.setup.wizard.is_some()
            || self.removed
            || !covered && (self.consent.is_some() || self.dialogs.new_scene.is_some())
    }

    /// The shortcuts of the main window. One press of Escape does one thing: when it leaves a
    /// text field (`typed`: one had the focus in the last pass), cancels a drag or closes the
    /// filter picker, the selection and the range stay.
    fn main_hotkeys(&mut self, ctx: &Context, typed: bool) {
        let tl = &self.tl;
        let timeline = !self.expanded
            && (self.clip_drag.is_some() || tl.take_drag.is_some() || tl.selecting.is_some() || self.free_view.gesture.is_some() || tl.picker && !self.scene.free());
        if self.fullscreen || !(typed || timeline) {
            self.guarded_hotkeys(ctx);
            return;
        }
        let saved = ctx.input_mut(|input| {
            let saved = input.events.clone();
            input.events.retain(|event| !matches!(event, egui::Event::Key { key: egui::Key::Escape, .. }));
            saved
        });
        self.guarded_hotkeys(ctx);
        ctx.input_mut(|input| input.events = saved);
    }
}

impl Studio {
    fn open_scene_dialog(&mut self) {
        if self.task.is_none()
            && self.recording.is_none()
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("Video, project or pack", &[archive::VIDEO_EXTENSIONS, &["dubline", "zip"]].concat())
                .pick_file()
        {
            self.open_path(path);
        }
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
                            && self.line_visible(line)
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
        let start = self.transport.position.min((duration - 0.1).max(0.0));
        // `apply_op` gives the line the next free id.
        let line = Line {
            id: 0,
            character: role,
            caption: String::new(),
            start,
            end: (start + 2.0).min(duration).max(start + 0.1),
            ..Line::default()
        };
        if let Some(created) = self.scene_op(editor::SceneOp::CreateLine(line)) {
            self.select(created, false);
        } else if self.session.host().is_some() {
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
            self.seek(self.transport.position - 3.0);
        }
        if plain(egui::Key::K) {
            self.stop();
            self.watch_sync();
        }
        if plain(egui::Key::L) {
            self.seek(self.transport.position + 3.0);
        }
        if plain(egui::Key::F) {
            self.toggle_fullscreen();
        }
        // A Free scene edits clips on tracks instead of lines.
        if self.scene.free() {
            self.free_keys(ctx);
            return;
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
            } else if self.transport.range.take().is_none() && self.selected.len() > 1 {
                self.selected.clear();
                self.draft = None;
            }
        }
        if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::F)) {
            self.show_search = true;
            self.focus_search = true;
        }
        let editing = self.scene.editor_mode == EditorMode::Edit && self.recording.is_none();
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
                self.seek(self.transport.position + 3.0_f64.copysign(delta));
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
            if direction != 0 {
                self.shift_tracks(direction);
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

    /// The keys of a Free scene besides the shared transport keys: clip editing, the
    /// arrows (nudging a selection, seeking otherwise), Escape and undo.
    fn free_keys(&mut self, ctx: &Context) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.fullscreen {
                self.toggle_fullscreen();
            } else {
                self.transport.range = None;
            }
        }
        let nudged = self.free_hotkeys(ctx);
        let delta = ctx.input(|i| {
            if i.modifiers.alt || i.modifiers.command {
                0.0
            } else if i.key_pressed(egui::Key::ArrowLeft) {
                -3.0
            } else if i.key_pressed(egui::Key::ArrowRight) {
                3.0
            } else {
                0.0
            }
        });
        if !nudged && delta != 0.0 {
            self.seek(self.transport.position + delta);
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
        if self.recording.is_some() || self.watching() && self.session.host().is_none() {
            return;
        }
        let me = self.prefs.name.clone();
        let mut lines: Vec<&Line> = self.scene.lines.iter().filter(|line| self.line_visible(line)).collect();
        if !self.local() && self.scene.editor_mode != EditorMode::Edit && lines.iter().any(|line| self.line_owner(line).as_deref() == Some(me.as_str())) {
            lines.retain(|line| self.line_owner(line).as_deref() == Some(me.as_str()));
        }
        lines.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
        let index = self.draft.as_ref().and_then(|draft| lines.iter().position(|line| line.id == draft.id));
        let target = match index {
            Some(index) if forward => lines.get(index + 1),
            Some(index) => index.checked_sub(1).and_then(|index| lines.get(index)),
            None if forward => lines.iter().find(|line| line.start > self.transport.position + 0.01).or(lines.first()),
            None => lines.iter().rev().find(|line| line.start < self.transport.position - 0.01).or(lines.last()),
        };
        let Some((id, start)) = target.map(|line| (line.id, line.start)) else {
            return;
        };
        self.reveal_line(id);
        self.seek((start - self.prefs.preroll).max(0.0));
    }

    /// Enter plays the selected line's take, O its original voice.
    fn play_selected(&mut self, original: bool) {
        if self.recording.is_some() || self.watching() && self.session.host().is_none() {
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
            .unwrap_or((self.transport.position, if forward { 0 } else { u64::MAX }));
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

    /// Reports how undoing one's last room edit went.
    fn undo_result(&mut self, result: Result<()>) {
        let lang = self.prefs.locale;
        let message = match result {
            Ok(()) => lang.tr("editor.undone").to_owned(),
            Err(error) if RoomError::find(&error) == Some(&RoomError::NothingToUndo) => lang.tr("editor.undoNothing").to_owned(),
            Err(error) => format!("{error:#}"),
        };
        self.overlays.toast(message);
    }

    fn undo_edit(&mut self, redo: bool) {
        let edit = if redo { Edit::Redo } else { Edit::UndoCaptionEdit };
        if self.guest() {
            if self.can_undo(redo) {
                // Queued behind the edits it may undo; the answer arrives as `EditSent`.
                self.edit_room(edit);
            }
            return;
        }
        let before = self.scene.clone();
        match self.apply_edit(edit) {
            Ok(()) => {
                self.refresh_draft();
                let lang = self.prefs.locale;
                let what = lang.tr(change_kind(&before, &self.scene));
                let (text, label, action) = if redo {
                    (lang.tf("undo.redone", &[("what", &what)]), lang.tr("undo.undo"), overlays::ToastAction::Undo)
                } else {
                    (lang.tf("undo.undone", &[("what", &what)]), lang.tr("undo.redo"), overlays::ToastAction::Redo)
                };
                self.overlays.toast_history(text, label.to_owned(), action);
            }
            Err(error) => self.undo_result(Err(error)),
        }
    }

    fn delete_lines(&mut self, ids: BTreeSet<u64>) {
        if self.scene.protect_timings || self.scene.editor_mode != EditorMode::Edit || self.recording.is_some() {
            return;
        }
        self.scene_op(editor::SceneOp::DeleteLines(ids.into_iter().collect()));
        self.refresh_draft();
    }

    fn trash_dialog(&mut self, ui: &mut Ui) {
        use widgets::{CssButton, Kind};
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        // A Free scene keeps deleted tracks, with their clips, here.
        if self.scene.free() {
            self.track_trash(ui);
            return;
        }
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
        let can_restore = self.scene.editor_mode == EditorMode::Edit && self.can_moderate() && !self.scene.protect_timings;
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
            // `host_trash_purge`: moderators in Edit mode, the host at any time.
            let can_purge = !self.guest() || self.scene.editor_mode == EditorMode::Edit;
            if self.can_moderate()
                && ui
                    .add_enabled(can_purge && !selected.is_empty(), CssButton::new(Kind::Delete, lang.tf("trash.purge", &[("n", &selected.len())])))
                    .clicked()
            {
                action = Some((true, selected.iter().copied().collect()));
            }
        });
        if !can_restore {
            ui.label(RichText::new(lang.tr(if self.scene.editor_mode != EditorMode::Edit { "help.mode" } else { "help.moderator" })).size(11.0).color(palette.muted));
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

    /// The trashed tracks of a Free scene: restored or removed for good by the host and
    /// moderators.
    fn track_trash(&mut self, ui: &mut Ui) {
        use widgets::{CssButton, Kind};
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        ui.label(RichText::new(lang.tr("free.trashHelp")).size(12.0).color(palette.secondary));
        let tracks: Vec<model::FreeTrack> = free::trashed_tracks(&self.scene).cloned().collect();
        let can = self.can_moderate() && self.recording.is_none();
        if !self.can_moderate() {
            ui.label(RichText::new(lang.tr("help.moderator")).size(11.0).color(palette.muted));
        }
        if tracks.is_empty() {
            ui.vertical_centered(|ui| ui.label(RichText::new(lang.tr("trash.empty")).size(12.0).color(palette.muted)));
            return;
        }
        let mut action: Option<(bool, String)> = None;
        egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
            for track in &tracks {
                let clips: Vec<&Clip> = free::clips_on(&self.scene, &track.id).collect();
                let owners: BTreeSet<&str> = clips.iter().map(|clip| clip.recorded_by.as_str()).collect();
                egui::Frame::new()
                    .fill(palette.raised)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&track.name).font(layout::bold(12.0)).color(palette.text));
                            let length: f64 = clips.iter().map(|clip| clip.length()).sum();
                            let mut meta = lang.tf("free.trackClips", &[("n", &clips.len())]);
                            if !clips.is_empty() {
                                meta += &format!(" · {:.1} s", length);
                            }
                            if !self.local() && !owners.is_empty() {
                                meta += &format!(" · {}", owners.into_iter().collect::<Vec<_>>().join(", "));
                            }
                            if let Some(when) = track.deleted {
                                meta += &format!(" · {}", local_date(when));
                            }
                            let width = (ui.available_width() - 210.0).max(20.0);
                            widgets::label_in(ui, [width, 18.0], egui::Label::new(RichText::new(meta).size(11.0).color(palette.muted)).truncate());
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_enabled_ui(can, |ui| {
                                    if ui.add(CssButton::new(Kind::Delete, lang.tr("free.purge"))).clicked() {
                                        action = Some((true, track.id.clone()));
                                    }
                                    if ui.add(CssButton::new(Kind::Play, lang.tr("free.restore"))).clicked() {
                                        action = Some((false, track.id.clone()));
                                    }
                                });
                            });
                        });
                    });
            }
        });
        match action {
            Some((false, track)) => {
                self.free_edit(FreeOp::RestoreTrack { track });
            }
            Some((true, track)) => {
                let name = free::track(&self.scene, &track).map(|row| row.name.clone()).unwrap_or_default();
                let clips = free::clips_on(&self.scene, &track).count();
                let mut prompt = prompt::Prompt::confirm(lang.tf("free.purgeConfirm", &[("name", &name), ("n", &clips)]), prompt::PromptAction::PurgeFreeTrack(track));
                prompt.danger = true;
                self.ask(prompt);
            }
            None => {}
        }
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
            self.ask_new_scene(dialogs::NewSceneFrom::Library);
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
                                    // The kind of a scene never changes: Free scenes say so.
                                    let (kind, fill, color) = if entry.free {
                                        (format!("🎙 {}", lang.tr("kind.free")), palette.success_soft, palette.success)
                                    } else {
                                        (format!("🎬 {}", lang.tr("kind.dub")), palette.control, palette.secondary)
                                    };
                                    widgets::tag(ui, &kind, fill, color);
                                    if active {
                                        widgets::tag(ui, lang.tr("sessions.active"), palette.accent_soft, palette.accent_text);
                                    }
                                });
                                let kind = lang.tr(if entry.kind == "pack" { "sessions.kind.pack" } else { "sessions.kind.custom" });
                                let progress = if entry.free {
                                    lang.tf("free.clipCount", &[("n", &entry.clips)])
                                } else {
                                    lang.tf("sessions.progress", &[("recorded", &entry.recorded), ("total", &entry.lines)])
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "{kind} · {} · {}",
                                        progress,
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
        if let Session::Local { document: Some((_, document)) } = &self.session {
            keep.extend(document.undo_assets());
        }
        if let Some(host) = self.session.host() {
            keep.extend(host.undo_assets());
        }
        keep.extend(self.pending.assets().cloned());
        keep.extend(self.free_clipboard.iter().map(|clip| clip.asset.clone()));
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

    /// Only a missing file means there are no queued edits. An I/O error must
    /// never turn a read-modify-write into a replacement of the whole file.
    fn edit_queue_bytes(&self) -> Result<Vec<u8>> {
        match fs::read(self.edit_queue_path()) {
            Ok(bytes) => Ok(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(b"{}".to_vec()),
            Err(error) => Err(error.into()),
        }
    }

    fn save_edit_queue(&mut self) {
        if let Err(error) = self.write_edit_queue() {
            self.failure(error.context("Could not save pending room edits"));
        }
    }

    /// Keep other rooms' entries as written, even when they contain newer edits.
    fn write_edit_queue(&self) -> Result<()> {
        let Some(session) = self.session.joined() else { return Ok(()) };
        let path = self.edit_queue_path();
        let key = self.room_key();
        let bytes = self.edit_queue_bytes()?;
        let parsed = serde_json::from_slice::<BTreeMap<String, serde_json::Value>>(&bytes);
        let unreadable = parsed.is_err() || parsed.as_ref().ok().and_then(|queues| queues.get(&key))
            .is_some_and(|entry| Vec::<(String, Edit)>::deserialize(entry).is_err());
        if unreadable {
            // Never delete an unreadable queue. Preserve its exact bytes before
            // accepting new work that needs this same room's slot.
            if session.edit_queue.is_empty() {
                return Ok(());
            }
            let backup = self.data_dir.join(format!("edit-queue.{}.json.bak", Uuid::new_v4()));
            let mut temp = archive::temp_in(&self.data_dir)?;
            temp.write_all(&bytes)?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(archive::long(&backup)).map_err(|error| error.error)?;
        }
        let mut queues = parsed.unwrap_or_default();
        if session.edit_queue.is_empty() {
            if queues.remove(&key).is_none() {
                return Ok(());
            }
        } else {
            queues.insert(key, serde_json::to_value(&session.edit_queue)?);
        }
        if queues.is_empty() {
            Ok(fs::remove_file(&path)?)
        } else {
            archive::atomic_write(&path, |file| Ok(serde_json::to_writer(file, &queues)?))
        }
    }

    fn edit_queues(&self) -> Result<BTreeMap<String, serde_json::Value>> {
        Ok(serde_json::from_slice(&self.edit_queue_bytes()?)?)
    }

    /// Puts back the edits left unconfirmed when this room was last open; they replay once
    /// (the host recognizes each by its operation id).
    fn restore_edit_queue(&mut self) {
        let saved = self.edit_queues().and_then(|mut queues| {
            queues.remove(&self.room_key()).map(serde_json::from_value::<Vec<(String, Edit)>>).transpose().map_err(Into::into)
        });
        let saved = match saved {
            Ok(Some(saved)) => saved,
            Ok(None) => return,
            Err(error) => {
                self.failure(error.context("Could not restore pending room edits"));
                return;
            }
        };
        let Some(session) = self.session.joined_mut() else { return };
        for entry in saved.into_iter().rev() {
            // Whoever comes back is not recording what they recorded when they were cut off.
            if matches!(entry.1, Edit::Recording(Some(_)) | Edit::Free(FreeOp::Recording(Some(_)))) {
                continue;
            }
            if !session.edit_queue.iter().any(|(id, _)| *id == entry.0) {
                session.edit_queue.push_front(entry);
            }
        }
        self.save_edit_queue();
        self.flush_edits();
    }

    fn reset_cache_scan(&mut self) {
        self.cache_size = None;
        self.cache_job = None;
        self.pending_trim = None;
    }

    /// Scanning reads every project and file receipt. Keep that work off the
    /// UI thread and serialize it with cleanup, even while dragging the limit.
    fn run_cache_job(&mut self, action: CacheAction) {
        if self.cache_job.is_some() {
            if action != CacheAction::Scan && self.pending_trim != Some(CacheAction::Clear) {
                self.pending_trim = Some(action);
            }
            return;
        }
        let id = Uuid::new_v4();
        self.cache_job = Some(id);
        let keep = self.active_media();
        let queue_complete = self.pending.inventory_complete();
        let limit = if action == CacheAction::Clear { 0 } else { (f64::from(self.prefs.cache_gb.clamp(0.25, 20.0)) * f64::from(1u32 << 30)) as u64 };
        let (store, library) = (self.store.clone(), self.library.clone());
        self.job_or(
            move || {
                let result = if action == CacheAction::Scan {
                    Ok(Some(workspace::cache_usage_checked(&store, &library, &keep, queue_complete)))
                } else {
                    workspace::collect_garbage_checked(&store, &library, &keep, limit, queue_complete).map(|_| None)
                };
                Event::CacheFinished(id, action, result)
            },
            move |error| Event::CacheFinished(id, action, Err(error)),
        );
    }

    fn collect_garbage(&mut self) {
        self.run_cache_job(CacheAction::Trim);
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
            self.session.host().is_none() && !self.guest() && self.recording.is_none() && self.task.is_none() && !self.workspace_moving,
            "Close the room and finish the current operation first"
        );
        self.persist()?;
        workspace::check_writable(&dir)?;
        let store = Store::new(dir.clone())?;
        let library = Library::open(&store)?;
        let newest = library.list()?.into_iter().find_map(|entry| library.read(&entry.id).ok().map(|document| (entry.id, document)));
        let previous = self.prefs.workspace.replace(dir.clone());
        let pending = self.prefs.pending_workspace.take();
        let previous_scene = self.prefs.active_scene.clone();
        let unread = self.unread_scene.take();
        let (id, scene, trash) = match newest {
            Some((id, document)) => (id, document.scene, document.trash),
            None => {
                let scene = workspace::read_legacy(&store)
                    .unwrap_or_else(|_| Scene::new(self.prefs.locale.tr("studio.untitledScene").into()));
                (Uuid::new_v4().to_string(), scene, Vec::new())
            }
        };
        self.prefs.active_scene = Some(id);
        if let Err(error) = self.save_prefs() {
            self.prefs.workspace = previous;
            self.prefs.pending_workspace = pending;
            self.prefs.active_scene = previous_scene;
            self.unread_scene = unread;
            return Err(error);
        }
        self.store = store;
        self.library = library;
        self.assistant = assistant::Assistant::default();
        self.reset_cache_scan();
        self.storage_problem = None;
        self.waves = waves::Waves::default();
        self.reset_timeline();
        self.scene = scene;
        self.trash = trash;
        self.local_video = None;
        self.selected.clear();
        self.selected_role = None;
        self.draft = None;
        self.draft_base = None;
        self.scene_generation += 1;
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
        self.confirm_installed_takes();
        let Some(entry) = self.pending.get(id).cloned() else { return };
        if !self.pending_here(&entry) {
            self.status("unsent.otherScene");
            return;
        }
        // Still pending after the confirmation pass means the disk write failed.
        if entry.installed_in(&self.scene) { return; }
        if self.guest() {
            if self.scene.editor_mode == EditorMode::Edit && !self.scene.free() {
                self.status("status.switchToDub");
                return;
            }
            if self.session.joined().is_some_and(|session| session.awaiting_snapshot) {
                self.status("conn.lost");
                return;
            }
            // Only a deliberate retry of a held take may replace the line's new take.
            if entry.held.is_some() {
                let current = self.scene.lines.iter().find(|line| line.id == entry.line).map(|line| line.take.id.clone());
                if let Err(error) = self.pending.update(id, |item| {
                    item.held = None;
                    if item.clip.is_none() && let Some(previous) = current {
                        item.previous = previous;
                    }
                }) {
                    self.failure(error);
                    return;
                }
            }
            self.send_queued_take(true, Some(id));
            return;
        }
        if let Some(clip) = entry.clip.clone() {
            match self.apply_edit(Edit::Free(FreeOp::InstallClip(Box::new(clip)))) {
                Ok(()) => self.confirm_placement(id),
                Err(error) => self.failure(error),
            }
            return;
        }
        // Sent or placed over the take the line has now: the person asked for it.
        let current = self.scene.lines.iter().find(|line| line.id == entry.line).map(|line| line.take.id.clone());
        let Some(previous) = current else {
            self.failure(anyhow::anyhow!("Line was deleted"));
            return;
        };
        match self.place_take(entry.line, previous, entry.take.clone()) {
            Ok(()) => self.confirm_placement(id),
            Err(error) => self.failure(error),
        }
    }

    fn confirm_placement(&mut self, id: &str) {
        self.confirm_installed_takes();
        if self.pending.get(id).is_none() { self.status("status.takeSaved"); }
    }

    /// Whether an unsent take can be sent or placed from here right now.
    fn unsent_actionable(&self, entry: &crate::recovery::PendingTake) -> bool {
        let line = match &entry.clip {
            Some(clip) => self.scene.free() && free::track(&self.scene, &clip.track).is_some_and(|track| track.deleted.is_none()),
            None => self.scene.lines.iter().any(|line| line.id == entry.line),
        };
        line && self.pending_here(entry)
    }

    /// Saves the recording of an unsent take as a WAV file the person chooses.
    fn export_unsent(&mut self, id: &str) {
        let Some(asset) = self.pending.get(id).and_then(|entry| entry.take.asset.clone()) else { return };
        let Some(path) = rfd::FileDialog::new().set_file_name("Take.wav").add_filter("WAV", &["wav"]).save_file() else {
            return;
        };
        self.export_unsent_to(&asset, &path);
    }

    fn export_unsent_to(&mut self, asset: &str, path: &Path) {
        if !self.export_destination(path) { return; }
        match archive::atomic_write(path, |file| {
            std::io::copy(&mut fs::File::open(self.store.path(asset)?)?, file)?;
            Ok(())
        }) {
            Ok(_) => self.status(self.prefs.locale.tf("status.saved", &[("path", &path.display())])),
            Err(error) => self.failure(error),
        }
    }

    /// Recordings a crash interrupted become unsent takes, held for the person to place.
    fn recover_recordings(&mut self) {
        let lang = self.prefs.locale;
        let recovered = audio::recover_partials(&self.store);
        if recovered.is_empty() { return; }
        let saved = self.library.all_references().unwrap_or_default();
        let mut count = 0;
        for recording in recovered {
            // A second crash may have happened after the document/queue was
            // saved but before its recovery marker was removed.
            if saved.contains(&recording.key) || self.pending.assets().any(|asset| *asset == recording.key) {
                self.retire_recording_note(&recording.key);
                continue;
            }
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
            // A Free recording keeps the place it was recorded at.
            let clip = note["track"].as_str().map(|track| {
                let author = take.recorded_by.clone().unwrap_or_default();
                let asset = take.asset.clone().unwrap_or_default();
                crate::free::recorded_clip(track, asset, recording.duration, note["freeStart"].as_f64().unwrap_or(0.0), &author, Some(upload_id.clone()), None)
            });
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
                clip,
            };
            if let Err(error) = self.queue_recording(entry) {
                self.failure(error);
            }
            count += 1;
        }
        if count > 0 {
            self.unsent_open = true;
            self.overlays.toast(lang.tf("unsent.recoveredToast", &[("n", &count)]));
        }
    }

    /// Moves project data to `<parent>/Dubline`, then removes it from the old folder.
    fn move_workspace(&mut self, parent: PathBuf) {
        // A live upload holds the store it connected to. Defer the move until
        // startup, before a room can serve files or acknowledge a recording.
        if !self.local() {
            let destination = workspace::destination_for(&parent);
            let previous = self.prefs.pending_workspace.replace(parent);
            if let Err(error) = self.save_prefs() {
                self.prefs.pending_workspace = previous;
                self.failure(error);
            } else {
                self.overlays.toast(self.prefs.locale.tf("storage.pending", &[("path", &destination.display())]));
            }
            return;
        }
        if let Err(error) = self.persist() {
            self.failure(error);
            return;
        }
        self.workspace_moving = true;
        let cancel = self.begin("task.movingData");
        self.stop();
        let source = self.store.clone();
        let active = self.active_media();
        let (tx, ctx) = (self.events.clone(), self.ctx.clone());
        self.job_or(move || {
            let progress = |done: u64, total: u64| {
                ensure!(!cancel.load(Ordering::Relaxed), "Import canceled");
                let _ = tx.send(Event::MoveProgress(done, total));
                ctx.request_repaint();
                Ok(())
            };
            Event::WorkspaceCopied(workspace::copy_workspace_with_active(&source, &parent, &active, &progress))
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

fn clock(seconds: f64) -> String {
    let millis = (seconds.max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}.{:03}",
        millis / 60_000,
        millis / 1000 % 60,
        millis % 1000
    )
}

impl Studio {
    /// Starts the automatic Cloudflare tunnel of the hosted room.
    pub(super) fn start_tunnel(&mut self) {
        let Some(session) = self.session.hosting_mut() else { return };
        match crate::tunnel::Tunnel::start(session.host.port) {
            Ok(tunnel) => session.tunnel = Some(tunnel),
            Err(error) => self.failure(error),
        }
    }

    fn tunnel_controls(&mut self, ui: &mut Ui) {
        use crate::tunnel::Status;
        use widgets::{CssButton, Kind};
        let Some(host) = self.session.host() else { return };
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let public_key = host.public_key.clone();
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| ui.label(
            RichText::new(lang.tr("room.dublineCreatesSecurePublic"))
            .size(12.0)
            .color(palette.secondary),
        ));
        if crate::tunnel::cloudflared().is_none() {
            ui.label(RichText::new("cloudflared.exe").color(palette.danger));
            if ui.add(CssButton::new(Kind::Outline, lang.tr("desktop.openTool"))).clicked() {
                crate::desktop::open_tool("cloudflared");
            }
            return;
        }
        let mut ready = None;
        let tunnel = self.session.hosting().and_then(|session| session.tunnel.as_ref());
        let status = tunnel.map(|tunnel| (tunnel.status(), tunnel.invitation(&public_key)));
        ui.horizontal_wrapped(|ui| match status {
            None => {
                if ui.add(CssButton::new(Kind::Play, lang.tr("room.createPublicLink"))).clicked() {
                    self.start_tunnel();
                }
            }
            Some((Status::Connecting, _)) => {
                ui.spinner();
                ui.label(lang.tr("room.creatingPublicLink"));
                ui.ctx().request_repaint_after(Duration::from_millis(300));
            }
            Some((Status::Verifying, _)) => {
                ui.spinner();
                ui.label(lang.tr("desktop.status.verifying"));
                ui.ctx().request_repaint_after(Duration::from_millis(300));
            }
            Some((Status::Ready(url), invitation)) => {
                ready = Some((url, invitation));
            }
            Some((Status::Failed(error), _)) => {
                ui.label(RichText::new(error).color(palette.danger));
                if ui.add(CssButton::new(Kind::Outline, lang.tr("room.tryAgain"))).clicked() {
                    self.start_tunnel();
                }
            }
        });
        if let Some((url, invitation)) = ready {
            ui.label(RichText::new(lang.tr("desktop.status.ready")).color(palette.success).strong());
            ui.add(egui::Label::new(RichText::new(lang.tr("entry.invite.hostHelp")).size(12.0).color(palette.secondary)).wrap());
            ui.add_space(4.0);
            self.share_buttons(ui, invitation);
            ui.collapsing(lang.tr("media.details"), |ui| {
                ui.add(egui::Label::new(RichText::new(url).monospace().size(11.5).color(palette.secondary)).wrap().selectable(true));
            });
            if ui.add(CssButton::new(Kind::Outline, lang.tr("desktop.cloudflareOff")))
                .clicked()
                && let Some(session) = self.session.hosting_mut()
            {
                session.tunnel = None;
            }
        }
    }

    fn relay_controls(&mut self, ui: &mut Ui) {
        let Some(host) = self.session.host() else {
            return;
        };
        let lang = self.prefs.locale;
        let secondary = self.prefs.theme.palette().secondary;
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(lang.tr("room.guestsConnectThroughYour"))
                    .color(secondary),
                )
                .wrap(),
            );
        });
        let public_key = host.public_key.clone();
        let port = host.port;
        let mut relay_invitation = None;
        let published = self.session.hosting().and_then(|session| session.published.as_ref());
        let relayed = published.is_some();
        let relay = published.map(|published| (published.ready(), published.invitation(&public_key)));
        ui.add_enabled(
            !relayed,
            egui::TextEdit::singleline(&mut self.prefs.relay_address)
                .hint_text(lang.tr("room.relayHostPort"))
                .desired_width(f32::INFINITY),
        );
        ui.horizontal_wrapped(|ui| {
            if let Some((ready, invitation)) = relay {
                if ready {
                    relay_invitation = Some(invitation);
                } else {
                    ui.label(lang.tr("room.waitingForRelay"));
                    ui.ctx().request_repaint_after(Duration::from_millis(500));
                }
                if ui.add(widgets::CssButton::new(widgets::Kind::Outline, lang.tr("room.stopRelay"))).clicked()
                    && let Some(session) = self.session.hosting_mut()
                {
                    session.published = None;
                }
            } else if ui
                .add_enabled(
                    !self.prefs.relay_address.trim().is_empty(),
                    widgets::CssButton::new(widgets::Kind::Play, lang.tr("room.enableRelay")),
                )
                .clicked()
            {
                match Published::start(self.prefs.relay_address.trim().to_owned(), port) {
                    Ok(published) => {
                        if let Some(session) = self.session.hosting_mut() {
                            session.published = Some(published);
                        }
                        let _ = self.save_prefs();
                    }
                    Err(error) => self.failure(error),
                }
            }
        });
        if relayed {
            self.share_buttons(ui, relay_invitation);
        }
    }

    fn room_dialog(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        if self.session.host().is_none() && !self.guest() {
            // Open the scene that is open now as a room, with the launcher's connection choice.
            if !self.launch.checked {
                self.launch.checked = true;
                self.launch.vpn = launcher::detect_vpn();
                self.detect_tools();
            }
            ui.add(
                egui::Label::new(
                    RichText::new(lang.tf("room.openScene", &[("title", &self.scene.title)])).size(13.0).color(palette.secondary),
                )
                .wrap(),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(lang.tr("room.nickname")).strong());
                ui.add(egui::TextEdit::singleline(&mut self.prefs.name).char_limit(16).desired_width(220.0));
                if !model::nickname(&self.prefs.name) {
                    ui.label(RichText::new(lang.tr("room.nicknameNeeded")).size(12.0).color(palette.danger));
                }
            });
            ui.add_space(6.0);
            self.launcher_host(ui);
            if !self.launch.error.is_empty() {
                ui.add(egui::Label::new(RichText::new(&self.launch.error).color(palette.danger)).wrap());
            }
            egui::CollapsingHeader::new(lang.tr("room.advanced")).id_salt("room-advanced").show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(lang.tr("room.listenPort"));
                    ui.add(egui::DragValue::new(&mut self.port).range(1024..=65535));
                });
                ui.add(egui::Label::new(RichText::new(lang.tr("room.portHint")).size(12.0).color(palette.secondary)).wrap());
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(RichText::new(lang.tr("room.joinInstead")).color(palette.secondary));
                if ui.link(lang.tr("entry.guest")).clicked() {
                    self.window = Window::None;
                    self.launching = true;
                    self.enter_as(entry::Role::Guest);
                }
            });
            return;
        }
        if self.session.host().is_some() {
            self.connection_card(ui);
        }
        // Who is here, with the host and moderators marked.
        ui.add_space(4.0);
        ui.label(RichText::new(lang.tf("room.people", &[("count", &self.participants.len().max(1))])).strong());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
            // The host: this copy while hosting, else the first participant (as on the cards).
            let host = if self.session.host().is_some() { Some(self.prefs.name.clone()) } else { self.participants.first().cloned() };
            for name in self.participants.clone() {
                let mut text = name.clone();
                if Some(&name) == host.as_ref() {
                    text = format!("👑 {text}");
                } else if self.moderators.contains(&name) {
                    text = format!("🛡 {text}");
                }
                if name == self.prefs.name {
                    text = format!("{text} · {}", lang.tr("you"));
                }
                egui::Frame::new()
                    .fill(palette.raised)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(99)
                    .inner_margin(egui::Margin::symmetric(9, 3))
                    .show(ui, |ui| ui.label(RichText::new(text).size(12.0)));
            }
        });
        ui.add_space(6.0);
        let guest = self.guest();
        ui.horizontal(|ui| {
            if ui
                .add(widgets::CssButton::new(widgets::Kind::Outline, format!("🎧  {}", lang.tr("soundSetup.run"))))
                .clicked()
            {
                self.window = Window::None;
                self.open_audio_setup();
            }
            if ui
                .add_enabled(
                    self.recording.is_none(),
                    widgets::CssButton::new(
                        widgets::Kind::Delete,
                        if guest { lang.tr("room.leaveRoom") } else { lang.tr("room.closeRoom") },
                    ),
                )
                .clicked()
            {
                self.leave_room();
            }
        });
    }

    /// Opens a room for the current scene on `self.port`.
    pub(super) fn start_host(&mut self) -> bool {
        if self.workspace_moving {
            self.overlays.toast(self.prefs.locale.tr("storage.error.busy"));
            return false;
        }
        // The room knows participants by their trimmed names.
        self.prefs.name = self.prefs.name.trim().to_owned();
        // Soon after a restart the room keeps its invitation, so guests can come back.
        let now = model::timestamp_ms();
        let recent = now.saturating_sub(self.prefs.room_identity_used) < 24 * 3_600_000;
        let identity = self.prefs.room_identity.clone().filter(|_| recent);
        let document = self.prefs.active_scene.clone().map(|id| (id.clone(), self.scene_saver(id)));
        match Host::start_document(
            self.port,
            self.prefs.name.clone(),
            self.scene.clone(),
            self.trash.clone(),
            self.store.clone(),
            identity.as_ref(),
            document,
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
                self.session = Session::Hosting(Box::new(HostSession::new(host)));
                self.take_snapshot(snapshot);
                self.refresh_library();
                let _ = self.save_prefs();
                self.entered_room(false);
                self.status("status.roomOpen");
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
        if self.workspace_moving {
            return;
        }
        self.prefs.name = self.prefs.name.trim().to_owned();
        let (invite, code, name) = (
            self.invite_input.trim().to_owned(),
            self.invite_code.trim().to_owned(),
            self.prefs.name.clone(),
        );
        let device = self.prefs.device.clone();
        self.diagnostic_log.joining(&invite);
        let cancel = self.begin("task.joiningRoom");
        let events = self.events.clone();
        self.job(move || {
            let result = (|| {
                let guest = Guest::join_as(&invite, &code, &name, &device)?;
                let _ = events.send(Event::JoinProgress(cancel.clone(), 0.5));
                let snapshot = guest.poll(0).and_then(|snapshot| snapshot.context("Room snapshot is missing"));
                match snapshot {
                    Ok(snapshot) => Ok((guest, snapshot)),
                    Err(error) => {
                        std::thread::spawn(move || { let _ = guest.leave(); });
                        Err(error)
                    }
                }
            })();
            Event::Joined(cancel, result)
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
        if let Some(session) = self.session.joined_mut() {
            session.polling = true;
            session.awaiting_snapshot = true;
        }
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
                studio.diagnostic_log.restored += 1;
                studio.offline = 0;
                studio.overlays.toast(studio.prefs.locale.tr("conn.restored"));
                studio.notice_restored();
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
            LinkEvent::Lost(reason) => {
                self.diagnostic_log.link_failed();
                self.offline += 1;
                if self.offline == 3 {
                    let text = if reason == crate::room::TOO_LARGE { "conn.sceneTooLarge" } else { "conn.lost" };
                    self.overlays.toast(self.prefs.locale.tr(text));
                    self.notice_lost();
                }
            }
            LinkEvent::Ended(reason) => {
                if let Some(session) = self.session.joined_mut() {
                    session.link = None;
                }
                if reason == RoomError::Removed {
                    self.removed_from_room();
                } else if !self.invite_input.is_empty() {
                    // The host forgot this guest after a long outage: join again.
                    self.diagnostic_log.link_failed();
                    self.offline += 1;
                    self.rejoin();
                }
            }
            LinkEvent::Unsupported => {
                if let Some(session) = self.session.joined_mut() {
                    session.link = None;
                    session.live_refused = true;
                }
            }
        }
    }

    /// Closes the hosted room or leaves the joined one.
    pub(super) fn leave_room(&mut self) {
        self.pause_guest_work();
        if let Some(host) = self.session.host() {
            let snapshot = host.close_snapshot();
            self.adopt(snapshot.scene, snapshot.trash);
        }
        self.save_pending(true);
        let guest = self.guest();
        self.remote_presence.clear();
        if self.session.host().is_some() {
            // A room closed on purpose does not reopen with the same invitation.
            self.prefs.room_identity = None;
            let _ = self.save_prefs();
        }
        // Closes the room with its relay, tunnel, live link and peer server. Unconfirmed
        // edits stay on disk and replay when this room is joined again.
        if let Session::Joined(session) = std::mem::take(&mut self.session) {
            let guest = session.guest;
            std::thread::spawn(move || {
                let _ = guest.leave();
            });
        }
        if guest {
            // Room media stays cached up to the limit.
            self.collect_garbage();
        }
        self.left_sharing();
        self.ping = None;
        self.download = None;
        self.peers.clear();
        // Nothing the room said about itself holds outside it or in the next one.
        if self.watching() {
            self.stop();
        }
        self.watch = None;
        self.watch_left = false;
        self.watch_started = None;
        self.live.clear();
        self.free_view.recordings.clear();
        self.sent_recording = None;
        self.sent_free_recording = None;
        self.pause_serial = None;
        self.notice_serial = None;
        self.offline = 0;
        self.background.lost = false;
        self.guest_generation += 1;
        self.participants.clear();
        self.room_sessions = (Vec::new(), None);
        self.moderators.clear();
        self.messages.clear();
        let mut unread = None;
        if guest {
            self.close_scene_questions();
            self.scene_generation += 1;
            (self.scene, self.trash, unread) = last_scene(&self.store, &self.library, &mut self.prefs);
            self.reset_timeline();
            self.reload_video();
            self.selected.clear();
            self.selected_role = None;
            self.draft = None;
            self.draft_base = None;
            self.monitor = None;
        }
        self.status("status.roomClosed");
        if let Some((id, error)) = unread {
            self.scene_unread(id, &error);
        }
        self.return_after_room(guest);
    }

    fn refresh_devices(&mut self) {
        self.input_devices = audio::audio_devices(true);
        self.output_devices = audio::audio_devices(false);
    }
}

/// Longest time an edit waits before the scene is saved to the library.
const SAVE_DELAY: Duration = Duration::from_secs(1);
/// Time between tries to save a scene the disk refused: each may block the window for a moment
/// while the file is locked.
const SAVE_RETRY: Duration = Duration::from_secs(30);
/// Preferences changed by a continuous gesture are saved once it rests this long.
const PREFS_SETTLE: Duration = Duration::from_millis(600);

#[cfg(test)]
mod reliability_tests {
    use super::*;
    use crate::room::Host;

    pub(super) fn joined(app: &mut Studio) -> &mut GuestSession {
        app.session.joined_mut().expect("joined a room")
    }

    pub(super) fn studio(dir: &Path) -> Result<Studio> {
        fs::create_dir_all(dir)?;
        fs::write(dir.join("settings.json"), r#"{"check_updates":false,"name":"Bob"}"#)?;
        Studio::new_at(Context::default(), "test".into(), None, dir.to_path_buf())
    }

    #[test]
    fn cache_scans_are_coalesced_and_cannot_update_a_different_workspace() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        wait(&mut app, |app| app.cache_job.is_none());
        app.run_cache_job(CacheAction::Scan);
        let first = app.cache_job.context("scan started")?;
        for _ in 0..10 {
            app.run_cache_job(CacheAction::Scan);
        }
        assert_eq!(app.cache_job, Some(first));
        assert!(app.cache_size.is_none() && app.pending_trim.is_none());
        app.run_cache_job(CacheAction::Clear);
        app.collect_garbage();
        assert!(app.pending_trim == Some(CacheAction::Clear));
        wait(&mut app, |app| app.cache_job.is_none());
        assert!(app.cache_size.is_none() && app.pending_trim.is_none());
        app.run_cache_job(CacheAction::Scan);
        wait(&mut app, |app| app.cache_size.is_some());
        app.reset_cache_scan();
        app.events.send(Event::CacheFinished(first, CacheAction::Scan, Ok(Some(123))))?;
        app.process_events();
        assert!(app.cache_size.is_none());
        Ok(())
    }

    pub(super) fn recording(store: &Store) -> Result<String> {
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

    pub(super) fn scene() -> Scene {
        let mut scene = Scene::new("Studio".into());
        scene.roles.push("Narrator".into());
        for id in [1, 2] {
            scene.lines.push(Line { id, character: "Narrator".into(), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
        }
        scene
    }

    /// Processes events until `done` holds.
    pub(super) fn wait(app: &mut Studio, done: impl Fn(&Studio) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(app) {
            assert!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(10));
            app.process_events();
        }
    }

    pub(super) fn queue_take(app: &mut Studio, line: u64) -> Result<String> {
        let asset = recording(&app.store)?;
        let take = Take { asset: Some(asset), upload_id: Some(Uuid::new_v4().to_string()), ..Take::default() };
        let entry = app.pending_entry(line, None, take, None);
        let id = entry.upload_id.clone();
        app.pending.push(entry, app.upload_in_flight.as_deref())?;
        Ok(id)
    }

    /// A finished recording of `seconds` as the capture reports it, started at `start`.
    fn captured(app: &Studio, start: f64, seconds: f64) -> Result<Take> {
        let asset = recording(&app.store)?;
        Ok(Take { asset: Some(asset), duration: Some(seconds), audio_start: Some(start), upload_id: Some(Uuid::new_v4().to_string()), ..Take::default() })
    }

    #[test]
    fn recording_monitor_plays_background_at_its_offset_without_the_previous_take() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        let mut episode = scene();
        episode.media.backing = Some(recording(&app.store)?);
        episode.media.original = Some(recording(&app.store)?);
        episode.lines[0].take = captured(&app, 1.0, 0.1)?;
        episode.lines[0].take.id = Some("previous".into());
        episode.mix.backing.muted = true;
        app.adopt(episode.clone(), Vec::new());
        app.select(1, false);
        let mut personal = episode.mix.clone();
        personal.original.muted = true;
        personal.backing.muted = false;
        personal.backing.offset = 1.0;
        personal.backing.volume = 0.5;
        app.monitor = Some(personal);
        app.start_recording();
        assert!(app.recording.is_none(), "prepare before opening the microphone");
        let mut mix = prepared_monitor(&app)?;
        let mut samples = [[0.0; 2]; 96];
        mix.render(0, &mut samples)?;
        assert!(samples.iter().flatten().all(|v| *v == 0.0));
        mix.render(u64::from(audio::RATE), &mut samples)?;
        let mut expected = episode.clone();
        expected.lines.clear();
        let mut backing_only = Mixer::prepare(&expected, &app.store, app.monitor.as_ref(), None)?;
        let mut reference = [[0.0; 2]; 96];
        backing_only.render(u64::from(audio::RATE), &mut reference)?;
        assert!(reference.iter().flatten().any(|v| v.abs() > 0.0001));
        assert_eq!(samples, reference, "the old take must neither play nor duck the background");
        assert_eq!(app.scene, episode, "record monitoring must leave the project mix and takes alone");
        Ok(())
    }

    /// Intercept the real worker result before the physical audio devices are opened.
    fn prepared_monitor(app: &Studio) -> Result<Mixer> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Event::RecordMix(serial, result) = app.queue.recv_deadline(deadline)? {
                assert_eq!(serial, app.transport.serial);
                return result;
            }
        }
    }

    #[test]
    fn recording_monitor_respects_blind_mode_and_retains_audible_partners() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        let mut episode = scene();
        episode.blind_mode = true;
        episode.lines[1].take = captured(&app, 1.0, 0.1)?;
        episode.lines[1].take.id = Some("other".into());
        episode.lines[1].take.recorded_by = Some("Alice".into());
        let host = Host::start(0, "Bob".into(), episode.clone(), app.store.clone())?;
        app.session = Session::Hosting(Box::new(HostSession::new(host)));
        app.adopt(episode, Vec::new());
        app.select(1, false);
        for revealed in [false, true] {
            app.scene.lines[1].take.blind_revealed = revealed;
            app.start_recording();
            let mut mix = prepared_monitor(&app)?;
            let mut samples = [[0.0; 2]; 2048];
            mix.render(u64::from(audio::RATE), &mut samples)?;
            assert_eq!(samples.iter().flatten().any(|v| *v != 0.0), revealed);
            app.stop_recording();
        }
        Ok(())
    }

    #[test]
    fn recording_monitor_free_plays_existing_clips_and_ignores_late_preparation_after_cancel() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        app.new_scene(SceneKind::Free)?;
        let track = free::held_track(&app.scene, "Bob").context("track")?.id.clone();
        app.scene.clips.push(free::recorded_clip(&track, recording(&app.store)?, 0.1, 0.0, "Bob", None, None));
        app.start_free_recording(None);
        let serial = app.transport.serial;
        let mut mix = prepared_monitor(&app)?;
        let mut samples = [[0.0; 2]; 2048];
        mix.render(0, &mut samples)?;
        assert!(samples.iter().flatten().any(|v| *v != 0.0));
        app.start_recording();
        assert!(app.transport.arming.is_none());
        assert_ne!(serial, app.transport.serial);
        app.events.send(Event::RecordMix(serial, Ok(mix)))?;
        app.process_events();
        assert!(app.recording.is_none());
        Ok(())
    }

    #[test]
    fn a_free_recording_is_placed_where_it_was_made_or_kept_to_place_by_hand() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        app.new_scene(SceneKind::Free)?;
        let track = free::held_track(&app.scene, "Bob").map(|track| track.id.clone()).context("A new Free scene has a track of its maker")?;
        assert_eq!(app.duration(), free::HEADROOM);
        // The microphone delay moves the recording back, as it moves takes.
        app.apply_edit(Edit::ActorAudio { noise: Default::default(), delay: 100.0 })?;
        let take = captured(&app, 2.0, 0.1)?;
        app.finish_free_recording(track.clone(), 2.0, take, false);
        let clip = app.scene.clips.first().cloned().context("placed")?;
        assert_eq!((clip.track.as_str(), clip.recorded_by.as_str()), (track.as_str(), "Bob"));
        assert!((clip.start - 1.9).abs() < 1e-9 && app.pending.is_empty());
        assert!((app.duration() - (clip.end() + free::HEADROOM)).abs() < 1e-9, "The timeline grows with the clips");
        // A recording for a track that is gone is kept, then placed by hand.
        let take = captured(&app, 5.0, 0.1)?;
        app.finish_free_recording("gone".into(), 5.0, take, false);
        let kept = app.pending.items().first().cloned().context("kept among the unsent takes")?;
        assert!(kept.held.is_some() && kept.clip.as_ref().is_some_and(|clip| clip.start == 4.9));
        assert!(!app.unsent_actionable(&kept), "Its track is gone");
        app.place_unsent_clip(&kept.upload_id, track.clone(), 3.0);
        assert!(app.pending.is_empty());
        assert_eq!(free::clips_on(&app.scene, &track).map(|clip| clip.start).collect::<Vec<_>>(), [1.9, 3.0]);
        Ok(())
    }

    #[test]
    fn a_guests_free_recording_reaches_the_room_or_waits_to_be_placed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut room = Scene::with_kind("Free".into(), SceneKind::Free);
        room.tracks = vec![model::FreeTrack::new("a".into(), "A".into())];
        let host_store = Store::new(dir.path().join("host"))?;
        let host = Host::start(0, "Alice".into(), room, host_store.clone())?;
        let invite = host.invite("127.0.0.1");
        let guest = Guest::join(&invite, &host.code, "Bob")?;
        let mut app = studio(&dir.path().join("guest"))?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest)));
        app.invite_input = invite;
        let take = captured(&app, 1.0, 0.1)?;
        app.finish_free_recording("a".into(), 1.0, take, false);
        wait(&mut app, |app| app.upload_in_flight.is_none());
        assert!(app.pending.is_empty());
        let placed = host.snapshot().scene.clips;
        assert_eq!((placed.len(), placed[0].start, placed[0].recorded_by.as_str()), (1, 1.0, "Bob"));
        // The host puts a clip where Bob's next recording goes: it waits, held, for Bob to place it.
        let own = recording(&host_store)?;
        host.install_clip(free::recorded_clip("a", own, 0.1, 3.0, "Alice", None, None)).err().context("Bob holds the track")?;
        let own = recording(&host_store)?;
        host.apply(Edit::Free(FreeOp::AddTrack { id: "b".into(), name: "B".into(), claim: false }))?;
        host.install_clip(free::recorded_clip("b", own, 0.1, 3.0, "Alice", None, None))?;
        let id = host.snapshot().scene.clips.iter().find(|clip| clip.track == "b").map(|clip| clip.id.clone()).context("clip")?;
        host.apply(Edit::Free(FreeOp::MoveClips(vec![free::ClipMove { clip: id, track: "a".into(), start: 3.0 }])))?;
        let take = captured(&app, 3.0, 0.1)?;
        app.finish_free_recording("a".into(), 3.0, take, false);
        wait(&mut app, |app| app.upload_in_flight.is_none());
        let held = app.pending.items().first().cloned().context("kept")?;
        assert!(held.held.is_some(), "Refused for good, not retried");
        app.place_unsent_clip(&held.upload_id, "a".into(), 4.0);
        wait(&mut app, |app| app.upload_in_flight.is_none());
        assert!(app.pending.is_empty());
        let mine: Vec<f64> = host.snapshot().scene.clips.iter().filter(|clip| clip.recorded_by == "Bob").map(|clip| clip.start).collect();
        assert_eq!(mine, [1.0, 4.0]);
        Ok(())
    }

    #[test]
    fn finalized_wav_survives_restart_between_rename_queue_and_document_writes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        let id = Uuid::new_v4().to_string();
        app.switch_document(id.clone(), scene(), vec![])?;
        let asset = recording(&app.store)?;
        let note = audio::partial_note(&app.store, &asset)?;
        let context = serde_json::json!({"scene":id,"author":"Bob","line":1,"start":1.0});
        fs::write(&note, context.to_string())?;
        // Simulate restart after WAV finalization but before queue insertion.
        app.recover_recordings();
        assert!(!note.exists());
        let item = app.pending.items().first().context("recovered recording")?.clone();
        assert_eq!(item.take.asset.as_ref(), Some(&asset));
        assert_eq!(item.line, 1);
        assert!(item.held.is_some());
        // The queue was written but the marker was still on disk.
        fs::write(&note, context.to_string())?;
        app.pending = crate::recovery::PendingTakes::open(&app.data_dir);
        app.recover_recordings();
        assert_eq!(app.pending.items().len(), 1);
        assert!(!note.exists());
        app.retry_unsent(&item.upload_id);
        assert!(app.pending.is_empty());
        let saved = app.library.read(&id)?;
        assert_eq!(saved.scene.lines[0].take.asset.as_ref(), Some(&asset));
        // A committed recording with a stale marker is never offered twice.
        fs::write(&note, context.to_string())?;
        app.recover_recordings();
        assert!(app.pending.is_empty() && !note.exists());
        Ok(())
    }

    #[test]
    fn a_refused_rename_does_not_change_the_guest_or_host_identity() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(&dir.path().join("guest"))?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        app.invite_input = host.invite("127.0.0.1");
        let guest = Guest::join(&app.invite_input, &host.code, "Bob")?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest)));
        app.take_snapshot(host.snapshot());
        for (requested, accepted) in [("Alice", "Bob"), ("Robert", "Robert")] {
            app.request_rename(requested.into());
            assert_eq!(app.prefs.name, "Bob");
            wait(&mut app, |app| app.session.queued_edits() == 0);
            assert_eq!(app.prefs.name, accepted);
            assert_eq!(host.snapshot().participants, ["Alice", accepted]);
        }
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(app.data_dir.join("settings.json"))?)?;
        assert_eq!(saved["name"], "Robert");
        Ok(())
    }

    #[test]
    fn retrying_an_already_placed_host_take_keeps_one_audible_copy() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        app.switch_document(Uuid::new_v4().to_string(), scene(), vec![])?;
        app.port = 0;
        assert!(app.start_host());
        let mut take = captured(&app, 1.0, 0.1)?;
        take.id = Some(Uuid::new_v4().to_string());
        take.recorded_by = Some("Bob".into());
        app.place_take(1, None, take.clone())?;
        // Simulate a crash between committing the document and retiring a held entry.
        let pending = app.pending_entry(1, None, take, Some("unsent.recovered".into()));
        let id = pending.upload_id.clone();
        app.pending.push(pending, None)?;
        app.retry_unsent(&id);
        assert!(app.pending.is_empty());
        let saved = app.library.read(app.prefs.active_scene.as_deref().unwrap())?;
        assert_eq!(saved.scene.lines[0].take.upload_id.as_deref(), Some(id.as_str()));
        assert!(saved.scene.lines[0].take_history.is_empty());
        let mut mixer = Mixer::prepare(&saved.scene, &app.store, None, None)?;
        let output = dir.path().join("mix.wav");
        mixer.output_wav(&mut fs::File::create(&output)?, 0.0, 2.0, |_| Ok(()))?;
        let mut wav = hound::WavReader::open(output)?;
        assert!(wav.samples::<i16>().any(|sample| sample.is_ok_and(|value| value != 0)));
        Ok(())
    }

    #[test]
    fn retry_sends_the_requested_line_and_preserves_others() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(&dir.path().join("guest"))?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        app.invite_input = host.invite("127.0.0.1");
        let guest = Guest::join(&app.invite_input, &host.code, "Bob")?;
        guest.edit(Edit::ClaimRole { role: "Narrator".into(), release: false })?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest)));
        app.take_snapshot(host.snapshot());
        let first = queue_take(&mut app, 1)?;
        let second = queue_take(&mut app, 2)?;
        app.retry_unsent(&second);
        assert_eq!(app.upload_in_flight.as_deref(), Some(second.as_str()));
        wait(&mut app, |app| app.upload_in_flight.is_none());
        assert_eq!(host.snapshot().scene.lines[1].take.upload_id.as_deref(), Some(second.as_str()));
        assert!(app.pending.get(&first).is_some() && app.pending.get(&second).is_none());
        Ok(())
    }

    #[test]
    fn a_snapshot_confirms_a_lost_upload_reply_even_in_edit_mode() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("host"))?;
        let mut episode = scene();
        episode.lines.truncate(1);
        episode.media.video = Some(store.add(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media/h264.mov"), false)?);
        let host = Host::start(0, "Alice".into(), episode, store.clone())?;
        host.set_sessions(vec![], Some("episode-a".into()));
        let mut app = studio(&dir.path().join("guest"))?;
        app.invite_input = host.invite("127.0.0.1");
        let guest = Guest::join(&app.invite_input, &host.code, "Bob")?;
        guest.edit(Edit::ClaimRole { role: "Narrator".into(), release: false })?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest.clone())));
        let snapshot = guest.poll(0)?.context("joined")?;
        guest.sync(&app.store, &snapshot.scene)?;
        app.take_snapshot(snapshot);
        let id = queue_take(&mut app, 1)?;
        app.upload_in_flight = Some(id.clone());
        assert_eq!(app.own_presence().busy.as_deref(), Some("upload"));
        // The host installed it but the upload worker never got its acknowledgment.
        guest.upload(&app.store, 1, None, app.pending.get(&id).unwrap().take.clone())?;
        host.apply(Edit::SetEditMode(true))?;
        app.take_snapshot(guest.poll(0)?.context("updated scene")?);
        assert_eq!(app.own_presence().busy, None, "the host must not wait for a take it already has");
        assert!(app.upload_in_flight.is_none() && app.pending.is_empty());
        assert!(crate::recovery::PendingTakes::open(&app.data_dir).is_empty());
        app.events.send(Event::Uploaded(id.clone(), Err(anyhow::anyhow!("late timeout"))))?;
        app.process_events();
        assert_eq!(app.upload_failures, 0);
        let project = dir.path().join("scene.dubline");
        archive::save(&project, &host.snapshot().scene, &store)?;
        let reopened = archive::open(&project, &Store::new(dir.path().join("copy"))?)?;
        assert!(reopened.lines[0].take.asset.is_some() && reopened.lines[0].take_history.is_empty());

        // An audible older take must not acknowledge a new recording of the same line.
        let new_id = queue_take(&mut app, 1)?;
        app.take_snapshot(host.snapshot());
        assert!(app.pending.get(&new_id).is_some());
        host.set_sessions(vec![], Some("episode-b".into()));
        app.take_snapshot(host.snapshot());
        let warning = app.prefs.locale.tf("review.pending", &[("n", &1)]);
        assert!(!app.review_issues(&BTreeSet::new(), &[]).iter().any(|(message, _, _)| *message == warning));
        assert!(app.pending.get(&new_id).is_some());
        Ok(())
    }

    #[test]
    fn two_takes_reach_the_host_when_the_second_fails_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        let invite = host.invite("127.0.0.1");
        let guest = Guest::join(&invite, &host.code, "Bob")?;
        guest.edit(Edit::ClaimRole { role: "Narrator".into(), release: false })?;
        let mut app = studio(&dir.path().join("guest"))?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest)));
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
        app.session = Session::Joined(Box::new(GuestSession::new(guest.clone())));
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
        app.session = Session::Joined(Box::new(GuestSession::new(guest.clone())));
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
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        let mut session = GuestSession::new(Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?);
        session.polling = true;
        app.session = Session::Joined(Box::new(session));
        let generation = app.guest_generation;
        app.job_or(|| panic!("poll exploded"), move |error| Event::GuestSnapshot(generation, Err(error)));
        wait(&mut app, |app| app.session.joined().is_some_and(|session| !session.polling));
        app.begin("task.exportingMix");
        app.job(|| panic!("export exploded"));
        wait(&mut app, |app| app.task.is_none());
        assert!(app.error && app.status.contains("export exploded"));
        // A task whose job never answers is let go by a second Cancel.
        let cancel = app.begin("task.exportingMix");
        assert!(!cancel.swap(true, Ordering::Relaxed));
        assert!(cancel.swap(true, Ordering::Relaxed), "The second press sees the first");
        Ok(())
    }

    #[test]
    fn a_guest_take_acknowledged_between_polls_survives_autosave_and_switch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(&dir.path().join("host"))?;
        let id = Uuid::new_v4().to_string();
        app.switch_document(id.clone(), scene(), vec![])?;
        app.port = 0;
        assert!(app.start_host());
        let host = app.session.host().unwrap();
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Alice")?;
        assert_eq!(guest.poll(0)?.unwrap().active_session.as_deref(), Some(id.as_str()));
        guest.edit(Edit::ClaimRole { role: "Narrator".into(), release: false })?;
        let local = Store::new(dir.path().join("guest"))?;
        guest.upload(&local, 1, None, Take { asset: Some(recording(&local)?), ..Take::default() })?;
        let saved = app.library.read(&id)?.scene.lines[0].take.clone();
        assert!(saved.asset.is_some());
        assert!(app.scene.lines[0].take.asset.is_none(), "the host window has not polled yet");
        app.persist()?;
        assert_eq!(app.library.read(&id)?.scene.lines[0].take, saved);
        app.new_scene(SceneKind::Free)?;
        assert_eq!(app.library.read(&id)?.scene.lines[0].take, saved);
        let next = guest.poll(0)?.unwrap();
        assert!(next.scene.free());
        assert_ne!(next.active_session.as_ref(), Some(&id));
        assert_eq!(next.active_session, app.prefs.active_scene);
        Ok(())
    }

    #[test]
    fn switching_to_a_single_scene_workspace_opens_the_original_document() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(&dir.path().join("data"))?;
        let projects = dir.path().join("early");
        fs::create_dir(&projects)?;
        let legacy = projects.join("scene.json");
        fs::write(&legacy, br#"{"document":"other"}"#)?;
        assert!(!workspace::is_workspace(&projects));
        let original = scene();
        fs::write(&legacy, serde_json::to_vec(&original)?)?;
        assert!(workspace::is_workspace(&projects));
        app.use_workspace(projects)?;
        assert_eq!(app.scene, original);
        app.scene.title = "Revised".into();
        app.persist()?;
        assert_eq!(app.library.read(app.prefs.active_scene.as_deref().unwrap())?.scene, app.scene);
        assert_eq!(workspace::read_legacy(&app.store)?, original);
        Ok(())
    }

    #[test]
    fn a_move_keeps_a_pending_take_from_before_ownership_receipts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(&dir.path().join("data"))?;
        app.switch_document(Uuid::new_v4().to_string(), scene(), vec![])?;
        let id = queue_take(&mut app, 1)?;
        let asset = app.pending.get(&id).unwrap().take.asset.clone().unwrap();
        let original = app.store.path(&asset)?;
        archive::forget_path(&original);
        let wav = fs::read(&original)?;
        app.move_workspace(dir.path().join("new"));
        wait(&mut app, |app| !app.workspace_moving);
        assert!(!original.exists());
        assert_eq!(fs::read(app.store.path(&asset)?)?, wav);
        assert!(app.pending.get(&id).is_some());
        Ok(())
    }

    #[test]
    fn a_workspace_move_requested_in_a_room_waits_for_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let data = dir.path().join("host");
        let parent = dir.path().join("destination");
        let mut app = studio(&data)?;
        app.switch_document(Uuid::new_v4().to_string(), scene(), vec![])?;
        app.port = 0;
        assert!(app.start_host());
        app.move_workspace(parent.clone());
        assert!(!app.workspace_moving && !parent.exists());
        assert_eq!(app.prefs.pending_workspace.as_ref(), Some(&parent));
        let take = Take { asset: Some(recording(&app.store)?), id: Some("late".into()), ..Take::default() };
        app.session.host().unwrap().install_take(1, None, take)?;
        app.leave_room();
        assert_eq!(app.scene.lines[0].take.id.as_deref(), Some("late"));
        drop(app);

        let mut restarted = Studio::new_at(Context::default(), "test".into(), None, data)?;
        wait(&mut restarted, |app| !app.workspace_moving);
        assert_eq!(restarted.store.root(), workspace::destination_for(&parent));
        assert!(restarted.prefs.pending_workspace.is_none());
        let asset = restarted.scene.lines[0].take.asset.as_deref().context("saved take")?;
        assert!(restarted.store.path(asset)?.is_file());
        Ok(())
    }

    #[test]
    fn the_host_keeps_its_take_when_guests_move_the_revision() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        app.scene = scene();
        let host = Host::start(0, "Alice".into(), app.scene.clone(), app.store.clone())?;
        let revision = host.snapshot().revision;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        app.session = Session::Hosting(Box::new(HostSession { revision, ..HostSession::new(host) }));
        app.session.host().unwrap().set_saver(app.prefs.active_scene.clone().map(|id| app.scene_saver(id)));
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
            app.store.register(name);
        }
        // The take was deleted; undo can bring it back.
        let mut before = scene();
        before.lines[0].take = Take { asset: Some(undone.clone()), id: Some("undone".into()), ..Take::default() };
        app.adopt(before.clone(), Vec::new());
        let line = before.lines[0].clone();
        app.apply_edit(Edit::UpdateLine { expected: line.clone(), line: Line { take: Take::default(), ..line } })?;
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
    fn single_player_edits_follow_room_rules_and_undo_the_trash() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        app.adopt(scene(), Vec::new());
        assert!(!app.can_undo(false));
        assert_eq!(app.scene_op(editor::SceneOp::DeleteLines(vec![1])), None);
        assert!(app.error && app.scene.lines.len() == 2, "Lines are deleted in Edit mode only");
        app.edit_room(Edit::SetEditMode(true));
        app.delete_lines(BTreeSet::from([1]));
        assert_eq!((app.scene.lines.len(), app.trash.len()), (1, 1));
        app.undo_edit(false);
        assert_eq!((app.scene.lines.len(), app.trash.len()), (2, 0), "Undo takes the line out of the trash");
        assert!(app.can_undo(true));
        app.undo_edit(true);
        assert_eq!((app.scene.lines.len(), app.trash.len()), (1, 1));
        let created = app.scene_op(editor::SceneOp::CreateLine(Line { character: "Narrator".into(), start: 4.0, end: 5.0, ..Line::default() }));
        assert_eq!(created, Some(3), "New lines skip the ids in the trash");
        // Another scene starts with its own history.
        app.adopt(scene(), Vec::new());
        assert!(!app.can_undo(false));
        Ok(())
    }

    #[test]
    fn cancelled_and_superseded_joins_cannot_open_a_room() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(&dir.path().join("guest"))?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let snapshot = guest.poll(0)?.context("snapshot")?;
        let first = app.begin("task.joiningRoom");
        first.store(true, Ordering::Relaxed);
        let next = app.begin("task.joiningRoom");
        app.events.send(Event::JoinProgress(first.clone(), 0.8))?;
        app.events.send(Event::Joined(first, Ok((guest, snapshot))))?;
        app.process_events();
        assert!(app.launching && !app.guest());
        assert_eq!(app.task.as_ref().unwrap().progress, 0.0);
        next.store(true, Ordering::Relaxed);
        app.events.send(Event::Joined(next, Err(anyhow::anyhow!("cancelled"))))?;
        app.process_events();
        assert!(app.launching && !app.guest() && app.task.is_none());
        assert!(app.launch.error.is_empty());
        Ok(())
    }

    #[test]
    fn parity_next_line_skips_audio_waiting_for_delivery_in_this_scene() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        app.switch_document(Uuid::new_v4().to_string(), scene(), Vec::new())?;
        app.draft = None;
        assert_eq!(app.next_line_candidate(), Some(1));
        let _upload = queue_take(&mut app, 1)?;
        assert_eq!(app.next_line_candidate(), Some(2));
        app.switch_document(Uuid::new_v4().to_string(), scene(), Vec::new())?;
        app.draft = None;
        assert_eq!(app.next_line_candidate(), Some(1));
        Ok(())
    }

    #[test]
    fn parity_review_draft_survives_restart_and_cannot_follow_another_take() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        let id = Uuid::new_v4().to_string();
        let mut episode = scene();
        episode.lines[0].take.id = Some("original".into());
        episode.lines[0].take.asset = Some(recording(&app.store)?);
        let line = episode.lines[0].clone();
        app.switch_document(id.clone(), episode.clone(), Vec::new())?;
        let key = (app.draft_scene(), line.id);
        let note = "Try again";
        app.set_retake_draft(key.clone(), Some(inspector::RetakeDraft::new(&line, note.into())));
        assert_eq!(app.own_presence().busy.as_deref(), Some("draft"));
        app.save_pending(true);
        drop(app);
        let mut app = studio(dir.path())?;
        app.switch_document(Uuid::new_v4().to_string(), episode.clone(), Vec::new())?;
        assert!(!app.has_scene_drafts());
        app.switch_document(id, episode, Vec::new())?;
        assert!(app.has_scene_drafts());
        let draft = &app.retake_drafts[&key];
        assert!(draft.same_take(&line) && !draft.conflict(&line));
        let mut other = line.clone();
        other.take.asset = Some(recording(&app.store)?);
        assert!(!draft.same_take(&other));
        assert!(draft.conflict(&Studio::reviewed_line(&line, None, "Different")));
        let next = Studio::reviewed_line(&line, None, note);
        assert!(next.needs_retake);
        app.inspector_command(inspector::Command::SaveNote(next), &line);
        assert_eq!(app.scene.lines[0].retake_comment.as_deref(), Some(note));
        assert!(!app.has_scene_drafts());
        app.save_pending(true);
        assert!(inspector::RetakeDraft::load(dir.path()).is_empty());
        Ok(())
    }

    #[test]
    fn parity_confirmation_never_deletes_a_replacement_recording() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        let mut episode = scene();
        episode.lines[0].take.id = Some("original".into());
        episode.lines[0].take.asset = Some(recording(&app.store)?);
        app.switch_document(Uuid::new_v4().to_string(), episode.clone(), Vec::new())?;
        app.inspector_command(inspector::Command::DeleteTake, &episode.lines[0]);
        let prompt = app.prompt.take().context("delete confirmation")?;
        episode.lines[0].take.id = Some("replacement".into());
        episode.lines[0].take.asset = Some(recording(&app.store)?);
        app.adopt(episode.clone(), Vec::new());
        app.answer(prompt, true, false);
        assert_eq!(app.scene.lines[0].take, episode.lines[0].take);
        Ok(())
    }

    #[test]
    fn parity_rejected_guest_edit_restores_only_edited_fields_and_keeps_timing_together() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        app.invite_input = host.invite("127.0.0.1");
        let guest = Guest::join(&app.invite_input, &host.code, "Bob")?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest)));
        app.take_snapshot(host.snapshot());
        let expected = app.scene.lines[0].clone();
        let line = Line { start: 0.7, caption: "My caption".into(), ..expected.clone() };
        // The host changes the caption between the guest's snapshot and Save.
        host.apply(Edit::SetEditMode(true))?;
        app.take_snapshot(host.snapshot());
        let concurrent = Line { caption: "Host".into(), ..expected.clone() };
        host.apply(Edit::PatchLines(vec![editor::Patch::line(&expected, &concurrent)]))?;
        app.inspector_command(inspector::Command::SaveDraft(line.clone()), &expected);
        assert!(matches!(joined(&mut app).edit_queue.front(), Some((_, Edit::PatchLines(_)))));
        wait(&mut app, |app| app.session.queued_edits() == 0);
        assert!(app.has_scene_drafts());
        let current = Line { character: "New".into(), end: 1.7, ..expected.clone() };
        let (base, draft) = app.line_draft(&current);
        assert_eq!((base.end, draft.start, draft.end), (expected.end, line.start, expected.end));
        assert_eq!(draft.caption, "My caption");
        assert_eq!(draft.character, "New");
        app.restore_rejected_draft(expected.clone(), Line { caption: "Late".into(), ..expected });
        assert_eq!(app.line_draft(&current).1.caption, "My caption");
        Ok(())
    }

    #[test]
    fn parity_save_rechecks_room_after_picker_and_keeps_selected_path() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        let mut episode = scene();
        episode.media.video = Some(app.store.add(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media/h264.mov"), false)?);
        let host = Host::start(0, "Bob".into(), episode, app.store.clone())?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Alice")?;
        guest.edit(Edit::ClaimRole { role: "Narrator".into(), release: false })?;
        app.session = Session::Hosting(Box::new(HostSession::new(host)));
        guest.edit(Edit::Recording(Some(1)))?;
        assert!(app.remote_presence.is_empty());
        let path = dir.path().join("saved.dubline");
        app.save_project_to(Some(path.clone()), false);
        let prompt = app.prompt.take().context("live recording warning")?;
        assert!(!path.exists());
        guest.edit(Edit::Recording(None))?;
        app.answer(prompt, false, true);
        wait(&mut app, |app| app.task.is_none());
        assert!(path.exists(), "{}", app.status);
        Ok(())
    }

    #[test]
    fn inspector_drafts_follow_the_scene_and_line_without_restoring_stale_audio() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        let id = Uuid::new_v4().to_string();
        app.switch_document(id.clone(), scene(), Vec::new())?;
        app.select(1, false);
        let line = app.draft.clone().context("line")?;
        let mut edit = line.clone();
        edit.caption = "Draft".into();
        app.remember_line_draft(&line, line.clone(), edit);
        app.select(2, false);
        assert!(app.has_scene_drafts());
        app.save_project_checked(false);
        assert!(app.prompt.take().is_some());
        app.switch_document(Uuid::new_v4().to_string(), scene(), Vec::new())?;
        app.select(1, false);
        assert!(!app.has_scene_drafts());
        assert_eq!(app.draft.as_ref().unwrap().caption, line.caption);
        let mut original = scene();
        original.lines[0].start = 0.8;
        original.lines[0].take.volume = 0.42;
        app.switch_document(id, original, Vec::new())?;
        app.select(1, false);
        let restored = app.draft.as_ref().context("draft")?;
        assert_eq!(restored.caption, "Draft");
        assert_eq!(restored.start, 0.8);
        assert_eq!(restored.take.volume, 0.42);
        let current = app.scene.lines[0].clone();
        app.remember_line_draft(&current, current.clone(), current.clone());
        assert!(!app.has_scene_drafts());
        Ok(())
    }

    #[test]
    fn failed_imports_keep_the_selected_subtitle_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        let missing = dir.path().join("missing.srt");
        app.dialogs.form.subtitles = Some(missing.clone());
        app.create_free_scene();
        assert_eq!(app.dialogs.form.subtitles.as_ref(), Some(&missing));
        app.dialogs.importing_form = true;
        app.events.send(Event::NewScene(Err(anyhow::anyhow!("bad media"))))?;
        app.process_events();
        assert_eq!(app.dialogs.form.subtitles.as_ref(), Some(&missing));
        app.dialogs.importing_form = true;
        app.events.send(Event::NewScene(Ok(scene())))?;
        app.process_events();
        assert!(app.dialogs.form.subtitles.is_none());
        Ok(())
    }

    #[test]
    fn failed_project_open_does_not_host_the_next_scene() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        app.launch_after_open = true;
        app.events.send(Event::NewScene(Err(anyhow::anyhow!("invalid project"))))?;
        app.events.send(Event::NewScene(Ok(scene())))?;
        app.process_events();
        assert!(app.session.host().is_none());
        assert_eq!(app.scene.lines.len(), 2);
        Ok(())
    }

    #[test]
    fn an_expired_edit_waits_for_its_scene_after_rejoining() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        host.set_sessions(Vec::new(), Some("A".into()));
        let mut app = studio(&dir.path().join("guest"))?;
        app.invite_input = host.invite("127.0.0.1");
        app.invite_code = host.code.clone();
        let guest = Guest::join(&app.invite_input, &host.code, "Bob")?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest.clone())));
        app.take_snapshot(guest.poll(0)?.context("initial snapshot")?);
        app.decide_sharing(true);
        // Invalidate the token without waiting a minute for the host to forget it.
        guest.leave()?;
        assert_eq!(RoomError::find(&guest.poll(0).unwrap_err()), Some(&RoomError::Expired));
        app.edit_room(Edit::ClaimRole { role: "Narrator".into(), release: false });
        wait(&mut app, |app| !app.session.joined().unwrap().edit_in_flight);
        let id = joined(&mut app).edit_queue.front().context("edit dropped")?.0.clone();
        assert!(app.edit_queue_path().exists());
        host.set_sessions(Vec::new(), Some("B".into()));
        app.rejoin();
        wait(&mut app, |app| !app.session.joined().unwrap().polling);
        let guest = joined(&mut app).guest.clone();
        assert!(guest.peer_sharing());
        app.flush_edits();
        assert!(!joined(&mut app).edit_in_flight);
        app.take_snapshot(guest.poll(0)?.context("B")?);
        assert_eq!(app.session.queued_edits(), 0);
        assert_eq!(app.edit_queues()?["A"][0][0], id);
        assert!(host.snapshot().scene.role_claims.is_empty());
        host.set_sessions(Vec::new(), Some("A".into()));
        app.take_snapshot(guest.poll(0)?.context("A")?);
        wait(&mut app, |app| app.session.queued_edits() == 0);
        assert_eq!(host.snapshot().scene.role_claims.get("Narrator").map(String::as_str), Some("Bob"));
        assert!(!app.edit_queue_path().exists());
        Ok(())
    }

    #[test]
    fn unconfirmed_edits_survive_leaving_and_replay_on_return() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        let invite = host.invite("127.0.0.1");
        let guest = Guest::join(&invite, &host.code, "Bob")?;
        let mut app = studio(&dir.path().join("guest"))?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest.clone())));
        app.invite_input = invite;
        app.take_snapshot(guest.poll(0)?.context("snapshot")?);
        // The host is unreachable for this edit: it waits in the queue and on disk.
        joined(&mut app).edit_in_flight = true;
        app.edit_room(Edit::ClaimRole { role: "Narrator".into(), release: false });
        assert_eq!(app.session.queued_edits(), 1);
        app.leave_room();
        assert!(app.session.queued_edits() == 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        while host.snapshot().participants.len() > 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        app.session = Session::Joined(Box::new(GuestSession::new(Guest::join(&app.invite_input, &host.code, "Bob")?)));
        drop(guest);
        joined(&mut app).edit_in_flight = false;
        app.restore_edit_queue();
        assert_eq!(app.session.queued_edits(), 1, "The edit is back for the same room");
        wait(&mut app, |app| app.session.queued_edits() == 0);
        assert_eq!(host.snapshot().scene.role_claims.get("Narrator").map(String::as_str), Some("Bob"));
        assert!(!app.edit_queue_path().exists());
        Ok(())
    }

    #[test]
    fn line_drags_and_their_undo_reach_the_host_in_order() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        let invite = host.invite("127.0.0.1");
        let guest = Guest::join(&invite, &host.code, "Bob")?;
        let mut app = studio(&dir.path().join("guest"))?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest.clone())));
        app.invite_input = invite;
        app.take_snapshot(guest.poll(0)?.context("snapshot")?);
        // Both wait behind an edit still in flight, so the undo cannot overtake the drag.
        joined(&mut app).edit_in_flight = true;
        let line = app.scene.lines[0].clone();
        let moved = Line { start: line.start + 0.2, end: line.end + 0.2, ..line.clone() };
        app.submit_editor_lines(&[(&line, moved)])?;
        app.undo_edit(false);
        assert_eq!(app.session.queued_edits(), 2);
        assert!(matches!(joined(&mut app).edit_queue[1].1, Edit::UndoCaptionEdit));
        joined(&mut app).edit_in_flight = false;
        app.flush_edits();
        wait(&mut app, |app| app.session.queued_edits() == 0 && !app.session.joined().is_some_and(|session| session.edit_in_flight));
        assert_eq!(host.snapshot().scene.lines[0].start, line.start, "The drag was undone");
        let again = guest.edit(Edit::UndoCaptionEdit);
        assert!(again.is_err_and(|error| RoomError::find(&error) == Some(&RoomError::NothingToUndo)), "Both were applied");
        Ok(())
    }

    #[test]
    fn a_guest_follows_the_room_over_its_live_session() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        let invite = host.invite("127.0.0.1");
        let guest = Guest::join(&invite, &host.code, "Bob")?;
        let mut app = studio(&dir.path().join("guest"))?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest)));
        app.invite_input = invite;
        app.poll();
        assert!(joined(&mut app).link.is_some(), "The guest opened a live session instead of polling");
        wait(&mut app, |app| app.participants.contains(&"Bob".to_owned()) && app.ping.is_some());
        host.apply(Edit::Chat("pushed".into()))?;
        wait(&mut app, |app| app.messages.iter().any(|message| message.text == "pushed"));
        app.edit_room(Edit::ClaimRole { role: "Narrator".into(), release: false });
        wait(&mut app, |app| app.session.queued_edits() == 0 && app.scene.role_claims.get("Narrator").is_some());
        assert_eq!(host.snapshot().scene.role_claims.get("Narrator").map(String::as_str), Some("Bob"));
        assert!(!joined(&mut app).polling, "No poll ran");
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

    fn saved_workspace(dir: &Path) -> Result<Option<PathBuf>> {
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(dir.join("settings.json"))?)?;
        Ok(saved["workspace"].as_str().map(PathBuf::from))
    }

    #[test]
    fn settings_keep_the_storage_folder_when_one_value_is_unreadable() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let chosen = dir.path().join("Projects");
        // A newer version wrote a theme and a limit this one does not know, and a new option.
        let settings = serde_json::json!({
            "workspace": chosen, "name": "Bob", "check_updates": false, "cache_gb": 7.5,
            "theme": "midnight", "upload_limit": -1, "future_option": { "x": 1 },
        });
        fs::write(dir.path().join("settings.json"), settings.to_string())?;
        fs::write(dir.path().join("settings.json").with_extension("json.bak"), br#"{"check_updates":false}"#)?;
        let app = studio_keep(dir.path())?;
        assert_eq!(app.prefs.workspace.as_deref(), Some(chosen.as_path()));
        assert_eq!(app.store.root(), chosen.as_path());
        assert_eq!((app.prefs.name.as_str(), app.prefs.cache_gb, app.prefs.upload_limit), ("Bob", 7.5, 0));
        assert!(app.storage_problem.is_none());
        app.save_prefs()?;
        assert_eq!(saved_workspace(dir.path())?, Some(chosen));
        Ok(())
    }

    #[test]
    fn an_unavailable_storage_folder_is_reported_and_remembered() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let blocked = dir.path().join("Blocker");
        fs::write(&blocked, b"not a folder")?;
        let chosen = blocked.join("Projects");
        let settings = serde_json::json!({ "workspace": chosen, "check_updates": false });
        fs::write(dir.path().join("settings.json"), settings.to_string())?;
        let app = studio_keep(dir.path())?;
        assert!(app.storage_problem.as_deref().is_some_and(|problem| problem.contains("Blocker")));
        assert_eq!(app.store.root(), dir.path().join("workspace").as_path(), "Work goes on in the default folder");
        // Once the folder is back, the next start uses it again.
        app.save_prefs()?;
        assert_eq!(saved_workspace(dir.path())?, Some(chosen));
        Ok(())
    }

    #[test]
    fn broken_edit_queues_are_preserved_before_new_edits_are_saved() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        let mut app = studio(&dir.path().join("guest"))?;
        app.invite_input = host.invite("127.0.0.1");
        let guest = Guest::join(&app.invite_input, &host.code, "Bob")?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest)));
        let path = app.edit_queue_path();
        let key = app.room_key();
        let other = serde_json::json!([["other-id", Edit::Chat("later".into())]]);
        let future = serde_json::to_vec(&serde_json::json!({
            (key.clone()): [["original", {"FutureEdit": 1}]], "other": other
        }))?;
        let truncated = br#"{"previous":[["left"#.to_vec();
        for original in [&truncated, &future] {
            fs::write(&path, original)?;
            app.restore_edit_queue();
            assert!(app.error && app.session.queued_edits() == 0);
            app.write_edit_queue()?;
            assert_eq!(&fs::read(&path)?, original, "empty queues leave the source alone");
            joined(&mut app).edit_in_flight = true;
            app.edit_room(Edit::Chat("new".into()));
            let saved = app.edit_queues()?;
            assert_eq!(saved[&key][0][1], serde_json::json!(Edit::Chat("new".into())));
            if original == &future {
                assert_eq!(saved["other"], other);
            }
            joined(&mut app).edit_queue.clear();
            app.restore_edit_queue();
            assert_eq!(app.session.queued_edits(), 1);
            joined(&mut app).edit_queue.clear();
        }
        let copies: Vec<_> = fs::read_dir(&app.data_dir)?.flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("edit-queue."))
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "bak"))
            .map(|entry| fs::read(entry.path())).collect::<std::io::Result<_>>()?;
        assert_eq!(copies.len(), 2);
        assert!(copies.contains(&truncated) && copies.contains(&future));
        Ok(())
    }

    #[test]
    fn one_unreadable_room_queue_never_costs_the_others_their_edits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        let invite = host.invite("127.0.0.1");
        let guest = Guest::join(&invite, &host.code, "Bob")?;
        let mut app = studio(&dir.path().join("guest"))?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest.clone())));
        app.invite_input = invite;
        app.take_snapshot(guest.poll(0)?.context("snapshot")?);
        // Another room's queue holds an edit a newer version wrote, which this one cannot read.
        let other = serde_json::json!([["op-other", Edit::Chat("later".into())]]);
        let future = serde_json::json!([["op-future", { "FutureEdit": { "x": 1 } }]]);
        let mut queues = serde_json::Map::new();
        queues.insert(app.room_key(), serde_json::json!([["op-claim", Edit::ClaimRole { role: "Narrator".into(), release: false }]]));
        queues.insert("other:1#key".into(), other.clone());
        queues.insert("future:2#key".into(), future.clone());
        fs::write(app.edit_queue_path(), serde_json::Value::Object(queues).to_string())?;
        app.restore_edit_queue();
        wait(&mut app, |app| app.session.queued_edits() == 0 && !app.session.joined().is_some_and(|session| session.edit_in_flight));
        assert_eq!(host.snapshot().scene.role_claims.get("Narrator").map(String::as_str), Some("Bob"));
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(app.edit_queue_path())?)?;
        assert_eq!((&saved["other:1#key"], &saved["future:2#key"]), (&other, &future));
        assert!(saved.get(app.room_key()).is_none(), "The sent edit is no longer queued");
        Ok(())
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
        studio.adopt(scene, Vec::new());
        studio.prefs.zoom = 30.0;
        let input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 900.0))),
            ..Default::default()
        };
        let frame = |studio: &mut Studio| {
            let mut output = ctx.run_ui(input(), |ui| studio.workspace(ui));
            // This headless benchmark has no renderer to consume texture updates.
            output.textures_delta.clear();
            ctx.tessellate(output.shapes, output.pixels_per_point).len()
        };
        for _ in 0..10 {
            frame(&mut studio);
        }
        let mut output = ctx.run_ui(input(), |ui| studio.workspace(ui));
        output.textures_delta.clear();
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
        let measure = |studio: &mut Studio, label: &str| {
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

#[cfg(test)]
mod workflow_tests {
    use super::*;
    use crate::model::Quality;
    use crate::room::Host;

    /// A single-player studio, past the launcher, in a window of its own.
    pub(super) fn studio(dir: &Path) -> Result<(Studio, Context)> {
        fs::write(dir.join("settings.json"), r#"{"check_updates":false,"name":"Ann"}"#)?;
        let ctx = Context::default();
        let mut app = Studio::new_at(ctx.clone(), "test".into(), None, dir.to_path_buf())?;
        app.launching = false;
        Ok((app, ctx))
    }

    fn line(id: u64, character: &str, start: f64) -> Line {
        Line { id, character: character.into(), caption: format!("Line {id}"), start, end: start + 1.0, ..Line::default() }
    }

    fn recorded(mut line: Line) -> Line {
        line.take = Take { asset: Some(format!("recordings/{}.wav", line.id)), id: Some(format!("t{}", line.id)), recorded_by: Some("Ann".into()), ..Take::default() };
        line
    }

    /// Lines out of id order, with a tie in time and a recorded one.
    fn scene() -> Scene {
        let mut scene = Scene::new("Keys".into());
        scene.roles = vec!["A".into(), "B".into()];
        scene.lines = vec![line(5, "B", 1.0), line(4, "A", 10.0), line(1, "A", 2.0), recorded(line(2, "A", 4.0)), line(3, "A", 6.0), line(6, "A", 10.0)];
        scene
    }

    /// One frame with these keys pressed (and their text typed).
    pub(super) fn press(app: &mut Studio, ctx: &Context, keys: &[(egui::Key, egui::Modifiers)]) {
        let held = keys.first().map(|(_, modifiers)| *modifiers).unwrap_or_default();
        let mut events = vec![egui::Event::ModifiersChanged(held)];
        for (key, modifiers) in keys {
            events.push(egui::Event::Key { key: *key, physical_key: None, pressed: true, repeat: false, modifiers: *modifiers });
            if modifiers.is_none() && let Some(text) = key.name().chars().next().filter(|_| key.name().len() == 1) {
                events.push(egui::Event::Text(text.to_lowercase().to_string()));
            }
        }
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 900.0))),
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| app.interface(ui)).textures_delta.clear();
    }

    fn key(app: &mut Studio, ctx: &Context, key: egui::Key) {
        press(app, ctx, &[(key, egui::Modifiers::NONE)]);
    }

    fn ui_frame(app: &mut Studio, ctx: &Context, events: Vec<egui::Event>) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 900.0))),
            events,
            ..Default::default()
        };
        let mut frame = ctx.run_ui(input, |ui| app.interface(ui));
        frame.textures_delta.clear();
        frame
    }

    fn text_rect(frame: &egui::FullOutput, target: &str) -> Option<Rect> {
        frame.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(label) if label.galley.text() == target => Some(Rect::from_min_size(label.pos, label.galley.size())),
            _ => None,
        })
    }

    fn room_ui(dir: &Path) -> Result<(Studio, Context)> {
        let (mut app, ctx) = studio(dir)?;
        let host = Host::start(0, "Ann".into(), Scene::new("Test".into()), app.store.clone())?;
        app.session = Session::Hosting(Box::new(HostSession::new(host)));
        app.participants = vec!["Ann".into(), "Аня".into(), "Анна Ли".into(), "Innvar".into()];
        app.prefs.layout.chat = true;
        ui_frame(&mut app, &ctx, vec![]);
        Ok((app, ctx))
    }

    #[test]
    fn studio_ui_mentions_tab_cycles_then_enter_sends_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = room_ui(dir.path())?;
        let id = egui::Id::unique("room-chat-input");
        ctx.memory_mut(|m| m.request_focus(id));
        ui_frame(&mut app, &ctx, vec![]);
        let output = ui_frame(&mut app, &ctx, vec![egui::Event::Text("Привет, @аН".into())]);
        assert!(text_rect(&output, "@Анна Ли").is_some());
        assert!(text_rect(&output, "@Аня").is_some());
        key(&mut app, &ctx, egui::Key::Tab);
        assert_eq!(app.message, "Привет, @Анна Ли ");
        assert!(ctx.memory(|m| m.has_focus(id)));
        key(&mut app, &ctx, egui::Key::Tab);
        assert_eq!(app.message, "Привет, @Аня ");
        press(&mut app, &ctx, &[(egui::Key::Tab, egui::Modifiers::SHIFT)]);
        assert_eq!(app.message, "Привет, @Анна Ли ");
        key(&mut app, &ctx, egui::Key::Enter);
        assert!(app.message.is_empty());
        assert_eq!(app.messages.iter().filter(|m| m.text.trim() == "Привет, @Анна Ли").count(), 1);
        Ok(())
    }

    #[test]
    fn studio_ui_mentions_click_inserts_and_escape_keeps_text() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = room_ui(dir.path())?;
        let id = egui::Id::unique("room-chat-input");
        ctx.memory_mut(|m| m.request_focus(id));
        ui_frame(&mut app, &ctx, vec![]);
        let frame = ui_frame(&mut app, &ctx, vec![egui::Event::Text("@".into())]);
        assert!(text_rect(&frame, "@Ann").is_none());
        let pos = text_rect(&frame, "@Innvar").context("participant suggestion")?.center();
        ui_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            ui_frame(&mut app, &ctx, vec![egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }]);
        }
        assert_eq!(app.message, "@Innvar ");
        assert!(ctx.memory(|m| m.has_focus(id)), "clicking a name should keep the editor focused");
        ui_frame(&mut app, &ctx, vec![]);
        ui_frame(&mut app, &ctx, vec![egui::Event::Text("и @а".into())]);
        key(&mut app, &ctx, egui::Key::Escape);
        let frame = ui_frame(&mut app, &ctx, vec![]);
        assert!(text_rect(&frame, "@Аня").is_none());
        assert_eq!(app.message, "@Innvar и @а");
        assert!(ctx.memory(|m| m.has_focus(id)));
        Ok(())
    }

    #[test]
    fn studio_ui_timeline_click_and_one_wheel_notch_on_a_long_scene() -> Result<()> {
        use crate::model::{EditorMode, FreeTrack, SceneKind};
        for (kind, editor) in [(SceneKind::Free, EditorMode::Dub), (SceneKind::Dub, EditorMode::Dub), (SceneKind::Dub, EditorMode::Edit)] {
            let dir = tempfile::tempdir()?;
            let (mut app, ctx) = studio(dir.path())?;
            app.scene = Scene::with_kind("Timeline".into(), kind);
            app.scene.editor_mode = editor;
            if kind == SceneKind::Free {
                app.scene.tracks = vec![FreeTrack::new("a".into(), "A".into())];
                app.scene.clips = vec![crate::free::recorded_clip("a", "recordings/test.wav".into(), 1.0, 3.0, "Ann", None, None)];
            } else {
                app.scene.roles = vec!["A".into()];
                app.scene.lines = vec![line(1, "A", 3.0)];
            }
            app.info = Some(media::VideoInfo { duration: 1440.0, ..Default::default() });
            app.prefs.zoom = 60.0;
            app.tl.fit = false;
            app.tl.audio_open = false;
            let label = app.prefs.layout.role_column(1600.0);
            let pos = Pos2::new(label + 210.0, if editor == EditorMode::Edit { 154.0 } else { 130.0 });
            let frame = |app: &mut Studio, events: Vec<egui::Event>| {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 500.0))),
                    events,
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| app.timeline(ui)).textures_delta.clear();
            };
            frame(&mut app, vec![]);
            frame(&mut app, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(&mut app, vec![egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                }]);
            }
            assert!((app.transport.position - 3.5).abs() < 0.01, "{kind:?}/{editor:?}: {}", app.transport.position);
            assert!(if kind == SceneKind::Free { !app.free_view.clips.is_empty() } else { app.selected.contains(&1) });
            app.tl.scroll.x = 6000.0;
            frame(&mut app, vec![egui::Event::MouseWheel {
                source: egui::MouseWheelSource::Unknown, phase: egui::TouchPhase::Move,
                unit: egui::MouseWheelUnit::Line, delta: Vec2::new(0.0, -1.0), modifiers: egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
            }]);
            for _ in 0..30 {
                frame(&mut app, vec![]);
            }
            assert!((52.0..60.0).contains(&app.prefs.zoom), "{kind:?}: {}", app.prefs.zoom);
            let at = (app.tl.scroll.x + pos.x - label) / app.prefs.zoom;
            assert!((at - 103.5).abs() < 0.001, "{kind:?}: {at}");
        }
        Ok(())
    }

    #[test]
    fn studio_ui_fullscreen_reveals_controls_at_bottom_and_accepts_clicks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        app.fullscreen = true;
        let centre = egui::Event::PointerMoved(Pos2::new(800.0, 450.0));
        assert!(text_rect(&ui_frame(&mut app, &ctx, vec![centre.clone()]), "CC").is_none());
        let frame = ui_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(Pos2::new(810.0, 899.0))]);
        let pos = text_rect(&frame, "CC").context("fullscreen controls")?.center();
        let captions = app.prefs.captions;
        ui_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            ui_frame(&mut app, &ctx, vec![egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }]);
        }
        assert_ne!(app.prefs.captions, captions);
        assert!(app.fullscreen);
        assert!(text_rect(&ui_frame(&mut app, &ctx, vec![centre]), "CC").is_none());
        Ok(())
    }

    #[test]
    fn studio_ui_ping_fits_beside_name_even_with_moderator_controls() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = room_ui(dir.path())?;
        app.moderators.insert("Innvar".into());
        app.peers.insert("Innvar".into(), crate::room::PeerStatus { ping: Some(50), activity: None });
        app.prefs.layout = serde_json::from_str(r#"{"lobby":310,"chat":true}"#)?;
        let frame = ui_frame(&mut app, &ctx, vec![]);
        let name = text_rect(&frame, "Innvar").context("name")?;
        let ping = text_rect(&frame, "● 50 ms").context("ping")?;
        assert!((name.center().y - ping.center().y).abs() < 3.0, "{name:?} {ping:?}");
        assert!(ping.left() > name.right() && ping.left() < name.right() + 20.0, "{name:?} {ping:?}");
        assert!(ping.right() < 310.0);
        let long = "Innvar with an exceptionally long name";
        app.participants = vec!["Ann".into(), long.into()];
        app.moderators.insert(long.into());
        app.peers.insert(long.into(), crate::room::PeerStatus { ping: Some(305), activity: None });
        app.prefs.layout = serde_json::from_str(r#"{"lobby":190,"chat":true}"#)?;
        let frame = ui_frame(&mut app, &ctx, vec![]);
        let name = text_rect(&frame, long).context("truncated name")?;
        let ping = ["● 305 ms", "305ms", "305", "●"].iter()
            .find_map(|s| text_rect(&frame, s)).context("compact ping")?;
        let shield = text_rect(&frame, "🛡").context("moderator badge")?;
        assert!(name.right() <= ping.left() && ping.right() < shield.left(), "{name:?} {ping:?} {shield:?}");
        Ok(())
    }

    fn selected(app: &Studio) -> Option<u64> {
        app.draft.as_ref().map(|line| line.id)
    }

    pub(super) fn toast(app: &Studio) -> String {
        app.overlays.toast.as_ref().map(|toast| toast.text.clone()).unwrap_or_default()
    }

    #[test]
    fn n_and_shift_n_walk_the_shown_lines_in_time_order() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        app.adopt(scene(), Vec::new());
        key(&mut app, &ctx, egui::Key::Escape);
        // From the playhead: every line in time, equal times by id, stopping at the last.
        let mut order = Vec::new();
        for _ in 0..7 {
            key(&mut app, &ctx, egui::Key::N);
            order.push(selected(&app).context("selected")?);
        }
        assert_eq!(order, [5, 1, 2, 3, 4, 6, 6]);
        assert_eq!(app.transport.position, 10.0 - app.prefs.preroll, "The playhead waits a preroll before the line");
        press(&mut app, &ctx, &[(egui::Key::N, egui::Modifiers::SHIFT)]);
        assert_eq!(selected(&app), Some(4));
        // Ctrl+N belongs to another command.
        press(&mut app, &ctx, &[(egui::Key::N, egui::Modifiers::COMMAND)]);
        assert_eq!(selected(&app), Some(4));
        // A status filter hides recorded lines from the walk.
        app.select(1, false);
        app.tl.status = timeline::Status::Unrecorded;
        key(&mut app, &ctx, egui::Key::N);
        assert_eq!(selected(&app), Some(3));
        // The first line seeks no earlier than the start.
        app.select(1, false);
        app.tl.status = timeline::Status::All;
        press(&mut app, &ctx, &[(egui::Key::N, egui::Modifiers::SHIFT)]);
        assert_eq!((selected(&app), app.transport.position), (Some(5), 0.0));
        Ok(())
    }

    #[test]
    fn escape_in_the_search_field_keeps_the_selected_lines() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        app.adopt(scene(), Vec::new());
        app.edit_room(Edit::SetEditMode(true));
        app.select(3, false);
        app.select(4, true);
        press(&mut app, &ctx, &[(egui::Key::F, egui::Modifiers::COMMAND)]);
        press(&mut app, &ctx, &[]);
        assert!(ctx.text_edit_focused());
        key(&mut app, &ctx, egui::Key::Escape);
        assert!(!app.show_search);
        assert_eq!(app.selected.len(), 2);
        // The next one is for the studio again.
        key(&mut app, &ctx, egui::Key::Escape);
        assert!(app.selected.is_empty());
        Ok(())
    }

    #[test]
    fn typing_in_a_text_field_never_triggers_shortcuts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        app.adopt(scene(), Vec::new());
        app.edit_room(Edit::SetEditMode(true));
        app.select(3, false);
        // Ctrl+F opens the search with the focus in it.
        press(&mut app, &ctx, &[(egui::Key::F, egui::Modifiers::COMMAND)]);
        key(&mut app, &ctx, egui::Key::Escape);
        press(&mut app, &ctx, &[(egui::Key::F, egui::Modifiers::COMMAND)]);
        press(&mut app, &ctx, &[]);
        assert!(app.show_search && ctx.text_edit_focused());
        let lines = app.scene.lines.clone();
        for typed in [egui::Key::N, egui::Key::R, egui::Key::F, egui::Key::Space, egui::Key::Delete, egui::Key::ArrowRight] {
            key(&mut app, &ctx, typed);
        }
        assert_eq!(app.filter, "nrf");
        assert_eq!((selected(&app), &app.scene.lines, app.fullscreen, app.recording.is_none()), (Some(3), &lines, false, true));
        assert!(!app.transport.playing());
        // Escape leaves the search; the keys are shortcuts again.
        key(&mut app, &ctx, egui::Key::Escape);
        press(&mut app, &ctx, &[]);
        assert!(!app.show_search && app.filter.is_empty() && !ctx.text_edit_focused());
        key(&mut app, &ctx, egui::Key::N);
        assert_eq!(selected(&app), Some(4));
        Ok(())
    }

    #[test]
    fn f8_walks_the_lines_that_need_attention_and_wraps() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        let mut scene = Scene::new("Review".into());
        scene.roles = vec!["A".into()];
        let warned = |id, warnings: &[&str]| {
            let mut line = recorded(line(id, "A", id as f64));
            line.take.quality = Some(Quality { version: 1, duration: 1.0, peak: 1.0, rms: 0.1, silence_ratio: 0.0, clipped_samples: 3, warnings: warnings.iter().map(|warning| (*warning).to_owned()).collect() });
            line
        };
        let mut retake = recorded(line(3, "A", 3.0));
        retake.needs_retake = true;
        scene.lines = vec![recorded(line(1, "A", 1.0)), line(2, "A", 2.0), retake, warned(4, &["clipped"]), warned(5, &["quiet"])];
        app.adopt(scene, Vec::new());
        let mut order = Vec::new();
        for _ in 0..4 {
            key(&mut app, &ctx, egui::Key::F8);
            order.push(selected(&app).context("selected")?);
        }
        assert_eq!(order, [2, 3, 4, 2], "Unrecorded, marked for a retake, clipped; then from the start");
        press(&mut app, &ctx, &[(egui::Key::F8, egui::Modifiers::SHIFT)]);
        assert_eq!(selected(&app), Some(4));
        // Nothing left to check: the selection stays and the studio says so.
        let mut ready = app.scene.clone();
        ready.lines.retain(|line| line.id == 1 || line.id == 5);
        app.adopt(ready, Vec::new());
        app.select(5, false);
        key(&mut app, &ctx, egui::Key::F8);
        assert_eq!((selected(&app), toast(&app)), (Some(5), app.prefs.locale.tr("review.ready").to_owned()));
        Ok(())
    }

    #[test]
    fn enter_explains_what_is_missing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        app.adopt(scene(), Vec::new());
        key(&mut app, &ctx, egui::Key::Enter);
        assert_eq!(toast(&app), app.prefs.locale.tr("inspector.empty"));
        app.select(1, false);
        key(&mut app, &ctx, egui::Key::Enter);
        assert_eq!(toast(&app), app.prefs.locale.tr("keys.noTake"));
        key(&mut app, &ctx, egui::Key::O);
        assert_eq!(app.status, app.prefs.locale.tr("reference.unavailable"), "No original voice to play");
        Ok(())
    }

    #[test]
    fn edit_keys_nudge_delete_undo_and_redo() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        app.adopt(scene(), Vec::new());
        let start = |app: &Studio, id: u64| app.scene.lines.iter().find(|line| line.id == id).map(|line| line.start);
        // In Dub mode the arrows seek and Delete deletes nothing.
        app.select(3, false);
        key(&mut app, &ctx, egui::Key::ArrowRight);
        key(&mut app, &ctx, egui::Key::Delete);
        assert_eq!((start(&app, 3), app.transport.position), (Some(6.0), 3.0));
        app.edit_room(Edit::SetEditMode(true));
        key(&mut app, &ctx, egui::Key::ArrowRight);
        press(&mut app, &ctx, &[(egui::Key::ArrowLeft, egui::Modifiers::SHIFT)]);
        assert!((start(&app, 3).context("line")? - 5.1).abs() < 1e-9);
        press(&mut app, &ctx, &[(egui::Key::Z, egui::Modifiers::COMMAND)]);
        assert!((start(&app, 3).context("line")? - 6.1).abs() < 1e-9);
        key(&mut app, &ctx, egui::Key::Delete);
        assert_eq!((start(&app, 3), app.trash.len()), (None, 1));
        press(&mut app, &ctx, &[(egui::Key::Z, egui::Modifiers::COMMAND)]);
        assert_eq!((app.scene.lines.len(), app.trash.len()), (6, 0));
        let lang = app.prefs.locale;
        assert_eq!(toast(&app), lang.tf("undo.undone", &[("what", &lang.tr("undo.kind.lines"))]));
        press(&mut app, &ctx, &[(egui::Key::Y, egui::Modifiers::COMMAND)]);
        assert_eq!(app.trash.len(), 1);
        press(&mut app, &ctx, &[(egui::Key::Z, egui::Modifiers::COMMAND)]);
        press(&mut app, &ctx, &[(egui::Key::Z, egui::Modifiers::COMMAND | egui::Modifiers::SHIFT)]);
        assert_eq!(app.trash.len(), 1, "Ctrl+Shift+Z redoes too");
        // Protected timings: the arrows seek instead of moving lines.
        press(&mut app, &ctx, &[(egui::Key::Z, egui::Modifiers::COMMAND)]);
        app.edit_room(Edit::ProtectTimings(true));
        app.select(1, false);
        app.transport.position = 0.0;
        key(&mut app, &ctx, egui::Key::ArrowRight);
        assert_eq!((start(&app, 1), app.transport.position), (Some(2.0), 3.0));
        key(&mut app, &ctx, egui::Key::Delete);
        assert!(app.trash.is_empty());
        Ok(())
    }

    #[test]
    fn next_line_prefers_the_current_role_and_skips_others_lines() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, _ctx) = studio(dir.path())?;
        let owned = |mut line: Line, owner: &str| {
            line.claimed_by = Some(owner.into());
            line
        };
        let mut scene = Scene::new("Next".into());
        scene.roles = vec!["A".into(), "B".into()];
        scene.lines = vec![
            owned(line(5, "B", 1.0), "Ann"),
            owned(line(4, "A", 10.0), "Ann"),
            owned(line(1, "A", 2.0), "Ann"),
            owned(recorded(line(2, "A", 4.0)), "Ann"),
            owned(line(3, "A", 6.0), "Bob"),
        ];
        // Alone, every line is one's own.
        app.adopt(scene.clone(), Vec::new());
        app.select(2, false);
        assert_eq!(app.next_line_candidate(), Some(3));
        // Hosting a room, the claims decide.
        let host = Host::start(0, "Ann".into(), scene.clone(), Store::new(dir.path().join("host"))?)?;
        app.session = Session::Hosting(Box::new(HostSession::new(host)));
        let next = |app: &mut Studio, current: Option<u64>| {
            match current {
                Some(id) => app.select(id, false),
                None => app.draft = None,
            }
            app.next_line_candidate()
        };
        assert_eq!(next(&mut app, Some(2)), Some(4), "The current role first, later lines first");
        app.live.insert("Ann".into(), 4);
        assert_eq!(next(&mut app, Some(2)), Some(1), "Skip a live recording");
        app.live.clear();
        assert_eq!(next(&mut app, Some(4)), Some(1), "then its earlier lines");
        assert_eq!(next(&mut app, None), Some(5), "Without a selection, the earliest own line");
        let mut done = scene.clone();
        done.lines.retain(|line| line.id != 1 && line.id != 4);
        app.adopt(done, Vec::new());
        assert_eq!(next(&mut app, Some(2)), Some(5), "A finished role moves on to another");
        app.adopt(Scene { lines: vec![owned(line(9, "A", 1.0), "Ann"), owned(line(8, "A", 1.0), "Ann")], ..scene.clone() }, Vec::new());
        assert_eq!(next(&mut app, None), Some(8), "Equal times go by id");
        assert_eq!(next(&mut app, Some(8)), Some(9));
        app.adopt(Scene { lines: vec![owned(line(9, "A", 1.0), "Ann")], ..scene.clone() }, Vec::new());
        assert_eq!(next(&mut app, Some(9)), None, "The current line is not next");
        app.prefs.name = "Absent".into();
        app.adopt(scene, Vec::new());
        assert_eq!(next(&mut app, None), None);
        Ok(())
    }

    #[test]
    fn shift_selection_takes_one_track_or_a_rectangle_of_tracks_and_time() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, _ctx) = studio(dir.path())?;
        let mut scene = Scene::new("Range".into());
        scene.roles = vec!["A".into(), "B".into(), "C".into()];
        scene.lines = [(90, "A", 2.0, 3.0), (1, "B", 3.0, 4.0), (50, "A", 5.0, 6.0), (2, "C", 4.0, 5.0), (3, "B", 8.0, 9.0), (4, "B", 1.0, 2.0), (5, "B", 5.5, 7.0)]
            .map(|(id, role, start, end)| Line { id, character: role.into(), start, end, ..Line::default() })
            .to_vec();
        app.adopt(scene.clone(), Vec::new());
        let range = |app: &mut Studio, from: u64, to: u64| {
            app.select(from, false);
            app.select_range(to);
            app.selected.iter().copied().collect::<Vec<_>>()
        };
        assert_eq!(range(&mut app, 90, 50), [50, 90]);
        assert_eq!(range(&mut app, 90, 5), [1, 5, 50, 90]);
        assert_eq!(range(&mut app, 5, 90), [1, 5, 50, 90]);
        scene.roles.reverse();
        app.adopt(scene, Vec::new());
        assert_eq!(range(&mut app, 5, 90), [1, 5, 50, 90], "Track order does not change the rectangle");
        // Without an anchor, the line alone.
        app.draft = None;
        app.select_range(3);
        assert_eq!(app.selected.iter().copied().collect::<Vec<_>>(), [3]);
        Ok(())
    }

    #[test]
    fn scene_review_lists_blocking_problems_before_warnings() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, _ctx) = studio(dir.path())?;
        let lang = app.prefs.locale;
        let mut scene = Scene::new("Review".into());
        scene.roles = vec!["A".into()];
        let mut retake = recorded(line(2, "A", 2.0));
        retake.needs_retake = true;
        let mut dangling = recorded(line(3, "A", 3.0));
        crate::voice::link(&mut dangling.take, "deleted", false);
        let mut unsafe_chain = recorded(line(4, "A", 4.0));
        unsafe_chain.take.effects = Some((0..9).map(|index| crate::model::Effect { id: format!("e{index}"), ..crate::model::Effect::new(crate::model::EffectKind::Radio) }).collect());
        let mut quiet = recorded(line(5, "A", 5.0));
        quiet.take.quality = Some(Quality { version: 1, duration: 1.0, peak: 0.01, rms: 0.001, silence_ratio: 0.5, clipped_samples: 0, warnings: vec!["quiet".into()] });
        scene.lines = vec![quiet, unsafe_chain, dangling, retake, line(1, "A", 1.0)];
        app.adopt(scene, Vec::new());
        let entry = app.pending_entry(1, None, Take { asset: Some("recordings/unsent.wav".into()), ..Take::default() }, None);
        app.pending.push(entry, None)?;
        let issues = app.review_issues(&BTreeSet::from([2]), &["backing"]);
        let found: Vec<(String, Option<u64>, bool)> = issues;
        let expected = vec![
            (lang.tr("review.noVideo").to_owned(), None, true),
            (lang.tf("review.pending", &[("n", &1)]), None, true),
            (lang.tr("review.missingTake").to_owned(), Some(2), true),
            (lang.tr("review.presetMissing").to_owned(), Some(3), true),
            (lang.tr("review.chain").to_owned(), Some(4), true),
            (lang.tf("review.sourceFile", &[("resource", &lang.tr("review.source.backing"))]), None, true),
            (lang.tf("review.unrecorded", &[("n", &1)]), None, false),
            (lang.tr("review.retake").to_owned(), Some(2), false),
            (lang.tr("quality.quiet").to_owned(), Some(5), false),
        ];
        assert_eq!(found, expected);
        // Takes the player may not hear are not reported in a room's Blind Mode.
        let mut blind = app.scene.clone();
        blind.blind_mode = true;
        for line in &mut blind.lines {
            line.take.recorded_by = Some("Bob".into());
        }
        let host = Host::start(0, "Ann".into(), Scene::new("Room".into()), Store::new(dir.path().join("host"))?)?;
        app.session = Session::Hosting(Box::new(HostSession::new(host)));
        app.adopt(blind, Vec::new());
        assert!(app.review_issues(&BTreeSet::new(), &[]).iter().all(|(_, line, _)| line.is_none()));
        Ok(())
    }

    #[test]
    fn group_moves_keep_their_shape_and_new_lines_fit_the_video() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        app.adopt(scene(), Vec::new());
        app.edit_room(Edit::SetEditMode(true));
        let place = |app: &Studio, id: u64| app.scene.lines.iter().find(|line| line.id == id).map(|line| (line.character.clone(), line.start));
        // Alt+Down moves a selection of one track to the next track in one undo step.
        app.select(3, false);
        app.select(1, true);
        press(&mut app, &ctx, &[(egui::Key::ArrowDown, egui::Modifiers::ALT)]);
        assert_eq!((place(&app, 1), place(&app, 3)), (Some(("B".into(), 2.0)), Some(("B".into(), 6.0))));
        press(&mut app, &ctx, &[(egui::Key::ArrowDown, egui::Modifiers::ALT)]);
        assert_eq!(place(&app, 1), Some(("B".into(), 2.0)), "There is no track below the last");
        press(&mut app, &ctx, &[(egui::Key::Z, egui::Modifiers::COMMAND)]);
        assert_eq!((place(&app, 1), place(&app, 3)), (Some(("A".into(), 2.0)), Some(("A".into(), 6.0))));
        // A selection across tracks moves only in time, all together, and stops at the start.
        app.select(3, false);
        app.select(5, true);
        press(&mut app, &ctx, &[(egui::Key::ArrowUp, egui::Modifiers::ALT)]);
        assert_eq!((place(&app, 5), place(&app, 3)), (Some(("B".into(), 1.0)), Some(("A".into(), 6.0))));
        press(&mut app, &ctx, &[(egui::Key::ArrowLeft, egui::Modifiers::SHIFT)]);
        press(&mut app, &ctx, &[(egui::Key::ArrowLeft, egui::Modifiers::SHIFT)]);
        assert_eq!((place(&app, 5), place(&app, 3)), (Some(("B".into(), 0.0)), Some(("A".into(), 5.0))));
        // New lines start at the playhead, last two seconds and end with the video.
        app.info = Some(crate::media::VideoInfo { duration: 8.0, width: 640, height: 360, fps: 25.0, has_audio: false });
        app.selected_role = Some("B".into());
        for (position, expected) in [(1.234, (1.234, 3.234)), (7.99, (7.9, 8.0)), (8.0, (7.9, 8.0))] {
            app.transport.position = position;
            app.add_line();
            let created = app.draft.clone().context("created")?;
            assert_eq!(created.character, "B");
            assert!((created.start - expected.0).abs() < 1e-9 && (created.end - expected.1).abs() < 1e-9, "{position}: {created:?}");
        }
        Ok(())
    }

    #[test]
    fn a_full_drive_is_reported_in_the_studio_language() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, _ctx) = studio(dir.path())?;
        app.prefs.locale = Locale::English;
        let short = workspace::check_space(3 << 30, Some(1 << 30)).expect_err("short");
        app.failure(anyhow::Error::new(short).context("Exporting the mix"));
        assert!(app.error);
        assert_eq!(app.status, "Not enough free space on the drive: about 3.1 GB needed, 1.0 GB available. Free up space or choose another folder.");
        app.prefs.locale = Locale::Ukrainian;
        app.failure(workspace::check_space(10 << 20, Some(20 << 20)).expect_err("short").into());
        assert!(app.status.starts_with("На диску недостатньо вільного місця: потрібно близько 74 MB, доступно 20 MB."), "{}", app.status);
        Ok(())
    }

    #[test]
    fn the_background_plays_as_a_reference_only_after_the_person_agrees() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, _ctx) = studio(dir.path())?;
        app.prefs.locale = Locale::English;
        let mut scene = scene();
        scene.media.video = Some("media/video.mp4".into());
        scene.media.video_has_audio = Some(false);
        scene.media.backing = Some("media/music.mp3".into());
        app.scene = scene;
        let line = app.scene.lines[0].clone();
        assert!(app.has_reference(&line), "The Original button offers the Background");
        app.reference(&line);
        let asked = app.prompt.take().context("A question")?;
        assert_eq!(asked.title, Locale::English.tr("reference.useBacking"));
        assert!(!app.transport.pending, "Nothing plays before the answer");
        // Declining plays nothing and asks again next time.
        app.answer(asked, false, false);
        assert!(!app.transport.pending);
        app.reference(&line);
        let asked = app.prompt.take().context("Asked again")?;
        app.answer(asked, true, false);
        assert!(app.transport.pending, "The Background plays once agreed");
        app.transport.stop();
        // The answer holds for that source.
        app.reference(&line);
        assert!(app.prompt.is_none() && app.transport.pending);
        app.transport.stop();
        // A Voxalike line without its own recording has no Original.
        app.scene.kind = "pack".into();
        app.scene.media.video_has_audio = None;
        assert!(!app.has_reference(&line));
        app.reference(&line);
        assert!(app.prompt.is_none() && !app.transport.pending);
        assert_eq!(app.status, Locale::English.tr("reference.unavailable"));
        Ok(())
    }

    #[test]
    fn alt_arrows_move_a_selection_across_tracks_line_by_line() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        let mut three = scene();
        three.roles.push("C".into());
        app.adopt(three, Vec::new());
        app.edit_room(Edit::SetEditMode(true));
        let place = |app: &Studio, id: u64| app.scene.lines.iter().find(|line| line.id == id).map(|line| (line.character.clone(), line.start));
        // Line 1 on A and line 5 on B each go one track down, keeping their times.
        app.select(1, false);
        app.select(5, true);
        press(&mut app, &ctx, &[(egui::Key::ArrowDown, egui::Modifiers::ALT)]);
        assert_eq!((place(&app, 1), place(&app, 5)), (Some(("B".into(), 2.0)), Some(("C".into(), 1.0))));
        assert_eq!(app.selected, BTreeSet::from([1, 5]), "The selection stays");
        // Line 5 is on the last track now: nothing moves, and the toast says why.
        press(&mut app, &ctx, &[(egui::Key::ArrowDown, egui::Modifiers::ALT)]);
        assert_eq!((place(&app, 1), place(&app, 5)), (Some(("B".into(), 2.0)), Some(("C".into(), 1.0))));
        assert_eq!(toast(&app), app.prefs.locale.tr("timeline.trackBoundary"));
        press(&mut app, &ctx, &[(egui::Key::ArrowUp, egui::Modifiers::ALT)]);
        press(&mut app, &ctx, &[(egui::Key::ArrowUp, egui::Modifiers::ALT)]);
        assert_eq!((place(&app, 1), place(&app, 5)), (Some(("A".into(), 2.0)), Some(("B".into(), 1.0))), "The second move up stops at A");
        // Each move is one undo step for the whole group.
        press(&mut app, &ctx, &[(egui::Key::Z, egui::Modifiers::COMMAND)]);
        assert_eq!((place(&app, 1), place(&app, 5)), (Some(("B".into(), 2.0)), Some(("C".into(), 1.0))));
        press(&mut app, &ctx, &[(egui::Key::Z, egui::Modifiers::COMMAND)]);
        assert_eq!((place(&app, 1), place(&app, 5)), (Some(("A".into(), 2.0)), Some(("B".into(), 1.0))));
        Ok(())
    }
}

#[cfg(test)]
mod tray_tests {
    use super::notify::Target;
    use super::*;
    use crate::room::Host;
    use crate::tray::{Note, Recorder, TrayEvent};
    use eframe::App as _;

    /// A studio past the launcher whose notification area icon only records.
    pub(super) fn studio(dir: &Path, name: &str) -> Result<(Studio, Recorder)> {
        fs::create_dir_all(dir)?;
        fs::write(dir.join("settings.json"), serde_json::json!({ "check_updates": false, "name": name }).to_string())?;
        let mut app = Studio::new_at(Context::default(), "test".into(), None, dir.to_path_buf())?;
        app.launching = false;
        let recorder = Recorder::default();
        app.background.port = Some(Box::new(recorder.clone()));
        Ok((app, recorder))
    }

    /// One pass of a window eframe does not draw: the logic alone, with `input`.
    fn pass(app: &mut Studio, frame: &mut eframe::Frame, input: egui::RawInput) -> Vec<egui::ViewportCommand> {
        let ctx = app.ctx.clone();
        let output = ctx.run_logic(&input, |ctx| app.logic(ctx, frame));
        output.viewport_commands.into_values().flatten().collect()
    }

    pub(super) fn tick(app: &mut Studio, frame: &mut eframe::Frame) -> Vec<egui::ViewportCommand> {
        pass(app, frame, egui::RawInput::default())
    }

    /// A pass in which the window's close button was pressed.
    pub(super) fn close(app: &mut Studio, frame: &mut eframe::Frame) -> Vec<egui::ViewportCommand> {
        let mut input = egui::RawInput::default();
        if let Some(root) = input.viewports.get_mut(&egui::ViewportId::ROOT) {
            root.events.push(egui::ViewportEvent::Close);
        }
        pass(app, frame, input)
    }

    fn notes(recorder: &Recorder) -> Vec<Note> {
        recorder.log.lock().unwrap().notes.clone()
    }

    fn click(recorder: &Recorder, event: TrayEvent) {
        recorder.log.lock().unwrap().pending.push(event);
    }

    fn scene() -> Scene {
        let mut scene = Scene::new("Studio".into());
        scene.roles.push("Narrator".into());
        for id in [1, 2] {
            scene.lines.push(Line { id, character: "Narrator".into(), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
        }
        scene
    }

    #[test]
    fn hiding_stops_what_only_serves_the_screen_and_restoring_brings_it_back() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, recorder) = studio(dir.path(), "Ann")?;
        let mut frame = eframe::Frame::_new_kittest();
        app.adopt(scene(), Vec::new());
        // A playback start being prepared counts as playing.
        app.transport.pending = true;
        app.hide_to_tray();
        let commands = tick(&mut app, &mut frame);
        assert!(commands.contains(&egui::ViewportCommand::Visible(false)), "{commands:?}");
        assert!(app.background.hidden && app.background.video_suspended);
        assert!(app.texture.is_none() && !app.transport.playing(), "No video, no playback");
        assert_eq!(app.seen(&app.ctx.clone()), super::notify::Seen::Hidden);
        // The first time explains where Dubline went, once.
        assert_eq!(notes(&recorder).len(), 1);
        assert!(app.prefs.tray.explained);
        app.restore_window();
        app.hide_to_tray();
        assert_eq!(notes(&recorder).len(), 1);
        // A screening does not play while hidden, unless the person wants to keep listening.
        app.watch = Some(crate::room::Watch { serial: 1, playing: true, position: 0.0, rate: 1.0, at: model::timestamp_ms(), by: "Bob".into() });
        tick(&mut app, &mut frame);
        assert!(!app.transport.playing(), "The screening waits for the window");
        app.prefs.tray.watch_audio = true;
        tick(&mut app, &mut frame);
        assert!(app.transport.playing(), "The screening plays on");
        app.stop();
        app.watch = None;
        // A click on the icon brings everything back.
        click(&recorder, TrayEvent::Activate);
        let commands = tick(&mut app, &mut frame);
        assert!(commands.contains(&egui::ViewportCommand::Visible(true)) && commands.contains(&egui::ViewportCommand::Focus), "{commands:?}");
        assert!(!app.background.hidden && !app.background.video_suspended);
        Ok(())
    }

    #[test]
    fn the_close_button_hides_in_a_room_or_always_and_quit_still_closes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, recorder) = studio(dir.path(), "Ann")?;
        let mut frame = eframe::Frame::_new_kittest();
        // Alone, the default closes.
        let commands = close(&mut app, &mut frame);
        assert!(!commands.contains(&egui::ViewportCommand::CancelClose) && !app.background.hidden);
        app.prefs.tray.close = super::notify::CloseAction::Always;
        let commands = close(&mut app, &mut frame);
        assert!(commands.contains(&egui::ViewportCommand::CancelClose) && app.background.hidden, "{commands:?}");
        // Quit from the icon closes, also from the notification area.
        click(&recorder, TrayEvent::Menu(30));
        let commands = tick(&mut app, &mut frame);
        assert!(commands.contains(&egui::ViewportCommand::Close), "{commands:?}");
        let commands = close(&mut app, &mut frame);
        assert!(!commands.contains(&egui::ViewportCommand::CancelClose), "{commands:?}");
        // Without a notification area the button always closes.
        app.background.port = None;
        app.prefs.tray.close = super::notify::CloseAction::Always;
        assert!(!app.close_hides());
        Ok(())
    }

    #[test]
    fn quitting_with_unsent_work_asks_in_the_window() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, recorder) = studio(dir.path(), "Ann")?;
        let mut frame = eframe::Frame::_new_kittest();
        app.hide_to_tray();
        app.begin("task.exportingVideo");
        click(&recorder, TrayEvent::Menu(30));
        tick(&mut app, &mut frame);
        let commands = close(&mut app, &mut frame);
        assert!(commands.contains(&egui::ViewportCommand::CancelClose), "{commands:?}");
        assert!(commands.contains(&egui::ViewportCommand::Visible(true)), "The question shows: {commands:?}");
        assert!(app.prompt.is_some() && !app.background.hidden);
        Ok(())
    }

    #[test]
    fn notifications_lead_to_what_they_are_about() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, recorder) = studio(dir.path(), "Ann")?;
        let mut frame = eframe::Frame::_new_kittest();
        app.adopt(scene(), Vec::new());
        for (target, check) in [
            (Target::Line(2), (|app: &Studio| app.selected.contains(&2) && app.draft.as_ref().is_some_and(|line| line.id == 2)) as fn(&Studio) -> bool),
            (Target::Unsent, |app: &Studio| app.unsent_open),
            (Target::Chat(7), |app: &Studio| app.background.chat_focus.is_some_and(|(stamp, _)| stamp == 7)),
            (Target::Room, |_: &Studio| true),
        ] {
            app.hide_to_tray();
            app.background.target = Some(target.clone());
            click(&recorder, TrayEvent::NoteClicked);
            tick(&mut app, &mut frame);
            assert!(!app.background.hidden, "{target:?} shows the window");
            assert!(check(&app), "{target:?}");
        }
        // A line that is gone leaves the selection alone.
        app.selected.clear();
        app.open_target(Target::Line(99));
        assert!(app.selected.is_empty());
        Ok(())
    }

    #[test]
    fn task_endings_notify_with_their_file_and_the_icon_counts_unseen_news() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, recorder) = studio(dir.path(), "Ann")?;
        let mut frame = eframe::Frame::_new_kittest();
        app.prefs.tray.explained = true;
        app.hide_to_tray();
        let output = dir.path().join("Video.mp4");
        fs::write(&output, b"video")?;
        let cancel = app.begin("task.exportingVideo");
        app.task_output(&output);
        tick(&mut app, &mut frame);
        app.events.send(Event::Operation(cancel, Ok("Saved".into()), false))?;
        tick(&mut app, &mut frame);
        let shown = notes(&recorder);
        assert_eq!(shown.len(), 1, "{shown:?}");
        let task = app.prefs.locale.tr("task.exportingVideo").trim_end_matches('…');
        assert!(shown[0].title.contains(task), "{}", shown[0].title);
        assert_eq!(app.background.target, Some(Target::Reveal(output)));
        let state = recorder.log.lock().unwrap().state.clone().context("icon shown")?;
        assert!(state.attention && state.tooltip.contains("1"), "{state:?}");
        // Looking at the studio clears the badge.
        app.restore_window();
        tick(&mut app, &mut frame);
        let state = recorder.log.lock().unwrap().state.clone().context("icon shown")?;
        assert!(!state.attention, "{state:?}");
        Ok(())
    }

    #[test]
    fn a_hidden_guest_hears_a_mention_once_and_keeps_working_with_the_room() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
        let invite = host.invite("127.0.0.1");
        let guest = Guest::join(&invite, &host.code, "Bob")?;
        guest.edit(Edit::ClaimRole { role: "Narrator".into(), release: false })?;
        let (mut app, recorder) = studio(&dir.path().join("guest"), "Bob")?;
        let mut frame = eframe::Frame::_new_kittest();
        app.session = Session::Joined(Box::new(GuestSession::new(guest)));
        app.invite_input = invite;
        app.prefs.tray.explained = true;
        app.hide_to_tray();
        let wait = |app: &mut Studio, frame: &mut eframe::Frame, done: &dyn Fn(&Studio) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(15);
            while !done(app) {
                assert!(Instant::now() < deadline, "timed out");
                std::thread::sleep(Duration::from_millis(10));
                tick(app, frame);
            }
        };
        wait(&mut app, &mut frame, &|app| app.participants.contains(&"Bob".to_owned()));
        // Work started before and while hidden goes on: a chat line and a take.
        app.edit_room(Edit::Chat("On my way".into()));
        let asset = {
            let (name, mut temp) = app.store.allocate("wav", true)?;
            let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
            let mut writer = hound::WavWriter::new(temp.as_file_mut(), spec)?;
            for index in 0..4_800 {
                writer.write_sample(((index % 100) as i16 - 50) * 100)?;
            }
            writer.finalize()?;
            app.store.commit(&name, temp)?;
            name
        };
        let take = Take { asset: Some(asset), upload_id: Some(Uuid::new_v4().to_string()), ..Take::default() };
        let entry = app.pending_entry(1, None, take, None);
        app.pending.push(entry, None)?;
        app.last_upload = Instant::now() - Duration::from_secs(10);
        host.apply(Edit::Chat("@bob, your line is next".into()))?;
        host.apply(Edit::Chat("Anyone else ready?".into()))?;
        wait(&mut app, &mut frame, &|app| {
            app.messages.iter().any(|message| message.text == "Anyone else ready?")
                && app.session.queued_edits() == 0
                && app.pending.next(app.room_sessions.1.as_deref(), &app.invite_input).is_none()
                && app.upload_in_flight.is_none()
        });
        for _ in 0..20 {
            tick(&mut app, &mut frame);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.background.hidden, "Still hidden");
        let shown = notes(&recorder);
        assert_eq!(shown.len(), 1, "Only the mention notifies: {shown:?}");
        assert!(shown[0].title.contains("Alice") && shown[0].body.contains("your line"), "{shown:?}");
        let snapshot = host.snapshot();
        assert!(snapshot.chat.iter().any(|message| message.author == "Bob" && message.text == "On my way"));
        assert!(snapshot.scene.lines[0].take.asset.is_some(), "The take reached the host");
        // The tooltip says where Dubline is; the badge marks the mention.
        let state = recorder.log.lock().unwrap().state.clone().context("icon shown")?;
        assert!(state.attention && state.tooltip.contains("Alice"), "{state:?}");
        // Its click opens the chat at the message.
        let stamp = app.messages.iter().find(|message| message.text.starts_with("@bob")).map(|message| message.stamp);
        click(&recorder, TrayEvent::NoteClicked);
        tick(&mut app, &mut frame);
        assert!(!app.background.hidden && app.prefs.layout.chat);
        assert_eq!(app.background.chat_focus.map(|(stamp, _)| stamp), stamp);
        Ok(())
    }
}
