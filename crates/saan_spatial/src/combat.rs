//! # `saan_spatial::combat` — Real-Time Action RPG Combat, Hitbox/Hurtbox & State Machine Systems
//!
//! Provides deterministic Weft systems for real-time 2.5D combat:
//! - [`ActionStateWeftSystem`]: Manages player/enemy action state transitions (`Idle`, `Move`, `Dash`, `Attack`, `Hurt`, `Dead`),
//!   handles input buffering, combo attacks, dodge rolls, and sprite flipbook synchronization.
//! - [`CombatWeftSystem`]: Evaluates geometric overlaps between active [`HitboxStrand`] and vulnerable [`HurtboxStrand`],
//!   applies damage to [`HealthStrand`], injects knockback impulse into [`Velocity`], grants i-frames, and publishes [`GameplayEvent::CombatHit`].

use glam::{Vec2, Vec3, Vec4};
use saan_core::{
    Access, ActionState, ActionStateStrand, BillboardMode, CameraFollow, CameraRig, ChipStrand, Collider3D,
    CombatShape, EntityId, EventWeftStrand, FlipbookStrand, GameplayEvent, HealthStrand, HitboxStrand,
    HurtboxStrand, InputStrand, LanternStrand, LifetimeStrand, Mesh3D, MeshPrimitive, NameStrand, ParticleData,
    ParticleEmitter3D, PointLight, Sprite25D, StageStrand, Transform, Velocity, WeftSystem, World,
};

const DASH_COOLDOWN: f32 = 0.45;
const SPELL_COOLDOWN: f32 = 0.6;
/// Poise above this shrinks knockback in proportion.
const NORMAL_POISE: f32 = 10.0;
/// Bodies this heavy are not interrupted by hits.
const UNSTAGGERED_POISE: f32 = 50.0;
/// How long a defeated enemy takes to fade away.
const FADE_SECONDS: f32 = 0.6;
/// Each chip rebuilds the prop's mesh, so a prop stops taking new ones here.
const MAX_CHIPS: usize = 24;

/// Evaluates whether two combat shapes overlap in 3D world space.
pub fn combat_shapes_overlap(shape_a: &CombatShape, pos_a: Vec3, shape_b: &CombatShape, pos_b: Vec3) -> bool {
    match (shape_a, shape_b) {
        (CombatShape::CylinderY { radius: r_a, height: h_a }, CombatShape::CylinderY { radius: r_b, height: h_b }) => {
            let dx = pos_a.x - pos_b.x;
            let dz = pos_a.z - pos_b.z;
            let dist_sq_xz = dx * dx + dz * dz;
            let rad_sum = r_a + r_b;
            if dist_sq_xz > rad_sum * rad_sum {
                return false;
            }
            pos_a.y < (pos_b.y + h_b) && (pos_a.y + h_a) > pos_b.y
        }
        (CombatShape::Sphere { radius: r_a }, CombatShape::Sphere { radius: r_b }) => {
            pos_a.distance_squared(pos_b) <= (r_a + r_b) * (r_a + r_b)
        }
        (CombatShape::Aabb { half_extents: h_a }, CombatShape::Aabb { half_extents: h_b }) => {
            (pos_a.x - pos_b.x).abs() <= (h_a.x + h_b.x)
                && (pos_a.y - pos_b.y).abs() <= (h_a.y + h_b.y)
                && (pos_a.z - pos_b.z).abs() <= (h_a.z + h_b.z)
        }
        // Approximate cross-shape overlaps via bounding spheres
        (a, b) => {
            let r_a = match a {
                CombatShape::CylinderY { radius, height } => radius.max(*height * 0.5),
                CombatShape::Sphere { radius } => *radius,
                CombatShape::Aabb { half_extents } => half_extents.length(),
            };
            let r_b = match b {
                CombatShape::CylinderY { radius, height } => radius.max(*height * 0.5),
                CombatShape::Sphere { radius } => *radius,
                CombatShape::Aabb { half_extents } => half_extents.length(),
            };
            pos_a.distance_squared(pos_b) <= (r_a + r_b) * (r_a + r_b)
        }
    }
}

/// Spawns a transient melee attack hitbox, drawn as a slash arc, in front of the attacking entity.
pub fn spawn_melee_hitbox(
    world: &mut World,
    owner: EntityId,
    team: u8,
    owner_pos: Vec3,
    facing: Vec2,
    combo_index: u32,
) -> EntityId {
    let (power, reach) = world
        .get_strand::<ActionStateStrand>(owner)
        .map_or((1.0, 1.0), |a| (a.attack_power, a.attack_reach));
    let mirrored = world.get_strand::<Sprite25D>(owner).is_some_and(|s| s.flip_x);
    let facing_norm = facing.normalize_or_zero();
    let forward_3d = Vec3::new(facing_norm.x, 0.0, facing_norm.y);
    let hit_pos = owner_pos + forward_3d * 1.1 * reach + Vec3::new(0.0, 0.4, 0.0);

    let damage = (20.0 + (combo_index as f32) * 10.0) * power;
    let knockback_mag = 6.0 + (combo_index as f32) * 2.5;
    let knockback = forward_3d * knockback_mag + Vec3::new(0.0, 1.5, 0.0);
    let radius = (0.9 + (combo_index as f32) * 0.15) * reach;

    let hitbox = HitboxStrand::new(
        owner,
        team,
        damage,
        knockback,
        CombatShape::CylinderY { radius, height: 1.2 * reach },
        0.14, // Brief 140ms hitbox window
    );

    let hitbox_entity = world.spawn();
    world
        .weave_strand(hitbox_entity, NameStrand(format!("melee_hitbox_combo_{combo_index}")))
        .weave_strand(hitbox_entity, Transform::from_xyz(hit_pos.x, hit_pos.y, hit_pos.z))
        .weave_strand(hitbox_entity, hitbox)
        .weave_strand(
            hitbox_entity,
            Sprite25D {
                texture_id: "sprites/slash.png".to_string(),
                size: Vec2::splat(radius * 1.9),
                pivot: Vec2::new(0.5, 0.3),
                casts_shadow: false,
                tint: if team == 0 { Vec4::ONE } else { Vec4::new(0.85, 0.45, 1.0, 1.0) },
                depth_bias: 0.3,
                emissive_strength: 1.6,
                flip_x: mirrored,
                ..Default::default()
            },
        );
    hitbox_entity
}

/// A glowing orb that damages the first hurtbox it meets and stops at walls.
#[derive(Debug, Clone, Copy)]
pub struct Projectile {
    pub team: u8,
    pub origin: Vec3,
    pub velocity: Vec3,
    pub damage: f32,
    pub radius: f32,
    pub lifetime: f32,
    pub color: Vec3,
    pub texture: &'static str,
}

pub fn spawn_projectile(world: &mut World, owner: EntityId, shot: Projectile) -> EntityId {
    let mut hitbox = HitboxStrand::new(
        owner,
        shot.team,
        shot.damage,
        Vec3::new(shot.velocity.x, 0.0, shot.velocity.z).normalize_or_zero() * 6.0 + Vec3::Y,
        CombatShape::Sphere { radius: shot.radius },
        shot.lifetime,
    );
    hitbox.destroy_on_hit = true;

    let orb = world.spawn();
    world
        .weave_strand(orb, NameStrand("projectile_orb".to_string()))
        .weave_strand(orb, Transform { translation: shot.origin, ..Default::default() })
        .weave_strand(orb, Velocity { linear: shot.velocity, angular_y: 0.0 })
        .weave_strand(orb, hitbox)
        .weave_strand(
            orb,
            Sprite25D {
                texture_id: shot.texture.to_string(),
                size: Vec2::splat(shot.radius * 1.3),
                pivot: Vec2::new(0.5, 0.5),
                billboard: BillboardMode::Spherical,
                casts_shadow: false,
                tint: shot.color.lerp(Vec3::ONE, 0.4).extend(1.0),
                depth_bias: 0.02,
                emissive_strength: 2.5,
                ..Default::default()
            },
        )
        .weave_strand(orb, PointLight { color: shot.color, intensity: 3.0, radius: 4.0 });
    orb
}

/// Spawns the hero's spirit orb flying along `facing`.
pub fn spawn_spell_projectile(
    world: &mut World,
    owner: EntityId,
    team: u8,
    owner_pos: Vec3,
    facing: Vec2,
) -> EntityId {
    let dir2 = if facing.length_squared() > 1e-4 { facing.normalize() } else { Vec2::new(0.0, -1.0) };
    let forward = Vec3::new(dir2.x, 0.0, dir2.y);
    spawn_projectile(
        world,
        owner,
        Projectile {
            team,
            origin: owner_pos + forward * 0.9 + Vec3::new(0.0, 0.9, 0.0),
            velocity: forward * 13.0,
            damage: 35.0,
            radius: 0.55,
            lifetime: 1.6,
            color: Vec3::new(0.35, 0.85, 1.0),
            texture: "sprites/spirit_wisp.png",
        },
    )
}

/// Throws a one-off burst of glowing or stone particles from `origin`.
pub fn spawn_burst(world: &mut World, origin: Vec3, color: [f32; 4], count: usize, speed: f32) -> EntityId {
    let particles = (0..count)
        .map(|i| {
            // Golden-angle spread: even, and identical on every replay.
            let angle = i as f32 * 2.399_963;
            let lift = (i as f32 * 0.618).fract();
            let life = 0.45 + lift * 0.4;
            ParticleData {
                position: origin,
                velocity: Vec3::new(angle.cos(), 0.6 + lift, angle.sin()) * speed * (0.5 + 0.5 * lift),
                lifetime_left: life,
                max_lifetime: life,
                size: 0.08 + 0.07 * (i as f32 * 0.37).fract(),
                color,
            }
        })
        .collect();
    let burst = world.spawn();
    world
        .weave_strand(burst, NameStrand("burst".to_string()))
        .weave_strand(burst, Transform { translation: origin, ..Default::default() })
        .weave_strand(
            burst,
            ParticleEmitter3D {
                emission_rate: 0.0,
                gravity: Vec3::new(0.0, -9.0, 0.0),
                start_color: color,
                end_color: [color[0], color[1], color[2], 0.0],
                particles,
                ..Default::default()
            },
        )
        .weave_strand(burst, LifetimeStrand(1.0));
    burst
}

/// Whether `pos` is inside the light of a lit lantern.
pub fn in_lantern_light(world: &World, pos: Vec3) -> bool {
    world.query_pair::<LanternStrand, Transform>().iter().any(|(_, lantern, at)| {
        let flat = Vec2::new(at.translation.x - pos.x, at.translation.z - pos.z);
        lantern.lit && flat.length_squared() <= lantern.radius * lantern.radius
    })
}

/// Walking speed multiplier at `pos`: water slows everyone, lantern light slows enemies.
pub fn ground_speed(world: &World, pos: Vec3, team: u8) -> f32 {
    let wading = world.query_pair::<Mesh3D, Transform>().iter().any(|(_, mesh, at)| {
        let MeshPrimitive::Water { width, depth } = mesh.primitive else {
            return false;
        };
        let offset = pos - at.translation;
        offset.y < -0.05 && offset.x.abs() < width * 0.5 && offset.z.abs() < depth * 0.5
    });
    let water = if wading { 0.6 } else { 1.0 };
    let light = if team != 0 && in_lantern_light(world, pos) { 0.6 } else { 1.0 };
    water * light
}

fn publish(world: &mut World, events: impl IntoIterator<Item = GameplayEvent>) {
    if let Some((_, bus)) = world.query_mut::<EventWeftStrand>().next() {
        events.into_iter().for_each(|event| bus.publish(event));
    }
}

/// Publishes a one-off sound at the listener.
pub fn sound(emitter: impl Into<String>, sound_id: &str) -> GameplayEvent {
    GameplayEvent::AudioCue { emitter: emitter.into(), sound_id: sound_id.to_string(), stereo_gain: [0.75, 0.75] }
}

fn shake_camera(world: &mut World, metres: f32) {
    for (_, follow) in world.query_mut::<CameraFollow>() {
        follow.shake = follow.shake.max(metres);
    }
}

/// Action state machine Weft system for responsive ARPG character controls.
pub struct ActionStateWeftSystem;

impl WeftSystem for ActionStateWeftSystem {
    fn name(&self) -> &'static str {
        "action_state_weft"
    }

    fn access(&self) -> Access {
        Access::new()
            .reads::<InputStrand>()
            .reads::<StageStrand>()
            .reads::<Transform>()
            .reads::<CameraRig>()
            .writes::<ActionStateStrand>()
            .writes::<HurtboxStrand>()
            .writes::<Velocity>()
            .writes::<FlipbookStrand>()
            .writes::<Sprite25D>()
            .exclusive()
    }

    fn weave(&mut self, world: &mut World, dt: f32) {
        let mut input = world.query::<InputStrand>().next().map(|(_, inp)| *inp);
        if input.is_some() && world.query::<StageStrand>().any(|(_, stage)| stage.holds_input()) {
            input = Some(InputStrand::default());
        }

        // Derive camera-relative forward and right planar vectors for intuitive diorama movement
        let (cam_forward, cam_right) = if let Some((_, cam)) = world.query::<CameraRig>().next() {
            let offset = cam.eye - cam.target;
            let forward_flat = Vec3::new(-offset.x, 0.0, -offset.z).normalize_or_zero();
            (forward_flat, forward_flat.cross(Vec3::Y).normalize_or_zero())
        } else {
            (Vec3::NEG_Z, Vec3::X)
        };

        let mut attacks_to_spawn: Vec<(EntityId, u8, Vec3, Vec2, u32)> = Vec::new();
        let mut spells_to_spawn: Vec<(EntityId, u8, Vec3, Vec2)> = Vec::new();

        let entities: Vec<EntityId> = world.query::<ActionStateStrand>().map(|(e, _)| e).collect();
        for entity in entities {
            let position = world.get_strand::<Transform>(entity).map_or(Vec3::ZERO, |t| t.translation);
            let team = world.get_strand::<HurtboxStrand>(entity).map_or(0, |h| h.team);
            let velocity = world.get_strand::<Velocity>(entity).map_or(Vec3::ZERO, |v| v.linear);
            let planar = Vec2::new(velocity.x, velocity.z);
            // Only the player's team listens to the keyboard; scripts steer everyone else.
            let controls = input.filter(|_| team == 0);
            let steer = controls.map(|inp| {
                let world_dir = cam_right * inp.move_axis.x + cam_forward * inp.move_axis.z;
                Vec2::new(world_dir.x, world_dir.z).normalize_or_zero()
            });
            let pace = if steer.is_some_and(|s| s != Vec2::ZERO) { ground_speed(world, position, team) } else { 1.0 };

            let Some(action) = world.get_strand_mut::<ActionStateStrand>(entity) else {
                continue;
            };
            action.dash_cooldown = (action.dash_cooldown - dt).max(0.0);
            action.spell_cooldown = (action.spell_cooldown - dt).max(0.0);

            if let (Some(inp), Some(steer)) = (controls, steer) {
                if inp.dash && action.dash_cooldown <= 0.0 {
                    action.buffered_dash = Some(if steer == Vec2::ZERO { action.facing_direction } else { steer });
                }
                action.buffered_attack |= inp.attack;
                action.buffered_spell |= inp.cast_spell;
            }

            if std::mem::take(&mut action.buffered_spell)
                && action.spell_cooldown <= 0.0
                && !matches!(action.state, ActionState::Dead)
            {
                action.spell_cooldown = SPELL_COOLDOWN;
                spells_to_spawn.push((entity, team, position, action.facing_direction));
            }

            let mut new_velocity: Option<Vec2> = None;
            let mut dashed_for = None;
            let clip;
            match action.state {
                ActionState::Idle | ActionState::Move { .. } => {
                    let moving = steer.unwrap_or(planar);
                    clip = if moving.length_squared() > 0.04 { "walk" } else { "idle" };
                    if let Some(direction) = action.buffered_dash.take() {
                        let timer = action.dash_duration;
                        action.state = ActionState::Dash { timer, max_time: timer, direction, speed: action.dash_speed };
                        action.facing_direction = direction;
                        action.dash_cooldown = timer + DASH_COOLDOWN;
                        dashed_for = Some(timer);
                    } else if std::mem::take(&mut action.buffered_attack) {
                        action.state = ActionState::Attack {
                            combo_index: 1,
                            timer: 0.28,
                            max_time: 0.28,
                            has_spawned_hitbox: false,
                        };
                    } else if let Some(steer) = steer {
                        if steer == Vec2::ZERO {
                            if matches!(action.state, ActionState::Move { .. }) {
                                new_velocity = Some(Vec2::ZERO);
                            }
                            action.state = ActionState::Idle;
                        } else {
                            action.facing_direction = steer;
                            action.state = ActionState::Move { speed: action.move_speed };
                            new_velocity = Some(steer * action.move_speed * pace);
                        }
                    } else if planar.length_squared() > 0.04 {
                        action.facing_direction = planar.normalize();
                    }
                }
                ActionState::Dash { ref mut timer, direction, speed, .. } => {
                    clip = "dash";
                    new_velocity = Some(direction * speed);
                    *timer -= dt;
                    if *timer <= 0.0 {
                        action.state = ActionState::Idle;
                        new_velocity = Some(Vec2::ZERO);
                    }
                }
                ActionState::Attack { combo_index, ref mut timer, max_time, ref mut has_spawned_hitbox } => {
                    clip = "attack";
                    // Lunge slightly on early attack frames
                    let progress = 1.0 - (*timer / max_time);
                    new_velocity = Some(if progress < 0.4 { action.facing_direction * 4.0 } else { Vec2::ZERO });

                    if progress >= 0.25 && !*has_spawned_hitbox {
                        *has_spawned_hitbox = true;
                        attacks_to_spawn.push((entity, team, position, action.facing_direction, combo_index));
                    }

                    *timer -= dt;
                    if *timer <= 0.0 {
                        if std::mem::take(&mut action.buffered_attack) && combo_index < 3 {
                            action.state = ActionState::Attack {
                                combo_index: combo_index + 1,
                                timer: 0.24,
                                max_time: 0.24,
                                has_spawned_hitbox: false,
                            };
                        } else {
                            action.state = ActionState::Idle;
                            new_velocity = Some(Vec2::ZERO);
                        }
                    }
                }
                ActionState::Hurt { ref mut timer, .. } => {
                    clip = "hurt";
                    new_velocity = Some(planar * (1.0 - 6.0 * dt).max(0.0));
                    *timer -= dt;
                    if *timer <= 0.0 {
                        action.state = ActionState::Idle;
                        new_velocity = Some(Vec2::ZERO);
                    }
                }
                ActionState::Dead => {
                    clip = "death";
                    new_velocity = Some(Vec2::ZERO);
                }
            }
            let sideways = action.facing_direction.dot(Vec2::new(cam_right.x, cam_right.z));

            if let Some(planar) = new_velocity
                && let Some(vel) = world.get_strand_mut::<Velocity>(entity)
            {
                vel.linear.x = planar.x;
                vel.linear.z = planar.y;
            }
            if let Some(seconds) = dashed_for
                && let Some(hurtbox) = world.get_strand_mut::<HurtboxStrand>(entity)
            {
                hurtbox.invulnerability_timer = hurtbox.invulnerability_timer.max(seconds);
            }
            if let Some(flipbook) = world.get_strand_mut::<FlipbookStrand>(entity) {
                flipbook.play(clip);
            }
            if sideways.abs() > 0.1
                && let Some(sprite) = world.get_strand_mut::<Sprite25D>(entity)
            {
                sprite.flip_x = sideways < 0.0;
            }
        }

        for (owner, team, pos, facing, combo) in attacks_to_spawn {
            spawn_melee_hitbox(world, owner, team, pos, facing, combo);
            publish(world, [sound(owner.to_string(), "synth/swing")]);
            if combo == 3 {
                spawn_spell_projectile(world, owner, team, pos, facing);
            }
        }
        for (owner, team, pos, facing) in spells_to_spawn {
            spawn_spell_projectile(world, owner, team, pos, facing);
            publish(world, [sound(owner.to_string(), "synth/cast")]);
        }
    }
}

struct Hit {
    owner: EntityId,
    target: EntityId,
    hitbox: HitboxStrand,
    position: Vec3,
}

/// Resolves hits on characters and props, health, knockback, chipping, lifetimes and events.
pub struct CombatWeftSystem;

impl CombatWeftSystem {
    fn apply_hit(world: &mut World, hit: Hit, events: &mut Vec<GameplayEvent>) {
        let name_of = |world: &World, e: EntityId| {
            world.get_strand::<NameStrand>(e).map_or_else(|| format!("entity_{e}"), |n| n.0.clone())
        };
        let Hit { owner, target, hitbox, position } = hit;
        let target_name = name_of(world, target);
        let hurts_hero = world.get_strand::<HurtboxStrand>(target).is_some_and(|h| h.team == 0);
        let mut immune = false;
        let mut died = false;
        if let Some(health) = world.get_strand_mut::<HealthStrand>(target) {
            immune = health.invulnerable;
            died = health.take_damage(hitbox.damage) && !health.is_alive;
        }

        let mut poise = NORMAL_POISE;
        if let Some(hurtbox) = world.get_strand_mut::<HurtboxStrand>(target) {
            hurtbox.invulnerability_timer = if hurts_hero { 0.7 } else { 0.25 };
            poise = hurtbox.poise.max(NORMAL_POISE);
        }
        if !immune {
            if let Some(vel) = world.get_strand_mut::<Velocity>(target) {
                vel.linear += hitbox.knockback * (NORMAL_POISE / poise);
            }
            if let Some(action) = world.get_strand_mut::<ActionStateStrand>(target) {
                if died {
                    action.state = ActionState::Dead;
                } else if poise < UNSTAGGERED_POISE {
                    action.state = ActionState::Hurt { timer: hitbox.hitstun, max_time: hitbox.hitstun };
                }
            }
        }
        if died {
            if let Some(owner_health) = world.get_strand_mut::<HealthStrand>(owner) {
                owner_health.heal(15.0);
            }
            if !hurts_hero {
                world.weave_strand(target, LifetimeStrand(FADE_SECONDS));
                spawn_burst(world, position, [0.55, 0.3, 0.85, 1.0], 18, 3.0);
            }
        }
        if hurts_hero {
            shake_camera(world, 0.12);
        }

        let damage = if immune { 0.0 } else { hitbox.damage };
        events.push(GameplayEvent::CombatHit {
            attacker: name_of(world, owner),
            target: target_name.clone(),
            damage,
            hit_pos: position,
            knockback: hitbox.knockback,
        });
        events.push(sound(target_name, if immune { "synth/clink" } else { "synth/impact" }));
    }

    /// Chips a prop near `point`. The last hit of a breakable prop collapses it and stops it blocking.
    fn chip_prop(world: &mut World, prop: EntityId, point: Vec3, events: &mut Vec<GameplayEvent>) {
        let (Some(transform), Some(collider)) =
            (world.get_strand::<Transform>(prop).copied(), world.get_strand::<Collider3D>(prop).copied())
        else {
            return;
        };
        let Some(chip) = world.get_strand_mut::<ChipStrand>(prop) else {
            return;
        };
        let (_, top) = collider.world_aabb(transform.translation);
        let height = top.y - transform.translation.y;
        let color = chip.debris_color;
        let local = point - transform.translation;
        if chip.chips.len() < MAX_CHIPS {
            chip.chips.push(local.extend(0.22));
        }
        if let Some(left) = &mut chip.hits_left {
            *left = left.saturating_sub(1);
            chip.collapsed = *left == 0;
        }
        let collapsed = chip.collapsed;
        if collapsed {
            // One large bite that leaves only a stump.
            chip.chips.push(Vec4::new(0.0, height, 0.0, height * 0.82));
        }
        spawn_burst(world, point, color, if collapsed { 40 } else { 8 }, if collapsed { 4.0 } else { 2.2 });
        if collapsed {
            world.unweave_strand::<Collider3D>(prop);
            shake_camera(world, 0.25);
        }
        events.push(sound(prop.to_string(), if collapsed { "synth/collapse" } else { "synth/chip" }));
    }
}

impl WeftSystem for CombatWeftSystem {
    fn name(&self) -> &'static str {
        "combat_resolution_weft"
    }

    fn access(&self) -> Access {
        Access::new()
            .reads::<Transform>()
            .reads::<NameStrand>()
            .writes::<HealthStrand>()
            .writes::<Velocity>()
            .writes::<ActionStateStrand>()
            .writes::<HitboxStrand>()
            .writes::<HurtboxStrand>()
            .writes::<ChipStrand>()
            .writes::<Collider3D>()
            .writes::<CameraFollow>()
            .writes::<Sprite25D>()
            .writes::<LifetimeStrand>()
            .writes::<ParticleEmitter3D>()
            .writes::<EventWeftStrand>()
            .exclusive()
    }

    fn weave(&mut self, world: &mut World, dt: f32) {
        for (_, hurtbox) in world.query_mut::<HurtboxStrand>() {
            hurtbox.invulnerability_timer = (hurtbox.invulnerability_timer - dt).max(0.0);
        }

        let hitboxes: Vec<(EntityId, HitboxStrand, Vec3)> = world
            .query_pair::<HitboxStrand, Transform>()
            .into_iter()
            .map(|(e, h, t)| (e, h.clone(), t.translation + h.offset))
            .collect();
        // Corpses can't be hit again, or the Hurt state would revive them.
        let hurtboxes: Vec<(EntityId, HurtboxStrand, Vec3)> = world
            .query_pair::<HurtboxStrand, Transform>()
            .into_iter()
            .filter(|(e, _, _)| world.get_strand::<HealthStrand>(*e).is_none_or(|hp| hp.is_alive))
            .map(|(e, h, t)| (e, h.clone(), t.translation + h.offset))
            .collect();
        let obstacles: Vec<(EntityId, Vec3, Vec3)> = if hitboxes.is_empty() {
            Vec::new()
        } else {
            world
                .query_pair::<Collider3D, Transform>()
                .into_iter()
                .filter(|(_, collider, _)| collider.is_static)
                .map(|(e, collider, t)| {
                    let (min, max) = collider.world_aabb(t.translation);
                    (e, min, max)
                })
                .collect()
        };

        let mut events: Vec<GameplayEvent> = Vec::new();
        // The hurtbox snapshot predates this frame's i-frames, so track same-frame hits here.
        let mut hit_this_frame: Vec<EntityId> = Vec::new();

        for (hitbox_entity, mut hitbox, position) in hitboxes {
            for (target, hurtbox, hurt_pos) in &hurtboxes {
                if *target == hitbox.owner
                    || hurtbox.team == hitbox.team
                    || hurtbox.invulnerability_timer > 0.0
                    || hitbox.already_hit.contains(target)
                    || hit_this_frame.contains(target)
                    || !combat_shapes_overlap(&hitbox.shape, position, &hurtbox.shape, *hurt_pos)
                {
                    continue;
                }
                hitbox.already_hit.push(*target);
                hit_this_frame.push(*target);
                Self::apply_hit(world, Hit { owner: hitbox.owner, target: *target, hitbox: hitbox.clone(), position }, &mut events);
                if hitbox.destroy_on_hit {
                    break;
                }
            }

            // Props: swings chip them, and an orb bursts on the first thing solid enough to stop it.
            let reach = if hitbox.destroy_on_hit {
                0.15
            } else {
                match hitbox.shape {
                    CombatShape::CylinderY { radius, .. } | CombatShape::Sphere { radius } => radius,
                    CombatShape::Aabb { half_extents } => half_extents.max_element(),
                }
            };
            for (prop, min, max) in &obstacles {
                if hitbox.destroy_on_hit && !hitbox.already_hit.is_empty() {
                    break;
                }
                let nearest = position.clamp(*min, *max);
                if hitbox.already_hit.contains(prop) || nearest.distance_squared(position) > reach * reach {
                    continue;
                }
                if world.has_strand::<ChipStrand>(*prop) {
                    hitbox.already_hit.push(*prop);
                    Self::chip_prop(world, *prop, nearest, &mut events);
                } else if hitbox.destroy_on_hit {
                    hitbox.already_hit.push(*prop);
                }
            }

            if let Some(h) = world.get_strand_mut::<HitboxStrand>(hitbox_entity) {
                h.already_hit = hitbox.already_hit;
            }
        }
        publish(world, events);

        let mut expired: Vec<EntityId> = Vec::new();
        for (e, hitbox) in world.query_mut::<HitboxStrand>() {
            hitbox.lifetime -= dt;
            if hitbox.lifetime <= 0.0 || (hitbox.destroy_on_hit && !hitbox.already_hit.is_empty()) {
                expired.push(e);
            }
        }
        let mut fading: Vec<(EntityId, f32)> = Vec::new();
        for (e, life) in world.query_mut::<LifetimeStrand>() {
            life.0 -= dt;
            if life.0 <= 0.0 {
                expired.push(e);
            } else {
                fading.push((e, (life.0 / FADE_SECONDS).min(1.0)));
            }
        }
        for (e, alpha) in fading {
            if let Some(sprite) = world.get_strand_mut::<Sprite25D>(e) {
                sprite.tint.w = alpha;
            }
        }
        for e in expired {
            world.despawn(e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn melee_attack_damages_enemy_applies_knockback_and_publishes_event() {
        let mut world = World::new();

        // Event bus
        let bus_e = world.spawn();
        world.weave_strand(bus_e, EventWeftStrand::default());

        // Player attacker (Team 0) facing +Z
        let player = world.spawn();
        world
            .weave_strand(player, NameStrand("HeroWanderer".to_string()))
            .weave_strand(player, Transform::from_xyz(0.0, 0.0, 0.0))
            .weave_strand(player, Velocity::default())
            .weave_strand(
                player,
                ActionStateStrand {
                    state: ActionState::Attack {
                        combo_index: 1,
                        timer: 0.14,
                        max_time: 0.28,
                        has_spawned_hitbox: false,
                    },
                    facing_direction: Vec2::new(0.0, 1.0), // Facing +Z
                    ..Default::default()
                },
            )
            .weave_strand(player, HurtboxStrand::cylinder(0.5, 1.8, 0));

        // Enemy victim (Team 1) standing at (0.0, 0.0, 1.0)
        let enemy = world.spawn();
        world
            .weave_strand(enemy, NameStrand("ShadowBandit".to_string()))
            .weave_strand(enemy, Transform::from_xyz(0.0, 0.0, 1.0))
            .weave_strand(enemy, Velocity::default())
            .weave_strand(enemy, HealthStrand::new(100.0))
            .weave_strand(enemy, ActionStateStrand::default())
            .weave_strand(enemy, HurtboxStrand::cylinder(0.5, 1.8, 1));

        // 1. Run ActionStateWeftSystem: Spawns the attack hitbox in front of the player
        let mut action_sys = ActionStateWeftSystem;
        action_sys.weave(&mut world, 0.016);

        assert_eq!(world.query::<HitboxStrand>().count(), 1);

        // 2. Run CombatWeftSystem: Resolves damage, knockback, and event emission
        let mut combat_sys = CombatWeftSystem;
        combat_sys.weave(&mut world, 0.016);

        // Verify enemy took damage
        let enemy_health = world.get_strand::<HealthStrand>(enemy).unwrap();
        assert_eq!(enemy_health.current, 70.0); // 100 - 30 damage (combo 1: 20 + 10)

        // Verify enemy took knockback along +Z
        let enemy_vel = world.get_strand::<Velocity>(enemy).unwrap();
        assert!(enemy_vel.linear.z > 0.0);

        // Verify enemy entered Hurt state
        let enemy_action = world.get_strand::<ActionStateStrand>(enemy).unwrap();
        assert!(matches!(enemy_action.state, ActionState::Hurt { .. }));

        // Verify enemy hurtbox gained i-frames
        let enemy_hurt = world.get_strand::<HurtboxStrand>(enemy).unwrap();
        assert!(enemy_hurt.invulnerability_timer > 0.2);

        // Verify CombatHit event was published to EventWeft
        let bus = world.get_strand::<EventWeftStrand>(bus_e).unwrap();
        let hit_event = bus
            .current_events
            .iter()
            .find(|ev| matches!(ev, GameplayEvent::CombatHit { .. }));
        assert!(hit_event.is_some());
    }

    #[test]
    fn dash_dodge_roll_moves_character_and_recovers_to_idle() {
        let mut world = World::new();
        let player = world.spawn();
        world
            .weave_strand(player, Transform::from_xyz(0.0, 0.0, 0.0))
            .weave_strand(player, Velocity::default())
            .weave_strand(
                player,
                ActionStateStrand {
                    state: ActionState::Dash {
                        timer: 0.1,
                        max_time: 0.2,
                        direction: Vec2::new(1.0, 0.0), // Dash +X
                        speed: 10.0,
                    },
                    ..Default::default()
                },
            );

        let mut sys = ActionStateWeftSystem;
        sys.weave(&mut world, 0.05);

        // While dashing, velocity reflects dash speed
        let vel = world.get_strand::<Velocity>(player).unwrap();
        assert_eq!(vel.linear.x, 10.0);

        // Advance past dash duration
        sys.weave(&mut world, 0.06);
        let action = world.get_strand::<ActionStateStrand>(player).unwrap();
        assert_eq!(action.state, ActionState::Idle);

        let vel_after = world.get_strand::<Velocity>(player).unwrap();
        assert_eq!(vel_after.linear.x, 0.0);
    }

    #[test]
    fn input_w_moves_character_forward_into_screen_towards_shrine() {
        let mut world = World::new();

        // Setup Diorama Camera (eye at +14.5 looking at 0)
        let cam_e = world.spawn();
        world.weave_strand(cam_e, CameraRig {
            eye: Vec3::new(0.0, 9.5, 14.5),
            target: Vec3::new(0.0, 1.2, 0.0),
            up: Vec3::Y,
            aspect_ratio: 16.0 / 9.0,
            near: 0.1,
            far: 150.0,
            projection: saan_core::CameraProjection::DioramaTilt {
                fov_y_degrees: 34.0,
                focus_distance: 14.5,
                aperture_blur: 0.75,
            },
        });

        // Setup Hero Wanderer (Team 0)
        let hero = world.spawn();
        world
            .weave_strand(hero, Transform::from_xyz(0.0, 0.0, 2.0))
            .weave_strand(hero, Velocity::default())
            .weave_strand(hero, ActionStateStrand::default())
            .weave_strand(hero, HurtboxStrand::cylinder(0.5, 1.8, 0));

        // Input strand simulating 'W' key pressed (move_axis.z = +1.0)
        let inp_e = world.spawn();
        world.weave_strand(inp_e, InputStrand {
            move_axis: Vec3::new(0.0, 0.0, 1.0),
            ..Default::default()
        });

        let mut sys = ActionStateWeftSystem;
        sys.weave(&mut world, 0.016);

        let action = world.get_strand::<ActionStateStrand>(hero).unwrap();
        assert!(matches!(action.state, ActionState::Move { .. }));
        // Facing direction points into the screen (-Z) towards the shrine!
        assert!((action.facing_direction.y - (-1.0)).abs() < 1e-4);

        let vel = world.get_strand::<Velocity>(hero).unwrap();
        // Velocity along Z is negative (away from camera, up on screen towards shrine)
        assert!(vel.linear.z < -5.0);
    }

    #[test]
    fn spell_projectile_hits_enemy_despawns_on_hit_and_siphons_health_on_kill() {
        let mut world = World::new();
        let hero = world.spawn();
        let mut hero_hp = HealthStrand::new(100.0);
        hero_hp.take_damage(30.0); // 70/100 HP
        world
            .weave_strand(hero, NameStrand("HeroWanderer".to_string()))
            .weave_strand(hero, Transform::from_xyz(0.0, 0.0, 0.0))
            .weave_strand(hero, hero_hp);

        let enemy = world.spawn();
        world
            .weave_strand(enemy, NameStrand("WispStalker".to_string()))
            .weave_strand(enemy, Transform::from_xyz(0.0, 0.0, 1.0))
            .weave_strand(enemy, HealthStrand::new(30.0))
            .weave_strand(enemy, HurtboxStrand::cylinder(0.6, 1.8, 1));

        let orb = spawn_spell_projectile(&mut world, hero, 0, Vec3::ZERO, Vec2::new(0.0, 1.0));
        assert!(world.get_strand::<PointLight>(orb).is_some());

        let mut combat_sys = CombatWeftSystem;
        combat_sys.weave(&mut world, 0.016);

        // Enemy slain by 35 spell damage, hero healed +15 HP (70 -> 85), and spell orb despawned on hit
        assert!(!world.get_strand::<HealthStrand>(enemy).unwrap().is_alive);
        assert_eq!(world.get_strand::<HealthStrand>(hero).unwrap().current, 85.0);
        assert!(world.get_strand::<HitboxStrand>(orb).is_none());
    }

    fn duel_world(enemy_hp: f32) -> (World, EntityId, EntityId) {
        let mut world = World::new();
        let hero = world.spawn();
        world.weave_strand(hero, Transform::from_xyz(0.0, 0.0, 0.0));
        let enemy = world.spawn();
        world
            .weave_strand(enemy, Transform::from_xyz(0.0, 0.0, 1.0))
            .weave_strand(enemy, Velocity::default())
            .weave_strand(enemy, HealthStrand::new(enemy_hp))
            .weave_strand(enemy, ActionStateStrand::default())
            .weave_strand(enemy, HurtboxStrand::cylinder(0.5, 1.8, 1));
        (world, hero, enemy)
    }

    #[test]
    fn dead_target_is_not_revived_by_another_hit() {
        let (mut world, hero, enemy) = duel_world(10.0);
        spawn_melee_hitbox(&mut world, hero, 0, Vec3::ZERO, Vec2::new(0.0, 1.0), 1);
        CombatWeftSystem.weave(&mut world, 0.016);
        assert!(matches!(world.get_strand::<ActionStateStrand>(enemy).unwrap().state, ActionState::Dead));

        // Wait out the i-frames, then swing at the corpse again.
        CombatWeftSystem.weave(&mut world, 0.5);
        spawn_melee_hitbox(&mut world, hero, 0, Vec3::ZERO, Vec2::new(0.0, 1.0), 1);
        CombatWeftSystem.weave(&mut world, 0.016);
        assert!(matches!(world.get_strand::<ActionStateStrand>(enemy).unwrap().state, ActionState::Dead));
    }

    #[test]
    fn two_hitboxes_in_one_frame_respect_iframes() {
        let (mut world, hero, enemy) = duel_world(100.0);
        spawn_melee_hitbox(&mut world, hero, 0, Vec3::ZERO, Vec2::new(0.0, 1.0), 1);
        spawn_melee_hitbox(&mut world, hero, 0, Vec3::ZERO, Vec2::new(0.0, 1.0), 1);
        CombatWeftSystem.weave(&mut world, 0.016);
        assert_eq!(world.get_strand::<HealthStrand>(enemy).unwrap().current, 70.0);
    }
}
