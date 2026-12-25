use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use saan_asset::AssetStore;
use saan_audio::AudioEngine;
use saan_core::{EventWeftStrand, InputStrand, ScenePattern, StageStrand, World};
use saan_render::autoplay::{play_to_end, Autoplayer};
use saan_render::gpu::HeadlessRenderer;
use saan_render::session::{gameplay_loom, GameSession};
use saan_render::window::{run_windowed, WindowOptions};
use saan_render::RenderLoom;
use saan_script::ScriptHost;

/// Thirty minutes of play: far longer than any scene should take.
const PLAYTHROUGH_LIMIT: u64 = 30 * 60 * 60;

#[derive(Parser)]
#[command(
    name = "saan",
    version,
    about = "Saan (สาน) — 2.5D & 3D Hybrid Game Engine Craft Station"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize a new Saan HD-2D & 3D diorama scene project (.saan)
    Init {
        /// Target directory or .saan file path (default: ./scene.saan)
        #[arg(default_value = "scene.saan")]
        path: PathBuf,
        /// Overwrite existing scene file if present
        #[arg(long)]
        force: bool,
        /// Scene template ("arpg_clash", "diorama_sandbox", or "default")
        #[arg(long, default_value = "arpg_clash")]
        template: String,
    },
    /// Inspect a .saan scene pattern and check Loom + Render Graph tension
    Inspect {
        /// Path to the .saan scene pattern file
        #[arg(default_value = "scene.saan")]
        scene: PathBuf,
    },
    /// Weave (simulate) a scene without a window. A staged scene is played to its end, and failing that is an error
    Weave {
        /// Path to the .saan scene pattern file
        #[arg(default_value = "scene.saan")]
        scene: PathBuf,
        /// Step this many ticks (60 per second) with no input instead of playing the scene through
        #[arg(long)]
        frames: Option<u32>,
    },
    /// Play a staged scene off screen and measure how long each frame takes, GPU included
    Bench {
        /// Path to the .saan scene pattern file
        #[arg(default_value = "scene.saan")]
        scene: PathBuf,
        #[arg(long, default_value_t = 2560)]
        width: u32,
        #[arg(long, default_value_t = 1440)]
        height: u32,
        /// Fail if more than 1% of frames take longer than this many milliseconds
        #[arg(long, default_value_t = 10.0)]
        budget_ms: f64,
    },
    /// Launch an interactive winit + wgpu window running the 2.5D + 3D scene
    Run {
        /// Path to the .saan scene pattern file (if missing, runs the default HD-2D Diorama scene)
        #[arg(default_value = "scene.saan")]
        scene: PathBuf,
        /// Window width in logical pixels
        #[arg(long, default_value_t = 1280)]
        width: u32,
        /// Window height in logical pixels
        #[arg(long, default_value_t = 720)]
        height: u32,
        /// Optional maximum number of rendered frames before auto-closing (useful for verification)
        #[arg(long)]
        max_frames: Option<u32>,
    },
    /// Launch the interactive Saan Craft Editor (hierarchy, strand inspector, tile brush, .saan save)
    Edit {
        /// Path to the .saan scene pattern file (if missing, loads the default HD-2D Diorama scene)
        #[arg(default_value = "scene.saan")]
        scene: PathBuf,
        /// Window width in logical pixels
        #[arg(long, default_value_t = 1280)]
        width: u32,
        /// Window height in logical pixels
        #[arg(long, default_value_t = 720)]
        height: u32,
        /// Optional maximum number of rendered frames before auto-closing (useful for verification)
        #[arg(long)]
        max_frames: Option<u32>,
    },
}

/// A path without the `.saan` extension is a project folder holding `scene.saan`.
fn scene_file(path: PathBuf) -> PathBuf {
    if path.is_file() || path.extension().is_some_and(|e| e == "saan") { path } else { path.join("scene.saan") }
}

/// The scene to open. With no scene given and none here, that is one of the shipped scenes.
fn resolve_scene_path(path: PathBuf) -> PathBuf {
    let path = scene_file(path);
    if path == Path::new("scene.saan") && !path.exists() {
        for name in ["lanterns_of_the_woven_shrine", "arpg_shrine_clash", "diorama_sandbox"] {
            let shipped = PathBuf::from(format!("assets/scenes/{name}.saan"));
            if shipped.exists() {
                return shipped;
            }
        }
    }
    path
}

fn load_scene(path: &Path) -> Result<ScenePattern> {
    ScenePattern::load_from_file(path).with_context(|| format!("Failed to load scene '{}'", path.display()))
}

/// Starts a silent session for checking a scene. Any asset that needs a placeholder is an error.
fn checked_session(path: &Path) -> Result<GameSession> {
    let session = GameSession::new(&load_scene(path)?, Some(path), false)?;
    let errors = session.assets.errors();
    if !errors.is_empty() {
        let list: Vec<String> = errors.iter().map(|(asset, err)| format!("  - {asset}: {err}")).collect();
        bail!("{} assets of '{}' did not load:\n{}", list.len(), path.display(), list.join("\n"));
    }
    Ok(session)
}

fn is_staged(session: &GameSession) -> bool {
    session.sim.world.query::<StageStrand>().next().is_some()
}

fn weave(path: &Path, frames: Option<u32>) -> Result<()> {
    let mut session = checked_session(path)?;
    if frames.is_none() && is_staged(&session) {
        let mut last = None;
        let finished = play_to_end(&mut session, PLAYTHROUGH_LIMIT, |s| {
            if let Some((_, stage)) = s.sim.world.query::<StageStrand>().next() {
                let now = (stage.lit_count, stage.track.clone(), stage.objective.clone());
                if last.as_ref() != Some(&now) {
                    println!("{:>6.1} s  {} of {} lit  [{}] {}", s.sim.tick() as f32 / 60.0, now.0, stage.lantern_total, now.1, now.2);
                    last = Some(now);
                }
            }
        })?;
        if !finished {
            bail!("The scripted playthrough did not finish; it stopped at {last:?}");
        }
        println!("Finished after {:.1} s, world hash {:016x}", session.sim.tick() as f32 / 60.0, session.sim.world.state_hash());
        return Ok(());
    }

    let render_loom = RenderLoom::hd2d_pipeline();
    let frames = frames.unwrap_or(1);
    for tick in 1..=frames {
        session.sim.step(InputStrand::default())?;
        let frame = render_loom.extract_frame(&session.sim.world);
        println!("[Tick {tick}/{frames}] 3D Meshes: {} | 2.5D Sprites: {}", frame.meshes_3d.len(), frame.sprites_25d.len());
        if let Some((_, bus)) = session.sim.world.query::<EventWeftStrand>().next() {
            for event in &bus.current_events {
                println!("   ~ EventWeft: {event:?}");
            }
        }
    }
    Ok(())
}

fn bench(path: &Path, width: u32, height: u32, budget_ms: f64) -> Result<()> {
    let mut session = checked_session(path)?;
    if !is_staged(&session) {
        bail!("'{}' has no stage, so there is nothing to play through", path.display());
    }
    let mut gpu = HeadlessRenderer::new(width, height)?;
    let render_loom = RenderLoom::hd2d_pipeline();
    let mut player = Autoplayer::default();
    let mut times = Vec::new();
    let mut finished = false;
    while !finished && session.sim.tick() < PLAYTHROUGH_LIMIT {
        let input = player.input(&session.sim.world);
        let start = Instant::now();
        session.sim.step(input)?;
        let frame = render_loom.extract_frame(&session.sim.view());
        gpu.render(&frame, &mut session.assets, session.sim.tick() as f32 / 60.0);
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        finished = session.sim.world.query::<StageStrand>().any(|(_, stage)| stage.finished);
    }
    // The first second includes one-time uploads that a player sees as loading.
    let mut times = times.split_off(times.len().min(60));
    times.sort_by(f64::total_cmp);
    let at = |share: f64| times.get(((times.len() as f64 * share) as usize).min(times.len().saturating_sub(1))).copied().unwrap_or(0.0);
    println!("{} frames at {width}x{height}: median {:.2} ms, 99% under {:.2} ms, worst {:.2} ms", times.len(), at(0.5), at(0.99), at(1.0));
    if at(0.99) > budget_ms {
        bail!("Over the budget of {budget_ms} ms");
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Init {
            path,
            force,
            template,
        } => {
            // Never a shipped scene, which --force would overwrite.
            let scene_path = scene_file(path);
            if scene_path.exists() && !force {
                bail!(
                    "Scene file '{}' already exists (use --force to overwrite)",
                    scene_path.display()
                );
            }

            let default_title = match template.as_str() {
                "default" => "Saan HD-2D Diorama",
                "diorama_sandbox" => "Saan Unified Diorama Sandbox",
                _ => "Saan ARPG: Ancient Shrine Clash",
            };

            let title = scene_path
                .file_stem()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty() && *s != "scene")
                .unwrap_or(default_title);

            let pattern = match template.as_str() {
                "default" => ScenePattern::default_hd2d_diorama(title),
                "diorama_sandbox" => ScenePattern::diorama_sandbox(title),
                _ => ScenePattern::arpg_shrine_clash(title),
            };
            pattern
                .save_to_file(&scene_path)
                .with_context(|| format!("Failed to write scene to {}", scene_path.display()))?;

            println!(
                "Initialized Saan 2.5D/3D scene pattern at {}",
                scene_path.display()
            );
            println!("  Title:    {}", pattern.title);
            println!("  Entities: {} interwoven warp threads", pattern.entities.len());
        }

        Commands::Inspect { scene } => {
            let scene_path = resolve_scene_path(scene);
            let pattern = load_scene(&scene_path)?;

            let mut world = World::new();
            pattern.weave_into_world(&mut world);

            let assets = AssetStore::for_scene(Some(&scene_path));
            let scripts = Arc::new(Mutex::new(ScriptHost::new(assets.root())));
            let loom = gameplay_loom(scripts, Some(AudioEngine::new(assets.root())))?;
            let tension = loom.inspect_tension();
            let render_loom = RenderLoom::hd2d_pipeline();
            let frame = render_loom.extract_frame(&world);

            println!("=== Saan Loom & Scene Tension Report ===");
            println!("Scene:         {} (v{})", pattern.title, pattern.version);
            println!("Live Entities: {}", world.entity_count());
            println!("Strand Counts:");
            for (strand, count) in world.strand_counts() {
                println!("  - {:<18} {}", strand, count);
            }
            println!("\nGameplay Loom Tension:");
            println!("  - Taut (Valid):     {}", tension.is_taut());
            println!("  - Systems:          {:?}", tension.execution_order);
            println!("  - Hazards:          {}", tension.hazards.len());
            for h in &tension.hazards {
                println!(
                    "    * {:?}: {} <-> {} on strand '{}'",
                    h.kind, h.system_a, h.system_b, h.strand
                );
            }

            println!("\n2.5D + 3D Render Loom Schedule:");
            for pass in &frame.pass_order {
                println!("  -> {pass}");
            }
            println!(
                "  - 3D Mesh Batches:        {}",
                frame.meshes_3d.len()
            );
            println!(
                "  - 2.5D Sprite Interlaces: {} (back-to-front sorted)",
                frame.sprites_25d.len()
            );
            println!(
                "  - Shadow Casters:         {}",
                frame.shadow_casters_count
            );

            if !tension.is_taut() {
                bail!("Loom tension check failed (cycles or strand hazards detected)");
            }
        }

        Commands::Weave { scene, frames } => weave(&resolve_scene_path(scene), frames)?,

        Commands::Bench { scene, width, height, budget_ms } => {
            bench(&resolve_scene_path(scene), width, height, budget_ms)?;
        }

        Commands::Run {
            scene,
            width,
            height,
            max_frames,
        } => {
            let scene_path = resolve_scene_path(scene);
            let pattern = if scene_path.exists() {
                load_scene(&scene_path)?
            } else {
                println!(
                    "No '{}' found; weaving flagship ARPG Ancient Shrine Clash scene...",
                    scene_path.display()
                );
                ScenePattern::arpg_shrine_clash("Saan ARPG: Ancient Shrine Clash")
            };

            println!("Launching Saan wgpu + winit viewport: '{}'", pattern.title);
            println!("Controls: [WASD] Move | [Left Click / J / Z] Melee Attack Combo | [Shift / K] Dash Roll | [Right Click / L / X] Spirit Orb | [F / H] Interact | [Q / E] Orbit | [R / V] Zoom | [Space] Pause | [Esc] Quit");
            println!("Woven Inspector: [Tab / F1] Toggle HUD | [1 / 2] Cycle Entity | [[ / ]] DOF Focus | [- / =] DOF Blur | [, / .] Sun Light");

            let watch_path = scene_path.exists().then_some(scene_path);
            run_windowed(
                pattern,
                WindowOptions {
                    width,
                    height,
                    max_frames,
                    watch_path,
                },
            )?;
        }

        Commands::Edit {
            scene,
            width,
            height,
            max_frames,
        } => {
            let scene_path = resolve_scene_path(scene);
            let pattern = if scene_path.exists() {
                load_scene(&scene_path)?
            } else {
                println!(
                    "No '{}' found; loading flagship ARPG Ancient Shrine Clash scene for editor...",
                    scene_path.display()
                );
                ScenePattern::arpg_shrine_clash("Saan ARPG: Ancient Shrine Clash")
            };

            println!("Launching Saan Craft Editor: '{}'", pattern.title);
            println!("Tools: [Tab] Cycle Tool | [T] Cycle Tile Brush | [P] Paint Tile | [1..3] Spawn | [D] Duplicate | [Del] Delete | [Z / Y] Undo / Redo");
            println!("Entity: [I/J/K/L] Nudge Selected | [Space] Play/Pause | [Esc] Stop Play / Deselect | [S] Save Scene");

            saan_editor::run_editor(
                pattern,
                saan_editor::EditorOptions {
                    width,
                    height,
                    scene_path: Some(scene_path),
                    max_frames,
                },
            )?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_scene_goes_where_it_was_asked_for() {
        assert_eq!(scene_file("my-diorama".into()), Path::new("my-diorama/scene.saan"));
        assert_eq!(scene_file("scene.saan".into()), Path::new("scene.saan"));
        assert_eq!(scene_file("a/b.saan".into()), Path::new("a/b.saan"));
    }
}
