//! # `saan_render` — The Interlaced 2.5D & 3D Render Loom
//!
//! Extracts [`Mesh3D`] and [`Sprite25D`] strands from [`saan_core::World`], computes
//! camera-aware 2.5D billboard transforms, sorts and interlaces depth, and schedules the HD-2D render graph.
//! The graph names the passes that [`gpu::SceneRenderer`] encodes, in the same order.

pub mod autoplay;
pub mod draw;
pub mod gpu;
pub mod hud;
pub mod session;
pub mod window;

use glam::{Mat4, Quat, Vec2, Vec3, Vec4};
pub use hud::DisplayItem;
use petgraph::algo::toposort;
use petgraph::graph::DiGraph;
use saan_core::{
    BillboardMode, CameraFollow, CameraProjection, CameraRig, ChipStrand, DirectionalLight, EntityId,
    FlipbookStrand, FogOfWarStrand, HealthStrand, HurtboxStrand, InspectorStrand, LanternStrand, Material3D, Mesh3D, MeshPrimitive,
    Mood, NameStrand, ParticleData, ParticleEmitter3D, PointLight, Sprite25D, StageStrand, Transform, World,
};
use serde::{Deserialize, Serialize};

/// A prepared 3D mesh draw item in the current frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshDrawItem {
    pub entity: EntityId,
    pub label: String,
    pub primitive: MeshPrimitive,
    pub world_matrix: Mat4,
    pub material: Material3D,
    pub casts_shadow: bool,
    pub receives_shadow: bool,
    /// Pieces knocked out of a `.vox` prop.
    pub chips: Vec<Vec4>,
    /// Scales the glow of emissive palette colours; zero for an unlit lantern.
    pub glow: f32,
}

/// A prepared 2.5D sprite draw item, with its camera-interlaced billboard transform and view depth.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sprite25DDrawItem {
    pub entity: EntityId,
    pub label: String,
    pub texture_id: String,
    pub billboard_mode: BillboardMode,
    pub size: Vec2,
    pub pivot: Vec2,
    pub tint: Vec4,
    pub uv_rect: [f32; 4],
    pub world_matrix: Mat4,
    pub world_normal: Vec3,
    pub camera_distance: f32,
    pub casts_shadow: bool,
    pub normal_map_id: Option<String>,
    pub emissive_map_id: Option<String>,
    pub emissive_strength: f32,
    pub sway: f32,
}

/// Active lighting environment extracted for the frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameLighting {
    pub directional_lights: Vec<DirectionalLight>,
    pub point_lights: Vec<(Vec3, PointLight)>,
}

/// Complete extracted render frame uniting 3D geometry, depth-sorted 2.5D sprites, lights, and camera.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderFrame {
    pub camera: CameraRig,
    pub view_proj: Mat4,
    pub meshes_3d: Vec<MeshDrawItem>,
    /// 2.5D sprites sorted back-to-front by camera distance (with depth bias applied) for clean alpha/depth interlacing.
    pub sprites_25d: Vec<Sprite25DDrawItem>,
    pub shadow_casters_count: usize,
    pub lighting: FrameLighting,
    pub diorama_dof_enabled: bool,
    pub pass_order: Vec<String>,
    pub inspector: Option<InspectorStrand>,
    pub particles: Vec<ParticleData>,
    pub fog_of_war: Option<FogOfWarStrand>,
    pub health_bars: Vec<(Vec3, f32, u8)>,
    pub entity_count: usize,
    pub mood: Mood,
    /// Dialogue, prompts and progress for the HUD.
    pub stage: Option<StageStrand>,
    /// Remaining camera shake in metres.
    pub shake: f32,
    /// What the game itself draws on the screen, over the HUD, first to last. Extraction leaves it empty.
    pub display: Vec<DisplayItem>,
}

/// Node in the Render Graph ("Render Loom").
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderPassNode {
    pub name: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
}

/// The Render Loom: manages the DAG of render passes that interweave 3D meshes and 2.5D sprites.
pub struct RenderLoom {
    graph: DiGraph<RenderPassNode, ()>,
}

impl Default for RenderLoom {
    fn default() -> Self {
        Self::hd2d_pipeline()
    }
}

impl RenderLoom {
    /// Constructs the canonical HD-2D & Diorama render pipeline DAG.
    pub fn hd2d_pipeline() -> Self {
        let mut graph = DiGraph::new();

        let mut pass = |name: &str, inputs: &[&str], outputs: &[&str]| {
            let owned = |names: &[&str]| names.iter().map(|n| n.to_string()).collect();
            graph.add_node(RenderPassNode { name: name.to_string(), inputs: owned(inputs), outputs: owned(outputs) })
        };
        let shadow = pass("1_ShadowMap (meshes and cards)", &[], &["ShadowDepth"]);
        let mirror = pass("2_WaterMirror (half-size reflected scene)", &["ShadowDepth"], &["Reflection"]);
        let scene = pass("3_InterlacedScene (meshes and cutout cards)", &["ShadowDepth"], &["SceneHDR", "SceneDepth"]);
        let glow = pass("4_WaterAndGlow (water, orbs, particles)", &["SceneHDR", "Reflection"], &["LitHDR"]);
        let bloom = pass("5_Bloom", &["LitHDR"], &["Bloom"]);
        let focus = pass("6_TiltFocus (depth of field)", &["LitHDR", "SceneDepth"], &["Defocused"]);
        let composite = pass(
            "7_CompositeAndHud (tonemap, grade, HUD)",
            &["LitHDR", "Bloom", "Defocused", "SceneDepth"],
            &["TargetFrame"],
        );
        for (from, to) in [
            (shadow, mirror),
            (mirror, scene),
            (scene, glow),
            (glow, bloom),
            (bloom, focus),
            (focus, composite),
        ] {
            graph.add_edge(from, to, ());
        }

        Self { graph }
    }

    /// Returns the topologically sorted render pass names.
    pub fn pass_schedule(&self) -> Vec<String> {
        toposort(&self.graph, None)
            .expect("RenderLoom graph must be a valid DAG")
            .into_iter()
            .map(|idx| self.graph[idx].name.clone())
            .collect()
    }

    /// Extracts and interlaces a [`RenderFrame`] from the current [`World`] state.
    pub fn extract_frame(&self, world: &World) -> RenderFrame {
        let camera = world
            .query::<CameraRig>()
            .next()
            .map(|(_, &cam)| cam)
            .unwrap_or_default();

        let view_proj = camera.view_projection_matrix();

        // Extract 3D meshes
        let mut meshes_3d = Vec::new();
        for (entity, mesh) in world.query::<Mesh3D>() {
            let transform = world
                .get_strand::<Transform>(entity)
                .copied()
                .unwrap_or_default();
            let label = world
                .get_strand::<NameStrand>(entity)
                .map(|n| n.0.clone())
                .unwrap_or_else(|| entity.to_string());

            meshes_3d.push(MeshDrawItem {
                entity,
                label,
                primitive: mesh.primitive.clone(),
                world_matrix: transform.matrix(),
                material: mesh.material.clone(),
                casts_shadow: mesh.casts_shadow,
                receives_shadow: mesh.receives_shadow,
                chips: world.get_strand::<ChipStrand>(entity).map(|c| c.chips.clone()).unwrap_or_default(),
                glow: world.get_strand::<LanternStrand>(entity).map_or(1.0, |l| if l.lit { 1.0 } else { 0.0 }),
            });
        }

        // Extract and orient 2.5D sprites in 3D space
        let mut sprites_25d = Vec::new();
        for (entity, sprite) in world.query::<Sprite25D>() {
            let transform = world
                .get_strand::<Transform>(entity)
                .copied()
                .unwrap_or_default();
            let label = world
                .get_strand::<NameStrand>(entity)
                .map(|n| n.0.clone())
                .unwrap_or_else(|| entity.to_string());

            let (world_matrix, world_normal) =
                compute_sprite_25d_transform(&transform, sprite, &camera);
            let raw_dist = transform.translation.distance(camera.eye);
            let camera_distance = (raw_dist - sprite.depth_bias).max(0.0);

            // Read from the flipbook so a scene looks right before its first tick, as in the editor.
            let [u0, v0, u1, v1] =
                world.get_strand::<FlipbookStrand>(entity).map_or(sprite.uv_rect, FlipbookStrand::current_uv_rect);

            sprites_25d.push(Sprite25DDrawItem {
                entity,
                label,
                texture_id: sprite.texture_id.clone(),
                billboard_mode: sprite.billboard,
                size: sprite.size,
                pivot: sprite.pivot,
                tint: sprite.tint,
                uv_rect: if sprite.flip_x { [u1, v0, u0, v1] } else { [u0, v0, u1, v1] },
                world_matrix,
                world_normal,
                camera_distance,
                casts_shadow: sprite.casts_shadow,
                normal_map_id: sprite.normal_map_id.clone(),
                emissive_map_id: sprite.emissive_map_id.clone(),
                emissive_strength: sprite.emissive_strength,
                sway: sprite.sway,
            });
        }

        // Sort 2.5D sprites back-to-front (largest distance first) for proper translucent interlacing
        sprites_25d.sort_by(|a, b| {
            b.camera_distance
                .partial_cmp(&a.camera_distance)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let shadow_casters_count = meshes_3d.iter().filter(|m| m.casts_shadow).count()
            + sprites_25d.iter().filter(|s| s.casts_shadow).count();

        let directional_lights: Vec<DirectionalLight> =
            world.query::<DirectionalLight>().map(|(_, &l)| l).collect();
        let stage = world.query::<StageStrand>().next().map(|(_, s)| s.clone());
        // A scene without staged moods is lit by its own sun.
        let mood = match (&stage, directional_lights.first()) {
            (Some(stage), _) if !stage.moods.is_empty() => stage.current_mood(),
            (_, Some(sun)) => Mood {
                sun_color: sun.color,
                sun_intensity: sun.intensity,
                sun_direction: sun.direction,
                ..Mood::default()
            },
            _ => Mood::default(),
        };

        let point_lights = world
            .query::<PointLight>()
            .map(|(e, &l)| {
                let pos = world
                    .get_strand::<Transform>(e)
                    .map(|t| t.translation)
                    .unwrap_or(Vec3::ZERO);
                // A lantern's flame sits in its housing, not at the foot of the post.
                let flame = if world.has_strand::<LanternStrand>(e) { Vec3::Y * 1.3 } else { Vec3::ZERO };
                (pos + flame, l)
            })
            .collect();

        let diorama_dof_enabled = matches!(camera.projection, CameraProjection::DioramaTilt { .. });
        let inspector = world.query::<InspectorStrand>().next().map(|(_, s)| s.clone());

        let mut particles = Vec::new();
        for (_, emitter) in world.query::<ParticleEmitter3D>() {
            particles.extend(emitter.particles.iter().cloned());
        }

        let fog_of_war = world.query::<FogOfWarStrand>().next().map(|(_, f)| f.clone());

        let mut health_bars = Vec::new();
        for (entity, health) in world.query::<HealthStrand>() {
            if health.is_alive
                && health.current > 0.0
                && let Some(trans) = world.get_strand::<Transform>(entity)
            {
                let frac = (health.current / health.max.max(1.0)).clamp(0.0, 1.0);
                let team = world
                    .get_strand::<HurtboxStrand>(entity)
                    .map(|h| h.team)
                    .unwrap_or(0);
                health_bars.push((trans.translation + Vec3::new(0.0, 2.05, 0.0), frac, team));
            }
        }

        RenderFrame {
            camera,
            view_proj,
            meshes_3d,
            sprites_25d,
            shadow_casters_count,
            lighting: FrameLighting {
                directional_lights,
                point_lights,
            },
            diorama_dof_enabled,
            pass_order: self.pass_schedule(),
            inspector,
            particles,
            fog_of_war,
            health_bars,
            entity_count: world.entity_count(),
            mood,
            stage,
            shake: world.query::<CameraFollow>().map(|(_, f)| f.shake).fold(0.0, f32::max),
            display: Vec::new(),
        }
    }
}

/// Computes the 4x4 world matrix and surface normal for a [`Sprite25D`] card based on its [`BillboardMode`].
pub fn compute_sprite_25d_transform(
    transform: &Transform,
    sprite: &Sprite25D,
    camera: &CameraRig,
) -> (Mat4, Vec3) {
    let rotation = match sprite.billboard {
        BillboardMode::WorldPlane => transform.rotation,
        BillboardMode::CylindricalY => {
            let mut to_cam = camera.eye - transform.translation;
            to_cam.y = 0.0;
            if to_cam.length_squared() > 1e-6 {
                let forward = to_cam.normalize();
                let yaw = forward.x.atan2(forward.z);
                Quat::from_rotation_y(yaw)
            } else {
                transform.rotation
            }
        }
        BillboardMode::Spherical => {
            let to_cam = (camera.eye - transform.translation).normalize_or_zero();
            if to_cam.length_squared() > 1e-6 {
                Quat::from_rotation_arc(Vec3::Z, to_cam)
            } else {
                transform.rotation
            }
        }
    };

    let scale = Vec3::new(
        transform.scale.x * sprite.size.x,
        transform.scale.y * sprite.size.y,
        1.0,
    );
    let normal = (rotation * Vec3::Z).normalize_or_zero();
    // The bias pulls layered cards towards the camera so they don't fight over depth.
    let nudge = (camera.eye - transform.translation).normalize_or_zero() * sprite.depth_bias;
    let matrix = Mat4::from_scale_rotation_translation(scale, rotation, transform.translation + nudge);
    (matrix, normal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use saan_core::ScenePattern;

    #[test]
    fn extracts_and_depth_sorts_hd2d_scene() {
        let mut pattern = ScenePattern::default_hd2d_diorama("Unit Test Scene");
        for blueprint in &mut pattern.entities {
            if let (Some(sprite), Some(_)) = (&mut blueprint.sprite_25d, &blueprint.flipbook) {
                sprite.uv_rect = [0.0, 0.0, 1.0, 1.0];
            }
        }
        let mut world = World::new();
        pattern.weave_into_world(&mut world);

        let render_loom = RenderLoom::hd2d_pipeline();
        let frame = render_loom.extract_frame(&world);

        assert_eq!(frame.pass_order.len(), 7);
        assert!(frame.pass_order.iter().zip(1..).all(|(name, n)| name.starts_with(&format!("{n}_"))));
        assert_eq!(frame.meshes_3d.len(), 2);
        assert_eq!(frame.sprites_25d.len(), 3);
        let hero = frame.sprites_25d.iter().find(|s| s.texture_id == "sprites/hero.png").unwrap();
        assert_eq!(hero.uv_rect[2], 1.0 / 9.0, "one frame, not the whole sheet, before the first tick");
        assert!(frame.diorama_dof_enabled);
        assert_eq!(frame.shadow_casters_count, 3); // 1 3D altar + 2 shadow-casting 2.5D sprites

        // Verify back-to-front sorting of 2.5D sprites
        for pair in frame.sprites_25d.windows(2) {
            assert!(pair[0].camera_distance >= pair[1].camera_distance);
        }
    }
}
