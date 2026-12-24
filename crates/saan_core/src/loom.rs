use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use petgraph::algo::{has_path_connecting, toposort};
use petgraph::graph::{DiGraph, NodeIndex};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ecs::{Access, World};
use crate::strands::{
    AudioEmitter3D, CameraFollow, CameraRig, EventWeftStrand, FlipbookStrand, FogOfWarStrand, GameplayEvent,
    InputStrand, NameStrand, ParticleEmitter3D, Sprite25D, Transform, Velocity,
};

/// A system ("Weft thread") that weaves through matching strands in the [`World`] each frame.
pub trait WeftSystem: Send + Sync {
    /// Unique identifier of this system in the Loom.
    fn name(&self) -> &'static str;

    /// Strands this system reads and writes. The Loom enforces the declaration while the system runs.
    fn access(&self) -> Access;

    /// Whether the system acts on the outside world (such as playing sound).
    /// The Spool skips these when it re-simulates old ticks.
    fn has_outside_effects(&self) -> bool {
        false
    }

    /// Execute one frame pass over the [`World`].
    fn weave(&mut self, world: &mut World, dt: f32);
}

/// Metadata describing a registered system node inside the [`Loom`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeftNode {
    pub name: String,
    pub reads: BTreeSet<String>,
    pub writes: BTreeSet<String>,
    /// Muted systems keep their place in the DAG but do not run.
    pub muted: bool,
}

struct WovenSystem {
    name: &'static str,
    access: Arc<Access>,
    system: Box<dyn WeftSystem>,
}

/// Kind of data hazard detected when two systems touch the same strand without an ordering path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HazardKind {
    ReadWrite,
    WriteWrite,
}

/// A potential concurrency or ordering ambiguity between two systems on a shared strand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrandHazard {
    pub system_a: String,
    pub system_b: String,
    pub strand: String,
    pub kind: HazardKind,
}

/// Result of running `Loom::inspect_tension()` on the system DAG.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TensionReport {
    pub system_count: usize,
    pub edge_count: usize,
    pub has_cycles: bool,
    pub execution_order: Vec<String>,
    pub hazards: Vec<StrandHazard>,
}

impl TensionReport {
    /// Returns `true` when the Loom has no cycles and no unsequenced read/write or write/write hazards.
    pub fn is_taut(&self) -> bool {
        !self.has_cycles && self.hazards.is_empty()
    }
}

#[derive(Debug, Error)]
pub enum LoomError {
    #[error("System '{0}' is already registered in the Loom")]
    DuplicateSystem(String),
    #[error("Unknown system '{0}' referenced in dependency edge")]
    UnknownSystem(String),
    #[error("Loom DAG contains a dependency cycle")]
    CycleDetected,
}

/// The Loom: schedules and executes [`WeftSystem`] passes over a [`World`] using a `petgraph` DAG.
#[derive(Default)]
pub struct Loom {
    graph: DiGraph<WeftNode, ()>,
    nodes_by_name: HashMap<String, NodeIndex>,
    /// Indexed by `NodeIndex`; nodes are never removed.
    systems: Vec<WovenSystem>,
    /// Batches of systems that may run side by side, rebuilt after the DAG changes.
    batches: Option<Vec<Vec<usize>>>,
}

impl Loom {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a Loom pre-configured with standard gameplay motion, flipbook animation, camera, and 3D audio systems.
    pub fn with_default_gameplay() -> Self {
        let mut loom = Self::new();
        loom.add_system(VelocityKinematicsSystem)
            .expect("Failed to register VelocityKinematicsSystem");
        loom.add_system(FlipbookAnimationWeftSystem)
            .expect("Failed to register FlipbookAnimationWeftSystem");
        loom.add_system(CameraOrbitWeftSystem)
            .expect("Failed to register CameraOrbitWeftSystem");
        loom.add_system(PositionalAudioWeftSystem)
            .expect("Failed to register PositionalAudioWeftSystem");
        loom.add_ordering("velocity_kinematics", "positional_audio_3d")
            .expect("Failed to order velocity_kinematics -> positional_audio_3d");
        loom.add_ordering("camera_orbit_input", "positional_audio_3d")
            .expect("Failed to order camera_orbit_input -> positional_audio_3d");

        loom.add_system(crate::stage::StageWeftSystem)
            .expect("Failed to register StageWeftSystem");
        loom.add_system(ParticleSimulationWeftSystem)
            .expect("Failed to register ParticleSimulationWeftSystem");
        loom.add_system(FogOfWarWeftSystem)
            .expect("Failed to register FogOfWarWeftSystem");
        loom.add_ordering("velocity_kinematics", "particle_simulation_weft")
            .expect("Failed to order velocity_kinematics -> particle_simulation_weft");
        loom.add_ordering("velocity_kinematics", "fog_of_war_update")
            .expect("Failed to order velocity_kinematics -> fog_of_war_update");

        loom
    }

    /// Returns true if a system with `name` is already registered on the Loom DAG.
    pub fn has_system(&self, name: &str) -> bool {
        self.nodes_by_name.contains_key(name)
    }

    /// Adds a [`WeftSystem`] node to the Loom DAG.
    pub fn add_system<S: WeftSystem + 'static>(&mut self, system: S) -> Result<NodeIndex, LoomError> {
        let static_name = system.name();
        let name = static_name.to_string();
        if self.nodes_by_name.contains_key(&name) {
            return Err(LoomError::DuplicateSystem(name));
        }

        let access = Arc::new(system.access());
        let node_meta = WeftNode {
            name: name.clone(),
            reads: access.reads.keys().map(|s| (*s).to_string()).collect(),
            writes: access.writes.keys().map(|s| (*s).to_string()).collect(),
            muted: false,
        };

        let idx = self.graph.add_node(node_meta);
        self.nodes_by_name.insert(name, idx);
        self.systems.push(WovenSystem { name: static_name, access, system: Box::new(system) });
        self.batches = None;
        Ok(idx)
    }

    /// Adds a directed ordering constraint: `before_system` must run before `after_system`.
    pub fn add_ordering(&mut self, before_system: &str, after_system: &str) -> Result<(), LoomError> {
        let &from = self
            .nodes_by_name
            .get(before_system)
            .ok_or_else(|| LoomError::UnknownSystem(before_system.to_string()))?;
        let &to = self
            .nodes_by_name
            .get(after_system)
            .ok_or_else(|| LoomError::UnknownSystem(after_system.to_string()))?;

        if !self.graph.contains_edge(from, to) {
            self.graph.add_edge(from, to, ());
            self.batches = None;
        }
        Ok(())
    }

    /// Every system and its direct successors, in registration order (for the editor's DAG view).
    pub fn nodes(&self) -> Vec<(WeftNode, Vec<String>)> {
        self.graph
            .node_indices()
            .map(|i| {
                let next = self.graph.neighbors(i).map(|n| self.graph[n].name.clone()).collect();
                (self.graph[i].clone(), next)
            })
            .collect()
    }

    /// Mutes or unmutes a system. Returns `false` if no system has that name.
    pub fn set_muted(&mut self, name: &str, muted: bool) -> bool {
        let Some(&idx) = self.nodes_by_name.get(name) else {
            return false;
        };
        self.graph[idx].muted = muted;
        true
    }

    /// Names of the systems in each parallel batch, in execution order.
    pub fn batch_names(&mut self) -> Result<Vec<Vec<&'static str>>, LoomError> {
        self.weave_batches()?;
        let batches = self.batches.as_deref().unwrap_or_default();
        Ok(batches.iter().map(|b| b.iter().map(|&i| self.systems[i].name).collect()).collect())
    }

    /// Groups systems into batches: each goes in the first batch after everything it depends on or clashes with.
    fn weave_batches(&mut self) -> Result<(), LoomError> {
        if self.batches.is_some() {
            return Ok(());
        }
        let order = toposort(&self.graph, None).map_err(|_| LoomError::CycleDetected)?;
        let mut level = vec![0usize; self.systems.len()];
        let mut batches: Vec<Vec<usize>> = Vec::new();
        for (pos, &idx) in order.iter().enumerate() {
            let i = idx.index();
            level[i] = order[..pos]
                .iter()
                .filter(|&&earlier| {
                    self.graph.contains_edge(earlier, idx)
                        || self.systems[earlier.index()].access.conflicts_with(&self.systems[i].access)
                })
                .map(|earlier| level[earlier.index()] + 1)
                .max()
                .unwrap_or(0);
            if batches.len() <= level[i] {
                batches.resize_with(level[i] + 1, Vec::new);
            }
            batches[level[i]].push(i);
        }
        self.batches = Some(batches);
        Ok(())
    }

    /// Inspects the "tension" of the Loom DAG: checks for cycles, computes topological execution order,
    /// and reports any read/write or write/write strand hazards lacking an ordering path.
    pub fn inspect_tension(&self) -> TensionReport {
        let sorted = toposort(&self.graph, None);
        let (has_cycles, execution_order) = match sorted {
            Ok(indices) => (
                false,
                indices
                    .into_iter()
                    .map(|idx| self.graph[idx].name.clone())
                    .collect(),
            ),
            Err(_) => (true, Vec::new()),
        };

        let mut hazards = Vec::new();
        let indices: Vec<NodeIndex> = self.graph.node_indices().collect();

        for i in 0..indices.len() {
            for j in (i + 1)..indices.len() {
                let a = indices[i];
                let b = indices[j];

                // If there is a directed path in either direction, their execution order is deterministic.
                let ordered = has_path_connecting(&self.graph, a, b, None)
                    || has_path_connecting(&self.graph, b, a, None);
                if ordered {
                    continue;
                }

                let node_a = &self.graph[a];
                let node_b = &self.graph[b];

                // Check Write-Write conflicts
                for strand in node_a.writes.intersection(&node_b.writes) {
                    hazards.push(StrandHazard {
                        system_a: node_a.name.clone(),
                        system_b: node_b.name.clone(),
                        strand: strand.clone(),
                        kind: HazardKind::WriteWrite,
                    });
                }

                // Check Read-Write conflicts (A writes, B reads or B writes, A reads)
                for strand in node_a
                    .writes
                    .intersection(&node_b.reads)
                    .chain(node_b.writes.intersection(&node_a.reads))
                {
                    if !hazards.iter().any(|h| {
                        h.system_a == node_a.name
                            && h.system_b == node_b.name
                            && &h.strand == strand
                    }) {
                        hazards.push(StrandHazard {
                            system_a: node_a.name.clone(),
                            system_b: node_b.name.clone(),
                            strand: strand.clone(),
                            kind: HazardKind::ReadWrite,
                        });
                    }
                }
            }
        }

        TensionReport {
            system_count: self.graph.node_count(),
            edge_count: self.graph.edge_count(),
            has_cycles,
            execution_order,
            hazards,
        }
    }

    /// Executes one full tick. Systems that share no written Strand run side by side.
    pub fn step(&mut self, world: &mut World, dt: f32) -> Result<Vec<String>, LoomError> {
        self.step_with(world, dt, false)
    }

    /// Re-executes a recorded tick without sound or other outside effects.
    pub fn replay_step(&mut self, world: &mut World, dt: f32) -> Result<Vec<String>, LoomError> {
        self.step_with(world, dt, true)
    }

    fn step_with(&mut self, world: &mut World, dt: f32, replay: bool) -> Result<Vec<String>, LoomError> {
        self.weave_batches()?;
        for (_, bus) in world.query_mut::<EventWeftStrand>() {
            bus.begin_tick();
        }

        let mut executed = Vec::with_capacity(self.systems.len());
        for batch in self.batches.as_deref().unwrap_or_default() {
            let mut active: Vec<&mut WovenSystem> = self
                .systems
                .iter_mut()
                .enumerate()
                .filter(|(i, sys)| {
                    batch.contains(i)
                        && !self.graph[NodeIndex::new(*i)].muted
                        && !(replay && sys.system.has_outside_effects())
                })
                .map(|(_, sys)| sys)
                .collect();
            executed.extend(active.iter().map(|sys| sys.name.to_string()));

            if let [only] = active.as_mut_slice() {
                world.set_guard(Some((only.name, Arc::clone(&only.access))));
                only.system.weave(world, dt);
                world.set_guard(None);
                continue;
            }

            let mut forks: Vec<World> = active.iter().map(|sys| world.fork(sys.name, &sys.access)).collect();
            rayon::scope(|scope| {
                for (sys, fork) in active.iter_mut().zip(forks.iter_mut()) {
                    scope.spawn(move |_| sys.system.weave(fork, dt));
                }
            });
            for fork in forks {
                world.join(fork);
            }
        }

        Ok(executed)
    }
}

/// Built-in Weft system that integrates [`Velocity`] into [`Transform`] each frame.
pub struct VelocityKinematicsSystem;

impl WeftSystem for VelocityKinematicsSystem {
    fn name(&self) -> &'static str {
        "velocity_kinematics"
    }

    fn access(&self) -> Access {
        Access::new().reads::<Velocity>().writes::<Transform>()
    }

    fn weave(&mut self, world: &mut World, dt: f32) {
        let velocities: Vec<_> = world
            .query::<Velocity>()
            .map(|(entity, &vel)| (entity, vel))
            .collect();

        for (entity, vel) in velocities {
            if let Some(transform) = world.get_strand_mut::<Transform>(entity) {
                transform.translation += vel.linear * dt;
                if vel.angular_y.abs() > f32::EPSILON {
                    transform.rotation *= glam::Quat::from_rotation_y(vel.angular_y * dt);
                }
            }
        }
    }
}

/// Built-in Weft system that weaves [`InputStrand`] controls into the active [`CameraRig`].
pub struct CameraOrbitWeftSystem;

impl WeftSystem for CameraOrbitWeftSystem {
    fn name(&self) -> &'static str {
        "camera_orbit_input"
    }

    fn access(&self) -> Access {
        Access::new().reads::<InputStrand>().reads::<CameraFollow>().writes::<CameraRig>()
    }

    fn weave(&mut self, world: &mut World, dt: f32) {
        let Some((_, &input)) = world.query::<InputStrand>().next() else {
            return;
        };

        // A following camera gets its position from its target, so input only orbits and zooms it.
        let follows = world.query::<CameraFollow>().next().is_some();
        for (_, cam) in world.query_mut::<CameraRig>() {
            let offset = cam.eye - cam.target;
            let yaw = input.orbit_yaw * dt;
            let rotated_offset = if yaw.abs() > 1e-6 {
                glam::Quat::from_rotation_y(yaw) * offset
            } else {
                offset
            };

            let forward_flat = glam::Vec3::new(-rotated_offset.x, 0.0, -rotated_offset.z).normalize_or_zero();
            let right_flat = forward_flat.cross(glam::Vec3::Y).normalize_or_zero();
            let pan = if follows {
                glam::Vec3::ZERO
            } else {
                (right_flat * input.move_axis.x + forward_flat * input.move_axis.z) * 6.0 * dt
            };

            let zoom_scale = (1.0 - input.zoom_delta * dt).clamp(0.8, 1.25);
            cam.target += pan;
            cam.eye = cam.target + rotated_offset * zoom_scale + glam::Vec3::Y * (input.move_axis.y * 3.0 * dt);
        }
    }
}

/// Built-in Weft system that advances [`FlipbookStrand`] frame indices and updates [`Sprite25D::uv_rect`].
pub struct FlipbookAnimationWeftSystem;

impl WeftSystem for FlipbookAnimationWeftSystem {
    fn name(&self) -> &'static str {
        "flipbook_sprite_animation"
    }

    fn access(&self) -> Access {
        Access::new().writes::<FlipbookStrand>().writes::<Sprite25D>()
    }

    fn weave(&mut self, world: &mut World, dt: f32) {
        if dt <= 0.0 {
            return;
        }

        let mut updates = Vec::new();
        for (entity, flipbook) in world.query_mut::<FlipbookStrand>() {
            if flipbook.fps <= 0.0 {
                continue;
            }
            let frame_duration = 1.0 / flipbook.fps;
            flipbook.timer += dt;
            while flipbook.timer >= frame_duration {
                flipbook.timer -= frame_duration;
                if flipbook.current_frame < flipbook.end_frame {
                    flipbook.current_frame += 1;
                } else if flipbook.looping {
                    flipbook.current_frame = flipbook.start_frame;
                }
            }
            updates.push((entity, flipbook.current_uv_rect()));
        }

        for (entity, uv_rect) in updates {
            if let Some(sprite) = world.get_strand_mut::<Sprite25D>(entity) {
                sprite.uv_rect = uv_rect;
            }
        }
    }
}

/// Built-in Weft system that computes 3D spatial stereo panning & distance attenuation
/// for all [`AudioEmitter3D`] strands relative to the active [`CameraRig`] listener,
/// and publishes [`GameplayEvent::AudioCue`] events to [`EventWeftStrand`].
pub struct PositionalAudioWeftSystem;

impl WeftSystem for PositionalAudioWeftSystem {
    fn name(&self) -> &'static str {
        "positional_audio_3d"
    }

    fn access(&self) -> Access {
        Access::new().reads::<CameraRig>().reads::<NameStrand>().reads::<Transform>().writes::<AudioEmitter3D>().writes::<EventWeftStrand>()
    }

    fn weave(&mut self, world: &mut World, _dt: f32) {
        let camera = world
            .query::<CameraRig>()
            .next()
            .map(|(_, &c)| c)
            .unwrap_or_default();

        let forward = (camera.target - camera.eye).normalize_or_zero();
        let right = forward.cross(camera.up).normalize_or_zero();

        let mut computed = Vec::new();
        for (entity, emitter) in world.query::<AudioEmitter3D>() {
            let pos = world
                .get_strand::<Transform>(entity)
                .map(|t| t.translation)
                .unwrap_or(glam::Vec3::ZERO);
            let label = world
                .get_strand::<NameStrand>(entity)
                .map(|n| n.0.clone())
                .unwrap_or_else(|| entity.to_string());

            let offset = pos - camera.eye;
            let dist = offset.length();
            let max_d = emitter.max_distance.max(0.01);

            let stereo_gain = if dist >= max_d {
                [0.0, 0.0]
            } else {
                // Smooth inverse-distance attenuation + stereo panner dot(to_source, listener_right)
                let atten = (1.0 - (dist / max_d)).powi(2) * emitter.base_volume;
                let dir = if dist > 1e-4 {
                    offset / dist
                } else {
                    glam::Vec3::ZERO
                };
                let pan = dir.dot(right).clamp(-1.0, 1.0); // -1.0 = full left, +1.0 = full right
                let left = atten * ((1.0 - pan) * 0.5).sqrt();
                let right_g = atten * ((1.0 + pan) * 0.5).sqrt();
                [left, right_g]
            };

            let was_audible = emitter.current_stereo_gain.iter().any(|g| *g > 0.01);
            computed.push((entity, label, emitter.sound_id.clone(), stereo_gain, was_audible));
        }

        for (entity, label, sound_id, gain, was_audible) in computed {
            if let Some(emitter) = world.get_strand_mut::<AudioEmitter3D>(entity) {
                emitter.current_stereo_gain = gain;
            }
            // One cue when the emitter comes into earshot, not one per tick.
            if !was_audible
                && (gain[0] > 0.01 || gain[1] > 0.01)
                && let Some((_, bus)) = world.query_mut::<EventWeftStrand>().next()
            {
                bus.publish(GameplayEvent::AudioCue {
                    emitter: label,
                    sound_id,
                    stereo_gain: gain,
                });
            }
        }
    }
}

/// Weft system that simulates and steps 3D particle emitters over time.
pub struct ParticleSimulationWeftSystem;

impl WeftSystem for ParticleSimulationWeftSystem {
    fn name(&self) -> &'static str {
        "particle_simulation_weft"
    }

    fn access(&self) -> Access {
        Access::new().reads::<Transform>().writes::<ParticleEmitter3D>()
    }

    fn weave(&mut self, world: &mut World, dt: f32) {
        let mut updates = Vec::new();
        for (entity, emitter) in world.query::<ParticleEmitter3D>() {
            let origin = world
                .get_strand::<Transform>(entity)
                .map(|t| t.translation)
                .unwrap_or(glam::Vec3::ZERO);
            let mut emitter_clone = emitter.clone();
            emitter_clone.step(origin, dt);
            updates.push((entity, emitter_clone));
        }

        for (entity, updated) in updates {
            if let Some(emitter) = world.get_strand_mut::<ParticleEmitter3D>(entity) {
                *emitter = updated;
            }
        }
    }
}

/// Weft system that updates the Fog of War visibility grid based on actors with vision.
pub struct FogOfWarWeftSystem;

impl WeftSystem for FogOfWarWeftSystem {
    fn name(&self) -> &'static str {
        "fog_of_war_update"
    }

    fn access(&self) -> Access {
        Access::new().reads::<Transform>().writes::<FogOfWarStrand>()
    }

    fn weave(&mut self, world: &mut World, _dt: f32) {
        let fow_entity = match world.query::<FogOfWarStrand>().next() {
            Some((e, _)) => e,
            None => return,
        };

        let mut vision_sources = Vec::new();
        for (entity, transform) in world.query::<Transform>() {
            if entity != fow_entity {
                vision_sources.push((transform.translation.x, transform.translation.z, 6.0f32));
            }
        }

        if let Some(fow) = world.get_strand_mut::<FogOfWarStrand>(fow_entity) {
            fow.shroud_visible();
            for (x, z, r) in vision_sources {
                fow.reveal_circle(x, z, r);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyReadTransform;
    impl WeftSystem for DummyReadTransform {
        fn name(&self) -> &'static str {
            "read_transform"
        }
        fn access(&self) -> Access {
            Access::new().reads::<Transform>()
        }
        fn weave(&mut self, _world: &mut World, _dt: f32) {}
    }

    #[test]
    fn detects_unordered_strand_hazard_and_resolves_when_ordered() {
        let mut loom = Loom::new();
        loom.add_system(VelocityKinematicsSystem).unwrap();
        loom.add_system(DummyReadTransform).unwrap();

        let report = loom.inspect_tension();
        assert!(!report.is_taut());
        assert_eq!(report.hazards.len(), 1);
        assert_eq!(report.hazards[0].strand, "Transform");
        assert_eq!(report.hazards[0].kind, HazardKind::ReadWrite);

        loom.add_ordering("velocity_kinematics", "read_transform")
            .unwrap();
        let report_after = loom.inspect_tension();
        assert!(report_after.is_taut());
        assert_eq!(
            report_after.execution_order,
            vec!["velocity_kinematics", "read_transform"]
        );
    }

    #[test]
    fn detects_cycle_in_loom() {
        let mut loom = Loom::new();
        loom.add_system(VelocityKinematicsSystem).unwrap();
        loom.add_system(DummyReadTransform).unwrap();
        loom.add_ordering("velocity_kinematics", "read_transform")
            .unwrap();
        loom.add_ordering("read_transform", "velocity_kinematics")
            .unwrap();

        let report = loom.inspect_tension();
        assert!(report.has_cycles);
        assert!(!report.is_taut());
        assert!(matches!(
            loom.step(&mut World::new(), 0.016),
            Err(LoomError::CycleDetected)
        ));
    }

    #[test]
    fn positional_audio_computes_stereo_pan_and_publishes_event() {
        let mut world = World::new();
        let cam_e = world.spawn();
        world.weave_strand(
            cam_e,
            CameraRig {
                eye: glam::Vec3::new(0.0, 0.0, 10.0),
                target: glam::Vec3::ZERO,
                up: glam::Vec3::Y,
                ..Default::default()
            },
        );

        let bus_e = world.spawn();
        world.weave_strand(bus_e, EventWeftStrand::default());

        // Emitter to the right (+X) of the camera looking down -Z
        let emitter_e = world.spawn();
        world
            .weave_strand(emitter_e, NameStrand("right_bell".into()))
            .weave_strand(emitter_e, Transform::from_xyz(3.0, 0.0, 5.0))
            .weave_strand(
                emitter_e,
                AudioEmitter3D {
                    sound_id: "audio/bell.ogg".into(),
                    base_volume: 1.0,
                    max_distance: 20.0,
                    looping: true,
                    current_stereo_gain: [0.0, 0.0],
                },
            );

        let mut sys = PositionalAudioWeftSystem;
        sys.weave(&mut world, 0.016);

        let audio = world.get_strand::<AudioEmitter3D>(emitter_e).unwrap();
        assert!(
            audio.current_stereo_gain[1] > audio.current_stereo_gain[0],
            "Expected right ear gain ({}) > left ear gain ({})",
            audio.current_stereo_gain[1],
            audio.current_stereo_gain[0]
        );

        let bus = world.get_strand::<EventWeftStrand>(bus_e).unwrap();
        assert_eq!(bus.current_events.len(), 1);
    }

    struct Undeclared;
    impl WeftSystem for Undeclared {
        fn name(&self) -> &'static str {
            "undeclared"
        }
        fn access(&self) -> Access {
            Access::new().reads::<Velocity>()
        }
        fn weave(&mut self, world: &mut World, _dt: f32) {
            let _ = world.query::<Transform>().count();
        }
    }

    #[test]
    #[should_panic(expected = "read Transform without declaring it")]
    fn undeclared_access_fails_loudly() {
        let mut loom = Loom::new();
        loom.add_system(Undeclared).unwrap();
        loom.step(&mut World::new(), 0.016).unwrap();
    }

    #[test]
    fn parallel_batches_match_one_system_at_a_time() {
        let scene = crate::ScenePattern::arpg_shrine_clash("Parallel");
        let run = |serial: bool| {
            let mut world = World::new();
            scene.weave_into_world(&mut world);
            let mut loom = Loom::with_default_gameplay();
            assert!(loom.batch_names().unwrap().iter().any(|b| b.len() > 1), "nothing runs in parallel");
            if serial {
                let split = loom.batches.take().unwrap().into_iter().flatten().map(|i| vec![i]).collect();
                loom.batches = Some(split);
            }
            for _ in 0..120 {
                loom.step(&mut world, 1.0 / 60.0).unwrap();
            }
            world.state_hash()
        };
        assert_eq!(run(true), run(false));
    }

    #[test]
    fn muted_systems_do_not_run() {
        let mut loom = Loom::with_default_gameplay();
        assert!(loom.set_muted("velocity_kinematics", true));
        let executed = loom.step(&mut World::new(), 0.016).unwrap();
        assert!(!executed.iter().any(|n| n == "velocity_kinematics"));
    }
}
