//! Voice leveling: K-weighted, two-stage gated loudness (ITU-R BS.1770 adaptation),
//! a 4× true-peak estimate and a conservative voicing check, as in the original.

/// One measurement of a processed take.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    pub lufs: Option<f64>,
    pub peak: f64,
    pub true_peak: f64,
    pub duration: f64,
    pub voiced: bool,
}

fn coefficients(rate: f64) -> [[f64; 5]; 2] {
    let k = (std::f64::consts::PI * 1681.974450955532 / rate).tan();
    let q = 0.7071752369554193;
    let high = 10f64.powf(3.99984385397 / 20.0);
    let middle = high.powf(0.499666774155);
    let divisor = 1.0 + k / q + k * k;
    let shelf = [
        (high + middle * k / q + k * k) / divisor,
        2.0 * (k * k - high) / divisor,
        (high - middle * k / q + k * k) / divisor,
        2.0 * (k * k - 1.0) / divisor,
        (1.0 - k / q + k * k) / divisor,
    ];
    let h = (std::f64::consts::PI * 38.13547087614 / rate).tan();
    let d = 1.0 + h / 0.5003270373253953 + h * h;
    [shelf, [1.0, -2.0, 1.0, 2.0 * (h * h - 1.0) / d, (1.0 - h / 0.5003270373253953 + h * h) / d]]
}

/// BS.1770 Annex 2: the first half of the 48-tap interpolating FIR, by phase.
const FIRST_HALF: [[f64; 4]; 6] = [
    [0.001708984375, -0.0291748046875, -0.0189208984375, -0.00830078125],
    [0.010986328125, 0.029296875, 0.0330810546875, 0.014892578125],
    [-0.0196533203125, -0.0517578125, -0.0582275390625, -0.026611328125],
    [0.033203125, 0.089111328125, 0.1015625, 0.047607421875],
    [-0.0594482421875, -0.16650390625, -0.2003173828125, -0.102294921875],
    [0.1373291015625, 0.465087890625, 0.77978515625, 0.97216796875],
];

fn taps() -> [[f64; 4]; 12] {
    let mut rows = [[0.0; 4]; 12];
    for (index, row) in FIRST_HALF.iter().enumerate() {
        rows[index] = *row;
        let mut mirrored = *row;
        mirrored.reverse();
        rows[11 - index] = mirrored;
    }
    rows
}

/// Never boosts unvoiced or ambiguous material; this is not speech recognition.
fn voiced(audio: &[[f32; 2]], rate: f64) -> bool {
    let (from, to) = (0usize, audio.len());
    let step = ((rate / 12000.0).round() as usize).max(1);
    let effective = rate / step as f64;
    let size = ((to - from) / step).min((effective * 0.04).round() as usize);
    if (size as f64) < effective * 0.02 {
        return false;
    }
    let frames = ((to - from) / (size * step)).clamp(1, 8);
    for frame in 0..frames {
        let begin = from + (to - from - size * step) * frame / (frames - 1).max(1);
        let mut samples: Vec<f64> = (0..size)
            .map(|i| {
                let [left, right] = audio[begin + i * step];
                (f64::from(left) + f64::from(right)) * 0.5
            })
            .collect();
        let mean = samples.iter().sum::<f64>() / size as f64;
        let mut energy = 0.0;
        for sample in &mut samples {
            *sample -= mean;
            energy += *sample * *sample;
        }
        if energy < size as f64 * 0.000001 {
            continue;
        }
        let minimum = (effective / 400.0).round() as usize;
        let (mut previous, mut before) = (-2.0f64, -2.0f64);
        for lag in minimum..=(effective / 65.0).round() as usize {
            let (mut product, mut left, mut right) = (0.0, 0.0, 0.0);
            for i in lag..size {
                product += samples[i] * samples[i - lag];
                left += samples[i] * samples[i];
                right += samples[i - lag] * samples[i - lag];
            }
            let norm = (left * right).sqrt();
            let correlation = product / if norm == 0.0 { 1.0 } else { norm };
            if lag > minimum + 1 && previous > 0.5 && previous >= before && previous > correlation {
                return true;
            }
            before = previous;
            previous = correlation;
        }
    }
    false
}

/// Measures interleaved stereo frames at `rate`.
pub fn level(frames: &[[f32; 2]], rate: u32) -> Option<Level> {
    if frames.is_empty() || rate == 0 {
        return None;
    }
    let rate = f64::from(rate);
    let length = frames.len();
    let filters = coefficients(rate);
    let mut states = [[[0.0f64; 2]; 2]; 2];
    let hop = ((rate * 0.1).round() as usize).max(1);
    let mut blocks = Vec::new();
    let (mut part, mut count, mut total, mut peak) = (0.0, 0usize, 0.0, 0.0f64);
    let mut mono = true;
    for frame in frames {
        mono &= frame[0] == frame[1];
        let mut energy = 0.0;
        for (c, &sample) in frame.iter().enumerate() {
            let mut value = f64::from(sample);
            if !value.is_finite() {
                return None;
            }
            peak = peak.max(value.abs());
            for (stage, [b0, b1, b2, a1, a2]) in filters.iter().enumerate() {
                let state = &mut states[c][stage];
                let output = b0 * value + state[0];
                state[0] = b1 * value - a1 * output + state[1];
                state[1] = b2 * value - a2 * output;
                value = output;
            }
            energy += value * value;
        }
        part += energy;
        total += energy;
        count += 1;
        if count == hop {
            blocks.push(part / count as f64);
            count = 0;
            part = 0.0;
        }
    }
    let energies: Vec<f64> = if length < 4 * hop {
        vec![total / length as f64]
    } else {
        (0..blocks.len() - 3).map(|i| (blocks[i] + blocks[i + 1] + blocks[i + 2] + blocks[i + 3]) / 4.0).collect()
    };
    let loudness = |energy: f64| if energy > 0.0 { -0.691 + 10.0 * energy.log10() } else { f64::NEG_INFINITY };
    let absolute: Vec<f64> = energies.into_iter().filter(|energy| loudness(*energy) > -70.0).collect();
    let preliminary = if absolute.is_empty() { f64::NEG_INFINITY } else { loudness(absolute.iter().sum::<f64>() / absolute.len() as f64) };
    let gated: Vec<f64> = absolute.into_iter().filter(|energy| loudness(*energy) > preliminary - 10.0).collect();
    let lufs = (!gated.is_empty()).then(|| loudness(gated.iter().sum::<f64>() / gated.len() as f64));
    let mut true_peak = peak;
    let taps = taps();
    // Read one interleaved frame for all four phases. A long recording
    // needs no extra full-length channel buffers, and mono only one pass.
    let channels: &[usize] = if mono { &[0] } else { &[0, 1] };
    for &channel in channels {
        for i in 0..length + 11 {
            let first = (i + 1).saturating_sub(length);
            let last = i.min(11);
            let mut values = [0.0f64; 4];
            for tap in first..=last {
                let sample = f64::from(frames[i - tap][channel]);
                for phase in 0..4 {
                    values[phase] += sample * taps[tap][phase];
                }
            }
            for value in values {
                true_peak = true_peak.max(value.abs());
            }
        }
    }
    Some(Level { lufs, peak, true_peak, duration: length as f64 / rate, voiced: voiced(frames, rate) })
}

/// The leveling gain: −20 LUFS within ±6 dB, never above −2 dBTP-ish 0.8 true peak.
pub fn gain(level: Option<Level>) -> f32 {
    let Some(level) = level else { return 1.0 };
    let ceiling = 0.8 / level.true_peak.max(0.000001);
    let gain = match level.lufs {
        Some(lufs) if level.duration >= 0.12 && lufs >= -40.0 && level.peak >= 0.006 => {
            let correction = (-20.0 - lufs).clamp(-6.0, 6.0);
            let boost = if !level.voiced && correction > 0.0 { 1.0 } else { 10f64.powf(correction / 20.0) };
            boost.min(ceiling)
        }
        _ => ceiling.min(1.0),
    };
    gain as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(amplitude: f32, hz: f32, seconds: f32) -> Vec<[f32; 2]> {
        (0..(48_000.0 * seconds) as usize)
            .map(|i| {
                let value = amplitude * (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin();
                [value, value]
            })
            .collect()
    }

    #[test]
    fn interleaved_peaks_match_separate_channels_including_short_tails() {
        assert!(level(&[[0.1, -0.3]], 0).is_none());
        let taps = taps();
        for length in [1, 2, 11, 12, 13, 777, 19_200] {
            let mut frames = tone(0.125, 330.0, 0.5);
            frames.truncate(length);
            frames[length - 1][1] = 0.85;
            if length > 1 {
                frames[length - 2][1] = 0.8;
            }
            let measured = level(&frames, 48_000).unwrap();
            let mut peak = measured.peak;
            for channel in 0..2 {
                for phase in 0..4 {
                    for i in 0..length + 11 {
                        let mut value = 0.0;
                        for (tap, row) in taps.iter().enumerate() {
                            if let Some(frame) = i.checked_sub(tap).and_then(|index| frames.get(index)) {
                                value += f64::from(frame[channel]) * row[phase];
                            }
                        }
                        peak = peak.max(value.abs());
                    }
                }
            }
            assert_eq!(measured.true_peak, peak);
        }
    }

    #[test]
    fn quiet_voices_rise_and_loud_ones_fall_within_limits() {
        let quiet = level(&tone(0.02, 220.0, 2.0), 48_000).expect("level");
        assert!(quiet.voiced);
        assert!(quiet.lufs.is_some_and(|lufs| lufs < -30.0));
        assert!((gain(Some(quiet)) - 10f32.powf(6.0 / 20.0)).abs() < 0.01, "boost stops at +6 dB");
        let loud = level(&tone(0.7, 220.0, 2.0), 48_000).expect("level");
        let reduced = gain(Some(loud));
        assert!(reduced < 1.0 && reduced >= 10f32.powf(-6.0 / 20.0) - 0.01);
        let silence = level(&vec![[0.0; 2]; 48_000], 48_000).expect("level");
        assert!(silence.lufs.is_none());
        assert_eq!(gain(Some(silence)), 1.0);
    }
}
