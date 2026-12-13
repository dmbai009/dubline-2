//! Scenes from video files (`import.js`): the codec check, the compatible
//! working copy, separate audio tracks and embedded subtitles, plus the
//! window that points to the Microsoft Store when a decoder is missing.
use super::*;
use crate::media::{AudioStream, Unsupported, codecs};

/// Videos above this size are imported with a working copy (`import.js`).
pub(super) const WORKING_COPY_ABOVE: u64 = 300 * 1024 * 1024;

/// Which embedded Matroska subtitle track to import.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Embedded {
    /// The track marked default, or the first.
    #[default]
    Default,
    Track(u64),
    None,
}

/// What the import form adds to a video.
#[derive(Default)]
pub(super) struct VideoImport {
    pub title: Option<String>,
    /// Lines of a separate subtitle file; they replace embedded ones.
    pub lines: Option<Vec<Line>>,
    pub embedded: Embedded,
    pub original: Option<PathBuf>,
    pub backing: Option<PathBuf>,
    /// Dub or Free: a Free scene keeps the video's subtitles as captions to read along.
    pub kind: crate::model::SceneKind,
}

/// Builds a scene from a video. Codecs are checked before anything is
/// copied; an audio track that cannot be decoded is left out and reported
/// through `notice`.
pub(super) fn import_video(
    store: &Store,
    path: &Path,
    form: VideoImport,
    acceleration: media::Acceleration,
    progress: &dyn Fn(f32) -> Result<()>,
    notice: &dyn Fn(Unsupported),
) -> Result<Scene> {
    let report = media::check(path)?;
    let info = report.info;
    for problem in report.audio.iter().filter_map(|(_, problem)| problem.as_ref()) {
        notice(problem.clone());
    }
    let playable: Vec<AudioStream> = report.playable_audio().cloned().collect();
    let title = form.title.filter(|title| !title.trim().is_empty()).map_or_else(
        || path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
        |title| title.trim().to_owned(),
    );
    let mut scene = Scene::with_kind(title, form.kind);
    let lines = match form.lines {
        Some(lines) => lines,
        None if archive::is_matroska(path) => {
            // An MKV may carry its subtitles (`error.noEmbeddedSubtitles`).
            let embedded = match form.embedded {
                Embedded::Default => crate::mkv::embedded_subtitles(path).unwrap_or(None),
                Embedded::Track(number) => crate::mkv::track_subtitles(path, Some(number))?,
                Embedded::None => None,
            };
            match embedded {
                Some((text, format)) => subtitles::parse(&text, format)?,
                None => Vec::new(),
            }
        }
        None => Vec::new(),
    };
    for (index, mut line) in lines.into_iter().enumerate() {
        ensure!(line.end <= info.duration + 0.25, "A subtitle extends past the scene video");
        line.id = index as u64 + 1;
        if !scene.roles.contains(&line.character) {
            scene.roles.push(line.character.clone());
        }
        scene.lines.push(line);
    }
    if scene.roles.is_empty() {
        scene.roles.push("Character".into());
    }
    // Large videos and codecs other PCs may lack get a compatible working
    // copy; exports keep the original.
    let size = fs::metadata(path)?.len();
    let working = size > WORKING_COPY_ABOVE || report.needs_working_copy() || !archive::shared_as_is(path);
    for (dir, needed) in import_space(store.root(), size, working) {
        crate::workspace::ensure_space(&dir, needed)?;
    }
    if working {
        let audio = playable.first().map(AudioStream::pick);
        scene.media.video = Some(working_video(store, path, info, audio, acceleration, progress)?);
        scene.media.original_video = Some(store.add(path, false)?);
        scene.media.original_video_name =
            path.file_name().map(|name| name.to_string_lossy().chars().take(200).collect());
    } else {
        scene.media.video = Some(store.add(path, false)?);
    }
    scene.media.video_has_audio = Some(!playable.is_empty());
    // A video plays its first track itself; others become separate tracks.
    let separate = playable.len() > 1 || (!working && playable.first().is_some_and(|stream| stream.index != 0));
    if separate {
        scene.media.audio_tracks = extract_audio_tracks(store, path, &playable, notice)?;
        if scene.media.audio_tracks.is_empty() {
            scene.media.video_has_audio = Some(false);
        }
    }
    scene.media.original = form.original.as_deref().map(|path| store.add(path, false)).transpose()?;
    scene.media.backing = form.backing.as_deref().map(|path| store.add(path, false)).transpose()?;
    scene.validate()?;
    Ok(scene)
}

/// Separates the audio streams of a multilingual video into project tracks
/// (`media.extractAudioTracks`). A track that fails is skipped and reported.
fn extract_audio_tracks(
    store: &Store,
    video: &Path,
    streams: &[AudioStream],
    notice: &dyn Fn(Unsupported),
) -> Result<Vec<model::AudioTrack>> {
    let dir = tempfile::tempdir()?;
    let mut tracks = Vec::new();
    for stream in streams {
        let out = dir.path().join(format!("track_{}.m4a", stream.index));
        if let Err(error) = media::extract_audio_stream(video, stream, &out) {
            let mut problem = Unsupported::find(&error).cloned().unwrap_or_else(|| Unsupported {
                track: codecs::Track::Audio,
                codec: codecs::audio_tag(&stream.codec),
                reason: codecs::Reason::Refused,
                detail: String::new(),
            });
            if problem.codec.tag == "audio" {
                problem.codec = codecs::audio_tag(&stream.codec);
            }
            notice(problem);
            continue;
        }
        tracks.push(model::AudioTrack {
            index: tracks.len(),
            asset: store.add(&out, false)?,
            label: stream.label.clone(),
            language: stream.language.clone(),
            codec: stream.codec.clone(),
        });
    }
    Ok(tracks)
}

/// Where importing a video of `size` bytes writes and how much: the project storage
/// keeps the video (and its working copy), which is first encoded in the temporary folder.
pub(crate) fn import_space(storage: &Path, size: u64, working: bool) -> Vec<(std::path::PathBuf, u64)> {
    // The encoder may overshoot the budget once before its second attempt.
    let copy = WORKING_COPY_ABOVE + WORKING_COPY_ABOVE / 2;
    let mut needs = vec![(storage.to_path_buf(), size + if working { copy } else { 0 })];
    if working {
        needs.push((std::env::temp_dir(), copy));
    }
    needs
}

/// A 720p H.264/AAC working copy within the 300 MB video budget
/// (`video-proxy.createVideoProxy`), with `audio` as its sound.
fn working_video(
    store: &Store,
    path: &Path,
    info: media::VideoInfo,
    audio: Option<media::Pick>,
    acceleration: media::Acceleration,
    progress: &dyn Fn(f32) -> Result<()>,
) -> Result<String> {
    ensure!(info.duration > 0.0 && info.duration <= 86_400.0, "Cannot determine video duration");
    let budget = WORKING_COPY_ABOVE as f64;
    let bitrate = ((budget * 0.78 * 8.0 / info.duration) - 96_000.0).clamp(64_000.0, 1_200_000.0) as u32;
    let factor = (1280.0 / f64::from(info.width)).min(720.0 / f64::from(info.height)).min(1.0);
    let width = ((f64::from(info.width) * factor) as u32).max(2) & !1;
    let height = ((f64::from(info.height) * factor) as u32).max(2) & !1;
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("dub_video.mp4");
    let mut mixer = match audio {
        Some(track) => Mixer::reference_track(path, track, 0.0)?,
        None => Mixer::prepare(&Scene::new(String::new()), store, None, None)?,
    };
    let mut options = media::VideoOptions {
        from: 0.0,
        to: info.duration,
        width,
        height,
        fps: (info.fps.round() as u32).clamp(1, 60),
        bitrate,
        acceleration,
        copy_video: false,
    };
    for attempt in 0..2 {
        media::export(&out, path, &mut mixer, options, |value| progress(value))?;
        if fs::metadata(&out)?.len() <= WORKING_COPY_ABOVE {
            break;
        }
        ensure!(attempt == 0, "The working copy exceeds the video limit");
        options.bitrate = (f64::from(bitrate) * 0.65) as u32;
    }
    let copy = media::probe(&out)?;
    ensure!((copy.duration - info.duration).abs() <= 0.25, "Working copy and original have different timing");
    store.add(&out, false)
}

impl Studio {
    /// Shows why a codec cannot be decoded and links its Store packages.
    pub(super) fn codec_help(&mut self, ctx: &Context) {
        if self.codec_problems.is_empty() {
            return;
        }
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let mut open = true;
        let mut close = false;
        egui::Window::new(lang.tr("codec.title"))
            .id(egui::Id::unique("codec-help"))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(440.0)
            .show(ctx, |ui| {
                ui.set_max_width(440.0);
                for problem in &self.codec_problems {
                    let key = match (problem.track, problem.reason) {
                        (codecs::Track::Video, codecs::Reason::NoDecoder) => "codec.video.noDecoder",
                        (codecs::Track::Video, codecs::Reason::Refused) => "codec.video.refused",
                        (codecs::Track::Audio, codecs::Reason::NoDecoder) => "codec.audio.noDecoder",
                        (codecs::Track::Audio, codecs::Reason::Refused) => "codec.audio.refused",
                    };
                    let codec = [problem.detail.as_str(), &problem.codec.name].join(" ");
                    let text = lang.tf(key, &[("codec", &codec.trim())]);
                    ui.add(egui::Label::new(RichText::new(text).color(palette.text)).wrap());
                    if !problem.codec.extensions.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            for extension in problem.codec.extensions {
                                if ui
                                    .add(widgets::CssButton::new(widgets::Kind::Outline, lang.tf("codec.store", &[("name", &extension.name)])))
                                    .clicked()
                                {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(extension.store_url()));
                                }
                            }
                        });
                    }
                    ui.add_space(8.0);
                }
                let store = self.codec_problems.iter().any(|problem| !problem.codec.extensions.is_empty());
                let hint = lang.tr(if store { "codec.hint" } else { "codec.hintNone" });
                ui.add(egui::Label::new(RichText::new(hint).size(11.0).color(palette.secondary)).wrap());
                ui.add_space(4.0);
                if ui.add(widgets::CssButton::new(widgets::Kind::Accent, lang.tr("close"))).clicked() {
                    close = true;
                }
            });
        if !open || close {
            self.codec_problems.clear();
        }
    }

    /// Remembers a codec problem found in `error` for [`Studio::codec_help`].
    pub(super) fn note_codec_problem(&mut self, error: &anyhow::Error) {
        if let Some(problem) = Unsupported::find(error)
            && !self.codec_problems.contains(problem)
        {
            self.codec_problems.push(problem.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(index: usize, codec: &str) -> AudioStream {
        AudioStream { stream: index as u32 + 1, id: index as u32 + 2, index, language: String::new(), label: String::new(), codec: codec.into(), channels: 2 }
    }

    #[test]
    fn skips_an_audio_track_that_fails() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let video = dir.path().join("speech.wav");
        let mut writer = hound::WavWriter::create(&video, hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int })?;
        for i in 0..4_800 {
            writer.write_sample(((i as f32 * 0.03).sin() * 8_000.0) as i16)?;
        }
        writer.finalize()?;
        let notes = std::cell::RefCell::new(Vec::new());
        // The second track does not exist, as if its decoder failed.
        let streams = [stream(0, "pcm"), stream(5, "dts")];
        let tracks = extract_audio_tracks(&store, &video, &streams, &|problem| notes.borrow_mut().push(problem))?;
        assert_eq!(tracks.len(), 1);
        assert_eq!((tracks[0].index, tracks[0].codec.as_str()), (0, "pcm"));
        assert!(store.path(&tracks[0].asset)?.is_file());
        let notes = notes.into_inner();
        assert_eq!(notes.len(), 1);
        assert_eq!((notes[0].codec.tag.as_str(), notes[0].track), ("dts", codecs::Track::Audio));
        Ok(())
    }

    #[test]
    fn reports_which_imports_need_a_working_copy() {
        let report = |portable, codecs: &[&str]| media::Report {
            info: media::VideoInfo::default(),
            video: codecs::video(0),
            portable,
            audio: codecs.iter().enumerate().map(|(index, codec)| (stream(index, codec), None)).collect(),
        };
        assert!(!report(true, &["aac", "mp3", "opus"]).needs_working_copy());
        assert!(!report(true, &[]).needs_working_copy());
        assert!(report(false, &["aac"]).needs_working_copy());
        assert!(report(true, &["aac", "ac3"]).needs_working_copy());
    }

    #[cfg(windows)]
    fn tone(level: f32) -> Vec<audio::Stereo> {
        (0..48_000).map(|i| [(i as f32 * 0.06).sin() * level; 2]).collect()
    }

    #[cfg(windows)]
    #[test]
    fn imports_portable_videos_as_they_are_and_separates_their_languages() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let notes = std::cell::RefCell::new(Vec::new());
        let import = |path: &Path, form: VideoImport| {
            import_video(&store, path, form, media::Acceleration::Off, &|_| Ok(()), &|problem| notes.borrow_mut().push(problem))
        };
        let clip = dir.path().join("Episode 1.mp4");
        media::write_test_clip(&clip, 160, 90, 24, 24, &[&tone(0.2), &tone(0.6)])?;
        let scene = import(&clip, VideoImport::default())?;
        assert_eq!((scene.title.as_str(), scene.roles.as_slice(), scene.lines.len()), ("Episode 1", &["Character".to_owned()][..], 0));
        // A small H.264/AAC video is shared unchanged, with no working copy.
        assert!(scene.media.original_video.is_none());
        assert_eq!(fs::read(store.path(scene.media.video.as_deref().unwrap())?)?, fs::read(&clip)?);
        assert_eq!(scene.media.video_has_audio, Some(true));
        let tracks: Vec<(usize, &str)> = scene.media.audio_tracks.iter().map(|track| (track.index, track.codec.as_str())).collect();
        assert_eq!(tracks, [(0, "aac"), (1, "aac")]);
        assert!(notes.borrow().is_empty());
        // A single-track video plays its sound itself; a silent one says so.
        let single = dir.path().join("one track.mp4");
        media::write_test_clip(&single, 160, 90, 24, 24, &[&tone(0.2)])?;
        let scene = import(&single, VideoImport::default())?;
        assert_eq!((scene.media.video_has_audio, scene.media.audio_tracks.len()), (Some(true), 0));
        let silent = dir.path().join("silent.mp4");
        media::write_test_clip(&silent, 160, 90, 24, 24, &[])?;
        let scene = import(&silent, VideoImport { title: Some("  Quiet  ".into()), ..VideoImport::default() })?;
        assert_eq!((scene.title.as_str(), scene.media.video_has_audio), ("Quiet", Some(false)));
        // Subtitles become numbered lines with their roles.
        let line = |character: &str, start: f64, end: f64| Line { character: character.into(), caption: "Hi".into(), start, end, ..Line::default() };
        let form = VideoImport { lines: Some(vec![line("Hero", 0.1, 0.5), line("Villain", 0.4, 0.9), line("Hero", 0.6, 1.1)]), ..VideoImport::default() };
        let scene = import(&silent, form)?;
        assert_eq!(scene.lines.iter().map(|line| line.id).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(scene.roles, ["Hero", "Villain"]);
        // A subtitle past the end of the video is refused before anything is stored.
        let stored = fs::read_dir(store.root().join("media"))?.count();
        let form = VideoImport { lines: Some(vec![line("Hero", 0.5, 3.0)]), ..VideoImport::default() };
        assert!(import(&silent, form).is_err());
        assert_eq!(fs::read_dir(store.root().join("media"))?.count(), stored);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn videos_windows_cannot_play_import_with_a_working_copy_from_the_app_decoders() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media");
        for (name, sound) in [("hevc_main10_cra.mkv", true), ("av1_10.mp4", false), ("h264_high422.mkv", false), ("mpeg4.avi", false)] {
            let notes = std::cell::RefCell::new(Vec::new());
            let scene = import_video(&store, &corpus.join(name), VideoImport::default(), media::Acceleration::Off, &|_| Ok(()), &|problem| notes.borrow_mut().push(problem))?;
            assert!(notes.borrow().is_empty(), "{name}: {:?}", notes.borrow());
            // The original is kept for exports; the room shares an H.264 working copy.
            assert!(scene.media.original_video.is_some(), "{name}");
            let copy = store.path(scene.media.video.as_deref().unwrap())?;
            let report = media::check(&copy)?;
            assert!(report.portable && report.video.tag == "h264", "{name}");
            assert_eq!((report.info.width, report.info.height), (320, 180), "{name}");
            assert!((report.info.duration - 2.0).abs() < 0.1, "{name}: {}", report.info.duration);
            assert_eq!(scene.media.video_has_audio, Some(sound), "{name}");
            // The copy shows the frame the original shows (testsrc2's counter: frame 30 at 1.25 s).
            let mut original = media::open_video(&corpus.join(name), false)?;
            let mut working = media::open_video(&copy, false)?;
            let (a, b) = (original.frame(1.25, Some((64, 36)))?, working.frame(1.25, Some((64, 36)))?);
            let difference = a.rgba.iter().zip(b.rgba.iter()).map(|(x, y)| f64::from(x.abs_diff(*y))).sum::<f64>() / a.rgba.len() as f64;
            assert!(difference < 12.0, "{name}: the working copy differs by {difference}");
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn working_copies_fit_720p_and_keep_the_timing_and_sound() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let clip = dir.path().join("wide.mp4");
        media::write_test_clip(&clip, 1600, 900, 12, 12, &[&tone(0.4)])?;
        let info = media::probe(&clip)?;
        for audio in [Some(media::Pick::First), None] {
            let reports = std::cell::RefCell::new(Vec::new());
            let asset = working_video(&store, &clip, info, audio, media::Acceleration::Off, &|value| {
                reports.borrow_mut().push(value);
                Ok(())
            })?;
            let copy = store.path(&asset)?;
            let probed = media::probe(&copy)?;
            assert_eq!((probed.width, probed.height), (1280, 720));
            assert!((probed.duration - info.duration).abs() < 0.06, "{} vs {}", probed.duration, info.duration);
            assert_eq!(reports.borrow().last(), Some(&1.0));
            let mut peak = 0.0f32;
            media::decode_audio(&copy, |[left, _]| {
                peak = peak.max(left.abs());
                Ok(())
            })?;
            assert_eq!(peak > 0.3, audio.is_some(), "Peak {peak}");
        }
        // A cancelled working copy stores nothing.
        let stored = fs::read_dir(store.root().join("media"))?.count();
        let cancelled = working_video(&store, &clip, info, Some(media::Pick::First), media::Acceleration::Off, &|value| {
            ensure!(value < 0.3, "Import canceled");
            Ok(())
        });
        assert!(cancelled.is_err());
        assert_eq!(fs::read_dir(store.root().join("media"))?.count(), stored);
        Ok(())
    }
}
