use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub const MAX_LINES: usize = 2_000;
pub const MAX_HISTORY: usize = 3;
/// The highest number a line can have.
pub const MAX_LINE_ID: u64 = 9_007_199_254_740_990;
pub const MAX_DURATION: f64 = 86_400.0;
/// Effects a take or role keeps, enabled or not.
pub const MAX_STORED_EFFECTS: usize = 16;
pub const NOISE_MODEL: &str = "0a8755f8e2d834eff6a54714ecc7d75f9932e845df35f8b59bc52a7cfe6e8b37";

fn yes() -> bool {
    true
}
fn one() -> f32 {
    1.0
}
fn no_track() -> i32 {
    -1
}
fn custom() -> String {
    "custom".into()
}

/// Whether a scene is being dubbed or edited (`"dub"` / `"edit"` in saved scenes and rooms).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditorMode {
    #[default]
    Dub,
    Edit,
}

/// How a scene is recorded, chosen when it is created and never changed afterwards
/// (`"dub"` / `"free"` as `sceneKind` in saved scenes and rooms).
///
/// A Dub scene is dubbed line by line: takes belong to subtitle lines. A Free scene is
/// recorded anywhere on a timeline of [`FreeTrack`]s as [`Clip`]s, with video and subtitles
/// optional; its lines, if any, are captions to read along and never hold takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SceneKind {
    #[default]
    Dub,
    Free,
}

impl SceneKind {
    pub fn is_dub(&self) -> bool {
        *self == SceneKind::Dub
    }
}

/// A track of a Free scene. A participant records and edits clips only on a track they
/// hold (`claimed_by`); one participant holds a track at a time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreeTrack {
    /// Stable identity: names may repeat and change.
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    /// The track's voice: an own chain or a link to a library preset, like a role's.
    #[serde(default)]
    pub voice: Chain,
    /// Linear gain, 0 to [`crate::free::MAX_TRACK_VOLUME`].
    #[serde(default = "one")]
    pub volume: f32,
    /// -1 (left) to 1 (right).
    #[serde(default)]
    pub pan: f32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub solo: bool,
    /// When the track went to the trash (epoch milliseconds); its clips stay with it and
    /// are silent until it is restored. `None`: on the timeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<u64>,
}

impl FreeTrack {
    pub fn new(id: String, name: String) -> Self {
        Self { id, name, claimed_by: None, voice: Chain::default(), volume: 1.0, pan: 0.0, muted: false, solo: false, deleted: None }
    }
}

/// A piece of a recording placed on a Free track. Clips never change their recording:
/// splitting, trimming and copying only change which part of it plays and where, so
/// copies share the same file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Clip {
    pub id: String,
    /// The [`FreeTrack::id`] it lies on.
    pub track: String,
    /// The recording (`recordings/….wav`).
    pub asset: String,
    /// Length of the whole recording in seconds.
    pub duration: f64,
    /// The part of the recording that plays, in seconds of the recording.
    pub source_in: f64,
    pub source_out: f64,
    /// Where it starts on the timeline, in seconds.
    pub start: f64,
    /// Linear clip gain, 0 to [`crate::free::MAX_GAIN`].
    #[serde(default = "one")]
    pub gain: f32,
    /// Fade lengths in seconds; together at most the clip's length.
    #[serde(default)]
    pub fade_in: f64,
    #[serde(default)]
    pub fade_out: f64,
    /// Whose voice it is: they own the clip, and their noise reduction applies.
    pub recorded_by: String,
    /// The upload that brought the recording, so that a retried send installs once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_id: Option<String>,
    /// When it was recorded (epoch milliseconds).
    #[serde(default)]
    pub created: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<Quality>,
    /// Revealed to everyone by the host despite Blind Mode.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub revealed: bool,
}

impl Clip {
    /// Seconds it plays.
    pub fn length(&self) -> f64 {
        self.source_out - self.source_in
    }

    /// Where it ends on the timeline.
    pub fn end(&self) -> f64 {
        self.start + self.length()
    }
}

/// Rows of a list matched by identity: lines, Free tracks and clips. Room updates and undo
/// steps compare such lists row by row.
pub trait Keyed: Clone + PartialEq + Serialize + serde::de::DeserializeOwned {
    type Key: Ord + Clone + std::fmt::Debug + Serialize + serde::de::DeserializeOwned;
    fn key(&self) -> Self::Key;
}

impl Keyed for Line {
    type Key = u64;
    fn key(&self) -> u64 {
        self.id
    }
}

impl Keyed for FreeTrack {
    type Key = String;
    fn key(&self) -> String {
        self.id.clone()
    }
}

impl Keyed for Clip {
    type Key = String;
    fn key(&self) -> String {
        self.id.clone()
    }
}

/// The audio a line's Original plays, from [`Scene::reference`].
#[derive(Clone, Debug, PartialEq)]
pub struct Reference {
    pub asset: String,
    /// The span to play: timeline seconds for scene audio, file seconds for a line's own.
    pub from: f64,
    pub to: f64,
    /// Where the source starts on the timeline.
    pub offset: f64,
    /// The Background stands in for a missing original audio.
    pub backing: bool,
    /// The line's own recording (Voxalike), cut to the line.
    pub own: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scene {
    pub title: String,
    #[serde(default = "custom")]
    pub kind: String,
    #[serde(default)]
    pub editor_mode: EditorMode,
    #[serde(default)]
    pub protect_timings: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blind_mode: bool,
    /// Participants who keep their own new takes hidden (`blindPlayers`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blind_players: Vec<String>,
    pub roles: Vec<String>,
    pub lines: Vec<Line>,
    pub media: Media,
    #[serde(default)]
    pub role_claims: BTreeMap<String, String>,
    #[serde(default)]
    pub role_effects: BTreeMap<String, Chain>,
    #[serde(default)]
    pub voice_presets: BTreeMap<String, Preset>,
    #[serde(default)]
    pub audio_metadata: BTreeMap<String, SourceMetadata>,
    #[serde(default)]
    pub take_latency: BTreeMap<String, f64>,
    #[serde(default)]
    pub mix: Mix,
    #[serde(default)]
    pub noise_reduction: Noise,
    /// Dub or Free, fixed when the scene is created. Dub scenes do not write it, so that
    /// they read and compare as before.
    #[serde(default, skip_serializing_if = "SceneKind::is_dub")]
    pub scene_kind: SceneKind,
    /// The tracks of a Free scene, in their order on the timeline (trashed ones included).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<FreeTrack>,
    /// The clips of a Free scene, by start time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<Clip>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    pub id: u64,
    pub character: String,
    pub caption: String,
    pub start: f64,
    pub end: f64,
    pub claimed_by: Option<String>,
    pub reference: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_retake: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retake_comment: Option<String>,
    #[serde(default)]
    pub take: Take,
    #[serde(default)]
    pub take_history: Vec<Take>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Take {
    pub asset: Option<String>,
    pub id: Option<String>,
    pub pinned: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// Revealed to everyone by the host despite Blind Mode (`blindRevealed`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub blind_revealed: bool,
    /// Identifies one recorded upload so that a retried send is accepted once (`uploadId`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upload_id: Option<String>,
    pub created_at: Option<u64>,
    pub archived_at: Option<u64>,
    pub duration: Option<f64>,
    pub recorded_by: Option<String>,
    pub audio_start: Option<f64>,
    pub recorded_start: Option<f64>,
    pub trim_start: Option<f64>,
    pub trim_end: Option<f64>,
    pub trim_enabled: bool,
    pub volume: f32,
    pub pan: f32,
    pub effect_amount: f32,
    pub effect: String,
    pub pitch: f32,
    pub pitch_mode: PitchMode,
    pub effects: Option<Vec<Effect>>,
    pub inherit_role_effects: bool,
    pub excluded_role_effect_ids: Vec<String>,
    pub voice_preset_id: Option<String>,
    pub use_preset_pitch: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset_modified: Option<bool>,
    pub quality: Option<Quality>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Quality {
    pub version: u32,
    pub duration: f64,
    pub peak: f32,
    pub rms: f32,
    pub silence_ratio: f32,
    pub clipped_samples: u64,
    pub warnings: Vec<String>,
}

impl Quality {
    pub(crate) fn finite(&self) -> bool {
        self.duration.is_finite() && self.peak.is_finite() && self.rms.is_finite() && self.silence_ratio.is_finite()
    }
}

impl Default for Take {
    fn default() -> Self {
        Self {
            asset: None,
            id: None,
            pinned: false,
            hidden: false,
            blind_revealed: false,
            upload_id: None,
            created_at: None,
            archived_at: None,
            duration: None,
            recorded_by: None,
            audio_start: None,
            recorded_start: None,
            trim_start: None,
            trim_end: None,
            trim_enabled: true,
            volume: 1.0,
            pan: 0.0,
            effect_amount: 1.0,
            effect: "none".into(),
            pitch: 0.0,
            pitch_mode: PitchMode::Inherit,
            effects: None,
            inherit_role_effects: true,
            excluded_role_effect_ids: Vec::new(),
            voice_preset_id: None,
            use_preset_pitch: false,
            preset_modified: None,
            quality: None,
        }
    }
}

impl Take {
    pub fn legacy_effects(&self) -> Vec<Effect> {
        legacy_effect(&self.effect)
            .map(|kind| Effect {
                id: "legacy".into(),
                kind,
                enabled: true,
                amount: self.effect_amount,
                parameters: EffectParameters::default(),
            })
            .into_iter()
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PitchMode {
    #[default]
    Inherit,
    Override,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Media {
    pub video: Option<String>,
    pub original: Option<String>,
    pub backing: Option<String>,
    pub base_backing: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_video: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_video_name: Option<String>,
    pub original_track: i32,
    #[serde(default = "no_track")]
    pub backing_track: i32,
    pub audio_tracks: Vec<AudioTrack>,
    pub video_has_audio: Option<bool>,
}

impl Default for Media {
    fn default() -> Self {
        Self {
            video: None,
            original: None,
            backing: None,
            base_backing: None,
            original_video: None,
            original_video_name: None,
            original_track: 0,
            backing_track: -1,
            audio_tracks: Vec::new(),
            video_has_audio: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioTrack {
    pub index: usize,
    pub asset: String,
    pub label: String,
    pub language: String,
    pub codec: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceMetadata {
    pub name: String,
    pub duration: f64,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Mix {
    pub original: Channel,
    pub backing: Channel,
    pub dub: Channel,
    pub auto_duck_enabled: bool,
    pub auto_duck_amount: f32,
    pub normalize_voices: bool,
}

impl Default for Mix {
    fn default() -> Self {
        Self {
            original: Channel::default(),
            backing: Channel::default(),
            dub: Channel::default(),
            auto_duck_enabled: true,
            auto_duck_amount: 0.4,
            normalize_voices: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Channel {
    #[serde(default = "one")]
    pub volume: f32,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub solo: bool,
    #[serde(default)]
    pub offset: f64,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            volume: 1.0,
            muted: false,
            solo: false,
            offset: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Noise {
    pub schema_version: u32,
    pub engine: String,
    pub engine_version: String,
    pub model_version: String,
    pub dsp_version: u32,
    pub actors: BTreeMap<String, NoiseSetting>,
}

impl Default for Noise {
    fn default() -> Self {
        Self {
            schema_version: 2,
            engine: "rnnoise".into(),
            engine_version: "2025.1.5".into(),
            model_version: NOISE_MODEL.into(),
            dsp_version: 1,
            actors: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoiseSetting {
    pub enabled: bool,
    pub strength: f32,
}

impl Default for NoiseSetting {
    fn default() -> Self {
        Self {
            enabled: false,
            strength: 0.6,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Chain {
    pub pitch: f32,
    pub effects: Vec<Effect>,
    pub voice_preset_id: Option<String>,
    pub use_preset_pitch: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset_modified: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    pub id: String,
    pub name: String,
    pub effects: Vec<Effect>,
    pub pitch: Option<f32>,
    pub created_by: String,
    pub revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: EffectKind,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "one")]
    pub amount: f32,
    #[serde(default)]
    pub parameters: EffectParameters,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EffectKind {
    Pitch,
    Robot,
    Radio,
    Telephone,
    Monster,
    Thoughts,
    Cave,
    BehindDoor,
    Megaphone,
    Echo,
    Equalizer,
}

impl EffectKind {
    pub const ALL: [Self; 11] = [
        Self::Pitch,
        Self::Robot,
        Self::Radio,
        Self::Telephone,
        Self::Monster,
        Self::Thoughts,
        Self::Cave,
        Self::BehindDoor,
        Self::Megaphone,
        Self::Echo,
        Self::Equalizer,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Pitch => "Pitch",
            Self::Robot => "Robot",
            Self::Radio => "Radio",
            Self::Telephone => "Telephone",
            Self::Monster => "Monster",
            Self::Thoughts => "Thoughts",
            Self::Cave => "Cave",
            Self::BehindDoor => "Behind the Door",
            Self::Megaphone => "Megaphone",
            Self::Echo => "Echo",
            Self::Equalizer => "Equalizer",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectParameters {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semitones: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delay: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feedback: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gains: Option<[f32; 5]>,
}

impl Effect {
    pub fn new(kind: EffectKind) -> Self {
        let mut parameters = EffectParameters::default();
        match kind {
            EffectKind::Pitch => parameters.semitones = Some(0.0),
            EffectKind::Equalizer => parameters.gains = Some([0.0; 5]),
            _ => {}
        }
        Self {
            id: Uuid::new_v4().to_string(),
            kind,
            enabled: true,
            amount: 1.0,
            parameters,
        }
    }
}

pub fn text_len(text: &str) -> usize {
    text.encode_utf16().count()
}

pub fn nickname(name: &str) -> bool {
    !name.trim().is_empty() && text_len(name) <= 16 && !name.chars().any(char::is_control)
}

impl Scene {
    pub fn new(title: String) -> Self {
        Self {
            title,
            kind: custom(),
            editor_mode: EditorMode::Dub,
            ..Self::default()
        }
    }

    /// A new scene of `kind` (see [`SceneKind`]).
    pub fn with_kind(title: String, kind: SceneKind) -> Self {
        Self { scene_kind: kind, ..Self::new(title) }
    }

    /// Whether this is a Free scene.
    pub fn free(&self) -> bool {
        self.scene_kind == SceneKind::Free
    }

    pub fn next_id(&self) -> u64 {
        self.lines.iter().map(|line| line.id).max().unwrap_or(0) + 1
    }

    /// Who owns a line (`getLineOwner`): the claim on its role wins, then the line's own claim.
    pub fn owner<'a>(&'a self, line: &'a Line) -> Option<&'a str> {
        self.role_claims
            .get(&line.character)
            .map(String::as_str)
            .or(line.claimed_by.as_deref())
    }

    pub fn asset_refs(&self) -> BTreeSet<&str> {
        let media = &self.media;
        let mut refs = BTreeSet::new();
        refs.extend(
            [
                &media.video,
                &media.original_video,
                &media.original,
                &media.backing,
                &media.base_backing,
            ]
            .into_iter()
            .filter_map(|asset| asset.as_deref()),
        );
        refs.extend(media.audio_tracks.iter().map(|track| track.asset.as_str()));
        for line in &self.lines {
            refs.extend(line.reference.as_deref());
            refs.extend(
                std::iter::once(&line.take)
                    .chain(&line.take_history)
                    .filter_map(|take| take.asset.as_deref()),
            );
        }
        refs.extend(self.clips.iter().map(|clip| clip.asset.as_str()));
        refs
    }

    pub fn original_audio(&self) -> Option<&str> {
        self.media.original.as_deref().or_else(|| {
            let media = &self.media;
            let index = usize::try_from(media.original_track).ok()?;
            if media.audio_tracks.is_empty() {
                return (media.video_has_audio != Some(false))
                    .then_some(media.video.as_deref())
                    .flatten();
            }
            media
                .audio_tracks
                .get(index)
                .map(|track| track.asset.as_str())
        })
    }

    /// What a line's Original plays (`DublineProjectAudio.reference`): its own Voxalike
    /// recording, else the scene's original audio around it, else the Background, which
    /// may hold only music and so needs the person's consent ([`Reference::backing`]).
    /// A Voxalike line without its own recording has none: the scene audio is not its voice.
    pub fn reference(&self, line: &Line, duration: f64) -> Option<Reference> {
        if let Some(asset) = &line.reference {
            return Some(Reference { asset: asset.clone(), from: 0.0, to: (line.end - line.start + 0.5).max(0.5), offset: 0.0, backing: false, own: true });
        }
        if self.kind == "pack" || !(line.start.is_finite() && line.end.is_finite() && line.end > line.start) {
            return None;
        }
        let (asset, offset, backing) = match (self.original_audio(), self.backing_audio()) {
            (Some(original), _) => (original, self.mix.original.offset, false),
            (None, Some(backing)) => (backing, self.mix.backing.offset, true),
            (None, None) => return None,
        };
        // Half a second around the line, within the scene and where the source has sound.
        let to = if duration > 0.0 { (line.end + 0.5).min(duration) } else { line.end + 0.5 };
        let from = (line.start - 0.5).max(offset).max(0.0);
        (to > from).then(|| Reference { asset: asset.to_owned(), from, to, offset, backing, own: false })
    }

    pub fn backing_audio(&self) -> Option<&str> {
        self.media.backing.as_deref().or_else(|| {
            self.media
                .audio_tracks
                .get(usize::try_from(self.media.backing_track).ok()?)
                .map(|track| track.asset.as_str())
        })
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            text_len(&self.title) <= 2_000
                && matches!(self.kind.as_str(), "custom" | "pack"),
            "Invalid scene metadata"
        );
        ensure!(
            self.roles.len() <= MAX_LINES && self.lines.len() <= MAX_LINES,
            "Too many lines or roles"
        );
        let roles: BTreeSet<_> = self.roles.iter().map(String::as_str).collect();
        ensure!(
            roles.len() == self.roles.len()
                && roles
                    .iter()
                    .all(|role| !role.is_empty() && text_len(role) <= 500),
            "Invalid role names"
        );
        ensure!(
            self.role_claims
                .iter()
                .all(|(role, owner)| roles.contains(role.as_str()) && nickname(owner)),
            "Invalid role claim"
        );
        ensure!(
            self.take_latency.len() <= MAX_LINES
                && self
                    .take_latency
                    .iter()
                    .all(|(owner, delay)| nickname(owner) && (-5_000.0..=5_000.0).contains(delay)),
            "Invalid take latency"
        );
        let media = &self.media;
        let track_count = media.audio_tracks.len() as i32;
        ensure!(
            (-1..track_count.max(1)).contains(&media.original_track)
                && (-1..track_count).contains(&media.backing_track)
                && track_count <= 64
                && media
                    .audio_tracks
                    .iter()
                    .enumerate()
                    .all(|(i, track)| i == track.index
                        && text_len(&track.label) <= 500
                        && text_len(&track.language) <= 40
                        && text_len(&track.codec) <= 80),
            "Invalid audio tracks"
        );
        ensure!(
            self.audio_metadata
                .iter()
                .all(
                    |(channel, metadata)| matches!(channel.as_str(), "original" | "backing")
                        && text_len(&metadata.name) <= 200
                        && (0.0..=MAX_DURATION).contains(&metadata.duration)
                ),
            "Invalid source metadata"
        );
        for channel in [&self.mix.original, &self.mix.backing, &self.mix.dub] {
            ensure!(
                (0.0..=1.5).contains(&channel.volume)
                    && (-43_200.0..=43_200.0).contains(&channel.offset),
                "Invalid mix"
            );
        }
        ensure!(
            (0.0..=0.8).contains(&self.mix.auto_duck_amount),
            "Invalid auto ducking"
        );
        ensure!(
            self.noise_reduction.actors.len() <= MAX_LINES
                && self.noise_reduction.actors.iter().all(
                    |(name, setting)| nickname(name) && (0.0..=1.0).contains(&setting.strength)
                ),
            "Invalid noise settings"
        );
        ensure!(self.voice_presets.len() <= 50, "Too many voice presets");
        for (id, preset) in &self.voice_presets {
            ensure!(
                id == &preset.id
                    && !id.is_empty()
                    && text_len(id) <= 80
                    && !preset.name.trim().is_empty()
                    && text_len(&preset.name) <= 80
                    && nickname(&preset.created_by)
                    && preset.revision > 0
                    && preset
                        .role
                        .as_deref()
                        .is_none_or(|role| roles.contains(role)),
                "Invalid preset"
            );
            ensure!(
                preset
                    .pitch
                    .is_none_or(|pitch| (-12.0..=12.0).contains(&pitch)),
                "Invalid preset pitch"
            );
            validate_effects(&preset.effects)?;
        }
        for (role, chain) in &self.role_effects {
            ensure!(
                roles.contains(role.as_str()) && (-12.0..=12.0).contains(&chain.pitch),
                "Invalid role effects"
            );
            ensure!(
                self.valid_preset_ref(chain.voice_preset_id.as_deref(), Some(role)),
                "Invalid role preset reference"
            );
            validate_effects(&chain.effects)?;
            let (pitch, effects) = crate::voice::role_voice(self, role);
            ensure!(crate::voice::safe(pitch, &effects), "Role {role} exceeds the effect limits");
        }
        let mut line_ids = BTreeSet::new();
        let mut take_ids = BTreeSet::new();
        for line in &self.lines {
            ensure!(
                (1..=MAX_LINE_ID).contains(&line.id)
                    && line_ids.insert(line.id)
                    && roles.contains(line.character.as_str())
                    && text_len(&line.caption) <= 2_000
                    && (0.0..line.end).contains(&line.start)
                    && (0.0..=MAX_DURATION).contains(&line.end)
                    && line.claimed_by.as_deref().is_none_or(nickname),
                "Invalid line {}",
                line.id
            );
            ensure!(
                !line.needs_retake || line.take.asset.is_some(),
                "Retake requires audio"
            );
            ensure!(
                line.retake_comment
                    .as_ref()
                    .is_none_or(|text| line.needs_retake && text_len(text) <= 1_000),
                "Invalid retake comment"
            );
            ensure!(
                line.take_history.len() <= MAX_HISTORY
                    && line.take_history.iter().all(|take| take.asset.is_some()),
                "Invalid take history"
            );
            let mut assets = BTreeSet::new();
            for take in std::iter::once(&line.take).chain(&line.take_history) {
                if let Some(asset) = &take.asset {
                    let id = take.id.as_deref().context("Missing take ID")?;
                    ensure!(
                        !id.is_empty()
                            && id.len() <= 64
                            && id
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                            && take_ids.insert(id)
                            && assets.insert(asset),
                        "Duplicate or invalid take"
                    );
                } else {
                    ensure!(
                        take.id.is_none() && !take.pinned,
                        "Empty take has an identity"
                    );
                }
                ensure!(
                    (0.0..=3.0).contains(&take.volume)
                        && (-1.0..=1.0).contains(&take.pan)
                        && (0.0..=1.0).contains(&take.effect_amount)
                        && (-12.0..=12.0).contains(&take.pitch)
                        && take.recorded_by.as_deref().is_none_or(nickname)
                        && take.quality.as_ref().is_none_or(Quality::finite),
                    "Invalid clip mix"
                );
                ensure!(
                    take.duration
                        .is_none_or(|value| (0.0..=MAX_DURATION).contains(&value))
                        && [take.audio_start, take.recorded_start]
                            .into_iter()
                            .flatten()
                            .all(|value| (-MAX_DURATION..=MAX_DURATION).contains(&value))
                        && match (take.trim_start, take.trim_end) {
                            (None, None) => true,
                            (Some(start), Some(end)) =>
                                (0.0..end).contains(&start) && end <= MAX_DURATION,
                            _ => false,
                        },
                    "Invalid take alignment"
                );
                ensure!(
                    take.effect == "none" || legacy_effect(&take.effect).is_some(),
                    "Unknown legacy effect"
                );
                ensure!(
                    self.valid_preset_ref(take.voice_preset_id.as_deref(), None),
                    "Invalid take preset reference"
                );
                if let Some(effects) = &take.effects {
                    validate_effects(effects)?;
                }
                let (pitch, chain) = crate::voice::resolve(self, line, take);
                ensure!(
                    crate::voice::safe(pitch, &chain),
"Too many active effects on line {}",
                    line.id
                );
            }
        }
        crate::free::validate(self)
    }

    pub(crate) fn valid_preset_ref(&self, id: Option<&str>, role: Option<&str>) -> bool {
        id.is_none_or(|id| {
            self.voice_presets.get(id).is_some_and(|preset| {
                preset.role.as_deref().is_none() || preset.role.as_deref() == role
            })
        })
    }

    pub fn role_fx(&self, character: &str) -> (f32, Vec<Effect>) {
        crate::voice::role_voice(self, character)
    }

    /// The processed chain of a take, its pitch first as a pitch stage.
    pub fn effects_for(&self, line: &Line, take: &Take) -> Vec<Effect> {
        let (pitch, mut effects) = crate::voice::resolve(self, line, take);
        if pitch != 0.0 {
            effects.insert(
                0,
                Effect {
                    id: "legacy-pitch".into(),
                    kind: EffectKind::Pitch,
                    amount: 1.0,
                    enabled: true,
                    parameters: EffectParameters {
                        semitones: Some(pitch),
                        ..Default::default()
                    },
                },
            );
        }
        effects
    }
}

fn legacy_effect(name: &str) -> Option<EffectKind> {
    EffectKind::ALL.into_iter().find(|kind| match kind {
        EffectKind::BehindDoor => matches!(name, "behindDoor" | "behind-door"),
        _ => kind.label().eq_ignore_ascii_case(name),
    })
}

pub(crate) fn validate_effects(effects: &[Effect]) -> Result<()> {
    ensure!(effects.len() <= MAX_STORED_EFFECTS, "Too many stored effects");
    let mut ids = BTreeSet::new();
    for effect in effects {
        ensure!(
            !effect.id.is_empty()
                && effect.id.len() <= 80
                && ids.insert(&effect.id)
                && (0.0..=1.0).contains(&effect.amount),
            "Invalid effect"
        );
        let p = &effect.parameters;
        let fade_ok = p.delay.is_none() && p.feedback.is_none();
        let valid = match effect.kind {
            EffectKind::Pitch => {
                p.semitones.is_some_and(|v| (-12.0..=12.0).contains(&v))
                    && fade_ok
                    && p.gains.is_none()
                    && effect.amount == 1.0
            }
            EffectKind::Equalizer => {
                p.gains
                    .is_some_and(|gains| gains.into_iter().all(|v| (-12.0..=12.0).contains(&v)))
                    && fade_ok
                    && p.semitones.is_none()
                    && effect.amount == 1.0
            }
            EffectKind::Echo => {
                p.semitones.is_none()
                    && p.gains.is_none()
                    && p.delay.is_none_or(|v| (0.03..=0.8).contains(&v))
                    && p.feedback.is_none_or(|v| (0.0..=0.7).contains(&v))
            }
            _ => *p == EffectParameters::default(),
        };
        ensure!(valid, "Invalid effect parameters");
    }
    Ok(())
}

/// Keeps the mix and voice settings of the take a new recording replaces.
pub fn preserve_take_mix(previous: &Take, take: &mut Take) {
    take.volume = previous.volume;
    take.pan = previous.pan;
    take.pitch = previous.pitch;
    take.pitch_mode = previous.pitch_mode;
    take.effect = previous.effect.clone();
    take.effect_amount = previous.effect_amount;
    take.effects = previous.effects.clone();
    take.inherit_role_effects = previous.inherit_role_effects;
    take.excluded_role_effect_ids = previous.excluded_role_effect_ids.clone();
    take.voice_preset_id = previous.voice_preset_id.clone();
    take.use_preset_pitch = previous.use_preset_pitch;
    take.preset_modified = previous.preset_modified;
}

pub fn timestamp_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl Line {
    pub fn install_take(&mut self, take: Take) -> Result<()> {
        if self.take.asset.is_some() {
            if self.take_history.len() == MAX_HISTORY {
                let index = self
                    .take_history
                    .iter()
                    .rposition(|take| !take.pinned)
                    .context("Unpin a previous take before replacing the active take")?;
                self.take_history.remove(index);
            }
            let mut old = std::mem::take(&mut self.take);
            old.archived_at = Some(timestamp_ms());
            self.take_history.insert(0, old);
        }
        self.take = take;
        self.needs_retake = false;
        self.retake_comment = None;
        Ok(())
    }

    pub fn restore_take(&mut self, index: usize) -> Result<()> {
        ensure!(
            index < self.take_history.len(),
            "Previous take is unavailable"
        );
        let mut restored = self.take_history.remove(index);
        restored.archived_at = None;
        self.install_take(restored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_mode_reads_and_writes_the_saved_strings() -> Result<()> {
        // A scene as saved before the mode was an enum.
        let saved = r#"{"title":"Old","kind":"custom","editorMode":"edit","protectTimings":false,"roles":["Hero"],"lines":[{"id":1,"character":"Hero","caption":"Hi","start":0.0,"end":1.0,"claimedBy":null,"reference":null}],"media":{}}"#;
        let scene: Scene = serde_json::from_str(saved)?;
        assert_eq!(scene.editor_mode, EditorMode::Edit);
        scene.validate()?;
        let written = serde_json::to_value(&scene)?;
        assert_eq!(written["editorMode"], "edit");
        let again: Scene = serde_json::from_value(written)?;
        assert_eq!(again, scene);
        assert_eq!(serde_json::to_string(&EditorMode::Dub)?, r#""dub""#);
        // Scenes saved without a mode open in Dub mode; unknown modes are refused.
        let unset: Scene = serde_json::from_str(r#"{"title":"","roles":[],"lines":[],"media":{}}"#)?;
        assert_eq!(unset.editor_mode, EditorMode::Dub);
        assert!(serde_json::from_str::<Scene>(r#"{"title":"","editorMode":"mix","roles":[],"lines":[],"media":{}}"#).is_err());
        Ok(())
    }
}
