//! The GPU preview against the CPU conversion, and the colour arithmetic both follow against
//! reference values.
use crate::display::Offscreen;
use crate::media::video::color::{self, ColorInfo, Decoding, Tone};
use crate::media::video::{Chroma, ChromaLocation, Factory, Matrix, PixelFormat, Plane, Player, Samples, VideoFrame, convert};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// One GPU for every test, or none when the machine has no adapter (the tests then pass
/// without comparing).
fn gpu() -> Option<MutexGuard<'static, Offscreen>> {
    static GPU: OnceLock<Option<Mutex<Offscreen>>> = OnceLock::new();
    let gpu = GPU.get_or_init(|| {
        let found = Offscreen::headless();
        match &found {
            Some((_, info)) => eprintln!("GPU: {} ({:?})", info.name, info.backend),
            None => eprintln!("No GPU adapter: GPU comparisons skipped"),
        }
        found.map(|(offscreen, _)| Mutex::new(offscreen))
    });
    gpu.as_ref().map(|gpu| gpu.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
}

/// Largest and mean difference of R, G, B between two RGBA pictures.
fn difference(a: &[u8], b: &[u8]) -> (u8, f64) {
    assert_eq!(a.len(), b.len());
    let mut largest = 0;
    let mut total = 0u64;
    for (a, b) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        for channel in 0..3 {
            let step = a[channel].abs_diff(b[channel]);
            largest = largest.max(step);
            total += u64::from(step);
        }
    }
    (largest, total as f64 / (a.len() / 4 * 3) as f64)
}

/// A frame of busy test content: gradients, edges and colours over the whole code range
/// (studio-range sources overshoot a little, as real ones do).
fn synthetic(format: PixelFormat, color: ColorInfo, width: usize, height: usize) -> VideoFrame {
    let mut seed = 0x2545_f491_u32;
    let mut noise = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let bits = format.bit_depth();
    let top = (1u32 << bits) - 1;
    let mut value = |x: usize, y: usize, width: usize, height: usize, component: usize| -> u32 {
        let fx = x as f64 / width.max(2) as f64;
        let fy = y as f64 / height.max(2) as f64;
        let base = match component {
            0 => 0.03 + 0.94 * fx,
            1 => 0.5 + 0.48 * (fy * 6.0).sin(),
            _ => 0.5 + 0.48 * ((fx + fy) * 5.0).cos(),
        };
        // A hard edge and some grain.
        let edge = if (x / 7 + y / 5) % 3 == 0 { 0.15 } else { 0.0 };
        let grain = f64::from(noise() % 1000) / 1000.0 * 0.04 - 0.02;
        ((base + edge + grain).clamp(0.0, 1.0) * f64::from(top)).round() as u32
    };
    let plane8 = |samples: Vec<u8>, width: usize, height: usize| Plane::packed(Samples::U8(Arc::new(samples)), width, height);
    let plane16 = |samples: Vec<u16>, width: usize, height: usize| Plane::packed(Samples::U16(Arc::new(samples)), width, height);
    let planes = match format {
        PixelFormat::Yuv { chroma, bits } => {
            let (sx, sy) = chroma.shifts();
            let (cw, ch) = (width.div_ceil(1 << sx), height.div_ceil(1 << sy));
            let sizes = [(width, height), (cw, ch), (cw, ch)];
            sizes
                .iter()
                .enumerate()
                .map(|(component, &(w, h))| {
                    let samples: Vec<u32> = (0..w * h).map(|i| value(i % w, i / w, w, h, component)).collect();
                    if bits > 8 { plane16(samples.iter().map(|&v| v as u16).collect(), w, h) } else { plane8(samples.iter().map(|&v| v as u8).collect(), w, h) }
                })
                .collect()
        }
        PixelFormat::Nv12 | PixelFormat::P010 => {
            let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
            let luma: Vec<u32> = (0..width * height).map(|i| value(i % width, i / width, width, height, 0)).collect();
            let chroma: Vec<u32> = (0..cw * ch * 2).map(|i| value((i / 2) % cw, (i / 2) / cw, cw, ch, 1 + i % 2)).collect();
            if format == PixelFormat::P010 {
                // Ten bits in the high bits.
                vec![plane16(luma.iter().map(|&v| (v << 6) as u16).collect(), width, height), plane16(chroma.iter().map(|&v| (v << 6) as u16).collect(), cw * 2, ch)]
            } else {
                vec![plane8(luma.iter().map(|&v| v as u8).collect(), width, height), plane8(chroma.iter().map(|&v| v as u8).collect(), cw * 2, ch)]
            }
        }
        PixelFormat::Rgba8 => {
            let samples: Vec<u8> = (0..width * height * 4).map(|i| if i % 4 == 3 { 255 } else { value((i / 4) % width, (i / 4) / width, width, height, i % 4) as u8 }).collect();
            vec![plane8(samples, width * 4, height)]
        }
    };
    VideoFrame { width, height, format, planes, pts: 0.0, duration: 0.04, color, shown: None }
}

#[test]
fn incomplete_picture_planes_are_refused_before_conversion_or_upload() {
    for format in [
        PixelFormat::Yuv { chroma: Chroma::C420, bits: 8 },
        PixelFormat::Yuv { chroma: Chroma::C422, bits: 10 },
        PixelFormat::Yuv { chroma: Chroma::C444, bits: 8 },
        PixelFormat::Nv12,
        PixelFormat::P010,
        PixelFormat::Rgba8,
    ] {
        let frame = synthetic(format, ColorInfo::default(), 35, 21);
        assert!(frame.is_valid());
        for index in 0..frame.planes.len() {
            for damage in [
                |plane: &mut Plane| plane.width -= 1,
                |plane: &mut Plane| plane.height -= 1,
                |plane: &mut Plane| plane.stride -= 1,
                |plane: &mut Plane| plane.offset = usize::MAX,
                |plane: &mut Plane| plane.stride = usize::MAX,
            ] {
                let mut broken = frame.clone();
                damage(&mut broken.planes[index]);
                assert!(!broken.is_valid(), "{format:?} accepted damaged plane {index}");
            }
        }
    }
}

fn compare(gpu: &mut Offscreen, frame: &VideoFrame, width: usize, height: usize, dither: bool) -> (u8, f64) {
    gpu.dither = Some(dither);
    let cpu = convert::to_rgba(frame, width, height);
    let shown = gpu.to_rgba(frame, width as u32, height as u32).expect("GPU conversion");
    difference(&cpu, &shown)
}

const BT709: (u8, u8, u8) = (1, 1, 1);
const BT601: (u8, u8, u8) = (6, 6, 6);
const BT2020: (u8, u8, u8) = (9, 14, 9);
const PQ: (u8, u8, u8) = (9, 16, 9);
const HLG: (u8, u8, u8) = (9, 18, 9);

fn colour((primaries, transfer, matrix): (u8, u8, u8), full: bool) -> ColorInfo {
    ColorInfo::from_codes(primaries, transfer, matrix, Some(full))
}

#[test]
fn the_gpu_converts_like_the_cpu_for_every_format_matrix_range_and_transfer() {
    let Some(mut gpu) = gpu() else { return };
    let formats = [
        ("4:2:0 8-bit", PixelFormat::Yuv { chroma: Chroma::C420, bits: 8 }),
        ("4:2:2 8-bit", PixelFormat::Yuv { chroma: Chroma::C422, bits: 8 }),
        ("4:4:4 8-bit", PixelFormat::Yuv { chroma: Chroma::C444, bits: 8 }),
        ("4:2:0 10-bit", PixelFormat::Yuv { chroma: Chroma::C420, bits: 10 }),
        ("4:2:2 10-bit", PixelFormat::Yuv { chroma: Chroma::C422, bits: 10 }),
        ("4:4:4 12-bit", PixelFormat::Yuv { chroma: Chroma::C444, bits: 12 }),
        ("NV12", PixelFormat::Nv12),
        ("P010", PixelFormat::P010),
    ];
    let colours = [
        ("BT.709 limited", colour(BT709, false)),
        ("BT.709 full", colour(BT709, true)),
        ("BT.601 limited", colour(BT601, false)),
        ("BT.2020 limited", colour(BT2020, false)),
        ("BT.2020 PQ", colour(PQ, false)),
        ("BT.2020 HLG", colour(HLG, false)),
        ("BT.2020 PQ full", colour(PQ, true)),
    ];
    // Same size, smaller (the usual preview), larger, and odd sizes.
    let sizes = [(96, 54, 96, 54), (96, 54, 37, 21), (64, 36, 101, 57), (97, 55, 97, 55)];
    let mut report = String::new();
    for (format_name, format) in formats {
        for (colour_name, color) in colours {
            let mut worst = (0, 0.0f64);
            for (width, height, out_width, out_height) in sizes {
                let frame = synthetic(format, color, width, height);
                let (largest, mean) = compare(&mut gpu, &frame, out_width, out_height, false);
                worst = (worst.0.max(largest), worst.1.max(mean));
            }
            report += &format!("{format_name:>13} {colour_name:<16} max {} mean {:.4}\n", worst.0, worst.1);
            let limit = if color.is_hdr() { 2 } else { 1 };
            assert!(worst.0 <= limit && worst.1 < 0.05, "{format_name} {colour_name}: max {} mean {}", worst.0, worst.1);
        }
    }
    // RGB sources: RGBA frames and the identity matrix.
    for (name, frame) in [
        ("RGBA", synthetic(PixelFormat::Rgba8, ColorInfo::from_codes(1, 13, 0, Some(true)), 96, 54)),
        ("GBR 4:4:4", synthetic(PixelFormat::Yuv { chroma: Chroma::C444, bits: 10 }, ColorInfo::from_codes(1, 13, 0, Some(true)), 96, 54)),
    ] {
        for (width, height) in [(96, 54), (41, 23)] {
            let (largest, mean) = compare(&mut gpu, &frame, width, height, false);
            report += &format!("{name:>13} {width}x{height:<13} max {largest} mean {mean:.4}\n");
            assert!(largest <= 1 && mean < 0.05, "{name}: max {largest} mean {mean}");
        }
    }
    eprintln!("{report}");
}

#[test]
fn dithering_moves_deep_sources_by_at_most_a_step() {
    let Some(mut gpu) = gpu() else { return };
    let frame = synthetic(PixelFormat::Yuv { chroma: Chroma::C420, bits: 10 }, colour(PQ, false), 128, 72);
    let (largest, mean) = compare(&mut gpu, &frame, 128, 72, true);
    eprintln!("dithered 10-bit PQ: max {largest} mean {mean:.4}");
    assert!(largest <= 2 && mean < 0.6, "max {largest} mean {mean}");
}

fn clip(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media").join(name)
}

#[test]
fn decoded_clips_look_the_same_on_the_gpu() -> anyhow::Result<()> {
    let Some(mut gpu) = gpu() else { return Ok(()) };
    let mut report = String::new();
    for name in ["h264_main.mp4", "h264_high10.mkv", "h264_high422.mkv", "hevc_main10_cra.mkv", "hevc_pq.mkv", "av1_10.mp4", "vp9_10.mkv", "vp9_8.webm", "mjpeg.avi", "mpeg2.mkv"] {
        let mut player = Player::with_factories(&clip(name), vec![Factory::software()])?;
        let frame = player.frame_at(0.3)?;
        for (width, height) in [(frame.width, frame.height), (160, 90), (123, 69)] {
            let (largest, mean) = compare(&mut gpu, &frame, width, height, false);
            report += &format!("{name:>20} {:?} {width}x{height}: max {largest} mean {mean:.4}\n", frame.format);
            let limit = if frame.color.is_hdr() { 2 } else { 1 };
            assert!(largest <= limit && mean < 0.1, "{name} at {width}x{height}: max {largest} mean {mean}");
        }
    }
    eprintln!("{report}");
    Ok(())
}

/// Normalised Y′CbCr of 8-bit codes through the decoding of `color`, as R′G′B′ codes.
fn rgb8(color: ColorInfo, bits: u8, y: u16, cb: u16, cr: u16) -> [f64; 3] {
    let decoding = Decoding::new(PixelFormat::Yuv { chroma: Chroma::C444, bits }, color.guess(1920, 1080));
    let (lo, ls) = decoding.luma;
    let (co, cs) = decoding.chroma;
    let rgb = decoding.matrix((f32::from(y) - lo) * ls, (f32::from(cb) - co) * cs, (f32::from(cr) - co) * cs);
    rgb.map(|value| f64::from(value) * 255.0)
}

#[test]
fn bt709_75_percent_colour_bars_decode_to_their_rgb() {
    // SMPTE RP 219 75% bars, BT.709, 8-bit studio range: Y′, Cb, Cr and R′, G′, B′ (0 or 75%).
    let bars = [
        ((180, 128, 128), [1, 1, 1]),
        ((168, 44, 136), [1, 1, 0]),
        ((145, 147, 44), [0, 1, 1]),
        ((133, 63, 52), [0, 1, 0]),
        ((63, 193, 204), [1, 0, 1]),
        ((51, 109, 212), [1, 0, 0]),
        ((28, 212, 120), [0, 0, 1]),
        ((16, 128, 128), [0, 0, 0]),
    ];
    for ((y, cb, cr), expected) in bars {
        let rgb = rgb8(colour(BT709, false), 8, y, cb, cr);
        for (value, on) in rgb.iter().zip(expected) {
            let target = f64::from(on) * 0.75 * 255.0;
            assert!((value - target).abs() < 1.5, "Y′CbCr {y} {cb} {cr}: {rgb:?}");
        }
        // Ten bits: the same bars four times larger.
        let deep = rgb8(colour(BT709, false), 10, y * 4, cb * 4, cr * 4);
        assert!(deep.iter().zip(rgb).all(|(a, b)| (a - b).abs() < 1e-3), "{deep:?} {rgb:?}");
    }
    // Full range: 0 is black, 255 white.
    let white = rgb8(colour(BT709, true), 8, 255, 128, 128);
    assert!(white.iter().all(|value| (value - 255.0).abs() < 1e-3), "{white:?}");
}

#[test]
fn matrices_follow_their_luma_weights() {
    // R′ = Y′ + 2(1 − Kr)Cr, B′ = Y′ + 2(1 − Kb)Cb, G′ from Kr and Kb (BT.601, 709, 2020).
    for (codes, kr, kb) in [(BT601, 0.299, 0.114), (BT709, 0.2126, 0.0722), (BT2020, 0.2627, 0.0593)] {
        let decoding = Decoding::new(PixelFormat::Yuv { chroma: Chroma::C420, bits: 8 }, colour(codes, false).guess(1920, 1080));
        let kg = 1.0 - kr - kb;
        let expected = [2.0 * (1.0 - kr), 2.0 * kb * (1.0 - kb) / kg, 2.0 * kr * (1.0 - kr) / kg, 2.0 * (1.0 - kb)];
        for (value, expected) in decoding.matrix.iter().zip(expected) {
            assert!((f64::from(*value) - expected).abs() < 1e-6, "{codes:?}: {:?}", decoding.matrix);
        }
        // Grey stays grey and a pure luma ramp keeps R′ = G′ = B′ = Y′.
        let grey = decoding.matrix(0.4, 0.0, 0.0);
        assert!(grey.iter().all(|value| (value - 0.4).abs() < 1e-6));
    }
}

#[test]
fn ranges_follow_the_bit_depth_and_layout() {
    let limited = colour(BT709, false);
    let check = |format, color: ColorInfo, black: f32, white: f32, chroma_zero: f32| {
        let decoding = Decoding::new(format, color);
        let (offset, scale) = decoding.luma;
        assert!(((black - offset) * scale).abs() < 1e-6, "{format:?} black");
        assert!(((white - offset) * scale - 1.0).abs() < 1e-6, "{format:?} white");
        assert_eq!(decoding.chroma.0, chroma_zero, "{format:?}");
    };
    check(PixelFormat::Yuv { chroma: Chroma::C420, bits: 8 }, limited, 16.0, 235.0, 128.0);
    // Planar 10-bit keeps its samples in the low bits, P010 in the high ones.
    check(PixelFormat::Yuv { chroma: Chroma::C420, bits: 10 }, limited, 64.0, 940.0, 512.0);
    check(PixelFormat::P010, limited, 64.0 * 64.0, 940.0 * 64.0, 512.0 * 64.0);
    check(PixelFormat::Yuv { chroma: Chroma::C444, bits: 12 }, limited, 256.0, 3760.0, 2048.0);
    check(PixelFormat::Nv12, limited, 16.0, 235.0, 128.0);
    let full = colour(BT709, true);
    check(PixelFormat::Yuv { chroma: Chroma::C420, bits: 8 }, full, 0.0, 255.0, 128.0);
    check(PixelFormat::Yuv { chroma: Chroma::C420, bits: 10 }, full, 0.0, 1023.0, 512.0);
    check(PixelFormat::P010, full, 0.0, 1023.0 * 64.0, 512.0 * 64.0);
}

#[test]
fn chroma_siting_follows_the_stream() {
    let siting = |chroma, location| {
        let color = ColorInfo { chroma_location: location, ..colour(BT709, false) };
        Decoding::new(PixelFormat::Yuv { chroma, bits: 8 }, color).siting
    };
    // MPEG-2/H.264 4:2:0 (the default): co-sited horizontally, centred vertically.
    assert_eq!(siting(Chroma::C420, ChromaLocation::Unspecified), (0.25, 0.0));
    assert_eq!(siting(Chroma::C420, ChromaLocation::Left), (0.25, 0.0));
    assert_eq!(siting(Chroma::C420, ChromaLocation::TopLeft), (0.25, 0.25));
    // JPEG and MPEG-1: centred.
    assert_eq!(siting(Chroma::C420, ChromaLocation::Center), (0.0, 0.0));
    assert_eq!(siting(Chroma::C422, ChromaLocation::Unspecified), (0.25, 0.0));
    assert_eq!(siting(Chroma::C444, ChromaLocation::Unspecified), (0.0, 0.0));
}

#[test]
fn pq_and_hlg_follow_bt2100() {
    // PQ: BT.2408's reference white (203 cd/m²) is 58% of the signal, 100 cd/m² 50.8%,
    // 1000 cd/m² 75.2%, 10 000 cd/m² all of it.
    for (nits, signal) in [(203.0, 0.5806), (100.0, 0.5081), (1000.0, 0.7518), (10_000.0, 1.0)] {
        assert!((color::nits_to_pq(nits) - signal).abs() < 1e-4, "{nits}: {}", color::nits_to_pq(nits));
        assert!((color::pq_to_nits(color::nits_to_pq(nits)) - nits).abs() < nits * 1e-9);
    }
    assert_eq!(color::pq_to_nits(0.0), 0.0);
    // HLG: 75% is reference white on a 1000 cd/m² display, 50% is a twelfth of scene white.
    let hlg = Tone { hlg: true, gamut: true };
    let white = hlg.light([0.75; 3]);
    assert!(white.iter().all(|nits| (nits - 203.0).abs() < 1.5), "{white:?}");
    assert!((color::hlg_to_scene(0.5) - 1.0 / 12.0).abs() < 1e-12);
    assert!((color::hlg_to_scene(1.0) - 1.0).abs() < 1e-6);
}

#[test]
fn the_tone_curve_keeps_shadows_and_rolls_highlights_off_to_white() {
    // BT.2390 from 1000 cd/m² to SDR white: the knee sits where PQ is 1.5 × 0.772 − 0.5.
    let [source, target, knee] = color::tone_knots();
    assert!((target - 0.7723).abs() < 1e-3 && (knee - 0.6585).abs() < 1e-3, "{target} {knee}");
    let knee_nits = color::pq_to_nits(knee * source);
    assert!((85.0..100.0).contains(&knee_nits), "{knee_nits}");
    // Shadows and midtones as they are.
    for nits in [0.0, 1.0, 18.0, 50.0, 85.0] {
        assert_eq!(color::tone_curve(nits), nits);
    }
    // The mastering peak (and anything above) lands on SDR white.
    assert!((color::tone_curve(1000.0) - color::SDR_WHITE).abs() < 1e-6);
    assert!((color::tone_curve(4000.0) - color::SDR_WHITE).abs() < 1e-6);
    // Monotonic, never above white.
    let mut last = 0.0;
    for step in 0..=2000 {
        let mapped = color::tone_curve(f64::from(step));
        assert!(mapped >= last && mapped <= color::SDR_WHITE + 1e-9, "{step}: {mapped}");
        last = mapped;
    }
}

#[test]
fn pq_reference_white_is_shown_near_sdr_white_and_black_stays_black() {
    let pq = colour(PQ, false).guess(3840, 2160);
    let decoding = Decoding::new(PixelFormat::Yuv { chroma: Chroma::C420, bits: 10 }, pq);
    let tone = decoding.tone.expect("PQ is HDR");
    // 203 cd/m² grey, 10-bit studio range code 573.
    let code = (64.0 + 876.0 * color::nits_to_pq(203.0)).round();
    let signal = ((code - 64.0) / 876.0).clamp(0.0, 1.0);
    let shown = tone.apply([signal; 3]);
    // The roll-off starts below reference white: it lands at 160 cd/m² of a 203 cd/m²
    // white, 90% of the SDR signal, bright white but not clipped.
    let expected = (color::tone_curve(203.0) / color::SDR_WHITE).powf(1.0 / color::DISPLAY_GAMMA);
    assert!((expected - 0.905).abs() < 0.005, "{expected}");
    assert!(shown.iter().all(|value| (value - expected).abs() < 2e-3), "{shown:?}");
    // The mastering peak is SDR white; black is black.
    let peak = tone.apply([color::nits_to_pq(1000.0); 3]);
    assert!(peak.iter().all(|value| (value - 1.0).abs() < 1e-6), "{peak:?}");
    assert_eq!(tone.apply([0.0; 3]), [0.0; 3]);
    // Through the CPU conversion, the same.
    let frame = VideoFrame {
        width: 4,
        height: 4,
        format: PixelFormat::Yuv { chroma: Chroma::C420, bits: 10 },
        planes: vec![
            Plane::packed(Samples::U16(Arc::new(vec![code as u16; 16])), 4, 4),
            Plane::packed(Samples::U16(Arc::new(vec![512; 4])), 2, 2),
            Plane::packed(Samples::U16(Arc::new(vec![512; 4])), 2, 2),
        ],
        pts: 0.0,
        duration: 0.04,
        color: pq,
        shown: None,
    };
    let rgba = convert::to_rgba(&frame, 4, 4);
    assert!(rgba.chunks(4).all(|pixel| pixel[..3].iter().all(|&value| (f64::from(value) - expected * 255.0).abs() <= 1.0)), "{:?}", &rgba[..4]);
    if let Some(mut gpu) = gpu() {
        gpu.dither = Some(false);
        let shown = gpu.to_rgba(&frame, 4, 4).expect("GPU conversion");
        assert_eq!(difference(&rgba, &shown).0, 0, "{:?}", &shown[..4]);
    }
}

#[test]
fn bt2020_pq_colour_bars_stay_in_their_hue_on_sdr() {
    // 75% PQ bars of BT.2111 (BT.2020 primaries): yellow, cyan, green, magenta, red, blue.
    let pq = colour(PQ, false).guess(3840, 2160);
    let tone = Decoding::new(PixelFormat::Yuv { chroma: Chroma::C444, bits: 10 }, pq).tone.expect("HDR");
    let level = 0.75;
    for (bar, [r, g, b]) in [("yellow", [1, 1, 0]), ("cyan", [0, 1, 1]), ("green", [0, 1, 0]), ("magenta", [1, 0, 1]), ("red", [1, 0, 0]), ("blue", [0, 0, 1])] {
        let signal = [r, g, b].map(|on| f64::from(on) * level);
        let shown = tone.apply(signal);
        // The lit primaries stay the brightest, the others well below: no washed-out grey.
        let lit: Vec<f64> = shown.iter().zip([r, g, b]).filter(|(_, on)| *on == 1).map(|(value, _)| *value).collect();
        let dark: Vec<f64> = shown.iter().zip([r, g, b]).filter(|(_, on)| *on == 0).map(|(value, _)| *value).collect();
        let lowest_lit = lit.iter().cloned().fold(f64::INFINITY, f64::min);
        let highest_dark = dark.iter().cloned().fold(0.0, f64::max);
        assert!(lowest_lit > 0.8 && highest_dark < lowest_lit - 0.3, "{bar}: {shown:?}");
    }
    // 75% PQ white is far above the mastering peak's knee: white.
    assert!(tone.apply([level; 3]).iter().all(|value| (value - 1.0).abs() < 1e-6));
}

#[test]
fn the_cpu_tables_follow_the_exact_tone_mapping() {
    for (name, codes) in [("PQ", PQ), ("HLG", HLG)] {
        let color = colour(codes, true).guess(1920, 1080);
        let tone = Decoding::new(PixelFormat::Yuv { chroma: Chroma::C444, bits: 12 }, color).tone.expect("HDR");
        // A 4:4:4 12-bit full-range frame of signal steps, one pixel each.
        let steps: Vec<[u16; 3]> = (0..4096u32).map(|i| [i as u16, ((i * 37) % 4096) as u16, ((i * 91) % 4096) as u16]).collect();
        let width = steps.len();
        let plane = |component: usize| Plane::packed(Samples::U16(Arc::new(steps.iter().map(|rgb| rgb[component]).collect())), width, 1);
        // Planar RGB through the identity matrix carries the signal straight to the tone mapping.
        let frame = VideoFrame { width, height: 1, format: PixelFormat::Yuv { chroma: Chroma::C444, bits: 12 }, planes: vec![plane(1), plane(2), plane(0)], pts: 0.0, duration: 0.04, color: ColorInfo { matrix: Matrix::Rgb, ..color }, shown: None };
        let rgba = convert::to_rgba(&frame, width, 1);
        let mut largest = 0.0f64;
        for (pixel, rgb) in rgba.chunks(4).zip(&steps) {
            let exact = tone.apply(rgb.map(|value| f64::from(value) / 4095.0));
            for channel in 0..3 {
                largest = largest.max((f64::from(pixel[channel]) - exact[channel] * 255.0).abs());
            }
        }
        assert!(largest <= 1.0, "{name}: {largest}");
    }
}

/// egui's wgpu renderer without a window, if the machine has an adapter.
fn render_state() -> Option<eframe::egui_wgpu::RenderState> {
    use eframe::egui_wgpu;
    let config = egui_wgpu::WgpuConfiguration { wgpu_setup: egui_wgpu::WgpuSetup::without_display_handle(), ..Default::default() };
    let instance = crate::display::block_on(config.wgpu_setup.new_instance());
    crate::display::block_on(egui_wgpu::RenderState::create(&config, &instance, None, egui_wgpu::RendererOptions::default())).ok()
}

/// One frame of `ui` drawn by egui's renderer into a `width`×`height` RGBA texture.
fn render_ui(state: &eframe::egui_wgpu::RenderState, pixels_per_point: f32, size: [u32; 2], ui: impl FnMut(&mut eframe::egui::Ui)) -> Vec<u8> {
    use eframe::egui;
    use eframe::egui_wgpu::{ScreenDescriptor, wgpu};
    let ctx = egui::Context::default();
    let mut input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size[0] as f32, size[1] as f32) / pixels_per_point)), ..Default::default() };
    input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(pixels_per_point);
    let mut output = ctx.run_ui(input, ui);
    let primitives = ctx.tessellate(std::mem::take(&mut output.shapes), output.pixels_per_point);
    let screen = ScreenDescriptor { size_in_pixels: size, pixels_per_point: output.pixels_per_point };
    let target = state.device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: state.target_format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let mut renderer = state.renderer.write();
    for (id, deltas) in &output.textures_delta.set {
        for delta in deltas {
            renderer.update_texture(&state.device, &state.queue, *id, delta);
        }
    }
    output.textures_delta.clear();
    let mut encoder = state.device.create_command_encoder(&Default::default());
    let mut commands = renderer.update_buffers(&state.device, &state.queue, &mut encoder, &primitives, &screen);
    {
        let view = target.create_view(&Default::default());
        let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }), store: wgpu::StoreOp::Store },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        renderer.render(&mut pass.forget_lifetime(), &primitives, &screen);
    }
    commands.push(encoder.finish());
    state.queue.submit(commands);
    drop(renderer);
    crate::display::read_back(&state.device, &state.queue, &target).expect("read back")
}

#[test]
fn the_preview_draws_through_egui_pixel_for_pixel() {
    use eframe::egui;
    let Some(state) = render_state() else { return };
    let mut display = crate::display::Display::new(&state, egui::Id::unique("test-preview")).expect("pipelines");
    let frame = synthetic(PixelFormat::Yuv { chroma: Chroma::C420, bits: 8 }, colour(BT709, false), 160, 90);
    assert!(display.show(frame.clone()));
    // The same picture again is not sent up again.
    assert!(!display.show(frame.clone()));
    // Fractional positions and scales, one picture partly off the window (clipped by egui).
    for (pixels_per_point, rect) in [
        (1.0, egui::Rect::from_min_size(egui::pos2(10.3, 7.6), egui::vec2(120.0, 67.5))),
        (1.5, egui::Rect::from_min_size(egui::pos2(4.0, 3.3), egui::vec2(100.0, 56.25))),
        (1.25, egui::Rect::from_min_size(egui::pos2(-20.0, 30.0), egui::vec2(160.0, 90.0))),
    ] {
        let size = [200, 140];
        let pixels = render_ui(&state, pixels_per_point, size, |ui| display.paint(ui.painter(), rect));
        let left = (rect.min.x * pixels_per_point).round() as i32;
        let top = (rect.min.y * pixels_per_point).round() as i32;
        let width = (rect.max.x * pixels_per_point).round() as i32 - left;
        let height = (rect.max.y * pixels_per_point).round() as i32 - top;
        let expected = convert::to_rgba(&frame, width as usize, height as usize);
        let mut largest = 0;
        for y in 0..size[1] as i32 {
            for x in 0..size[0] as i32 {
                let at = ((y * size[0] as i32 + x) * 4) as usize;
                let shown = &pixels[at..at + 3];
                let (px, py) = (x - left, y - top);
                if (0..width).contains(&px) && (0..height).contains(&py) {
                    let want = &expected[((py * width + px) * 4) as usize..][..3];
                    largest = shown.iter().zip(want).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0).max(largest);
                } else {
                    // Around the picture egui's background (here blue) is untouched.
                    assert_eq!(shown, [0, 0, 255], "{pixels_per_point}: pixel {x},{y} outside the picture");
                }
            }
        }
        assert!(largest <= 1, "{pixels_per_point}: {largest}");
    }
    assert!(display.memory() > 0);
    display.clear();
    assert_eq!(display.memory(), 0);
}

/// The same picture as interleaved-chroma `Nv12` or `P010` (from planar 4:2:0).
fn interleaved(planar: &VideoFrame) -> VideoFrame {
    let deep = planar.format.bit_depth() > 8;
    let sample = |plane: &Plane, index: usize| plane.samples.get(index);
    let (y, u, v) = (&planar.planes[0], &planar.planes[1], &planar.planes[2]);
    let luma: Vec<u16> = (0..y.width * y.height).map(|i| sample(y, i)).collect();
    let chroma: Vec<u16> = (0..u.width * u.height).flat_map(|i| [sample(u, i), sample(v, i)]).collect();
    let planes = if deep {
        vec![Plane::packed(Samples::U16(Arc::new(luma.iter().map(|v| v << 6).collect())), y.width, y.height), Plane::packed(Samples::U16(Arc::new(chroma.iter().map(|v| v << 6).collect())), u.width * 2, u.height)]
    } else {
        vec![Plane::packed(Samples::U8(Arc::new(luma.iter().map(|&v| v as u8).collect())), y.width, y.height), Plane::packed(Samples::U8(Arc::new(chroma.iter().map(|&v| v as u8).collect())), u.width * 2, u.height)]
    };
    VideoFrame { format: if deep { PixelFormat::P010 } else { PixelFormat::Nv12 }, planes, ..planar.clone() }
}

#[test]
fn nv12_and_p010_show_like_their_planar_twins() {
    for (bits, color) in [(8, colour(BT709, false)), (10, colour(BT709, false)), (10, colour(PQ, false)), (10, colour(BT2020, true))] {
        let planar = synthetic(PixelFormat::Yuv { chroma: Chroma::C420, bits }, color, 64, 36);
        let twin = interleaved(&planar);
        for (width, height) in [(64, 36), (40, 22)] {
            let (largest, _) = difference(&convert::to_rgba(&planar, width, height), &convert::to_rgba(&twin, width, height));
            assert!(largest <= 1, "{:?} {bits}-bit {color:?}: {largest}", twin.format);
            if let Some(mut gpu) = gpu() {
                gpu.dither = Some(false);
                let (a, b) = (gpu.to_rgba(&planar, width as u32, height as u32).unwrap(), gpu.to_rgba(&twin, width as u32, height as u32).unwrap());
                assert!(difference(&a, &b).0 <= 1, "GPU {:?} {bits}-bit", twin.format);
            }
        }
    }
}
