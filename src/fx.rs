//! Voice effects rendered offline exactly as the original builds them with
//! Web Audio (`audio-fx.js`): the same filter, shaper, compressor, delay and
//! reverb graphs, the WSOLA pitch shifter, level correction against the dry
//! take, dry/wet mixing and the final peak limit.
use crate::model::{Effect, EffectKind};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

type Signal = Vec<f32>;

// ---------- Pitch (WSOLA stretch, then linear resampling) ----------

fn wsola_stretch(input: &[f32], factor: f64, rate: f32) -> Signal {
    let frame = (f64::from(rate) * 0.04).round() as usize;
    let synthesis_hop = frame / 2;
    let analysis_hop = synthesis_hop as f64 / factor;
    let tolerance = (f64::from(rate) * 0.012).round() as i64;
    let out_length = (input.len() as f64 * factor).ceil() as usize;
    let mut out = vec![0.0f32; out_length + frame];
    let window: Vec<f32> = (0..frame).map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / frame as f64).cos()) as f32).collect();
    let sample = |i: i64| if i >= 0 && (i as usize) < input.len() { input[i as usize] } else { 0.0 };
    let mut previous = 0i64;
    let mut k = 0usize;
    while k * synthesis_hop < out_length {
        let nominal = (k as f64 * analysis_hop).round() as i64;
        let mut best = nominal;
        if k > 0 {
            let natural = previous + synthesis_hop as i64;
            let mut best_score = f64::NEG_INFINITY;
            let mut offset = -tolerance;
            while offset <= tolerance {
                let candidate = nominal + offset;
                let mut score = 0.0f64;
                let mut i = 0;
                while i < frame {
                    score += f64::from(sample(candidate + i as i64)) * f64::from(sample(natural + i as i64));
                    i += 4;
                }
                if score > best_score {
                    best_score = score;
                    best = candidate;
                }
                offset += 2;
            }
        }
        let at = k * synthesis_hop;
        for i in 0..frame {
            out[at + i] += sample(best + i as i64) * window[i];
        }
        previous = best;
        k += 1;
    }
    out.truncate(out_length);
    out
}

/// Changes the pitch by `semitones`, keeping the duration (`pitchShiftSamples`).
pub fn pitch_shift(input: &[f32], semitones: f32, rate: f32) -> Signal {
    let ratio = 2f64.powf(f64::from(semitones) / 12.0);
    let stretched = wsola_stretch(input, ratio, rate);
    let mut out = vec![0.0f32; input.len()];
    for (i, value) in out.iter_mut().enumerate() {
        let position = i as f64 * ratio;
        let i0 = position.floor() as usize;
        if i0 + 1 >= stretched.len() {
            break;
        }
        let fraction = (position - i0 as f64) as f32;
        *value = stretched[i0] * (1.0 - fraction) + stretched[i0 + 1] * fraction;
    }
    out
}

// ---------- Web Audio building blocks ----------

#[derive(Clone, Copy)]
enum Filter {
    Lowpass,
    Highpass,
    Peaking,
    Lowshelf,
    Highshelf,
}

/// `BiquadFilterNode` with the coefficients of the Web Audio specification.
fn biquad(signal: &mut [f32], kind: Filter, frequency: f32, q: f32, gain: f32, rate: f32) {
    let w0 = std::f64::consts::TAU * f64::from(frequency) / f64::from(rate);
    let (sin, cos) = w0.sin_cos();
    let a = 10f64.powf(f64::from(gain) / 40.0);
    let q = f64::from(q);
    let (b0, b1, b2, a0, a1, a2) = match kind {
        Filter::Lowpass | Filter::Highpass => {
            // Web Audio interprets the Q of these filters in decibels.
            let alpha = sin / (2.0 * 10f64.powf(q / 20.0));
            let (b0, b1) = if matches!(kind, Filter::Lowpass) { ((1.0 - cos) / 2.0, 1.0 - cos) } else { ((1.0 + cos) / 2.0, -(1.0 + cos)) };
            (b0, b1, b0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
        }
        Filter::Peaking => {
            let alpha = sin / (2.0 * q);
            (1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a)
        }
        Filter::Lowshelf | Filter::Highshelf => {
            let alpha = sin / 2.0 * 2f64.sqrt();
            let root = 2.0 * a.sqrt() * alpha;
            if matches!(kind, Filter::Lowshelf) {
                (
                    a * ((a + 1.0) - (a - 1.0) * cos + root),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                    a * ((a + 1.0) - (a - 1.0) * cos - root),
                    (a + 1.0) + (a - 1.0) * cos + root,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                    (a + 1.0) + (a - 1.0) * cos - root,
                )
            } else {
                (
                    a * ((a + 1.0) + (a - 1.0) * cos + root),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                    a * ((a + 1.0) + (a - 1.0) * cos - root),
                    (a + 1.0) - (a - 1.0) * cos + root,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos),
                    (a + 1.0) - (a - 1.0) * cos - root,
                )
            }
        }
    };
    let (b0, b1, b2, a1, a2) = (b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0);
    let (mut x1, mut x2, mut y1, mut y2) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for sample in signal.iter_mut() {
        let x = f64::from(*sample);
        let y = b0 * x + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
        (x2, x1, y2, y1) = (x1, x, y1, y);
        *sample = y as f32;
    }
}

fn distortion_curve(amount: f32) -> Vec<f32> {
    let n = 1024;
    (0..n)
        .map(|i| {
            let x = (i * 2) as f32 / n as f32 - 1.0;
            (1.0 + amount) * x / (1.0 + amount * x.abs())
        })
        .collect()
}

/// `WaveShaperNode` without oversampling.
fn shape(signal: &mut [f32], curve: &[f32]) {
    let last = curve.len() - 1;
    for sample in signal.iter_mut() {
        let v = last as f32 * 0.5 * (*sample + 1.0);
        *sample = if v <= 0.0 {
            curve[0]
        } else if v >= last as f32 {
            curve[last]
        } else {
            let k = v.floor() as usize;
            let f = v - k as f32;
            curve[k] * (1.0 - f) + curve[k + 1] * f
        };
    }
}

/// `DynamicsCompressorNode` with Chromium's static curve: an exponential knee
/// from the threshold up to threshold + knee, then the ratio, and its
/// automatic make-up gain; attack and release smooth the gain reduction.
fn compress(signal: &mut [f32], threshold: f32, knee: f32, ratio: f32, attack: f32, release: f32, rate: f32) {
    let db = |linear: f64| 20.0 * linear.max(1e-12).log10();
    let linear = |decibels: f64| 10f64.powf(decibels / 20.0);
    let linear_threshold = linear(f64::from(threshold));
    let knee_curve = |x: f64, k: f64| if x < linear_threshold { x } else { linear_threshold + (1.0 - (-k * (x - linear_threshold)).exp()) / k };
    let slope_at = |x: f64, k: f64| {
        if x < linear_threshold {
            return 1.0;
        }
        let x2 = x * 1.001;
        (db(knee_curve(x2, k)) - db(knee_curve(x, k))) / (db(x2) - db(x))
    };
    let knee_db = f64::from(threshold + knee);
    let knee_linear = linear(knee_db);
    let (mut low, mut high, mut k) = (0.1f64, 10_000.0f64, 5.0f64);
    for _ in 0..15 {
        if slope_at(knee_linear, k) < 1.0 / f64::from(ratio) {
            high = k;
        } else {
            low = k;
        }
        k = (low * high).sqrt();
    }
    let knee_out_db = db(knee_curve(knee_linear, k));
    let saturate = |x: f64| {
        if x < knee_linear {
            knee_curve(x, k)
        } else {
            linear(knee_out_db + (db(x) - knee_db) / f64::from(ratio))
        }
    };
    let makeup = (1.0 / saturate(1.0)).powf(0.6);
    // Chromium delays the signal by 6 ms while its detector sees it undelayed.
    let pre_delay = (0.006 * rate).round() as usize;
    let saturation_release = 0.0025 * f64::from(rate);
    let attack_frames = (f64::from(attack) * f64::from(rate)).max(1.0);
    // The adaptive release: a polynomial through four release zones.
    let release_frames = f64::from(release) * f64::from(rate);
    let [y1, y2, y3, y4] = [0.09, 0.16, 0.42, 0.98].map(|zone| release_frames * zone);
    let ka = 0.9999999999999998 * y1 + 1.843_221_968_432_392_3e-16 * y2 - 1.937_339_435_167_642_3e-16 * y3 + 8.824_516_011_816_245e-18 * y4;
    let kb = -1.578_832_035_284_588_8 * y1 + 2.330_583_703_207_428_6 * y2 - 0.914_119_420_484_042_9 * y3 + 0.162_367_752_561_203_2 * y4;
    let kc = 0.533_414_286_910_642_4 * y1 - 1.272_736_789_213_631 * y2 + 0.925_885_604_220_751_2 * y3 - 0.186_563_101_917_762_26 * y4;
    let kd = 0.087_834_631_382_072_34 * y1 - 0.169_416_296_792_562_2 * y2 + 0.085_880_579_515_952_72 * y3 - 0.004_298_914_105_462_83 * y4;
    let ke = -0.042_416_883_008_123_074 * y1 + 0.111_569_382_798_760_2 * y2 - 0.097_646_763_252_658_72 * y3 + 0.028_494_263_462_021_576 * y4;
    let half_pi = std::f64::consts::FRAC_PI_2;
    let (mut detector, mut gain, mut max_attack) = (1.0f64, 1.0f64, -1.0f64);
    let source = signal.to_vec();
    for start in (0..source.len()).step_by(32) {
        let desired = detector.clamp(1e-9, 1.0);
        let scaled_desired = desired.asin() / half_pi;
        let releasing = scaled_desired > gain;
        let difference = db(gain / scaled_desired);
        let envelope = if releasing {
            max_attack = -1.0;
            let x = 0.25 * (difference.clamp(-12.0, 0.0) + 12.0);
            let frames = ka + kb * x + kc * x * x + kd * x.powi(3) + ke * x.powi(4);
            linear(5.0 / frames.max(1.0))
        } else {
            if max_attack == -1.0 || max_attack < difference {
                max_attack = difference;
            }
            1.0 - (0.25 / max_attack.max(0.5)).powf(1.0 / attack_frames)
        };
        for index in start..(start + 32).min(source.len()) {
            let input = f64::from(source[index].abs());
            let attenuation = if input <= 0.0001 { 1.0 } else { saturate(input) / input };
            let attenuation_db = (-db(attenuation)).max(2.0);
            let release_rate = linear(attenuation_db / saturation_release) - 1.0;
            let rate = if attenuation > detector { release_rate } else { 1.0 };
            detector = (detector + (attenuation - detector) * rate).min(1.0);
            if envelope < 1.0 {
                gain += (scaled_desired - gain) * envelope;
            } else {
                gain = (gain * envelope).min(1.0);
            }
            let warped = (half_pi * gain).sin();
            let delayed = if index >= pre_delay { f64::from(source[index - pre_delay]) } else { 0.0 };
            signal[index] = (delayed * warped * makeup) as f32;
        }
    }
}

/// A `DelayNode` read with linear interpolation.
fn delayed(signal: &[f32], index: usize, delay: f32) -> f32 {
    // f32 holds every whole sample position only up to 2^24, under six minutes at 48 kHz.
    let position = index as f64 - f64::from(delay);
    if position < 0.0 {
        return 0.0;
    }
    let k = position.floor() as usize;
    let f = (position - k as f64) as f32;
    let a = signal.get(k).copied().unwrap_or(0.0);
    let b = signal.get(k + 1).copied().unwrap_or(0.0);
    a * (1.0 - f) + b * f
}

/// A delay whose output feeds back into its input; returns the delay output.
fn feedback_delay(input: &[f32], seconds: f32, feedback: f32, rate: f32) -> Signal {
    let delay = seconds * rate;
    let mut line = vec![0.0f32; input.len()];
    let mut out = vec![0.0f32; input.len()];
    for index in 0..input.len() {
        out[index] = delayed(&line, index, delay);
        // A cycle in a Web Audio graph returns one render quantum late.
        let returned = if index >= QUANTUM { out[index - QUANTUM] } else { 0.0 };
        line[index] = input[index] + feedback * returned;
    }
    out
}

/// The Web Audio render quantum.
const QUANTUM: usize = 128;

fn reverb_impulse(seconds: f32, decay: f32, seed: u32, rate: f32) -> Signal {
    let length = ((rate * seconds).round() as usize).max(1);
    let mut state = seed;
    (0..length)
        .map(|i| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (f64::from(state) / f64::from(u32::MAX) * 2.0 - 1.0) as f32;
            noise * (1.0 - i as f32 / length as f32).powf(decay)
        })
        .collect()
}

fn fft(data: &mut [(f64, f64)], inverse: bool) {
    let n = data.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            data.swap(i, j);
        }
    }
    let mut length = 2;
    while length <= n {
        let angle = std::f64::consts::TAU / length as f64 * if inverse { 1.0 } else { -1.0 };
        let (wr, wi) = (angle.cos(), angle.sin());
        for start in (0..n).step_by(length) {
            let (mut cr, mut ci) = (1.0, 0.0);
            for k in 0..length / 2 {
                let (ar, ai) = data[start + k];
                let (br, bi) = data[start + k + length / 2];
                let (tr, ti) = (br * cr - bi * ci, br * ci + bi * cr);
                data[start + k] = (ar + tr, ai + ti);
                data[start + k + length / 2] = (ar - tr, ai - ti);
                (cr, ci) = (cr * wr - ci * wi, cr * wi + ci * wr);
            }
        }
        length <<= 1;
    }
    if inverse {
        for value in data.iter_mut() {
            value.0 /= n as f64;
            value.1 /= n as f64;
        }
    }
}

/// `ConvolverNode` with its default impulse normalization.
#[cfg(test)]
fn convolve(input: &[f32], impulse: &[f32], rate: f32) -> Signal {
    convolve_kernel(input, &kernel(impulse, rate))
}

/// The normalized impulse response in the frequency domain, with its block size.
fn kernel(impulse: &[f32], rate: f32) -> (usize, Vec<(f64, f64)>) {
    let power = (impulse.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>() / impulse.len() as f64).sqrt().max(0.000125);
    let scale = (1.0 / power * 0.00125 * 44_100.0 / f64::from(rate)) as f32;
    let block = impulse.len().next_power_of_two();
    let size = block * 2;
    let mut kernel: Vec<(f64, f64)> = impulse.iter().map(|x| (f64::from(*x * scale), 0.0)).collect();
    kernel.resize(size, (0.0, 0.0));
    fft(&mut kernel, false);
    (block, kernel)
}

/// A synthetic reverb's kernel, computed once per process: the impulses never change.
fn reverb_kernel(seconds: f32, decay: f32, seed: u32, rate: f32) -> Arc<(usize, Vec<(f64, f64)>)> {
    type Kernels = Mutex<HashMap<(u32, u32, u32, u32), Arc<(usize, Vec<(f64, f64)>)>>>;
    static KERNELS: OnceLock<Kernels> = OnceLock::new();
    let key = (seconds.to_bits(), decay.to_bits(), seed, rate.to_bits());
    let kernels = KERNELS.get_or_init(Default::default);
    if let Some(kernel) = kernels.lock().unwrap_or_else(PoisonError::into_inner).get(&key) {
        return kernel.clone();
    }
    let kernel = Arc::new(kernel(&reverb_impulse(seconds, decay, seed, rate), rate));
    kernels.lock().unwrap_or_else(PoisonError::into_inner).insert(key, kernel.clone());
    kernel
}

fn convolve_kernel(input: &[f32], (block, kernel): &(usize, Vec<(f64, f64)>)) -> Signal {
    let block = *block;
    let size = kernel.len();
    let mut out = vec![0.0f32; input.len()];
    for start in (0..input.len()).step_by(block) {
        let end = (start + block).min(input.len());
        let mut chunk: Vec<(f64, f64)> = input[start..end].iter().map(|x| (f64::from(*x), 0.0)).collect();
        if chunk.iter().all(|value| value.0 == 0.0) {
            continue;
        }
        chunk.resize(size, (0.0, 0.0));
        fft(&mut chunk, false);
        for (value, kernel) in chunk.iter_mut().zip(kernel) {
            *value = (value.0 * kernel.0 - value.1 * kernel.1, value.0 * kernel.1 + value.1 * kernel.0);
        }
        fft(&mut chunk, true);
        for (offset, value) in chunk.iter().enumerate() {
            if let Some(slot) = out.get_mut(start + offset) {
                *slot += value.0 as f32;
            }
        }
    }
    out
}

fn scaled(signal: &[f32], gain: f32) -> Signal {
    signal.iter().map(|x| x * gain).collect()
}

fn add(target: &mut [f32], source: &[f32]) {
    for (a, b) in target.iter_mut().zip(source) {
        *a += b;
    }
}

/// The effect graph of `buildEffect`, reusing the padded wet buffer.
fn build(mut x: Signal, effect: &Effect, rate: f32) -> Signal {
    let p = &effect.parameters;
    match effect.kind {
        EffectKind::Pitch => x,
        EffectKind::Equalizer => {
            let bands = crate::voice::EQ_BANDS;
            for (index, frequency) in bands.iter().enumerate() {
                let kind = if index == 0 { Filter::Lowshelf } else if index == bands.len() - 1 { Filter::Highshelf } else { Filter::Peaking };
                let gain = p.gains.unwrap_or_default()[index];
                biquad(&mut x, kind, (*frequency as f32).min(rate * 0.45), 0.8, gain, rate);
            }
            x
        }
        EffectKind::Echo => {
            let delay = p.delay.unwrap_or(0.22);
            let feedback = p.feedback.unwrap_or(0.35);
            let repeats = if feedback > 0.0 { (0.001f32.ln() / feedback.ln()).ceil() as usize } else { 1 };
            let mut out = x.clone();
            for i in 1..=repeats {
                let gain = feedback.powi(i as i32 - 1);
                let seconds = delay * i as f32 * rate;
                for (index, value) in out.iter_mut().enumerate() {
                    *value += delayed(&x, index, seconds) * gain;
                }
            }
            out
        }
        EffectKind::Telephone => {
            biquad(&mut x, Filter::Highpass, 300.0, 0.7, 0.0, rate);
            biquad(&mut x, Filter::Lowpass, 3400.0, 0.7, 0.0, rate);
            biquad(&mut x, Filter::Peaking, 1500.0, 0.5, 1.0, rate);
            compress(&mut x, -22.0, 12.0, 3.5, 0.006, 0.1, rate);
            x
        }
        EffectKind::Robot => {
            let ring: Signal = x
                .iter()
                .enumerate()
                .map(|(index, value)| value * (std::f64::consts::TAU * 60.0 * index as f64 / f64::from(rate)).sin() as f32)
                .collect();
            let echo = feedback_delay(&ring, 0.011, 0.45, rate);
            ring.iter().zip(&echo).map(|(a, b)| (a + b) * 1.2).collect()
        }
        EffectKind::Radio => {
            biquad(&mut x, Filter::Highpass, 450.0, 0.7, 0.0, rate);
            biquad(&mut x, Filter::Lowpass, 3000.0, 0.7, 0.0, rate);
            biquad(&mut x, Filter::Peaking, 1700.0, 1.0, 7.0, rate);
            shape(&mut x, &distortion_curve(25.0));
            compress(&mut x, -30.0, 30.0, 8.0, 0.003, 0.25, rate);
            scaled(&x, 1.3)
        }
        EffectKind::Monster => {
            biquad(&mut x, Filter::Lowshelf, 220.0, 0.7, 8.0, rate);
            biquad(&mut x, Filter::Lowpass, 2600.0, 0.7, 0.0, rate);
            shape(&mut x, &distortion_curve(6.0));
            scaled(&x, 1.2)
        }
        EffectKind::Thoughts => {
            biquad(&mut x, Filter::Highpass, 110.0, 0.7, 0.0, rate);
            biquad(&mut x, Filter::Highshelf, 5200.0, 0.7, 5.0, rate);
            let mut out = scaled(&x, 0.82);
            add(&mut out, &scaled(&feedback_delay(&x, 0.14, 0.28, rate), 0.3));
            add(&mut out, &scaled(&convolve_kernel(&x, &reverb_kernel(0.65, 3.8, 17, rate)), 0.2));
            out
        }
        EffectKind::Cave => {
            let predelay: Signal = (0..x.len()).map(|index| delayed(&x, index, 0.045 * rate)).collect();
            let mut out = scaled(&x, 0.55);
            add(&mut out, &scaled(&convolve_kernel(&predelay, &reverb_kernel(1.9, 2.25, 41, rate)), 0.75));
            out
        }
        EffectKind::BehindDoor => {
            biquad(&mut x, Filter::Lowpass, 650.0, 0.85, 0.0, rate);
            biquad(&mut x, Filter::Lowshelf, 180.0, 0.7, 3.0, rate);
            scaled(&x, 0.92)
        }
        EffectKind::Megaphone => {
            biquad(&mut x, Filter::Highpass, 420.0, 0.7, 0.0, rate);
            biquad(&mut x, Filter::Lowpass, 3400.0, 0.7, 0.0, rate);
            biquad(&mut x, Filter::Peaking, 1500.0, 1.7, 10.0, rate);
            shape(&mut x, &distortion_curve(10.0));
            compress(&mut x, -24.0, 5.0, 7.0, 0.004, 0.08, rate);
            scaled(&x, 1.1)
        }
    }
}

/// `DublineVoiceLevel.correction`: one gain matching the processed speech to the dry take.
fn correction(reference: &[f32], processed: &[f32], rate: f32) -> f32 {
    let window = ((rate * 0.02).round() as usize).max(1);
    let frames: Vec<(usize, usize, f32)> = (0..reference.len())
        .step_by(window)
        .map(|at| {
            let stop = (at + window).min(reference.len());
            let energy: f32 = reference[at..stop].iter().map(|x| x * x).sum();
            (at, stop, (energy / (stop - at) as f32).sqrt())
        })
        .collect();
    let maximum = frames.iter().map(|frame| frame.2).fold(0.0, f32::max);
    let gate = (maximum * 0.15).max(1e-6);
    let (mut input, mut output, mut count) = (0.0f64, 0.0f64, 0usize);
    for &(at, stop, rms) in &frames {
        if rms >= gate {
            for i in at..stop {
                input += f64::from(reference[i]).powi(2);
                output += f64::from(processed.get(i).copied().unwrap_or(0.0)).powi(2);
                count += 1;
            }
        }
    }
    let dry = if count > 0 { (input / count as f64).sqrt() as f32 } else { 0.0 };
    let wet = if count > 0 { (output / count as f64).sqrt() as f32 } else { 0.0 };
    let gain = if wet > 1e-9 && dry > 0.0 { (if dry < 0.001 { 1.0 } else { 2.0f32 }).min(dry / wet) } else { 1.0 };
    let peak = processed.iter().fold(0.0f32, |peak, x| peak.max(x.abs()));
    if peak > 0.95 { gain.min(0.95 / peak) } else { gain }
}

fn limit_peak(signal: &mut [f32]) {
    let peak = signal.iter().fold(0.0f32, |peak, x| peak.max(x.abs()));
    if peak > 0.95 {
        let k = 0.95 / peak;
        for x in signal.iter_mut() {
            *x *= k;
        }
    }
}

/// `renderVoice`: one effect over a (pitched) take, mixed dry/wet.
fn render_voice(input: &[f32], effect: Option<&Effect>, pitch: f32, rate: f32, unscaled: bool) -> Signal {
    let dry = if pitch != 0.0 { pitch_shift(input, pitch, rate) } else { input.to_vec() };
    let Some(effect) = effect.filter(|effect| effect.amount > 0.0) else { return dry };
    if effect.kind == EffectKind::Equalizer && effect.parameters.gains.unwrap_or_default().iter().all(|gain| *gain == 0.0) {
        return dry;
    }
    let total = pitch
        + match effect.kind {
            EffectKind::Pitch => effect.parameters.semitones.unwrap_or(0.0),
            EffectKind::Monster => -6.0,
            _ => 0.0,
        };
    // Tails are decimal seconds in the original; drop the f32 noise before rounding up.
    let tail = (f64::from(crate::voice::tail(effect)) * 1e6).round() / 1e6;
    let extra = (tail * f64::from(rate) - 1e-9).ceil() as usize;
    let mut wet = if total == pitch {
        let mut wet = Vec::with_capacity(dry.len() + extra);
        wet.extend_from_slice(&dry);
        wet
    } else {
        pitch_shift(input, total, rate)
    };
    wet.resize(wet.len() + extra, 0.0);
    let mut processed = build(wet, effect, rate);
    let gain = if unscaled { 1.0 } else { correction(&dry, &processed, rate) };
    let amount = effect.amount;
    for (index, sample) in processed.iter_mut().enumerate() {
        *sample = *sample * gain * amount + dry.get(index).copied().unwrap_or(0.0) * (1.0 - amount);
    }
    if !unscaled {
        limit_peak(&mut processed);
    }
    processed
}

/// `renderChain`: pitch, then every active effect in order, levelled once.
pub fn render_chain(input: &[f32], pitch: f32, effects: &[&Effect], rate: f32) -> Signal {
    match effects {
        [] => render_voice(input, None, pitch, rate, false),
        [effect] => render_voice(input, Some(effect), pitch, rate, false),
        _ => {
            let dry = if pitch != 0.0 { pitch_shift(input, pitch, rate) } else { input.to_vec() };
            let mut current = dry.clone();
            for effect in effects {
                current = render_voice(&current, Some(effect), 0.0, rate, true);
            }
            let gain = correction(&dry, &current, rate);
            for sample in current.iter_mut() {
                *sample *= gain;
            }
            limit_peak(&mut current);
            current
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voice(seconds: f32) -> Signal {
        (0..(48_000.0 * seconds) as usize)
            .map(|i| {
                // A voice-like buzz: harmonics of 150 Hz up to 4.5 kHz.
                let t = i as f32 / 48_000.0;
                (1..=30).map(|n| 0.25 / n as f32 * (std::f32::consts::TAU * 150.0 * n as f32 * t).sin()).sum::<f32>()
            })
            .collect()
    }

    fn rms(signal: &[f32]) -> f32 {
        (signal.iter().map(|x| x * x).sum::<f32>() / signal.len() as f32).sqrt()
    }

    #[test]
    fn every_effect_keeps_the_level_and_adds_its_tail() {
        let input = voice(1.0);
        for kind in EffectKind::ALL {
            let mut effect = Effect::new(kind);
            if kind == EffectKind::Pitch {
                effect.parameters.semitones = Some(3.0);
            }
            if kind == EffectKind::Equalizer {
                effect.parameters.gains = Some([6.0, 0.0, -3.0, 0.0, 2.0]);
            }
            let out = render_chain(&input, 0.0, &[&effect], 48_000.0);
            assert!(out.len() >= input.len() + (crate::voice::tail(&effect) * 48_000.0) as usize, "{kind:?} tail");
            assert!(out.iter().all(|x| x.is_finite() && x.abs() <= 0.951), "{kind:?} peak");
            let level = rms(&out[..input.len()]) / rms(&input);
            assert!((0.4..=2.05).contains(&level), "{kind:?} level {level}");
        }
    }

    #[test]
    fn webaudio_building_blocks_behave() {
        // A 300 Hz high-pass removes most of 50 Hz and keeps 3 kHz.
        let tone = |hz: f32| -> Signal { (0..48_000).map(|i| (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin()).collect() };
        let mut low = tone(50.0);
        biquad(&mut low, Filter::Highpass, 300.0, 0.7, 0.0, 48_000.0);
        let mut high = tone(3000.0);
        biquad(&mut high, Filter::Highpass, 300.0, 0.7, 0.0, 48_000.0);
        assert!(rms(&low[24_000..]) < 0.05 && rms(&high[24_000..]) > 0.65);
        // A pitch shift keeps the duration.
        assert_eq!(pitch_shift(&tone(220.0), 5.0, 48_000.0).len(), 48_000);
        // The convolver's normalization gives a unit impulse response a sensible level.
        let mut click = vec![0.0f32; 4_800];
        click[0] = 1.0;
        let wet = convolve(&click, &reverb_impulse(0.65, 3.8, 17, 48_000.0), 48_000.0);
        assert!(wet.iter().any(|x| x.abs() > 0.0) && wet.iter().all(|x| x.abs() < 1.0));
    }

    #[test]
    fn level_correction_matches_the_speech_and_never_lifts_silence() {
        // Speech between two silences, as `voice-level.test.js` builds it.
        let speech = |level: f32| -> Signal { (0..4_800).map(|i| if !(960..=3_800).contains(&i) { 0.0 } else { level * (i as f32 * 0.12).sin() }).collect() };
        let dry = speech(0.1);
        let wet: Signal = dry.iter().map(|x| x * 4.0).collect();
        assert!((correction(&dry, &wet, 48_000.0) - 0.25).abs() < 1e-6);
        // A long loud tail after the take does not count.
        let mut tail = wet.clone();
        tail.resize(24_000, 0.4);
        assert!((correction(&dry, &tail, 48_000.0) - 0.25).abs() < 1e-6);
        // Near silence is not lifted, the lift stops at 2× and the peak stays under 0.95.
        assert_eq!(correction(&speech(1e-5), &speech(1e-6), 48_000.0), 1.0);
        assert_eq!(correction(&speech(0.2), &speech(0.001), 48_000.0), 2.0);
        let mut spike = speech(0.6);
        spike[2_000] = 3.0;
        assert!(correction(&speech(0.8), &spike, 48_000.0) * 3.0 <= 0.95 + 1e-6);
        assert_eq!(correction(&[0.0; 20], &[0.0; 20], 48_000.0), 1.0);
        // A take shorter than one window still gets a finite, exact correction.
        let short = [0.02, -0.03, 0.01];
        assert_eq!(correction(&short, &short.map(|x| x * 2.0), 48_000.0), 0.5);
    }

    #[test]
    fn delays_are_sample_exact_and_interpolated() {
        let signal: Signal = (0..2_000).map(|i| (i % 97) as f32).collect();
        for index in 0..2_000 {
            assert_eq!(delayed(&signal, index, 480.0), if index < 480 { 0.0 } else { signal[index - 480] });
        }
        // A quarter sample between two samples; nothing sounds before the start.
        assert_eq!(delayed(&[1.0, 3.0, 5.0], 2, 0.75), 3.5);
        assert_eq!(delayed(&[1.0, 3.0, 5.0], 0, 0.75), 0.0);
        // An echo of 11 ms (528 samples); a Web Audio cycle repeats it one render quantum later.
        let mut click = vec![0.0; 2_400];
        click[0] = 1.0;
        let echoes = feedback_delay(&click, 0.011, 0.45, 48_000.0);
        for (at, level) in [(528, 1.0), (2 * 528 + 128, 0.45), (3 * 528 + 2 * 128, 0.2025)] {
            assert!((echoes[at] - level).abs() < 1e-3, "{at}: {}", echoes[at]);
        }
        assert!(echoes[..527].iter().chain(&echoes[530..1_183]).all(|x| *x == 0.0));
    }

    #[test]
    fn delays_stay_sample_exact_in_recordings_of_ten_minutes() {
        // f32 holds every whole number only up to 2^24, 349.5 s at 48 kHz.
        for start in [1usize << 24, 600 * 48_000 - 1_000] {
            let mut signal = vec![0.0; start + 1_000];
            for index in start - 480..start + 1_000 {
                signal[index] = (index % 97) as f32;
            }
            for index in start..start + 1_000 {
                assert_eq!(delayed(&signal, index, 480.0), signal[index - 480], "sample {index}");
            }
        }
    }

    /// The compressor's steady output for a constant input of `level` dBFS, in dB.
    fn compressed(level: f32, threshold: f32, knee: f32, ratio: f32) -> f32 {
        let mut signal = vec![10f32.powf(level / 20.0); 96_000];
        compress(&mut signal, threshold, knee, ratio, 0.006, 0.1, 48_000.0);
        20.0 * signal[95_999].log10()
    }

    #[test]
    fn the_compressor_follows_its_ratio_and_makes_up_the_gain() {
        // The settings of Telephone, Radio and Megaphone.
        for (threshold, knee, ratio) in [(-22.0, 12.0, 3.5), (-30.0, 30.0, 8.0), (-24.0, 5.0, 7.0)] {
            let output = |level: f32| compressed(level, threshold, knee, ratio);
            let makeup = output(-50.0) + 50.0;
            assert!(makeup > 0.0, "{threshold} dB: {makeup}");
            // Below the threshold only the make-up gain applies.
            assert!((output(threshold - 1.0) - (threshold - 1.0) - makeup).abs() < 0.05);
            // The make-up is the reduction of full scale to the power of 0.6 (Web Audio §1.19).
            let reduction = makeup - output(0.0);
            assert!((makeup - 0.6 * reduction).abs() < 0.05, "{makeup} {reduction}");
            // Past the knee, a decibel in is 1/ratio out.
            let top = threshold + knee;
            if top < 0.0 {
                assert!(((output(0.0) - output(top)) - -top / ratio).abs() < 0.05, "{threshold} dB");
            }
        }
        // The detector looks 6 ms ahead: the sound comes that much later.
        let mut step = vec![0.5; 4_800];
        compress(&mut step, -22.0, 12.0, 3.5, 0.006, 0.1, 48_000.0);
        assert_eq!(step.iter().position(|x| *x != 0.0), Some(288));
    }

    #[test]
    fn effects_survive_tiny_and_full_scale_recordings() {
        let effect = |kind| {
            let mut effect = Effect::new(kind);
            effect.parameters.semitones = Some(12.0);
            effect.parameters.gains = Some([12.0; 5]);
            effect
        };
        // Shorter than one sample, the filter memory, a compressor block and a pitch window.
        for length in [0usize, 1, 2, 31, 129, 1_500, 4_000] {
            let input: Signal = (0..length).map(|i| if i / 37 % 2 == 0 { 1.0 } else { -1.0 }).collect();
            for kind in EffectKind::ALL {
                for pitch in [0.0, 12.0, -12.0] {
                    let out = render_chain(&input, pitch, &[&effect(kind)], 48_000.0);
                    let tail = f64::from(crate::voice::tail(&effect(kind))) * 48_000.0;
                    assert!((out.len() as f64 - length as f64 - tail).abs() <= 1.0, "{kind:?} on {length} samples");
                    assert!(out.iter().all(|x| x.is_finite() && x.abs() <= 0.951), "{kind:?} on {length} samples at {pitch}");
                }
            }
            let all = EffectKind::ALL.map(effect);
            let out = render_chain(&input, 5.0, &all.each_ref(), 48_000.0);
            assert!(out.len() >= length && out.iter().all(|x| x.is_finite() && x.abs() <= 0.951));
        }
    }
}
