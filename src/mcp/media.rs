//! Read-only, bounded previews of assets referenced by the studio snapshot.
//! No caller-provided paths, player state changes, or intermediate exports.
use crate::{
    archive::Store,
    audio::{self, MixCache, Mixer, RATE, Stereo},
    loudness,
    model::{Line, MAX_DURATION, MAX_HISTORY, MAX_LINE_ID, Scene},
    tunnel::base64,
};
use anyhow::{Context, Result, bail, ensure};
use eframe::icon_data::IconDataExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Cursor;

const MAX_SECONDS: f64 = 12.0;

pub(super) fn tools() -> Vec<Value> {
    let id = json!({"type":"integer", "minimum":1, "maximum":MAX_LINE_ID});
    let time = json!({"type":"number", "minimum":0, "maximum":MAX_DURATION});
    let audio = json!({
        "type":"object", "additionalProperties":false, "required":["source"],
        "properties":{
            "source":{"type":"string", "enum":["original","backing","mix","take","raw"],
                "description":"Original or backing at unity gain, saved project mix, isolated processed take, or unprocessed recording."},
            "lineId":id,
            "historyIndex":{"type":"integer","minimum":0,"maximum":MAX_HISTORY-1,
                "description":"Optional zero-based archived take index. Omit for the current take."},
            "start":{"type":"number","minimum":0,"maximum":MAX_DURATION,
                "description":"Absolute scene seconds for original/backing/mix, local seconds for take/raw or a line's own reference. Defaults to subtitle start or local zero."},
            "duration":{"type":"number","exclusiveMinimum":0,"maximum":MAX_SECONDS,
                "description":"Seconds. Defaults to the subtitle span or whole take, capped at 12s. Advance start for longer clips."}
        }
    });
    vec![
        json!({"name":"dubline_role_evidence","annotations":{"readOnlyHint":true},
            "description":"Inspect up to four subtitles together. For each line, get its caption and three frames in order at 20%, 50% and 80% of the cue. Compare mouth movement, cuts and context. Optionally include the first three seconds of original speech. Do not assume the face shown is speaking.",
            "inputSchema":{"type":"object","additionalProperties":false,"required":["lineIds"],
                "properties":{"lineIds":{"type":"array","minItems":1,"maxItems":4,"uniqueItems":true,"items":id},
                    "audio":{"type":"boolean","description":"Include original audio, default false."}}}}),
        json!({"name":"dubline_listen", "inputSchema":audio, "annotations":{"readOnlyHint":true},
            "description":"Return up to 12s of stereo 48 kHz PCM16 WAV audio from the current project. Specify lineId or start. For take/raw a lineId is required. Use original with a lineId to identify a speaker."}),
        json!({"name":"dubline_analyze", "inputSchema":audio, "annotations":{"readOnlyHint":true},
            "description":"Measure a clip locally without returning media. Specify lineId or start (take/raw require lineId). Reports LUFS, true peak, RMS, full-scale samples and an advisory volume for complete processed takes."}),
        json!({"name":"dubline_frame", "annotations":{"readOnlyHint":true},
            "description":"Return a PNG still of the active video at absolute time in seconds or at a subtitle midpoint. Specify exactly one of time and lineId.",
            "inputSchema":{"type":"object","additionalProperties":false,
                "properties":{"lineId":id,"time":time},"oneOf":[{"required":["time"]},{"required":["lineId"]}]}}),
    ]
}

pub(super) fn call(name: &str, args: &Value, scene: &Scene, store: &Store, cache: &MixCache) -> Result<Value> {
    ensure!(args.is_object(), "Expected an arguments object");
    match name {
        "dubline_role_evidence" => evidence(args, scene, store, cache),
        "dubline_frame" => frame(serde_json::from_value(args.clone())?, scene, store),
        "dubline_listen" | "dubline_analyze" => {
            let request = serde_json::from_value(args.clone())?;
            audio_clip(request, scene, store, cache, name == "dubline_listen")
        }
        _ => bail!("Unknown media tool"),
    }
}

fn evidence(args: &Value, scene: &Scene, store: &Store, cache: &MixCache) -> Result<Value> {
    let ids: Vec<u64> = serde_json::from_value(args["lineIds"].clone())?;
    let sound = args
        .get("audio")
        .map_or(Some(false), Value::as_bool)
        .context("Expected boolean audio")?;
    ensure!(
        (1..=4).contains(&ids.len()) && ids.iter().collect::<std::collections::BTreeSet<_>>().len() == ids.len(),
        "Choose 1..4 distinct lines"
    );
    let path = store.path(scene.media.video.as_deref().context("No scene video")?)?;
    let mut video = crate::media::open_video(&path, true)?;
    let mut content = Vec::new();
    for id in ids {
        let cue = line(scene, id)?;
        let times = [0.2, 0.5, 0.8].map(|fraction| cue.start + (cue.end - cue.start) * fraction);
        content.push(json!({"type":"text","text":json!({"lineId":id,"caption":cue.caption,"role":cue.character,"frameTimes":times}).to_string()}));
        for time in times {
            let frame = video.frame(time, Some((256, 144)))?;
            ensure!(frame.width <= 256 && frame.height <= 144, "Unexpected frame size");
            let image = eframe::egui::IconData {
                width: frame.width as u32,
                height: frame.height as u32,
                rgba: frame.rgba.to_vec(),
            };
            let png = image.to_png_bytes().map_err(anyhow::Error::msg)?;
            content.push(json!({"type":"image","mimeType":"image/png","data":base64(&png)}));
        }
        if sound {
            let request = AudioArgs {
                source: Source::Original,
                line_id: Some(id),
                start: None,
                history_index: None,
                duration: Some((cue.end - cue.start).min(3.)),
            };
            let mut reply = audio_clip(request, scene, store, cache, true)?;
            content.append(reply["content"].as_array_mut().context("Missing audio")?);
        }
    }
    Ok(json!({"content":content}))
}

fn line(scene: &Scene, id: u64) -> Result<&Line> {
    scene.lines.iter().find(|line| line.id == id).context("Unknown lineId")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FrameArgs {
    time: Option<f64>,
    line_id: Option<u64>,
}

fn frame(args: FrameArgs, scene: &Scene, store: &Store) -> Result<Value> {
    let time = match (args.time, args.line_id) {
        (Some(seconds), None) => seconds,
        (None, Some(id)) => {
            let line = line(scene, id)?;
            (line.start + line.end) * 0.5
        }
        _ => bail!("Specify either time or lineId"),
    };
    ensure!((0.0..=MAX_DURATION).contains(&time), "Invalid video time");
    let path = store.path(scene.media.video.as_deref().context("No scene video")?)?;
    let mut video = crate::media::open_video(&path, true)?;
    let duration = video.info().duration;
    ensure!(duration <= 0.0 || time < duration, "Time outside the video");
    let frame = video.frame(time, Some((640, 480)))?;
    ensure!(frame.width <= 640 && frame.height <= 480, "Unexpected preview size");
    let image = eframe::egui::IconData {
        width: frame.width as u32,
        height: frame.height as u32,
        rgba: frame.rgba.to_vec(),
    };
    let png = image.to_png_bytes().map_err(anyhow::Error::msg)?;
    Ok(json!({"content":[
        {"type":"text","text":json!({"time":time, "width":image.width,"height":image.height}).to_string()},
        {"type":"image","mimeType":"image/png","data":base64(&png)}
    ]}))
}

#[derive(Clone, Copy, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum Source {
    Original,
    Backing,
    Mix,
    Take,
    Raw,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AudioArgs {
    source: Source,
    line_id: Option<u64>,
    history_index: Option<usize>,
    start: Option<f64>,
    duration: Option<f64>,
}

/// Skip unrelated dubbing work in long episodes. Retain unknown durations,
/// processing tails and the mixer's ducking attack and release. Free clips
/// keep their neighbours, as those determine cross-fades.
fn window(scene: &Scene, start: f64, end: f64) -> Scene {
    let mut part = scene.clone();
    part.lines.retain(|line| {
        let take = &line.take;
        if take.hidden || take.asset.is_none() {
            return false;
        }
        let latency_ms = take
            .recorded_by
            .as_ref()
            .and_then(|id| scene.take_latency.get(id))
            .copied()
            .unwrap_or(0.0);
        let at = take.audio_start.unwrap_or(line.start) - latency_ms / 1000.0;
        at <= end + 0.31
            && take
                .duration
                .is_none_or(|d| d <= 0.0 || at + d + f64::from(crate::voice::MAX_TAIL) + 1.01 >= start)
    });
    part
}

fn audio_clip(args: AudioArgs, scene: &Scene, store: &Store, cache: &MixCache, listen: bool) -> Result<Value> {
    let cue = args.line_id.map(|id| line(scene, id)).transpose()?;
    let isolated = matches!(args.source, Source::Take | Source::Raw);
    ensure!(
        isolated || args.history_index.is_none(),
        "historyIndex requires take or raw"
    );
    ensure!(cue.is_some() || args.start.is_some(), "Specify lineId or start");
    let own_reference = matches!(args.source, Source::Original) && cue.is_some_and(|line| line.reference.is_some());
    let local = isolated || own_reference;
    let start = args
        .start
        .unwrap_or_else(|| if local { 0.0 } else { cue.map_or(0.0, |line| line.start) });
    let seconds = args.duration.unwrap_or_else(|| match cue {
        Some(line) if !isolated && args.start.is_none() => (line.end - line.start).min(MAX_SECONDS),
        _ => MAX_SECONDS,
    });
    ensure!((0.0..=MAX_DURATION).contains(&start), "Invalid start");
    ensure!(
        seconds > 0.0 && seconds <= MAX_SECONDS,
        "Duration must be positive and at most 12s"
    );
    let mut take_volume = None;
    let mut take_id = None;
    let mut mixer = match args.source {
        Source::Take | Source::Raw => {
            let cue = cue.context("A take requires lineId")?;
            let take = match args.history_index {
                Some(i) => cue.take_history.get(i).context("Unknown historyIndex")?,
                None => &cue.take,
            };
            ensure!(!take.hidden, "Take unavailable");
            let asset = take.asset.as_deref().context("Take unavailable")?;
            take_id = take.id.as_deref();
            if matches!(args.source, Source::Raw) {
                Mixer::reference_cached(&store.path(asset)?, 0.0, cache)?
            } else {
                take_volume = Some(take.volume);
                Mixer::take_cached(scene, store, cue, take, cache)?
            }
        }
        Source::Original | Source::Backing => {
            let (asset, offset) = match args.source {
                Source::Backing => (scene.backing_audio(), scene.mix.backing.offset),
                _ if own_reference => (cue.and_then(|line| line.reference.as_deref()), 0.0),
                _ if scene.kind == "pack" => bail!("This pack has no reference for the selected line"),
                _ => (scene.original_audio(), scene.mix.original.offset),
            };
            let path = store.path(asset.context("Selected channel is unavailable")?)?;
            Mixer::reference_cached(&path, offset, cache)?
        }
        Source::Mix => Mixer::prepare_cached(&window(scene, start, start + seconds), store, None, None, cache)?,
    };
    let rate = f64::from(RATE);
    let first = (start * rate).round() as u64;
    let available = (mixer.length() * rate).round() as u64;
    let count = ((seconds * rate).round() as u64).min(available.saturating_sub(first));
    ensure!(count > 0, "Requested range has no audio");
    let mut samples = vec![[0.0; 2]; count as usize];
    mixer.render(first, &mut samples)?;
    let complete = first == 0 && count == available;
    let mut info = json!({
        "source":args.source, "lineId":args.line_id, "takeId":take_id,
        "clock":if local {"local"} else {"scene"}, "start":first as f64/rate,
        "duration":count as f64/rate, "sampleRate":RATE,
    });
    if isolated {
        info["fullDuration"] = json!(mixer.length());
    }
    if listen {
        let wav = wav(&samples)?;
        Ok(json!({"content":[{"type":"text","text":info.to_string()},
            {"type":"audio","mimeType":"audio/wav","data":base64(&wav)}]}))
    } else {
        info["levels"] = levels(
            &samples,
            take_volume.filter(|_| complete && !scene.mix.normalize_voices),
        )?;
        Ok(json!({"content":[{"type":"text","text":info.to_string()}]}))
    }
}

fn levels(samples: &[Stereo], volume: Option<f32>) -> Result<Value> {
    let measured = loudness::level(samples, RATE).context("Invalid audio samples")?;
    let db = |v: f64| (v > 0.0).then(|| 20.0 * v.log10());
    let energy = samples.iter().flatten().map(|v| f64::from(*v).powi(2)).sum::<f64>();
    let full_scale = samples.iter().flatten().filter(|v| v.abs() >= 1.0).count();
    let mut result = json!({
        "lufs": measured.lufs, "truePeakDbtp": db(measured.true_peak),
        "peakDbfs": db(measured.peak), "rmsDbfs": db((energy / (samples.len() * 2) as f64).sqrt()),
        "fullScaleSamples": full_scale, "voiced": measured.voiced,
    });
    if let Some(volume) = volume {
        result["currentVolume"] = json!(volume);
        result["suggestedVolume"] = json!(suggested_volume(volume, measured));
    }
    Ok(result)
}

fn suggested_volume(volume: f32, measured: loudness::Level) -> f32 {
    (volume * loudness::gain(Some(measured))).clamp(0.0, 3.0)
}

/// Plan absolute per-take gains on the exact post-FX signal the user auditions.
/// Leave the mixer, backing, history, recordings and project untouched.
pub(super) fn level(scene: &Scene, store: &Store, cache: &MixCache, ids: &[u64]) -> Result<Vec<(u64, f32)>> {
    ensure!(!scene.mix.normalize_voices, "The project already normalizes voices");
    ensure!((1..=64).contains(&ids.len()), "Select 1 to 64 lines");
    let mut seen = std::collections::BTreeSet::new();
    let mut changes = Vec::new();
    for &id in ids {
        ensure!(seen.insert(id), "Duplicate lineId");
        let cue = line(scene, id)?;
        let take = &cue.take;
        if take.hidden || take.asset.is_none() || take.volume <= 0.0 || take.duration.is_some_and(|d| d > 30.0) {
            continue;
        }
        let mut mixer = Mixer::take_cached(scene, store, cue, take, cache)?;
        let seconds = mixer.length();
        if !(0.0..=30.0).contains(&seconds) || seconds == 0.0 {
            continue;
        }
        let mut samples = vec![[0.0; 2]; (seconds * f64::from(RATE)).round() as usize];
        mixer.render(0, &mut samples)?;
        let measured = loudness::level(&samples, RATE).context("Invalid take samples")?;
        if measured.lufs.is_none() {
            continue;
        }
        let next = suggested_volume(take.volume, measured);
        if (next - take.volume).abs() > 0.001 {
            changes.push((id, next));
        }
    }
    Ok(changes)
}

fn wav(samples: &[Stereo]) -> Result<Vec<u8>> {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut bytes = Vec::with_capacity(44 + samples.len() * 4);
    let mut writer = hound::WavWriter::new(Cursor::new(&mut bytes), spec)?;
    for &sample in samples.iter().flatten() {
        writer.write_sample(audio::pcm16(sample))?;
    }
    writer.finalize()?;
    Ok(bytes)
}

#[cfg(test)]
mod tests;
