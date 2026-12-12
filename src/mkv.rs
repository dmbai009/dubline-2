//! Embedded subtitles of Matroska videos: the first ASS, SSA or SRT track,
//! rebuilt as a subtitle document for the regular subtitle parser.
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
const CLUSTER: u64 = 0x1F43_B675;
const CLUSTER_TIMECODE: u64 = 0xE7;
const SIMPLE_BLOCK: u64 = 0xA3;
const BLOCK_GROUP: u64 = 0xA0;
const BLOCK: u64 = 0xA1;
const BLOCK_DURATION: u64 = 0x9B;
const UNKNOWN: u64 = u64::MAX;
/// Subtitle documents above this size are refused, as in the original.
const MAX_TEXT: usize = 20 * 1024 * 1024;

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

struct Track {
    number: u64,
    format: Format,
    codec: String,
    header: String,
}

struct Event {
    start: u64,
    duration: Option<u64>,
    data: Vec<u8>,
}

fn subtitle_track(tracks: &[u8]) -> Option<Track> {
    for (id, entry) in children(tracks) {
        if id != TRACK_ENTRY {
            continue;
        }
        let fields = children(entry);
        let get = |wanted: u64| fields.iter().find(|(id, _)| *id == wanted).map(|(_, data)| *data);
        if get(TRACK_TYPE).map(uint) != Some(0x11) || get(CONTENT_ENCODINGS).is_some() {
            continue;
        }
        let codec = String::from_utf8_lossy(get(CODEC_ID).unwrap_or_default()).trim_end_matches('\0').to_owned();
        let format = match codec.as_str() {
            "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA" => Format::Ass,
            "S_TEXT/UTF8" => Format::Srt,
            _ => continue,
        };
        return Some(Track {
            number: get(TRACK_NUMBER).map(uint)?,
            format,
            codec,
            header: String::from_utf8_lossy(get(CODEC_PRIVATE).unwrap_or_default()).into_owned(),
        });
    }
    None
}

fn block(data: &[u8], track: u64) -> Option<(i16, &[u8])> {
    let first = *data.first()?;
    let length = first.leading_zeros() as usize + 1;
    let mut number = u64::from(first & 0xFFu8.checked_shr(length as u32).unwrap_or(0));
    for index in 1..length {
        number = number << 8 | u64::from(*data.get(index)?);
    }
    if number != track || data.len() < length + 3 {
        return None;
    }
    let relative = i16::from_be_bytes([data[length], data[length + 1]]);
    // Subtitle frames are never laced.
    (data[length + 2] & 0x06 == 0).then(|| (relative, &data[length + 3..]))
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

/// The first embedded text subtitle track of a Matroska file, as a subtitle document.
pub fn embedded_subtitles(path: &Path) -> Result<Option<(String, Format)>> {
    let length = std::fs::metadata(path)?.len();
    let mut reader = Reader { file: BufReader::with_capacity(1 << 16, File::open(path)?), position: 0 };
    let (id, size) = reader.header()?;
    ensure!(id == 0x1A45_DFA3, "Not a Matroska file");
    reader.skip(size)?;
    let (id, _) = reader.header()?;
    ensure!(id == SEGMENT, "Matroska segment is missing");
    let mut scale = 1_000_000u64;
    let mut track: Option<Track> = None;
    let mut cluster = 0u64;
    let mut events: Vec<Event> = Vec::new();
    let mut group_end: Option<u64> = None;
    let mut pending: Option<Event> = None;
    let mut size_total = 0usize;
    while reader.position + 2 < length {
        if let Some(end) = group_end
            && reader.position >= end
        {
            group_end = None;
            events.extend(pending.take());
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
                track = subtitle_track(&data);
                if track.is_none() {
                    return Ok(None);
                }
            }
            // Masters whose children are read in place.
            CLUSTER => {}
            BLOCK_GROUP => {
                events.extend(pending.take());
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
                if block(&peek, track.number).is_none() {
                    reader.skip(size - peek.len() as u64)?;
                    continue;
                }
                let mut data = peek;
                data.extend(reader.bytes(size - data.len() as u64)?);
                let (relative, payload) = block(&data, track.number).context("Invalid subtitle block")?;
                size_total += payload.len();
                ensure!(size_total <= MAX_TEXT, "Embedded subtitles are too large");
                let event = Event { start: (cluster as i64 + i64::from(relative)).max(0) as u64, duration: None, data: payload.to_vec() };
                if id == BLOCK && group_end.is_some() {
                    pending = Some(event);
                } else {
                    events.push(event);
                }
            }
            BLOCK_DURATION => {
                let value = uint(&reader.bytes(size)?);
                if let Some(event) = &mut pending {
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
    events.extend(pending.take());
    let Some(track) = track else { return Ok(None) };
    if events.is_empty() {
        return Ok(None);
    }
    events.sort_by_key(|event| event.start);
    let scale = scale as f64;
    let ass = track.format == Format::Ass;
    let mut text = String::new();
    if ass {
        text.push_str(track.header.trim_end());
        text.push('\n');
        if !track.header.contains("[Events]") {
            text.push_str("\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n");
        }
    }
    for (index, event) in events.iter().enumerate() {
        let start = event.start as f64 * scale;
        let end = match event.duration {
            Some(duration) => (event.start + duration) as f64 * scale,
            None => events.get(index + 1).map_or(start + 2e9, |next| next.start as f64 * scale),
        };
        let payload = String::from_utf8_lossy(&event.data);
        if ass {
            // ReadOrder, Layer, Style, Name, MarginL, MarginR, MarginV, Effect, Text
            let fields: Vec<&str> = payload.splitn(9, ',').collect();
            if fields.len() < 9 {
                continue;
            }
            let layer = if track.codec.contains("SSA") { format!("Marked={}", fields[1]) } else { fields[1].to_owned() };
            text.push_str(&format!(
                "Dialogue: {layer},{},{},{}\n",
                clock(start, true),
                clock(end, true),
                fields[2..].join(",")
            ));
        } else {
            text.push_str(&format!("{}\n{} --> {}\n{}\n\n", index + 1, clock(start, false), clock(end, false), payload.trim()));
        }
    }
    Ok(Some((text, track.format)))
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
}
