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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    Video,
    Saving,
    Audio,
}

/// Builds a scene from a video. Codecs are checked before anything is
/// copied; an audio track that cannot be decoded is left out and reported
/// through `notice`.
pub(super) fn import_video(
    store: &Store,
    path: &Path,
    form: VideoImport,
    acceleration: media::Acceleration,
    progress: &dyn Fn(Stage, f32) -> Result<()>,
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
    let separate = playable.len() > 1 || (!working && playable.first().is_some_and(|stream| stream.index != 0));
    // Reserve part of the import bar for extracting sound and saving assets.
    let video_end = if !working { 0.0 } else if separate { 0.70 } else { 0.96 };
    if working {
        let audio = playable.first().map(AudioStream::pick);
        // Portable H.264 that Windows reads only as a stream (camcorder `.m2ts`) is copied too.
        let portable = report.portable || media::mux::inspect(path).is_ok_and(|stream| stream.portable && stream.holds(media::mux::Format::Mp4));
        let high = std::cell::Cell::new(0.0_f32);
        scene.media.video = Some(working_video(store, path, info, &report.video.tag, portable, audio, acceleration, &|p| {
            // A second encoding pass may be needed to meet the size limit.
            high.set(high.get().max(p.clamp(0.0, 1.0)));
            progress(Stage::Video, video_end * high.get())
        })?);
        progress(Stage::Saving, video_end)?;
        scene.media.original_video = Some(store.add(path, false)?);
        scene.media.original_video_name =
            path.file_name().map(|name| name.to_string_lossy().chars().take(200).collect());
    } else {
        progress(Stage::Saving, video_end)?;
        scene.media.video = Some(store.add(path, false)?);
    }
    scene.media.video_has_audio = Some(!playable.is_empty());
    // A video plays its first track itself; others become separate tracks.
    if separate {
        let start = video_end + 0.02;
        scene.media.audio_tracks = extract_audio_tracks(store, path, &playable, info.duration, &|p| {
            progress(Stage::Audio, start + (0.98 - start) * p)
        }, notice)?;
        if scene.media.audio_tracks.is_empty() {
            scene.media.video_has_audio = Some(false);
        }
    }
    progress(Stage::Saving, 0.99)?;
    scene.media.original = form.original.as_deref().map(|path| store.add(path, false)).transpose()?;
    scene.media.backing = form.backing.as_deref().map(|path| store.add(path, false)).transpose()?;
    scene.validate()?;
    progress(Stage::Saving, 1.0)?;
    Ok(scene)
}

/// Separates the audio streams of a multilingual video into project tracks
/// (`media.extractAudioTracks`). A track that fails is skipped and reported.
fn extract_audio_tracks(
    store: &Store,
    video: &Path,
    streams: &[AudioStream],
    duration: f64,
    progress: &dyn Fn(f32) -> Result<()>,
    notice: &dyn Fn(Unsupported),
) -> Result<Vec<model::AudioTrack>> {
    let dir = tempfile::tempdir()?;
    let mut tracks = Vec::new();
    progress(0.0)?;
    // Bound concurrent decoders. Collect results in source order even if a
    // later track finishes first. Dropping the receiver cancels all workers.
    let mut results = Vec::new();
    for batch in streams.chunks(3) {
        let done = results.len();
        let batch_results = std::thread::scope(|scope| -> Result<Vec<_>> {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut jobs = Vec::new();
            for (i, stream) in batch.iter().enumerate() {
                let tx = tx.clone();
                let out = dir.path().join(format!("track_{}.m4a", done + i));
                jobs.push(scope.spawn(move || {
                    let result = media::extract_audio_stream_progress(video, stream, &out, &|seconds| {
                        tx.send((i, (seconds / duration.max(0.1)).min(0.99)))?;
                        Ok(())
                    });
                    let _ = tx.send((i, 1.0));
                    (out, result)
                }));
            }
            drop(tx);
            let mut fractions = vec![0.0; batch.len()];
            for (i, fraction) in rx {
                fractions[i] = fraction;
                progress(((done as f64 + fractions.iter().sum::<f64>()) / streams.len() as f64) as f32)?;
            }
            jobs.into_iter().map(|job| job.join().map_err(|_| anyhow::anyhow!("Audio worker failed"))).collect()
        })?;
        results.extend(batch_results);
    }
    for (stream, (out, result)) in streams.iter().zip(results) {
        if let Err(error) = result {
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

/// How a working copy is made (`video-proxy.createVideoProxy`), by the rules for every video:
/// one that would be shared as it is but for its codec or container keeps its size and about
/// its bitrate (the picture is copied when it is portable H.264 already); one above the video
/// budget is compressed to 720p within it, as any large video is.
fn proxy_options(info: media::VideoInfo, size: u64, codec: &str, portable: bool) -> media::VideoOptions {
    let budget = (WORKING_COPY_ABOVE as f64 * 0.78 * 8.0 / info.duration.max(0.1)) - 96_000.0;
    let compress = size > WORKING_COPY_ABOVE;
    let (fit_width, fit_height) = if compress { (1280.0, 720.0) } else { (3840.0, 2160.0) };
    let factor = (fit_width / f64::from(info.width)).min(fit_height / f64::from(info.height)).min(1.0);
    let width = ((f64::from(info.width) * factor) as u32).max(2) & !1;
    let height = ((f64::from(info.height) * factor) as u32).max(2) & !1;
    let bitrate = if compress {
        budget.clamp(64_000.0, 1_200_000.0)
    } else {
        // H.264 needs more bits than the newer codecs for the same picture.
        let efficiency = match codec {
            "hevc" | "vp9" => 1.6,
            "av1" => 2.0,
            "h264" | "vp8" | "mpeg4" => 1.2,
            _ => 1.0,
        };
        let source = size as f64 * 8.0 / info.duration.max(0.1);
        let ceiling = f64::from(width * height * 3).clamp(1_000_000.0, 24_000_000.0).min(budget.max(300_000.0));
        (source * efficiency).clamp(300_000.0, ceiling)
    };
    media::VideoOptions {
        from: 0.0,
        to: info.duration,
        width,
        height,
        fps: (info.fps.round() as u32).clamp(1, 60),
        bitrate: bitrate as u32,
        acceleration: media::Acceleration::Off,
        copy_video: portable && !compress,
    }
}

/// An H.264/AAC working copy (`video-proxy.createVideoProxy`) made by [`proxy_options`], with
/// `audio` as its sound.
#[allow(clippy::too_many_arguments)]
fn working_video(
    store: &Store,
    path: &Path,
    info: media::VideoInfo,
    codec: &str,
    portable: bool,
    audio: Option<media::Pick>,
    acceleration: media::Acceleration,
    progress: &dyn Fn(f32) -> Result<()>,
) -> Result<String> {
    ensure!(info.duration > 0.0 && info.duration <= 86_400.0, "Cannot determine video duration");
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("dub_video.mp4");
    let mut mixer = match audio {
        Some(track) => Mixer::reference_track(path, track, 0.0)?,
        None => Mixer::prepare(&Scene::new(String::new()), store, None, None)?,
    };
    let mut options = media::VideoOptions { acceleration, ..proxy_options(info, fs::metadata(path)?.len(), codec, portable) };
    for attempt in 0..2 {
        media::export(&out, path, &mut mixer, options, |value| progress(value))?;
        if fs::metadata(&out)?.len() <= WORKING_COPY_ABOVE {
            break;
        }
        ensure!(attempt == 0, "The working copy exceeds the video limit");
        options.copy_video = false;
        options.bitrate = (f64::from(options.bitrate) * 0.65) as u32;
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

    #[cfg(windows)]
    #[test]
    fn multitrack_import_progress_and_cancellation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("episode.mp4");
        media::write_test_clip(&path, 160, 90, 24, 24, &[&tone(0.2), &tone(0.5), &tone(0.6)])?;
        let store = Store::new(dir.path().join("workspace"))?;
        let reports = std::cell::RefCell::new(Vec::new());
        let form = VideoImport { kind: model::SceneKind::Free, ..Default::default() };
        let scene = import_video(&store, &path, form, media::Acceleration::Off, &|stage, p| {
            reports.borrow_mut().push((stage, p));
            Ok(())
        }, &|p| panic!("{p:?}"))?;
        let reports = reports.into_inner();
        assert!(reports.windows(2).all(|pair| pair[0].1 <= pair[1].1 && pair[0].1 < 1.0));
        assert!(reports.iter().any(|&(stage, p)| stage == Stage::Audio && p > 0.1 && p < 0.98));
        assert_eq!(reports.last(), Some(&(Stage::Saving, 1.0)));
        assert_eq!(scene.media.audio_tracks.len(), 3);
        let report = media::check(&path)?;
        let streams: Vec<_> = report.playable_audio().cloned().collect();
        let cancelled = extract_audio_tracks(&store, &path, &streams, report.info.duration, &|p| {
            ensure!(p == 0.0, "Import canceled");
            Ok(())
        }, &|p| panic!("{p:?}"));
        assert_eq!(cancelled.unwrap_err().to_string(), "Import canceled");
        Ok(())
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
        let tracks = extract_audio_tracks(&store, &video, &streams, 0.1, &|_| Ok(()), &|problem| notes.borrow_mut().push(problem))?;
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
            import_video(&store, path, form, media::Acceleration::Off, &|_, _| Ok(()), &|problem| notes.borrow_mut().push(problem))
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
    fn every_format_the_app_decodes_imports_with_a_portable_working_copy() -> Result<()> {
        use crate::media::demux::{self, TrackKind};
        use crate::media::video::{Matrix, Primaries, Transfer, nal};
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media");
        let clips = [
            ("h264_high10.mkv", false),
            ("h264_high422.mkv", false),
            ("h264_ts.ts", false),
            ("hevc_main.mp4", false),
            ("hevc_main10_cra.mkv", true),
            ("hevc_pq.mkv", false),
            ("av1_8.webm", false),
            ("av1_10.mp4", false),
            ("vp9_8.webm", false),
            ("vp9_10.mkv", false),
            ("vp8.webm", false),
            ("mpeg2.mkv", false),
            ("mpeg2_ts.ts", false),
            ("mpeg4.avi", false),
            ("mjpeg.avi", false),
        ];
        for (name, sound) in clips {
            let source = corpus.join(name);
            let notes = std::cell::RefCell::new(Vec::new());
            let reports = std::cell::RefCell::new(Vec::new());
            let progress = |_: Stage, value: f32| {
                reports.borrow_mut().push(value);
                Ok(())
            };
            let scene = import_video(&store, &source, VideoImport::default(), media::Acceleration::Off, &progress, &|problem| notes.borrow_mut().push(problem)).with_context(|| name)?;
            assert!(notes.borrow().is_empty(), "{name}: {:?}", notes.borrow());
            assert_eq!(reports.borrow().last(), Some(&1.0), "{name}");
            // The original is kept for exports; the host and the room use an H.264 working copy.
            assert!(scene.media.original_video.is_some(), "{name}");
            let copy = store.path(scene.media.video.as_deref().unwrap())?;
            let report = media::check(&copy)?;
            assert!(report.portable && report.video.tag == "h264", "{name}");
            // 8-bit 4:2:0 of a profile every decoder plays, at the size and timing of the source.
            let mut demuxer = demux::open(&copy)?;
            let track = demuxer.tracks().iter().find(|track| track.kind == TrackKind::Video).unwrap().clone();
            let sps = nal::avcc(&track.private).and_then(|config| config.parameter_sets.iter().find_map(|unit| nal::h264_sps(unit))).unwrap();
            assert!(matches!(sps.profile, 66 | 77 | 100) && sps.chroma_format == 1 && sps.bit_depth == 8, "{name}: {sps:?}");
            assert_eq!((report.info.width, report.info.height), (320, 180), "{name}");
            let info = media::check(&source)?.info;
            assert!((report.info.duration - info.duration).abs() < 0.1, "{name}: {} vs {}", report.info.duration, info.duration);
            demuxer.select(&[track.index]);
            let mut pictures = 0;
            let mut first = None;
            while let Some(packet) = demuxer.read()? {
                first.get_or_insert(packet);
                pictures += 1;
            }
            // A camcorder stream of portable H.264 keeps its picture.
            if name == "h264_ts.ts" {
                let mut original = demux::open(&source)?;
                let packet = original.read()?.unwrap();
                assert_eq!(nal::annex_b(&packet.data), nal::units(&first.unwrap().data, 4), "{name}");
            }
            let expected = (info.duration * 24.0).round() as i64;
            assert!((pictures - expected).abs() <= 1, "{name}: {pictures} pictures for {expected}");
            assert_eq!(scene.media.video_has_audio, Some(sound), "{name}");
            // HDR is tone-mapped and said to be BT.709.
            if name == "hevc_pq.mkv" {
                let color = track.color.unwrap_or_default();
                assert_eq!((color.primaries, color.transfer, color.matrix, color.full_range), (Primaries::Bt709, Transfer::Sdr, Matrix::Bt709, Some(false)), "{name}");
            }
            // The copy shows the frame the original shows (testsrc2's counter: frame 30 at 1.25 s),
            // in the same colours; HDR within what tone mapping and encoding change.
            let time = 1.25f64.min(info.duration - 0.1);
            let difference = |a: &media::Frame, b: &media::Frame| a.rgba.iter().zip(b.rgba.iter()).map(|(x, y)| f64::from(x.abs_diff(*y))).sum::<f64>() / a.rgba.len() as f64;
            let original = crate::media::video::Player::open(&source)?.rgba_at(time, Some((64, 36)))?;
            let working = crate::media::video::Player::open(&copy)?.rgba_at(time, Some((64, 36)))?;
            let limit = if name == "hevc_pq.mkv" { 8.0 } else { 3.0 };
            assert!(difference(&original, &working) < limit, "{name}: the working copy differs by {}", difference(&original, &working));
            // Windows plays it at the same time. It takes an SD picture for BT.601, which the
            // `colr` box does not change for it, so its colours are a little off.
            let windows = media::open_video(&copy, false).and_then(|mut video| video.frame(time, Some((64, 36)))).with_context(|| format!("{name}: Windows"))?;
            assert!(difference(&original, &windows) < 14.0, "{name}: Windows shows {}", difference(&original, &windows));
        }
        Ok(())
    }

    #[test]
    fn working_copies_follow_the_rules_for_every_video() {
        let hd = media::VideoInfo { duration: 600.0, width: 1920, height: 1080, fps: 23.976, has_audio: true };
        const MB: u64 = 1024 * 1024;
        // Within the video budget the copy keeps the size, with more bits than an HEVC source.
        let small = proxy_options(hd, 100 * MB, "hevc", false);
        assert_eq!((small.width, small.height, small.fps, small.copy_video), (1920, 1080, 24, false));
        let source = 100.0 * MB as f64 * 8.0 / 600.0;
        assert!((f64::from(small.bitrate) - source * 1.6).abs() < 1_000.0, "{}", small.bitrate);
        // Portable H.264 is copied; a copy of anything stays within the budget.
        assert!(proxy_options(hd, 100 * MB, "h264", true).copy_video);
        let budget = proxy_options(hd, 290 * MB, "mjpeg", false);
        assert!(f64::from(budget.bitrate) * 600.0 / 8.0 < 0.8 * WORKING_COPY_ABOVE as f64, "{}", budget.bitrate);
        // Above the budget it is compressed to 720p, as any large video is.
        for portable in [true, false] {
            let large = proxy_options(hd, 2_000 * MB, "h264", portable);
            assert_eq!((large.width, large.height, large.copy_video), (1280, 720, false));
            assert!(large.bitrate <= 1_200_000);
        }
        // Pictures larger than the encoder takes fit 4K.
        let huge = proxy_options(media::VideoInfo { width: 7680, height: 4320, ..hd }, 200 * MB, "hevc", false);
        assert_eq!((huge.width, huge.height), (3840, 2160));
    }

    #[cfg(windows)]
    #[test]
    fn working_copies_keep_the_size_timing_and_sound() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let clip = dir.path().join("wide.mp4");
        media::write_test_clip(&clip, 1600, 900, 12, 12, &[&tone(0.4)])?;
        let info = media::probe(&clip)?;
        let packets = media::video_packets(&clip)?;
        // Portable H.264 keeps its picture; anything else is encoded at its size.
        for (portable, audio) in [(true, Some(media::Pick::First)), (true, None), (false, Some(media::Pick::First))] {
            let reports = std::cell::RefCell::new(Vec::new());
            let asset = working_video(&store, &clip, info, "h264", portable, audio, media::Acceleration::Off, &|value| {
                reports.borrow_mut().push(value);
                Ok(())
            })?;
            let copy = store.path(&asset)?;
            let probed = media::probe(&copy)?;
            assert_eq!((probed.width, probed.height), (1600, 900));
            assert_eq!(media::video_packets(&copy)? == packets, portable);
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
        for portable in [true, false] {
            let cancelled = working_video(&store, &clip, info, "h264", portable, Some(media::Pick::First), media::Acceleration::Off, &|value| {
                ensure!(value < 0.3, "Import canceled");
                Ok(())
            });
            assert!(cancelled.is_err());
        }
        assert_eq!(fs::read_dir(store.root().join("media"))?.count(), stored);
        Ok(())
    }
}
