use std::path::{Path, PathBuf};

use saan_core::{HealthStrand, HurtboxStrand, NameStrand, ScenePattern, StageStrand, Transform, World};
use saan_render::session::GameSession;

/// Eight minutes of play.
#[allow(dead_code)]
pub const LIMIT: u64 = 8 * 60 * 60;

pub fn scene(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/scenes").join(format!("{name}.saan"))
}

pub fn silent_session(name: &str) -> GameSession {
    let path = scene(name);
    let pattern = ScenePattern::load_from_file(&path).unwrap();
    let session = GameSession::new(&pattern, Some(&path), false).unwrap();
    assert!(session.assets.errors().is_empty(), "{:?}", session.assets.errors());
    session
}

#[allow(dead_code)]
pub fn stage(world: &World) -> &StageStrand {
    world.query::<StageStrand>().next().expect("the scene has a stage").1
}

/// Who is where, for explaining a playthrough that got stuck.
#[allow(dead_code)]
pub fn describe(world: &World) -> String {
    let stage = stage(world);
    let mut out = format!("{} lit, '{}'", stage.lit_count, stage.objective);
    for (e, _, at) in world.query_pair::<HurtboxStrand, Transform>() {
        let name = world.get_strand::<NameStrand>(e).map_or("?", |n| n.0.as_str());
        let health = world.get_strand::<HealthStrand>(e).map_or(0.0, |h| h.current);
        out += &format!("; {name} {health:.0} hp at {:.1}", at.translation);
    }
    out
}
