use crate::{
    archive::{self, Store},
    model::{Line, MAX_LINES, Scene},
};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use zip::{ZipArchive, ZipWriter};

/// Line numbers stay below this; a date used as a name can be larger.
const LINE_ID_LIMIT: u64 = 9_007_199_254_740_990;
const PACK_LIMIT: u64 = 3 * 1024 * 1024 * 1024;

fn unquote(value: &str) -> String {
    serde_json::from_str(value).unwrap_or_else(|_| value.trim_matches(['"', '\'']).to_owned())
}

fn properties(text: &str) -> BTreeMap<String, &str> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|row| {
            let (key, value) = row.split_once('=')?;
            Some((key.trim().to_ascii_lowercase(), value.trim()))
        })
        .collect()
}

fn numeric_id(name: &str) -> Option<u64> {
    let start = name.find(|c: char| c.is_ascii_digit())?;
    name[start..]
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

pub fn import(path: &Path, store: &Store) -> Result<Scene> {
    let mut zip = ZipArchive::new(File::open(path)?)?;
    ensure!(zip.len() <= 10_000, "Too many Voxalike files");
    let mut text_files = BTreeMap::new();
    let mut media = BTreeMap::new();
    let mut staged = Vec::new();
    let mut total = 0u64;
    for index in 0..zip.len() {
        let mut file = zip.by_index(index)?;
        if !file.is_file() || file.is_symlink() {
            continue;
        }
        let name = file
            .name()
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_lowercase();
        if name.is_empty() || name.starts_with('.') {
            continue;
        }
        let Some((stem, ext)) = name.rsplit_once('.') else {
            continue;
        };
        total = total
            .checked_add(file.size())
            .context("Archive size overflow")?;
        ensure!(total <= PACK_LIMIT, "Voxalike archive is too large");
        if matches!(ext, "ini" | "txt") && file.size() <= 128 * 1024 {
            let size = file.size();
            let mut bytes = Vec::new();
            file.take(size + 1).read_to_end(&mut bytes)?;
            let text = crate::subtitles::decode_text(&bytes);
            // Notes that describe no line do not matter, whatever they are named.
            let used = stem == "_pack_info" || properties(&text).contains_key("dub_timestamps");
            ensure!(
                bytes.len() as u64 == size && (!used || text_files.insert(stem.to_owned(), text).is_none()),
                "Invalid pack text"
            );
        } else if archive::AUDIO_EXTENSIONS.contains(&ext)
            || matches!(name.as_str(), "dub_video.mp4" | "dub_video.webm")
        {
            let size = file.size();
            let (asset, mut temp) = store.allocate(ext, false)?;
            ensure!(
                size > 0 && io::copy(&mut file.by_ref().take(size + 1), &mut temp)? == size,
                "Invalid pack media"
            );
            ensure!(
                media.insert(stem.to_owned(), asset.clone()).is_none(),
                "Duplicate pack media"
            );
            staged.push((asset, temp));
        }
    }
    let title = text_files
        .remove("_pack_info")
        .and_then(|text| properties(&text).get("title").map(|title| unquote(title)))
        .or_else(|| {
            path.file_stem()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    let mut scene = Scene::new(title);
    scene.kind = "pack".into();
    scene.media.video = Some(
        media
            .remove("dub_video")
            .context("Voxalike pack has no dub_video")?,
    );
    scene.media.backing = media
        .iter()
        .find(|(key, _)| key.contains("backing_track"))
        .map(|(_, value)| value.clone());
    scene.media.base_backing = scene.media.backing.clone();
    if scene.media.backing.is_some() {
        scene.mix.original.volume = 0.0;
    }
    let mut open_ended = Vec::new();
    let mut entries: Vec<_> = text_files.into_iter().collect();
    entries.sort_by_key(|(stem, _)| numeric_id(stem).unwrap_or(u64::MAX));
    for (stem, raw) in entries {
        let fields = properties(&raw);
        let Some(timing) = fields.get("dub_timestamps") else {
            continue;
        };
        let mut times = timing
            .split(|c: char| !c.is_ascii_digit() && !matches!(c, '.' | '-' | '+'))
            .filter_map(|token| token.parse::<f64>().ok());
        let start = times.next().context("Missing pack start time")?;
        let given_end = times.next();
        let end = given_end.unwrap_or(start + 3.0);
        let character = fields
            .get("dub_characters")
            .and_then(|field| {
                serde_json::from_str::<Vec<String>>(field)
                    .ok()
                    .and_then(|values| values.into_iter().next())
                    .or_else(|| {
                        field
                            .trim_matches(['[', ']'])
                            .split(',')
                            .next()
                            .map(|name| unquote(name.trim()))
                    })
            })
            .filter(|role| !role.is_empty())
            .unwrap_or_else(|| "Character".into());
        let caption = fields
            .get("caption")
            .map(|caption| unquote(caption))
            .unwrap_or_default();
        let reference = media
            .get(&stem)
            .or_else(|| {
                let id = numeric_id(&stem)?;
                media
                    .iter()
                    .find(|(name, _)| !name.starts_with('_') && numeric_id(name) == Some(id))
                    .map(|(_, file)| file)
            })
            .cloned();
        let id = numeric_id(&stem)
            .filter(|id| (1..LINE_ID_LIMIT).contains(id) && !scene.lines.iter().any(|line| line.id == *id))
            .unwrap_or_else(|| scene.next_id());
        if !scene.roles.contains(&character) {
            scene.roles.push(character.clone());
        }
        if given_end.is_none() && reference.is_some() {
            open_ended.push(id);
        }
        ensure!(scene.lines.len() < MAX_LINES, "Too many Voxalike lines");
        scene.lines.push(Line {
            id,
            character,
            caption,
            start,
            end,
            reference,
            ..Line::default()
        });
    }
    scene.validate()?;
    let referenced = scene.asset_refs();
    let mut committed: Vec<PathBuf> = Vec::new();
    for (asset, temp) in staged {
        if referenced.contains(asset.as_str()) {
            if let Err(error) = store.commit(&asset, temp) {
                for path in committed {
                    let _ = std::fs::remove_file(path);
                }
                return Err(error);
            }
            committed.push(store.path(&asset)?);
        }
    }
    // A line given only a start lasts as long as its original voice (`readPack`).
    for line in scene.lines.iter_mut().filter(|line| open_ended.contains(&line.id)) {
        let seconds = line
            .reference
            .as_deref()
            .and_then(|asset| store.path(asset).ok())
            .and_then(|path| crate::audio::decode(&path, |_| Ok(())).ok())
            .map(|frames| frames as f64 / f64::from(crate::audio::RATE));
        if let Some(end) = seconds.map(|seconds| ((line.start + seconds) * 1000.0).round() / 1000.0)
            && end > line.start
            && end <= crate::model::MAX_DURATION
        {
            line.end = end;
        }
    }
    Ok(scene)
}

pub fn export(path: &Path, store: &Store, scene: &Scene) -> Result<()> {
    export_cancellable(path, store, scene, &AtomicBool::new(false))
}

pub(crate) fn export_cancellable(path: &Path, store: &Store, scene: &Scene, cancel: &AtomicBool) -> Result<()> {
    export_with_limit(path, store, scene, cancel, PACK_LIMIT)
}

pub(crate) fn export_with_limit(path: &Path, store: &Store, scene: &Scene, cancel: &AtomicBool, mut remaining: u64) -> Result<()> {
    let video = scene.media.video.as_deref().context("Scene has no video")?;
    let ext = archive::extension(Path::new(video)).context("Video extension is missing")?;
    ensure!(
        matches!(ext.as_str(), "mp4" | "webm"),
        "Voxalike requires MP4 or WebM video"
    );
    archive::atomic_write_cancellable(path, cancel, |file| {
        let mut zip = ZipWriter::new(file);
        copy_asset(&mut zip, store, video, &format!("dub_video.{ext}"), cancel, &mut remaining)?;
        zip.start_file("_pack_info.ini", archive::options(true, 0))?;
        let title = format!("title = {}\n", serde_json::to_string(&scene.title)?);
        reserve(&mut remaining, title.len() as u64)?;
        zip.write_all(title.as_bytes())?;
        if let Some(backing) = scene.backing_audio() {
            let extension =
                archive::extension(Path::new(backing)).context("Missing backing extension")?;
            copy_asset(
                &mut zip,
                store,
                backing,
                &format!("_backing_track.{extension}"),
                cancel,
                &mut remaining,
            )?;
        }
        for line in &scene.lines {
            ensure!(!cancel.load(Ordering::Relaxed), "Export canceled");
            zip.start_file(format!("line_{}.ini", line.id), archive::options(true, 0))?;
            let text = format!(
                "caption = {}\ndub_characters = {}\ndub_timestamps = [{:.3}, {:.3}]\n",
                serde_json::to_string(&line.caption)?,
                serde_json::to_string(&[&line.character])?,
                line.start,
                line.end
            );
            reserve(&mut remaining, text.len() as u64)?;
            zip.write_all(text.as_bytes())?;
            if let Some(reference) = &line.reference {
                let ext = archive::extension(Path::new(reference))
                    .context("Missing reference extension")?;
                copy_asset(
                    &mut zip,
                    store,
                    reference,
                    &format!("line_{}.{ext}", line.id),
                    cancel,
                    &mut remaining,
                )?;
            }
        }
        zip.finish()?;
        Ok(())
    })
}

// Match the reader's uncompressed size limit, including metadata and repeated assets.
fn reserve(remaining: &mut u64, size: u64) -> Result<()> {
    *remaining = remaining.checked_sub(size).context("Voxalike archive is too large")?;
    Ok(())
}

fn copy_asset(
    zip: &mut ZipWriter<&mut File>,
    store: &Store,
    asset: &str,
    name: &str,
    cancel: &AtomicBool,
    remaining: &mut u64,
) -> Result<()> {
    let file = File::open(store.path(asset)?)?;
    let size = file.metadata()?.len();
    ensure!(size > 0, "Empty pack media: {asset}");
    reserve(remaining, size)?;
    zip.start_file(name, archive::options(false, size))?;
    let written = io::copy(&mut archive::Cancellable(file.take(size + 1), cancel), zip)?;
    ensure!(written == size, "Asset changed while exporting: {asset}");
    Ok(())
}
