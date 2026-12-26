use std::path::Path;

use egui::{Pos2, Rect};
use saan_core::{ColliderShape, HealthStrand, HurtboxStrand, Loom};
use saan_render::session::GameSession;

use super::*;

const TICK: f64 = 1.0 / 60.0;

fn open(path: &Path) -> (EditorState, GameSession) {
    let pattern = ScenePattern::load_from_file(path).unwrap();
    let session = GameSession::new(&pattern, Some(path), false).unwrap();
    assert!(session.assets.errors().is_empty(), "{:?}", session.assets.errors());
    let mut state = EditorState::new(pattern.title.clone(), Some(path.to_path_buf()));
    state.scene_description = pattern.description;
    (state, session)
}

fn slice_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/scenes/lanterns_of_the_woven_shrine.saan")
}

fn named(world: &World, name: &str) -> EntityId {
    world.query::<NameStrand>().find(|(_, n)| n.0 == name).unwrap().0
}

fn empty_sim(world: World) -> Simulation {
    Simulation::new(world, Loom::with_default_gameplay())
}

#[test]
fn tools_and_brush_tiles_cycle_back_to_the_start() {
    let mut state = EditorState::new("Test", None);
    for _ in 0..5 {
        state.cycle_tool();
        state.cycle_tile_type();
    }
    assert_eq!((state.active_tool, state.brush_tile_type), (EditorTool::Select, TileType::Grass));
}

#[test]
fn painting_a_cell_twice_replaces_the_tile_and_it_can_be_walked_on() {
    let mut state = EditorState::new("Test", None);
    let mut world = World::new();
    state.brush_elevation = 0.4;
    state.paint_tile_at(3, 4, &mut world);
    state.brush_tile_type = TileType::Stone;
    let tile = state.paint_tile_at(3, 4, &mut world);
    assert_eq!(world.query::<Mesh3D>().count(), 1);
    let collider = world.get_strand::<Collider3D>(tile).unwrap();
    assert!(matches!(collider.shape, ColliderShape::Aabb3D { .. }));
    assert!((height_at(&world, Vec3::new(3.5, 0.0, 4.5)) - 0.4).abs() < 1e-5);
    // Prefabs land on top of what is under the cursor.
    state.cursor_world_pos = Vec3::new(3.5, 0.0, 4.5);
    let hero = state.spawn_prefab("sprite_hero", &mut world);
    assert!((world.get_strand::<Transform>(hero).unwrap().translation.y - 0.4).abs() < 1e-5);
}

#[test]
fn edits_undo_redo_and_picking_work_together() {
    let mut state = EditorState::new("Test", None);
    let mut world = World::new();
    let first = state.spawn_prefab("stone_cube", &mut world);
    state.cursor_world_pos = Vec3::new(5.0, 0.0, 0.0);
    let second = state.spawn_prefab("stone_cube", &mut world);
    world.get_strand_mut::<NameStrand>(first).unwrap().0 = "rock".into();
    world.get_strand_mut::<NameStrand>(second).unwrap().0 = "rock".into();

    // Copying goes by id, since names can repeat.
    let copy = state.duplicate_selected(&mut world).unwrap();
    assert_eq!(world.get_strand::<Transform>(copy).unwrap().translation.x, 6.0);
    assert!(world.get_strand::<NameStrand>(copy).unwrap().0.starts_with("rock_copy_"));
    assert!(state.undo(&mut world));
    assert_eq!((world.query::<Transform>().count(), state.selected_entity), (2, None));
    assert!(state.redo(&mut world));
    assert_eq!(world.query::<Transform>().count(), 3);

    let picked = state.pick_entity_along_ray(Vec3::new(5.0, 0.5, 9.0), Vec3::NEG_Z, &world);
    assert_eq!(picked, Some(second));
    state.rotate_selected(1.0, &mut world);
    state.scale_selected(2.0, &mut world);
    let transform = world.get_strand::<Transform>(second).unwrap();
    assert!((transform.rotation.to_euler(glam::EulerRot::YXZ).0 - 1.0).abs() < 1e-4);
    assert_eq!(transform.scale, Vec3::splat(2.0));
}

#[test]
fn one_slider_drag_is_one_undo_step() {
    let mut state = EditorState::new("Test", None);
    let mut world = World::new();
    let cube = state.spawn_prefab("stone_cube", &mut world);
    let x = |world: &World| world.get_strand::<Transform>(cube).unwrap().translation.x;
    for still_dragging in [true, true, false] {
        state.track_edits(&mut world, still_dragging, |state, world| state.translate_selected(Vec3::X, world));
    }
    state.track_edits(&mut world, false, |_, _| {});
    assert_eq!(x(&world), 3.0);
    state.undo(&mut world);
    assert_eq!(x(&world), 0.0);
}

#[test]
fn stop_brings_back_the_scene_and_keeps_its_undo_history() {
    let mut state = EditorState::new("Test", None);
    let mut world = World::new();
    let hero = state.spawn_prefab("sprite_hero", &mut world);
    world.get_strand_mut::<Velocity>(hero).unwrap().linear = Vec3::X * 2.0;
    let mut sim = empty_sim(world);
    let authored = sim.world.state_hash();

    state.simulation_mode = SimulationMode::StepOnce;
    assert_eq!(state.advance(&mut sim, 0.0, InputStrand::default()).unwrap(), 1);
    assert_eq!(state.simulation_mode, SimulationMode::Paused);
    assert!(sim.world.get_strand::<Transform>(hero).unwrap().translation.x > 0.0);
    assert!(!state.can_undo(), "edits from before Play are not undone inside it");
    state.delete_selected(&mut sim.world);

    state.stop(&mut sim);
    assert_eq!(sim.world.state_hash(), authored);
    assert!(state.can_undo() && !state.can_redo());
}

#[test]
fn the_slice_opens_saves_and_reopens_unchanged_even_mid_fight() {
    let (mut state, mut session) = open(&slice_path());
    let opened = session.sim.world.state_hash();
    // Next to the scenes, so that asset paths resolve the same way.
    let copy = slice_path().with_file_name(format!("editor_test_{}.saan.tmp", std::process::id()));
    state.scene_path = Some(copy.clone());
    state.save_to_file(&session.sim.world, &session.assets).unwrap();
    let saved = std::fs::read_to_string(&copy).unwrap();

    state.toggle_play();
    for _ in 0..300 {
        state.advance(&mut session.sim, TICK, InputStrand::default()).unwrap();
    }
    state.save_to_file(&session.sim.world, &session.assets).unwrap();
    let saved_in_play = std::fs::read_to_string(&copy).unwrap();
    let (_, reopened) = open(&copy);
    std::fs::remove_file(&copy).unwrap();

    assert_eq!(saved_in_play, saved);
    assert_eq!(reopened.sim.world.state_hash(), opened);
    let as_value = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let original: ScenePattern = ScenePattern::load_from_file(&slice_path()).unwrap();
    assert_eq!(as_value(&saved), as_value(&serde_json::to_string(&original).unwrap()));
}

#[test]
fn a_fight_can_be_scrubbed_edited_and_played_on() {
    let (mut state, mut session) = open(&slice_path());
    let sim = &mut session.sim;
    state.toggle_play();
    let hold = InputStrand { interact: true, ..Default::default() };
    // Skip the three opening cards, then wake the pond lantern from right beside it.
    for i in 0..12 {
        state.advance(sim, TICK * 1.01, if i % 2 == 0 { hold } else { InputStrand::default() }).unwrap();
    }
    let hero = named(&sim.world, "hero");
    state.record_undo_snapshot(&sim.world);
    sim.world.get_strand_mut::<Transform>(hero).unwrap().translation = Vec3::new(-11.5, 0.0, 3.2);
    let foes = |world: &World| world.query::<HurtboxStrand>().filter(|(_, h)| h.team != 0).count();
    for _ in 0..120 {
        state.advance(sim, TICK * 1.01, hold).unwrap();
    }
    assert_eq!(foes(&sim.world), 3, "the fight is on");

    let (now, hash) = (sim.tick(), sim.world.state_hash());
    state.scrub_to(sim, now - 40).unwrap();
    assert_ne!(sim.world.state_hash(), hash);
    state.scrub_to(sim, now).unwrap();
    assert_eq!(sim.world.state_hash(), hash);

    // An edit in the past becomes the new history.
    state.scrub_to(sim, now - 40).unwrap();
    state.record_undo_snapshot(&sim.world);
    sim.world.get_strand_mut::<HealthStrand>(hero).unwrap().max = 777.0;
    state.toggle_play();
    for _ in 0..10 {
        state.advance(sim, TICK * 1.01, InputStrand::default()).unwrap();
    }
    assert!(sim.spool_range().1 < now);
    state.scrub_to(sim, now - 38).unwrap();
    assert_eq!(sim.world.get_strand::<HealthStrand>(hero).unwrap().max, 777.0);
}

#[test]
fn the_whole_interface_builds_with_every_panel_filled() {
    let (mut state, mut session) = open(&slice_path());
    let ctx = egui::Context::default();
    let hero = named(&session.sim.world, "hero");
    let before = session.sim.world.state_hash();
    for (tool, selected) in [(EditorTool::Select, None), (EditorTool::Move, Some(hero)), (EditorTool::TileBrush, None)] {
        state.active_tool = tool;
        state.select(selected);
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let output = ctx.run(input, |ctx| build_editor_ui(ctx, &mut state, &mut session.sim, &session.assets));
        assert!(!ctx.tessellate(output.shapes, 1.0).is_empty());
    }
    assert_eq!(session.sim.world.state_hash(), before, "looking must not change the scene");
    assert!(!state.can_undo());
    assert!(EditorState::palette(&session.sim.world).contains(&"gloom_warden".to_string()));
}
