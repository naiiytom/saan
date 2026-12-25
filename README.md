# Saan (สาน)

**Saan** is a **2.5D and 3D hybrid game engine** written in Rust. Inspired by the traditional Thai craft of *สาน* (weaving and interlacing bamboo or rattan strips into a resilient, unified structure), Saan treats game architecture and rendering as an interwoven fabric.

- **The Loom (`saan_core`)**: A lightweight Entity-Component-System (ECS) and `petgraph`-powered DAG scheduler. Entities are **Warp** threads, components are **Strands**, and systems are **Weft** passes with compile/load-time **Tension** checking (automatically detecting dependency cycles and read/write data hazards).
- **The Mesh (`saan_render`)**: First-class **HD-2D & Diorama** hybrid rendering. 2D pixel/vector sprites (`Sprite25D` with cylindrical/spherical billboarding, normal maps, and 3D shadow casting) are depth-interlaced directly inside a 3D world alongside `Mesh3D` geometry, 3D lights, and diorama tilt-shift cameras.
- **The Craft (`saan_cli`)**: Developer CLI for initializing `.saan` scenes, inspecting Loom tension, and running headless or interactive weaves.

> Looking for the earlier **Saan Data Lineage** platform? It has been preserved in `../saan-lineage`.

---

## Workspace Crates

| Crate | Weaving Role | Description |
| :--- | :--- | :--- |
| `saan_core` | **The Loom** | Custom ECS (`World`, `EntityId`, `Strand`), spatial math (`glam`), DAG system scheduler (`Loom`), tension validation, Fog of War, and `.saan` scene patterns |
| `saan_asset` | **The Thread** | Asset pipeline: one `AssetStore` of Splints loaded by path under `assets/` (PNG, Aseprite JSON sheets, MagicaVoxel `.vox`, glTF 2.0, `.obj`) with hot reload and magenta placeholders for missing files |
| `saan_spatial` | **The Space** | 2.5D/3D collision (`Collider3D`: `Aabb3D`, `CylinderY`), stair/ledge step-up, raycast camera occlusion fade, dual nav (`GridMap3D` multi-height A* & `FlowField25D`), `AgentController` squad commanding, and ARPG hitbox/hurtbox/projectile combat |
| `saan_script` | **The Mind** | Embedded Rhai scripting engine: enemies, encounters, dialogue, lighting mood and music are all scripts, hot-reloaded and rewindable |
| `saan_audio` | **The Resonance** | Pure-Rust `rodio` audio engine: crossfading music, layered ambience, stereo-panned SFX, small synthesised effects, and silent operation without a sound device |
| `saan_render` | **The Mesh** | Hybrid 2.5D + 3D HDR `wgpu` render graph: soft shadow maps, lit pixel sprites, 16 point lights, reflective water, swaying foliage, bloom, tilt-focus blur, colour grading, and the paper-styled in-game HUD |
| `saan_editor` | **The Craft Loom** | Interactive diorama editor: outliner, strand inspector, prefab palette, tile brush, move/rotate/scale gizmos, mood studio, Loom panel, play-in-place, and a Spool timeline to scrub and branch recent play |
| `saan_cli` | **The Station** | CLI toolbelt: `saan init`, `saan inspect`, `saan weave`, `saan run`, `saan edit`, `saan bench` |

---

## Quick Start

```powershell
# Play "Lanterns of the Woven Shrine", the Saan 1.0 slice
cargo run --release -p saan_cli -- run

# Open it in the Saan Craft Editor
cargo run --release -p saan_cli -- edit

# Run every test, including full playthroughs of the slice
cargo test --workspace
```

**Playing:** WASD/arrows move, left click (or J/Z) attack, Shift (or K) dash, right click (or L/X) spirit orb, F (or H) talk and light lanterns (hold), Q/E orbit, R/V zoom, Space pause, Esc quit. Tab/F1 opens the Woven Inspector. In the editor's play mode, clicks still select, so attack and cast with the keys.

**Editing:** Tab cycles tools, T the tile type, P paints, 1..3 spawn prefabs, I/J/K/L nudge, D duplicates, Del deletes, Z/Y undo and redo, S saves. Space plays and pauses in place; Esc stops and returns to the scene as you left it.

```powershell
# Start your own scene, check its Loom, and step it without a window
cargo run -p saan_cli -- init my-diorama --template diorama_sandbox
cargo run -p saan_cli -- inspect my-diorama/scene.saan
cargo run -p saan_cli -- weave my-diorama/scene.saan --frames 60

# Play the slice to dawn without a window; fails if it cannot be finished or an asset is missing
cargo run --release -p saan_cli -- weave

# Measure frame times; fails if more than 1% of frames take over 10 ms
cargo run --release -p saan_cli -- bench --width 2560 --height 1440 --budget-ms 10
```

Scenes find their files in the nearest `assets/` folder above the scene file, or above the working directory. All shipped art and audio is CC0; sources are in [assets/credits.json](assets/credits.json).

---

## Documentation

- [Technical Specifications](docs/TECHNICAL_SPECIFICATIONS.md)
- [Roadmap](docs/ROADMAP.md)
- [Implementation Plan](docs/IMPLEMENTATION_PLAN.md)

## License

MIT
