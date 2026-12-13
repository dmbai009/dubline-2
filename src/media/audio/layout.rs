//! Speaker positions of decoded channels and the fold-down to stereo.
use crate::audio::Stereo;

/// Where a decoded channel is meant to play.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Speaker {
    FrontLeft,
    FrontRight,
    Center,
    Lfe,
    BackLeft,
    BackRight,
    BackCenter,
    SideLeft,
    SideRight,
    /// Left of centre, wide left, top front or top back left…
    OtherLeft,
    OtherRight,
    /// Top centre, a second LFE's partner, centre surround…
    OtherCenter,
    /// A channel the stream does not place.
    Unknown,
}

use Speaker::*;

/// The WAVE (`WAVEFORMATEXTENSIBLE`) layouts by channel count, which FFmpeg and Windows also
/// assume when a stream names none.
pub fn wave(channels: usize) -> Vec<Speaker> {
    match channels {
        1 => vec![Center],
        2 => vec![FrontLeft, FrontRight],
        3 => vec![FrontLeft, FrontRight, Center],
        4 => vec![FrontLeft, FrontRight, BackLeft, BackRight],
        5 => vec![FrontLeft, FrontRight, Center, BackLeft, BackRight],
        6 => vec![FrontLeft, FrontRight, Center, Lfe, BackLeft, BackRight],
        7 => vec![FrontLeft, FrontRight, Center, Lfe, BackCenter, SideLeft, SideRight],
        8 => vec![FrontLeft, FrontRight, Center, Lfe, BackLeft, BackRight, SideLeft, SideRight],
        n => {
            let mut layout = wave(8);
            layout.resize(n, Unknown);
            layout
        }
    }
}

/// The Vorbis (and Opus) order of 1 to 8 channels (Vorbis I specification §4.3.9).
pub fn vorbis(channels: usize) -> Vec<Speaker> {
    match channels {
        3 => vec![FrontLeft, Center, FrontRight],
        5 => vec![FrontLeft, Center, FrontRight, BackLeft, BackRight],
        6 => vec![FrontLeft, Center, FrontRight, BackLeft, BackRight, Lfe],
        7 => vec![FrontLeft, Center, FrontRight, SideLeft, SideRight, BackCenter, Lfe],
        8 => vec![FrontLeft, Center, FrontRight, SideLeft, SideRight, BackLeft, BackRight, Lfe],
        n => wave(n),
    }
}

/// The speakers of a WAVE channel mask, lowest bit first (Symphonia's positions extend it
/// past bit 17), or the WAVE layout when the mask does not fit the channel count.
pub fn from_mask(mask: u64, channels: usize) -> Vec<Speaker> {
    const BITS: [Speaker; 26] = [
        FrontLeft, FrontRight, Center, Lfe, BackLeft, BackRight, OtherLeft, OtherRight, BackCenter, SideLeft, SideRight, OtherCenter, OtherLeft,
        OtherCenter, OtherRight, OtherLeft, OtherCenter, OtherRight, Lfe, OtherLeft, OtherRight, OtherCenter, OtherLeft, OtherRight, OtherLeft,
        OtherRight,
    ];
    let layout: Vec<Speaker> = (0..BITS.len()).filter(|bit| mask & (1 << bit) != 0).map(|bit| BITS[bit]).collect();
    if layout.len() != channels {
        return wave(channels);
    }
    layout
}

/// Folds channels down to stereo the way FFmpeg does by default: the centre and the
/// surrounds at -3 dB, the LFE left out, and both sides scaled so a full-scale signal in
/// every channel stays at full scale.
#[derive(Clone, Debug, PartialEq)]
pub struct Mix {
    layout: Vec<Speaker>,
    gains: Vec<(f32, f32)>,
}

impl Mix {
    pub fn new(layout: &[Speaker]) -> Self {
        const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
        let gains: Vec<(f32, f32)> = match layout {
            // Mono plays on both sides at its own level.
            [_] => vec![(1.0, 1.0)],
            [Unknown, Unknown] => vec![(1.0, 0.0), (0.0, 1.0)],
            _ => layout
                .iter()
                .map(|speaker| match speaker {
                    FrontLeft => (1.0, 0.0),
                    FrontRight => (0.0, 1.0),
                    Center => (HALF, HALF),
                    Lfe => (0.0, 0.0),
                    BackLeft | SideLeft | OtherLeft => (HALF, 0.0),
                    BackRight | SideRight | OtherRight => (0.0, HALF),
                    BackCenter | OtherCenter => (0.5, 0.5),
                    Unknown => (0.0, 0.0),
                })
                .collect(),
        };
        let (left, right) = gains.iter().fold((0.0, 0.0), |(l, r), (a, b)| (l + a, r + b));
        let scale = |sum: f32| if sum > 1.0 { 1.0 / sum } else { 1.0 };
        let (left, right) = (scale(left), scale(right));
        Self { layout: layout.to_vec(), gains: gains.into_iter().map(|(l, r)| (l * left, r * right)).collect() }
    }

    pub fn layout(&self) -> &[Speaker] {
        &self.layout
    }

    /// One interleaved frame (a sample of every channel) to stereo.
    pub fn apply(&self, frame: &[f32]) -> Stereo {
        let mut out = [0.0f32; 2];
        for (value, (left, right)) in frame.iter().zip(&self.gains) {
            let value = if value.is_finite() { *value } else { 0.0 };
            out[0] += value * left;
            out[1] += value * right;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_surround_down_like_ffmpeg() {
        let mix = Mix::new(&wave(6));
        // FFmpeg's default 5.1 to stereo: FL 0.414, FC and BL 0.293, LFE dropped.
        let [left, right] = mix.apply(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert!((left - 0.414).abs() < 1e-3 && right == 0.0, "{left} {right}");
        let [left, right] = mix.apply(&[0.0, 0.0, 1.0, 0.0, 0.0, 0.0]);
        assert!((left - 0.293).abs() < 1e-3 && (left - right).abs() < 1e-6);
        assert_eq!(mix.apply(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0]), [0.0, 0.0]);
        let [left, right] = mix.apply(&[0.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
        assert!(left == 0.0 && right > 0.2);
        let [left, right] = mix.apply(&[1.0; 6]);
        assert!((left - 1.0).abs() < 1e-6 && (right - 1.0).abs() < 1e-6);
        // 5.0 without an LFE keeps its surrounds, 7.1 its sides.
        let five = Mix::new(&wave(5));
        assert!(five.apply(&[0.0, 0.0, 0.0, 1.0, 0.0])[0] > 0.2);
        let seven = Mix::new(&wave(8));
        assert!(seven.apply(&[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0])[1] > 0.2);
        assert_eq!(Mix::new(&[Center]).apply(&[0.5]), [0.5, 0.5]);
        assert_eq!(Mix::new(&wave(2)).apply(&[f32::NAN, 1.0]), [0.0, 1.0]);
    }

    #[test]
    fn reads_channel_masks() {
        assert_eq!(from_mask(0x3F, 6), wave(6));
        assert_eq!(from_mask(0x60F, 6), vec![FrontLeft, FrontRight, Center, Lfe, SideLeft, SideRight]);
        assert_eq!(from_mask(0x3, 6), wave(6));
    }
}
