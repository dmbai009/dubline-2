//! Local draft grouping, not speaker identification. Estimate pitch and coarse
//! spectral shape only on voiced windows. All resulting labels need review.
use super::*;
use crate::audio::{Mixer, RATE, Stereo};
use std::collections::BTreeMap;

const BANDS: usize = 24;
#[derive(Clone, Copy, Debug)]
struct Voice {
    pitch: f32,
    shape: [f32; BANDS],
}

fn distance(a: Voice, b: Voice) -> f32 {
    let shape: f32 = a.shape.iter().zip(b.shape).skip(5).map(|(x, y)| (x - y).powi(2)).sum();
    shape + (a.pitch - b.pitch).powi(2) * 0.10
}

fn signature(samples: &[Stereo]) -> Option<Voice> {
    // Average 3:1 to 16 kHz and retain up to 16 energetic, periodic 40 ms windows.
    const N: usize = 640;
    let count = (samples.len() / (N * 3)).min(42);
    if count < 3 {
        return None;
    }
    let mut frames = Vec::new();
    for w in 0..count {
        let first = w * (samples.len() - N * 3) / (count - 1);
        let mut x = [0f32; N];
        for (s, block) in x.iter_mut().zip(samples[first..].chunks_exact(3)) {
            *s = block.iter().map(|p| p[0] + p[1]).sum::<f32>() / 6.;
        }
        let mean = x.iter().sum::<f32>() / N as f32;
        x.iter_mut().for_each(|s| *s -= mean);
        let energy = x.iter().map(|s| s * s).sum::<f32>();
        if !energy.is_finite() || energy < 0.001 {
            continue;
        }
        let mut best = 0.;
        let mut period = 0;
        for lag in 36..=202 {
            let (mut dot, mut norm) = (0., 0.);
            for i in 0..420 {
                let (a, b) = (x[i], x[i + lag]);
                dot += a * b;
                norm += a * a + b * b;
            }
            let score = 2. * dot / (norm + 1e-9) - lag as f32 * 0.0005;
            if score > best {
                best = score;
                period = lag;
            }
        }
        if best < 0.40 {
            continue;
        }
        frames.push((best * energy.sqrt(), period, x, energy));
    }
    frames.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut voiced = Vec::new();
    for (_, period, mut x, energy) in frames.into_iter().take(16) {
        // Broad log-frequency bands, with multiple probes per band.
        let edges = [
            100, 175, 250, 325, 400, 500, 600, 725, 850, 1000, 1200, 1400, 1650, 1900, 2200, 2550, 2950, 3400, 3900,
            4400, 5000, 5600, 6200, 6900, 7600,
        ];
        for (i, s) in x.iter_mut().enumerate() {
            *s *= 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / N as f32).cos();
        }
        let mut shape = [0.; BANDS];
        for (i, value) in shape.iter_mut().enumerate() {
            for freq in (edges[i]..edges[i + 1]).step_by(25) {
                let c = 2. * (std::f32::consts::TAU * freq as f32 / 16000.).cos();
                let (mut a, mut b) = (0., 0.);
                for sample in x {
                    (a, b) = (sample + c * a - b, a);
                }
                *value += (a * a + b * b - c * a * b).max(0.);
            }
            *value = (0.0001 + *value / energy / N as f32).ln();
        }
        let mean = shape.iter().sum::<f32>() / BANDS as f32;
        for v in &mut shape {
            *v = (*v - mean) / 8.;
        }
        voiced.push(Voice {
            pitch: (16000. / period as f32).log2(),
            shape,
        });
    }
    if voiced.len() < 3 {
        return None;
    }
    voiced.sort_by(|a, b| a.pitch.total_cmp(&b.pitch));
    let mut center = voiced[voiced.len() / 2];
    for i in 0..BANDS {
        center.shape[i] = voiced.iter().map(|v| v.shape[i]).sum::<f32>() / voiced.len() as f32;
    }
    Some(center)
}

fn prototypes(samples: &[(u64, Voice)], k: usize) -> Vec<Voice> {
    let Some((_, first)) = samples.first() else {
        return vec![];
    };
    let mut centers = vec![*first];
    for _ in 1..k {
        let (d, c) = samples
            .iter()
            .map(|(_, s)| {
                let nearest = centers.iter().map(|c| distance(*s, *c)).fold(f32::INFINITY, f32::min);
                (nearest, *s)
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap();
        if d < 0.02 {
            break;
        }
        centers.push(c);
    }
    for _ in 0..6 {
        let mut sums = vec![
            (
                0usize,
                Voice {
                    pitch: 0.,
                    shape: [0.; BANDS]
                }
            );
            centers.len()
        ];
        for (_, s) in samples {
            let i = centers
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| distance(**a, *s).total_cmp(&distance(**b, *s)))
                .unwrap()
                .0;
            let (n, v) = &mut sums[i];
            *n += 1;
            v.pitch += s.pitch;
            for (x, y) in v.shape.iter_mut().zip(s.shape) {
                *x += y;
            }
        }
        for ((n, mut v), center) in sums.into_iter().zip(&mut centers) {
            if n > 0 {
                v.pitch /= n as f32;
                v.shape.iter_mut().for_each(|x| *x /= n as f32);
                *center = v;
            }
        }
    }
    centers
}

pub(super) fn unassigned(name: &str) -> bool {
    matches!(name.trim(), "" | "Character" | "Персонаж" | "Без роли" | "Без ролі")
}

pub(super) fn suggest(scene: &Scene, store: &Store, cache: &MixCache, args: &Value) -> Result<Vec<Row>> {
    let speakers = args
        .get("speakers")
        .map_or(Some(3), Value::as_u64)
        .context("Expected speaker count")?;
    ensure!((1..=32).contains(&speakers), "Choose 1..32 voices");
    let mut seeds = BTreeMap::new();
    if let Some(items) = args.get("examples") {
        for item in items.as_array().context("Expected examples")? {
            let id = item["lineId"].as_u64().context("Expected example lineId")?;
            let role = item["role"].as_str().context("Expected example role")?.trim();
            ensure!(!role.is_empty() && seeds.insert(id, role).is_none(), "Invalid example");
        }
    }
    let mut rows = Vec::new();
    let mut targets = Vec::new();
    let mut references = Vec::new();
    let mut counts = BTreeMap::new();
    for l in &scene.lines {
        let example = seeds.remove(&l.id);
        if let Some(role) = example
            && l.character != role
        {
            ensure!(unassigned(&l.character), "Examples cannot replace named roles");
            rows.push(Row::role(l.id, role, true));
        }
        if unassigned(&l.character) && example.is_none() {
            targets.push(l);
        } else {
            let role = example.unwrap_or(&l.character);
            let n = counts.entry(role).or_insert(0);
            if *n < 6 || example.is_some() {
                references.push((l, role));
                *n += 1;
            }
        }
    }
    ensure!(seeds.is_empty(), "Unknown example lineId");
    if targets.is_empty() {
        return Ok(rows);
    }
    ensure!(
        targets.len() + references.len() <= 2500,
        "Use a smaller scene (up to 2500 cues including references)"
    );
    let path = store.path(scene.original_audio().context("No original audio in this scene")?)?;
    let mut original = Mixer::reference_cached(&path, scene.mix.original.offset, cache)?;
    let mut buf = Vec::new();
    let mut read = |l: &Line| -> Result<Option<Voice>> {
        let duration = (l.end - l.start).min(3.);
        let start = (l.start + l.end - duration) * 0.5;
        buf.resize((duration * RATE as f64) as usize, [0.; 2]);
        original.render((start * RATE as f64).round() as u64, &mut buf)?;
        Ok(signature(&buf))
    };
    let mut names = BTreeMap::<String, Vec<Voice>>::new();
    for (l, role) in references {
        if let Some(v) = read(l)? {
            names.entry(role.to_owned()).or_default().push(v);
        }
    }
    let mut voices = Vec::new();
    for l in targets {
        if let Some(v) = read(l)? {
            voices.push((l.id, v));
        }
    }
    let unsupervised = names.len() < 2;
    if unsupervised {
        names.clear();
        let mut n = 0;
        for v in prototypes(&voices, speakers as usize) {
            let name = loop {
                n += 1;
                let name = format!("Voice {n}");
                if !scene.roles.contains(&name) && !counts.contains_key(name.as_str()) {
                    break name;
                }
            };
            names.insert(name, vec![v]);
        }
    }
    for (id, voice) in voices {
        let mut scores: Vec<_> = names
            .iter()
            .map(|(role, examples)| {
                let d = examples
                    .iter()
                    .map(|v| distance(*v, voice))
                    .fold(f32::INFINITY, f32::min);
                (d, role)
            })
            .collect();
        scores.sort_by(|a, b| a.0.total_cmp(&b.0));
        let Some(&(d, name)) = scores.first() else { continue };
        // A small distance does not establish identity on a mixed soundtrack.
        // Only anonymous clusters can be preselected without an explicit label.
        let clear = unsupervised && d < 0.22 && scores.get(1).is_some_and(|s| s.0 > d * 1.7 + 0.025);
        let mut row = Row::role(id, name, clear);
        row.alternatives = scores.iter().skip(1).take(2).map(|(_, role)| (*role).clone()).collect();
        rows.push(row);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn silence_skipped_and_distinct_synthetic_groups() {
        assert!(signature(&vec![[0.; 2]; 48000]).is_none());
        let voice = |f: f32| {
            signature(
                &(0..24000)
                    .map(|i| [(i as f32 * std::f32::consts::TAU * f / 48000.).sin(); 2])
                    .collect::<Vec<_>>(),
            )
            .unwrap()
        };
        let a = voice(125.);
        let b = voice(250.);
        assert!(distance(a, voice(128.)) < distance(a, b));
        let c = prototypes(&[(1, a), (2, b), (3, voice(126.))], 2);
        assert_eq!(c.len(), 2);
        assert!(distance(c[0], a) < distance(c[0], b));
    }
}
