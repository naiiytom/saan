# Saan (สาน) — Game Engine Roadmap

Saan is developed in structured phases, growing from the core **Loom ECS & 2.5D/3D Interlacing Spine** into a full interactive HD-2D & 3D game engine.

---

## Phase 1: The Loom & 2.5D/3D Interlacing Spine (Complete)
- [x] **Workspace & Architecture Reset:** Move legacy data-lineage project to `saan-lineage`; initialize game engine workspace (`saan_core`, `saan_render`, `saan_cli`).
- [x] **The Warp (`World` & `Strand` ECS):** Generational entities, typed component storage, built-in 2.5D (`Sprite25D`, `BillboardMode`) and 3D (`Transform`, `Mesh3D`, `PointLight`, `CameraRig`) strands.
- [x] **The Weft (`Loom` DAG Scheduler):** System registration, read/write strand declarations, topological scheduling, and **Tension Inspection** (cycle detection & unconstrained read/write hazard detection).
- [x] **Scene Pattern (`.saan`):** Declarative scene serialization/deserialization for hybrid 2.5D/3D scenes.
- [x] **The Render Loom (`saan_render`):** Scene extraction, camera view-projection math, 2.5D billboard matrix generation, depth-sorted interlacing queue, and 4-pass HD-2D render graph (`ShadowPass` → `Opaque3DPass` → `Interlace25DPass` → `DioramaPostPass`).
- [x] **The Craft CLI (`saan_cli`):** `saan init`, `saan inspect`, and `saan weave`.

## Phase 2: Windowed wgpu Renderer & Interactive Viewport (Complete)
- [x] `winit` window lifecycle & input strand (`InputStrand` keyboard controls + `CameraOrbitWeftSystem`).
- [x] `wgpu` GPU pipeline implementation for the 4 Render Loom passes (`gpu.rs`).
- [x] WGSL shaders (`shaders.rs`) for 3D meshes + lit, shadow-casting, normal-beveled 2.5D sprites and diorama tilt-shift DOF.
- [x] `saan run` command to launch an interactive window from any `.saan` scene.

## Phase 3: Asset Shavers & Sprite Animation (Complete)
- [x] `saan_asset` crate: Aseprite JSON sprite sheet shaver (`AsepriteSheet` → `FlipbookStrand`), Wavefront `.obj` 3D mesh parser (`MeshAssetData`), and RGBA8 sprite sheet generator (`RgbaTexture`).
- [x] `FlipbookStrand` & `FlipbookAnimationWeftSystem` in `saan_core` + GPU texture/sampler binding in `saan_render` for animated 2.5D sprites.
- [x] Hot-reloading `.saan` scene patterns (`SceneHotReloader`) while `saan run` is active.

## Phase 4: 2.5D/3D Spatial Physics & Collision (Complete)
- [x] `saan_spatial` crate: 3D AABB (`Aabb3D`) and upright cylinder (`CylinderY`) colliders (`Collider3D`) tailored for 2.5D sprites moving in 3D space.
- [x] Ground-plane snapping, automatic stair/ledge step-up (`max_step_height`), and raycasting (`ray_intersects_aabb`) for foreground camera occlusion fade (`CameraOcclusionWeftSystem`).

## Phase 5: Audio & Scripting Strands (Complete)
- [x] 3D positional audio strand (`AudioEmitter3D`) and `PositionalAudioWeftSystem` computing stereo panning & inverse-distance attenuation relative to the active `CameraRig`.
- [x] Lightweight event bus (`EventWeftStrand` & `GameplayEvent`) woven into spatial collision and 3D audio systems for decoupled gameplay triggers.

## Phase 6: The Woven Inspector (Visual Editor) (Complete)
- [x] In-engine Woven Inspector HUD overlay (`InspectorStrand` + `append_woven_inspector_hud` in `saan_render::gpu`) to inspect the live Loom DAG nodes, tweak diorama tilt-shift DOF focus/blur and directional lighting parameters, and cycle entity strands in real time.

## Phase 7: Voxel Meshing, glTF 2.0 & Clustered Lighting (Complete)
- [x] MagicaVoxel `.vox` chunk parser, 3D greedy mesher, and vertex palette colors (`saan_asset::vox`).
- [x] Embedded glTF 2.0 JSON + base64 buffer mesh shaver (`MeshAssetData::from_gltf_str`) and unified mesh cache (`get_or_load_mesh_asset`).
- [x] Clustered 4-point dynamic lighting, Fresnel rim lighting, and soft bloom highlight boost in `HD2D_INTERLACE_WGSL`.

## Phase 8: ARPG Combat & Craft Workstation (Complete)
- [x] Real-time ARPG `ActionStateStrand`, `HitboxStrand` / `HurtboxStrand`, `CombatWeftSystem`, camera-relative movement, ranged spell projectiles (`spawn_spell_projectile`), soul-siphon heal on kill, and floating 3D health bars.
- [x] Flagship `arpg_shrine_clash.saan` diorama scene and Rhai enemy chase AI (`enemy_chase_ai.rhai`).
- [x] Docked `egui` workstation in `saan_editor` with 3D viewport ray picking, 3-axis move gizmo, live 3D tile brush footprint, camera orbit/pan/zoom, entity duplication, and 32-deep snapshot undo/redo.

## Phase 9: Saan 1.0 — The Tactile Living Loom (Complete, awaiting sign-off by eye and ear)
- [x] **The slice:** "Lanterns of the Woven Shrine", a complete scene from dusk to dawn: three lanterns in any order, growing encounters, a boss that can only be hurt in lantern light, and CC0 art and audio.
- [x] **The Spool:** fixed 60 Hz simulation, 30 seconds of recorded play, Unweave and Reweave, and identical results from identical input.
- [x] **Loom:** typed Tension declarations enforced at run time, and parallel execution of hazard-free Wefts.
- [x] **Render Loom:** HDR pipeline with lit pixel sprites, 16 lights, reflective water, swaying foliage, bloom, tilt focus and colour grading, under 10 ms per frame at 2560×1440.
- [x] **Splints:** one `AssetStore` with hot reload, placeholders and a credits check.
- [x] **Scripting:** encounters, AI, dialogue, moods and music in Rhai; a broken edit keeps the last working script running.
- [x] **Props:** voxel pillars and lanterns chip and collapse, and Unweaving restores them.
- [x] **HUD and dialogue**, drawn sharp above the blur; **audio** with four crossfading tracks and layered ambience.
- [x] **Craft Editor:** play in place, Spool scrubber, Loom panel with muting, mood studio, rotate and scale gizmos.
- [ ] **Sign-off by a person:** lantern glow, pond reflections, tilt focus, dialogue readability, combat feel, music transitions.

## After 1.0
- [x] **Recorded input of any type:** a game puts its own input Strand on the Spool with `Simulation<I>`. Scenes keep `InputStrand`.
- [x] **A game's own display and pointer:** boxes, text and pictures drawn sharp above the blur with `RenderFrame::display`, and the editor's pointer-to-ground maths opened to games. Enemy health bars now also line up in windows that are not 16:9.

### Left for after 1.0
- Warp parent-child hierarchy (`ParentStrand`) and Patterns nested inside Patterns. The slice needed neither.
- Footsteps matched to the ground material, floating combat numbers and ability icons.
- Thai and other non-ASCII text in the HUD font.
- Gamepad input.
