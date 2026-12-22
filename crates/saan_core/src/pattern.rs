use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use glam::{Quat, Vec2, Vec3, Vec4};
use serde::{Deserialize, Serialize};

use crate::ecs::{EntityId, World};
use crate::stage::{LanternStrand, StageStrand};
use crate::strands::{
    ActionStateStrand, AudioEmitter3D, BillboardMode, CameraFollow, CameraProjection, CameraRig,
    ChipStrand, Collider3D,
    ColliderShape, DirectionalLight, EventWeftStrand, FlipbookStrand, FogOfWarStrand, HealthStrand,
    HitboxStrand, HurtboxStrand, Material3D, Mesh3D, MeshPrimitive, NameStrand, ParticleEmitter3D,
    PointLight, ScriptStrand, Sprite25D, Transform, Velocity,
};

/// Declares `EntityBlueprint` once, so a new Strand cannot be saved but not loaded (or the reverse).
macro_rules! entity_blueprint {
    ($($field:ident: $strand:ty),* $(,)?) => {
        /// Serializable blueprint of a single entity and its interwoven 2.5D/3D strands.
        #[derive(Debug, Clone, Default, Serialize, Deserialize)]
        pub struct EntityBlueprint {
            pub name: String,
            pub transform: Transform,
            $(
                #[serde(default, skip_serializing_if = "Option::is_none")]
                pub $field: Option<$strand>,
            )*
        }

        impl EntityBlueprint {
            /// Captures every serializable strand of `entity`; `None` if it has no [`Transform`].
            pub fn from_entity(world: &World, entity: EntityId) -> Option<Self> {
                let transform = *world.get_strand::<Transform>(entity)?;
                let name = world
                    .get_strand::<NameStrand>(entity)
                    .map(|n| n.0.clone())
                    .unwrap_or_else(|| format!("entity_{entity}"));
                Some(Self {
                    name,
                    transform,
                    $($field: world.get_strand::<$strand>(entity).cloned(),)*
                })
            }

            /// Spawns this blueprint as a new Warp.
            pub fn weave_into(&self, world: &mut World) -> EntityId {
                let entity = world.spawn();
                world
                    .weave_strand(entity, NameStrand(self.name.clone()))
                    .weave_strand(entity, self.transform);
                $(
                    if let Some(strand) = &self.$field {
                        world.weave_strand(entity, strand.clone());
                    }
                )*
                entity
            }
        }
    };
}

entity_blueprint! {
    velocity: Velocity,
    collider_3d: Collider3D,
    sprite_25d: Sprite25D,
    flipbook: FlipbookStrand,
    mesh_3d: Mesh3D,
    camera: CameraRig,
    camera_follow: CameraFollow,
    directional_light: DirectionalLight,
    point_light: PointLight,
    audio_emitter: AudioEmitter3D,
    script: ScriptStrand,
    fog_of_war: FogOfWarStrand,
    particle_emitter: ParticleEmitter3D,
    health: HealthStrand,
    action_state: ActionStateStrand,
    hurtbox: HurtboxStrand,
    hitbox: HitboxStrand,
    chip: ChipStrand,
    lantern: LanternStrand,
    stage: StageStrand,
}

/// The scene's named Patterns, which scripts spawn enemies and props from.
#[derive(Debug, Clone, Default)]
pub struct PatternLibrary(pub BTreeMap<String, EntityBlueprint>);

/// A `.saan` Scene Pattern describing an entire hybrid 2.5D + 3D diorama world.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenePattern {
    pub version: u32,
    pub title: String,
    pub description: String,
    pub entities: Vec<EntityBlueprint>,
    /// Named Patterns that are not placed in the scene but can be spawned by scripts.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prefabs: BTreeMap<String, EntityBlueprint>,
}

impl ScenePattern {
    /// Creates a starter HD-2D & Diorama showcase scene (3D ground & shrine blocks + 2.5D billboarded hero, trees, and lantern light).
    pub fn default_hd2d_diorama(title: impl Into<String>) -> Self {
        Self {
            version: 1,
            title: title.into(),
            prefabs: BTreeMap::new(),
            description: "HD-2D Diorama scene interweaving 3D terrain/architecture with 2.5D lit billboard sprites.".to_string(),
            entities: vec![
                EntityBlueprint {
                    name: "diorama_camera".to_string(),
                    transform: Transform::from_xyz(0.0, 6.5, 11.0),
                    velocity: None,
                    collider_3d: None,
                    sprite_25d: None,
                    flipbook: None,
                    mesh_3d: None,
                    camera: Some(CameraRig {
                        eye: Vec3::new(0.0, 6.5, 11.0),
                        target: Vec3::new(0.0, 1.0, 0.0),
                        up: Vec3::Y,
                        aspect_ratio: 16.0 / 9.0,
                        near: 0.1,
                        far: 150.0,
                        projection: CameraProjection::DioramaTilt {
                            fov_y_degrees: 32.0,
                            focus_distance: 11.5,
                            aperture_blur: 0.75,
                        },
                    }),
                    directional_light: None,
                    point_light: None,
                    audio_emitter: None,
                    script: None,
                    fog_of_war: None,
                    particle_emitter: None,
                    ..Default::default()
                },
                EntityBlueprint {
                    name: "evening_sun".to_string(),
                    transform: Transform::from_xyz(10.0, 20.0, 8.0),
                    velocity: None,
                    collider_3d: None,
                    sprite_25d: None,
                    flipbook: None,
                    mesh_3d: None,
                    camera: None,
                    directional_light: Some(DirectionalLight {
                        direction: Vec3::new(-0.45, -0.8, -0.35).normalize(),
                        color: Vec3::new(1.0, 0.88, 0.72),
                        intensity: 2.2,
                        casts_shadows: true,
                    }),
                    point_light: None,
                    audio_emitter: None,
                    script: None,
                    fog_of_war: None,
                    particle_emitter: None,
                    ..Default::default()
                },
                EntityBlueprint {
                    name: "mossy_courtyard_ground".to_string(),
                    transform: Transform::from_xyz(0.0, 0.0, 0.0),
                    velocity: None,
                    collider_3d: Some(Collider3D {
                        shape: ColliderShape::Aabb3D {
                            half_extents: Vec3::new(12.0, 0.1, 12.0),
                        },
                        is_static: true,
                        max_step_height: 0.0,
                        fade_when_occluding_camera: false,
                    }),
                    sprite_25d: None,
                    flipbook: None,
                    mesh_3d: Some(Mesh3D {
                        primitive: MeshPrimitive::GroundPlane {
                            width: 24.0,
                            depth: 24.0,
                        },
                        material: Material3D {
                            name: "moss_stone".to_string(),
                            base_color: Vec4::new(0.28, 0.36, 0.25, 1.0),
                            roughness: 0.85,
                            metallic: 0.0,
                            ..Default::default()
                        },
                        casts_shadow: false,
                        receives_shadow: true,
                    }),
                    camera: None,
                    directional_light: None,
                    point_light: None,
                    audio_emitter: None,
                    script: None,
                    fog_of_war: Some(FogOfWarStrand::default_diorama()),
                    particle_emitter: None,
                    ..Default::default()
                },
                EntityBlueprint {
                    name: "stone_altar_3d".to_string(),
                    transform: Transform::from_xyz(0.0, 0.75, -2.5),
                    velocity: None,
                    collider_3d: Some(Collider3D {
                        shape: ColliderShape::Aabb3D {
                            half_extents: Vec3::new(1.5, 0.75, 1.0),
                        },
                        is_static: true,
                        max_step_height: 0.0,
                        fade_when_occluding_camera: true,
                    }),
                    sprite_25d: None,
                    flipbook: None,
                    mesh_3d: Some(Mesh3D {
                        primitive: MeshPrimitive::Cube {
                            size: Vec3::new(3.0, 1.5, 2.0),
                        },
                        material: Material3D {
                            name: "carved_laterite".to_string(),
                            base_color: Vec4::new(0.58, 0.34, 0.26, 1.0),
                            roughness: 0.9,
                            metallic: 0.05,
                            ..Default::default()
                        },
                        casts_shadow: true,
                        receives_shadow: true,
                    }),
                    camera: None,
                    directional_light: None,
                    point_light: None,
                    audio_emitter: None,
                    script: None,
                    fog_of_war: None,
                    particle_emitter: None,
                    ..Default::default()
                },
                EntityBlueprint {
                    name: "wanderer_hero_25d".to_string(),
                    transform: Transform::from_xyz(0.0, 0.0, 1.5),
                    velocity: Some(Velocity {
                        linear: Vec3::new(0.5, 0.0, -0.25),
                        angular_y: 0.0,
                    }),
                    collider_3d: Some(Collider3D {
                        shape: ColliderShape::CylinderY {
                            radius: 0.45,
                            height: 1.8,
                        },
                        is_static: false,
                        max_step_height: 0.45,
                        fade_when_occluding_camera: false,
                    }),
                    sprite_25d: Some(Sprite25D {
                        texture_id: "sprites/hero.png".to_string(),
                        size: Vec2::new(1.2, 1.8),
                        pivot: Vec2::new(0.5, 0.0),
                        billboard: BillboardMode::CylindricalY,
                        normal_map_id: None,
                        casts_shadow: true,
                        tint: Vec4::ONE,
                        depth_bias: 0.0,
                        uv_rect: [0.0, 0.0, 1.0 / 9.0, 1.0],
                        ..Default::default()
                    }),
                    flipbook: Some(FlipbookStrand {
                        columns: 9,
                        rows: 1,
                        start_frame: 0,
                        end_frame: 3,
                        fps: 6.25,
                        current_frame: 0,
                        timer: 0.0,
                        looping: true,
                        ..Default::default()
                    }),
                    mesh_3d: None,
                    camera: None,
                    directional_light: None,
                    point_light: None,
                    audio_emitter: Some(AudioEmitter3D {
                        sound_id: "audio/ambience_insects.ogg".to_string(),
                        base_volume: 0.65,
                        max_distance: 16.0,
                        looping: true,
                        current_stereo_gain: [0.0, 0.0],
                    }),
                    script: Some(ScriptStrand {
                        script_path: "patrol".to_string(),
                        inline_source: Some(r#"
                            fn on_tick(ctx) {
                                // Patrol loop when reaching boundary
                                if ctx.pos.x > 3.0 {
                                    ctx.vel.x = -0.5;
                                } else if ctx.pos.x < -3.0 {
                                    ctx.vel.x = 0.5;
                                }
                                ctx
                            }
                        "#.to_string()),
                        enabled: true,
                    }),
                    fog_of_war: None,
                    particle_emitter: None,
                    ..Default::default()
                },
                EntityBlueprint {
                    name: "banyan_tree_canopy_25d".to_string(),
                    transform: Transform::from_xyz(-3.2, 0.0, -1.0),
                    velocity: None,
                    collider_3d: Some(Collider3D {
                        shape: ColliderShape::CylinderY {
                            radius: 0.65,
                            height: 4.0,
                        },
                        is_static: true,
                        max_step_height: 0.0,
                        fade_when_occluding_camera: true,
                    }),
                    sprite_25d: Some(Sprite25D {
                        texture_id: "sprites/banyan_tree.png".to_string(),
                        size: Vec2::new(3.5, 4.2),
                        pivot: Vec2::new(0.5, 0.0),
                        billboard: BillboardMode::CylindricalY,
                        normal_map_id: None,
                        casts_shadow: true,
                        tint: Vec4::ONE,
                        depth_bias: 0.0,
                        uv_rect: [0.0, 0.0, 1.0, 1.0],
                        ..Default::default()
                    }),
                    flipbook: None,
                    mesh_3d: None,
                    camera: None,
                    directional_light: None,
                    point_light: None,
                    audio_emitter: Some(AudioEmitter3D {
                        sound_id: "audio/ambience_wind.ogg".to_string(),
                        base_volume: 0.5,
                        max_distance: 20.0,
                        looping: true,
                        current_stereo_gain: [0.0, 0.0],
                    }),
                    script: None,
                    fog_of_war: None,
                    particle_emitter: None,
                    ..Default::default()
                },
                EntityBlueprint {
                    name: "spirit_lantern_25d".to_string(),
                    transform: Transform::from_xyz(1.8, 1.4, -1.2)
                        .with_rotation(Quat::IDENTITY),
                    velocity: None,
                    collider_3d: None,
                    sprite_25d: Some(Sprite25D {
                        texture_id: "sprites/spirit_wisp.png".to_string(),
                        size: Vec2::new(0.6, 0.6),
                        pivot: Vec2::new(0.5, 0.5),
                        billboard: BillboardMode::Spherical,
                        normal_map_id: None,
                        casts_shadow: false,
                        tint: Vec4::new(1.0, 0.78, 0.35, 0.95),
                        depth_bias: 0.01,
                        uv_rect: [0.0, 0.0, 1.0, 1.0],
                        ..Default::default()
                    }),
                    flipbook: None,
                    mesh_3d: None,
                    camera: None,
                    directional_light: None,
                    point_light: Some(PointLight {
                        color: Vec3::new(1.0, 0.72, 0.3),
                        intensity: 4.5,
                        radius: 6.0,
                    }),
                    audio_emitter: Some(AudioEmitter3D {
                        sound_id: "audio/ambience_pond.ogg".to_string(),
                        base_volume: 0.9,
                        max_distance: 18.0,
                        looping: true,
                        current_stereo_gain: [0.0, 0.0],
                    }),
                    script: None,
                    fog_of_war: None,
                    particle_emitter: Some(ParticleEmitter3D::spirit_wisps()),
                    ..Default::default()
                },
            ],
        }
    }

    /// Creates the complete, playable Unified Diorama Sandbox scene.
    ///
    /// Interweaves all Saan engine capabilities:
    /// - Hero action unit with WASD movement and flipbook walking animation.
    /// - RTS squad units with selection and flow-field navigation.
    /// - Multi-height elevated stone ruins with stair/ledge step-up collision.
    /// - Dynamic Fog of War visibility grid with exploration clearing.
    /// - Directional evening sun casting hardware depth shadow maps with 4-tap PCF.
    /// - Glowing ancient spirit shrine with 3D particle emitter wisps and point lighting.
    pub fn diorama_sandbox(title: impl Into<String>) -> Self {
        Self::built_in(include_str!("../../../assets/scenes/diorama_sandbox.saan"), title)
    }

    /// The small combat regression scene.
    pub fn arpg_shrine_clash(title: impl Into<String>) -> Self {
        Self::built_in(include_str!("../../../assets/scenes/arpg_shrine_clash.saan"), title)
    }

    fn built_in(source: &str, title: impl Into<String>) -> Self {
        let mut scene: Self = serde_json::from_str(source).expect("built-in scene is valid");
        scene.title = title.into();
        scene
    }

    /// Saves the scene pattern as formatted JSON to `path`.
    pub fn save_to_file(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        // Write a sibling temp file and rename it over the target, so a crash mid-write can't truncate the scene.
        let tmp = path.with_extension("saan.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, path)
    }

    /// Loads a `.saan` scene pattern from `path`.
    pub fn load_from_file(path: &Path) -> std::io::Result<Self> {
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(&raw)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Extracts a serializable [`ScenePattern`] from the live [`World`] state.
    pub fn extract_from_world(world: &World, title: impl Into<String>, description: impl Into<String>) -> Self {
        let mut entities = Vec::new();

        for (entity, _) in world.query::<Transform>() {
            // Hitboxes live for a fraction of a second and hold raw owner ids that won't match after reload.
            if world.has_strand::<HitboxStrand>(entity) {
                continue;
            }
            let Some(blueprint) = EntityBlueprint::from_entity(world, entity) else {
                continue;
            };

            // Skip internal engine singleton entities like the event bus
            if blueprint.name.starts_with("event_weft") || blueprint.name.starts_with("__engine") {
                continue;
            }
            entities.push(blueprint);
        }

        Self {
            version: 1,
            title: title.into(),
            description: description.into(),
            entities,
            prefabs: world.query::<PatternLibrary>().next().map(|(_, l)| l.0.clone()).unwrap_or_default(),
        }
    }
}

impl ScenePattern {
    /// Hydrates this [`ScenePattern`] into a live [`World`], returning the spawned [`EntityId`]s.
    pub fn weave_into_world(&self, world: &mut World) -> Vec<EntityId> {
        let mut spawned: Vec<EntityId> = self.entities.iter().map(|bp| bp.weave_into(world)).collect();

        if !self.prefabs.is_empty() {
            let library = world.spawn();
            world.weave_strand(library, PatternLibrary(self.prefabs.clone()));
            spawned.push(library);
        }

        // Ensure an EventWeftStrand bus exists in the world if not already present
        if world.query::<EventWeftStrand>().next().is_none() {
            let bus_entity = world.spawn();
            world
                .weave_strand(bus_entity, NameStrand("event_weft_bus".to_string()))
                .weave_strand(bus_entity, EventWeftStrand::default());
            spawned.push(bus_entity);
        }

        spawned
    }
}

/// Watches a `.saan` scene file on disk and hot-reloads its entities into [`World`] when modified.
#[derive(Debug, Clone)]
pub struct SceneHotReloader {
    path: PathBuf,
    last_modified: Option<SystemTime>,
    tracked_entities: Vec<EntityId>,
}

impl SceneHotReloader {
    pub fn new(path: impl Into<PathBuf>, initial_entities: Vec<EntityId>) -> Self {
        let path = path.into();
        let last_modified = fs::metadata(&path).and_then(|m| m.modified()).ok();
        Self {
            path,
            last_modified,
            tracked_entities: initial_entities,
        }
    }

    /// Checks if the `.saan` file has a newer modification timestamp; if so, reloads and re-weaves the scene.
    /// Returns `Ok(Some(new_title))` if a hot-reload occurred.
    pub fn poll_reload(&mut self, world: &mut World) -> std::io::Result<Option<String>> {
        let Ok(meta) = fs::metadata(&self.path) else {
            return Ok(None);
        };
        let Ok(modified) = meta.modified() else {
            return Ok(None);
        };

        let changed = match self.last_modified {
            Some(prev) => modified > prev,
            None => true,
        };

        if !changed {
            return Ok(None);
        }

        let pattern = ScenePattern::load_from_file(&self.path)?;
        for entity in self.tracked_entities.drain(..) {
            world.despawn(entity);
        }
        self.tracked_entities = pattern.weave_into_world(world);
        self.last_modified = Some(modified);
        Ok(Some(pattern.title))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_scene_skips_transient_hitboxes_and_leaves_no_temp_file() {
        let mut world = World::new();
        let hero = world.spawn();
        world.weave_strand(hero, NameStrand("hero".into())).weave_strand(hero, Transform::default());
        let orb = world.spawn();
        world.weave_strand(orb, Transform::default()).weave_strand(
            orb,
            HitboxStrand::new(hero, 0, 10.0, Vec3::ZERO, crate::strands::CombatShape::Sphere { radius: 0.3 }, 1.0),
        );

        let pattern = ScenePattern::extract_from_world(&world, "t", "");
        assert_eq!(pattern.entities.len(), 1);
        assert_eq!(pattern.entities[0].name, "hero");

        let path = std::env::temp_dir().join(format!("saan_save_{}.saan", std::process::id()));
        pattern.save_to_file(&path).unwrap();
        assert_eq!(ScenePattern::load_from_file(&path).unwrap().entities.len(), 1);
        assert!(!path.with_extension("saan.tmp").exists());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn default_hd2d_scene_hydrates_into_world() {
        let scene = ScenePattern::default_hd2d_diorama("Test Diorama");
        let mut world = World::new();
        let ids = scene.weave_into_world(&mut world);

        assert_eq!(ids.len(), 8);
        assert_eq!(world.entity_count(), 8);
        assert_eq!(world.query::<Sprite25D>().count(), 3);
        assert_eq!(world.query::<Mesh3D>().count(), 2);
        assert_eq!(world.query::<CameraRig>().count(), 1);
        assert_eq!(world.query::<AudioEmitter3D>().count(), 3);
        assert_eq!(world.query::<EventWeftStrand>().count(), 1);

        // Test extracting back to ScenePattern
        let extracted = ScenePattern::extract_from_world(&world, "Extracted Title", "Extracted Description");
        assert_eq!(extracted.title, "Extracted Title");
        assert_eq!(extracted.entities.len(), 7); // 7 user entities, excluding internal event bus
    }

    #[test]
    fn arpg_shrine_clash_scene_hydrates_and_extracts_combat_strands() {
        let scene = ScenePattern::arpg_shrine_clash("ARPG Test Clash");
        let mut world = World::new();
        let ids = scene.weave_into_world(&mut world);

        assert_eq!(ids.len(), 10); // 9 scene entities + 1 event bus
        assert_eq!(world.query::<HealthStrand>().count(), 3); // Hero + 2 enemies
        assert_eq!(world.query::<ActionStateStrand>().count(), 3);
        assert_eq!(world.query::<HurtboxStrand>().count(), 3);
        assert_eq!(world.query::<Mesh3D>().count(), 3); // Ground + Plateau + Voxel Shrine
        assert_eq!(world.query::<Sprite25D>().count(), 4); // Hero + 2 enemies + Tree

        // Extract back to ScenePattern
        let extracted = ScenePattern::extract_from_world(&world, "Extracted ARPG", "Extracted Clash");
        assert_eq!(extracted.entities.len(), 9);

        let hero = extracted.entities.iter().find(|e| e.name == "hero_wanderer").expect("Hero exists");
        assert!(hero.health.is_some());
        assert_eq!(hero.health.as_ref().unwrap().max, 100.0);
        assert!(hero.action_state.is_some());
        assert!(hero.hurtbox.is_some());
        assert_eq!(hero.hurtbox.as_ref().unwrap().team, 0);

        let stalker = extracted.entities.iter().find(|e| e.name == "shadow_stalker_alpha").expect("Enemy exists");
        assert!(stalker.health.is_some());
        assert_eq!(stalker.health.as_ref().unwrap().max, 60.0);
        assert!(stalker.hurtbox.is_some());
        assert_eq!(stalker.hurtbox.as_ref().unwrap().team, 1);
    }
}
