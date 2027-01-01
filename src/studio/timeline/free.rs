//! The timeline of a Free scene: tracks of clips recorded anywhere, instead of role lanes of
//! subtitle lines. It keeps the ruler, zoom, minimap, audio group, playhead and collaborator
//! pointers of the line timeline. Clips are edited by hand (move, trim, fades, gain) and every
//! change is one [`FreeOp`] through the room's rules, so that undo, permissions and rooms work
//! the same as everywhere else. The geometry (snapping, gaps, trims) is in plain functions at
//! the top so that it can be tested without a window.
use super::*;
use crate::free::{self, ClipMove, EPSILON, MAX_GAIN, MIN_CLIP};
use crate::model::FreeTrack;

/// Default and compact heights of a Free track, and the heights it may have.
pub(in crate::studio) const TRACK_DEFAULT: f32 = 84.0;
pub(in crate::studio) const TRACK_COMPACT: f32 = 46.0;
pub(in crate::studio) const TRACK_RANGE: std::ops::RangeInclusive<f32> = 40.0..=180.0;
/// The lane of read-along captions above the tracks.
const CAPTIONS: f32 = 30.0;
/// Pixels at the sides of a clip that grab an edge for trimming.
const EDGE: f32 = 7.0;
/// Pixels within which edges snap.
const SNAP: f32 = 8.0;
/// Space between a clip and the edges of its track.
const INSET: f32 = 4.0;
/// Gain change of one wheel step with Alt, in decibels.
const WHEEL_DB: f32 = 0.5;

/// A stretch of one track: `(start, end)` in timeline seconds.
pub(in crate::studio) type Span = (f64, f64);

/// The common shift nearest to `wanted` at which no moving clip overlaps a clip that stays,
/// and none starts before the timeline. `moving` holds each moving clip's start, length and
/// the spans already on the track it lands on. Edges may touch.
pub(in crate::studio) fn free_shift(moving: &[(f64, f64, Vec<Span>)], wanted: f64) -> f64 {
    let floor = moving.iter().map(|(start, ..)| -start).fold(f64::NEG_INFINITY, f64::max);
    // Shifts that would overlap: open intervals, merged.
    let mut blocked: Vec<Span> = moving
        .iter()
        .flat_map(|(start, length, spans)| {
            spans
                .iter()
                .filter(|(from, to)| to - from > EPSILON)
                .map(move |(from, to)| (from - start - length, to - start))
        })
        .collect();
    blocked.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<Span> = Vec::new();
    for (from, to) in blocked {
        match merged.last_mut() {
            Some(last) if from < last.1 - EPSILON => last.1 = last.1.max(to),
            _ => merged.push((from, to)),
        }
    }
    let inside = |shift: f64| merged.iter().find(|(from, to)| shift > from + EPSILON && shift < to - EPSILON).copied();
    let wanted = if floor.is_finite() { wanted.max(floor) } else { wanted };
    let Some((from, to)) = inside(wanted) else { return wanted };
    let options = [from, to].into_iter().filter(|shift| *shift >= floor - EPSILON && inside(*shift).is_none());
    options.min_by(|a, b| (a - wanted).abs().total_cmp(&(b - wanted).abs())).unwrap_or(to)
}

/// The shift after snapping: the moving `edges` (where they are at shift zero) that come
/// within `tolerance` of a target or a `grid` line pull the shift there; the nearest pull wins
/// and grid lines pull less than real edges.
pub(in crate::studio) fn snap_shift(edges: &[f64], targets: &[f64], grid: f64, shift: f64, tolerance: f64) -> f64 {
    // Sorting is only worthwhile for a group. Keep input order as the tie
    // breaker between two equally close targets, including duplicate edges.
    let mut sorted = Vec::new();
    if edges.len() > 16 && targets.len() > 16 {
        sorted.extend(targets.iter().copied().enumerate());
        sorted.sort_by(|a, b| a.1.total_cmp(&b.1));
        sorted.dedup_by(|a, b| a.1 == b.1);
    }
    let mut best: Option<(f64, f64)> = None;
    let mut consider = |pull: f64, weight: f64| {
        if pull.abs() <= tolerance && best.is_none_or(|(_, score)| pull.abs() * weight < score) {
            best = Some((pull, pull.abs() * weight));
        }
    };
    for edge in edges {
        let at = edge + shift;
        if sorted.is_empty() {
            for target in targets {
                consider(target - at, 1.0);
            }
        } else {
            let next = sorted.partition_point(|&(_, target)| target < at);
            let neighbours = &sorted[next.saturating_sub(1)..(next + 1).min(sorted.len())];
            if let Some(&(_, target)) = neighbours.iter().min_by_key(|&&(i, target)| (egui::emath::OrderedFloat((target - at).abs()), i)) {
                consider(target - at, 1.0);
            }
        }
        if grid > 0.0 {
            consider((at / grid).round() * grid - at, 1.5);
        }
    }
    shift + best.map_or(0.0, |(pull, _)| pull)
}

/// Where an edge of `clip` may go when trimming (`end`: its right edge): as far as its
/// recording, the timeline and the neighbouring clips (`others` on its track) allow, keeping
/// at least [`MIN_CLIP`].
pub(in crate::studio) fn trim_limits(clip: &Clip, others: &[Span], end: bool) -> (f64, f64) {
    if end {
        let next = others.iter().filter(|(from, _)| *from >= clip.end() - EPSILON).map(|(from, _)| *from).fold(f64::INFINITY, f64::min);
        let recording = clip.start + (clip.duration - clip.source_in);
        (clip.start + MIN_CLIP, recording.min(next).min(crate::model::MAX_DURATION))
    } else {
        let previous = others.iter().filter(|(_, to)| *to <= clip.start + EPSILON).map(|(_, to)| *to).fold(0.0, f64::max);
        let recording = clip.start - clip.source_in;
        (recording.max(previous).max(0.0), clip.end() - MIN_CLIP)
    }
}

/// `clip` with its edges at `start` and `end`: what plays slides with the edges, and fades
/// shrink to fit (as [`FreeOp::TrimClip`] does).
pub(in crate::studio) fn trimmed(clip: &Clip, start: f64, end: f64) -> Clip {
    let mut next = clip.clone();
    next.source_in = clip.source_in + (start - clip.start);
    next.source_out = next.source_in + (end - start);
    next.start = start;
    let (length, total) = (next.length(), next.fade_in + next.fade_out);
    if total > length && total > 0.0 {
        next.fade_in *= length / total;
        next.fade_out *= length / total;
    }
    next
}

/// The fade a handle dragged to `at` (timeline seconds) sets: from the clip's start (fade in)
/// or to its end (fade out), never overlapping the other fade, in whole milliseconds.
pub(in crate::studio) fn fade_length(clip: &Clip, out: bool, at: f64) -> f64 {
    let room = (clip.length() - if out { clip.fade_in } else { clip.fade_out }).max(0.0);
    let value = if out { clip.end() - at } else { at - clip.start };
    ((value.clamp(0.0, room)) * 1000.0).floor() / 1000.0
}

/// The loudest clip gain in decibels, and the quietest above silence.
const TOP_DB: f32 = 12.0;
const BOTTOM_DB: f32 = -40.0;

/// Height of the gain line in a clip, 0 at the top: decibels from +12 at the top to silence
/// at the bottom, so that unity sits near the top, out of the way of the waveform.
pub(in crate::studio) fn gain_height(gain: f32) -> f32 {
    if gain <= 0.0001 {
        return 1.0;
    }
    ((TOP_DB - 20.0 * gain.log10()) / (TOP_DB - BOTTOM_DB)).clamp(0.0, 1.0)
}

/// The gain at a height of the gain line ([`gain_height`]), in steps of 0.1 dB.
pub(in crate::studio) fn gain_at(height: f32) -> f32 {
    if height >= 0.999 {
        return 0.0;
    }
    let db = ((TOP_DB - height.clamp(0.0, 1.0) * (TOP_DB - BOTTOM_DB)) * 10.0).round() / 10.0;
    10f32.powf(db / 20.0).min(MAX_GAIN)
}

/// A gain as decibels for people: `+3.5 dB`, `0 dB`, `−∞ dB`.
pub(in crate::studio) fn decibels(gain: f32) -> String {
    if gain <= 0.0001 {
        return "−∞ dB".into();
    }
    let db = 20.0 * gain.log10();
    if db.abs() < 0.05 { "0 dB".into() } else { format!("{}{:.1} dB", if db > 0.0 { "+" } else { "−" }, db.abs()) }
}

/// What part of a clip a gesture holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::studio) enum Grip {
    Body,
    Start,
    End,
    FadeIn,
    FadeOut,
    Gain,
}

/// A clip gesture under way.
#[derive(Clone, Debug)]
pub(in crate::studio) struct Gesture {
    pub grip: Grip,
    pub primary: String,
    /// The clips it changes, as they were when it began.
    pub clips: Vec<Clip>,
    /// Where the pointer began and is now: time and track index.
    pub from: (f64, usize),
    pub to: (f64, usize),
    /// The gain the pointer height sets (gain drags).
    pub gain: f32,
    /// Snapping is on (Alt turns it off while held).
    pub snap: bool,
    /// Ctrl held: the clips are copied instead of moved.
    pub copy: bool,
}

/// What the participant may do on the timeline right now, for [`plan`].
pub(in crate::studio) struct Rules<'a> {
    pub me: &'a str,
    pub moderator: bool,
    /// Track → who else records on it now.
    pub recorders: BTreeMap<String, String>,
    /// Snap targets in timeline seconds (other clips' edges, the playhead, zero).
    pub targets: Vec<f64>,
    /// Ruler step, for snapping to its marks.
    pub grid: f64,
    /// Snap distance in seconds.
    pub tolerance: f64,
}

/// What a gesture does: the clips as they would end up, the edit, and why it stops short of
/// the pointer, if it does (a locale key).
#[derive(Clone, Debug, PartialEq)]
pub(in crate::studio) struct Plan {
    pub clips: Vec<Clip>,
    pub op: Option<FreeOp>,
    pub note: Option<&'static str>,
}

/// Why `me` may not put clips on `track` (a locale key), if they may not.
fn placing_refused(scene: &Scene, track: &str, rules: &Rules) -> Option<&'static str> {
    let row = free::track(scene, track).filter(|row| row.deleted.is_none())?;
    if rules.recorders.contains_key(track) {
        return Some("free.trackRecording");
    }
    (!free::can_place_on(row, rules.me, rules.moderator)).then_some(if row.claimed_by.is_some() { "free.trackHeld" } else { "free.takeTrackFirst" })
}

/// Spans of the clips on `track` other than `skip`.
fn spans_on(scene: &Scene, track: &str, skip: &BTreeSet<&str>) -> Vec<Span> {
    free::clips_on(scene, track).filter(|clip| !skip.contains(clip.id.as_str())).map(|clip| (clip.start, clip.end())).collect()
}

/// Keep one span list per landing track instead of copying it for each moving
/// clip. Most drag positions fit and need no list of forbidden shifts at all.
fn group_shift(scene: &Scene, moving: &[(f64, f64, &str)], skip: &BTreeSet<&str>, wanted: f64) -> f64 {
    let mut occupied: BTreeMap<&str, Vec<Span>> = BTreeMap::new();
    for &(_, _, track) in moving {
        occupied.entry(track).or_default();
    }
    for clip in &scene.clips {
        if let Some(spans) = occupied.get_mut(clip.track.as_str())
            && !skip.contains(clip.id.as_str())
            && clip.length() > EPSILON
        {
            spans.push((clip.start, clip.end()));
        }
    }
    let shortest = moving.iter().map(|(_, length, _)| *length).fold(f64::INFINITY, f64::min);
    for spans in occupied.values_mut() {
        spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        // Only close gaps whose forbidden shifts would overlap for *every*
        // moving length. Leave exact fits and near-EPSILON cases to free_shift.
        spans.dedup_by(|next, previous| {
            if next.0 - previous.1 < shortest - 2.0 * EPSILON {
                previous.1 = previous.1.max(next.1);
                true
            } else {
                false
            }
        });
    }
    let floor = moving.iter().map(|(start, ..)| -start).fold(f64::NEG_INFINITY, f64::max);
    let wanted = wanted.max(floor);
    let rows: Vec<_> = moving.iter().map(|&(start, length, track)| (start, length, occupied[track].as_slice())).collect();
    if rows.iter().all(|&(start, length, spans)| {
        let next = spans.partition_point(|&(_, end)| end - start - EPSILON <= wanted);
        spans.get(next).is_none_or(|&(from, _)| from - start - length >= wanted)
    }) {
        return wanted;
    }
    // Each moving clip produces a sorted list of forbidden shifts. Find just
    // the connected interval around the pointer without storing every pair.
    // Two intervals join iff the later start is below the earlier end - EPSILON.
    use egui::emath::OrderedFloat;
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;
    let mut earlier = BinaryHeap::new();
    let mut later = BinaryHeap::new();
    for (row, &(start, length, spans)) in rows.iter().enumerate() {
        let before = spans.partition_point(|&(from, _)| from - start - length < wanted);
        if before > 0 {
            earlier.push((OrderedFloat(spans[before - 1].1 - start), row, before - 1));
        }
        let after = spans.partition_point(|&(_, to)| to - start - EPSILON <= wanted);
        if let Some(&(from, _)) = spans.get(after) {
            later.push(Reverse((OrderedFloat(from - start - length), row, after)));
        }
    }
    let Some(&(OrderedFloat(mut right), ..)) = earlier.peek() else { return wanted };
    let mut left = wanted;
    while let Some((OrderedFloat(to), row, i)) = earlier.pop() {
        if left >= to - EPSILON {
            break;
        }
        let (start, length, spans) = rows[row];
        left = left.min(spans[i].0 - start - length);
        if i > 0 {
            earlier.push((OrderedFloat(spans[i - 1].1 - start), row, i - 1));
        }
    }
    if wanted <= left + EPSILON {
        return wanted;
    }
    while let Some(Reverse((OrderedFloat(from), row, i))) = later.pop() {
        if from >= right - EPSILON {
            break;
        }
        let (start, length, spans) = rows[row];
        right = right.max(spans[i].1 - start);
        if let Some(&(next, _)) = spans.get(i + 1) {
            later.push(Reverse((OrderedFloat(next - start - length), row, i + 1)));
        }
    }
    if left >= floor - EPSILON && wanted - left <= right - wanted { left } else { right }
}

/// Turns a gesture into the clips it shows and the edit it makes on release. `order` is the
/// tracks on the timeline, top to bottom.
pub(in crate::studio) fn plan(scene: &Scene, order: &[String], gesture: &Gesture, rules: &Rules) -> Plan {
    let mut note = None;
    let delta = gesture.to.0 - gesture.from.0;
    match gesture.grip {
        Grip::Body => {
            let rows = gesture.to.1 as isize - gesture.from.1 as isize;
            let landing: Option<Vec<String>> = gesture
                .clips
                .iter()
                .map(|clip| {
                    let index = order.iter().position(|track| *track == clip.track)? as isize + rows;
                    order.get(usize::try_from(index).ok()?).cloned()
                })
                .collect();
            let tracks = match landing {
                _ if rows == 0 => None,
                Some(tracks) => match tracks.iter().find_map(|track| placing_refused(scene, track, rules)) {
                    Some(why) => {
                        note = Some(why);
                        None
                    }
                    None => Some(tracks),
                },
                None => {
                    note = Some("free.noTrackThere");
                    None
                }
            };
            let tracks = tracks.unwrap_or_else(|| gesture.clips.iter().map(|clip| clip.track.clone()).collect());
            let wanted = if gesture.snap {
                let edges: Vec<f64> = gesture.clips.iter().flat_map(|clip| [clip.start, clip.end()]).collect();
                snap_shift(&edges, &rules.targets, rules.grid, delta, rules.tolerance)
            } else {
                delta
            };
            // Copies leave their originals where they are.
            let skip: BTreeSet<&str> = if gesture.copy { BTreeSet::new() } else { gesture.clips.iter().map(|clip| clip.id.as_str()).collect() };
            let moving: Vec<_> = gesture
                .clips
                .iter()
                .zip(&tracks)
                .map(|(clip, track)| (clip.start, clip.length(), track.as_str()))
                .collect();
            let shift = group_shift(scene, &moving, &skip, wanted);
            if (shift - wanted).abs() > rules.tolerance.max(EPSILON) {
                let at_zero = moving.iter().any(|(start, ..)| (start + shift).abs() <= EPSILON);
                note = note.or(Some(if at_zero && wanted < shift { "free.timelineEdge" } else { "free.gapOnly" }));
            }
            let clips: Vec<Clip> = gesture
                .clips
                .iter()
                .zip(&tracks)
                .map(|(clip, track)| Clip { start: ((clip.start + shift) * 1e6).round() / 1e6, track: track.clone(), ..clip.clone() })
                .collect();
            let moved = clips.iter().zip(&gesture.clips).any(|(next, clip)| next.track != clip.track || (next.start - clip.start).abs() > EPSILON);
            let op = moved.then(|| {
                if gesture.copy {
                    FreeOp::PasteClips(clips.iter().map(|clip| Clip { id: String::new(), upload_id: None, ..clip.clone() }).collect())
                } else {
                    FreeOp::MoveClips(clips.iter().map(|clip| ClipMove { clip: clip.id.clone(), track: clip.track.clone(), start: clip.start }).collect())
                }
            });
            Plan { clips, op, note }
        }
        Grip::Start | Grip::End => {
            let Some(clip) = gesture.clips.iter().find(|clip| clip.id == gesture.primary) else {
                return Plan { clips: Vec::new(), op: None, note: None };
            };
            let end = gesture.grip == Grip::End;
            let skip = BTreeSet::from([clip.id.as_str()]);
            let (low, high) = trim_limits(clip, &spans_on(scene, &clip.track, &skip), end);
            let mut edge = if end { clip.end() } else { clip.start } + delta;
            if gesture.snap {
                edge += snap_shift(&[edge], &rules.targets, rules.grid, 0.0, rules.tolerance);
            }
            let clamped = edge.clamp(low, high.max(low));
            if (clamped - edge).abs() > rules.tolerance.max(EPSILON) {
                let recording = if end { clip.start + clip.duration - clip.source_in } else { clip.start - clip.source_in };
                note = Some(if (end && edge < low) || (!end && edge > high) {
                    "free.shortestClip"
                } else if (clamped - recording).abs() < EPSILON {
                    "free.recordingEnds"
                } else if clamped <= EPSILON || clamped >= crate::model::MAX_DURATION - EPSILON {
                    "free.timelineEdge"
                } else {
                    "free.gapOnly"
                });
            }
            let (start, stop) = if end { (clip.start, clamped) } else { (clamped, clip.end()) };
            let next = trimmed(clip, start, stop);
            let changed = (start - clip.start).abs() > EPSILON || (stop - clip.end()).abs() > EPSILON;
            let op = changed.then(|| FreeOp::TrimClip { clip: clip.id.clone(), start, end: stop });
            Plan { clips: vec![next], op, note }
        }
        Grip::FadeIn | Grip::FadeOut => {
            let Some(clip) = gesture.clips.iter().find(|clip| clip.id == gesture.primary) else {
                return Plan { clips: Vec::new(), op: None, note: None };
            };
            let out = gesture.grip == Grip::FadeOut;
            let at = if out { clip.end() - clip.fade_out } else { clip.start + clip.fade_in } + delta;
            let value = fade_length(clip, out, at);
            let mut next = clip.clone();
            if out {
                next.fade_out = value;
            } else {
                next.fade_in = value;
            }
            let changed = (next.fade_in - clip.fade_in).abs() > EPSILON || (next.fade_out - clip.fade_out).abs() > EPSILON;
            let op = changed.then(|| FreeOp::ClipFades { clip: clip.id.clone(), fade_in: next.fade_in, fade_out: next.fade_out });
            Plan { clips: vec![next], op, note }
        }
        Grip::Gain => {
            let gain = gesture.gain.clamp(0.0, MAX_GAIN);
            let clips: Vec<Clip> = gesture.clips.iter().map(|clip| Clip { gain, ..clip.clone() }).collect();
            let changed = gesture.clips.iter().any(|clip| (clip.gain - gain).abs() > 1e-4);
            let op = changed.then(|| FreeOp::ClipGain { clips: clips.iter().map(|clip| clip.id.clone()).collect(), gain });
            Plan { clips, op, note }
        }
    }
}

/// Where copies of `clips` go when pasted at `at` on `track` (the topmost copied track lands
/// there, the others keep their distance below it): the nearest place from there where they
/// overlap nothing. `None` (with the reason) when a track is missing or not yours.
pub(in crate::studio) fn paste_plan(scene: &Scene, order: &[String], clips: &[Clip], track: &str, at: f64, rules: &Rules) -> Result<Vec<Clip>, &'static str> {
    let first = clips.iter().map(|clip| clip.start).fold(f64::INFINITY, f64::min);
    let top = clips.iter().filter_map(|clip| order.iter().position(|row| *row == clip.track)).min().unwrap_or(0);
    let base = order.iter().position(|row| row == track).ok_or("free.noTrackThere")?;
    let mut copies = Vec::new();
    for clip in clips {
        let offset = order.iter().position(|row| *row == clip.track).map_or(0, |index| index - top);
        let target = order.get(base + offset).ok_or("free.noTrackThere")?;
        if let Some(why) = placing_refused(scene, target, rules) {
            return Err(why);
        }
        copies.push(Clip { id: String::new(), upload_id: None, track: target.clone(), start: clip.start - first + at, ..clip.clone() });
    }
    let moving: Vec<_> = copies.iter().map(|copy| (copy.start, copy.length(), copy.track.as_str())).collect();
    // Copies that land on one track keep their own distances, so they never overlap each other.
    let shift = group_shift(scene, &moving, &BTreeSet::new(), 0.0);
    for copy in &mut copies {
        copy.start = ((copy.start + shift) * 1e6).round() / 1e6;
    }
    Ok(copies)
}

/// Something on the timeline under the pointer.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::studio) enum Hit {
    Clip(String, Grip),
    /// Empty space on a track.
    Lane(String),
    Caption(u64),
    None,
}

/// What a context menu was opened on, and at what time.
#[derive(Clone, Debug, PartialEq)]
enum MenuTarget {
    Clip(String, f64),
    Lane(String, f64),
}

/// Per-device state of the Free timeline.
#[derive(Default)]
pub(in crate::studio) struct FreeView {
    index: std::cell::RefCell<Option<std::rc::Rc<FreeIndex>>>,
    /// Selected clips.
    pub clips: BTreeSet<String>,
    /// The track in focus: highlighted, shown by the inspector when no clip is selected,
    /// and where pasting goes.
    pub track: Option<String>,
    pub gesture: Option<Gesture>,
    /// Rubber-band selection: its start (time, height in the content) and whether it adds
    /// to the selection.
    band: Option<(f64, f32, bool)>,
    menu: Option<MenuTarget>,
    /// Other participants' recordings and when this studio first saw each, to grow them.
    pub recordings: BTreeMap<String, (FreeRecording, Instant)>,
    /// A gain being set with Alt+wheel: the clips, the gain, and when the wheel last moved.
    pub wheel_gain: Option<(Vec<String>, f32, Instant)>,
    /// Track volume or pan being dragged: track, volume, pan.
    pub mix_draft: Option<(String, f32, f32)>,
    /// Clip gain being dragged in the inspector.
    pub gain_draft: Option<(Vec<String>, f32)>,
    /// The clip played alone last.
    pub audition: Option<String>,
    /// Where the clips and tracks were drawn last, on screen.
    pub drawn: Vec<(String, Rect)>,
    /// The clip the last press was on when that press itself moved it, and how far.
    pub pressed: Option<(String, Vec2)>,
    pub lanes: Vec<(String, Rect)>,
}

/// Scene-relative indices of clips on the timeline. Trash stays in the document
/// but is excluded from selection, painting and the content end.
pub(in crate::studio) struct FreeIndex {
    generation: u64,
    pub end: f64,
    pub rows: Vec<Vec<usize>>,
    pub by_id: BTreeMap<String, usize>,
}

/// Rows of the Free timeline this frame, in screen coordinates.
struct Rows {
    origin: f32,
    zoom: f32,
    /// Track id, top and height.
    rows: Vec<(String, f32, f32)>,
    captions: Option<Rect>,
    area: Rect,
}

impl Rows {
    fn x(&self, time: f64) -> f32 {
        self.origin + time as f32 * self.zoom
    }
    fn time(&self, x: f32) -> f64 {
        f64::from((x - self.origin) / self.zoom).max(0.0)
    }
    fn row_at(&self, y: f32) -> Option<usize> {
        self.rows.iter().position(|(_, top, height)| y >= *top && y < top + height)
    }
    fn clip_rect(&self, row: usize, clip: &Clip) -> Rect {
        let (_, top, height) = self.rows[row];
        let left = self.x(clip.start);
        let right = self.x(clip.end()).max(left + 3.0);
        Rect::from_min_max(Pos2::new(left, top + INSET), Pos2::new(right, top + height - INSET))
    }
}

/// What a click, drag or menu on the Free timeline asks for, carried out after drawing.
enum Do {
    Edit(FreeOp),
    /// Select a clip: alone, toggled (Ctrl) or added (Shift).
    Select(String, bool, bool),
    Band(Vec<String>, bool),
    Clear,
    Focus(String),
    Seek(f64),
    Audition(String),
    Record(String),
    /// Record on a track from a time.
    RecordAt(String, f64),
    StopRecording,
    Effects(String),
    Rename(String),
    Trash(String),
    AddTrack,
    Split(f64, Vec<String>),
    Copy,
    Cut,
    Paste(String, f64),
    Delete(bool),
    ExportClip(String),
    Toast(&'static str),
    Timeline(Action),
}

impl Studio {
    /// All document replacements advance scene_generation, including changes to
    /// track effects, presets and the trash. Video and recording clocks stay live.
    pub(in crate::studio) fn free_index(&self) -> std::rc::Rc<FreeIndex> {
        let mut slot = self.free_view.index.borrow_mut();
        if let Some(index) = slot.as_ref().filter(|index| index.generation == self.scene_generation) {
            return index.clone();
        }
        let tracks: BTreeMap<&str, usize> = free::live_tracks(&self.scene)
            .enumerate()
            .map(|(row, track)| (track.id.as_str(), row))
            .collect();
        let mut rows = vec![Vec::new(); tracks.len()];
        let mut by_id = BTreeMap::new();
        for (i, clip) in self.scene.clips.iter().enumerate() {
            if let Some(&row) = tracks.get(clip.track.as_str()) {
                rows[row].push(i);
                by_id.insert(clip.id.clone(), i);
            }
        }
        let index = std::rc::Rc::new(FreeIndex {
            generation: self.scene_generation,
            end: free::content_end(&self.scene),
            rows,
            by_id,
        });
        *slot = Some(index.clone());
        index
    }

    /// The tracks on the timeline, top to bottom.
    pub(in crate::studio) fn track_ids(&self) -> Vec<String> {
        free::live_tracks(&self.scene).map(|track| track.id.clone()).collect()
    }

    /// Who records on `track` now: this participant or someone else in the room.
    pub(in crate::studio) fn track_recorder(&self, track: &str) -> Option<String> {
        if self.recording.as_ref().and_then(|recording| recording.free.as_deref()) == Some(track) {
            return Some(self.prefs.name.clone());
        }
        self.free_view.recordings.iter().find(|(_, (mark, _))| mark.track == track).map(|(name, _)| name.clone())
    }

    /// Who else is changing `clip` now (their edit lease).
    pub(in crate::studio) fn clip_lease(&self, clip: &str) -> Option<&str> {
        self.remote_presence.iter().find(|(_, presence)| presence.clips.iter().any(|id| id == clip)).map(|(name, _)| name.as_str())
    }

    /// Whether this participant may change `clip` now.
    pub(in crate::studio) fn can_edit_clip(&self, clip: &Clip) -> bool {
        self.recording.is_none() && free::can_edit_clip(&self.scene, clip, &self.prefs.name, self.can_moderate()) && self.clip_lease(&clip.id).is_none()
    }

    /// Why this participant may not change `clip` (a locale key), if they may not.
    pub(in crate::studio) fn clip_refusal(&self, clip: &Clip) -> Option<&'static str> {
        if self.clip_lease(&clip.id).is_some() {
            return Some("free.clipLocked");
        }
        if self.recording.is_some() {
            return Some("free.stopFirst");
        }
        if free::can_edit_clip(&self.scene, clip, &self.prefs.name, self.can_moderate()) {
            return None;
        }
        Some(if clip.recorded_by != self.prefs.name { "free.notYours" } else { "free.takeTrackFirst" })
    }

    pub(in crate::studio) fn free_rules(&self, skip: &BTreeSet<String>, tolerance: f64) -> Rules<'_> {
        let mut targets: Vec<f64> = free::live_clips(&self.scene)
            .filter(|clip| !skip.contains(&clip.id))
            .flat_map(|clip| [clip.start, clip.end()])
            .collect();
        targets.push(self.transport.position);
        targets.push(0.0);
        let recorders = free::live_tracks(&self.scene)
            .filter_map(|track| self.track_recorder(&track.id).filter(|name| *name != self.prefs.name).map(|name| (track.id.clone(), name)))
            .collect();
        Rules { me: &self.prefs.name, moderator: self.can_moderate(), recorders, targets, grid: ruler_step(self.prefs.zoom, self.timeline_seconds()), tolerance }
    }

    /// Applies one Free edit, reporting a refusal. Returns whether it was applied (or sent).
    pub(in crate::studio) fn free_edit(&mut self, op: FreeOp) -> bool {
        match self.apply_edit(Edit::Free(op)) {
            Ok(()) => true,
            Err(error) => {
                self.failure(error);
                false
            }
        }
    }

    /// Selected clips in time order, as they are now or, for a guest, will be once the host
    /// has taken the edits on their way.
    pub(in crate::studio) fn selected_clips(&self) -> Vec<Clip> {
        self.newest_clips(&self.free_view.clips)
    }

    /// The track new clips go to: the one in focus, else the one this participant holds,
    /// else the first one they may place on.
    pub(in crate::studio) fn target_track(&self) -> Option<String> {
        let me = &self.prefs.name;
        let usable = |id: &str| free::track(&self.scene, id).is_some_and(|track| free::can_place_on(track, me, self.can_moderate()));
        self.free_view
            .track
            .clone()
            .filter(|id| usable(id))
            .or_else(|| free::held_track(&self.scene, me).map(|track| track.id.clone()))
            .or_else(|| free::live_tracks(&self.scene).find(|track| usable(&track.id)).map(|track| track.id.clone()))
    }

    /// Drop stale selection and gain changes before the next keyboard command,
    /// including when the timeline is hidden or too small to draw.
    pub(in crate::studio) fn reconcile_free_selection(&mut self) {
        if !self.free_view.clips.is_empty() || self.free_view.wheel_gain.is_some() || self.free_view.gain_draft.is_some() {
            let index = self.free_index();
            self.free_view.clips.retain(|id| index.by_id.contains_key(id));
            if self.free_view.wheel_gain.as_ref().is_some_and(|(ids, ..)| ids.iter().any(|id| !index.by_id.contains_key(id))) {
                self.free_view.wheel_gain = None;
            }
            if self.free_view.gain_draft.as_ref().is_some_and(|(ids, _)| ids.iter().any(|id| !index.by_id.contains_key(id))) {
                self.free_view.gain_draft = None;
            }
        }
        if self.free_view.track.as_ref().is_some_and(|id| free::track(&self.scene, id).is_none_or(|track| track.deleted.is_some())) {
            self.free_view.track = None;
        }
        self.update_clip_leases();
    }

    fn update_clip_leases(&mut self) {
        // The edit lease covers what this participant is changing right now.
        let mut leases: Vec<String> = Vec::new();
        if let Some(gesture) = &self.free_view.gesture {
            leases.extend(gesture.clips.iter().map(|clip| clip.id.clone()));
        }
        if let Some((ids, ..)) = &self.free_view.wheel_gain {
            leases.extend(ids.iter().cloned());
        }
        if let Some((ids, _)) = &self.free_view.gain_draft {
            leases.extend(ids.iter().cloned());
        }
        leases.sort();
        leases.dedup();
        self.free_leases = leases;
    }

    /// The Free timeline toolbar: undo and redo, track and clip tools, snapping, and what the
    /// scene holds.
    pub(super) fn free_toolbar(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        ui.spacing_mut().item_spacing.x = 8.0;
        egui::Frame::new()
            .fill(palette.panel)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(99)
            .inner_margin(egui::Margin::symmetric(10, 5))
            .show(ui, |ui| {
                ui.label(RichText::new(format!("🎙 {}", lang.tr("free.mode"))).font(semibold(12.0)).color(palette.accent_text))
                    .on_hover_text(lang.tr("free.modeHelp"));
            });
        let idle = self.recording.is_none();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if ui
                .add_enabled(idle && self.can_undo(false), CssButton::new(Kind::Icon, "↶").padding(8.0, 3.0).hint(lang.tr("editor.undoTitle")))
                .clicked()
            {
                self.undo_edit(false);
            }
            if ui
                .add_enabled(idle && self.can_undo(true), CssButton::new(Kind::Icon, "↷").padding(8.0, 3.0).hint(lang.tr("undo.redoTitle")))
                .clicked()
            {
                self.undo_edit(true);
            }
        });
        let selected = self.selected_clips();
        let editable = !selected.is_empty() && selected.iter().all(|clip| self.can_edit_clip(clip));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if ui
                .add_enabled(idle && self.scene.tracks.len() < free::MAX_TRACKS, CssButton::new(Kind::Icon, lang.tr("free.addTrack")).hint(lang.tr("free.addTrackHint")))
                .clicked()
            {
                self.add_free_track();
            }
            let at = self.transport.position;
            if ui
                .add_enabled(idle, CssButton::new(Kind::Icon, lang.tr("free.split")).hint(format!("{} (S)", lang.tr("free.splitHint"))))
                .clicked()
            {
                self.free_split(at, None);
            }
            if ui
                .add_enabled(editable, CssButton::new(Kind::Icon, lang.tr("free.delete")).hint(format!("{} (Delete)\n{} (Shift+Delete)", lang.tr("free.delete"), lang.tr("free.ripple"))))
                .clicked()
            {
                let ripple = ui.input(|input| input.modifiers.shift);
                self.free_delete(ripple);
            }
            let snap = self.prefs.free_snap;
            let mut button = CssButton::new(Kind::Icon, lang.tr("free.snap")).selected(snap).hint(lang.tr("free.snapHint"));
            if snap {
                button = button.color(palette.accent_text);
            }
            if ui.add(button).clicked() {
                self.prefs.free_snap = !snap;
                let _ = self.save_prefs();
            }
        });
        let tracks = free::live_tracks(&self.scene).count();
        let trashed = free::trashed_tracks(&self.scene).count();
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if trashed > 0
                && ui
                    .add(CssButton::new(Kind::Host, lang.tf("trash.button", &[("n", &trashed)])).hint(lang.tr("free.trashHint")))
                    .clicked()
            {
                self.window = Window::Trash;
            }
            let index = self.free_index();
            let summary = lang.tf(
                "free.summary",
                &[("clips", &index.by_id.len()), ("tracks", &tracks), ("length", &viewer::short_clock(index.end))],
            );
            ui.add(egui::Label::new(RichText::new(summary).size(12.0).color(palette.secondary)).truncate());
        });
    }

    /// Adds a track this participant holds at once, and focuses it.
    pub(in crate::studio) fn add_free_track(&mut self) {
        let id = free::new_id();
        let name = free::next_track_name(&self.scene, self.prefs.locale.tr("free.track"));
        if self.free_edit(FreeOp::AddTrack { id: id.clone(), name, claim: true }) {
            self.free_view.track = Some(id);
            self.free_view.clips.clear();
        }
    }

    /// The Free timeline body: tracks with their headers, clips, live recordings and the
    /// gestures on them.
    pub(super) fn free_body(&mut self, ui: &mut Ui, container: Rect) {
        self.update_clip_leases();
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let label_w = self.prefs.layout.role_column(container.width());
        if self.tl.fit {
            self.prefs.zoom = self.fit_zoom(container);
        } else {
            self.prefs.zoom = self.prefs.zoom.clamp(self.zoom_floor(container), ZOOM_MAX);
        }
        let seconds = self.timeline_seconds();
        let duration = self.duration();
        let idle = self.recording.is_none();
        let has_backing = self.scene.backing_audio().is_some();
        let audio_rows: Vec<(&str, &str)> = if !self.tl.audio_open {
            Vec::new()
        } else if has_backing {
            vec![("original", "studio.original"), ("backing", "studio.backing"), ("dub", "studio.dub")]
        } else {
            vec![("original", "studio.backing"), ("dub", "studio.dub")]
        };
        let audio_h = AUDIO_HEADER + if self.tl.audio_open { AUDIO_SOURCES + audio_rows.len() as f32 * AUDIO_ROW } else { 0.0 };
        let captions_h = if self.scene.lines.is_empty() { 0.0 } else { CAPTIONS };
        let track_h = self.prefs.track_height.clamp(*TRACK_RANGE.start(), *TRACK_RANGE.end());
        let tracks: Vec<FreeTrack> = free::live_tracks(&self.scene).cloned().collect();
        let order: Vec<String> = tracks.iter().map(|track| track.id.clone()).collect();
        let cursor = audio_h + captions_h + tracks.len() as f32 * track_h;
        let add_row = self.scene.tracks.len() < free::MAX_TRACKS;
        let content_h = RULER + cursor + if add_row { ADD_ROW } else { 0.0 } + 40.0;
        let view = Rect::from_min_max(container.min, container.max - Vec2::splat(SCROLLBAR));
        let max_y = (content_h - view.height()).max(0.0);

        // The playhead stays in view while playing or recording.
        let moving = self.recording.is_some() || self.transport.playback.as_ref().is_some_and(|playback| playback.update_position);
        if moving {
            let at = label_w + self.transport.position as f32 * self.prefs.zoom;
            if at > self.tl.scroll.x + view.width() - 200.0 {
                self.tl.scroll.x = at - 300.0;
            } else if at < self.tl.scroll.x + label_w {
                self.tl.scroll.x = (at - label_w - 40.0).max(0.0);
            }
        }

        // Wheel: Ctrl zooms, Shift scrolls sideways, Alt sets a clip's gain (over a clip) or
        // the track height.
        let mut wheel_gain: Option<(String, f32)> = None;
        if ui.rect_contains_pointer(container) {
            let (delta, factor, shift, alt, pointer, raw) = ui.input(|input| {
                let raw: f32 = input
                    .raw
                    .events
                    .iter()
                    .filter_map(|event| match event {
                        egui::Event::MouseWheel { delta, .. } => Some(delta.y + delta.x),
                        _ => None,
                    })
                    .sum();
                (input.smooth_scroll_delta, input.zoom_delta(), input.modifiers.shift, input.modifiers.alt, input.pointer.hover_pos(), raw)
            });
            if alt {
                if raw != 0.0 {
                    let over = pointer.and_then(|pointer| {
                        let layout = self.free_layout(view, label_w, audio_h, captions_h, track_h, &order);
                        match self.free_hit(&layout, pointer) {
                            Hit::Clip(id, _) => Some(id),
                            _ => None,
                        }
                    });
                    match over {
                        Some(id) => wheel_gain = Some((id, raw.signum())),
                        None => {
                            let next = (self.prefs.track_height + 6.0_f32.copysign(raw)).clamp(*TRACK_RANGE.start(), *TRACK_RANGE.end());
                            if next != self.prefs.track_height {
                                self.prefs.track_height = next;
                                self.save_prefs_later();
                            }
                        }
                    }
                }
            } else if factor != 1.0 {
                if let Some(pointer) = pointer {
                    let factor = timeline_zoom_factor(factor);
                    self.set_zoom(container, self.prefs.zoom * factor, pointer.x - container.left(), None);
                    self.save_prefs_later();
                }
            } else if delta != Vec2::ZERO {
                if shift {
                    self.tl.scroll.x -= delta.y + delta.x;
                } else {
                    self.tl.scroll.x -= delta.x;
                    self.tl.scroll.y -= delta.y;
                }
            }
        }
        if let Some((id, direction)) = wheel_gain {
            self.wheel_gain(&id, direction);
        }
        let content_w = label_w + ((seconds + TAIL) as f32 * self.prefs.zoom).max(1.0);
        let max_x = (content_w - view.width()).max(0.0);
        self.tl.scroll.x = self.tl.scroll.x.clamp(0.0, max_x);
        self.tl.scroll.y = self.tl.scroll.y.clamp(0.0, max_y);
        let zoom = self.prefs.zoom;
        let scroll = self.tl.scroll;

        let painter = ui.painter_at(container);
        painter.rect_filled(container, 0, palette.panel);
        let origin = view.left() + label_w - scroll.x;
        let body_top = view.top() + RULER;
        let row_y = |top: f32| body_top + top - scroll.y;
        let tracks_area = Rect::from_min_max(Pos2::new(view.left() + label_w, body_top), view.max);
        let label_area = Rect::from_min_max(Pos2::new(view.left(), body_top), Pos2::new(view.left() + label_w, view.bottom()));
        let layout = self.free_layout(view, label_w, audio_h, captions_h, track_h, &order);
        let mut actions: Vec<Do> = Vec::new();
        let tracks_painter = painter.with_clip_rect(tracks_area);

        // Track backgrounds; the focused track is tinted.
        let lanes_clip = Rect::from_min_max(Pos2::new(view.left(), body_top), view.max);
        for (index, (id, top, height)) in layout.rows.iter().enumerate() {
            let band = Rect::from_min_size(Pos2::new(view.left(), *top), Vec2::new(view.width(), *height));
            if band.bottom() < body_top || band.top() > view.bottom() {
                continue;
            }
            let focused = self.free_view.track.as_deref() == Some(id.as_str());
            let fill = if focused { mix(palette.accent, palette.panel, 0.07) } else if index % 2 == 1 { palette.track_even } else { palette.panel };
            painter.with_clip_rect(lanes_clip).rect_filled(band, 0, fill);
            painter.with_clip_rect(lanes_clip).hline(band.x_range(), band.bottom() - 0.5, Stroke::new(1.0, palette.border));
        }
        // Past the end of the video.
        if let Some(info) = self.info
            && info.duration > 0.0
            && !layout.rows.is_empty()
        {
            let top = layout.rows.first().map_or(body_top, |row| row.1);
            let bottom = layout.rows.last().map_or(body_top, |row| row.1 + row.2);
            let outside = Rect::from_min_max(Pos2::new(layout.x(info.duration), top), Pos2::new(view.right(), bottom));
            if outside.width() > 0.0 {
                hatch(&tracks_painter, outside);
                tracks_painter.vline(outside.left(), outside.y_range(), Stroke::new(2.0, palette.warning));
            }
        }
        // Range selection.
        if let Some((from, to)) = self.transport.range {
            let overlay = Rect::from_min_max(Pos2::new(layout.x(from), body_top), Pos2::new(layout.x(to), view.bottom()));
            tracks_painter.rect_filled(overlay, 0, palette.accent_soft);
            tracks_painter.vline(overlay.left(), overlay.y_range(), Stroke::new(2.0, palette.accent));
            tracks_painter.vline(overlay.right(), overlay.y_range(), Stroke::new(2.0, palette.accent));
        }

        let body = ui.interact(tracks_area, ui.scope_id().with("free-body"), Sense::click_and_drag());

        // Captions to read along.
        if let Some(lane) = layout.captions {
            self.caption_lane(&tracks_painter, lane, &layout);
        }

        // Clips, with the waveforms they need.
        let hover = body.hover_pos().filter(|_| self.free_view.gesture.is_none() && self.free_view.band.is_none());
        let hovered = hover.map(|pointer| self.free_hit(&layout, pointer)).unwrap_or(Hit::None);
        let planned = self.free_view.gesture.clone().map(|gesture| {
            let skip = gesture.clips.iter().map(|clip| clip.id.clone()).collect();
            let rules = self.free_rules(&skip, f64::from(SNAP / zoom));
            (gesture.clone(), plan(&self.scene, &order, &gesture, &rules))
        });
        let moving: BTreeSet<String> = planned
            .as_ref()
            .filter(|(gesture, _)| !gesture.copy)
            .map(|(_, plan)| plan.clips.iter().map(|clip| clip.id.clone()).collect())
            .unwrap_or_default();
        let mut wanted = Vec::new();
        let mut drawn = Vec::new();
        let index = self.free_index();
        for (row, track) in tracks.iter().enumerate() {
            let (_, top, height) = layout.rows[row];
            if top > view.bottom() || top + height < body_top {
                continue;
            }
            // An empty track says how to fill it.
            if index.rows[row].is_empty() && self.track_recorder(&track.id).is_none() {
                let hint = if track.claimed_by.as_deref().is_none_or(|holder| holder == self.prefs.name) { "free.emptyTrack" } else { "free.emptyHeld" };
                tracks_painter.text(
                    Pos2::new(tracks_area.left() + 14.0, top + height / 2.0),
                    Align2::LEFT_CENTER,
                    lang.tr(hint),
                    FontId::proportional(12.0),
                    palette.muted,
                );
            }
            for &i in &index.rows[row] {
                let clip = &self.scene.clips[i];
                let rect = layout.clip_rect(row, clip);
                if !rect.intersects(tracks_area) || moving.contains(&clip.id) {
                    continue;
                }
                if self.wave_state(&clip.asset).is_none() {
                    wanted.push(clip.asset.clone());
                }
                let grip = match &hovered {
                    Hit::Clip(id, grip) if *id == clip.id => Some(*grip),
                    _ => None,
                };
                self.draw_free_clip(&tracks_painter, rect, clip, track, grip, false);
                drawn.push((clip.id.clone(), rect));
            }
        }
        // A press ends the edit of a number in the inspector. That may just have moved the clip
        // from under the pointer, which still takes hold of the clip it was seen on.
        if let Some(press) = ui.input(|input| input.pointer.primary_pressed().then(|| input.pointer.press_origin()).flatten()) {
            let seen = self.free_view.drawn.iter().find(|(_, rect)| rect.contains(press));
            self.free_view.pressed = seen.and_then(|(id, old)| {
                let (_, now) = drawn.iter().find(|(clip, rect)| clip == id && rect != old)?;
                Some((id.clone(), now.min - old.min))
            });
        }
        self.free_view.drawn = drawn;
        self.free_view.lanes = layout.rows.iter().map(|(id, top, height)| (id.clone(), Rect::from_min_size(Pos2::new(tracks_area.left(), *top), Vec2::new(tracks_area.width(), *height)))).collect();
        // Live recordings: this participant's and everyone else's, growing to their limit.
        self.live_regions(&tracks_painter, &layout);
        // The gesture's result, where it would land.
        if let Some((gesture, plan)) = &planned {
            for clip in &plan.clips {
                let Some(row) = order.iter().position(|id| *id == clip.track) else { continue };
                let rect = layout.clip_rect(row, clip);
                if let Some(track) = tracks.get(row) {
                    self.draw_free_clip(&tracks_painter, rect, clip, track, Some(gesture.grip), true);
                }
                if gesture.grip == Grip::Body && gesture.to.1 != gesture.from.1 && plan.note.is_none() {
                    let band = Rect::from_min_size(Pos2::new(view.left() + label_w, layout.rows[row].1), Vec2::new(view.width(), layout.rows[row].2));
                    tracks_painter.rect_stroke(band, 0, Stroke::new(2.0, palette.accent), StrokeKind::Inside);
                }
            }
            // Where the pointer asks to go when it cannot: the reason next to it.
            if let Some(note) = plan.note
                && let Some(pointer) = ui.input(|input| input.pointer.hover_pos())
            {
                let text = lang.tr(note);
                let galley = tracks_painter.layout_no_wrap(text.to_owned(), semibold(11.0), palette.warning_text);
                let tip = Rect::from_min_size(pointer + Vec2::new(14.0, 14.0), galley.size() + Vec2::new(12.0, 6.0));
                tracks_painter.rect(tip, 5, palette.warning_soft, Stroke::new(1.0, palette.warning), StrokeKind::Inside);
                tracks_painter.galley(tip.min + Vec2::new(6.0, 3.0), galley, palette.warning_text);
            }
            // The edit as numbers: shift, new edges, fade or gain.
            if let Some(clip) = plan.clips.iter().find(|clip| clip.id == gesture.primary).or(plan.clips.first())
                && let Some(original) = gesture.clips.iter().find(|item| item.id == clip.id).or(gesture.clips.first())
                && let Some(row) = order.iter().position(|id| *id == clip.track)
            {
                let text = match gesture.grip {
                    Grip::Body => format!("{:+.2} s", clip.start - original.start),
                    Grip::Start | Grip::End => format!("{} · {:.2} s", super::range_clock(clip.start), clip.length()),
                    Grip::FadeIn => format!("{} {:.2} s", lang.tr("free.fadeIn"), clip.fade_in),
                    Grip::FadeOut => format!("{} {:.2} s", lang.tr("free.fadeOut"), clip.fade_out),
                    Grip::Gain => decibels(clip.gain),
                };
                let rect = layout.clip_rect(row, clip);
                let galley = tracks_painter.layout_no_wrap(text, bold(10.0), rgb(0xd1fae5));
                let pill = Rect::from_min_size(Pos2::new(rect.left() + 4.0, rect.bottom() - galley.size().y - 8.0), galley.size() + Vec2::new(10.0, 3.0));
                tracks_painter.rect_filled(pill, 4, rgb(0x065f46));
                tracks_painter.galley(pill.min + Vec2::new(5.0, 1.5), galley, rgb(0xd1fae5));
            }
        }
        for asset in wanted {
            self.wave(&asset);
        }

        // Gestures: a press on a clip part starts its gesture, elsewhere a rubber band.
        let (pointer, down, escape, modifiers) = ui.input(|input| (input.pointer.interact_pos(), input.pointer.primary_down(), input.key_pressed(egui::Key::Escape), input.modifiers));
        if body.drag_started_by(egui::PointerButton::Primary)
            && let Some(press) = ui.input(|input| input.pointer.press_origin())
        {
            let hit = match self.free_view.pressed.take() {
                Some((id, moved)) => match self.free_hit(&layout, press + moved) {
                    Hit::Clip(hit, grip) if hit == id => Hit::Clip(id, grip),
                    _ => Hit::Clip(id, Grip::Body),
                },
                None => self.free_hit(&layout, press),
            };
            match hit {
                Hit::Clip(id, grip) => self.begin_gesture(&id, grip, press, &layout, &order, modifiers, &mut actions),
                Hit::Lane(_) | Hit::None if self.free_view.gesture.is_none() => {
                    self.free_view.band = Some((layout.time(press.x), press.y - body_top + scroll.y, modifiers.shift || modifiers.command));
                }
                _ => {}
            }
        }
        if let Some(mut gesture) = self.free_view.gesture.clone() {
            if let Some(pointer) = pointer {
                let row = layout.row_at(pointer.y.clamp(layout.area.top(), layout.area.bottom() - 1.0)).unwrap_or(gesture.from.1);
                gesture.to = (layout.time(pointer.x), row);
                if gesture.grip == Grip::Gain
                    && let Some(clip) = gesture.clips.iter().find(|clip| clip.id == gesture.primary)
                    && let Some(row) = order.iter().position(|id| *id == clip.track)
                {
                    let rect = layout.clip_rect(row, clip);
                    gesture.gain = gain_at((pointer.y - rect.top()) / rect.height().max(1.0));
                }
                gesture.snap = self.prefs.free_snap && !modifiers.alt;
                gesture.copy = gesture.grip == Grip::Body && modifiers.command;
                ui.ctx().set_cursor_icon(match gesture.grip {
                    Grip::Body if gesture.copy => CursorIcon::Copy,
                    Grip::Body => CursorIcon::Grabbing,
                    Grip::Gain => CursorIcon::ResizeVertical,
                    _ => CursorIcon::ResizeHorizontal,
                });
                // Dragging past the visible part scrolls the timeline.
                if pointer.x > view.right() - 16.0 {
                    self.tl.scroll.x += 10.0;
                } else if pointer.x < view.left() + label_w + 16.0 {
                    self.tl.scroll.x -= 10.0;
                }
            }
            if escape || !idle {
                self.free_view.gesture = None;
            } else if down {
                self.free_view.gesture = Some(gesture);
            } else {
                self.free_view.gesture = None;
                let skip = gesture.clips.iter().map(|clip| clip.id.clone()).collect();
                let rules = self.free_rules(&skip, f64::from(SNAP / zoom));
                let plan = plan(&self.scene, &order, &gesture, &rules);
                match plan.op {
                    Some(op) => actions.push(Do::Edit(op)),
                    None if plan.note.is_some() && gesture.from != gesture.to => actions.push(Do::Toast(plan.note.unwrap_or_default())),
                    None => {}
                }
            }
        }
        // The rubber band selects every clip it touches.
        if let Some((start, top, add)) = self.free_view.band {
            if let Some(pointer) = pointer {
                let (now, y) = (layout.time(pointer.x), pointer.y - body_top + scroll.y);
                let screen = Rect::from_two_pos(Pos2::new(layout.x(start), body_top + top - scroll.y), pointer);
                tracks_painter.rect(screen, 2, palette.accent_soft, Stroke::new(1.0, palette.accent), StrokeKind::Inside);
                if !down {
                    let (from, to) = (start.min(now), start.max(now));
                    let (low, high) = (top.min(y), top.max(y));
                    let ids: Vec<String> = tracks
                        .iter()
                        .enumerate()
                        .filter(|(row, _)| {
                            let row_top = audio_h + captions_h + *row as f32 * track_h;
                            row_top + track_h > low && row_top < high
                        })
                        .flat_map(|(_, track)| free::clips_on(&self.scene, &track.id).filter(|clip| clip.end() > from && clip.start < to).map(|clip| clip.id.clone()).collect::<Vec<_>>())
                        .collect();
                    if (to - from) * f64::from(zoom) > 3.0 || (high - low) > 3.0 {
                        actions.push(Do::Band(ids, add));
                    }
                    self.free_view.band = None;
                }
            }
            if escape || !down && pointer.is_none() {
                self.free_view.band = None;
            }
        }
        // Clicks select, seek and focus; double clicks audition; right clicks open menus.
        if let Some(pointer) = body.interact_pointer_pos() {
            if body.double_clicked() {
                if let Hit::Clip(id, _) = self.free_hit(&layout, pointer) {
                    actions.push(Do::Audition(id));
                }
            } else if body.clicked() {
                match self.free_hit(&layout, pointer) {
                    Hit::Clip(id, _) => {
                        actions.push(Do::Select(id.clone(), modifiers.command, modifiers.shift));
                        if let Some(clip) = free::clip(&self.scene, &id) {
                            actions.push(Do::Focus(clip.track.clone()));
                        }
                    }
                    Hit::Lane(track) => {
                        if !modifiers.command && !modifiers.shift {
                            actions.push(Do::Clear);
                        }
                        actions.push(Do::Focus(track));
                    }
                    Hit::Caption(_) | Hit::None => {}
                }
                if !modifiers.command && !modifiers.shift && self.can_transport() {
                    actions.push(Do::Timeline(Action::Range(None)));
                    actions.push(Do::Seek(layout.time(pointer.x).min(duration)));
                }
            }
        }
        if body.secondary_clicked()
            && let Some(pointer) = body.interact_pointer_pos()
        {
            let at = layout.time(pointer.x);
            self.free_view.menu = match self.free_hit(&layout, pointer) {
                Hit::Clip(id, _) => {
                    if !self.free_view.clips.contains(&id) {
                        self.free_view.clips = BTreeSet::from([id.clone()]);
                    }
                    Some(MenuTarget::Clip(id, at))
                }
                Hit::Lane(track) => {
                    self.free_view.track = Some(track.clone());
                    Some(MenuTarget::Lane(track, at))
                }
                _ => None,
            };
        }
        body.context_menu(|ui| self.free_menu(ui, &mut actions));
        // Hover: cursors for what a press would grab, and the clip card.
        if let Hit::Clip(id, grip) = &hovered
            && let Some(clip) = free::clip(&self.scene, id).cloned()
        {
            let editable = self.can_edit_clip(&clip);
            ui.ctx().set_cursor_icon(match grip {
                _ if !editable => CursorIcon::Default,
                Grip::Body => CursorIcon::Grab,
                Grip::Gain => CursorIcon::ResizeVertical,
                _ => CursorIcon::ResizeHorizontal,
            });
            body.clone().on_hover_ui_at_pointer(|ui| self.free_clip_card(ui, &clip));
        }

        // Track headers (sticky on the left).
        let label_painter = painter.with_clip_rect(label_area);
        for (row, track) in tracks.iter().enumerate() {
            let (_, top, height) = layout.rows[row];
            let label = Rect::from_min_size(Pos2::new(view.left(), top), Vec2::new(label_w, height));
            if label.bottom() < body_top || label.top() > view.bottom() {
                continue;
            }
            label_painter.add(egui::Shape::Rect(
                egui::epaint::RectShape::filled(label.translate(Vec2::new(4.0, 0.0)), 0, Color32::from_black_alpha(89)).with_blur_width(10.0),
            ));
            label_painter.rect_filled(label, 0, palette.raised);
            label_painter.vline(label.right() - 0.5, label.y_range(), Stroke::new(1.0, palette.border_strong));
            label_painter.hline(label.x_range(), label.bottom() - 0.5, Stroke::new(1.0, palette.border));
            if self.free_view.track.as_deref() == Some(track.id.as_str()) {
                label_painter.rect_filled(Rect::from_min_size(label.min, Vec2::new(3.0, label.height())), 0, palette.accent);
            }
            if let Some(name) = self.track_recorder(&track.id) {
                label_painter.rect_filled(Rect::from_min_size(label.min, Vec2::new(3.0, label.height())), 0, player_color(&name));
            }
            let background = ui.interact(label.intersect(label_area), ui.scope_id().with(("free-track", &track.id)), Sense::click());
            if background.clicked() {
                actions.push(Do::Focus(track.id.clone()));
            }
            background.context_menu(|ui| self.track_menu(ui, track, &mut actions));
            let pad = if height < 60.0 { 4.0 } else { 6.0 };
            let inner = Rect::from_min_max(Pos2::new(label.left() + 10.0, top + pad), Pos2::new(label.right() - 10.0, label.bottom() - pad));
            let mut child = ui.new_child(UiBuilder::new().id_salt(("free-track-label", &track.id)).max_rect(inner).layout(Layout::top_down(Align::Min)));
            child.set_clip_rect(label.intersect(label_area));
            self.track_header(&mut child, track, &mut actions);
        }

        // "Add track" under the last track.
        if add_row {
            let top = row_y(cursor);
            let label = Rect::from_min_size(Pos2::new(view.left(), top), Vec2::new(label_w, ADD_ROW));
            if label.intersects(label_area) {
                label_painter.rect_filled(label, 0, palette.raised);
                label_painter.vline(label.right() - 0.5, label.y_range(), Stroke::new(1.0, palette.border_strong));
                let mut child = ui.new_child(UiBuilder::new().id_salt("add-free-track").max_rect(label.shrink2(Vec2::new(10.0, 4.0))).layout(Layout::left_to_right(Align::Center)));
                child.set_clip_rect(label.intersect(label_area));
                let text = lang.tr("free.addTrack");
                let galley = child.painter().layout_no_wrap(text.to_owned(), FontId::proportional(12.0), palette.secondary);
                let (rect, response) = child.allocate_exact_size(galley.size() + Vec2::new(16.0, 10.0), Sense::click());
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
                let hovered = response.hovered();
                dashed_rect(child.painter(), rect, if hovered { palette.accent } else { palette.border_strong });
                child.painter().galley(rect.center() - galley.size() / 2.0, galley, if hovered { palette.text } else { palette.secondary });
                if response.clicked() && idle {
                    actions.push(Do::AddTrack);
                }
            }
        }
        // The captions lane label.
        if let Some(lane) = layout.captions {
            let label = Rect::from_min_size(Pos2::new(view.left(), lane.top()), Vec2::new(label_w, lane.height()));
            if label.intersects(label_area) {
                label_painter.rect_filled(label, 0, palette.raised);
                label_painter.vline(label.right() - 0.5, label.y_range(), Stroke::new(1.0, palette.border_strong));
                label_painter.hline(label.x_range(), label.bottom() - 0.5, Stroke::new(1.0, palette.border));
                label_painter.text(label.left_center() + Vec2::new(12.0, 0.0), Align2::LEFT_CENTER, lang.tr("free.captions").to_uppercase(), bold(10.0), palette.muted);
            }
        }

        // The audio group header and sources stay at the left edge.
        let mut timeline_actions = Vec::new();
        self.audio_group(ui, view, row_y(0.0), body_top, label_w, &audio_rows, &mut timeline_actions);
        if self.tl.audio_open {
            let mut top = row_y(AUDIO_HEADER + AUDIO_SOURCES);
            for (channel, _) in &audio_rows {
                let lane = Rect::from_min_size(Pos2::new(view.left() + label_w, top), Vec2::new(view.width() - label_w, AUDIO_ROW));
                tracks_painter.rect_filled(lane, 0, palette.panel);
                tracks_painter.hline(view.x_range(), lane.bottom() - 0.5, Stroke::new(1.0, palette.border));
                if *channel == "dub" {
                    self.free_coverage(&tracks_painter, lane, &layout);
                } else {
                    self.audio_lane(&tracks_painter, lane, channel, origin, zoom);
                }
                top += AUDIO_ROW;
            }
        }

        // Ruler, playhead, column handle and scrollbars.
        let title = lang.tr("free.tracks");
        self.ruler(ui, &painter, view, label_w, origin, seconds, duration, false, title, &mut timeline_actions);
        let head = layout.x(self.transport.position);
        if head >= view.left() + label_w - 1.0 && head <= view.right() {
            painter
                .with_clip_rect(Rect::from_min_max(Pos2::new(view.left() + label_w, view.top()), view.max))
                .rect_filled(Rect::from_min_size(Pos2::new(head - 1.0, view.top()), Vec2::new(2.0, view.height())), 0, rgb(0xef4444));
        }
        self.column_handle(ui, &painter, view, container, label_w);
        self.tl.scroll.x = scrollbar(ui, "tl-hscroll", Rect::from_min_max(Pos2::new(container.left(), container.bottom() - SCROLLBAR), Pos2::new(container.right() - SCROLLBAR, container.bottom())), self.tl.scroll.x, content_w, view.width(), false);
        self.tl.scroll.y = scrollbar(ui, "tl-vscroll", Rect::from_min_max(Pos2::new(container.right() - SCROLLBAR, container.top()), Pos2::new(container.right(), container.bottom() - SCROLLBAR)), self.tl.scroll.y, content_h, view.height(), true);
        painter.rect_filled(Rect::from_min_max(container.max - Vec2::splat(SCROLLBAR), container.max), 0, palette.raised);

        // Collaborators: this participant's pointer out, everyone else's in.
        let row_rect = |kind: &str, key: &str| -> Option<Rect> {
            match kind {
                "ruler" => Some(Rect::from_min_size(Pos2::new(view.left() + label_w, view.top()), Vec2::new(view.width() - label_w, RULER))),
                "track" => layout.rows.iter().find(|(id, ..)| id == key).map(|(_, top, height)| Rect::from_min_size(Pos2::new(view.left() + label_w, *top), Vec2::new(view.width() - label_w, *height))),
                _ => None,
            }
        };
        self.pointer = None;
        if let Some(pointer) = ui.input(|input| input.pointer.hover_pos())
            && ui.rect_contains_pointer(Rect::from_min_max(Pos2::new(view.left() + label_w, view.top()), view.max))
        {
            let found = if pointer.y < body_top {
                Some(("ruler".to_owned(), "ruler".to_owned()))
            } else {
                layout.row_at(pointer.y).map(|row| ("track".to_owned(), layout.rows[row].0.clone()))
            };
            if let Some((row_type, row_key)) = found
                && let Some(rect) = row_rect(&row_type, &row_key)
            {
                self.pointer = Some(crate::room::Cursor {
                    time: layout.time(pointer.x).min(43_200.0),
                    y: ((pointer.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0),
                    row_type,
                    row_key,
                });
            }
        }
        if self.prefs.show_cursors {
            let overlay = ui.painter().with_clip_rect(Rect::from_min_max(Pos2::new(view.left() + label_w, view.top()), view.max));
            for (name, presence) in &self.remote_presence {
                let Some(cursor) = &presence.cursor else { continue };
                let Some(rect) = row_rect(&cursor.row_type, &cursor.row_key) else { continue };
                let at = Pos2::new(layout.x(cursor.time), rect.top() + rect.height() * cursor.y);
                let color = player_color(name);
                let galley = overlay.layout_no_wrap(format!("↖ {name}"), FontId::proportional(11.0), Color32::WHITE);
                let label = Rect::from_min_size(at, galley.size() + Vec2::new(8.0, 4.0));
                overlay.rect_filled(label, 3, color);
                overlay.galley(label.min + Vec2::new(4.0, 2.0), galley, Color32::WHITE);
            }
        }

        for action in timeline_actions {
            self.timeline_action(action);
        }
        for action in actions {
            self.free_action(action);
        }
        // A wheel gain is kept once the wheel rests.
        self.commit_wheel_gain(false);
        if self.free_view.wheel_gain.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
    }

    fn free_layout(&self, view: Rect, label_w: f32, audio_h: f32, captions_h: f32, track_h: f32, order: &[String]) -> Rows {
        let body_top = view.top() + RULER;
        let top = |content: f32| body_top + content - self.tl.scroll.y;
        let origin = view.left() + label_w - self.tl.scroll.x;
        let rows = order.iter().enumerate().map(|(index, id)| (id.clone(), top(audio_h + captions_h + index as f32 * track_h), track_h)).collect();
        let captions = (captions_h > 0.0).then(|| Rect::from_min_size(Pos2::new(view.left() + label_w, top(audio_h)), Vec2::new(view.width() - label_w, captions_h)));
        let area = Rect::from_min_max(Pos2::new(view.left() + label_w, body_top), view.max);
        Rows { origin, zoom: self.prefs.zoom, rows, captions, area }
    }

    /// What is under `pos`: a part of a clip (fade handles, the gain line and the edges come
    /// before the body, and only on clips this participant may change), empty track space
    /// or a caption.
    fn free_hit(&self, layout: &Rows, pos: Pos2) -> Hit {
        if let Some(lane) = layout.captions
            && lane.contains(pos)
        {
            let time = layout.time(pos.x);
            return self.scene.lines.iter().find(|line| time >= line.start && time <= line.end).map_or(Hit::None, |line| Hit::Caption(line.id));
        }
        let Some(row) = layout.row_at(pos.y) else { return Hit::None };
        let track = &layout.rows[row].0;
        let near = |clip: &&Clip| layout.clip_rect(row, clip).expand2(Vec2::new(EDGE * 0.5, 0.0)).contains(pos);
        let inside = free::clips_on(&self.scene, track).find(|clip| layout.clip_rect(row, clip).contains(pos)).or_else(|| free::clips_on(&self.scene, track).find(near));
        let Some(clip) = inside else { return Hit::Lane(track.clone()) };
        let rect = layout.clip_rect(row, clip);
        if self.can_edit_clip(clip) {
            let zoom = layout.zoom;
            let handles = [
                (Grip::FadeIn, Pos2::new(rect.left() + clip.fade_in as f32 * zoom, rect.top() + 1.0)),
                (Grip::FadeOut, Pos2::new(rect.right() - clip.fade_out as f32 * zoom, rect.top() + 1.0)),
            ];
            if rect.width() >= 24.0 {
                for (grip, at) in handles {
                    if (pos.x - at.x).abs() <= 6.0 && (pos.y - at.y).abs() <= 7.0 {
                        return Hit::Clip(clip.id.clone(), grip);
                    }
                }
            }
            // The gain line is in reach on a selected clip only, so that it never gets in the
            // way of moving one.
            let gain_y = rect.top() + gain_height(clip.gain) * rect.height();
            if self.free_view.clips.contains(&clip.id)
                && rect.width() >= 30.0 && rect.height() >= 30.0 && (pos.y - gain_y).abs() <= 3.0 && pos.x > rect.left() + EDGE && pos.x < rect.right() - EDGE {
                return Hit::Clip(clip.id.clone(), Grip::Gain);
            }
            if rect.width() >= EDGE * 2.0 + 4.0 {
                if pos.x <= rect.left() + EDGE {
                    return Hit::Clip(clip.id.clone(), Grip::Start);
                }
                if pos.x >= rect.right() - EDGE {
                    return Hit::Clip(clip.id.clone(), Grip::End);
                }
            }
        }
        Hit::Clip(clip.id.clone(), Grip::Body)
    }

    /// Starts a gesture on `id` pressed at `press`. A clip that cannot be changed is only
    /// selected, with the reason.
    #[allow(clippy::too_many_arguments)]
    fn begin_gesture(&mut self, id: &str, grip: Grip, press: Pos2, layout: &Rows, order: &[String], modifiers: egui::Modifiers, actions: &mut Vec<Do>) {
        let Some(clip) = free::clip(&self.scene, id).cloned() else { return };
        if let Some(why) = self.clip_refusal(&clip) {
            self.free_view.clips = BTreeSet::from([id.to_owned()]);
            actions.push(Do::Toast(why));
            return;
        }
        if !self.free_view.clips.contains(id) {
            if !(modifiers.shift || modifiers.command) {
                self.free_view.clips.clear();
            }
            self.free_view.clips.insert(id.to_owned());
        }
        self.free_view.track = Some(clip.track.clone());
        // A move takes the whole selection along (what may be changed of it); everything
        // else works on the one clip, except gain, which the selection shares.
        let clips: Vec<Clip> = match grip {
            Grip::Body | Grip::Gain => {
                let mut clips: Vec<Clip> = self.selected_clips().into_iter().filter(|clip| self.can_edit_clip(clip)).collect();
                if !clips.iter().any(|item| item.id == id) {
                    clips = vec![clip.clone()];
                }
                clips
            }
            _ => vec![clip.clone()],
        };
        let row = order.iter().position(|track| *track == clip.track).unwrap_or(0);
        let time = layout.time(press.x);
        self.free_view.gesture = Some(Gesture {
            grip,
            primary: id.to_owned(),
            clips,
            from: (time, row),
            to: (time, row),
            gain: clip.gain,
            snap: self.prefs.free_snap && !modifiers.alt,
            copy: false,
        });
        self.stop();
    }

    /// Paints one clip: its owner's colours, the waveform of the part that plays shaped by
    /// gain and fades, fade curves and handles, the gain line, and its badges.
    fn draw_free_clip(&self, painter: &egui::Painter, rect: Rect, clip: &Clip, track: &FreeTrack, grip: Option<Grip>, ghost: bool) {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let light = palette.light;
        let me = self.prefs.name.as_str();
        let mine = self.local() || clip.recorded_by == me;
        let editable = !ghost && self.can_edit_clip(clip);
        let selected = self.free_view.clips.contains(&clip.id);
        let audible = free::can_hear(&self.scene, clip, me, self.local());
        let quiet = track.muted || free::live_tracks(&self.scene).any(|row| row.solo) && !track.solo;
        // Gain set with the wheel or the inspector shows before it is kept.
        let gain = self
            .free_view
            .wheel_gain
            .as_ref()
            .filter(|(ids, ..)| ids.contains(&clip.id))
            .map(|(_, gain, _)| *gain)
            .or_else(|| self.free_view.gain_draft.as_ref().filter(|(ids, _)| ids.contains(&clip.id)).map(|(_, gain)| *gain))
            .unwrap_or(clip.gain);
        let (top, bottom, border) = if mine {
            if light { (rgb(0xd1fae5), rgb(0xa7f3d0), rgb(0x10b981)) } else { (rgb(0x0b5a3c), rgb(0x07402b), rgb(0x10b981)) }
        } else {
            let color = player_color(&clip.recorded_by);
            (mix(color, palette.panel, 0.34), mix(color, palette.panel, 0.22), color)
        };
        let dim = |color: Color32| if quiet { color.gamma_multiply(0.55) } else { color };
        let radius = CornerRadius::same(6);
        paint_fill_rect(painter, rect, radius, dim(top), dim(bottom));
        // The waveform of what plays, with its gain and fades.
        if audible && let Some(waves::WaveState::Ready(wave)) = self.wave_state(&clip.asset) {
            let color = if mine { Color32::from_rgba_unmultiplied(52, 211, 153, 170) } else { border.gamma_multiply(0.8) };
            paint_clip_wave(&painter.with_clip_rect(painter.clip_rect().intersect(rect.shrink(1.0))), rect, wave, self.prefs.zoom, clip, gain, dim(color), palette.danger);
        } else if !audible {
            hatch(&painter.with_clip_rect(painter.clip_rect().intersect(rect)), rect);
        }
        // Fades: the silenced part above each curve is shaded, with the curve on top.
        let zoom = self.prefs.zoom;
        let fade_shade = Color32::from_black_alpha(if light { 40 } else { 90 });
        for (out, length) in [(false, clip.fade_in), (true, clip.fade_out)] {
            if length <= 0.0 {
                continue;
            }
            let width = (length as f32 * zoom).min(rect.width());
            let steps = 16;
            let mut curve = Vec::with_capacity(steps + 1);
            for step in 0..=steps {
                let t = step as f32 / steps as f32;
                let x = if out { rect.right() - width + t * width } else { rect.left() + t * width };
                let level = free::fade_curve(f64::from(if out { 1.0 - t } else { t })) as f32;
                curve.push(Pos2::new(x, rect.bottom() - level * rect.height()));
            }
            let mut shade = curve.clone();
            shade.push(Pos2::new(if out { rect.right() } else { rect.left() + width }, rect.top()));
            shade.push(Pos2::new(if out { rect.right() - width } else { rect.left() }, rect.top()));
            let mut mesh = egui::epaint::Mesh::default();
            for pair in curve.windows(2) {
                let quad = [pair[0], pair[1], Pos2::new(pair[1].x, rect.top()), Pos2::new(pair[0].x, rect.top())];
                let base = mesh.vertices.len() as u32;
                for point in quad {
                    mesh.colored_vertex(point, fade_shade);
                }
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base, base + 2, base + 3);
            }
            painter.with_clip_rect(painter.clip_rect().intersect(rect)).add(Shape::mesh(mesh));
            painter.with_clip_rect(painter.clip_rect().intersect(rect)).add(Shape::line(curve, Stroke::new(1.5, if light { rgb(0x047857) } else { rgb(0xa7f3d0) })));
        }
        // The gain line, when it is not unity or the clip is in hand.
        let active = selected || grip.is_some();
        // Only a selected clip's gain line can be dragged, so only it shows at unity.
        if (selected && editable || (gain - 1.0).abs() > 1e-3 || grip == Some(Grip::Gain)) && rect.width() >= 30.0 && rect.height() >= 30.0 {
            let y = rect.top() + gain_height(gain) * rect.height();
            let color = if grip == Some(Grip::Gain) { palette.warning } else { palette.warning.gamma_multiply(0.75) };
            painter.with_clip_rect(painter.clip_rect().intersect(rect)).hline(rect.x_range(), y, Stroke::new(if grip == Some(Grip::Gain) { 2.0 } else { 1.0 }, color));
        }
        let outline = if ghost {
            rgb(0x34d399)
        } else if grip.is_some() {
            rgb(0x6b6b80)
        } else {
            dim(border)
        };
        painter.rect_stroke(rect, radius, Stroke::new(1.0, outline), StrokeKind::Inside);
        if selected && !ghost {
            painter.rect_stroke(rect.expand(1.0), CornerRadius::same(7), Stroke::new(2.0, if light { palette.accent } else { Color32::WHITE }), StrokeKind::Outside);
        }
        // Fade handles on a clip in hand.
        if editable && (active || grip.is_some()) && rect.width() >= 24.0 {
            for (grip_kind, x) in [(Grip::FadeIn, rect.left() + clip.fade_in as f32 * zoom), (Grip::FadeOut, rect.right() - clip.fade_out as f32 * zoom)] {
                let handle = Rect::from_center_size(Pos2::new(x.clamp(rect.left() + 4.0, rect.right() - 4.0), rect.top() + 4.0), Vec2::splat(if grip == Some(grip_kind) { 9.0 } else { 7.0 }));
                painter.rect(handle, 2, Color32::WHITE, Stroke::new(1.0, rgb(0x047857)), StrokeKind::Inside);
            }
        }
        // Edge grips while hovering an edge.
        if editable && matches!(grip, Some(Grip::Start | Grip::End)) {
            let x = if grip == Some(Grip::Start) { rect.left() + 2.0 } else { rect.right() - 2.0 };
            painter.rect_filled(Rect::from_center_size(Pos2::new(x, rect.center().y), Vec2::new(4.0, (rect.height() - 10.0).max(8.0))), 2, palette.success);
        }
        // Badges: the owner (in rooms), the length, the gain and a lease.
        let inner = rect.shrink2(Vec2::new(6.0, 3.0));
        if inner.width() < 18.0 || inner.height() < 12.0 {
            return;
        }
        let text_painter = painter.with_clip_rect(painter.clip_rect().intersect(rect.shrink(1.0)));
        let text = if light { palette.text } else { Color32::WHITE };
        let mut left = inner.left();
        if !self.local() {
            let (label, color) = if clip.recorded_by == me { (lang.tr("you").to_owned(), palette.accent) } else { (clip.recorded_by.clone(), player_color(&clip.recorded_by)) };
            let galley = text_painter.layout_no_wrap(label, bold(9.0), Color32::WHITE);
            let pill = Rect::from_min_size(Pos2::new(left, inner.top()), galley.size() + Vec2::new(10.0, 2.0));
            text_painter.rect_filled(pill, CornerRadius::same(99), color);
            text_painter.galley(pill.center() - galley.size() / 2.0, galley, Color32::WHITE);
            left = pill.right() + 5.0;
        }
        let mut facts = format!("{:.1} s", clip.length());
        if (gain - 1.0).abs() > 1e-3 {
            facts += &format!(" · {}", decibels(gain));
        }
        if !audible {
            facts = format!("🙈 {facts}");
        }
        text_painter.text(Pos2::new(left, inner.top() + 6.0), Align2::LEFT_CENTER, facts, FontId::proportional(10.0), text.gamma_multiply(0.85));
        if let Some(name) = self.clip_lease(&clip.id) {
            let galley = text_painter.layout_no_wrap(format!("🔒 {name}"), bold(9.0), Color32::WHITE);
            let pill = Rect::from_min_size(Pos2::new(inner.right() - galley.size().x - 10.0, inner.bottom() - galley.size().y - 2.0), galley.size() + Vec2::new(10.0, 2.0));
            text_painter.rect_filled(pill, CornerRadius::same(4), player_color(name));
            text_painter.galley(pill.min + Vec2::new(5.0, 1.0), galley, Color32::WHITE);
            painter.rect_stroke(rect, radius, Stroke::new(2.0, player_color(name)), StrokeKind::Outside);
        }
        if self.free_view.audition.as_deref() == Some(clip.id.as_str()) && self.transport.playing() {
            painter.rect_stroke(rect.expand(1.0), CornerRadius::same(7), Stroke::new(2.0, palette.success), StrokeKind::Outside);
        }
    }

    /// Recordings under way, as regions that grow on their track in the recorder's colour,
    /// with the place where each stops by itself.
    fn live_regions(&self, painter: &egui::Painter, layout: &Rows) {
        let lang = self.prefs.locale;
        let mut regions: Vec<(String, String, f64, f64, f64)> = Vec::new();
        if let Some(recording) = &self.recording
            && let Some(track) = &recording.free
        {
            regions.push((self.prefs.name.clone(), track.clone(), recording.start, self.transport.position, recording.stop));
        }
        for (name, (mark, seen)) in &self.free_view.recordings {
            let limit = free::recording_limit(&self.scene, &mark.track, mark.start, name);
            let now = (mark.start + seen.elapsed().as_secs_f64()).min(limit);
            regions.push((name.clone(), mark.track.clone(), mark.start, now, limit));
        }
        for (name, track, start, now, limit) in regions {
            let Some(row) = layout.rows.iter().position(|(id, ..)| *id == track) else { continue };
            let (_, top, height) = layout.rows[row];
            let color = if name == self.prefs.name { rgb(0xef4444) } else { player_color(&name) };
            let region = Rect::from_min_max(Pos2::new(layout.x(start), top + INSET), Pos2::new(layout.x(now).max(layout.x(start) + 2.0), top + height - INSET));
            painter.rect(region, 6, color.gamma_multiply(0.22), Stroke::new(1.5, color.gamma_multiply(0.9)), StrokeKind::Inside);
            let label = if name == self.prefs.name { format!("🔴 {}", lang.tr("you")) } else { format!("🔴 {name}") };
            let galley = painter.layout_no_wrap(label, bold(9.0), Color32::WHITE);
            let pill = Rect::from_min_size(region.min + Vec2::new(4.0, 3.0), galley.size() + Vec2::new(10.0, 2.0));
            painter.with_clip_rect(painter.clip_rect().intersect(region)).rect_filled(pill, CornerRadius::same(99), color);
            painter.with_clip_rect(painter.clip_rect().intersect(region)).galley(pill.center() - galley.size() / 2.0, galley, Color32::WHITE);
            // Where it stops by itself: the next clip of someone else, or the longest recording.
            if limit < crate::model::MAX_DURATION {
                let x = layout.x(limit);
                painter.add(Shape::dashed_line(&[Pos2::new(x, top + 2.0), Pos2::new(x, top + height - 2.0)], Stroke::new(1.5, color), 4.0, 3.0));
                painter.text(Pos2::new(x - 4.0, top + height - 6.0), Align2::RIGHT_BOTTOM, lang.tr("free.autoStop"), FontId::proportional(9.0), color);
            }
        }
    }

    /// The read-along captions: the scene's lines as tiles, not recorded into.
    fn caption_lane(&self, painter: &egui::Painter, lane: Rect, layout: &Rows) {
        let palette = self.prefs.theme.palette();
        painter.rect_filled(lane, 0, palette.raised.gamma_multiply(0.6));
        painter.hline(lane.x_range(), lane.bottom() - 0.5, Stroke::new(1.0, palette.border));
        let now = self.transport.position;
        for line in &self.scene.lines {
            let left = layout.x(line.start);
            let right = layout.x(line.end).max(left + 4.0);
            if right < lane.left() || left > lane.right() {
                continue;
            }
            let tile = Rect::from_min_max(Pos2::new(left, lane.top() + 4.0), Pos2::new(right, lane.bottom() - 4.0));
            let active = now >= line.start && now < line.end;
            painter.rect(tile, 4, if active { palette.accent_soft } else { palette.control }, Stroke::new(1.0, if active { palette.accent } else { palette.border }), StrokeKind::Inside);
            if tile.width() > 24.0 {
                let mut job = egui::text::LayoutJob::single_section(line.caption.lines().next().unwrap_or_default().to_owned(), egui::TextFormat::simple(FontId::proportional(10.5), palette.text));
                job.wrap = egui::text::TextWrapping::truncate_at_width(tile.width() - 10.0);
                let galley = painter.layout_job(job);
                painter.with_clip_rect(painter.clip_rect().intersect(tile)).galley(Pos2::new(tile.left() + 5.0, tile.center().y - galley.size().y / 2.0), galley, palette.text);
            }
        }
    }

    /// The "Dub" source lane of a Free scene: where clips play, across all tracks.
    fn free_coverage(&self, painter: &egui::Painter, lane: Rect, layout: &Rows) {
        let palette = self.prefs.theme.palette();
        for &i in self.free_index().rows.iter().flatten() {
            let clip = &self.scene.clips[i];
            let left = layout.x(clip.start);
            let width = (clip.length() as f32 * layout.zoom).max(2.0);
            let block = Rect::from_min_size(Pos2::new(left, lane.top() + 35.0), Vec2::new(width, 18.0));
            if !block.intersects(painter.clip_rect()) {
                continue;
            }
            painter.rect_filled(block, 4, palette.success.gamma_multiply(0.25));
            painter.rect_filled(Rect::from_min_size(block.min, Vec2::new(width.min(3.0), 18.0)), 0, palette.success);
        }
        painter.text(Pos2::new(lane.left().max(layout.origin) + 10.0, lane.bottom() - 18.0), Align2::LEFT_TOP, self.prefs.locale.tr("studio.coverage"), FontId::proportional(11.0), palette.secondary);
    }

    /// The hover card of a clip: who recorded it, where it plays, gain and fades, and what
    /// may be done with it.
    fn free_clip_card(&self, ui: &mut Ui, clip: &Clip) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        ui.set_max_width(300.0);
        let track = free::track(&self.scene, &clip.track).map(|track| track.name.clone()).unwrap_or_default();
        ui.label(RichText::new(format!("{track} · {}", lang.tf("recordedBy", &[("owner", &clip.recorded_by)]))).font(bold(12.0)).color(palette.text));
        ui.label(
            RichText::new(format!(
                "{} – {} · {:.2} s · {}",
                super::range_clock(clip.start),
                super::range_clock(clip.end()),
                clip.length(),
                decibels(clip.gain)
            ))
            .size(11.0)
            .color(palette.secondary),
        );
        if clip.fade_in > 0.0 || clip.fade_out > 0.0 {
            ui.label(RichText::new(format!("{} {:.2} s · {} {:.2} s", lang.tr("free.fadeIn"), clip.fade_in, lang.tr("free.fadeOut"), clip.fade_out)).size(11.0).color(palette.secondary));
        }
        match self.clip_refusal(clip) {
            Some(why) => ui.label(RichText::new(format!("🔒 {}", lang.tr(why))).size(11.0).color(palette.warning_text)),
            None => ui.label(RichText::new(lang.tr("free.clipHint")).size(10.0).color(palette.muted)),
        };
    }

    /// The header of a track: effects, name and holder; record, mute, solo, volume and pan.
    fn track_header(&mut self, ui: &mut Ui, track: &FreeTrack, actions: &mut Vec<Do>) {
        let newest = self.newest_track(&track.id);
        let track = newest.as_ref().unwrap_or(track);
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let available = ui.available_height();
        let (second_row, third_row) = (available >= 46.0, available >= 70.0);
        let me = self.prefs.name.clone();
        let can = free::can_edit_track(track, &me, self.can_moderate()) && self.recording.is_none();
        let recorder = self.track_recorder(&track.id);
        ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let (rect, response) = ui.allocate_exact_size(Vec2::new(26.0, 22.0), Sense::click());
            sliders_icon(ui, rect, &response, &palette);
            let hint = lang.tr("free.trackEffects");
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, hint));
            if response.on_hover_text(hint).clicked() {
                actions.push(Do::Effects(track.id.clone()));
            }
            let chip = self.holder_chip_width(ui, track, recorder.as_deref());
            let name = widgets::label_in(
                ui,
                [(ui.available_width() - chip).max(20.0), 20.0],
                egui::Label::new(RichText::new(&track.name).font(bold(12.0)).color(palette.text)).truncate().sense(Sense::click()),
            );
            if name.clicked() {
                actions.push(Do::Focus(track.id.clone()));
            }
            if name.double_clicked() && can {
                actions.push(Do::Rename(track.id.clone()));
            }
            name.context_menu(|ui| self.track_menu(ui, track, actions));
            self.holder_chip(ui, track, recorder.as_deref(), actions);
        });
        if !second_row {
            return;
        }
        let draft = self.free_view.mix_draft.clone().filter(|(id, ..)| *id == track.id);
        let (volume, pan) = draft.as_ref().map_or((track.volume, track.pan), |(_, volume, pan)| (*volume, *pan));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            // Recording here: at the playhead, on this track.
            let mine = self.recording.as_ref().and_then(|recording| recording.free.as_deref()) == Some(track.id.as_str());
            let holder_ok = track.claimed_by.as_deref().is_none_or(|holder| holder == me);
            let (glyph, hint) = if mine { ("■", lang.tr("inspector.stopRecording")) } else { ("●", lang.tr("free.recordHere")) };
            let mut button = CssButton::new(Kind::Icon, glyph).font(bold(11.0)).padding(0.0, 2.0).min_size(Vec2::new(22.0, 0.0)).color(rgb(0xef4444)).hint(format!("{hint} (R)"));
            if mine {
                button = button.fill(Fill::Solid(rgba(0xef4444, 0.25)));
            }
            let enabled = mine || self.recording.is_none() && holder_ok && recorder.is_none() && self.task.is_none();
            let response = ui.add_enabled(enabled, button);
            let response = if enabled { response } else { response.on_disabled_hover_text(lang.tr(if recorder.is_some() { "free.trackRecording" } else { "free.trackHeld" })) };
            if response.clicked() {
                actions.push(if mine { Do::StopRecording } else { Do::Record(track.id.clone()) });
            }
            for (letter, key, on) in [("M", "studio.mute", track.muted), ("S", "studio.solo", track.solo)] {
                let mut button = CssButton::new(Kind::Icon, letter).font(bold(11.0)).padding(0.0, 2.0).min_size(Vec2::new(22.0, 0.0)).selected(on).hint(lang.tr(key));
                if on {
                    button = button.fill(Fill::Solid(if letter == "M" { palette.warning } else { palette.accent })).color(Color32::WHITE);
                }
                if ui.add_enabled(can, button).clicked() {
                    let (muted, solo) = if letter == "M" { (!track.muted, track.solo) } else { (track.muted, !track.solo) };
                    actions.push(Do::Edit(FreeOp::TrackMix { track: track.id.clone(), volume: track.volume, pan: track.pan, muted, solo }));
                }
            }
            let mut value = f64::from(volume);
            let width = (ui.available_width() - 2.0).max(24.0);
            let response = ui.add_enabled_ui(can, |ui| widgets::range(ui, &mut value, 0.0..=f64::from(free::MAX_TRACK_VOLUME), width, lang.tr("free.volume"))).inner;
            let response = response.on_hover_text(format!("{} {}% · {}", lang.tr("free.volume"), (value * 100.0).round(), decibels(value as f32)));
            if response.double_clicked() {
                value = 1.0;
            }
            if response.changed() || response.double_clicked() {
                self.free_view.mix_draft = Some((track.id.clone(), value as f32, pan));
            }
        });
        if third_row {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(RichText::new(lang.tr("free.pan")).size(10.0).color(palette.secondary));
                let mut value = f64::from(pan);
                let width = (ui.available_width() - 40.0).max(24.0);
                let response = ui.add_enabled_ui(can, |ui| widgets::range(ui, &mut value, -1.0..=1.0, width, lang.tr("free.pan"))).inner;
                if response.double_clicked() {
                    value = 0.0;
                }
                if response.changed() || response.double_clicked() {
                    self.free_view.mix_draft = Some((track.id.clone(), volume, ((value * 100.0).round() / 100.0) as f32));
                }
                ui.label(RichText::new(pan_text(value as f32)).size(10.0).color(palette.secondary));
            });
        }
        // Saved once the pointer or the arrow key lets go, also of the slider in the inspector.
        if !widgets::holding(ui)
            && let Some((_, volume, pan)) = self.free_view.mix_draft.take_if(|(id, ..)| *id == track.id)
        {
            actions.push(Do::Edit(FreeOp::TrackMix { track: track.id.clone(), volume, pan, muted: track.muted, solo: track.solo }));
        }
    }

    fn holder_chip_width(&self, ui: &Ui, track: &FreeTrack, recorder: Option<&str>) -> f32 {
        if self.local() && recorder.is_none() {
            return 0.0;
        }
        let text = self.holder_text(track, recorder).0;
        ui.painter().layout_no_wrap(text, bold(10.0), Color32::WHITE).size().x + 34.0
    }

    fn holder_text(&self, track: &FreeTrack, recorder: Option<&str>) -> (String, u8) {
        let lang = self.prefs.locale;
        if let Some(name) = recorder {
            return (format!("🔴 {}", if name == self.prefs.name { lang.tr("you") } else { name }), 3);
        }
        match track.claimed_by.as_deref() {
            None => (lang.tr("free.take").to_owned(), 0),
            Some(holder) if holder == self.prefs.name => (format!("🎙 {}", lang.tr("you")), 1),
            Some(holder) => (format!("🔒 {holder}"), 2),
        }
    }

    /// Who holds a track: a button to take a free one, the holder, and a release button for
    /// the holder, the host and moderators. Working alone nobody needs to hold anything.
    fn holder_chip(&self, ui: &mut Ui, track: &FreeTrack, recorder: Option<&str>, actions: &mut Vec<Do>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        if self.local() && recorder.is_none() {
            return;
        }
        let (text, state) = self.holder_text(track, recorder);
        match state {
            0 => {
                if ui
                    .add(CssButton::new(Kind::Icon, text).size(10.0).padding(7.0, 2.0).radius(99.0).stroke(palette.border_strong).color(palette.secondary).hint(lang.tr("free.takeHint")))
                    .clicked()
                {
                    actions.push(Do::Edit(FreeOp::ClaimTrack { track: track.id.clone(), release: false }));
                }
            }
            3 => {
                let name = recorder.unwrap_or_default();
                role_badge(ui, &text, player_color(name).gamma_multiply(0.25), if name == self.prefs.name { palette.danger } else { player_color(name) }, rgba(0xef4444, 0.4));
            }
            _ => {
                let (fill, color, stroke) = if state == 1 { (palette.accent_soft, palette.accent_text, rgba(0x8b5cf6, 0.45)) } else { (palette.warning_soft, palette.warning_text, rgba(0xf59e0b, 0.4)) };
                role_badge(ui, &text, fill, color, stroke);
                if (state == 1 || self.can_moderate())
                    && ui
                        .add(CssButton::new(Kind::Icon, "✖").size(10.0).padding(6.0, 1.0).radius(99.0).hint(lang.tr("free.release")))
                        .clicked()
                {
                    actions.push(Do::Edit(FreeOp::ClaimTrack { track: track.id.clone(), release: true }));
                }
            }
        }
    }

    /// The right-click menu of a track header or its empty space.
    fn track_menu(&self, ui: &mut Ui, track: &FreeTrack, actions: &mut Vec<Do>) {
        let lang = self.prefs.locale;
        ui.set_min_width(210.0);
        let me = &self.prefs.name;
        let can = free::can_edit_track(track, me, self.can_moderate()) && self.recording.is_none();
        let mut item = |ui: &mut Ui, enabled: bool, text: &str, action: Do| {
            if ui.add_enabled(enabled, egui::Button::new(text)).clicked() {
                actions.push(action);
                ui.close();
            }
        };
        item(ui, true, lang.tr("free.trackEffects"), Do::Effects(track.id.clone()));
        let holder_ok = track.claimed_by.as_deref().is_none_or(|holder| holder == me);
        item(ui, self.recording.is_none() && holder_ok, lang.tr("free.recordHere"), Do::Record(track.id.clone()));
        let ids: Vec<String> = free::clips_on(&self.scene, &track.id).map(|clip| clip.id.clone()).collect();
        item(ui, !ids.is_empty(), lang.tr("free.selectTrack"), Do::Band(ids, false));
        let paste = !self.free_clipboard.is_empty() && free::can_place_on(track, me, self.can_moderate());
        item(ui, paste, lang.tr("free.pastePlayhead"), Do::Paste(track.id.clone(), self.transport.position));
        ui.separator();
        item(ui, can, lang.tr("free.rename"), Do::Rename(track.id.clone()));
        let order = self.track_ids();
        if let Some(index) = order.iter().position(|id| *id == track.id) {
            // Indexes count every track, trashed ones included.
            let all = |id: &str| self.scene.tracks.iter().position(|row| row.id == id).unwrap_or(0);
            let up = index.checked_sub(1).map(|above| all(&order[above]));
            let down = order.get(index + 1).map(|below| all(below));
            item(ui, can && up.is_some(), lang.tr("menu.moveUp"), Do::Edit(FreeOp::MoveTrack { track: track.id.clone(), index: up.unwrap_or(0) }));
            item(ui, can && down.is_some(), lang.tr("menu.moveDown"), Do::Edit(FreeOp::MoveTrack { track: track.id.clone(), index: down.unwrap_or(0) }));
        }
        if !self.local() {
            ui.separator();
            match track.claimed_by.as_deref() {
                None => item(ui, true, lang.tr("free.takeHint"), Do::Edit(FreeOp::ClaimTrack { track: track.id.clone(), release: false })),
                Some(holder) if holder == me || self.can_moderate() => {
                    item(ui, true, &lang.tf("free.releaseNamed", &[("name", &holder)]), Do::Edit(FreeOp::ClaimTrack { track: track.id.clone(), release: true }))
                }
                Some(_) => {}
            }
        }
        ui.separator();
        let all_own = free::clips_on(&self.scene, &track.id).all(|clip| clip.recorded_by == *me);
        let deletable = self.recording.is_none() && (self.can_moderate() || track.claimed_by.as_deref() == Some(me.as_str()) && all_own);
        item(ui, deletable, lang.tr("free.deleteTrack"), Do::Trash(track.id.clone()));
    }

    /// The right-click menu of a clip or empty track space.
    fn free_menu(&mut self, ui: &mut Ui, actions: &mut Vec<Do>) {
        let lang = self.prefs.locale;
        let Some(target) = self.free_view.menu.clone() else {
            ui.close();
            return;
        };
        ui.set_min_width(230.0);
        let mut item = |ui: &mut Ui, enabled: bool, text: &str, action: Do| {
            if ui.add_enabled(enabled, egui::Button::new(text)).clicked() {
                actions.push(action);
                ui.close();
            }
        };
        let idle = self.recording.is_none();
        match target {
            MenuTarget::Clip(id, at) => {
                let Some(clip) = free::clip(&self.scene, &id).cloned() else {
                    ui.close();
                    return;
                };
                let selected = self.selected_clips();
                let editable = self.can_edit_clip(&clip);
                let all_editable = !selected.is_empty() && selected.iter().all(|clip| self.can_edit_clip(clip));
                let audible = free::can_hear(&self.scene, &clip, &self.prefs.name, self.local());
                item(ui, audible && idle, lang.tr("free.audition"), Do::Audition(id.clone()));
                item(ui, self.can_transport(), lang.tr("free.toStart"), Do::Seek(clip.start));
                ui.separator();
                let inside = at > clip.start + MIN_CLIP && at < clip.end() - MIN_CLIP;
                item(ui, editable && inside, lang.tr("free.splitHere"), Do::Split(at, vec![id.clone()]));
                let at_head = self.transport.position > clip.start + MIN_CLIP && self.transport.position < clip.end() - MIN_CLIP;
                item(ui, editable && at_head, &format!("{} (S)", lang.tr("free.splitPlayhead")), Do::Split(self.transport.position, vec![id.clone()]));
                item(ui, !selected.is_empty(), &format!("{} (Ctrl+C)", lang.tr("free.copy")), Do::Copy);
                item(ui, all_editable, &format!("{} (Ctrl+X)", lang.tr("free.cut")), Do::Cut);
                ui.separator();
                item(ui, editable && (clip.fade_in > 0.0 || clip.fade_out > 0.0), lang.tr("free.removeFades"), Do::Edit(FreeOp::ClipFades { clip: id.clone(), fade_in: 0.0, fade_out: 0.0 }));
                let ids: Vec<String> = selected.iter().filter(|clip| self.can_edit_clip(clip)).map(|clip| clip.id.clone()).collect();
                item(ui, all_editable && selected.iter().any(|clip| (clip.gain - 1.0).abs() > 1e-3), lang.tr("free.resetGain"), Do::Edit(FreeOp::ClipGain { clips: ids, gain: 1.0 }));
                item(ui, audible, lang.tr("free.exportClip"), Do::ExportClip(id.clone()));
                ui.separator();
                item(ui, all_editable, &format!("{} (Delete)", lang.tr("free.delete")), Do::Delete(false));
                item(ui, all_editable, &format!("{} (Shift+Delete)", lang.tr("free.ripple")), Do::Delete(true));
            }
            MenuTarget::Lane(track, at) => {
                let row = free::track(&self.scene, &track).cloned();
                let placeable = row.as_ref().is_some_and(|row| free::can_place_on(row, &self.prefs.name, self.can_moderate()));
                item(ui, self.can_transport(), lang.tr("menu.seekHere"), Do::Seek(at));
                let holder_ok = row.as_ref().is_some_and(|row| row.claimed_by.as_deref().is_none_or(|holder| holder == self.prefs.name));
                item(ui, idle && holder_ok && self.can_transport(), lang.tr("free.recordFromHere"), Do::RecordAt(track.clone(), at));
                item(ui, placeable && !self.free_clipboard.is_empty() && idle, lang.tr("free.pasteHere"), Do::Paste(track.clone(), at));
                let ids: Vec<String> = free::clips_on(&self.scene, &track).map(|clip| clip.id.clone()).collect();
                item(ui, !ids.is_empty(), lang.tr("free.selectTrack"), Do::Band(ids, false));
            }
        }
    }

    fn free_action(&mut self, action: Do) {
        let lang = self.prefs.locale;
        match action {
            Do::Edit(op) => {
                self.free_edit(op);
            }
            Do::Select(id, toggle, add) => {
                if toggle {
                    if !self.free_view.clips.remove(&id) {
                        self.free_view.clips.insert(id);
                    }
                } else if add {
                    self.free_view.clips.insert(id);
                } else {
                    self.free_view.clips = BTreeSet::from([id]);
                }
            }
            Do::Band(ids, add) => {
                if !add {
                    self.free_view.clips.clear();
                }
                self.free_view.clips.extend(ids);
            }
            Do::Clear => self.free_view.clips.clear(),
            Do::Focus(track) => self.free_view.track = Some(track),
            Do::Seek(time) => self.seek(time),
            Do::Audition(id) => self.audition_clip(&id),
            Do::Record(track) => {
                self.free_view.track = Some(track.clone());
                self.start_free_recording(Some(track));
            }
            Do::RecordAt(track, at) => {
                self.seek(at);
                self.free_view.track = Some(track.clone());
                self.start_free_recording(Some(track));
            }
            Do::StopRecording => self.stop_recording(),
            Do::Effects(track) => self.open_effects(FxScope::Track(track)),
            Do::Rename(track) => {
                let Some(row) = free::track(&self.scene, &track) else { return };
                let mut prompt = prompt::Prompt::confirm(lang.tf("char.renameTrack", &[("name", &row.name)]), prompt::PromptAction::RenameFreeTrack(track));
                prompt.text = Some(row.name.clone());
                self.ask(prompt);
            }
            Do::Trash(track) => {
                let Some(row) = free::track(&self.scene, &track) else { return };
                let clips = free::clips_on(&self.scene, &track).count();
                let mut prompt = prompt::Prompt::confirm(lang.tf("free.trashConfirm", &[("name", &row.name), ("n", &clips)]), prompt::PromptAction::TrashFreeTrack(track));
                prompt.danger = true;
                prompt.confirm_key = "free.deleteTrack";
                self.ask(prompt);
            }
            Do::AddTrack => self.add_free_track(),
            Do::Split(at, ids) => self.free_split(at, Some(ids)),
            Do::Copy => self.free_copy(false),
            Do::Cut => self.free_copy(true),
            Do::Paste(track, at) => self.free_paste(Some(track), at),
            Do::Delete(ripple) => self.free_delete(ripple),
            Do::ExportClip(id) => self.export_clip(&id),
            Do::Toast(key) => self.overlays.toast(lang.tr(key)),
            Do::Timeline(action) => self.timeline_action(action),
        }
    }

    /// Plays one clip alone, with its track's voice (double click, Enter).
    pub(in crate::studio) fn audition_clip(&mut self, id: &str) {
        let Some(clip) = free::clip(&self.scene, id).cloned() else { return };
        if !free::can_hear(&self.scene, &clip, &self.prefs.name, self.local()) {
            self.status("status.takeHidden");
            return;
        }
        if self.recording.is_some() || self.awaiting_file(&clip.asset) {
            return;
        }
        self.free_view.audition = Some(clip.id.clone());
        let (scene, store, cache) = (self.scene.clone(), self.store.clone(), self.mix_cache.clone());
        let length = clip.length() + 1.0;
        self.queue_play(0.0, length, false, move || Mixer::clip_cached(&scene, &store, &clip, &cache));
    }

    /// Splits clips at `at`: the given ones, else the selected ones under it, else those under
    /// it on the track in focus (or held). The right-hand pieces become the selection.
    pub(in crate::studio) fn free_split(&mut self, at: f64, ids: Option<Vec<String>>) {
        let inside = |clip: &Clip| at > clip.start + MIN_CLIP - EPSILON && at < clip.end() - MIN_CLIP + EPSILON;
        let candidates: Vec<Clip> = match ids {
            Some(ids) => self.newest_clips(&ids.into_iter().collect()),
            None => {
                let selected: Vec<Clip> = self.selected_clips().into_iter().filter(|clip| inside(clip)).collect();
                if !selected.is_empty() {
                    selected
                } else {
                    let track = self.free_view.track.clone().or_else(|| free::held_track(&self.scene, &self.prefs.name).map(|track| track.id.clone()));
                    self.scene.clips.iter().filter(|clip| Some(&clip.track) == track.as_ref() && inside(clip)).cloned().collect()
                }
            }
        };
        let targets: Vec<Clip> = candidates.into_iter().filter(|clip| inside(clip)).collect();
        if targets.is_empty() {
            self.overlays.toast(self.prefs.locale.tr("free.nothingToSplit"));
            return;
        }
        if let Some(why) = targets.iter().find_map(|clip| self.clip_refusal(clip)) {
            self.overlays.toast(self.prefs.locale.tr(why));
            return;
        }
        let mut splits: Vec<(String, String)> = targets.into_iter().map(|clip| (clip.id, free::new_id())).collect();
        if splits.len() > 1 && !self.guest() {
            // One edit, one undo step.
            if !self.free_edit(FreeOp::SplitClips { clips: splits.clone(), at }) {
                return;
            }
        } else {
            splits.retain(|(clip, id)| self.free_edit(FreeOp::SplitClip { clip: clip.clone(), at, id: id.clone() }));
        }
        if !splits.is_empty() {
            self.free_view.clips = splits.into_iter().map(|(_, id)| id).collect();
        }
    }

    /// Copies the selected clips (and with `cut` deletes them).
    pub(in crate::studio) fn free_copy(&mut self, cut: bool) {
        let clips = self.selected_clips();
        if clips.is_empty() {
            return;
        }
        if cut && let Some(why) = clips.iter().find_map(|clip| self.clip_refusal(clip)) {
            self.overlays.toast(self.prefs.locale.tr(why));
            return;
        }
        self.free_clipboard = clips.clone();
        // Ctrl+V reaches the studio as a paste only when the clipboard holds text.
        self.ctx.copy_text(self.prefs.locale.tf("free.copiedText", &[("n", &clips.len())]));
        if cut {
            self.free_edit(FreeOp::DeleteClips(clips.iter().map(|clip| clip.id.clone()).collect()));
        } else {
            self.overlays.toast(self.prefs.locale.tf("free.copied", &[("n", &clips.len())]));
        }
    }

    /// Pastes the copied clips at `at` on `track` (by default the track in focus, held or
    /// first usable), where they fit nearest; they become the selection.
    pub(in crate::studio) fn free_paste(&mut self, track: Option<String>, at: f64) {
        let lang = self.prefs.locale;
        if self.free_clipboard.is_empty() || self.recording.is_some() {
            return;
        }
        let Some(track) = track.or_else(|| self.target_track()) else {
            self.overlays.toast(lang.tr("free.takeTrackFirst"));
            return;
        };
        let moderator = self.can_moderate();
        let mut clips = self.free_clipboard.clone();
        let before = clips.len();
        clips.retain(|clip| moderator || clip.recorded_by == self.prefs.name);
        if clips.is_empty() {
            self.overlays.toast(lang.tr("free.pasteOwn"));
            return;
        }
        let rules = self.free_rules(&BTreeSet::new(), 0.0);
        let order = self.track_ids();
        match paste_plan(&self.scene, &order, &clips, &track, at, &rules) {
            Ok(copies) => {
                let ids: Vec<String> = copies.iter().map(|_| free::new_id()).collect();
                let copies: Vec<Clip> = copies.into_iter().zip(&ids).map(|(copy, id)| Clip { id: id.clone(), ..copy }).collect();
                if self.free_edit(FreeOp::PasteClips(copies)) {
                    self.free_view.clips = ids.into_iter().filter(|id| free::clip(&self.scene, id).is_some()).collect();
                    self.free_view.track = Some(track);
                    if clips.len() < before {
                        self.overlays.toast(lang.tr("free.pasteOwn"));
                    }
                }
            }
            Err(why) => self.overlays.toast(lang.tr(why)),
        }
    }

    /// Deletes the selected clips; `ripple` pulls the later clips of their tracks left.
    pub(in crate::studio) fn free_delete(&mut self, ripple: bool) {
        let clips = self.selected_clips();
        if clips.is_empty() || self.recording.is_some() {
            return;
        }
        if let Some(why) = clips.iter().find_map(|clip| self.clip_refusal(clip)) {
            self.overlays.toast(self.prefs.locale.tr(why));
            return;
        }
        let ids: Vec<String> = clips.into_iter().map(|clip| clip.id).collect();
        if self.free_edit(if ripple { FreeOp::RippleDelete(ids) } else { FreeOp::DeleteClips(ids) }) {
            self.free_view.clips.clear();
        }
    }

    /// Moves the selected clips by `shift` seconds and `rows` tracks, as far as they fit.
    pub(in crate::studio) fn free_nudge(&mut self, shift: f64, rows: isize) {
        let clips: Vec<Clip> = self.selected_clips();
        if clips.is_empty() || self.recording.is_some() {
            return;
        }
        if let Some(why) = clips.iter().find_map(|clip| self.clip_refusal(clip)) {
            self.overlays.toast(self.prefs.locale.tr(why));
            return;
        }
        let order = self.track_ids();
        let Some(row) = clips.first().and_then(|clip| order.iter().position(|id| *id == clip.track)) else { return };
        let Some(target) = row.checked_add_signed(rows).filter(|target| *target < order.len()) else {
            self.overlays.toast(self.prefs.locale.tr("free.noTrackThere"));
            return;
        };
        let skip = clips.iter().map(|clip| clip.id.clone()).collect();
        let rules = self.free_rules(&skip, 0.0);
        let gesture = Gesture { grip: Grip::Body, primary: clips[0].id.clone(), clips, from: (0.0, row), to: (shift, target), gain: 1.0, snap: false, copy: false };
        let plan = plan(&self.newest_scene(), &order, &gesture, &rules);
        match plan.op {
            Some(op) => {
                self.free_edit(op);
            }
            None => self.overlays.toast(self.prefs.locale.tr(plan.note.unwrap_or("free.overlap"))),
        }
    }

    /// Alt+wheel over a clip: its gain (or the selection's, when it is selected) in steps
    /// of half a decibel, kept once the wheel rests.
    fn wheel_gain(&mut self, id: &str, direction: f32) {
        let Some(clip) = self.newest_clips(&BTreeSet::from([id.to_owned()])).pop() else { return };
        if let Some(why) = self.clip_refusal(&clip) {
            self.overlays.toast(self.prefs.locale.tr(why));
            return;
        }
        let ids: Vec<String> = if self.free_view.clips.contains(id) {
            self.selected_clips().into_iter().filter(|clip| self.can_edit_clip(clip)).map(|clip| clip.id).collect()
        } else {
            vec![id.to_owned()]
        };
        let current = match &self.free_view.wheel_gain {
            Some((same, gain, _)) if *same == ids => *gain,
            _ => {
                self.commit_wheel_gain(true);
                clip.gain
            }
        };
        let db = if current <= 0.0001 { -40.0 } else { 20.0 * current.log10() };
        let next = if db + direction * WHEEL_DB <= -40.0 { 0.0 } else { 10f32.powf((db + direction * WHEEL_DB) / 20.0) }.clamp(0.0, MAX_GAIN);
        self.free_view.wheel_gain = Some((ids, next, Instant::now()));
    }

    /// Keeps a wheel gain once the wheel rested for a moment (or at once with `now`).
    pub(in crate::studio) fn commit_wheel_gain(&mut self, now: bool) {
        let ready = self.free_view.wheel_gain.as_ref().is_some_and(|(_, _, at)| now || at.elapsed() > Duration::from_millis(450));
        if ready && let Some((ids, gain, _)) = self.free_view.wheel_gain.take() {
            self.free_edit(FreeOp::ClipGain { clips: ids, gain });
        }
    }

    /// Writes one clip as it sounds (with its track's voice) to a WAV file of the person's
    /// choice.
    fn export_clip(&mut self, id: &str) {
        let Some(clip) = free::clip(&self.scene, id).cloned() else { return };
        if !free::can_hear(&self.scene, &clip, &self.prefs.name, self.local()) || self.task.is_some() {
            return;
        }
        let track = free::track(&self.scene, &clip.track).map(|track| track.name.clone()).unwrap_or_default();
        let name = format!("{} {} {:.0}s.wav", self.scene.title, track, clip.start);
        let Some(path) = rfd::FileDialog::new().set_file_name(crate::studio::stem_name(&name)).add_filter("WAV", &["wav"]).save_file() else { return };
        self.export_clip_to(clip, path);
    }

    pub(in crate::studio) fn export_clip_to(&mut self, clip: Clip, path: PathBuf) {
        if !self.export_destination(&path) { return; }
        let (scene, store, cache) = (self.scene.clone(), self.store.clone(), self.mix_cache.clone());
        let guest = self.session.guest().cloned();
        let cancel = self.begin("task.exportingMix");
        let output = path.clone();
        self.job(move || {
            let result = (|| {
                let check = |_| {
                    ensure!(!cancel.load(Ordering::Relaxed), "Export canceled");
                    Ok(())
                };
                check(0.0)?;
                if let Some(guest) = &guest {
                    guest.check_export_recording(&store, &clip.asset, &cancel)?;
                }
                let mut mixer = Mixer::clip_cached_cancellable(&scene, &store, &clip, &cache, &cancel)?;
                let length = mixer.length();
                archive::atomic_write_cancellable(&output, &cancel, |file| mixer.output_wav(file, 0.0, length, check))?;
                Ok(output.display().to_string())
            })();
            Event::Operation(cancel, result, false)
        });
        self.task_output(&path);
    }

    /// Selects every clip on the timeline (Ctrl+A).
    pub(in crate::studio) fn free_select_all(&mut self) {
        self.free_view.clips = free::live_clips(&self.scene).map(|clip| clip.id.clone()).collect();
    }

    /// N / Shift+N: the next or previous clip in time on the track in focus (or any track).
    pub(in crate::studio) fn free_step(&mut self, forward: bool) {
        let track = self.free_view.track.clone();
        let mut clips: Vec<&Clip> = free::live_clips(&self.scene).filter(|clip| track.as_ref().is_none_or(|track| clip.track == *track)).collect();
        clips.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
        let current = self.free_view.clips.iter().next().and_then(|id| clips.iter().position(|clip| clip.id == *id));
        let position = self.transport.position;
        let target = match current {
            Some(index) if forward => clips.get(index + 1),
            Some(index) => index.checked_sub(1).and_then(|index| clips.get(index)),
            None if forward => clips.iter().find(|clip| clip.start > position + 0.01),
            None => clips.iter().rev().find(|clip| clip.start < position - 0.01),
        };
        if let Some(clip) = target.map(|clip| (*clip).clone()) {
            self.free_view.clips = BTreeSet::from([clip.id.clone()]);
            self.free_view.track = Some(clip.track.clone());
            self.seek(clip.start);
        }
    }

    /// The Free studio keys (the shared ones, Space, R, J/K/L, F and undo, stay where they
    /// are). Returns whether the arrows were used, so that they do not seek as well.
    pub(in crate::studio) fn free_hotkeys(&mut self, ctx: &Context) -> bool {
        let plain = |key: egui::Key| ctx.input(|i| i.key_pressed(key) && !i.modifiers.command && !i.modifiers.alt);
        let command = |key: egui::Key| ctx.input(|i| i.key_pressed(key) && i.modifiers.command && !i.modifiers.alt);
        let idle = self.recording.is_none();
        if plain(egui::Key::S) && idle {
            self.free_split(self.transport.position, None);
        }
        if plain(egui::Key::N) {
            self.free_step(!ctx.input(|i| i.modifiers.shift));
        }
        if plain(egui::Key::Enter)
            && let Some(id) = self.free_view.clips.iter().next().cloned()
        {
            self.audition_clip(&id);
        }
        // Copy, cut and paste arrive as their own events from the system's shortcuts, and as
        // keys elsewhere (tests, other platforms). Shift+Delete is a cut on Windows: here it
        // deletes with ripple.
        let (copy, cut, paste, shift) = ctx.input(|i| {
            let has = |wanted: fn(&egui::Event) -> bool| i.events.iter().any(wanted);
            (
                has(|event| matches!(event, egui::Event::Copy)),
                has(|event| matches!(event, egui::Event::Cut)),
                has(|event| matches!(event, egui::Event::Paste(_) | egui::Event::PasteImage(_))),
                i.modifiers.shift,
            )
        });
        let ripple_cut = cut && shift && !ctx.input(|i| i.modifiers.command);
        if copy || command(egui::Key::C) {
            self.free_copy(false);
        }
        if cut && !ripple_cut || command(egui::Key::X) {
            self.free_copy(true);
        }
        if paste || command(egui::Key::V) {
            self.free_paste(None, self.transport.position);
        }
        if command(egui::Key::D) && idle {
            // Duplicate: a copy right after the selection.
            let clips = self.selected_clips();
            if let Some(end) = clips.iter().map(|clip| clip.end()).reduce(f64::max) {
                let saved = std::mem::replace(&mut self.free_clipboard, clips.clone());
                let track = clips.iter().filter_map(|clip| self.track_ids().iter().position(|id| *id == clip.track).map(|row| (row, clip.track.clone()))).min().map(|(_, track)| track);
                self.free_paste(track, end);
                self.free_clipboard = saved;
            }
        }
        if command(egui::Key::A) {
            self.free_select_all();
        }
        let delete = ctx.input(|i| (i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace)) && !i.modifiers.command);
        if delete || ripple_cut {
            self.free_delete(shift);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.free_view.gesture.take().is_none() {
                self.free_view.clips.clear();
            }
        }
        // Arrows nudge the selection (Shift: by a second; Alt+↑/↓: to the next track).
        if self.free_view.clips.is_empty() || !idle {
            return false;
        }
        let step: f64 = ctx.input(|i| if i.modifiers.shift { 1.0 } else { 0.1 });
        let (shift, rows) = ctx.input(|i| {
            if i.modifiers.command {
                (0.0, 0)
            } else if i.modifiers.alt && i.key_pressed(egui::Key::ArrowUp) {
                (0.0, -1)
            } else if i.modifiers.alt && i.key_pressed(egui::Key::ArrowDown) {
                (0.0, 1)
            } else if i.modifiers.alt {
                (0.0, 0)
            } else if i.key_pressed(egui::Key::ArrowLeft) {
                (-step, 0)
            } else if i.key_pressed(egui::Key::ArrowRight) {
                (step, 0)
            } else {
                (0.0, 0)
            }
        });
        if shift != 0.0 || rows != 0 {
            self.free_nudge(shift, rows);
            return true;
        }
        false
    }
}

/// The ruler's step at `zoom` for a timeline of `seconds` (marks at least 70 px apart).
fn ruler_step(zoom: f32, seconds: f64) -> f64 {
    [1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0].into_iter().find(|step| step * f64::from(zoom) >= 70.0).unwrap_or(120.0).max((seconds / 1500.0).ceil())
}

/// `L 30`, `C`, `R 45`.
pub(in crate::studio) fn pan_text(pan: f32) -> String {
    let value = (pan * 100.0).round() as i32;
    match value {
        0 => "C".into(),
        value if value < 0 => format!("L {}", -value),
        value => format!("R {value}"),
    }
}

/// A rounded rectangle filled with a vertical gradient.
fn paint_fill_rect(painter: &egui::Painter, rect: Rect, radius: CornerRadius, top: Color32, bottom: Color32) {
    let mut mesh = egui::epaint::Mesh::default();
    let mut tessellator = egui::epaint::Tessellator::new(painter.ctx().pixels_per_point(), egui::epaint::TessellationOptions::default(), [1, 1], Vec::new());
    tessellator.tessellate_rect(&egui::epaint::RectShape::filled(rect, radius, Color32::WHITE), &mut mesh);
    for vertex in &mut mesh.vertices {
        let t = ((vertex.pos.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
        vertex.color = widgets::lerp_color(top, bottom, t).gamma_multiply(vertex.color.a() as f32 / 255.0);
    }
    painter.add(Shape::mesh(mesh));
}

/// The waveform of the part of the recording a clip plays, one column per pixel, scaled by
/// its gain and fades; what the gain pushes past full height shows in `loud`.
#[allow(clippy::too_many_arguments)]
fn paint_clip_wave(painter: &egui::Painter, rect: Rect, wave: &waves::Wave, zoom: f32, clip: &Clip, gain: f32, color: Color32, loud: Color32) {
    let clip_rect = painter.clip_rect().intersect(rect);
    if !clip_rect.is_positive() || wave.peaks.is_empty() {
        return;
    }
    let per_second = waves::PEAKS_PER_SECOND;
    let scale = (rect.height() - 6.0).max(2.0);
    let mid = rect.center().y;
    let (fade_in, fade_out) = (clip.fade_in, clip.fade_out);
    let length = clip.length();
    let first = (clip_rect.left() - rect.left()).floor().max(0.0) as i64;
    let last = (clip_rect.right() - rect.left()).ceil() as i64;
    let mut mesh = egui::epaint::Mesh::default();
    for x in first..last {
        let time = x as f64 / f64::from(zoom);
        if time > length {
            break;
        }
        let from = ((clip.source_in + time) * per_second).floor() as usize;
        let to = (((clip.source_in + (x + 1) as f64 / f64::from(zoom)) * per_second).floor() as usize).max(from + 1).min(wave.peaks.len());
        if from >= wave.peaks.len() {
            break;
        }
        let peak = wave.peaks[from..to].iter().copied().fold(0.0_f32, f32::max);
        let level = peak * gain * free::envelope(time, length, fade_in, fade_out) as f32;
        let height = (level.min(1.0) * scale).max(1.0);
        let left = rect.left() + x as f32;
        mesh.add_colored_rect(Rect::from_min_max(Pos2::new(left, mid - height / 2.0), Pos2::new(left + 1.0, mid + height / 2.0)), color);
        // Where the gain pushes the sound past full scale: marks at both ends of the column.
        if level > 1.0 {
            for y in [mid - height / 2.0, mid + height / 2.0 - 2.0] {
                mesh.add_colored_rect(Rect::from_min_max(Pos2::new(left, y), Pos2::new(left + 1.0, y + 2.0)), loud);
            }
        }
    }
    painter.add(Shape::mesh(mesh));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(id: &str, track: &str, start: f64, length: f64) -> Clip {
        Clip { id: id.into(), source_in: 1.0, source_out: 1.0 + length, ..free::recorded_clip(track, format!("recordings/{id}.wav"), 10.0, start, "Ann", None, None) }
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn a_shift_stops_at_the_nearest_gap_and_never_before_zero() {
        // A 2 s clip at 5 s; a neighbour from 8 to 10 s and another from 1 to 3 s.
        let spans = vec![(8.0, 10.0), (1.0, 3.0)];
        let one = |wanted| free_shift(&[(5.0, 2.0, spans.clone())], wanted);
        assert!(near(one(0.5), 0.5), "Free space");
        assert!(near(one(1.0), 1.0), "Touching is fine");
        assert!(near(one(2.0), 1.0), "Stops at the neighbour");
        assert!(near(one(3.5), 5.0), "Past the middle of the neighbour it jumps behind it");
        assert!(near(one(-1.5), -1.5), "Free space before");
        assert!(near(one(-2.5), -2.0), "Stops at the earlier neighbour");
        assert!(near(one(-4.5), -2.0), "Before the neighbour there is no room (0 to 1 s): it stays after it");
        assert!(near(one(-10.0), -2.0), "Never before the timeline either");
        // A group shifts as one: each member's own neighbours count.
        let group = [(5.0, 1.0, vec![(7.0, 9.0)]), (2.0, 1.0, vec![(0.0, 1.0)])];
        assert!(near(free_shift(&group, 1.5), 1.0));
        assert!(near(free_shift(&group, -2.0), -1.0), "The second clip stops at its neighbour's end");
        assert!(near(free_shift(&[(1.0, 1.0, Vec::new())], -5.0), -1.0), "Never before the timeline");
    }

    #[test]
    fn grouped_shifts_match_individual_spans_at_exact_and_near_gaps() {
        let moving = [(2.0, 1.0, "a"), (0.0, 0.5, "b"), (6.0, 0.5, "a")];
        let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
        for gap in [0.0, 0.25, 0.5 - 1.5 * EPSILON, 0.5 - EPSILON, 0.5, 0.5 + EPSILON, 1.0, 2.0] {
            scene.clips = vec![
                clip("late", "a", 7.0 + gap, 1.0),
                clip("early", "a", 6.0, 1.0),
                clip("other", "b", 2.0, 1.0),
                clip("skip", "a", 0.0, 2.0),
            ];
            for skip in [BTreeSet::new(), BTreeSet::from(["skip"])] {
                let reference: Vec<_> = moving.iter().map(|&(start, length, track)| (start, length, spans_on(&scene, track, &skip))).collect();
                for wanted in [-2.0, 0.0, 0.9, 1.0 - EPSILON, 1.0, 1.0 + EPSILON, 1.1, 2.0, 3.0, 4.0, 6.0] {
                    assert_eq!(group_shift(&scene, &moving, &skip, wanted), free_shift(&reference, wanted), "gap {gap}, wanted {wanted}");
                }
            }
        }
    }

    #[test]
    fn sparse_groups_stop_at_the_same_gaps_as_pairwise_search() {
        let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
        let skip = BTreeSet::new();
        let mut seed = 193u32;
        let mut pick = |n| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) % n
        };
        for _ in 0..50 {
            scene.clips = (0..18).rev().map(|i| {
                let start = 2.0 * i as f64 + pick(6) as f64 / 8.0;
                clip(&i.to_string(), if pick(2) == 1 { "a" } else { "b" }, start, (pick(8) + 1) as f64 / 8.0)
            }).collect();
            let moving: Vec<_> = (0..9).map(|i| {
                let start = 2.0 * i as f64 + pick(4) as f64 * EPSILON / 2.0;
                (start, (pick(8) + 1) as f64 / 8.0, if pick(2) == 1 { "a" } else { "b" })
            }).collect();
            let reference: Vec<_> = moving.iter().map(|&(start, length, track)| (start, length, spans_on(&scene, track, &skip))).collect();
            for i in -5..70 {
                let wanted = i as f64 * 0.5 + pick(4) as f64 * EPSILON / 2.0;
                assert_eq!(group_shift(&scene, &moving, &skip, wanted), free_shift(&reference, wanted), "wanted {wanted}");
            }
        }
    }

    #[test]
    fn large_snap_groups_preserve_the_first_target_and_grid_priority() {
        let mut targets = vec![1.25, 0.75, 1.25, 0.75];
        targets.extend((10..50).map(f64::from));
        for shift in [0.0, 0.1, -0.1, 0.25, -0.25] {
            for grid in [0.0, 1.0, 1.25] {
                let one = snap_shift(&[1.0], &targets, grid, shift, 0.5);
                assert_eq!(snap_shift(&[1.0; 40], &targets, grid, shift, 0.5), one);
            }
        }
        assert_eq!(snap_shift(&[1.0; 40], &targets, 0.0, 0.0, 0.5), 0.25);
        targets.swap(0, 1);
        assert_eq!(snap_shift(&[1.0; 40], &targets, 0.0, 0.0, 0.5), -0.25);
    }

    #[test]
    fn a_dense_group_can_land_after_a_full_track_or_slide_to_its_edge() {
        let n = free::MAX_CLIPS / 2;
        let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
        scene.clips = (0..n).map(|i| clip(&i.to_string(), "a", i as f64, 1.0)).collect();
        let moving: Vec<_> = (0..n).map(|i| (i as f64, 1.0, "a")).collect();
        let skip = BTreeSet::new();
        assert_eq!(group_shift(&scene, &moving, &skip, n as f64 + 1.0), n as f64 + 1.0);
        assert_eq!(group_shift(&scene, &moving, &skip, 0.0), n as f64);
    }

    #[test]
    fn snapping_pulls_the_nearest_edge_and_prefers_clips_to_the_grid() {
        // Edges at 1 and 3 s moving by 0.95 s: 1.95 snaps to the target at 2 s.
        assert!(near(snap_shift(&[1.0, 3.0], &[2.0], 0.0, 0.95, 0.1), 1.0));
        // Out of reach: no pull.
        assert!(near(snap_shift(&[1.0, 3.0], &[2.5], 0.0, 0.95, 0.1), 0.95));
        // A grid line pulls when nothing else is near.
        assert!(near(snap_shift(&[1.0], &[], 1.0, 0.97, 0.1), 1.0));
        // A clip edge 0.03 away beats a grid line 0.03 away.
        assert!(near(snap_shift(&[0.0], &[2.06], 1.0, 2.03, 0.1), 2.06));
    }

    #[test]
    fn trims_stay_within_the_recording_the_timeline_and_the_neighbours() {
        // Plays 1 s to 3 s of a 10 s recording, from 5 s.
        let take = clip("a", "t", 5.0, 2.0);
        assert_eq!(trim_limits(&take, &[], false), (4.0, 7.0 - MIN_CLIP));
        assert_eq!(trim_limits(&take, &[(0.0, 4.5)], false), (4.5, 7.0 - MIN_CLIP));
        assert_eq!(trim_limits(&take, &[], true), (5.0 + MIN_CLIP, 14.0));
        assert_eq!(trim_limits(&take, &[(9.0, 12.0), (20.0, 21.0)], true), (5.0 + MIN_CLIP, 9.0));
        let early = clip("b", "t", 0.5, 2.0);
        assert_eq!(trim_limits(&early, &[], false).0, 0.0, "Not before the timeline");
        let next = trimmed(&Clip { fade_in: 1.0, fade_out: 1.0, ..take.clone() }, 5.5, 6.5);
        assert!(near(next.source_in, 1.5) && near(next.source_out, 2.5) && near(next.fade_in + next.fade_out, 1.0));
    }

    #[test]
    fn fades_and_gain_follow_the_handles() {
        let take = Clip { fade_out: 0.5, ..clip("a", "t", 5.0, 2.0) };
        assert!(near(fade_length(&take, false, 5.25), 0.25));
        assert!(near(fade_length(&take, false, 9.0), 1.5), "Up to the fade out");
        assert!(near(fade_length(&take, false, 4.0), 0.0));
        assert!(near(fade_length(&take, true, 6.0), 1.0));
        for gain in [0.0, 0.5, 1.0, 2.0, MAX_GAIN] {
            let back = gain_at(gain_height(gain));
            assert!((back - gain).abs() < gain * 0.02 + 0.001, "{gain} → {back}");
        }
        assert!((gain_height(1.0) - 12.0 / 52.0).abs() < 1e-6, "Unity near the top");
        assert_eq!((gain_height(0.0), gain_at(1.0)), (1.0, 0.0), "Silence at the bottom");
        assert_eq!(decibels(1.0), "0 dB");
        assert_eq!(decibels(2.0), "+6.0 dB");
        assert_eq!(decibels(0.0), "−∞ dB");
        assert_eq!(pan_text(-0.3), "L 30");
    }

    fn scene() -> Scene {
        let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
        let mut a = FreeTrack::new("a".into(), "A".into());
        a.claimed_by = Some("Ann".into());
        let mut b = FreeTrack::new("b".into(), "B".into());
        b.claimed_by = Some("Bob".into());
        scene.tracks = vec![a, b, FreeTrack::new("c".into(), "C".into())];
        scene.clips = vec![clip("one", "a", 0.0, 2.0), clip("two", "a", 5.0, 2.0), Clip { recorded_by: "Bob".into(), ..clip("three", "b", 1.0, 3.0) }];
        scene.validate().expect("valid");
        scene
    }

    fn rules<'a>(me: &'a str, moderator: bool) -> Rules<'a> {
        Rules { me, moderator, recorders: BTreeMap::new(), targets: vec![0.0], grid: 0.0, tolerance: 0.05 }
    }

    fn gesture(grip: Grip, clips: Vec<Clip>, from: (f64, usize), to: (f64, usize)) -> Gesture {
        Gesture { grip, primary: clips[0].id.clone(), clips, from, to, gain: 1.0, snap: false, copy: false }
    }

    #[test]
    fn snapped_trim_keeps_absolute_time_for_both_edges() {
        let scene = scene();
        let order = ["a", "b", "c"].map(String::from);
        let two = free::clip(&scene, "two").unwrap();
        let mut rules = rules("Ann", false);
        rules.targets = vec![5.5, 6.5];
        for (grip, from, to, start, end) in [
            (Grip::Start, 5.0, 5.47, 5.5, 7.0),
            (Grip::Start, 5.0, 4.6, 4.6, 7.0),
            (Grip::End, 7.0, 6.54, 5.0, 6.5),
            (Grip::End, 7.0, 8.0, 5.0, 8.0),
        ] {
            let mut drag = gesture(grip, vec![two.clone()], (from, 0), (to, 0));
            drag.snap = true;
            let planned = plan(&scene, &order, &drag, &rules);
            assert_eq!(planned.note, None);
            assert!(matches!(planned.op, Some(FreeOp::TrimClip { .. })));
            assert!(near(planned.clips[0].start, start));
            assert!(near(planned.clips[0].end(), end));
        }
    }

    #[test]
    fn a_drag_plans_the_edit_the_rules_allow() {
        let scene = scene();
        let order: Vec<String> = ["a", "b", "c"].map(String::from).into();
        let two = free::clip(&scene, "two").cloned().expect("clip");
        // Into the earlier clip: stops where it ends.
        let plan = plan(&scene, &order, &gesture(Grip::Body, vec![two.clone()], (6.0, 0), (2.5, 0)), &rules("Ann", false));
        assert_eq!(plan.op, Some(FreeOp::MoveClips(vec![ClipMove { clip: "two".into(), track: "a".into(), start: 2.0 }])));
        assert_eq!(plan.note, Some("free.gapOnly"));
        // To Bob's track: refused for Ann, who keeps her track; the host may.
        let down = gesture(Grip::Body, vec![two.clone()], (6.0, 0), (7.0, 1));
        let refused = super::plan(&scene, &order, &down, &rules("Ann", false));
        assert_eq!(refused.note, Some("free.trackHeld"));
        assert!(refused.clips.iter().all(|clip| clip.track == "a"));
        let allowed = super::plan(&scene, &order, &down, &rules("Host", true));
        assert_eq!(allowed.op, Some(FreeOp::MoveClips(vec![ClipMove { clip: "two".into(), track: "b".into(), start: 6.0 }])));
        // Copying leaves the original: a paste at the new place.
        let copy = Gesture { copy: true, ..gesture(Grip::Body, vec![two.clone()], (6.0, 0), (9.0, 0)) };
        match super::plan(&scene, &order, &copy, &rules("Ann", false)).op {
            Some(FreeOp::PasteClips(copies)) => assert!(copies.len() == 1 && copies[0].id.is_empty() && near(copies[0].start, 8.0)),
            other => panic!("{other:?}"),
        }
        // Trimming the start left stops at the first clip; the end stops where the recording does.
        let trim = super::plan(&scene, &order, &gesture(Grip::Start, vec![two.clone()], (5.0, 0), (1.0, 0)), &rules("Ann", false));
        assert_eq!(trim.op, Some(FreeOp::TrimClip { clip: "two".into(), start: 4.0, end: 7.0 }), "The recording starts at 4 s");
        let trim = super::plan(&scene, &order, &gesture(Grip::End, vec![two.clone()], (7.0, 0), (30.0, 0)), &rules("Ann", false));
        assert_eq!(trim.op, Some(FreeOp::TrimClip { clip: "two".into(), start: 5.0, end: 14.0 }));
        assert_eq!(trim.note, Some("free.recordingEnds"));
        // A fade handle dragged in, and a gain line moved up.
        let fade = super::plan(&scene, &order, &gesture(Grip::FadeIn, vec![two.clone()], (5.0, 0), (5.4, 0)), &rules("Ann", false));
        assert_eq!(fade.op, Some(FreeOp::ClipFades { clip: "two".into(), fade_in: 0.4, fade_out: 0.0 }));
        let gain = Gesture { gain: 2.0, ..gesture(Grip::Gain, vec![two], (5.0, 0), (5.0, 0)) };
        assert_eq!(super::plan(&scene, &order, &gain, &rules("Ann", false)).op, Some(FreeOp::ClipGain { clips: vec!["two".into()], gain: 2.0 }));
    }

    #[test]
    fn moving_against_time_zero_is_not_a_collision() {
        let scene = scene();
        let order = ["a", "b", "c"].map(String::from);
        let one = free::clip(&scene, "one").unwrap().clone();
        let drag = gesture(Grip::Body, vec![one], (1.0, 0), (0.3, 0));
        let planned = plan(&scene, &order, &drag, &rules("Ann", false));
        assert_eq!(planned.note, Some("free.timelineEdge"));
        assert_eq!(planned.op, None);
    }

    #[test]
    fn multi_track_paste_does_not_fold_overlapping_rows_onto_the_last_track() {
        let scene = scene();
        let order = ["a", "b", "c"].map(String::from);
        let clips = [clip("one", "a", 0.0, 2.0), clip("three", "b", 1.0, 3.0)];
        assert_eq!(paste_plan(&scene, &order, &clips, "c", 5.0, &rules("Host", true)), Err("free.noTrackThere"));
        let placed = paste_plan(&scene, &order, &clips, "b", 5.0, &rules("Host", true)).unwrap();
        assert_eq!((&*placed[0].track, &*placed[1].track), ("b", "c"));
        assert!(near(placed[1].start - placed[0].start, 1.0));
    }

    #[test]
    fn pastes_land_on_the_chosen_track_where_they_fit() {
        let scene = scene();
        let order: Vec<String> = ["a", "b", "c"].map(String::from).into();
        let copies = vec![free::clip(&scene, "one").cloned().expect("clip")];
        // At 1 s on track A the first clip is in the way: the copy goes right after it.
        let placed = paste_plan(&scene, &order, &copies, "a", 1.0, &rules("Ann", false)).expect("placed");
        assert!(near(placed[0].start, 2.0) && placed[0].track == "a" && placed[0].id.is_empty());
        assert_eq!(paste_plan(&scene, &order, &copies, "b", 1.0, &rules("Ann", false)), Err("free.trackHeld"));
        let placed = paste_plan(&scene, &order, &copies, "c", 1.0, &rules("Host", true)).expect("placed");
        assert!(near(placed[0].start, 1.0) && placed[0].track == "c");
    }
}

#[cfg(test)]
mod command_tests;
