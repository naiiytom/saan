//! Functions that Rhai scripts call to query and change the World.
//!
//! While scripts run, the World sits in a [`SharedWorld`] that these functions lock one call at a time.

use std::sync::{Arc, Mutex, MutexGuard};

use glam::{Vec2, Vec3, Vec4};
use rhai::{Engine, EvalAltResult, FLOAT, INT};
use saan_core::{
    ActionState, ActionStateStrand, BossBar, CameraFollow, ChipStrand, DialogueCard, EntityId, EventWeftStrand,
    GameplayEvent, HealthStrand, HurtboxStrand, InputStrand, LanternStrand, NameStrand, PatternLibrary, PointLight,
    Prompt, Sprite25D, StageStrand, Transform, Velocity, World,
};
use saan_spatial::Projectile;

/// The World on loan to the script engine for the length of one Weft pass.
#[derive(Clone, Default)]
pub struct SharedWorld(Arc<Mutex<World>>);

impl SharedWorld {
    pub(crate) fn lock(&self) -> MutexGuard<'_, World> {
        // A script error cannot leave the World half-written, so a poisoned lock is still usable.
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The living team-0 Warp, or the fallen one while the hero is down.
pub(crate) fn hero(world: &World) -> Option<EntityId> {
    world.query::<HurtboxStrand>().find(|(_, h)| h.team == 0).map(|(e, _)| e)
}

fn is_alive(world: &World, e: EntityId) -> bool {
    world.get_strand::<HealthStrand>(e).is_some_and(|h| h.is_alive)
}

fn position(world: &World, e: EntityId) -> Vec3 {
    world.get_strand::<Transform>(e).map_or(Vec3::ZERO, |t| t.translation)
}

fn enemies(world: &World) -> Vec<EntityId> {
    world.query::<HurtboxStrand>().filter(|(_, h)| h.team != 0).map(|(e, _)| e).collect()
}

fn publish(world: &mut World, event: GameplayEvent) {
    if let Some((_, bus)) = world.query_mut::<EventWeftStrand>().next() {
        bus.publish(event);
    }
}

/// Registers entity, combat, lantern and stage functions onto `engine`.
pub(crate) fn register_world_api(engine: &mut Engine, shared: &SharedWorld) {
    // Defines a script function whose body sees the World as `$world`.
    macro_rules! world_fn {
        ($name:literal, |$world:ident $(, $arg:ident: $ty:ty)*| $body:expr) => {{
            let shared = shared.clone();
            engine.register_fn($name, move |$($arg: $ty),*| {
                #[allow(unused_mut)]
                let mut $world = shared.lock();
                $body
            });
        }};
    }
    // As above, for functions that change what the scene presents.
    macro_rules! stage_fn {
        ($name:literal, |$stage:ident $(, $arg:ident: $ty:ty)*| $body:expr) => {
            world_fn!($name, |world $(, $arg: $ty)*| {
                if let Some((_, $stage)) = world.query_mut::<StageStrand>().next() {
                    $body;
                }
            });
        };
    }

    engine
        .register_type_with_name::<EntityId>("Warp")
        .register_fn("==", |a: EntityId, b: EntityId| a == b)
        .register_fn("!=", |a: EntityId, b: EntityId| a != b)
        .register_fn("to_string", |e: &mut EntityId| e.to_string());

    // ---- Warps
    {
        let shared = shared.clone();
        engine.register_fn("weave", move |pattern: &str, at: Vec3| -> Result<EntityId, Box<EvalAltResult>> {
            let mut world = shared.lock();
            let blueprint = world
                .query::<PatternLibrary>()
                .find_map(|(_, library)| library.0.get(pattern).cloned())
                .ok_or_else(|| format!("no Pattern named '{pattern}' in this scene"))?;
            let e = blueprint.weave_into(&mut world);
            world.weave_strand(e, Transform { translation: at, ..blueprint.transform });
            Ok(e)
        });
    }
    {
        let shared = shared.clone();
        engine.register_fn("find", move |name: &str| -> Result<EntityId, Box<EvalAltResult>> {
            let world = shared.lock();
            let found = world.query::<NameStrand>().find(|(_, n)| n.0 == name).map(|(e, _)| e);
            found.ok_or_else(|| format!("no Warp named '{name}'").into())
        });
    }
    {
        let shared = shared.clone();
        engine.register_fn("hero", move || -> Result<EntityId, Box<EvalAltResult>> {
            hero(&shared.lock()).ok_or_else(|| "the scene has no hero".into())
        });
    }
    world_fn!("exists", |world, e: EntityId| world.is_alive(e));
    world_fn!("despawn", |world, e: EntityId| {
        world.despawn(e);
    });
    world_fn!("pos_of", |world, e: EntityId| position(&world, e));
    world_fn!("place", |world, e: EntityId, at: Vec3| {
        if let Some(transform) = world.get_strand_mut::<Transform>(e) {
            transform.translation = at;
        }
        if let Some(velocity) = world.get_strand_mut::<Velocity>(e) {
            velocity.linear = Vec3::ZERO;
        }
    });

    // ---- Health and enemies
    world_fn!("is_alive", |world, e: EntityId| is_alive(&world, e));
    world_fn!("health", |world, e: EntityId| {
        world.get_strand::<HealthStrand>(e).map_or(0.0, |h| FLOAT::from(h.current / h.max.max(0.001)))
    });
    world_fn!("revive", |world, e: EntityId| {
        if let Some(health) = world.get_strand_mut::<HealthStrand>(e) {
            health.current = health.max;
            health.is_alive = true;
        }
        if let Some(action) = world.get_strand_mut::<ActionStateStrand>(e) {
            action.state = ActionState::Idle;
        }
    });
    world_fn!("set_immune", |world, e: EntityId, immune: bool| {
        if let Some(health) = world.get_strand_mut::<HealthStrand>(e) {
            health.invulnerable = immune;
        }
    });
    world_fn!("enemies_alive", |world| {
        enemies(&world).into_iter().filter(|e| is_alive(&world, *e)).count() as INT
    });
    world_fn!("despawn_enemies", |world| {
        for e in enemies(&world) {
            world.despawn(e);
        }
    });

    // ---- Movement and attacks
    world_fn!("steer", |world, from: Vec3, to: Vec3| {
        let dir = saan_spatial::steer(&world, from, to);
        Vec3::new(dir.x, 0.0, dir.y)
    });
    world_fn!("height_at", |world, at: Vec3| FLOAT::from(saan_spatial::height_at(&world, at)));
    world_fn!("ground_speed", |world, e: EntityId| {
        let team = world.get_strand::<HurtboxStrand>(e).map_or(0, |h| h.team);
        FLOAT::from(saan_spatial::ground_speed(&world, position(&world, e), team))
    });
    world_fn!("in_lantern_light", |world, at: Vec3| saan_spatial::in_lantern_light(&world, at));
    world_fn!("can_act", |world, e: EntityId| {
        is_alive(&world, e)
            && world
                .get_strand::<ActionStateStrand>(e)
                .is_some_and(|a| matches!(a.state, ActionState::Idle | ActionState::Move { .. }))
    });
    world_fn!("attack", |world, e: EntityId, toward: Vec3| {
        let offset = toward - position(&world, e);
        if let Some(action) = world.get_strand_mut::<ActionStateStrand>(e) {
            let facing = Vec2::new(offset.x, offset.z).normalize_or_zero();
            if facing != Vec2::ZERO {
                action.facing_direction = facing;
            }
            action.buffered_attack = true;
        }
    });
    world_fn!("shoot", |world, owner: EntityId, from: Vec3, velocity: Vec3, damage: FLOAT| {
        let team = world.get_strand::<HurtboxStrand>(owner).map_or(1, |h| h.team);
        saan_spatial::spawn_projectile(
            &mut world,
            owner,
            Projectile {
                team,
                origin: from,
                velocity,
                damage: damage as f32,
                radius: 0.4,
                lifetime: 4.0,
                color: Vec3::new(0.7, 0.3, 1.0),
                texture: "sprites/gloom_orb.png",
            },
        );
        publish(&mut world, saan_spatial::sound(owner.to_string(), "synth/gloom"));
    });
    world_fn!("tint", |world, e: EntityId, r: FLOAT, g: FLOAT, b: FLOAT| {
        if let Some(sprite) = world.get_strand_mut::<Sprite25D>(e) {
            sprite.tint = Vec4::new(r as f32, g as f32, b as f32, sprite.tint.w);
        }
    });

    // ---- Lanterns and props
    world_fn!("light_lantern", |world, e: EntityId| {
        if let Some(lantern) = world.get_strand_mut::<LanternStrand>(e) {
            lantern.lit = true;
            let light = PointLight { color: Vec3::new(1.0, 0.66, 0.3), intensity: 5.0, radius: lantern.radius * 1.9 };
            world.weave_strand(e, light);
        }
    });
    world_fn!("is_lit", |world, e: EntityId| world.get_strand::<LanternStrand>(e).is_some_and(|l| l.lit));
    world_fn!("crack", |world, e: EntityId, offset: Vec3, radius: FLOAT| {
        let at = position(&world, e) + offset;
        if let Some(chip) = world.get_strand_mut::<ChipStrand>(e) {
            chip.chips.push(offset.extend(radius as f32));
            let color = chip.debris_color;
            saan_spatial::spawn_burst(&mut world, at, color, 14, 3.0);
        }
    });
    world_fn!("burst", |world, at: Vec3, r: FLOAT, g: FLOAT, b: FLOAT, count: INT| {
        let count = count.clamp(0, 200) as usize;
        saan_spatial::spawn_burst(&mut world, at, [r as f32, g as f32, b as f32, 1.0], count, 3.0);
    });
    world_fn!("shake", |world, metres: FLOAT| {
        for (_, follow) in world.query_mut::<CameraFollow>() {
            follow.shake = follow.shake.max(metres as f32);
        }
    });
    world_fn!("sound", |world, id: &str| publish(&mut world, saan_spatial::sound("script", id)));

    // ---- Player input and presentation
    world_fn!("interact_held", |world| world.query::<InputStrand>().any(|(_, i)| i.interact));
    world_fn!("talking", |world| world.query::<StageStrand>().any(|(_, s)| !s.cards.is_empty()));
    world_fn!("input_held", |world| world.query::<StageStrand>().any(|(_, s)| s.holds_input()));
    stage_fn!("say", |stage, speaker: &str, text: &str, seconds: FLOAT| {
        stage.cards.push_back(DialogueCard {
            speaker: speaker.into(),
            text: text.into(),
            seconds_left: seconds as f32,
            holds_input: false,
        })
    });
    stage_fn!("say_and_wait", |stage, speaker: &str, text: &str| {
        stage.cards.push_back(DialogueCard {
            speaker: speaker.into(),
            text: text.into(),
            seconds_left: f32::MAX,
            holds_input: true,
        })
    });
    stage_fn!("mood", |stage, name: &str, seconds: FLOAT| stage.set_mood(name, seconds as f32));
    stage_fn!("track", |stage, name: &str| stage.track = name.into());
    stage_fn!("objective", |stage, text: &str| stage.objective = text.into());
    stage_fn!("lit_count", |stage, lit: INT, total: INT| {
        stage.lit_count = lit.max(0) as u32;
        stage.lantern_total = total.max(0) as u32;
    });
    stage_fn!("prompt", |stage, text: &str, progress: FLOAT| {
        stage.prompt = Some(Prompt { text: text.into(), progress: (progress as f32).clamp(0.0, 1.0) })
    });
    stage_fn!("clear_prompt", |stage| stage.prompt = None);
    stage_fn!("boss", |stage, name: &str, health: FLOAT, immune: bool| {
        stage.boss = Some(BossBar { name: name.into(), health: health as f32, immune })
    });
    stage_fn!("clear_boss", |stage| stage.boss = None);
    stage_fn!("finish", |stage| stage.finished = true);
}
