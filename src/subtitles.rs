use crate::model::{Line, MAX_DURATION, MAX_LINES, text_len};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Srt,
    Ass,
    Vtt,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Srt => "srt",
            Self::Ass => "ass",
            Self::Vtt => "vtt",
        }
    }

    pub fn from_extension(extension: &str) -> Result<Self> {
        match extension {
            "srt" => Ok(Self::Srt),
            "ass" | "ssa" => Ok(Self::Ass),
            "vtt" => Ok(Self::Vtt),
            _ => anyhow::bail!("Unsupported subtitles"),
        }
    }
}

fn time(text: &str) -> Option<f64> {
    let mut parts = text.split(':').rev();
    let secs = parts.next()?.replace(',', ".").parse::<f64>().ok()?;
    let mins = parts.next()?.parse::<u32>().ok()?;
    let hours = parts
        .next()
        .map(str::parse::<u32>)
        .transpose()
        .ok()?
        .unwrap_or(0);
    let value = hours as f64 * 3600.0 + mins as f64 * 60.0 + secs;
    ((0.0..60.0).contains(&secs) && mins < 60 && parts.next().is_none() && value <= MAX_DURATION)
        .then_some(value)
}

fn stamp(seconds: f64, format: Format) -> String {
    let units = if format == Format::Ass { 100 } else { 1000 };
    let ticks = (seconds * units as f64).round() as u64;
    let whole = ticks / units;
    let h = whole / 3600;
    let m = whole / 60 % 60;
    let s = whole % 60;
    let fraction = ticks % units;
    match format {
        Format::Srt => format!("{h:02}:{m:02}:{s:02},{fraction:03}"),
        Format::Vtt => format!("{h:02}:{m:02}:{s:02}.{fraction:03}"),
        Format::Ass => format!("{h}:{m:02}:{s:02}.{fraction:02}"),
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn unescape(mut text: &str) -> String {
    let mut output = String::new();
    while let Some(start) = text.find('&') {
        output.push_str(&text[..start]);
        text = &text[start + 1..];
        let end = text.bytes().take(13).position(|byte| byte == b';');
        if let Some((len, value)) = end.and_then(|end| {
            let value = match text[..end].to_ascii_lowercase().as_str() {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                entity => entity
                    .strip_prefix("#x")
                    .and_then(|n| u32::from_str_radix(n, 16).ok())
                    .or_else(|| entity.strip_prefix('#')?.parse::<u32>().ok())
                    .filter(|code| *code != 0)
                    .and_then(char::from_u32),
            };
            value.map(|value| (end + 1, value))
        }) {
            if value != '\u{200b}' {
                output.push(value);
            }
            text = &text[len..];
        } else {
            output.push('&');
        }
    }
    output.push_str(text);
    output
}

fn strip_tags(mut text: &str, start: char, end: char) -> String {
    let mut result = String::new();
    while let Some((a, b)) = text
        .find(start)
        .and_then(|a| text[a..].find(end).map(|b| (a, a + b)))
    {
        result.push_str(&text[..a]);
        text = &text[b + end.len_utf8()..];
    }
    result.push_str(text);
    result
}

/// A cue worth importing (`validCueTiming`): text, a start, and an end at least a
/// millisecond later. The original leaves the others out instead of refusing the file.
fn usable(start: f64, end: f64, caption: &str) -> bool {
    start >= 0.0 && (end * 1000.0).round() > (start * 1000.0).round() && end <= MAX_DURATION && !caption.trim().is_empty()
}

/// Typesetting drawn with vector commands (`{\p1}m 0 0 l 157 0 …`), not dialogue.
fn ass_drawing(raw: &str) -> bool {
    let mut rest = raw;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else { break };
        let tag = rest[open..open + close].to_ascii_lowercase();
        if tag.split("\\p").skip(1).any(|after| after.starts_with(|c: char| ('1'..='9').contains(&c))) {
            return true;
        }
        rest = &rest[open + close + 1..];
    }
    let text = strip_tags(raw, '{', '}');
    let mut words = text.split_whitespace();
    let number = |word: &str| word.parse::<f64>().is_ok_and(f64::is_finite);
    let command = |word: &str| {
        let numeric = word.trim_start_matches(|c: char| "mlbspcMLBSPC".contains(c));
        word.len() - numeric.len() <= 1 && (numeric.is_empty() && word.len() == 1 || number(numeric))
    };
    words.next().is_some_and(|first| first.eq_ignore_ascii_case("m"))
        && words.clone().take(2).filter(|word| number(word)).count() == 2
        && words.all(command)
}

fn line(id: u64, start: f64, end: f64, character: String, caption: String) -> Result<Line> {
    ensure!(
        (0.0..end).contains(&start)
            && end <= MAX_DURATION
            && !caption.trim().is_empty()
            && text_len(&caption) <= 2000
            && text_len(&character) <= 500,
        "Invalid subtitle cue {id}"
    );
    Ok(Line {
        id,
        start,
        end,
        character,
        caption,
        ..Line::default()
    })
}

/// Speaker prefixes recognised by the original parser: `[Name]:`, `(Name):` and
/// `Name:` with 2-30 letters, digits, spaces, `_`, `.`, `'` or `-`.
fn prefixed_speaker(text: &str) -> Option<(&str, &str)> {
    for (open, close) in [('[', "]:"), ('(', "):")] {
        if let Some((name, caption)) = text.strip_prefix(open).and_then(|rest| rest.split_once(close))
            && !name.trim().is_empty()
            && !name.contains('\n')
            && !name.contains(if open == '[' { ']' } else { ')' })
        {
            return Some((name.trim(), caption.trim_start()));
        }
    }
    let (name, caption) = text.split_once(':')?;
    let count = name.chars().count();
    ((2..=30).contains(&count)
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | ' ' | '.' | '\'' | '-')))
    .then(|| (name.trim(), caption.trim_start()))
}

#[derive(Serialize, Deserialize)]
struct AssCue {
    hash: String,
    start: f64,
    end: f64,
    character: String,
    caption: String,
}

/// The text of a file people made with any editor: UTF-8, UTF-16 with its mark, or the code page
/// of older programs.
pub fn decode_text(bytes: &[u8]) -> String {
    let units = |pair: fn([u8; 2]) -> u16| bytes[2..].chunks_exact(2).map(|two| pair([two[0], two[1]])).collect::<Vec<_>>();
    match bytes {
        [0xFF, 0xFE, ..] => return String::from_utf16_lossy(&units(u16::from_le_bytes)),
        [0xFE, 0xFF, ..] => return String::from_utf16_lossy(&units(u16::from_be_bytes)),
        _ => {}
    }
    let text = String::from_utf8_lossy(bytes);
    // Only bytes that are no UTF-8 count as broken: a valid file may hold U+FFFD itself.
    let (mut letters, mut broken) = (0, 0);
    for chunk in bytes.utf8_chunks() {
        letters += chunk.valid().chars().filter(|c| !c.is_ascii()).count();
        broken += usize::from(!chunk.invalid().is_empty());
    }
    // A few broken bytes do not make UTF-8 text something else.
    if broken == 0 || letters > broken {
        return text.into_owned();
    }
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{GetACP, MultiByteToWideChar};
        let page = code_page(bytes, unsafe { GetACP() });
        let mut wide = vec![0u16; bytes.len()];
        let count = unsafe { MultiByteToWideChar(page, Default::default(), bytes, Some(&mut wide)) };
        if count > 0 {
            return String::from_utf16_lossy(&wide[..count as usize]);
        }
    }
    text.into_owned()
}

/// The code page to read `bytes` with on a computer that uses `system`. Cyrillic words are runs
/// of bytes above ASCII, in Western text such letters stand alone; other scripts are the
/// system's to know.
#[cfg_attr(not(windows), allow(dead_code))]
fn code_page(bytes: &[u8], system: u32) -> u32 {
    const CYRILLIC: u32 = 1251;
    const WESTERN: u32 = 1252;
    const UTF_8: u32 = 65001;
    let high = |byte: Option<&u8>| byte.is_some_and(|byte| *byte >= 0x80);
    let (mut joined, mut alone) = (0, 0);
    for index in (0..bytes.len()).filter(|index| high(bytes.get(*index))) {
        if high(bytes.get(index + 1)) || index > 0 && high(bytes.get(index - 1)) {
            joined += 1;
        } else {
            alone += 1;
        }
    }
    match system {
        1250 | WESTERN | 1254 | 1257 | 1258 | UTF_8 if joined > alone => CYRILLIC,
        CYRILLIC | UTF_8 if joined <= alone => WESTERN,
        _ => system,
    }
}

fn digest(line: &str) -> String {
    hex::encode(Sha256::digest(line.as_bytes()))
}

pub fn parse(text: &str, format: Format) -> Result<Vec<Line>> {
    let text = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut result = Vec::new();
    if format == Format::Ass {
        let mut metadata: Option<AssCue> = None;
        let mut fields = vec![
            "layer".into(),
            "start".into(),
            "end".into(),
            "style".into(),
            "name".into(),
            "marginl".into(),
            "marginr".into(),
            "marginv".into(),
            "effect".into(),
            "text".into(),
        ];
        // The web importer also accepts standalone ASS dialogue fragments.
        let mut in_events = !text.lines().any(|row| row.trim_start().starts_with('['));
        for row in text.lines().map(str::trim) {
            if row.starts_with('[') {
                in_events = row.eq_ignore_ascii_case("[Events]");
                metadata = None;
            }
            if !in_events {
                continue;
            }
            if let Some(raw) = row.strip_prefix("; DubLine-Cue: ") {
                metadata = serde_json::from_str(raw).ok();
                continue;
            }
            let Some((kind, content)) = row.split_once(':') else { continue };
            if kind.eq_ignore_ascii_case("Format") {
                fields = content
                    .split(',')
                    .map(|v| v.trim().to_ascii_lowercase())
                    .collect();
            }
            if kind.eq_ignore_ascii_case("Dialogue") {
                let id = result.len() as u64 + 1;
                ensure!(result.len() < MAX_LINES, "Too many subtitle cues");
                if let Some(cue) = metadata.take().filter(|cue| {
                    cue.hash == digest(row) && usable(cue.start, cue.end, &cue.caption)
                        && !cue.character.trim().is_empty() && !cue.character.contains(['\r', '\n'])
                        && text_len(&cue.character) <= 500 && text_len(&cue.caption) <= 2000
                }) {
                    result.push(line(id, cue.start, cue.end, cue.character, cue.caption)?);
                    continue;
                }
                let values: Vec<_> = content.splitn(fields.len(), ',').map(str::trim).collect();
                let field = |names: &[&str]| {
                    fields
                        .iter()
                        .position(|key| names.contains(&key.as_str()))
                        .and_then(|i| values.get(i).copied())
                };
                let raw = field(&["text"]).unwrap_or("");
                let (Some(start), Some(end)) = (field(&["start"]).and_then(time), field(&["end"]).and_then(time)) else {
                    continue;
                };
                let character = field(&["name", "actor"])
                    .filter(|name| !name.is_empty())
                    .unwrap_or("Character");
                let caption = strip_tags(raw, '{', '}')
                    .replace("\\N", "\n")
                    .replace("\\n", "\n")
                    .replace("\\h", " ");
                if ass_drawing(raw) || !usable(start, end, &caption) {
                    continue;
                }
                result.push(line(id, start, end, character.into(), caption)?);
            }
        }
    } else {
        let rows: Vec<_> = text.lines().collect();
        let mut cursor = 0;
        while cursor < rows.len() {
            let row = rows[cursor];
            cursor += 1;
            if row.starts_with("NOTE") || row == "STYLE" || row == "REGION" {
                while cursor < rows.len() && !rows[cursor].trim().is_empty() {
                    cursor += 1;
                }
                continue;
            }
            let Some((from, to)) = row.split_once("-->") else {
                continue;
            };
            let start = time(from.trim());
            let end = to.split_whitespace().next().and_then(time);
            let first = cursor;
            // An SRT dialogue line can itself contain an arrow. Only a time
            // boundary starts a new cue when the blank separator is absent.
            let boundary = |row: &str| row.split_once("-->").is_some_and(|(left, right)| {
                time(left.trim()).is_some() || right.split_whitespace().next().and_then(time).is_some()
            });
            while cursor < rows.len()
                && !rows[cursor].trim().is_empty()
                && !boundary(rows[cursor])
            {
                cursor += 1;
            }
            // Without an empty row in between, the number of the next cue stands right before
            // its times.
            let mut last = cursor;
            if cursor < rows.len() && boundary(rows[cursor]) && last > first
                && rows[last - 1].trim().bytes().all(|byte| byte.is_ascii_digit())
            {
                last -= 1;
            }
            // A cue whose times cannot be read is left out, as the original does.
            let (Some(start), Some(end)) = (start, end) else {
                continue;
            };
            let caption = rows[first..last].join("\n");
            // A WebVTT voice, with optional classes: `<v Name>` or `<v.loud Name>`.
            let (character, body) = caption
                .strip_prefix("<v")
                .filter(|rest| rest.starts_with(|c: char| c == '.' || c.is_whitespace()))
                .and_then(|rest| rest.split_once('>'))
                .map(|(tag, body)| (tag.split_once(char::is_whitespace).map_or("", |(_, name)| name.trim()), body))
                .filter(|(name, _)| !name.is_empty())
                .unwrap_or(("", caption.as_str()));
            let stripped = strip_tags(body, '<', '>');
            let (character, body) = if character.is_empty() {
                match prefixed_speaker(stripped.trim()) {
                    Some((name, rest)) => (name.to_owned(), rest.to_owned()),
                    None => ("Character".to_owned(), stripped.trim().to_owned()),
                }
            } else {
                (character.to_owned(), stripped)
            };
            let (character, body) = (unescape(&character), unescape(&body));
            if !usable(start, end, &body) {
                continue;
            }
            ensure!(result.len() < MAX_LINES, "Too many subtitle cues");
            result.push(line(result.len() as u64 + 1, start, end, character, body)?);
        }
    }
    ensure!(!result.is_empty(), "No subtitle cues found");
    Ok(result)
}

pub fn serialize(lines: &[Line], format: Format) -> Result<String> {
    let mut cues: Vec<_> = lines.iter().collect();
    cues.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut out = match format {
        Format::Vtt => "WEBVTT\n\n".to_string(),
        Format::Srt => String::new(),
        Format::Ass => "[Script Info]\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,48,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,1,2,30,30,40,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n".into(),
    };
    use std::fmt::Write as _;
    for (index, cue) in cues.into_iter().enumerate() {
        let character = cue.character.replace(['\r', '\n'], " ");
        let caption = cue.caption.replace("\r\n", "\n").replace('\r', "\n");
        let start = (cue.start * 1000.0).round() / 1000.0;
        let end = (cue.end * 1000.0).round() / 1000.0;
        ensure!(
            (0.0..end).contains(&start) && end <= MAX_DURATION && !caption.trim().is_empty(),
            "Invalid subtitle cue {}",
            index + 1
        );
        if format == Format::Ass {
            let dialogue = format!(
                "Dialogue: 0,{},{},Default,{},0,0,0,,{}",
                stamp(start, format),
                stamp(end.max(((start * 100.0).round() + 1.0) / 100.0), format),
                character.replace(',', "，"),
                caption
                    .replace('\\', "\\\u{2060}")
                    .replace('{', "\\{")
                    .replace('}', "\\}")
                    .replace('\n', "\\N")
            );
            let metadata = AssCue {
                // The row is read without the spaces around it.
                hash: digest(dialogue.trim()),
                start,
                end,
                character,
                caption,
            };
            writeln!(
                out,
                "; DubLine-Cue: {}\n{dialogue}",
                serde_json::to_string(&metadata)?
            )?;
        } else {
            let role = escape(&character)
                .replace(']', "&#93;")
                .replace('[', "&#91;");
            let body = escape(&caption)
                .split('\n')
                .map(|row| if row.trim().is_empty() { format!("{row}&#8203;") } else { row.to_owned() })
                .collect::<Vec<_>>()
                .join("\n");
            writeln!(
                out,
                "{}\n{} --> {}",
                index + 1,
                stamp(start, format),
                stamp(end, format)
            )?;
            if format == Format::Vtt {
                writeln!(out, "<v {role}>{body}</v>\n")?;
            } else {
                writeln!(out, "[{role}]: {body}\n")?;
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_speaker_prefixes_like_the_original() -> Result<()> {
        let text = "1\n00:00:01,000 --> 00:00:02,000\nНагито: У меня есть идея.\n\n2\n00:00:03,000 --> 00:00:04,000\n(Sam): Hi\n\n3\n00:00:05,000 --> 00:00:06,000\nTime 10:30 is late, really very late indeed today\n";
        let lines = parse(text, Format::Srt)?;
        assert_eq!((lines[0].character.as_str(), lines[0].caption.as_str()), ("Нагито", "У меня есть идея."));
        assert_eq!((lines[1].character.as_str(), lines[1].caption.as_str()), ("Sam", "Hi"));
        assert_eq!(lines[2].character, "Time 10");
        Ok(())
    }

    #[test]
    fn valid_utf_8_with_replacement_characters_stays_as_it_is() {
        // What a careless conversion leaves of curly quotes: a valid file all the same.
        let text = "1\n00:00:01,000 --> 00:00:02,000\nI don\u{fffd}t know\n";
        assert_eq!(decode_text(text.as_bytes()), text);
        // A cut letter next to such characters does not make the file something else either.
        let cut = [&b"\xb0 "[..], "І\u{fffd}ван".as_bytes()].concat();
        assert_eq!(decode_text(&cut), "\u{fffd} І\u{fffd}ван");
    }

    #[cfg(windows)]
    #[test]
    fn text_in_old_encodings_is_told_apart() {
        let cyrillic = b"[Script Info]\n\xcf\xf0\xe8\xe2\xe5\xf2, \xff \xe8 \xf2\xfb"; // "Привет, я и ты"
        let western = b"Voil\xe0, un caf\xe9 \x96 c\x92est tout";
        for system in [1250, 1251, 1252, 65001] {
            assert_eq!(code_page(cyrillic, system), 1251, "{system}");
        }
        assert_eq!([1250, 1251, 1252, 65001].map(|system| code_page(western, system)), [1250, 1252, 1252, 1252]);
        // Greek and Japanese computers read their own files.
        assert_eq!([1253, 932].map(|system| code_page(cyrillic, system)), [1253, 932]);
        assert_eq!(decode_text("Привіт".as_bytes()), "Привіт");
        // UTF-8 cut in the middle of a letter stays UTF-8.
        let cut = "Привіт, як справи?".as_bytes();
        assert!(decode_text(&cut[1..]).ends_with("ривіт, як справи?"));
        assert_eq!(decode_text(b"\xff\xfeA\0B"), "A", "Half a letter at the end");
        assert_eq!(decode_text(b""), "");
    }

    #[test]
    fn preserves_cyrillic_multiline_and_exact_ass_times() -> Result<()> {
        let source = line(
            1,
            1.123,
            3.456,
            "Роль [А], Б".into(),
            "Привіт & <мир>\n\nдруга репліка".into(),
        )?;
        for format in [Format::Srt, Format::Vtt, Format::Ass] {
            let parsed = parse(&serialize(std::slice::from_ref(&source), format)?, format)?;
            assert_eq!(parsed, [source.clone()]);
        }
        Ok(())
    }
}
