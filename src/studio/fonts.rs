//! Font fallback that matches Chromium on Windows: Segoe UI, then Segoe UI Symbol for
//! text-style symbols, then Segoe UI Emoji for emoji-style characters.
use skrifa::{FontRef, MetadataProvider};

/// Characters with the Unicode `Emoji_Presentation` property, plus symbols the
/// original catalog always writes with U+FE0F.
const EMOJI: &[(u32, u32)] = &[
    (0x231A, 0x231B), (0x23E9, 0x23EC), (0x23F0, 0x23F0), (0x23F3, 0x23F3),
    (0x25FD, 0x25FE), (0x2614, 0x2615), (0x2648, 0x2653), (0x267B, 0x267B),
    (0x267F, 0x267F), (0x2693, 0x2693), (0x2699, 0x2699), (0x26A1, 0x26A1),
    (0x26AA, 0x26AB), (0x26BD, 0x26BE), (0x26C4, 0x26C5), (0x26CE, 0x26CE),
    (0x26D4, 0x26D4), (0x26EA, 0x26EA), (0x26F2, 0x26F3), (0x26F5, 0x26F5),
    (0x26FA, 0x26FA), (0x26FD, 0x26FD), (0x2705, 0x2705), (0x270A, 0x270B),
    (0x2728, 0x2728), (0x274C, 0x274C), (0x274E, 0x274E), (0x2753, 0x2755),
    (0x2757, 0x2757), (0x2795, 0x2797), (0x27B0, 0x27B0), (0x27BF, 0x27BF),
    (0x2B1B, 0x2B1C), (0x2B50, 0x2B50), (0x2B55, 0x2B55), (0x1F004, 0x1F004),
    (0x1F0CF, 0x1F0CF), (0x1F18E, 0x1F18E), (0x1F191, 0x1F19A), (0x1F1E6, 0x1F1FF),
    (0x1F201, 0x1F201), (0x1F21A, 0x1F21A), (0x1F22F, 0x1F22F), (0x1F232, 0x1F236),
    (0x1F238, 0x1F23A), (0x1F250, 0x1F251), (0x1F300, 0x1F320), (0x1F32D, 0x1F335),
    (0x1F337, 0x1F37C), (0x1F37E, 0x1F393), (0x1F399, 0x1F399), (0x1F39E, 0x1F39E),
    (0x1F3A0, 0x1F3CA), (0x1F3CF, 0x1F3D3), (0x1F3E0, 0x1F3F0), (0x1F3F4, 0x1F3F4),
    (0x1F3F8, 0x1F43E), (0x1F440, 0x1F440), (0x1F442, 0x1F4FC), (0x1F4FF, 0x1F53D),
    (0x1F54B, 0x1F54E), (0x1F550, 0x1F567), (0x1F57A, 0x1F57A), (0x1F595, 0x1F596),
    (0x1F5A4, 0x1F5A4), (0x1F5E3, 0x1F5E3), (0x1F5FB, 0x1F64F), (0x1F680, 0x1F6C5),
    (0x1F6CC, 0x1F6CC), (0x1F6D0, 0x1F6D2), (0x1F6D5, 0x1F6D7), (0x1F6DC, 0x1F6DF),
    (0x1F6EB, 0x1F6EC), (0x1F6F4, 0x1F6FC), (0x1F7E0, 0x1F7EB), (0x1F7F0, 0x1F7F0),
    (0x1F90C, 0x1F93A), (0x1F93C, 0x1F945), (0x1F947, 0x1F9FF), (0x1FA70, 0x1FAFF),
];

fn emoji(code: u32) -> bool {
    EMOJI.iter().any(|&(start, end)| (start..=end).contains(&code))
}

/// Returns `font` with emoji-style characters removed from its character map, so a
/// later color font draws them instead.
pub(super) fn without_emoji(font: &[u8]) -> Option<Vec<u8>> {
    let parsed = FontRef::new(font).ok()?;
    let mut mappings: Vec<(u32, u32)> = parsed
        .charmap()
        .mappings()
        .filter(|(code, _)| !emoji(*code))
        .map(|(code, glyph)| (code, glyph.to_u32()))
        .collect();
    mappings.sort_unstable();
    // Format 12 groups of consecutive code points and glyphs.
    let mut groups: Vec<(u32, u32, u32)> = Vec::new();
    for (code, glyph) in mappings {
        match groups.last_mut() {
            Some((start, end, first)) if *end + 1 == code && *first + (code - *start) == glyph => {
                *end = code
            }
            _ => groups.push((code, code, glyph)),
        }
    }
    let subtable_len = 16 + 12 * groups.len() as u32;
    let mut cmap = Vec::with_capacity(12 + subtable_len as usize);
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&3u16.to_be_bytes());
    cmap.extend_from_slice(&10u16.to_be_bytes());
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&12u16.to_be_bytes());
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&subtable_len.to_be_bytes());
    cmap.extend_from_slice(&0u32.to_be_bytes());
    cmap.extend_from_slice(&(groups.len() as u32).to_be_bytes());
    for (start, end, glyph) in groups {
        cmap.extend_from_slice(&start.to_be_bytes());
        cmap.extend_from_slice(&end.to_be_bytes());
        cmap.extend_from_slice(&glyph.to_be_bytes());
    }

    let directory = parsed.table_directory();
    let records = directory.table_records();
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(records.len());
    for record in records {
        let tag = record.tag().to_be_bytes();
        let data = if &tag == b"cmap" {
            cmap.clone()
        } else {
            let start = record.offset() as usize;
            font.get(start..start + record.length() as usize)?.to_vec()
        };
        tables.push((tag, data));
    }
    let count = tables.len() as u16;
    let mut output = Vec::with_capacity(font.len());
    output.extend_from_slice(&directory.sfnt_version().to_be_bytes());
    output.extend_from_slice(&count.to_be_bytes());
    let power = 1u16 << (15 - count.leading_zeros().min(15));
    let search = power * 16;
    output.extend_from_slice(&search.to_be_bytes());
    output.extend_from_slice(&(power.trailing_zeros() as u16).to_be_bytes());
    output.extend_from_slice(&(count * 16 - search).to_be_bytes());
    let mut offset = 12 + 16 * tables.len();
    let mut body = Vec::new();
    for (tag, data) in &tables {
        let checksum = data
            .chunks(4)
            .map(|chunk| {
                let mut word = [0u8; 4];
                word[..chunk.len()].copy_from_slice(chunk);
                u32::from_be_bytes(word)
            })
            .fold(0u32, u32::wrapping_add);
        output.extend_from_slice(tag);
        output.extend_from_slice(&checksum.to_be_bytes());
        output.extend_from_slice(&(offset as u32).to_be_bytes());
        output.extend_from_slice(&(data.len() as u32).to_be_bytes());
        body.extend_from_slice(data);
        while body.len() % 4 != 0 {
            body.push(0);
        }
        offset = 12 + 16 * tables.len() + body.len();
    }
    output.extend_from_slice(&body);
    Some(output)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn symbol_font_keeps_text_symbols_and_drops_emoji() {
        let Ok(font) = std::fs::read("C:/Windows/Fonts/seguisym.ttf") else {
            return;
        };
        let filtered = without_emoji(&font).expect("font rebuilt");
        let charmap = FontRef::new(&filtered).unwrap().charmap();
        assert!(charmap.map('▶').is_some());
        assert!(charmap.map('📁').is_none());
        assert!(charmap.map('A').is_some());
    }
}
