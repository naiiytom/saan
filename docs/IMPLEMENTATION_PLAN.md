# Implementation Plan

Phase 1 comes first; [Saan 1.0](#saan-10--the-tactile-living-loom) follows.

# Phase 1 — The Loom & 2.5D/3D Spine

## Goal
Build the foundational Rust workspace for the **Saan (สาน) 2.5D & 3D Game Engine**, proving out the weaving architecture:
1. **`saan_core`**: Custom ECS (`World`, `EntityId`, `Strand` components), 3D/2.5D spatial math (`glam`), `Loom` system DAG scheduler (`petgraph`) with tension/hazard inspection, and `.saan` scene file serialization.
2. **`saan_render`**: Hybrid 2.5D + 3D render graph and frame extractor that weaves 3D meshes (`Mesh3D`), 2.5D sprites (`Sprite25D` with billboard orientation & depth sorting), 3D lights (`PointLight`), and diorama cameras (`CameraRig`) into a deterministic render queue.
3. **`saan_cli`**: Command-line tool (`saan init`, `saan inspect`, `saan weave`) with full integration tests.

---

## Crate Layout

```text
Cargo.toml                          # Workspace manifest
crates/
  saan_core/
    Cargo.toml
    src/
      lib.rs                        # Public exports
      ecs.rs                        # EntityId, World, Strand storage & queries
      strands.rs                    # Transform, Sprite25D, BillboardMode, Mesh3D, PointLight, CameraRig, Velocity
      loom.rs                       # WeftSystem trait, Loom DAG scheduler, TensionReport (cycles & hazards)
      pattern.rs                    # ScenePattern (.saan file load/save & World hydration)
  saan_render/
    Cargo.toml
    src/
      lib.rs                        # RenderLoom, RenderFrame, 2.5D billboard math, depth sorting, 4-stage HD-2D pass graph
  saan_cli/
    Cargo.toml
    src/
      main.rs                       # CLI entry point (`init`, `inspect`, `weave`)
```

---

## Verification Criteria
- `cargo test --workspace` passes all unit and CLI tests.
- `saan init` creates a valid HD-2D diorama `.saan` scene file.
- `saan inspect` validates both the `.saan` scene and the Loom system + render DAG tension.
- `saan weave` steps the simulation and outputs the interlaced 3D mesh + 2.5D depth-sorted sprite draw batches.

---

# Saan 1.0 — The Tactile Living Loom

One scene, `assets/scenes/lanterns_of_the_woven_shrine.saan`, proves the whole engine. Each crate has a check that runs in `cargo test --workspace` or the CLI:

| Crate | Proof |
| :--- | :--- |
| `saan_core` | The same input gives the same world hash twice, also after Unweaving and Reweaving mid-finale |
| `saan_asset` | Every asset of the shipped scenes loads and has a CC0 entry in `assets/credits.json` |
| `saan_spatial` | The hero climbs from the pond to the plateau; a pillar blocks orbs until it collapses |
| `saan_script` | Encounters run from Rhai; a broken reload keeps the last good script |
| `saan_audio` | Progress selects the right track and layers without a sound device |
| `saan_render` | Every lantern state, the finale and dawn render offscreen without validation errors |
| `saan_editor` | The scene opens, saves and reopens unchanged, and a fight can be scrubbed, edited and played on |
| `saan_cli` | `saan weave` plays the scene to dawn; `saan bench` checks the frame budget |

The offscreen tests skip themselves on a machine without a GPU.
