//! NVIDIA's hardware video decoder (NVDEC) as a backend, through the CUDA driver and the video
//! decoding library every NVIDIA display driver installs (`nvcuda.dll`, `nvcuvid.dll`). Both
//! are loaded from the system folder when first needed: nothing links against them, a PC
//! without NVIDIA graphics simply has no such backend, and building needs no NVIDIA SDK (the
//! few declarations used are in [`ffi`], written from the driver API's documented layouts).
//!
//! NVIDIA's own bitstream parser finds the pictures and keeps the display order; frames are
//! copied back from the graphics card as NV12 (8-bit) or P010 (10-bit). Before a track is
//! taken, the decoder's capabilities for its codec, chroma format, bit depth and size are
//! checked; once decoding starts, again for what the stream's own sequence header says. What
//! the hardware cannot do is refused, or fails over to the next backend (10-bit H.264 on
//! most cards, 4:2:2, 12-bit, sizes past the limits, a decoder the driver cannot create).
//!
//! Every decoder holds the device's primary CUDA context (shared by the decoders of the
//! process, released with the last one) and makes it current only around its own calls, so it
//! can be made on one thread and used on another ([`super::guard`]).
use super::{ColorInfo, Surface, VideoDecoder, VideoFrame, nal};
use crate::media::demux::{CodecId, Packet, Track};
use anyhow::{Result, anyhow, ensure};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::OnceLock;

/// Decoded pictures the parser holds back before showing one, so that the card decodes the
/// next picture while the last one is copied.
const DISPLAY_DELAY: u32 = 2;
/// The most decode surfaces NVDEC takes.
const MAX_SURFACES: u32 = 32;
/// Packets without a single picture after which the decoder counts as unable to read the
/// stream (B-frame reordering and the display delay take far fewer).
const QUIET_LIMIT: usize = 96;

/// The parts of the CUDA driver API and of the NVIDIA video decoder API used here.
#[allow(dead_code)]
mod ffi {
    use std::ffi::c_void;

    pub type CuResult = i32;
    pub type CuDevice = i32;
    pub type CuContext = *mut c_void;
    pub type Handle = *mut c_void;

    pub const SUCCESS: CuResult = 0;
    pub const CTX_SCHED_BLOCKING_SYNC: u32 = 0x04;

    // cudaVideoCodec
    pub const CODEC_MPEG2: i32 = 1;
    pub const CODEC_H264: i32 = 4;
    pub const CODEC_HEVC: i32 = 8;
    pub const CODEC_VP8: i32 = 9;
    pub const CODEC_VP9: i32 = 10;
    pub const CODEC_AV1: i32 = 11;
    // cudaVideoChromaFormat
    pub const CHROMA_420: i32 = 1;
    // cudaVideoSurfaceFormat and the bits of CUVIDDECODECAPS::nOutputFormatMask
    pub const SURFACE_NV12: i32 = 0;
    pub const SURFACE_P016: i32 = 1;
    // cudaVideoCreateFlags, cudaVideoDeinterlaceMode
    pub const CREATE_PREFER_CUVID: u32 = 0x04;
    pub const DEINTERLACE_WEAVE: i32 = 0;
    // CUVIDSOURCEDATAPACKET flags
    pub const PACKET_END_OF_STREAM: u32 = 0x01;
    pub const PACKET_TIMESTAMP: u32 = 0x02;
    pub const PACKET_END_OF_PICTURE: u32 = 0x08;
    // CUmemorytype
    pub const MEMORY_HOST: i32 = 1;
    pub const MEMORY_DEVICE: i32 = 2;

    /// CUVIDDECODECAPS
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct DecodeCaps {
        pub codec: i32,
        pub chroma: i32,
        pub bit_depth_minus8: u32,
        pub reserved1: [u32; 3],
        pub supported: u8,
        pub engines: u8,
        pub output_formats: u16,
        pub max_width: u32,
        pub max_height: u32,
        pub max_macroblocks: u32,
        pub min_width: u16,
        pub min_height: u16,
        pub histogram: u8,
        pub histogram_counter_bits: u8,
        pub histogram_bins: u16,
        pub reserved3: [u32; 10],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Rect16 {
        pub left: i16,
        pub top: i16,
        pub right: i16,
        pub bottom: i16,
    }

    /// CUVIDDECODECREATEINFO
    #[repr(C)]
    pub struct CreateInfo {
        pub width: u32,
        pub height: u32,
        pub decode_surfaces: u32,
        pub codec: i32,
        pub chroma: i32,
        pub creation_flags: u32,
        pub bit_depth_minus8: u32,
        pub intra_decode_only: u32,
        pub max_width: u32,
        pub max_height: u32,
        pub reserved1: u32,
        pub display_area: Rect16,
        pub output_format: i32,
        pub deinterlace: i32,
        pub target_width: u32,
        pub target_height: u32,
        pub output_surfaces: u32,
        pub lock: *mut c_void,
        pub target_rect: Rect16,
        pub histogram: u32,
        pub reserved2: [u32; 4],
    }

    /// CUVIDEOFORMAT
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct VideoFormat {
        pub codec: i32,
        pub frame_rate: [u32; 2],
        pub progressive_sequence: u8,
        pub bit_depth_luma_minus8: u8,
        pub bit_depth_chroma_minus8: u8,
        pub min_decode_surfaces: u8,
        pub coded_width: u32,
        pub coded_height: u32,
        /// left, top, right, bottom
        pub display_area: [i32; 4],
        pub chroma: i32,
        pub bitrate: u32,
        pub aspect_ratio: [i32; 2],
        /// video_format (3 bits), video_full_range_flag (1 bit), reserved (4 bits)
        pub signal_flags: u8,
        pub color_primaries: u8,
        pub transfer_characteristics: u8,
        pub matrix_coefficients: u8,
        pub sequence_header_length: u32,
    }

    /// CUVIDSOURCEDATAPACKET
    #[repr(C)]
    pub struct SourcePacket {
        pub flags: u32,
        pub payload_size: u32,
        pub payload: *const u8,
        pub timestamp: i64,
    }

    /// CUVIDPARSERDISPINFO
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct DisplayInfo {
        pub picture_index: i32,
        pub progressive_frame: i32,
        pub top_field_first: i32,
        pub repeat_first_field: i32,
        pub timestamp: i64,
    }

    pub type SequenceCallback = unsafe extern "system" fn(*mut c_void, *mut VideoFormat) -> i32;
    pub type DecodeCallback = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
    pub type DisplayCallback = unsafe extern "system" fn(*mut c_void, *mut DisplayInfo) -> i32;

    /// CUVIDPARSERPARAMS
    #[repr(C)]
    pub struct ParserParams {
        pub codec: i32,
        pub max_decode_surfaces: u32,
        pub clock_rate: u32,
        pub error_threshold: u32,
        pub max_display_delay: u32,
        /// bAnnexb (1 bit), bMemoryOptimize (1 bit), reserved
        pub flags: u32,
        pub reserved1: [u32; 4],
        pub user_data: *mut c_void,
        pub on_sequence: Option<SequenceCallback>,
        pub on_decode: Option<DecodeCallback>,
        pub on_display: Option<DisplayCallback>,
        pub on_operating_point: *mut c_void,
        pub on_sei: *mut c_void,
        pub reserved2: [*mut c_void; 5],
        pub extended_format: *mut c_void,
    }

    /// CUVIDPROCPARAMS
    #[repr(C)]
    pub struct ProcParams {
        pub progressive_frame: i32,
        pub second_field: i32,
        pub top_field_first: i32,
        pub unpaired_field: i32,
        pub reserved_flags: u32,
        pub reserved_zero: u32,
        pub raw_input: u64,
        pub raw_input_pitch: u32,
        pub raw_input_format: u32,
        pub raw_output: u64,
        pub raw_output_pitch: u32,
        pub reserved1: u32,
        pub output_stream: *mut c_void,
        pub reserved: [u32; 46],
        pub histogram: *mut u64,
        pub reserved2: [*mut c_void; 1],
    }

    /// CUDA_MEMCPY2D
    #[repr(C)]
    pub struct Copy2d {
        pub src_x_bytes: usize,
        pub src_y: usize,
        pub src_memory: i32,
        pub src_host: *const c_void,
        pub src_device: u64,
        pub src_array: *mut c_void,
        pub src_pitch: usize,
        pub dst_x_bytes: usize,
        pub dst_y: usize,
        pub dst_memory: i32,
        pub dst_host: *mut c_void,
        pub dst_device: u64,
        pub dst_array: *mut c_void,
        pub dst_pitch: usize,
        pub width_bytes: usize,
        pub height: usize,
    }

    /// The driver entry points, from `nvcuda.dll` and `nvcuvid.dll`.
    pub struct Api {
        pub init: unsafe extern "system" fn(u32) -> CuResult,
        pub device_count: unsafe extern "system" fn(*mut i32) -> CuResult,
        pub device_get: unsafe extern "system" fn(*mut CuDevice, i32) -> CuResult,
        pub device_name: unsafe extern "system" fn(*mut u8, i32, CuDevice) -> CuResult,
        pub primary_set_flags: unsafe extern "system" fn(CuDevice, u32) -> CuResult,
        pub primary_retain: unsafe extern "system" fn(*mut CuContext, CuDevice) -> CuResult,
        pub primary_release: unsafe extern "system" fn(CuDevice) -> CuResult,
        pub push_current: unsafe extern "system" fn(CuContext) -> CuResult,
        pub pop_current: unsafe extern "system" fn(*mut CuContext) -> CuResult,
        pub copy_2d: unsafe extern "system" fn(*const Copy2d) -> CuResult,
        pub decoder_caps: unsafe extern "system" fn(*mut DecodeCaps) -> CuResult,
        pub create_decoder: unsafe extern "system" fn(*mut Handle, *mut CreateInfo) -> CuResult,
        pub destroy_decoder: unsafe extern "system" fn(Handle) -> CuResult,
        pub decode_picture: unsafe extern "system" fn(Handle, *mut c_void) -> CuResult,
        pub map_frame: unsafe extern "system" fn(Handle, i32, *mut u64, *mut u32, *mut ProcParams) -> CuResult,
        pub unmap_frame: unsafe extern "system" fn(Handle, u64) -> CuResult,
        pub create_parser: unsafe extern "system" fn(*mut Handle, *mut ParserParams) -> CuResult,
        pub parse: unsafe extern "system" fn(Handle, *mut SourcePacket) -> CuResult,
        pub destroy_parser: unsafe extern "system" fn(Handle) -> CuResult,
    }

    #[cfg(test)]
    #[test]
    fn layouts_match_the_driver_api() {
        use std::mem::size_of;
        assert_eq!(size_of::<DecodeCaps>(), 88);
        assert_eq!(size_of::<CreateInfo>(), 112);
        assert_eq!(size_of::<VideoFormat>(), 64);
        assert_eq!(size_of::<SourcePacket>(), 24);
        assert_eq!(size_of::<DisplayInfo>(), 24);
        assert_eq!(size_of::<ParserParams>(), 136);
        assert_eq!(size_of::<ProcParams>(), 264);
        assert_eq!(size_of::<Copy2d>(), 128);
    }
}

use ffi::{Api, CuContext, CuDevice, Handle};

/// The loaded driver and the CUDA device that decodes.
pub(super) struct Cuda {
    api: Api,
    device: CuDevice,
    /// The card's name, for messages.
    pub(super) name: String,
}

static CUDA: OnceLock<Result<Cuda, String>> = OnceLock::new();

/// The NVIDIA driver, loaded on first use (a PC without one finds out once).
pub(super) fn cuda() -> Result<&'static Cuda> {
    CUDA.get_or_init(|| unsafe { load() }).as_ref().map_err(|error| anyhow!("{error}"))
}

unsafe fn library(name: windows::core::PCWSTR) -> Result<windows::Win32::Foundation::HMODULE, String> {
    use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    // From the system folder only, where the display driver puts them.
    unsafe { LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.map_err(|_| "No NVIDIA graphics driver".to_owned())
}

unsafe fn load() -> Result<Cuda, String> {
    unsafe {
        use windows::Win32::System::LibraryLoader::GetProcAddress;
        use windows::core::{PCSTR, w};
        let cuda = library(w!("nvcuda.dll"))?;
        let cuvid = library(w!("nvcuvid.dll"))?;
        macro_rules! symbol {
            ($module:expr, $name:literal) => {{
                let address = GetProcAddress($module, PCSTR(concat!($name, "\0").as_ptr())).ok_or_else(|| format!("The NVIDIA driver is too old ({} is missing)", $name))?;
                std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(address)
            }};
        }
        let api = Api {
            init: symbol!(cuda, "cuInit"),
            device_count: symbol!(cuda, "cuDeviceGetCount"),
            device_get: symbol!(cuda, "cuDeviceGet"),
            device_name: symbol!(cuda, "cuDeviceGetName"),
            primary_set_flags: symbol!(cuda, "cuDevicePrimaryCtxSetFlags_v2"),
            primary_retain: symbol!(cuda, "cuDevicePrimaryCtxRetain"),
            primary_release: symbol!(cuda, "cuDevicePrimaryCtxRelease_v2"),
            push_current: symbol!(cuda, "cuCtxPushCurrent_v2"),
            pop_current: symbol!(cuda, "cuCtxPopCurrent_v2"),
            copy_2d: symbol!(cuda, "cuMemcpy2D_v2"),
            decoder_caps: symbol!(cuvid, "cuvidGetDecoderCaps"),
            create_decoder: symbol!(cuvid, "cuvidCreateDecoder"),
            destroy_decoder: symbol!(cuvid, "cuvidDestroyDecoder"),
            decode_picture: symbol!(cuvid, "cuvidDecodePicture"),
            map_frame: symbol!(cuvid, "cuvidMapVideoFrame64"),
            unmap_frame: symbol!(cuvid, "cuvidUnmapVideoFrame64"),
            create_parser: symbol!(cuvid, "cuvidCreateVideoParser"),
            parse: symbol!(cuvid, "cuvidParseVideoData"),
            destroy_parser: symbol!(cuvid, "cuvidDestroyVideoParser"),
        };
        check((api.init)(0), "start CUDA").map_err(|error| error.to_string())?;
        let mut count = 0;
        check((api.device_count)(&mut count), "count CUDA devices").map_err(|error| error.to_string())?;
        if count < 1 {
            return Err("No NVIDIA graphics card".to_owned());
        }
        let mut device = 0;
        check((api.device_get)(&mut device, 0), "open the NVIDIA graphics card").map_err(|error| error.to_string())?;
        let mut name = [0u8; 256];
        let name = if (api.device_name)(name.as_mut_ptr(), name.len() as i32, device) == ffi::SUCCESS {
            let end = name.iter().position(|byte| *byte == 0).unwrap_or(name.len());
            String::from_utf8_lossy(&name[..end]).into_owned()
        } else {
            "NVIDIA graphics".to_owned()
        };
        // Waiting for the card sleeps instead of spinning a processor core. This only takes
        // before the context first starts, which is the case here.
        let _ = (api.primary_set_flags)(device, ffi::CTX_SCHED_BLOCKING_SYNC);
        Ok(Cuda { api, device, name })
    }
}

/// A CUDA call's result as an error that says what failed.
fn check(result: ffi::CuResult, what: &str) -> Result<()> {
    if result == ffi::SUCCESS {
        return Ok(());
    }
    let reason = match result {
        1 => "invalid value",
        2 => "out of graphics memory",
        3 => "the driver is not ready",
        4 => "the driver is shutting down",
        100 => "no NVIDIA graphics card",
        101 => "invalid device",
        201 => "invalid context",
        214 => "an uncorrectable memory error",
        700..=799 => "the graphics card failed",
        801 => "not supported by this graphics card",
        _ => "unknown error",
    };
    Err(anyhow!("NVIDIA decoder could not {what}: {reason} (CUDA error {result})"))
}

/// A hold on the device's primary context.
struct Context {
    cuda: &'static Cuda,
    handle: CuContext,
}

impl Context {
    fn retain(cuda: &'static Cuda) -> Result<Self> {
        let mut handle = ptr::null_mut();
        check(unsafe { (cuda.api.primary_retain)(&mut handle, cuda.device) }, "start the graphics card")?;
        Ok(Self { cuda, handle })
    }

    /// Makes the context current on this thread until the returned guard drops.
    fn enter(&self) -> Result<Current> {
        check(unsafe { (self.cuda.api.push_current)(self.handle) }, "use the graphics card")?;
        Ok(Current { cuda: self.cuda })
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        unsafe { (self.cuda.api.primary_release)(self.cuda.device) };
    }
}

struct Current {
    cuda: &'static Cuda,
}

impl Drop for Current {
    fn drop(&mut self) {
        let mut previous = ptr::null_mut();
        unsafe { (self.cuda.api.pop_current)(&mut previous) };
    }
}

/// The NVDEC codec of a track, if NVDEC has one.
fn codec_of(codec: &CodecId) -> Option<i32> {
    Some(match codec {
        CodecId::H264 => ffi::CODEC_H264,
        CodecId::Hevc => ffi::CODEC_HEVC,
        CodecId::Av1 => ffi::CODEC_AV1,
        CodecId::Vp9 => ffi::CODEC_VP9,
        CodecId::Vp8 => ffi::CODEC_VP8,
        CodecId::Mpeg2 => ffi::CODEC_MPEG2,
        _ => return None,
    })
}

/// Chroma format (1 = 4:2:0) and bit depth a track's codec configuration declares; 4:2:0
/// 8-bit when it says nothing (the stream's sequence header is checked again later).
pub(super) fn layout(track: &Track) -> (u32, u32) {
    let private = &track.private;
    match track.codec {
        CodecId::H264 | CodecId::Hevc => {
            let config = if track.codec == CodecId::H264 { nal::avcc(private) } else { nal::hvcc(private) };
            let sps = config.and_then(|config| {
                config.parameter_sets.iter().find_map(|unit| if track.codec == CodecId::H264 { nal::h264_sps(unit) } else { nal::hevc_sps(unit) })
            });
            sps.map_or((1, 8), |sps| (sps.chroma_format, sps.bit_depth))
        }
        // AV1CodecConfigurationRecord: high_bitdepth, twelve_bit, mono_chrome and the chroma
        // subsampling in its third byte.
        CodecId::Av1 if private.len() >= 4 && private[0] & 0x80 != 0 => {
            let flags = private[2];
            let bits = match (flags & 0x40 != 0, flags & 0x20 != 0) {
                (false, _) => 8,
                (true, false) => 10,
                (true, true) => 12,
            };
            let chroma = match (flags & 0x10 != 0, flags & 0x08 != 0, flags & 0x04 != 0) {
                (true, _, _) => 0,
                (false, true, true) => 1,
                (false, true, false) => 2,
                _ => 3,
            };
            (chroma, bits)
        }
        // Matroska's VP9 CodecPrivate: (id, length, value) features, 3 bit depth and
        // 4 chroma subsampling (0 and 1 are 4:2:0).
        CodecId::Vp9 => {
            let (mut chroma, mut bits, mut at) = (1, 8, 0);
            while at + 2 <= private.len() {
                let (id, length) = (private[at], usize::from(private[at + 1]));
                let Some(value) = private.get(at + 2..at + 2 + length) else { break };
                match (id, value) {
                    (3, [depth]) => bits = u32::from(*depth),
                    (4, [subsampling]) => chroma = if *subsampling <= 1 { 1 } else { u32::from(*subsampling) },
                    _ => {}
                }
                at += 2 + length;
            }
            (chroma, bits)
        }
        _ => (1, 8),
    }
}

/// Whether the card decodes `codec` at this chroma format, depth and size, and to which
/// surface format.
fn capable(cuda: &Cuda, codec: i32, chroma: u32, bits: u32, width: u32, height: u32) -> Result<i32> {
    ensure!(chroma == 1 && matches!(bits, 8 | 10), "NVIDIA decoding is used for 8- and 10-bit 4:2:0 video");
    let mut caps = ffi::DecodeCaps { codec, chroma: ffi::CHROMA_420, bit_depth_minus8: bits - 8, ..Default::default() };
    check(unsafe { (cuda.api.decoder_caps)(&mut caps) }, "check what it decodes")?;
    ensure!(caps.supported != 0, "{} cannot decode {bits}-bit video of this codec", cuda.name);
    ensure!(
        width >= u32::from(caps.min_width) && height >= u32::from(caps.min_height) && width <= caps.max_width && height <= caps.max_height,
        "{} decodes this codec from {}×{} to {}×{} only",
        cuda.name,
        caps.min_width,
        caps.min_height,
        caps.max_width,
        caps.max_height
    );
    ensure!(width.div_ceil(16) * height.div_ceil(16) <= caps.max_macroblocks, "The video is too large for {}", cuda.name);
    let surface = if bits > 8 { ffi::SURFACE_P016 } else { ffi::SURFACE_NV12 };
    ensure!(caps.output_formats & (1 << surface) != 0, "{} has no matching output format", cuda.name);
    Ok(surface)
}

/// Opens an NVDEC decoder for a track the card can decode.
pub fn open(track: &Track) -> Result<Box<dyn VideoDecoder>> {
    let codec = codec_of(&track.codec).ok_or_else(|| anyhow!("NVIDIA decoding does not read {}", track.codec.tag()))?;
    let (chroma, bits) = layout(track);
    ensure!(chroma == 1 && matches!(bits, 8 | 10), "NVIDIA decoding is used for 8- and 10-bit 4:2:0 video");
    let cuda = cuda()?;
    let context = Context::retain(cuda)?;
    {
        let _current = context.enter()?;
        capable(cuda, codec, chroma, bits, track.width.max(1), track.height.max(1))?;
    }
    Ok(Box::new(Nvdec::new(track, codec, context)))
}

/// Whether this PC has an NVIDIA card that decodes video (the driver loads and has a device).
pub fn available() -> bool {
    cuda().is_ok()
}

/// The card's name and what it decodes, for diagnostics: `(codec, bits, max width, max height)`.
pub fn capabilities() -> Result<(String, Vec<(&'static str, u32, u32, u32)>)> {
    let cuda = cuda()?;
    let context = Context::retain(cuda)?;
    let _current = context.enter()?;
    let mut found = Vec::new();
    for (name, codec) in [("mpeg2", ffi::CODEC_MPEG2), ("h264", ffi::CODEC_H264), ("hevc", ffi::CODEC_HEVC), ("vp8", ffi::CODEC_VP8), ("vp9", ffi::CODEC_VP9), ("av1", ffi::CODEC_AV1)] {
        for bits in [8, 10] {
            let mut caps = ffi::DecodeCaps { codec, chroma: ffi::CHROMA_420, bit_depth_minus8: bits - 8, ..Default::default() };
            if unsafe { (cuda.api.decoder_caps)(&mut caps) } == ffi::SUCCESS && caps.supported != 0 {
                found.push((name, bits, caps.max_width, caps.max_height));
            }
        }
    }
    Ok((cuda.name.clone(), found))
}

/// The stream format a decoder was made for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Format {
    codec: i32,
    bits: u32,
    coded: (u32, u32),
    surfaces: u32,
}

/// A picture copied back from the card, waiting for its time.
struct Picture {
    width: usize,
    height: usize,
    surface: Surface,
    color: ColorInfo,
}

/// What the parser's callbacks work on (boxed: the parser keeps its address).
struct Session {
    api: &'static Api,
    name: String,
    decoder: Handle,
    format: Option<Format>,
    /// Pictures decoded since the last reset: a format change after them is not followed.
    pictures: usize,
    /// The visible part of the decoded surface: left, top, width, height.
    crop: (u32, u32, u32, u32),
    color: ColorInfo,
    ready: VecDeque<Picture>,
    error: Option<anyhow::Error>,
    /// The parser is being taken down: callbacks do nothing.
    discard: bool,
}

// The decoder handle is used only with the context current, by whichever thread owns the
// decoder at the time (see the module notes).
unsafe impl Send for Session {}

impl Session {
    fn fail(&mut self, error: anyhow::Error) -> i32 {
        if self.error.is_none() {
            self.error = Some(error);
        }
        0
    }

    fn destroy_decoder(&mut self) {
        if !self.decoder.is_null() {
            unsafe { (self.api.destroy_decoder)(self.decoder) };
            self.decoder = ptr::null_mut();
        }
        self.format = None;
    }

    /// A new sequence header: makes (or keeps) the decoder for it. Returns the number of
    /// decode surfaces for the parser, 0 to stop.
    fn sequence(&mut self, video: &ffi::VideoFormat) -> i32 {
        let bits = 8 + u32::from(video.bit_depth_luma_minus8);
        if video.chroma != ffi::CHROMA_420 || video.bit_depth_chroma_minus8 != video.bit_depth_luma_minus8 {
            return self.fail(anyhow!("NVIDIA decoding is used for 4:2:0 video"));
        }
        let cuda = match cuda() {
            Ok(cuda) => cuda,
            Err(error) => return self.fail(error),
        };
        let surface = match capable(cuda, video.codec, 1, bits, video.coded_width, video.coded_height) {
            Ok(surface) => surface,
            Err(error) => return self.fail(error),
        };
        let needed = (u32::from(video.min_decode_surfaces).max(1) + DISPLAY_DELAY + 1).min(MAX_SURFACES);
        let [left, top, right, bottom] = video.display_area;
        let (coded_width, coded_height) = (video.coded_width as i32, video.coded_height as i32);
        let (left, top) = (left.clamp(0, coded_width - 1), top.clamp(0, coded_height - 1));
        let (right, bottom) = (if right > left { right.min(coded_width) } else { coded_width }, if bottom > top { bottom.min(coded_height) } else { coded_height });
        self.crop = (left as u32, top as u32, (right - left) as u32, (bottom - top) as u32);
        // MPEG-2 forbids the code 0 (H.264's RGB), which the parser reports for a stream that
        // does not say: it means unspecified there.
        let said = |code: u8| if code == 0 && video.codec == ffi::CODEC_MPEG2 { 2 } else { code };
        self.color = ColorInfo::from_codes(said(video.color_primaries), said(video.transfer_characteristics), said(video.matrix_coefficients), Some(video.signal_flags & 0x08 != 0));
        let format = Format { codec: video.codec, bits, coded: (video.coded_width, video.coded_height), surfaces: needed };
        if let Some(current) = self.format {
            let same = Format { surfaces: current.surfaces, ..format } == current;
            if same && current.surfaces >= needed {
                return current.surfaces as i32;
            }
            if self.pictures > 0 {
                return self.fail(anyhow!("The video changes its format midway"));
            }
            self.destroy_decoder();
        }
        let mut info = ffi::CreateInfo {
            width: video.coded_width,
            height: video.coded_height,
            decode_surfaces: needed,
            codec: video.codec,
            chroma: ffi::CHROMA_420,
            creation_flags: ffi::CREATE_PREFER_CUVID,
            bit_depth_minus8: bits - 8,
            intra_decode_only: 0,
            max_width: video.coded_width,
            max_height: video.coded_height,
            reserved1: 0,
            // The whole surface, unscaled: the visible part is cut out when copying.
            display_area: ffi::Rect16 { left: 0, top: 0, right: video.coded_width as i16, bottom: video.coded_height as i16 },
            output_format: surface,
            deinterlace: ffi::DEINTERLACE_WEAVE,
            target_width: video.coded_width,
            target_height: video.coded_height,
            output_surfaces: 1,
            lock: ptr::null_mut(),
            target_rect: ffi::Rect16::default(),
            histogram: 0,
            reserved2: [0; 4],
        };
        let mut decoder = ptr::null_mut();
        if let Err(error) = check(unsafe { (self.api.create_decoder)(&mut decoder, &mut info) }, "start decoding") {
            return self.fail(error);
        }
        self.decoder = decoder;
        self.format = Some(format);
        needed as i32
    }

    fn decode(&mut self, picture: *mut c_void) -> i32 {
        if self.decoder.is_null() {
            return self.fail(anyhow!("The NVIDIA decoder got a picture before the sequence header"));
        }
        if let Err(error) = check(unsafe { (self.api.decode_picture)(self.decoder, picture) }, "decode a picture") {
            return self.fail(error);
        }
        self.pictures += 1;
        1
    }

    fn display(&mut self, info: &ffi::DisplayInfo) -> i32 {
        let Some(format) = self.format else { return self.fail(anyhow!("The NVIDIA decoder showed a picture it has not decoded")) };
        let mut params: ffi::ProcParams = unsafe { std::mem::zeroed() };
        params.progressive_frame = info.progressive_frame;
        params.top_field_first = info.top_field_first;
        params.unpaired_field = i32::from(info.repeat_first_field < 0);
        let (mut device, mut pitch) = (0u64, 0u32);
        if let Err(error) = check(unsafe { (self.api.map_frame)(self.decoder, info.picture_index, &mut device, &mut pitch, &mut params) }, "read a picture") {
            return self.fail(error);
        }
        let copied = self.copy(format, device, pitch as usize);
        let unmapped = check(unsafe { (self.api.unmap_frame)(self.decoder, device) }, "release a picture");
        match copied.and_then(|picture| unmapped.map(|()| picture)) {
            Ok(picture) => {
                self.ready.push_back(picture);
                1
            }
            Err(error) => self.fail(error),
        }
    }

    /// Copies the visible part of a mapped surface to memory.
    fn copy(&self, format: Format, device: u64, pitch: usize) -> Result<Picture> {
        let (left, top, width, height) = self.crop;
        let (left, top, width, height) = (left as usize, top as usize, width as usize, height as usize);
        let wide = format.bits > 8;
        let unit = if wide { 2 } else { 1 };
        let (chroma_width, chroma_height) = (width.div_ceil(2) * 2, height.div_ceil(2));
        // The chroma plane follows the luma plane of the (even) surface height.
        let chroma_base = device + (pitch * ((format.coded.1 as usize + 1) & !1)) as u64;
        let luma_source = device + (top * pitch + left * unit) as u64;
        let chroma_source = chroma_base + ((top / 2) * pitch + (left / 2) * 2 * unit) as u64;
        ensure!(pitch >= (left + width) * unit, "The NVIDIA decoder returned a damaged picture");
        // Straight into the frame's buffers, which the copy fills completely.
        let copy = |source: u64, samples: usize, rows: usize, destination: *mut c_void| {
            let bytes = samples * unit;
            let copy = ffi::Copy2d {
                src_x_bytes: 0,
                src_y: 0,
                src_memory: ffi::MEMORY_DEVICE,
                src_host: ptr::null(),
                src_device: source,
                src_array: ptr::null_mut(),
                src_pitch: pitch,
                dst_x_bytes: 0,
                dst_y: 0,
                dst_memory: ffi::MEMORY_HOST,
                dst_host: destination,
                dst_device: 0,
                dst_array: ptr::null_mut(),
                dst_pitch: bytes,
                width_bytes: bytes,
                height: rows,
            };
            check(unsafe { (self.api.copy_2d)(&copy) }, "copy a picture")
        };
        let surface = if wide {
            let mut luma: Vec<u16> = Vec::with_capacity(width * height);
            let mut chroma: Vec<u16> = Vec::with_capacity(chroma_width * chroma_height);
            copy(luma_source, width, height, luma.as_mut_ptr().cast())?;
            copy(chroma_source, chroma_width, chroma_height, chroma.as_mut_ptr().cast())?;
            unsafe {
                luma.set_len(width * height);
                chroma.set_len(chroma_width * chroma_height);
            }
            Surface::P010(luma, chroma)
        } else {
            let mut luma: Vec<u8> = Vec::with_capacity(width * height);
            let mut chroma: Vec<u8> = Vec::with_capacity(chroma_width * chroma_height);
            copy(luma_source, width, height, luma.as_mut_ptr().cast())?;
            copy(chroma_source, chroma_width, chroma_height, chroma.as_mut_ptr().cast())?;
            unsafe {
                luma.set_len(width * height);
                chroma.set_len(chroma_width * chroma_height);
            }
            Surface::Nv12(luma, chroma)
        };
        Ok(Picture { width, height, surface, color: self.color })
    }
}

/// Runs a parser callback, keeping panics from unwinding into the driver.
unsafe fn callback(user: *mut c_void, work: impl FnOnce(&mut Session) -> i32) -> i32 {
    let session = user.cast::<Session>();
    if session.is_null() || unsafe { (*session).discard } {
        return 1;
    }
    match catch_unwind(AssertUnwindSafe(|| work(unsafe { &mut *session }))) {
        Ok(result) => result,
        Err(_) => unsafe { (*session).fail(anyhow!("The NVIDIA decoder crashed")) },
    }
}

unsafe extern "system" fn on_sequence(user: *mut c_void, format: *mut ffi::VideoFormat) -> i32 {
    if format.is_null() {
        return 0;
    }
    unsafe { callback(user, |session| session.sequence(&*format)) }
}

unsafe extern "system" fn on_decode(user: *mut c_void, picture: *mut c_void) -> i32 {
    if picture.is_null() {
        return 0;
    }
    unsafe { callback(user, |session| session.decode(picture)) }
}

unsafe extern "system" fn on_display(user: *mut c_void, info: *mut ffi::DisplayInfo) -> i32 {
    // No picture: the end of the stream.
    if info.is_null() {
        return 1;
    }
    unsafe { callback(user, |session| session.display(&*info)) }
}

/// Presentation times waiting for pictures. The parser shows pictures in display order but
/// hands timestamps back in the order the packets came, so a picture takes the earliest
/// waiting time (which is also right for AVI, whose times count frames in decoding order).
/// Packets that show no picture (hidden VP8 and VP9 frames) leave no time.
#[derive(Default)]
struct Times {
    waiting: Vec<(f64, f64)>,
}

impl Times {
    fn insert(&mut self, pts: f64, duration: f64) {
        self.waiting.push((pts, duration));
        // A decoder that swallowed pictures leaves their times: keep the latest few.
        if self.waiting.len() > 64 {
            self.take();
        }
    }

    fn take(&mut self) -> Option<(f64, f64)> {
        let earliest = (0..self.waiting.len()).min_by(|a, b| self.waiting[*a].0.total_cmp(&self.waiting[*b].0))?;
        Some(self.waiting.swap_remove(earliest))
    }

    fn clear(&mut self) {
        self.waiting.clear();
    }
}

/// Whether a packet shows a picture: VP8 and VP9 frames can be hidden (references for later
/// frames); a VP9 superframe shows one when any of its frames does.
fn shows_picture(codec: &CodecId, data: &[u8]) -> bool {
    match codec {
        // The frame tag: show_frame is bit 4 of the first byte.
        CodecId::Vp8 => data.first().is_none_or(|tag| tag & 0x10 != 0),
        CodecId::Vp9 => vp9_frames(data).iter().any(|frame| vp9_shows(frame)),
        _ => true,
    }
}

/// The frames of a VP9 packet: those of a superframe (its index at the end), else the packet.
fn vp9_frames(data: &[u8]) -> Vec<&[u8]> {
    let Some(&marker) = data.last() else { return Vec::new() };
    if marker & 0xE0 == 0xC0 {
        let (bytes, count) = (usize::from((marker >> 3) & 3) + 1, usize::from(marker & 7) + 1);
        let index = 2 + bytes * count;
        if data.len() >= index && data[data.len() - index] == marker {
            let mut frames = Vec::with_capacity(count);
            let (mut at, mut start) = (data.len() - index + 1, 0);
            for _ in 0..count {
                let size = (0..bytes).fold(0usize, |size, byte| size | usize::from(data[at + byte]) << (8 * byte));
                at += bytes;
                let Some(frame) = data.get(start..start + size) else { break };
                frames.push(frame);
                start += size;
            }
            return frames;
        }
    }
    vec![data]
}

/// The colour a VP9 keyframe's uncompressed header gives (its colour space and range), the
/// way the software decoder reads it.
fn vp9_color(frame: &[u8]) -> Option<ColorInfo> {
    let mut bits = nal::Bits::new(frame);
    if bits.bits(2) != 2 {
        return None;
    }
    let profile = bits.bit() | bits.bit() << 1;
    if profile == 3 {
        bits.bit();
    }
    // show_existing_frame, then frame_type (0: a keyframe), show_frame, error_resilient_mode.
    if bits.bit() == 1 || bits.bit() != 0 {
        return None;
    }
    bits.bits(2);
    if bits.bits(24) != 0x49_83_42 {
        return None;
    }
    if profile >= 2 {
        bits.bit();
    }
    let matrix = match bits.bits(3) {
        1 | 3 => 6,
        2 => 1,
        4 => 7,
        5 => 9,
        7 => 0,
        _ => 2,
    };
    let full_range = matrix == 0 || bits.bit() == 1;
    (!bits.overrun).then(|| ColorInfo::from_codes(2, 2, matrix, Some(full_range)))
}

/// Whether a VP9 frame's uncompressed header shows it (show_existing_frame or show_frame).
fn vp9_shows(frame: &[u8]) -> bool {
    let mut bits = nal::Bits::new(frame);
    if bits.bits(2) != 2 {
        return true;
    }
    let profile = bits.bit() | bits.bit() << 1;
    if profile == 3 {
        bits.bit();
    }
    if bits.bit() == 1 {
        return true;
    }
    bits.bit(); // frame_type
    bits.bit() == 1
}

pub struct Nvdec {
    context: Context,
    codec: CodecId,
    nv_codec: i32,
    session: Box<Session>,
    parser: Handle,
    /// The parser had the end of the stream: a new one starts for more packets.
    ended: bool,
    /// Codec configuration sent before the first packet after a reset (Annex B parameter
    /// sets, AV1 configuration OBUs, an MPEG-2 sequence header).
    prefix: Vec<u8>,
    configured: bool,
    /// NAL length size of length-prefixed H.264/HEVC packets (0: none).
    length_size: usize,
    /// The first packet time after a reset: packets shown before it (open-GOP leading
    /// pictures) are left out.
    start: Option<f64>,
    times: Times,
    /// Packet times count frames in decoding order (AVI).
    decode_order: bool,
    out: VecDeque<VideoFrame>,
    /// Colour as the software decoders read it from the stream: the H.264/HEVC sequence
    /// parameter set, the VP9 keyframe header, VP8's fixed BT.601. NVDEC's own report is used
    /// for the other codecs.
    stream_color: Option<ColorInfo>,
    container: ColorInfo,
    nominal: f64,
    /// Packets fed since the last picture came out, counted from the first keyframe.
    quiet: usize,
    keyframe_seen: bool,
}

// The parser and decoder handles are used only with the context current, by the one thread
// that owns the decoder at the time.
unsafe impl Send for Nvdec {}

impl Nvdec {
    fn new(track: &Track, nv_codec: i32, context: Context) -> Self {
        let mut prefix = Vec::new();
        let mut length_size = 0;
        let mut stream_color = None;
        match track.codec {
            CodecId::H264 | CodecId::Hevc => {
                let config = if track.codec == CodecId::H264 { nal::avcc(&track.private) } else { nal::hvcc(&track.private) };
                if let Some(config) = config {
                    nal::to_annex_b(config.parameter_sets.iter().map(Vec::as_slice), &mut prefix);
                    length_size = config.length_size;
                    stream_color = config.parameter_sets.iter().find_map(|unit| sps(&track.codec, unit)).map(|sps| sps.color);
                }
            }
            CodecId::Av1 if track.private.len() > 4 && track.private[0] & 0x80 != 0 => prefix = track.private[4..].to_vec(),
            CodecId::Mpeg2 => prefix = track.private.clone(),
            CodecId::Vp8 => stream_color = Some(ColorInfo::from_codes(2, 2, 6, Some(false))),
            _ => {}
        }
        let session = Box::new(Session {
            api: &context.cuda.api,
            name: context.cuda.name.clone(),
            decoder: ptr::null_mut(),
            format: None,
            pictures: 0,
            crop: (0, 0, 0, 0),
            color: ColorInfo::default(),
            ready: VecDeque::new(),
            error: None,
            discard: false,
        });
        Self {
            context,
            codec: track.codec.clone(),
            nv_codec,
            session,
            parser: ptr::null_mut(),
            ended: false,
            prefix,
            configured: false,
            length_size,
            start: None,
            times: Times::default(),
            decode_order: track.decode_order_times,
            out: VecDeque::new(),
            stream_color,
            container: track.color.unwrap_or_default(),
            nominal: track.frame_rate.map_or(1.0 / 25.0, |fps| 1.0 / fps),
            quiet: 0,
            keyframe_seen: false,
        }
    }

    fn api(&self) -> &'static Api {
        &self.context.cuda.api
    }

    fn create_parser(&mut self) -> Result<()> {
        let mut params = ffi::ParserParams {
            codec: self.nv_codec,
            max_decode_surfaces: 1,
            clock_rate: 0,
            error_threshold: 0,
            max_display_delay: DISPLAY_DELAY,
            flags: 0,
            reserved1: [0; 4],
            user_data: (&mut *self.session as *mut Session).cast(),
            on_sequence: Some(on_sequence),
            on_decode: Some(on_decode),
            on_display: Some(on_display),
            on_operating_point: ptr::null_mut(),
            on_sei: ptr::null_mut(),
            reserved2: [ptr::null_mut(); 5],
            extended_format: ptr::null_mut(),
        };
        let mut parser = ptr::null_mut();
        check(unsafe { (self.api().create_parser)(&mut parser, &mut params) }, "read the video")?;
        self.parser = parser;
        self.ended = false;
        Ok(())
    }

    fn destroy_parser(&mut self) {
        if !self.parser.is_null() {
            self.session.discard = true;
            unsafe { (self.api().destroy_parser)(self.parser) };
            self.session.discard = false;
            self.parser = ptr::null_mut();
        }
    }

    /// Hands one packet (or the end of the stream) to the parser and takes what comes out.
    fn parse(&mut self, data: &[u8], flags: u32) -> Result<()> {
        let mut packet = ffi::SourcePacket {
            flags,
            payload_size: u32::try_from(data.len())?,
            payload: if data.is_empty() { ptr::null() } else { data.as_ptr() },
            timestamp: 0,
        };
        let result = unsafe { (self.api().parse)(self.parser, &mut packet) };
        let shown = self.collect();
        if let Some(error) = self.session.error.take() {
            return Err(error);
        }
        check(result, "read the video")?;
        self.quiet = if shown > 0 || !self.keyframe_seen { 0 } else { self.quiet + 1 };
        ensure!(self.quiet < QUIET_LIMIT, "{} shows no pictures of this video", self.session.name);
        Ok(())
    }

    /// Turns the pictures the parser showed into frames.
    fn collect(&mut self) -> usize {
        let mut shown = 0;
        while let Some(picture) = self.session.ready.pop_front() {
            shown += 1;
            let (pts, duration) = self.times.take().unwrap_or((f64::NAN, self.nominal));
            let color = self.stream_color.unwrap_or(picture.color).or(self.container);
            let (format, planes) = picture.surface.planes(picture.width, picture.height);
            let frame = VideoFrame {
                width: picture.width,
                height: picture.height,
                format,
                planes,
                pts,
                duration,
                color,
                shown: None,
            };
            if frame.is_valid() {
                self.out.push_back(frame);
            }
        }
        shown
    }
}

/// An H.264 or HEVC sequence parameter set.
fn sps(codec: &CodecId, unit: &[u8]) -> Option<nal::SpsInfo> {
    if *codec == CodecId::H264 { nal::h264_sps(unit) } else { nal::hevc_sps(unit) }
}

impl VideoDecoder for Nvdec {
    fn name(&self) -> String {
        format!("NVIDIA {}", self.codec.tag())
    }

    fn decode(&mut self, packet: &Packet) -> Result<()> {
        if packet.data.is_empty() {
            return Ok(());
        }
        if !self.decode_order {
            match self.start {
                None => self.start = Some(packet.pts),
                Some(start) if packet.pts + 1e-6 < start => return Ok(()),
                Some(_) => {}
            }
        }
        let _current = self.context.enter()?;
        if self.parser.is_null() || self.ended {
            self.destroy_parser();
            self.create_parser()?;
        }
        let mut data = Vec::new();
        if !self.configured {
            self.configured = true;
            data.extend_from_slice(&self.prefix);
        }
        if matches!(self.codec, CodecId::H264 | CodecId::Hevc) {
            let units = nal::units(&packet.data, if nal::looks_annex_b(&packet.data, self.length_size) { 0 } else { self.length_size });
            for unit in &units {
                let kind = if self.codec == CodecId::H264 { unit.first().map(|byte| byte & 0x1F) == Some(7) } else { unit.first().map(|byte| (byte >> 1) & 0x3F) == Some(33) };
                if kind && let Some(sps) = sps(&self.codec, unit) {
                    self.stream_color = Some(sps.color);
                }
            }
            nal::to_annex_b(units, &mut data);
        } else {
            if self.codec == CodecId::Vp9
                && let Some(color) = vp9_frames(&packet.data).first().and_then(|frame| vp9_color(frame))
            {
                self.stream_color = Some(color);
            }
            data.extend_from_slice(&packet.data);
        }
        self.keyframe_seen |= packet.keyframe;
        let duration = if packet.duration > 0.0 { packet.duration } else { self.nominal };
        if shows_picture(&self.codec, &packet.data) {
            self.times.insert(packet.pts, duration);
        }
        self.parse(&data, ffi::PACKET_END_OF_PICTURE)
    }

    fn flush(&mut self) -> Result<()> {
        if self.parser.is_null() || self.ended {
            return Ok(());
        }
        let _current = self.context.enter()?;
        self.ended = true;
        self.quiet = 0;
        self.parse(&[], ffi::PACKET_END_OF_STREAM)
    }

    fn receive(&mut self) -> Option<VideoFrame> {
        self.out.pop_front()
    }

    fn reset_for_seek(&mut self) {
        // The decoder stays for the same stream; the parser starts afresh.
        if let Ok(_current) = self.context.enter() {
            self.destroy_parser();
        }
        self.session.ready.clear();
        self.session.error = None;
        self.session.pictures = 0;
        self.configured = false;
        self.start = None;
        self.times.clear();
        self.out.clear();
        self.quiet = 0;
        self.keyframe_seen = false;
    }
}

impl Drop for Nvdec {
    fn drop(&mut self) {
        if let Ok(_current) = self.context.enter() {
            self.destroy_parser();
            self.session.destroy_decoder();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Matrix, Primaries};
    use super::*;

    /// The first bytes of a VP9 frame: two bits of marker, the profile, no existing frame,
    /// a key or inter frame, shown or hidden.
    fn header(profile: u8, inter: bool, shown: bool) -> u8 {
        assert!(profile < 3);
        0x80 | (profile & 1) << 5 | (profile >> 1) << 4 | u8::from(inter) << 2 | u8::from(shown) << 1
    }

    /// A superframe of `frames` with sizes of `bytes` bytes each in its index.
    fn superframe(frames: &[&[u8]], bytes: usize) -> Vec<u8> {
        let marker = 0xC0 | ((bytes - 1) << 3) as u8 | (frames.len() - 1) as u8;
        let mut data = frames.concat();
        data.push(marker);
        for frame in frames {
            data.extend(&(frame.len() as u32).to_le_bytes()[..bytes]);
        }
        data.push(marker);
        data
    }

    #[test]
    fn vp9_superframes_split_into_their_frames() {
        let (hidden, shown) = ([header(0, true, false), 1, 2, 3], [header(0, true, true), 4]);
        for bytes in 1..=4 {
            assert_eq!(vp9_frames(&superframe(&[&hidden, &shown], bytes)), [&hidden[..], &shown[..]], "{bytes}-byte sizes");
        }
        let long = vec![header(0, true, true); 700];
        assert_eq!(vp9_frames(&superframe(&[&hidden, &long, &shown], 2)), [&hidden[..], &long[..], &shown[..]]);
        // A packet of one frame has no index, also when its last byte looks like one.
        assert_eq!(vp9_frames(&shown), [&shown[..]]);
        let lookalike = [header(0, true, true), 7, 7, 7, 7, 0xC1];
        assert_eq!(vp9_frames(&lookalike), [&lookalike[..]]);
        assert!(vp9_frames(&[]).is_empty());
        // Sizes past the packet end the list; an index longer than the packet is none.
        let mut damaged = superframe(&[&hidden, &shown], 1);
        let second = damaged.len() - 2;
        damaged[second] = 200;
        assert_eq!(vp9_frames(&damaged), [&hidden[..]]);
        assert_eq!(vp9_frames(&[0xDF]), [&[0xDF][..]]);
    }

    #[test]
    fn hidden_frames_show_no_picture() {
        let (hidden, shown) = ([header(0, true, false), 1], [header(0, true, true), 1]);
        assert!(shows_picture(&CodecId::Vp9, &shown) && !shows_picture(&CodecId::Vp9, &hidden));
        assert!(shows_picture(&CodecId::Vp9, &superframe(&[&hidden, &shown], 1)));
        assert!(!shows_picture(&CodecId::Vp9, &superframe(&[&hidden, &hidden], 1)));
        // Profile 2 has its bits in the same place; profile 3 one bit later.
        assert!(shows_picture(&CodecId::Vp9, &[header(2, false, true)]) && !shows_picture(&CodecId::Vp9, &[header(2, false, false)]));
        assert!(shows_picture(&CodecId::Vp9, &[0b1011_0001]) && !shows_picture(&CodecId::Vp9, &[0b1011_0000]));
        // Showing a frame decoded before is a picture.
        assert!(shows_picture(&CodecId::Vp9, &[0b1000_1000]));
        assert!(shows_picture(&CodecId::Vp8, &[0x10, 0, 0]) && !shows_picture(&CodecId::Vp8, &[0x01, 0, 0]));
        assert!(shows_picture(&CodecId::H264, &[]));
    }

    #[test]
    fn vp9_keyframes_say_their_colour() {
        // Marker, profile 0, keyframe, shown, not resilient, sync code, colour space, range.
        let keyframe = |space: u8, full: bool| [0x82, 0x49, 0x83, 0x42, space << 5 | u8::from(full) << 4, 0, 0];
        let read = |space, full| vp9_color(&keyframe(space, full)).map(|color| (color.matrix, color.full_range));
        assert_eq!(read(1, false), Some((Matrix::Bt601, Some(false))));
        assert_eq!(read(2, false), Some((Matrix::Bt709, Some(false))));
        assert_eq!(read(2, true), Some((Matrix::Bt709, Some(true))));
        assert_eq!(read(4, false), Some((Matrix::Smpte240, Some(false))));
        assert_eq!(read(5, false), Some((Matrix::Bt2020Ncl, Some(false))));
        assert_eq!(read(7, false), Some((Matrix::Rgb, Some(true))), "RGB is always full range");
        assert_eq!(read(0, false), Some((Matrix::Unspecified, Some(false))));
        assert_eq!(vp9_color(&keyframe(2, false)).map(|color| color.primaries), Some(Primaries::Unspecified));
        // Profile 2 has a bit depth flag before the colour space.
        let deep = [0x92, 0x49, 0x83, 0x42, 0b0101_0000, 0];
        assert_eq!(vp9_color(&deep).map(|color| color.matrix), Some(Matrix::Bt2020Ncl));
        // Inter frames, a wrong sync code and cut headers say nothing.
        assert_eq!(vp9_color(&[header(0, true, true), 0x49, 0x83, 0x42, 0x40, 0]), None);
        assert_eq!(vp9_color(&[0x82, 0x49, 0x83, 0x43, 0x40, 0]), None);
        for length in 0..5 {
            assert_eq!(vp9_color(&keyframe(2, false)[..length]), None, "{length} bytes");
        }
    }

    #[test]
    fn configurations_say_chroma_and_depth() {
        let of = |codec: CodecId, private: &[u8]| layout(&Track { codec, private: private.to_vec(), ..Track::default() });
        assert_eq!(of(CodecId::Av1, &[0x81, 0, 0x0C, 0]), (1, 8));
        assert_eq!(of(CodecId::Av1, &[0x81, 0, 0x4C, 0]), (1, 10));
        assert_eq!(of(CodecId::Av1, &[0x81, 0x40, 0x68, 0]), (2, 12));
        assert_eq!(of(CodecId::Av1, &[0x81, 0x20, 0x00, 0]), (3, 8));
        assert_eq!(of(CodecId::Av1, &[0x81, 0, 0x1C, 0]), (0, 8), "Monochrome");
        assert_eq!(of(CodecId::Vp9, &[1, 1, 2, 2, 1, 30, 3, 1, 10, 4, 1, 1]), (1, 10));
        assert_eq!(of(CodecId::Vp9, &[3, 1, 12, 4, 1, 3]), (3, 12));
        assert_eq!(of(CodecId::Vp9, &[4, 1, 0]), (1, 8));
        // Nothing said, or cut off: 8-bit 4:2:0 until the stream says otherwise.
        for (codec, private) in [(CodecId::Vp9, &[3, 200, 10][..]), (CodecId::Vp9, &[]), (CodecId::Av1, &[0x81, 0, 0x4C]), (CodecId::H264, &[1, 77, 0, 30, 255, 225, 0]), (CodecId::Hevc, &[1; 22]), (CodecId::Vp8, &[])] {
            assert_eq!(of(codec, private), (1, 8), "{private:?}");
        }
    }

    #[test]
    fn pictures_take_the_earliest_waiting_time() {
        let mut times = Times::default();
        for pts in [0.0, 0.12, 0.04, 0.08] {
            times.insert(pts, 0.04);
        }
        let order: Vec<f64> = std::iter::from_fn(|| times.take()).map(|(pts, _)| pts).collect();
        assert_eq!(order, [0.0, 0.04, 0.08, 0.12]);
        for index in 0..80 {
            times.insert(f64::from(index), 1.0);
        }
        assert_eq!((times.waiting.len(), times.take()), (64, Some((16.0, 1.0))));
        times.clear();
        assert_eq!(times.take(), None);
    }
}
