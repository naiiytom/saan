# Research: Deterministic Simulation, Typed Parallel Weft Scheduling, and Compact Spool Snapshots

**Issue:** [naiiytom/saan#19](https://github.com/naiiytom/saan/issues/19) (feeds [naiiytom/saan#22](https://github.com/naiiytom/saan/issues/22))
**Target:** Saan 1.0 — desktop-native Windows (`x86_64-pc-windows-msvc`, `wgpu` 23, Rust 2024, `rustc 1.94.0`)
**Grounded Crates:** `saan_core` (`glam 0.29`, `petgraph 0.6`, `serde 1.0`, `serde_json 1.0`, `thiserror 1.0`), `saan_render`, `saan_script`, `saan_audio`

> **Vocabulary note:** This document follows root [`CONTEXT.md`](../../CONTEXT.md) (**Warp**, **Strand**, **Weft**, **Loom**, **Tension**, **Pattern**, **Shaver**, **Interlacing**, **Diorama Tilt**, **Hitbox**, **Hurtbox**) plus the emerging Wayfinder timeline terms (**Spool**, **Unweave**, **Reweave**). Note that `Spool`, `Unweave`, and `Reweave` are not yet recorded in `CONTEXT.md` and should be added during `#22`.

---

## Executive Summary

| Question | Current State in `saan_core` / `saan_render` | Recommended Saan 1.0 Pattern | Key Constraint / Risk |
|---|---|---|---|
| **1. Typed Tension & Parallel Weft Scheduling** | Stringly-typed `WeftSystem::reads()/writes() -> &[&'static str]`; `World::columns: HashMap<TypeId, Box<dyn AnyColumn>>`; single-threaded `Loom::step` re-runs `toposort` every frame; systems clone/collect to satisfy `&mut World`. | Compile-checked `Read<T>` / `Write<T>` (or `AccessSet` built from `TypeId::of::<T>()`) + cached **layered DAG batches** + **zero-`unsafe` column partition** over `columns.iter_mut()` + per-system deferred `CommandBuffer` executed via `std::thread::scope` (or a dedicated `rayon::ThreadPool::scope` once `Weft` work exceeds thread-spawn overhead). | Keep `World` column splitting 100% safe first; only consider `UnsafeCell`-backed views (à la `bevy_ecs`) if profiling shows partition overhead matters. Serialize `!Send`/stateful hosts (e.g., `ScriptHost` mutex, Rodio audio) explicitly. |
| **2. Fixed Timestep & Determinism** | `window.rs:346` clamps variable `dt` to `[0.001, 0.1]` and feeds it directly to `loom.step`; no render interpolation; `StrandColumn` already uses `BTreeMap<EntityId, T>` (deterministic iteration). | **Glenn Fiedler accumulator** at fixed `dt = 1.0 / 60.0` (with `frame_time.min(0.25)` spiral-of-death clamp), `PrevTransform` + current `Transform` lerp/`Quat::slerp` by `alpha = accumulator / dt`, explicit seeded **`ChaCha8Rng`** where randomness is added, and **no `HashMap` iteration** in simulation logic. | Target **single-machine replay determinism** on Windows x86_64 first; document cross-CPU IEEE-754 boundaries (`f32::sin`/`cos` unspecified precision, `NaN` payloads, SIMD/FMA flags) rather than paying a premature `scalar-math` + `libm` tax until cross-OS lockstep is needed. |
| **3. Compact Spool Snapshots (10–30 s @ 60 Hz, 500–2,000 Warps)** | `World` and `AnyColumn` are not `Clone`/`Serialize`; `ParticleEmitter3D::particles` is `#[serde(skip)]`; static `String` paths sit inline in `Sprite25D`/`Mesh3D`. Full `BTreeMap` clone per tick = **~1.34 GB** at 2,000 Warps / 30 s. | **Hybrid Keyframe + Input Log** ring buffer (1 s / 60-tick keyframes + 24 B/tick `InputStrand` + deterministic command/RNG log = **~1.55–16.5 MB** for 10–30 s), paired with optional **`Arc`-backed copy-on-write columns** (or interned asset handles) for fast keyframe creation, and **classified cosmetic side effects** (mute Rodio one-shots while scrubbing). Use **`postcard`** or **`bitcode`** for on-disk replays — **avoid `bincode` (`RUSTSEC-2025-0141`)**. | Keyframe + replay trades **O(1)** instant jumps for up to **59 ticks** of re-simulation (~6–30 ms worst case); tighten to 30-tick (0.5 s) keyframes (~33 MB max at 2,000 Warps / 30 s) if scrubbing feels heavy. |

---

## Audit of Current Saan Baseline

Direct inspection of `crates/saan_core/src/{ecs,loom,strands,pattern}.rs`, `crates/saan_render/src/window.rs`, `crates/saan_script/src/lib.rs`, and `crates/saan_audio/src/lib.rs` surfaced concrete gaps that motivate the recommendations below:

1. **Untyped Tension declarations (`crates/saan_core/src/loom.rs:20-27`):** `WeftSystem::reads` and `writes` return `&[&'static str]`. Real drift already exists:
   - `ScriptingWeftSystem` (`crates/saan_script/src/lib.rs:252-275`) reads `Transform` and `Velocity` inside `weave()` while listing them only in `writes()` (accidentally hiding R/W intent, and `World::strand_names` keys by full `std::any::type_name::<Self>()` while `loom.rs` uses bare names like `"Transform"`).
   - `FlipbookAnimationWeftSystem` (`crates/saan_core/src/loom.rs:337-343`) lists `"FlipbookStrand"` in both `reads()` and `writes()`.
2. **Borrow-checker friction causing copies (`crates/saan_core/src/loom.rs`):** Because `WeftSystem::weave` receives `&mut World`, systems copy/collect to dodge overlapping borrows — e.g. `VelocityKinematicsSystem` collects a `Vec<(EntityId, Velocity)>` (lines 272–275), and `ParticleSimulationWeftSystem` clones every `ParticleEmitter3D` including its `Vec<ParticleData>` (line 478) on every frame.
3. **Per-frame topological sort (`crates/saan_core/src/loom.rs:241-242`):** `Loom::step` calls `petgraph::algo::toposort(&self.graph, None)` every frame instead of caching the validated schedule and parallel execution layers.
4. **Already-deterministic column ordering (`crates/saan_core/src/ecs.rs:38-40, 135-149`):** `StrandColumn<T>` stores data in `BTreeMap<EntityId, T>` (ordered by `EntityId`'s derived `Ord`), and `World::entities()` iterates `self.alive` linearly. This is a strong baseline for determinism, though `BTreeMap` allocates pointer-linked nodes (`B = 6`, capacity 11 entries/node) rather than contiguous slices.
5. **Variable timestep (`crates/saan_render/src/window.rs:346-358`):** `dt = (now - self.last_frame).as_secs_f32().clamp(0.001, 0.1)` is passed straight into `self.loom.step(&mut self.world, sim_dt)` with no accumulator and no interpolation before `render_loom.extract_frame(&self.world)`.
6. **Non-cloneable `World` and skipped particle state:** `AnyColumn` (`crates/saan_core/src/ecs.rs:30-36`) exposes no `clone_column()` or serialization hooks, and `ParticleEmitter3D::particles` carries `#[serde(skip)]` (`crates/saan_core/src/strands.rs:625`).
7. **Deterministic-by-accident particle jitter (`crates/saan_core/src/strands.rs:666-672`):** `ParticleEmitter3D::step` uses `(self.particles.len() as f32 * 1.618).fract()` rather than a seeded PRNG — repeatable today, fragile once gameplay systems need real randomness.

---

## 1. Typed Tension Declarations & Safe Parallel Weft Execution

### 1.1 Replacing Stringly-Typed `reads()`/`writes()` with `TypeId`-Backed Typed Access

In Rust, the compiler cannot enforce that an arbitrary imperative `fn weave(&mut self, world: &mut World, dt: f32)` honors a separate `reads()`/`writes()` return value. Real compile-time checking comes from tying **access declaration** and **column retrieval** to the same type signature — the pattern popularized by `bevy_ecs` via [`SystemParam`](https://docs.rs/bevy_ecs/latest/bevy_ecs/system/trait.SystemParam.html) and [`FilteredAccessSet`](https://docs.rs/bevy_ecs/latest/bevy_ecs/query/struct.FilteredAccessSet.html).

For Saan's pragmatic single-indie scope (avoiding full Bevy archetype/chunk machinery, which `#17` marks out of scope), a **lightweight `StrandAccess` trait + `AccessSet` builder** captures almost all the safety without proc-macro bloat:

```rust
use std::any::TypeId;
use std::collections::BTreeSet;

#[derive(Debug, Default, Clone)]
pub struct AccessSet {
    pub reads: BTreeSet<TypeId>,   // BTreeSet preserves deterministic ordering
    pub writes: BTreeSet<TypeId>,
    pub names: Vec<(TypeId, &'static str)>,
}

// Marker wrappers implementing a sealed/simple `WeftParam` trait:
pub struct Read<'a, T: Strand>(pub &'a StrandColumn<T>);
pub struct Write<'a, T: Strand>(pub &'a mut StrandColumn<T>);

// Implemented for tuples (P0,), (P0, P1), ... (P0..P7) via a short declarative macro:
pub trait WeftAccess {
    fn register_access(set: &mut AccessSet);
}
```

Key properties:
- **Zero string drift:** `AccessSet` stores `TypeId::of::<T>()` alongside `T::strand_name()` purely for human-readable `TensionReport` diagnostics and `saan inspect` output. Two systems reading/writing `Transform` can never disagree on `"Transform"` vs `"saan_core::strands::Transform"`.
- **Single source of truth:** A `TypedWeft` (or a `WeftView<'w>` restricted to only the declared columns) receives **only** the `Read<T>` / `Write<T>` handles its signature declared. Accessing an undeclared `Strand` fails to compile (or fails immediately in debug builds if dynamic scripting requests an undeclared column).
- **Write subsumes Read:** If a system declares `Write<FlipbookStrand>`, `register_access` inserts `TypeId::of::<FlipbookStrand>()` into `writes` and suppresses duplicate insertion into `reads`.
- **Static duplicate-write check:** Checking `Tension` inside `Loom::compile()` (or asserting no two entries inside a single system's tuple both request `Write<T>` for the same `TypeId`) prevents self-aliasing before execution starts.

### 1.2 Caching Layered Parallel Batches with `petgraph` 0.6

In `petgraph` 0.6, [`toposort`](https://docs.rs/petgraph/0.6.5/petgraph/algo/fn.toposort.html) runs in `O(|V| + |E|)` and returns a single linear order (or `Err(Cycle)`), while [`has_path_connecting`](https://docs.rs/petgraph/0.6.5/petgraph/algo/fn.has_path_connecting.html) runs in `O(|V| + |E|)` per pair (`O(|V|^2 (|V| + |E|))` in the current nested loop in `loom.rs:184-229`).

Because `Loom` is mutated only when systems or ordering edges change (not every frame), Saan should compile a **`CompiledSchedule`** once:
1. Validate cycles via `toposort(&graph, None)` and **Tension** hazards (either reusing a single `DfsSpace` allocation, or computing transitive reachability over `NodeIndex` bitsets since Saan has tens of systems).
2. Assign each node its **earliest topological layer** (`layer[v] = max(layer[u] + 1)` over all incoming edges `u -> v`, starting at `0` for sources).
3. Within a layer, **verify pairwise disjointness** (zero `Write-Write` and zero `Read-Write` overlap). In a taut Loom (`TensionReport::is_taut() == true`), every pair of unordered nodes in the same layer is *guaranteed* hazard-free — so every layer is a ready-to-execute parallel batch!
4. **Deterministic batch ordering:** Sort each layer's `Vec<NodeIndex>` by `WeftNode::name` (or stable registration index). Even when threads race internally on disjoint columns, flushing deferred structural commands in this sorted order guarantees deterministic `EntityId` assignment and cross-run state identity.

### 1.3 Safe Disjoint Column Borrowing Over `HashMap<TypeId, Box<dyn AnyColumn>>`

Rust's core aliasing rule ([The Rustonomicon — Aliasing](https://doc.rust-lang.org/nomicon/aliasing.html)) forbids holding `&mut T` and any other live `&T` or `&mut T` to the same memory simultaneously unless mediated by [`UnsafeCell<T>`](https://doc.rust-lang.org/std/cell/struct.UnsafeCell.html).

Consider three safe options against Saan's `World::columns: HashMap<TypeId, Box<dyn AnyColumn>>`:

1. **`HashMap::get_disjoint_mut` (stabilized in Rust 1.86.0):**
   Per [`std::collections::HashMap::get_disjoint_mut`](https://doc.rust-lang.org/std/collections/struct.HashMap.html#method.get_disjoint_mut) ([Rust 1.86.0 release notes](https://releases.rs/docs/1.86.0/)), `get_disjoint_mut([&k1, &k2, ...])` returns `[Option<&mut V>; N]` and panics on duplicate keys.
   - **Good for:** Single-system ergonomics (eliminating `VelocityKinematicsSystem`'s `Vec` collect when `N` is a small compile-time constant like `[&Velocity, &Transform]`).
   - **Insufficient alone for batch parallelism:** `const N` cannot express a runtime-sized batch of arbitrary systems, and it returns `&mut V` rather than fan-out shared `&V` references for multiple concurrent readers.
2. **Whole-map single-pass split (`columns.iter_mut()`) — zero `unsafe` (recommended for Saan 1.0):**
   Because `AnyColumn` already requires `Send + Sync` (`crates/saan_core/src/ecs.rs:30`), `&'w dyn AnyColumn` is `Send` (since `Sync` implies `&T: Send`) and `&'w mut dyn AnyColumn` is `Send`. A single `O(C)` pass over `World::columns.iter_mut()` (where `C` ≈ 20–40 Strand types) partitions references into disjoint `WeftView<'w>` structs with **zero `unsafe`**, zero `RwLock`/`RefCell` atomic overhead inside hot loops, and zero component cloning.

   Verified directly on `rustc 1.94.0` (`--edition 2024`):
   ```rust
   pub struct WeftView<'w> {
       pub reads: Vec<(TypeId, &'w dyn AnyColumn)>,
       pub writes: Vec<(TypeId, &'w mut dyn AnyColumn)>,
   }

   for (&tid, col) in columns.iter_mut() {
       if let Some(w_idx) = writers.iter().position(|ws| ws.contains(&tid)) {
           // Unique writer guaranteed by Tension; subsumes read if also listed.
           views[w_idx].writes.push((tid, col.as_mut()));
       } else {
           // Direct deref reborrows &'w mut Box<dyn AnyColumn> -> &'w dyn AnyColumn (Copy).
           let shared: &'w dyn AnyColumn = &**col;
           for (r_idx, req) in readers.iter().enumerate() {
               if req.contains(&tid) {
                   views[r_idx].reads.push((tid, shared));
               }
           }
       }
   }
   ```
   *(Double-check invariant: `Loom::compile()` asserts every `TypeId` appears in at most one writer set per batch before calling `partition`, preventing silent loss of access.)*
3. **`UnsafeWorldCell`-style raw pointers (like `bevy_ecs`'s [`MultiThreadedExecutor`](https://docs.rs/bevy_ecs/latest/bevy_ecs/schedule/struct.MultiThreadedExecutor.html)):**
   Uses `UnsafeCell` inside `World` and runtime/debug borrow tracking so systems don't even wait for an `O(C)` partition pass. Higher UB surface area (must prove disjointness across `TypeId`s, `EntityId` metadata, and panic unwinding manually). **Not justified** for Saan's ~20–40 columns and 10–30 systems unless profiling proves `partition` is measurable.

**Structural mutations (`spawn`, `despawn`, `weave_strand` on a new column):** Cannot safely happen concurrently on `World::alive`, `World::generations`, `World::free_indices`, or `World::columns`. Give each `WeftView` a thread-local `CommandBuffer` (`Vec<WorldCommand>`), and apply buffers **sequentially in deterministic sorted system order** after each parallel layer joins.

### 1.4 `std::thread::scope` vs. `rayon::scope`

| Dimension | [`std::thread::scope`](https://doc.rust-lang.org/std/thread/fn.scope.html) (Rust std, since 1.63) | [`rayon::scope`](https://docs.rs/rayon/latest/rayon/fn.scope.html) / [`ThreadPool::scope`](https://docs.rs/rayon/latest/rayon/struct.ThreadPool.html#method.scope) |
|---|---|---|
| **Dependencies** | Zero new crates. | Adds `rayon` (~10–15 small transitive deps). |
| **Per-batch overhead on Windows** | Spawns and joins **OS threads** on every `s.spawn(...)`. At 60 Hz with 3–5 layers/frame (180–300 thread creates/s), Windows thread creation/teardown overhead can easily exceed the ~100 µs of work inside a diorama `Weft`. | Reuses a persistent **work-stealing thread pool** (heap-allocated task closures pushed to worker deques, no OS thread churn). |
| **Panic behavior** | Automatically joins all threads and re-panics if any child panicked. | Propagates panics out of `scope` once all spawned work finishes. |
| **Data parallelism** | Manual chunking only. | Unlocks `par_iter()` later for heavy loops (e.g., fog-of-war grid, broadphase, particles) using the same pool. |
| **Borrowing** | Borrows non-`'static` stack references cleanly (`'env: 'scope`). | Same lifetime guarantee; `Send` bound on closures (`OP: FnOnce(&Scope<'scope>) -> R + Send`). |
| **Control & isolation** | Explicit thread count per batch. | Use a dedicated `rayon::ThreadPoolBuilder::new().num_threads(n).build()` instead of the global pool if audio/rendering also use threads (keeps cores predictable on Windows). |

**Recommendation:**
- **Phase 1 (immediate):** Build `AccessSet` + `CompiledSchedule` layered batches + zero-`unsafe` `WeftView` partition + sequential layer fallback when a layer has 1 system (or total entity count < threshold). That immediately kills all `Vec` collects and `ParticleEmitter3D` clones and eliminates per-frame `toposort`.
- **Phase 2 (parallel dispatch):** Dispatch multi-system layers with **`rayon::ThreadPool::scope`** (not `std::thread::scope`, which pays OS thread creation every 16.6 ms layer on Windows). Note that `ScriptingWeftSystem` (holds `Arc<Mutex<ScriptHost>>`) and `AudioPlaybackWeftSystem` (drives Rodio) should stay pinned to a **single-threaded / exclusive stage** (e.g., main thread) until audited for determinism and latency.

---

## 2. Fixed-Timestep Simulation & Deterministic Floating-Point Execution

### 2.1 Fixed-Timestep Accumulator & Render Interpolation

Glenn Fiedler's canonical pattern ([*Fix Your Timestep!*](https://gafferongames.com/post/fix_your_timestep/)) decouples deterministic simulation steps from variable display refresh rates (60 Hz, 120 Hz, 144 Hz, window-resize stalls):

```rust
const FIXED_DT: f64 = 1.0 / 60.0; // Use f64 for accumulator time; cast dt as f32 for Wefts
const MAX_FRAME_TIME: f64 = 0.25; // Spiral-of-death clamp (250 ms = max 15 catch-up steps)

let frame_time = (now - self.last_frame).as_secs_f64().clamp(0.0, MAX_FRAME_TIME);
self.last_frame = now;
if !self.paused {
    self.accumulator += frame_time;
}

while self.accumulator >= FIXED_DT {
    self.capture_prev_transforms();      // Save previous Transform (or only changed dynamic entities)
    self.loom.step(&mut self.world, FIXED_DT as f32)?;
    self.tick += 1;
    self.accumulator -= FIXED_DT;
}

let alpha = (self.accumulator / FIXED_DT) as f32; // [0.0, 1.0)
// Render Loom reads interpolated pose:
//   pos   = prev.translation.lerp(curr.translation, alpha)
//   rot   = prev.rotation.slerp(curr.rotation, alpha)  // both unit Quats!
//   scale = prev.scale.lerp(curr.scale, alpha)
```

Key details tailored to Saan (`crates/saan_render/src/window.rs` & `saan_core/src/strands.rs`):
- **Use `f64` for `accumulator` and elapsed sim time:** Avoids cumulative precision drift over long sessions (especially important for **Spool** scrub timestamps).
- **Separate `dt` precision vs. `FIXED_DT` constant:** Passing the exact bit-pattern `FIXED_DT as f32` (`0.016666668_f32`) every tick — and never variable frame `dt` — is what makes **Unweave** / **Reweave** replay identical regardless of monitor refresh rate or frame hitches.
- **Spiral-of-death clamp:** Clamping `frame_time <= 0.25` (Fiedler's exact bound) guarantees slow machines temporarily run in slow motion rather than locking up trying to run hundreds of catch-up ticks. Note also input handling: latch edge-triggered actions (`attack`, `dash`, `cast_spell` in `InputStrand`) so they are **consumed on the next fixed tick**, never silently dropped on frames with 0 simulation ticks!
- **Quaternion `slerp` precondition:** `glam::Quat::slerp(self, end, s)` requires both inputs to be normalized unit quaternions; normalize on write in kinematics/scripts (or assert in debug builds) because repeated `transform.rotation *= Quat::from_rotation_y(...)` (`loom.rs:281`) slowly drifts from unit length over thousands of ticks.
- **Teleport / Unweave discontinuity:** When spawning a Warp, teleporting, or scrubbing via **Spool**, snap `prev_transform = curr_transform` so the renderer does not interpolate across the diorama for one frame.
- **Optional `CameraRig` & `FlipbookStrand` smoothing:** Interpolate `CameraRig::{eye, target}` alongside `Transform` (otherwise camera movement stutters at 60 Hz on a 144 Hz display). Leave `FlipbookStrand` stepped on discrete ticks (pixel-art charm).

### 2.2 Determinism Boundaries: What Rust Guarantees (and Doesn't)

For Saan 1.0 (**desktop Windows, single-player, no networked multiplayer** per `#17`), it is critical to distinguish **same-machine replay determinism** from **cross-CPU / cross-OS bit-exact determinism**:

| Source of Non-Determinism | Rust / Crate Guarantee | Impact on Windows Single-Machine **Spool** | Impact on Cross-CPU / Cross-OS |
|---|---|---|---|
| **`HashMap` / `HashSet` iteration** | [`RandomState`](https://doc.rust-lang.org/std/hash/struct.RandomState.html) seeds SipHash with per-instance random keys for HashDoS resistance; iteration order is explicitly arbitrary across runs and instances ([`HashMap` docs](https://doc.rust-lang.org/std/collections/struct.HashMap.html)). | **HIGH — breaks replay immediately!** | **HIGH** |
| **`BTreeMap` iteration** | Ordered strictly by `Ord` ([`BTreeMap` docs](https://doc.rust-lang.org/std/collections/struct.BTreeMap.html)); Saan's `StrandColumn<T>` already uses `BTreeMap<EntityId, T>`. | **Safe** (unless key `Ord` changes via interior mutability, which is a logic error). | **Safe** |
| **Basic `f32` ops (`+`, `-`, `*`, `/`, `sqrt`)** | IEEE 754-2008 binary32 round-ties-to-even ([`f32` docs](https://doc.rust-lang.org/std/primitive.f32.html)). `rustc` has **no global `-ffast-math` flag** ([`rustc` codegen options](https://doc.rust-lang.org/rustc/codegen-options/index.html)), preserving strict FP order unless nightly intrinsics are used. | **Safe** with fixed execution order. | **Safe** if no FMA/target divergence (`target-cpu=native` can enable FMA!). |
| **NaN payloads** | Explicit: *"NaN generation is non-deterministic"* ([`f32` docs](https://doc.rust-lang.org/std/primitive.f32.html)). | **Low** (guard divisions/normalizations). | **Moderate** |
| **Transcendentals (`sin`, `cos`, `powf`, `ln`)** | Explicit *Unspecified precision*: *"varies by platform, Rust version, and can even differ within the same execution from one invocation to the next"* ([`f32` docs](https://doc.rust-lang.org/std/primitive.f32.html)). | **Usually identical** within one Windows binary; avoid assuming across MSVC/rustc upgrades. | **HIGH** — use pure-Rust [`libm`](https://docs.rs/libm/latest/libm/) (`sinf`, `cosf`, etc.) if needed. |
| **`f32::mul_add` (FMA)** | Computes `(self * a) + b` with **one rounding** instead of two; hardware FMA vs. software fallback can differ by 1 ULP ([`f32` docs](https://doc.rust-lang.org/std/primitive.f32.html)). | **Safe** on fixed CPU/build. | **Moderate** — pin `-C target-cpu` baseline or avoid `mul_add` on divergence-sensitive paths. |
| **`glam` 0.29 SIMD flags** | Default enables `sse2` on `x86_64` (16-byte aligned `Quat`, `Vec4`, `Mat4`). Feature `scalar-math` disables SIMD and drops alignment to 4 bytes; feature `libm` routes transcendentals through pure-Rust `libm` (requires `default-features = false`); `serde` maintains format compatibility between SIMD and `scalar-math`, whereas raw byte casts do **not** ([`glam 0.29.3` docs](https://docs.rs/glam/0.29.3/glam/), [`glam-rs`](https://github.com/bitshifter/glam-rs)). | **Keep default `sse2`** — faster and identical across runs on x86_64 Windows. | Enable `scalar-math` + `libm` **only** if future cross-ISA lockstep replays become a requirement. |
| **PRNG** | `SmallRng` and `StdRng` are explicitly **non-portable** across platforms/versions. Named ChaCha generators such as **`ChaCha8Rng`** are designated **portable and reproducible** across platforms and patch releases ([Rust Rand Book — Portability](https://rust-random.github.io/book/portability.html), [Guide to RNGs](https://rust-random.github.io/book/guide-rngs.html)). | **Use `ChaCha8Rng`** stored as a `Strand`/resource inside `World` so **Spool** snapshots capture RNG state automatically! | **Safe** |
| **Parallel floating-point reduction order** | Float addition is non-associative; parallel reductions depend on thread scheduling. | Never sum into shared accumulators across threads; flush per-system outputs/commands in **sorted system name order**. | **Safe** when ordered. |

**Bottom line:** Because `#17` explicitly excludes networked multiplayer, **do not pay the `scalar-math` / `libm` / fixed-point penalty for Saan 1.0.** Guarantee **same-build, single-machine replay determinism** by enforcing: (1) fixed `dt = 1/60`, (2) zero `HashMap`/`HashSet` iteration in gameplay/simulation logic, (3) deterministic sorted command flushing after parallel layers, (4) **`ChaCha8Rng` stored in `World`**, (5) no `-C target-cpu=native` in replay-sharing builds, and (6) no wall-clock `Instant::now()` reads inside any `WeftSystem`. Note: **Rhai scripts** (`saan_script`) must also route any randomness or time through host-injected `dt` and `ChaCha8Rng`.

---

## 3. Compact Spool Snapshots (10–30 s @ 60 Hz, 500–2,000 Warps)

### 3.1 Measured Strand Sizes (`rustc 1.94.0`, `x86_64-pc-windows-msvc`, `glam 0.29` SSE2)

Measured by compiling matching field layouts on `rustc 1.94.0` with `Quat`/`Vec4` at 16-byte alignment (SSE2 default; `Transform` drops from **48 B → 40 B** if `scalar-math` is enabled):

| Strand / Type | Inline Size (B) | Typical Heap Bytes | Snapshot Classification |
|---|---:|---:|---|
| `EntityId` | 8 | 0 | Structural (Warp table) |
| `Transform` | **48** | 0 | Hot mutable (dynamic Warps) / Cold (static props) |
| `Velocity` | 16 | 0 | Hot mutable (dynamic Warps) |
| `InputStrand` | **24** | 0 | Recorded per tick in Input Log |
| `FlipbookStrand` | 32 | 0 | Hot mutable (animated sprites) |
| `ActionStateStrand` (`ActionState`: 24 B) | 60 | 0 | Hot mutable (combatants) |
| `HealthStrand` | 12 | 0 | Hot mutable (combatants) |
| `HurtboxStrand` | 40 | 0 | Hot mutable (combatants) |
| `HitboxStrand` | 88 | ~16–64 (`already_hit`) | Transient (active swings/projectiles) |
| `Collider3D` | 24 | 0 | Mostly static (rarely mutated at runtime) |
| `CameraRig` | 64 | 0 | Singleton (hot) |
| `FogOfWarStrand` | 48 | **4,096** (64×64 `Vec<u8>`) | Singleton (hot, 1 per diorama) |
| `ParticleEmitter3D` (`ParticleData`: 52 B) | 112 | `N_p × 52` (~832 B @ 16 wisps) | **Cosmetic** (`particles` is `#[serde(skip)]`!) |
| `Sprite25D` | **112** | ~56 (`texture_id`, `normal_map_id`) | Mostly static (except `uv_rect`, `tint`) |
| `Mesh3D` (`MeshPrimitive`: 32, `Material3D`: 48) | **96** | ~40 (`name`, path) | Mostly static |

**Current `BTreeMap` overhead:** Rust's [`alloc::collections::btree::node`](https://github.com/rust-lang/rust/blob/master/library/alloc/src/collections/btree/node.rs) uses `const B: usize = 6` (`CAPACITY = 2 * B - 1 = 11` KV pairs per leaf node, plus parent pointer/len/index metadata and internal-node slack). At ~50–85% fill, that adds roughly **~15% slack + ~13 B/entry** on top of raw payloads, **plus** many small `malloc`/`free` calls on every `BTreeMap::clone()` compared to a single contiguous `Vec` `memcpy`.

### 3.2 Back-of-the-Envelope Memory Budgets (600–1,800 Frames)

Assumed representative diorama archetype mix for `N` **Warp** threads:
- **30% dynamic units** (`Transform` + `Velocity` + `FlipbookStrand` + `ActionStateStrand` + `HealthStrand` + `HurtboxStrand` + `Collider3D` + `Sprite25D` w/ ~56 B strings = **400 B/entity**).
- **70% static props/tiles** (`Transform` + `Collider3D` + avg `Sprite25D`/`Mesh3D` = **224 B/entity**).
- **Singletons/effects:** 1 `CameraRig` (64 B) + 1 `FogOfWarStrand` (4,144 B) + 20 `ParticleEmitter3D` × 16 wisps (18,880 B) = **23,088 B**.

| Scenario | Full Raw / Tick | Full Raw Total | Full `BTreeMap` Clone Total | Per-Column `Arc` CoW (all `Transform`s cloned) | Dynamic-Only CoW (static split/paged) | 10% Dirty-Bit Delta | **1 s Keyframe (60t) + Input Log** |
|---|---:|---:|---:|---:|---:|---:|---:|
| **500 Warps, 10 s (600 f)** | 157.7 KB | 92.4 MB | 123.0 MB | 29.9 MB | 20.3 MB | 3.8 MB | **1.55 MB** |
| **500 Warps, 30 s (1,800 f)** | 157.7 KB | 277.2 MB | 369.0 MB | 89.6 MB | 60.8 MB | 11.5 MB | **4.66 MB** |
| **2,000 Warps, 10 s (600 f)** | 563.2 KB | 330.0 MB | 446.4 MB | 112.3 MB | 73.8 MB | 15.3 MB | **5.51 MB** |
| **2,000 Warps, 30 s (1,800 f)** | 563.2 KB | **990.0 MB** | **1,339.3 MB** | 336.8 MB | 221.5 MB | 45.9 MB | **16.54 MB** |

*(30-tick / 0.5 s keyframes double the rightmost column to **~3.1–33.1 MB** while halving worst-case **Reweave** seek time to 29 ticks. Calculations exclude `EventWeftStrand`, which is drained every frame.)*

**Key structural discovery:** Look at `Per-Column Arc CoW` (**336.8 MB**) vs. `Dynamic-Only CoW` (**221.5 MB**). Because *both* static walls and moving heroes currently sit inside the single `Transform` column, naive per-column [`Arc::make_mut`](https://doc.rust-lang.org/std/sync/struct.Arc.html#method.make_mut) still clones **all 2,000 `Transform`s** every tick whenever even one hero moves! Similarly, `FlipbookAnimationWeftSystem` mutates `Sprite25D::uv_rect` directly inside `Sprite25D`, forcing a clone of all 112 B + heap `String` fields for every static tree/altar in the `Sprite25D` column if they share one column.

### 3.3 Strategy Comparison & Serialization Formats

| Strategy | Memory (2k Warps, 30 s) | Save CPU / Tick | Scrub Seek CPU | Implementation Complexity |
|---|---:|---:|---:|---|
| **Full `World` clone / tick** | ~1.34 GB (`BTreeMap`) / ~990 MB (raw) | ~0.2–0.8 ms (`malloc` churn for B-tree + `String`s) | **O(1)** (~0.1 ms) | Low — but blows RAM budget and spikes GC/allocator latency. |
| **Per-column [`Arc::make_mut`](https://doc.rust-lang.org/std/sync/struct.Arc.html#method.make_mut) CoW** | ~221–337 MB (all `Transform`s) | Low if columns are `Vec`-backed + static `Arc<str>`/interned handles | **O(1)** (`Arc::clone` pointers) | Medium — great building block for **keyframes**, mediocre alone for 1,800 ticks unless columns split hot vs. cold (`StaticTransform` or 64-entity pages). |
| **Dirty-bit sparse delta** | ~46 MB (@ 10% entity churn) | Low (writes only mutated slots when `Weft` yields `&mut`) | O(Δ since keyframe) | High — must handle spawns, despawns, generation reuse, and reverse deltas cleanly. |
| **Keyframe + Input Log** *(GGRS-style sparse saving: [`GameStateCell`](https://docs.rs/ggrs/latest/ggrs/struct.GameStateCell.html), [`with_sparse_saving_mode`](https://docs.rs/ggrs/latest/ggrs/struct.SessionBuilder.html#method.with_sparse_saving_mode))* | **~16.5 MB** (60 t) / **~33 MB** (30 t) | **~1 µs amortized** (1 keyframe every 60 t; 24 B `InputStrand`/t) | ≤59 ticks re-sim (~6–30 ms @ 0.1–0.5 ms/tick) | **Lowest total complexity once simulation is deterministic** — and gives free **branching timeline** & bug-repro replay files! |

#### Serialization Formats (Disk Replays, Crash Dumps, or Compact Keyframes)

- **Avoid `bincode`:** Per [`RUSTSEC-2025-0141`](https://rustsec.org/advisories/RUSTSEC-2025-0141.html) (published December 16, 2025) and the archived [`bincode-org/bincode`](https://github.com/bincode-org/bincode) repo, `bincode` is **permanently unmaintained** and triggers `cargo audit`/`cargo deny` failures.
- **[`postcard`](https://docs.rs/postcard/latest/postcard/) (recommended default for disk replays):** Maintained, `no_std`-capable binary format over Saan's existing `serde` derives ([`serde.rs` data model](https://serde.rs/data-model.html), non-self-describing format without JSON key overhead). Compact varint encoding; zero new derives required (`to_allocvec` / `from_bytes`).
- **[`bitcode`](https://docs.rs/bitcode/latest/bitcode/):** Bit-packed Rust-only binary encoding with native `#[derive(Encode, Decode)]` or optional `serde` feature — faster and smaller than byte-aligned formats if replay file size or keyframe serialization ever shows up in profiling. No cross-version format stability guarantee (fine for ephemeral in-memory **Spool** buffers; version-tag disk files).
- **[`rkyv` 0.8](https://docs.rs/rkyv/0.8/rkyv/):** Zero-copy archived representation (`to_bytes`, `check_archived_root`, `from_bytes`). Shines for huge immutable scene caches or memory-mapped snapshots, **but** adds a separate derive surface (`#[derive(Archive, Serialize, Deserialize)]`) and cares about struct alignment (note `glam` SSE2 vs `scalar-math` mismatch!). Overkill for 563 KB keyframes taken once per second.
- **`#[serde(skip)]` pitfall ([`serde.rs` field attrs](https://serde.rs/field-attrs.html)):** Any field marked `#[serde(skip)]` silently resets to `Default::default()` on restore — currently true of `ParticleEmitter3D::particles` (`strands.rs:625`). Either classify that Strand explicitly as cosmetic (re-derived/faded on **Unweave**) or drop `skip` for **Spool** snapshots.

### 3.4 Recommended **Spool** Architecture for Saan 1.0

1. **In-memory Keyframe + Input Log ring buffer** (`saan_core::spool`):
   - **Cadence:** Capture a full `World` snapshot every **30 or 60 ticks** (0.5–1.0 s) into a bounded ring covering **30 seconds** (**~16.5–33.1 MB** at 2,000 Warps — tiny on desktop Windows!).
   - **Snapshot representation in RAM:** Do **not** serialize every frame to JSON or bytes! Store a `CloneColumn` trait object wrapped in `Arc<dyn AnyColumn>` (using `Arc::make_mut` so static columns like `Mesh3D`, `Collider3D`, `ScriptStrand`, and `NameStrand` share memory across **all** keyframes with zero copy!). Intern asset/texture string IDs (or use `Arc<str>` in `Sprite25D`/`Mesh3D`) and split cold static `uv_rect` vs hot dynamic animation state if `Sprite25D` copying ever registers on profiles.
   - **Input & external-event log:** Record per-tick `InputStrand` (24 B), editor brush/inspector edits, Rhai hot-reload events, and `ChaCha8Rng` seed/state transitions in a parallel ring.
   - **Branching (`Reweave`):** When the user **Unweaves** back to tick `T` and supplies new input (or resumes live play), truncate keyframes and input logs `> T` and continue forward deterministically.
2. **Cosmetic vs. Simulation separation during scrubbing:**
   - Pause/mute `AudioPlaybackWeftSystem` one-shot SFX while actively scrubbing so **Unweave**/**Reweave** never machine-guns audio cues.
   - Classify `EventWeftStrand` as transient (drained per tick) and `ParticleEmitter3D::particles` as cosmetic (either cleared/re-warmed after scrubbing settles, or tracked in a small side-buffer only if designer feedback in `#22` demands pixel-exact particle scrub).
3. **Optional on-disk replay export:** Serialize the ring's base keyframe + `InputStrand` log with **`postcard`** (plus a magic header + `saan` version + build flag hash so mismatched builds warn cleanly).

---

## Concrete Risks & Trade-Offs for `#22`

1. **Replay seek latency vs. RAM:** With 60-tick keyframes, scrubbing backwards across a keyframe boundary re-simulates up to 59 ticks. If a complex *"Lanterns of the Woven Shrine"* encounter with Rhai scripts takes >0.5 ms/tick, 59 ticks = **>30 ms** (noticeable while dragging). **Mitigation:** Tune keyframe cadence to **30 ticks** (0.5 s) or **15 ticks** (0.25 s) — even 15 ticks at 2,000 Warps / 30 s is only **~66 MB** in RAM (even less with `Arc`-shared static columns).
2. **Rhai scripting determinism:** `saan_script` executes Rhai scripts via `ScriptHost`. Scripts must not call wall-clock time or unseeded randomness, and any internal script state (beyond `World` Strands) must either be forbidden or snapshotted alongside `World`.
3. **Hot-reload vs. Spool:** Live `.saan` hot-reloading or live inspector edits mutate `World` outside `InputStrand`. Every out-of-band mutation must emit a timestamped `WorldCommand` entry into the Spool log (or force a fresh keyframe), otherwise **Unweave**/**Reweave** will diverge past the edit.
4. **Column storage trade-off:** Switching `StrandColumn<T>` from `BTreeMap<EntityId, T>` to a contiguous sparse-set (`Vec<T>` + `Vec<EntityId>` + sparse index `Vec<Option<u32>>`) is **not required immediately** for determinism, since `BTreeMap` is already deterministic, **but** would shrink keyframe memory by ~15–20% and replace hundreds of B-tree `malloc`s with single `memcpy`s if profiling flags snapshot cost.
5. **Single-threaded `Weft` fast path:** With ~500–2,000 Warps and ~10–15 `Weft` systems, thread-pool wakeup latency (~10–30 µs) can rival tiny layers like `CameraOrbitWeftSystem`. Make parallel dispatch configurable (`parallel_threshold`) and benchmark before assuming every layer wins from parallelism.

---

## Primary Sources

- Rust std — [`HashMap::get_disjoint_mut`](https://doc.rust-lang.org/std/collections/struct.HashMap.html#method.get_disjoint_mut) & [`HashMap`](https://doc.rust-lang.org/std/collections/struct.HashMap.html) (`RandomState` ordering)
- Rust 1.86.0 release notes — [`releases.rs/docs/1.86.0/`](https://releases.rs/docs/1.86.0/)
- Rust std — [`RandomState`](https://doc.rust-lang.org/std/hash/struct.RandomState.html)
- Rust std — [`BTreeMap`](https://doc.rust-lang.org/std/collections/struct.BTreeMap.html)
- Rust `alloc` source — [`library/alloc/src/collections/btree/node.rs`](https://github.com/rust-lang/rust/blob/master/library/alloc/src/collections/btree/node.rs) (`const B: usize = 6`)
- Rust std — [`std::thread::scope`](https://doc.rust-lang.org/std/thread/fn.scope.html)
- The Rustonomicon — [Aliasing](https://doc.rust-lang.org/nomicon/aliasing.html)
- Rust std — [`UnsafeCell`](https://doc.rust-lang.org/std/cell/struct.UnsafeCell.html)
- Rust std — [`Arc::make_mut`](https://doc.rust-lang.org/std/sync/struct.Arc.html#method.make_mut)
- Rust std — [`f32`](https://doc.rust-lang.org/std/primitive.f32.html) (IEEE 754-2008 binary32, `mul_add`, `sin` unspecified precision, non-deterministic NaN)
- `rustc` book — [Codegen Options](https://doc.rust-lang.org/rustc/codegen-options/index.html) (`target-cpu`, `target-feature`, no global `-ffast-math`)
- `rayon` — [`rayon::scope`](https://docs.rs/rayon/latest/rayon/fn.scope.html), [`ThreadPool::scope`](https://docs.rs/rayon/latest/rayon/struct.ThreadPool.html#method.scope)
- `petgraph` 0.6.5 — [`toposort`](https://docs.rs/petgraph/0.6.5/petgraph/algo/fn.toposort.html), [`has_path_connecting`](https://docs.rs/petgraph/0.6.5/petgraph/algo/fn.has_path_connecting.html)
- `glam` 0.29.3 — [docs.rs/glam/0.29.3](https://docs.rs/glam/0.29.3/glam/), [`bitshifter/glam-rs`](https://github.com/bitshifter/glam-rs)
- `libm` — [docs.rs/libm](https://docs.rs/libm/latest/libm/)
- `bevy_ecs` — [`SystemParam`](https://docs.rs/bevy_ecs/latest/bevy_ecs/system/trait.SystemParam.html), [`FilteredAccessSet`](https://docs.rs/bevy_ecs/latest/bevy_ecs/query/struct.FilteredAccessSet.html), [`MultiThreadedExecutor`](https://docs.rs/bevy_ecs/latest/bevy_ecs/schedule/struct.MultiThreadedExecutor.html)
- Glenn Fiedler — [*Fix Your Timestep!*](https://gafferongames.com/post/fix_your_timestep/)
- The Rust Rand Book — [Portability](https://rust-random.github.io/book/portability.html), [Guide to RNGs](https://rust-random.github.io/book/guide-rngs.html)
- `serde` — [Data Model](https://serde.rs/data-model.html), [Field Attributes (`skip`)](https://serde.rs/field-attrs.html)
- RustSec — [`RUSTSEC-2025-0141` (`bincode` unmaintained)](https://rustsec.org/advisories/RUSTSEC-2025-0141.html) & archived [`bincode-org/bincode`](https://github.com/bincode-org/bincode)
- `postcard` — [docs.rs/postcard](https://docs.rs/postcard/latest/postcard/)
- `bitcode` — [docs.rs/bitcode](https://docs.rs/bitcode/latest/bitcode/)
- `rkyv` 0.8 — [docs.rs/rkyv/0.8](https://docs.rs/rkyv/0.8/rkyv/)
- `ggrs` — [`GameStateCell`](https://docs.rs/ggrs/latest/ggrs/struct.GameStateCell.html), [`SessionBuilder::with_sparse_saving_mode`](https://docs.rs/ggrs/latest/ggrs/struct.SessionBuilder.html#method.with_sparse_saving_mode)
