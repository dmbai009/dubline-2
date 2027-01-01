//! Audio peaks for timeline clips and source lanes (100 peaks per second, as the
//! original `computePeaks`).
use super::*;
use std::collections::HashMap;

pub(super) const PEAKS_PER_SECOND: f64 = 100.0;

pub(super) struct Wave {
    pub peaks: Vec<f32>,
    /// Loudness (RMS) of the same buckets, on the scale of the peaks.
    pub rms: Vec<f32>,
    pub duration: f64,
}

pub(super) enum WaveState {
    Waiting,
    Loading { request: u64, retry_on_error: bool },
    Ready(Arc<Wave>),
    Failed,
}

#[derive(Default)]
pub(super) struct Waves {
    pub states: HashMap<String, WaveState>,
    /// The pass each finished waveform was last asked for in.
    used: std::cell::RefCell<HashMap<String, u64>>,
    last_trim: Option<u64>,
    queue: Option<Arc<Queue>>,
}

/// Decodes waiting for a worker, the most recently requested first.
#[derive(Default)]
struct Queue {
    waiting: std::sync::Mutex<std::collections::VecDeque<(String, PathBuf, u64)>>,
    closed: AtomicBool,
    ready: std::sync::Condvar,
}

impl Drop for Waves {
    fn drop(&mut self) {
        if let Some(queue) = &self.queue {
            // Each idle worker can keep the others alive while waiting.
            let mut waiting = queue.waiting.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            queue.closed.store(true, Ordering::Release);
            waiting.clear();
            queue.ready.notify_all();
        }
    }
}

impl Waves {
    pub(super) fn retain_scene(&mut self, scene: &Scene) {
        if self.states.is_empty() { return; }
        let assets = scene.asset_refs();
        self.states.retain(|key, _| assets.contains(key.as_str()));
        self.used.get_mut().retain(|key, _| assets.contains(key.as_str()));
        if let Some(queue) = &self.queue {
            queue.waiting.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain(|(key, _, _)| assets.contains(key.as_str()));
        }
    }

    pub(super) fn media_arrived(&mut self) {
        self.states.retain(|_, state| match state {
            WaveState::Waiting | WaveState::Failed => false,
            WaveState::Ready(_) => true,
            WaveState::Loading { retry_on_error, .. } => {
                // The worker may already have tried opening the missing file.
                *retry_on_error = true;
                true
            }
        });
    }

    pub(super) fn finish(&mut self, key: String, request: u64, result: Result<Wave>) {
        // Another scene or workspace may have queued the same relative path again.
        let Some(WaveState::Loading { request: current, retry_on_error }) = self.states.get(&key) else { return };
        if request != *current { return; }
        let state = match result {
            Ok(wave) => WaveState::Ready(Arc::new(wave)),
            Err(_) if *retry_on_error => {
                self.states.remove(&key);
                return;
            }
            Err(_) => WaveState::Failed,
        };
        self.states.insert(key, state);
    }
}

/// Waveforms kept before those not used for longest are forgotten.
const KEPT: usize = 600;

impl Waves {
    fn touch(&self, asset: &str, pass: u64) {
        let mut used = self.used.borrow_mut();
        match used.get_mut(asset) {
            Some(last) => *last = pass,
            None => {
                used.insert(asset.to_owned(), pass);
            }
        }
    }

    /// Makes room for new waveforms: forgets finished ones that are off screen, the least
    /// recently used first. Waiting and failed entries stay, since they are not asked for again.
    fn trim(&mut self, pass: u64) {
        // A zoom-out can request hundreds of assets in one pass. If most entries
        // are visible or still loading, scanning the cache for each one is quadratic.
        if self.last_trim == Some(pass) { return; }
        self.last_trim = Some(pass);
        let used = self.used.get_mut();
        let mut old: Vec<(Option<u64>, String)> = self
            .states
            .iter()
            .filter(|(_, state)| matches!(state, WaveState::Ready(_)))
            .map(|(key, _)| (used.get(key).copied(), key))
            .filter(|(last, _)| last.is_none_or(|last| last + 1 < pass))
            .map(|(last, key)| (last, key.clone()))
            .collect();
        old.sort();
        // A few more than needed, so that this does not run for every new waveform.
        old.truncate((self.states.len() + KEPT / 10).saturating_sub(KEPT));
        for (_, key) in old {
            self.states.remove(&key);
            used.remove(&key);
        }
    }
}

/// Decoding threads shared by all waveforms.
const WORKERS: usize = 3;

impl Queue {
    fn start(events: Sender<Event>, ctx: Context) -> Arc<Self> {
        let queue = Arc::new(Self::default());
        for _ in 0..WORKERS {
            let (shared, events, ctx) = (queue.clone(), events.clone(), ctx.clone());
            std::thread::spawn(move || {
                loop {
                    let next = {
                        let waiting = shared.waiting.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        let mut waiting = shared
                            .ready
                            .wait_while(waiting, |waiting| waiting.is_empty() && !shared.closed.load(Ordering::Acquire))
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if shared.closed.load(Ordering::Acquire) { return; }
                        waiting.pop_back()
                    };
                    if let Some((key, path, request)) = next {
                        if events.send(Event::Wave(
                            key,
                            request,
                            // A decoder that panics must not take the worker (and every later waveform) down.
                            std::panic::catch_unwind(|| compute_until(&path, &shared.closed))
                                .unwrap_or_else(|_| Err(anyhow::anyhow!("Waveform decoding failed"))),
                        )).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    }
                }
            });
        }
        queue
    }

    fn push(&self, key: String, path: PathBuf, request: u64) {
        self.waiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back((key, path, request));
        self.ready.notify_one();
    }
}

/// Decodes an asset and reduces it to normalized peaks.
#[cfg(test)]
fn compute(path: &Path) -> Result<Wave> {
    compute_until(path, &AtomicBool::new(false))
}

fn compute_until(path: &Path, closed: &AtomicBool) -> Result<Wave> {
    let bucket = (f64::from(audio::RATE) / PEAKS_PER_SECOND) as usize;
    let mut peaks = Vec::new();
    let mut rms = Vec::new();
    let mut current = 0.0_f32;
    let mut energy = 0.0_f64;
    let mut count = 0usize;
    let mut frames = 0u64;
    let mut consume = |[left, right]: [f32; 2]| -> Result<()> {
        current = current.max(left.abs()).max(right.abs());
        energy += f64::from(left * left + right * right) / 2.0;
        count += 1;
        frames += 1;
        if count == bucket {
            ensure!(!closed.load(Ordering::Relaxed), "Waveform cancelled");
            peaks.push(current);
            rms.push((energy / count as f64).sqrt() as f32);
            current = 0.0;
            energy = 0.0;
            count = 0;
        }
        ensure!(frames < u64::from(audio::RATE) * 6 * 3600, "Audio is too long");
        Ok(())
    };
    // Videos and audio files share one decoder: Symphonia, then Media Foundation.
    if let Err(error) = media::decode_audio(path, &mut consume) {
        // A video without sound has an empty waveform, not a failed one (the decoders only
        // see no codec they know).
        if media::audio_streams(path).is_ok_and(|streams| streams.is_empty()) {
            return Ok(Wave { peaks: Vec::new(), rms: Vec::new(), duration: 0.0 });
        }
        return Err(error);
    }
    if count > 0 {
        peaks.push(current);
        rms.push((energy / count as f64).sqrt() as f32);
    }
    let top = peaks.iter().copied().fold(0.0_f32, f32::max).max(0.1);
    for value in peaks.iter_mut().chain(rms.iter_mut()) {
        *value /= top;
    }
    Ok(Wave {
        duration: frames as f64 / f64::from(audio::RATE),
        peaks,
        rms,
    })
}

impl Studio {
    /// Returns the peaks of an asset, starting a background decode when needed.
    pub(super) fn wave(&mut self, asset: &str) -> Option<Arc<Wave>> {
        match self.wave_state(asset) {
            Some(WaveState::Ready(wave)) => return Some(wave.clone()),
            Some(_) => return None,
            None => {}
        }
        if self.waves.states.len() > KEPT {
            self.waves.trim(self.ctx.cumulative_pass_nr());
        }
        // While joining, keep unverified takes out of the decoder. A per-file
        // event clears this sentinel once that specific recording is installed.
        if self.session.guest().is_some_and(|guest| guest.needs_media(&self.store, asset)) {
            self.waves.states.insert(asset.to_owned(), WaveState::Waiting);
            return None;
        }
        let path = match self.store.path(asset) {
            Ok(path) => path,
            Err(_) => {
                self.waves.states.insert(asset.to_owned(), WaveState::Failed);
                return None;
            }
        };
        // Keep identifiers distinct even when changing workspace replaces Waves.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let request = NEXT.fetch_add(1, Ordering::Relaxed);
        self.waves.states.insert(asset.to_owned(), WaveState::Loading { request, retry_on_error: false });
        let (events, ctx) = (self.events.clone(), self.ctx.clone());
        self.waves
            .queue
            .get_or_insert_with(|| Queue::start(events, ctx))
            .push(asset.to_owned(), path, request);
        None
    }

    pub(super) fn wave_state(&self, asset: &str) -> Option<&WaveState> {
        let state = self.waves.states.get(asset);
        if matches!(state, Some(WaveState::Ready(_))) {
            self.waves.touch(asset, self.ctx.cumulative_pass_nr());
        }
        state
    }
}

/// Paints a source lane: the peak envelope faint, the loudness (RMS) body solid, so that
/// dense audio such as a film mix keeps its shape instead of filling the lane.
pub(super) fn paint_source(painter: &egui::Painter, rect: Rect, wave: &Wave, zoom: f32, origin_x: f32, color: Color32, scale: f32) {
    columns(painter, rect, &wave.peaks, zoom, origin_x, |_| color.gamma_multiply(0.3), scale);
    columns(painter, rect, &wave.rms, zoom, origin_x, |_| color.gamma_multiply(0.75), scale);
}

/// Paints peaks as one-pixel columns, centred vertically, like `drawWaveform`.
pub(super) fn paint(
    painter: &egui::Painter,
    rect: Rect,
    wave: &Wave,
    zoom: f32,
    origin_x: f32,
    color: impl Fn(f64) -> Color32,
    scale: f32,
) {
    columns(painter, rect, &wave.peaks, zoom, origin_x, color, scale);
}

fn columns(painter: &egui::Painter, rect: Rect, peaks: &[f32], zoom: f32, origin_x: f32, color: impl Fn(f64) -> Color32, scale: f32) {
    let clip = painter.clip_rect().intersect(rect);
    if !clip.is_positive() {
        return;
    }
    let per_px = PEAKS_PER_SECOND / f64::from(zoom);
    let mid = rect.center().y;
    let first = (clip.left() - origin_x).floor().max(0.0) as i64;
    let last = (clip.right() - origin_x).ceil() as i64;
    let mut mesh = egui::epaint::Mesh::default();
    for x in first..last {
        let from = (x as f64 * per_px).floor() as usize;
        if from >= peaks.len() {
            break;
        }
        let to = ((((x + 1) as f64) * per_px).floor() as usize)
            .max(from + 1)
            .min(peaks.len());
        let peak = peaks[from..to].iter().copied().fold(0.0_f32, f32::max);
        let height = (peak * scale).max(1.0);
        let left = origin_x + x as f32;
        mesh.add_colored_rect(
            Rect::from_min_max(
                Pos2::new(left, mid - height / 2.0),
                Pos2::new(left + 1.0, mid + height / 2.0),
            ),
            color(x as f64 / f64::from(zoom)),
        );
    }
    painter.add(egui::Shape::mesh(mesh));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_scenes_frees_peaks_and_closing_stops_idle_workers() {
        let (send, events) = crossbeam_channel::unbounded();
        let queue = Queue::start(send, Context::default());
        let mut waves = Waves { queue: Some(queue), states: HashMap::new(), used: Default::default(), last_trim: None };
        let data = Arc::new(Wave { peaks: vec![0.1; 100_000], rms: vec![], duration: 1000.0 });
        for i in 0..1000 {
            waves.states.insert(format!("recordings/{i}.wav"), WaveState::Ready(data.clone()));
            waves.states.insert(format!("media/{i}.wav"), WaveState::Failed);
            waves.retain_scene(&Scene::new("Next".into()));
        }
        assert_eq!(Arc::strong_count(&data), 1);
        assert!(waves.states.is_empty());
        drop(waves);
        assert!(matches!(events.recv_timeout(Duration::from_secs(2)), Err(crossbeam_channel::RecvTimeoutError::Disconnected)));
    }

    /// A studio that has worked out `count` waveforms, named by number.
    fn many(dir: &Path, count: usize) -> Result<Studio> {
        std::fs::write(dir.join("settings.json"), r#"{"check_updates":false}"#)?;
        let mut app = Studio::new_at(Context::default(), "test".into(), None, dir.to_path_buf())?;
        let data = Arc::new(Wave { peaks: vec![0.1; 10], rms: vec![], duration: 0.1 });
        for i in 0..count {
            app.waves.states.insert(format!("recordings/{i}.wav"), WaveState::Ready(data.clone()));
        }
        Ok(app)
    }

    #[test]
    fn a_late_waveform_cannot_replace_a_new_request_for_the_same_path() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = many(dir.path(), 0)?;
        let key = "recordings/reused.wav";
        let request = |app: &mut Studio| {
            app.wave(key);
            let Some(WaveState::Loading { request, .. }) = app.wave_state(key) else { panic!("expected a decode") };
            *request
        };
        let old = request(&mut app);
        app.waves = Waves::default();
        let new = request(&mut app);
        app.waves.finish(key.into(), old, Ok(Wave { duration: 1.0, peaks: vec![0.8], rms: vec![0.6] }));
        assert!(matches!(app.wave_state(key), Some(WaveState::Loading { .. })));
        app.waves.finish(key.into(), new, Ok(Wave { duration: 2.0, peaks: vec![0.4], rms: vec![0.3] }));
        assert_eq!(app.wave(key).unwrap().duration, 2.0);
        Ok(())
    }

    #[test]
    fn a_waveform_retries_once_when_media_arrives_before_or_after_the_failure() {
        let key = "recordings/download.wav";
        for arrival_first in [true, false] {
            let mut waves = Waves::default();
            let loading = |request| WaveState::Loading { request, retry_on_error: false };
            waves.states.insert(key.into(), loading(1));
            if arrival_first { waves.media_arrived(); }
            waves.finish(key.into(), 1, Err(anyhow::anyhow!("missing file")));
            if !arrival_first { waves.media_arrived(); }
            assert!(!waves.states.contains_key(key));
            waves.states.insert(key.into(), loading(2));
            waves.finish(key.into(), 2, Err(anyhow::anyhow!("broken file")));
            assert!(matches!(waves.states.get(key), Some(WaveState::Failed)));
        }
    }

    #[test]
    fn a_burst_of_waveforms_trims_at_most_once_per_pass() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = many(dir.path(), KEPT + 1)?;
        app.waves.trim(1);
        let ready = app.wave("recordings/99.wav").unwrap();
        for i in 0..KEPT {
            app.waves.states.insert(format!("recordings/added-{i}.wav"), WaveState::Ready(ready.clone()));
        }
        let before = app.waves.states.len();
        app.waves.trim(1);
        assert_eq!(app.waves.states.len(), before);
        app.waves.trim(2);
        assert!(app.waves.states.len() <= KEPT);
        Ok(())
    }

    #[test]
    fn a_failed_waveform_is_not_tried_again() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = many(dir.path(), 700)?;
        app.waves.states.insert("recordings/broken.wav".into(), WaveState::Failed);
        for _ in 0..3 {
            assert!(app.wave("recordings/broken.wav").is_none());
            assert!(matches!(app.wave_state("recordings/broken.wav"), Some(WaveState::Failed)));
        }
        // Not even after many others came and went.
        assert!(app.wave("recordings/new.wav").is_none());
        assert!(matches!(app.wave_state("recordings/broken.wav"), Some(WaveState::Failed)));
        assert!(app.waves.queue.is_some(), "The new one is worked out");
        Ok(())
    }

    #[test]
    fn a_new_waveform_keeps_those_on_screen() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = many(dir.path(), 601)?;
        assert!(app.wave("recordings/7.wav").is_some());
        app.wave("recordings/new.wav");
        assert!(app.wave("recordings/7.wav").is_some());
        Ok(())
    }

    #[test]
    fn waveforms_off_screen_make_room_for_new_ones() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = many(dir.path(), 700)?;
        let pass = |ctx: &Context| ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        let ctx = app.ctx.clone();
        assert!(app.wave("recordings/1.wav").is_some());
        for _ in 0..3 {
            pass(&ctx);
        }
        assert!(app.wave("recordings/7.wav").is_some());
        app.wave("recordings/new.wav");
        assert!(app.waves.states.len() <= KEPT, "{}", app.waves.states.len());
        assert!(app.wave_state("recordings/7.wav").is_some());
        assert!(app.wave_state("recordings/1.wav").is_some(), "Used more recently than the others");
        Ok(())
    }

    fn wav(path: &Path, rate: u32, frames: usize, sample: impl Fn(usize) -> f32) -> Result<()> {
        let spec = hound::WavSpec { channels: 1, sample_rate: rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut writer = hound::WavWriter::create(path, spec)?;
        for frame in 0..frames {
            writer.write_sample(audio::pcm16(sample(frame)))?;
        }
        writer.finalize()?;
        Ok(())
    }

    #[test]
    fn peaks_follow_the_sound_a_hundred_times_a_second() -> Result<()> {
        let dir = tempfile::tempdir()?;
        // 2.005 s of a 441 Hz tone at 44.1 kHz: quiet for a second, then twice as loud.
        let path = dir.path().join("voice.wav");
        wav(&path, 44_100, 88_421, |frame| {
            let level = if frame < 44_100 { 0.25 } else { 0.5 };
            level * (std::f32::consts::TAU * 441.0 * frame as f32 / 44_100.0).sin()
        })?;
        let wave = compute(&path)?;
        assert!((wave.duration - 2.005).abs() < 0.001, "{}", wave.duration);
        // A partial last bucket still counts.
        assert_eq!((wave.peaks.len(), wave.rms.len()), (201, 201));
        // The loud second is twice the quiet one and near the top (the abrupt end rings a little).
        let (quiet, loud) = (wave.peaks[50], wave.peaks[150]);
        assert!((loud / quiet - 2.0).abs() < 0.02 && loud > 0.9, "{quiet} {loud}");
        assert!(wave.rms.iter().zip(&wave.peaks).all(|(rms, peak)| rms <= &(peak + 1e-6)));
        // Near silence is not blown up to full height.
        let quiet = dir.path().join("quiet.wav");
        wav(&quiet, 48_000, 4_800, |_| 0.01)?;
        let wave = compute(&quiet)?;
        assert_eq!(wave.peaks.len(), 10);
        assert!(wave.peaks.iter().all(|peak| (peak - 0.1).abs() < 0.01), "{:?}", wave.peaks);
        // An empty recording has no peaks; a damaged file has no waveform.
        let empty = dir.path().join("empty.wav");
        wav(&empty, 48_000, 0, |_| 0.0)?;
        let wave = compute(&empty)?;
        assert!(wave.peaks.is_empty() && wave.duration == 0.0);
        let broken = dir.path().join("broken.wav");
        std::fs::write(&broken, b"RIFF....WAVEjunk")?;
        assert!(compute(&broken).is_err());
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod sound_tests {
    use super::*;

    #[test]
    fn a_video_without_sound_has_an_empty_waveform_and_a_broken_file_fails() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let silent = dir.path().join("silent.mp4");
        crate::media::write_test_clip(&silent, 320, 180, 24, 24, &[])?;
        // The decoders alone report an unknown codec for it.
        assert!(media::decode_audio(&silent, |_| Ok(())).is_err());
        let wave = compute(&silent)?;
        assert!(wave.peaks.is_empty() && wave.rms.is_empty() && wave.duration == 0.0);
        let sound: Vec<audio::Stereo> = (0..audio::RATE).map(|i| [(i as f32 * 0.05).sin() * 0.5; 2]).collect();
        let voiced = dir.path().join("voiced.mp4");
        crate::media::write_test_clip(&voiced, 320, 180, 24, 24, &[&sound])?;
        let wave = compute(&voiced)?;
        assert!(wave.duration > 0.9 && wave.peaks.len() >= 90, "{} s", wave.duration);
        // A damaged file still fails, so its lane shows the problem.
        let broken = dir.path().join("broken.mp4");
        fs::write(&broken, b"not a video at all")?;
        assert!(compute(&broken).is_err());
        Ok(())
    }
}
