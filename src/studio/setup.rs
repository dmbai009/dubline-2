//! The audio setup: microphone and output, level and gain, a test recording checked for
//! clipping and background noise, noise reduction heard before and after, and an optional
//! measurement of the recording latency. Offered once on entering a room, run again from
//! Settings → Audio and from the guest screen.
//!
//! The test recording lives in `audio-check` of the data folder, outside the project
//! storage, and is deleted when the setup closes: it never reaches a scene.
use super::layout::bold;
use super::widgets::{CssButton, Kind, rgb, select};
use super::*;
use crate::soundcheck::{self as check, Analysis, Devices, Finding, GainAdvice, GainSuggestion, Latency, Listening, Playing, Verdict};
use egui::{Align, Align2, CornerRadius, Layout};

/// Raised when the setup changes enough to be offered again to those who finished or
/// declined it.
pub(super) const SETUP_VERSION: u32 = 1;
/// The folder of test recordings inside the data folder.
const FOLDER: &str = "audio-check";

/// What the setup chose, kept between visits.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct SetupPrefs {
    /// The setup version finished last (0: never).
    pub completed: u32,
    /// The setup version skipped, or declined with "Don't ask again".
    pub skipped: u32,
    /// The voice settings chosen in the setup. Noise reduction and the delay correction
    /// belong to each scene; these are given to scenes that have none for this person yet.
    pub voice: Option<VoiceDefaults>,
}

impl SetupPrefs {
    /// Whether entering a room offers the setup.
    pub(super) fn should_offer(&self) -> bool {
        self.completed < SETUP_VERSION && self.skipped < SETUP_VERSION
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct VoiceDefaults {
    pub noise: model::NoiseSetting,
    /// The recording delay correction in milliseconds, when the setup set one.
    pub latency: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Devices,
    Level,
    Record,
    Check,
    Noise,
    Latency,
    Summary,
}

const STEPS: [Step; 7] = [Step::Devices, Step::Level, Step::Record, Step::Check, Step::Noise, Step::Latency, Step::Summary];

impl Step {
    fn index(self) -> usize {
        STEPS.iter().position(|step| *step == self).unwrap_or_default()
    }

    fn title(self) -> &'static str {
        match self {
            Step::Devices => "soundSetup.devices.title",
            Step::Level => "soundSetup.level.title",
            Step::Record => "soundSetup.record.title",
            Step::Check => "soundSetup.check.title",
            Step::Noise => "soundSetup.noise.title",
            Step::Latency => "soundSetup.latency.title",
            Step::Summary => "soundSetup.summary.title",
        }
    }
}

/// What the setup has saved so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Saved {
    pub devices: bool,
    pub gain: bool,
    pub noise: bool,
    pub latency: bool,
}

/// The steps without any device: where the setup is and what it saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Flow {
    pub step: Step,
    pub saved: Saved,
}

impl Flow {
    pub(super) fn new() -> Self {
        Self { step: Step::Devices, saved: Saved::default() }
    }

    /// Forward. The checks and noise reduction need the test recording; without one the
    /// setup goes on to the latency.
    pub(super) fn next(&mut self, recorded: bool) {
        self.step = match self.step {
            Step::Devices => Step::Level,
            Step::Level => Step::Record,
            Step::Record if recorded => Step::Check,
            Step::Record => Step::Latency,
            Step::Check => Step::Noise,
            Step::Noise => Step::Latency,
            Step::Latency | Step::Summary => Step::Summary,
        };
    }

    pub(super) fn back(&mut self, recorded: bool) {
        self.step = match self.step {
            Step::Devices | Step::Level => Step::Devices,
            Step::Record => Step::Level,
            Step::Check => Step::Record,
            Step::Noise => Step::Check,
            Step::Latency if recorded => Step::Noise,
            Step::Latency => Step::Record,
            Step::Summary => Step::Latency,
        };
    }

    /// The test recording and the latency can be left out.
    pub(super) fn optional(&self) -> bool {
        matches!(self.step, Step::Record | Step::Latency)
    }

    /// Leaves out an optional step (with the steps that need it).
    pub(super) fn skip(&mut self) {
        self.step = match self.step {
            Step::Record => Step::Latency,
            Step::Latency => Step::Summary,
            step => step,
        };
    }
}

/// How the setup closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Close {
    /// Closed before the end: offered again on the next room entry.
    Later,
    /// "Skip setup" or "Don't ask again": not offered again until the setup changes.
    Skip,
    Finish,
}

impl SetupPrefs {
    pub(super) fn close(&mut self, close: Close) {
        match close {
            Close::Later => {}
            Close::Skip => self.skipped = SETUP_VERSION,
            Close::Finish => self.completed = SETUP_VERSION,
        }
    }
}

/// What a button of the setup asks the studio to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Next,
    Back,
    SkipStep,
    Close(Close),
}

struct Mic {
    input: Box<dyn Listening>,
    /// Samples heard since it opened.
    heard: u64,
}

#[derive(Default)]
struct Meter {
    peak: f32,
    rms: f32,
    hold: f32,
    hold_until: Option<Instant>,
}

struct Suggesting {
    peaks: Vec<f32>,
    pending: Vec<f32>,
    heard: f64,
}

struct Capture {
    samples: Vec<f32>,
    stop: bool,
}

/// The test recording, as a take would hold it.
pub(super) struct TestTake {
    pub path: PathBuf,
    samples: Vec<f32>,
    rate: u32,
    pub analysis: Analysis,
    wave: Vec<f32>,
}

struct Measuring {
    samples: Vec<f32>,
    rate: u32,
    emitted: Vec<f64>,
    until: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sound {
    Tone,
    Original,
    Processed,
    Clicks,
}

pub(super) struct Wizard {
    pub flow: Flow,
    devices: Box<dyn Devices>,
    folder: PathBuf,
    inputs: Vec<String>,
    outputs: Vec<String>,
    pub input: String,
    pub output: String,
    pub gain: f32,
    pub noise: model::NoiseSetting,
    /// The delay correction in milliseconds.
    pub delay: f64,
    mic: Option<Mic>,
    mic_error: Option<String>,
    meter: Meter,
    suggesting: Option<Suggesting>,
    suggestion: Option<GainSuggestion>,
    capture: Option<Capture>,
    pub take: Option<TestTake>,
    sound: Option<(Sound, Box<dyn Playing>)>,
    looping: bool,
    sound_error: Option<String>,
    original: Option<Mixer>,
    processed: Option<(f32, Mixer)>,
    measuring: Option<Measuring>,
    pub latency: Option<Latency>,
}

impl Wizard {
    pub(super) fn new(devices: Box<dyn Devices>, folder: PathBuf, prefs: &Preferences, noise: model::NoiseSetting, delay: f64) -> Self {
        Self {
            flow: Flow::new(),
            inputs: devices.inputs(),
            outputs: devices.outputs(),
            devices,
            folder,
            input: prefs.input.clone(),
            output: prefs.output.clone(),
            gain: prefs.mic_gain.clamp(check::GAIN_MIN, check::GAIN_MAX),
            noise,
            delay,
            mic: None,
            mic_error: None,
            meter: Meter::default(),
            suggesting: None,
            suggestion: None,
            capture: None,
            take: None,
            sound: None,
            looping: false,
            sound_error: None,
            original: None,
            processed: None,
            measuring: None,
            latency: None,
        }
    }

    pub(super) fn recorded(&self) -> bool {
        self.take.is_some()
    }

    fn wants_mic(&self) -> bool {
        matches!(self.flow.step, Step::Devices | Step::Level | Step::Latency) || self.capture.is_some() || self.measuring.is_some()
    }

    /// Whether the setup records or plays now.
    pub(super) fn busy(&self) -> bool {
        self.capture.is_some() || self.measuring.is_some() || self.suggesting.is_some()
    }

    /// Lets the devices go (the window hid); they open again when needed.
    pub(super) fn release(&mut self) {
        self.mic = None;
        self.capture = None;
        self.measuring = None;
        self.suggesting = None;
        self.sound = None;
    }

    /// Stops what belongs to the step being left.
    pub(super) fn leave_step(&mut self) {
        self.sound = None;
        self.looping = false;
        self.suggesting = None;
        self.measuring = None;
    }

    /// One frame: reads the microphone and follows what plays. True while something
    /// moves, so that the window keeps drawing.
    pub(super) fn tick(&mut self) -> bool {
        if !self.wants_mic() {
            self.mic = None;
        } else if self.mic.is_none() && self.mic_error.is_none() {
            match self.devices.listen(&self.input) {
                Ok(input) => self.mic = Some(Mic { input, heard: 0 }),
                Err(error) => self.microphone_failed(format!("{error:#}")),
            }
        }
        if self.mic.as_ref().is_some_and(|mic| mic.input.failed()) {
            self.microphone_failed("The microphone stopped responding".into());
        }
        if let Some(mic) = &mut self.mic {
            let rate = mic.input.rate();
            let samples = mic.input.drain();
            mic.heard += samples.len() as u64;
            self.meter.update(&samples, self.gain);
            if let Some(suggesting) = &mut self.suggesting {
                suggesting.pending.extend_from_slice(&samples);
                let block = (rate as usize / 20).max(1);
                while suggesting.pending.len() >= block {
                    let rest = suggesting.pending.split_off(block);
                    suggesting.peaks.push(check::level(&suggesting.pending).peak);
                    suggesting.pending = rest;
                    suggesting.heard += 0.05;
                }
                if suggesting.heard >= check::SUGGEST_SECONDS {
                    self.suggestion = Some(check::suggest_gain(&suggesting.peaks, self.gain));
                    self.suggesting = None;
                }
            }
            if let Some(capture) = &mut self.capture {
                let room = (check::RECORD_SECONDS * f64::from(rate)) as usize;
                capture.samples.extend_from_slice(&samples[..samples.len().min(room.saturating_sub(capture.samples.len()))]);
                if capture.samples.len() >= room || capture.stop {
                    let raw = std::mem::take(&mut capture.samples);
                    self.capture = None;
                    self.finish_take(raw, rate);
                }
            }
            if let Some(measuring) = &mut self.measuring {
                measuring.samples.extend_from_slice(&samples);
                if measuring.samples.len() as f64 >= measuring.until * f64::from(measuring.rate) {
                    let result = check::estimate_latency(&measuring.samples, measuring.rate, &measuring.emitted);
                    if let Latency::Measured { ms, .. } = result {
                        self.delay = ms.round().clamp(-1000.0, 1000.0);
                    }
                    self.latency = Some(result);
                    self.measuring = None;
                }
            }
        }
        if let Some((sound, playing)) = &self.sound {
            let sound = *sound;
            if let Some(error) = playing.error() {
                self.sound_error = Some(error);
                self.sound = None;
            } else if playing.done() {
                self.sound = None;
                if self.looping && matches!(sound, Sound::Original | Sound::Processed) {
                    self.play(sound);
                }
            }
        }
        self.mic.is_some() || self.sound.is_some()
    }

    /// Explains the problem and ends what needed the microphone, so that the steps can go on.
    fn microphone_failed(&mut self, error: String) {
        self.mic = None;
        self.mic_error = Some(error);
        self.capture = None;
        self.measuring = None;
        self.suggesting = None;
    }

    fn finish_take(&mut self, raw: Vec<f32>, rate: u32) {
        let samples = check::with_gain(&raw, self.gain);
        let analysis = check::analyze(&samples, rate, check::QUIET_SECONDS);
        let wave = check::envelope(&samples, 300);
        self.discard_take();
        let path = self.folder.join(format!("check-{}.wav", Uuid::new_v4().simple()));
        let written = fs::create_dir_all(&self.folder).map_err(anyhow::Error::from).and_then(|()| check::write_wav(&path, &samples, rate));
        if let Err(error) = written {
            self.sound_error = Some(format!("{error:#}"));
            return;
        }
        // Noise reduction is suggested where the room needs it.
        if check::recommends_noise_reduction(&analysis) && !self.noise.enabled {
            self.noise.enabled = true;
        }
        self.take = Some(TestTake { path, samples, rate, analysis, wave });
    }

    fn discard_take(&mut self) {
        self.sound = None;
        self.original = None;
        self.processed = None;
        if let Some(take) = self.take.take() {
            let _ = fs::remove_file(&take.path);
        }
    }

    fn start_recording(&mut self) {
        self.sound = None;
        if let Some(mic) = &mut self.mic {
            // What was heard before the button counts for nothing.
            mic.heard += mic.input.drain().len() as u64;
        }
        self.capture = Some(Capture { samples: Vec::new(), stop: false });
    }

    fn start_suggesting(&mut self) {
        self.suggestion = None;
        if let Some(mic) = &mut self.mic {
            mic.heard += mic.input.drain().len() as u64;
        }
        self.suggesting = Some(Suggesting { peaks: Vec::new(), pending: Vec::new(), heard: 0.0 });
    }

    fn measure(&mut self) {
        self.sound = None;
        self.latency = None;
        let Some(mic) = &mut self.mic else { return };
        let Some(first) = mic.input.first_frame() else {
            self.sound_error = Some("The microphone is not ready yet".into());
            return;
        };
        mic.heard += mic.input.drain().len() as u64;
        let rate = mic.input.rate();
        let clicks = check::clicks(check::amplitude(-10.0));
        let mixer = match Mixer::samples(clicks.samples) {
            Ok(mixer) => mixer,
            Err(error) => {
                self.sound_error = Some(format!("{error:#}"));
                return;
            }
        };
        match self.devices.play(&self.output, mixer) {
            Ok(playing) => {
                // The clicks start now on the output clock; the samples read from here on
                // start `heard` samples after the microphone's first.
                let start = Instant::now().saturating_duration_since(first).as_secs_f64() - mic.heard as f64 / f64::from(rate);
                let emitted = clicks.at.iter().map(|at| start + at).collect();
                self.measuring = Some(Measuring { samples: Vec::new(), rate, emitted, until: start + clicks.length + 0.3 });
                self.sound = Some((Sound::Clicks, playing));
            }
            Err(error) => self.sound_error = Some(format!("{error:#}")),
        }
    }

    fn play(&mut self, sound: Sound) {
        self.sound = None;
        self.sound_error = None;
        let mixer = match sound {
            Sound::Tone => Mixer::samples(check::test_tone()),
            Sound::Original => self.original_mixer(),
            Sound::Processed => self.processed_mixer(),
            Sound::Clicks => return,
        };
        match mixer.and_then(|mixer| self.devices.play(&self.output, mixer)) {
            Ok(playing) => self.sound = Some((sound, playing)),
            Err(error) => self.sound_error = Some(format!("{error:#}")),
        }
    }

    fn original_mixer(&mut self) -> Result<Mixer> {
        if let Some(mixer) = &self.original {
            return Ok(mixer.clone());
        }
        let take = self.take.as_ref().context("No test recording")?;
        let mixer = Mixer::reference(&take.path, 0.0)?;
        self.original = Some(mixer.clone());
        Ok(mixer)
    }

    /// The test recording through the same noise reduction as takes.
    fn processed_mixer(&mut self) -> Result<Mixer> {
        let strength = self.noise.strength;
        if let Some((done, mixer)) = &self.processed
            && *done == strength
        {
            return Ok(mixer.clone());
        }
        let take = self.take.as_ref().context("No test recording")?;
        let mut frames = Vec::new();
        audio::decode(&take.path, |frame| {
            frames.push(frame);
            Ok(())
        })?;
        audio::denoise(&mut frames, strength);
        let mixer = Mixer::samples(frames)?;
        self.processed = Some((strength, mixer.clone()));
        Ok(mixer)
    }
}

impl Meter {
    fn update(&mut self, raw: &[f32], gain: f32) {
        let now = Instant::now();
        let level = check::level(&check::with_gain(raw, gain));
        // Falls back smoothly between frames; rises at once.
        self.peak = level.peak.max(self.peak * 0.86);
        self.rms = if raw.is_empty() { self.rms * 0.9 } else { level.rms.max(self.rms * 0.8) };
        let expired = self.hold_until.is_none_or(|until| now >= until);
        if level.peak >= self.hold || expired {
            self.hold = level.peak;
            self.hold_until = Some(now + Duration::from_millis(1500));
        }
    }
}

/// The setup's place in the studio.
#[derive(Default)]
pub(super) struct SetupState {
    pub wizard: Option<Box<Wizard>>,
    /// A room was entered: the setup waits to be offered.
    pub offer: bool,
    /// "Later" was answered in this run.
    later: bool,
    /// Scenes given the voice defaults in this run.
    filled: BTreeSet<String>,
    /// The devices of the next setup in tests.
    #[cfg(test)]
    pub test_devices: crate::soundcheck::fake::Fake,
}

impl SetupState {
    /// Lets the devices go while the window is hidden.
    pub(super) fn release(&mut self) {
        if let Some(wizard) = &mut self.wizard {
            wizard.release();
        }
    }
}

/// Deletes test recordings a crash left behind.
pub(super) fn clean_leftovers(data: &Path) {
    let _ = fs::remove_dir_all(data.join(FOLDER));
}

/// Where test recordings go: the data folder, never inside the project storage.
fn folder(data: &Path, store: &Path) -> PathBuf {
    let folder = data.join(FOLDER);
    let inside = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    if inside(&folder).starts_with(inside(store)) {
        std::env::temp_dir().join(format!("dubline-{FOLDER}-{}", std::process::id()))
    } else {
        folder
    }
}

impl Studio {
    fn setup_devices(&self) -> Box<dyn Devices> {
        #[cfg(test)]
        return Box::new(self.setup.test_devices.clone());
        #[cfg(not(test))]
        Box::new(check::System)
    }

    /// The scene's noise reduction and delay correction for this person, or the setup's. A
    /// guest's own choices still on their way to the host count already.
    fn voice_now(&self) -> (model::NoiseSetting, f64) {
        let name = &self.prefs.name;
        let defaults = self.prefs.audio_setup.voice.clone().unwrap_or_default();
        let in_scene = !self.launching;
        self.with_newest(|scene| {
            let noise = scene.noise_reduction.actors.get(name).filter(|_| in_scene).cloned().unwrap_or(defaults.noise);
            let delay = scene.take_latency.get(name).filter(|_| in_scene).copied().or(defaults.latency).unwrap_or(0.0);
            (noise, delay)
        })
    }

    /// Opens the audio setup at its first step.
    pub(super) fn open_audio_setup(&mut self) {
        if self.recording.is_some() {
            self.overlays.toast(self.prefs.locale.tr("soundSetup.busy"));
            return;
        }
        // The setup records and plays on its own.
        self.stop();
        if self.window == Window::Settings {
            self.window = Window::None;
        }
        self.setup.offer = false;
        let (noise, delay) = self.voice_now();
        let folder = folder(&self.data_dir, self.store.root());
        self.setup.wizard = Some(Box::new(Wizard::new(self.setup_devices(), folder, &self.prefs, noise, delay)));
    }

    /// A room was entered: offers the setup unless it was done, declined or put off.
    pub(super) fn entered_room(&mut self, guest: bool) {
        if guest {
            let invite = self.invite_input.trim().to_owned();
            if entry::is_invitation(&invite) && self.prefs.start.last_invite != invite {
                self.prefs.start.last_invite = invite;
                let _ = self.save_prefs();
            }
        }
        if self.prefs.audio_setup.should_offer() && !self.setup.later && self.setup.wizard.is_none() {
            self.setup.offer = true;
        }
    }

    /// Closes the setup, deleting its test recording.
    pub(super) fn close_audio_setup(&mut self, close: Close) {
        if let Some(mut wizard) = self.setup.wizard.take() {
            wizard.release();
            wizard.discard_take();
            let _ = fs::remove_dir_all(&wizard.folder);
        }
        self.prefs.audio_setup.close(close);
        if close != Close::Later {
            self.setup.offer = false;
        }
        self.persist_choice();
    }

    fn persist_choice(&mut self) {
        if let Err(error) = self.save_prefs() {
            self.failure(error);
        }
    }

    /// Saves what the step being left chose.
    fn commit_step(&mut self) {
        let Some(wizard) = self.setup.wizard.as_mut() else { return };
        let step = wizard.flow.step;
        match step {
            Step::Devices => {
                wizard.flow.saved.devices = true;
                let (input, output) = (wizard.input.clone(), wizard.output.clone());
                if output != self.prefs.output {
                    self.invalidate_mix();
                }
                self.prefs.input = input;
                self.prefs.output = output;
            }
            Step::Level => {
                wizard.flow.saved.gain = true;
                self.prefs.mic_gain = wizard.gain;
            }
            Step::Noise => {
                wizard.flow.saved.noise = true;
                let noise = wizard.noise.clone();
                self.prefs.audio_setup.voice.get_or_insert_with(VoiceDefaults::default).noise = noise.clone();
                self.apply_voice(Some(noise), None);
            }
            Step::Latency => {
                wizard.flow.saved.latency = true;
                let delay = wizard.delay;
                self.prefs.audio_setup.voice.get_or_insert_with(VoiceDefaults::default).latency = Some(delay);
                self.apply_voice(None, Some(delay));
            }
            Step::Record | Step::Check | Step::Summary => {}
        }
        self.persist_choice();
    }

    /// Gives the open scene what a step chose, through the same edit as Settings. That edit
    /// always carries both values: the other one stays as the scene has it.
    fn apply_voice(&mut self, noise: Option<model::NoiseSetting>, delay: Option<f64>) {
        if self.launching {
            return;
        }
        let (scene_noise, scene_delay) = self.voice_now();
        self.setup.filled.insert(self.voice_key());
        self.edit_room(Edit::ActorAudio { noise: noise.unwrap_or(scene_noise), delay: delay.unwrap_or(scene_delay) });
    }

    /// The open scene, as the voice defaults remember it.
    pub(super) fn voice_key(&self) -> String {
        if self.guest() {
            format!("room {} {}", self.invite_input.trim(), self.room_sessions.1.as_deref().unwrap_or_default())
        } else {
            format!("scene {}", self.prefs.active_scene.as_deref().unwrap_or_default())
        }
    }

    /// A scene without noise reduction or delay correction for this person gets the ones
    /// chosen in the setup, once per visit.
    fn fill_voice_defaults(&mut self) {
        if self.launching || self.prefs.audio_setup.voice.is_none() || self.recording.is_some() {
            return;
        }
        let key = self.voice_key();
        if self.setup.filled.contains(&key) {
            return;
        }
        self.setup.filled.insert(key);
        let name = &self.prefs.name;
        if self.scene.noise_reduction.actors.contains_key(name) || self.scene.take_latency.contains_key(name) {
            return;
        }
        let voice = self.prefs.audio_setup.voice.clone().unwrap_or_default();
        self.edit_room(Edit::ActorAudio { noise: voice.noise, delay: voice.latency.unwrap_or(0.0) });
    }

    /// The setup and its offer, every frame.
    pub(super) fn audio_setup_frame(&mut self, ctx: &Context) {
        self.fill_voice_defaults();
        if self.background.hidden {
            self.setup.release();
            return;
        }
        if self.setup.wizard.is_some() {
            self.audio_setup_dialog(ctx);
        } else if self.setup.offer {
            self.audio_setup_offer(ctx);
        }
    }

    fn offer_allowed(&self) -> bool {
        !self.launching
            && self.recording.is_none()
            && !self.watching()
            && self.consent.is_none()
            && self.prompt.is_none()
            && !self.removed
            && self.window == Window::None
    }

    /// "Set up your sound?" in a corner, never over a recording or a screening.
    fn audio_setup_offer(&mut self, ctx: &Context) {
        if !self.offer_allowed() {
            return;
        }
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let mut answer = None;
        egui::Area::new(egui::Id::unique("sound-setup-offer"))
            .order(egui::Order::Foreground)
            .anchor(Align2::LEFT_BOTTOM, Vec2::new(18.0, -18.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(if palette.light { palette.panel } else { rgb(0x191329) })
                    .stroke(Stroke::new(1.0, palette.accent.gamma_multiply(0.65)))
                    .corner_radius(12)
                    .inner_margin(14)
                    .shadow(egui::Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(115) })
                    .show(ui, |ui| {
                        ui.set_width(360.0);
                        ui.horizontal_top(|ui| {
                            ui.label(RichText::new("🎧").size(22.0));
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 5.0;
                                ui.label(RichText::new(lang.tr("soundSetup.offer.title")).font(bold(14.0)).color(palette.text));
                                ui.add(egui::Label::new(RichText::new(lang.tr("soundSetup.offer.body")).size(12.0).color(palette.secondary)).wrap());
                                ui.add_space(2.0);
                                ui.horizontal_wrapped(|ui| {
                                    if ui.add(CssButton::new(Kind::Accent, lang.tr("soundSetup.offer.start")).padding(12.0, 6.0).size(12.0)).clicked() {
                                        answer = Some(0);
                                    }
                                    if ui.add(CssButton::new(Kind::Outline, lang.tr("soundSetup.offer.later")).padding(10.0, 6.0).size(12.0)).clicked() {
                                        answer = Some(1);
                                    }
                                    if ui.add(CssButton::new(Kind::Plain, lang.tr("soundSetup.offer.never")).size(12.0).color(palette.secondary)).clicked() {
                                        answer = Some(2);
                                    }
                                });
                            });
                        });
                    });
            });
        match answer {
            Some(0) => self.open_audio_setup(),
            Some(1) => {
                self.setup.offer = false;
                self.setup.later = true;
            }
            Some(_) => {
                self.setup.offer = false;
                self.prefs.audio_setup.close(Close::Skip);
                self.persist_choice();
            }
            None => {}
        }
    }

    /// Settings → Audio: run the setup again.
    pub(super) fn audio_setup_card(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = Palette::of(ui.ctx());
        egui::Frame::new()
            .fill(palette.raised)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(10)
            .inner_margin(14)
            .show(ui, |ui| {
                ui.set_width((ui.available_width()).max(1.0));
                ui.horizontal(|ui| {
                    ui.label(RichText::new("🎧").size(20.0));
                    ui.vertical(|ui| {
                        ui.label(RichText::new(lang.tr("soundSetup.title")).strong().color(palette.text));
                        let state = if self.prefs.audio_setup.completed >= SETUP_VERSION { "soundSetup.settings.done" } else { "soundSetup.settings.help" };
                        ui.add(egui::Label::new(RichText::new(lang.tr(state)).color(palette.secondary)).wrap());
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add_enabled(self.recording.is_none(), CssButton::new(Kind::Accent, lang.tr("soundSetup.run"))).clicked() {
                            self.open_audio_setup();
                        }
                    });
                });
            });
    }

    fn audio_setup_dialog(&mut self, ctx: &Context) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let Some(mut wizard) = self.setup.wizard.take() else { return };
        // A screening or another sound of the studio would play over the setup's.
        if self.transport.playing() && wizard.busy() {
            self.stop();
        }
        if wizard.tick() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        let screen = ctx.content_rect();
        let width = 640.0f32.min(screen.width() - 84.0).max(260.0);
        let height = (screen.height() * 0.86 - 190.0).max(160.0);
        let mut action = None;
        egui::Modal::new(egui::Id::unique("sound-setup"))
            .backdrop_color(Color32::from_black_alpha(177))
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(14)
                    .inner_margin(23)
                    .shadow(egui::Shadow { offset: [0, 12], blur: 30, spread: 0, color: Color32::from_black_alpha(92) }),
            )
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                ui.spacing_mut().interact_size.y = 29.0;
                let step = wizard.flow.step;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(lang.tr("soundSetup.title")).size(18.0).strong().color(palette.text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(egui::Button::new(RichText::new("×").size(23.0).color(palette.secondary)).frame(false))
                            .on_hover_text(lang.tr("soundSetup.closeHelp"))
                            .clicked()
                        {
                            action = Some(Action::Close(Close::Later));
                        }
                    });
                });
                progress_dots(ui, &palette, step);
                ui.label(
                    RichText::new(format!("{} · {}", lang.tf("soundSetup.stepOf", &[("n", &(step.index() + 1)), ("total", &STEPS.len())]), lang.tr(step.title())))
                        .font(bold(15.0))
                        .color(palette.text),
                );
                egui::ScrollArea::vertical().id_salt("sound-setup-body").max_height(height).auto_shrink([false, true]).show(ui, |ui| {
                    egui::Frame::new().inner_margin(egui::Margin { right: 12, ..egui::Margin::ZERO }).show(ui, |ui| {
                        // Steps of different length keep the dialog in place.
                        ui.set_min_height(height.min(380.0));
                        ui.spacing_mut().item_spacing.y = 10.0;
                        match step {
                            Step::Devices => wizard.devices_step(ui, lang, &palette),
                            Step::Level => wizard.level_step(ui, lang, &palette),
                            Step::Record => wizard.record_step(ui, lang, &palette),
                            Step::Check => wizard.check_step(ui, lang, &palette),
                            Step::Noise => wizard.noise_step(ui, lang, &palette),
                            Step::Latency => wizard.latency_step(ui, lang, &palette),
                            Step::Summary => wizard.summary_step(ui, lang, &palette),
                        }
                        if let Some(error) = &wizard.sound_error {
                            ui.add(egui::Label::new(RichText::new(lang.tf("soundSetup.soundError", &[("message", error)])).size(12.0).color(palette.danger)).wrap());
                        }
                    });
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if step != Step::Summary
                        && ui.add(CssButton::new(Kind::Plain, lang.tr("soundSetup.skipAll")).size(13.0).color(palette.secondary)).on_hover_text(lang.tr("soundSetup.skipAllHelp")).clicked()
                    {
                        action = Some(Action::Close(Close::Skip));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let busy = wizard.busy();
                        let (label, next) = if step == Step::Summary {
                            (lang.tr("soundSetup.finish"), Action::Close(Close::Finish))
                        } else {
                            (lang.tr("soundSetup.next"), Action::Next)
                        };
                        let ready = !busy && (step != Step::Record || wizard.recorded());
                        if ui.add_enabled(ready, CssButton::new(Kind::Accent, label).padding(18.0, 8.0)).clicked() {
                            action = Some(next);
                        }
                        if step != Step::Devices && ui.add_enabled(!busy, CssButton::new(Kind::Outline, lang.tr("soundSetup.back")).padding(14.0, 8.0)).clicked() {
                            action = Some(Action::Back);
                        }
                        if wizard.flow.optional() && ui.add_enabled(!busy, CssButton::new(Kind::Outline, lang.tr("soundSetup.skipStep")).padding(14.0, 8.0)).clicked() {
                            action = Some(Action::SkipStep);
                        }
                    });
                });
            });
        if action.is_none() && ctx.input(|input| input.key_pressed(egui::Key::Escape)) && !wizard.busy() {
            action = Some(Action::Close(Close::Later));
        }
        self.setup.wizard = Some(wizard);
        if let Some(action) = action {
            self.audio_setup_action(action);
        }
    }

    /// Carries out a button of the setup.
    pub(super) fn audio_setup_action(&mut self, action: Action) {
        match action {
            Action::Close(close) => self.close_audio_setup(close),
            Action::Next => {
                self.commit_step();
                if let Some(wizard) = &mut self.setup.wizard {
                    wizard.leave_step();
                    let recorded = wizard.recorded();
                    wizard.flow.next(recorded);
                }
            }
            Action::Back => {
                if let Some(wizard) = &mut self.setup.wizard {
                    wizard.leave_step();
                    let recorded = wizard.recorded();
                    wizard.flow.back(recorded);
                }
            }
            Action::SkipStep => {
                if let Some(wizard) = &mut self.setup.wizard {
                    wizard.leave_step();
                    wizard.flow.skip();
                }
            }
        }
    }
}

fn progress_dots(ui: &mut Ui, palette: &Palette, step: Step) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 12.0), Sense::hover());
    let gap = 18.0;
    let left = rect.left() + 5.0;
    for (index, _) in STEPS.iter().enumerate() {
        let center = Pos2::new(left + index as f32 * gap, rect.center().y);
        let current = index == step.index();
        if index > 0 {
            let color = if index <= step.index() { palette.accent } else { palette.border_strong };
            ui.painter().line_segment([center - Vec2::new(gap - 5.0, 0.0), center - Vec2::new(5.0, 0.0)], Stroke::new(1.5, color));
        }
        if index < step.index() {
            ui.painter().circle_filled(center, 4.0, palette.accent);
        } else if current {
            ui.painter().circle(center, 5.0, palette.accent, Stroke::new(2.0, palette.accent_text));
        } else {
            ui.painter().circle_stroke(center, 4.0, Stroke::new(1.5, palette.border_strong));
        }
    }
}

fn lead(ui: &mut Ui, palette: &Palette, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(13.0).color(palette.secondary)).wrap());
}

fn panel<R>(ui: &mut Ui, palette: &Palette, body: impl FnOnce(&mut Ui) -> R) -> R {
    let width = ui.available_width();
    egui::Frame::new()
        .fill(palette.raised)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(10)
        .inner_margin(14)
        .show(ui, |ui| {
            ui.set_width((width - 30.0).max(1.0));
            ui.spacing_mut().item_spacing.y = 8.0;
            body(ui)
        })
        .inner
}

/// A level in dBFS as the meter reads it; silence is −∞.
fn db_text(db: f32) -> String {
    if db <= -99.0 { "−∞".to_owned() } else { format!("{:.0}", db).replace('-', "−") }
}

/// x of a level on a meter of −60…0 dBFS.
fn meter_x(rect: Rect, db: f32) -> f32 {
    rect.left() + rect.width() * ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// A level meter: RMS bar, peak bar, the held peak and the target zone of −12…−6 dBFS.
fn meter(ui: &mut Ui, palette: &Palette, lang: Locale, peak: f32, rms: f32, hold: f32, scale: bool) {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::hover());
    let (peak_db, rms_db, hold_db) = (check::db(peak), check::db(rms), check::db(hold));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ProgressIndicator, true, lang.tf("soundSetup.level.reading", &[("peak", &db_text(peak_db)), ("rms", &db_text(rms_db))])));
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), palette.control);
    let zone = Rect::from_x_y_ranges(meter_x(rect, check::TARGET_LOW)..=meter_x(rect, check::TARGET_HIGH), rect.y_range());
    painter.rect_filled(zone, CornerRadius::ZERO, palette.success.gamma_multiply(0.28));
    let bar = |db: f32, color: Color32, inset: f32| {
        let right = meter_x(rect, db);
        if right > rect.left() + 1.0 {
            painter.rect_filled(Rect::from_min_max(rect.min + Vec2::new(0.0, inset), Pos2::new(right, rect.bottom() - inset)), CornerRadius::same(5), color);
        }
    };
    let hot = if peak_db > -1.0 { palette.danger } else if peak_db > check::TARGET_HIGH { palette.warning } else { palette.accent };
    bar(peak_db, hot.gamma_multiply(0.45), 0.0);
    bar(rms_db, hot, 5.0);
    if hold_db > -60.0 {
        let x = meter_x(rect, hold_db);
        painter.line_segment([Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())], Stroke::new(2.0, if hold_db > -1.0 { palette.danger } else { palette.text }));
    }
    if scale {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 12.0), Sense::hover());
        for db in [-60.0, -48.0, -36.0, -24.0, -12.0, -6.0, 0.0] {
            let x = meter_x(rect, db);
            let align = if db == -60.0 { Align2::LEFT_TOP } else if db == 0.0 { Align2::RIGHT_TOP } else { Align2::CENTER_TOP };
            ui.painter().text(Pos2::new(x, rect.top()), align, db_text(db), FontId::proportional(10.0), palette.secondary);
        }
    }
}

/// The test recording's waveform; the quiet start is dimmed and clipped columns are red.
fn waveform(ui: &mut Ui, palette: &Palette, take: &TestTake) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 64.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(8), palette.control);
    let columns = take.wave.len().max(1);
    let duration = take.samples.len() as f64 / f64::from(take.rate);
    let quiet = (check::QUIET_SECONDS / duration.max(0.001)).min(1.0) as f32;
    let step = rect.width() / columns as f32;
    for (index, value) in take.wave.iter().enumerate() {
        let x = rect.left() + (index as f32 + 0.5) * step;
        let height = (value * rect.height() * 0.9).max(1.0);
        let color = if *value >= 0.999 {
            palette.danger
        } else if (index as f32 / columns as f32) < quiet {
            palette.secondary.gamma_multiply(0.7)
        } else {
            palette.accent
        };
        painter.line_segment([Pos2::new(x, rect.center().y - height / 2.0), Pos2::new(x, rect.center().y + height / 2.0)], Stroke::new(step.clamp(1.0, 2.0), color));
    }
    let edge = rect.left() + rect.width() * quiet;
    painter.line_segment([Pos2::new(edge, rect.top() + 4.0), Pos2::new(edge, rect.bottom() - 4.0)], Stroke::new(1.0, palette.border_strong));
}

fn device_choice(ui: &mut Ui, lang: Locale, id: &str, label: &str, current: &mut String, devices: &[String]) -> bool {
    let palette = Palette::of(ui.ctx());
    ui.label(RichText::new(label).font(bold(13.0)).color(palette.text));
    let mut options = vec![lang.tr("audio.device.default").to_owned()];
    options.extend(devices.iter().cloned());
    // A saved device that is gone is still named, so the choice is visible.
    let mut index = if current.is_empty() { 0 } else { devices.iter().position(|name| name == current).map_or(usize::MAX, |index| index + 1) };
    if index == usize::MAX {
        options.push(current.clone());
        index = options.len() - 1;
    }
    match select(ui, id, label, index, &options, Some(ui.available_width())) {
        Some(0) => {
            current.clear();
            true
        }
        Some(chosen) => {
            *current = options[chosen].clone();
            true
        }
        None => false,
    }
}

fn verdict_style(palette: &Palette, verdict: Verdict) -> (&'static str, Color32) {
    match verdict {
        Verdict::Good => ("✓", palette.success),
        Verdict::Warning => ("⚠", palette.warning),
        Verdict::Problem => ("✕", palette.danger),
    }
}

/// The text and advice of a finding.
fn finding_text(lang: Locale, finding: Finding, analysis: &Analysis) -> (String, Option<&'static str>) {
    let db = db_text;
    match finding {
        Finding::Clipped => (lang.tf("soundSetup.check.clipped", &[("n", &analysis.clipped)]), Some("soundSetup.check.clippedAdvice")),
        Finding::NearClipping => (lang.tf("soundSetup.check.nearClipping", &[("db", &db(analysis.peak_db))]), Some("soundSetup.check.nearClippingAdvice")),
        Finding::NoClipping => (lang.tf("soundSetup.check.noClipping", &[("db", &db(analysis.peak_db))]), None),
        Finding::NoSpeech => (lang.tr("soundSetup.check.noSpeech").to_owned(), Some("soundSetup.check.noSpeechAdvice")),
        Finding::TooQuiet => (lang.tf("soundSetup.check.tooQuiet", &[("db", &db(analysis.speech_db.unwrap_or(analysis.peak_db)))]), Some("soundSetup.check.tooQuietAdvice")),
        Finding::LevelGood => (lang.tf("soundSetup.check.levelGood", &[("db", &db(analysis.speech_db.unwrap_or(analysis.peak_db)))]), None),
        Finding::Noisy => (lang.tf("soundSetup.check.noisy", &[("db", &db(analysis.noise_db.unwrap_or(-120.0)))]), Some("soundSetup.check.noisyAdvice")),
        Finding::SomeNoise => (lang.tf("soundSetup.check.someNoise", &[("db", &db(analysis.noise_db.unwrap_or(-120.0)))]), Some("soundSetup.check.someNoiseAdvice")),
        Finding::QuietRoom => (lang.tf("soundSetup.check.quietRoom", &[("db", &db(analysis.noise_db.unwrap_or(-120.0)))]), None),
        Finding::LowSnr => (lang.tf("soundSetup.check.lowSnr", &[("db", &db(analysis.snr_db.unwrap_or_default()))]), Some("soundSetup.check.lowSnrAdvice")),
        Finding::GoodSnr => (lang.tf("soundSetup.check.goodSnr", &[("db", &db(analysis.snr_db.unwrap_or_default().min(99.0)))]), None),
    }
}

impl Wizard {
    fn mic_problem(&mut self, ui: &mut Ui, lang: Locale, palette: &Palette) {
        let Some(error) = self.mic_error.clone() else { return };
        egui::Frame::new()
            .fill(palette.danger.gamma_multiply(0.12))
            .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.5)))
            .corner_radius(9)
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(RichText::new(lang.tf("soundSetup.micError", &[("message", &error)])).size(13.0).color(palette.text)).wrap());
                if ui.add(CssButton::new(Kind::Outline, lang.tr("soundSetup.retry")).padding(12.0, 6.0).size(12.0)).clicked() {
                    self.inputs = self.devices.inputs();
                    self.mic_error = None;
                }
            });
    }

    fn live_meter(&mut self, ui: &mut Ui, lang: Locale, palette: &Palette, scale: bool) {
        meter(ui, palette, lang, self.meter.peak, self.meter.rms, self.meter.hold, scale);
    }

    fn devices_step(&mut self, ui: &mut Ui, lang: Locale, palette: &Palette) {
        lead(ui, palette, lang.tr("soundSetup.devices.lead"));
        panel(ui, palette, |ui| {
            if device_choice(ui, lang, "sound-setup-input", lang.tr("audio.device.input"), &mut self.input, &self.inputs) {
                self.mic = None;
                self.mic_error = None;
            }
            ui.label(RichText::new(lang.tr("soundSetup.devices.signal")).size(12.0).color(palette.secondary));
            self.live_meter(ui, lang, palette, false);
            self.mic_problem(ui, lang, palette);
        });
        panel(ui, palette, |ui| {
            device_choice(ui, lang, "sound-setup-output", lang.tr("audio.device.output"), &mut self.output, &self.outputs);
            ui.horizontal_wrapped(|ui| {
                let playing = self.sound.as_ref().is_some_and(|(sound, _)| *sound == Sound::Tone);
                if ui.add_enabled(!playing, CssButton::new(Kind::Play, format!("▶  {}", lang.tr("soundSetup.devices.play"))).padding(14.0, 7.0)).clicked() {
                    self.play(Sound::Tone);
                }
                ui.label(RichText::new(lang.tr("soundSetup.devices.playHelp")).size(12.0).color(palette.secondary));
            });
        });
        if ui.add(CssButton::new(Kind::Outline, lang.tr("settings.refreshDevices"))).clicked() {
            self.inputs = self.devices.inputs();
            self.outputs = self.devices.outputs();
            self.mic = None;
            self.mic_error = None;
        }
    }

    fn level_step(&mut self, ui: &mut Ui, lang: Locale, palette: &Palette) {
        lead(ui, palette, lang.tr("soundSetup.level.lead"));
        panel(ui, palette, |ui| {
            self.live_meter(ui, lang, palette, true);
            ui.label(
                RichText::new(lang.tf("soundSetup.level.reading", &[("peak", &db_text(check::db(self.meter.peak))), ("rms", &db_text(check::db(self.meter.rms)))]))
                    .size(12.0)
                    .color(palette.secondary),
            );
            ui.add(egui::Label::new(RichText::new(lang.tr("soundSetup.level.target")).size(12.0).color(palette.secondary)).wrap());
            self.mic_problem(ui, lang, palette);
        });
        panel(ui, palette, |ui| {
            ui.label(RichText::new(lang.tr("micGain")).strong().color(palette.text));
            ui.horizontal(|ui| {
                ui.spacing_mut().slider_width = (ui.available_width() - 80.0).max(64.0);
                let mut percent = (self.gain * 100.0).round();
                if widgets::slider(ui, &mut percent, (check::GAIN_MIN * 100.0)..=(check::GAIN_MAX * 100.0), 0, "%").changed() {
                    self.gain = percent / 100.0;
                }
            });
            match &self.suggesting {
                Some(suggesting) => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(14.0).color(palette.accent_text));
                        ui.label(RichText::new(lang.tr("soundSetup.level.listening")).size(13.0).color(palette.text));
                    });
                    widgets::progress(ui, ui.available_width(), (suggesting.heard / check::SUGGEST_SECONDS) as f32, None);
                }
                None => {
                    if ui.add_enabled(self.mic.is_some(), CssButton::new(Kind::Outline, lang.tr("soundSetup.level.suggest")).padding(14.0, 7.0)).clicked() {
                        self.start_suggesting();
                    }
                }
            }
            if let Some(suggestion) = self.suggestion {
                let percent = format!("{:.0}", suggestion.gain * 100.0);
                let (text, apply) = match suggestion.advice {
                    GainAdvice::Keep => (lang.tr("soundSetup.level.keep").to_owned(), false),
                    GainAdvice::Raise | GainAdvice::Lower => (lang.tf("soundSetup.level.suggested", &[("gain", &percent)]), true),
                    GainAdvice::TooQuiet => (lang.tf("soundSetup.level.tooQuiet", &[("gain", &percent)]), true),
                    GainAdvice::Clipping => (lang.tf("soundSetup.level.clipping", &[("gain", &percent)]), true),
                    GainAdvice::NoVoice => (lang.tr("soundSetup.level.noVoice").to_owned(), false),
                };
                ui.add(egui::Label::new(RichText::new(text).size(13.0).color(palette.text)).wrap());
                if apply && (suggestion.gain - self.gain).abs() > 0.001 && ui.add(CssButton::new(Kind::Accent, lang.tf("soundSetup.level.apply", &[("gain", &percent)])).padding(12.0, 6.0)).clicked() {
                    self.gain = suggestion.gain;
                }
            }
        });
    }

    fn record_step(&mut self, ui: &mut Ui, lang: Locale, palette: &Palette) {
        lead(ui, palette, lang.tr("soundSetup.record.lead"));
        panel(ui, palette, |ui| {
            ui.label(RichText::new(lang.tr("soundSetup.record.read")).size(12.0).color(palette.secondary));
            ui.add(egui::Label::new(RichText::new(lang.tr("soundSetup.record.sentence")).size(15.0).italics().color(palette.text)).wrap());
        });
        let rate = self.mic.as_ref().map_or(audio::RATE, |mic| mic.input.rate());
        if let Some(capture) = &mut self.capture {
            let seconds = capture.samples.len() as f64 / f64::from(rate);
            panel(ui, palette, |ui| {
                let text = if seconds < check::QUIET_SECONDS {
                    lang.tf("soundSetup.record.quiet", &[("n", &((check::QUIET_SECONDS - seconds).ceil() as u32))])
                } else {
                    lang.tr("soundSetup.record.speak").to_owned()
                };
                ui.horizontal(|ui| {
                    ui.label(RichText::new("●").size(16.0).color(palette.danger));
                    ui.label(RichText::new(text).font(bold(15.0)).color(palette.text));
                });
                widgets::progress(ui, ui.available_width(), (seconds / check::RECORD_SECONDS) as f32, None);
                meter(ui, palette, lang, self.meter.peak, self.meter.rms, self.meter.hold, false);
                let can_stop = seconds >= check::QUIET_SECONDS + 1.0;
                if ui.add_enabled(can_stop, CssButton::new(Kind::Outline, format!("⏹  {}", lang.tr("soundSetup.record.stop"))).padding(14.0, 7.0)).clicked() {
                    capture.stop = true;
                }
            });
        } else {
            let label = if self.take.is_some() { "soundSetup.record.again" } else { "soundSetup.record.start" };
            if ui.add_enabled(self.mic_error.is_none(), CssButton::new(Kind::Record, format!("●  {}", lang.tr(label))).padding(16.0, 8.0)).clicked() {
                self.start_recording();
            }
            self.mic_problem(ui, lang, palette);
            if self.take.is_some() {
                self.take_player(ui, lang, palette);
            }
        }
        ui.add(egui::Label::new(RichText::new(lang.tr("soundSetup.record.private")).size(12.0).color(palette.secondary)).wrap());
    }

    fn take_player(&mut self, ui: &mut Ui, lang: Locale, palette: &Palette) {
        let Some(take) = &self.take else { return };
        let playing = self.sound.as_ref().is_some_and(|(sound, _)| *sound == Sound::Original);
        let mut clicked = false;
        panel(ui, palette, |ui| {
            waveform(ui, palette, take);
            ui.horizontal(|ui| {
                let label = if playing { format!("⏹  {}", lang.tr("soundSetup.stop")) } else { format!("▶  {}", lang.tr("soundSetup.record.play")) };
                clicked = ui.add(CssButton::new(Kind::Play, label).padding(14.0, 7.0)).clicked();
                ui.label(RichText::new(lang.tf("soundSetup.record.length", &[("s", &format!("{:.1}", take.analysis.duration))])).size(12.0).color(palette.secondary));
            });
        });
        if clicked {
            if playing {
                self.sound = None;
            } else {
                self.play(Sound::Original);
            }
        }
    }

    fn check_step(&mut self, ui: &mut Ui, lang: Locale, palette: &Palette) {
        let Some(take) = &self.take else {
            lead(ui, palette, lang.tr("soundSetup.check.none"));
            return;
        };
        let analysis = take.analysis;
        lead(ui, palette, lang.tr("soundSetup.check.lead"));
        for finding in check::findings(&analysis) {
            let (glyph, color) = verdict_style(palette, finding.verdict());
            let (text, advice) = finding_text(lang, finding, &analysis);
            panel(ui, palette, |ui| {
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new(glyph).font(bold(16.0)).color(color));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.add(egui::Label::new(RichText::new(text).strong().color(palette.text)).wrap());
                        if let Some(advice) = advice {
                            ui.add(egui::Label::new(RichText::new(lang.tr(advice)).size(12.0).color(palette.secondary)).wrap());
                        }
                    });
                });
            });
        }
        self.take_player(ui, lang, palette);
    }

    fn noise_step(&mut self, ui: &mut Ui, lang: Locale, palette: &Palette) {
        lead(ui, palette, lang.tr("soundSetup.noise.lead"));
        if let Some(take) = &self.take
            && check::recommends_noise_reduction(&take.analysis)
        {
            ui.add(egui::Label::new(RichText::new(format!("💡 {}", lang.tr("soundSetup.noise.recommended"))).size(12.0).color(palette.warning)).wrap());
        }
        panel(ui, palette, |ui| {
            ui.horizontal(|ui| widgets::toggle(ui, &mut self.noise.enabled, lang.tr("noise.title"), false));
            ui.add_enabled_ui(self.noise.enabled, |ui| {
                ui.horizontal(|ui| {
                    ui.label(lang.tr("noise.strength"));
                    ui.spacing_mut().slider_width = (ui.available_width() - 80.0).max(64.0);
                    let mut percent = (self.noise.strength * 100.0).round();
                    if widgets::slider(ui, &mut percent, 0.0..=100.0, 0, "%").changed() {
                        self.noise.strength = percent / 100.0;
                    }
                });
            });
            if self.noise.strength > 0.8 && self.noise.enabled {
                ui.add(egui::Label::new(RichText::new(lang.tr("noise.strongWarning")).size(12.0).color(palette.warning)).wrap());
            }
        });
        if self.take.is_none() {
            lead(ui, palette, lang.tr("soundSetup.check.none"));
            return;
        }
        panel(ui, palette, |ui| {
            ui.label(RichText::new(lang.tr("soundSetup.noise.compare")).strong().color(palette.text));
            ui.horizontal_wrapped(|ui| {
                let current = self.sound.as_ref().map(|(sound, _)| *sound);
                for (sound, label) in [(Sound::Original, "soundSetup.noise.before"), (Sound::Processed, "soundSetup.noise.after")] {
                    let active = current == Some(sound);
                    let button = CssButton::new(if active { Kind::Accent } else { Kind::Outline }, format!("▶  {}", lang.tr(label))).padding(14.0, 7.0);
                    if ui.add(button).clicked() {
                        self.play(sound);
                    }
                }
                if ui.add_enabled(current.is_some(), CssButton::new(Kind::Outline, format!("⏹  {}", lang.tr("soundSetup.stop"))).padding(12.0, 7.0)).clicked() {
                    self.sound = None;
                }
                widgets::toggle(ui, &mut self.looping, lang.tr("soundSetup.noise.loop"), true);
            });
            ui.add(egui::Label::new(RichText::new(lang.tr("soundSetup.noise.applies")).size(12.0).color(palette.secondary)).wrap());
        });
    }

    fn latency_step(&mut self, ui: &mut Ui, lang: Locale, palette: &Palette) {
        lead(ui, palette, lang.tr("soundSetup.latency.lead"));
        egui::Frame::new()
            .fill(palette.warning_soft)
            .stroke(Stroke::new(1.0, palette.warning.gamma_multiply(0.4)))
            .corner_radius(8)
            .inner_margin(10)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(RichText::new(format!("🎧 {}", lang.tr("soundSetup.latency.headphones"))).size(12.0).color(palette.warning_text)).wrap());
            });
        self.mic_problem(ui, lang, palette);
        panel(ui, palette, |ui| {
            if self.measuring.is_some() {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0).color(palette.accent_text));
                    ui.label(RichText::new(lang.tr("soundSetup.latency.measuring")).size(13.0).color(palette.text));
                });
            } else {
                let label = if self.latency.is_some() { "soundSetup.latency.again" } else { "soundSetup.latency.measure" };
                if ui.add_enabled(self.mic.is_some(), CssButton::new(Kind::Accent, lang.tr(label)).padding(14.0, 7.0)).clicked() {
                    self.measure();
                }
            }
            match self.latency {
                Some(Latency::Measured { ms, spread_ms, hits, of, confidence }) => {
                    ui.label(RichText::new(lang.tf("soundSetup.latency.result", &[("ms", &format!("{ms:.0}"))])).font(bold(15.0)).color(palette.text));
                    let confidence = match confidence {
                        check::Confidence::High => "soundSetup.latency.high",
                        check::Confidence::Medium => "soundSetup.latency.medium",
                        check::Confidence::Low => "soundSetup.latency.low",
                    };
                    ui.label(
                        RichText::new(lang.tf("soundSetup.latency.details", &[("hits", &hits), ("of", &of), ("spread", &format!("{spread_ms:.0}")), ("confidence", &lang.tr(confidence))]))
                            .size(12.0)
                            .color(palette.secondary),
                    );
                    if confidence == "soundSetup.latency.low" {
                        ui.add(egui::Label::new(RichText::new(lang.tr("soundSetup.latency.uncertain")).size(12.0).color(palette.warning)).wrap());
                    }
                }
                Some(Latency::NotDetected { .. }) => {
                    ui.add(egui::Label::new(RichText::new(format!("⚠ {}", lang.tr("soundSetup.latency.notDetected"))).size(13.0).color(palette.warning)).wrap());
                }
                None => {}
            }
        });
        panel(ui, palette, |ui| {
            ui.label(RichText::new(lang.tr("settings.recordingDelayAdjustment")).strong().color(palette.text));
            ui.add(egui::Label::new(RichText::new(lang.tr("settings.shiftYourTakesTo")).size(12.0).color(palette.secondary)).wrap());
            ui.horizontal_wrapped(|ui| {
                if ui.add(CssButton::new(Kind::Outline, "−10 ms")).clicked() {
                    self.delay = (self.delay - 10.0).max(-1000.0);
                }
                ui.add(egui::DragValue::new(&mut self.delay).range(-1000.0..=1000.0).suffix(" ms"));
                if ui.add(CssButton::new(Kind::Outline, "+10 ms")).clicked() {
                    self.delay = (self.delay + 10.0).min(1000.0);
                }
                if ui.add(CssButton::new(Kind::Outline, lang.tr("reset"))).clicked() {
                    self.delay = 0.0;
                }
            });
        });
    }

    fn summary_step(&mut self, ui: &mut Ui, lang: Locale, palette: &Palette) {
        lead(ui, palette, lang.tr("soundSetup.summary.lead"));
        let saved = self.flow.saved;
        let device = |name: &str| if name.is_empty() { lang.tr("audio.device.default").to_owned() } else { name.to_owned() };
        let not_changed = lang.tr("soundSetup.summary.unchanged").to_owned();
        let noise = if self.noise.enabled { lang.tf("soundSetup.summary.noiseOn", &[("strength", &format!("{:.0}", self.noise.strength * 100.0))]) } else { lang.tr("soundSetup.summary.noiseOff").to_owned() };
        let rows = [
            ("audio.device.input", if saved.devices { device(&self.input) } else { not_changed.clone() }),
            ("audio.device.output", if saved.devices { device(&self.output) } else { not_changed.clone() }),
            ("micGain", if saved.gain { format!("{:.0}%", self.gain * 100.0) } else { not_changed.clone() }),
            ("noise.title", if saved.noise { noise } else { not_changed.clone() }),
            ("settings.recordingDelayAdjustment", if saved.latency { format!("{:.0} ms", self.delay) } else { not_changed }),
        ];
        panel(ui, palette, |ui| {
            egui::Grid::new("sound-setup-summary").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                for (label, value) in rows {
                    ui.label(RichText::new(lang.tr(label)).color(palette.secondary));
                    ui.add(egui::Label::new(RichText::new(value).strong().color(palette.text)).truncate());
                    ui.end_row();
                }
            });
        });
        ui.add(egui::Label::new(RichText::new(lang.tr("soundSetup.summary.voiceHelp")).size(12.0).color(palette.secondary)).wrap());
        ui.add(egui::Label::new(RichText::new(format!("↻ {}", lang.tr("soundSetup.summary.again"))).size(12.0).color(palette.secondary)).wrap());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::Host;

    #[test]
    fn the_steps_go_forward_back_and_around_what_is_skipped() {
        let mut flow = Flow::new();
        let order: Vec<Step> = std::iter::from_fn(|| {
            let step = flow.step;
            flow.next(true);
            Some(step)
        })
        .take(8)
        .collect();
        assert_eq!(order, [Step::Devices, Step::Level, Step::Record, Step::Check, Step::Noise, Step::Latency, Step::Summary, Step::Summary]);
        // Back walks the same way, and stops at the first step.
        let mut flow = Flow { step: Step::Summary, saved: Saved::default() };
        let back: Vec<Step> = std::iter::from_fn(|| {
            flow.back(true);
            Some(flow.step)
        })
        .take(7)
        .collect();
        assert_eq!(back, [Step::Latency, Step::Noise, Step::Check, Step::Record, Step::Level, Step::Devices, Step::Devices]);
        // Without a test recording, the checks and noise reduction are left out both ways.
        let mut flow = Flow { step: Step::Record, saved: Saved::default() };
        assert!(flow.optional());
        flow.next(false);
        assert_eq!(flow.step, Step::Latency);
        flow.back(false);
        assert_eq!(flow.step, Step::Record);
        flow.skip();
        assert_eq!(flow.step, Step::Latency);
        assert!(flow.optional());
        flow.skip();
        assert_eq!(flow.step, Step::Summary);
        // Only the recording and the latency can be skipped.
        for step in [Step::Devices, Step::Level, Step::Check, Step::Noise, Step::Summary] {
            let mut flow = Flow { step, saved: Saved::default() };
            assert!(!flow.optional());
            flow.skip();
            assert_eq!(flow.step, step);
        }
    }

    #[test]
    fn finishing_or_declining_is_remembered_per_setup_version() {
        let mut prefs = SetupPrefs::default();
        assert!(prefs.should_offer());
        prefs.close(Close::Later);
        assert!(prefs.should_offer(), "Closing before the end asks again later");
        prefs.close(Close::Skip);
        assert!(!prefs.should_offer());
        let mut done = SetupPrefs::default();
        done.close(Close::Finish);
        assert_eq!(done.completed, SETUP_VERSION);
        assert!(!done.should_offer());
        // A newer setup is offered to both again.
        let older = SetupPrefs { completed: SETUP_VERSION - 1, skipped: SETUP_VERSION - 1, voice: None };
        assert!(older.should_offer());
        // Saved settings read field by field: an unreadable voice keeps the rest.
        let read: SetupPrefs = serde_json::from_value(serde_json::json!({ "completed": 1, "unknown": true })).unwrap();
        assert_eq!(read.completed, 1);
    }

    /// A studio on `dir`, with fresh settings the first time and the saved ones after.
    fn studio(dir: &Path, name: &str) -> Result<(Studio, Context)> {
        fs::create_dir_all(dir)?;
        if !dir.join("settings.json").exists() {
            fs::write(dir.join("settings.json"), serde_json::json!({ "check_updates": false, "name": name, "locale": "english" }).to_string())?;
        }
        let ctx = Context::default();
        let app = Studio::new_at(ctx.clone(), "test".into(), None, dir.to_path_buf())?;
        Ok((app, ctx))
    }

    fn frame(app: &mut Studio, ctx: &Context) {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1440.0, 900.0))), ..Default::default() };
        ctx.run_ui(input, |ui| app.interface(ui)).textures_delta.clear();
    }

    fn wizard(app: &mut Studio) -> &mut Wizard {
        app.setup.wizard.as_mut().expect("the setup is open")
    }

    /// A voice after three quiet seconds: a 220 Hz tone at −14 dBFS.
    fn speech(seconds: f64) -> Vec<f32> {
        let quiet = (check::QUIET_SECONDS * 48_000.0) as usize;
        (0..(seconds * 48_000.0) as usize)
            .map(|i| if i < quiet { 0.0005 * ((i % 7) as f32 - 3.0) } else { 0.2 * (std::f32::consts::TAU * 220.0 * i as f32 / 48_000.0).sin() })
            .collect()
    }

    #[test]
    fn the_setup_walks_every_step_and_saves_what_each_chose() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path(), "Ann")?;
        app.launching = false;
        app.adopt(Scene::new("Mine".into()), Vec::new());
        let fake = app.setup.test_devices.clone();
        app.open_audio_setup();
        frame(&mut app, &ctx);
        assert_eq!(fake.opened.lock().unwrap().as_slice(), [String::new()], "The system microphone opens on the first step");
        // Devices: a chosen microphone and output, and the test sound.
        wizard(&mut app).input = "Test microphone".into();
        wizard(&mut app).output = "Test speakers".into();
        wizard(&mut app).play(Sound::Tone);
        assert_eq!(fake.played.lock().unwrap()[0].0, "Test speakers");
        app.audio_setup_action(Action::Next);
        assert_eq!((app.prefs.input.as_str(), app.prefs.output.as_str()), ("Test microphone", "Test speakers"));
        // Level: the suggestion listens five seconds of speech at −14 dBFS.
        frame(&mut app, &ctx);
        wizard(&mut app).start_suggesting();
        *fake.heard.lock().unwrap() = speech(9.0)[(3 * 48_000)..].to_vec();
        wizard(&mut app).tick();
        let suggestion = wizard(&mut app).suggestion.expect("a suggestion");
        assert_eq!(suggestion.advice, GainAdvice::Raise);
        wizard(&mut app).gain = suggestion.gain;
        app.audio_setup_action(Action::Next);
        assert_eq!(app.prefs.mic_gain, suggestion.gain);
        // The test recording: Next waits for one.
        assert_eq!(wizard(&mut app).flow.step, Step::Record);
        assert!(!wizard(&mut app).recorded());
        wizard(&mut app).start_recording();
        frame(&mut app, &ctx);
        *fake.heard.lock().unwrap() = speech(12.0);
        frame(&mut app, &ctx);
        let take = wizard(&mut app).take.as_ref().expect("recorded");
        assert!((take.analysis.duration - check::RECORD_SECONDS).abs() < 1e-6, "Ten seconds at most");
        let path = take.path.clone();
        assert!(path.exists());
        assert!(path.starts_with(dir.path().join(FOLDER)), "{path:?}");
        assert!(!path.starts_with(app.store.root()), "Never in the project storage");
        app.audio_setup_action(Action::Next);
        assert_eq!(wizard(&mut app).flow.step, Step::Check);
        frame(&mut app, &ctx);
        // Noise reduction: both versions play, the second through RNNoise.
        app.audio_setup_action(Action::Next);
        wizard(&mut app).play(Sound::Original);
        wizard(&mut app).play(Sound::Processed);
        assert_eq!(fake.played.lock().unwrap().len(), 3);
        assert!(wizard(&mut app).processed.is_some());
        wizard(&mut app).noise = model::NoiseSetting { enabled: true, strength: 0.4 };
        frame(&mut app, &ctx);
        app.audio_setup_action(Action::Next);
        assert_eq!(app.scene.noise_reduction.actors.get("Ann").map(|noise| noise.strength), Some(0.4), "Through the scene's own edit");
        // Latency: the fake microphone hears no clicks.
        assert_eq!(wizard(&mut app).flow.step, Step::Latency);
        frame(&mut app, &ctx);
        wizard(&mut app).measure();
        *fake.heard.lock().unwrap() = vec![0.0; 6 * 48_000];
        wizard(&mut app).tick();
        assert!(matches!(wizard(&mut app).latency, Some(Latency::NotDetected { .. })));
        wizard(&mut app).delay = 120.0;
        app.audio_setup_action(Action::Next);
        assert_eq!(app.scene.take_latency.get("Ann"), Some(&120.0));
        frame(&mut app, &ctx);
        app.audio_setup_action(Action::Close(Close::Finish));
        assert!(app.setup.wizard.is_none());
        assert!(!path.exists() && !dir.path().join(FOLDER).exists(), "The test recording is deleted");
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(dir.path().join("settings.json"))?)?;
        assert_eq!(saved["audio_setup"]["completed"], SETUP_VERSION);
        assert_eq!(saved["audio_setup"]["voice"], serde_json::json!({ "noise": { "enabled": true, "strength": 0.4 }, "latency": 120.0 }));
        assert_eq!(saved["mic_gain"].as_f64().map(|gain| gain as f32), Some(suggestion.gain));
        // No scene knows the recording.
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        assert!(!serde_json::to_string(&app.scene)?.contains(&name));
        // Settings run it again.
        app.window = Window::Settings;
        app.open_audio_setup();
        assert!(app.setup.wizard.is_some() && app.window == Window::None);
        Ok(())
    }

    #[test]
    fn a_broken_microphone_is_explained_and_retried() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path(), "Ann")?;
        app.setup.test_devices.broken_input = true;
        app.open_audio_setup();
        frame(&mut app, &ctx);
        assert!(wizard(&mut app).mic_error.is_some());
        frame(&mut app, &ctx);
        // Hiding lets everything go.
        wizard(&mut app).mic_error = None;
        app.setup.test_devices.broken_input = false;
        let devices = app.setup.test_devices.clone();
        wizard(&mut app).devices = Box::new(devices);
        frame(&mut app, &ctx);
        assert!(wizard(&mut app).mic.is_some());
        app.setup.release();
        assert!(wizard(&mut app).mic.is_none());
        // Closed with the × it is offered again later; nothing is marked.
        app.audio_setup_action(Action::Close(Close::Later));
        assert!(app.prefs.audio_setup.should_offer());
        Ok(())
    }

    /// Devices whose microphone can refuse to open, or stop while it is open.
    #[derive(Clone, Default)]
    struct Flaky {
        refuses: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
    }

    struct FlakyMicrophone {
        stopped: Arc<AtomicBool>,
        started: Instant,
    }

    impl Devices for Flaky {
        fn inputs(&self) -> Vec<String> {
            Vec::new()
        }

        fn outputs(&self) -> Vec<String> {
            Vec::new()
        }

        fn listen(&self, _: &str) -> Result<Box<dyn check::Listening>> {
            ensure!(!self.refuses.load(Ordering::Relaxed), "The microphone is in use");
            Ok(Box::new(FlakyMicrophone { stopped: self.stopped.clone(), started: Instant::now() }))
        }

        fn play(&self, _: &str, _: Mixer) -> Result<Box<dyn Playing>> {
            Ok(Box::new(crate::soundcheck::fake::Finished))
        }
    }

    impl check::Listening for FlakyMicrophone {
        fn rate(&self) -> u32 {
            48_000
        }

        fn drain(&mut self) -> Vec<f32> {
            vec![0.01; 480]
        }

        fn first_frame(&self) -> Option<Instant> {
            Some(self.started)
        }

        fn failed(&self) -> bool {
            self.stopped.load(Ordering::Relaxed)
        }
    }

    /// A setup at `step` whose microphone fails when told to.
    fn flaky_setup(dir: &Path, step: Step) -> Result<(Studio, Context, Flaky)> {
        let (mut app, ctx) = studio(dir, "Ann")?;
        app.launching = false;
        app.open_audio_setup();
        let devices = Flaky::default();
        wizard(&mut app).devices = Box::new(devices.clone());
        wizard(&mut app).flow.step = step;
        Ok((app, ctx, devices))
    }

    #[test]
    fn a_microphone_that_stops_midway_ends_what_used_it_and_can_be_retried() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for (step, start) in [
            (Step::Level, Wizard::start_suggesting as fn(&mut Wizard)),
            (Step::Record, Wizard::start_recording),
            (Step::Latency, Wizard::measure),
        ] {
            let (mut app, ctx, devices) = flaky_setup(dir.path(), step)?;
            frame(&mut app, &ctx);
            start(wizard(&mut app));
            frame(&mut app, &ctx);
            assert!(wizard(&mut app).busy() && wizard(&mut app).mic.is_some(), "{step:?}");
            devices.stopped.store(true, Ordering::Relaxed);
            frame(&mut app, &ctx);
            assert!(!wizard(&mut app).busy() && wizard(&mut app).mic_error.is_some(), "{step:?}");
            // It does not reopen by itself; trying again starts from the beginning.
            devices.stopped.store(false, Ordering::Relaxed);
            frame(&mut app, &ctx);
            assert!(wizard(&mut app).mic.is_none(), "{step:?}");
            wizard(&mut app).mic_error = None;
            frame(&mut app, &ctx);
            start(wizard(&mut app));
            frame(&mut app, &ctx);
            assert!(wizard(&mut app).busy() && wizard(&mut app).mic_error.is_none(), "{step:?}");
            // Leaving the step stops it as well.
            app.audio_setup_action(Action::Close(Close::Later));
            assert!(app.setup.wizard.is_none());
        }
        Ok(())
    }

    #[test]
    fn a_microphone_that_cannot_open_for_the_test_recording_is_explained() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx, devices) = flaky_setup(dir.path(), Step::Record)?;
        frame(&mut app, &ctx);
        // Another program took the microphone after the previous step.
        devices.refuses.store(true, Ordering::Relaxed);
        wizard(&mut app).start_recording();
        frame(&mut app, &ctx);
        frame(&mut app, &ctx);
        assert!(wizard(&mut app).mic_error.as_deref().is_some_and(|error| error.contains("in use")));
        assert!(!wizard(&mut app).busy(), "Nothing is recorded, so nothing blocks the other steps");
        Ok(())
    }

    #[test]
    fn a_skipped_noise_step_leaves_the_scenes_noise_reduction_alone() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, _) = studio(dir.path(), "Ann")?;
        app.launching = false;
        let mut scene = Scene::new("Mine".into());
        let chosen = model::NoiseSetting { enabled: true, strength: 0.8 };
        scene.noise_reduction.actors.insert("Ann".into(), chosen.clone());
        app.adopt(scene, Vec::new());
        app.open_audio_setup();
        app.audio_setup_action(Action::Next);
        app.audio_setup_action(Action::Next);
        app.audio_setup_action(Action::SkipStep);
        assert_eq!(wizard(&mut app).flow.step, Step::Latency);
        wizard(&mut app).delay = 120.0;
        app.audio_setup_action(Action::Next);
        assert!(!wizard(&mut app).flow.saved.noise, "The summary says it was not changed");
        assert_eq!(app.scene.take_latency.get("Ann"), Some(&120.0));
        assert_eq!(app.scene.noise_reduction.actors.get("Ann"), Some(&chosen));
        Ok(())
    }

    #[test]
    fn a_guest_keeps_both_choices_of_two_quick_steps() -> Result<()> {
        // The scene has a choice of hers already.
        let mut scene = super::super::widgets::bench::dub();
        scene.noise_reduction.actors.insert("Ann".into(), model::NoiseSetting { enabled: false, strength: 0.3 });
        let mut bench = super::super::widgets::bench::Bench::new(scene, 20.0)?;
        let host = bench.join()?;
        bench.app.open_audio_setup();
        wizard(&mut bench.app).flow.step = Step::Noise;
        let chosen = model::NoiseSetting { enabled: true, strength: 0.8 };
        wizard(&mut bench.app).noise = chosen.clone();
        bench.app.audio_setup_action(Action::Next);
        assert_eq!(wizard(&mut bench.app).flow.step, Step::Latency);
        wizard(&mut bench.app).delay = 120.0;
        bench.app.audio_setup_action(Action::Next);
        bench.deliver();
        let scene = host.snapshot().scene;
        assert_eq!(scene.take_latency.get("Ann"), Some(&120.0));
        assert_eq!(scene.noise_reduction.actors.get("Ann"), Some(&chosen));
        Ok(())
    }

    #[test]
    fn a_skipped_delay_step_leaves_the_scenes_delay_alone() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, _) = studio(dir.path(), "Ann")?;
        app.launching = false;
        // An earlier setup measured 50 ms; this scene was corrected to 200 ms by hand.
        app.prefs.audio_setup.voice = Some(VoiceDefaults { noise: model::NoiseSetting::default(), latency: Some(50.0) });
        let mut scene = Scene::new("Mine".into());
        scene.take_latency.insert("Ann".into(), 200.0);
        app.adopt(scene, Vec::new());
        app.open_audio_setup();
        wizard(&mut app).flow.step = Step::Noise;
        let chosen = model::NoiseSetting { enabled: true, strength: 0.5 };
        wizard(&mut app).noise = chosen.clone();
        app.audio_setup_action(Action::Next);
        app.audio_setup_action(Action::SkipStep);
        assert!(!wizard(&mut app).flow.saved.latency, "The summary says it was not changed");
        assert_eq!(app.scene.noise_reduction.actors.get("Ann"), Some(&chosen));
        assert_eq!(app.scene.take_latency.get("Ann"), Some(&200.0));
        Ok(())
    }

    #[test]
    fn setup_choices_fill_only_scenes_without_their_own_and_once_per_visit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let voice = VoiceDefaults { noise: model::NoiseSetting { enabled: true, strength: 0.7 }, latency: Some(80.0) };
        let own = model::NoiseSetting { enabled: false, strength: 0.3 };
        // (noise and delay the scene has, what it has after a frame)
        for (index, (noise, delay)) in [(None, None), (Some(own.clone()), None), (None, Some(15.0)), (Some(own.clone()), Some(15.0))].into_iter().enumerate() {
            let (mut app, ctx) = studio(&dir.path().join(index.to_string()), "Ann")?;
            app.prefs.audio_setup.voice = Some(voice.clone());
            let mut scene = Scene::new("Mine".into());
            scene.take_latency.insert("Bob".into(), 5.0);
            scene.noise_reduction.actors.extend(noise.clone().map(|noise| ("Ann".to_owned(), noise)));
            scene.take_latency.extend(delay.map(|delay| ("Ann".to_owned(), delay)));
            app.adopt(scene.clone(), Vec::new());
            // Behind the launcher no scene is open for the person yet.
            app.launching = true;
            frame(&mut app, &ctx);
            assert_eq!((&app.scene.noise_reduction, &app.scene.take_latency), (&scene.noise_reduction, &scene.take_latency));
            app.launching = false;
            frame(&mut app, &ctx);
            let found = (app.scene.noise_reduction.actors.get("Ann").cloned(), app.scene.take_latency.get("Ann").copied());
            if (&noise, delay) == (&None, None) {
                assert_eq!(found, (Some(voice.noise.clone()), Some(80.0)));
                // The same scene without them later in the visit: they are not forced on it.
                app.adopt(scene.clone(), Vec::new());
                frame(&mut app, &ctx);
                assert!(!app.scene.take_latency.contains_key("Ann") && !app.scene.noise_reduction.actors.contains_key("Ann"));
                // Another scene gets them.
                app.prefs.active_scene = Some(Uuid::new_v4().to_string());
                frame(&mut app, &ctx);
                assert_eq!(app.scene.take_latency.get("Ann"), Some(&80.0));
            } else {
                assert_eq!(found, (noise, delay), "The scene's own settings stay");
            }
            assert_eq!(app.scene.take_latency.get("Bob"), Some(&5.0), "Others are never touched");
        }
        Ok(())
    }

    #[test]
    fn leftover_test_recordings_are_deleted_at_start() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::create_dir_all(dir.path().join(FOLDER))?;
        fs::write(dir.path().join(FOLDER).join("check-old.wav"), b"RIFF")?;
        let _ = studio(dir.path(), "Ann")?;
        assert!(!dir.path().join(FOLDER).exists());
        // A data folder inside the storage would put them in the projects: never.
        let store = dir.path().join("store");
        assert!(!folder(&store.join("data"), &store).starts_with(&store));
        Ok(())
    }

    /// Joins `host` as the guest screen does, under a name of its own (one that just left
    /// may hold its name for a moment), and waits for the answer.
    fn join(app: &mut Studio, host: &Host) -> String {
        app.prefs.name = format!("Bob{}", &Uuid::new_v4().simple().to_string()[..4]);
        app.invite_input = host.invite("127.0.0.1");
        app.invite_code = host.code.clone();
        app.join_room();
        let deadline = Instant::now() + Duration::from_secs(20);
        while app.task.is_some() && Instant::now() < deadline {
            app.process_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        app.prefs.name.clone()
    }

    #[test]
    fn the_setup_is_offered_once_after_joining_and_not_after_an_answer() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut scene = Scene::new("Studio".into());
        scene.roles = vec!["Hero".into()];
        let host = Host::start(0, "Alice".into(), scene, Store::new(dir.path().join("host"))?)?;
        let data = dir.path().join("guest");
        let (mut app, ctx) = studio(&data, "Bob")?;
        app.enter_as(entry::Role::Guest);
        frame(&mut app, &ctx);
        assert!(!app.setup.offer, "Not before a room");
        join(&mut app, &host);
        assert!(app.guest(), "{}", app.launch.error);
        assert!(app.setup.offer);
        // The question to share room media comes first; the offer waits for it.
        app.consent = None;
        frame(&mut app, &ctx);
        assert!(app.offer_allowed());
        // Later: not again in this run.
        app.setup.offer = false;
        app.setup.later = true;
        app.leave_room();
        join(&mut app, &host);
        assert!(!app.setup.offer);
        // A new run asks again; "Don't ask again" ends it.
        app.leave_room();
        let (mut app, ctx) = studio(&data, "Bob")?;
        app.enter_as(entry::Role::Guest);
        join(&mut app, &host);
        assert!(app.setup.offer);
        app.prefs.audio_setup.close(Close::Skip);
        app.setup.offer = false;
        app.save_prefs()?;
        frame(&mut app, &ctx);
        app.leave_room();
        let (mut app, _) = studio(&data, "Bob")?;
        join(&mut app, &host);
        assert!(!app.setup.offer, "Declined: not offered again");
        // Finished setups are not offered either, and their voice settings reach the room.
        app.leave_room();
        let (mut app, ctx) = studio(&data, "Bob")?;
        app.prefs.audio_setup = SetupPrefs { completed: SETUP_VERSION, skipped: 0, voice: Some(VoiceDefaults { noise: model::NoiseSetting { enabled: true, strength: 0.7 }, latency: Some(80.0) }) };
        let name = join(&mut app, &host);
        assert!(!app.setup.offer);
        frame(&mut app, &ctx);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !host.snapshot().scene.take_latency.contains_key(&name) && Instant::now() < deadline {
            app.process_events();
            frame(&mut app, &ctx);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(host.snapshot().scene.take_latency.get(&name), Some(&80.0));
        assert_eq!(host.snapshot().scene.noise_reduction.actors.get(&name).map(|noise| noise.strength), Some(0.7));
        Ok(())
    }

    #[test]
    fn a_host_opening_a_room_is_offered_the_setup_but_not_over_a_recording() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path(), "Ann")?;
        app.enter_as(entry::Role::Host);
        app.port = 0;
        assert!(app.start_host());
        app.launching = false;
        assert!(app.setup.offer);
        frame(&mut app, &ctx);
        assert!(app.offer_allowed());
        app.watch = Some(crate::room::Watch { serial: 1, playing: true, position: 0.0, rate: 1.0, at: 0, by: "Ann".into() });
        assert!(!app.offer_allowed(), "Not over a screening");
        app.watch = None;
        app.window = Window::Settings;
        assert!(!app.offer_allowed());
        app.window = Window::None;
        // Start opens the setup; the room's playback stops.
        app.open_audio_setup();
        assert!(!app.setup.offer && app.setup.wizard.is_some());
        frame(&mut app, &ctx);
        app.audio_setup_action(Action::Close(Close::Skip));
        assert!(!app.prefs.audio_setup.should_offer());
        app.leave_room();
        assert!(app.launching && app.entry.page == entry::Page::Host);
        Ok(())
    }
}
