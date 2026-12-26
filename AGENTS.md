# Saan — Agent Context

This file gives AI agents working on this repo the context they need to contribute effectively.

## What Saan Is

**Saan (สาน)** is a **2.5D and 3D hybrid game engine** written in Rust, inspired by traditional Thai bamboo/rattan weaving (*สาน*). It treats game architecture as a woven structure:
- **Strands (`Strand`)**: Typed components and assets (transforms, 2D sprites with normal maps, 3D meshes, materials, cameras, lights).
- **The Loom (`Loom`)**: Custom lightweight Entity-Component-System (ECS) and directed acyclic graph (DAG) system scheduler (`petgraph`). Entities form the **Warp** (structural threads) and Systems form the **Weft** (active passes woven through components every frame).
- **Interlacing (`saan_render`)**: First-class **HD-2D & Diorama** hybrid rendering (`wgpu` + `glam`) where 2D pixel/vector sprites, billboards, and tilemaps coexist seamlessly inside a lit, shadow-casting 3D world alongside 3D meshes.
- **Patterns (`.saan`)**: Declarative scene and prefab descriptions that bind strands together.
- **Tension (`inspect`)**: Compile/load-time and runtime validation of the system & render DAGs (detecting read/write conflicts, cycles, unreferenced assets, and frame bottlenecks).

> Note: The previous data-lineage project that lived in this repository has been archived and moved to `D:\work\saan-lineage`.

## Docs

- `docs/TECHNICAL_SPECIFICATIONS.md` — architecture reference, weaving metaphor mapping, core components, and tech stack
- `docs/ROADMAP.md` — phased delivery plan for the Saan 2.5D/3D Game Engine
- `docs/IMPLEMENTATION_PLAN.md` — work breakdown and checks for Phase 1 and for Saan 1.0

## Architecture

```
saan_core     (The Loom)       — Custom ECS (Warp/Entities, Strands/Components), Weft DAG scheduler, Transform/Math, Scene Pattern (.saan), Fog of War, Particles
saan_asset    (The Thread)     — Asset loaders (PNG, Aseprite JSON, .vox, glTF, OBJ) behind one hot-reloading `AssetStore` of Splints
saan_spatial  (The Space)      — 3D collision (AABB/Cylinder), stair step-up, raycast occlusion fade, dual nav (GridMap3D & FlowField25D), agent commanding
saan_script   (The Mind)       — Embedded Rhai scripting engine; encounters, AI, dialogue and moods are scripts (API in `src/api.rs`)
saan_audio    (The Resonance)  — Rodio-backed music crossfades, ambience layers and stereo-panned SFX (`synth/*` ids are generated), headless-safe
saan_render   (The Mesh)       — HDR HD-2D render graph, in-game HUD, `GameSession` (sim + scripts + assets + audio) and the `Autoplayer` used by playthrough tests
saan_editor   (The Craft Loom) — Integrated diorama editor (authoring tools, play-in-place, Spool scrubber, Loom panel, mood studio)
saan_cli      (The Station)    — CLI toolbelt (`saan init`, `saan inspect`, `saan weave`, `saan run`, `saan edit`, `saan bench`)
```

## Core Concepts in `saan_core`

1. **`EntityId` & `World` (The Warp):**
   - Lightweight generational entity IDs and typed component columns (`StrandStorage`).
   - Query API for fetching entities with combinations of 2.5D and 3D `Strand` components (e.g., `Transform`, `Velocity`, `Sprite25D`, `Mesh3D`, `CameraRig`, `PointLight`, `FogOfWarStrand`, `ParticleEmitter3D`).

2. **`WeftSystem` & `Loom` (The Weft & Scheduler):**
   - Systems declare the strands they touch with typed `access()`; touching anything undeclared panics while the system runs. Hazard-free systems run in parallel.
   - `Loom` builds a `petgraph` DAG of systems and render passes, validates **Tension** (detecting cycles or conflicting read/write access on the same strand without an ordering edge), and executes systems in deterministic topological order.

3. **`Pattern` (`.saan` Scene Format):**
   - Serializable JSON scene format describing entities and their interwoven strands. Supports hydration into `World` and extraction from `World` back to `.saan`.

4. **`Simulation` (The Spool):**
   - Steps the World at a fixed 60 ticks per second and records 30 seconds of play. `unweave_to` goes back, `commit_edit` branches from there. `Simulation<I>` records a game's own input type; the default is `InputStrand`.
   - All gameplay state must live in the World, with no clocks, unseeded randomness or hash-order iteration in systems, or replays diverge. Playthrough tests compare `World::state_hash`.

5. **`StageStrand`:**
   - The mood, music track, ambience, dialogue, objective and prompts of a scene. Scripts write it; the renderer, HUD and audio only read it.

## Core Concepts in `saan_render`

1. **HD-2D & Diorama Interlacing:**
   - Unifies 2D sprites (`Sprite25D` with billboard modes: `WorldPlane`, `CylindricalY`, `Spherical`, normal maps, depth offset, and shadow casting) and 3D geometry (`Mesh3D`, `Material3D`) in a single depth-buffered pipeline.
2. **Tactical Rendering Loom:**
   - Built-in render passes woven as a DAG:
     shadow map → water mirror → interlaced meshes and sprites → water and glow → bloom → tilt focus → composite (tonemap, grade, HUD). The HUD is drawn after the blur, so it stays sharp. A game adds its own boxes, text and pictures over it with `RenderFrame::display`.
3. **Pointer:**
   - `CameraRig::ray_at` and `CameraRig::pixel_of` (`saan_core`) convert between pixels and the world; `ray_ground_intersection` and `ray_intersects_aabb` (`saan_spatial`) find what a ray meets. The editor uses the same functions.

## CLI Commands (`saan_cli`)

| Command | Status | Description |
|---|---|---|
| `saan init [path] [--template T] [--force]` | Implemented | Scaffolds a scene (`arpg_clash`, `diorama_sandbox` or `default`) |
| `saan inspect [scene]` | Implemented | Checks "tension" on the Loom DAG and counts the scene's strands |
| `saan weave [scene] [--frames N]` | Implemented | Without `--frames`, plays a staged scene to its end headless and fails if it cannot; with it, steps N ticks without input. Fails on any missing asset |
| `saan bench [scene] [--width W] [--height H] [--budget-ms MS]` | Implemented | Plays the scene offscreen and fails if more than 1% of frames exceed the budget |
| `saan run [scene] [--width W] [--height H]` | Implemented | Opens the interactive game window |
| `saan edit [scene] [--width W] [--height H]` | Implemented | Opens the Saan Craft Editor |

With no scene given, commands use `scene.saan` here or else `assets/scenes/lanterns_of_the_woven_shrine.saan`.

## Running Locally

```bash
cargo build                 # builds all workspace crates
cargo test --workspace      # runs all unit and integration tests
cargo run -p saan_cli -- inspect
```

## Agent skills

### Issue tracker

Issues and specs are tracked in GitHub Issues (`naiiytom/saan`) via the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Uses the five default canonical triage labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context layout (`CONTEXT.md` at the repo root and ADRs in `docs/adr/`). See `docs/agents/domain.md`.

### Branching & PR policy

- **Never commit directly to `main`**: All changes, features, and bug fixes must be developed on a dedicated feature or topic branch (e.g., `feat/...`, `fix/...`, `docs/...`).
- **Open a Pull Request**: Push the branch to `origin` and open a PR using `gh pr create` with a descriptive summary of changes and verification steps.

