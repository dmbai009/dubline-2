//! Scenario tests: storage.
//!
//! What people bring in and take out as files: subtitles, Voxalike packs and project files that
//! other programs wrote or a transfer damaged, folders and drives in unusual shapes, and the
//! crash log.
use crate::archive::{self, Store};
use crate::model::{Line, MAX_LINES, Scene};
use crate::recovery;
use crate::subtitles::{self, Format};
use crate::voxalike;
use crate::workspace::{self, Library, NoSpace};
use anyhow::{Context, Result};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;

fn line(start: f64, end: f64, character: &str, caption: &str) -> Line {
    Line { id: 1, start, end, character: character.into(), caption: caption.into(), ..Line::default() }
}

/// Writes one line in `format` and reads it back.
fn there_and_back(line: &Line, format: Format) -> Result<Line> {
    let written = subtitles::serialize(std::slice::from_ref(line), format)?;
    let mut read = subtitles::parse(&written, format)?;
    assert_eq!(read.len(), 1, "{written}");
    Ok(read.remove(0))
}

fn captions(text: &str, format: Format) -> Result<Vec<String>> {
    Ok(subtitles::parse(text, format)?.into_iter().map(|line| line.caption).collect())
}

/// How many files `folder` of the store holds.
fn stored(store: &Store, folder: &str) -> Result<usize> {
    Ok(fs::read_dir(store.root().join(folder))?.count())
}

fn zip(path: &Path, files: &[(&str, &[u8])]) -> Result<()> {
    let mut zip = zip::ZipWriter::new(fs::File::create(path)?);
    for (name, bytes) in files {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())?;
        zip.write_all(bytes)?;
    }
    zip.finish()?;
    Ok(())
}

/// Where the central directory record of `name` starts.
fn central_record(bytes: &[u8], name: &str) -> Result<usize> {
    (0..bytes.len() - 46)
        .find(|&at| bytes[at..at + 4] == *b"PK\x01\x02" && bytes[at + 46..].starts_with(name.as_bytes()))
        .context("central directory record")
}

// ----- Subtitles --------------------------------------------------------------------------

#[test]
fn captions_with_a_blank_looking_row_keep_their_text() -> Result<()> {
    // Importing the ASS text `a\N\h\Nb` makes such a caption.
    let imported = subtitles::parse("Dialogue: 0,0:00:01.00,0:00:02.00,Default,Mia,0,0,0,,first\\N\\h\\Nlast", Format::Ass)?;
    assert_eq!(imported[0].caption, "first\n \nlast");
    let read = [Format::Srt, Format::Vtt].map(|format| there_and_back(&imported[0], format).map(|line| line.caption).unwrap_or_default());
    assert!(read.iter().all(|caption| caption.starts_with("first\n") && caption.ends_with("\nlast")), "{read:?}");
    Ok(())
}

#[test]
fn ass_exports_keep_exact_times_when_a_caption_ends_with_a_space() -> Result<()> {
    let read = there_and_back(&line(1.234, 2.345, "Mia, Bob", "Wait "), Format::Ass)?;
    assert_eq!((read.start, read.end, read.character.as_str(), read.caption.trim_end()), (1.234, 2.345, "Mia, Bob", "Wait"));
    Ok(())
}

#[test]
fn exported_captions_keep_their_rows_whatever_ends_them() -> Result<()> {
    for format in [Format::Srt, Format::Vtt, Format::Ass] {
        let read = there_and_back(&line(1.0, 2.0, "Mia\r\nBob", "one\r\ntwo\rthree\n\nfive"), format)?;
        assert_eq!((read.character.lines().count(), read.caption.as_str()), (1, "one\ntwo\nthree\n\nfive"), "{}", format.extension());
    }
    Ok(())
}

#[test]
fn a_cue_shorter_than_ass_can_express_stays_visible_in_other_programs() -> Result<()> {
    let cue = line(1.001, 1.004, "Mia", "Hm");
    let written = subtitles::serialize(std::slice::from_ref(&cue), Format::Ass)?;
    // Dubline reads its exact times; a player reads only the event row.
    assert_eq!(subtitles::parse(&written, Format::Ass)?[0].end, 1.004);
    let event = written.lines().filter(|row| !row.starts_with(';')).collect::<Vec<_>>().join("\n");
    let shown = subtitles::parse(&event, Format::Ass)?;
    assert_eq!((shown[0].start, shown[0].end), (1.0, 1.01));
    Ok(())
}

#[test]
fn cues_without_an_empty_row_between_them_do_not_take_the_next_number() -> Result<()> {
    let srt = "1\n00:00:01,000 --> 00:00:02,000\nHello\n2\n00:00:03,000 --> 00:00:04,000\nBye\n";
    assert_eq!(captions(srt, Format::Srt)?, ["Hello", "Bye"]);
    Ok(())
}

#[test]
fn srt_keeps_role_qualifiers_and_arrows_in_dialogue() -> Result<()> {
    let cue = line(1.0, 2.0, "Анна (за кадром)", "Смотри направо");
    assert_eq!(there_and_back(&cue, Format::Srt)?, cue);
    let script = "1\n00:00:01,000 --> 00:00:02,000\nHere --> there\nThen back\n\n2\n00:00:03,000 --> 00:00:04,000\nBye";
    assert_eq!(captions(script, Format::Srt)?, ["Here --> there\nThen back", "Bye"]);
    Ok(())
}

#[test]
fn numbers_inside_a_caption_stay() -> Result<()> {
    let srt = "1\n00:00:01,000 --> 00:00:02,000\nThe answer is\n42\n\n2\n00:00:03,000 --> 00:00:04,000\n7\n";
    assert_eq!(captions(srt, Format::Srt)?, ["The answer is\n42", "7"]);
    Ok(())
}

#[test]
fn a_file_holds_as_many_cues_as_a_scene_and_no_more() -> Result<()> {
    let srt = |count: usize| (0..count).map(|n| format!("{}\n00:00:{:02},000 --> 00:00:{:02},500\nCue\n\n", n + 1, n % 60, n % 60)).collect::<String>();
    let ass = |count: usize| "Dialogue: 0,0:00:01.00,0:00:02.00,Default,Mia,0,0,0,,Cue\n".repeat(count);
    for (format, full, over) in [(Format::Srt, srt(MAX_LINES), srt(MAX_LINES + 1)), (Format::Ass, ass(MAX_LINES), ass(MAX_LINES + 1))] {
        assert_eq!(subtitles::parse(&full, format)?.len(), 2_000, "{}", format.extension());
        let error = subtitles::parse(&over, format).expect_err("One cue too many");
        assert!(error.to_string().contains("Too many subtitle cues"), "{error:#}");
    }
    Ok(())
}

#[test]
fn ass_columns_are_found_by_their_names() -> Result<()> {
    let script = |format: &str, row: &str| format!("[Events]\nFormat: {format}\nDialogue: {row}\n");
    let read = subtitles::parse(&script("Style, Actor, End, Start, Text", "Default,Mia,0:00:02.50,0:00:01.00,Hello, there"), Format::Ass)?;
    assert_eq!((read[0].start, read[0].end, read[0].character.as_str(), read[0].caption.as_str()), (1.0, 2.5, "Mia", "Hello, there"));
    // Without a text column there is nothing to import.
    let error = subtitles::parse(&script("Layer, Start, End, Style, Name", "0,0:00:01.00,0:00:02.00,Default,Mia"), Format::Ass).expect_err("No text");
    assert!(error.to_string().contains("No subtitle cues"), "{error:#}");
    Ok(())
}

#[test]
fn an_opening_bracket_that_never_closes_is_text() -> Result<()> {
    let srt = "1\n00:00:01,000 --> 00:00:02,000\nI <3 you\n\n2\n00:00:03,000 --> 00:00:04,000\n<i>Me</i> <too\n";
    assert_eq!(captions(srt, Format::Srt)?, ["I <3 you", "Me <too"]);
    assert_eq!(captions("Dialogue: 0,0:00:01.00,0:00:02.00,Default,Mia,0,0,0,,{\\i1}So{\\i0} {odd", Format::Ass)?, ["So {odd"]);
    Ok(())
}

// ----- Voxalike packs ---------------------------------------------------------------------

const PACK_VIDEO: (&str, &[u8]) = ("dub_video.mp4", b"fixture video");
const PACK_LINE: (&str, &[u8]) = ("001.ini", b"caption=Hi\ndub_timestamps=[1.0, 2.0]\n");

/// A store and a pack of the video, one line and `extra` files.
fn pack(dir: &Path, extra: &[(&str, &[u8])]) -> Result<(Store, PathBuf)> {
    let path = dir.join("pack.zip");
    zip(&path, &[&[PACK_VIDEO, PACK_LINE], extra].concat())?;
    Ok((Store::new(dir.join("store"))?, path))
}

#[test]
fn a_pack_opens_with_a_note_in_an_old_encoding() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // "Привет" in Windows-1251.
    let (store, path) = pack(dir.path(), &[("readme.txt", b"\xcf\xf0\xe8\xe2\xe5\xf2")])?;
    assert_eq!(voxalike::import(&path, &store)?.lines.len(), 1);
    Ok(())
}

#[test]
fn a_pack_opens_with_notes_of_the_same_name() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (store, path) = pack(dir.path(), &[("a/readme.txt", b"One"), ("b/readme.txt", b"Two")])?;
    assert_eq!(voxalike::import(&path, &store)?.lines.len(), 1);
    Ok(())
}

#[test]
fn a_pack_opens_with_line_files_numbered_by_time() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // A date and time down to the millisecond is above the largest line number of a scene.
    let (store, path) = pack(dir.path(), &[("20251231235959123.ini", b"caption=Late\ndub_timestamps=[3.0, 4.0]\n")])?;
    let scene = voxalike::import(&path, &store)?;
    assert_eq!(scene.lines.iter().map(|line| line.caption.as_str()).collect::<Vec<_>>(), ["Hi", "Late"]);
    Ok(())
}

#[test]
fn pack_ids_at_the_limit_leave_room_for_unnumbered_lines() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (store, path) = pack(dir.path(), &[
        ("9007199254740989.ini", PACK_LINE.1),
        ("9007199254740990.ini", PACK_LINE.1),
        ("intro.ini", PACK_LINE.1),
    ])?;
    let scene = voxalike::import(&path, &store)?;
    scene.validate()?;
    assert_eq!(scene.lines.len(), 4);
    assert_eq!(scene.lines[2].id, crate::model::MAX_LINE_ID);
    Ok(())
}

#[test]
fn a_pack_numbers_lines_whose_file_names_give_no_usable_number() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (store, path) = pack(dir.path(), &[
        ("intro.ini", b"caption=No number\ndub_timestamps=[3.0, 4.0]\n"),
        ("99999999999999999999999.ini", b"caption=Beyond any number\ndub_timestamps=[5.0, 6.0]\n"),
        ("000.ini", b"caption=Zero\ndub_timestamps=[7.0, 8.0]\n"),
        ("take_1.ini", b"caption=Same number\ndub_timestamps=[9.0, 10.0]\n"),
    ])?;
    let scene = voxalike::import(&path, &store)?;
    let mut captions: Vec<_> = scene.lines.iter().map(|line| line.caption.as_str()).collect();
    captions.sort_unstable();
    assert_eq!(captions, ["Beyond any number", "Hi", "No number", "Same number", "Zero"]);
    let ids: std::collections::BTreeSet<_> = scene.lines.iter().map(|line| line.id).collect();
    assert!(ids.len() == 5 && !ids.contains(&0), "{ids:?}");
    Ok(())
}

#[test]
fn malformed_packs_are_refused_and_leave_nothing_in_the_store() -> Result<()> {
    let refused = |extra: &[(&str, &[u8])], change: &dyn Fn(&mut Vec<u8>) -> Result<()>, reason: &str| -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (store, path) = pack(dir.path(), extra)?;
        let mut bytes = fs::read(&path)?;
        change(&mut bytes)?;
        fs::write(&path, bytes)?;
        let error = voxalike::import(&path, &store).expect_err(reason);
        assert!(error.to_string().contains(reason), "{error:#}");
        assert_eq!((stored(&store, "media")?, stored(&store, "recordings")?), (0, 0), "{reason}");
        Ok(())
    };
    let same = |_: &mut Vec<u8>| Ok(());
    refused(&[("002.ini", b"caption=x\ndub_timestamps=[]\n")], &same, "Missing pack start time")?;
    refused(&[("a/001.wav", b"one"), ("b/001.wav", b"two")], &same, "Duplicate pack media")?;
    refused(&[("001.wav", b"")], &same, "Invalid pack media")?;
    // The unpacked size a pack declares counts before any of it is read.
    refused(&[], &|bytes| {
        let at = central_record(bytes, PACK_VIDEO.0)?;
        bytes[at + 24..at + 28].copy_from_slice(&((3u32 << 30) + 1).to_le_bytes());
        Ok(())
    }, "too large")?;
    Ok(())
}

// ----- Project files and folders ----------------------------------------------------------

#[test]
fn a_project_larger_than_the_drive_is_refused_before_it_is_unpacked() -> Result<()> {
    const PETABYTE: u64 = 1 << 50;
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("store"))?;
    let mut scene = Scene::new("Large".into());
    scene.media.video = Some("media/video.mp4".into());
    let manifest = serde_json::json!({
        "format": "dubline-project", "formatVersion": 15, "project": scene,
        "assets": [{ "path": "media/video.mp4", "size": PETABYTE, "sha256": "0".repeat(64) }],
    });
    let path = dir.path().join("large.dubline");
    zip(&path, &[("project.json", &serde_json::to_vec(&manifest)?), ("media/video.mp4", b"start of the video")])?;
    // The directory declares the same size: 64-bit sizes live in an extra field.
    let mut bytes = fs::read(&path)?;
    let at = central_record(&bytes, "media/video.mp4")?;
    assert_eq!(bytes[at + 30..at + 32], [0, 0], "The record has no extra field yet");
    bytes[at + 24..at + 28].copy_from_slice(&u32::MAX.to_le_bytes());
    bytes[at + 30..at + 32].copy_from_slice(&12u16.to_le_bytes());
    let extra = [&1u16.to_le_bytes()[..], &8u16.to_le_bytes(), &PETABYTE.to_le_bytes()].concat();
    let end = at + 46 + "media/video.mp4".len();
    bytes.splice(end..end, extra);
    let footer = bytes.len() - 22;
    let size = u32::from_le_bytes(bytes[footer + 12..footer + 16].try_into()?) + 12;
    bytes[footer + 12..footer + 16].copy_from_slice(&size.to_le_bytes());
    fs::write(&path, bytes)?;
    let error = archive::open(&path, &store).expect_err("No drive holds a petabyte");
    assert_eq!(stored(&store, "media")?, 0);
    assert!(error.downcast_ref::<NoSpace>().is_some(), "{error:#}");
    Ok(())
}

#[cfg(windows)]
#[test]
fn a_deep_project_folder_that_is_accepted_can_be_used() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut root = dir.path().to_path_buf();
    while root.as_os_str().len() < 225 {
        root.push("a".repeat((228 - root.as_os_str().len()).clamp(1, 50)));
    }
    // A folder the storage setting refuses needs no more.
    if workspace::check_writable(&root).is_err() {
        return Ok(());
    }
    let store = Store::new(root)?;
    let clip = dir.path().join("clip.mp4");
    fs::write(&clip, b"video")?;
    let asset = store.add(&clip, false).context("Adding a video")?;
    assert_eq!(fs::read(store.path(&asset)?)?, b"video");
    Library::open(&store)?.save(&Uuid::new_v4().to_string(), &Scene::new("Deep".into()), &[]).context("Saving a scene")?;
    Ok(())
}

#[cfg(windows)]
#[test]
fn project_folders_of_every_depth_that_are_accepted_can_be_used() -> Result<()> {
    let mut unusable = Vec::new();
    for length in [205, 228, 236, 240, 246, 255, 280] {
        let dir = tempfile::tempdir()?;
        let mut root = dir.path().to_path_buf();
        while root.as_os_str().len() + 2 <= length {
            root.push("a".repeat((length - root.as_os_str().len() - 1).min(50)));
        }
        if workspace::check_writable(&root).is_err() {
            continue;
        }
        let clip = dir.path().join("clip.mp4");
        fs::write(&clip, b"video")?;
        let store = Store::new(root.clone())?;
        let media = store.add(&clip, false).map(|_| ());
        let scene = Library::open(&store)?.save(&Uuid::new_v4().to_string(), &Scene::new("Deep".into()), &[]);
        if media.is_err() || scene.is_err() {
            unusable.push((root.as_os_str().len(), media.err().map(|e| format!("{e:#}")), scene.err().map(|e| format!("{e:#}"))));
        }
    }
    assert!(unusable.is_empty(), "accepted, but nothing can be saved: {unusable:#?}");
    Ok(())
}

#[cfg(windows)]
#[test]
fn a_very_deep_project_folder_takes_a_move_and_plays_its_video() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut parent = dir.path().to_path_buf();
    while parent.as_os_str().len() < 280 {
        parent.push("a".repeat(50));
    }
    let source = Store::new(dir.path().join("source"))?;
    let clip = dir.path().join("clip.mp4");
    let sound = vec![[0.5; 2]; 48_000];
    crate::media::write_test_clip(&clip, 160, 90, 24, 24, &[&sound])?;
    let video = source.add(&clip, false)?;
    let root = workspace::copy_workspace(&source, &parent, &|_, _| Ok(()))?;
    // A take that arrived during the copy, and a scene that is saved over an earlier one.
    let late = source.add(&clip, false)?;
    assert_eq!(workspace::finish_move(source.root(), &root), Vec::<PathBuf>::new());
    let store = Store::new(root)?;
    assert!(store.path(&late)?.is_file() && !source.path(&late)?.exists());
    let library = Library::open(&store)?;
    let id = Uuid::new_v4().to_string();
    for title in ["First", "Second"] {
        library.save(&id, &Scene::new(title.into()), &[])?;
    }
    assert_eq!(library.read(&id)?.scene.title, "Second");
    let video = store.path(&video)?;
    crate::media::check(&video)?;
    assert_eq!(crate::media::open_video(&video, false)?.frame(0.5, None)?.width, 160);
    assert!(crate::media::decode_audio(&video, |_| Ok(()))? > 40_000);
    Ok(())
}

#[cfg(windows)]
#[test]
fn a_scene_file_in_use_does_not_hide_the_other_scenes() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let library = Library::open(&store)?;
    let (free, held) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    library.save(&free, &Scene::new("Free".into()), &[])?;
    library.save(&held, &Scene::new("Held".into()), &[])?;
    let file = fs::OpenOptions::new().read(true).share_mode(0).open(store.root().join("scenes").join(format!("{held}.json")))?;
    let listed = library.list();
    drop(file);
    assert_eq!(library.list()?.len(), 2, "Both are back once the file is free");
    assert!(listed?.iter().any(|entry| entry.id == free));
    Ok(())
}

#[cfg(windows)]
#[test]
fn free_space_is_measured_where_a_new_folder_will_be() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let missing = dir.path().join("Not yet").join("made").join("Dubline");
    let error = workspace::ensure_space(&missing, u64::MAX).expect_err("No drive holds this");
    let space = error.downcast_ref::<NoSpace>().context("the reason")?;
    assert!(space.free > 0 && space.needed == u64::MAX, "{space:?}");
    assert!(!missing.exists(), "Measuring makes no folder");
    assert!(workspace::free_space(dir.path()).is_some());
    // A drive that cannot be asked does not stop the work.
    let unknown = Path::new(r"1:\Projects");
    assert_eq!(workspace::free_space(unknown), None);
    workspace::ensure_space(unknown, u64::MAX)?;
    Ok(())
}

#[cfg(windows)]
#[test]
fn projects_get_a_folder_of_their_own_inside_the_chosen_one() {
    for (chosen, folder) in [
        (r"D:\", r"D:\Dubline"),
        (r"D:\Films", r"D:\Films\Dubline"),
        (r"\\nas\share", r"\\nas\share\Dubline"),
        // The folder itself, also with a trailing separator, is not nested once more.
        (r"D:\Dubline", r"D:\Dubline"),
        (r"D:\Films\Dubline\", r"D:\Films\Dubline"),
        (r"D:\Dubline\Films", r"D:\Dubline\Films\Dubline"),
        (r"D:\Dubline 2", r"D:\Dubline 2\Dubline"),
    ] {
        assert_eq!(workspace::destination_for(Path::new(chosen)), PathBuf::from(folder), "{chosen}");
    }
}

// ----- Crash log --------------------------------------------------------------------------

#[test]
fn a_panic_in_a_background_thread_is_logged_once_and_announced_at_the_next_start() -> Result<()> {
    // The hook belongs to the whole process, so another process installs it.
    const CHILD: &str = "DUBLINE_TEST_PANIC_HOOK";
    if let Some(data) = std::env::var_os(CHILD) {
        recovery::install_panic_hook(Path::new(&data));
        // Installing it again does not log everything twice.
        recovery::install_panic_hook(Path::new(&data));
        let worker = std::thread::Builder::new().name("mixer".into()).spawn(|| panic!("no more {}", "room"))?;
        assert!(worker.join().is_err());
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let mut child = std::process::Command::new(std::env::current_exe()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window of its own.
        child.creation_flags(0x0800_0000);
    }
    let status = child
        .args(["--exact", "tests::storage::a_panic_in_a_background_thread_is_logged_once_and_announced_at_the_next_start"])
        .env(CHILD, dir.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    assert!(status.success(), "The process outlives a worker");
    let log = fs::read_to_string(dir.path().join(recovery::CRASH_LOG))?;
    assert_eq!(log.matches("no more room").count(), 1, "{log}");
    let header = log.lines().next().context("header")?;
    assert!(header.contains("thread mixer") && header.contains(env!("CARGO_PKG_VERSION")), "{header}");
    assert!(log.contains("storage.rs:"), "Where it happened: {log}");
    assert_eq!(recovery::take_crash_notice(dir.path()), Some(dir.path().join(recovery::CRASH_LOG)));
    assert_eq!(recovery::take_crash_notice(dir.path()), None);
    Ok(())
}
