# Saan (สาน) — Technical Specifications

## 1. Overview & Philosophy

**Saan (สาน)** is a modular **2.5D and 3D game engine** written in Rust. Named after the Thai word *สาน* (to weave or interlace bamboo/rattan strips into a strong, flexible basket or mesh), Saan is built around two foundational ideas:

1. **Architectural Weaving (The Loom):** Game objects are not rigid class hierarchies. They are collections of independent **Strands** (components) bound to **Warp** threads (entities) and processed by **Weft** threads (systems and render passes) woven into a validated Directed Acyclic Graph (DAG).
2. **Visual Interlacing (HD-2D & Diorama 2.5D + 3D):** Instead of separating 2D and 3D into incompatible engines, Saan interweaves 2D sprites, pixel art, and tilemaps directly into a 3D lit, shadow-casting world alongside 3D geometry and diorama post-processing (inspired by *Octopath Traveler*, *Cult of the Lamb*, and *Paper Mario*).

---

## 2. Weaving Vocabulary Mapping

| Thai Craft Term | Engine Term | Responsibility |
| :--- | :--- | :--- |
| **ตอก / เส้น (Strand)** | `Strand` (Component) | Pure data attached to an entity: `Transform`, `Sprite25D`, `Mesh3D`, `PointLight`, `CameraRig`, `Velocity`. |
| **เส้นยืน (Warp)** | `EntityId` / `World` | Structural vertical threads that hold strands together across frames. |
| **เส้นพุ่ง (Weft)** | `WeftNode` / `System` | Active horizontal passes that weave through matching strands each frame. |
| **กี่ทอ (The Loom)** | `Loom` | The ECS + `petgraph` DAG scheduler that orders systems, resolves dependencies, and runs frames. |
| **ลายสาน (Pattern)** | `ScenePattern` (`.saan`) | Declarative scene/prefab asset describing entities and their interwoven strands. |
| **ความตึง (Tension)** | `TensionReport` | Static and runtime validation of the Loom DAG (cycle detection, read/write strand hazards, orphan references). |

---

## 3. Core Architecture

### 3.1 `saan_core` — The Loom (ECS, Math, Scene Patterns, DAG Scheduler)

- **World & Strand Storage:**
  - Generational `EntityId` allocator.
  - Type-erased `Any` component tables (`StrandStorage<T>`) indexed by `TypeId` and `EntityId`.
  - Ergonomic queries over component combinations.
- **Built-in Spatial & Gameplay Strands:**
  - `Transform`: 3D translation (`Vec3`), rotation (`Quat`), scale (`Vec3`), and local-to-world matrix computation via `glam`.
  - `Sprite25D`: Texture/atlas ID, pixel size, pivot, `BillboardMode` (`FreePlane`, `CylindricalY`, `Spherical`), normal-map support, and 3D shadow casting toggle.
  - `Mesh3D`: Mesh primitive or asset handle (`Cube`, `Quad`, `DioramaTerrain`, or external glTF) + `Material3D` (albedo, roughness, metallic, emissive).
  - `CameraRig`: Supports `Perspective3D`, `Orthographic25D`, and `DioramaTilt` (pitched perspective with depth-of-field focal distance).
  - `DirectionalLight` & `PointLight`: 3D lighting that illuminates both 3D meshes and 2.5D sprites simultaneously.
- **The Loom Scheduler (`Loom`):**
  - Uses `petgraph::graph::DiGraph` to model execution order between systems.
  - Each system declares:
    - `name`: Unique identifier.
    - `access`: The strands it reads and writes, as Rust types. The World panics if a running system touches anything it did not declare.
  - Ordering edges are added between systems by name. Systems without a path between them and without a shared written strand run in parallel.
  - **Tension Check (`Loom::inspect_tension`):**
    - Detects dependency cycles.
    - Detects *unconstrained data hazards* (two systems writing the same strand, or one reading and one writing, without a directed path between them in the DAG).
    - Produces a deterministic execution schedule.
- **The Spool (`Simulation`):**
  - Runs the Loom at 60 ticks per second whatever the frame rate, and blends poses between the last two ticks for drawing.
  - Keeps a World snapshot every 30 ticks and the player's input for every tick, for the last 30 seconds. `unweave_to` restores the nearest snapshot and re-simulates to the requested tick.
  - The input type is a parameter, `Simulation<I = InputStrand>`. A game with its own controls supplies any `Strand + Default` and reads it in its own Wefts. The built-in player and camera Wefts, the editor and `saan run` use `InputStrand`.
  - `advance` gives the same input to every tick it runs, which may be none or several, so one-off orders must be numbered and sent again if no tick ran.
  - `commit_edit` drops the abandoned future and branches from the current tick (Reweave). A changed script, clip or `.vox` starts a fresh Spool, because the old inputs would no longer replay the same way.
  - Audio and other output is not recorded: sounds are silent while scrubbing.
- **The Stage (`StageStrand`):** mood, music track, ambience, dialogue cards, objective, prompt and boss bar. Scripts write it; rendering, HUD and audio read it.
- **Chipping props (`ChipStrand`):** records only the carved spheres. The renderer carves them from its own copy of the voxels, so restoring the strand restores the prop.

### 3.2 `saan_render` — The Interlaced 2.5D/3D Render Graph

- **Hybrid 2.5D + 3D Pipeline Design:**
  - Rather than drawing 2D sprites as a flat overlay, `saan_render` extracts both `Mesh3D` and `Sprite25D` instances from `saan_core::World` into a unified `RenderFrame`.
  - **Billboard & Depth Interlacing:** Calculates world-space vertex positions and normals for `Sprite25D` quads based on the active `CameraRig`, sorting and interlacing them with 3D opaque and transparent geometry.
  - **Render Loom Passes:**
    1. `ShadowMap`: meshes and sprite cards, 2048×2048, following the camera.
    2. `WaterMirror`: the scene reflected at half size, for ponds.
    3. `InterlacedScene`: meshes and cutout sprites into an HDR target, lit by the sun and up to 16 point lights. Sprite normals are derived from the pixels when no normal map is given.
    4. `WaterAndGlow`: water, orbs and particles.
    5. `Bloom`: five levels down and up.
    6. `TiltFocus`: separable blur by distance from the focus plane.
    7. `CompositeAndHud`: tonemap, colour grade by mood, then the HUD, which stays sharp.
  - **A game's own display:** a game fills `RenderFrame::display` with `DisplayItem`s (boxes, lines of text and pictures from the `AssetStore`), placed in pixels. They are drawn first to last over the HUD, sharp above the blur. Extraction leaves the list empty.
  - **The pointer:** `CameraRig::ray_at` turns a pixel into a world-space ray and `CameraRig::pixel_of` turns a point back into a pixel, both for a view of any size. `saan_spatial::ray_ground_intersection` finds where a ray meets level ground, and `ray_intersects_aabb` whether it meets a box. The editor picks and paints with the same functions.
  - Meshes and textures stay on the GPU between frames and are replaced only when their Splint's version or a prop's chips change.
- **Budget:** 99% of frames under 10 ms at 2560×1440 on an RX 6800 XT and Ryzen 7 5800X, checked with `saan bench`.

### 3.3 `saan_asset` — Splints

Everything a scene names is a path under `assets/`. `AssetStore` loads each once and gives it a version. Files are checked for changes twice a second. A missing or broken file shows as magenta with one log line in `run` and `edit`, and fails `weave` and the tests with a full list. A sheet's normals are requested as `<path>#normal`. An Aseprite JSON beside a sheet supplies its named clips.

### 3.4 `saan_script` — Rhai

A script defines `on_tick(ctx)` and optionally `on_event(ctx, tag)`; both return `ctx`. `ctx` has `me`, `dt`, `pos`, `vel`, `target_pos` and `state`. Whatever a script must remember belongs in `ctx.state`, which lives in the World and so rewinds with it. Operation and expression limits stop runaway scripts.

| Area | Functions |
| :--- | :--- |
| Warps | `weave(pattern, at)`, `find(name)`, `hero()`, `exists`, `despawn`, `pos_of`, `place` |
| Life | `is_alive`, `health`, `revive`, `set_immune`, `enemies_alive()`, `despawn_enemies()` |
| Movement | `steer(from, to)`, `height_at`, `ground_speed`, `ctx.walk(direction, speed)` |
| Combat | `can_act`, `attack(e, toward)`, `shoot(owner, from, velocity, damage)` |
| Lanterns and props | `light_lantern`, `is_lit`, `in_lantern_light`, `crack(e, offset, radius)` |
| Feedback | `tint`, `burst`, `shake`, `sound(id)`, `emit(tag)` |
| Player | `interact_held()`, `input_held()`, `talking()` |
| Stage | `say`, `say_and_wait`, `mood`, `track`, `objective`, `lit_count`, `prompt`, `clear_prompt`, `boss`, `clear_boss`, `finish` |

### 3.5 `saan_audio`

`stage_mix` turns the `StageStrand` into volumes for music, ambience and one warm layer per lit lantern; it needs no sound device, so tests check it directly. Loops glide to their new volume, which crossfades tracks. Ids starting with `synth/` are generated rather than loaded.

### 3.6 `saan_editor`

`EditorState` holds everything that can be tested without a window. Undo keeps 64 World snapshots, one per drag. Play runs the real game from the edited scene and Stop restores it; saving during play writes the scene, not the fight. The scene is drawn between the panels, so the game's HUD stays visible.

### 3.7 `saan_cli` — The Craft Station

`init`, `inspect`, `weave`, `bench`, `run` and `edit`; see [AGENTS.md](../AGENTS.md#cli-commands-saan_cli).

---

## 4. Technology Stack

- **Language:** Rust (2024 edition)
- **Math:** `glam` (SIMD-accelerated vectors, quaternions, matrices)
- **Graph & Scheduling:** `petgraph` (DAG topological sort, reachability, cycle & hazard detection)
- **Serialization:** `serde` + `serde_json` (for `.saan` scene patterns and inspection telemetry)
- **Graphics:** `wgpu` + `winit`; `egui` for the editor
- **Scripting:** `rhai`
- **Audio:** `rodio`
- **CLI:** `clap` + `anyhow`
