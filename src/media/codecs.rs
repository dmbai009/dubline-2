//! Codec names for Media Foundation subtypes and the Microsoft Store
//! extensions that add the missing Windows decoders.

/// A Microsoft Store package that installs a Media Foundation decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extension {
    pub product: &'static str,
    pub name: &'static str,
}

impl Extension {
    /// Opens the product page in the Microsoft Store app.
    pub fn store_url(&self) -> String {
        format!("ms-windows-store://pdp/?ProductId={}", self.product)
    }
}

/// Free for PCs whose graphics adapter decodes HEVC in hardware.
pub const HEVC_OEM: Extension = Extension { product: "9N4WGH0Z6VHQ", name: "HEVC Video Extensions from Device Manufacturer" };
/// The paid package with a software decoder for every PC.
pub const HEVC: Extension = Extension { product: "9NMZLZ57R3T7", name: "HEVC Video Extensions" };
pub const AV1: Extension = Extension { product: "9MVZQVXJBQ9V", name: "AV1 Video Extension" };
pub const VP9: Extension = Extension { product: "9N4D0MSMP0PT", name: "VP9 Video Extensions" };
pub const MPEG2: Extension = Extension { product: "9N95Q1ZZPMH4", name: "MPEG-2 Video Extension" };
pub const WEB_MEDIA: Extension = Extension { product: "9N5TDP8VCMHS", name: "Web Media Extensions" };
pub const DOLBY: Extension = Extension { product: "9NVJQJBDKN97", name: "Dolby Digital Plus decoder for OEMs" };

/// A codec as the user knows it, with the Store packages that decode it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Codec {
    pub name: String,
    /// The short lowercase tag kept in projects (`aac`, `opus`, `hevc`…).
    pub tag: String,
    pub extensions: &'static [Extension],
}

/// FourCC subtypes share this tail: `XXXXXXXX-0000-0010-8000-00AA00389B71`.
const FOURCC_BASE: u128 = 0x0000_0000_0000_0010_8000_00aa_0038_9b71;
const FOURCC_MASK: u128 = 0x0000_0000_ffff_ffff_ffff_ffff_ffff_ffff;

const VIDEO: &[(u128, &str, &str, &[Extension])] = &[
    (0x34363248_0000_0010_8000_00aa00389b71, "H.264", "h264", &[]),
    (0x43564548_0000_0010_8000_00aa00389b71, "HEVC (H.265)", "hevc", &[HEVC_OEM, HEVC]),
    (0x35363248_0000_0010_8000_00aa00389b71, "HEVC (H.265)", "hevc", &[HEVC_OEM, HEVC]),
    (0x53564548_0000_0010_8000_00aa00389b71, "HEVC (H.265)", "hevc", &[HEVC_OEM, HEVC]),
    (0x31305641_0000_0010_8000_00aa00389b71, "AV1", "av1", &[AV1]),
    (0x30395056_0000_0010_8000_00aa00389b71, "VP9", "vp9", &[VP9]),
    (0x30385056_0000_0010_8000_00aa00389b71, "VP8", "vp8", &[]),
    (0xe06d8026_db46_11cf_b4d1_00805f6cbbea, "MPEG-2", "mpeg2", &[MPEG2]),
    (0x5634504d_0000_0010_8000_00aa00389b71, "MPEG-4 Part 2", "mpeg4", &[]),
    (0x5334504d_0000_0010_8000_00aa00389b71, "MPEG-4 Part 2", "mpeg4", &[]),
    (0x3334504d_0000_0010_8000_00aa00389b71, "MPEG-4 Part 2 (MS v3)", "msmpeg4v3", &[]),
    (0x31564d57_0000_0010_8000_00aa00389b71, "Windows Media Video 7", "wmv1", &[]),
    (0x32564d57_0000_0010_8000_00aa00389b71, "Windows Media Video 8", "wmv2", &[]),
    (0x33564d57_0000_0010_8000_00aa00389b71, "Windows Media Video 9", "wmv3", &[]),
    (0x31435657_0000_0010_8000_00aa00389b71, "VC-1", "vc1", &[]),
    (0x47504a4d_0000_0010_8000_00aa00389b71, "Motion JPEG", "mjpeg", &[]),
    (0x6f656874_0000_0010_8000_00aa00389b71, "Theora", "theora", &[WEB_MEDIA]),
    (0x6e637061_0000_0010_8000_00aa00389b71, "Apple ProRes", "prores", &[]),
    (0x68637061_0000_0010_8000_00aa00389b71, "Apple ProRes", "prores", &[]),
    (0x73637061_0000_0010_8000_00aa00389b71, "Apple ProRes", "prores", &[]),
    (0x6f637061_0000_0010_8000_00aa00389b71, "Apple ProRes", "prores", &[]),
    (0x68347061_0000_0010_8000_00aa00389b71, "Apple ProRes", "prores", &[]),
];

const AUDIO: &[(u128, &str, &str, &[Extension])] = &[
    (0x00001610_0000_0010_8000_00aa00389b71, "AAC", "aac", &[]),
    (0x00001600_0000_0010_8000_00aa00389b71, "AAC", "aac", &[]),
    (0x00000055_0000_0010_8000_00aa00389b71, "MP3", "mp3", &[]),
    (0x00000050_0000_0010_8000_00aa00389b71, "MPEG audio", "mp2", &[]),
    (0xe06d802c_db46_11cf_b4d1_00805f6cbbea, "AC-3 (Dolby Digital)", "ac3", &[DOLBY]),
    (0x00000092_0000_0010_8000_00aa00389b71, "AC-3 (Dolby Digital)", "ac3", &[DOLBY]),
    (0xa7fb87af_2d02_42fb_a4d4_05cd93843bdd, "E-AC-3 (Dolby Digital Plus)", "eac3", &[DOLBY]),
    (0x0000ac40_0000_0010_8000_00aa00389b71, "AC-4", "ac4", &[]),
    (0x00000008_0000_0010_8000_00aa00389b71, "DTS", "dts", &[]),
    (0xe06d8033_db46_11cf_b4d1_00805f6cbbea, "DTS", "dts", &[]),
    (0xa2e58eb7_0fa9_48bb_a40c_fa0e156d0645, "DTS-HD", "dts", &[]),
    (0x45b37c1b_8c70_4e59_a7be_a1e42c81c80d, "DTS-HD MA", "dts", &[]),
    (0x0000704f_0000_0010_8000_00aa00389b71, "Opus", "opus", &[]),
    (0x8d2fd10b_5841_4a6b_8905_588fec1aded9, "Vorbis", "vorbis", &[WEB_MEDIA]),
    (0x0000f1ac_0000_0010_8000_00aa00389b71, "FLAC", "flac", &[]),
    (0x00006c61_0000_0010_8000_00aa00389b71, "ALAC", "alac", &[]),
    (0x00000001_0000_0010_8000_00aa00389b71, "PCM", "pcm", &[]),
    (0x00000003_0000_0010_8000_00aa00389b71, "PCM", "pcm", &[]),
    (0xe06d8032_db46_11cf_b4d1_00805f6cbbea, "PCM", "pcm", &[]),
    (0x00000161_0000_0010_8000_00aa00389b71, "Windows Media Audio", "wma", &[]),
    (0x00000162_0000_0010_8000_00aa00389b71, "Windows Media Audio Pro", "wma", &[]),
    (0x00000163_0000_0010_8000_00aa00389b71, "Windows Media Audio Lossless", "wma", &[]),
    (0x00007361_0000_0010_8000_00aa00389b71, "AMR", "amr", &[]),
    (0x00007362_0000_0010_8000_00aa00389b71, "AMR-WB", "amr", &[]),
];

/// The MPEG-4 source names sample entries it does not know by their FourCC
/// on this base: `XXXXXXXX-767A-494D-B478-F29D25DC9037`.
const MPEG4_BASE: u128 = 0x0000_0000_767a_494d_b478_f29d_25dc_9037;

/// Sample-entry FourCCs of MP4 and QuickTime files.
const FOURCC: &[(&str, &str, &str, &[Extension])] = &[
    ("avc1", "H.264", "h264", &[]),
    ("avc3", "H.264", "h264", &[]),
    ("hvc1", "HEVC (H.265)", "hevc", &[HEVC_OEM, HEVC]),
    ("hev1", "HEVC (H.265)", "hevc", &[HEVC_OEM, HEVC]),
    ("av01", "AV1", "av1", &[AV1]),
    ("vp09", "VP9", "vp9", &[VP9]),
    ("vp08", "VP8", "vp8", &[]),
    ("apco", "Apple ProRes", "prores", &[]),
    ("apcs", "Apple ProRes", "prores", &[]),
    ("apcn", "Apple ProRes", "prores", &[]),
    ("apch", "Apple ProRes", "prores", &[]),
    ("ap4h", "Apple ProRes", "prores", &[]),
    ("ap4x", "Apple ProRes", "prores", &[]),
    ("Opus", "Opus", "opus", &[]),
    ("mp4a", "AAC", "aac", &[]),
    ("ac-3", "AC-3 (Dolby Digital)", "ac3", &[DOLBY]),
    ("ec-3", "E-AC-3 (Dolby Digital Plus)", "eac3", &[DOLBY]),
    ("ac-4", "AC-4", "ac4", &[]),
    ("dtsc", "DTS", "dts", &[]),
    ("dtsh", "DTS-HD", "dts", &[]),
    ("dtsl", "DTS-HD MA", "dts", &[]),
    ("fLaC", "FLAC", "flac", &[]),
    ("alac", "ALAC", "alac", &[]),
];

fn lookup(table: &[(u128, &str, &str, &'static [Extension])], subtype: u128) -> Codec {
    if let Some((_, name, tag, extensions)) = table.iter().find(|(guid, ..)| *guid == subtype) {
        return Codec { name: (*name).into(), tag: (*tag).into(), extensions };
    }
    // Unknown FourCC subtypes are named by their four letters, others by the GUID.
    let code = (subtype >> 96) as u32;
    let letters = match subtype & FOURCC_MASK {
        FOURCC_BASE => Some(code.to_le_bytes()),
        MPEG4_BASE => Some(code.to_be_bytes()),
        _ => None,
    }
    .map(|bytes| bytes.iter().map(|&byte| byte as char).collect::<String>());
    if let Some(letters) = &letters
        && let Some((_, name, tag, extensions)) = FOURCC.iter().find(|(fourcc, ..)| fourcc == letters)
    {
        return Codec { name: (*name).into(), tag: (*tag).into(), extensions };
    }
    let name = match letters {
        Some(letters) => {
            let trimmed = letters.trim_matches(|c: char| c == '\0' || c == ' ');
            if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_graphic()) {
                trimmed.to_owned()
            } else {
                format!("0x{code:04X}")
            }
        }
        None => format!("{{{subtype:032X}}}"),
    };
    Codec { tag: name.to_ascii_lowercase(), name, extensions: &[] }
}

/// Names the codec of a Media Foundation video subtype.
pub fn video(subtype: u128) -> Codec {
    lookup(VIDEO, subtype)
}

/// Names a video codec by the tag kept in projects (`hevc`, `av1`…), as the in-app demuxers
/// report it.
pub fn video_tag(tag: &str) -> Codec {
    if let Some((_, name, tag, extensions)) = VIDEO.iter().find(|(_, _, known, _)| *known == tag) {
        return Codec { name: (*name).into(), tag: (*tag).into(), extensions };
    }
    Codec { name: tag.to_uppercase(), tag: tag.into(), extensions: &[] }
}

/// Names the codec of a Media Foundation audio subtype.
pub fn audio(subtype: u128) -> Codec {
    lookup(AUDIO, subtype)
}

/// Names an audio codec by the tag kept in projects.
pub fn audio_tag(tag: &str) -> Codec {
    match AUDIO.iter().find(|(_, _, known, _)| *known == tag) {
        Some((_, name, tag, extensions)) => Codec { name: (*name).into(), tag: (*tag).into(), extensions },
        None => Codec { name: tag.to_uppercase(), tag: tag.into(), extensions: &[] },
    }
}

/// Names a Symphonia audio codec, for files Media Foundation cannot open.
pub fn symphonia(codec: symphonia::core::codecs::audio::AudioCodecId) -> Codec {
    use symphonia::core::codecs::audio::well_known::*;
    let (name, tag, extensions): (&str, &str, &'static [Extension]) = match codec {
        CODEC_ID_AAC => ("AAC", "aac", &[]),
        CODEC_ID_MP3 => ("MP3", "mp3", &[]),
        CODEC_ID_MP1 | CODEC_ID_MP2 => ("MPEG audio", "mp2", &[]),
        CODEC_ID_OPUS => ("Opus", "opus", &[]),
        CODEC_ID_VORBIS => ("Vorbis", "vorbis", &[WEB_MEDIA]),
        CODEC_ID_FLAC => ("FLAC", "flac", &[]),
        CODEC_ID_ALAC => ("ALAC", "alac", &[]),
        CODEC_ID_AC3 => ("AC-3 (Dolby Digital)", "ac3", &[DOLBY]),
        CODEC_ID_EAC3 => ("E-AC-3 (Dolby Digital Plus)", "eac3", &[DOLBY]),
        CODEC_ID_AC4 => ("AC-4", "ac4", &[]),
        CODEC_ID_DCA => ("DTS", "dts", &[]),
        CODEC_ID_TRUEHD => ("Dolby TrueHD", "truehd", &[]),
        CODEC_ID_WMA => ("Windows Media Audio", "wma", &[]),
        CODEC_ID_WAVPACK => ("WavPack", "wavpack", &[]),
        id if (CODEC_ID_PCM_S32LE..=CODEC_ID_PCM_MULAW).contains(&id) => ("PCM", "pcm", &[]),
        id if (CODEC_ID_ADPCM_G722..=CODEC_ID_ADPCM_IMA_QT).contains(&id) => ("ADPCM", "adpcm", &[]),
        other => return Codec { name: format!("audio codec {other}"), tag: "audio".into(), extensions: &[] },
    };
    Codec { name: name.into(), tag: tag.into(), extensions }
}

/// What kind of track a codec problem is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Track {
    Video,
    Audio,
}

/// Why a track cannot be decoded on this PC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// No decoder for the codec is registered with Windows.
    NoDecoder,
    /// A decoder exists but refuses this stream (profile, bit depth, size).
    Refused,
}

/// A track that Windows (and the built-in decoders) cannot decode, with what
/// would fix it. Travels inside `anyhow::Error` so the interface can offer
/// the Store page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsupported {
    pub track: Track,
    pub codec: Codec,
    pub reason: Reason,
    /// Extra detail, such as `10-bit`.
    pub detail: String,
}

impl Unsupported {
    /// Finds the codec problem anywhere in an error chain.
    pub fn find(error: &anyhow::Error) -> Option<&Unsupported> {
        error.chain().find_map(|cause| cause.downcast_ref::<Unsupported>())
    }
}

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let what = match self.track {
            Track::Video => "video",
            Track::Audio => "audio track",
        };
        let codec = if self.detail.is_empty() {
            self.codec.name.clone()
        } else {
            format!("{} {}", self.detail, self.codec.name)
        };
        match (self.reason, self.codec.extensions) {
            (Reason::NoDecoder, []) => write!(f, "The {what} uses {codec}, and Windows has no decoder for it"),
            (Reason::NoDecoder, [first, ..]) => write!(
                f,
                "The {what} uses {codec}, and Windows has no decoder for it. Install “{}” from the Microsoft Store and try again",
                first.name
            ),
            (Reason::Refused, []) => write!(f, "The {what} uses {codec}, which the Windows decoder cannot play"),
            (Reason::Refused, [first, ..]) => write!(
                f,
                "The {what} uses {codec}, which the installed Windows decoder cannot play. Installing or updating “{}” from the Microsoft Store may help",
                first.name
            ),
        }
    }
}

impl std::error::Error for Unsupported {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_known_and_unknown_subtypes() {
        assert_eq!(video(0x43564548_0000_0010_8000_00aa00389b71).tag, "hevc");
        assert_eq!(video(0x43564548_0000_0010_8000_00aa00389b71).extensions, &[HEVC_OEM, HEVC]);
        assert_eq!(video(0x31305641_0000_0010_8000_00aa00389b71).extensions[0].product, "9MVZQVXJBQ9V");
        assert_eq!(video(0x30395056_0000_0010_8000_00aa00389b71).name, "VP9");
        assert_eq!(video(0xe06d8026_db46_11cf_b4d1_00805f6cbbea).extensions, &[MPEG2]);
        assert_eq!(audio(0xa7fb87af_2d02_42fb_a4d4_05cd93843bdd).tag, "eac3");
        assert_eq!(audio(0x0000704f_0000_0010_8000_00aa00389b71).name, "Opus");
        assert_eq!(audio_tag("dts").name, "DTS");
        assert_eq!(audio_tag("eac3").extensions, &[DOLBY]);
        assert_eq!(audio_tag("truehd").name, "TRUEHD");
        assert_eq!(video_tag("hevc").extensions, &[HEVC_OEM, HEVC]);
        assert_eq!(video_tag("mpeg4").name, "MPEG-4 Part 2");
        assert_eq!(video_tag("div3").name, "DIV3");
        assert_eq!(audio(0x8d2fd10b_5841_4a6b_8905_588fec1aded9).extensions, &[WEB_MEDIA]);
        // A listed and an unlisted FourCC.
        assert_eq!(video(0x33637661_0000_0010_8000_00aa00389b71).tag, "h264");
        let unknown = video(0x317a7978_0000_0010_8000_00aa00389b71);
        assert_eq!((unknown.name.as_str(), unknown.tag.as_str()), ("xyz1", "xyz1"));
        assert!(audio(0x1234_5678_9abc_def0_1234_5678_9abc_def0).name.starts_with('{'));
        // MP4 sample entries Media Foundation has no subtype for.
        assert_eq!(audio(0x4f707573_767a_494d_b478_f29d25dc9037).tag, "opus");
        assert_eq!(video(0x6170636f_767a_494d_b478_f29d25dc9037).name, "Apple ProRes");
        assert_eq!(video(0x61626364_767a_494d_b478_f29d25dc9037).name, "abcd");
    }

    #[test]
    fn names_symphonia_codecs() {
        use symphonia::core::codecs::audio::well_known::*;
        assert_eq!(symphonia(CODEC_ID_OPUS).tag, "opus");
        assert_eq!(symphonia(CODEC_ID_PCM_S16LE).tag, "pcm");
        assert_eq!(symphonia(CODEC_ID_DCA).name, "DTS");
        assert_eq!(symphonia(CODEC_ID_TRUEHD).tag, "truehd");
    }

    #[test]
    fn explains_the_fix() {
        let problem = Unsupported { track: Track::Video, codec: video(0x31305641_0000_0010_8000_00aa00389b71), reason: Reason::NoDecoder, detail: String::new() };
        let text = problem.to_string();
        assert!(text.contains("AV1") && text.contains("AV1 Video Extension"), "{text}");
        let error = anyhow::Error::new(problem.clone()).context("Importing");
        assert_eq!(Unsupported::find(&error), Some(&problem));
        assert_eq!(AV1.store_url(), "ms-windows-store://pdp/?ProductId=9MVZQVXJBQ9V");
    }
}
