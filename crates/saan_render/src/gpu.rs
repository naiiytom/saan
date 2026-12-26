//! The `wgpu` side of the Render Loom: retained meshes and textures, and the passes that draw a [`RenderFrame`].

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use saan_asset::{AssetStore, RgbaTexture};
use saan_core::CameraProjection;
use wgpu::util::DeviceExt;

use crate::draw::{build_geometry, DrawList, GeometryKey, Instance, MaterialKey, MeshVertex};
use crate::hud::{self, HudVertex};
use crate::RenderFrame;

// The shared part comes last, so that errors name the right line.
const SCENE_WGSL: &str = concat!(include_str!("shaders/scene.wgsl"), include_str!("shaders/crisp.wgsl"));
const POST_WGSL: &str = concat!(include_str!("shaders/post.wgsl"), include_str!("shaders/crisp.wgsl"));

const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SHADOW_SIZE: u32 = 2048;
/// Half the width of the square area that receives sun shadows, in metres.
const SHADOW_REACH: f32 = 19.0;
pub const MAX_LIGHTS: usize = 16;
const BLOOM_LEVELS: usize = 5;
const FOW_SIZE: u32 = 64;
/// Meshes unused for this many frames are dropped; chipping leaves an outdated mesh behind each time.
const KEEP_MESH_FRAMES: u64 = 300;

/// Uniform buffer layout matching `Scene` in `scene.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct SceneUniforms {
    pub view_proj: [[f32; 4]; 4],
    pub light_view_proj: [[f32; 4]; 4],
    pub camera: [f32; 4],
    pub sun: [f32; 4],
    pub sun_color: [f32; 4],
    pub ambient: [f32; 4],
    pub haze: [f32; 4],
    pub fow_bounds: [f32; 4],
    pub viewport: [f32; 4],
    pub light_pos: [[f32; 4]; MAX_LIGHTS],
    pub light_color: [[f32; 4]; MAX_LIGHTS],
}

/// Uniform buffer layout matching `Post` in `post.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct PostUniforms {
    lens: [f32; 4],
    grade: [f32; 4],
    size: [f32; 4],
}

impl SceneUniforms {
    pub fn from_frame(frame: &RenderFrame, elapsed: f32, size: [u32; 2]) -> Self {
        let mood = &frame.mood;
        let sun_delta = frame.inspector.as_ref().map_or(0.0, |i| i.sun_intensity_delta);
        let to_sun = -mood.sun_direction.normalize_or(Vec3::NEG_Y);
        let up = if to_sun.y.abs() > 0.99 { Vec3::X } else { Vec3::Y };

        // Follow the camera in whole shadow texels, or shadow edges would crawl while walking.
        let texel = SHADOW_REACH * 2.0 / SHADOW_SIZE as f32;
        let to_light = Mat4::look_at_rh(Vec3::ZERO, -to_sun, up);
        let centre = to_light.transform_point3(frame.camera.target);
        let centre = Vec3::new((centre.x / texel).round() * texel, (centre.y / texel).round() * texel, centre.z);
        let light_proj = Mat4::orthographic_rh(
            centre.x - SHADOW_REACH,
            centre.x + SHADOW_REACH,
            centre.y - SHADOW_REACH,
            centre.y + SHADOW_REACH,
            -centre.z - 40.0,
            -centre.z + 40.0,
        );

        // The shader holds a fixed number of lights: keep those nearest the camera focus.
        let focus = frame.camera.target;
        let mut nearest: Vec<_> = frame.lighting.point_lights.iter().collect();
        nearest.sort_by(|a, b| a.0.distance_squared(focus).total_cmp(&b.0.distance_squared(focus)));
        nearest.truncate(MAX_LIGHTS);
        let mut light_pos = [[0.0; 4]; MAX_LIGHTS];
        let mut light_color = [[0.0; 4]; MAX_LIGHTS];
        for (i, (pos, light)) in nearest.iter().enumerate() {
            light_pos[i] = pos.extend(light.radius).to_array();
            light_color[i] = light.color.extend(light.intensity).to_array();
        }

        let aspect = size[0] as f32 / size[1].max(1) as f32;
        let view_proj = shaken_view_projection(frame, elapsed, aspect);
        // An all-zero area holds no points, so scenes without fog of war are fully visible.
        let fow = frame.fog_of_war.as_ref();
        let fow_bounds =
            fow.map_or([0.0; 4], |f| [f.world_min.x, f.world_min.y, f.world_max.x, f.world_max.y]);

        Self {
            view_proj: view_proj.to_cols_array_2d(),
            light_view_proj: (light_proj * to_light).to_cols_array_2d(),
            camera: frame.camera.eye.extend(elapsed).to_array(),
            sun: to_sun.extend((mood.sun_intensity + sun_delta).max(0.0)).to_array(),
            sun_color: mood.sun_color.extend(nearest.len() as f32).to_array(),
            ambient: mood.ambient.extend(-1.0e9).to_array(),
            haze: mood.haze_color.extend(mood.haze_density).to_array(),
            fow_bounds,
            viewport: [size[0] as f32, size[1] as f32, 0.0, 0.0],
            light_pos,
            light_color,
        }
    }

    /// The same scene seen in a horizontal mirror at height `level`.
    fn mirrored(&self, level: f32) -> Self {
        let flip = Mat4::from_translation(Vec3::Y * 2.0 * level) * Mat4::from_scale(Vec3::new(1.0, -1.0, 1.0));
        let mut out = *self;
        out.view_proj = (Mat4::from_cols_array_2d(&self.view_proj) * flip).to_cols_array_2d();
        // The pond's rim touches the surface, so clip a hair above it.
        out.ambient[3] = level + 0.01;
        out
    }
}

fn shaken_view_projection(frame: &RenderFrame, elapsed: f32, aspect: f32) -> Mat4 {
    let mut camera = frame.camera;
    camera.aspect_ratio = aspect;
    let wobble = Vec3::new((elapsed * 61.0).sin(), (elapsed * 47.0).sin(), 0.0) * frame.shake;
    camera.eye += wobble;
    camera.target += wobble;
    camera.view_projection_matrix()
}

impl PostUniforms {
    fn from_frame(frame: &RenderFrame, size: [u32; 2], encode_srgb: bool) -> Self {
        let (focus_delta, blur_delta) =
            frame.inspector.as_ref().map_or((0.0, 0.0), |i| (i.focus_distance_delta, i.aperture_blur_delta));
        let (focus, aperture) = match frame.camera.projection {
            CameraProjection::DioramaTilt { focus_distance, aperture_blur, .. } => (focus_distance, aperture_blur),
            _ => (frame.camera.eye.distance(frame.camera.target), 0.0),
        };
        let mood = &frame.mood;
        Self {
            lens: [
                frame.camera.near,
                frame.camera.far,
                (focus + focus_delta).max(1.0),
                (aperture + blur_delta).clamp(0.0, 2.0),
            ],
            grade: [mood.exposure, mood.saturation, mood.bloom, f32::from(u8::from(encode_srgb))],
            size: [size[0] as f32, size[1] as f32, 0.0, 0.0],
        }
    }
}

struct Mesh {
    vertices: wgpu::Buffer,
    count: u32,
    last_used: u64,
}

struct Texture {
    view: wgpu::TextureView,
    version: u64,
}

/// Images whose size follows the output.
struct Targets {
    size: [u32; 2],
    hdr: wgpu::TextureView,
    depth: wgpu::TextureView,
    reflection: wgpu::TextureView,
    reflection_depth: wgpu::TextureView,
    defocus: [wgpu::TextureView; 2],
    bloom: Vec<wgpu::TextureView>,
    /// Bind groups for each post step, in the order they run.
    bright: wgpu::BindGroup,
    down: Vec<wgpu::BindGroup>,
    up: Vec<wgpu::BindGroup>,
    defocus_in: wgpu::BindGroup,
    blur: [wgpu::BindGroup; 2],
    composite: wgpu::BindGroup,
    scene_group: wgpu::BindGroup,
}

struct Pipelines {
    shadow: wgpu::RenderPipeline,
    scene: wgpu::RenderPipeline,
    glow: wgpu::RenderPipeline,
    water: wgpu::RenderPipeline,
    bright: wgpu::RenderPipeline,
    down: wgpu::RenderPipeline,
    up: wgpu::RenderPipeline,
    defocus: wgpu::RenderPipeline,
    blur_x: wgpu::RenderPipeline,
    blur_y: wgpu::RenderPipeline,
    composite: wgpu::RenderPipeline,
    hud: wgpu::RenderPipeline,
    picture: wgpu::RenderPipeline,
}

/// Draws [`RenderFrame`]s into any texture view.
pub struct SceneRenderer {
    pub device: Arc<wgpu::Device>,
    pub queue: Arc<wgpu::Queue>,
    encode_srgb: bool,
    pipelines: Pipelines,
    scene_layout: wgpu::BindGroupLayout,
    material_layout: wgpu::BindGroupLayout,
    post_layout: wgpu::BindGroupLayout,
    scene_uniforms: wgpu::Buffer,
    mirror_uniforms: wgpu::Buffer,
    post_uniforms: wgpu::Buffer,
    shadow_group: wgpu::BindGroup,
    mirror_group: wgpu::BindGroup,
    hud_group: wgpu::BindGroup,
    shadow_map: wgpu::TextureView,
    fow_texture: wgpu::Texture,
    fow_view: wgpu::TextureView,
    shadow_sampler: wgpu::Sampler,
    smooth_sampler: wgpu::Sampler,
    tile_sampler: wgpu::Sampler,
    white: wgpu::TextureView,
    flat_normal: wgpu::TextureView,
    black: wgpu::TextureView,
    targets: Option<Targets>,
    meshes: BTreeMap<GeometryKey, Mesh>,
    textures: HashMap<String, Texture>,
    materials: BTreeMap<MaterialKey, ([u64; 3], wgpu::BindGroup)>,
    frame_number: u64,
}

struct Batch {
    geometry: GeometryKey,
    material: MaterialKey,
    instances: Range<u32>,
}

impl SceneRenderer {
    pub fn new(device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>, target_format: wgpu::TextureFormat) -> Self {
        let scene_shader = shader(&device, "scene", SCENE_WGSL);
        let post_shader = shader(&device, "post", POST_WGSL);

        let scene_layout = layout(
            &device,
            "scene",
            &[
                uniform_entry(),
                depth_entry(),
                sampler_entry(wgpu::SamplerBindingType::Comparison),
                texture_entry(),
                sampler_entry(wgpu::SamplerBindingType::Filtering),
                texture_entry(),
            ],
        );
        let material_layout = layout(
            &device,
            "material",
            &[texture_entry(), texture_entry(), texture_entry(), sampler_entry(wgpu::SamplerBindingType::Filtering)],
        );
        let post_layout = layout(
            &device,
            "post",
            &[
                uniform_entry(),
                sampler_entry(wgpu::SamplerBindingType::Filtering),
                texture_entry(),
                texture_entry(),
                texture_entry(),
                depth_entry(),
            ],
        );

        let make = |spec: PipelineSpec| spec.build(&device);
        let scene_groups = [&scene_layout, &material_layout];
        let forward = PipelineSpec {
            shader: &scene_shader,
            groups: &scene_groups,
            vertex: "vs_scene",
            fragment: "fs_scene",
            buffers: &[mesh_vertex_layout(), instance_layout()],
            target: Some(HDR),
            blend: None,
            depth: Some((true, wgpu::DepthBiasState::default())),
        };
        let post_groups = [&post_layout];
        let screen = PipelineSpec {
            shader: &post_shader,
            groups: &post_groups,
            vertex: "vs_screen",
            fragment: "fs_down",
            buffers: &[],
            target: Some(HDR),
            blend: None,
            depth: None,
        };
        let see_through = Some((false, wgpu::DepthBiasState::default()));
        let shadow_bias = wgpu::DepthBiasState { constant: 2, slope_scale: 2.0, clamp: 0.0 };
        let additive = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        };
        let additive = wgpu::BlendState { color: additive, alpha: additive };
        let alpha = Some(wgpu::BlendState::ALPHA_BLENDING);
        let hud_buffers = [hud_vertex_layout()];
        let hud = PipelineSpec {
            vertex: "vs_hud",
            fragment: "fs_hud",
            buffers: &hud_buffers,
            target: Some(target_format),
            blend: alpha,
            ..screen
        };
        let pipelines = Pipelines {
            shadow: make(PipelineSpec {
                vertex: "vs_shadow",
                fragment: "fs_shadow",
                target: None,
                depth: Some((true, shadow_bias)),
                ..forward
            }),
            scene: make(forward),
            glow: make(PipelineSpec { fragment: "fs_glow", blend: alpha, depth: see_through, ..forward }),
            water: make(PipelineSpec { fragment: "fs_water", blend: alpha, depth: see_through, ..forward }),
            bright: make(PipelineSpec { fragment: "fs_bright", ..screen }),
            down: make(screen),
            up: make(PipelineSpec { fragment: "fs_up", blend: Some(additive), ..screen }),
            defocus: make(PipelineSpec { fragment: "fs_defocus", ..screen }),
            blur_x: make(PipelineSpec { fragment: "fs_blur_x", ..screen }),
            blur_y: make(PipelineSpec { fragment: "fs_blur_y", ..screen }),
            composite: make(PipelineSpec { fragment: "fs_composite", target: Some(target_format), ..screen }),
            hud: make(hud),
            picture: make(PipelineSpec { fragment: "fs_picture", ..hud }),
        };

        let buffer = |label: &str, size: usize| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let scene_uniforms = buffer("scene uniforms", size_of::<SceneUniforms>());
        let mirror_uniforms = buffer("mirror uniforms", size_of::<SceneUniforms>());
        let post_uniforms = buffer("post uniforms", size_of::<PostUniforms>());

        let sampler = |filter, address, compare| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: address,
                address_mode_v: address,
                mag_filter: filter,
                min_filter: filter,
                compare,
                ..Default::default()
            })
        };
        let linear = wgpu::FilterMode::Linear;
        let clamp = wgpu::AddressMode::ClampToEdge;
        let shadow_sampler = sampler(linear, clamp, Some(wgpu::CompareFunction::LessEqual));
        let smooth_sampler = sampler(linear, clamp, None);
        let tile_sampler = sampler(linear, wgpu::AddressMode::Repeat, None);

        let pixel = |rgba: [u8; 4]| {
            let image = RgbaTexture { width: 1, height: 1, pixels: rgba.to_vec() };
            upload_rgba(&device, &queue, &image, wgpu::TextureFormat::Rgba8Unorm)
        };
        let (white, flat_normal, black) = (pixel([255; 4]), pixel([128, 128, 255, 255]), pixel([0, 0, 0, 255]));
        let shadow_map = target(&device, "shadow map", [SHADOW_SIZE; 2], DEPTH);
        let no_depth = target(&device, "no depth", [1, 1], DEPTH);

        let one_byte_texture = |size: [u32; 2]| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("byte map"),
                size: extent(size),
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let fow_texture = one_byte_texture([FOW_SIZE; 2]);
        let fow_view = fow_texture.create_view(&Default::default());
        let font = one_byte_texture(hud::ATLAS_SIZE);
        write_pixels(&queue, &font, &hud::font_atlas(), hud::ATLAS_SIZE, 1);
        let font_view = font.create_view(&Default::default());

        // The shadow and mirror passes write images the main pass reads, so they bind stand-ins for those.
        let scene_group = |uniforms: &wgpu::Buffer, shadows: &wgpu::TextureView| {
            bind(
                &device,
                &scene_layout,
                &[
                    uniforms.as_entire_binding(),
                    view(shadows),
                    wgpu::BindingResource::Sampler(&shadow_sampler),
                    view(&fow_view),
                    wgpu::BindingResource::Sampler(&smooth_sampler),
                    view(&black),
                ],
            )
        };
        let shadow_group = scene_group(&scene_uniforms, &no_depth);
        let mirror_group = scene_group(&mirror_uniforms, &shadow_map);
        let hud_group = bind(
            &device,
            &post_layout,
            &[
                post_uniforms.as_entire_binding(),
                wgpu::BindingResource::Sampler(&smooth_sampler),
                view(&font_view),
                view(&black),
                view(&black),
                view(&no_depth),
            ],
        );

        Self {
            encode_srgb: !target_format.is_srgb(),
            device,
            queue,
            pipelines,
            scene_layout,
            material_layout,
            post_layout,
            scene_uniforms,
            mirror_uniforms,
            post_uniforms,
            shadow_group,
            mirror_group,
            hud_group,
            shadow_map,
            fow_texture,
            fow_view,
            shadow_sampler,
            smooth_sampler,
            tile_sampler,
            white,
            flat_normal,
            black,
            targets: None,
            meshes: BTreeMap::new(),
            textures: HashMap::new(),
            materials: BTreeMap::new(),
            frame_number: 0,
        }
    }

    fn create_targets(&self, size: [u32; 2]) -> Targets {
        let half = |s: [u32; 2]| s.map(|v| (v / 2).max(1));
        let half_size = half(size);
        let hdr = target(&self.device, "scene hdr", size, HDR);
        let depth = target(&self.device, "scene depth", size, DEPTH);
        let reflection = target(&self.device, "reflection", half_size, HDR);
        let defocus = [0, 1].map(|_| target(&self.device, "defocus", half_size, HDR));
        let mut level = size;
        let bloom: Vec<_> = (0..BLOOM_LEVELS)
            .map(|_| {
                level = half(level);
                target(&self.device, "bloom", level, HDR)
            })
            .collect();

        let post = |source: &wgpu::TextureView, blurred: &wgpu::TextureView, glow: &wgpu::TextureView| {
            bind(
                &self.device,
                &self.post_layout,
                &[
                    self.post_uniforms.as_entire_binding(),
                    wgpu::BindingResource::Sampler(&self.smooth_sampler),
                    view(source),
                    view(blurred),
                    view(glow),
                    view(&depth),
                ],
            )
        };
        let from = |source: &wgpu::TextureView| post(source, &self.black, &self.black);
        Targets {
            size,
            bright: from(&hdr),
            down: bloom[..BLOOM_LEVELS - 1].iter().map(from).collect(),
            up: bloom[1..].iter().rev().map(from).collect(),
            defocus_in: from(&hdr),
            blur: [from(&defocus[0]), from(&defocus[1])],
            composite: post(&hdr, &defocus[0], &bloom[0]),
            scene_group: bind(
                &self.device,
                &self.scene_layout,
                &[
                    self.scene_uniforms.as_entire_binding(),
                    view(&self.shadow_map),
                    wgpu::BindingResource::Sampler(&self.shadow_sampler),
                    view(&self.fow_view),
                    wgpu::BindingResource::Sampler(&self.smooth_sampler),
                    view(&reflection),
                ],
            ),
            reflection_depth: target(&self.device, "reflection depth", half_size, DEPTH),
            hdr,
            depth,
            reflection,
            defocus,
            bloom,
        }
    }

    fn ensure_mesh(&mut self, key: &GeometryKey, assets: &mut AssetStore) {
        let (device, now) = (&self.device, self.frame_number);
        let mesh = self.meshes.entry(key.clone()).or_insert_with(|| {
            let mut vertices = build_geometry(key, assets);
            if vertices.is_empty() {
                // A prop chipped away completely still needs a buffer to bind.
                vertices.push(MeshVertex::zeroed());
            }
            Mesh {
                count: vertices.len() as u32,
                vertices: vertex_buffer(device, bytemuck::cast_slice(&vertices)),
                last_used: now,
            }
        });
        mesh.last_used = now;
    }

    /// Uploads a texture if it is new or changed, and returns its version.
    fn ensure_texture(&mut self, id: &str, format: wgpu::TextureFormat, assets: &mut AssetStore) -> u64 {
        let splint = assets.texture(id);
        if self.textures.get(id).is_none_or(|t| t.version != splint.version) {
            let view = upload_rgba(&self.device, &self.queue, &splint.image, format);
            self.textures.insert(id.to_string(), Texture { view, version: splint.version });
        }
        splint.version
    }

    fn ensure_material(&mut self, key: &MaterialKey, assets: &mut AssetStore) {
        let color = wgpu::TextureFormat::Rgba8UnormSrgb;
        let maps = [(&key.albedo, color), (&key.normal, wgpu::TextureFormat::Rgba8Unorm), (&key.emissive, color)];
        let versions = maps.map(|(id, format)| id.as_ref().map_or(0, |id| self.ensure_texture(id, format, assets)));
        if self.materials.get(key).is_some_and(|(known, _)| *known == versions) {
            return;
        }
        let find = |id: &Option<String>| id.as_ref().and_then(|id| self.textures.get(id)).map(|t| &t.view);
        let group = bind(
            &self.device,
            &self.material_layout,
            &[
                view(find(&key.albedo).unwrap_or(&self.white)),
                view(find(&key.normal).unwrap_or(&self.flat_normal)),
                view(find(&key.emissive).unwrap_or(&self.black)),
                wgpu::BindingResource::Sampler(&self.tile_sampler),
            ],
        );
        self.materials.insert(key.clone(), (versions, group));
    }

    fn picture_group(&self, picture: &wgpu::TextureView) -> wgpu::BindGroup {
        bind(
            &self.device,
            &self.post_layout,
            &[
                self.post_uniforms.as_entire_binding(),
                wgpu::BindingResource::Sampler(&self.smooth_sampler),
                view(picture),
                view(&self.black),
                view(&self.black),
                // The layout asks for a depth map, which pictures do not use.
                view(&self.shadow_map),
            ],
        )
    }

    fn draw_batches(&self, pass: &mut wgpu::RenderPass<'_>, instances: &wgpu::Buffer, batches: &[Batch]) {
        pass.set_vertex_buffer(1, instances.slice(..));
        for batch in batches {
            let (Some(mesh), Some((_, material))) =
                (self.meshes.get(&batch.geometry), self.materials.get(&batch.material))
            else {
                continue;
            };
            pass.set_bind_group(1, material, &[]);
            pass.set_vertex_buffer(0, mesh.vertices.slice(..));
            pass.draw(0..mesh.count, batch.instances.clone());
        }
    }

    /// Records every pass needed to draw `frame` into the `[x, y, width, height]` pixel `area` of `output`.
    pub fn encode(
        &mut self,
        frame: &RenderFrame,
        assets: &mut AssetStore,
        encoder: &mut wgpu::CommandEncoder,
        output: &wgpu::TextureView,
        area: [u32; 4],
        elapsed: f32,
    ) {
        self.frame_number += 1;
        let [x, y, width, height] = area.map(|v| v as f32);
        let size = [area[2].max(1), area[3].max(1)];
        if self.targets.as_ref().is_none_or(|t| t.size != size) {
            self.targets = Some(self.create_targets(size));
        }

        // Gather draws and make sure everything they use is on the GPU.
        let list = DrawList::build(frame, assets);
        let mut instances: Vec<Instance> = Vec::new();
        let mut batch = |geometry: GeometryKey, material: MaterialKey, items: &[Instance]| {
            let start = instances.len() as u32;
            instances.extend_from_slice(items);
            Batch { geometry, material, instances: start..instances.len() as u32 }
        };
        let shadow: Vec<Batch> = list.shadow.into_iter().map(|((g, m), items)| batch(g, m, &items)).collect();
        let opaque: Vec<Batch> = list.opaque.into_iter().map(|((g, m), items)| batch(g, m, &items)).collect();
        let water: Vec<Batch> =
            list.water.into_iter().map(|(g, item)| batch(g, MaterialKey::default(), &[item])).collect();
        let mut glow: Vec<Batch> = Vec::new();
        for (material, item) in list.glow {
            let next = batch(GeometryKey::Card, material, &[item]);
            // Neighbours in depth order that share a material become one draw.
            match glow.last_mut() {
                Some(last) if last.material == next.material => last.instances.end = next.instances.end,
                _ => glow.push(next),
            }
        }
        for b in shadow.iter().chain(&opaque).chain(&water).chain(&glow) {
            self.ensure_mesh(&b.geometry, assets);
            self.ensure_material(&b.material, assets);
        }
        let now = self.frame_number;
        self.meshes.retain(|_, mesh| mesh.last_used + KEEP_MESH_FRAMES >= now);
        if instances.is_empty() {
            instances.push(Instance::zeroed());
        }
        let instances = vertex_buffer(&self.device, bytemuck::cast_slice(&instances));

        let uniforms = SceneUniforms::from_frame(frame, elapsed, size);
        self.queue.write_buffer(&self.scene_uniforms, 0, bytemuck::bytes_of(&uniforms));
        let post = PostUniforms::from_frame(frame, size, self.encode_srgb);
        self.queue.write_buffer(&self.post_uniforms, 0, bytemuck::bytes_of(&post));
        // The texture has a fixed size; a grid of any other size is treated as fully revealed.
        let hidden = frame.fog_of_war.as_ref().map(|f| &f.cells).filter(|c| c.len() == (FOW_SIZE * FOW_SIZE) as usize);
        let revealed = vec![255u8; (FOW_SIZE * FOW_SIZE) as usize];
        write_pixels(&self.queue, &self.fow_texture, hidden.unwrap_or(&revealed), [FOW_SIZE; 2], 1);

        let (hud, hud_batches) = hud::layout(frame, size[0], size[1]);
        for id in hud_batches.iter().filter_map(|b| b.picture.as_ref()) {
            self.ensure_texture(id, wgpu::TextureFormat::Rgba8UnormSrgb, assets);
        }

        let Some(targets) = &self.targets else {
            return;
        };
        let haze = frame.mood.haze_color.as_dvec3();
        let sky = wgpu::Color { r: haze.x, g: haze.y, b: haze.z, a: 1.0 };
        let p = &self.pipelines;

        {
            let mut pass = begin(encoder, "1_ShadowMap", None, Some((&self.shadow_map, wgpu::LoadOp::Clear(1.0))));
            pass.set_pipeline(&p.shadow);
            pass.set_bind_group(0, &self.shadow_group, &[]);
            self.draw_batches(&mut pass, &instances, &shadow);
        }
        if let Some(level) = list.water_level {
            self.queue.write_buffer(&self.mirror_uniforms, 0, bytemuck::bytes_of(&uniforms.mirrored(level)));
            let mut pass = begin(
                encoder,
                "2_WaterMirror",
                Some((&targets.reflection, wgpu::LoadOp::Clear(sky))),
                Some((&targets.reflection_depth, wgpu::LoadOp::Clear(1.0))),
            );
            pass.set_bind_group(0, &self.mirror_group, &[]);
            pass.set_pipeline(&p.scene);
            self.draw_batches(&mut pass, &instances, &opaque);
            pass.set_pipeline(&p.glow);
            self.draw_batches(&mut pass, &instances, &glow);
        }
        {
            let mut pass = begin(
                encoder,
                "3_InterlacedScene + 4_WaterAndGlow",
                Some((&targets.hdr, wgpu::LoadOp::Clear(sky))),
                Some((&targets.depth, wgpu::LoadOp::Clear(1.0))),
            );
            pass.set_bind_group(0, &targets.scene_group, &[]);
            pass.set_pipeline(&p.scene);
            self.draw_batches(&mut pass, &instances, &opaque);
            pass.set_pipeline(&p.water);
            self.draw_batches(&mut pass, &instances, &water);
            pass.set_pipeline(&p.glow);
            self.draw_batches(&mut pass, &instances, &glow);
        }

        let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
        let mut screen = |label: &str, pipeline: &wgpu::RenderPipeline, group: &wgpu::BindGroup, to: &wgpu::TextureView, load| {
            let mut pass = begin(encoder, label, Some((to, load)), None);
            if std::ptr::eq(to, output) {
                pass.set_viewport(x, y, width, height, 0.0, 1.0);
            }
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.draw(0..3, 0..1);
        };
        screen("5_Bloom", &p.bright, &targets.bright, &targets.bloom[0], clear);
        for (group, to) in targets.down.iter().zip(&targets.bloom[1..]) {
            screen("5_Bloom down", &p.down, group, to, clear);
        }
        for (group, to) in targets.up.iter().zip(targets.bloom[..BLOOM_LEVELS - 1].iter().rev()) {
            screen("5_Bloom up", &p.up, group, to, wgpu::LoadOp::Load);
        }
        screen("6_TiltFocus", &p.defocus, &targets.defocus_in, &targets.defocus[0], clear);
        screen("6_TiltFocus x", &p.blur_x, &targets.blur[0], &targets.defocus[1], clear);
        screen("6_TiltFocus y", &p.blur_y, &targets.blur[1], &targets.defocus[0], clear);
        screen("7_Composite", &p.composite, &targets.composite, output, clear);

        if !hud.is_empty() {
            let vertices = vertex_buffer(&self.device, bytemuck::cast_slice(&hud));
            let mut pass = begin(encoder, "7_Hud", Some((output, wgpu::LoadOp::Load)), None);
            pass.set_viewport(x, y, width, height, 0.0, 1.0);
            pass.set_vertex_buffer(0, vertices.slice(..));
            for batch in hud_batches {
                if let Some(picture) = batch.picture.and_then(|id| self.textures.get(&id)) {
                    pass.set_pipeline(&p.picture);
                    pass.set_bind_group(0, &self.picture_group(&picture.view), &[]);
                } else {
                    pass.set_pipeline(&p.hud);
                    pass.set_bind_group(0, &self.hud_group, &[]);
                }
                pass.draw(batch.vertices, 0..1);
            }
        }
    }
}

// ---- Small wgpu helpers

fn extent(size: [u32; 2]) -> wgpu::Extent3d {
    wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 }
}

fn target(device: &wgpu::Device, label: &str, size: [u32; 2], format: wgpu::TextureFormat) -> wgpu::TextureView {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: extent(size),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    texture.create_view(&Default::default())
}

fn write_pixels(queue: &wgpu::Queue, texture: &wgpu::Texture, pixels: &[u8], size: [u32; 2], bytes_per_pixel: u32) {
    queue.write_texture(
        texture.as_image_copy(),
        pixels,
        wgpu::ImageDataLayout {
            offset: 0,
            bytes_per_row: Some(size[0] * bytes_per_pixel),
            rows_per_image: Some(size[1]),
        },
        extent(size),
    );
}

fn upload_rgba(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    image: &RgbaTexture,
    format: wgpu::TextureFormat,
) -> wgpu::TextureView {
    let size = [image.width, image.height];
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("splint"),
        size: extent(size),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    write_pixels(queue, &texture, &image.pixels, size, 4);
    texture.create_view(&Default::default())
}

fn vertex_buffer(device: &wgpu::Device, contents: &[u8]) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("vertices"),
        contents,
        usage: wgpu::BufferUsages::VERTEX,
    })
}

fn shader(device: &wgpu::Device, label: &str, source: &str) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    })
}

fn uniform_entry() -> wgpu::BindingType {
    wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }
}

fn texture_entry() -> wgpu::BindingType {
    wgpu::BindingType::Texture {
        multisampled: false,
        view_dimension: wgpu::TextureViewDimension::D2,
        sample_type: wgpu::TextureSampleType::Float { filterable: true },
    }
}

fn depth_entry() -> wgpu::BindingType {
    wgpu::BindingType::Texture {
        multisampled: false,
        view_dimension: wgpu::TextureViewDimension::D2,
        sample_type: wgpu::TextureSampleType::Depth,
    }
}

fn sampler_entry(kind: wgpu::SamplerBindingType) -> wgpu::BindingType {
    wgpu::BindingType::Sampler(kind)
}

fn layout(device: &wgpu::Device, label: &str, bindings: &[wgpu::BindingType]) -> wgpu::BindGroupLayout {
    let entries: Vec<_> = (0..)
        .zip(bindings)
        .map(|(binding, ty)| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: *ty,
            count: None,
        })
        .collect();
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(label), entries: &entries })
}

fn view(texture: &wgpu::TextureView) -> wgpu::BindingResource<'_> {
    wgpu::BindingResource::TextureView(texture)
}

fn bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    resources: &[wgpu::BindingResource<'_>],
) -> wgpu::BindGroup {
    let entries: Vec<_> = (0..)
        .zip(resources)
        .map(|(binding, resource)| wgpu::BindGroupEntry { binding, resource: resource.clone() })
        .collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout, entries: &entries })
}

fn begin<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    label: &str,
    color: Option<(&wgpu::TextureView, wgpu::LoadOp<wgpu::Color>)>,
    depth: Option<(&wgpu::TextureView, wgpu::LoadOp<f32>)>,
) -> wgpu::RenderPass<'e> {
    let color = color.map(|(view, load)| wgpu::RenderPassColorAttachment {
        view,
        resolve_target: None,
        ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
    });
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: if color.is_some() { std::slice::from_ref(&color) } else { &[] },
        depth_stencil_attachment: depth.map(|(view, load)| wgpu::RenderPassDepthStencilAttachment {
            view,
            depth_ops: Some(wgpu::Operations { load, store: wgpu::StoreOp::Store }),
            stencil_ops: None,
        }),
        timestamp_writes: None,
        occlusion_query_set: None,
    })
}

fn mesh_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRIBUTES: [wgpu::VertexAttribute; 5] =
        wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2, 3 => Float32x4, 4 => Float32];
    wgpu::VertexBufferLayout {
        array_stride: size_of::<MeshVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &ATTRIBUTES,
    }
}

fn instance_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRIBUTES: [wgpu::VertexAttribute; 7] = wgpu::vertex_attr_array![
        5 => Float32x4, 6 => Float32x4, 7 => Float32x4, 8 => Float32x4, 9 => Float32x4, 10 => Float32x4,
        11 => Float32x4,
    ];
    wgpu::VertexBufferLayout {
        array_stride: size_of::<Instance>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &ATTRIBUTES,
    }
}

fn hud_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRIBUTES: [wgpu::VertexAttribute; 3] =
        wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32x4];
    wgpu::VertexBufferLayout {
        array_stride: size_of::<HudVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &ATTRIBUTES,
    }
}

#[derive(Clone, Copy)]
struct PipelineSpec<'a> {
    shader: &'a wgpu::ShaderModule,
    groups: &'a [&'a wgpu::BindGroupLayout],
    vertex: &'a str,
    fragment: &'a str,
    buffers: &'a [wgpu::VertexBufferLayout<'a>],
    target: Option<wgpu::TextureFormat>,
    blend: Option<wgpu::BlendState>,
    /// Whether to write depth, and the bias to apply; `None` for passes without a depth buffer.
    depth: Option<(bool, wgpu::DepthBiasState)>,
}

impl PipelineSpec<'_> {
    fn build(&self, device: &wgpu::Device) -> wgpu::RenderPipeline {
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(self.fragment),
            bind_group_layouts: self.groups,
            push_constant_ranges: &[],
        });
        let target = self.target.map(|format| wgpu::ColorTargetState {
            format,
            blend: self.blend,
            write_mask: wgpu::ColorWrites::ALL,
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(self.fragment),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: self.shader,
                entry_point: Some(self.vertex),
                buffers: self.buffers,
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: self.shader,
                entry_point: Some(self.fragment),
                targets: if target.is_some() { std::slice::from_ref(&target) } else { &[] },
                compilation_options: Default::default(),
            }),
            // Cards are seen from both sides and the mirror pass flips winding, so nothing is culled.
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: self.depth.map(|(write, bias)| wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: write,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: wgpu::StencilState::default(),
                bias,
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        })
    }
}

fn open_device(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'_>>,
) -> anyhow::Result<(wgpu::Adapter, Arc<wgpu::Device>, Arc<wgpu::Queue>)> {
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: surface,
        force_fallback_adapter: false,
    }))
    .ok_or_else(|| anyhow::anyhow!("No suitable GPU adapter found for wgpu"))?;
    let (device, queue) = pollster::block_on(adapter.request_device(
        &wgpu::DeviceDescriptor {
            label: Some("Saan HD-2D Device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::Performance,
        },
        None,
    ))?;
    Ok((adapter, Arc::new(device), Arc::new(queue)))
}

fn new_instance() -> wgpu::Instance {
    wgpu::Instance::new(wgpu::InstanceDescriptor { backends: wgpu::Backends::PRIMARY, ..Default::default() })
}

/// A [`SceneRenderer`] bound to a window.
pub struct GpuRenderer {
    pub surface: wgpu::Surface<'static>,
    pub config: wgpu::SurfaceConfiguration,
    pub scene: SceneRenderer,
}

impl GpuRenderer {
    pub fn new(window: Arc<winit::window::Window>) -> anyhow::Result<Self> {
        let size = window.inner_size();
        let instance = new_instance();
        let surface = instance.create_surface(window)?;
        let (adapter, device, queue) = open_device(&instance, Some(&surface))?;
        let caps = surface.get_capabilities(&adapter);
        let format = caps.formats.iter().copied().find(|f| f.is_srgb()).unwrap_or(caps.formats[0]);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);
        Ok(Self { surface, config, scene: SceneRenderer::new(device, queue, format) })
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.scene.device, &self.config);
        }
    }

    pub fn render(
        &mut self,
        frame: &RenderFrame,
        assets: &mut AssetStore,
        elapsed: f32,
    ) -> Result<(), wgpu::SurfaceError> {
        let output = self.surface.get_current_texture()?;
        let view = output.texture.create_view(&Default::default());
        let mut encoder = self.scene.device.create_command_encoder(&Default::default());
        self.scene.encode(frame, assets, &mut encoder, &view, [0, 0, self.config.width, self.config.height], elapsed);
        self.scene.queue.submit([encoder.finish()]);
        output.present();
        Ok(())
    }
}

/// A [`SceneRenderer`] without a window, for tests, screenshots and timing.
pub struct HeadlessRenderer {
    pub scene: SceneRenderer,
    texture: wgpu::Texture,
    size: [u32; 2],
}

impl HeadlessRenderer {
    pub fn new(width: u32, height: u32) -> anyhow::Result<Self> {
        let (_, device, queue) = open_device(&new_instance(), None)?;
        let size = [width.max(1), height.max(1)];
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen"),
            size: extent(size),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Ok(Self { scene: SceneRenderer::new(device, queue, format), texture, size })
    }

    /// Draws a frame and waits until the GPU has finished it.
    pub fn render(&mut self, frame: &RenderFrame, assets: &mut AssetStore, elapsed: f32) {
        let view = self.texture.create_view(&Default::default());
        let mut encoder = self.scene.device.create_command_encoder(&Default::default());
        self.scene.encode(frame, assets, &mut encoder, &view, [0, 0, self.size[0], self.size[1]], elapsed);
        self.scene.queue.submit([encoder.finish()]);
        self.scene.device.poll(wgpu::Maintain::Wait);
    }

    /// Reads the last frame back from the GPU.
    pub fn read_back(&self) -> anyhow::Result<RgbaTexture> {
        let [width, height] = self.size;
        let stride = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let device = &self.scene.device;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("read back"),
            size: u64::from(stride * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            self.texture.as_image_copy(),
            wgpu::ImageCopyBuffer {
                buffer: &buffer,
                layout: wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None },
            },
            extent(self.size),
        );
        self.scene.queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        device.poll(wgpu::Maintain::Wait);
        receiver.recv()??;
        let data = buffer.slice(..).get_mapped_range();
        let pixels = data.chunks(stride as usize).flat_map(|row| &row[..(width * 4) as usize]).copied().collect();
        Ok(RgbaTexture { width, height, pixels })
    }
}

/// Writes an image as a PNG file.
pub fn save_png(path: &Path, image: &RgbaTexture) -> anyhow::Result<()> {
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut encoder = png::Encoder::new(file, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&image.pixels)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RenderLoom;
    use saan_core::{PointLight, ScenePattern, World};

    #[test]
    fn uniforms_keep_the_point_lights_nearest_the_camera_focus() {
        let mut world = World::new();
        ScenePattern::default_hd2d_diorama("Lights Test").weave_into_world(&mut world);
        let mut frame = RenderLoom::hd2d_pipeline().extract_frame(&world);
        let focus = frame.camera.target;
        let light = PointLight { color: Vec3::ONE, intensity: 1.0, radius: 4.0 };
        // Far lights first (as low entity ids would be), then one right at the focus.
        frame.lighting.point_lights = (0..MAX_LIGHTS)
            .map(|i| (focus + Vec3::new(50.0 + i as f32, 0.0, 0.0), light))
            .chain([(focus, light)])
            .collect();

        let uniforms = SceneUniforms::from_frame(&frame, 0.0, [16, 9]);
        assert_eq!(uniforms.light_pos[0][..3], focus.to_array());
        assert_eq!(uniforms.sun_color[3], MAX_LIGHTS as f32);
    }

    #[test]
    fn the_mirror_shows_a_point_where_its_reflection_would_be() {
        let mut world = World::new();
        ScenePattern::default_hd2d_diorama("Mirror Test").weave_into_world(&mut world);
        let frame = RenderLoom::hd2d_pipeline().extract_frame(&world);
        let scene = SceneUniforms::from_frame(&frame, 0.0, [16, 9]);
        let project = |u: &SceneUniforms, p: Vec3| Mat4::from_cols_array_2d(&u.view_proj) * p.extend(1.0);
        let mirrored = project(&scene.mirrored(-0.5), Vec3::new(1.0, 2.0, 0.0));
        let below = project(&scene, Vec3::new(1.0, -3.0, 0.0));
        assert!((mirrored - below).length() < 1e-3);
    }
}
