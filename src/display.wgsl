// The video preview: decoded planes to gamma-encoded BT.709 RGBA at the size it is shown
// (`fs_convert`), then that picture into egui's pass pixel for pixel (`fs_blit`).
//
// `fs_convert` does what `media::video::convert::to_rgba` does on the CPU, with the same
// numbers (`media::video::color::Decoding`, filled in by `display.rs`): the same triangle
// filter as wide as the scale factor, on the samples as they are stored, then range,
// matrix and, for HDR, the BT.2390 tone curve. Names in braces are replaced with the
// constants of `media::video::color` when the pipeline is made.

struct Convert {
    // Width and height the filter maps from: luma (or RGB) and chroma, in samples.
    source: vec4<u32>,
    // Output width, height, flags (see below), taps at most per axis.
    output: vec4<u32>,
    // Channel of each component (Y or R, Cb or G, Cr or B) in its texture.
    channels: vec4<u32>,
    // Luma offset and scale, chroma offset and scale (sample → normalised).
    ranges: vec4<f32>,
    // R′ = Y′ + m.x Cr, G′ = Y′ − m.y Cb − m.z Cr, B′ = Y′ + m.w Cb.
    matrix: vec4<f32>,
    // Chroma siting (x, y) in chroma samples, then what YCgCo adds: R′ += z Cb, B′ += w Cr.
    siting: vec4<f32>,
};

const RGB: u32 = 1u;
const HDR: u32 = 2u;
const HLG: u32 = 4u;
const GAMUT: u32 = 8u;
const DITHER: u32 = 16u;

@group(0) @binding(0) var<uniform> params: Convert;
@group(0) @binding(1) var plane0: texture_2d<u32>;
@group(0) @binding(2) var plane1: texture_2d<u32>;
@group(0) @binding(3) var plane2: texture_2d<u32>;

// One triangle over the whole target.
@vertex
fn vs_full(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

// The source samples one output position takes, as `Taps::new` picks them.
struct Axis {
    start: i32,
    count: i32,
    centre: f32,
    // Zero: a single tap of weight one (nearest).
    radius: f32,
    norm: f32,
};

fn weight(index: i32, axis: Axis) -> f32 {
    if axis.radius == 0.0 {
        return 1.0;
    }
    return max(1.0 - abs(f32(index) - axis.centre) / axis.radius, 0.0);
}

fn axis(position: u32, inputs: u32, outputs: u32, offset: f32) -> Axis {
    let scale = f32(inputs) / f32(max(outputs, 1u));
    let radius = max(scale, 1.0);
    let centre = (f32(position) + 0.5) * scale - 0.5 + offset;
    let last = i32(inputs) - 1;
    let end = clamp(i32(floor(centre + radius)), 0, last);
    let start = min(max(i32(ceil(centre - radius)), 0), end);
    var result = Axis(start, min(end - start + 1, i32(params.output.w)), centre, radius, 1.0);
    var total = 0.0;
    for (var tap = 0; tap < result.count; tap++) {
        total += weight(start + tap, result);
    }
    if total <= 0.0 {
        return Axis(clamp(i32(round(centre)), 0, last), 1, centre, 0.0, 1.0);
    }
    result.norm = 1.0 / total;
    return result;
}

// The filtered sample value of one component at output pixel `at`.
fn filtered(plane: texture_2d<u32>, channel: u32, at: vec2<u32>, size: vec2<u32>, siting: vec2<f32>) -> f32 {
    let columns = axis(at.x, size.x, params.output.x, siting.x);
    let lines = axis(at.y, size.y, params.output.y, siting.y);
    let last = vec2<i32>(textureDimensions(plane)) - vec2<i32>(1);
    var sum = 0.0;
    for (var line = 0; line < lines.count; line++) {
        let y = min(lines.start + line, last.y);
        var row = 0.0;
        for (var column = 0; column < columns.count; column++) {
            let x = min(columns.start + column, last.x);
            row += weight(columns.start + column, columns) * f32(textureLoad(plane, vec2<i32>(x, y), 0)[channel]);
        }
        sum += weight(lines.start + line, lines) * row;
    }
    return sum * columns.norm * lines.norm;
}

fn pq_to_nits(signal: f32) -> f32 {
    let power = pow(clamp(signal, 0.0, 1.0), 1.0 / {PQ_M2});
    return 10000.0 * pow(max(power - {PQ_C1}, 0.0) / ({PQ_C2} - {PQ_C3} * power), 1.0 / {PQ_M1});
}

fn nits_to_pq(nits: f32) -> f32 {
    let power = pow(clamp(nits / 10000.0, 0.0, 1.0), {PQ_M1});
    return pow(({PQ_C1} + {PQ_C2} * power) / (1.0 + {PQ_C3} * power), {PQ_M2});
}

fn hlg_to_scene(signal: f32) -> f32 {
    let value = clamp(signal, 0.0, 1.0);
    if value <= 0.5 {
        return value * value / 3.0;
    }
    return (exp((value - {HLG_C}) / {HLG_A}) + {HLG_B}) / 12.0;
}

// BT.2390 EETF from the mastering peak to SDR white, in cd/m² (`color::tone_curve`).
fn tone_curve(nits: f32) -> f32 {
    let e = min(nits_to_pq(nits) / {TONE_SOURCE}, 1.0);
    if e <= {TONE_KNEE} {
        return nits;
    }
    let t = (e - {TONE_KNEE}) / (1.0 - {TONE_KNEE});
    let t2 = t * t;
    let t3 = t2 * t;
    let mapped = (2.0 * t3 - 3.0 * t2 + 1.0) * {TONE_KNEE} + (t3 - 2.0 * t2 + t) * (1.0 - {TONE_KNEE}) + (-2.0 * t3 + 3.0 * t2) * {TONE_TARGET};
    return pq_to_nits(mapped * {TONE_SOURCE});
}

// HDR R′G′B′ to gamma-encoded BT.709 (`color::Tone::apply`).
fn tone(rgb: vec3<f32>, flags: u32) -> vec3<f32> {
    var light: vec3<f32>;
    if (flags & HLG) != 0u {
        let scene = vec3<f32>(hlg_to_scene(rgb.r), hlg_to_scene(rgb.g), hlg_to_scene(rgb.b));
        let luminance = dot(scene, vec3<f32>({LUMA_R}, {LUMA_G}, {LUMA_B}));
        light = scene * ({HDR_PEAK} * pow(max(luminance, 0.0), {HLG_GAMMA} - 1.0));
    } else {
        light = vec3<f32>(pq_to_nits(rgb.r), pq_to_nits(rgb.g), pq_to_nits(rgb.b));
    }
    let brightest = max(light.r, max(light.g, light.b));
    var gain = 0.0;
    if brightest > 0.0 {
        gain = tone_curve(brightest) / brightest / {SDR_WHITE};
    }
    light *= gain;
    if (flags & GAMUT) != 0u {
        light = vec3<f32>(
            dot(light, vec3<f32>({GAMUT_00}, {GAMUT_01}, {GAMUT_02})),
            dot(light, vec3<f32>({GAMUT_10}, {GAMUT_11}, {GAMUT_12})),
            dot(light, vec3<f32>({GAMUT_20}, {GAMUT_21}, {GAMUT_22})),
        );
    }
    return pow(clamp(light, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / {DISPLAY_GAMMA}));
}

@fragment
fn fs_convert(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<u32>(position.xy);
    let flags = params.output.z;
    let rgb_planes = (flags & RGB) != 0u;
    let luma_size = params.source.xy;
    var chroma_size = params.source.zw;
    var siting = params.siting.xy;
    if rgb_planes {
        chroma_size = luma_size;
        siting = vec2<f32>(0.0);
    }
    let c0 = filtered(plane0, params.channels.x, at, luma_size, vec2<f32>(0.0));
    let c1 = filtered(plane1, params.channels.y, at, chroma_size, siting);
    let c2 = filtered(plane2, params.channels.z, at, chroma_size, siting);
    let ranges = params.ranges;
    var rgb: vec3<f32>;
    if rgb_planes {
        rgb = (vec3<f32>(c0, c1, c2) - ranges.x) * ranges.y;
    } else {
        let y = (c0 - ranges.x) * ranges.y;
        let cb = (c1 - ranges.z) * ranges.w;
        let cr = (c2 - ranges.z) * ranges.w;
        let m = params.matrix;
        let cross = params.siting.zw;
        rgb = vec3<f32>(y + cross.x * cb + m.x * cr, y - m.y * cb - m.z * cr, y + m.w * cb + cross.y * cr);
    }
    if (flags & HDR) != 0u {
        rgb = tone(rgb, flags);
    }
    rgb = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    if (flags & DITHER) != 0u {
        // Interleaved gradient noise, half a step either way: deep sources keep their
        // smoothness in 8 bits instead of banding.
        let noise = fract(52.9829189 * fract(dot(position.xy, vec2<f32>(0.06711056, 0.00583715))));
        rgb += (noise - 0.5) / 255.0;
    }
    return vec4<f32>(rgb, 1.0);
}

struct Blit {
    // Where the picture's top left pixel is on the target, and its size.
    origin: vec4<i32>,
};

@group(0) @binding(4) var<uniform> blit: Blit;
@group(0) @binding(5) var picture: texture_2d<f32>;

fn shown(position: vec4<f32>) -> vec4<f32> {
    let at = vec2<i32>(floor(position.xy)) - blit.origin.xy;
    if any(at < vec2<i32>(0)) || any(at >= blit.origin.zw) {
        discard;
    }
    return vec4<f32>(textureLoad(picture, at, 0).rgb, 1.0);
}

// The target keeps gamma-encoded values (what egui prefers).
@fragment
fn fs_blit_gamma(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return shown(position);
}

// The target encodes to sRGB itself: hand it linear values.
@fragment
fn fs_blit_linear(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let color = shown(position);
    let low = color.rgb / 12.92;
    let high = pow((color.rgb + 0.055) / 1.055, vec3<f32>(2.4));
    return vec4<f32>(select(high, low, color.rgb <= vec3<f32>(0.04045)), 1.0);
}
