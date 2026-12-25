//! Embedded subtitles of Matroska videos: ASS, SSA or SRT tracks, rebuilt as
//! a subtitle document for the regular subtitle parser. Frames may be laced
//! and zlib- or header-stripping-compressed.
use crate::subtitles::Format;
use anyhow::{Context, Result, bail, ensure};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

const SEGMENT: u64 = 0x1853_8067;
const INFO: u64 = 0x1549_A966;
const TIMECODE_SCALE: u64 = 0x2A_D7B1;
const TRACKS: u64 = 0x1654_AE6B;
const TRACK_ENTRY: u64 = 0xAE;
const TRACK_NUMBER: u64 = 0xD7;
const TRACK_TYPE: u64 = 0x83;
const CODEC_ID: u64 = 0x86;
const CODEC_PRIVATE: u64 = 0x63A2;
const CONTENT_ENCODINGS: u64 = 0x6D80;
const CONTENT_ENCODING: u64 = 0x6240;
const CONTENT_ENCODING_ORDER: u64 = 0x5031;
const CONTENT_ENCODING_SCOPE: u64 = 0x5032;
const CONTENT_ENCODING_TYPE: u64 = 0x5033;
const CONTENT_COMPRESSION: u64 = 0x5034;
const CONTENT_COMP_ALGO: u64 = 0x4254;
const CONTENT_COMP_SETTINGS: u64 = 0x4255;
const LANGUAGE: u64 = 0x22_B59C;
const LANGUAGE_BCP47: u64 = 0x22_B59D;
const NAME: u64 = 0x536E;
const FLAG_DEFAULT: u64 = 0x88;
const FLAG_FORCED: u64 = 0x55AA;
const CLUSTER: u64 = 0x1F43_B675;
const CLUSTER_TIMECODE: u64 = 0xE7;
const SIMPLE_BLOCK: u64 = 0xA3;
const BLOCK_GROUP: u64 = 0xA0;
const BLOCK: u64 = 0xA1;
const BLOCK_DURATION: u64 = 0x9B;
const UNKNOWN: u64 = u64::MAX;
/// Subtitle documents above this size are refused, as in the original.
const MAX_TEXT: usize = 20 * 1024 * 1024;
/// More frames than any real track has, typesetting included.
const MAX_EVENTS: usize = 200_000;

struct Reader {
    file: BufReader<File>,
    position: u64,
}

impl Reader {
    fn byte(&mut self) -> Result<u8> {
        let mut byte = [0u8; 1];
        self.file.read_exact(&mut byte)?;
        self.position += 1;
        Ok(byte[0])
    }

    /// An EBML variable-length integer; `keep` keeps the length marker (element IDs).
    fn vint(&mut self, keep: bool) -> Result<u64> {
        let first = self.byte()?;
        ensure!(first != 0, "Invalid Matroska element");
        let length = first.leading_zeros() as usize + 1;
        let mut value = u64::from(if keep { first } else { first & 0xFFu8.checked_shr(length as u32).unwrap_or(0) });
        let mut all_ones = value == u64::from(0xFFu8.checked_shr(length as u32).unwrap_or(0));
        for _ in 1..length {
            let next = self.byte()?;
            all_ones &= next == 0xFF;
            value = value << 8 | u64::from(next);
        }
        Ok(if !keep && all_ones { UNKNOWN } else { value })
    }

    fn header(&mut self) -> Result<(u64, u64)> {
        Ok((self.vint(true)?, self.vint(false)?))
    }

    fn bytes(&mut self, size: u64) -> Result<Vec<u8>> {
        ensure!(size <= 64 << 20, "Matroska element is too large");
        let mut data = vec![0u8; size as usize];
        self.file.read_exact(&mut data)?;
        self.position += size;
        Ok(data)
    }

    fn skip(&mut self, size: u64) -> Result<()> {
        ensure!(size != UNKNOWN, "Unsupported Matroska layout");
        self.file.seek_relative(size as i64)?;
        self.position += size;
        Ok(())
    }
}

fn uint(data: &[u8]) -> u64 {
    data.iter().fold(0, |value, byte| value << 8 | u64::from(*byte))
}

/// Children of an in-memory master element.
fn children(data: &[u8]) -> Vec<(u64, &[u8])> {
    let mut found = Vec::new();
    let mut at = 0;
    let vint = |at: &mut usize, keep: bool| -> Option<u64> {
        let first = *data.get(*at)?;
        if first == 0 {
            return None;
        }
        let length = first.leading_zeros() as usize + 1;
        let mut value = u64::from(if keep { first } else { first & 0xFFu8.checked_shr(length as u32).unwrap_or(0) });
        for index in 1..length {
            value = value << 8 | u64::from(*data.get(*at + index)?);
        }
        *at += length;
        Some(value)
    };
    while at < data.len() {
        let (Some(id), Some(size)) = (vint(&mut at, true), vint(&mut at, false)) else { break };
        let end = at.saturating_add(size as usize).min(data.len());
        found.push((id, &data[at..end]));
        at = end;
    }
    found
}

/// One text subtitle track of a Matroska file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubtitleTrack {
    pub number: u64,
    pub language: String,
    pub name: String,
    pub codec: String,
    pub default: bool,
    pub forced: bool,
}

/// How a track's frames were compressed before muxing.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Compression {
    Zlib,
    /// Bytes removed from the start of every frame.
    Stripped(Vec<u8>),
}

struct Track {
    info: SubtitleTrack,
    format: Format,
    header: String,
    /// Frame decodings, in the order to undo them.
    encodings: Vec<Compression>,
}

struct Event {
    start: u64,
    duration: Option<u64>,
    data: Vec<u8>,
}

/// Inflates zlib data, refusing more than [`MAX_TEXT`] bytes.
fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(data).take(MAX_TEXT as u64 + 1).read_to_end(&mut out).ok()?;
    (out.len() <= MAX_TEXT).then_some(out)
}

fn decode(encodings: &[Compression], data: &[u8]) -> Option<Vec<u8>> {
    let mut data = data.to_vec();
    for encoding in encodings {
        data = match encoding {
            Compression::Zlib => inflate(&data)?,
            Compression::Stripped(prefix) => [prefix.as_slice(), &data].concat(),
        };
    }
    Some(data)
}

/// The frame encodings of a track and whether they cover the codec private
/// data; `None` for encryption or unknown algorithms.
fn encodings(data: &[u8]) -> Option<(Vec<Compression>, Vec<Compression>)> {
    let mut found = Vec::new();
    for (id, encoding) in children(data) {
        if id != CONTENT_ENCODING {
            continue;
        }
        let fields = children(encoding);
        let get = |wanted: u64| fields.iter().find(|(id, _)| *id == wanted).map(|(_, data)| *data);
        let order = get(CONTENT_ENCODING_ORDER).map_or(0, uint);
        let scope = get(CONTENT_ENCODING_SCOPE).map_or(1, uint);
        if get(CONTENT_ENCODING_TYPE).map_or(0, uint) != 0 {
            return None;
        }
        let compression = children(get(CONTENT_COMPRESSION).unwrap_or_default());
        let get = |wanted: u64| compression.iter().find(|(id, _)| *id == wanted).map(|(_, data)| *data);
        let method = match get(CONTENT_COMP_ALGO).map_or(0, uint) {
            0 => Compression::Zlib,
            3 => Compression::Stripped(get(CONTENT_COMP_SETTINGS).unwrap_or_default().to_vec()),
            _ => return None,
        };
        found.push((order, scope, method));
    }
    // Undo the last applied encoding first.
    found.sort_by_key(|(order, ..)| std::cmp::Reverse(*order));
    let pick = |bit: u64| found.iter().filter(|(_, scope, _)| scope & bit != 0).map(|(.., method)| method.clone()).collect();
    Some((pick(1), pick(2)))
}

fn subtitle_tracks_in(tracks: &[u8]) -> Vec<Track> {
    let mut found = Vec::new();
    for (id, entry) in children(tracks) {
        if id != TRACK_ENTRY {
            continue;
        }
        let fields = children(entry);
        let get = |wanted: u64| fields.iter().find(|(id, _)| *id == wanted).map(|(_, data)| *data);
        if get(TRACK_TYPE).map(uint) != Some(0x11) {
            continue;
        }
        let Some((frames, private)) = encodings(get(CONTENT_ENCODINGS).unwrap_or_default()) else { continue };
        let text = |data: &[u8]| String::from_utf8_lossy(data).trim_end_matches('\0').to_owned();
        let codec = text(get(CODEC_ID).unwrap_or_default());
        let format = match codec.as_str() {
            "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA" => Format::Ass,
            "S_TEXT/UTF8" => Format::Srt,
            _ => continue,
        };
        let Some(number) = get(TRACK_NUMBER).map(uint) else { continue };
        let Some(header) = decode(&private, get(CODEC_PRIVATE).unwrap_or_default()) else { continue };
        let language = get(LANGUAGE_BCP47).or(get(LANGUAGE)).map(text).unwrap_or_else(|| "eng".into());
        found.push(Track {
            info: SubtitleTrack {
                number,
                language: if language == "und" { String::new() } else { language },
                name: get(NAME).map(text).unwrap_or_default(),
                codec,
                default: get(FLAG_DEFAULT).is_none_or(|flag| uint(flag) != 0),
                forced: get(FLAG_FORCED).is_some_and(|flag| uint(flag) != 0),
            },
            format,
            header: String::from_utf8_lossy(&header).into_owned(),
            encodings: frames,
        });
    }
    found
}

/// The track number of a Block or SimpleBlock and the length of its vint.
fn block_track(data: &[u8]) -> Option<(u64, usize)> {
    let first = *data.first()?;
    if first == 0 {
        return None;
    }
    let length = first.leading_zeros() as usize + 1;
    let mut number = u64::from(first & 0xFFu8.checked_shr(length as u32).unwrap_or(0));
    for index in 1..length {
        number = number << 8 | u64::from(*data.get(index)?);
    }
    Some((number, length))
}

/// The relative timecode and frames of a block, unpacking Xiph, fixed-size
/// and EBML lacing.
fn block(data: &[u8], track: u64) -> Option<(i16, Vec<&[u8]>)> {
    let (number, length) = block_track(data)?;
    if number != track || data.len() < length + 3 {
        return None;
    }
    let relative = i16::from_be_bytes([data[length], data[length + 1]]);
    let lacing = data[length + 2] & 0x06;
    let body = &data[length + 3..];
    if lacing == 0 {
        return Some((relative, vec![body]));
    }
    let count = usize::from(*body.first()?) + 1;
    let mut at = 1;
    let mut sizes = Vec::with_capacity(count);
    match lacing {
        // Xiph: each size as a run of 255s and a final byte.
        0x02 => {
            for _ in 1..count {
                let mut size = 0usize;
                loop {
                    let byte = *body.get(at)?;
                    at += 1;
                    size += usize::from(byte);
                    if byte != 255 {
                        break;
                    }
                }
                sizes.push(size);
            }
        }
        // EBML: the first size, then signed differences.
        0x06 => {
            let vint = |at: &mut usize| -> Option<(u64, usize)> {
                let first = *body.get(*at)?;
                if first == 0 {
                    return None;
                }
                let length = first.leading_zeros() as usize + 1;
                let mut value = u64::from(first & 0xFFu8.checked_shr(length as u32).unwrap_or(0));
                for index in 1..length {
                    value = value << 8 | u64::from(*body.get(*at + index)?);
                }
                *at += length;
                Some((value, length))
            };
            let (first, _) = vint(&mut at)?;
            let mut size = i64::try_from(first).ok()?;
            sizes.push(usize::try_from(size).ok()?);
            for _ in 2..count {
                let (raw, length) = vint(&mut at)?;
                let bias = (1i64 << (7 * length - 1)) - 1;
                size += i64::try_from(raw).ok()? - bias;
                sizes.push(usize::try_from(size).ok()?);
            }
        }
        // Fixed: equal sizes.
        _ => {
            let each = (body.len() - at) / count;
            sizes.resize(count - 1, each);
        }
    }
    let used: usize = sizes.iter().sum();
    let last = body.len().checked_sub(at + used)?;
    sizes.push(last);
    let mut frames = Vec::with_capacity(count);
    for size in sizes {
        frames.push(body.get(at..at + size)?);
        at += size;
    }
    Some((relative, frames))
}

fn clock(nanoseconds: f64, ass: bool) -> String {
    let total = (nanoseconds / 1e6).round().max(0.0) as u64;
    let (hours, minutes, seconds, millis) = (total / 3_600_000, total / 60_000 % 60, total / 1000 % 60, total % 1000);
    if ass {
        format!("{hours}:{minutes:02}:{seconds:02}.{:02}", millis / 10)
    } else {
        format!("{hours:02}:{minutes:02}:{seconds:02},{millis:03}")
    }
}

fn open(path: &Path) -> Result<(Reader, u64)> {
    let length = std::fs::metadata(path)?.len();
    let mut reader = Reader { file: BufReader::with_capacity(1 << 16, File::open(path)?), position: 0 };
    let (id, size) = reader.header()?;
    ensure!(id == 0x1A45_DFA3, "Not a Matroska file");
    reader.skip(size)?;
    let (id, _) = reader.header()?;
    ensure!(id == SEGMENT, "Matroska segment is missing");
    Ok((reader, length))
}

/// The text subtitle tracks of a Matroska file, in file order.
pub fn subtitle_tracks(path: &Path) -> Result<Vec<SubtitleTrack>> {
    let (mut reader, length) = open(path)?;
    while reader.position + 2 < length {
        let Ok((id, size)) = reader.header() else { break };
        match id {
            TRACKS => return Ok(subtitle_tracks_in(&reader.bytes(size)?).into_iter().map(|track| track.info).collect()),
            // The track list precedes the first cluster.
            CLUSTER => break,
            _ => reader.skip(size)?,
        }
    }
    Ok(Vec::new())
}

/// The default (or else first) embedded text subtitle track of a Matroska
/// file, as a subtitle document.
pub fn embedded_subtitles(path: &Path) -> Result<Option<(String, Format)>> {
    track_subtitles(path, None)
}

/// One embedded text subtitle track by number (`None`: the default one), as
/// a subtitle document.
pub fn track_subtitles(path: &Path, number: Option<u64>) -> Result<Option<(String, Format)>> {
    let (mut reader, length) = open(path)?;
    let mut scale = 1_000_000u64;
    let mut track: Option<Track> = None;
    let mut cluster = 0u64;
    let mut events: Vec<Event> = Vec::new();
    let mut group_end: Option<u64> = None;
    let mut pending: Vec<Event> = Vec::new();
    let mut size_total = 0usize;
    while reader.position + 2 < length {
        if let Some(end) = group_end
            && reader.position >= end
        {
            group_end = None;
            events.append(&mut pending);
        }
        let Ok((id, size)) = reader.header() else { break };
        match id {
            INFO => {
                let data = reader.bytes(size)?;
                if let Some((_, value)) = children(&data).into_iter().find(|(id, _)| *id == TIMECODE_SCALE) {
                    scale = uint(value).max(1);
                }
            }
            TRACKS => {
                let data = reader.bytes(size)?;
                let mut tracks = subtitle_tracks_in(&data);
                let chosen = match number {
                    Some(number) => tracks.iter().position(|track| track.info.number == number),
                    None => tracks.iter().position(|track| track.info.default).or((!tracks.is_empty()).then_some(0)),
                };
                let Some(chosen) = chosen else { return Ok(None) };
                track = Some(tracks.swap_remove(chosen));
            }
            // Masters whose children are read in place.
            CLUSTER => {}
            BLOCK_GROUP => {
                events.append(&mut pending);
                group_end = (size != UNKNOWN).then(|| reader.position + size);
            }
            CLUSTER_TIMECODE => cluster = uint(&reader.bytes(size)?),
            SIMPLE_BLOCK | BLOCK => {
                let Some(track) = &track else {
                    reader.skip(size)?;
                    continue;
                };
                // Reads only enough to know the track before keeping or skipping the frame.
                let peek = reader.bytes(size.min(12))?;
                if block_track(&peek).map(|(number, _)| number) != Some(track.info.number) {
                    reader.skip(size - peek.len() as u64)?;
                    continue;
                }
                let mut data = peek;
                data.extend(reader.bytes(size - data.len() as u64)?);
                let (relative, frames) = block(&data, track.info.number).context("Invalid subtitle block")?;
                for (index, frame) in frames.into_iter().enumerate() {
                    // An empty frame can end the cue before it; more of them say nothing.
                    if index > 0 && frame.is_empty() {
                        continue;
                    }
                    ensure!(events.len() + pending.len() < MAX_EVENTS, "Too many subtitle cues");
                    let payload = decode(&track.encodings, frame).context("Invalid compressed subtitle")?;
                    size_total += payload.len();
                    ensure!(size_total <= MAX_TEXT, "Embedded subtitles are too large");
                    let event = Event { start: (cluster as i64 + i64::from(relative)).max(0) as u64, duration: None, data: payload };
                    if id == BLOCK && group_end.is_some() {
                        pending.push(event);
                    } else {
                        events.push(event);
                    }
                }
            }
            BLOCK_DURATION => {
                let value = uint(&reader.bytes(size)?);
                for event in &mut pending {
                    event.duration = Some(value);
                }
            }
            _ => {
                if size == UNKNOWN {
                    bail!("Unsupported Matroska layout");
                }
                reader.skip(size)?;
            }
        }
    }
    events.append(&mut pending);
    let Some(track) = track else { return Ok(None) };
    if events.is_empty() {
        return Ok(None);
    }
    events.sort_by_key(|event| event.start);
    let scale = scale as f64;
    let ass = track.format == Format::Ass;
    let mut text = String::new();
    let mut after = "";
    if ass {
        let header = track.header.trim_end();
        let (before, rest) = header.split_at(events_start(header).unwrap_or(header.len()));
        text.push_str(before.trim_end());
        text.push('\n');
        if events_start(header).is_none() {
            text.push_str("\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n");
        }
        after = rest;
    }
    // The next start after each event; laced frames share a time.
    let mut following = vec![None; events.len()];
    for index in (0..events.len().saturating_sub(1)).rev() {
        let next = events[index + 1].start;
        following[index] = if next > events[index].start { Some(next) } else { following[index + 1] };
    }
    for (index, event) in events.iter().enumerate() {
        let start = event.start as f64 * scale;
        let end = match event.duration {
            Some(duration) => (event.start + duration) as f64 * scale,
            // Until the next event that starts later.
            None => following[index].map_or(start + 2e9, |next| next as f64 * scale),
        };
        let payload = String::from_utf8_lossy(&event.data);
        if payload.trim().is_empty() {
            continue;
        }
        if ass {
            // ReadOrder, Layer, Style, Name, MarginL, MarginR, MarginV, Effect, Text
            let fields: Vec<&str> = payload.splitn(9, ',').collect();
            if fields.len() < 9 {
                continue;
            }
            let layer = if track.info.codec.contains("SSA") { format!("Marked={}", fields[1]) } else { fields[1].to_owned() };
            text.push_str(&format!(
                "Dialogue: {layer},{},{},{}\n",
                clock(start, true),
                clock(end, true),
                fields[2..].join(",")
            ));
        } else {
            // An empty row or an arrow inside the cue would end it.
            let rows: Vec<_> = payload.trim().lines().map(|row| if row.trim().is_empty() { "&#8203;".into() } else { row.replace("-->", "--&gt;") }).collect();
            text.push_str(&format!("{}\n{} --> {}\n{}\n\n", index + 1, clock(start, false), clock(end, false), rows.join("\n")));
        }
    }
    text.push_str(after);
    Ok(Some((text, track.format)))
}

/// Where the events of an ASS header go: after the column names of its `[Events]` section, which
/// other sections may follow.
fn events_start(header: &str) -> Option<usize> {
    let mut at = 0;
    let mut found = None;
    for row in header.split_inclusive('\n') {
        at += row.len();
        let row = row.trim();
        if found.is_none() {
            found = row.eq_ignore_ascii_case("[Events]").then_some(at);
        } else if row.starts_with('[') {
            break;
        } else if row.get(..7).is_some_and(|start| start.eq_ignore_ascii_case("Format:")) {
            return Some(at);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(id: u64, body: &[u8]) -> Vec<u8> {
        let mut bytes: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|byte| *byte == 0).collect();
        bytes.push(0x01);
        bytes.extend((body.len() as u64).to_be_bytes().into_iter().skip(1));
        bytes.extend_from_slice(body);
        bytes
    }

    #[test]
    fn reads_srt_and_ass_tracks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for (codec, payload, private) in [
            ("S_TEXT/UTF8", "Hero: Hello there", ""),
            ("S_TEXT/ASS", "0,0,Default,Hero,0,0,0,,Hello there", "[Script Info]\nScriptType: v4.00+\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text"),
        ] {
            let mut entry = element(TRACK_NUMBER, &[3]);
            entry.extend(element(TRACK_TYPE, &[0x11]));
            entry.extend(element(CODEC_ID, codec.as_bytes()));
            if !private.is_empty() {
                entry.extend(element(CODEC_PRIVATE, private.as_bytes()));
            }
            let tracks = element(TRACKS, &element(TRACK_ENTRY, &entry));
            let mut frame = vec![0x83, 0x00, 0x0A, 0x00];
            frame.extend_from_slice(payload.as_bytes());
            let mut group = element(BLOCK, &frame);
            group.extend(element(BLOCK_DURATION, &[0x07, 0xD0]));
            let mut cluster = element(CLUSTER_TIMECODE, &[0x03, 0xE8]);
            cluster.extend(element(BLOCK_GROUP, &group));
            let mut segment = tracks;
            segment.extend(element(CLUSTER, &cluster));
            let mut file = element(0x1A45_DFA3, &element(0x4282, b"matroska"));
            file.extend(element(SEGMENT, &segment));
            let path = dir.path().join(format!("{}.mkv", codec.replace('/', "_")));
            std::fs::write(&path, file)?;
            let (text, format) = embedded_subtitles(&path)?.context("subtitles")?;
            let lines = crate::subtitles::parse(&text, format)?;
            assert_eq!(lines.len(), 1, "{text}");
            assert_eq!(lines[0].character, "Hero");
            assert_eq!(lines[0].caption, "Hello there");
            assert!((lines[0].start - 1.01).abs() < 0.001 && (lines[0].end - 3.01).abs() < 0.001, "{text}");
        }
        Ok(())
    }

    /// A Matroska file with the given track entries and cluster children.
    fn file(entries: &[Vec<u8>], cluster: &[u8]) -> Vec<u8> {
        let tracks: Vec<u8> = entries.iter().flat_map(|entry| element(TRACK_ENTRY, entry)).collect();
        let mut segment = element(TRACKS, &tracks);
        segment.extend(element(CLUSTER, cluster));
        let mut file = element(0x1A45_DFA3, &element(0x4282, b"matroska"));
        file.extend(element(SEGMENT, &segment));
        file
    }

    fn srt_track(number: u8, extra: &[Vec<u8>]) -> Vec<u8> {
        let mut entry = element(TRACK_NUMBER, &[number]);
        entry.extend(element(TRACK_TYPE, &[0x11]));
        entry.extend(element(CODEC_ID, b"S_TEXT/UTF8"));
        for part in extra {
            entry.extend_from_slice(part);
        }
        entry
    }

    fn compression(algorithm: u8, settings: &[u8]) -> Vec<u8> {
        let mut compression = element(CONTENT_COMP_ALGO, &[algorithm]);
        if !settings.is_empty() {
            compression.extend(element(CONTENT_COMP_SETTINGS, settings));
        }
        element(CONTENT_ENCODINGS, &element(CONTENT_ENCODING, &element(CONTENT_COMPRESSION, &compression)))
    }

    fn captions(path: &Path, track: Option<u64>) -> Result<Vec<String>> {
        let (text, format) = track_subtitles(path, track)?.context("subtitles")?;
        Ok(crate::subtitles::parse(&text, format)?.into_iter().map(|line| line.caption).collect())
    }

    #[test]
    fn unpacks_laced_blocks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let frames: [&[u8]; 3] = [b"One", b"Second line", b"3"];
        // Xiph lacing: sizes 3 and 11, the last implied.
        let mut xiph = vec![0x81, 0x00, 0x00, 0x82, 2, 3, 11];
        // EBML lacing: 3, then +8 as a signed one-byte vint (0x80 | (8 + 63)).
        let mut ebml = vec![0x81, 0x00, 0x00, 0x86, 2, 0x83, 0x80 | 71];
        for frame in frames {
            xiph.extend_from_slice(frame);
            ebml.extend_from_slice(frame);
        }
        // Fixed lacing: equal sizes.
        let mut fixed = vec![0x81, 0x00, 0x00, 0x84, 1];
        fixed.extend_from_slice(b"AaaaBbbb");
        for (name, block, expected) in [
            ("xiph", xiph, vec!["One", "Second line", "3"]),
            ("ebml", ebml, vec!["One", "Second line", "3"]),
            ("fixed", fixed, vec!["Aaaa", "Bbbb"]),
        ] {
            let mut cluster = element(CLUSTER_TIMECODE, &[0x00]);
            cluster.extend(element(SIMPLE_BLOCK, &block));
            let path = dir.path().join(format!("{name}.mkv"));
            std::fs::write(&path, file(&[srt_track(1, &[])], &cluster))?;
            assert_eq!(captions(&path, None)?, expected, "{name}");
        }
        assert!(block(&[0x81, 0, 0, 0x82, 5, 1], 1).is_none(), "Truncated lace sizes");
        Ok(())
    }

    #[test]
    fn inflates_compressed_tracks() -> Result<()> {
        use std::io::Write;
        let dir = tempfile::tempdir()?;
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        zlib.write_all(b"Hero: Packed words")?;
        let mut packed = vec![0x81, 0x00, 0x00, 0x80];
        packed.extend(zlib.finish()?);
        // Header stripping removes a prefix every frame shares.
        let mut stripped = vec![0x82, 0x00, 0x00, 0x80];
        stripped.extend_from_slice(b"t words");
        let mut cluster = element(CLUSTER_TIMECODE, &[0x00]);
        cluster.extend(element(SIMPLE_BLOCK, &packed));
        cluster.extend(element(SIMPLE_BLOCK, &stripped));
        let path = dir.path().join("compressed.mkv");
        let tracks = [srt_track(1, &[compression(0, &[])]), srt_track(2, &[compression(3, b"Shor")])];
        std::fs::write(&path, file(&tracks, &cluster))?;
        assert_eq!(captions(&path, Some(1))?, ["Packed words"]);
        assert_eq!(captions(&path, Some(2))?, ["Short words"]);
        // Encrypted tracks are left out.
        let encrypted = element(CONTENT_ENCODINGS, &element(CONTENT_ENCODING, &element(CONTENT_ENCODING_TYPE, &[1])));
        std::fs::write(&path, file(&[srt_track(1, &[encrypted])], &cluster))?;
        assert!(subtitle_tracks(&path)?.is_empty());
        Ok(())
    }

    #[test]
    fn lists_and_picks_subtitle_tracks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let english = srt_track(4, &[element(LANGUAGE, b"eng"), element(FLAG_DEFAULT, &[0])]);
        let russian = srt_track(
            5,
            &[element(LANGUAGE, b"rus"), element(NAME, b"Full"), element(FLAG_DEFAULT, &[1]), element(FLAG_FORCED, &[1])],
        );
        let mut cluster = element(CLUSTER_TIMECODE, &[0x00]);
        cluster.extend(element(SIMPLE_BLOCK, &[0x84, 0x00, 0x00, 0x80, b'H', b'i']));
        cluster.extend(element(SIMPLE_BLOCK, &[0x85, 0x00, 0x00, 0x80, b'P', b'r', b'i']));
        let path = dir.path().join("tracks.mkv");
        std::fs::write(&path, file(&[english, russian], &cluster))?;
        let tracks = subtitle_tracks(&path)?;
        assert_eq!(tracks.len(), 2);
        assert_eq!((tracks[0].number, tracks[0].language.as_str(), tracks[0].default), (4, "eng", false));
        assert_eq!((tracks[1].name.as_str(), tracks[1].default, tracks[1].forced), ("Full", true, true));
        // The default track unless another is chosen.
        assert_eq!(captions(&path, None)?, ["Pri"]);
        assert_eq!(captions(&path, Some(4))?, ["Hi"]);
        assert!(track_subtitles(&path, Some(9))?.is_none());
        Ok(())
    }

    #[test]
    fn follows_the_timecode_scale_and_ends_open_cues_at_the_next_one() -> Result<()> {
        let dir = tempfile::tempdir()?;
        // Ticks of 0.1 ms: the cluster starts at 1 s.
        let info = element(INFO, &element(TIMECODE_SCALE, &[0x01, 0x86, 0xA0]));
        let mut cluster = element(CLUSTER_TIMECODE, &[0x27, 0x10]);
        // Two laced cues at 1 s, one at 1.5 s, none with a duration.
        let mut laced = vec![0x81, 0x00, 0x00, 0x82, 1, 3];
        laced.extend_from_slice(b"OneTwo");
        cluster.extend(element(SIMPLE_BLOCK, &laced));
        cluster.extend(element(SIMPLE_BLOCK, &[0x81, 0x13, 0x88, 0x80, b'L', b'a', b's', b't']));
        let mut segment = info;
        segment.extend(element(TRACKS, &element(TRACK_ENTRY, &srt_track(1, &[]))));
        segment.extend(element(CLUSTER, &cluster));
        let mut bytes = element(0x1A45_DFA3, &element(0x4282, b"matroska"));
        bytes.extend(element(SEGMENT, &segment));
        let path = dir.path().join("scaled.mkv");
        std::fs::write(&path, bytes)?;
        let (text, format) = embedded_subtitles(&path)?.context("subtitles")?;
        let lines = crate::subtitles::parse(&text, format)?;
        let cues: Vec<(&str, f64, f64)> = lines.iter().map(|line| (line.caption.as_str(), line.start, line.end)).collect();
        assert_eq!(cues, [("One", 1.0, 1.5), ("Two", 1.0, 1.5), ("Last", 1.5, 3.5)], "{text}");
        Ok(())
    }

    #[test]
    fn inflates_ass_headers_and_refuses_inflated_floods() -> Result<()> {
        use std::io::Write;
        let dir = tempfile::tempdir()?;
        let zlib = |data: &[u8]| -> Result<Vec<u8>> {
            let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(data)?;
            Ok(encoder.finish()?)
        };
        // Frames and the codec private header both compressed (scope 3).
        let header = "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\nStyle: Shout,Arial,48\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text";
        let mut compression = element(CONTENT_COMP_ALGO, &[0]);
        compression = element(CONTENT_COMPRESSION, &compression);
        compression.extend(element(CONTENT_ENCODING_SCOPE, &[3]));
        let encodings = element(CONTENT_ENCODINGS, &element(CONTENT_ENCODING, &compression));
        let mut entry = element(TRACK_NUMBER, &[1]);
        entry.extend(element(TRACK_TYPE, &[0x11]));
        entry.extend(element(CODEC_ID, b"S_TEXT/ASS"));
        entry.extend(element(CODEC_PRIVATE, &zlib(header.as_bytes())?));
        entry.extend(encodings);
        let frame = |payload: &[u8]| -> Result<Vec<u8>> {
            let mut block = vec![0x81, 0x00, 0x00, 0x80];
            block.extend(zlib(payload)?);
            Ok(element(SIMPLE_BLOCK, &block))
        };
        let mut cluster = element(CLUSTER_TIMECODE, &[0x00]);
        cluster.extend(frame(b"0,0,Shout,Hero,0,0,0,,Packed {\\i1}words")?);
        let path = dir.path().join("ass.mkv");
        std::fs::write(&path, file(&[entry.clone()], &cluster))?;
        let (text, format) = embedded_subtitles(&path)?.context("subtitles")?;
        assert!(text.starts_with("[Script Info]") && text.contains("Style: Shout"), "{text}");
        let lines = crate::subtitles::parse(&text, format)?;
        assert_eq!((lines[0].character.as_str(), lines[0].caption.as_str()), ("Hero", "Packed words"));
        // A frame that inflates past the subtitle limit is refused, not held in memory.
        let mut cluster = element(CLUSTER_TIMECODE, &[0x00]);
        cluster.extend(frame(&vec![b'a'; MAX_TEXT + 1])?);
        std::fs::write(&path, file(&[entry], &cluster))?;
        assert!(embedded_subtitles(&path).is_err());
        Ok(())
    }

    /// An ASS or SSA track with this header.
    fn styled_track(codec: &str, header: &str) -> Vec<u8> {
        let mut entry = element(TRACK_NUMBER, &[1]);
        entry.extend(element(TRACK_TYPE, &[0x11]));
        entry.extend(element(CODEC_ID, codec.as_bytes()));
        entry.extend(element(CODEC_PRIVATE, header.as_bytes()));
        entry
    }

    /// A cluster at zero with one group for each (start, duration, payload) in milliseconds.
    fn cues(cues: &[(i16, u16, &str)]) -> Vec<u8> {
        let mut cluster = element(CLUSTER_TIMECODE, &[0]);
        for (start, duration, payload) in cues {
            let mut frame = vec![0x81];
            frame.extend(start.to_be_bytes());
            frame.push(0);
            frame.extend_from_slice(payload.as_bytes());
            let mut group = element(BLOCK, &frame);
            group.extend(element(BLOCK_DURATION, &duration.to_be_bytes()));
            cluster.extend(element(BLOCK_GROUP, &group));
        }
        cluster
    }

    #[test]
    fn ass_cues_survive_a_section_after_the_events() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("aegisub.mkv");
        let header = "[Script Info]\nScriptType: v4.00+\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\n[Aegisub Extradata]\nData: 1,_aegi_folds,u1\n";
        std::fs::write(&path, file(&[styled_track("S_TEXT/ASS", header)], &cues(&[(1000, 500, "0,0,Default,Hero,0,0,0,,Hello, there")])))?;
        assert_eq!(captions(&path, None)?, ["Hello, there"]);
        Ok(())
    }

    #[test]
    fn events_go_after_the_column_names() {
        for (header, before) in [
            ("[Script Info]\r\n[EVENTS]\r\nFormat: Start, Text\r\nComment: x\r\n[Fonts]\r\n", Some("[Script Info]\r\n[EVENTS]\r\nFormat: Start, Text\r\n")),
            ("[Events]\n[Fonts]\nFormat: none\n", Some("[Events]\n")),
            ("[Events]", Some("[Events]")),
            ("[V4+ Styles]\nFormat: Name\n", None),
        ] {
            assert_eq!(events_start(header).map(|at| &header[..at]), before);
        }
    }

    #[test]
    fn an_empty_cue_ends_the_one_before_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ends.mkv");
        let mut cluster = element(CLUSTER_TIMECODE, &[0]);
        for block in [&b"\x81\x00\x00\x80Hi --> you"[..], b"\x81\x03\xE8\x80", b"\x81\x0F\xA0\x80Later"] {
            cluster.extend(element(SIMPLE_BLOCK, block));
        }
        std::fs::write(&path, file(&[srt_track(1, &[])], &cluster))?;
        let (text, format) = embedded_subtitles(&path)?.context("subtitles")?;
        let lines = crate::subtitles::parse(&text, format)?;
        let read: Vec<_> = lines.iter().map(|line| (line.start, line.end, line.caption.as_str())).collect();
        assert_eq!(read, [(0.0, 1.0, "Hi --> you"), (4.0, 6.0, "Later")]);
        Ok(())
    }

    #[test]
    fn ssa_cues_keep_their_times_names_and_commas() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ssa.mkv");
        let header = "[Script Info]\nScriptType: v4.00\n\n[Events]\nFormat: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text";
        std::fs::write(&path, file(&[styled_track("S_TEXT/SSA", header)], &cues(&[(1500, 500, "0,0,Default,Hero,0,0,0,,Hello, there"), (3000, 250, "short,row")])))?;
        let (text, format) = embedded_subtitles(&path)?.context("subtitles")?;
        assert!(text.contains("\nDialogue: Marked=0,0:00:01.50,0:00:02.00,Default,Hero,"), "{text}");
        let lines = crate::subtitles::parse(&text, format)?;
        let read: Vec<_> = lines.iter().map(|line| (line.start, line.end, line.character.as_str(), line.caption.as_str())).collect();
        assert_eq!(read, [(1.5, 2.0, "Hero", "Hello, there")], "A row without its fields is left out");
        Ok(())
    }

    #[test]
    fn srt_cues_keep_the_text_after_an_empty_row() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("rows.mkv");
        std::fs::write(&path, file(&[srt_track(1, &[])], &cues(&[(0, 1000, "First\n\nSecond"), (2000, 1000, "Next")])))?;
        let captions = captions(&path, None)?;
        assert_eq!(captions.len(), 2, "{captions:?}");
        assert!(captions[0].starts_with("First") && captions[0].ends_with("Second"), "{captions:?}");
        Ok(())
    }

    #[test]
    fn empty_laced_frames_are_not_subtitles() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("empty.mkv");
        let mut cluster = element(CLUSTER_TIMECODE, &[0]);
        for start in 0..8 {
            // Fixed lacing: 256 frames that share no bytes.
            cluster.extend(element(SIMPLE_BLOCK, &[0x81, 0, start, 0x84, 255]));
        }
        std::fs::write(&path, file(&[srt_track(1, &[])], &cluster))?;
        let cues = track_subtitles(&path, None).ok().flatten().map_or(0, |(text, _)| text.matches("-->").count());
        assert_eq!(cues, 0, "Cues made of 8 blocks without text");
        Ok(())
    }

    #[test]
    fn live_recordings_without_sizes_keep_their_subtitles() -> Result<()> {
        // A segment and clusters written before their length was known.
        fn open_ended(id: u64, body: &[u8]) -> Vec<u8> {
            let mut bytes: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|byte| *byte == 0).collect();
            bytes.extend([0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
            bytes.extend_from_slice(body);
            bytes
        }
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("live.mkv");
        let mut second = element(CLUSTER_TIMECODE, &[0x0B, 0xB8]);
        second.extend(element(SIMPLE_BLOCK, b"\x81\x00\x00\x80Second"));
        let mut segment = element(TRACKS, &element(TRACK_ENTRY, &srt_track(1, &[])));
        segment.extend(open_ended(CLUSTER, &cues(&[(1000, 500, "First")])));
        segment.extend(open_ended(CLUSTER, &second));
        let mut bytes = element(0x1A45_DFA3, &element(0x4282, b"matroska"));
        bytes.extend(open_ended(SEGMENT, &segment));
        std::fs::write(&path, &bytes)?;
        assert_eq!(subtitle_tracks(&path)?.len(), 1);
        let (text, format) = embedded_subtitles(&path)?.context("subtitles")?;
        let lines = crate::subtitles::parse(&text, format)?;
        let read: Vec<_> = lines.iter().map(|line| (line.start, line.end, line.caption.as_str())).collect();
        assert_eq!(read, [(1.0, 1.5, "First"), (3.0, 5.0, "Second")]);
        Ok(())
    }

    #[test]
    fn a_file_cut_off_anywhere_fails_or_gives_whole_cues() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("cut.mkv");
        let whole = file(&[srt_track(1, &[])], &cues(&[(0, 500, "First"), (1000, 500, "Second"), (2000, 500, "Third")]));
        let mut cues = 0;
        for length in 0..=whole.len() {
            std::fs::write(&path, &whole[..length])?;
            let _ = subtitle_tracks(&path);
            let read = track_subtitles(&path, None).ok().flatten().and_then(|(text, format)| crate::subtitles::parse(&text, format).ok()).unwrap_or_default();
            let read: Vec<_> = read.iter().map(|line| line.caption.as_str()).collect();
            assert!(["First", "Second", "Third"].starts_with(&read), "{length} bytes give {read:?}");
            cues = read.len();
        }
        assert_eq!(cues, 3, "The whole file gives every cue");
        Ok(())
    }

    #[test]
    fn a_cue_at_an_impossible_time_does_not_cost_the_others() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("far.mkv");
        let mut segment = element(TRACKS, &element(TRACK_ENTRY, &srt_track(1, &[])));
        segment.extend(element(CLUSTER, &cues(&[(1000, 500, "Kept")])));
        // About 35,000 years into the video.
        let mut far = element(CLUSTER_TIMECODE, &[0x04, 0, 0, 0, 0, 0, 0]);
        far.extend(element(SIMPLE_BLOCK, b"\x81\x00\x00\x80Far"));
        segment.extend(element(CLUSTER, &far));
        let mut bytes = element(0x1A45_DFA3, &element(0x4282, b"matroska"));
        bytes.extend(element(SEGMENT, &segment));
        std::fs::write(&path, bytes)?;
        assert_eq!(captions(&path, None)?, ["Kept"]);
        Ok(())
    }
}
