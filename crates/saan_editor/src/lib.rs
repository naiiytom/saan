//! # `saan_editor` — The Craft Loom Interactive Diorama Editor
//!
//! - **Authoring**: outliner, Strand inspector, prefab palette, tile brush, move/rotate/scale gizmos, mood studio.
//! - **Play in place**: Play runs the real game from the scene as edited; Stop returns to it.
//! - **Spool**: scrub up to 30 seconds of recorded play, edit the World there and Reweave from that moment.
//! - **Loom panel**: the running systems in their parallel batches, each of which can be muted.
//!
//! [`EditorState`] holds everything that can be tested without a window; [`ui`] draws it and [`app`] runs it.

mod app;
mod ui;

use std::path::PathBuf;

use egui::{Pos2, Rect};
use glam::{Quat, Vec2, Vec3, Vec4};
use saan_asset::AssetStore;
use saan_core::{
    BillboardMode, CameraRig, Collider3D, ColliderShape, EntityBlueprint, EntityId, EventWeftStrand, FlipbookStrand,
    InputStrand, LoomError, Material3D, Mesh3D, MeshPrimitive, NameStrand, ParticleEmitter3D, PatternLibrary,
    PointLight, ScenePattern, Simulation, Sprite25D, StageStrand, Transform, Velocity, World,
};
use saan_spatial::{height_at, ray_intersects_aabb, TileType};

pub use app::{run_editor, EditorOptions, SaanEditorApp};
pub use ui::build_editor_ui;

/// Active tool in the editor viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorTool {
    Select,
    TileBrush,
    Move,
    Rotate,
    Scale,
}

/// Simulation execution mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimulationMode {
    Playing,
    Paused,
    StepOnce,
}

/// Prefabs that every scene offers. The scene's own named Patterns come on top of these.
pub const BUILT_IN_PREFABS: [&str; 4] = ["sprite_hero", "spirit_lantern", "voxel_shrine", "stone_cube"];
/// What the tile brush can paint. `Blocked` paints a wall.
pub const BRUSH_TILES: [TileType; 5] =
    [TileType::Grass, TileType::Stone, TileType::Dirt, TileType::Water, TileType::Blocked];
const MAX_UNDO_SNAPSHOTS: usize = 64;
const TILE_SIZE: f32 = 1.0;
const WALL_HEIGHT: f32 = 2.5;

/// Core state and data model for the editor.
pub struct EditorState {
    pub scene_title: String,
    pub scene_description: String,
    pub scene_path: Option<PathBuf>,
    pub selected_entity: Option<EntityId>,
    pub active_tool: EditorTool,
    pub brush_tile_type: TileType,
    pub brush_elevation: f32,
    pub brush_grid_pos: (i32, i32),
    pub simulation_mode: SimulationMode,
    pub status_message: String,
    pub cursor_world_pos: Vec3,
    pub active_gizmo_axis: Option<usize>,
    last_painted: Option<(i32, i32)>,
    /// The free camera, once it has been moved. The scene's own camera is left alone.
    pub free_camera: Option<CameraRig>,
    /// The mood open in the mood studio.
    pub studio_mood: String,
    /// Earlier Worlds. Columns are shared between copies, so each one only costs what changed.
    undo_stack: Vec<World>,
    redo_stack: Vec<World>,
    /// The scene as it was when Play began, with the undo depth at that moment.
    authored: Option<(World, usize)>,
    /// The World was edited since the last tick, so the recorded future no longer follows from it.
    edited: bool,
    /// A drag or slider move is still going on, and already has its undo step.
    edit_in_progress: bool,
}

impl EditorState {
    pub fn new(title: impl Into<String>, path: Option<PathBuf>) -> Self {
        Self {
            scene_title: title.into(),
            scene_description: String::new(),
            scene_path: path,
            selected_entity: None,
            active_tool: EditorTool::Select,
            brush_tile_type: TileType::Grass,
            brush_elevation: 0.0,
            brush_grid_pos: (0, 0),
            simulation_mode: SimulationMode::Paused,
            status_message: "Ready. [Space] Play/Pause | [S] Save | [Tab] Cycle Tool".to_string(),
            cursor_world_pos: Vec3::ZERO,
            active_gizmo_axis: None,
            last_painted: None,
            free_camera: None,
            studio_mood: String::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            authored: None,
            edited: false,
            edit_in_progress: false,
        }
    }

    /// Selects an entity by ID, or deselects if `None`.
    pub fn select(&mut self, entity: Option<EntityId>) {
        self.selected_entity = entity;
        self.status_message = match entity {
            Some(id) => format!("Selected entity {id}"),
            None => "No entity selected".to_string(),
        };
    }

    // ---- Playing and scrubbing

    /// Whether Play has started and Stop has not been pressed yet, even if play is paused.
    pub fn in_play(&self) -> bool {
        self.authored.is_some()
    }

    pub fn toggle_play(&mut self) {
        self.simulation_mode = match self.simulation_mode {
            SimulationMode::Playing => SimulationMode::Paused,
            SimulationMode::Paused | SimulationMode::StepOnce => {
                // Play looks through the game's own camera.
                self.free_camera = None;
                SimulationMode::Playing
            }
        };
        self.status_message = match self.simulation_mode {
            SimulationMode::Playing => "Playing. [Space] Pause | [Esc] Stop and return to the scene".to_string(),
            _ => "Paused. Drag the Spool to look back, edit, then play on from there".to_string(),
        };
    }

    /// Runs the simulation as the current mode asks. Returns how many ticks ran.
    pub fn advance(&mut self, sim: &mut Simulation, seconds: f64, input: InputStrand) -> Result<u32, LoomError> {
        if self.simulation_mode == SimulationMode::Paused {
            return Ok(0);
        }
        if self.authored.is_none() {
            self.authored = Some((sim.world.clone(), self.undo_stack.len()));
            self.edited = false;
            sim.restart_spool();
        }
        self.keep_edit(sim);
        if self.simulation_mode == SimulationMode::Playing {
            return sim.advance(seconds, input);
        }
        sim.step(input)?;
        self.simulation_mode = SimulationMode::Paused;
        self.status_message = format!("Stepped to tick {} (Paused)", sim.tick());
        Ok(1)
    }

    /// Ends play and brings back the scene as it was before.
    pub fn stop(&mut self, sim: &mut Simulation) {
        self.simulation_mode = SimulationMode::Paused;
        let Some((world, undo_depth)) = self.authored.take() else {
            return;
        };
        sim.replace_world(world);
        self.undo_stack.truncate(undo_depth);
        self.redo_stack.clear();
        self.edited = false;
        self.drop_dead_selection(&sim.world);
        self.status_message = "Stopped. The scene is as it was before Play".to_string();
    }

    /// Pauses and shows the World at a recorded tick.
    pub fn scrub_to(&mut self, sim: &mut Simulation, tick: u64) -> Result<(), LoomError> {
        self.simulation_mode = SimulationMode::Paused;
        self.keep_edit(sim);
        let reached = sim.unweave_to(tick)?;
        self.drop_dead_selection(&sim.world);
        self.status_message = format!("Unwoven to tick {reached}. Play or Step Reweaves from here");
        Ok(())
    }

    /// Makes an edit part of the recording. The future recorded before the edit is dropped.
    fn keep_edit(&mut self, sim: &mut Simulation) {
        if std::mem::take(&mut self.edited) {
            sim.commit_edit();
        }
    }

    fn drop_dead_selection(&mut self, world: &World) {
        self.selected_entity = self.selected_entity.filter(|e| world.is_alive(*e));
    }

    // ---- Undo

    /// Captures the current world state onto the undo stack and clears redo history.
    pub fn record_undo_snapshot(&mut self, world: &World) {
        if self.undo_stack.len() >= MAX_UNDO_SNAPSHOTS {
            self.undo_stack.remove(0);
            if let Some((_, depth)) = &mut self.authored {
                *depth = depth.saturating_sub(1);
            }
        }
        self.undo_stack.push(world.clone());
        self.redo_stack.clear();
        self.edited = true;
    }

    pub fn can_undo(&self) -> bool {
        // During play only the edits made since Play can be undone; earlier ones belong to the scene itself.
        self.undo_stack.len() > self.authored.as_ref().map_or(0, |(_, depth)| *depth)
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Restores the most recent undo snapshot if available.
    pub fn undo(&mut self, world: &mut World) -> bool {
        if !self.can_undo() {
            self.status_message = "Nothing to undo".to_string();
            return false;
        }
        let Some(snapshot) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(std::mem::replace(world, snapshot));
        self.after_restore(world, "Undo");
        true
    }

    /// Re-applies the most recent undone snapshot if available.
    pub fn redo(&mut self, world: &mut World) -> bool {
        let Some(snapshot) = self.redo_stack.pop() else {
            self.status_message = "Nothing to redo".to_string();
            return false;
        };
        self.undo_stack.push(std::mem::replace(world, snapshot));
        self.after_restore(world, "Redo");
        true
    }

    fn after_restore(&mut self, world: &World, action: &str) {
        self.edited = true;
        self.drop_dead_selection(world);
        self.status_message = format!("{action} ({} undo steps left)", self.undo_stack.len());
    }

    /// What the inspector and mood studio can change, for noticing that they did.
    fn fingerprint(&self, world: &World) -> String {
        let stage = world.query::<StageStrand>().next().map(|(e, _)| e);
        let shown: Vec<Option<EntityBlueprint>> = [self.selected_entity, stage]
            .into_iter()
            .map(|e| e.and_then(|e| EntityBlueprint::from_entity(world, e)))
            .collect();
        serde_json::to_string(&shown).unwrap_or_default()
    }

    /// Runs `edit` and gives whatever it changed an undo step. One drag of a slider makes one step.
    fn track_edits(&mut self, world: &mut World, still_dragging: bool, edit: impl FnOnce(&mut Self, &mut World)) {
        let before = world.clone();
        let (print, selected, steps) = (self.fingerprint(world), self.selected_entity, self.undo_stack.len());
        edit(self, world);
        let handled = self.undo_stack.len() != steps || self.selected_entity != selected;
        if !handled && self.fingerprint(world) != print {
            if !self.edit_in_progress {
                self.record_undo_snapshot(&before);
            }
            self.edited = true;
            self.edit_in_progress = true;
        }
        self.edit_in_progress &= still_dragging;
    }

    // ---- Editing

    /// Duplicates the currently selected entity with a slight world-space offset.
    pub fn duplicate_selected(&mut self, world: &mut World) -> Option<EntityId> {
        let selected = self.selected_entity?;
        let mut blueprint = EntityBlueprint::from_entity(world, selected)?;
        self.record_undo_snapshot(world);
        blueprint.transform.translation += Vec3::new(1.0, 0.0, 1.0);
        let copy = blueprint.weave_into(world);
        // Scripts find Warps by name, so a copy must not take its source's.
        if let Some(name) = world.get_strand_mut::<NameStrand>(copy) {
            name.0 = format!("{}_copy_{copy}", name.0);
        }
        self.select(Some(copy));
        self.status_message = format!("Duplicated entity #{selected} -> #{copy}");
        Some(copy)
    }

    pub fn delete_selected(&mut self, world: &mut World) {
        if let Some(selected) = self.selected_entity {
            self.record_undo_snapshot(world);
            world.despawn(selected);
            self.select(None);
        }
    }

    /// Changes the selected entity's placement and reports where it ended up.
    fn adjust_selected(&mut self, world: &mut World, change: impl FnOnce(&mut Transform)) {
        if let Some(transform) = self.selected_entity.and_then(|e| world.get_strand_mut::<Transform>(e)) {
            change(transform);
            self.edited = true;
            let at = transform.translation;
            self.status_message = format!("Entity pos: [{:.2}, {:.2}, {:.2}]", at.x, at.y, at.z);
        }
    }

    /// Translates the currently selected entity by `delta` in world space.
    pub fn translate_selected(&mut self, delta: Vec3, world: &mut World) {
        self.adjust_selected(world, |t| t.translation += delta);
    }

    /// Turns the selected entity around the vertical axis.
    pub fn rotate_selected(&mut self, radians: f32, world: &mut World) {
        self.adjust_selected(world, |t| t.rotation = (Quat::from_rotation_y(radians) * t.rotation).normalize());
    }

    pub fn scale_selected(&mut self, factor: f32, world: &mut World) {
        self.adjust_selected(world, |t| t.scale = (t.scale * factor).clamp(Vec3::splat(0.05), Vec3::splat(50.0)));
    }

    /// Cycles through the editor tools.
    pub fn cycle_tool(&mut self) {
        self.active_tool = match self.active_tool {
            EditorTool::Select => EditorTool::TileBrush,
            EditorTool::TileBrush => EditorTool::Move,
            EditorTool::Move => EditorTool::Rotate,
            EditorTool::Rotate => EditorTool::Scale,
            EditorTool::Scale => EditorTool::Select,
        };
        self.status_message = format!("Active Tool: {:?}", self.active_tool);
    }

    /// Cycles through the tiles the brush can paint.
    pub fn cycle_tile_type(&mut self) {
        let at = BRUSH_TILES.iter().position(|t| *t == self.brush_tile_type).map_or(0, |i| i + 1);
        self.brush_tile_type = BRUSH_TILES[at % BRUSH_TILES.len()];
        self.status_message = format!("Brush Tile: {:?}", self.brush_tile_type);
    }

    fn tile_centre(&self, x: i32, z: i32) -> Vec3 {
        Vec3::new((x as f32 + 0.5) * TILE_SIZE, self.brush_elevation, (z as f32 + 0.5) * TILE_SIZE)
    }

    /// Paints one square metre of solid ground, water or wall, replacing what the brush painted there before.
    pub fn paint_tile_at(&mut self, x: i32, z: i32, world: &mut World) -> EntityId {
        let name = format!("tile_{x}_{z}");
        let old = world.query::<NameStrand>().find(|(_, n)| n.0 == name).map(|(e, _)| e);
        if let Some(old) = old {
            world.despawn(old);
        }
        self.edited = true;
        let (texture, wall) = match self.brush_tile_type {
            TileType::Stone => ("paving", 0.0),
            TileType::Dirt | TileType::Water => ("pond_bed", 0.0),
            TileType::Blocked => ("paving", WALL_HEIGHT),
            _ => ("moss", 0.0),
        };
        let centre = self.tile_centre(x, z);
        let entity = world.spawn();
        world.weave_strand(entity, NameStrand(name));
        if self.brush_tile_type == TileType::Water {
            let water = Mesh3D {
                primitive: MeshPrimitive::Water { width: TILE_SIZE, depth: TILE_SIZE },
                material: Material3D { base_color: Vec4::new(0.1, 0.24, 0.28, 0.72), ..Default::default() },
                casts_shadow: false,
                receives_shadow: true,
            };
            world.weave_strand(entity, Transform { translation: centre, ..Default::default() });
            world.weave_strand(entity, water);
        } else {
            let height = TILE_SIZE + wall;
            let size = Vec3::new(TILE_SIZE, height, TILE_SIZE);
            let path = format!("textures/{texture}.png");
            let ground = Mesh3D {
                primitive: MeshPrimitive::Cube { size },
                material: Material3D {
                    name: texture.to_string(),
                    base_color: Vec4::ONE,
                    roughness: 0.9,
                    normal_map_id: Some(format!("{path}#normal")),
                    albedo_map_id: Some(path),
                    tiling: 0.25,
                    ..Default::default()
                },
                casts_shadow: true,
                receives_shadow: true,
            };
            let at = centre + Vec3::Y * (wall - height * 0.5);
            world
                .weave_strand(entity, Transform { translation: at, ..Default::default() })
                .weave_strand(entity, ground)
                .weave_strand(
                    entity,
                    Collider3D {
                        shape: ColliderShape::Aabb3D { half_extents: size * 0.5 },
                        is_static: true,
                        max_step_height: 0.0,
                        fade_when_occluding_camera: false,
                    },
                );
        }
        self.status_message =
            format!("Painted {:?} at ({x}, {z}) elev={:.1}m", self.brush_tile_type, self.brush_elevation);
        entity
    }

    /// Names of everything the palette can place.
    pub fn palette(world: &World) -> Vec<String> {
        let own = world.query::<PatternLibrary>().flat_map(|(_, library)| library.0.keys().cloned());
        BUILT_IN_PREFABS.iter().map(|name| name.to_string()).chain(own).collect()
    }

    /// Places a built-in prefab, or one of the scene's own Patterns, on the ground under the cursor.
    pub fn spawn_prefab(&mut self, kind: &str, world: &mut World) -> EntityId {
        self.record_undo_snapshot(world);
        let mut pos = self.cursor_world_pos;
        pos.y = height_at(world, pos);
        let own = world.query::<PatternLibrary>().find_map(|(_, library)| library.0.get(kind).cloned());
        let entity = match own {
            Some(blueprint) => blueprint.weave_into(world),
            None => {
                let entity = world.spawn();
                world.weave_strand(entity, NameStrand(kind.to_string())).weave_strand(entity, Transform::default());
                pos.y += weave_built_in(kind, entity, world);
                entity
            }
        };
        if let Some(name) = world.get_strand_mut::<NameStrand>(entity) {
            name.0 = format!("{}_{entity}", name.0);
        }
        if let Some(transform) = world.get_strand_mut::<Transform>(entity) {
            transform.translation = pos;
        }
        self.select(Some(entity));
        self.status_message = format!("Spawned {kind} at [{:.1}, {:.1}, {:.1}]", pos.x, pos.y, pos.z);
        entity
    }

    /// Saves the scene. During play that is the scene as it was before Play, not the fight in progress.
    pub fn save_to_file(&mut self, world: &World, assets: &AssetStore) -> anyhow::Result<PathBuf> {
        let path = self.scene_path.clone().unwrap_or_else(|| PathBuf::from("scene.saan"));
        let scene = self.authored.as_ref().map_or(world, |(before_play, _)| before_play);
        let mut pattern = ScenePattern::extract_from_world(scene, &self.scene_title, &self.scene_description);
        assets.strip_clips(&mut pattern);

        // Callers drop the Result, so the status bar is where the user learns a save failed.
        if let Err(err) = pattern.save_to_file(&path) {
            self.status_message = format!("Save FAILED for {}: {err}", path.display());
            return Err(err.into());
        }
        let note = if self.in_play() { " (as it was before Play)" } else { "" };
        self.status_message = format!("Successfully saved scene to {}{note}", path.display());
        Ok(path)
    }

    // ---- Viewport maths

    /// Unprojects normalized device coordinates `ndc` in `[-1.0, 1.0]` (`+Y` up) into a world-space `(origin, dir)` ray.
    pub fn screen_ray(ndc: Vec2, camera: &CameraRig) -> (Vec3, Vec3) {
        let inv_vp = camera.view_projection_matrix().inverse();
        let near = inv_vp.project_point3(Vec3::new(ndc.x, ndc.y, 0.0));
        let far = inv_vp.project_point3(Vec3::new(ndc.x, ndc.y, 1.0));
        (near, (far - near).normalize_or_zero())
    }

    /// Intersects a world-space ray `(origin, dir)` with the horizontal plane `y = plane_y`.
    pub fn ray_ground_intersection(origin: Vec3, dir: Vec3, plane_y: f32) -> Option<Vec3> {
        if dir.y.abs() < 1e-5 {
            return None;
        }
        let t = (plane_y - origin.y) / dir.y;
        (t >= 0.0).then(|| origin + dir * t)
    }

    /// Projects a 3D world position onto 2D screen coordinates inside `viewport_rect`.
    pub fn project_world_to_screen(world_pos: Vec3, camera: &CameraRig, viewport_rect: Rect) -> Option<Pos2> {
        let clip = camera.view_projection_matrix() * world_pos.extend(1.0);
        if clip.w <= 0.05 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        let x = viewport_rect.left() + (ndc.x * 0.5 + 0.5) * viewport_rect.width();
        let y = viewport_rect.top() + (0.5 - ndc.y * 0.5) * viewport_rect.height();
        Some(Pos2::new(x, y))
    }

    /// Picks the closest selectable entity intersected by the 3D ray `(origin, dir)`.
    pub fn pick_entity_along_ray(&mut self, origin: Vec3, dir: Vec3, world: &World) -> Option<EntityId> {
        let mut best: Option<(EntityId, f32)> = None;
        for (entity, transform) in world.query::<Transform>() {
            if world.has_strand::<CameraRig>(entity) || world.has_strand::<EventWeftStrand>(entity) {
                continue;
            }
            let mesh = world.get_strand::<Mesh3D>(entity);
            if mesh.is_some_and(|m| matches!(m.primitive, MeshPrimitive::GroundPlane { .. })) {
                continue;
            }
            let pos = transform.translation;
            let (min, max) = if let Some(collider) = world.get_strand::<Collider3D>(entity) {
                collider.world_aabb(pos)
            } else if let Some(sprite) = world.get_strand::<Sprite25D>(entity) {
                let half = sprite.size.x * 0.5;
                (pos - Vec3::new(half, 0.0, half), pos + Vec3::new(half, sprite.size.y, half))
            } else {
                let half = match mesh.map(|m| &m.primitive) {
                    Some(MeshPrimitive::Cube { size }) => *size * 0.5,
                    Some(_) => Vec3::splat(0.75),
                    None => Vec3::splat(0.5),
                };
                (pos - half, pos + half)
            };
            if let Some(t) = ray_intersects_aabb(origin, dir, 500.0, min, max)
                && best.is_none_or(|(_, best_t)| t < best_t)
            {
                best = Some((entity, t));
            }
        }
        let picked = best.map(|(e, _)| e);
        self.select(picked);
        picked
    }

    /// Updates cursor ground intersection and grid coordinates from a ray.
    pub fn update_cursor_from_ray(&mut self, origin: Vec3, dir: Vec3) -> Option<Vec3> {
        let hit = Self::ray_ground_intersection(origin, dir, self.brush_elevation)?;
        self.cursor_world_pos = hit;
        self.brush_grid_pos = ((hit.x / TILE_SIZE).floor() as i32, (hit.z / TILE_SIZE).floor() as i32);
        Some(hit)
    }

    /// The camera the viewport looks through, with the window's shape.
    pub fn camera(&self, world: &World, aspect: f32) -> CameraRig {
        let mut camera =
            self.free_camera.or_else(|| world.query::<CameraRig>().next().map(|(_, c)| *c)).unwrap_or_default();
        camera.aspect_ratio = aspect;
        camera
    }
}

/// Gives `entity` the Strands of a built-in prefab. Returns how far above the ground its origin sits.
fn weave_built_in(kind: &str, entity: EntityId, world: &mut World) -> f32 {
    match kind {
        "sprite_hero" => {
            let sprite = Sprite25D {
                texture_id: "sprites/hero.png".to_string(),
                size: Vec2::new(1.1, 1.92),
                normal_map_id: Some("sprites/hero.png#normal".to_string()),
                ..Default::default()
            };
            world
                .weave_strand(entity, Velocity::default())
                .weave_strand(entity, sprite)
                .weave_strand(entity, FlipbookStrand { columns: 9, ..Default::default() });
            0.0
        }
        "spirit_lantern" => {
            let sprite = Sprite25D {
                texture_id: "sprites/spirit_wisp.png".to_string(),
                size: Vec2::splat(0.6),
                pivot: Vec2::splat(0.5),
                billboard: BillboardMode::Spherical,
                casts_shadow: false,
                tint: Vec4::new(1.0, 0.8, 0.3, 0.95),
                depth_bias: 0.01,
                emissive_strength: 2.0,
                ..Default::default()
            };
            world
                .weave_strand(entity, sprite)
                .weave_strand(entity, PointLight { color: Vec3::new(1.0, 0.75, 0.3), intensity: 4.0, radius: 5.5 })
                .weave_strand(entity, ParticleEmitter3D::spirit_wisps());
            1.2
        }
        "voxel_shrine" => {
            let shrine = Mesh3D {
                primitive: MeshPrimitive::Voxel { path: "voxels/ancient_shrine.vox".to_string(), scale: 0.1 },
                material: Material3D { base_color: Vec4::ONE, roughness: 0.8, ..Default::default() },
                casts_shadow: true,
                receives_shadow: true,
            };
            world
                .weave_strand(entity, shrine)
                .weave_strand(entity, PointLight { color: Vec3::new(1.0, 0.85, 0.4), intensity: 4.5, radius: 6.0 });
            0.0
        }
        _ => {
            let cube = Mesh3D {
                primitive: MeshPrimitive::Cube { size: Vec3::ONE },
                material: Material3D { base_color: Vec4::new(0.6, 0.5, 0.4, 1.0), roughness: 0.8, ..Default::default() },
                casts_shadow: true,
                receives_shadow: true,
            };
            world.weave_strand(entity, cube);
            0.5
        }
    }
}

#[cfg(test)]
mod tests;
