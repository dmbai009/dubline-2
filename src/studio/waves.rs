//! Audio peaks for timeline clips and source lanes (100 peaks per second, as the
//! original `computePeaks`).
use super::*;
use std::collections::HashMap;

pub(super) const PEAKS_PER_SECOND: f64 = 100.0;

pub(super) struct Wave {
    pub peaks: Vec<f32>,
    pub duration: f64,
}

pub(super) enum WaveState {
    Loading,
    Ready(Arc<Wave>),
    Failed,
}

#[derive(Default)]
pub(super) struct Waves {
    pub states: HashMap<String, WaveState>,
    queue: Option<Arc<Queue>>,
}

/// Decodes waiting for a worker, the most recently requested first.
#[derive(Default)]
struct Queue {
    waiting: std::sync::Mutex<std::collections::VecDeque<(String, PathBuf)>>,
    ready: std::sync::Condvar,
}

/// Decoding threads shared by all waveforms.
const WORKERS: usize = 3;

impl Queue {
    fn start(events: Sender<Event>, ctx: Context) -> Arc<Self> {
        let queue = Arc::new(Self::default());
        for _ in 0..WORKERS {
            let (queue, events, ctx) = (Arc::downgrade(&queue), events.clone(), ctx.clone());
            std::thread::spawn(move || {
                loop {
                    let Some(shared) = queue.upgrade() else { return };
                    let next = {
                        let waiting = shared.waiting.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        let (mut waiting, _) = shared
                            .ready
                            .wait_timeout_while(waiting, Duration::from_secs(5), |waiting| waiting.is_empty())
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        waiting.pop_back()
                    };
                    // Holding no reference while decoding lets the queue go with the studio.
                    drop(shared);
                    if let Some((key, path)) = next {
                        if events.send(Event::Wave(key, compute(&path))).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    }
                }
            });
        }
        queue
    }

    fn push(&self, key: String, path: PathBuf) {
        self.waiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back((key, path));
        self.ready.notify_one();
    }
}

/// Decodes an asset and reduces it to normalized peaks.
pub(super) fn compute(path: &Path) -> Result<Wave> {
    let bucket = (f64::from(audio::RATE) / PEAKS_PER_SECOND) as usize;
    let mut peaks = Vec::new();
    let mut current = 0.0_f32;
    let mut count = 0usize;
    let mut frames = 0u64;
    let mut consume = |[left, right]: [f32; 2]| -> Result<()> {
        current = current.max(left.abs()).max(right.abs());
        count += 1;
        frames += 1;
        if count == bucket {
            peaks.push(current);
            current = 0.0;
            count = 0;
        }
        ensure!(frames < u64::from(audio::RATE) * 6 * 3600, "Audio is too long");
        Ok(())
    };
    let ext = archive::extension(path).unwrap_or_default();
    if archive::VIDEO_EXTENSIONS.contains(&ext.as_str()) {
        media::decode_audio(path, &mut consume)?;
    } else {
        audio::decode(path, &mut consume)?;
    }
    if count > 0 {
        peaks.push(current);
    }
    let top = peaks.iter().copied().fold(0.0_f32, f32::max).max(0.1);
    for peak in &mut peaks {
        *peak /= top;
    }
    Ok(Wave {
        duration: frames as f64 / f64::from(audio::RATE),
        peaks,
    })
}

impl Studio {
    /// Returns the peaks of an asset, starting a background decode when needed.
    pub(super) fn wave(&mut self, asset: &str) -> Option<Arc<Wave>> {
        match self.waves.states.get(asset) {
            Some(WaveState::Ready(wave)) => return Some(wave.clone()),
            Some(_) => return None,
            None => {}
        }
        if self.waves.states.len() > 600 {
            // Forget finished peaks only: waiting and failed entries are not requested again.
            self.waves
                .states
                .retain(|_, state| !matches!(state, WaveState::Ready(_)));
        }
        let path = match self.store.path(asset) {
            Ok(path) => path,
            Err(_) => {
                self.waves.states.insert(asset.to_owned(), WaveState::Failed);
                return None;
            }
        };
        self.waves.states.insert(asset.to_owned(), WaveState::Loading);
        let (events, ctx) = (self.events.clone(), self.ctx.clone());
        self.waves
            .queue
            .get_or_insert_with(|| Queue::start(events, ctx))
            .push(asset.to_owned(), path);
        None
    }

    pub(super) fn wave_state(&self, asset: &str) -> Option<&WaveState> {
        self.waves.states.get(asset)
    }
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
        if from >= wave.peaks.len() {
            break;
        }
        let to = ((((x + 1) as f64) * per_px).floor() as usize)
            .max(from + 1)
            .min(wave.peaks.len());
        let peak = wave.peaks[from..to].iter().copied().fold(0.0_f32, f32::max);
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
