// Forward shading for meshes and cards, plus the shadow and water passes.

struct Scene {
    view_proj: mat4x4<f32>,
    light_view_proj: mat4x4<f32>,
    camera: vec4<f32>,      // xyz: eye, w: elapsed seconds
    sun: vec4<f32>,         // xyz: direction towards the sun, w: intensity
    sun_color: vec4<f32>,   // w: number of point lights
    ambient: vec4<f32>,     // w: fragments below this height are dropped (mirror pass)
    haze: vec4<f32>,        // rgb, density per metre
    fow_bounds: vec4<f32>,  // min x, min z, max x, max z
    viewport: vec4<f32>,    // width, height
    light_pos: array<vec4<f32>, 16>,   // xyz, radius
    light_color: array<vec4<f32>, 16>, // rgb, intensity
};

@group(0) @binding(0) var<uniform> scene: Scene;
@group(0) @binding(1) var shadow_map: texture_depth_2d;
@group(0) @binding(2) var shadow_sampler: sampler_comparison;
@group(0) @binding(3) var fow_map: texture_2d<f32>;
@group(0) @binding(4) var smooth_sampler: sampler;
@group(0) @binding(5) var reflection_map: texture_2d<f32>;

@group(1) @binding(0) var albedo_map: texture_2d<f32>;
@group(1) @binding(1) var normal_map: texture_2d<f32>;
@group(1) @binding(2) var emissive_map: texture_2d<f32>;
@group(1) @binding(3) var tile_sampler: sampler;

const CARD: u32 = 1u;
const HAS_EMISSIVE_MAP: u32 = 2u;
const NO_SHADOW: u32 = 4u;

struct VertexIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) emissive: f32,
    @location(5) m0: vec4<f32>,
    @location(6) m1: vec4<f32>,
    @location(7) m2: vec4<f32>,
    @location(8) m3: vec4<f32>,
    @location(9) tint: vec4<f32>,
    @location(10) uv_rect: vec4<f32>,
    @location(11) params: vec4<f32>, // emissive strength, glow, sway, flags
};

struct VertexOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) @interpolate(flat) uv_rect: vec4<f32>,
    @location(5) @interpolate(flat) flags: u32,
    @location(6) emissive: vec2<f32>, // from the palette, from the material
};

fn place(in: VertexIn) -> vec3<f32> {
    var world = (mat4x4<f32>(in.m0, in.m1, in.m2, in.m3) * vec4<f32>(in.position, 1.0)).xyz;
    let t = scene.camera.w;
    let gust = sin(t * 1.3 + in.m3.x * 0.7 + in.m3.z * 0.5) + 0.4 * sin(t * 3.1 + in.m3.x * 1.9);
    // Only the top of the card moves; the roots stay put.
    world.x += gust * in.params.z * in.position.y * in.position.y;
    return world;
}

@vertex
fn vs_scene(in: VertexIn) -> VertexOut {
    var out: VertexOut;
    out.world = place(in);
    out.clip = scene.view_proj * vec4<f32>(out.world, 1.0);
    out.normal = normalize((mat4x4<f32>(in.m0, in.m1, in.m2, in.m3) * vec4<f32>(in.normal, 0.0)).xyz);
    out.uv = mix(in.uv_rect.xy, in.uv_rect.zw, in.uv);
    out.color = in.color * in.tint;
    out.uv_rect = in.uv_rect;
    out.flags = u32(in.params.w);
    out.emissive = vec2<f32>(in.emissive * in.params.y, in.params.x);
    // The same paper is dull while its flame is out.
    if in.emissive > 0.0 {
        out.color = vec4<f32>(out.color.rgb * mix(0.18, 1.0, clamp(in.params.y, 0.0, 1.0)), out.color.a);
    }
    return out;
}

struct ShadowOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) card: u32,
};

@vertex
fn vs_shadow(in: VertexIn) -> ShadowOut {
    var out: ShadowOut;
    out.clip = scene.light_view_proj * vec4<f32>(place(in), 1.0);
    out.uv = mix(in.uv_rect.xy, in.uv_rect.zw, in.uv);
    out.card = u32(in.params.w) & CARD;
    return out;
}

@fragment
fn fs_shadow(in: ShadowOut) {
    let alpha = textureSampleLevel(albedo_map, tile_sampler, in.uv, 0.0).a;
    if (in.card != 0u && alpha < 0.5) { discard; }
}

// Pixel-art filtering: flat inside each texel, one screen pixel of blending at its edges.
fn crisp_uv(uv: vec2<f32>, size: vec2<f32>) -> vec2<f32> {
    let texel = uv * size;
    let seam = floor(texel + 0.5);
    let width = max(fwidth(texel), vec2<f32>(0.0001));
    return (seam + clamp((texel - seam) / width, vec2<f32>(-0.5), vec2<f32>(0.5))) / size;
}

fn sprite_uv(in: VertexOut) -> vec2<f32> {
    let size = vec2<f32>(textureDimensions(albedo_map));
    let uv = crisp_uv(in.uv, size);
    if ((in.flags & CARD) == 0u) { return uv; }
    // Keep the filter from reaching into the neighbouring animation frame.
    let low = min(in.uv_rect.xy, in.uv_rect.zw) + 0.5 / size;
    let high = max(in.uv_rect.xy, in.uv_rect.zw) - 0.5 / size;
    return clamp(uv, low, high);
}

fn sample_albedo(uv: vec2<f32>) -> vec4<f32> {
    let c = textureSample(albedo_map, tile_sampler, uv);
    // Undo the darkening from blending with fully transparent neighbours.
    return vec4<f32>(c.rgb / max(c.a, 0.001), c.a);
}

// Tangent frame from screen derivatives, so mirrored sprites get mirrored normals for free.
fn mapped_normal(n: vec3<f32>, world: vec3<f32>, raw_uv: vec2<f32>, uv: vec2<f32>) -> vec3<f32> {
    let dp1 = dpdx(world);
    let dp2 = dpdy(world);
    let duv1 = dpdx(raw_uv);
    let duv2 = dpdy(raw_uv);
    let a = cross(dp2, n);
    let b = cross(n, dp1);
    let t = a * duv1.x + b * duv2.x;
    let v = -(a * duv1.y + b * duv2.y);
    let m = textureSample(normal_map, tile_sampler, uv).xyz * 2.0 - 1.0;
    let longest = max(dot(t, t), dot(v, v));
    if (longest < 1e-12) { return n; }
    let scale = inverseSqrt(longest);
    return normalize(t * scale * m.x + v * scale * m.y + n * m.z);
}

fn shadow(world: vec3<f32>) -> f32 {
    let p = scene.light_view_proj * vec4<f32>(world, 1.0);
    let uv = p.xy * vec2<f32>(0.5, -0.5) + 0.5;
    var lit = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let offset = vec2<f32>(f32(x), f32(y)) * 1.2 / 2048.0;
            lit += textureSampleCompareLevel(shadow_map, shadow_sampler, uv + offset, p.z - 0.0012);
        }
    }
    let inside = all(uv > vec2<f32>(0.0)) && all(uv < vec2<f32>(1.0)) && p.z < 1.0;
    return select(1.0, lit / 9.0, inside);
}

fn light_level(i: u32, world: vec3<f32>) -> f32 {
    let light = scene.light_pos[i];
    let d = distance(light.xyz, world) / max(light.w, 0.001);
    let falloff = saturate(1.0 - d * d);
    let t = scene.camera.w;
    let flicker = 1.0 + 0.05 * sin(t * 9.0 + light.x * 5.0) + 0.03 * sin(t * 23.0 + light.z * 7.0);
    return falloff * falloff * flicker * scene.light_color[i].w;
}

fn fog_of_war(world: vec3<f32>) -> f32 {
    let uv = (world.xz - scene.fow_bounds.xy) / (scene.fow_bounds.zw - scene.fow_bounds.xy);
    let seen = textureSampleLevel(fow_map, smooth_sampler, uv, 0.0).r;
    let inside = all(uv >= vec2<f32>(0.0)) && all(uv <= vec2<f32>(1.0));
    return select(1.0, mix(0.12, 1.0, seen), inside);
}

fn with_haze(color: vec3<f32>, world: vec3<f32>) -> vec3<f32> {
    let amount = 1.0 - exp(-scene.haze.w * distance(scene.camera.xyz, world));
    return mix(color, scene.haze.rgb, amount);
}

// Ordered dithering, used to fade things without sorting them.
fn dither(at: vec2<f32>) -> f32 {
    let p = vec2<u32>(at) % 4u;
    var bayer = array<f32, 16>(0.0, 8.0, 2.0, 10.0, 12.0, 4.0, 14.0, 6.0, 3.0, 11.0, 1.0, 9.0, 15.0, 7.0, 13.0, 5.0);
    return (bayer[p.y * 4u + p.x] + 0.5) / 16.0;
}

@fragment
fn fs_scene(in: VertexOut) -> @location(0) vec4<f32> {
    let card = (in.flags & CARD) != 0u;
    let uv = sprite_uv(in);
    let texel = sample_albedo(uv);
    let geometric = normalize(in.normal);
    let n = mapped_normal(geometric, in.world, in.uv, uv);
    let mask = textureSample(emissive_map, tile_sampler, uv).rgb;
    if (in.world.y < scene.ambient.w || in.color.a < dither(in.clip.xy)) { discard; }
    if (card && texel.a < 0.5) { discard; }

    let albedo = texel.rgb * in.color.rgb;
    // Cards wrap light around, or a lantern behind a character would leave it black.
    let wrap = select(0.0, 0.5, card);
    let to_sun = scene.sun.xyz;
    // A card would shadow itself, so it asks about a point just in front of it.
    let shadow_at = in.world + select(geometric * 0.04, to_sun * 0.9, card);
    let shade = select(shadow(shadow_at), 1.0, (in.flags & NO_SHADOW) != 0u);
    let sun = saturate((dot(n, to_sun) + wrap) / (1.0 + wrap)) * scene.sun.w * shade;

    let sky = 0.75 + 0.25 * n.y;
    var light = scene.ambient.rgb * sky + scene.sun_color.rgb * sun;
    for (var i = 0u; i < u32(scene.sun_color.w); i++) {
        let toward = normalize(scene.light_pos[i].xyz - in.world);
        let facing = saturate((dot(n, toward) + wrap) / (1.0 + wrap));
        light += scene.light_color[i].rgb * light_level(i, in.world) * mix(facing, 1.0, 0.12);
    }

    let luma = dot(texel.rgb, vec3<f32>(0.3, 0.59, 0.11));
    let own_glow = select(albedo * smoothstep(0.35, 0.9, luma), mask, (in.flags & HAS_EMISSIVE_MAP) != 0u);
    let emission = albedo * in.emissive.x + own_glow * in.emissive.y;
    let lit = albedo * light * fog_of_war(in.world) + emission;
    return vec4<f32>(with_haze(lit, in.world), 1.0);
}

// Glowing, see-through effects: orbs, slashes, sparks.
@fragment
fn fs_glow(in: VertexOut) -> @location(0) vec4<f32> {
    let texel = sample_albedo(sprite_uv(in));
    if (in.world.y < scene.ambient.w) { discard; }
    let color = texel.rgb * in.color.rgb * (1.0 + in.emissive.y);
    return vec4<f32>(with_haze(color, in.world), texel.a * in.color.a);
}

@fragment
fn fs_water(in: VertexOut) -> @location(0) vec4<f32> {
    let t = scene.camera.w;
    let p = in.world.xz;
    let slope = vec2<f32>(
        cos(p.x * 2.1 + t * 0.9) * 0.5 + cos(p.x * 1.3 + p.y * 3.4 - t * 1.4) * 0.5,
        cos(p.y * 2.7 - t * 0.8) * 0.5 + cos(p.x * 3.1 - p.y * 1.2 + t * 1.1) * 0.5,
    );
    let n = normalize(vec3<f32>(slope.x * 0.045, 1.0, slope.y * 0.045));
    let view = normalize(scene.camera.xyz - in.world);
    let screen = in.clip.xy / scene.viewport.xy;
    // The mirror pass is drawn with the same screen layout, so the reflection is right behind the surface.
    let mirrored = textureSampleLevel(reflection_map, smooth_sampler, screen + slope * vec2<f32>(0.006, 0.009), 0.0).rgb;
    let fresnel = 0.3 + 0.7 * pow(1.0 - saturate(dot(n, view)), 3.0);

    var glint = scene.sun_color.rgb * scene.sun.w * pow(saturate(dot(n, normalize(scene.sun.xyz + view))), 220.0);
    var light = scene.ambient.rgb;
    for (var i = 0u; i < u32(scene.sun_color.w); i++) {
        let toward = normalize(scene.light_pos[i].xyz - in.world);
        let level = light_level(i, in.world);
        light += scene.light_color[i].rgb * level * 0.3;
        glint += scene.light_color[i].rgb * level * pow(saturate(dot(n, normalize(toward + view))), 160.0);
    }
    let body = in.color.rgb * light;
    let color = mix(body, mirrored, fresnel) + glint;
    return vec4<f32>(with_haze(color, in.world), mix(in.color.a, 1.0, fresnel));
}
