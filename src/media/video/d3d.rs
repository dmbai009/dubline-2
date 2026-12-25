//! A Direct3D 11 device for decoding video on the graphics card of any vendor (DXVA): the
//! device Media Foundation's decoder transforms and source reader decode with, handed over
//! through a DXGI device manager; the check of which codecs, depths and sizes its decoder
//! takes; and the copy of decoded surfaces back to memory.
//!
//! Following "Supporting Direct3D 11 Video Decoding in Media Foundation": the device is made
//! with video support on the default adapter, multithread-protected (Media Foundation uses it
//! from its own threads too), and given to a device manager that the decoder receives before
//! its media types are set.
use super::{Surface, nvdec};
use crate::media::demux::{CodecId, Track};
use anyhow::{Context, Result, anyhow, bail, ensure};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::{IMFDXGIBuffer, IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::core::{GUID, Interface};

/// The vendor of Windows' own display driver (no graphics driver, or a virtual machine): its
/// adapter renders in software and decodes nothing.
const MICROSOFT_BASIC: u32 = 0x1414;

/// A graphics device that decodes video, with its device manager for Media Foundation.
pub(crate) struct Device {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video: ID3D11VideoDevice,
    manager: IMFDXGIDeviceManager,
    /// The adapter's name, for messages.
    pub(crate) adapter: String,
    /// The CPU-readable copy of the last surface format and size.
    staging: Option<(ID3D11Texture2D, (u32, u32, DXGI_FORMAT))>,
}

impl Device {
    /// A device on the default adapter, refused when that adapter has no video decoder.
    pub(crate) fn new() -> Result<Self> {
        unsafe {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("No graphics device for video decoding")?;
            let device = device.context("No graphics device for video decoding")?;
            let context = context.context("No graphics device for video decoding")?;
            let description = device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?;
            let end = description.Description.iter().position(|unit| *unit == 0).unwrap_or(description.Description.len());
            let adapter = String::from_utf16_lossy(&description.Description[..end]);
            ensure!(description.VendorId != MICROSOFT_BASIC, "{adapter} does not decode video");
            let video: ID3D11VideoDevice = device.cast().context("The graphics driver has no video decoder")?;
            ensure!(video.GetVideoDecoderProfileCount() > 0, "{adapter} does not decode video");
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.context("No DXGI device manager")?;
            manager.ResetDevice(&device, token)?;
            Ok(Self { device, context, video, manager, adapter, staging: None })
        }
    }

    pub(crate) fn manager(&self) -> &IMFDXGIDeviceManager {
        &self.manager
    }

    /// Whether the device's decoder takes a track: a DXVA profile for its codec and depth that
    /// outputs NV12 or P010 at its size. Chroma format and depth come from the codec
    /// configuration when it has them.
    pub(crate) fn check(&self, track: &Track) -> Result<()> {
        let (chroma, bits) = nvdec::layout(track);
        ensure!(chroma == 1 && matches!(bits, 8 | 10), "Graphics card decoding is used for 8- and 10-bit 4:2:0 video");
        let (profiles, format): (&[GUID], DXGI_FORMAT) = match (&track.codec, bits) {
            (CodecId::H264, 8) => (&[D3D11_DECODER_PROFILE_H264_VLD_NOFGT], DXGI_FORMAT_NV12),
            (CodecId::Hevc, 8) => (&[D3D11_DECODER_PROFILE_HEVC_VLD_MAIN], DXGI_FORMAT_NV12),
            (CodecId::Hevc, 10) => (&[D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10], DXGI_FORMAT_P010),
            (CodecId::Vp9, 8) => (&[D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0], DXGI_FORMAT_NV12),
            (CodecId::Vp9, 10) => (&[D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2], DXGI_FORMAT_P010),
            (CodecId::Av1, 8) => (&[D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0], DXGI_FORMAT_NV12),
            (CodecId::Av1, 10) => (&[D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0], DXGI_FORMAT_P010),
            (CodecId::Mpeg2, 8) => (&[D3D11_DECODER_PROFILE_MPEG2_VLD, D3D11_DECODER_PROFILE_MPEG2and1_VLD], DXGI_FORMAT_NV12),
            (CodecId::Vp8, 8) => (&[D3D11_DECODER_PROFILE_VP8_VLD], DXGI_FORMAT_NV12),
            (codec, bits) => bail!("{} does not decode {bits}-bit {}", self.adapter, codec.tag()),
        };
        let (width, height) = (track.width.max(16), track.height.max(16));
        unsafe {
            let available: Vec<GUID> = (0..self.video.GetVideoDecoderProfileCount()).filter_map(|index| self.video.GetVideoDecoderProfile(index).ok()).collect();
            for profile in profiles.iter().filter(|profile| available.contains(profile)) {
                if !self.video.CheckVideoDecoderFormat(profile, format).is_ok_and(|takes| takes.as_bool()) {
                    continue;
                }
                let description = D3D11_VIDEO_DECODER_DESC { Guid: *profile, SampleWidth: width, SampleHeight: height, OutputFormat: format };
                if self.video.GetVideoDecoderConfigCount(&description).unwrap_or(0) > 0 {
                    return Ok(());
                }
            }
        }
        bail!("{} does not decode {bits}-bit {} at {width}×{height}", self.adapter, track.codec.tag())
    }

    /// Copies the visible part (left, top, width, height) of a decoded NV12 or P010 surface to
    /// memory.
    pub(crate) fn read(&mut self, buffer: &IMFDXGIBuffer, (left, top, width, height): (usize, usize, usize, usize)) -> Result<(Surface, usize, usize)> {
        unsafe {
            let mut raw = std::ptr::null_mut();
            buffer.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            ensure!(!raw.is_null(), "The decoded picture has no surface");
            let texture = ID3D11Texture2D::from_raw(raw);
            let index = buffer.GetSubresourceIndex()?;
            let mut description = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut description);
            let wide = match description.Format {
                DXGI_FORMAT_NV12 => false,
                DXGI_FORMAT_P010 => true,
                other => bail!("The graphics card decoded to an unexpected format ({})", other.0),
            };
            let (left, top) = (left.min(description.Width as usize), top.min(description.Height as usize));
            let (width, height) = (width.min(description.Width as usize - left), height.min(description.Height as usize - top));
            let key = (description.Width, description.Height, description.Format);
            if self.staging.as_ref().is_none_or(|(_, made)| *made != key) {
                let staging = D3D11_TEXTURE2D_DESC {
                    Width: description.Width,
                    Height: description.Height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: description.Format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut made = None;
                self.device.CreateTexture2D(&staging, None, Some(&mut made))?;
                self.staging = Some((made.context("No staging surface")?, key));
            }
            let (staging, _) = self.staging.as_ref().context("No staging surface")?;
            self.context.CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, index, None);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let unit = if wide { 2 } else { 1 };
            let pitch = mapped.RowPitch as usize;
            let (chroma_width, chroma_height) = (width.div_ceil(2) * 2, height.div_ceil(2));
            let base = mapped.pData.cast::<u8>().cast_const();
            let copied = if base.is_null() || pitch < description.Width as usize * unit {
                Err(anyhow!("The decoded picture could not be read"))
            } else {
                // The chroma plane follows the luma plane's rows.
                let chroma = base.add(pitch * (description.Height as usize + top / 2) + left * unit);
                let base = base.add(pitch * top + left * unit);
                let rows = |start: *const u8, samples: usize, count: usize, out: *mut u8| {
                    for row in 0..count {
                        std::ptr::copy_nonoverlapping(start.add(row * pitch), out.add(row * samples * unit), samples * unit);
                    }
                };
                let surface = if wide {
                    let mut luma = vec![0u16; width * height];
                    let mut plane = vec![0u16; chroma_width * chroma_height];
                    rows(base, width, height, luma.as_mut_ptr().cast());
                    rows(chroma, chroma_width, chroma_height, plane.as_mut_ptr().cast());
                    Surface::P010(luma, plane)
                } else {
                    let mut luma = vec![0u8; width * height];
                    let mut plane = vec![0u8; chroma_width * chroma_height];
                    rows(base, width, height, luma.as_mut_ptr());
                    rows(chroma, chroma_width, chroma_height, plane.as_mut_ptr());
                    Surface::Nv12(luma, plane)
                };
                Ok((surface, width, height))
            };
            self.context.Unmap(staging, 0);
            copied
        }
    }
}
