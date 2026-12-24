//! A running game: the fixed-step simulation together with the assets, scripts and sound it needs.
//! `saan run`, `saan edit` and `saan weave` all drive the scene through this.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use saan_asset::AssetStore;
use saan_audio::AudioEngine;
use saan_core::{Loom, LoomError, SceneHotReloader, ScenePattern, Simulation, World};
use saan_script::ScriptHost;

const RELOAD_INTERVAL: Duration = Duration::from_millis(500);

pub struct GameSession {
    pub sim: Simulation,
    pub assets: AssetStore,
    pub scripts: Arc<Mutex<ScriptHost>>,
    pub audio: Option<AudioEngine>,
    scene: Option<SceneHotReloader>,
    last_poll: Instant,
}

/// Builds the standard gameplay Loom. Without an audio engine the scene runs silently.
pub fn gameplay_loom(scripts: Arc<Mutex<ScriptHost>>, audio: Option<AudioEngine>) -> Result<Loom, LoomError> {
    let mut loom = Loom::with_default_gameplay();
    saan_spatial::register_spatial_systems(&mut loom)?;
    saan_script::register_scripting_systems(&mut loom, scripts)?;
    if let Some(engine) = audio {
        saan_audio::register_audio_systems(&mut loom, engine)?;
    }
    Ok(loom)
}

impl GameSession {
    /// Weaves `pattern` into a new World and loads everything it uses.
    pub fn new(pattern: &ScenePattern, scene_path: Option<&Path>, with_audio: bool) -> Result<Self, LoomError> {
        let mut assets = AssetStore::for_scene(scene_path);
        assets.load_scene(pattern);
        let scripts = Arc::new(Mutex::new(ScriptHost::new(assets.root())));
        let audio = with_audio.then(|| AudioEngine::new(assets.root()));
        let loom = gameplay_loom(Arc::clone(&scripts), audio.clone())?;

        let mut world = World::new();
        let spawned = pattern.weave_into_world(&mut world);
        assets.apply_clips(&mut world);
        let scene = scene_path
            .filter(|p| p.exists())
            .map(|p| SceneHotReloader::new(PathBuf::from(p), spawned));
        Ok(Self {
            sim: Simulation::new(world, loom),
            assets,
            scripts,
            audio,
            scene,
            last_poll: Instant::now(),
        })
    }

    /// Picks up edited textures, props, scripts and, if `scene_too`, the scene file.
    /// Returns a line for each change; those that affect play start a fresh Spool and say so.
    pub fn poll_reload(&mut self, scene_too: bool) -> Vec<String> {
        if self.last_poll.elapsed() < RELOAD_INTERVAL {
            return Vec::new();
        }
        self.last_poll = Instant::now();
        let mut lines = Vec::new();
        let mut restarts = false;
        for change in self.assets.poll_reload() {
            restarts |= change.restarts_spool;
            lines.push(format!("Reloaded {}", change.path));
        }
        let scripts = self.scripts.lock().map(|mut host| host.poll_reload()).unwrap_or_default();
        restarts |= !scripts.is_empty();
        lines.extend(scripts.iter().map(|path| format!("Reloaded {path}")));
        if scene_too && let Some(scene) = &mut self.scene {
            match scene.poll_reload(&mut self.sim.world) {
                Ok(Some(title)) => {
                    restarts = true;
                    lines.push(format!("Reloaded scene '{title}'"));
                }
                Ok(None) => {}
                Err(err) => lines.push(format!("Scene not reloaded: {err}")),
            }
        }
        if restarts {
            self.assets.apply_clips(&mut self.sim.world);
            self.sim.restart_spool();
            lines.push("Play changed, so the Spool starts over from here".to_string());
        }
        lines
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.sim.paused = paused;
        if let Some(audio) = &self.audio {
            audio.set_paused(paused);
        }
    }
}
