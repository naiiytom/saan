//! The Spool: a bounded record of recent play that can be Unwoven and Rewoven.
//!
//! It keeps a World snapshot every [`KEYFRAME_TICKS`] ticks plus the player's input for every tick.
//! Any tick in between is rebuilt by re-simulating from the snapshot before it.

use std::collections::VecDeque;

use crate::ecs::{EntityId, Strand, World};
use crate::loom::{Loom, LoomError};
use crate::strands::{CameraRig, InputStrand, Transform};

/// Length of one simulation tick in seconds.
pub const TICK_SECONDS: f32 = 1.0 / 60.0;
const KEYFRAME_TICKS: u64 = 30;
/// 30 seconds of history.
const SPOOL_TICKS: u64 = 30 * 60;
/// Ticks run per rendered frame at most, so a slow frame cannot snowball.
const MAX_TICKS_PER_FRAME: u32 = 5;

struct Spool<I> {
    keyframes: VecDeque<(u64, World)>,
    /// `inputs[i]` produced tick `first_input_tick + i + 1`.
    inputs: VecDeque<I>,
    first_input_tick: u64,
}

impl<I> Spool<I> {
    fn starting_at(tick: u64, world: &World) -> Self {
        Self { keyframes: [(tick, world.clone())].into(), inputs: VecDeque::new(), first_input_tick: tick }
    }
}

/// Runs a [`Loom`] over a [`World`] at a fixed rate and records it on the Spool.
///
/// `I` is the Strand that carries the player's input. A game with controls of its own puts its own type here
/// and reads it in its Wefts. Everything a tick needs from outside the World must be in it, or replays diverge.
pub struct Simulation<I = InputStrand> {
    pub world: World,
    pub loom: Loom,
    pub paused: bool,
    tick: u64,
    accumulator: f64,
    previous: World,
    spool: Spool<I>,
}

impl<I: Strand + Default> Simulation<I> {
    pub fn new(mut world: World, loom: Loom) -> Self {
        if world.query::<I>().next().is_none() {
            let input = world.spawn();
            world.weave_strand(input, I::default());
        }
        Self {
            previous: world.clone(),
            spool: Spool::starting_at(0, &world),
            world,
            loom,
            paused: false,
            tick: 0,
            accumulator: 0.0,
        }
    }

    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// Oldest and newest ticks that can be Unwoven to.
    pub fn spool_range(&self) -> (u64, u64) {
        let oldest = self.spool.keyframes.front().map_or(self.tick, |(t, _)| *t);
        (oldest, self.spool.first_input_tick + self.spool.inputs.len() as u64)
    }

    /// Forgets recorded history and starts again from the current World.
    /// Needed whenever the World or its rules change in a way a replay could not repeat.
    pub fn restart_spool(&mut self) {
        self.spool = Spool::starting_at(self.tick, &self.world);
        self.previous = self.world.clone();
    }

    /// Replaces the World, for example after a scene reload or an editor undo.
    pub fn replace_world(&mut self, world: World) {
        self.world = world;
        self.restart_spool();
    }

    /// Runs as many ticks as `real_seconds` calls for. Returns how many ran.
    ///
    /// Each of them gets a copy of `input`: none on a fast frame, several on a slow one. That suits held keys.
    /// A one-off order must be sent again after 0 ticks, and numbered so a Weft can ignore a repeat.
    pub fn advance(&mut self, real_seconds: f64, input: I) -> Result<u32, LoomError> {
        if self.paused {
            return Ok(0);
        }
        self.accumulator = (self.accumulator + real_seconds)
            .min(f64::from(TICK_SECONDS) * f64::from(MAX_TICKS_PER_FRAME));
        let mut ran = 0;
        while self.accumulator >= f64::from(TICK_SECONDS) {
            self.accumulator -= f64::from(TICK_SECONDS);
            self.step(input.clone())?;
            ran += 1;
        }
        Ok(ran)
    }

    /// Runs exactly one tick. After an Unweave this Reweaves: the abandoned future is dropped.
    pub fn step(&mut self, input: I) -> Result<(), LoomError> {
        let kept = self.tick - self.spool.first_input_tick;
        self.spool.inputs.truncate(kept as usize);
        while self.spool.keyframes.back().is_some_and(|(t, _)| *t > self.tick) {
            self.spool.keyframes.pop_back();
        }

        self.previous = self.world.clone();
        self.run(input.clone(), false)?;
        self.spool.inputs.push_back(input);
        if self.tick.is_multiple_of(KEYFRAME_TICKS) {
            self.spool.keyframes.push_back((self.tick, self.world.clone()));
        }
        // Drop the oldest keyframe only once the next one can take over its duty.
        while self.spool.keyframes.get(1).is_some_and(|(t, _)| t + SPOOL_TICKS <= self.tick) {
            self.spool.keyframes.pop_front();
            let oldest = self.spool.keyframes[0].0;
            self.spool.inputs.drain(..(oldest - self.spool.first_input_tick) as usize);
            self.spool.first_input_tick = oldest;
        }
        Ok(())
    }

    fn run(&mut self, input: I, replay: bool) -> Result<(), LoomError> {
        if let Some((_, strand)) = self.world.query_mut::<I>().next() {
            *strand = input;
        }
        if replay {
            self.loom.replay_step(&mut self.world, TICK_SECONDS)?;
        } else {
            self.loom.step(&mut self.world, TICK_SECONDS)?;
        }
        self.tick += 1;
        Ok(())
    }

    /// Unweaves (or moves forward again) to a recorded tick, silently. Clamped to the Spool's range.
    pub fn unweave_to(&mut self, tick: u64) -> Result<u64, LoomError> {
        let (oldest, newest) = self.spool_range();
        let target = tick.clamp(oldest, newest);
        let Some((from, world)) = self.spool.keyframes.iter().rev().find(|(t, _)| *t <= target) else {
            return Ok(self.tick);
        };
        self.tick = *from;
        self.world = world.clone();
        while self.tick < target {
            let input = self.spool.inputs[(self.tick - self.spool.first_input_tick) as usize].clone();
            self.run(input, true)?;
        }
        self.previous = self.world.clone();
        self.accumulator = 0.0;
        Ok(self.tick)
    }

    /// Marks an edit made while Unwoven, so stepping forward continues from the edited World.
    pub fn commit_edit(&mut self) {
        let kept = (self.tick - self.spool.first_input_tick) as usize;
        self.spool.inputs.truncate(kept);
        while self.spool.keyframes.back().is_some_and(|(t, _)| *t >= self.tick) {
            self.spool.keyframes.pop_back();
        }
        self.spool.keyframes.push_back((self.tick, self.world.clone()));
        self.previous = self.world.clone();
    }

    /// The World to draw: poses blended between the last two ticks, so motion stays smooth at any frame rate.
    pub fn view(&self) -> World {
        let t = (self.accumulator / f64::from(TICK_SECONDS)) as f32;
        let mut view = self.world.clone();
        let old: Vec<(EntityId, Transform)> = view
            .query::<Transform>()
            .filter_map(|(e, now)| {
                let before = self.previous.get_strand::<Transform>(e)?;
                (before != now).then_some((e, *before))
            })
            .collect();
        for (entity, before) in old {
            if let Some(now) = view.get_strand_mut::<Transform>(entity) {
                now.translation = before.translation.lerp(now.translation, t);
                now.rotation = before.rotation.slerp(now.rotation, t);
                now.scale = before.scale.lerp(now.scale, t);
            }
        }
        for (entity, cam) in view.query_mut::<CameraRig>() {
            if let Some(before) = self.previous.get_strand::<CameraRig>(entity) {
                cam.eye = before.eye.lerp(cam.eye, t);
                cam.target = before.target.lerp(cam.target, t);
            }
        }
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Access, ScenePattern, WeftSystem};
    use glam::Vec3;

    fn sim() -> Simulation {
        let mut world = World::new();
        ScenePattern::arpg_shrine_clash("Spool").weave_into_world(&mut world);
        Simulation::new(world, Loom::with_default_gameplay())
    }

    fn input(i: u64) -> InputStrand {
        InputStrand {
            move_axis: Vec3::new((i as f32 * 0.1).sin(), 0.0, 1.0),
            orbit_yaw: (i % 7) as f32 * 0.1,
            ..Default::default()
        }
    }

    #[test]
    fn unweave_then_reweave_repeats_history_exactly() {
        let mut sim = sim();
        let mut hashes = vec![sim.world.state_hash()];
        for i in 0..200 {
            sim.step(input(i)).unwrap();
            hashes.push(sim.world.state_hash());
        }
        for target in [0, 1, 29, 30, 31, 137, 200] {
            sim.unweave_to(target).unwrap();
            assert_eq!(sim.world.state_hash(), hashes[target as usize], "tick {target}");
        }
        sim.unweave_to(77).unwrap();
        for i in 77..200 {
            sim.step(input(i)).unwrap();
        }
        assert_eq!(sim.world.state_hash(), hashes[200]);
    }

    /// A game's own input: any number of orders per tick, so it cannot be `Copy`.
    #[derive(Debug, Clone, Default)]
    struct Orders(Vec<Vec3>);

    struct ObeyOrders;

    impl WeftSystem for ObeyOrders {
        fn name(&self) -> &'static str {
            "obey_orders"
        }

        fn access(&self) -> Access {
            Access::new().reads::<Orders>().writes::<Transform>()
        }

        fn weave(&mut self, world: &mut World, _dt: f32) {
            let orders = world.query::<Orders>().next().map(|(_, o)| o.0.clone()).unwrap_or_default();
            for (_, at) in world.query_mut::<Transform>() {
                for order in &orders {
                    at.translation = at.translation * 0.5 + *order;
                }
            }
        }
    }

    #[test]
    fn a_games_own_input_type_replays_exactly() {
        let mut world = World::new();
        let unit = world.spawn();
        world.weave_strand(unit, Transform::default());
        let mut loom = Loom::new();
        loom.add_system(ObeyOrders).unwrap();
        let mut sim = Simulation::<Orders>::new(world, loom);
        assert!(sim.world.query::<InputStrand>().next().is_none());

        let orders = |i: u64| Orders((0..i % 4).map(|n| Vec3::new(i as f32, 0.0, n as f32)).collect());
        let mut hashes = vec![sim.world.state_hash()];
        for i in 0..100 {
            sim.step(orders(i)).unwrap();
            hashes.push(sim.world.state_hash());
        }
        assert_ne!(sim.world.get_strand::<Transform>(unit).unwrap().translation, Vec3::ZERO);
        for target in [0, 1, 29, 30, 31, 77, 100] {
            sim.unweave_to(target).unwrap();
            assert_eq!(sim.world.state_hash(), hashes[target as usize], "tick {target}");
        }
        sim.unweave_to(50).unwrap();
        for i in 50..100 {
            sim.step(orders(i)).unwrap();
        }
        assert_eq!(sim.world.state_hash(), hashes[100]);
    }

    #[test]
    fn history_is_bounded_and_still_unweaves_at_its_oldest_tick() {
        let mut sim = sim();
        for i in 0..SPOOL_TICKS + 100 {
            sim.step(input(i)).unwrap();
        }
        let (oldest, newest) = sim.spool_range();
        assert_eq!(newest, SPOOL_TICKS + 100);
        assert!((SPOOL_TICKS..=SPOOL_TICKS + KEYFRAME_TICKS).contains(&(newest - oldest)));
        assert_eq!(sim.unweave_to(0).unwrap(), oldest);
        assert_eq!(sim.unweave_to(u64::MAX).unwrap(), newest);
    }

    #[test]
    fn an_edit_made_while_unwoven_survives_reweaving() {
        let mut sim = sim();
        for i in 0..100 {
            sim.step(input(i)).unwrap();
        }
        sim.unweave_to(50).unwrap();
        let (e, _) = sim.world.query::<crate::HealthStrand>().next().unwrap();
        sim.world.get_strand_mut::<crate::HealthStrand>(e).unwrap().current = 7.0;
        sim.commit_edit();
        for i in 50..70 {
            sim.step(input(i)).unwrap();
        }
        sim.unweave_to(60).unwrap();
        assert_eq!(sim.world.get_strand::<crate::HealthStrand>(e).unwrap().current, 7.0);
        assert_eq!(sim.spool_range().1, 70);
    }

    #[test]
    fn frame_rate_does_not_change_the_result() {
        let run = |frame: f64, frames: usize| {
            let mut sim = sim();
            let mut ticks = 0;
            for _ in 0..frames {
                ticks += sim.advance(frame, InputStrand::default()).unwrap();
            }
            (ticks, sim.world.state_hash())
        };
        // Half a tick of slack keeps rounding from deciding whether the last tick ran.
        let tick = f64::from(TICK_SECONDS);
        assert_eq!(run(tick * 1.0001, 60), run(tick * 0.50005, 120));
    }
}
