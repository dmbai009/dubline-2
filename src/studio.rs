use anyhow::{Context as _, Result, ensure};
use crossbeam_channel::{Receiver, Sender, unbounded};
use dubline::{
    archive::{self, Store},
    audio::{self, Capture, Mixer, Output},
    media::{self, Acceleration, Preview, VideoInfo, VideoOptions},
    model::{self, Chain, Effect, EffectKind, Line, Mix, Preset, Scene, Take},
    room::{Edit, Guest, Host, Snapshot},
    subtitles::{self, Format},
    voxalike,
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

const MINT: Color32 = Color32::from_rgb(113, 236, 199);
const LAVENDER: Color32 = Color32::from_rgb(170, 164, 252);
const BG: Color32 = Color32::from_rgb(18, 21, 30);
const PANEL: Color32 = Color32::from_rgb(26, 31, 43);
const SECONDARY: Color32 = Color32::from_rgb(174, 183, 200);
const RECORD: Color32 = Color32::from_rgb(255, 137, 148);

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
    prefs: Preferences,
    scene: Scene,
    host: Option<Host>,
    host_revision: u64,
    guest: Option<Guest>,
    guest_pending: bool,
    guest_revision: u64,
    guest_generation: u64,
    last_poll: Instant,
    participants: Vec<String>,
    messages: Vec<dubline::room::Message>,
    message: String,
    invite_address: String,
    invite_input: String,
    invite_code: String,
    port: u16,
    info: Option<VideoInfo>,
    preview: Preview,
    texture: Option<TextureHandle>,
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
    undo: Vec<Scene>,
    redo: Vec<Scene>,
    role_name: String,
    filter: String,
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
        let prefs: Preferences = fs::read(&settings_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let store = Store::new(
            prefs
                .workspace
                .clone()
                .unwrap_or_else(|| data.join("workspace")),
        )?;
        let scene: Scene = fs::read(store.root().join("scene.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Scene>(&bytes).ok())
            .filter(|scene| {
                scene.validate().is_ok() && scene.asset_refs().into_iter().all(archive::safe_asset)
            })
            .unwrap_or_else(|| Scene::new("Untitled scene".into()));
        let context = ctx.clone();
        let preview = Preview::new(move || context.request_repaint());
        let (events, queue) = unbounded();
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG;
        visuals.window_fill = PANEL;
        visuals.extreme_bg_color = Color32::from_rgb(13, 16, 24);
        visuals.selection.bg_fill = Color32::from_rgb(54, 94, 94);
        visuals.selection.stroke.color = MINT;
        visuals.override_text_color = Some(Color32::from_rgb(234, 239, 247));
        ctx.set_visuals(visuals);
        ctx.style_mut_of(egui::Theme::Dark, |style| {
            style.spacing.item_spacing = Vec2::new(8.0, 7.0);
        });
        let mut app = Self {
            ctx,
            gpu,
            gpu_smoke,
            frame_count: 0,
            settings_path,
            store,
            prefs,
            scene,
            host: None,
            host_revision: 0,
            guest: None,
            guest_revision: 0,
            guest_generation: 0,
            guest_pending: false,
            last_poll: Instant::now(),
            participants: Vec::new(),
            messages: Vec::new(),
            message: String::new(),
            invite_address: local_address(),
            invite_input: String::new(),
            invite_code: String::new(),
            port: 27850,
            info: None,
            preview,
            texture: None,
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
            undo: Vec::new(),
            redo: Vec::new(),
            role_name: String::new(),
            filter: String::new(),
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
        self.status = message.into();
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
        archive::atomic_write(&self.store.root().join("scene.json"), |file| {
            Ok(serde_json::to_writer(file, &self.scene)?)
        })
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
        self.messages = snapshot.chat;
        if untouched {
            self.draft = current_line
                .and_then(|id| self.scene.lines.iter().find(|line| line.id == id).cloned());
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
        }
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
        }
    }

    fn start_recording(&mut self) {
        if self.recording.is_some() {
            self.stop_recording();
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
                    match result.and_then(|scene| self.set_scene(scene, true)) {
                        Ok(()) => {
                            self.selected.clear();
                            self.selected_role = None;
                            self.draft = None;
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
        if !ctx.egui_wants_keyboard_input() && self.window == Window::None {
            self.hotkeys(&ctx);
        }
        if self.fullscreen {
            egui::CentralPanel::default().show(ui, |ui| self.video(ui));
            return;
        }
        egui::Panel::top("main-menu")
            .exact_size(58.0)
            .frame(panel_frame(PANEL, 14))
            .show(ui, |ui| self.header(ui));
        egui::Panel::bottom("status")
            .exact_size(31.0)
            .frame(panel_frame(PANEL, 7))
            .show(ui, |ui| self.status_bar(ui));
        egui::Panel::bottom("timeline")
            .default_size(253.0)
            .min_size(150.0)
            .max_size(370.0)
            .resizable(true)
            .frame(panel_frame(PANEL, 12))
            .show(ui, |ui| self.timeline(ui));
        egui::Panel::left("roles")
            .default_size(222.0)
            .min_size(175.0)
            .max_size(350.0)
            .resizable(true)
            .frame(panel_frame(PANEL, 14))
            .show(ui, |ui| self.roles(ui));
        egui::Panel::right("inspector")
            .default_size(315.0)
            .min_size(245.0)
            .max_size(480.0)
            .resizable(true)
            .frame(panel_frame(PANEL, 14))
            .show(ui, |ui| self.inspector(ui));
        egui::CentralPanel::default()
            .frame(panel_frame(BG, 12))
            .show(ui, |ui| self.viewer(ui));
        self.dialogs(&ctx);
    }
}

impl Studio {
    fn header(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            ui.label(RichText::new("DUBLINE").size(21.0).strong().color(MINT));
            ui.add_space(12.0);
            ui.menu_button("Files", |ui| self.file_menu(ui));
            if ui.button("Room").clicked() {
                self.window = Window::Room;
            }
            if ui.button("Audio").clicked() {
                self.mix_draft = None;
                self.window = Window::Audio;
            }
            if ui.button("Settings").clicked() {
                self.refresh_devices();
                self.window = Window::Settings;
            }
            ui.separator();
            ui.add(egui::Label::new(RichText::new(&self.scene.title).strong()).truncate());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mode = if self.guest() {
                    "Guest"
                } else if self.host.is_some() {
                    "Host"
                } else {
                    "Single player"
                };
                ui.label(RichText::new(mode).color(SECONDARY));
                let editing = self.scene.editor_mode == "edit";
                if ui
                    .add_enabled(
                        !self.guest(),
                        egui::Button::selectable(editing, "Edit mode"),
                    )
                    .clicked()
                {
                    self.edit_scene(|scene| {
                        scene.editor_mode = if editing { "dub".into() } else { "edit".into() };
                        Ok(())
                    });
                }
            });
        });
    }

    fn file_menu(&mut self, ui: &mut Ui) {
        let busy = self.task.is_some() || self.recording.is_some();
        let source = self.scene.media.video.is_some();
        let has_captions = !self.scene.lines.is_empty();
        if ui
            .add_enabled(
                !busy && !self.guest(),
                egui::Button::new("Open video, project or Voxalike pack…"),
            )
            .clicked()
        {
            ui.close();
            if let Some(path) = rfd::FileDialog::new()
                .add_filter(
                    "Video, project or pack",
                    &["mp4", "webm", "mkv", "dubline", "zip"],
                )
                .pick_file()
            {
                self.open_path(path);
            }
        }
        if ui
            .add_enabled(
                !busy && !self.guest(),
                egui::Button::new("Import subtitles…"),
            )
            .clicked()
        {
            ui.close();
            self.subtitles();
        }
        if ui
            .add_enabled(
                !busy && !self.guest() && source,
                egui::Button::new("Save project…"),
            )
            .clicked()
        {
            ui.close();
            self.save_project();
        }
        ui.separator();
        if ui
            .add_enabled(!busy && source, egui::Button::new("Export MP4…"))
            .clicked()
        {
            ui.close();
            self.export_media(true, false, false, false);
        }
        if ui
            .add_enabled(
                !busy && source && self.range.is_some(),
                egui::Button::new("Export selected range…"),
            )
            .clicked()
        {
            ui.close();
            self.export_media(true, false, true, false);
        }
        if ui
            .add_enabled(
                !busy && !self.guest() && self.scene.media.original_video.is_some(),
                egui::Button::new("Export from original video…"),
            )
            .clicked()
        {
            ui.close();
            self.export_media(true, false, false, true);
        }
        if ui
            .add_enabled(!busy && source, egui::Button::new("Export audio mix…"))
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
                egui::Button::new("Export character stems…"),
            )
            .clicked()
        {
            ui.close();
            self.export_media(false, true, false, false);
        }
        ui.add_enabled_ui(!busy && has_captions, |ui| {
            ui.menu_button("Export subtitles", |ui| {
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
            .add_enabled(!busy && source, egui::Button::new("Export Voxalike pack…"))
            .clicked()
        {
            ui.close();
            self.export_pack();
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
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
                        .text(&task.description),
                );
                if task.description.starts_with("Exporting") && ui.button("Cancel").clicked() {
                    task.cancel.store(true, Ordering::Relaxed);
                }
            }
            if self.pending_take.is_some() && ui.button("Retry take upload").clicked() {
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
        ui.label(RichText::new("Characters").strong().size(17.0));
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
                .hint_text("Find a caption or role")
                .desired_width(f32::INFINITY),
        );
        ui.checkbox(&mut self.only_missing, "Needs recording");
        ui.separator();
        ui.add_enabled_ui(!self.guest(), |ui| {
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 44.0).max(70.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.role_name)
                        .hint_text("New role")
                        .desired_width(width),
                );
                if ui.button("Add").clicked() {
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
                        if ui.button("Role effects…").clicked() {
                            ui.close();
                            self.open_effects(FxTarget::Role(role.clone()));
                        }
                        if !self.guest() && index > 0 && ui.button("Move up").clicked() {
                            ui.close();
                            self.edit_scene(|scene| {
                                scene.roles.swap(index, index - 1);
                                Ok(())
                            });
                        }
                        if !self.guest()
                            && index + 1 < roles.len()
                            && ui.button("Move down").clicked()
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
                            RichText::new(owner.as_deref().unwrap_or("Unassigned"))
                                .small()
                                .color(SECONDARY),
                        );
                        if !self.local()
                            && ui
                                .small_button(if owner.is_some() { "Release" } else { "Claim" })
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
        ui.horizontal(|ui| {
            ui.label(RichText::new("Scene monitor").size(16.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Fullscreen").clicked() {
                    self.toggle_fullscreen();
                }
                if let Some(info) = self.info {
                    ui.label(
                        RichText::new(format!(
                            "{} × {} · {:.2} fps",
                            info.width, info.height, info.fps
                        ))
                        .small()
                        .color(SECONDARY),
                    );
                }
            });
        });
        self.video(ui);
        let duration = self.duration();
        ui.horizontal(|ui| {
            let active = self.playback.is_some() || self.playback_pending;
            if ui.button(if active { "Pause" } else { "Play" }).clicked() {
                self.toggle_play();
            }
            if ui.button("−3 s").clicked() {
                self.seek(self.position - 3.0);
            }
            if ui.button("+3 s").clicked() {
                self.seek(self.position + 3.0);
            }
            let mut t = self.position;
            if ui
                .add(
                    egui::Slider::new(&mut t, 0.0..=duration)
                        .show_value(false)
                        .trailing_fill(true),
                )
                .changed()
                && !active
            {
                self.seek(t);
            }
            ui.monospace(format!("{} / {}", clock(self.position), clock(duration)));
        });
    }

    fn video(&mut self, ui: &mut Ui) {
        let remaining = ui.available_size();
        let size = Vec2::new(
            remaining.x,
            (remaining.y - if self.fullscreen { 0.0 } else { 37.0 }).max(85.0),
        );
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, 7, Color32::from_rgb(10, 12, 18));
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
            let text = self
                .scene
                .lines
                .iter()
                .filter(|line| self.position >= line.start && self.position < line.end)
                .take(4)
                .map(|line| format!("{} · {}", line.character, line.caption))
                .collect::<Vec<_>>()
                .join("\n");
            if !text.is_empty() {
                let galley = p.layout(
                    text,
                    FontId::proportional((image.height() * 0.045).clamp(12.0, 31.0)),
                    Color32::WHITE,
                    image.width() * 0.9,
                );
                let pos = Pos2::new(
                    image.center().x - galley.size().x / 2.0,
                    image.bottom() - galley.size().y - 15.0,
                );
                p.rect_filled(
                    Rect::from_min_size(pos, galley.size()).expand2(Vec2::new(8.0, 3.0)),
                    4,
                    Color32::from_black_alpha(175),
                );
                p.galley(pos, galley, Color32::WHITE);
            }
        } else {
            p.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                if self.scene.media.video.is_some() {
                    "Preparing video"
                } else {
                    "Open a video, .dubline project or Voxalike pack"
                },
                FontId::proportional(15.0),
                SECONDARY,
            );
        }
        if response.double_clicked() {
            self.toggle_fullscreen();
        }
    }

    fn timeline(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Timeline").size(17.0).strong());
            if ui.button("＋ Line").clicked() && !self.guest() {
                self.add_line();
            }
            if ui.button("Next unrecorded").clicked() {
                self.next_line();
            }
            if let Some((start, end)) = self.range {
                ui.label(format!("{} – {}", clock(start), clock(end)));
                if ui.small_button("Clear").clicked() {
                    self.range = None;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Slider::new(&mut self.prefs.zoom, 4.0..=250.0)
                            .logarithmic(true)
                            .text("Zoom"),
                    )
                    .drag_stopped()
                {
                    let _ = self.save_prefs();
                }
            });
        });
        let row_h = 38.0;
        let label_w = 136.0;
        let head_h = 26.0;
        let duration = self.duration();
        let zoom = self.prefs.zoom;
        let roles = self.scene.roles.clone();
        egui::ScrollArea::both()
            .id_salt("timeline-scroll")
            .auto_shrink([false, false])
            .show_viewport(ui, |ui, viewport| {
                let width = (label_w + duration as f32 * zoom + 24.0).max(ui.available_width());
                let height = head_h + roles.len().max(2) as f32 * row_h + 4.0;
                let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
                let p = ui.painter().clone();
                let visible = viewport
                    .translate(rect.min.to_vec2())
                    .intersect(p.clip_rect());
                let x = |seconds: f64| rect.left() + label_w + seconds as f32 * zoom;
                let t = |pos: Pos2| {
                    f64::from((pos.x - rect.left() - label_w) / zoom).clamp(0.0, duration)
                };
                let ruler = Rect::from_min_max(
                    Pos2::new(x(0.0), rect.top()),
                    Pos2::new(rect.right(), rect.top() + head_h),
                );
                p.rect_filled(rect, 4, BG);
                let step = [0.1_f64, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 30.0, 60.0]
                    .into_iter()
                    .find(|step| *step * f64::from(zoom) >= 64.0)
                    .unwrap_or(120.0);
                let first = (t(visible.min) / step).floor();
                let last = (t(visible.max) / step).ceil();
                for mark in first as u64..=last as u64 {
                    let seconds = mark as f64 * step;
                    let xx = x(seconds);
                    p.vline(
                        xx,
                        rect.top() + head_h..=rect.bottom(),
                        Stroke::new(1.0, PANEL),
                    );
                    p.text(
                        Pos2::new(xx + 4.0, rect.top() + 7.0),
                        egui::Align2::LEFT_TOP,
                        clock(seconds),
                        FontId::monospace(11.0),
                        SECONDARY,
                    );
                }
                for (index, role) in roles.iter().enumerate() {
                    let y = rect.top() + head_h + index as f32 * row_h;
                    if y > visible.bottom() || y + row_h < visible.top() {
                        continue;
                    }
                    p.line_segment(
                        [
                            Pos2::new(rect.left(), y + row_h),
                            Pos2::new(rect.right(), y + row_h),
                        ],
                        Stroke::new(1.0, PANEL),
                    );
                    p.text(
                        Pos2::new(rect.left() + 8.0, y + row_h / 2.0),
                        egui::Align2::LEFT_CENTER,
                        role,
                        FontId::proportional(12.0),
                        role_color(index),
                    );
                }
                let body = Rect::from_min_max(ruler.left_bottom(), rect.right_bottom());
                let blank = ui.interact(
                    body,
                    ui.scope_id().with("unoccupied"),
                    Sense::click_and_drag(),
                );
                let ruler_response =
                    ui.interact(ruler, ui.scope_id().with("ruler"), Sense::click_and_drag());
                let filter = self.filter.to_lowercase();
                let visible_lines: Vec<_> = self
                    .scene
                    .lines
                    .iter()
                    .filter(|line| {
                        (!self.only_missing || line.take.asset.is_none() || line.needs_retake)
                            && (filter.is_empty()
                                || line.caption.to_lowercase().contains(&filter)
                                || line.character.to_lowercase().contains(&filter)
                                || line.id.to_string() == filter)
                            && x(line.end) >= visible.left()
                            && x(line.start) <= visible.right()
                    })
                    .cloned()
                    .collect();
                let mut picked = None;
                for line in visible_lines {
                    let Some(index) = roles.iter().position(|role| role == &line.character) else {
                        continue;
                    };
                    let y = rect.top() + head_h + index as f32 * row_h;
                    if y > visible.bottom() || y + row_h < visible.top() {
                        continue;
                    }
                    let card = Rect::from_min_max(
                        Pos2::new(x(line.start), y + 4.0),
                        Pos2::new(x(line.end).max(x(line.start) + 6.0), y + row_h - 4.0),
                    );
                    let response =
                        ui.interact(card, ui.scope_id().with(("line", line.id)), Sense::click());
                    let selected = self.selected.contains(&line.id);
                    let color = if line.needs_retake {
                        RECORD
                    } else if line.take.asset.is_some() {
                        MINT
                    } else {
                        role_color(index)
                    };
                    p.rect_filled(
                        card,
                        4,
                        color.gamma_multiply(if selected { 0.38 } else { 0.19 }),
                    );
                    p.rect_stroke(
                        card,
                        4,
                        Stroke::new(
                            if selected { 2.0 } else { 1.0 },
                            color.gamma_multiply(if selected { 1.0 } else { 0.62 }),
                        ),
                        egui::StrokeKind::Inside,
                    );
                    if card.width() > 11.0 {
                        let caption = line.caption.lines().next().unwrap_or_default();
                        p.with_clip_rect(card.shrink2(Vec2::new(3.0, 1.0)).intersect(visible))
                            .text(
                                card.left_center() + Vec2::new(5.0, 0.0),
                                egui::Align2::LEFT_CENTER,
                                caption,
                                FontId::proportional(11.0),
                                Color32::WHITE,
                            );
                    }
                    if response.clicked() || response.double_clicked() {
                        picked = Some((line.id, line.start, response.double_clicked()));
                    }
                    response.on_hover_text(format!(
                        "{} · {}–{}\n{}",
                        line.character,
                        clock(line.start),
                        clock(line.end),
                        line.caption
                    ));
                }
                if let Some((id, start, twice)) = picked {
                    let (multiple, shift) = ui.input(|i| (i.modifiers.command, i.modifiers.shift));
                    if shift {
                        self.select_range(id);
                    } else {
                        self.select(id, multiple);
                    }
                    if twice {
                        self.seek(start);
                    }
                } else if let Some(pointer) = ruler_response.interact_pointer_pos()
                    && (ruler_response.clicked() || ruler_response.dragged())
                {
                    self.seek(t(pointer));
                } else if let Some(pointer) = blank.interact_pointer_pos() {
                    if blank.double_clicked() {
                        self.range = Some((0.0, duration));
                    } else if blank.drag_started() {
                        self.timeline_drag = Some(t(pointer));
                    } else if blank.dragged()
                        && let Some(start) = self.timeline_drag
                    {
                        let end = t(pointer);
                        if (end - start).abs() >= 0.02 {
                            self.range = Some((start.min(end), start.max(end)));
                        }
                    } else if blank.clicked() {
                        self.seek(t(pointer));
                    }
                }
                if blank.drag_stopped() {
                    self.timeline_drag = None;
                }
                if let Some((a, b)) = self.range {
                    p.rect_filled(
                        Rect::from_min_max(
                            Pos2::new(x(a), rect.top()),
                            Pos2::new(x(b), rect.bottom()),
                        ),
                        0,
                        Color32::from_rgba_unmultiplied(113, 236, 199, 28),
                    );
                }
                p.vline(
                    x(self.position),
                    rect.top()..=rect.bottom(),
                    Stroke::new(
                        2.0,
                        if self.recording.is_some() {
                            RECORD
                        } else {
                            MINT
                        },
                    ),
                );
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
            .or_else(|| self.scene.roles.first().cloned())
            .unwrap_or_else(|| "Character".into());
        let duration = self.duration();
        let start = self.position.min((duration - 0.05).max(0.0));
        let id = self.scene.next_id();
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
        ui.label(RichText::new("Line inspector").size(17.0).strong());
        let Some(mut draft) = self.draft.clone() else {
            ui.label(RichText::new("Select a line on the timeline").color(SECONDARY));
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
        let duration = self.duration();
        egui::ScrollArea::vertical()
            .id_salt("inspector-content")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("#{} · {}", draft.id, draft.character))
                            .strong()
                            .color(LAVENDER),
                    );
                    if ui.small_button("Go to").clicked() {
                        self.seek(draft.start);
                    }
                });
                if self.selected.len() > 1 {
                    ui.label(format!("{} selected", self.selected.len()));
                }
                let editing = self.scene.editor_mode == "edit";
                ui.add_enabled_ui(editing, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut draft.caption)
                            .hint_text("Caption")
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .char_limit(2000),
                    );
                    ui.horizontal(|ui| {
                        ui.label("In");
                        ui.add(
                            egui::DragValue::new(&mut draft.start)
                                .speed(0.01)
                                .range(0.0..=duration)
                                .max_decimals(3)
                                .suffix(" s"),
                        );
                        ui.label("Out");
                        ui.add(
                            egui::DragValue::new(&mut draft.end)
                                .speed(0.01)
                                .range(0.0..=duration)
                                .max_decimals(3)
                                .suffix(" s"),
                        );
                    });
                    if !self.guest() {
                        egui::ComboBox::from_id_salt("line-role")
                            .selected_text(&draft.character)
                            .show_ui(ui, |ui| {
                                for role in &self.scene.roles {
                                    ui.selectable_value(&mut draft.character, role.clone(), role);
                                }
                            });
                    }
                });
                if !editing {
                    ui.label(&draft.caption);
                }
                let claimed = current
                    .claimed_by
                    .clone()
                    .or_else(|| self.scene.role_claims.get(&current.character).cloned());
                if !self.local()
                    && ui
                        .small_button(if current.claimed_by.is_some() {
                            "Release line"
                        } else {
                            "Claim line"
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
                                "Stop recording"
                            } else {
                                "Record · R"
                            })
                            .color(RECORD),
                        ))
                        .clicked()
                    {
                        self.start_recording();
                    }
                    if ui.button("Original").clicked() {
                        self.reference(&current);
                    }
                    if ui
                        .add_enabled(current.take.asset.is_some(), egui::Button::new("Play take"))
                        .clicked()
                    {
                        self.audition(draft.clone(), draft.take.clone());
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Take mix").strong());
                    if ui.small_button("Effects…").clicked() {
                        self.open_effects(FxTarget::Line(draft.id));
                    }
                });
                if draft.take.asset.is_some() {
                    ui.add(egui::Slider::new(&mut draft.take.volume, 0.0..=3.0).text("Volume"));
                    ui.add(egui::Slider::new(&mut draft.take.pan, -1.0..=1.0).text("Pan"));
                    ui.checkbox(&mut draft.take.trim_enabled, "Trim silence");
                    let start = draft.take.audio_start.get_or_insert(draft.start);
                    ui.horizontal(|ui| {
                        ui.label("Take starts");
                        ui.add(
                            egui::DragValue::new(start)
                                .speed(0.01)
                                .max_decimals(3)
                                .suffix(" s"),
                        );
                        if ui.small_button("Reset").clicked() {
                            *start = draft.take.recorded_start.unwrap_or(draft.start);
                        }
                    });
                    ui.checkbox(&mut draft.take.pinned, "Pin current take");
                    if let Some(check) = &draft.take.quality
                        && !check.warnings.is_empty()
                    {
                        ui.label(
                            RichText::new(check.warnings.join(", "))
                                .small()
                                .color(RECORD),
                        );
                    }
                    ui.checkbox(&mut draft.needs_retake, "Needs retake");
                    if draft.needs_retake {
                        ui.add(
                            egui::TextEdit::multiline(
                                draft.retake_comment.get_or_insert_with(String::new),
                            )
                            .hint_text("Retake comment")
                            .desired_rows(2)
                            .char_limit(1000),
                        );
                    } else {
                        draft.retake_comment = None;
                    }
                }
                if !draft.take_history.is_empty() {
                    ui.collapsing("Previous takes", |ui| {
                        let mut action = None;
                        for (index, historical) in draft.take_history.iter_mut().enumerate() {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    historical.recorded_by.as_deref().unwrap_or("Previous take"),
                                );
                                if ui.small_button("Play").clicked() {
                                    action = Some((index, 0));
                                }
                                if !self.guest() {
                                    ui.checkbox(&mut historical.pinned, "Pin");
                                    if ui.small_button("Restore").clicked() {
                                        action = Some((index, 1));
                                    }
                                    if !historical.pinned && ui.small_button("Delete").clicked() {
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
                    && ui.small_button("Remove current take").clicked()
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
                            egui::Button::new("Apply changes").fill(MINT.gamma_multiply(0.2)),
                        )
                        .clicked();
                    reset = ui
                        .add_enabled(changed, egui::Button::new("Discard"))
                        .clicked();
                });
            });
        if save {
            self.edit_room(Edit::UpdateLine {
                expected: current.clone(),
                line: draft.clone(),
            });
            self.draft = Some(draft);
        } else {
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
        let editing = self.scene.editor_mode == "edit" && !self.guest() && self.recording.is_none();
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
            if editing && !self.selected.is_empty() {
                let ids = self.selected.clone();
                let duration = self.duration();
                let bound = self
                    .scene
                    .lines
                    .iter()
                    .filter(|line| ids.contains(&line.id))
                    .fold(delta, |delta, line| {
                        delta.max(-line.start).min((duration - line.end).max(0.0))
                    });
                self.edit_scene(|scene| {
                    for line in scene.lines.iter_mut().filter(|line| ids.contains(&line.id)) {
                        line.start += bound;
                        line.end += bound;
                        if let Some(start) = &mut line.take.audio_start {
                            *start += bound;
                        }
                    }
                    Ok(())
                });
                self.refresh_draft();
            } else {
                self.seek(self.position + delta);
            }
        }
        if editing
            && ctx
                .input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace))
            && !self.selected.is_empty()
        {
            let ids = self.selected.clone();
            self.edit_scene(|scene| {
                scene.lines.retain(|line| !ids.contains(&line.id));
                Ok(())
            });
            self.refresh_draft();
        }
        if !self.guest()
            && self.recording.is_none()
            && ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Z))
        {
            let redo = ctx.input(|i| i.modifiers.shift);
            let before = self.scene.clone();
            let next = if redo {
                self.redo.pop()
            } else {
                self.undo.pop()
            };
            if let Some(next) = next {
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
                        if redo {
                            self.redo.push(next);
                        } else {
                            self.undo.push(next);
                        }
                        self.failure(error);
                    }
                }
            }
        }
    }

    fn refresh_draft(&mut self) {
        let id = self.draft.as_ref().map(|line| line.id);
        self.draft = id.and_then(|id| self.scene.lines.iter().find(|line| id == line.id).cloned());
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

fn panel_frame(fill: Color32, margin: i8) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .inner_margin(egui::Margin::same(margin))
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
    fn dialogs(&mut self, ctx: &Context) {
        let view = self.window;
        if view == Window::None {
            return;
        }
        let mut open = true;
        let title = match view {
            Window::Room => "Multiplayer room",
            Window::Audio => "Audio mixer",
            Window::Settings => "Settings",
            Window::Effects => "Voice effects",
            Window::None => return,
        };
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
                Window::None => {}
            });
        if !open {
            self.window = Window::None;
        }
    }

    fn room_dialog(&mut self, ui: &mut Ui) {
        if let Some(host) = &self.host {
            ui.label("Send the invitation and room code to participants who have Dubline 2.");
            ui.horizontal(|ui| {
                ui.label("Host address");
                ui.text_edit_singleline(&mut self.invite_address);
                if ui.small_button("Copy invitation").clicked() {
                    ui.ctx().copy_text(host.invite(&self.invite_address));
                }
            });
            ui.horizontal(|ui| {
                ui.monospace(&host.code);
                if ui.small_button("Copy code").clicked() {
                    ui.ctx().copy_text(host.code.clone());
                }
            });
        } else if !self.guest() {
            ui.horizontal(|ui| {
                ui.label("Nickname");
                ui.add(egui::TextEdit::singleline(&mut self.prefs.name).char_limit(16));
            });
            ui.horizontal(|ui| {
                ui.label("Listen port");
                ui.add(egui::DragValue::new(&mut self.port));
                if ui
                    .add_enabled(self.task.is_none(), egui::Button::new("Host room"))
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
                    .hint_text("Host invitation")
                    .desired_width(f32::INFINITY),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.invite_code)
                    .hint_text("Room code")
                    .password(true),
            );
            if ui
                .add_enabled(self.task.is_none(), egui::Button::new("Join room"))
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
                    .hint_text("Message")
                    .char_limit(1000),
            );
            if (input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                || ui.button("Send").clicked()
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
                egui::Button::new(if guest { "Leave room" } else { "Close room" }),
            )
            .clicked()
        {
            self.host = None;
            self.guest = None;
            self.guest_generation += 1;
            self.guest_pending = false;
            self.guest_revision = 0;
            self.host_revision = 0;
            self.participants.clear();
            self.messages.clear();
            if guest {
                self.scene = fs::read(self.store.root().join("scene.json"))
                    .ok()
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                    .unwrap_or_else(|| Scene::new("Untitled scene".into()));
                self.reload_video();
                self.selected.clear();
                self.draft = None;
                self.monitor = None;
            }
            self.status("Room closed");
        }
    }

    fn audio_dialog(&mut self, ui: &mut Ui) {
        let monitor = self.monitor.is_some();
        ui.horizontal(|ui| {
            if ui.selectable_label(!monitor, "Project mix").clicked() {
                self.monitor = None;
                self.invalidate_mix();
            }
            if ui
                .selectable_label(monitor, "Personal monitoring")
                .clicked()
                && self.monitor.is_none()
            {
                self.monitor = Some(self.scene.mix.clone());
                self.invalidate_mix();
            }
            if monitor && ui.small_button("Reset").clicked() {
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
                    ui.checkbox(&mut channel.muted, "Mute");
                    ui.checkbox(&mut channel.solo, "Solo");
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
            ui.checkbox(&mut mix.auto_duck_enabled, "Auto-duck source audio");
            ui.add_enabled(
                mix.auto_duck_enabled,
                egui::Slider::new(&mut mix.auto_duck_amount, 0.0..=0.8).text("Depth"),
            );
            ui.checkbox(&mut mix.normalize_voices, "Level voices");
            if ui.button("Apply mix").clicked() {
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
                    if present && ui.small_button("Remove").clicked() {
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
        ui.label(RichText::new(&self.gpu).color(SECONDARY));
        ui.add_enabled_ui(self.local(), |ui| {
            ui.horizontal(|ui| {
                ui.label("Nickname");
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
        if ui.small_button("Refresh devices").clicked() {
            self.refresh_devices();
        }
        if was_input != self.prefs.input {
            self.status("Input selection will apply to the next recording");
        }
        ui.add(egui::Slider::new(&mut self.prefs.mic_gain, 0.0..=3.0).text("Microphone gain"));
        ui.add(
            egui::Slider::new(&mut self.prefs.preroll, 0.0..=5.0)
                .text("ADR pre-roll")
                .suffix(" s"),
        );
        ui.add(egui::Slider::new(&mut self.prefs.adr_volume, 0.0..=1.0).text("ADR cue volume"));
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
            ui.checkbox(&mut noise.enabled, "RNNoise for my takes");
            ui.add(egui::Slider::new(&mut noise.strength, 0.0..=1.0).text("Strength"));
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
            if ui.button("Apply scene voice settings").clicked() {
                self.edit_scene(|scene| {
                    scene.noise_reduction.actors.insert(actor.clone(), noise);
                    scene.take_latency.insert(actor, delay);
                    Ok(())
                });
            }
        }
        ui.separator();
        ui.label(format!("Workspace\n{}", self.store.root().display()));
        if ui.button("Save preferences").clicked() {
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
                    .unwrap_or("Choose a preset"),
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
                            if ui.small_button("Remove").clicked() {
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
                                    .text("Semitones"),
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
                                        .text("Dry / wet"),
                                );
                                if effect.kind == EffectKind::Echo {
                                    ui.add(
                                        egui::Slider::new(
                                            effect.parameters.delay.get_or_insert(0.22),
                                            0.03..=0.8,
                                        )
                                        .text("Delay")
                                        .suffix(" s"),
                                    );
                                    ui.add(
                                        egui::Slider::new(
                                            effect.parameters.feedback.get_or_insert(0.35),
                                            0.0..=0.7,
                                        )
                                        .text("Feedback"),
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
                .add_enabled(draft.effects.len() < 8, egui::Button::new("Add effect"))
                .clicked()
            {
                draft.effects.push(Effect::new(self.effect_add));
            }
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Apply chain").clicked() {
                self.apply_effects(&draft, false);
                self.window = Window::None;
            }
            if ui
                .add_enabled(draft.preset.is_some(), egui::Button::new("Link preset"))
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
                && ui.button("Preview chain").clicked()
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
                        .hint_text("Preset name")
                        .char_limit(80),
                );
                if ui.button("Save preset").clicked() && !draft.author_name.trim().is_empty() {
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
                    && ui.small_button("Update linked preset").clicked()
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
