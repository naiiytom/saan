//! # `saan_script` — Embedded Rhai Scripting Engine for Saan
//!
//! Provides hot-reloadable gameplay logic, unit AI, scenario triggers, and ability behaviors
//! written in Rhai and interwoven into the [`saan_core::Loom`] DAG scheduler.
//!
//! A script defines `on_tick(ctx)` and optionally `on_event(ctx, tag)`; both return `ctx`.
//! Anything a script must remember goes in `ctx.state`, which lives in the World so the Spool can rewind it.

mod api;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use glam::Vec3;
use rhai::{Engine, EvalAltResult, Map, Scope, AST, FLOAT};
use saan_core::{
    Access, EntityId, EventWeftStrand, GameplayEvent, Loom, LoomError, ScriptStrand, Transform, Velocity, WeftSystem,
    World,
};
use thiserror::Error;

pub use api::SharedWorld;

#[derive(Debug, Error)]
pub enum ScriptError {
    #[error("Rhai compilation error: {0}")]
    Compile(#[from] rhai::ParseError),
    #[error("Rhai runtime error: {0}")]
    Runtime(#[from] Box<EvalAltResult>),
    #[error("Script I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// What a script remembers between ticks.
#[derive(Debug, Clone, Default)]
pub struct ScriptStateStrand(pub Map);

struct LoadedScript {
    ast: Arc<AST>,
    /// When the file was last written; `None` for inline source and missing files.
    modified: Option<SystemTime>,
    from_file: bool,
}

/// Registry of compiled Rhai scripts with disk hot-reloading support.
pub struct ScriptHost {
    pub engine: Engine,
    /// Script paths are relative to this folder.
    root: PathBuf,
    scripts: HashMap<String, LoadedScript>,
    /// Scripts whose runtime error was already printed, so a broken tick doesn't flood the log.
    reported: HashSet<String>,
    world: SharedWorld,
}

/// Rhai operation budget per script call: plenty for a gameplay tick, small enough to stop an endless loop fast.
const MAX_SCRIPT_OPERATIONS: u64 = 1_000_000;

impl ScriptHost {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let mut engine = Engine::new();
        // A runaway loop (`while true {}`) errors out instead of freezing the frame loop.
        engine.set_max_operations(MAX_SCRIPT_OPERATIONS);
        // The default depth is lower in debug builds, where a script could then fail that works in release.
        engine.set_max_expr_depths(64, 64);
        let world = SharedWorld::default();
        register_saan_api(&mut engine);
        api::register_world_api(&mut engine, &world);
        Self { engine, root: root.into(), scripts: HashMap::new(), reported: HashSet::new(), world }
    }

    fn compile_file(&self, path: &str) -> Result<AST, ScriptError> {
        Ok(self.engine.compile(fs::read_to_string(self.root.join(path))?)?)
    }

    fn modified(&self, path: &str) -> Option<SystemTime> {
        fs::metadata(self.root.join(path)).and_then(|m| m.modified()).ok()
    }

    /// Returns a compiled script, compiling it on first use. A script that fails is reported once and then does nothing.
    pub fn get_or_compile(&mut self, path: &str, inline_source: Option<&str>) -> Result<Arc<AST>, ScriptError> {
        if let Some(script) = self.scripts.get(path) {
            return Ok(Arc::clone(&script.ast));
        }
        let modified = self.modified(path).filter(|_| inline_source.is_none());
        let compiled = match inline_source {
            Some(source) => self.engine.compile(source).map_err(ScriptError::from),
            None => self.compile_file(path),
        };
        let (ast, result) = match compiled {
            Ok(ast) => (Arc::new(ast), Ok(())),
            Err(err) => (Arc::new(AST::empty()), Err(err)),
        };
        let script = LoadedScript { ast: Arc::clone(&ast), modified, from_file: inline_source.is_none() };
        self.scripts.insert(path.to_string(), script);
        result.map(|()| ast)
    }

    /// Recompiles scripts that changed on disk, keeping the last good version of any that broke.
    /// Returns the paths now running new code. Call about twice a second.
    pub fn poll_reload(&mut self) -> Vec<String> {
        let changed: Vec<(String, Option<SystemTime>)> = self
            .scripts
            .iter()
            .filter(|(_, script)| script.from_file)
            .map(|(path, script)| (path, script, self.modified(path)))
            .filter(|(_, script, now)| now.is_some() && *now != script.modified)
            .map(|(path, _, now)| (path.clone(), now))
            .collect();
        let mut reloaded = Vec::new();
        for (path, now) in changed {
            let compiled = self.compile_file(&path);
            let Some(script) = self.scripts.get_mut(&path) else {
                continue;
            };
            script.modified = now;
            match compiled {
                Ok(ast) => {
                    script.ast = Arc::new(ast);
                    self.reported.remove(&path);
                    reloaded.push(path);
                }
                Err(err) => eprintln!("[Saan Script] {path}: {err} (keeping the last good version)"),
            }
        }
        reloaded
    }

    /// Runs top-level statements, `on_tick(ctx)`, then `on_event(ctx, tag)` for each event.
    /// A failing call is skipped and the context keeps its earlier value.
    fn run_tick(&self, ast: &AST, mut ctx: ScriptCtx, events: &[GameplayEvent]) -> (ScriptCtx, Option<Box<EvalAltResult>>) {
        let mut first_error = None;
        let mut note = |err: Box<EvalAltResult>| {
            first_error.get_or_insert(err);
        };
        let defines = |name: &str| ast.iter_functions().any(|f| f.name == name);

        let mut scope = Scope::new();
        if !ast.statements().is_empty() {
            scope.push("ctx", ctx.clone());
            match self.engine.run_ast_with_scope(&mut scope, ast) {
                Ok(()) => ctx = scope.get_value("ctx").unwrap_or(ctx),
                Err(err) => note(err),
            }
        }
        if defines("on_tick") {
            match self.engine.call_fn::<ScriptCtx>(&mut scope, ast, "on_tick", (ctx.clone(),)) {
                Ok(returned) => ctx = returned,
                Err(err) => note(err),
            }
        }
        if defines("on_event") {
            for event in events {
                match self.engine.call_fn::<ScriptCtx>(&mut scope, ast, "on_event", (ctx.clone(), event_tag(event))) {
                    Ok(returned) => ctx = returned,
                    Err(err) => note(err),
                }
            }
        }
        (ctx, first_error)
    }
}

fn event_tag(event: &GameplayEvent) -> String {
    match event {
        GameplayEvent::CollisionContact { dynamic_entity, obstacle_entity, .. } => {
            format!("collision:{dynamic_entity}:{obstacle_entity}")
        }
        GameplayEvent::SteppedUp { entity, step_height } => format!("stepped_up:{entity}:{step_height}"),
        GameplayEvent::AudioCue { sound_id, .. } => format!("audio:{sound_id}"),
        GameplayEvent::Trigger { tag, .. } => tag.clone(),
        GameplayEvent::CombatHit { attacker, target, damage, .. } => {
            format!("combat_hit:{attacker}:{target}:{damage}")
        }
    }
}

/// Context object passed directly into Rhai script functions (`on_tick(ctx)`).
#[derive(Debug, Clone)]
pub struct ScriptCtx {
    pub me: EntityId,
    pub pos: Vec3,
    pub vel: Vec3,
    pub dt: f32,
    /// Where the hero is.
    pub target_pos: Vec3,
    pub state: Map,
    pub emitted_events: Vec<String>,
}

/// Registers the Saan engine math, context and helper API into Rhai.
pub fn register_saan_api(engine: &mut Engine) {
    // Custom Vec3 operations
    engine.register_type_with_name::<Vec3>("Vec3")
        .register_fn("vec3", |x: FLOAT, y: FLOAT, z: FLOAT| Vec3::new(x as f32, y as f32, z as f32))
        .register_get_set("x", |v: &mut Vec3| v.x as FLOAT, |v: &mut Vec3, val: FLOAT| v.x = val as f32)
        .register_get_set("y", |v: &mut Vec3| v.y as FLOAT, |v: &mut Vec3, val: FLOAT| v.y = val as f32)
        .register_get_set("z", |v: &mut Vec3| v.z as FLOAT, |v: &mut Vec3, val: FLOAT| v.z = val as f32)
        .register_fn("+", |a: Vec3, b: Vec3| a + b)
        .register_fn("-", |a: Vec3, b: Vec3| a - b)
        .register_fn("*", |a: Vec3, s: FLOAT| a * (s as f32))
        .register_fn("length", |v: &mut Vec3| v.length() as FLOAT)
        .register_fn("flat_length", |v: &mut Vec3| FLOAT::from(v.x.hypot(v.z)))
        .register_fn("normalize", |v: &mut Vec3| v.normalize_or_zero());

    // ScriptCtx operations
    engine.register_type_with_name::<ScriptCtx>("ScriptCtx")
        .register_get("me", |ctx: &mut ScriptCtx| ctx.me)
        .register_get_set("pos", |ctx: &mut ScriptCtx| ctx.pos, |ctx: &mut ScriptCtx, val: Vec3| ctx.pos = val)
        .register_get_set("vel", |ctx: &mut ScriptCtx| ctx.vel, |ctx: &mut ScriptCtx, val: Vec3| ctx.vel = val)
        .register_get_set("target_pos", |ctx: &mut ScriptCtx| ctx.target_pos, |ctx: &mut ScriptCtx, val: Vec3| ctx.target_pos = val)
        .register_get_set("state", |ctx: &mut ScriptCtx| ctx.state.clone(), |ctx: &mut ScriptCtx, val: Map| ctx.state = val)
        .register_get("dt", |ctx: &mut ScriptCtx| ctx.dt as FLOAT)
        .register_fn("set_pos", |ctx: &mut ScriptCtx, x: FLOAT, y: FLOAT, z: FLOAT| {
            ctx.pos = Vec3::new(x as f32, y as f32, z as f32);
        })
        .register_fn("set_vel", |ctx: &mut ScriptCtx, x: FLOAT, y: FLOAT, z: FLOAT| {
            ctx.vel = Vec3::new(x as f32, y as f32, z as f32);
        })
        // Walks along the ground, leaving falling to gravity.
        .register_fn("walk", |ctx: &mut ScriptCtx, direction: Vec3, speed: FLOAT| {
            ctx.vel.x = direction.x * speed as f32;
            ctx.vel.z = direction.z * speed as f32;
        })
        .register_fn("emit", |ctx: &mut ScriptCtx, tag: &str| {
            ctx.emitted_events.push(tag.to_string());
        });

    // Logging helpers
    engine.register_fn("saan_log", |msg: &str| {
        println!("[Saan Rhai] {msg}");
    });
}

/// Weft system that executes Rhai gameplay scripts over entities each frame.
pub struct ScriptingWeftSystem {
    host: Arc<Mutex<ScriptHost>>,
}

impl ScriptingWeftSystem {
    pub fn with_host(host: Arc<Mutex<ScriptHost>>) -> Self {
        Self { host }
    }
}

impl WeftSystem for ScriptingWeftSystem {
    fn name(&self) -> &'static str {
        "rhai_scripting"
    }

    fn access(&self) -> Access {
        Access::new()
            .reads::<ScriptStrand>()
            .writes::<ScriptStateStrand>()
            .writes::<EventWeftStrand>()
            .writes::<Transform>()
            .writes::<Velocity>()
            .exclusive()
    }

    fn weave(&mut self, world: &mut World, dt: f32) {
        let scripts: Vec<(EntityId, ScriptStrand)> =
            world.query::<ScriptStrand>().filter(|(_, s)| s.enabled).map(|(e, s)| (e, s.clone())).collect();
        if scripts.is_empty() {
            return;
        }
        let hero = api::hero(world).and_then(|e| world.get_strand::<Transform>(e)).map(|t| t.translation);
        if let Some(hero) = hero {
            saan_spatial::update_nav_field(world, hero);
        }
        // Scripts run before combat, so they react to what happened during the last tick.
        let events: Vec<GameplayEvent> =
            world.query::<EventWeftStrand>().next().map(|(_, bus)| bus.previous_events.clone()).unwrap_or_default();

        let mut host = self.host.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let shared = host.world.clone();
        std::mem::swap(&mut *shared.lock(), world);

        for (entity, script) in scripts {
            let path = &script.script_path;
            let ast = match host.get_or_compile(path, script.inline_source.as_deref()) {
                Ok(ast) => ast,
                Err(err) => {
                    eprintln!("[Saan Script] {path}: {err}");
                    continue;
                }
            };

            let ctx = {
                let world = shared.lock();
                // An earlier script may have removed this Warp during the same tick.
                if !world.is_alive(entity) {
                    continue;
                }
                ScriptCtx {
                    me: entity,
                    pos: world.get_strand::<Transform>(entity).map_or(Vec3::ZERO, |t| t.translation),
                    vel: world.get_strand::<Velocity>(entity).map_or(Vec3::ZERO, |v| v.linear),
                    dt,
                    target_pos: hero.unwrap_or(Vec3::new(0.0, 0.0, 2.5)),
                    state: world.get_strand::<ScriptStateStrand>(entity).cloned().unwrap_or_default().0,
                    emitted_events: Vec::new(),
                }
            };
            let (pos, vel) = (ctx.pos, ctx.vel);
            let (ctx, error) = host.run_tick(&ast, ctx, &events);
            if let Some(err) = error
                && host.reported.insert(path.clone())
            {
                eprintln!("[Saan Script] {path}: {err}");
            }

            let mut world = shared.lock();
            if !world.is_alive(entity) {
                continue;
            }
            if ctx.pos != pos
                && let Some(transform) = world.get_strand_mut::<Transform>(entity)
            {
                transform.translation = ctx.pos;
            }
            if ctx.vel != vel
                && let Some(velocity) = world.get_strand_mut::<Velocity>(entity)
            {
                velocity.linear = ctx.vel;
            }
            if !ctx.state.is_empty() {
                world.weave_strand(entity, ScriptStateStrand(ctx.state));
            }
            if let Some((_, bus)) = world.query_mut::<EventWeftStrand>().next() {
                for tag in ctx.emitted_events {
                    bus.publish(GameplayEvent::Trigger { source: entity.to_string(), tag });
                }
            }
        }

        std::mem::swap(&mut *shared.lock(), world);
    }
}

/// Registers the Rhai scripting Weft system onto `loom` with proper dependency ordering.
pub fn register_scripting_systems(loom: &mut Loom, host: Arc<Mutex<ScriptHost>>) -> Result<(), LoomError> {
    loom.add_system(ScriptingWeftSystem::with_host(host))?;
    // Run scripting after commanding/input and before action state and kinematics
    if loom.has_system("agent_commanding_weft") {
        loom.add_ordering("agent_commanding_weft", "rhai_scripting")?;
    } else if loom.has_system("camera_orbit_input") {
        loom.add_ordering("camera_orbit_input", "rhai_scripting")?;
    }
    if loom.has_system("action_state_weft") {
        loom.add_ordering("rhai_scripting", "action_state_weft")?;
    } else {
        loom.add_ordering("rhai_scripting", "velocity_kinematics")?;
    }
    if loom.has_system("stage_direction") {
        loom.add_ordering("rhai_scripting", "stage_direction")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use saan_core::{HealthStrand, HurtboxStrand, PatternLibrary, StageStrand};

    fn scripted(world: &mut World, source: &str) -> EntityId {
        let entity = world.spawn();
        world
            .weave_strand(entity, Transform::default())
            .weave_strand(entity, Velocity::default())
            .weave_strand(
                entity,
                ScriptStrand { script_path: "inline".into(), inline_source: Some(source.into()), enabled: true },
            );
        entity
    }

    fn system() -> ScriptingWeftSystem {
        ScriptingWeftSystem::with_host(Arc::new(Mutex::new(ScriptHost::new("."))))
    }

    #[test]
    fn executes_inline_rhai_script_and_updates_velocity_and_pos() {
        let mut world = World::new();
        let entity = scripted(
            &mut world,
            "fn on_tick(ctx) {
                ctx.set_vel(5.0, 0.0, 0.0);
                ctx.pos = ctx.pos + vec3(0.0, 0.0, 1.5);
                ctx
            }",
        );
        system().weave(&mut world, 0.016);
        assert!((world.get_strand::<Transform>(entity).unwrap().translation.z - 1.5).abs() < 1e-4);
        assert!((world.get_strand::<Velocity>(entity).unwrap().linear.x - 5.0).abs() < 1e-4);
    }

    #[test]
    fn script_can_publish_gameplay_event() {
        let mut world = World::new();
        let bus_e = world.spawn();
        world.weave_strand(bus_e, EventWeftStrand::default());
        scripted(&mut world, r#"fn on_tick(ctx) { ctx.emit("quest:altar_discovered"); ctx }"#);
        system().weave(&mut world, 0.016);

        let bus = world.get_strand::<EventWeftStrand>(bus_e).unwrap();
        assert!(matches!(&bus.current_events[..], [GameplayEvent::Trigger { tag, .. }] if tag == "quest:altar_discovered"));
    }

    #[test]
    fn state_lives_in_the_world_so_a_snapshot_rewinds_it() {
        let mut world = World::new();
        let entity = scripted(
            &mut world,
            "fn on_tick(ctx) {
                if ctx.state.count == () { ctx.state.count = 0; }
                ctx.state.count += 1;
                ctx.set_vel(ctx.state.count.to_float(), 0.0, 0.0);
                ctx
            }",
        );
        let mut sys = system();
        sys.weave(&mut world, 0.016);
        let snapshot = world.clone();
        sys.weave(&mut world, 0.016);
        assert_eq!(world.get_strand::<Velocity>(entity).unwrap().linear.x, 2.0);
        let mut rewound = snapshot;
        sys.weave(&mut rewound, 0.016);
        assert_eq!(rewound.state_hash(), world.state_hash());
    }

    #[test]
    fn scripts_spawn_patterns_direct_the_stage_and_survive_errors() {
        let mut world = World::new();
        let library = world.spawn();
        let ghoul = saan_core::EntityBlueprint {
            name: "ghoul".into(),
            hurtbox: Some(HurtboxStrand::cylinder(0.4, 1.0, 1)),
            health: Some(HealthStrand::new(10.0)),
            ..Default::default()
        };
        world
            .weave_strand(library, PatternLibrary([("ghoul".to_string(), ghoul)].into()))
            .weave_strand(library, StageStrand::default());
        scripted(
            &mut world,
            r#"fn on_tick(ctx) {
                if ctx.state.done == () {
                    ctx.state.done = true;
                    let g = weave("ghoul", vec3(3.0, 0.0, 0.0));
                    objective(`${enemies_alive()} left`);
                    say("Keeper", "Behind you.", 2.0);
                } else {
                    weave("nobody", ctx.pos);
                }
                ctx
            }"#,
        );
        let mut sys = system();
        sys.weave(&mut world, 0.016);
        sys.weave(&mut world, 0.016);
        let (_, stage) = world.query::<StageStrand>().next().unwrap();
        assert_eq!((stage.objective.as_str(), stage.cards.len()), ("1 left", 1));
        assert_eq!(world.query::<HurtboxStrand>().count(), 1);
    }

    #[test]
    fn endless_loop_script_is_stopped_by_operation_limit() {
        let mut world = World::new();
        scripted(&mut world, "while true {}");
        // Returns (instead of hanging) because the engine aborts after MAX_SCRIPT_OPERATIONS.
        system().weave(&mut world, 0.016);
    }

    #[test]
    fn broken_reload_reports_once_and_keeps_last_good_script() {
        let name = format!("saan_reload_{}.rhai", std::process::id());
        let path = std::env::temp_dir().join(&name);
        let write = |source: &str, age: u64| {
            fs::write(&path, source).unwrap();
            let time = SystemTime::now() - std::time::Duration::from_secs(age);
            fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        };
        write("fn on_tick(ctx) { ctx.set_vel(1.0, 0.0, 0.0); ctx }", 60);
        let mut host = ScriptHost::new(std::env::temp_dir());
        let good = host.get_or_compile(&name, None).unwrap();

        write("fn on_tick(ctx) { this is not rhai", 50);
        assert!(host.poll_reload().is_empty());
        assert!(Arc::ptr_eq(&good, &host.get_or_compile(&name, None).unwrap()));

        write("fn on_tick(ctx) { ctx }", 40);
        assert_eq!(host.poll_reload(), [name.as_str()]);
        assert!(!Arc::ptr_eq(&good, &host.get_or_compile(&name, None).unwrap()));
        let _ = fs::remove_file(&path);
    }
}
