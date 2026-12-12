use anyhow::{Context as _, Result, ensure};
use crossbeam_channel::{Receiver, Sender, unbounded};
use dubline::{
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
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use uuid::Uuid;

mod layout;
mod timeline;
use layout::{Locale, StudioLayout};
use timeline::Drag;

const MINT: Color32 = Color32::from_rgb(113, 236, 199);
const LAVENDER: Color32 = Color32::from_rgb(170, 164, 252);
const BG: Color32 = Color32::from_rgb(17, 19, 21);
const PANEL: Color32 = Color32::from_rgb(25, 28, 31);
const PANEL_RAISED: Color32 = Color32::from_rgb(32, 36, 40);
const CONTROL: Color32 = Color32::from_rgb(41, 46, 51);
const BORDER: Color32 = Color32::from_rgb(51, 57, 64);
const SECONDARY: Color32 = Color32::from_rgb(162, 169, 176);
const MUTED: Color32 = Color32::from_rgb(111, 120, 129);
const ACCENT: Color32 = Color32::from_rgb(232, 121, 36);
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
    active_scene: Option<String>,
    locale: Locale,
    layout: StudioLayout,
    captions: bool,
    monitor_volume: f32,
    relay_address: String,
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
            zoom: 45.0,
            workspace: None,
            active_scene: None,
            locale: Locale::Russian,
            layout: StudioLayout::default(),
            captions: true,
            monitor_volume: 1.0,
            relay_address: String::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Window {
    None,
    Room,
    Audio,
    Settings,
    Effects,
    Characters,
    Trash,
    Scenes,
}

struct EffectDraft {
    target: FxTarget,
    effects: Vec<Effect>,
    preset: Option<String>,
    author_name: String,
}

#[derive(Clone)]
enum FxTarget {
    Role(String),
    Line(u64),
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
    Joined(Result<(Guest, Snapshot)>),
    GuestSnapshot(u64, Result<Option<Snapshot>>),
    WorkspaceCopied(Result<PathBuf>),
    Operation(Result<String>),
    Progress(f32),
}

type Job = Box<dyn FnOnce() -> Event + Send>;

pub struct Studio {
    ctx: Context,
    gpu: String,
    gpu_smoke: Option<PathBuf>,
    frame_count: u8,
    settings_path: PathBuf,
    store: Store,
    library: Library,
    prefs: Preferences,
    scene: Scene,
    library_entries: Vec<SceneEntry>,
    scene_title: String,
    workspace_moving: bool,
    host: Option<Host>,
    published: Option<Published>,
    host_revision: u64,
    guest: Option<Guest>,
    guest_pending: bool,
    guest_revision: u64,
    guest_generation: u64,
    last_poll: Instant,
    participants: Vec<String>,
    moderators: BTreeSet<String>,
    messages: Vec<dubline::room::Message>,
    message: String,
    invite_address: String,
    invite_input: String,
    invite_code: String,
    port: u16,
    info: Option<VideoInfo>,
    preview: Preview,
    texture: Option<TextureHandle>,
    logo: Option<TextureHandle>,
    preview_failed: bool,
    position: f64,
    range: Option<(f64, f64)>,
    playback: Option<Playback>,
    prepared: Option<Mixer>,
    play_serial: u64,
    playback_pending: bool,
    recording: Option<Recording>,
    pending_take: Option<(u64, Option<String>, Take)>,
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
    effect_draft: Option<EffectDraft>,
    effect_add: EffectKind,
    monitor: Option<Mix>,
    mix_draft: Option<(bool, Mix)>,
    input_devices: Vec<String>,
    output_devices: Vec<String>,
    fullscreen: bool,
    timeline_drag: Option<f64>,
    timeline_seek: bool,
    status: String,
    error: bool,
    task: Option<RenderTask>,
    events: Sender<Event>,
    queue: Receiver<Event>,
}

impl Studio {
    pub fn new(
        ctx: Context,
        gpu: String,
        open: Option<PathBuf>,
        gpu_smoke: Option<PathBuf>,
    ) -> Result<Self> {
        let data = match std::env::var_os("DUBLINE_DATA_DIR") {
            Some(path) => PathBuf::from(path),
            None => std::env::var_os("LOCALAPPDATA")
                .or_else(|| std::env::var_os("XDG_DATA_HOME"))
                .map(PathBuf::from)
                .unwrap_or(std::env::current_dir()?)
                .join("Dubline 2"),
        };
        fs::create_dir_all(&data)?;
        let settings_path = data.join("settings.json");
        let mut prefs: Preferences = fs::read(&settings_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let store = Store::new(
            prefs
                .workspace
                .clone()
                .unwrap_or_else(|| data.join("workspace")),
        )?;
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
        layout::apply_style(&ctx);
        let logo = eframe::icon_data::from_png_bytes(include_bytes!("../assets/dubline.png"))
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
            gpu_smoke,
            frame_count: 0,
            settings_path,
            store,
            library,
            prefs,
            scene,
            library_entries: Vec::new(),
            scene_title: String::new(),
            workspace_moving: false,
            host: None,
            published: None,
            host_revision: 0,
            guest: None,
            guest_revision: 0,
            guest_generation: 0,
            guest_pending: false,
            last_poll: Instant::now(),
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
            logo,
            preview_failed: false,
            position: 0.0,
            range: None,
            playback: None,
            prepared: None,
            play_serial: 0,
            playback_pending: false,
            recording: None,
            pending_take: None,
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
            effect_draft: None,
            effect_add: EffectKind::Pitch,
            monitor: None,
            mix_draft: None,
            input_devices: Vec::new(),
            output_devices: Vec::new(),
            fullscreen: false,
            timeline_drag: None,
            timeline_seek: false,
            status: "Ready".into(),
            error: false,
            task: None,
            events,
            queue,
        };
        if let Some(path) = open {
            app.open_path(path);
        } else {
            app.reload_video();
        }
        Ok(app)
    }

    fn guest(&self) -> bool {
        self.guest.is_some()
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
        self.error = false;
        self.status = self.prefs.locale.t(&message.into()).to_owned();
    }
    fn failure(&mut self, error: anyhow::Error) {
        self.error = true;
        self.status = format!("{error:#}");
    }

    fn job(&self, run: impl FnOnce() -> Event + Send + 'static) {
        let tx = self.events.clone();
        let ctx = self.ctx.clone();
        let run: Job = Box::new(run);
        std::thread::spawn(move || {
            let _ = tx.send(run());
            ctx.request_repaint();
        });
    }

    fn save_prefs(&self) -> Result<()> {
        archive::atomic_write(&self.settings_path, |file| {
            Ok(serde_json::to_writer(file, &self.prefs)?)
        })
    }

    fn persist(&self) -> Result<()> {
        if self.guest() {
            return Ok(());
        }
        let id = self
            .prefs
            .active_scene
            .as_deref()
            .context("No active scene")?;
        self.library.save(id, &self.scene, &self.trash)?;
        self.save_prefs()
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
        }
        self.prefs.active_scene = Some(id);
        self.scene = scene;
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
        self.preview.load(path);
    }

    fn set_scene(&mut self, scene: Scene, remember: bool) -> Result<()> {
        scene.validate()?;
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
        self.selected
            .retain(|id| self.scene.lines.iter().any(|line| line.id == *id));
        if video_changed {
            self.reload_video();
        }
        self.persist()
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
        self.scene = snapshot.scene;
        self.participants = snapshot.participants;
        self.moderators = snapshot.moderators;
        self.messages = snapshot.chat;
        if untouched {
            self.draft = current_line
                .and_then(|id| self.scene.lines.iter().find(|line| line.id == id).cloned());
            self.draft_base = self.draft.clone();
        }
        if video_changed {
            self.reload_video();
        }
        if changed && let Err(error) = self.persist() {
            self.failure(error);
        }
    }

    fn edit_room(&mut self, edit: Edit) {
        if let Some(guest) = self.guest.clone() {
            self.job(move || Event::Operation(guest.edit(edit).map(|()| "Room updated".into())));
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
            Edit::SetModerator { .. } | Edit::DisconnectParticipant(_) => {}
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
        if self.guest() || self.recording.is_some() || self.task.is_some() {
            return;
        }
        let store = self.store.clone();
        let ext = archive::extension(&path).unwrap_or_default();
        self.begin("Importing scene");
        self.job(move || {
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
                        scene.media.video = Some(store.add(&path, false)?);
                        scene.media.video_has_audio = Some(info.has_audio);
                        scene.roles.push("Character".into());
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
        let result = (|| {
            let format = Format::from_extension(
                &archive::extension(&path).context("Missing subtitle extension")?,
            )?;
            ensure!(
                fs::metadata(&path)?.len() <= 8 * 1024 * 1024,
                "Subtitle file is too large"
            );
            subtitles::parse(&fs::read_to_string(path)?, format)
        })();
        match result {
            Ok(lines) => {
                let duration = self.info.map(|info| info.duration);
                self.edit_scene(|scene| {
                    let mut next_id = scene.next_id();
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

    fn export_media(&mut self, video: bool, stems: bool, selected: bool, original: bool) {
        let (ext, label) = if video {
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
        let (scene, store) = (self.scene.clone(), self.store.clone());
        let cancel = self.begin(&format!("Exporting {label}"));
        let (tx, ctx) = (self.events.clone(), self.ctx.clone());
        self.job(move || {
            let progress = |progress: f32| {
                ensure!(!cancel.load(Ordering::Relaxed), "Export canceled");
                let _ = tx.send(Event::Progress(progress));
                ctx.request_repaint();
                Ok(())
            };
            Event::Operation((|| {
                if stems {
                    export_stems(&path, &scene, &store, duration, progress)?;
                } else {
                    let mut mixer = Mixer::prepare(&scene, &store, None, None)?;
                    if video {
                        let asset = if original {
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
                        let factor = f64::min(
                            1.0,
                            f64::min(
                                3840.0 / f64::from(info.width),
                                2160.0 / f64::from(info.height),
                            ),
                        );
                        let width = ((f64::from(info.width) * factor) as u32).max(2) & !1;
                        let height = ((f64::from(info.height) * factor) as u32).max(2) & !1;
                        media::export(
                            &path,
                            &source,
                            &mut mixer,
                            VideoOptions {
                                from,
                                to,
                                width,
                                height,
                                fps: (info.fps.round() as u32).clamp(1, 60),
                                bitrate: (width * height * 3).clamp(1_000_000, 24_000_000),
                                acceleration: Acceleration::Auto,
                                copy_video: !selected
                                    && (original || width == info.width && height == info.height),
                            },
                            progress,
                        )?;
                    } else {
                        archive::atomic_write(&path, |file| {
                            mixer.output_wav(file, from, to, progress)
                        })?;
                    }
                }
                Ok(format!("Saved {}", path.display()))
            })())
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
        self.job(move || Event::Output(serial, setup(), from, until, update));
    }

    fn play(&mut self) {
        let (scene, store, monitor) =
            (self.scene.clone(), self.store.clone(), self.monitor.clone());
        let (from, until) = self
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
            ));
        if let Some(mixer) = self.prepared.clone() {
            self.stop();
            match Output::start(mixer, from, until, &self.prefs.output) {
                Ok(output) => {
                    output.set_volume(self.prefs.monitor_volume);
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
            self.queue_play(from, until, true, move || {
                Mixer::prepare(&scene, &store, monitor.as_ref(), None)
            });
        }
    }

    fn reference(&mut self, line: &Line) {
        let store = self.store.clone();
        if let Some(asset) = &line.reference {
            let asset = asset.clone();
            self.queue_play(
                0.0,
                (line.end - line.start + 0.5).max(0.5),
                false,
                move || Mixer::reference(&store.path(&asset)?, 0.0),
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
            Mixer::reference(&store.path(&asset)?, offset)
        });
    }

    fn audition(&mut self, line: Line, take: Take) {
        let (scene, store) = (self.scene.clone(), self.store.clone());
        let length = take.duration.unwrap_or(line.end - line.start).max(0.1) + 1.0;
        self.queue_play(0.0, length, false, move || {
            Mixer::take(&scene, &store, &line, &take)
        });
    }

    fn toggle_play(&mut self) {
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

    fn seek(&mut self, time: f64) {
        if self.recording.is_some() {
            return;
        }
        self.stop();
        self.position = time.clamp(0.0, self.duration());
        self.preview.request(self.position);
    }

    fn next_line(&mut self) {
        let name = &self.prefs.name;
        let local = self.local();
        let mut lines: Vec<_> = self
            .scene
            .lines
            .iter()
            .filter(|line| line.take.asset.is_none() || line.needs_retake)
            .filter(|line| {
                local
                    || line
                        .claimed_by
                        .as_ref()
                        .or_else(|| self.scene.role_claims.get(&line.character))
                        == Some(name)
            })
            .collect();
        lines.sort_by(|a, b| a.start.total_cmp(&b.start));
        if let Some(line) = lines
            .iter()
            .find(|line| line.start > self.position + 0.01)
            .or_else(|| lines.first())
        {
            let (id, start) = (line.id, line.start);
            self.select(id, false);
            self.seek(start);
            self.timeline_seek = true;
        }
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
                let start = (line.start - self.prefs.preroll).max(0.0);
                let clock = Instant::now();
                self.position = start;
                if self.prefs.adr_volume > 0.0 && line.start - start >= 0.25 {
                    let (store, output) = (self.store.clone(), self.prefs.output.clone());
                    let cue_len = line.start - start;
                    let volume = self.prefs.adr_volume;
                    // Native callback playback is opened on its own thread because cpal streams
                    // are thread-local. Capture uses the independent input clock.
                    std::thread::spawn(move || {
                        let _ = play_cues(&store, &output, cue_len, volume);
                    });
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
        match recording.input.finish(
            recording.key,
            &self.store,
            &self.prefs.name,
            recording.start,
            recording.clock,
        ) {
            Ok((take, partial)) => {
                if let Some(guest) = self.guest.clone() {
                    let store = self.store.clone();
                    let (line, previous) = (recording.line, recording.previous);
                    self.pending_take = Some((line, previous.clone(), take.clone()));
                    self.job(move || {
                        Event::Operation(
                            guest
                                .upload(&store, line, previous, take)
                                .map(|()| "Take uploaded".into()),
                        )
                    });
                } else {
                    let expected = recording.previous;
                    self.edit_scene(|scene| {
                        let line = scene
                            .lines
                            .iter_mut()
                            .find(|line| line.id == recording.line)
                            .context("Line was deleted")?;
                        ensure!(
                            line.take.id == expected,
                            "The active take changed during recording"
                        );
                        let mut take = take;
                        preserve_take_mix(&line.take, &mut take);
                        line.install_take(take)
                    });
                    if !self.error {
                        self.status(if partial {
                            "Saved captured audio with a device interruption"
                        } else {
                            "Take saved"
                        });
                    }
                }
                self.draft = self
                    .scene
                    .lines
                    .iter()
                    .find(|line| line.id == recording.line)
                    .cloned();
            }
            Err(error) => self.failure(error),
        }
    }

    fn poll(&mut self) {
        if let Some(snapshot) = self
            .host
            .as_ref()
            .and_then(|host| host.since(self.host_revision))
        {
            self.take_snapshot(snapshot);
        }
        if let Some(guest) = self.guest.clone()
            && !self.guest_pending
            && self.last_poll.elapsed() > Duration::from_millis(450)
        {
            self.guest_pending = true;
            self.last_poll = Instant::now();
            let (generation, revision, store) = (
                self.guest_generation,
                self.guest_revision,
                self.store.clone(),
            );
            self.job(move || {
                Event::GuestSnapshot(
                    generation,
                    (|| {
                        let snapshot = guest.poll(revision)?;
                        if let Some(snapshot) = &snapshot {
                            guest.sync(&store, &snapshot.scene)?;
                        }
                        Ok(snapshot)
                    })(),
                )
            });
        }
    }

    fn process_events(&mut self) {
        while let Ok(event) = self.queue.try_recv() {
            match event {
                Event::NewScene(result) => {
                    self.task = None;
                    match result.and_then(|scene| {
                        self.switch_document(Uuid::new_v4().to_string(), scene, Vec::new())
                    }) {
                        Ok(()) => {
                            self.selected.clear();
                            self.selected_role = None;
                            self.draft = None;
                            self.draft_base = None;
                            self.status("Scene loaded");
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
                        Output::start(mixer, from, until, &self.prefs.output)
                    });
                    match output {
                        Ok(output) => {
                            output.set_volume(self.prefs.monitor_volume);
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
                        self.guest = Some(guest);
                        self.guest_generation += 1;
                        self.take_snapshot(snapshot);
                        self.status("Connected to room");
                    }
                    Err(error) => {
                        self.task = None;
                        self.failure(error);
                    }
                },
                Event::GuestSnapshot(generation, result) if generation == self.guest_generation => {
                    self.guest_pending = false;
                    match result {
                        Ok(Some(snapshot)) => self.take_snapshot(snapshot),
                        Ok(None) => {}
                        Err(error) => self.failure(error),
                    }
                }
                Event::WorkspaceCopied(result) => {
                    self.workspace_moving = false;
                    self.task = None;
                    match result.and_then(|path| {
                        let store = Store::new(path.clone())?;
                        let library = Library::open(&store)?;
                        let previous = self.prefs.workspace.replace(path);
                        if let Err(error) = self.save_prefs() {
                            self.prefs.workspace = previous;
                            return Err(error);
                        }
                        self.store = store;
                        self.library = library;
                        self.invalidate_mix();
                        self.reload_video();
                        Ok(())
                    }) {
                        Ok(()) => self.status(self.prefs.locale.t("Workspace moved")),
                        Err(error) => self.failure(error),
                    }
                }
                Event::Operation(result) => {
                    self.task = None;
                    match result {
                        Ok(message) => {
                            if message == "Take uploaded" {
                                self.pending_take = None;
                            }
                            self.status(message);
                        }
                        Err(error) => self.failure(error),
                    }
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

fn local_address() -> String {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .ok()
        .and_then(|socket| {
            socket.connect("192.0.2.1:9").ok()?;
            socket.local_addr().ok().map(|local| local.ip().to_string())
        })
        .unwrap_or_else(|| "127.0.0.1".into())
}

fn preserve_take_mix(previous: &Take, take: &mut Take) {
    take.volume = previous.volume;
    take.pan = previous.pan;
    take.pitch = previous.pitch;
    take.pitch_mode = previous.pitch_mode;
    take.effect = previous.effect.clone();
    take.effect_amount = previous.effect_amount;
    take.effects = previous.effects.clone();
    take.inherit_role_effects = previous.inherit_role_effects;
    take.excluded_role_effect_ids = previous.excluded_role_effect_ids.clone();
    take.voice_preset_id = previous.voice_preset_id.clone();
    take.use_preset_pitch = previous.use_preset_pitch;
    take.preset_modified = previous.preset_modified;
}

fn play_cues(store: &Store, output: &str, length: f64, gain: f32) -> Result<()> {
    let (key, mut temp) = store.allocate("wav", false)?;
    let mut writer = hound::WavWriter::new(
        temp.as_file_mut(),
        hound::WavSpec {
            channels: 1,
            sample_rate: audio::RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    for i in 0..(length * f64::from(audio::RATE)) as u64 {
        let t = i as f64 / f64::from(audio::RATE);
        let pulse = [0.82, 0.52, 0.22]
            .iter()
            .map(|before| t - (length - before))
            .find(|phase| (0.0..0.065).contains(phase));
        let value = pulse
            .map(|p| {
                (p as f32 * 880.0 * std::f32::consts::TAU).sin() * gain * (1.0 - p as f32 / 0.065)
            })
            .unwrap_or(0.0);
        writer.write_sample(audio::pcm16(value))?;
    }
    writer.finalize()?;
    let path = store.path(&key)?;
    store.commit(&key, temp)?;
    let result =
        Mixer::reference(&path, 0.0).and_then(|mixer| Output::start(mixer, 0.0, length, output));
    let _ = fs::remove_file(path);
    let playback = result?;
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
            let mut mixer = Mixer::prepare(scene, store, None, Some(role))?;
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
    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.process_events();
        let dropped = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .first()
                .map(|file| file.path().to_owned())
        });
        if let Some(path) = dropped {
            self.open_path(path);
        }
        if self.host.is_some() || self.guest() {
            self.poll();
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        if let Some(result) = self.preview.frame() {
            match result {
                Ok(frame) => {
                    let image = egui::ColorImage::from_rgba_unmultiplied(
                        [frame.width, frame.height],
                        &frame.rgba,
                    );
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
        if self.gpu_smoke.is_some() {
            self.frame_count = self.frame_count.saturating_add(1);
            if self.frame_count == 3
                && let Some(path) = self.gpu_smoke.take()
            {
                let _ = fs::write(path, &self.gpu);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint();
        }
        if !self.workspace_moving && !ctx.egui_wants_keyboard_input() && self.window == Window::None
        {
            self.hotkeys(&ctx);
        }
        if self.fullscreen {
            egui::CentralPanel::default().show(ui, |ui| self.video(ui));
            return;
        }
        if self.workspace_moving {
            ui.add_enabled_ui(false, |ui| self.workspace(ui));
        } else {
            self.workspace(ui);
            self.dialogs(&ctx);
        }
    }
}

impl Studio {
    fn header(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        ui.horizontal_centered(|ui| {
            if let Some(logo) = &self.logo {
                ui.image((logo.id(), Vec2::splat(24.0)));
            }
            ui.label(RichText::new("Dubline").size(19.0).strong());
            ui.label(
                RichText::new("STUDIO")
                    .size(10.0)
                    .strong()
                    .color(ACCENT_TEXT),
            );
            ui.add_space(5.0);
            let invite = if self.local() {
                lang.t("Room")
            } else {
                lang.t("Invitation")
            };
            if ui.button(invite).clicked() {
                self.window = Window::Room;
            }
            let mode = if self.guest() {
                "Guest"
            } else if self.host.is_some() {
                "Host"
            } else {
                "Single player"
            };
            ui.label(RichText::new(lang.t(mode)).color(if self.local() {
                SECONDARY
            } else {
                ACCENT_TEXT
            }));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(egui::Button::selectable(
                        self.prefs.layout.chat,
                        lang.t("Chat"),
                    ))
                    .clicked()
                {
                    self.prefs.layout.chat = !self.prefs.layout.chat;
                    let _ = self.save_prefs();
                }
                if ui.button(lang.t("Settings")).clicked() {
                    self.refresh_devices();
                    self.window = Window::Settings;
                }
                ui.menu_button(lang.t("Files"), |ui| self.file_menu(ui));
                let title = egui::Button::new(RichText::new(&self.scene.title).strong()).truncate();
                if ui
                    .add_sized([ui.available_width().min(210.0), 25.0], title)
                    .on_hover_text(lang.t("Scene library"))
                    .clicked()
                {
                    match self.library.list() {
                        Ok(entries) => self.library_entries = entries,
                        Err(error) => self.failure(error),
                    }
                    self.scene_title = self.scene.title.clone();
                    self.window = Window::Scenes;
                }
            });
        });
    }

    fn file_menu(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let busy = self.task.is_some() || self.recording.is_some();
        let source = self.scene.media.video.is_some();
        let has_captions = !self.scene.lines.is_empty();
        if ui
            .add_enabled(
                !busy && !self.guest(),
                egui::Button::new(lang.t("Open video, project or Voxalike pack…")),
            )
            .clicked()
        {
            ui.close();
            self.open_scene_dialog();
        }
        if ui
            .add_enabled(
                !busy && !self.guest(),
                egui::Button::new(lang.t("Import subtitles…")),
            )
            .clicked()
        {
            ui.close();
            self.subtitles();
        }
        if ui
            .add_enabled(
                !busy && !self.guest() && source,
                egui::Button::new(lang.t("Save project…")),
            )
            .clicked()
        {
            ui.close();
            self.save_project();
        }
        ui.separator();
        if ui
            .add_enabled(!busy && source, egui::Button::new(lang.t("Export MP4…")))
            .clicked()
        {
            ui.close();
            self.export_media(true, false, false, false);
        }
        if ui
            .add_enabled(
                !busy && source && self.range.is_some(),
                egui::Button::new(lang.t("Export selected range…")),
            )
            .clicked()
        {
            ui.close();
            self.export_media(true, false, true, false);
        }
        if ui
            .add_enabled(
                !busy && !self.guest() && self.scene.media.original_video.is_some(),
                egui::Button::new(lang.t("Export from original video…")),
            )
            .clicked()
        {
            ui.close();
            self.export_media(true, false, false, true);
        }
        if ui
            .add_enabled(
                !busy && source,
                egui::Button::new(lang.t("Export audio mix…")),
            )
            .clicked()
        {
            ui.close();
            self.export_media(false, false, false, false);
        }
        if ui
            .add_enabled(
                !busy
                    && self
                        .scene
                        .lines
                        .iter()
                        .any(|line| line.take.asset.is_some()),
                egui::Button::new(lang.t("Export character stems…")),
            )
            .clicked()
        {
            ui.close();
            self.export_media(false, true, false, false);
        }
        ui.add_enabled_ui(!busy && has_captions, |ui| {
            ui.menu_button(lang.t("Export subtitles"), |ui| {
                for (format, text) in [
                    (Format::Srt, "SubRip (.srt)"),
                    (Format::Ass, "ASS (.ass)"),
                    (Format::Vtt, "WebVTT (.vtt)"),
                ] {
                    if ui.button(text).clicked() {
                        ui.close();
                        self.export_subtitles(format);
                    }
                }
            });
        });
        if ui
            .add_enabled(
                !busy && source,
                egui::Button::new(lang.t("Export Voxalike pack…")),
            )
            .clicked()
        {
            ui.close();
            self.export_pack();
        }
    }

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

    fn status_bar(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        ui.horizontal_centered(|ui| {
            let color = if self.error || self.recording.is_some() {
                RECORD
            } else {
                SECONDARY
            };
            ui.add(egui::Label::new(RichText::new(&self.status).color(color)).truncate());
            if let Some(task) = &self.task {
                ui.add(
                    egui::ProgressBar::new(task.progress)
                        .desired_width(185.0)
                        .text(lang.t(&task.description)),
                );
                if task.description.starts_with("Exporting")
                    && ui.button(lang.t("Cancel")).clicked()
                {
                    task.cancel.store(true, Ordering::Relaxed);
                }
            }
            if self.pending_take.is_some() && ui.button(lang.t("Retry take upload")).clicked() {
                if let (Some(guest), Some((id, previous, take))) =
                    (self.guest.clone(), self.pending_take.clone())
                {
                    let store = self.store.clone();
                    self.job(move || {
                        Event::Operation(
                            guest
                                .upload(&store, id, previous, take)
                                .map(|()| "Take uploaded".into()),
                        )
                    });
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(&self.gpu).small().color(SECONDARY));
            });
        });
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
                            self.open_effects(FxTarget::Role(role.clone()));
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

    fn viewer(&mut self, ui: &mut Ui) {
        self.video(ui);
        let duration = self.duration();
        let lang = self.prefs.locale;
        let (timeline, scrub) = ui.allocate_exact_size(
            Vec2::new(ui.available_width().max(10.), 16.),
            Sense::click_and_drag(),
        );
        let bar = timeline.shrink2(Vec2::new(6., 5.));
        let progress = (self.position / duration.max(0.001)).clamp(0.0, 1.0) as f32;
        let x = egui::lerp(bar.x_range(), progress);
        ui.painter().rect_filled(bar, 4, CONTROL);
        ui.painter().rect_filled(
            Rect::from_min_max(bar.min, Pos2::new(x, bar.bottom())),
            4,
            ACCENT,
        );
        ui.painter()
            .circle_filled(Pos2::new(x, bar.center().y), 6., ACCENT);
        if (scrub.clicked() || scrub.dragged())
            && let Some(pointer) = scrub.interact_pointer_pos()
        {
            self.seek(f64::from(((pointer.x - bar.left()) / bar.width()).clamp(0., 1.)) * duration);
        }
        ui.horizontal(|ui| {
            let active = self.playback.is_some() || self.playback_pending;
            if ui.button("−3").clicked() {
                self.seek(self.position - 3.0);
            }
            if ui
                .add(
                    egui::Button::new(if active { "Ⅱ" } else { "▶" })
                        .fill(Color32::from_rgb(12, 150, 108)),
                )
                .on_hover_text(lang.t(if active { "Pause" } else { "Play" }))
                .clicked()
            {
                self.toggle_play();
            }
            if ui.button("+3").clicked() {
                self.seek(self.position + 3.0);
            }
            ui.monospace(format!(
                "{} / {}",
                transport_clock(self.position),
                transport_clock(duration)
            ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("⛶")
                    .on_hover_text(lang.t("Fullscreen"))
                    .clicked()
                {
                    self.toggle_fullscreen();
                }
                if ui
                    .add(egui::Button::selectable(self.prefs.captions, "CC"))
                    .on_hover_text(lang.t("Subtitles"))
                    .clicked()
                {
                    self.prefs.captions = !self.prefs.captions;
                    let _ = self.save_prefs();
                }
                if ui.available_width() > 63. {
                    ui.spacing_mut().slider_width = (ui.available_width() - 30.).clamp(32., 65.);
                    let control = ui
                        .add(
                            egui::Slider::new(&mut self.prefs.monitor_volume, 0.0..=1.0)
                                .show_value(false)
                                .trailing_fill(true),
                        )
                        .on_hover_text(lang.t("Monitoring volume"));
                    if control.changed()
                        && let Some(playback) = &self.playback
                    {
                        playback.output.set_volume(self.prefs.monitor_volume);
                    }
                    if control.drag_stopped() {
                        let _ = self.save_prefs();
                    }
                }
            });
        });
    }

    fn video(&mut self, ui: &mut Ui) {
        let remaining = ui.available_size();
        let size = Vec2::new(
            remaining.x,
            (remaining.y - if self.fullscreen { 0.0 } else { 55.0 }).max(55.0),
        );
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, 6, Color32::from_rgb(10, 11, 13));
        if let Some(texture) = &self.texture {
            let ts = texture.resolution_vec2();
            let scale = (rect.width() / ts.x).min(rect.height() / ts.y);
            let image = Rect::from_center_size(rect.center(), ts * scale);
            p.image(
                texture.id(),
                image,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
            let active: Vec<_> = self
                .scene
                .lines
                .iter()
                .filter(|line| {
                    self.prefs.captions
                        && self.position >= line.start
                        && self.position < line.end
                        && !line.caption.is_empty()
                })
                .take(3)
                .collect();
            if let Some(main) = active.first() {
                let mut caption = egui::text::LayoutJob::default();
                caption.halign = egui::Align::Center;
                caption.wrap.max_width = image.width() * 0.79;
                let font = FontId::proportional((image.height() * 0.057).clamp(13.0, 31.0));
                for (index, line) in active.iter().enumerate() {
                    caption.append(
                        &format!("{}{}: ", if index > 0 { "\n" } else { "" }, line.character),
                        0.0,
                        egui::TextFormat {
                            color: ACCENT_TEXT,
                            font_id: font.clone(),
                            ..Default::default()
                        },
                    );
                    caption.append(
                        &line.caption,
                        0.0,
                        egui::TextFormat {
                            color: Color32::WHITE,
                            font_id: font.clone(),
                            ..Default::default()
                        },
                    );
                }
                let galley = p.layout_job(caption);
                let pos = Pos2::new(
                    image.center().x - galley.rect.center().x,
                    image.bottom() - galley.rect.max.y - 23.0,
                );
                let caption_box = galley
                    .rect
                    .translate(pos.to_vec2())
                    .expand2(Vec2::new(11.0, 8.0));
                p.rect(
                    caption_box,
                    8,
                    Color32::from_black_alpha(216),
                    Stroke::new(1.0, BORDER),
                    egui::StrokeKind::Inside,
                );
                p.galley(pos, galley, Color32::WHITE);
                let width = caption_box.width() - 20.;
                let amount =
                    ((self.position - main.start) / (main.end - main.start)).clamp(0., 1.) as f32;
                let start = caption_box.left_bottom() + Vec2::new(10., -5.);
                p.line_segment(
                    [start, start + Vec2::new(width * amount, 0.)],
                    Stroke::new(2., ACCENT),
                );
            }
        } else {
            p.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                self.prefs.locale.t(if self.scene.media.video.is_some() {
                    "Preparing video"
                } else {
                    "Open a video, .dubline project or Voxalike pack"
                }),
                FontId::proportional(15.0),
                SECONDARY,
            );
        }
        if response.clicked() && self.scene.media.video.is_none() && !self.guest() {
            self.open_scene_dialog();
        } else if response.double_clicked() {
            self.toggle_fullscreen();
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
            .or_else(|| self.scene.roles.first().cloned())
            .unwrap_or_else(|| "Character".into());
        let duration = self.duration();
        let start = self.position.min((duration - 0.05).max(0.0));
        let id = self.scene.next_id().max(
            self.trash
                .iter()
                .map(|line| line.id.saturating_add(1))
                .max()
                .unwrap_or(1),
        );
        self.edit_scene(|scene| {
            if !scene.roles.contains(&role) {
                scene.roles.push(role.clone());
            }
            scene.lines.push(Line {
                id,
                character: role,
                caption: String::new(),
                start,
                end: (start + 2.0).min(duration),
                ..Line::default()
            });
            Ok(())
        });
        self.select(id, false);
    }

    fn inspector(&mut self, ui: &mut Ui) {
        if self.scene.editor_mode == "edit" {
            self.edit_inspector(ui);
            return;
        }
        let lang = self.prefs.locale;
        ui.label(RichText::new(lang.t("Line inspector")).size(15.0).strong());
        let Some(mut draft) = self.draft.clone() else {
            ui.label(RichText::new(lang.t("Select a line on the timeline")).color(SECONDARY));
            return;
        };
        let Some(current) = self
            .scene
            .lines
            .iter()
            .find(|line| line.id == draft.id)
            .cloned()
        else {
            self.draft = None;
            return;
        };
        let mut save = false;
        let mut reset = false;
        egui::ScrollArea::vertical()
            .id_salt("inspector-content")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("#{} · {}", draft.id, draft.character))
                            .strong()
                            .color(LAVENDER),
                    );
                    if ui.small_button(lang.t("Go to")).clicked() {
                        self.seek(draft.start);
                        self.timeline_seek = true;
                    }
                });
                if self.selected.len() > 1 {
                    ui.label(format!("{} selected", self.selected.len()));
                }
                ui.label(&draft.caption);
                let claimed = current
                    .claimed_by
                    .clone()
                    .or_else(|| self.scene.role_claims.get(&current.character).cloned());
                if !self.local()
                    && ui
                        .small_button(if current.claimed_by.is_some() {
                            lang.t("Release line")
                        } else {
                            lang.t("Claim line")
                        })
                        .clicked()
                {
                    self.edit_room(Edit::ClaimLine {
                        id: current.id,
                        release: current.claimed_by.is_some(),
                    });
                }
                if let Some(name) = claimed {
                    ui.label(RichText::new(name).small().color(SECONDARY));
                }
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    let recording = self.recording.is_some();
                    if ui
                        .add(egui::Button::new(
                            RichText::new(if recording {
                                lang.t("Stop recording")
                            } else {
                                lang.t("Record · R")
                            })
                            .color(RECORD),
                        ))
                        .clicked()
                    {
                        self.start_recording();
                    }
                    if ui.button(lang.t("Original")).clicked() {
                        self.reference(&current);
                    }
                    if ui
                        .add_enabled(
                            current.take.asset.is_some(),
                            egui::Button::new(lang.t("Play take")),
                        )
                        .clicked()
                    {
                        self.audition(draft.clone(), draft.take.clone());
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new(lang.t("Take mix")).strong());
                    if ui.small_button(lang.t("Effects…")).clicked() {
                        self.open_effects(FxTarget::Line(draft.id));
                    }
                });
                if draft.take.asset.is_some() {
                    ui.add(
                        egui::Slider::new(&mut draft.take.volume, 0.0..=3.0).text(lang.t("Volume")),
                    );
                    ui.add(egui::Slider::new(&mut draft.take.pan, -1.0..=1.0).text(lang.t("Pan")));
                    ui.checkbox(&mut draft.take.trim_enabled, lang.t("Trim silence"));
                    let start = draft.take.audio_start.get_or_insert(draft.start);
                    ui.horizontal(|ui| {
                        ui.label(lang.t("Take starts"));
                        ui.add(
                            egui::DragValue::new(start)
                                .speed(0.01)
                                .max_decimals(3)
                                .suffix(" s"),
                        );
                        if ui.small_button(lang.t("Reset")).clicked() {
                            *start = draft.take.recorded_start.unwrap_or(draft.start);
                        }
                    });
                    ui.checkbox(&mut draft.take.pinned, lang.t("Pin current take"));
                    if let Some(check) = &draft.take.quality
                        && !check.warnings.is_empty()
                    {
                        ui.label(
                            RichText::new(check.warnings.join(", "))
                                .small()
                                .color(RECORD),
                        );
                    }
                    ui.checkbox(&mut draft.needs_retake, lang.t("Needs retake"));
                    if draft.needs_retake {
                        ui.add(
                            egui::TextEdit::multiline(
                                draft.retake_comment.get_or_insert_with(String::new),
                            )
                            .hint_text(lang.t("Retake comment"))
                            .desired_rows(2)
                            .char_limit(1000),
                        );
                    } else {
                        draft.retake_comment = None;
                    }
                }
                if !draft.take_history.is_empty() {
                    ui.collapsing(lang.t("Previous takes"), |ui| {
                        let mut action = None;
                        for (index, historical) in draft.take_history.iter_mut().enumerate() {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    historical
                                        .recorded_by
                                        .as_deref()
                                        .unwrap_or(lang.t("Previous take")),
                                );
                                if ui.small_button(lang.t("Play")).clicked() {
                                    action = Some((index, 0));
                                }
                                if !self.guest() {
                                    ui.checkbox(&mut historical.pinned, lang.t("Pin"));
                                    if ui.small_button(lang.t("Restore")).clicked() {
                                        action = Some((index, 1));
                                    }
                                    if !historical.pinned
                                        && ui.small_button(lang.t("Delete")).clicked()
                                    {
                                        action = Some((index, 2));
                                    }
                                }
                            });
                        }
                        if let Some((index, act)) = action {
                            match act {
                                0 => {
                                    self.audition(draft.clone(), draft.take_history[index].clone())
                                }
                                1 => {
                                    if let Err(error) = draft.restore_take(index) {
                                        self.failure(error);
                                    }
                                }
                                _ => {
                                    draft.take_history.remove(index);
                                }
                            }
                        }
                    });
                }
                if !self.guest()
                    && draft.take.asset.is_some()
                    && !draft.take.pinned
                    && ui.small_button(lang.t("Remove current take")).clicked()
                {
                    draft.take = Take::default();
                    draft.needs_retake = false;
                    draft.retake_comment = None;
                }
                ui.separator();
                ui.horizontal(|ui| {
                    let changed = draft != current;
                    save = ui
                        .add_enabled(
                            changed,
                            egui::Button::new(lang.t("Apply changes"))
                                .fill(MINT.gamma_multiply(0.2)),
                        )
                        .clicked();
                    reset = ui
                        .add_enabled(changed, egui::Button::new(lang.t("Discard")))
                        .clicked();
                });
            });
        if save {
            self.edit_room(Edit::UpdateLine {
                expected: self
                    .draft_base
                    .clone()
                    .filter(|base| base.id == draft.id)
                    .unwrap_or(current),
                line: draft.clone(),
            });
            self.draft = Some(draft);
        } else {
            if reset || draft == current {
                self.draft_base = Some(current.clone());
            }
            self.draft = Some(if reset { current } else { draft });
        }
    }

    fn hotkeys(&mut self, ctx: &Context) {
        if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
            self.toggle_play();
        }
        if ctx.input(|i| i.key_pressed(egui::Key::R)) {
            self.start_recording();
        }
        if ctx.input(|i| i.key_pressed(egui::Key::J)) {
            self.seek(self.position - 3.0);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::K)) {
            self.stop();
        }
        if ctx.input(|i| i.key_pressed(egui::Key::L)) {
            self.seek(self.position + 3.0);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F) && !i.modifiers.command) {
            self.toggle_fullscreen();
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
            if i.key_pressed(egui::Key::ArrowLeft) {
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
                self.seek(self.position + delta);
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
        if self.recording.is_none()
            && ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Z))
        {
            self.undo_edit(ctx.input(|i| i.modifiers.shift));
        }
    }

    fn undo_edit(&mut self, redo: bool) {
        if self.guest() || self.host.is_some() && self.scene.editor_mode == "edit" {
            if !redo {
                self.edit_room(Edit::UndoCaptionEdit);
            }
            return;
        }
        let before = self.scene.clone();
        let mut history = if redo { &mut self.redo } else { &mut self.undo };
        let Some(next) = history.pop() else { return };
        match self.set_scene(next.clone(), false) {
            Ok(()) => {
                if redo {
                    self.undo.push(before);
                } else {
                    self.redo.push(before);
                }
                self.refresh_draft();
            }
            Err(error) => {
                history = if redo { &mut self.redo } else { &mut self.undo };
                history.push(next);
                self.failure(error);
            }
        }
    }

    fn delete_lines(&mut self, ids: BTreeSet<u64>) {
        if self.scene.protect_timings
            || self.scene.editor_mode != "edit"
            || self.guest()
            || self.recording.is_some()
        {
            return;
        }
        let mut scene = self.scene.clone();
        let removed: Vec<_> = scene
            .lines
            .iter()
            .filter(|line| ids.contains(&line.id))
            .cloned()
            .collect();
        if removed.is_empty() {
            return;
        }
        scene.lines.retain(|line| !ids.contains(&line.id));
        let previous = self.trash.clone();
        self.trash.retain(|line| !ids.contains(&line.id));
        self.trash.extend(removed);
        if self.trash.len() > model::MAX_LINES {
            self.trash.drain(..self.trash.len() - model::MAX_LINES);
        }
        match self.set_scene(scene, true) {
            Ok(()) => self.refresh_draft(),
            Err(error) => {
                if self.scene.lines.iter().any(|line| ids.contains(&line.id)) {
                    self.trash = previous;
                }
                self.failure(error);
            }
        }
    }

    fn trash_dialog(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let active: BTreeSet<_> = self.scene.lines.iter().map(|line| line.id).collect();
        let mut restore = None;
        egui::ScrollArea::vertical()
            .max_height(420.)
            .show(ui, |ui| {
                if self.trash.iter().all(|line| active.contains(&line.id)) {
                    ui.label(lang.t("No deleted lines"));
                }
                for (index, line) in self
                    .trash
                    .iter()
                    .enumerate()
                    .rev()
                    .filter(|(_, line)| !active.contains(&line.id))
                {
                    ui.horizontal_wrapped(|ui| {
                        ui.monospace(format!("#{} · {}", line.id, clock(line.start)));
                        ui.label(RichText::new(&line.character).color(ACCENT_TEXT));
                        ui.label(&line.caption);
                        if ui
                            .add_enabled(
                                !self.guest() && !self.scene.protect_timings,
                                egui::Button::new(lang.t("Restore")),
                            )
                            .clicked()
                        {
                            restore = Some(index);
                        }
                    });
                    ui.separator();
                }
            });
        if let Some(index) = restore {
            let line = self.trash[index].clone();
            let mut scene = self.scene.clone();
            if !scene.roles.contains(&line.character) {
                scene.roles.push(line.character.clone());
            }
            scene.lines.push(line.clone());
            let removed = self.trash.remove(index);
            match self.set_scene(scene, true) {
                Ok(()) => self.select(line.id, false),
                Err(error) => {
                    if !self.scene.lines.iter().any(|current| current.id == line.id) {
                        self.trash.insert(index, removed);
                    }
                    self.failure(error);
                }
            }
        }
    }

    fn scene_library(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let mut selected = None;
        if !self.guest() {
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.scene_title).char_limit(200));
                if ui.button(lang.t("Rename")).clicked() && !self.scene_title.trim().is_empty() {
                    let name = self.scene_title.trim().to_owned();
                    self.edit_scene(|scene| {
                        scene.title = name;
                        Ok(())
                    });
                    if let Ok(entries) = self.library.list() {
                        self.library_entries = entries;
                    }
                }
            });
            if ui.button(lang.t("New scene")).clicked() {
                let scene = Scene::new(lang.t("Untitled scene").into());
                match self.switch_document(Uuid::new_v4().to_string(), scene, Vec::new()) {
                    Ok(()) => self.window = Window::None,
                    Err(error) => self.failure(error),
                }
            }
            ui.separator();
        }
        egui::ScrollArea::vertical()
            .max_height(360.)
            .show(ui, |ui| {
                for entry in &self.library_entries {
                    let active = self.prefs.active_scene.as_deref() == Some(&entry.id);
                    if ui
                        .add_enabled(
                            !active
                                && !self.guest()
                                && self.task.is_none()
                                && self.recording.is_none(),
                            egui::Button::selectable(active, &entry.title),
                        )
                        .clicked()
                    {
                        selected = Some(entry.id.clone());
                    }
                }
            });
        if let Some(id) = selected {
            match self
                .library
                .read(&id)
                .and_then(|document| self.switch_document(id, document.scene, document.trash))
            {
                Ok(()) => self.window = Window::None,
                Err(error) => self.failure(error),
            }
        }
    }

    fn choose_workspace(&mut self) {
        let Some(path) = rfd::FileDialog::new().pick_folder() else {
            return;
        };
        if let Err(error) = self.persist() {
            self.failure(error);
            return;
        }
        self.workspace_moving = true;
        self.begin(self.prefs.locale.t("Copying workspace"));
        self.stop();
        let source = self.store.clone();
        self.job(move || {
            Event::WorkspaceCopied(workspace::copy_workspace(&source, &path).map(|()| path))
        });
    }

    fn refresh_draft(&mut self) {
        let id = self.draft.as_ref().map(|line| line.id);
        self.draft = id.and_then(|id| self.scene.lines.iter().find(|line| id == line.id).cloned());
        self.draft_base = self.draft.clone();
    }

    fn toggle_fullscreen(&mut self) {
        self.fullscreen = !self.fullscreen;
        self.ctx
            .send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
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
    fn dialogs(&mut self, ctx: &Context) {
        let view = self.window;
        if view == Window::None {
            return;
        }
        let mut open = true;
        let title = self.prefs.locale.t(match view {
            Window::Room => "Multiplayer room",
            Window::Audio => "Audio mixer",
            Window::Settings => "Settings",
            Window::Effects => "Voice effects",
            Window::Characters => "Characters",
            Window::Trash => "Trash",
            Window::Scenes => "Scene library",
            Window::None => return,
        });
        egui::Window::new(title)
            .open(&mut open)
            .resizable(true)
            .default_width(if view == Window::Effects {
                530.0
            } else {
                420.0
            })
            .collapsible(false)
            .show(ctx, |ui| match view {
                Window::Room => self.room_dialog(ui),
                Window::Audio => self.audio_dialog(ui),
                Window::Settings => self.settings(ui),
                Window::Effects => self.effects(ui),
                Window::Characters => self.roles(ui),
                Window::Trash => self.trash_dialog(ui),
                Window::Scenes => self.scene_library(ui),
                Window::None => {}
            });
        if !open {
            self.window = Window::None;
        }
    }

    fn room_dialog(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        if let Some(host) = &self.host {
            ui.label(
                lang.t("Send the invitation and room code to participants who have Dubline 2."),
            );
            ui.horizontal(|ui| {
                ui.label(lang.t("Host address"));
                ui.text_edit_singleline(&mut self.invite_address);
                if ui.small_button(lang.t("Copy invitation")).clicked() {
                    ui.ctx().copy_text(host.invite(&self.invite_address));
                }
            });
            ui.separator();
            ui.label(RichText::new(lang.t("Internet relay")).strong());
            let public_key = host.public_key.clone();
            let port = host.port;
            let code = host.code.clone();
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled(
                    self.published.is_none(),
                    egui::TextEdit::singleline(&mut self.prefs.relay_address)
                        .hint_text(lang.t("Relay host:port"))
                        .desired_width(180.0),
                );
                if let Some(published) = &self.published {
                    let ready = published.ready();
                    let invitation = published.invitation(&public_key);
                    if ui
                        .add_enabled(ready, egui::Button::new(lang.t("Copy relay invitation")))
                        .clicked()
                    {
                        ui.ctx().copy_text(invitation);
                    }
                    if !ready {
                        ui.label(lang.t("Waiting for relay"));
                        ui.ctx().request_repaint_after(Duration::from_millis(500));
                    }
                    if ui.small_button(lang.t("Stop relay")).clicked() {
                        self.published = None;
                    }
                } else if ui
                    .add_enabled(
                        !self.prefs.relay_address.trim().is_empty(),
                        egui::Button::new(lang.t("Enable relay")),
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
            ui.horizontal(|ui| {
                ui.monospace(&code);
                if ui.small_button(lang.t("Copy code")).clicked() {
                    ui.ctx().copy_text(code.clone());
                }
            });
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
                    match Host::start(
                        self.port,
                        self.prefs.name.clone(),
                        self.scene.clone(),
                        self.store.clone(),
                    ) {
                        Ok(host) => {
                            let snapshot = host.snapshot();
                            self.host = Some(host);
                            self.take_snapshot(snapshot);
                            let _ = self.save_prefs();
                            self.status("Room open");
                        }
                        Err(error) => self.failure(error),
                    }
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
                let (invite, code, name, store) = (
                    self.invite_input.clone(),
                    self.invite_code.clone(),
                    self.prefs.name.clone(),
                    self.store.clone(),
                );
                self.begin("Joining room");
                self.job(move || {
                    Event::Joined((|| {
                        let guest = Guest::join(&invite, &code, &name)?;
                        let snapshot = guest.poll(0)?.context("Room snapshot is missing")?;
                        guest.sync(&store, &snapshot.scene)?;
                        Ok((guest, snapshot))
                    })())
                });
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
                || ui.button(lang.t("Send")).clicked()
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
                egui::Button::new(if guest {
                    lang.t("Leave room")
                } else {
                    lang.t("Close room")
                }),
            )
            .clicked()
        {
            self.host = None;
            self.published = None;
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
    }

    fn audio_dialog(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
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
                    ui.add(egui::Slider::new(&mut channel.volume, 0.0..=1.5));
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
            ui.add_enabled(
                mix.auto_duck_enabled,
                egui::Slider::new(&mut mix.auto_duck_amount, 0.0..=0.8).text(lang.t("Depth")),
            );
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

    fn settings(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        ui.horizontal(|ui| {
            ui.label(lang.t("Language"));
            let label = match lang {
                Locale::English => "English",
                Locale::Russian => "Русский",
                Locale::Ukrainian => "Українська",
            };
            egui::ComboBox::from_id_salt("ui-language")
                .selected_text(label)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.prefs.locale, Locale::English, "English");
                    ui.selectable_value(&mut self.prefs.locale, Locale::Russian, "Русский");
                    ui.selectable_value(&mut self.prefs.locale, Locale::Ukrainian, "Українська");
                });
        });
        if lang != self.prefs.locale {
            let _ = self.save_prefs();
        }
        ui.label(RichText::new(&self.gpu).color(SECONDARY));
        ui.add_enabled_ui(self.local(), |ui| {
            ui.horizontal(|ui| {
                ui.label(lang.t("Nickname"));
                ui.add(egui::TextEdit::singleline(&mut self.prefs.name).char_limit(16));
            });
        });
        let was_input = self.prefs.input.clone();
        device_combo(ui, "Microphone", &mut self.prefs.input, &self.input_devices);
        device_combo(
            ui,
            "Playback device",
            &mut self.prefs.output,
            &self.output_devices,
        );
        if ui.small_button(lang.t("Refresh devices")).clicked() {
            self.refresh_devices();
        }
        if was_input != self.prefs.input {
            self.status("Input selection will apply to the next recording");
        }
        ui.add(
            egui::Slider::new(&mut self.prefs.mic_gain, 0.0..=3.0).text(lang.t("Microphone gain")),
        );
        ui.add(
            egui::Slider::new(&mut self.prefs.preroll, 0.0..=5.0)
                .text(lang.t("ADR pre-roll"))
                .suffix(" s"),
        );
        ui.add(
            egui::Slider::new(&mut self.prefs.adr_volume, 0.0..=1.0).text(lang.t("ADR cue volume")),
        );
        if !self.guest() {
            ui.separator();
            let actor = self.prefs.name.clone();
            let mut noise = self
                .scene
                .noise_reduction
                .actors
                .get(&actor)
                .cloned()
                .unwrap_or_default();
            ui.checkbox(&mut noise.enabled, lang.t("RNNoise for my takes"));
            ui.add(egui::Slider::new(&mut noise.strength, 0.0..=1.0).text(lang.t("Strength")));
            let mut delay = self
                .scene
                .take_latency
                .get(&actor)
                .copied()
                .unwrap_or_default();
            ui.add(
                egui::DragValue::new(&mut delay)
                    .speed(1.0)
                    .range(-1000.0..=1000.0)
                    .suffix(" ms"),
            );
            if ui.button(lang.t("Apply scene voice settings")).clicked() {
                self.edit_scene(|scene| {
                    scene.noise_reduction.actors.insert(actor.clone(), noise);
                    scene.take_latency.insert(actor, delay);
                    Ok(())
                });
            }
        }
        ui.separator();
        ui.label(format!("Workspace\n{}", self.store.root().display()));
        if ui
            .add_enabled(
                self.local() && self.task.is_none() && self.recording.is_none(),
                egui::Button::new(lang.t("Move workspace…")),
            )
            .clicked()
        {
            self.choose_workspace();
        }
        if ui.button(lang.t("Save preferences")).clicked() {
            match self.save_prefs() {
                Ok(()) => {
                    self.status("Preferences saved");
                    self.window = Window::None;
                }
                Err(error) => self.failure(error),
            }
        }
    }

    fn open_effects(&mut self, target: FxTarget) {
        let (effects, preset) = match &target {
            FxTarget::Role(role) => {
                if self.guest() {
                    self.status("Only the host can edit role effects in this build");
                    return;
                }
                let (pitch, mut effects) = self.scene.role_fx(role);
                if pitch != 0.0 {
                    let mut stage = Effect::new(EffectKind::Pitch);
                    stage.parameters.semitones = Some(pitch);
                    effects.insert(0, stage);
                }
                (
                    effects,
                    self.scene
                        .role_effects
                        .get(role)
                        .and_then(|chain| chain.voice_preset_id.clone()),
                )
            }
            FxTarget::Line(id) => {
                let Some(line) = self.scene.lines.iter().find(|line| line.id == *id) else {
                    return;
                };
                let mut own = line.clone();
                own.take.inherit_role_effects = false;
                (
                    self.scene.effects_for(&own, &own.take),
                    line.take.voice_preset_id.clone(),
                )
            }
        };
        self.effect_draft = Some(EffectDraft {
            target,
            effects,
            preset,
            author_name: String::new(),
        });
        self.window = Window::Effects;
    }

    fn effects(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let Some(mut draft) = self.effect_draft.take() else {
            return;
        };
        let role = match &draft.target {
            FxTarget::Role(role) => Some(role.clone()),
            FxTarget::Line(_) => None,
        };
        if let Some(role) = &role {
            ui.label(RichText::new(role).strong());
        }
        let presets: Vec<_> = self
            .scene
            .voice_presets
            .values()
            .filter(|preset| preset.role.is_none() || preset.role == role)
            .cloned()
            .collect();
        egui::ComboBox::from_id_salt("presets")
            .selected_text(
                presets
                    .iter()
                    .find(|item| Some(&item.id) == draft.preset.as_ref())
                    .map(|preset| preset.name.as_str())
                    .unwrap_or(lang.t("Choose a preset")),
            )
            .show_ui(ui, |ui| {
                for preset in presets {
                    if ui
                        .selectable_label(Some(&preset.id) == draft.preset.as_ref(), &preset.name)
                        .clicked()
                    {
                        draft.preset = Some(preset.id);
                        draft.effects = preset.effects;
                        if let Some(pitch) = preset.pitch.filter(|pitch| *pitch != 0.0) {
                            let mut stage = Effect::new(EffectKind::Pitch);
                            stage.parameters.semitones = Some(pitch);
                            draft.effects.insert(0, stage);
                        }
                    }
                }
            });
        egui::ScrollArea::vertical()
            .max_height(300.0)
            .id_salt("chain")
            .show(ui, |ui| {
                let count = draft.effects.len();
                let mut movement = None;
                for (index, effect) in draft.effects.iter_mut().enumerate() {
                    ui.push_id(&effect.id, |ui| {
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut effect.enabled, effect.kind.label());
                            if index > 0 && ui.small_button("↑").clicked() {
                                movement = Some((index, Some(index - 1)));
                            }
                            if index + 1 < count && ui.small_button("↓").clicked() {
                                movement = Some((index, Some(index + 1)));
                            }
                            if ui.small_button(lang.t("Remove")).clicked() {
                                movement = Some((index, None));
                            }
                        });
                        match effect.kind {
                            EffectKind::Pitch => {
                                ui.add(
                                    egui::Slider::new(
                                        effect.parameters.semitones.get_or_insert(0.0),
                                        -12.0..=12.0,
                                    )
                                    .text(lang.t("Semitones")),
                                );
                            }
                            EffectKind::Equalizer => {
                                let gains = effect.parameters.gains.get_or_insert([0.0; 5]);
                                for (gain, name) in gains
                                    .iter_mut()
                                    .zip(["120 Hz", "400 Hz", "1.2 kHz", "3.5 kHz", "9 kHz"])
                                {
                                    ui.add(
                                        egui::Slider::new(gain, -12.0..=12.0)
                                            .text(name)
                                            .suffix(" dB"),
                                    );
                                }
                            }
                            _ => {
                                ui.add(
                                    egui::Slider::new(&mut effect.amount, 0.0..=1.0)
                                        .text(lang.t("Dry / wet")),
                                );
                                if effect.kind == EffectKind::Echo {
                                    ui.add(
                                        egui::Slider::new(
                                            effect.parameters.delay.get_or_insert(0.22),
                                            0.03..=0.8,
                                        )
                                        .text(lang.t("Delay"))
                                        .suffix(" s"),
                                    );
                                    ui.add(
                                        egui::Slider::new(
                                            effect.parameters.feedback.get_or_insert(0.35),
                                            0.0..=0.7,
                                        )
                                        .text(lang.t("Feedback")),
                                    );
                                }
                            }
                        }
                        ui.separator();
                    });
                }
                if let Some((from, to)) = movement {
                    if let Some(to) = to {
                        draft.effects.swap(from, to);
                    } else {
                        draft.effects.remove(from);
                    }
                }
            });
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("effect-kind")
                .selected_text(self.effect_add.label())
                .show_ui(ui, |ui| {
                    for kind in EffectKind::ALL {
                        ui.selectable_value(&mut self.effect_add, kind, kind.label());
                    }
                });
            if ui
                .add_enabled(
                    draft.effects.len() < 8,
                    egui::Button::new(lang.t("Add effect")),
                )
                .clicked()
            {
                draft.effects.push(Effect::new(self.effect_add));
            }
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui.button(lang.t("Apply chain")).clicked() {
                self.apply_effects(&draft, false);
                self.window = Window::None;
            }
            if ui
                .add_enabled(
                    draft.preset.is_some(),
                    egui::Button::new(lang.t("Link preset")),
                )
                .clicked()
            {
                self.apply_effects(&draft, true);
                self.window = Window::None;
            }
            if let FxTarget::Line(id) = draft.target
                && let Some(mut line) = self
                    .scene
                    .lines
                    .iter()
                    .find(|line| line.id == id && line.take.asset.is_some())
                    .cloned()
                && ui.button(lang.t("Preview chain")).clicked()
            {
                line.take.effects = Some(draft.effects.clone());
                line.take.pitch = 0.0;
                line.take.voice_preset_id = None;
                line.take.pitch_mode = model::PitchMode::Inherit;
                self.audition(line.clone(), line.take.clone());
            }
        });
        if !self.guest() {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut draft.author_name)
                        .hint_text(lang.t("Preset name"))
                        .char_limit(80),
                );
                if ui.button(lang.t("Save preset")).clicked()
                    && !draft.author_name.trim().is_empty()
                {
                    let id = Uuid::new_v4().to_string();
                    let preset = Preset {
                        id: id.clone(),
                        name: draft.author_name.trim().into(),
                        effects: draft.effects.clone(),
                        pitch: None,
                        created_by: self.prefs.name.clone(),
                        revision: 1,
                        icon: None,
                        role: role.clone(),
                    };
                    self.edit_scene(|scene| {
                        scene.voice_presets.insert(id.clone(), preset);
                        Ok(())
                    });
                    draft.preset = Some(id);
                }
                if let Some(id) = draft.preset.clone()
                    && ui.small_button(lang.t("Update linked preset")).clicked()
                {
                    let effects = draft.effects.clone();
                    self.edit_scene(|scene| {
                        let preset = scene
                            .voice_presets
                            .get_mut(&id)
                            .context("Preset is unavailable")?;
                        preset.effects = effects;
                        preset.pitch = None;
                        preset.revision += 1;
                        Ok(())
                    });
                }
            });
        }
        self.effect_draft = Some(draft);
    }

    fn apply_effects(&mut self, draft: &EffectDraft, linked: bool) {
        match &draft.target {
            FxTarget::Role(role) => self.edit_scene(|scene| {
                scene.role_effects.insert(
                    role.clone(),
                    Chain {
                        effects: if linked {
                            Vec::new()
                        } else {
                            draft.effects.clone()
                        },
                        voice_preset_id: draft.preset.clone(),
                        use_preset_pitch: linked,
                        preset_modified: Some(!linked),
                        pitch: 0.0,
                    },
                );
                Ok(())
            }),
            FxTarget::Line(id) => {
                let Some(expected) = self.scene.lines.iter().find(|line| line.id == *id).cloned()
                else {
                    return;
                };
                let mut line = expected.clone();
                line.take.effects = Some(if linked {
                    Vec::new()
                } else {
                    draft.effects.clone()
                });
                line.take.effect = "none".into();
                line.take.pitch = 0.0;
                line.take.pitch_mode = model::PitchMode::Inherit;
                line.take.voice_preset_id = draft.preset.clone();
                line.take.preset_modified = Some(!linked);
                line.take.use_preset_pitch = linked;
                self.edit_room(Edit::UpdateLine {
                    expected,
                    line: line.clone(),
                });
                self.draft = Some(line);
            }
        }
    }
}

fn device_combo(ui: &mut Ui, label: &str, chosen: &mut String, devices: &[String]) {
    ui.horizontal(|ui| {
        ui.label(label);
        egui::ComboBox::from_id_salt(label)
            .selected_text(if chosen.is_empty() {
                "Default device"
            } else {
                chosen.as_str()
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(chosen, String::new(), "Default device");
                for name in devices {
                    ui.selectable_value(chosen, name.clone(), name);
                }
            });
    });
}
