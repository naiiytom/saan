//! # `saan_spatial` — 2.5D & 3D Spatial Physics, Navigation, Collision & Commanding
//!
//! Provides spatial systems woven into the [`saan_core::Loom`] DAG:
//! - [`SpatialCollisionWeftSystem`]: Resolves 3D AABB & CylinderY collisions for 2.5D sprites moving in 3D space,
//!   including automatic stair/ledge step-up (`max_step_height`) and ground-plane snapping.
//! - [`CameraOcclusionWeftSystem`]: Casts a 3D ray from the active [`CameraRig`] to the hero entity and smoothly
//!   fades any occluding 2.5D/3D obstacles marked with `fade_when_occluding_camera`.
//! - [`GridMap3D`]: 3D multi-height tilemap grid with discrete A* pathfinding and continuous flow-field navigation.
//! - [`AgentCommandingWeftSystem`]: Drives hero action, RTS unit squads, and turn-based tactical pawns.

pub mod combat;
pub mod commanding;
pub mod navigation;

pub use combat::{
    combat_shapes_overlap, ground_speed, in_lantern_light, sound, spawn_burst, spawn_melee_hitbox,
    spawn_projectile, spawn_spell_projectile, ActionStateWeftSystem, CombatWeftSystem, Projectile,
};
pub use commanding::{
    select_entities_in_rect, AgentCommandingWeftSystem, AgentController, ControllerMode,
    SelectionStrand, UnitOrder,
};
pub use navigation::{height_at, steer, update_nav_field, walkable_grid, FlowField25D, GridMap3D, NavFieldStrand, TileData, TileType};

use glam::Vec3;
use saan_core::{
    Access, CameraFollow, CameraProjection, CameraRig, Collider3D, EntityId, EventWeftStrand, GameplayEvent, Loom,
    LoomError, Mesh3D, NameStrand, Sprite25D, Transform, Velocity, WeftSystem, World,
};

const GRAVITY: f32 = 22.0;

/// Registers the standard 2.5D/3D spatial collision, navigation, commanding, combat and camera occlusion Weft systems onto `loom`,
/// wired in deterministic topological order with zero tension hazards.
pub fn register_spatial_systems(loom: &mut Loom) -> Result<(), LoomError> {
    loom.add_system(AgentCommandingWeftSystem)?;
    loom.add_system(ActionStateWeftSystem)?;
    loom.add_system(SpatialCollisionWeftSystem)?;
    loom.add_system(CombatWeftSystem)?;
    loom.add_system(CameraFollowWeftSystem)?;
    loom.add_system(CameraOcclusionWeftSystem)?;

    loom.add_ordering("agent_commanding_weft", "action_state_weft")?;
    if loom.has_system("camera_orbit_input") {
        loom.add_ordering("camera_orbit_input", "action_state_weft")?;
    }
    loom.add_ordering("action_state_weft", "velocity_kinematics")?;
    if loom.has_system("flipbook_sprite_animation") {
        loom.add_ordering("action_state_weft", "flipbook_sprite_animation")?;
    }
    loom.add_ordering("velocity_kinematics", "spatial_collision_3d")?;
    loom.add_ordering("spatial_collision_3d", "combat_resolution_weft")?;
    loom.add_ordering("combat_resolution_weft", "camera_follow")?;
    loom.add_ordering("camera_follow", "camera_occlusion_fade")?;
    loom.add_ordering("camera_follow", "positional_audio_3d")?;
    loom.add_ordering("flipbook_sprite_animation", "combat_resolution_weft")?;
    if loom.has_system("stage_direction") {
        loom.add_ordering("stage_direction", "action_state_weft")?;
    }
    loom.add_ordering("combat_resolution_weft", "positional_audio_3d")?;
    if loom.has_system("particle_simulation_weft") {
        loom.add_ordering("combat_resolution_weft", "particle_simulation_weft")?;
    }
    if loom.has_system("fog_of_war_update") {
        loom.add_ordering("spatial_collision_3d", "fog_of_war_update")?;
    }
    loom.add_ordering("camera_orbit_input", "camera_occlusion_fade")?;
    loom.add_ordering("flipbook_sprite_animation", "camera_occlusion_fade")?;
    Ok(())
}

/// Ray-AABB intersection test using the slab method.
/// Returns `Some(t_near)` if the segment from `origin` along `dir` (with length `max_dist`) intersects `[min, max]`.
pub fn ray_intersects_aabb(origin: Vec3, dir: Vec3, max_dist: f32, min: Vec3, max: Vec3) -> Option<f32> {
    let mut tmin = 0.0f32;
    let mut tmax = max_dist;

    for axis in 0..3 {
        let o = origin[axis];
        let d = dir[axis];
        let bmin = min[axis];
        let bmax = max[axis];

        if d.abs() < 1e-6 {
            if o < bmin || o > bmax {
                return None;
            }
        } else {
            let inv_d = 1.0 / d;
            let mut t1 = (bmin - o) * inv_d;
            let mut t2 = (bmax - o) * inv_d;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            tmin = tmin.max(t1);
            tmax = tmax.min(t2);
            if tmin > tmax {
                return None;
            }
        }
    }

    Some(tmin)
}

/// Where a world-space ray `(origin, dir)` meets the horizontal plane `y = plane_y`.
pub fn ray_ground_intersection(origin: Vec3, dir: Vec3, plane_y: f32) -> Option<Vec3> {
    if dir.y.abs() < 1e-5 {
        return None;
    }
    let t = (plane_y - origin.y) / dir.y;
    (t >= 0.0).then(|| origin + dir * t)
}

/// Computes the minimum translation vector (MTV) in XZ or step-up in Y to separate a dynamic ` (dyn_min, dyn_max)`
/// AABB from a static `(stat_min, stat_max)` AABB.
pub fn resolve_aabb_vs_static(
    dyn_pos: Vec3,
    dyn_collider: &Collider3D,
    stat_min: Vec3,
    stat_max: Vec3,
) -> Vec3 {
    let (dmin, dmax) = dyn_collider.world_aabb(dyn_pos);

    let overlap_x = (dmax.x.min(stat_max.x) - dmin.x.max(stat_min.x)).max(0.0);
    let overlap_y = (dmax.y.min(stat_max.y) - dmin.y.max(stat_min.y)).max(0.0);
    let overlap_z = (dmax.z.min(stat_max.z) - dmin.z.max(stat_min.z)).max(0.0);

    if overlap_x <= 0.0 || overlap_y <= 0.0 || overlap_z <= 0.0 {
        return dyn_pos;
    }

    // Check if the obstacle top surface is within `max_step_height` above the dynamic entity's feet (`dmin.y`)
    let step_up_needed = stat_max.y - dmin.y;
    if step_up_needed > 0.0 && step_up_needed <= dyn_collider.max_step_height {
        let mut stepped = dyn_pos;
        stepped.y += step_up_needed;
        return stepped;
    }

    // Otherwise push horizontally along the shallowest XZ penetration axis
    let center_d = (dmin + dmax) * 0.5;
    let center_s = (stat_min + stat_max) * 0.5;
    let mut resolved = dyn_pos;

    if overlap_x < overlap_z {
        if center_d.x < center_s.x {
            resolved.x -= overlap_x;
        } else {
            resolved.x += overlap_x;
        }
    } else if center_d.z < center_s.z {
        resolved.z -= overlap_z;
    } else {
        resolved.z += overlap_z;
    }

    resolved
}

/// Weft system that resolves 2.5D/3D collisions, stair/ledge step-ups, and ground-plane clamping.
pub struct SpatialCollisionWeftSystem;

impl WeftSystem for SpatialCollisionWeftSystem {
    fn name(&self) -> &'static str {
        "spatial_collision_3d"
    }

    fn access(&self) -> Access {
        Access::new()
            .reads::<Collider3D>()
            .reads::<NameStrand>()
            .writes::<EventWeftStrand>()
            .writes::<Transform>()
            .writes::<Velocity>()
    }

    fn weave(&mut self, world: &mut World, dt: f32) {
        let mut static_boxes: Vec<(String, Vec3, Vec3)> = Vec::new();
        let mut dynamic_entities: Vec<(EntityId, String, Collider3D, Vec3)> = Vec::new();

        for (entity, col) in world.query::<Collider3D>() {
            let Some(transform) = world.get_strand::<Transform>(entity) else {
                continue;
            };
            let label = world
                .get_strand::<NameStrand>(entity)
                .map(|n| n.0.clone())
                .unwrap_or_else(|| entity.to_string());
            if col.is_static {
                let (bmin, bmax) = col.world_aabb(transform.translation);
                static_boxes.push((label, bmin, bmax));
            } else {
                dynamic_entities.push((entity, label, *col, transform.translation));
            }
        }

        // Nothing falls below the lowest surface, or below zero in a scene without sunken ground.
        let floor = static_boxes.iter().map(|(_, _, max)| max.y).fold(0.0f32, f32::min);
        let mut events = Vec::new();
        push_apart(&mut dynamic_entities);

        for (dyn_entity, dyn_label, dyn_col, mut pos) in dynamic_entities {
            let mut fall_speed = world.get_strand::<Velocity>(dyn_entity).map_or(0.0, |v| v.linear.y) - GRAVITY * dt;

            for (stat_label, stat_min, stat_max) in &static_boxes {
                let prev = pos;
                pos = resolve_aabb_vs_static(pos, &dyn_col, *stat_min, *stat_max);
                if (pos - prev).length_squared() > 1e-6 {
                    if (pos.y - prev.y).abs() > 1e-4 {
                        events.push(GameplayEvent::SteppedUp {
                            entity: dyn_label.clone(),
                            step_height: pos.y - prev.y,
                        });
                    } else {
                        events.push(GameplayEvent::CollisionContact {
                            dynamic_entity: dyn_label.clone(),
                            obstacle_entity: stat_label.clone(),
                            contact_point: pos,
                        });
                    }
                }
            }

            // Stand on the highest surface underfoot, following it down stairs instead of hopping off each one.
            let (min, max) = dyn_col.world_aabb(pos);
            let ground = static_boxes
                .iter()
                .filter(|(_, lo, hi)| {
                    hi.y <= min.y + 0.01 && lo.x < max.x && hi.x > min.x && lo.z < max.z && hi.z > min.z
                })
                .map(|(_, _, hi)| hi.y)
                .fold(floor, f32::max);
            let drop = min.y - ground;
            if fall_speed <= 0.0 && drop <= dyn_col.max_step_height.max(-fall_speed * dt) {
                pos.y -= drop;
                fall_speed = 0.0;
            }

            if let Some(transform) = world.get_strand_mut::<Transform>(dyn_entity) {
                transform.translation = pos;
            }
            if let Some(velocity) = world.get_strand_mut::<Velocity>(dyn_entity) {
                velocity.linear.y = fall_speed;
            }
        }

        if !events.is_empty()
            && let Some((_, bus)) = world.query_mut::<EventWeftStrand>().next()
        {
            for ev in events {
                bus.publish(ev);
            }
        }
    }
}

/// Keeps characters from standing inside each other.
fn push_apart(bodies: &mut [(EntityId, String, Collider3D, Vec3)]) {
    for i in 1..bodies.len() {
        let (before, rest) = bodies.split_at_mut(i);
        let (_, _, col_a, a) = &mut rest[0];
        for (_, _, col_b, b) in before {
            let ((min_a, max_a), (min_b, max_b)) = (col_a.world_aabb(*a), col_b.world_aabb(*b));
            if min_a.y >= max_b.y || min_b.y >= max_a.y {
                continue;
            }
            let reach = (max_a.x - min_a.x + max_b.x - min_b.x) * 0.5;
            let mut gap = Vec3::new(a.x - b.x, 0.0, a.z - b.z);
            let distance = gap.length();
            if distance < reach {
                gap = if distance > 1e-4 { gap / distance } else { Vec3::X };
                let push = gap * (reach - distance) * 0.25;
                *a += push;
                *b -= push;
            }
        }
    }
}

/// Weft system that keeps a [`CameraRig`] on its [`CameraFollow`] target and the tilt focus on the target too.
pub struct CameraFollowWeftSystem;

impl WeftSystem for CameraFollowWeftSystem {
    fn name(&self) -> &'static str {
        "camera_follow"
    }

    fn access(&self) -> Access {
        Access::new().reads::<NameStrand>().reads::<Transform>().writes::<CameraFollow>().writes::<CameraRig>()
    }

    fn weave(&mut self, world: &mut World, dt: f32) {
        let follows: Vec<(EntityId, CameraFollow)> =
            world.query::<CameraFollow>().map(|(e, f)| (e, f.clone())).collect();
        for (entity, follow) in follows {
            let target = world
                .query_pair::<NameStrand, Transform>()
                .into_iter()
                .find(|(_, name, _)| name.0 == follow.target)
                .map(|(_, _, t)| t.translation + Vec3::Y * follow.height);
            if let Some(goal) = target
                && let Some(cam) = world.get_strand_mut::<CameraRig>(entity)
            {
                let step = (goal - cam.target) * (1.0 - (-follow.stiffness * dt).exp());
                cam.target += step;
                cam.eye += step;
                if let CameraProjection::DioramaTilt { focus_distance, .. } = &mut cam.projection {
                    *focus_distance = cam.eye.distance(goal);
                }
            }
            if let Some(follow) = world.get_strand_mut::<CameraFollow>(entity) {
                follow.shake *= (-9.0 * dt).exp();
                if follow.shake < 0.002 {
                    follow.shake = 0.0;
                }
            }
        }
    }
}

/// Weft system that casts a ray from [`CameraRig::eye`] to the hero entity and fades occluding foreground props.
pub struct CameraOcclusionWeftSystem;

impl WeftSystem for CameraOcclusionWeftSystem {
    fn name(&self) -> &'static str {
        "camera_occlusion_fade"
    }

    fn access(&self) -> Access {
        Access::new()
            .reads::<CameraRig>()
            .reads::<Collider3D>()
            .reads::<NameStrand>()
            .reads::<Transform>()
            .writes::<Mesh3D>()
            .writes::<Sprite25D>()
    }

    fn weave(&mut self, world: &mut World, _dt: f32) {
        let Some((_, &camera)) = world.query::<CameraRig>().next() else {
            return;
        };

        // Find the primary dynamic/hero target position (or fallback to camera target)
        let hero_pos = world
            .query::<NameStrand>()
            .find(|(_, name)| name.0.contains("hero"))
            .and_then(|(e, _)| world.get_strand::<Transform>(e))
            .map(|t| t.translation + Vec3::new(0.0, 0.9, 0.0))
            .unwrap_or(camera.target);

        let to_hero = hero_pos - camera.eye;
        let max_dist = to_hero.length();
        if max_dist < 1e-4 {
            return;
        }
        let ray_dir = to_hero / max_dist;

        let mut fade_states: Vec<(EntityId, bool)> = Vec::new();
        for (entity, col) in world.query::<Collider3D>() {
            if !col.fade_when_occluding_camera {
                continue;
            }
            let Some(transform) = world.get_strand::<Transform>(entity) else {
                continue;
            };
            let (bmin, bmax) = col.world_aabb(transform.translation);
            let occluded = ray_intersects_aabb(camera.eye, ray_dir, max_dist * 0.96, bmin, bmax).is_some();
            fade_states.push((entity, occluded));
        }

        for (entity, is_occluding) in fade_states {
            let target_alpha = if is_occluding { 0.35 } else { 1.0 };
            if let Some(sprite) = world.get_strand_mut::<Sprite25D>(entity) {
                sprite.tint.w = target_alpha;
            }
            if let Some(mesh) = world.get_strand_mut::<Mesh3D>(entity) {
                mesh.material.base_color.w = target_alpha;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use saan_core::{ColliderShape, Velocity};

    #[test]
    fn spatial_systems_weave_cleanly_with_zero_tension_hazards() {
        let mut loom = Loom::with_default_gameplay();
        register_spatial_systems(&mut loom).unwrap();

        let report = loom.inspect_tension();
        assert!(report.is_taut(), "Expected taut Loom DAG, got hazards: {:?}", report.hazards);
        assert_eq!(report.system_count, 13);
    }

    #[test]
    fn dynamic_cylinder_steps_up_low_ledge_and_slides_against_tall_wall() {
        let dyn_col = Collider3D {
            shape: ColliderShape::CylinderY {
                radius: 0.5,
                height: 1.8,
            },
            is_static: false,
            max_step_height: 0.45,
            fade_when_occluding_camera: false,
        };

        // Low step (height 0.35m <= max_step_height 0.45m) -> steps up onto y = 0.35
        let stepped = resolve_aabb_vs_static(
            Vec3::new(0.0, 0.0, 0.0),
            &dyn_col,
            Vec3::new(-1.0, 0.0, -1.0),
            Vec3::new(1.0, 0.35, 1.0),
        );
        assert!((stepped.y - 0.35).abs() < 1e-4);

        // Tall altar wall (height 1.5m > max_step_height 0.45m) -> pushed out horizontally along Z
        let pushed = resolve_aabb_vs_static(
            Vec3::new(0.0, 0.0, 0.8),
            &dyn_col,
            Vec3::new(-1.0, 0.0, -1.0),
            Vec3::new(1.0, 1.5, 0.5),
        );
        assert!((pushed.y - 0.0).abs() < 1e-4);
        assert!(pushed.z >= 1.0 - 1e-4);
    }

    #[test]
    fn camera_raycast_fades_occluding_foreground_tree() {
        let mut world = World::new();
        let cam_e = world.spawn();
        world.weave_strand(
            cam_e,
            CameraRig {
                eye: Vec3::new(0.0, 2.0, 10.0),
                target: Vec3::ZERO,
                ..Default::default()
            },
        );

        let hero_e = world.spawn();
        world
            .weave_strand(hero_e, NameStrand("wanderer_hero_25d".into()))
            .weave_strand(hero_e, Transform::from_xyz(0.0, 0.0, 0.0))
            .weave_strand(hero_e, Velocity::default());

        // Tree directly between camera (z=10) and hero (z=0) at z=5
        let tree_e = world.spawn();
        world
            .weave_strand(tree_e, Transform::from_xyz(0.0, 0.0, 5.0))
            .weave_strand(
                tree_e,
                Collider3D {
                    shape: ColliderShape::CylinderY {
                        radius: 1.0,
                        height: 4.0,
                    },
                    is_static: true,
                    max_step_height: 0.0,
                    fade_when_occluding_camera: true,
                },
            )
            .weave_strand(tree_e, Sprite25D::default());

        let mut sys = CameraOcclusionWeftSystem;
        sys.weave(&mut world, 0.016);

        let tree_sprite = world.get_strand::<Sprite25D>(tree_e).unwrap();
        assert!((tree_sprite.tint.w - 0.35).abs() < 1e-4);
    }

    #[test]
    fn grid_a_star_navigates_elevated_terrain_and_respects_walls() {
        let mut grid = GridMap3D::new(5, 5, 1.0, Vec3::ZERO);
        // Put a wall at (2, 0), (2, 1), (2, 2)
        grid.set_tile(2, 0, TileData { walkable: false, ..Default::default() });
        grid.set_tile(2, 1, TileData { walkable: false, ..Default::default() });
        grid.set_tile(2, 2, TileData { walkable: false, ..Default::default() });

        // Elevated step at (1, 3)
        grid.set_tile(1, 3, TileData { elevation: 0.5, ..Default::default() });

        let path = grid.find_path_a_star((0, 1), (4, 1), 1.0).unwrap();
        assert_eq!(*path.first().unwrap(), (0, 1));
        assert_eq!(*path.last().unwrap(), (4, 1));
        // Path should loop around the wall (y >= 3)
        assert!(path.iter().any(|p| p.1 >= 3));
    }

    #[test]
    fn flow_field_steers_rts_squad_towards_target() {
        let grid = GridMap3D::new(8, 8, 1.0, Vec3::ZERO);
        let flow = FlowField25D::build(&grid, (0, 0));

        let steer = flow.sample_steering(Vec3::new(4.5, 0.0, 0.5));
        // At (4, 0) steering towards (0, 0) should have negative X direction
        assert!(steer.x < 0.0);
    }

    #[test]
    fn rts_squad_executes_move_order() {
        let mut world = World::new();
        let unit_e = world.spawn();
        world
            .weave_strand(unit_e, Transform::from_xyz(0.0, 0.0, 0.0))
            .weave_strand(unit_e, Velocity::default())
            .weave_strand(
                unit_e,
                AgentController {
                    mode: ControllerMode::RtsSquad {
                        squad_id: 1,
                        move_speed: 4.0,
                        current_order: Some(UnitOrder::MoveTo(Vec3::new(10.0, 0.0, 0.0))),
                        order_queue: Vec::new(),
                    },
                },
            );

        let mut sys = AgentCommandingWeftSystem;
        sys.weave(&mut world, 0.016);

        let v = world.get_strand::<Velocity>(unit_e).unwrap();
        assert!(v.linear.x > 3.9);
    }

    fn block(world: &mut World, x: [f32; 2], z: [f32; 2], top: f32) -> EntityId {
        let half = Vec3::new((x[1] - x[0]) * 0.5, 0.5, (z[1] - z[0]) * 0.5);
        let e = world.spawn();
        world
            .weave_strand(e, Transform::from_xyz((x[0] + x[1]) * 0.5, top - 0.5, (z[0] + z[1]) * 0.5))
            .weave_strand(
                e,
                Collider3D {
                    shape: ColliderShape::Aabb3D { half_extents: half },
                    is_static: true,
                    max_step_height: 0.0,
                    fade_when_occluding_camera: false,
                },
            );
        e
    }

    fn walker(world: &mut World, at: Vec3) -> EntityId {
        let e = world.spawn();
        world
            .weave_strand(e, Transform { translation: at, ..Default::default() })
            .weave_strand(e, Velocity::default())
            .weave_strand(
                e,
                Collider3D {
                    shape: ColliderShape::CylinderY { radius: 0.35, height: 1.6 },
                    is_static: false,
                    max_step_height: 0.45,
                    fade_when_occluding_camera: false,
                },
            );
        e
    }

    #[test]
    fn a_walker_climbs_stairs_from_a_sunken_pond_and_comes_back_down() {
        let mut world = World::new();
        block(&mut world, [-6.0, 0.0], [-2.0, 2.0], -0.4);
        block(&mut world, [0.0, 3.0], [-2.0, 2.0], 0.0);
        block(&mut world, [3.0, 3.5], [-2.0, 2.0], 0.4);
        block(&mut world, [3.5, 4.0], [-2.0, 2.0], 0.8);
        block(&mut world, [4.0, 9.0], [-2.0, 2.0], 1.2);
        let e = walker(&mut world, Vec3::new(-3.0, 2.0, 0.0));

        let mut heights = Vec::new();
        for (speed, ticks) in [(0.0, 60), (4.0, 150), (-4.0, 150)] {
            for _ in 0..ticks {
                world.get_strand_mut::<Velocity>(e).unwrap().linear.x = speed;
                saan_core::VelocityKinematicsSystem.weave(&mut world, 1.0 / 60.0);
                SpatialCollisionWeftSystem.weave(&mut world, 1.0 / 60.0);
            }
            heights.push(world.get_strand::<Transform>(e).unwrap().translation.y);
        }
        for (got, want) in heights.iter().zip([-0.4, 1.2, -0.4]) {
            assert!((got - want).abs() < 1e-3, "{heights:?}");
        }
    }

    #[test]
    fn a_pillar_stops_orbs_until_it_collapses() {
        let mut world = World::new();
        let caster = world.spawn();
        let pillar = world.spawn();
        world
            .weave_strand(pillar, Transform::from_xyz(3.0, 0.0, 0.0))
            .weave_strand(
                pillar,
                Collider3D {
                    shape: ColliderShape::CylinderY { radius: 0.45, height: 3.0 },
                    is_static: true,
                    max_step_height: 0.0,
                    fade_when_occluding_camera: false,
                },
            )
            .weave_strand(
                pillar,
                saan_core::ChipStrand { chips: vec![], hits_left: Some(2), collapsed: false, debris_color: [1.0; 4] },
            );
        let fire = |world: &mut World| {
            let orb = spawn_spell_projectile(world, caster, 0, Vec3::ZERO, glam::Vec2::X);
            let mut furthest = 0.0f32;
            while let Some(t) = world.get_strand::<Transform>(orb) {
                furthest = furthest.max(t.translation.x);
                saan_core::VelocityKinematicsSystem.weave(world, 1.0 / 60.0);
                CombatWeftSystem.weave(world, 1.0 / 60.0);
            }
            furthest
        };
        assert!(fire(&mut world) < 3.0);
        assert_eq!(world.get_strand::<saan_core::ChipStrand>(pillar).unwrap().chips.len(), 1);
        assert!(fire(&mut world) < 3.0);
        assert!(world.get_strand::<saan_core::ChipStrand>(pillar).unwrap().collapsed);
        assert!(fire(&mut world) > 8.0);
    }

    #[test]
    fn lantern_light_slows_only_enemies() {
        let mut world = World::new();
        let e = world.spawn();
        world
            .weave_strand(e, Transform::default())
            .weave_strand(e, saan_core::LanternStrand { lit: true, radius: 4.0 });
        assert_eq!(ground_speed(&world, Vec3::X, 1), 0.6);
        assert_eq!(ground_speed(&world, Vec3::X, 0), 1.0);
        assert_eq!(ground_speed(&world, Vec3::X * 5.0, 1), 1.0);
    }

    #[test]
    fn the_pointer_finds_the_ground_in_any_window_shape_and_projection() {
        let diorama = CameraRig::default();
        let flat = CameraRig { projection: CameraProjection::Orthographic { vertical_size: 12.0 }, ..diorama };
        for camera in [diorama, flat] {
            for size in [glam::vec2(1280.0, 720.0), glam::vec2(600.0, 900.0)] {
                let (origin, dir) = camera.ray_at(size * 0.5, size);
                let ahead = ray_ground_intersection(origin, dir, camera.target.y).unwrap();
                assert!(ahead.distance(camera.target) < 0.01, "the middle of the view is what the camera looks at");

                let pixel = size * glam::vec2(0.2, 0.8);
                let (origin, dir) = camera.ray_at(pixel, size);
                let ground = ray_ground_intersection(origin, dir, 0.5).unwrap();
                assert!((ground.y - 0.5).abs() < 0.01 && ground.x < 0.0 && ground.z > ahead.z);
                assert!(camera.pixel_of(ground, size).unwrap().distance(pixel) < 0.1);
            }
        }
        assert_eq!(ray_ground_intersection(Vec3::Y, Vec3::Y, 0.0), None, "looking at the sky");
        let behind = diorama.eye + (diorama.eye - diorama.target);
        assert_eq!(diorama.pixel_of(behind, glam::vec2(1280.0, 720.0)), None);
    }

    #[test]
    fn enemies_route_around_walls() {
        let mut world = World::new();
        block(&mut world, [-5.0, 5.0], [-5.0, 5.0], 0.0);
        block(&mut world, [-3.0, 5.0], [-0.5, 0.5], 3.0);
        let target = Vec3::new(3.0, 0.0, 3.0);
        update_nav_field(&mut world, target);
        // Directly below the wall the only way past is west, away from the target.
        assert!(steer(&world, Vec3::new(1.0, 0.0, -1.0), target).x < -0.5);
    }
}
