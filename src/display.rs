//! The video preview on the GPU: decoded frames go up as they are (8- or 16-bit planes,
//! interleaved chroma, RGBA) and a shader turns them into the picture at the size it is
//! shown, with the colour arithmetic of [`media::video::color`]: range, matrix, chroma
//! siting, the CPU's resampling filter and HDR tone mapping (`display.wgsl`).
//!
//! Drawing takes two passes. Before egui's pass, a new frame (or a new size) is converted
//! into an RGBA texture exactly as large as the picture on screen; inside egui's pass, a
//! paint callback copies that texture to the screen pixel for pixel. Repaints of the
//! interface that change neither the frame nor its size only copy.
//!
//! [`Display`] is what the studio holds; [`Offscreen`] converts frames without a window
//! (tests, tools).
use crate::media::video::{ColorInfo, PixelFormat, Plane, Samples, VideoFrame, color, color::Decoding, convert, player};
use eframe::egui;
use eframe::egui_wgpu::{self, wgpu};
use std::collections::HashMap;
use std::sync::Arc;

/// What the conversion writes: gamma-encoded R′G′B′, like egui's own textures.
const PICTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// Taps per axis at most: enough for shrinking 64 times.
const MAX_TAPS: u32 = 128;

/// The shader with the constants of [`color`] written in.
fn shader_source() -> String {
    let [m1, m2, c1, c2, c3] = color::PQ;
    let [a, b, c] = color::HLG;
    let [source, target, knee] = color::tone_knots();
    let gamut = color::BT2020_TO_BT709;
    let luma = color::BT2020_LUMA;
    let constants = [
        ("PQ_M1", m1),
        ("PQ_M2", m2),
        ("PQ_C1", c1),
        ("PQ_C2", c2),
        ("PQ_C3", c3),
        ("HLG_A", a),
        ("HLG_B", b),
        ("HLG_C", c),
        ("TONE_SOURCE", source),
        ("TONE_TARGET", target),
        ("TONE_KNEE", knee),
        ("SDR_WHITE", color::SDR_WHITE),
        ("HDR_PEAK", color::HDR_PEAK),
        ("HLG_GAMMA", color::HLG_GAMMA),
        ("DISPLAY_GAMMA", color::DISPLAY_GAMMA),
        ("LUMA_R", luma[0]),
        ("LUMA_G", luma[1]),
        ("LUMA_B", luma[2]),
    ];
    let mut text = include_str!("display.wgsl").to_owned();
    for (name, value) in constants {
        text = text.replace(&format!("{{{name}}}"), &literal(value));
    }
    for (row, values) in gamut.iter().enumerate() {
        for (column, value) in values.iter().enumerate() {
            text = text.replace(&format!("{{GAMUT_{row}{column}}}"), &literal(*value));
        }
    }
    text
}

/// A WGSL float literal.
fn literal(value: f64) -> String {
    let text = format!("{value:?}");
    let text = if text.contains(['.', 'e']) { text } else { format!("{text}.0") };
    if value < 0.0 { format!("({text})") } else { text }
}

/// The pipeline that converts frames, shared by every picture.
struct Converter {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
}

impl Converter {
    fn new(device: &wgpu::Device, module: &wgpu::ShaderModule) -> Self {
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { multisampled: false, sample_type: wgpu::TextureSampleType::Uint, view_dimension: wgpu::TextureViewDimension::D2 },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video_convert"),
            entries: &[uniform_entry(0), texture(1), texture(2), texture(3)],
        });
        let pipeline = pipeline(device, module, &layout, "fs_convert", PICTURE_FORMAT, "video_convert");
        Self { pipeline, layout }
    }
}

fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

fn pipeline(device: &wgpu::Device, module: &wgpu::ShaderModule, layout: &wgpu::BindGroupLayout, fragment: &str, format: wgpu::TextureFormat, label: &str) -> wgpu::RenderPipeline {
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some(label), bind_group_layouts: &[Some(layout)], immediate_size: 0 });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState { module, entry_point: Some("vs_full"), buffers: &[], compilation_options: Default::default() },
        primitive: wgpu::PrimitiveState::default(),
        // egui's pass has neither depth nor multisampling (eframe's defaults, which the app keeps).
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fragment),
            targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            compilation_options: Default::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// The texture of one plane.
struct PlaneTexture {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

/// How a format's planes go up: components per texel of each plane.
fn plane_components(format: PixelFormat) -> &'static [usize] {
    match format {
        PixelFormat::Yuv { .. } => &[1, 1, 1],
        PixelFormat::Nv12 | PixelFormat::P010 => &[1, 2],
        PixelFormat::Rgba8 => &[4],
    }
}

/// Which plane and channel hold Y′ (or R′), Cb (or G′) and Cr (or B′).
fn slots(format: PixelFormat, rgb: bool) -> [(usize, u32); 3] {
    match format {
        PixelFormat::Rgba8 => [(0, 0), (0, 1), (0, 2)],
        // Identity matrix: the planes are G, B, R.
        PixelFormat::Yuv { .. } if rgb => [(2, 0), (0, 0), (1, 0)],
        PixelFormat::Yuv { .. } => [(0, 0), (1, 0), (2, 0)],
        PixelFormat::Nv12 | PixelFormat::P010 => [(0, 0), (1, 0), (1, 1)],
    }
}

fn texture_format(wide: bool, components: usize) -> wgpu::TextureFormat {
    use wgpu::TextureFormat::*;
    match (wide, components) {
        (false, 1) => R8Uint,
        (false, 2) => Rg8Uint,
        (false, _) => Rgba8Uint,
        (true, 1) => R16Uint,
        (true, 2) => Rg16Uint,
        (true, _) => Rgba16Uint,
    }
}

/// Words of the shader's `Convert` block for `frame` shown at `width`×`height`.
fn convert_params(frame: &VideoFrame, decoding: &Decoding, width: u32, height: u32, dither: bool) -> [u32; 24] {
    let (shift_x, shift_y) = match frame.format {
        PixelFormat::Yuv { chroma, .. } => chroma.shifts(),
        PixelFormat::Nv12 | PixelFormat::P010 => (1, 1),
        PixelFormat::Rgba8 => (0, 0),
    };
    let chroma_width = frame.width.div_ceil(1 << shift_x) as u32;
    let chroma_height = frame.height.div_ceil(1 << shift_y) as u32;
    let mut flags = 0;
    if decoding.rgb {
        flags |= 1;
    }
    if let Some(tone) = decoding.tone {
        flags |= 2;
        if tone.hlg {
            flags |= 4;
        }
        if tone.gamut {
            flags |= 8;
        }
    }
    if dither {
        flags |= 16;
    }
    let channels = slots(frame.format, decoding.rgb).map(|(_, channel)| channel);
    let float = f32::to_bits;
    let [m0, m1, m2, m3] = decoding.matrix;
    [
        frame.width as u32,
        frame.height as u32,
        chroma_width,
        chroma_height,
        width,
        height,
        flags,
        MAX_TAPS,
        channels[0],
        channels[1],
        channels[2],
        0,
        float(decoding.luma.0),
        float(decoding.luma.1),
        float(decoding.chroma.0),
        float(decoding.chroma.1),
        float(m0),
        float(m1),
        float(m2),
        float(m3),
        float(decoding.siting.0 as f32),
        float(decoding.siting.1 as f32),
        float(decoding.cross[0]),
        float(decoding.cross[1]),
    ]
}

/// Deep sources and HDR are dithered on the way to 8 bits, so gradients do not band.
fn wants_dither(frame: &VideoFrame, decoding: &Decoding) -> bool {
    frame.format.bit_depth() > 8 || decoding.tone.is_some()
}

/// One frame on the GPU and its picture at one size.
struct Converted {
    planes: Vec<PlaneTexture>,
    /// Format, sample width, whether the planes hold RGB (their order differs) and texture
    /// sizes of `planes`.
    layout: Option<(PixelFormat, bool, bool, Vec<(u32, u32)>)>,
    uniform: wgpu::Buffer,
    group: Option<wgpu::BindGroup>,
    picture: Option<(wgpu::Texture, wgpu::TextureView)>,
    /// Changes with every new picture texture (bind groups that use it are made again).
    picture_version: u64,
    uploaded: Option<u64>,
    rendered: Option<(u64, [u32; 2])>,
}

impl Converted {
    fn new(device: &wgpu::Device) -> Self {
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video_convert"),
            size: 24 * 4,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self { planes: Vec::new(), layout: None, uniform, group: None, picture: None, picture_version: 0, uploaded: None, rendered: None }
    }

    /// Bytes of GPU memory held.
    fn memory(&self) -> u64 {
        let size = |texture: &wgpu::Texture| {
            let block = texture.format().block_copy_size(None).unwrap_or(4);
            u64::from(texture.width()) * u64::from(texture.height()) * u64::from(block)
        };
        self.planes.iter().map(|plane| size(&plane.texture)).sum::<u64>() + self.picture.as_ref().map_or(0, |(texture, _)| size(texture))
    }

    /// Sends the planes of `frame` up, unless frame `generation` is there already. Textures
    /// are kept while the format and sizes stay the same.
    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, converter: &Converter, frame: &VideoFrame, generation: u64) {
        if self.uploaded == Some(generation) {
            return;
        }
        let components = plane_components(frame.format);
        if frame.planes.len() != components.len() || !frame.is_valid() {
            return;
        }
        let sizes: Vec<(u32, u32)> = frame.planes.iter().zip(components).map(|(plane, &count)| ((plane.width / count).max(1) as u32, plane.height.max(1) as u32)).collect();
        let wide = matches!(frame.planes[0].samples, Samples::U16(_));
        let decoding = Decoding::new(frame.format, frame.color.guess(frame.width, frame.height));
        let layout = Some((frame.format, wide, decoding.rgb, sizes.clone()));
        if self.layout != layout {
            self.planes = sizes
                .iter()
                .zip(components)
                .zip(&frame.planes)
                .map(|((&(width, height), &count), plane)| {
                    let format = texture_format(matches!(plane.samples, Samples::U16(_)), count);
                    let texture = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("video_plane"),
                        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    let view = texture.create_view(&Default::default());
                    PlaneTexture { texture, view }
                })
                .collect();
            self.layout = layout;
            let [y, u, v] = slots(frame.format, decoding.rgb).map(|(plane, _)| &self.planes[plane].view);
            self.group = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("video_convert"),
                layout: &converter.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.uniform.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(y) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(u) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(v) },
                ],
            }));
        }
        for ((plane, texture), &(width, height)) in frame.planes.iter().zip(&self.planes).zip(&sizes) {
            // Only the rows of this plane: planes may share one buffer.
            let end = plane.offset + (plane.height.max(1) - 1) * plane.stride + plane.width;
            let (bytes, sample): (&[u8], usize) = match &plane.samples {
                Samples::U8(data) => (&data[plane.offset..end], 1),
                Samples::U16(data) => (bytemuck::cast_slice(&data[plane.offset..end]), 2),
            };
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &texture.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                bytes,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some((plane.stride * sample) as u32), rows_per_image: None },
                wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            );
        }
        self.uploaded = Some(generation);
        self.rendered = None;
    }

    /// Converts the uploaded frame into a picture of `size`, unless it is there already.
    /// False when there is nothing to show.
    #[allow(clippy::too_many_arguments)]
    fn render(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, converter: &Converter, encoder: &mut wgpu::CommandEncoder, frame: &VideoFrame, generation: u64, size: [u32; 2], dither: Option<bool>) -> bool {
        if self.uploaded != Some(generation) || self.group.is_none() {
            return false;
        }
        if self.rendered == Some((generation, size)) {
            return true;
        }
        if self.picture.as_ref().is_none_or(|(texture, _)| [texture.width(), texture.height()] != size) {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video_picture"),
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: PICTURE_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            self.picture = Some((texture, view));
            self.picture_version += 1;
        }
        let decoding = Decoding::new(frame.format, frame.color.guess(frame.width, frame.height));
        let dither = dither.unwrap_or_else(|| wants_dither(frame, &decoding));
        queue.write_buffer(&self.uniform, 0, bytemuck::cast_slice(&convert_params(frame, &decoding, size[0], size[1], dither)));
        let (_, view) = self.picture.as_ref().expect("made above");
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("video_convert"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&converter.pipeline);
        pass.set_bind_group(0, self.group.as_ref(), &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        self.rendered = Some((generation, size));
        true
    }
}

/// The GPU side of the preview, kept with egui's renderer.
struct Resources {
    converter: Converter,
    blit: wgpu::RenderPipeline,
    blit_layout: wgpu::BindGroupLayout,
    /// By display and viewport (the video window may be a viewport of its own).
    shown: HashMap<(egui::Id, egui::ViewportId), Shown>,
}

/// One picture on screen.
struct Shown {
    converted: Converted,
    uniform: wgpu::Buffer,
    origin: [i32; 4],
    group: Option<(u64, wgpu::BindGroup)>,
    /// Ready to copy this frame.
    ready: Option<u64>,
}

impl Resources {
    fn new(device: &wgpu::Device, target: wgpu::TextureFormat) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("video"), source: wgpu::ShaderSource::Wgsl(shader_source().into()) });
        let converter = Converter::new(device, &module);
        let blit_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video_blit"),
            entries: &[
                uniform_entry(4),
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { multisampled: false, sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2 },
                    count: None,
                },
            ],
        });
        let fragment = if target.is_srgb() { "fs_blit_linear" } else { "fs_blit_gamma" };
        let blit = pipeline(device, &module, &blit_layout, fragment, target, "video_blit");
        Self { converter, blit, blit_layout, shown: HashMap::new() }
    }
}

/// The paint callback of one picture in one frame of the interface.
struct Callback {
    key: (egui::Id, egui::ViewportId),
    frame: Arc<VideoFrame>,
    generation: u64,
    rect: egui::Rect,
}

impl Callback {
    /// The picture's pixels on the target: left, top, width, height (as egui rounds them,
    /// without clamping to the window).
    fn pixels(&self, pixels_per_point: f32) -> [i32; 4] {
        let left = (self.rect.min.x * pixels_per_point).round() as i32;
        let top = (self.rect.min.y * pixels_per_point).round() as i32;
        let right = (self.rect.max.x * pixels_per_point).round() as i32;
        let bottom = (self.rect.max.y * pixels_per_point).round() as i32;
        [left, top, right - left, bottom - top]
    }
}

impl egui_wgpu::CallbackTrait for Callback {
    fn prepare(&self, device: &wgpu::Device, queue: &wgpu::Queue, screen: &egui_wgpu::ScreenDescriptor, encoder: &mut wgpu::CommandEncoder, resources: &mut egui_wgpu::CallbackResources) -> Vec<wgpu::CommandBuffer> {
        let Some(resources) = resources.get_mut::<Resources>() else { return Vec::new() };
        let origin = self.pixels(screen.pixels_per_point);
        let limit = device.limits().max_texture_dimension_2d as i32;
        let shown = resources.shown.entry(self.key).or_insert_with(|| Shown {
            converted: Converted::new(device),
            uniform: device.create_buffer(&wgpu::BufferDescriptor { label: Some("video_blit"), size: 16, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false }),
            origin: [0; 4],
            group: None,
            ready: None,
        });
        shown.ready = None;
        if !(1..=limit).contains(&origin[2]) || !(1..=limit).contains(&origin[3]) {
            return Vec::new();
        }
        let size = [origin[2] as u32, origin[3] as u32];
        shown.converted.upload(device, queue, &resources.converter, &self.frame, self.generation);
        if !shown.converted.render(device, queue, &resources.converter, encoder, &self.frame, self.generation, size, None) {
            return Vec::new();
        }
        if shown.origin != origin {
            queue.write_buffer(&shown.uniform, 0, bytemuck::cast_slice(&origin));
            shown.origin = origin;
        }
        let version = shown.converted.picture_version;
        if shown.group.as_ref().is_none_or(|(made_for, _)| *made_for != version) {
            let (_, view) = shown.converted.picture.as_ref().expect("rendered");
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("video_blit"),
                layout: &resources.blit_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 4, resource: shown.uniform.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(view) },
                ],
            });
            shown.group = Some((version, group));
        }
        shown.ready = Some(self.generation);
        Vec::new()
    }

    fn paint(&self, info: egui::PaintCallbackInfo, render_pass: &mut wgpu::RenderPass<'static>, resources: &egui_wgpu::CallbackResources) {
        let Some(resources) = resources.get::<Resources>() else { return };
        let Some(shown) = resources.shown.get(&self.key) else { return };
        let (Some(generation), Some((_, group))) = (shown.ready, &shown.group) else { return };
        if generation != self.generation {
            return;
        }
        // The whole target, so that a picture partly off screen keeps its pixels where they
        // are; egui's scissor keeps it inside its clip rectangle.
        let [width, height] = info.screen_size_px;
        render_pass.set_viewport(0.0, 0.0, width as f32, height as f32, 0.0, 1.0);
        render_pass.set_pipeline(&resources.blit);
        render_pass.set_bind_group(0, group, &[]);
        render_pass.draw(0..3, 0..1);
    }
}

/// A smaller RGBA copy of a frame with more columns or rows than the card's textures take
/// (panoramas, video walls). Half the limit is sharp enough for a 4K screen.
fn shrunk(frame: &VideoFrame, limit: u32) -> Option<VideoFrame> {
    let limit = limit as usize;
    if frame.width <= limit && frame.height <= limit || !frame.is_valid() {
        return None;
    }
    let (width, height) = player::fit((frame.width, frame.height), Some((limit / 2, limit / 2)));
    let rgba = convert::to_rgba(frame, width, height);
    Some(VideoFrame {
        width,
        height,
        format: PixelFormat::Rgba8,
        planes: vec![Plane::packed(Samples::U8(Arc::new(rgba)), width * 4, height)],
        color: ColorInfo::default(),
        shown: Some(frame.shown_size()),
        ..frame.clone()
    })
}

/// Whether two frames are the same picture (the decoder handed the same one out again).
fn same_picture(a: &VideoFrame, b: &VideoFrame) -> bool {
    let same_samples = |a: &Samples, b: &Samples| match (a, b) {
        (Samples::U8(a), Samples::U8(b)) => Arc::ptr_eq(a, b),
        (Samples::U16(a), Samples::U16(b)) => Arc::ptr_eq(a, b),
        _ => false,
    };
    a.pts == b.pts
        && (a.width, a.height, a.format, a.color, a.shown) == (b.width, b.height, b.format, b.color, b.shown)
        && a.planes.len() == b.planes.len()
        && a.planes.iter().zip(&b.planes).all(|(a, b)| same_samples(&a.samples, &b.samples) && (a.offset, a.stride, a.width, a.height) == (b.offset, b.stride, b.width, b.height))
}

/// The preview's frame on the GPU, drawn with egui's wgpu renderer.
pub struct Display {
    render_state: egui_wgpu::RenderState,
    key: egui::Id,
    frame: Option<Arc<VideoFrame>>,
    /// The frame handed in, when `frame` is a smaller copy of it.
    original: Option<VideoFrame>,
    generation: u64,
}

impl Display {
    /// Sets up the pipelines in egui's renderer (once for every display). `None` when the
    /// device refuses them: the preview then stays with RGBA textures.
    pub fn new(render_state: &egui_wgpu::RenderState, key: egui::Id) -> Option<Self> {
        let mut renderer = render_state.renderer.write();
        if renderer.callback_resources.get::<Resources>().is_none() {
            let device = &render_state.device;
            let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let resources = Resources::new(device, render_state.target_format);
            if block_on(scope.pop()).is_some() {
                return None;
            }
            renderer.callback_resources.insert(resources);
        }
        drop(renderer);
        Some(Self { render_state: render_state.clone(), key, frame: None, original: None, generation: 0 })
    }

    /// Shows `frame` from the next paint on. False when it is the frame shown already (it
    /// is not sent up again).
    pub fn show(&mut self, frame: VideoFrame) -> bool {
        if self.original.as_ref().or(self.frame.as_deref()).is_some_and(|shown| same_picture(shown, &frame)) {
            return false;
        }
        let copy = shrunk(&frame, self.render_state.device.limits().max_texture_dimension_2d);
        (self.frame, self.original) = match copy {
            Some(copy) => (Some(Arc::new(copy)), Some(frame)),
            None => (Some(Arc::new(frame)), None),
        };
        self.generation += 1;
        true
    }

    /// The size the frame is meant to be shown at, in pixels.
    pub fn size(&self) -> Option<egui::Vec2> {
        self.frame.as_ref().map(|frame| {
            let (width, height) = frame.shown_size();
            egui::vec2(width as f32, height as f32)
        })
    }

    /// Draws the frame into `rect`.
    pub fn paint(&self, painter: &egui::Painter, rect: egui::Rect) {
        if let Some(frame) = &self.frame {
            painter.add(egui_wgpu::Callback::new_paint_callback(rect, Callback { key: (self.key, painter.ctx().viewport_id()), frame: frame.clone(), generation: self.generation, rect }));
        }
    }

    /// Lets the frame and its textures go.
    pub fn clear(&mut self) {
        self.frame = None;
        self.original = None;
        if let Some(resources) = self.render_state.renderer.write().callback_resources.get_mut::<Resources>() {
            resources.shown.retain(|(key, _), _| *key != self.key);
        }
    }

    /// Bytes of GPU memory the picture holds (planes and converted picture).
    pub fn memory(&self) -> u64 {
        let renderer = self.render_state.renderer.read();
        renderer.callback_resources.get::<Resources>().map_or(0, |resources| resources.shown.iter().filter(|((key, _), _)| *key == self.key).map(|(_, shown)| shown.converted.memory()).sum())
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Converts frames on the GPU without a window, reading the pictures back.
pub struct Offscreen {
    device: wgpu::Device,
    queue: wgpu::Queue,
    converter: Converter,
    converted: Converted,
    generation: u64,
    /// Dither deep and HDR sources (as the preview does); `None` decides per frame.
    pub dither: Option<bool>,
}

impl Offscreen {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("video"), source: wgpu::ShaderSource::Wgsl(shader_source().into()) });
        Self { device: device.clone(), queue: queue.clone(), converter: Converter::new(device, &module), converted: Converted::new(device), generation: 0, dither: None }
    }

    /// A headless device on the first adapter wgpu finds, if any.
    pub fn headless() -> Option<(Self, wgpu::AdapterInfo)> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends: wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY), ..wgpu::InstanceDescriptor::new_without_display_handle() });
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
        Some((Self::new(&device, &queue), adapter.get_info()))
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// Uploads `frame` and queues its conversion at `width`×`height`, without waiting.
    pub fn submit(&mut self, frame: &VideoFrame, width: u32, height: u32) -> Option<wgpu::SubmissionIndex> {
        let copy = shrunk(frame, self.device.limits().max_texture_dimension_2d);
        let frame = copy.as_ref().unwrap_or(frame);
        self.generation += 1;
        self.converted.upload(&self.device, &self.queue, &self.converter, frame, self.generation);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        if !self.converted.render(&self.device, &self.queue, &self.converter, &mut encoder, frame, self.generation, [width, height], self.dither) {
            return None;
        }
        Some(self.queue.submit([encoder.finish()]))
    }

    /// Uploads and converts `frame` at `width`×`height` and waits for the GPU. Returns the
    /// picture texture.
    pub fn draw(&mut self, frame: &VideoFrame, width: u32, height: u32) -> Option<&wgpu::Texture> {
        let index = self.submit(frame, width, height)?;
        self.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None }).ok()?;
        self.converted.picture.as_ref().map(|(texture, _)| texture)
    }

    /// `frame` as `width`×`height` RGBA, converted on the GPU.
    pub fn to_rgba(&mut self, frame: &VideoFrame, width: u32, height: u32) -> Option<Vec<u8>> {
        let texture = self.draw(frame, width, height)?.clone();
        read_back(&self.device, &self.queue, &texture)
    }

    /// Bytes of GPU memory held.
    pub fn memory(&self) -> u64 {
        self.converted.memory()
    }
}

/// The pixels of an RGBA8 texture.
pub fn read_back(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) -> Option<Vec<u8>> {
    let (width, height) = (texture.width(), texture.height());
    let row = width * 4;
    let padded = row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some("video_read_back"), size: u64::from(padded * height), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: None } },
        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
    let index = queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    let (sender, receiver) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = sender.send(result);
    });
    device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None }).ok()?;
    receiver.recv().ok()?.ok()?;
    let mapped = slice.get_mapped_range().ok()?;
    let mut pixels = Vec::with_capacity((row * height) as usize);
    for line in mapped.chunks(padded as usize) {
        pixels.extend_from_slice(&line[..row as usize]);
    }
    Some(pixels)
}

/// Runs a future to completion on this thread (wgpu's set-up futures resolve at once on
/// native backends).
pub(crate) fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Wake, Waker};
    struct Thread(std::thread::Thread);
    impl Wake for Thread {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Thread(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => std::thread::park(),
        }
    }
}
