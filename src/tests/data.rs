//! Scenario tests: data.
//!
//! Projects, the scene library, media collection, storage moves and crash recovery: what must
//! never lose or overwrite the user's work, and what must refuse hostile or damaged input
//! without leaving anything behind.
use crate::archive::{self, Store};
use crate::audio;
use crate::model::{AudioTrack, Line, PitchMode, Scene, Take, timestamp_ms};
use crate::recovery::{self, PendingTake, PendingTakes};
use crate::workspace::{self, Library, StorageError};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use uuid::Uuid;
use zip::ZipWriter;

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Every file below `dir`, as paths relative to it.
fn tree(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                found.push(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut found = Vec::new();
    walk(dir, dir, &mut found);
    found.sort();
    found
}

fn age(path: &Path, by: Duration) -> Result<()> {
    File::options().write(true).open(path)?.set_modified(SystemTime::now() - by)?;
    Ok(())
}

fn storage_error(error: &anyhow::Error) -> Option<StorageError> {
    error.chain().find_map(|cause| cause.downcast_ref::<StorageError>().copied())
}

// ----- Project archives ---------------------------------------------------------------

/// The manifest and files of a minimal project in `version`: a video and one recorded line,
/// as each Dubline version wrote it (takes have identities from version 6).
fn minimal(version: u64) -> (Value, Vec<(String, Vec<u8>)>) {
    let files = vec![
        ("media/video.mp4".to_owned(), b"video bytes".to_vec()),
        ("recordings/take.wav".to_owned(), b"take bytes".to_vec()),
    ];
    let mut take = json!({ "asset": "recordings/take.wav", "recordedBy": "Alice", "pitch": 3.0 });
    if version >= 6 {
        take["id"] = json!("take_1");
    }
    let manifest = json!({
        "format": "dubline-project",
        "formatVersion": version,
        "project": {
            "title": "Сцена «один»",
            "roles": ["Hero"],
            "lines": [{ "id": 1, "character": "Hero", "caption": "Line", "start": 1.0, "end": 2.0, "take": take }],
            "media": { "video": "media/video.mp4" },
            "noiseReduction": { "actors": { "Alice": { "enabled": true, "strength": 0.9 } } }
        },
        "assets": files.iter().map(|(path, bytes)| json!({ "path": path, "size": bytes.len(), "sha256": digest(bytes) })).collect::<Vec<_>>(),
    });
    (manifest, files)
}

fn zip_bytes(manifest: &[u8], files: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("project.json", archive::options(true, manifest.len() as u64))?;
    zip.write_all(manifest)?;
    for (name, bytes) in files {
        zip.start_file(name.as_str(), archive::options(false, bytes.len() as u64))?;
        zip.write_all(bytes)?;
    }
    Ok(zip.finish()?.into_inner())
}

fn project(manifest: &Value, files: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    zip_bytes(&serde_json::to_vec(manifest)?, files)
}

/// Writes a 32-bit field of the central directory record of `name`.
fn patch_central(bytes: &mut [u8], name: &str, field: usize, value: u32) {
    let at = (0..bytes.len() - 46)
        .find(|&at| {
            bytes[at..at + 4] == [0x50, 0x4b, 0x01, 0x02] && {
                let length = u16::from_le_bytes([bytes[at + 28], bytes[at + 29]]) as usize;
                bytes.get(at + 46..at + 46 + length) == Some(name.as_bytes())
            }
        })
        .expect("central directory record");
    bytes[at + field..at + field + 4].copy_from_slice(&value.to_le_bytes());
}

/// A project store and a file to open from, in a fresh sandbox.
struct Opening {
    sandbox: tempfile::TempDir,
    store: Store,
}

impl Opening {
    fn new() -> Result<Self> {
        let sandbox = tempfile::tempdir()?;
        let store = Store::new(sandbox.path().join("workspace"))?;
        Ok(Self { sandbox, store })
    }

    fn file(&self, bytes: &[u8]) -> Result<PathBuf> {
        let file = self.sandbox.path().join("project.dubline");
        fs::write(&file, bytes)?;
        Ok(file)
    }

    fn open(&self, bytes: &[u8]) -> Result<Scene> {
        archive::open(&self.file(bytes)?, &self.store)
    }

    /// Opening `bytes` fails and leaves nothing in the store or next to it.
    fn refuses(&self, bytes: &[u8], case: &str) {
        let file = self.file(bytes).unwrap();
        let before = tree(self.sandbox.path());
        assert!(archive::open(&file, &self.store).is_err(), "{case} was accepted");
        assert_eq!(tree(self.sandbox.path()), before, "{case} left files behind");
    }
}

#[test]
fn every_supported_project_version_opens_with_its_migrations() -> Result<()> {
    let opening = Opening::new()?;
    for version in 1..=16 {
        let (manifest, files) = minimal(version);
        let scene = opening.open(&project(&manifest, &files)?).with_context(|| format!("version {version}"))?;
        assert_eq!(scene.title, "Сцена «один»");
        let take = &scene.lines[0].take;
        let asset = take.asset.as_deref().context("take asset")?;
        assert_eq!(fs::read(opening.store.path(asset)?)?, b"take bytes", "version {version}");
        assert_ne!(asset, "recordings/take.wav", "Imported media gets a name of its own");
        // Takes of versions before 6 receive an identity; later ones keep theirs.
        let id = take.id.as_deref().context("take identity")?;
        assert_eq!(id == "take_1", version >= 6, "version {version}: {id}");
        // A take's own pitch replaced the role's before version 8.
        let mode = if version < 8 { PitchMode::Override } else { PitchMode::Inherit };
        assert_eq!(take.pitch_mode, mode, "version {version}");
        // Noise settings of versions before 9 are reset, keeping who had them.
        let actor = &scene.noise_reduction.actors["Alice"];
        assert_eq!((actor.enabled, actor.strength), if version < 9 { (false, 0.6) } else { (true, 0.9) }, "version {version}");
    }
    Ok(())
}

#[test]
fn parity_archive_preserves_the_pitch_of_legacy_history() -> Result<()> {
    for version in [6, 7, 8] {
        let (mut manifest, mut files) = minimal(version);
        let path = "recordings/old.wav";
        let bytes = b"old take";
        files.push((path.into(), bytes.to_vec()));
        manifest["assets"].as_array_mut().context("assets")?.push(json!({
            "path": path, "size": bytes.len(), "sha256": digest(bytes)
        }));
        manifest["project"]["lines"][0]["takeHistory"] = json!([{
            "asset": path, "id": "old", "pitch": -2.5
        }]);
        let mut scene = Opening::new()?.open(&project(&manifest, &files)?)?;
        scene.lines[0].restore_take(0)?;
        let line = &scene.lines[0];
        let old = &line.take;
        let mode = if version < 8 { PitchMode::Override } else { PitchMode::Inherit };
        assert_eq!((old.pitch_mode, old.pitch), (mode, -2.5));
        assert_eq!(crate::voice::resolve(&scene, line, old).0, if version < 8 { -2.5 } else { 0.0 });
    }
    Ok(())
}

#[test]
fn parity_archive_checks_video_before_publishing_and_accepts_audio_only_free() -> Result<()> {
    let opening = Opening::new()?;
    let source = Store::new(opening.sandbox.path().join("source"))?;
    let project = opening.sandbox.path().join("scene.dubline");
    let video = Path::new("tests/media/h264_main.mp4");
    let mut scene = Scene::new("Scene".into());
    scene.media.video = Some(source.add(video, false)?);
    scene.media.original_video = Some(source.add(video, false)?);
    archive::save(&project, &scene, &source)?;
    let loaded = archive::open_checked(&project, &opening.store)?;
    assert_eq!(loaded.media.video_has_audio, Some(true));
    scene.roles.push("Actor".into());
    scene.lines.push(Line { id: 1, character: "Actor".into(), start: 1., end: 5., ..Line::default() });
    archive::save(&project, &scene, &source)?;
    let before = tree(opening.store.root());
    let error = archive::open_checked(&project, &opening.store).unwrap_err();
    assert!(error.to_string().contains("subtitle extends"), "{error}");
    assert_eq!(tree(opening.store.root()), before);
    let free = Scene::with_kind("Free".into(), crate::model::SceneKind::Free);
    archive::save(&project, &free, &source)?;
    assert!(archive::open_checked(&project, &opening.store)?.free());
    Ok(())
}

#[test]
fn unknown_formats_and_versions_are_refused_without_touching_the_store() -> Result<()> {
    let opening = Opening::new()?;
    let (manifest, files) = minimal(15);
    let changes: [(&str, Box<dyn Fn(&mut Value)>); 7] = [
        ("version 0", Box::new(|m| m["formatVersion"] = json!(0))),
        ("a future version", Box::new(|m| m["formatVersion"] = json!(17))),
        ("an out-of-range version", Box::new(|m| m["formatVersion"] = json!(256))),
        ("a version as text", Box::new(|m| m["formatVersion"] = json!("15"))),
        ("no version", Box::new(|m| drop(m.as_object_mut().map(|m| m.remove("formatVersion"))))),
        ("another format", Box::new(|m| m["format"] = json!("rooms"))),
        ("no project", Box::new(|m| drop(m.as_object_mut().map(|m| m.remove("project"))))),
    ];
    for (case, change) in changes {
        let mut manifest = manifest.clone();
        change(&mut manifest);
        opening.refuses(&project(&manifest, &files)?, case);
    }
    opening.refuses(&zip_bytes(b"{\"format\":", &files)?, "a cut-off manifest");
    opening.refuses(&zip_bytes(b"[]", &files)?, "a manifest that is not an object");
    // Without project.json there is nothing to open.
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, bytes) in &files {
        zip.start_file(name.as_str(), archive::options(false, 0))?;
        zip.write_all(bytes)?;
    }
    opening.refuses(&zip.finish()?.into_inner(), "no manifest");
    Ok(())
}

#[test]
fn damaged_and_truncated_archives_are_refused_without_leftovers() -> Result<()> {
    let opening = Opening::new()?;
    let (manifest, files) = minimal(15);
    let valid = project(&manifest, &files)?;
    opening.open(&valid)?;
    let opening = Opening::new()?;
    for length in [0, 4, 30, valid.len() / 2, valid.len() - 22, valid.len() - 1] {
        opening.refuses(&valid[..length], &format!("an archive cut to {length} bytes"));
    }
    opening.refuses(b"not a ZIP archive at all", "random bytes");
    opening.refuses(&ZipWriter::new(std::io::Cursor::new(Vec::new())).finish()?.into_inner(), "an empty archive");
    // A flipped bit in stored media fails its checksum.
    let mut damaged = valid.clone();
    let at = damaged.windows(10).position(|window| window == b"take bytes").context("take data")?;
    damaged[at] ^= 1;
    opening.refuses(&damaged, "damaged take bytes");
    // A manifest whose CRC no longer matches is not trusted either.
    let mut crc = valid.clone();
    patch_central(&mut crc, "project.json", 16, 0xdead_beef);
    opening.refuses(&crc, "a manifest with a wrong CRC");
    // The directory and the manifest both claim fewer bytes than the entry holds.
    let mut understated = manifest.clone();
    understated["assets"][1] = json!({ "path": "recordings/take.wav", "size": 4, "sha256": digest(b"take") });
    let mut bytes = project(&understated, &files)?;
    patch_central(&mut bytes, "recordings/take.wav", 24, 4);
    opening.refuses(&bytes, "an understated entry size");
    Ok(())
}

#[test]
fn unsafe_entry_names_never_reach_the_disk() -> Result<()> {
    let opening = Opening::new()?;
    let (manifest, files) = minimal(15);
    for name in [
        "../escape.wav",
        "media/../../escape.wav",
        "/escape.wav",
        "C:/escape.wav",
        "media\\escape.wav",
        "media/%2e%2e.wav",
        "media/sub/escape.wav",
        "media/.escape.wav",
        "media/escape.exe",
        "recordings/escape.mp4",
        "escape.wav",
    ] {
        let mut entries = files.clone();
        entries.push((name.to_owned(), b"escape".to_vec()));
        opening.refuses(&project(&manifest, &entries)?, name);
        // Declared or not, such a name is refused.
        let mut declared = manifest.clone();
        declared["assets"].as_array_mut().context("assets")?.push(json!({ "path": name, "size": 6, "sha256": digest(b"escape") }));
        opening.refuses(&project(&declared, &entries)?, name);
    }
    // A safe name the manifest does not declare is refused too.
    let mut extra = files.clone();
    extra.push(("media/extra.wav".into(), b"extra".to_vec()));
    opening.refuses(&project(&manifest, &extra)?, "an undeclared entry");
    // Links and folders are not media.
    let mut zip = ZipWriter::new_append(std::io::Cursor::new(project(&manifest, &files)?))?;
    zip.add_symlink("media/link.wav", "../../escape.wav", archive::options(false, 0))?;
    opening.refuses(&zip.finish()?.into_inner(), "a symbolic link");
    let mut zip = ZipWriter::new_append(std::io::Cursor::new(project(&manifest, &files)?))?;
    zip.add_directory("media/folder.wav/", archive::options(false, 0))?;
    opening.refuses(&zip.finish()?.into_inner(), "a folder entry");
    assert!(!tree(opening.sandbox.path()).iter().any(|path| path.contains("escape")));
    Ok(())
}

#[test]
fn a_second_manifest_under_the_same_name_is_refused() -> Result<()> {
    let opening = Opening::new()?;
    let (manifest, files) = minimal(15);
    let mut other = manifest.clone();
    other["project"]["title"] = json!("Another scene");
    // Equal-length names, so that the archive stays well formed once renamed.
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("project.json", archive::options(true, 0))?;
    zip.write_all(&serde_json::to_vec(&manifest)?)?;
    zip.start_file("otherxx.json", archive::options(true, 0))?;
    zip.write_all(&serde_json::to_vec(&other)?)?;
    for (name, bytes) in &files {
        zip.start_file(name.as_str(), archive::options(false, 0))?;
        zip.write_all(bytes)?;
    }
    let mut bytes = zip.finish()?.into_inner();
    while let Some(at) = bytes.windows(12).position(|window| window == b"otherxx.json") {
        bytes[at..at + 12].copy_from_slice(b"project.json");
    }
    opening.refuses(&bytes, "a duplicate project.json");
    Ok(())
}

#[test]
fn asset_declarations_must_match_the_scene_and_the_bytes() -> Result<()> {
    let opening = Opening::new()?;
    let (manifest, files) = minimal(15);
    let cases: [(&str, Box<dyn Fn(&mut Value, &mut Vec<(String, Vec<u8>)>)>); 12] = [
        ("a wrong checksum", Box::new(|m, _| m["assets"][1]["sha256"] = json!("0".repeat(64)))),
        ("an upper-case checksum", Box::new(|m, _| m["assets"][1]["sha256"] = json!(digest(b"take bytes").to_uppercase()))),
        ("a larger size", Box::new(|m, _| m["assets"][1]["size"] = json!(11))),
        ("a smaller size", Box::new(|m, _| m["assets"][1]["size"] = json!(9))),
        ("an empty asset", Box::new(|m, f| {
            f[1].1.clear();
            m["assets"][1] = json!({ "path": "recordings/take.wav", "size": 0, "sha256": digest(b"") });
        })),
        ("a missing recording", Box::new(|_, f| drop(f.remove(1)))),
        ("an asset no line uses", Box::new(|m, _| m["project"]["lines"][0]["take"] = json!({}))),
        ("a recording that is not declared", Box::new(|m, _| drop(m["assets"].as_array_mut().map(|a| a.remove(1))))),
        ("a declaration made twice", Box::new(|m, _| {
            let first = m["assets"][1].clone();
            m["assets"].as_array_mut().unwrap().push(first);
        })),
        ("an unknown declaration field", Box::new(|m, _| m["assets"][1]["url"] = json!("https://example.com/take.wav"))),
        ("no scene video", Box::new(|m, f| {
            m["project"]["media"]["video"] = Value::Null;
            m["assets"].as_array_mut().unwrap().remove(0);
            f.remove(0);
        })),
        ("a QuickTime video name", Box::new(|m, f| {
            m["project"]["media"]["video"] = json!("media/video.mov");
            m["assets"][0]["path"] = json!("media/video.mov");
            f[0].0 = "media/video.mov".into();
        })),
    ];
    for (case, change) in cases {
        let (mut manifest, mut files) = (manifest.clone(), files.clone());
        change(&mut manifest, &mut files);
        opening.refuses(&project(&manifest, &files)?, case);
    }
    // A manifest past the size limit is refused before it is read (it compresses to little).
    let mut text = serde_json::to_vec(&manifest)?;
    text.resize(archive::MANIFEST_LIMIT as usize + 1, b' ');
    opening.refuses(&zip_bytes(&text, &files)?, "an oversized manifest");
    Ok(())
}

#[test]
fn invalid_take_history_in_a_project_is_refused() -> Result<()> {
    let opening = Opening::new()?;
    let (mut manifest, mut files) = minimal(15);
    manifest["project"]["lines"][0]["takeHistory"] = json!([]);
    for index in 1..=3 {
        let bytes = format!("history {index}").into_bytes();
        let path = format!("recordings/history{index}.wav");
        manifest["assets"].as_array_mut().context("assets")?.push(json!({ "path": path, "size": bytes.len(), "sha256": digest(&bytes) }));
        let history = manifest["project"]["lines"][0]["takeHistory"].as_array_mut().context("history")?;
        history.push(json!({ "asset": path, "id": format!("old_{index}"), "pinned": index == 1 }));
        files.push((path, bytes));
    }
    let scene = opening.open(&project(&manifest, &files)?)?;
    let history: Vec<_> = scene.lines[0].take_history.iter().map(|take| (take.id.as_deref(), take.pinned)).collect();
    assert_eq!(history, [(Some("old_1"), true), (Some("old_2"), false), (Some("old_3"), false)]);
    let opening = Opening::new()?;
    let cases: [(&str, Box<dyn Fn(&mut Value, &mut Vec<(String, Vec<u8>)>)>); 9] = [
        ("a fourth older take", Box::new(|m, f| {
            m["project"]["lines"][0]["takeHistory"].as_array_mut().unwrap().push(json!({ "asset": "recordings/history4.wav", "id": "old_4" }));
            m["assets"].as_array_mut().unwrap().push(json!({ "path": "recordings/history4.wav", "size": 1, "sha256": digest(b"4") }));
            f.push(("recordings/history4.wav".into(), b"4".to_vec()));
        })),
        ("a reused take identity", Box::new(|m, _| m["project"]["lines"][0]["takeHistory"][0]["id"] = json!("take_1"))),
        ("a recording used twice", Box::new(|m, _| m["project"]["lines"][0]["takeHistory"][0]["asset"] = json!("recordings/take.wav"))),
        ("an older take without audio", Box::new(|m, _| m["project"]["lines"][0]["takeHistory"][0]["asset"] = Value::Null)),
        ("an external recording", Box::new(|m, _| m["project"]["lines"][0]["takeHistory"][0]["asset"] = json!("https://example.com/voice.wav"))),
        ("a pin written as text", Box::new(|m, _| m["project"]["lines"][0]["takeHistory"][0]["pinned"] = json!("true"))),
        ("a reversed trim", Box::new(|m, _| {
            m["project"]["lines"][0]["takeHistory"][0]["trimStart"] = json!(2.0);
            m["project"]["lines"][0]["takeHistory"][0]["trimEnd"] = json!(1.0);
        })),
        ("an unknown effect", Box::new(|m, _| m["project"]["lines"][0]["takeHistory"][0]["effect"] = json!("made-up"))),
        ("an excessive gain", Box::new(|m, _| m["project"]["lines"][0]["takeHistory"][0]["volume"] = json!(10.0))),
    ];
    for (case, change) in cases {
        let (mut manifest, mut files) = (manifest.clone(), files.clone());
        change(&mut manifest, &mut files);
        opening.refuses(&project(&manifest, &files)?, case);
    }
    Ok(())
}

/// Replaces every media reference of `scene` by the checksum of its bytes in `store`.
fn by_content(scene: &mut Scene, store: &Store) -> Result<()> {
    let content = |asset: &mut String| -> Result<()> {
        *asset = digest(&fs::read(store.path(asset)?)?);
        Ok(())
    };
    let media = &mut scene.media;
    for field in [&mut media.video, &mut media.original_video, &mut media.original, &mut media.backing, &mut media.base_backing] {
        if let Some(asset) = field {
            content(asset)?;
        }
    }
    for track in &mut media.audio_tracks {
        content(&mut track.asset)?;
    }
    for line in &mut scene.lines {
        if let Some(asset) = &mut line.reference {
            content(asset)?;
        }
        for take in std::iter::once(&mut line.take).chain(&mut line.take_history) {
            if let Some(asset) = &mut take.asset {
                content(asset)?;
            }
        }
    }
    Ok(())
}

#[test]
fn a_rich_scene_round_trips_with_history_pins_and_fresh_asset_names() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let source = Store::new(sandbox.path().join("source"))?;
    let add = |name: &str, recording: bool| -> Result<String> {
        let path = sandbox.path().join(name);
        fs::write(&path, format!("bytes of {name}"))?;
        source.add(&path, recording)
    };
    let mut scene = Scene::new("Проект «春香» \"test\"\nsecond line 🎙️".into());
    scene.roles = vec!["Герой 春香".into(), "Narrator".into()];
    scene.role_claims.insert("Герой 春香".into(), "Алиса".into());
    scene.take_latency.insert("Алиса".into(), 42.0);
    scene.media.video = Some(add("відео.mkv", false)?);
    scene.media.original_video = Some(add("source.mov", false)?);
    scene.media.original = Some(add("original.m4a", false)?);
    scene.media.backing = Some(add("backing.wav", false)?);
    scene.media.base_backing = Some(add("base.flac", false)?);
    scene.media.audio_tracks = vec![AudioTrack { index: 0, asset: add("track.opus", false)?, label: "日本語".into(), language: "jpn".into(), codec: "opus".into() }];
    scene.media.backing_track = 0;
    scene.media.video_has_audio = Some(true);
    scene.mix.original.volume = 1.5;
    scene.mix.original.solo = true;
    scene.mix.backing.muted = true;
    scene.mix.backing.offset = 1.234;
    scene.mix.dub.volume = 1.25;
    scene.mix.auto_duck_enabled = false;
    scene.mix.auto_duck_amount = 0.6;
    let take = |name: &str, id: &str, pinned: bool| -> Result<Take> {
        Ok(Take { asset: Some(add(name, true)?), id: Some(id.into()), pinned, recorded_by: Some("Алиса".into()), created_at: Some(1_700_000_000_000), ..Take::default() })
    };
    scene.lines.push(Line {
        id: 15,
        character: "Герой 春香".into(),
        caption: "\"Привет\"\nДругий рядок 🎙️".into(),
        start: 1.234,
        end: 3.456,
        reference: Some(add("voice.wav", false)?),
        take: Take { audio_start: Some(-1.5), recorded_start: Some(-2.0), trim_start: Some(0.2), trim_end: Some(2.6), volume: 1.4, pan: -0.3, ..take("main.wav", "main_15", true)? },
        take_history: vec![take("h1.wav", "old_1", true)?, take("h2.wav", "old_2", false)?, take("h3.wav", "old_3", true)?],
        ..Line::default()
    });
    // A line whose main take was deleted keeps its older takes.
    scene.lines.push(Line { id: 16, character: "Narrator".into(), start: 4.0, end: 5.0, take_history: vec![take("h4.wav", "old_4", false)?], ..Line::default() });
    let file = sandbox.path().join("Проєкт з пробілами.dubline");
    archive::save(&file, &scene, &source)?;
    let target = Store::new(sandbox.path().join("target"))?;
    let first = archive::open(&file, &target)?;
    let second = archive::open(&file, &target)?;
    let mut expected = scene.clone();
    for line in &mut expected.lines {
        for take in std::iter::once(&mut line.take).chain(&mut line.take_history) {
            if take.effects.is_none() {
                take.effects = Some(take.legacy_effects());
            }
        }
    }
    by_content(&mut expected, &source)?;
    for imported in [&first, &second] {
        // Every reference was renamed, none to a name the source used.
        let (old, new) = (scene.asset_refs(), imported.asset_refs());
        assert_eq!(new.len(), old.len());
        assert!(new.is_disjoint(&old));
        let mut content = imported.clone();
        by_content(&mut content, &target)?;
        assert_eq!(content, expected);
    }
    // Opening the same project twice never shares or overwrites files.
    assert!(first.asset_refs().is_disjoint(&second.asset_refs()));
    assert_eq!(fs::read_dir(target.root().join("recordings"))?.count(), 2 * 5);
    // A video alone, without title, roles or lines, is a project too.
    let mut bare = Scene::new(String::new());
    bare.media.video = scene.media.video.clone();
    archive::save(&file, &bare, &source)?;
    let reopened = archive::open(&file, &target)?;
    assert!(reopened.lines.is_empty() && reopened.roles.is_empty() && reopened.media.audio_tracks.is_empty());
    assert_eq!(fs::read(target.path(reopened.media.video.as_deref().context("video")?)?)?, "bytes of відео.mkv".as_bytes());
    Ok(())
}

#[test]
fn saving_keeps_the_previous_file_when_anything_fails() -> Result<()> {
    let sandbox = tempfile::tempdir()?;
    let store = Store::new(sandbox.path().join("workspace"))?;
    let folder = sandbox.path().join("Проєкти");
    fs::create_dir(&folder)?;
    let target = folder.join("Сцена.dubline");
    fs::write(&target, b"previous project")?;
    let source = sandbox.path().join("clip.mp4");
    fs::write(&source, b"video")?;
    let mut scene = Scene::new("Scene".into());
    scene.roles.push("Hero".into());
    let refused = |scene: &Scene, case: &str| {
        let before = fs::read(&target).unwrap();
        assert!(archive::save(&target, scene, &store).is_err(), "{case} was saved");
        assert_eq!(fs::read(&target).unwrap(), before, "{case} changed the file");
        assert_eq!(tree(&folder), ["Сцена.dubline"], "{case} left files behind");
    };
    refused(&scene, "a scene without video");
    scene.media.video = Some(store.add(&source, false)?);
    let recording = sandbox.path().join("take.wav");
    fs::write(&recording, b"take")?;
    let take = store.add(&recording, true)?;
    scene.lines.push(Line { id: 1, character: "Hero".into(), start: 2.0, end: 1.0, ..Line::default() });
    refused(&scene, "an invalid line");
    scene.lines[0].end = 3.0;
    scene.lines[0].take = Take { asset: Some(take.clone()), id: Some("take".into()), ..Take::default() };
    fs::remove_file(store.path(&take)?)?;
    refused(&scene, "a missing recording");
    fs::write(store.path(&take)?, b"take")?;
    archive::save(&target, &scene, &store)?;
    let saved = fs::read(&target)?;
    // A later failure leaves the saved project whole.
    fs::remove_file(store.path(&take)?)?;
    refused(&scene, "a recording deleted after the first save");
    assert_eq!(fs::read(&target)?, saved);
    assert_eq!(archive::open(&target, &Store::new(sandbox.path().join("check"))?)?.lines[0].take.id.as_deref(), Some("take"));
    Ok(())
}

#[test]
fn an_interrupted_write_leaves_the_previous_file_whole() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("settings.json");
    fs::write(&path, b"previous")?;
    let failed = archive::atomic_write(&path, |file| {
        file.write_all(b"half of the new")?;
        anyhow::bail!("disk full")
    });
    assert!(failed.is_err());
    let panicked = std::panic::catch_unwind(|| {
        archive::atomic_write(&path, |file| {
            file.write_all(b"half")?;
            panic!("crashed while writing")
        })
    });
    assert!(panicked.is_err());
    assert_eq!(fs::read(&path)?, b"previous");
    assert_eq!(tree(dir.path()), ["settings.json"], "No temporary file is left");
    assert!(archive::atomic_write(&dir.path().join("missing").join("x.json"), |_| Ok(())).is_err());
    archive::atomic_write(&path, |file| Ok(file.write_all(b"new")?))?;
    assert_eq!(fs::read(&path)?, b"new");
    Ok(())
}

// ----- The scene library ------------------------------------------------------------------

fn narrated(title: &str, takes: usize) -> Scene {
    let mut scene = Scene::new(title.into());
    scene.roles.push("Narrator".into());
    for id in 1..=3 {
        scene.lines.push(Line { id, character: "Narrator".into(), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
    }
    for (index, line) in scene.lines.iter_mut().take(takes).enumerate() {
        line.take = Take { asset: Some(format!("recordings/take{index}.wav")), id: Some(format!("take{index}")), ..Take::default() };
    }
    scene
}

#[test]
fn durability_hard_exit_mid_write_keeps_the_last_complete_scene() -> Result<()> {
    // A separate test process exits without unwinding, so NamedTempFile's
    // destructor cannot do the cleanup that a panic test would perform.
    const CHILD: &str = "DUBLINE_TEST_CRASH_SCENE";
    if let Some(path) = std::env::var_os(CHILD) {
        let path = PathBuf::from(path);
        let data = fs::read(&path)?;
        return archive::atomic_write(&path, |file| {
            file.write_all(&data[..data.len() / 2])?;
            file.sync_all()?;
            std::process::exit(87);
        });
    }
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("studio"))?;
    let library = Library::open(&store)?;
    let id = Uuid::new_v4().to_string();
    let mut scene = narrated("Resumable", 0);
    scene.media.video = Some("media/movie.mp4".into());
    fs::write(store.path("media/movie.mp4")?, b"video")?;
    for round in 0..60 {
        let line = &mut scene.lines[round % 3];
        line.caption = format!("Дубль {round}");
        let asset = format!("recordings/take{round}.wav");
        fs::write(store.path(&asset)?, format!("take {round}"))?;
        line.install_take(Take {
            id: Some(format!("t{round}")), asset: Some(asset), effects: Some(vec![]), ..Default::default()
        })?;
        if round % 7 == 0 && !line.take_history.is_empty() {
            line.restore_take(0)?;
        }
        library.save(&id, &scene, &[])?;
        assert_eq!(library.read(&id)?.scene, scene);
    }
    let status = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", "tests::data::durability_hard_exit_mid_write_keeps_the_last_complete_scene"])
        .env(CHILD, store.root().join("scenes").join(format!("{id}.json")))
        .stdout(std::process::Stdio::null())
        .status()?;
    assert_eq!(status.code(), Some(87));
    let restarted = Library::open(&store)?;
    assert_eq!(restarted.list()?.len(), 1);
    assert_eq!(restarted.read(&id)?.scene, scene);
    scene.title = "After restart".into();
    restarted.save(&id, &scene, &[])?;
    let project = dir.path().join("latest.dubline");
    archive::save(&project, &restarted.read(&id)?.scene, &store)?;
    let target = Store::new(dir.path().join("portable"))?;
    let mut imported = archive::open(&project, &target)?;
    by_content(&mut imported, &target)?;
    by_content(&mut scene, &store)?;
    assert_eq!(scene, imported);
    Ok(())
}

#[test]
fn durability_non_finite_trash_cannot_overwrite_a_readable_scene() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let library = Library::open(&Store::new(dir.path().to_owned())?)?;
    let id = Uuid::new_v4().to_string();
    let scene = narrated("Safe", 0);
    library.save(&id, &scene, &[])?;
    let mut trash = narrated("Deleted", 1).lines;
    trash[0].take.pan = f32::NAN;
    assert!(library.save(&id, &scene, &trash).is_err());
    assert!(library.read(&id)?.trash.is_empty());
    Ok(())
}

#[test]
fn durability_portable_save_checks_that_the_reader_accepts_the_video() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("studio"))?;
    let mut scene = narrated("Safe", 0);
    let target = dir.path().join("project.dubline");
    fs::write(&target, b"last good version")?;
    fs::write(store.path("media/reference.wav")?, b"audio")?;
    scene.media.video = Some("media/reference.wav".into());
    assert!(archive::save(&target, &scene, &store).is_err());
    assert_eq!(fs::read(target)?, b"last good version");
    Ok(())
}

#[cfg(windows)]
#[test]
fn durability_collect_respects_the_case_insensitive_store() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("studio"))?;
    let library = Library::open(&store)?;
    let scene = narrated("Safe", 1);
    let file = store.path("recordings/TAKE0.WAV")?;
    fs::write(&file, b"audio")?;
    age(&file, Duration::from_secs(3600))?;
    archive::register_path(&file);
    library.save(&Uuid::new_v4().to_string(), &scene, &[])?;
    assert!(store.path("recordings/take0.wav")?.is_file());
    assert_eq!(workspace::collect_garbage(&store, &library, &Default::default(), 0)?, 0);
    assert!(file.exists());
    Ok(())
}

#[test]
fn durability_collection_ignores_non_recycled_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("studio"))?;
    let library = Library::open(&store)?;
    let recycle = store.root().join(workspace::RECYCLE);
    fs::create_dir_all(&recycle)?;
    for name in ["notes.txt", "manual-backup.wav", "1-diary.txt"] {
        fs::write(recycle.join(name), b"keep")?;
    }
    workspace::collect_garbage(&store, &library, &Default::default(), 0)?;
    assert_eq!(tree(&recycle).len(), 3);
    Ok(())
}

#[test]
fn durability_bad_queue_update_keeps_the_original_audio_reference() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut queue = PendingTakes::open(dir.path());
    let entry = pending(1, Some("scene"), 1);
    queue.push(entry.clone(), None)?;
    assert!(queue.update(&entry.upload_id, |record| record.take.volume = f32::INFINITY).is_err());
    assert_eq!(PendingTakes::open(dir.path()).items(), [entry]);
    Ok(())
}

#[test]
fn durability_migration_after_a_crash_cannot_resurrect_a_sent_take() -> Result<()> {
    for has_id in [true, false] {
        let dir = tempfile::tempdir()?;
        let legacy = dir.path().join("pending-take.json");
        let mut queued = pending(2, None, 1);
        PendingTakes::open(dir.path()).push(queued.clone(), None)?;
        if !has_id {
            queued.take.upload_id = None;
        }
        // The old file still exists after the queue file was committed.
        fs::write(&legacy, serde_json::to_vec(&json!({ "line": 2, "invite": queued.invite, "take": queued.take }))?)?;
        let mut queue = PendingTakes::open(dir.path());
        assert_eq!(queue.items().len(), 1);
        queue.remove(&queued.upload_id);
        assert!(PendingTakes::open(dir.path()).is_empty());
    }
    Ok(())
}

#[test]
fn the_library_lists_readable_scenes_and_skips_damaged_or_foreign_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let library = Library::open(&store)?;
    let (older, newer) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    library.save(&older, &narrated("Older", 1), &[])?;
    std::thread::sleep(Duration::from_millis(5));
    let mut recorded = narrated("Newer", 2);
    recorded.lines[0].take_history.push(Take { asset: Some("recordings/old.wav".into()), id: Some("old".into()), ..Take::default() });
    library.save(&newer, &recorded, &[])?;
    let scenes = store.root().join("scenes");
    let damaged = Uuid::new_v4().to_string();
    fs::write(scenes.join(format!("{damaged}.json")), b"{\"scene\":{\"title\":\"Cut")?;
    fs::write(scenes.join("notes.json"), serde_json::to_vec(&json!({ "scene": { "title": "Foreign" }, "modified": 1 }))?)?;
    fs::write(scenes.join(format!("{}.json.tmp", Uuid::new_v4())), b"{}")?;
    fs::create_dir(scenes.join(format!("{}.json", Uuid::new_v4())))?;
    let listed: Vec<_> = library.list()?.into_iter().map(|entry| (entry.id, entry.title, entry.lines, entry.recorded, entry.takes)).collect();
    assert_eq!(listed, [(newer.clone(), "Newer".into(), 3, 2, 3), (older.clone(), "Older".into(), 3, 1, 1)]);
    assert!(library.read(&damaged).is_err());
    // Identifiers are scene names only: nothing outside the library is reached.
    fs::write(store.root().join("settings.json"), b"{}")?;
    for id in ["../settings", "..\\settings", "", "notes"] {
        assert!(library.read(id).is_err() && library.delete(id).is_err(), "{id}");
    }
    assert!(store.root().join("settings.json").exists() && scenes.join("notes.json").exists());
    Ok(())
}

#[test]
fn a_scene_file_in_another_uuid_spelling_neither_lists_nor_stops_collection() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let library = Library::open(&store)?;
    let id = Uuid::new_v4();
    let record = json!({ "scene": narrated("Copied", 0), "modified": 1 });
    fs::write(store.root().join("scenes").join(format!("{}.json", id.simple())), serde_json::to_vec(&record)?)?;
    // An entry that could not be opened or deleted would only mislead.
    for entry in library.list()? {
        library.read(&entry.id).with_context(|| format!("listed {} cannot be read", entry.id))?;
    }
    let orphan = store.root().join("media").join(format!("{}.mp4", Uuid::new_v4()));
    fs::write(&orphan, b"cached video")?;
    age(&orphan, Duration::from_secs(3600))?;
    archive::register_path(&orphan);
    assert_eq!(workspace::collect_garbage(&store, &library, &Default::default(), 0)?, 1);
    Ok(())
}

#[test]
fn the_library_refuses_invalid_scenes_and_keeps_the_saved_one() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let library = Library::open(&Store::new(dir.path().join("workspace"))?)?;
    let id = Uuid::new_v4().to_string();
    let mut scene = narrated("Saved", 1);
    // The longest caption a line may have survives a save and a reopen.
    scene.lines[0].caption = "Я".repeat(2000);
    library.save(&id, &scene, &[])?;
    let mut longer = scene.clone();
    longer.lines[0].caption.push('Я');
    let mut duplicate = scene.clone();
    duplicate.lines[1].id = 1;
    let unsafe_trash = [Line { id: 9, character: "Narrator".into(), start: 0.0, end: 1.0, reference: Some("../outside.wav".into()), ..Line::default() }];
    for (case, candidate, trash) in [("a caption too long", &longer, &[][..]), ("duplicate line ids", &duplicate, &[][..]), ("unsafe trash", &scene, &unsafe_trash[..])] {
        assert!(library.save(&id, candidate, trash).is_err(), "{case} was saved");
        assert_eq!(library.read(&id)?.scene, scene, "{case} replaced the saved scene");
    }
    Ok(())
}

// ----- Collection of unused media ---------------------------------------------------------

#[test]
fn collection_keeps_everything_a_scene_or_its_trash_refers_to() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let library = Library::open(&store)?;
    let file = |name: &str| -> Result<String> {
        let key = name.to_owned();
        fs::write(store.path(&key)?, name)?;
        age(&store.path(&key)?, Duration::from_secs(3600))?;
        store.register(&key);
        Ok(key)
    };
    let mut scene = narrated("Everything", 0);
    let media = &mut scene.media;
    media.video = Some(file("media/video.mkv")?);
    media.original_video = Some(file("media/source.mp4")?);
    media.original = Some(file("media/original.m4a")?);
    media.backing = Some(file("media/backing.wav")?);
    media.base_backing = Some(file("media/base.flac")?);
    media.audio_tracks.push(AudioTrack { index: 0, asset: file("media/track.opus")?, label: String::new(), language: String::new(), codec: String::new() });
    scene.lines[0].reference = Some(file("media/reference.wav")?);
    scene.lines[0].take = Take { asset: Some(file("recordings/main.wav")?), id: Some("main".into()), ..Take::default() };
    scene.lines[0].take_history.push(Take { asset: Some(file("recordings/older.wav")?), id: Some("older".into()), ..Take::default() });
    // A deleted line can come back from the trash with its recordings.
    let trash = [Line {
        id: 7,
        character: "Narrator".into(),
        start: 9.0,
        end: 10.0,
        reference: Some(file("media/trashed-reference.wav")?),
        take: Take { asset: Some(file("recordings/trashed.wav")?), id: Some("trashed".into()), ..Take::default() },
        take_history: vec![Take { asset: Some(file("recordings/trashed-older.wav")?), id: Some("trashed-older".into()), ..Take::default() }],
        ..Line::default()
    }];
    library.save(&Uuid::new_v4().to_string(), &scene, &trash)?;
    // Another scene and the caller's own keep-set (undo, unsent takes) count too.
    let mut other = narrated("Other", 0);
    other.media.video = Some(file("media/other.mp4")?);
    library.save(&Uuid::new_v4().to_string(), &other, &[])?;
    let kept = file("recordings/unsent.wav")?;
    let orphans = [file("media/cached.mp4")?, file("recordings/forgotten.wav")?];
    let before = tree(store.root());
    assert_eq!(workspace::collect_garbage(&store, &library, &[kept].into(), 0)?, 2);
    let after = tree(store.root());
    let gone: Vec<_> = before.iter().filter(|path| !path.starts_with(archive::OWNERSHIP) && !after.contains(path)).cloned().collect();
    assert_eq!(gone, orphans);
    // The orphaned recording waits in the recycle folder; cached media is simply removed.
    let recycled = tree(&store.root().join(workspace::RECYCLE));
    assert!(recycled.len() == 1 && recycled[0].ends_with("forgotten.wav"), "{recycled:?}");
    Ok(())
}

#[test]
fn collection_spares_partial_young_and_foreign_files_and_trims_the_oldest_first() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let library = Library::open(&store)?;
    let write = |key: &str, hours: u64| -> Result<PathBuf> {
        let path = store.root().join(key);
        fs::create_dir_all(archive::parent(&path))?;
        fs::write(&path, b"0123456789")?;
        age(&path, Duration::from_secs(hours * 3600 + 1))?;
        if archive::safe_asset(key) {
            store.register(key);
        }
        Ok(path)
    };
    let spared = [
        write("recordings/capture.partial.wav", 48)?,
        write("recordings/capture.partial.json", 48)?,
        write("recordings/completed.wav", 48)?,
        write("recordings/completed.partial.json", 48)?,
        write("media/readme.txt", 48)?,
        write("media/nested/old.wav", 48)?,
        write("media/.import.mp4", 48)?,
        write("recordings/fresh.wav", 0)?,
    ];
    let oldest = write("recordings/oldest.wav", 30)?;
    let older = write("media/older.mp4", 20)?;
    let newest = write("recordings/newest.wav", 10)?;
    assert_eq!(workspace::cache_usage(&store, &library, &Default::default()), 30);
    // 15 bytes leave room for one 10-byte file: the newest stays.
    assert_eq!(workspace::collect_garbage(&store, &library, &Default::default(), 15)?, 2);
    assert!(!oldest.exists() && !older.exists() && newest.exists());
    for path in spared {
        assert!(path.exists(), "{} was collected", path.display());
    }
    Ok(())
}

#[test]
fn recycled_recordings_are_purged_after_two_weeks_only() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let library = Library::open(&store)?;
    let recycle = store.root().join(workspace::RECYCLE);
    fs::create_dir_all(&recycle)?;
    let day = 86_400_000;
    let expired = recycle.join(format!("{}-{}.wav", timestamp_ms() - 15 * day, Uuid::new_v4()));
    let recent = recycle.join(format!("{}-{}.wav", timestamp_ms() - 13 * day, Uuid::new_v4()));
    let from_scene = recycle.join("1-take0.wav");
    let from_queue = recycle.join("1-pending.wav");
    for path in [&expired, &recent, &from_scene, &from_queue] {
        fs::write(path, b"take")?;
        archive::register_path(path);
    }
    let id = Uuid::new_v4().to_string();
    library.save(&id, &narrated("Restored", 1), &[])?;
    let keep = ["recordings/pending.wav".to_owned()].into();
    assert_eq!(workspace::collect_garbage(&store, &library, &keep, u64::MAX)?, 0);
    assert!(!expired.exists() && recent.exists());
    assert!(from_scene.exists() && from_queue.exists());
    library.delete(&id)?;
    workspace::collect_garbage(&store, &library, &Default::default(), u64::MAX)?;
    assert!(!from_scene.exists() && !from_queue.exists() && recent.exists());
    Ok(())
}

// ----- Moving the project storage ---------------------------------------------------------

/// A workspace with media, a take, a scene, a pack and a recycled take.
fn populated(root: &Path) -> Result<(Store, Vec<(String, Vec<u8>)>)> {
    let store = Store::new(root.to_path_buf())?;
    Library::open(&store)?.save(&Uuid::new_v4().to_string(), &narrated("Moving", 0), &[])?;
    let mut files = vec![
        ("media/video.mp4".to_owned(), vec![7u8; 300_000]),
        ("recordings/take.wav".to_owned(), b"take".to_vec()),
        ("packs/Аниме.zip".to_owned(), b"pack".to_vec()),
        (format!("{}/1-old.wav", workspace::RECYCLE), b"recycled".to_vec()),
    ];
    for (name, bytes) in &files {
        let path = root.join(name);
        fs::create_dir_all(archive::parent(&path))?;
        fs::write(&path, bytes)?;
        archive::register_path(&path);
    }
    for entry in fs::read_dir(root.join("scenes"))? {
        let path = entry?.path();
        files.push((format!("scenes/{}", path.file_name().unwrap().to_string_lossy()), fs::read(&path)?));
    }
    files.sort();
    Ok((store, files))
}

fn holds(root: &Path, files: &[(String, Vec<u8>)]) {
    for (name, bytes) in files {
        assert_eq!(&fs::read(root.join(name)).unwrap_or_default(), bytes, "{name} in {}", root.display());
    }
}

#[test]
fn a_move_copies_every_project_file_and_reports_every_byte() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (store, files) = populated(&dir.path().join("Профиль"))?;
    let calls = std::cell::RefCell::new(Vec::new());
    let moved = workspace::copy_workspace(&store, &dir.path().join("Другой диск"), &|done, total| {
        calls.borrow_mut().push((done, total));
        Ok(())
    })?;
    // The everyday form of the path, never `\\?\…` (Media Foundation reads that as a network path).
    assert_eq!(moved, crate::archive::simplified(&fs::canonicalize(dir.path().join("Другой диск"))?.join("Dubline")));
    assert!(!moved.to_string_lossy().starts_with(r"\\?\"));
    holds(&moved, &files);
    holds(store.root(), &files);
    let total: u64 = files.iter().map(|(_, bytes)| bytes.len() as u64).sum();
    let calls = calls.into_inner();
    assert_eq!(calls.first(), Some(&(0, total)));
    assert_eq!(calls.last(), Some(&(total, total)));
    assert!(calls.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    Ok(())
}

#[test]
fn a_move_refuses_overlapping_and_missing_folders() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (store, files) = populated(&dir.path().join("Projects").join("Dubline"))?;
    for (case, parent) in [
        ("the folder itself", store.root().to_path_buf()),
        ("its parent, whose Dubline folder it is", dir.path().join("Projects")),
        ("a folder inside it", store.root().join("media")),
    ] {
        let error = workspace::copy_workspace(&store, &parent, &|_, _| Ok(())).expect_err(case);
        assert_eq!(storage_error(&error), Some(StorageError::Overlap), "{case}: {error:#}");
        holds(store.root(), &files);
    }
    assert!(!store.root().join("media").join("Dubline").exists());
    let gone = Store::new(dir.path().join("Gone"))?;
    fs::remove_dir_all(gone.root())?;
    let error = workspace::copy_workspace(&gone, &dir.path().join("Target"), &|_, _| Ok(())).expect_err("missing source");
    assert_eq!(storage_error(&error), Some(StorageError::Missing));
    assert!(!dir.path().join("Target").join("Dubline").exists());
    Ok(())
}

#[test]
fn a_move_never_writes_into_an_occupied_or_impossible_destination() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (store, files) = populated(&dir.path().join("Profile"))?;
    let occupied = dir.path().join("Occupied").join("Dubline");
    fs::create_dir_all(&occupied)?;
    fs::write(occupied.join("unrelated.txt"), b"keep")?;
    let error = workspace::copy_workspace(&store, &dir.path().join("Occupied"), &|_, _| Ok(())).expect_err("occupied");
    assert_eq!(storage_error(&error), Some(StorageError::Occupied));
    assert_eq!(tree(&occupied), ["unrelated.txt"]);
    // A folder that is a file, or under one, cannot be created.
    let file = dir.path().join("file.txt");
    fs::write(&file, b"not a folder")?;
    for parent in [file.clone(), file.join("inner")] {
        assert!(workspace::copy_workspace(&store, &parent, &|_, _| Ok(())).is_err());
        assert!(workspace::check_writable(&workspace::destination_for(&parent)).is_err_and(|error| format!("{error:#}").contains("file.txt")));
    }
    assert_eq!(fs::read(&file)?, b"not a folder");
    #[cfg(windows)]
    if let Some(drive) = ('F'..='Z').rev().map(|letter| PathBuf::from(format!("{letter}:\\"))).find(|root| !root.exists()) {
        assert!(workspace::copy_workspace(&store, &drive.join("Projects"), &|_, _| Ok(())).is_err());
        assert!(workspace::check_writable(&drive.join("Projects")).is_err());
    }
    holds(store.root(), &files);
    // An empty Dubline folder is welcome.
    let empty = dir.path().join("Empty");
    fs::create_dir_all(empty.join("Dubline"))?;
    let moved = workspace::copy_workspace(&store, &empty, &|_, _| Ok(()))?;
    holds(&moved, &files);
    Ok(())
}

#[cfg(windows)]
#[test]
fn a_copy_that_fails_midway_removes_what_it_wrote_and_keeps_the_source() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir()?;
    let (store, files) = populated(&dir.path().join("Profile"))?;
    let existing = dir.path().join("Existing");
    fs::create_dir_all(existing.join("Dubline"))?;
    {
        // Packs are copied after media, takes and scenes; this one cannot be read now.
        let _locked = File::options().read(true).share_mode(0).open(store.root().join("packs").join("Аниме.zip"))?;
        for parent in [dir.path().join("Fresh"), existing.clone()] {
            assert!(workspace::copy_workspace(&store, &parent, &|_, _| Ok(())).is_err());
            assert!(tree(&parent).is_empty(), "{:?}", tree(&parent));
        }
        assert!(!dir.path().join("Fresh").join("Dubline").exists(), "A folder the copy created is removed");
        assert!(existing.join("Dubline").is_dir(), "A folder the person chose stays");
    }
    holds(store.root(), &files);
    let moved = workspace::copy_workspace(&store, &existing, &|_, _| Ok(()))?;
    holds(&moved, &files);
    Ok(())
}

#[test]
fn durability_finishing_a_move_to_the_same_folder_does_not_erase_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("Old"))?;
    let path = store.path("recordings/take.wav")?;
    fs::write(&path, b"audio")?;
    let _ = workspace::finish_move(store.root(), &store.root().join("."));
    assert_eq!(fs::read(&path)?, b"audio");
    Ok(())
}

#[cfg(windows)]
#[test]
fn durability_unreadable_scene_copies_are_not_assumed_equal() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir()?;
    let old = Store::new(dir.path().join("Old"))?;
    let library = Library::open(&old)?;
    let id = Uuid::new_v4().to_string();
    library.save(&id, &narrated("First", 0), &[])?;
    let new = workspace::copy_workspace(&old, &dir.path().join("New"), &|_, _| Ok(()))?;
    library.save(&id, &narrated("Final", 0), &[])?;
    let path = PathBuf::from("scenes").join(format!("{id}.json"));
    // Both handles still allow deletion, but neither allows reading.
    let _old_lock = File::options().write(true).share_mode(4).open(old.root().join(&path))?;
    let _new_lock = File::options().write(true).share_mode(4).open(new.join(&path))?;
    let leftovers = workspace::finish_move(old.root(), &new);
    assert!(leftovers.contains(&old.root().join(&path)));
    drop((_old_lock, _new_lock));
    assert_eq!(library.read(&id)?.scene.title, "Final");
    Ok(())
}

#[test]
fn finishing_a_move_never_drops_a_newer_file_of_the_old_folder() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let old = Store::new(dir.path().join("Old"))?;
    let library = Library::open(&old)?;
    let (same, longer) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    library.save(&same, &narrated("First", 0), &[])?;
    library.save(&longer, &narrated("Short", 0), &[])?;
    let new = workspace::copy_workspace(&old, &dir.path().join("New"), &|_, _| Ok(()))?;
    // While the copy ran, the host saved both scenes again and a take arrived.
    library.save(&same, &narrated("Final", 0), &[])?;
    library.save(&longer, &narrated("A much longer title", 0), &[])?;
    fs::write(old.root().join("recordings").join("late.wav"), b"late")?;
    archive::register_path(&old.root().join("recordings/late.wav"));
    let leftovers = workspace::finish_move(old.root(), &new);
    let moved = Library::open(&Store::new(new.clone())?)?;
    for (id, title) in [(&same, "Final"), (&longer, "A much longer title")] {
        let kept_old = leftovers.iter().any(|path| path.ends_with(format!("{id}.json")));
        let title_new = moved.read(id)?.scene.title;
        assert!(title_new == title || kept_old && library.read(id)?.scene.title == title, "{title} was lost");
    }
    assert_eq!(fs::read(new.join("recordings").join("late.wav"))?, b"late");
    Ok(())
}

#[test]
fn a_damaged_legacy_scene_stops_cleanup_and_migration() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("old"))?;
    let library = Library::open(&store)?;
    let mut scene = narrated("Early project", 1);
    scene.media.video = Some("media/original.mp4".into());
    for asset in scene.asset_refs() {
        let path = store.path(asset)?;
        fs::write(&path, b"the only copy")?;
        age(&path, Duration::from_secs(3600))?;
        store.register(asset);
    }
    let legacy = store.root().join("scene.json");
    let mut bytes = serde_json::to_vec(&scene)?;
    bytes.pop();
    let mut invalid = scene.clone();
    invalid.lines[0].end = 0.0;
    for damaged in [bytes, serde_json::to_vec(&invalid)?] {
        fs::write(&legacy, &damaged)?;
        let before = tree(store.root());
        assert!(workspace::collect_garbage(&store, &library, &Default::default(), 0).is_err());
        assert!(workspace::copy_workspace(&store, &dir.path().join("new"), &|_, _| Ok(())).is_err());
        assert_eq!(tree(store.root()), before);
    }
    fs::write(&legacy, serde_json::to_vec(&scene)?)?;
    assert_eq!(workspace::collect_garbage(&store, &library, &Default::default(), 0)?, 0);
    for asset in scene.asset_refs() {
        assert_eq!(fs::read(store.path(asset)?)?, b"the only copy");
    }
    Ok(())
}

#[test]
fn a_legacy_scene_keeps_its_recording_through_cleanup_and_a_move() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("old"))?;
    let library = Library::open(&store)?;
    let scene = narrated("Legacy project", 1);
    let asset = scene.lines[0].take.asset.as_deref().context("legacy recording")?;
    let wav = store.path(asset)?;
    fs::write(&wav, b"old voice")?;
    age(&wav, Duration::from_secs(3600))?;
    store.register(asset);
    let legacy = store.root().join("scene.json");
    fs::write(&legacy, serde_json::to_vec(&scene)?)?;
    assert_eq!(workspace::collect_garbage(&store, &library, &Default::default(), 0)?, 0);
    let parent = dir.path().join("new");
    assert!(workspace::copy_workspace(&store, &parent, &|done, _| {
        anyhow::ensure!(done == 0, "stop after copying the scene");
        Ok(())
    }).is_err());
    assert!(!workspace::destination_for(&parent).exists());
    assert!(legacy.exists() && wav.exists());
    let copied = workspace::copy_workspace(&store, &parent, &|_, _| Ok(()))?;
    assert!(workspace::finish_move(store.root(), &copied).is_empty());
    let new = Store::new(copied)?;
    assert_eq!(workspace::read_legacy(&new)?, scene);
    assert_eq!(fs::read(new.path(asset)?)?, b"old voice");
    assert!(!legacy.exists() && !wav.exists());
    // A different application's file with a common name stays where it was.
    fs::write(&legacy, br#"{"document":"other"}"#)?;
    let copied = workspace::copy_workspace(&store, &dir.path().join("elsewhere"), &|_, _| Ok(()))?;
    workspace::finish_move(store.root(), &copied);
    assert!(!copied.join("scene.json").exists());
    assert_eq!(fs::read(legacy)?, br#"{"document":"other"}"#);
    Ok(())
}

#[test]
fn a_move_copies_a_changed_file_needed_by_a_saved_scene_without_removing_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("Old"))?;
    let library = Library::open(&store)?;
    let id = Uuid::new_v4().to_string();
    let name = "recordings/take0.wav";
    let path = store.path(name)?;
    fs::write(&path, b"original")?;
    archive::register_path(&path);
    library.save(&id, &narrated("Older project", 1), &[])?;
    fs::write(&path, b"externally edited")?;
    assert!(!archive::owns_path(&path));
    let new = workspace::copy_workspace(&store, &dir.path().join("New"), &|_, _| Ok(()))?;
    let active = [name.to_owned()].into();
    let leftovers = workspace::finish_move_with_progress(store.root(), &new, &active, |_, _| {});
    assert!(leftovers.contains(&path));
    assert_eq!(fs::read(path)?, b"externally edited");
    let moved = Store::new(new)?;
    let doc = Library::open(&moved)?.read(&id)?;
    let asset = doc.scene.lines[0].take.asset.as_deref().context("saved recording")?;
    assert_eq!(fs::read(moved.path(asset)?)?, b"externally edited");
    Ok(())
}

#[test]
fn a_move_preserves_unrelated_files_and_reports_same_length_conflicts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (store, _) = populated(&dir.path().join("Old"))?;
    let personal = ["packs/notes.txt", "packs/holiday.zip", "media/holiday.mp4", "recordings/final.wav"];
    for name in personal {
        fs::write(store.root().join(name), b"first")?;
    }
    let moved = workspace::copy_workspace(&store, &dir.path().join("New"), &|_, _| Ok(()))?;
    for name in personal {
        assert!(!moved.join(name).exists());
        fs::write(store.root().join(name), b"later")?;
    }
    // A registered pack was saved again. Make the new receipt valid too, so the check
    // has to compare contents and cannot rely on names, length or ownership alone.
    let pack = store.root().join("packs/Аниме.zip");
    fs::write(&pack, b"edit")?;
    archive::register_path(&pack);
    let video = moved.join("media/video.mp4");
    let mut changed = fs::read(&video)?;
    *changed.last_mut().unwrap() = 8;
    fs::write(&video, &changed)?;
    let leftovers = workspace::finish_move(store.root(), &moved);
    assert!(leftovers.contains(&pack) && leftovers.contains(&store.root().join("media/video.mp4")));
    assert_eq!(fs::read(&pack)?, b"edit");
    assert_eq!(fs::read(moved.join("packs/Аниме.zip"))?, b"pack");
    assert_eq!(fs::read(store.root().join("media/video.mp4"))?, vec![7; 300_000]);
    assert_eq!(fs::read(&video)?, changed);
    for name in personal {
        assert_eq!(fs::read(store.root().join(name))?, b"later");
        assert!(!moved.join(name).exists());
    }
    assert!(!store.root().join("recordings/take.wav").exists());
    assert!(archive::owns_path(&moved.join("recordings/take.wav")));
    Ok(())
}

#[test]
fn finishing_a_move_into_a_folder_that_refuses_files_deletes_nothing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (store, files) = populated(&dir.path().join("Old"))?;
    let blocked = dir.path().join("file.txt");
    fs::write(&blocked, b"not a folder")?;
    let leftovers = workspace::finish_move(store.root(), &blocked.join("Dubline"));
    assert_eq!(leftovers.len(), files.len());
    holds(store.root(), &files);
    Ok(())
}

#[test]
fn removing_a_moved_workspace_leaves_foreign_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (store, _) = populated(&dir.path().join("Old"))?;
    fs::write(store.root().join("notes.txt"), b"mine")?;
    fs::create_dir_all(store.root().join("media").join("nested"))?;
    fs::write(store.root().join("media").join("nested").join("keep.wav"), b"mine")?;
    assert!(workspace::remove_workspace_files(store.root()).is_empty());
    assert_eq!(tree(store.root()), ["media/nested/keep.wav", "notes.txt"]);
    assert!(!workspace::is_workspace(store.root()));
    Ok(())
}

// ----- Crash recovery ---------------------------------------------------------------------

/// The header of a 16-bit PCM WAV at 48 kHz whose data chunk claims `claimed` bytes, with
/// `extra` chunks between the format and the data.
fn wav_header(channels: u16, extra: &[u8], claimed: u32) -> Vec<u8> {
    let align = channels * 2;
    let mut bytes = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(channels.to_le_bytes());
    bytes.extend(48_000u32.to_le_bytes());
    bytes.extend((48_000 * u32::from(align)).to_le_bytes());
    bytes.extend(align.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(extra);
    bytes.extend(b"data");
    bytes.extend(claimed.to_le_bytes());
    bytes
}

#[test]
fn cut_off_recordings_get_a_header_that_matches_their_audio() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("take.wav");
    let list = [b"LIST".as_slice(), &4u32.to_le_bytes(), b"INFO"].concat();
    // (channels, extra chunks, claimed bytes, bytes on disk, frames expected)
    for (channels, extra, claimed, data, frames) in [
        (1, &[][..], 0, 0, 0),
        (1, &[][..], 0, 1001, 500),
        (1, &[][..], u32::MAX, 96_000, 48_000),
        (1, &list[..], 0, 10, 5),
        (2, &[][..], 0, 4 * 7 + 3, 7),
    ] {
        let mut bytes = wav_header(channels, extra, claimed);
        let header = bytes.len() as u64;
        bytes.extend((0..data).map(|index| index as u8));
        fs::write(&path, &bytes)?;
        assert_eq!(audio::repair_wav(&path)?, frames);
        let reader = hound::WavReader::open(&path)?;
        assert_eq!(u64::from(reader.duration()), frames);
        assert_eq!(fs::metadata(&path)?.len(), header + frames * u64::from(channels) * 2);
    }
    // An odd-sized chunk is followed by a pad byte before the audio.
    let mut padded = wav_header(1, &[b"LIST".as_slice(), &3u32.to_le_bytes(), b"abc\0"].concat(), 0);
    let header = padded.len() as u64;
    padded.extend([9u8; 11]);
    fs::write(&path, &padded)?;
    assert_eq!(audio::repair_wav(&path)?, 5);
    assert_eq!(fs::metadata(&path)?.len(), header + 10);
    fs::write(&path, b"")?;
    assert_eq!(audio::repair_wav(&path)?, 0);
    let mut no_format = b"RIFF\0\0\0\0WAVEdata\0\0\0\0".to_vec();
    no_format.extend([1, 2, 3, 4]);
    let mut zero_align = wav_header(1, &[], 0);
    zero_align[32..34].copy_from_slice(&0u16.to_le_bytes());
    let no_data = wav_header(1, &[], 0)[..36].to_vec();
    for (case, bytes) in [("not a WAV", b"ID3 not a wave file".to_vec()), ("no format", no_format), ("a zero frame size", zero_align), ("no data chunk", no_data)] {
        fs::write(&path, &bytes)?;
        assert!(audio::repair_wav(&path).is_err(), "{case}");
        assert_eq!(fs::read(&path)?, bytes, "{case} was changed");
    }
    Ok(())
}

#[test]
fn recovering_partials_keeps_finished_and_unreadable_recordings() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let partial = |key: &str, bytes: &[u8]| -> Result<PathBuf> {
        let path = audio::partial_path(&store, key)?;
        fs::write(&path, bytes)?;
        Ok(path)
    };
    let mut audio = wav_header(1, &[], 0);
    audio.extend([1u8; 9_600]);
    // Without the note of what it was for, a recording is still recovered.
    let lonely = format!("recordings/{}.wav", Uuid::new_v4());
    partial(&lonely, &audio)?;
    // A finished recording under the same name is never replaced.
    let finished = format!("recordings/{}.wav", Uuid::new_v4());
    fs::write(store.path(&finished)?, b"finished take")?;
    let shadow = partial(&finished, &audio)?;
    // What cannot be read now is left for a later start.
    let garbage = partial(&format!("recordings/{}.wav", Uuid::new_v4()), b"garbage")?;
    let recovered = audio::recover_partials(&store);
    assert_eq!(recovered.len(), 1);
    assert_eq!((recovered[0].key.as_str(), recovered[0].note.as_deref()), (lonely.as_str(), None));
    assert!((recovered[0].duration - 0.1).abs() < 1e-9);
    assert_eq!(fs::read(store.path(&finished)?)?, b"finished take");
    assert!(shadow.exists() && fs::read(&garbage)? == b"garbage");
    // Simulate a second crash before the queue has been committed. The marker
    // protects the repaired file from both a restart and cache cleanup.
    let retry = audio::recover_partials(&store);
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0].key, lonely);
    let note = audio::partial_note(&store, &lonely)?;
    let target = store.path(&lonely)?;
    age(&target, Duration::from_secs(3600))?;
    store.register(&lonely);
    assert_eq!(workspace::collect_garbage(&store, &Library::open(&store)?, &Default::default(), 0)?, 0);
    assert!(target.exists());
    fs::remove_file(note)?;
    assert!(audio::recover_partials(&store).is_empty(), "The studio committed the recording and retired the marker");
    Ok(())
}

#[test]
fn recovery_ignores_unrelated_partial_files_and_waits_for_an_unavailable_note() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let mut wav = wav_header(1, &[], 0);
    wav.extend([7u8; 100]);
    let folder = store.root().join("recordings");
    fs::write(folder.join("song.partial.wav"), &wav)?;
    fs::write(folder.join("empty.partial.wav"), [])?;
    fs::write(folder.join("empty.partial.json"), b"personal notes")?;
    let pending = format!("recordings/{}.wav", Uuid::new_v4());
    let path = audio::partial_path(&store, &pending)?;
    let note = audio::partial_note(&store, &pending)?;
    fs::write(&path, &wav)?;
    fs::create_dir(&note)?;
    assert!(audio::recover_partials(&store).is_empty());
    assert_eq!(fs::read(folder.join("song.partial.wav"))?, wav);
    assert!(folder.join("empty.partial.wav").is_file());
    assert_eq!(fs::read(folder.join("empty.partial.json"))?, b"personal notes");
    assert_eq!(fs::read(&path)?, wav);
    fs::remove_dir(&note)?;
    fs::write(&note, br#"{"line":2}"#)?;
    let restored = audio::recover_partials(&store);
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].note.as_deref(), Some(br#"{"line":2}"#.as_slice()));
    Ok(())
}

#[test]
fn the_crash_log_rotates_at_its_limit_and_keeps_the_previous_log() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let log = dir.path().join(recovery::CRASH_LOG);
    fs::write(&log, vec![b'x'; (1 << 20) + 1])?;
    recovery::append_crash(dir.path(), "boom ünïcode", "src/x.rs:1")?;
    assert_eq!(fs::metadata(dir.path().join("crash.old.log"))?.len(), (1 << 20) + 1);
    let text = fs::read_to_string(&log)?;
    assert!(text.contains("boom ünïcode") && text.contains("src/x.rs:1") && text.len() < 1 << 20);
    assert_eq!(recovery::take_crash_notice(dir.path()), Some(log));
    assert_eq!(recovery::panic_message(&"text"), "text");
    assert_eq!(recovery::panic_message(&String::from("owned")), "owned");
    assert_eq!(recovery::panic_message(&42), "unknown panic");
    Ok(())
}

fn pending(line: u64, scene: Option<&str>, recorded_at: u64) -> PendingTake {
    let upload_id = Uuid::new_v4().to_string();
    PendingTake {
        upload_id: upload_id.clone(),
        scene: scene.map(str::to_owned),
        invite: "host:1#key".into(),
        line,
        previous: None,
        take: Take { asset: Some(format!("recordings/{upload_id}.wav")), upload_id: Some(upload_id), ..Take::default() },
        recorded_at,
        caption: String::new(),
        character: String::new(),
        held: None,
        clip: None,
    }
}

#[test]
fn a_damaged_queue_protects_recordings_but_still_allows_media_cleanup() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let library = Library::open(&store)?;
    let mut queue = PendingTakes::open(dir.path());
    let entry = pending(2, Some("s"), 20);
    let wav = store.path(entry.take.asset.as_deref().unwrap())?;
    let media = store.path("media/orphan.mp4")?;
    let recycled = store.root().join(workspace::RECYCLE).join("1-previous.wav");
    fs::create_dir_all(archive::parent(&recycled))?;
    for path in [&wav, &media, &recycled] {
        fs::write(path, b"test")?;
        age(path, Duration::from_secs(3600))?;
        archive::register_path(path);
    }
    queue.push(entry.clone(), None)?;
    let file = dir.path().join("pending-takes").join(format!("{}.json", entry.upload_id));
    let intact = fs::read(&file)?;
    fs::write(&file, b"{")?;
    let damaged = PendingTakes::open(dir.path());
    assert!(damaged.is_empty() && !damaged.inventory_complete());
    let keep = Default::default();
    assert_eq!(workspace::cache_usage_checked(&store, &library, &keep, damaged.inventory_complete()), 4);
    assert_eq!(workspace::collect_garbage_checked(&store, &library, &keep, 0, damaged.inventory_complete())?, 1);
    assert!(wav.exists() && recycled.exists() && !media.exists());
    let mut incomplete = entry.clone();
    incomplete.take.asset = None;
    fs::write(&file, serde_json::to_vec(&incomplete)?)?;
    let readable = PendingTakes::open(dir.path());
    assert!(!readable.inventory_complete() && readable.get(&entry.upload_id).is_some());
    fs::write(&file, intact)?;
    let restored = PendingTakes::open(dir.path());
    assert!(restored.inventory_complete() && restored.get(&entry.upload_id).is_some());
    Ok(())
}

#[test]
fn one_damaged_pending_take_never_hides_the_others() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut queue = PendingTakes::open(dir.path());
    let (late, early, damaged) = (pending(1, Some("s"), 300), pending(2, Some("s"), 100), pending(3, Some("s"), 200));
    for entry in [&late, &early, &damaged] {
        queue.push(entry.clone(), None)?;
    }
    let folder = dir.path().join("pending-takes");
    let file = folder.join(format!("{}.json", damaged.upload_id));
    let bytes = fs::read(&file)?;
    fs::write(&file, &bytes[..bytes.len() / 2])?;
    fs::write(folder.join("notes.txt"), b"not a take")?;
    let foreign = PendingTake { upload_id: "../escape".into(), ..pending(4, Some("s"), 50) };
    fs::write(folder.join("foreign.json"), serde_json::to_vec(&foreign)?)?;
    let reopened = PendingTakes::open(dir.path());
    let lines: Vec<u64> = reopened.items().iter().map(|item| item.line).collect();
    assert_eq!(lines, [2, 1], "Oldest first; the damaged and foreign records are skipped");
    assert_eq!(reopened.next(Some("s"), "").map(|item| item.line), Some(2));
    assert_eq!(reopened.assets().count(), 2);
    Ok(())
}

#[test]
fn held_and_other_room_takes_are_never_replaced_by_a_newer_take() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut queue = PendingTakes::open(dir.path());
    let held = PendingTake { held: Some("refused".into()), ..pending(1, Some("a"), 1) };
    let other_scene = pending(1, Some("b"), 2);
    let other_room = PendingTake { invite: "other:2#key".into(), ..pending(1, Some("a"), 3) };
    for entry in [&held, &other_scene, &other_room] {
        assert!(queue.push(entry.clone(), None)?.is_empty());
    }
    let unsent = pending(1, Some("a"), 4);
    assert!(queue.push(unsent.clone(), None)?.is_empty());
    // A recovered take is held; it never replaces one that waits to be sent.
    let recovered = PendingTake { held: Some("unsent.recovered".into()), ..pending(1, Some("a"), 5) };
    assert!(queue.push(recovered.clone(), None)?.is_empty());
    assert_eq!(queue.items().len(), 5);
    let newer = pending(1, Some("a"), 6);
    assert_eq!(queue.push(newer.clone(), None)?, [unsent.clone()]);
    queue.update(&newer.upload_id, |entry| entry.caption = "Подпись".into())?;
    let mut reopened = PendingTakes::open(dir.path());
    assert_eq!(reopened.items().len(), 5);
    assert_eq!(reopened.get(&newer.upload_id).map(|item| item.caption.as_str()), Some("Подпись"));
    assert!(reopened.get(&unsent.upload_id).is_none());
    assert_eq!(reopened.remove(&held.upload_id), Some(held.clone()));
    assert!(PendingTakes::open(dir.path()).get(&held.upload_id).is_none());
    // A record the disk refuses stays in memory, and the caller hears of it.
    let invalid = PendingTake { upload_id: "not-a-uuid".into(), ..pending(2, Some("a"), 7) };
    assert!(reopened.push(invalid.clone(), None).is_err());
    assert!(reopened.get("not-a-uuid").is_some());
    // Without a scene, the invitation decides; an empty one matches nothing.
    let legacy = PendingTake { scene: None, ..pending(3, None, 8) };
    assert!(legacy.belongs_to(None, "  host:1#key \n") && !legacy.belongs_to(None, "other"));
    assert!(!PendingTake { invite: String::new(), ..legacy }.belongs_to(None, ""));
    Ok(())
}

#[test]
fn an_earlier_single_pending_take_without_audio_or_already_queued_is_not_imported() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let legacy = dir.path().join("pending-take.json");
    fs::write(&legacy, serde_json::to_vec(&json!({ "line": 2, "take": Take::default() }))?)?;
    assert!(PendingTakes::open(dir.path()).is_empty() && !legacy.exists());
    fs::write(&legacy, b"{\"line\":")?;
    let damaged = PendingTakes::open(dir.path());
    assert!(damaged.is_empty() && !damaged.inventory_complete());
    assert_eq!(fs::read(&legacy)?, b"{\"line\":");
    let mut queue = PendingTakes::open(dir.path());
    let queued = pending(2, None, 1);
    queue.push(queued.clone(), None)?;
    fs::write(&legacy, serde_json::to_vec(&json!({ "line": 2, "invite": "host:1#key", "take": queued.take }))?)?;
    let reopened = PendingTakes::open(dir.path());
    assert_eq!(reopened.items(), [queued]);
    Ok(())
}

/// A scenes folder that went missing (removed by hand, or left behind by a storage move) is
/// made again by the next save, instead of every save failing with "path not found".
#[test]
fn a_scene_save_makes_its_folder_again_when_it_is_gone() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("Dubline"))?;
    let library = Library::open(&store)?;
    fs::remove_dir_all(store.root().join("scenes"))?;
    let id = Uuid::new_v4().to_string();
    library.save(&id, &narrated("Kept", 1), &[])?;
    assert!(store.root().join("scenes").join(format!("{id}.json")).is_file());
    Ok(())
}
