// Bloom, tilt depth of field, tonemapping and the crisp HUD drawn last.

struct Post {
    lens: vec4<f32>,  // near, far, focus distance, aperture
    grade: vec4<f32>, // exposure, saturation, bloom, 1 if the target needs sRGB encoding
    size: vec4<f32>,  // output width and height
};

@group(0) @binding(0) var<uniform> post: Post;
@group(0) @binding(1) var smooth_sampler: sampler;
@group(0) @binding(2) var source: texture_2d<f32>;
@group(0) @binding(3) var blurred: texture_2d<f32>;
@group(0) @binding(4) var bloom: texture_2d<f32>;
@group(0) @binding(5) var depth_map: texture_depth_2d;

struct ScreenOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_screen(@builtin(vertex_index) i: u32) -> ScreenOut {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return ScreenOut(vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0), uv);
}

fn box4(uv: vec2<f32>, spread: f32) -> vec3<f32> {
    let o = spread / vec2<f32>(textureDimensions(source));
    return (textureSampleLevel(source, smooth_sampler, uv + o, 0.0).rgb
        + textureSampleLevel(source, smooth_sampler, uv - o, 0.0).rgb
        + textureSampleLevel(source, smooth_sampler, uv + vec2<f32>(o.x, -o.y), 0.0).rgb
        + textureSampleLevel(source, smooth_sampler, uv + vec2<f32>(-o.x, o.y), 0.0).rgb) * 0.25;
}

// First bloom step: keeps only what is brighter than white, and caps it so one pixel cannot flash the screen.
@fragment
fn fs_bright(in: ScreenOut) -> @location(0) vec4<f32> {
    let c = min(box4(in.uv, 1.0), vec3<f32>(12.0));
    let peak = max(c.r, max(c.g, c.b));
    return vec4<f32>(c * smoothstep(0.7, 1.6, peak), 1.0);
}

@fragment
fn fs_down(in: ScreenOut) -> @location(0) vec4<f32> {
    return vec4<f32>(box4(in.uv, 1.0), 1.0);
}

@fragment
fn fs_up(in: ScreenOut) -> @location(0) vec4<f32> {
    let wide = box4(in.uv, 1.0);
    return vec4<f32>((wide + textureSampleLevel(source, smooth_sampler, in.uv, 0.0).rgb) * 0.5, 1.0);
}

fn linear_depth(uv: vec2<f32>) -> f32 {
    let size = vec2<f32>(textureDimensions(depth_map));
    let d = textureLoad(depth_map, vec2<i32>(clamp(uv * size, vec2<f32>(0.0), size - 1.0)), 0);
    return post.lens.x * post.lens.y / (post.lens.y - d * (post.lens.y - post.lens.x));
}

// How far out of focus a point is, from 0 (sharp) to 1.
fn blur_amount(uv: vec2<f32>) -> f32 {
    let off = abs(min(linear_depth(uv), post.lens.z * 3.0) - post.lens.z);
    return saturate((off - 2.2) / 9.0 * post.lens.w * 1.6);
}

@fragment
fn fs_defocus(in: ScreenOut) -> @location(0) vec4<f32> {
    return vec4<f32>(min(box4(in.uv, 1.0), vec3<f32>(8.0)), blur_amount(in.uv));
}

// Weighs samples by their own blur, so sharp things do not smear into the background.
fn lens_blur(uv: vec2<f32>, axis: vec2<f32>) -> vec4<f32> {
    let centre = textureSampleLevel(source, smooth_sampler, uv, 0.0);
    let radius = centre.a * 0.011;
    var sum = vec4<f32>(centre.rgb, centre.a) * 0.2;
    var total = 0.2;
    for (var i = -6; i <= 6; i++) {
        let at = uv + axis * radius * f32(i) / 6.0;
        let s = textureSampleLevel(source, smooth_sampler, at, 0.0);
        let weight = (s.a + 0.02) * exp(-f32(i * i) / 18.0);
        sum += s * weight;
        total += weight;
    }
    return sum / total;
}

@fragment
fn fs_blur_x(in: ScreenOut) -> @location(0) vec4<f32> {
    return lens_blur(in.uv, vec2<f32>(post.size.y / post.size.x, 0.0));
}

@fragment
fn fs_blur_y(in: ScreenOut) -> @location(0) vec4<f32> {
    return lens_blur(in.uv, vec2<f32>(0.0, 1.0));
}

fn filmic(x: vec3<f32>) -> vec3<f32> {
    return saturate((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14));
}

fn encode(color: vec3<f32>) -> vec3<f32> {
    let srgb = select(1.055 * pow(color, vec3<f32>(1.0 / 2.4)) - 0.055, color * 12.92, color <= vec3<f32>(0.0031308));
    return select(color, srgb, post.grade.w > 0.5);
}

@fragment
fn fs_composite(in: ScreenOut) -> @location(0) vec4<f32> {
    let sharp = textureSampleLevel(source, smooth_sampler, in.uv, 0.0).rgb;
    let soft = textureSampleLevel(blurred, smooth_sampler, in.uv, 0.0).rgb;
    var color = mix(sharp, soft, smoothstep(0.04, 0.35, blur_amount(in.uv)));
    color += textureSampleLevel(bloom, smooth_sampler, in.uv, 0.0).rgb * post.grade.z;

    color = filmic(color * post.grade.x);
    let luma = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    color = max(mix(vec3<f32>(luma), color, post.grade.y), vec3<f32>(0.0));
    let edge = in.uv - 0.5;
    color *= 1.0 - dot(edge, edge) * 0.55;
    return vec4<f32>(encode(color), 1.0);
}

struct HudIn {
    @location(0) position: vec2<f32>, // pixels from the top left
    @location(1) uv: vec2<f32>,       // negative for a plain rectangle, except in pictures
    @location(2) color: vec4<f32>,
};

struct HudOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs_hud(in: HudIn) -> HudOut {
    let ndc = in.position / post.size.xy * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
    return HudOut(vec4<f32>(ndc, 0.0, 1.0), in.uv, in.color);
}

@fragment
fn fs_hud(in: HudOut) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(source));
    let glyph = textureLoad(source, vec2<i32>(clamp(in.uv * size, vec2<f32>(0.0), size - 1.0)), 0).r;
    let coverage = select(glyph, 1.0, in.uv.x < 0.0);
    return vec4<f32>(encode(in.color.rgb), in.color.a * coverage);
}

@fragment
fn fs_picture(in: HudOut) -> @location(0) vec4<f32> {
    let color = textureSample(source, smooth_sampler, crisp_uv(in.uv, vec2<f32>(textureDimensions(source)))) * in.color;
    return vec4<f32>(encode(color.rgb), color.a);
}
