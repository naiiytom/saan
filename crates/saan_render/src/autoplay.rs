//! A scripted player that finishes a lantern scene by keyboard input alone.
//! `saan weave`, `saan bench` and the playthrough tests use it to prove that the scene can be completed.

use glam::{Vec2, Vec3};
use saan_core::{
    ActionState, ActionStateStrand, CameraRig, Collider3D, EntityId, HealthStrand, HurtboxStrand, InputStrand, LanternStrand,
    LoomError, NameStrand, Sprite25D, StageStrand, Transform, World,
};
use saan_spatial::{walkable_grid, FlowField25D};

use crate::session::GameSession;

/// Decides everything from the World, so it can take over at any tick, also after an Unweave.
#[derive(Default)]
pub struct Autoplayer {
    /// The last route, kept until the goal cell or the obstacles change.
    route: Option<((i32, i32), usize, FlowField25D)>,
}

struct Foe {
    pos: Vec3,
    immune: bool,
    flying: bool,
    /// Enemies flash red before they strike.
    striking: bool,
}

impl Autoplayer {
    pub fn input(&mut self, world: &World) -> InputStrand {
        let mut input = InputStrand::default();
        let Some((_, stage)) = world.query::<StageStrand>().next() else {
            return input;
        };
        if stage.holds_input() {
            input.interact = !stage.interact_was_down;
            return input;
        }
        let is_alive = |e: EntityId| world.get_strand::<HealthStrand>(e).is_some_and(|h| h.is_alive);
        let bodies = world.query_pair::<HurtboxStrand, Transform>();
        let Some((hero, at)) = bodies.iter().find(|(_, h, _)| h.team == 0).map(|(e, _, t)| (*e, t.translation)) else {
            return input;
        };
        let foe = bodies
            .iter()
            .filter(|(e, h, _)| h.team != 0 && is_alive(*e))
            .min_by(|a, b| a.2.translation.distance_squared(at).total_cmp(&b.2.translation.distance_squared(at)))
            .map(|(e, _, t)| Foe {
                pos: t.translation,
                immune: world.get_strand::<HealthStrand>(*e).is_some_and(|h| h.invulnerable),
                flying: !world.has_strand::<Collider3D>(*e),
                striking: world.get_strand::<Sprite25D>(*e).is_some_and(|s| s.tint.y < 0.48),
            });

        let mut heading = Vec2::ZERO;
        if let Some(foe) = foe {
            heading = self.fight(world, hero, at, &foe, &mut input);
        } else if stage.prompt.is_some() {
            input.interact = true;
        } else if let Some(goal) = next_lantern(world, at, &stage.objective) {
            heading = self.walk(world, at, goal);
        }

        if let Some((_, camera)) = world.query::<CameraRig>().next() {
            let forward = Vec2::new(camera.target.x - camera.eye.x, camera.target.z - camera.eye.z).normalize_or_zero();
            input.move_axis = Vec3::new(heading.dot(Vec2::new(-forward.y, forward.x)), 0.0, heading.dot(forward));
        }
        input
    }

    fn fight(&mut self, world: &World, hero: EntityId, at: Vec3, foe: &Foe, input: &mut InputStrand) -> Vec2 {
        let offset = Vec2::new(foe.pos.x - at.x, foe.pos.z - at.z);
        let distance = offset.length();
        let toward = offset.normalize_or_zero();
        if foe.striking && !foe.flying && distance < 5.5 {
            if distance > 4.0 {
                return Vec2::ZERO;
            }
            // Back off in time; a dash needs its cooldown.
            input.dash = world.get_strand::<ActionStateStrand>(hero).is_some_and(|a| a.dash_cooldown <= 0.0);
            return Vec2::new(-toward.y, toward.x) - toward * 0.6;
        }
        if foe.immune {
            // Wait in the light for a shielded enemy to follow.
            let lit = world
                .query_pair::<LanternStrand, Transform>()
                .into_iter()
                .filter(|(_, lantern, _)| lantern.lit)
                .map(|(_, _, t)| t.translation)
                .min_by(|a, b| a.distance_squared(at).total_cmp(&b.distance_squared(at)));
            // On the far side of the lantern, so that following leads through the light.
            let beyond = lit.map(|lantern| lantern - Vec3::new(toward.x, 0.0, toward.y).normalize_or_zero() * 2.0);
            if let Some(goal) = beyond
                && goal.distance(at) > 0.8
            {
                return self.walk(world, at, goal);
            }
            return Vec2::ZERO;
        }
        // One swing at a time: a longer combo leaves no time to dodge.
        input.attack = distance < 2.0
            && world
                .get_strand::<ActionStateStrand>(hero)
                .is_some_and(|a| matches!(a.state, ActionState::Idle | ActionState::Move { .. }));
        input.cast_spell = distance < 9.0;
        // Close enough to turn towards the enemy without walking into it.
        if distance < 1.2 { toward * 0.01 } else { self.walk(world, at, foe.pos) }
    }

    /// Direction to walk from `at` to reach `goal` around walls and up stairs.
    fn walk(&mut self, world: &World, at: Vec3, goal: Vec3) -> Vec2 {
        let straight = Vec2::new(goal.x - at.x, goal.z - at.z).normalize_or_zero();
        if at.distance(goal) < 0.8 {
            return straight;
        }
        let obstacles = world.query::<Collider3D>().filter(|(_, c)| c.is_static).count();
        let known = self.route.take().filter(|(_, count, _)| *count == obstacles);
        let Some(grid) = walkable_grid(world) else {
            return straight;
        };
        let cell = grid.world_to_grid(goal);
        let field = match known {
            Some((known_cell, _, field)) if known_cell == cell => field,
            _ => FlowField25D::build(&grid, cell),
        };
        let direction = field.sample_steering(at);
        self.route = Some((cell, obstacles, field));
        if direction == Vec2::ZERO { straight } else { direction }
    }
}

/// A place beside `prop` on the same ground, within reach of its prompt.
fn standing_spot(world: &World, prop: Vec3) -> Option<Vec3> {
    let grid = walkable_grid(world)?;
    [1.2, 2.0, 2.6].into_iter().map(|ahead| prop + Vec3::Z * ahead).find(|spot| {
        let (gx, gz) = grid.world_to_grid(*spot);
        grid.get_tile(gx, gz).is_some_and(|tile| tile.walkable && (tile.elevation - prop.y).abs() < 0.1)
    })
}

/// The dead lantern that the objective names, or else the nearest. The shrine counts as the last one, so it waits until the others burn.
fn next_lantern(world: &World, at: Vec3, objective: &str) -> Option<Vec3> {
    let wanted = |e: EntityId| {
        let name = world.get_strand::<NameStrand>(e).and_then(|n| n.0.strip_prefix("lantern_"));
        name.is_some_and(|place| objective.contains(place))
    };
    let mut dead: Vec<((bool, bool), Vec3)> = world
        .query_pair::<LanternStrand, Transform>()
        .into_iter()
        .filter(|(_, lantern, _)| !lantern.lit)
        .map(|(e, _, t)| ((!wanted(e), !world.has_strand::<Collider3D>(e)), t.translation))
        .collect();
    dead.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.distance_squared(at).total_cmp(&b.1.distance_squared(at))));
    dead.first().and_then(|(_, pos)| standing_spot(world, *pos))
}

/// Plays until the scene reports that it is finished, calling `each_tick` after every tick.
/// Returns whether it finished within `max_ticks`.
pub fn play_to_end(
    session: &mut GameSession,
    max_ticks: u64,
    mut each_tick: impl FnMut(&mut GameSession),
) -> Result<bool, LoomError> {
    let mut player = Autoplayer::default();
    for _ in 0..max_ticks {
        let input = player.input(&session.sim.world);
        session.sim.step(input)?;
        each_tick(session);
        if session.sim.world.query::<StageStrand>().any(|(_, stage)| stage.finished) {
            return Ok(true);
        }
    }
    Ok(false)
}
