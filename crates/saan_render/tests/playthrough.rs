//! Plays "Lanterns of the Woven Shrine" from the gate to dawn without a window or sound.

mod common;

use common::{describe, silent_session, stage, LIMIT};
use glam::Vec3;
use saan_audio::stage_mix;
use saan_core::{
    EntityId, HealthStrand, HurtboxStrand, InputStrand, LanternStrand, NameStrand, PatternLibrary, Transform, World,
};
use saan_render::autoplay::{play_to_end, Autoplayer};
use saan_render::session::GameSession;

const SLICE: &str = "lanterns_of_the_woven_shrine";

fn named(world: &World, name: &str) -> EntityId {
    world.query::<NameStrand>().find(|(_, n)| n.0 == name).unwrap_or_else(|| panic!("no {name}")).0
}

fn position(world: &World, e: EntityId) -> Vec3 {
    world.get_strand::<Transform>(e).unwrap().translation
}

fn warden_health(world: &World) -> Option<f32> {
    let warden = world.query::<NameStrand>().find(|(_, n)| n.0 == "gloom_warden")?.0;
    world.get_strand::<HealthStrand>(warden).map(|h| h.current / h.max)
}

fn play_until(session: &mut GameSession, player: &mut Autoplayer, reached: impl Fn(&World) -> bool) {
    for _ in 0..LIMIT {
        if reached(&session.sim.world) {
            return;
        }
        let input = player.input(&session.sim.world);
        session.sim.step(input).unwrap();
    }
    panic!("never got there: {}", describe(&session.sim.world));
}

#[test]
fn the_whole_slice_plays_to_dawn_and_ends_the_same_every_time() {
    let run = || {
        let mut session = silent_session(SLICE);
        assert!(session.sim.loom.inspect_tension().is_taut());
        // Each entry: lanterns lit, music, number of looping sounds in the mix.
        let mut seen: Vec<(u32, String, usize)> = Vec::new();
        let done = play_to_end(&mut session, LIMIT, |s| {
            let stage = stage(&s.sim.world);
            let now = (stage.lit_count, stage.track.clone(), stage_mix(stage).len());
            if seen.last() != Some(&now) {
                seen.push(now);
            }
        });
        assert!(done.unwrap(), "stopped at {:?}", seen.last());
        (session.sim.tick(), session.sim.world.state_hash(), seen)
    };
    let (ticks, hash, seen) = run();
    let expected = [
        (0, "explore"),
        (0, "combat"),
        (0, "explore"),
        (1, "explore"),
        (1, "combat"),
        (1, "explore"),
        (2, "explore"),
        (2, "combat"),
        (2, "explore"),
        (3, "finale"),
        (3, "explore"),
        (3, "dawn"),
    ]
    // One track, three ambience layers and one warm layer per lit lantern.
    .map(|(lit, track)| (lit, track.to_string(), 4 + lit as usize));
    assert_eq!(seen, expected);
    assert_eq!(run(), (ticks, hash, seen));
}

#[test]
fn unweaving_mid_fight_and_mid_finale_repeats_the_same_future() {
    let mut session = silent_session(SLICE);
    let mut player = Autoplayer::default();
    let in_first_fight = |w: &World| stage(w).track == "combat";
    let half_beaten = |w: &World| warden_health(w).is_some_and(|h| h < 0.45);
    for moment in [&in_first_fight as &dyn Fn(&World) -> bool, &half_beaten] {
        play_until(&mut session, &mut player, moment);
        let sim = &mut session.sim;
        let (from, to) = (sim.tick().saturating_sub(200), sim.tick() + 90);
        while sim.tick() < to {
            sim.step(player.input(&sim.world)).unwrap();
        }
        let future = sim.world.state_hash();

        sim.unweave_to(from).unwrap();
        assert_ne!(sim.world.state_hash(), future);
        while sim.tick() < to {
            sim.step(player.input(&sim.world)).unwrap();
        }
        assert_eq!(sim.world.state_hash(), future, "from tick {from} to {to}");
    }
    assert!(play_to_end(&mut session, LIMIT, |_| {}).unwrap(), "{}", describe(&session.sim.world));
}

#[test]
fn hero_and_stalkers_climb_from_the_pond_to_the_plateau() {
    let mut session = silent_session(SLICE);
    let world = &mut session.sim.world;
    let director = named(world, "stage_director");
    world.unweave_strand::<saan_core::ScriptStrand>(director);
    let hero = named(world, "hero");
    world.get_strand_mut::<Transform>(hero).unwrap().translation = Vec3::new(3.5, 2.4, -13.0);
    world.get_strand_mut::<HealthStrand>(hero).unwrap().invulnerable = true;
    let pattern = world.query::<PatternLibrary>().next().unwrap().1.0["shadow_stalker"].clone();
    let stalker = pattern.weave_into(world);
    world.get_strand_mut::<Transform>(stalker).unwrap().translation = Vec3::new(-9.0, -0.4, 6.0);

    let mut climbed = false;
    for _ in 0..60 * 20 {
        session.sim.step(InputStrand::default()).unwrap();
        let world = &session.sim.world;
        climbed |= position(world, stalker).distance(position(world, hero)) < 2.0;
    }
    assert!(climbed, "the Stalker got stuck at {}", position(&session.sim.world, stalker));

    // The autoplayer walks the hero back down to the pond lantern, then up again to the one above the stairs.
    let world = &mut session.sim.world;
    world.despawn(stalker);
    let mut player = Autoplayer::default();
    for lantern in ["lantern_stairs", "lantern_grove", "lantern_pond"] {
        for (_, other) in session.sim.world.query_mut::<LanternStrand>() {
            other.lit = true;
        }
        let goal = named(&session.sim.world, lantern);
        session.sim.world.get_strand_mut::<LanternStrand>(goal).unwrap().lit = false;
        play_until(&mut session, &mut player, |w| position(w, hero).distance(position(w, goal)) < 1.6);
    }
}

#[test]
fn falling_keeps_lit_lanterns_and_restarts_only_the_current_fight() {
    let mut session = silent_session(SLICE);
    let mut player = Autoplayer::default();
    play_until(&mut session, &mut player, |w| stage(w).lit_count == 1 && stage(w).track == "combat");
    let world = &mut session.sim.world;
    let hero = named(world, "hero");
    let health = world.get_strand_mut::<HealthStrand>(hero).unwrap();
    health.current = 0.0;
    health.is_alive = false;
    for _ in 0..120 {
        session.sim.step(InputStrand::default()).unwrap();
    }
    let world = &session.sim.world;
    assert_eq!(world.get_strand::<HealthStrand>(hero).unwrap().current, 120.0);
    assert_eq!(world.query::<HurtboxStrand>().filter(|(_, h)| h.team != 0).count(), 0);
    let lit = world.query_pair::<LanternStrand, Transform>().into_iter().find(|(_, l, _)| l.lit).unwrap();
    assert!(lit.2.translation.distance(position(world, hero)) < 2.0, "wakes beside the lit lantern");
    assert_eq!((stage(world).lit_count, stage(world).track.as_str()), (1, "explore"));
    assert!(play_to_end(&mut session, LIMIT, |_| {}).unwrap(), "{}", describe(&session.sim.world));
}

#[test]
fn the_starter_scene_loads_and_its_script_patrols() {
    let pattern = saan_core::ScenePattern::default_hd2d_diorama("starter");
    let mut session = GameSession::new(&pattern, Some(&common::scene(SLICE)), false).unwrap();
    assert!(session.assets.errors().is_empty(), "{:?}", session.assets.errors());
    let hero = named(&session.sim.world, "wanderer_hero_25d");
    let mut furthest = 0.0_f32;
    for _ in 0..1200 {
        session.sim.step(InputStrand::default()).unwrap();
        furthest = furthest.max(position(&session.sim.world, hero).x);
    }
    let now = position(&session.sim.world, hero).x;
    assert!((3.0..3.2).contains(&furthest) && now < furthest - 1.0, "furthest {furthest}, now {now}");
}
