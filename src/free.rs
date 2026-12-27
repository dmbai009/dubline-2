//! Free Mode: recording anywhere on a timeline of tracks instead of into subtitle lines.
//!
//! A Free scene ([`SceneKind::Free`]) holds [`FreeTrack`]s and [`Clip`]s. Every change is a
//! [`FreeOp`] sent as [`crate::room::Edit::Free`] through the room's rule engine
//! ([`crate::room::State::edit`]), alone and in rooms alike, so that permissions, validation
//! and undo are the same everywhere. This module holds the rules; the room adds who is
//! online, edit leases and recording marks.
//!
//! Rules, in short:
//! - A participant holds a track by claiming it; one participant holds a track at a time.
//!   Recording on a free track claims it.
//! - A participant records on at most one track at a time, and only on a track they hold.
//! - Clips on one track never overlap; clips on different tracks may.
//! - A clip belongs to whoever recorded it. Participants edit only their own clips on
//!   tracks they hold; the host and moderators edit everything.
//! - Clips are never destroyed by editing: splits, trims and copies only choose which part
//!   of a recording plays where. A new recording over the recorder's own clips cuts them
//!   back (punch-in); over anyone else's it is refused and kept for placing by hand.
use crate::model::{Chain, Clip, FreeTrack, Scene, SceneKind, nickname, text_len, timestamp_ms};
use crate::room::Error;
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// The shortest clip, in seconds.
pub const MIN_CLIP: f64 = 0.02;
/// Tracks of a scene, trashed ones included.
pub const MAX_TRACKS: usize = 64;
pub const MAX_CLIPS: usize = 5_000;
/// The longest Free recording, in seconds.
pub const MAX_RECORDING: f64 = 600.0;
/// The largest uploaded Free recording: [`MAX_RECORDING`] of 16-bit mono at 192 kHz.
pub const MAX_RECORDING_BYTES: u64 = 240 * 1024 * 1024;
/// Free timeline past the last clip, so that there is room to record after it.
pub const HEADROOM: f64 = 10.0;
/// The largest clip gain (about +12 dB).
pub const MAX_GAIN: f32 = 4.0;
/// The largest track volume (about +6 dB).
pub const MAX_TRACK_VOLUME: f32 = 2.0;
/// Times closer than this are the same (well below one sample).
pub const EPSILON: f64 = 1e-6;
/// Clip edges without a fade of their own fade over this long, so that a cut in the middle
/// of a sound does not click. Edges where the recording simply continues in the next clip
/// (a split left alone) play through without it.
pub const EDGE_FADE: f64 = 0.002;

/// A change to a Free scene. All of them are undoable steps of their author except
/// [`FreeOp::Recording`]; each applies whole or not at all.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FreeOp {
    /// Adds a track at the end of the timeline. An empty or taken `id` gets a new one; pass
    /// an id of your own (see [`new_id`]) to find the track afterwards. With `claim` the
    /// author holds it at once.
    AddTrack { id: String, name: String, claim: bool },
    RenameTrack { track: String, name: String },
    /// Moves a track to `index` among all tracks.
    MoveTrack { track: String, index: usize },
    /// Moves a track and its clips to the trash, releasing its claim.
    DeleteTrack { track: String },
    RestoreTrack { track: String },
    /// Removes a trashed track and its clips for good (host and moderators).
    PurgeTrack { track: String },
    /// Takes (or with `release`, gives up) a track. Nobody takes a track someone else holds:
    /// the holder, the host or a moderator releases it first.
    ClaimTrack { track: String, release: bool },
    /// The track's voice chain, like a role's ([`crate::voice::Voice::of_role`]).
    TrackVoice { track: String, voice: Chain },
    TrackMix { track: String, volume: f32, pan: f32, muted: bool, solo: bool },
    /// Places a finished recording made by the author. A retried install with the same
    /// `upload_id` changes nothing. Guests send recordings as uploads instead
    /// ([`crate::room::Guest::upload_clip`]).
    InstallClip(Box<Clip>),
    /// Splits a clip at timeline second `at`; the right part gets `id` (empty: a new one).
    SplitClip { clip: String, at: f64, id: String },
    /// Several `SplitClip` at once, each a clip and the id of its right part. Hosts up to
    /// 2.0.0-dev.14 do not know it, so guests send single splits.
    SplitClips { clips: Vec<(String, String)>, at: f64 },
    /// Moves a clip's edges to timeline seconds `start` and `end`; what plays slides with
    /// them (dragging an edge). Fades shrink to fit.
    TrimClip { clip: String, start: f64, end: f64 },
    /// Moves clips, also to other tracks, as one step: overlaps are checked once all moved.
    MoveClips(Vec<ClipMove>),
    /// Places copies of clips (copy and paste, duplicate). Each copy shares its source's
    /// recording; ids that are empty or taken are replaced.
    PasteClips(Vec<Clip>),
    DeleteClips(Vec<String>),
    /// Deletes clips and pulls the later clips of each track left by the deleted lengths.
    RippleDelete(Vec<String>),
    ClipGain { clips: Vec<String>, gain: f32 },
    ClipFades { clip: String, fade_in: f64, fade_out: f64 },
    /// Tells the room where the author is recording (`None` when stopped). Starting on a
    /// free track claims it; recording on a second track at once is refused.
    Recording(Option<FreeRecording>),
}

/// Where a participant records now.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FreeRecording {
    pub track: String,
    /// Timeline second the recording started at.
    pub start: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipMove {
    pub clip: String,
    pub track: String,
    pub start: f64,
}

impl FreeOp {
    /// Whether the change becomes an undo step of its author.
    pub fn undoable(&self) -> bool {
        !matches!(self, FreeOp::Recording(_))
    }

    /// Clips whose edit lease another participant may hold, so that two people never
    /// change the same clip at once ([`crate::room::Presence::clips`]).
    pub fn clips(&self) -> Vec<&str> {
        match self {
            FreeOp::SplitClip { clip, .. } | FreeOp::TrimClip { clip, .. } | FreeOp::ClipFades { clip, .. } => vec![clip.as_str()],
            FreeOp::SplitClips { clips, .. } => clips.iter().map(|(clip, _)| clip.as_str()).collect(),
            FreeOp::MoveClips(moves) => moves.iter().map(|item| item.clip.as_str()).collect(),
            FreeOp::DeleteClips(clips) | FreeOp::RippleDelete(clips) | FreeOp::ClipGain { clips, .. } => {
                clips.iter().map(String::as_str).collect()
            }
            _ => Vec::new(),
        }
    }
}

/// A new identifier for a track or clip.
pub fn new_id() -> String {
    Uuid::new_v4().simple().to_string()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && text_len(name) <= 40 && !name.chars().any(char::is_control)
}

/// The track `id`, on the timeline or in the trash.
pub fn track<'a>(scene: &'a Scene, id: &str) -> Option<&'a FreeTrack> {
    scene.tracks.iter().find(|track| track.id == id)
}

/// Clips on the timeline: those of a deleted track are kept, but neither seen nor heard.
pub fn live_clips(scene: &Scene) -> impl Iterator<Item = &Clip> {
    let live: BTreeSet<&str> = live_tracks(scene).map(|track| track.id.as_str()).collect();
    scene.clips.iter().filter(move |clip| live.contains(clip.track.as_str()))
}

/// Tracks on the timeline, in order.
pub fn live_tracks(scene: &Scene) -> impl Iterator<Item = &FreeTrack> {
    scene.tracks.iter().filter(|track| track.deleted.is_none())
}

/// Tracks in the trash, in order.
pub fn trashed_tracks(scene: &Scene) -> impl Iterator<Item = &FreeTrack> {
    scene.tracks.iter().filter(|track| track.deleted.is_some())
}

pub fn clip<'a>(scene: &'a Scene, id: &str) -> Option<&'a Clip> {
    scene.clips.iter().find(|clip| clip.id == id)
}

/// The clips of a track, by start time.
pub fn clips_on<'a>(scene: &'a Scene, track: &'a str) -> impl Iterator<Item = &'a Clip> {
    scene.clips.iter().filter(move |clip| clip.track == track)
}

/// The track a participant holds, if any (the first on the timeline when several).
pub fn held_track<'a>(scene: &'a Scene, author: &str) -> Option<&'a FreeTrack> {
    live_tracks(scene).find(|track| track.claimed_by.as_deref() == Some(author))
}

/// Where the last sound ends: the end of the last clip on the timeline plus the tail its
/// track's effects add. Export ends here (or at the end of the video).
pub fn content_end(scene: &Scene) -> f64 {
    let tails: BTreeMap<&str, f64> = live_tracks(scene)
        .map(|track| {
            let (_, effects) = track_voice(scene, track);
            (track.id.as_str(), f64::from(effects.iter().map(crate::voice::tail).sum::<f32>()))
        })
        .collect();
    scene
        .clips
        .iter()
        .filter_map(|clip| tails.get(clip.track.as_str()).map(|tail| clip.end() + tail))
        .fold(0.0, f64::max)
}

/// How long the Free timeline is: the video (if any) or the last sound, whichever ends
/// later, plus [`HEADROOM`]; while recording it reaches past `recording_at` as well, so
/// that the timeline grows as the recording does.
pub fn timeline_length(scene: &Scene, video: Option<f64>, recording_at: Option<f64>) -> f64 {
    timeline_length_for_end(content_end(scene), video, recording_at)
}

/// The studio can reuse the content end while the playhead and recording advance.
pub(crate) fn timeline_length_for_end(content_end: f64, video: Option<f64>, recording_at: Option<f64>) -> f64 {
    let end = content_end.max(recording_at.unwrap_or(0.0));
    video.unwrap_or(0.0).max(end + HEADROOM)
}

/// What a mix or stem export of a Free scene covers: the video, or the last sound.
pub fn export_length(scene: &Scene, video: Option<f64>) -> f64 {
    video.unwrap_or(0.0).max(content_end(scene))
}

/// A track's voice: its pitch and effects as a role's would resolve.
pub fn track_voice(scene: &Scene, track: &FreeTrack) -> (f32, Vec<crate::model::Effect>) {
    let voice = crate::voice::Voice::of_role(&track.voice);
    (crate::voice::own_pitch(scene, &voice), crate::voice::own_effects(scene, &voice))
}

/// Whether `viewer` hears a clip (`canHearLine` for clips): Blind Mode and the
/// recorder's hide-my-takes preference hide other people's clips until a reveal. A scene
/// without a room (`local`) hides nothing.
pub fn can_hear(scene: &Scene, clip: &Clip, viewer: &str, local: bool) -> bool {
    local
        || clip.recorded_by == viewer
        || clip.revealed
        || (!scene.blind_mode && !scene.blind_players.iter().any(|player| *player == clip.recorded_by))
}

/// Whether a new recording on `track` may start at `at`: the track is on the timeline,
/// nobody else holds it, and `at` is not inside someone else's clip.
pub fn can_record_at(scene: &Scene, track: &str, at: f64, author: &str) -> Result<()> {
    ensure!(scene.free(), "This scene records into lines");
    let row = self::track(scene, track).filter(|track| track.deleted.is_none()).ok_or(Error::TrackUnavailable)?;
    if let Some(owner) = row.claimed_by.as_deref().filter(|owner| *owner != author) {
        bail!(Error::TrackClaimed { by: owner.to_owned() });
    }
    ensure!(at.is_finite() && (0.0..crate::model::MAX_DURATION).contains(&at), "Invalid recording position");
    ensure!(
        !clips_on(scene, track).any(|clip| clip.recorded_by != author && clip.start - EPSILON <= at && at < clip.end() - EPSILON),
        Error::Overlap
    );
    Ok(())
}

/// Where a recording started at `start` on `track` must stop: at the next clip of
/// someone else, or after [`MAX_RECORDING`]. The author's own clips do not stop it: the new
/// recording cuts them back when it is placed (punch-in).
pub fn recording_limit(scene: &Scene, track: &str, start: f64, author: &str) -> f64 {
    clips_on(scene, track)
        .filter(|clip| clip.recorded_by != author && clip.start >= start - EPSILON)
        .map(|clip| clip.start)
        .fold((start + MAX_RECORDING).min(crate::model::MAX_DURATION), f64::min)
}

/// Whether the recording simply continues from `left` into `right`: the same recording
/// on the same track, back to back in time and in the recording.
pub fn continues(left: &Clip, right: &Clip) -> bool {
    left.track == right.track
        && left.asset == right.asset
        && (left.end() - right.start).abs() <= EPSILON
        && (left.source_out - right.source_in).abs() <= EPSILON
}

/// The fades a clip plays with: its own, or [`EDGE_FADE`] at an edge that cuts into a
/// sound, unless the recording continues in the neighbouring clip.
pub fn edge_fades(scene: &Scene, clip: &Clip) -> (f64, f64) {
    let joined_before = clips_on(scene, &clip.track).any(|other| other.id != clip.id && continues(other, clip));
    let joined_after = clips_on(scene, &clip.track).any(|other| other.id != clip.id && continues(clip, other));
    fades(clip, joined_before, joined_after)
}

/// A validated track has no overlapping clips. Only adjacent clips can continue a
/// recording. Find these neighbours once per mix, keeping the original mix order.
pub(crate) fn mix_fades(scene: &Scene) -> Vec<(f64, f64)> {
    let clips = &scene.clips;
    let mut order: Vec<_> = (0..clips.len()).collect();
    order.sort_unstable_by(|&a, &b| {
        clips[a].track.cmp(&clips[b].track).then_with(|| clips[a].start.total_cmp(&clips[b].start))
    });
    let mut result = vec![(0.0, 0.0); clips.len()];
    let mut before = false;
    for (i, &index) in order.iter().enumerate() {
        let after = order.get(i + 1).is_some_and(|&next| continues(&clips[index], &clips[next]));
        result[index] = fades(&clips[index], before, after);
        before = after;
    }
    result
}

fn fades(clip: &Clip, joined_before: bool, joined_after: bool) -> (f64, f64) {
    let edge = EDGE_FADE.min(clip.length() / 2.0);
    let fade_in = if clip.fade_in > 0.0 || joined_before || clip.source_in <= EPSILON { clip.fade_in } else { edge };
    let fade_out = if clip.fade_out > 0.0 || joined_after || clip.source_out >= clip.duration - EPSILON { clip.fade_out } else { edge };
    (fade_in, fade_out)
}

/// The gain of a fade at `position` (0 at its silent end, 1 at full level): a smooth
/// S-curve that starts and ends without a corner.
pub fn fade_curve(position: f64) -> f64 {
    let x = position.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// The clip envelope (fades only; the clip gain applies with the mix) at `time` seconds
/// from the clip start, for a clip `length` long.
pub fn envelope(time: f64, length: f64, fade_in: f64, fade_out: f64) -> f64 {
    let mut gain = 1.0;
    if fade_in > 0.0 && time < fade_in {
        gain *= fade_curve(time / fade_in);
    }
    if fade_out > 0.0 && time > length - fade_out {
        gain *= fade_curve((length - time) / fade_out);
    }
    gain
}

/// The checks of a scene's Free data, part of [`Scene::validate`].
pub(crate) fn validate(scene: &Scene) -> Result<()> {
    if scene.scene_kind == SceneKind::Dub {
        ensure!(scene.tracks.is_empty() && scene.clips.is_empty(), "Only Free scenes have tracks and clips");
        return Ok(());
    }
    ensure!(scene.tracks.len() <= MAX_TRACKS && scene.clips.len() <= MAX_CLIPS, "Too many tracks or clips");
    let mut tracks = BTreeMap::new();
    for track in &scene.tracks {
        ensure!(
            valid_id(&track.id)
                && tracks.insert(track.id.as_str(), track).is_none()
                && valid_name(&track.name)
                && track.claimed_by.as_deref().is_none_or(nickname)
                && (track.deleted.is_none() || track.claimed_by.is_none())
                && (0.0..=MAX_TRACK_VOLUME).contains(&track.volume)
                && (-1.0..=1.0).contains(&track.pan),
            "Invalid track"
        );
        let chain = &track.voice;
        ensure!(
            (-12.0..=12.0).contains(&chain.pitch) && scene.valid_preset_ref(chain.voice_preset_id.as_deref(), None),
            "Invalid track voice"
        );
        crate::model::validate_effects(&chain.effects)?;
        let (pitch, effects) = track_voice(scene, track);
        ensure!(crate::voice::safe(pitch, &effects), "Track {} exceeds the effect limits", track.name);
    }
    let mut ids = BTreeSet::new();
    let mut uploads = BTreeSet::new();
    let mut spans: BTreeMap<&str, Vec<(f64, f64)>> = BTreeMap::new();
    for clip in &scene.clips {
        let length = clip.length();
        ensure!(
            valid_id(&clip.id)
                && ids.insert(clip.id.as_str())
                && tracks.contains_key(clip.track.as_str())
                && crate::archive::safe_asset(&clip.asset)
                && clip.asset.starts_with("recordings/")
                && nickname(&clip.recorded_by)
                && clip.quality.as_ref().is_none_or(crate::model::Quality::finite)
                && clip.upload_id.as_deref().is_none_or(|id| valid_id(id) && uploads.insert(id)),
            "Invalid clip"
        );
        let finite = [clip.duration, clip.source_in, clip.source_out, clip.start, clip.fade_in, clip.fade_out].iter().all(|value| value.is_finite());
        ensure!(
            finite
                && clip.duration > 0.0
                && clip.duration <= crate::model::MAX_DURATION
                && clip.source_in >= 0.0
                && clip.source_out <= clip.duration + EPSILON
                && length >= MIN_CLIP - EPSILON
                && clip.start >= 0.0
                && clip.end() <= crate::model::MAX_DURATION
                && clip.gain.is_finite()
                && (0.0..=MAX_GAIN).contains(&clip.gain)
                && clip.fade_in >= 0.0
                && clip.fade_out >= 0.0
                && clip.fade_in + clip.fade_out <= length + EPSILON,
            "Invalid clip {}",
            clip.id
        );
        spans.entry(clip.track.as_str()).or_default().push((clip.start, clip.end()));
    }
    for spans in spans.values_mut() {
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        ensure!(spans.windows(2).all(|pair| pair[1].0 >= pair[0].1 - EPSILON), Error::Overlap);
    }
    Ok(())
}

/// Who changes the scene, and what of the room besides the scene the rules look at.
pub(crate) struct Actor<'a> {
    pub name: &'a str,
    /// The host or a moderator.
    pub moderator: bool,
    /// Who records on which track now (participant → track).
    pub recording: &'a BTreeMap<String, String>,
    /// Recordings that copies may use besides those of the scene's clips: what undo can
    /// bring back (asked for pastes only).
    pub known: &'a dyn Fn() -> BTreeMap<&'a str, &'a Clip>,
}

impl Actor<'_> {
    /// Someone other than the actor recording on `track`.
    fn recorder(&self, track: &str) -> Option<&str> {
        self.recording.iter().find(|(name, on)| name.as_str() != self.name && on.as_str() == track).map(|(name, _)| name.as_str())
    }
}

/// Whether `actor` may change `clip`: their own clip on a track they hold, or anything for
/// the host and moderators.
pub fn can_edit_clip(scene: &Scene, clip: &Clip, actor: &str, moderator: bool) -> bool {
    moderator
        || clip.recorded_by == actor && track(scene, &clip.track).is_some_and(|track| track.deleted.is_none() && track.claimed_by.as_deref() == Some(actor))
}

/// Whether `actor` may change a track's name, voice, mix or place: its holder, the host
/// and moderators.
pub fn can_edit_track(track: &FreeTrack, actor: &str, moderator: bool) -> bool {
    moderator || track.claimed_by.as_deref() == Some(actor)
}

/// Whether `actor` may put clips on `track`: it is on the timeline and they hold it, or
/// they are the host or a moderator. (Nobody moves, pastes, lengthens or ripples clips
/// on a track someone else is recording on; the room checks that.)
pub fn can_place_on(track: &FreeTrack, actor: &str, moderator: bool) -> bool {
    track.deleted.is_none() && (moderator || track.claimed_by.as_deref() == Some(actor))
}

fn live_track<'a>(scene: &'a mut Scene, id: &str) -> Result<&'a mut FreeTrack> {
    scene.tracks.iter_mut().find(|track| track.id == id && track.deleted.is_none()).ok_or_else(|| Error::TrackUnavailable.into())
}

fn clip_index(scene: &Scene, id: &str) -> Result<usize> {
    scene.clips.iter().position(|clip| clip.id == id).ok_or_else(|| Error::ClipUnavailable.into())
}

fn editable(scene: &Scene, actor: &Actor, id: &str) -> Result<usize> {
    let index = clip_index(scene, id)?;
    ensure!(can_edit_clip(scene, &scene.clips[index], actor.name, actor.moderator), Error::NotYours);
    Ok(index)
}

/// Resolve a selection once, in request order, before changing any tracks or positions.
fn selection<'a>(scene: &Scene, actor: &Actor, mut ids: impl ExactSizeIterator<Item = &'a String>) -> Result<Vec<usize>> {
    ensure!((1..=MAX_CLIPS).contains(&ids.len()), "Invalid edit batch");
    if ids.len() == 1 {
        return Ok(vec![editable(scene, actor, ids.next().unwrap())?]);
    }
    let positions: BTreeMap<_, _> = scene.clips.iter().enumerate().map(|(i, clip)| (&clip.id, i)).collect();
    ids.map(|id| {
        let &index = positions.get(id).ok_or(Error::ClipUnavailable)?;
        ensure!(can_edit_clip(scene, &scene.clips[index], actor.name, actor.moderator), Error::NotYours);
        Ok(index)
    }).collect()
}

fn placeable(scene: &Scene, actor: &Actor, track: &str) -> Result<()> {
    let row = self::track(scene, track).filter(|track| track.deleted.is_none()).ok_or(Error::TrackUnavailable)?;
    if let Some(by) = actor.recorder(track) {
        bail!(Error::Locked { by: by.to_owned() });
    }
    if !can_place_on(row, actor.name, actor.moderator) {
        match row.claimed_by.as_deref().filter(|owner| *owner != actor.name) {
            Some(owner) => bail!(Error::TrackClaimed { by: owner.to_owned() }),
            None => bail!(Error::NotYours),
        }
    }
    Ok(())
}

fn fresh_id(scene: &Scene, wanted: &str) -> String {
    if valid_id(wanted) && !scene.clips.iter().any(|clip| clip.id == wanted) && !scene.tracks.iter().any(|track| track.id == wanted) {
        wanted.to_owned()
    } else {
        new_id()
    }
}

/// Shrinks fades that no longer fit a clip, keeping their proportion.
fn fit_fades(clip: &mut Clip) {
    let length = clip.length();
    let total = clip.fade_in + clip.fade_out;
    if total > length && total > 0.0 {
        let scale = length / total;
        clip.fade_in *= scale;
        clip.fade_out *= scale;
    }
}

/// Clips in a stable order: by start time, then id.
pub(crate) fn normalize(scene: &mut Scene) {
    scene.clips.sort_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
}

#[cfg(test)]
fn apply(scene: &mut Scene, actor: &Actor, op: FreeOp) -> Result<()> {
    *scene = edited(scene, actor, op)?;
    Ok(())
}

/// The validated candidate can be saved before it replaces the current scene.
pub(crate) fn edited(scene: &Scene, actor: &Actor, op: FreeOp) -> Result<Scene> {
    ensure!(scene.free(), "This change needs a Free scene");
    let mut staged = scene.clone();
    apply_staged(&mut staged, actor, op)?;
    normalize(&mut staged);
    staged.validate()?;
    Ok(staged)
}

fn apply_staged(scene: &mut Scene, actor: &Actor, op: FreeOp) -> Result<()> {
    let name = actor.name;
    match op {
        FreeOp::Recording(_) => bail!("Recording marks are not scene changes"),
        FreeOp::AddTrack { id, name: title, claim } => {
            ensure!(scene.tracks.len() < MAX_TRACKS, "There are too many tracks");
            ensure!(valid_name(&title), "Invalid track name");
            let id = fresh_id(scene, &id);
            let mut track = FreeTrack::new(id, title.trim().to_owned());
            if claim {
                track.claimed_by = Some(name.to_owned());
            }
            scene.tracks.push(track);
        }
        FreeOp::RenameTrack { track, name: title } => {
            ensure!(valid_name(&title), "Invalid track name");
            let row = live_track(scene, &track)?;
            ensure!(can_edit_track(row, name, actor.moderator), Error::NotYours);
            row.name = title.trim().to_owned();
        }
        FreeOp::MoveTrack { track, index } => {
            let from = scene.tracks.iter().position(|row| row.id == track).ok_or(Error::TrackUnavailable)?;
            ensure!(can_edit_track(&scene.tracks[from], name, actor.moderator), Error::NotYours);
            let row = scene.tracks.remove(from);
            scene.tracks.insert(index.min(scene.tracks.len()), row);
        }
        FreeOp::DeleteTrack { track } => {
            if let Some(by) = actor.recorder(&track) {
                bail!(Error::Locked { by: by.to_owned() });
            }
            let all_own = clips_on(scene, &track).all(|clip| clip.recorded_by == name);
            let row = live_track(scene, &track)?;
            ensure!(actor.moderator || row.claimed_by.as_deref() == Some(name) && all_own, Error::NotYours);
            row.claimed_by = None;
            row.deleted = Some(timestamp_ms());
        }
        FreeOp::RestoreTrack { track } => {
            ensure!(actor.moderator, "Only the host or a moderator can do this");
            let row = scene.tracks.iter_mut().find(|row| row.id == track && row.deleted.is_some()).ok_or(Error::TrackUnavailable)?;
            row.deleted = None;
        }
        FreeOp::PurgeTrack { track } => {
            ensure!(actor.moderator, "Only the host or a moderator can do this");
            let index = scene.tracks.iter().position(|row| row.id == track && row.deleted.is_some()).ok_or(Error::TrackUnavailable)?;
            scene.tracks.remove(index);
            scene.clips.retain(|clip| clip.track != track);
        }
        FreeOp::ClaimTrack { track, release } => {
            let recorder = actor.recorder(&track).map(str::to_owned);
            let row = live_track(scene, &track)?;
            if release {
                ensure!(row.claimed_by.as_deref() == Some(name) || actor.moderator, Error::NotYours);
                if let Some(by) = recorder {
                    bail!(Error::Locked { by });
                }
                row.claimed_by = None;
            } else {
                if let Some(owner) = row.claimed_by.as_deref().filter(|owner| *owner != name) {
                    bail!(Error::TrackClaimed { by: owner.to_owned() });
                }
                row.claimed_by = Some(name.to_owned());
            }
        }
        FreeOp::TrackVoice { track, voice } => {
            let row = live_track(scene, &track)?;
            ensure!(can_edit_track(row, name, actor.moderator), Error::NotYours);
            row.voice = voice;
        }
        FreeOp::TrackMix { track, volume, pan, muted, solo } => {
            ensure!(volume.is_finite() && pan.is_finite(), "Invalid track mix");
            let row = live_track(scene, &track)?;
            ensure!(can_edit_track(row, name, actor.moderator), Error::NotYours);
            (row.volume, row.pan, row.muted, row.solo) = (volume, pan, muted, solo);
        }
        FreeOp::InstallClip(clip) => install(scene, actor, *clip)?,
        FreeOp::SplitClip { clip, at, id } => {
            let index = editable(scene, actor, &clip)?;
            let left = &scene.clips[index];
            ensure!(
                at.is_finite() && at >= left.start + MIN_CLIP - EPSILON && at <= left.end() - MIN_CLIP + EPSILON,
                "Split inside the clip, away from its edges"
            );
            let mut right = left.clone();
            right.id = fresh_id(scene, &id);
            right.upload_id = None;
            let cut = left.source_in + (at - left.start);
            right.start = at;
            right.source_in = cut;
            right.fade_in = 0.0;
            fit_fades(&mut right);
            let left = &mut scene.clips[index];
            left.source_out = cut;
            left.fade_out = 0.0;
            fit_fades(left);
            scene.clips.push(right);
        }
        FreeOp::SplitClips { clips, at } => {
            for (clip, id) in clips {
                apply_staged(scene, actor, FreeOp::SplitClip { clip, at, id })?;
            }
        }
        FreeOp::TrimClip { clip, start, end } => {
            let index = editable(scene, actor, &clip)?;
            // A longer clip could reach into a recording under way.
            if let Some(by) = actor.recorder(&scene.clips[index].track) {
                bail!(Error::Locked { by: by.to_owned() });
            }
            ensure!(start.is_finite() && end.is_finite() && start >= 0.0, "Invalid clip edges");
            let row = &mut scene.clips[index];
            let source_in = row.source_in + (start - row.start);
            let source_out = source_in + (end - start);
            ensure!(source_in >= -EPSILON && source_out <= row.duration + EPSILON, "The recording ends there");
            ensure!(end - start >= MIN_CLIP - EPSILON, "A clip must be at least {MIN_CLIP} seconds long");
            row.start = start;
            row.source_in = source_in.max(0.0);
            row.source_out = source_out.min(row.duration);
            fit_fades(row);
        }
        FreeOp::MoveClips(moves) => {
            let indices = selection(scene, actor, moves.iter().map(|item| &item.clip))?;
            let mut seen = BTreeSet::new();
            for item in &moves {
                ensure!(seen.insert(item.clip.as_str()), "A clip can appear only once in the edit");
                ensure!(item.start.is_finite() && item.start >= 0.0, "Invalid clip position");
                placeable(scene, actor, &item.track)?;
            }
            for (item, index) in moves.into_iter().zip(indices) {
                let row = &mut scene.clips[index];
                row.track = item.track;
                row.start = item.start;
            }
        }
        FreeOp::PasteClips(mut clips) => {
            ensure!(!clips.is_empty() && clips.len() <= MAX_CLIPS, "Invalid edit batch");
            ensure!(scene.clips.len() + clips.len() <= MAX_CLIPS, "Too many tracks or clips");
            let mut sources = BTreeMap::new();
            let mut ids: BTreeSet<_> = scene.tracks.iter().map(|track| track.id.as_str()).collect();
            for clip in &scene.clips {
                sources.entry(clip.asset.as_str()).or_insert(clip);
                ids.insert(clip.id.as_str());
            }
            let mut known = None;
            for copy in &mut clips {
                placeable(scene, actor, &copy.track)?;
                // A clipboard may predate a rename or deletion. Ownership and
                // length come from the recording in the room or its history.
                let source = sources.get(copy.asset.as_str())
                    .or_else(|| known.get_or_insert_with(actor.known).get(copy.asset.as_str()))
                    .ok_or(Error::ClipUnavailable)?;
                ensure!(actor.moderator || source.recorded_by == name, Error::NotYours);
                copy.recorded_by.clone_from(&source.recorded_by);
                copy.duration = source.duration;
                copy.created = source.created;
                copy.quality.clone_from(&source.quality);
                if !valid_id(&copy.id) || ids.contains(copy.id.as_str()) {
                    copy.id = new_id();
                }
                ids.insert(copy.id.as_str());
                copy.upload_id = None;
                copy.revealed = false;
                ensure!(copy.start.is_finite() && copy.start >= 0.0, "Invalid clip position");
            }
            scene.clips.extend(clips);
        }
        FreeOp::DeleteClips(ids) => {
            selection(scene, actor, ids.iter())?;
            let ids: BTreeSet<_> = ids.into_iter().collect();
            scene.clips.retain(|clip| !ids.contains(&clip.id));
        }
        FreeOp::RippleDelete(ids) => {
            // Imported scenes may be out of order. Accumulate the removed length
            // per track as we go, counting each selected clip only once.
            normalize(scene);
            let removed: BTreeSet<_> = selection(scene, actor, ids.iter())?.into_iter().collect();
            let mut shifts = BTreeMap::<String, f64>::new();
            let clips = std::mem::take(&mut scene.clips);
            scene.clips.reserve(clips.len() - removed.len());
            for (index, mut clip) in clips.into_iter().enumerate() {
                if removed.contains(&index) {
                    if let Some(by) = actor.recorder(&clip.track) {
                        bail!(Error::Locked { by: by.to_owned() });
                    }
                    let length = clip.length();
                    *shifts.entry(clip.track).or_default() += length;
                } else {
                    if let Some(shift) = shifts.get(&clip.track) {
                        ensure!(can_edit_clip(scene, &clip, name, actor.moderator), Error::NotYours);
                        clip.start = (clip.start - shift).max(0.0);
                    }
                    scene.clips.push(clip);
                }
            }
        }
        FreeOp::ClipGain { clips, gain } => {
            ensure!(gain.is_finite() && (0.0..=MAX_GAIN).contains(&gain), "Invalid clip gain");
            for index in selection(scene, actor, clips.iter())? {
                scene.clips[index].gain = gain;
            }
        }
        FreeOp::ClipFades { clip, fade_in, fade_out } => {
            let index = editable(scene, actor, &clip)?;
            let row = &mut scene.clips[index];
            ensure!(
                fade_in.is_finite() && fade_out.is_finite() && fade_in >= 0.0 && fade_out >= 0.0 && fade_in + fade_out <= row.length() + EPSILON,
                "Fades must fit the clip"
            );
            (row.fade_in, row.fade_out) = (fade_in, fade_out);
        }
    }
    Ok(())
}

/// Places a recording of the actor, cutting back the actor's own clips it covers.
fn install(scene: &mut Scene, actor: &Actor, mut clip: Clip) -> Result<()> {
    // A retried upload that already arrived changes nothing.
    if clip.upload_id.as_ref().is_some_and(|id| scene.clips.iter().any(|other| other.upload_id.as_ref() == Some(id))) {
        return Ok(());
    }
    let name = actor.name;
    clip.recorded_by = name.to_owned();
    clip.revealed = false;
    ensure!(
        [clip.duration, clip.source_in, clip.source_out, clip.start].iter().all(|value| value.is_finite()) && clip.duration > 0.0,
        Error::InvalidTake
    );
    // A recording that started before the timeline (microphone delay) loses what lies before it.
    if clip.start < 0.0 {
        clip.source_in -= clip.start;
        clip.start = 0.0;
    }
    clip.source_in = clip.source_in.max(0.0);
    clip.source_out = clip.source_out.min(clip.duration);
    ensure!(clip.length() >= MIN_CLIP - EPSILON, Error::InvalidTake);
    fit_fades(&mut clip);
    let track = live_track(scene, &clip.track)?;
    match track.claimed_by.as_deref() {
        Some(owner) if owner != name => bail!(Error::TrackClaimed { by: owner.to_owned() }),
        Some(_) => {}
        None => track.claimed_by = Some(name.to_owned()),
    }
    let (from, to) = (clip.start, clip.end());
    ensure!(
        !clips_on(scene, &clip.track).any(|other| other.recorded_by != name && other.start < to - EPSILON && other.end() > from + EPSILON),
        Error::Overlap
    );
    // Punch-in: the actor's own clips give way where the new recording lies. As in a split,
    // the cut edges have no fade, so that the sound left on either side keeps its level.
    let mut kept = Vec::with_capacity(scene.clips.len() + 1);
    for other in std::mem::take(&mut scene.clips) {
        if other.track != clip.track || other.start >= to - EPSILON || other.end() <= from + EPSILON {
            kept.push(other);
            continue;
        }
        if other.start < from - MIN_CLIP + EPSILON {
            let mut left = other.clone();
            left.source_out = left.source_in + (from - left.start);
            left.fade_out = 0.0;
            fit_fades(&mut left);
            kept.push(left);
        }
        if other.end() > to + MIN_CLIP - EPSILON {
            let mut right = other.clone();
            right.id = if other.start < from - MIN_CLIP + EPSILON { new_id() } else { other.id.clone() };
            right.upload_id = if right.id == other.id { other.upload_id.clone() } else { None };
            right.source_in = other.source_in + (to - other.start);
            right.start = to;
            right.fade_in = 0.0;
            fit_fades(&mut right);
            kept.push(right);
        }
    }
    scene.clips = kept;
    clip.id = fresh_id(scene, &clip.id);
    if clip.created == 0 {
        clip.created = timestamp_ms();
    }
    scene.clips.push(clip);
    Ok(())
}

/// Checks a recording mark, claiming a free track for its author.
pub(crate) fn start_recording(scene: &mut Scene, actor: &Actor, mark: &FreeRecording) -> Result<()> {
    ensure!(scene.free(), "This scene records into lines");
    ensure!(actor.recording.get(actor.name).is_none_or(|on| *on == mark.track), Error::AlreadyRecording);
    if let Some(by) = actor.recorder(&mark.track) {
        bail!(Error::Locked { by: by.to_owned() });
    }
    can_record_at(scene, &mark.track, mark.start, actor.name)?;
    let track = live_track(scene, &mark.track)?;
    if track.claimed_by.is_none() {
        track.claimed_by = Some(actor.name.to_owned());
    }
    Ok(())
}

/// The clip a finished recording makes: `asset` recorded by `author`, `duration` seconds
/// long, placed on `track` where the recording started (`start`, timeline seconds, already
/// moved back by the microphone delay). `upload_id` identifies it for retries.
pub fn recorded_clip(track: &str, asset: String, duration: f64, start: f64, author: &str, upload_id: Option<String>, quality: Option<crate::model::Quality>) -> Clip {
    Clip {
        id: new_id(),
        track: track.to_owned(),
        asset,
        duration,
        source_in: 0.0,
        source_out: duration,
        start,
        gain: 1.0,
        fade_in: 0.0,
        fade_out: 0.0,
        recorded_by: author.to_owned(),
        upload_id,
        created: timestamp_ms(),
        quality,
        revealed: false,
    }
}

/// The track a recording goes to when none is chosen: the one the author holds, else the
/// first free one. `None`: a new track is needed ([`FreeOp::AddTrack`]).
pub fn recording_track(scene: &Scene, author: &str) -> Option<String> {
    held_track(scene, author)
        .or_else(|| live_tracks(scene).find(|track| track.claimed_by.is_none()))
        .map(|track| track.id.clone())
}

/// The name for a new track: "`prefix` N" with the first N not in use.
pub fn next_track_name(scene: &Scene, prefix: &str) -> String {
    let taken: BTreeSet<&str> = scene.tracks.iter().map(|track| track.name.as_str()).collect();
    (1..).map(|n| format!("{prefix} {n}")).find(|name| !taken.contains(name.as_str())).unwrap_or_else(|| prefix.to_owned())
}

/// The Free recordings a scene refers to, with the clips that use them.
pub fn recordings(scene: &Scene) -> BTreeMap<&str, Vec<&Clip>> {
    let mut found: BTreeMap<&str, Vec<&Clip>> = BTreeMap::new();
    for clip in &scene.clips {
        found.entry(clip.asset.as_str()).or_default().push(clip);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str, holder: Option<&str>) -> FreeTrack {
        let mut track = FreeTrack::new(id.into(), id.to_uppercase());
        track.claimed_by = holder.map(str::to_owned);
        track
    }

    /// A clip of `by` on `track` from `start`, `length` seconds of a ten-second recording.
    fn clip(id: &str, track: &str, by: &str, start: f64, length: f64) -> Clip {
        Clip {
            id: id.into(),
            source_in: 1.0,
            source_out: 1.0 + length,
            ..recorded_clip(track, format!("recordings/{id}.wav"), 10.0, start, by, None, None)
        }
    }

    /// Tracks A (Ann's), B (Bob's) and C (free); Ann's clips 1 and 2 on A, Bob's 3 on B.
    fn scene() -> Scene {
        let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
        scene.tracks = vec![track("a", Some("Ann")), track("b", Some("Bob")), track("c", None)];
        scene.clips = vec![clip("one", "a", "Ann", 0.0, 2.0), clip("two", "a", "Ann", 5.0, 2.0), clip("three", "b", "Bob", 1.0, 3.0)];
        normalize(&mut scene);
        scene.validate().expect("a valid scene");
        scene
    }

    fn run_with(scene: &mut Scene, name: &str, moderator: bool, recording: &BTreeMap<String, String>, op: FreeOp) -> Result<()> {
        let undone = clip("undone", "a", "Bob", 0.0, 3.0);
        let known = || BTreeMap::from([(undone.asset.as_str(), &undone)]);
        apply(scene, &Actor { name, moderator, recording, known: &known }, op)
    }

    fn run(scene: &mut Scene, name: &str, op: FreeOp) -> Result<()> {
        run_with(scene, name, name == "Host", &BTreeMap::new(), op)
    }

    #[test]
    fn a_full_free_timeline_fades_only_the_outer_edges_of_each_recording() -> Result<()> {
        let mut scene = scene();
        // Fifty hundred-piece recordings, stored in a different order from playback.
        scene.clips = (0..MAX_CLIPS).rev().map(|i| {
            let mut cut = clip(&format!("part{i}"), "a", "Ann", i as f64, 1.0);
            cut.asset = format!("recordings/take{}.wav", i / 100);
            cut.source_in = 1.0 + (i % 100) as f64;
            cut.source_out = cut.source_in + 1.0;
            cut.duration = 102.0;
            cut
        }).collect();
        scene.validate()?;
        let fades = mix_fades(&scene);
        assert_eq!(fades.len(), MAX_CLIPS);
        for (i, pair) in fades.into_iter().rev().enumerate() {
            let left = if i % 100 == 0 { EDGE_FADE } else { 0.0 };
            let right = if i % 100 == 99 || i + 1 == MAX_CLIPS { EDGE_FADE } else { 0.0 };
            assert_eq!(pair, (left, right), "piece {i}");
        }
        Ok(())
    }

    #[test]
    fn mix_fades_match_audition_even_with_interleaved_tracks_and_split_clips() -> Result<()> {
        let mut scene = scene();
        run(&mut scene, "Ann", FreeOp::SplitClip { clip: "one".into(), at: 1.0, id: "tail".into() })?;
        scene.clips.reverse();
        for index in 0..scene.clips.len() {
            scene.clips.rotate_left(1);
            scene.clips[index].fade_in = 0.01;
            let expected: Vec<_> = scene.clips.iter().map(|clip| edge_fades(&scene, clip)).collect();
            assert_eq!(mix_fades(&scene), expected);
        }
        Ok(())
    }

    fn reason(result: Result<()>) -> Option<Error> {
        Error::find(&result.expect_err("refused")).cloned()
    }

    fn get<'a>(scene: &'a Scene, id: &str) -> &'a Clip {
        super::clip(scene, id).expect("clip")
    }

    #[test]
    fn splits_trims_and_fades_keep_every_sound_where_it_was() -> Result<()> {
        let mut scene = scene();
        run(&mut scene, "Ann", FreeOp::ClipFades { clip: "two".into(), fade_in: 0.5, fade_out: 0.25 })?;
        // Splits stay MIN_CLIP away from the edges.
        for at in [5.0, 5.0 + MIN_CLIP / 2.0, 7.0 - MIN_CLIP / 2.0, 7.0, 8.0, f64::NAN] {
            assert!(run(&mut scene, "Ann", FreeOp::SplitClip { clip: "two".into(), at, id: String::new() }).is_err(), "{at}");
        }
        run(&mut scene, "Ann", FreeOp::SplitClip { clip: "two".into(), at: 5.0 + MIN_CLIP, id: "edge".into() })?;
        run(&mut scene, "Ann", FreeOp::SplitClip { clip: "edge".into(), at: 6.25, id: "tail".into() })?;
        let (left, middle, right) = (get(&scene, "two").clone(), get(&scene, "edge").clone(), get(&scene, "tail").clone());
        // The pieces follow each other in time and in the recording.
        assert!(continues(&left, &middle) && continues(&middle, &right));
        assert!((left.length() - MIN_CLIP).abs() < 1e-9 && (right.end() - 7.0).abs() < 1e-9 && (right.source_out - 3.0).abs() < 1e-9);
        // Fades stay at the outer edges, shrunk to fit the short first piece.
        assert_eq!((left.fade_out, middle.fade_in, middle.fade_out, right.fade_in, right.fade_out), (0.0, 0.0, 0.0, 0.0, 0.25));
        assert!((left.fade_in - MIN_CLIP).abs() < 1e-9);
        // Joined edges play through; cut edges get a short fade so that they do not click.
        assert_eq!(edge_fades(&scene, &middle), (0.0, 0.0));
        let (_, out) = edge_fades(&scene, &get(&scene, "three").clone());
        assert_eq!(out, EDGE_FADE);
        // Trimming slides what plays with the edge, within the recording.
        run(&mut scene, "Ann", FreeOp::TrimClip { clip: "tail".into(), start: 6.5, end: 7.0 })?;
        assert!(run(&mut scene, "Ann", FreeOp::TrimClip { clip: "tail".into(), start: 6.5, end: 6.5 + MIN_CLIP / 2.0 }).is_err());
        assert_eq!(reason(run(&mut scene, "Ann", FreeOp::TrimClip { clip: "tail".into(), start: 6.0, end: 7.0 })), Some(Error::Overlap));
        let tail = get(&scene, "tail");
        assert!((tail.source_in - 2.5).abs() < 1e-9 && (tail.source_out - 3.0).abs() < 1e-9 && tail.fade_out == 0.25);
        // The recording starts at 0 and ends at 10 seconds: no edge goes past them.
        assert!(run(&mut scene, "Ann", FreeOp::TrimClip { clip: "one".into(), start: 0.0, end: 9.5 }).is_err());
        run(&mut scene, "Ann", FreeOp::TrimClip { clip: "one".into(), start: 0.0, end: 4.0 })?;
        assert!(run(&mut scene, "Ann", FreeOp::TrimClip { clip: "one".into(), start: 0.0, end: 9.0 }).is_err(), "Overlaps the next clip");
        // On track C from 6 s, clip "one" plays its recording from 1 s: the recording starts at 5 s.
        let mut slid = scene.clone();
        run(&mut slid, "Host", FreeOp::MoveClips(vec![ClipMove { clip: "one".into(), track: "c".into(), start: 6.0 }]))?;
        assert!(run(&mut slid, "Host", FreeOp::TrimClip { clip: "one".into(), start: -0.5, end: 7.0 }).is_err(), "Before the timeline");
        assert!(run(&mut slid, "Host", FreeOp::TrimClip { clip: "one".into(), start: 4.0, end: 7.0 }).is_err(), "Before the recording");
        run(&mut slid, "Host", FreeOp::TrimClip { clip: "one".into(), start: 5.0, end: 7.0 })?;
        assert_eq!(get(&slid, "one").source_in, 0.0);
        // Fades must fit, and gains stay in range.
        assert!(run(&mut scene, "Ann", FreeOp::ClipFades { clip: "tail".into(), fade_in: 0.3, fade_out: 0.3 }).is_err());
        assert!(run(&mut scene, "Ann", FreeOp::ClipFades { clip: "tail".into(), fade_in: -0.1, fade_out: 0.0 }).is_err());
        for gain in [-0.1, MAX_GAIN + 0.1, f32::NAN] {
            assert!(run(&mut scene, "Ann", FreeOp::ClipGain { clips: vec!["tail".into()], gain }).is_err());
        }
        run(&mut scene, "Ann", FreeOp::ClipGain { clips: vec!["tail".into(), "one".into()], gain: MAX_GAIN })?;
        assert_eq!(get(&scene, "one").gain, MAX_GAIN);
        Ok(())
    }

    #[test]
    fn clips_on_one_track_never_overlap() -> Result<()> {
        let mut scene = scene();
        let moved = |clip: &str, track: &str, start: f64| FreeOp::MoveClips(vec![ClipMove { clip: clip.into(), track: track.into(), start }]);
        assert_eq!(reason(run(&mut scene, "Ann", moved("one", "a", 4.0))), Some(Error::Overlap));
        // Touching is fine; different tracks may overlap.
        run(&mut scene, "Ann", moved("one", "a", 3.0))?;
        assert_eq!(reason(run(&mut scene, "Host", moved("one", "b", 2.0))), Some(Error::Overlap), "Bob's clip lies there");
        assert_eq!(reason(run(&mut scene, "Ann", moved("one", "b", 9.0))), Some(Error::TrackClaimed { by: "Bob".into() }));
        run(&mut scene, "Host", moved("one", "c", 2.0))?;
        // Swapping two clips is one edit: overlaps are checked once all have moved.
        run(&mut scene, "Host", moved("one", "a", 0.0))?;
        run(
            &mut scene,
            "Ann",
            FreeOp::MoveClips(vec![
                ClipMove { clip: "one".into(), track: "a".into(), start: 5.0 },
                ClipMove { clip: "two".into(), track: "a".into(), start: 0.0 },
            ]),
        )?;
        assert_eq!((get(&scene, "one").start, get(&scene, "two").start), (5.0, 0.0));
        // Copies may not land on anything either, and the scene is untouched by a refusal.
        let before = scene.clone();
        let copy = Clip { id: String::new(), start: 1.0, ..get(&scene, "one").clone() };
        assert_eq!(reason(run(&mut scene, "Ann", FreeOp::PasteClips(vec![copy.clone()]))), Some(Error::Overlap));
        assert_eq!(scene, before);
        run(&mut scene, "Ann", FreeOp::PasteClips(vec![Clip { start: 2.0, ..copy }]))?;
        let pasted: Vec<&Clip> = clips_on(&scene, "a").filter(|clip| clip.start == 2.0).collect();
        assert_eq!(pasted.len(), 1);
        assert!(pasted[0].id != "one" && pasted[0].asset == get(&scene, "one").asset && pasted[0].upload_id.is_none());
        Ok(())
    }

    #[test]
    fn ripple_delete_pulls_the_later_clips_of_each_track_left() -> Result<()> {
        let mut scene = scene();
        scene.clips.push(clip("four", "a", "Ann", 9.0, 1.0));
        scene.clips.push(clip("five", "a", "Ann", 12.0, 0.5));
        normalize(&mut scene);
        // Deleting 2 s at 5 s and 1 s at 9 s: what follows moves by what was before it.
        run(&mut scene, "Ann", FreeOp::RippleDelete(vec!["two".into(), "four".into()]))?;
        assert!(super::clip(&scene, "two").is_none() && super::clip(&scene, "four").is_none());
        assert_eq!(get(&scene, "one").start, 0.0, "Earlier clips stay");
        assert_eq!(get(&scene, "five").start, 9.0, "12 s less 2 s and 1 s");
        assert_eq!(get(&scene, "three").start, 1.0, "Other tracks stay");
        // A ripple that would move someone else's clip needs the host or a moderator.
        scene.clips.push(clip("bobs", "a", "Bob", 20.0, 1.0));
        normalize(&mut scene);
        assert_eq!(reason(run(&mut scene, "Ann", FreeOp::RippleDelete(vec!["five".into()]))), Some(Error::NotYours));
        run(&mut scene, "Host", FreeOp::RippleDelete(vec!["five".into()]))?;
        assert_eq!(get(&scene, "bobs").start, 19.5);
        Ok(())
    }

    #[test]
    fn a_new_recording_cuts_back_its_recorders_clips_and_never_anyone_elses() -> Result<()> {
        let mut scene = scene();
        let take = |start: f64, length: f64| FreeOp::InstallClip(Box::new(Clip { upload_id: Some(new_id()), ..clip("new", "a", "Ann", start, length) }));
        // Over the middle of Ann's clip "two" (5 s to 7 s): it splits around the new one.
        run(&mut scene, "Ann", take(5.5, 1.0))?;
        let on_a: Vec<(f64, f64)> = clips_on(&scene, "a").map(|clip| (clip.start, clip.end())).collect();
        assert_eq!(on_a, [(0.0, 2.0), (5.0, 5.5), (5.5, 6.5), (6.5, 7.0)]);
        let pieces: Vec<&Clip> = clips_on(&scene, "a").filter(|clip| clip.asset.ends_with("two.wav")).collect();
        assert!((pieces[1].source_in - 2.5).abs() < 1e-9, "The rest keeps playing what it played");
        // Covering a clip whole replaces it on the timeline.
        run(&mut scene, "Ann", take(-0.5, 3.0))?;
        assert!(super::clip(&scene, "one").is_none());
        let first = clips_on(&scene, "a").next().cloned().expect("clip");
        assert_eq!((first.start, first.source_in), (0.0, 1.5), "What lies before the timeline is cut off");
        // A recording over someone else's clip is refused whole, for placing by hand.
        scene.clips.push(clip("bobs", "a", "Bob", 10.0, 1.0));
        normalize(&mut scene);
        let before = scene.clone();
        assert_eq!(reason(run(&mut scene, "Ann", take(9.0, 1.5))), Some(Error::Overlap));
        assert_eq!(scene, before);
        // The same upload installs once.
        let again = take(12.0, 1.0);
        run(&mut scene, "Ann", again.clone())?;
        let count = scene.clips.len();
        run(&mut scene, "Ann", again)?;
        assert_eq!(scene.clips.len(), count);
        // Recordings belong to whoever made them, on a track nobody else holds.
        assert_eq!(reason(run(&mut scene, "Ann", FreeOp::InstallClip(Box::new(clip("", "b", "Ann", 30.0, 1.0))))), Some(Error::TrackClaimed { by: "Bob".into() }));
        run(&mut scene, "Ann", FreeOp::InstallClip(Box::new(clip("other", "c", "Bob", 30.0, 1.0))))?;
        assert_eq!(super::track(&scene, "c").and_then(|track| track.claimed_by.as_deref()), Some("Ann"));
        assert!(clips_on(&scene, "c").all(|clip| clip.recorded_by == "Ann"));
        Ok(())
    }

    #[test]
    fn recordings_start_outside_other_peoples_clips_and_stop_before_them() -> Result<()> {
        let mut scene = scene();
        scene.clips.push(clip("bobs", "a", "Bob", 10.0, 1.0));
        normalize(&mut scene);
        can_record_at(&scene, "a", 3.0, "Ann")?;
        can_record_at(&scene, "a", 0.5, "Ann")?;
        assert_eq!(reason(can_record_at(&scene, "a", 10.5, "Ann")), Some(Error::Overlap));
        assert_eq!(reason(can_record_at(&scene, "b", 0.0, "Ann")), Some(Error::TrackClaimed { by: "Bob".into() }));
        assert_eq!(reason(can_record_at(&scene, "gone", 0.0, "Ann")), Some(Error::TrackUnavailable));
        // Own clips do not stop a recording (they are punched in); others' do.
        assert_eq!(recording_limit(&scene, "a", 3.0, "Ann"), 10.0);
        assert_eq!(recording_limit(&scene, "a", 11.0, "Ann"), 11.0 + MAX_RECORDING);
        // One recording per participant: a second track is refused, the same one is fine.
        let mut recording = BTreeMap::from([("Ann".to_owned(), "a".to_owned())]);
        let known = BTreeMap::new;
        let ann = Actor { name: "Ann", moderator: false, recording: &recording, known: &known };
        assert_eq!(reason(start_recording(&mut scene, &ann, &FreeRecording { track: "c".into(), start: 0.0 })), Some(Error::AlreadyRecording));
        start_recording(&mut scene, &ann, &FreeRecording { track: "a".into(), start: 3.0 })?;
        // Starting on a free track claims it; nobody records on a track someone records on.
        recording.clear();
        let cid = Actor { name: "Cid", moderator: false, recording: &recording, known: &known };
        start_recording(&mut scene, &cid, &FreeRecording { track: "c".into(), start: 0.0 })?;
        assert_eq!(super::track(&scene, "c").and_then(|track| track.claimed_by.as_deref()), Some("Cid"));
        recording.insert("Cid".into(), "c".into());
        let host = Actor { name: "Host", moderator: true, recording: &recording, known: &known };
        let mut released = scene.clone();
        assert!(matches!(
            reason(apply(&mut released, &host, FreeOp::ClaimTrack { track: "c".into(), release: true })),
            Some(Error::Locked { .. })
        ));
        assert!(matches!(reason(apply(&mut released, &host, FreeOp::DeleteTrack { track: "c".into() })), Some(Error::Locked { .. })));
        // Nor does anyone move, lengthen or ripple clips on it meanwhile; gains are fine.
        released.clips.push(clip("cids", "c", "Cid", 20.0, 1.0));
        normalize(&mut released);
        let locked = [
            FreeOp::TrimClip { clip: "cids".into(), start: 19.0, end: 21.0 },
            FreeOp::MoveClips(vec![ClipMove { clip: "cids".into(), track: "c".into(), start: 25.0 }]),
            FreeOp::MoveClips(vec![ClipMove { clip: "one".into(), track: "c".into(), start: 30.0 }]),
            FreeOp::RippleDelete(vec!["cids".into()]),
        ];
        for op in locked {
            assert_eq!(reason(apply(&mut released, &host, op.clone())), Some(Error::Locked { by: "Cid".into() }), "{op:?}");
        }
        apply(&mut released, &host, FreeOp::ClipGain { clips: vec!["cids".into()], gain: 0.5 })?;
        Ok(())
    }

    #[test]
    fn fades_follow_a_smooth_curve_that_starts_and_ends_flat() {
        assert_eq!((fade_curve(0.0), fade_curve(0.5), fade_curve(1.0)), (0.0, 0.5, 1.0));
        assert_eq!((fade_curve(-1.0), fade_curve(2.0)), (0.0, 1.0));
        // The slope is zero at both ends: no corner, no click.
        assert!(fade_curve(0.001) < 1e-5 && 1.0 - fade_curve(0.999) < 1e-5);
        assert_eq!(envelope(0.0, 2.0, 0.5, 0.5), 0.0);
        assert_eq!(envelope(1.0, 2.0, 0.5, 0.5), 1.0);
        assert_eq!(envelope(2.0, 2.0, 0.5, 0.5), 0.0);
        assert_eq!(envelope(0.25, 2.0, 0.5, 0.0), 0.5);
        assert_eq!(envelope(1.75, 2.0, 0.0, 0.5), 0.5);
        // Overlapping fades on a short clip multiply.
        assert_eq!(envelope(0.5, 1.0, 1.0, 1.0), 0.25);
    }

    #[test]
    fn the_timeline_grows_with_clips_effects_and_recording() {
        let mut scene = scene();
        assert_eq!(content_end(&scene), 7.0);
        assert_eq!(timeline_length(&scene, None, None), 7.0 + HEADROOM);
        assert_eq!(timeline_length(&scene, Some(60.0), None), 60.0);
        assert_eq!(timeline_length(&scene, None, Some(30.0)), 30.0 + HEADROOM);
        assert_eq!(export_length(&scene, None), 7.0);
        assert_eq!(export_length(&scene, Some(5.0)), 7.0);
        // A track's echo rings on past its last clip.
        let mut echo = crate::model::Effect::new(crate::model::EffectKind::Echo);
        echo.parameters.delay = Some(0.5);
        echo.parameters.feedback = Some(0.5);
        scene.tracks[0].voice.effects.push(echo.clone());
        assert!(content_end(&scene) > 7.0 + 4.0 && export_length(&scene, None) == content_end(&scene));
        // Trashed tracks are silent and take no time.
        scene.tracks[0].deleted = Some(1);
        scene.tracks[0].claimed_by = None;
        assert_eq!(content_end(&scene), 4.0);
    }

    #[test]
    fn who_may_do_what() -> Result<()> {
        // The actors: the host, a moderator, Ann (holds track A and recorded clip "one"),
        // and Cid (holds nothing). Bob holds B and recorded clip "three".
        let actors = [("Host", true), ("Mod", true), ("Ann", false), ("Cid", false)];
        type Case = (&'static str, fn() -> FreeOp, [bool; 4]);
        let cases: [Case; 18] = [
            ("add a track", || FreeOp::AddTrack { id: String::new(), name: "New".into(), claim: false }, [true, true, true, true]),
            ("rename an own track", || FreeOp::RenameTrack { track: "a".into(), name: "Lead".into() }, [true, true, true, false]),
            ("rename Bob's track", || FreeOp::RenameTrack { track: "b".into(), name: "Lead".into() }, [true, true, false, false]),
            ("move a track", || FreeOp::MoveTrack { track: "a".into(), index: 2 }, [true, true, true, false]),
            ("trash an own track", || FreeOp::DeleteTrack { track: "a".into() }, [true, true, true, false]),
            ("trash Bob's track", || FreeOp::DeleteTrack { track: "b".into() }, [true, true, false, false]),
            ("claim a free track", || FreeOp::ClaimTrack { track: "c".into(), release: false }, [true, true, true, true]),
            ("claim Bob's track", || FreeOp::ClaimTrack { track: "b".into(), release: false }, [false, false, false, false]),
            ("release Bob's track", || FreeOp::ClaimTrack { track: "b".into(), release: true }, [true, true, false, false]),
            ("voice of an own track", || FreeOp::TrackVoice { track: "a".into(), voice: Chain::default() }, [true, true, true, false]),
            ("mix Bob's track", || FreeOp::TrackMix { track: "b".into(), volume: 0.5, pan: 0.0, muted: false, solo: true }, [true, true, false, false]),
            ("split an own clip", || FreeOp::SplitClip { clip: "one".into(), at: 1.0, id: String::new() }, [true, true, true, false]),
            ("split Bob's clip", || FreeOp::SplitClip { clip: "three".into(), at: 2.0, id: String::new() }, [true, true, false, false]),
            ("move an own clip to Bob's track", || FreeOp::MoveClips(vec![ClipMove { clip: "one".into(), track: "b".into(), start: 9.0 }]), [true, true, false, false]),
            ("move an own clip to a free track", || FreeOp::MoveClips(vec![ClipMove { clip: "one".into(), track: "c".into(), start: 9.0 }]), [true, true, false, false]),
            ("delete Bob's clip", || FreeOp::DeleteClips(vec!["three".into()]), [true, true, false, false]),
            ("paste an own copy on an own track", || FreeOp::PasteClips(vec![Clip { id: String::new(), start: 20.0, ..clip("one", "a", "Ann", 0.0, 2.0) }]), [true, true, true, false]),
            ("restore a trashed track", || FreeOp::RestoreTrack { track: "z".into() }, [true, true, false, false]),
        ];
        for (case, op, expected) in cases {
            for ((name, moderator), allowed) in actors.into_iter().zip(expected) {
                let mut scene = scene();
                let mut trashed = track("z", None);
                trashed.deleted = Some(1);
                scene.tracks.push(trashed);
                let result = run_with(&mut scene, name, moderator, &BTreeMap::new(), op());
                assert_eq!(result.is_ok(), allowed, "{name} may {}{case}: {result:?}", if allowed { "" } else { "not " });
            }
        }
        // Moderators paste others' recordings; others paste only their own.
        let mut scene = scene();
        let copy = Clip { id: String::new(), track: "c".into(), start: 20.0, ..clip("three", "b", "Bob", 1.0, 3.0) };
        run_with(&mut scene, "Mod", true, &BTreeMap::new(), FreeOp::PasteClips(vec![copy.clone()]))?;
        assert_eq!(reason(run(&mut scene, "Cid", FreeOp::PasteClips(vec![copy.clone()]))), Some(Error::NotYours));
        // Copies use recordings of the room only: the scene's, or what undo can bring back.
        let stranger = Clip { asset: "recordings/stranger.wav".into(), start: 40.0, ..copy.clone() };
        assert_eq!(reason(run_with(&mut scene, "Mod", true, &BTreeMap::new(), FreeOp::PasteClips(vec![stranger]))), Some(Error::ClipUnavailable));
        let undone = Clip { asset: "recordings/undone.wav".into(), start: 40.0, ..copy };
        run_with(&mut scene, "Mod", true, &BTreeMap::new(), FreeOp::PasteClips(vec![undone]))?;
        // Guests install recordings through uploads only, and Dub scenes take no Free edits.
        let mut dub = Scene::new("Dub".into());
        assert!(run(&mut dub, "Host", FreeOp::AddTrack { id: String::new(), name: "T".into(), claim: false }).is_err());
        Ok(())
    }

    #[test]
    fn scenes_keep_free_data_consistent() {
        let valid = scene();
        let broken = |change: fn(&mut Scene)| {
            let mut scene = valid.clone();
            change(&mut scene);
            scene.validate().is_err()
        };
        assert!(broken(|scene| scene.scene_kind = SceneKind::Dub), "Dub scenes have no tracks");
        assert!(broken(|scene| scene.clips[0].track = "nowhere".into()));
        assert!(broken(|scene| scene.clips[2].start = 1.0), "Overlap");
        assert!(broken(|scene| scene.clips[0].source_out = 11.0), "Past the recording");
        assert!(broken(|scene| scene.clips[0].source_in = scene.clips[0].source_out), "Empty");
        assert!(broken(|scene| scene.clips[0].gain = 5.0));
        assert!(broken(|scene| scene.clips[0].fade_in = 3.0));
        assert!(broken(|scene| scene.clips[0].asset = "media/video.mp4".into()));
        assert!(broken(|scene| scene.clips[1].id = scene.clips[0].id.clone()));
        assert!(broken(|scene| scene.tracks[2].id = "a".into()));
        assert!(broken(|scene| scene.tracks[0].deleted = Some(1)), "A trashed track is held by nobody");
        assert!(broken(|scene| scene.tracks[0].volume = 3.0));
        assert!(broken(|scene| scene.tracks[0].name = " ".into()));
        assert!(broken(|scene| scene.tracks[0].voice.voice_preset_id = Some("missing".into())));
    }

    #[test]
    fn ripples_over_several_tracks_shift_each_by_what_left_it() -> Result<()> {
        let mut scene = scene();
        scene.clips.push(clip("four", "a", "Ann", 9.0, 1.0));
        scene.clips.push(clip("five", "b", "Bob", 6.0, 1.0));
        normalize(&mut scene);
        // 2 s leave track A at 5 s and 3 s leave track B at 1 s.
        run(&mut scene, "Host", FreeOp::RippleDelete(vec!["two".into(), "three".into()]))?;
        assert_eq!((get(&scene, "one").start, get(&scene, "four").start, get(&scene, "five").start), (0.0, 7.0, 3.0));
        assert_eq!(scene.clips.len(), 3);
        Ok(())
    }

    #[test]
    fn a_clip_listed_twice_in_a_ripple_counts_once() {
        let mut scene = scene();
        scene.clips.push(clip("four", "a", "Ann", 12.0, 1.0));
        // Refused, like a repeated clip in a move, or counted once.
        if run(&mut scene, "Ann", FreeOp::RippleDelete(vec!["two".into(), "two".into()])).is_ok() {
            assert_eq!(get(&scene, "four").start, 10.0, "2 s left the track");
        }
    }

    /// What lies on track A: id, start and end, and the part of the recording that plays.
    fn on_a(scene: &Scene) -> Vec<(&str, [f64; 4])> {
        let round = |value: f64| (value * 1e6).round() / 1e6;
        clips_on(scene, "a").map(|clip| (clip.id.as_str(), [clip.start, clip.end(), clip.source_in, clip.source_out].map(round))).collect()
    }

    /// Ann's new recording on A, playing its seconds 1 to 1 + `length`.
    fn punch(start: f64, length: f64) -> FreeOp {
        FreeOp::InstallClip(Box::new(Clip { upload_id: Some("new-upload".into()), ..clip("new", "a", "Ann", start, length) }))
    }

    #[test]
    fn a_punch_in_drops_leftovers_too_short_to_be_clips() -> Result<()> {
        // Clip "two" lies from 5 s to 7 s and plays its recording from 1 s to 3 s.
        let short = MIN_CLIP * 0.75;
        let one = ("one", [0.0, 2.0, 1.0, 3.0]);
        let cases = [
            // Just long enough on the left, then on the right.
            (5.0 + MIN_CLIP, 7.5, vec![one, ("two", [5.0, 5.02, 1.0, 1.02]), ("new", [5.02, 7.5, 1.0, 3.48])]),
            (4.5, 7.0 - MIN_CLIP, vec![one, ("new", [4.5, 6.98, 1.0, 3.48]), ("two", [6.98, 7.0, 2.98, 3.0])]),
            // Too short on either side, then on both.
            (5.0 + short, 7.5, vec![one, ("new", [5.015, 7.5, 1.0, 3.485])]),
            (4.5, 7.0 - short, vec![one, ("new", [4.5, 6.985, 1.0, 3.485])]),
            (5.0 + short, 7.0 - short, vec![one, ("new", [5.015, 6.985, 1.0, 2.97])]),
            // Touching at the edge cuts nothing.
            (7.0, 8.0, vec![one, ("two", [5.0, 7.0, 1.0, 3.0]), ("new", [7.0, 8.0, 1.0, 2.0])]),
        ];
        for (from, to, expected) in cases {
            let mut scene = scene();
            run(&mut scene, "Ann", punch(from, to - from))?;
            assert_eq!(on_a(&scene), expected, "{from} to {to}");
        }
        Ok(())
    }

    #[test]
    fn a_punch_in_over_several_clips_cuts_the_first_and_the_last() -> Result<()> {
        let mut scene = scene();
        for (index, id) in ["one", "two"].into_iter().enumerate() {
            let clip = scene.clips.iter_mut().find(|clip| clip.id == id).expect("clip");
            (clip.upload_id, clip.gain) = (Some(format!("upload-{index}")), 0.5);
        }
        scene.clips.push(clip("inside", "a", "Ann", 3.0, 1.0));
        normalize(&mut scene);
        run(&mut scene, "Ann", punch(1.0, 5.0))?;
        assert_eq!(on_a(&scene), [("one", [0.0, 1.0, 1.0, 2.0]), ("new", [1.0, 6.0, 1.0, 6.0]), ("two", [6.0, 7.0, 2.0, 3.0])]);
        assert_eq!(["one", "two", "new"].map(|id| get(&scene, id).gain), [0.5, 0.5, 1.0]);
        assert_eq!(["one", "two", "new"].map(|id| get(&scene, id).upload_id.as_deref()), [Some("upload-0"), Some("upload-1"), Some("new-upload")]);
        Ok(())
    }

    #[test]
    fn a_punch_in_keeps_each_upload_on_one_piece_and_cuts_split_clips_where_they_lie() -> Result<()> {
        let mut scene = scene();
        scene.clips.iter_mut().filter(|clip| clip.id == "two").for_each(|clip| clip.upload_id = Some("upload".into()));
        let mut middle = scene.clone();
        run(&mut middle, "Ann", punch(5.5, 1.0))?;
        let holders: Vec<f64> = clips_on(&middle, "a").filter(|clip| clip.upload_id.as_deref() == Some("upload")).map(|clip| clip.start).collect();
        assert_eq!(holders, [5.0], "A retried upload is recognised, and only once");
        // Cut in two at 6 s before the new recording runs from 5.5 s to 6.5 s.
        run(&mut scene, "Ann", FreeOp::SplitClip { clip: "two".into(), at: 6.0, id: "tail".into() })?;
        run(&mut scene, "Ann", punch(5.5, 1.0))?;
        let expected = [("one", [0.0, 2.0, 1.0, 3.0]), ("two", [5.0, 5.5, 1.0, 1.5]), ("new", [5.5, 6.5, 1.0, 2.0]), ("tail", [6.5, 7.0, 2.5, 3.0])];
        assert_eq!(on_a(&scene), expected);
        Ok(())
    }

    #[test]
    fn a_punch_in_leaves_the_sound_around_it_at_its_level() -> Result<()> {
        let mut scene = scene();
        run(&mut scene, "Ann", FreeOp::ClipFades { clip: "two".into(), fade_in: 0.5, fade_out: 0.5 })?;
        let level = |scene: &Scene, at: f64| {
            let clip = clips_on(scene, "a").find(|clip| clip.start <= at && at < clip.end()).expect("clip");
            let (fade_in, fade_out) = edge_fades(scene, clip);
            envelope(at - clip.start, clip.length(), fade_in, fade_out)
        };
        let before = scene.clone();
        run(&mut scene, "Ann", punch(5.75, 0.5))?;
        // From the clip's own fades up to just short of the cuts at 5.75 s and 6.25 s.
        let changed: Vec<f64> = [5.1, 5.25, 5.5, 5.7, 6.3, 6.5, 6.75, 6.9].into_iter().filter(|at| (level(&scene, *at) - level(&before, *at)).abs() > 1e-6).collect();
        assert!(changed.is_empty(), "Another level at {changed:?} s");
        Ok(())
    }
}
