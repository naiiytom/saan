# Rhai 1.20 State Snapshotting, Entity-API Patterns & `rodio` 0.19 Interactive Audio Mixing

> Research note for Wayfinder ticket [#20](https://github.com/naiiytom/saan/issues/20) (feeds [#27](https://github.com/naiiytom/saan/issues/27) and [#29](https://github.com/naiiytom/saan/issues/29)).
> Every claim below is verified directly against the local workspace and the exact upstream crate tags (`rhai v1.20.0`, `rhai v1.27.0`, `rodio v0.19.0`, `cpal v0.15.3`).

## Executive Summary

- **Version drift**: `crates/saan_script/Cargo.toml` specifies `rhai = { version = "1.20", default-features = false, features = ["sync", "serde", "internals"] }`, which resolves to **`1.27.0`** in `Cargo.lock` (all cited `Scope`, `Dynamic`, `serde`, and `Limits` behaviors match across both `v1.20.0` and `v1.27.0`). `crates/saan_audio/Cargo.toml` specifies `rodio = { version = "0.19", default-features = false, features = ["wav", "vorbis"] }`, resolving to **`0.19.0`** with `cpal 0.15.3`, `hound 3.5.1`, and `lewton 0.10.2`.
- **Rhai Spool snapshotting cannot naively serialize `Scope` or call `Scope::clone()`**:
  - `Scope::serialize` *silently* succeeds while **lossily** converting custom Rust types (`Union::Variant`, e.g. `Vec3`, `ScriptCtx`), `FnPtr`, and `TimeStamp` into bare type-name/function-name strings, and flattening `Union::Shared` (losing closure aliasing identity).
  - `Scope::clone()` shallow-clones `Union::Shared` (`Arc<RwLock<Dynamic>>` under `sync`), meaning live snapshots would mutate each other across **Spool** **Unweave** / **Reweave**.
  - Instead, store each **Warp** entity's persistent script state in a validated, flat **ScriptState** value bag (primitives, `Array`, `Map`, and explicit tagged codecs for `Vec3`/`EntityId`), disallow or strip `FnPtr`/`Shared`/`TimeStamp` (or opt into disabling closures for gameplay scripts), and stop calling `run_ast_with_scope` + `eval_ast: true` every tick.
- **Deferred World command buffer preserves Tension**: expose read-only snapshots/spatial queries plus a per-call `ScriptCommand` queue (`SpawnPattern`, `SetStrandPatch`, `DespawnEntity`, `EmitEvent`, `PlayAudioCue`, `StartDialogue`) on `ScriptCtx`, returning/collecting commands deterministically and flushing them after the **Warp** iteration inside `ScriptingWeftSystem` (or a dedicated ordered flush **Weft** pass).
- **`rodio` 0.19 needs ~4 thin custom `Source` wrappers** to support layered ambience, smooth combat-intensity BGM crossfades, and **Spool** pause/scrub re-sync:
  - `rodio 0.19.0` has **no** master gain/submix bus, **no** `fade_out` or `linear_gain_ramp` combinator, **no** live equal-power crossfade controller, **no** seekable `Repeat`/`Buffered`/`Mix`/`DynamicMixer`, and **no** seeking or duration on `VorbisDecoder` (`lewton` unconditionally returns `SeekError::NotSupported`).
  - Keep `OutputStream` confined to the dedicated `"saan-audio"` thread (`cpal 0.15.3` marks `Stream` unconditionally `!Send + !Sync`) and keep Saan's existing `PositionalAudioWeftSystem` attenuation/panning math rather than `SpatialSink`.

---

## Current Baseline in Saan

- [`crates/saan_script/Cargo.toml`](../../crates/saan_script/Cargo.toml): `rhai = { version = "1.20", default-features = false, features = ["sync", "serde", "internals"] }`.
- [`crates/saan_script/src/lib.rs`](../../crates/saan_script/src/lib.rs):
  - `ScriptHost` holds `engine: Engine`, `asts: HashMap<String, (Arc<AST>, Option<SystemTime>)>`, and `scopes: HashMap<EntityId, Scope<'static>>` (lines 31–35).
  - Only `engine.set_max_operations(1_000_000)` is configured (lines 38, 50); all other `Limits` stay at Rhai defaults.
  - `execute_entity_tick` (lines 112–163) writes `ctx` into `scope`, calls `run_ast_with_scope(scope, ast)` every tick, then calls `call_fn::<ScriptCtx>(scope, ast, "on_tick", ...)` and `call_fn::<ScriptCtx>(scope, ast, "on_event", ...)` for each `GameplayEvent`.
  - `ScriptingWeftSystem` (lines 225–335) reads `["EventWeftStrand", "ScriptStrand", "HurtboxStrand"]` and writes `["EventWeftStrand", "Transform", "Velocity"]`, buffering `transform_updates`, `velocity_updates`, and `emitted_events` locally before applying them to `World`.
  - Note: `World` stores **Strand** columns in `BTreeMap<EntityId, T>` ([`crates/saan_core/src/ecs.rs`](../../crates/saan_core/src/ecs.rs), lines 38–40), so entity iteration is already deterministic.
- [`crates/saan_audio/Cargo.toml`](../../crates/saan_audio/Cargo.toml): `rodio = { version = "0.19", default-features = false, features = ["wav", "vorbis"] }`.
- [`crates/saan_audio/src/lib.rs`](../../crates/saan_audio/src/lib.rs):
  - Runs `OutputStream::try_default()` on a dedicated `"saan-audio"` thread with graceful silent fallback (lines 111–120).
  - Stores procedural WAV bytes in `sound_cache` (`HashMap<String, Vec<u8>>`, lines 122–126) and creates a new `Sink` per `AudioCue` event wrapping `ChannelVolume::new(source, vec![left, right])` (lines 152–160).
  - `AudioPlaybackWeftSystem` (lines 190–243) declares `reads: ["AudioEmitter3D", "EventWeftStrand"]`, `writes: []`, ordered after `positional_audio_3d`.
  - [`crates/saan_core/src/loom.rs`](../../crates/saan_core/src/loom.rs) (lines 379–453): `PositionalAudioWeftSystem` computes `(1.0 - dist / max_d).powi(2) * emitter.base_volume` attenuation and equal-power panning `((1.0 ± pan) * 0.5).sqrt()`, emitting `GameplayEvent::AudioCue` on every frame where gain > `0.01`.

---

## Part 1 — Rhai 1.20 State Snapshotting, Sandboxing & Deferred Entity API

### 1.1 Feature Flags & Version Drift (`1.20.0` vs `1.27.0`)

- In `rhai v1.20.0` `Cargo.toml`, `default = ["std", "ahash/runtime-rng"]`, where `std = ["once_cell/std", "ahash/std", "num-traits/std", "smartstring/std"]` ([`rhai@v1.20.0/Cargo.toml`](https://github.com/rhaiscript/rhai/blob/v1.20.0/Cargo.toml#L49-L52)).
  - Because `saan_script` sets `default-features = false` without enabling `no_std`, it omits `std` sub-features (`once_cell/std`, `ahash/std`, `num-traits/std`, `smartstring/std`) and falls back to `ahash`'s `compile-time-rng` ([`rhai@v1.20.0/Cargo.toml`](https://github.com/rhaiscript/rhai/blob/v1.20.0/Cargo.toml#L23)). That incidentally makes internal hashing deterministic per build, though explicitly enabling `["std", "sync", "serde", "internals"]` (or keeping `default-features = false` intentionally with `std` documented) is worth deciding deliberately in [#27](https://github.com/naiiytom/saan/issues/27).
- `sync` makes `Engine`, `Scope`, `AST`, `Shared<T>` (`Arc`), and `Locked<T>` (`RwLock`) implement `Send + Sync` ([`rhai@v1.20.0/src/lib.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/lib.rs#L274-L278); [`rhai@v1.20.0/src/types/scope.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/types/scope.rs#L24-L27)).
- `Cargo.lock` resolves `rhai` to **`1.27.0`**, which adds optional `compact_str` (noting `smartstring` is unmaintained) and `grain` bytecode VM features, neither enabled by Saan ([`rhai@v1.27.0/Cargo.toml`](https://github.com/rhaiscript/rhai/blob/v1.27.0/Cargo.toml#L75-L78)). `serde/serialize.rs` is functionally identical for all `Dynamic` variants across `1.20.0` and `1.27.0` ([`rhai@v1.27.0/src/serde/serialize.rs`](https://github.com/rhaiscript/rhai/blob/v1.27.0/src/serde/serialize.rs#L16-L126)).
- Consider pinning `rhai = "=1.20"` only if reproducible builds against `1.20` matter; otherwise update the requirement/docs to match `1.27` deliberately.

### 1.2 Per-Entity `Scope` Snapshotting & `serde` Behavior for **Spool**

#### What `rhai`'s built-in `Scope` / `Dynamic` `Serialize`, `Deserialize`, and `Clone` actually do

| `Dynamic` variant / `Scope` behavior | `serde::Serialize` ([`rhai@v1.20.0/src/serde/serialize.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/serde/serialize.rs#L16-L122)) | `serde::Deserialize` ([`rhai@v1.20.0/src/serde/deserialize.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/serde/deserialize.rs#L17-L321)) | `Scope::clone()` ([`rhai@v1.20.0/src/types/dynamic.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/types/dynamic.rs#L824-L854)) | **Spool** safety |
|---|---|---|---|---|
| `Unit`, `Bool`, `Str`, `Char`, `Int` (`i64`), `Float` (`f64`), `Array`, `Blob` | Faithful primitive/seq/bytes | Faithful (note: `visit_u64`/`i128` clamp/cast to `FLOAT` above `INT::MAX`) | Deep value clone | Safe (watch `NaN`/`-0.0` determinism in floats) |
| `Map` (`BTreeMap<SmartString, Dynamic>`) | Ordered map iteration ([`rhai@v1.20.0/src/lib.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/lib.rs#L311)) | Inserts into `BTreeMap` | Deep clone | **Deterministic** iteration and serialization |
| `FnPtr` (incl. anonymous functions / closures) | **Lossy — no error!** Serializes as bare `fn_name` string, or `[fn_name, ...curry]` if curried (lines 67–70); drops `environ` and `fn_def` ([`rhai@v1.20.0/src/types/fn_ptr.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/types/fn_ptr.rs#L23-L29)) | Comes back as a plain `String` or `Array`, not a `FnPtr` | Clones `Shared<EncapsulatedEnviron>` & `Shared<ScriptFuncDef>` shallowly! | **Unsafe** — must reject/exclude |
| `TimeStamp` (`Instant`) | **Lossy — no error!** Serializes as `x.as_ref().type_name()` string (line 72) | Comes back as a `String` | Clones `Instant` | **Unsafe** — non-deterministic wall clock |
| `Variant` (any custom Rust type, e.g. `Vec3`, `ScriptCtx`) | **Lossy — no error!** Serializes as `(***v).type_name()` string (line 74), silently dropping all fields | Comes back as a `String` | Calls `clone_object()` (deep for value types like `Vec3`) | **Unsafe** with generic `serde`; needs explicit codec |
| `Shared` (closure-captured variable, `Arc<RwLock<Dynamic>>` under `sync`) | Locks `cell.read().unwrap()` and serializes the inner value (line 81); aliasing identity is lost; cyclic graphs can deadlock/overflow | Deserializes as unshared value | **Shallow `Arc::clone`** (line 852) — snapshot and live scope share mutable storage! | **Unsafe** unless flattened or closures disabled |
| `Scope` entries | Iterates `iter_inner()` (forward order), emitting **all** entries incl. shadowed duplicates as `{ name, value, is_constant }` (lines 93–122) | Pushes entries in sequence, preserving `is_constant` (lines 273–320) | Copies `values`, `names`, `aliases`, preserving `access_mode` ([`rhai@v1.20.0/src/types/scope.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/types/scope.rs#L93-L112)) | Use `clone_visible()` to drop shadowed duplicates |

Two additional `Scope` traps verified directly in [`rhai@v1.20.0/src/types/scope.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/types/scope.rs):
1. **`Scope::iter_raw()` iterates in reverse order** (`self.iter_rev_inner()`, lines 911–914), whereas `Scope::iter()` iterates in forward order (`self.iter_inner()`, lines 904–907) and calls `flatten_clone()` (which still does **not** recursively flatten `Shared` cells nested inside an `Array` or `Map`; [`rhai@v1.20.0/src/types/dynamic.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/types/dynamic.rs#L1706-L1714)). Rebuilding a `Scope` from `iter_raw()` + `push_dynamic()` silently flips shadowing order.
2. **`Scope::set_value` panics on constants** (line 681). Prefer `Scope::set_or_push` (lines 627–645) when syncing host-owned variables or migrating state across reloads.

#### Critical bug in current `saan_script/src/lib.rs` execution loop

Right now [`crates/saan_script/src/lib.rs`](../../crates/saan_script/src/lib.rs) (lines 124–156):
1. Writes `ctx` directly into the persistent `Scope` (`scope.set_value("ctx", ctx.clone())`), polluting the snapshot with a transient `Union::Variant` (`ScriptCtx`).
2. Calls `self.engine.run_ast_with_scope(scope, ast)` **every tick** ([`rhai@v1.20.0/src/api/run.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/api/run.rs#L122-L143)), which re-executes top-level statements and does **not** rewind the scope — so any top-level `let timer = 0.0;` resets state and appends shadowed entries indefinitely.
3. Calls `self.engine.call_fn(...)`, whose default `CallFnOptions` has **`eval_ast: true`** ([`rhai@v1.20.0/src/api/call_fn.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/api/call_fn.rs#L22-L25), lines 244–253), re-evaluating all top-level statements *again* for `on_tick` and once per `on_event`!

**Fix (essential prerequisite for Spool and hot-reload):**
- Never store `ctx` in `Scope`; pass it only as an argument to `call_fn_with_options`.
- Invoke `on_tick` / `on_event` with `CallFnOptions::new().eval_ast(false).rewind_scope(true)` (default `rewind_scope` prevents stray local leaks).
- Run `on_init(ctx, state)` (or top-level init once on spawn / first attach) with `eval_ast(false)` and keep mutable per-**Warp** state inside a single explicit `state` map (or flat `Scope` entries separated from AST execution).

#### Recommended **Spool** Snapshot Format (`ScriptStateSnapshot`)

For **Unweave** / **Reweave** in `saan_script`:
1. **Option A (Recommended) — Explicit `state: rhai::Map` + recursive validator**:
   - Scripts receive `(ctx, state)` (or keep state in a dedicated `state` `Map` inside `ScriptHost`, never arbitrary top-level `let`s).
   - Because `rhai::Map` is `BTreeMap<SmartString, Dynamic>`, key ordering is guaranteed deterministic.
   - Snapshot via a tiny recursive `snapshot_dynamic(&Dynamic) -> Result<SnapshotValue, SnapshotError>` (or `Dynamic` -> tagged enum) that:
     - Deep-clones primitives, `Array`, `Blob`, and `Map` (for fast in-memory **Spool** ring-buffer frames — no JSON stringification cost per tick).
     - Explicitly encodes/decodes approved custom types (`Vec3`, `EntityId`, `Quat` if exposed) using `TypeId` dispatch — never falling through to `serde`'s lossy `type_name()` string.
     - Rejects (errors/warns loudly) on `FnPtr`, `TimeStamp`, and unknown `Variant`s, and unwraps `Shared` cells recursively (or forbids closures altogether via `engine.set_allow_anonymous_fn(false)` or Rhai's `no_closure` feature — recommended for gameplay AI/triggers unless a clear need arises).
   - Also keep `serde` (`Serialize`/`Deserialize`) on `SnapshotValue` so full **Pattern** / save-game checkpoints persist identically to disk.
2. **Option B — `Scope::clone_visible()` + `serde` directly**:
   - Only safe if `no_closure` is enabled, `TimeStamp` is disabled (`no_time`), `ctx` is never pushed into `Scope`, and zero custom Rust `Variant`s are ever stored in `Scope` (only plain `Map`s like `#{ x: 1.0, y: 0.0, z: 2.0 }`).
   - Still vulnerable to silent lossy serialization if a future script or Rust binding puts a `Vec3` or `FnPtr` into `Scope`.

### 1.3 Live Script Hot-Reload State Preservation & Migration

When `ScriptHost::get_or_compile` detects a newer mtime and successfully compiles a replacement `Arc<AST>`:
1. **Keep the old `Arc<AST>` on compile error** (already implemented in `saan_script/src/lib.rs:89-96`).
2. **Preserve only validated plain data from the entity's `state` / `Scope`**:
   - Filter via `clone_visible()` (drops shadowed entries).
   - Drop any `FnPtr` (it holds `Option<Shared<ScriptFuncDef>>` pointing at the old AST; [`rhai@v1.20.0/src/types/fn_ptr.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/types/fn_ptr.rs#L27-L28)) and any non-snapshotable `Variant`/`TimeStamp`.
   - Flatten any `Shared` values recursively.
3. **Optional schema version / `on_reload` hook**:
   - Store a `state_version: i64` key inside `state` (or run `on_init(ctx, state)` against a fresh default map, then merge preserved keys where key exists and `type_id` matches — discarding removed keys and keeping defaults for newly added keys).
   - If the new script exports `on_reload(ctx, state)`, invoke it once per **Warp** entity on reload so designers can migrate renamed keys without wiping encounter state.
4. **Spool interaction on hot-reload**: hot-reloading code changes AST behavior going forward; previously recorded **Spool** snapshots remain pure data (`SnapshotValue`), so **Unweave** restores exact state data and flags a `"script_ast_changed"` warning if the AST hash differs from the recorded frame.

### 1.4 Sandboxed `Engine` Limits & Budgeting

Verified from [`rhai@v1.20.0/src/api/limits.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/api/limits.rs#L9-L347), [`rhai@v1.20.0/src/api/events.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/api/events.rs#L240-L248), [`rhai@v1.20.0/src/api/options.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/api/options.rs#L11-L35), and [`rhai@v1.20.0/src/types/error.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/types/error.rs#L97-L107):

| API | Rhai default (`debug` / `release`) | Error raised | Recommended Saan starting budget (tune in [#27](https://github.com/naiiytom/saan/issues/27)) |
|---|---|---|---|
| `set_max_operations(u64)` | `0` (unlimited) | `EvalAltResult::ErrorTooManyOperations` | `50_000` per entity call (currently `1_000_000`, which allows long frame spikes when multiplied across 50 enemies!) |
| `set_max_call_levels(usize)` | `8` / `64` | `EvalAltResult::ErrorStackOverflow` | `16` (consistent across debug & release to avoid debug-only failures) |
| `set_max_expr_depths(global, fn)` | `(32, 16)` / `(64, 32)` | `ParseError` at compile time | `(32, 16)` (explicitly consistent across builds) |
| `set_max_string_size(usize)` | `0` (unlimited bytes) | Runtime data-size error | `4_096` (4 KiB; plenty for dialogue tags/event IDs) |
| `set_max_array_size(usize)` | `0` (unlimited) | Runtime data-size error | `256` |
| `set_max_map_size(usize)` | `0` (unlimited) | Runtime data-size error | `128` |
| `set_max_variables(usize)` | `usize::MAX` | `EvalAltResult::ErrorTooManyVariables` | `128` |
| `set_max_functions(usize)` | `usize::MAX` | Parse error | `64` |
| `set_max_modules(usize)` | `usize::MAX` | `EvalAltResult::ErrorTooManyModules` | `8` (or `0` until script modules are needed) |
| `on_progress(Fn(u64) -> Option<Dynamic> + SendSync + 'static)` | `None` | `EvalAltResult::ErrorTerminated(token, pos)` | Shared **per-frame** op budget across all entities (via `Arc<AtomicU64>` reset each frame) + optional frame deadline check (e.g. only every `ops % 1024 == 0` to keep clock overhead negligible). **Caveat**: in headless/deterministic **Spool** mode, budget by **op count only**, never wall-clock `Instant`, so replays abort identically on fast and slow machines. |

Important caveats:
- **Never enable Rhai's `unchecked` feature** — it compiles out every limit check and `on_progress` (`#![cfg(not(feature = "unchecked"))]`).
- **Debug/release parity**: Rhai's default `call_stack_depth`, `expr_depth`, and `function_expr_depth` differ between `debug_assertions` and release builds, so setting them explicitly guarantees deterministic behavior.
- **Closure / time / looping hardening**: `set_allow_anonymous_fn(false)` (or Cargo feature `no_closure`) eliminates `Union::Shared` snapshotting hazards completely; `set_strict_variables(true)` catches typos early (note: default is `false`, `options.rs:163-175`); `set_fail_on_invalid_map_property(true)` catches missing `state.foo` typos instead of silently returning `()` (`options.rs:176-196`). Note `set_max_operations` also only counts statement/assignment/loop operations (`src/eval/stmt.rs:269, 314, 327, 583, 722`), so a single heavy Rust API call (e.g., an unbounded spatial query) must be capped on the Rust side (e.g. `max_results`).

### 1.5 Cleanest Deferred **World** Command-Buffer Pattern (Preserving **Tension**)

Because `ScriptingWeftSystem::weave(&mut self, world: &mut World, dt: f32)` executes Rhai callbacks while iterating entities, Rhai must **never** hold `&mut World` (borrow conflict + violates **Tension** + risks re-entrant aliasing under `sync`).

Recommended two-part boundary (extending what `crates/saan_script/src/lib.rs:287-333` already started):

1. **Read-only view (`WorldReadView`) built once before the entity loop** (or borrowed as `Arc<ScriptWorldSnapshot>` for spatial queries):
   - Snapshot lightweight read-only indices (`EntityId -> { pos, team, hp, tags, name }`, deterministic `BTreeMap` / sorted `Vec` built from `World`), plus optional read-only spatial query helpers exposed on `ctx`:
     - `ctx.query_radius(center: Vec3, radius: f64, filter_team: i64, max_results: i64) -> Array` (capped + sorted by `(dist_sq, entity_id)` for determinism).
     - `ctx.find_nearest_enemy(max_dist: f64) -> Map | ()`.
     - `ctx.get_entity_pos(entity_handle) -> Vec3 | ()`.
   - Alternatively, for large scenes where building a full copy every tick is wasteful, use a spatial grid snapshot built by `saan_spatial` earlier in the **Loom** DAG (explicit read-only **Strand**!). Because `World` is untouched during script execution, queries see a consistent start-of-tick world state regardless of **Warp** execution order.
2. **Deferred command buffer (`Vec<ScriptCommand>`) owned inside `ScriptCtx`**:
   - Every mutating Rhai API method (`ctx.spawn_pattern(path, pos, overrides)`, `ctx.set_vel(v)`, `ctx.set_strand_patch(target, strand_name, map)`, `ctx.despawn(target)`, `ctx.emit(tag, payload)`, `ctx.play_sfx(sound_id, pos)`, `ctx.trigger_dialogue(id)`) simply appends a typed enum variant to `ctx.commands` (capped, e.g. `MAX_COMMANDS_PER_ENTITY = 64`).
   - Return a **typed reservation or deterministic correlation key** if a script needs to spawn and configure an entity in the same tick (`overrides: Map` on `spawn_pattern` avoids needing a live `EntityId` until next frame; or allocate a deterministic `PendingSpawnId`).
   - **Tension** declaration:
     - Option 1 (simplest for Saan 1.0): `ScriptingWeftSystem` explicitly declares every **Strand** its command flush mutates in `writes()` (`Transform`, `Velocity`, `EventWeftStrand`, etc.) and flushes commands after the entity loop in deterministic `(EntityId, command_index)` order.
     - Option 2 (cleanest as commands grow): `ScriptingWeftSystem` only writes `ScriptCommandBufferStrand` (or `EventWeftStrand`), and a separate `ScriptCommandFlushWeftSystem` (ordered after `rhai_scripting`, before `action_state_weft`/`combat_resolution_weft`/`positional_audio_3d`) declares the structural/Strand writes and hydrates **Pattern** prefabs. This keeps the script runner completely decoupled from `saan_core::Pattern` hydration and makes command queues directly inspectable by **Tension** and **Spool**!

---

## Part 2 — `rodio` 0.19 Interactive Audio Mixing & **Spool** Integration

### 2.1 Built-In Capabilities Verified in `rodio v0.19.0`

| Primitive | Verified behavior in `rodio@v0.19.0` | Usefulness for Saan 1.0 |
|---|---|---|
| `OutputStream` / `OutputStreamHandle` ([`stream.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/stream.rs#L15-L98)) | `OutputStream` owns `Arc<DynamicMixerController<f32>>` + `cpal::Stream`. `OutputStreamHandle` is `Clone` and holds `Weak<DynamicMixerController<f32>>` (`play_raw`, `play_once`). | **Keep `OutputStream` on the `"saan-audio"` thread**; `cpal 0.15.3` wraps `Stream` in `NotSendSyncAcrossAllPlatforms(PhantomData<*mut ()>)` ([`cpal@v0.15.3/src/platform/mod.rs`](https://github.com/RustAudio/cpal/blob/v0.15.3/src/platform/mod.rs#L73), [line 736](https://github.com/RustAudio/cpal/blob/v0.15.3/src/platform/mod.rs#L736)), so `OutputStream` is unconditionally `!Send + !Sync`. |
| `Sink` ([`sink.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/sink.rs#L19-L344)) | Wraps each appended source in `.speed(1.0).track_position().pausable(false).amplify(1.0).skippable().stoppable().periodic_access(5ms, ...).convert_samples()` (lines 122–159). Exposes `play`, `pause`, `is_paused`, `set_volume`, `set_speed`, `stop`, `clear`, `skip_one`, `empty`, `len`, `try_seek` (blocks 0–~5 ms), `get_pos`, `detach`, `sleep_until_end`. | Good for one-shot SFX voices and simple pause/resume/speed per voice. **Not** a mixer bus; volume/speed step every 5 ms (hard zipper jumps). `Send + Sync` (uses `Arc`, `Atomic*`, `Mutex`). |
| `SpatialSink` / `Spatial` ([`spatial_sink.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/spatial_sink.rs#L11-L210), [`spatial.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/spatial.rs#L11-L70)) | Wraps `Spatial` (which wraps `ChannelVolume`) inside `periodic_access(10ms, ...)`. Uses inverse-square attenuation `(1.0 / dist_sq).min(1.0)` and linear ear-distance diff pan `(((d_l - d_r) / max_diff + 1.0) / 4.0 + 0.5).min(1.0)`. | **Do not replace Saan's panning**: lacks `max_distance` cutoff, lacks custom rolloff, steps gain every 10 ms without smoothing, and `debug_assert!(left_ear != right_ear)` (line 55). Keep `PositionalAudioWeftSystem`'s quadratic rolloff + equal-power `sqrt` pan (adding `1/N` downmix fix if stereo sources are used). |
| `dynamic_mixer::mixer` ([`dynamic_mixer.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/dynamic_mixer.rs#L16-L215)) | Exports `mixer::<S>(channels, sample_rate) -> (Arc<DynamicMixerController<S>>, DynamicMixer<S>)`. Converts each added source via `UniformSourceIterator`, waits until `sample_count % channels == 0` so L/R never swap, sums with `saturating_add`. | Useful foundation for summing multiple voices into one stream — **but** returns `None` when `current_sources` is empty (killing the parent `Sink`!), has no gain control, no voice handles for per-voice pause/stop, and `try_seek` always returns `Err(SeekError::NotSupported)` (lines 111–115). |
| `ChannelVolume` ([`channel_volume.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/channel_volume.rs#L10-L148)) | Sums all input channels to mono via `saturating_add`, then amplifies into each output channel. | Good for mono SFX stereo placement (already used in `saan_audio`). **Watch**: stereo inputs sum with `+6 dB` risk (no `1 / channels` normalization, lines 33–42), and `try_seek` (lines 145–147) doesn't reset `current_sample`/`current_channel`. |
| `FadeIn` ([`fadein.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/fadein.rs#L8-L115)) | Linear ramp `0.0 -> 1.0` over `duration`; forwards `try_seek` (without resetting `remaining_ns`). | Fine for simple fade-in on fresh clip start only. |
| `Crossfade` / `take_crossfade_with` ([`crossfade.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/crossfade.rs#L11-L28), [`take.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/take.rs#L24-L46)) | Uses `TakeDuration::set_filter_fadeout()` (integer `as_millis()` linear fade!) + `FadeIn` (`mix`ed). **Returns only the overlapping window**, truncating both sources to `duration`. | **Unusable** for live combat-intensity BGM crossfades between continuous looping stems; linear gain causes a ~3 dB dip at midpoint. |
| `Pausable` / `Stoppable` ([`pausable.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/pausable.rs#L26-L125), [`stoppable.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/stoppable.rs#L16-L98)) | `Pausable` emits channel-aligned `zero_value()` samples while paused and forwards `try_seek`. `Stoppable` ends iterator on `stop()`. | Usable building blocks. Remember to place any control `PeriodicAccess` **outside** `Pausable` (as `Sink::append` does) so resume/seek commands still execute while paused! |
| `PeriodicAccess` ([`periodic.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/periodic.rs#L8-L127)) | Fires callback on 1st sample and every `update_frequency = (update_ms * sample_rate) / 1000 * channels` consumed samples. | Integer ms truncation; ignores later format changes; runs at `1 / speed` wall-clock rate if placed before `Speed`. |
| `Amplify` / `Speed` / `TrackPosition` ([`amplify.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/amplify.rs), [`speed.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/speed.rs), [`position.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/position.rs)) | Instant unsmoothed `set_factor`; `Speed` scales reported `sample_rate` (changes pitch + tempo) and `try_seek` multiplies `pos * factor`. `TrackPosition` counts samples and resets on `try_seek`. | `Speed` works for slight pitch randomization on footsteps/impacts (`0.93..1.07`) or **Spool** slow-mo audio cues. `Amplify` lacks ramping. |
| `Buffered` / `Repeat` ([`buffered.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/buffered.rs#L28-L253), [`repeat.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/repeat.rs#L10-L94)) | `Buffered` lazily collects entire decoded PCM into a linked chain of `Arc<Frame<I>>` (32,768-sample chunks). `Repeat` wraps `Buffered`. | **Both fail `try_seek` unconditionally** (`buffered.rs:248-252`, `repeat.rs:91-93`). Good only for short cached one-shots, not seekable ambience/BGM. |
| `Mix` ([`mix.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/mix.rs#L28-L143)) | Adds two sources via `UniformSourceIterator` + `saturating_add`. | Fails `try_seek` unconditionally (lines 126–129). |
| `BltFilter` (`low_pass` / `high_pass`) ([`source/mod.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/mod.rs#L355-L394), [`blt.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/blt.rs)) | Doc comment explicitly warns **`Probably buggy.`** | Avoid relying on it for pause-menu muffling without testing/replacing with a clean 1-pole or RBJ biquad wrapper. |

### 2.2 Critical `rodio 0.19.0` Limitations & Gotchas

1. **No `fade_out` or `linear_gain_ramp` combinator exists** in `rodio 0.19.0` ([`source/mod.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/mod.rs#L132-L422)). Those APIs appeared in later versions or third-party forks, not `0.19.0`.
2. **No submix / master gain bus**: every `Sink` pushes directly to `OutputStream`'s single `DynamicMixer<f32>`. You cannot adjust `Master`, `Music`, `Ambience`, or `Sfx` bus gain, pause a category, or apply a limiter across a group without routing through custom bus sources (or tracking every active `Sink` manually, which still produces hard 5 ms volume steps).
3. **`VorbisDecoder` (`lewton`) cannot seek or report duration**: [`vorbis.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/decoder/vorbis.rs#L75-L93) returns `total_duration() == None` and unconditionally returns `Err(SeekError::NotSupported)` citing `RustAudio/lewton#73`.
   - `saan_audio` currently enables `features = ["wav", "vorbis"]`, which selects `lewton` — **not** `symphonia` ([`rodio@v0.19.0/Cargo.toml`](https://github.com/RustAudio/rodio/blob/v0.19.0/Cargo.toml#L26-L38)).
   - Switching to `symphonia-vorbis` enables `try_seek` via `SeekMode::Accurate` ([`symphonia.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/decoder/symphonia.rs#L176-L208)), **but note a real `rodio 0.19.0` bug**: `SymphoniaDecoder::total_duration` computes `Duration::new(seconds, (1f64 / frac) as u32)` instead of `(frac * 1e9) as u32` (line 173)! Avoid relying on `total_duration()` from `symphonia` in `0.19.0` (read track duration from header/asset metadata or decoded PCM length).
   - `WavDecoder` (`hound`) *does* support `try_seek` and accurate `total_duration()` ([`wav.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/decoder/wav.rs#L129-L155)), though `WavDecoder::new` (line 30) and `VorbisDecoder::new` (line 29) `.unwrap()` on malformed headers after sniffing.
4. **`UniformSourceIterator` breaks `try_seek` on wrapped combinators** and `DynamicMixer::add` always wraps inputs in `UniformSourceIterator` ([`dynamic_mixer.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/dynamic_mixer.rs#L59)). Seeking must happen on the *underlying* looping/PCM source before format conversion/mixing.
5. **No built-in deduplication / voice stealing / cooldowns**: `PositionalAudioWeftSystem` currently emits `GameplayEvent::AudioCue` on every frame where gain > `0.01`, which causes `saan_audio` to spawn a brand-new `Sink` every single tick (60 Hz) for a looping lantern chime! Continuous emitters should be managed as persistent keyed loops (by `EntityId`), not re-triggered per frame.
6. **Headless safety**: keep all audio thread logic optional when `OutputStream::try_default()` fails (already done), and ensure bus state (playback clock, loop offsets, target gains, crossfade intensity) still updates deterministically in mock mode so tests and `saan weave` validate audio cues and **Spool** re-sync without a soundcard.

### 2.3 Exact Thin Custom `Source` Wrappers Needed (~4 total)

To build layered ambience, combat-intensity BGM crossfades, material-aware SFX, and instant **Spool** pause/resume/re-sync on `rodio 0.19.0` without fighting it:

1. **`LoopingSeekablePcm` (~60 lines)** — *replaces `Repeat` + `Buffered` for BGM stems and ambience loops*:
   - Holds `Arc<PcmBuffer>` (`samples: Vec<f32>`, `channels: u16`, `sample_rate: u32`, optional `loop_range: Range<usize>`) decoded once on load (or streamed WAV/Symphonia handle for very long music).
   - Stores a shared `frame_cursor: usize` (guaranteed frame-aligned on `channels`), wraps cleanly at `loop_end` -> `loop_start`, and implements **exact O(1), lock-free, allocation-free `try_seek(pos)`** modulo `loop_len`.
   - Solves `VorbisDecoder`'s lack of seeking, `Repeat`/`Buffered`'s `SeekError::NotSupported`, and lets multiple phase-locked BGM stems stay sample-aligned to the exact same `frame_cursor` across **Spool** scrubbing!
2. **`SmoothedGainSource<I>` (~50 lines)** — *replaces `Amplify` / `FadeIn` / missing `fade_out` & `linear_gain_ramp`*:
   - Reads an atomic target gain (`Arc<AtomicU32>` storing `f32::to_bits`, updated from the engine/audio-command thread) and ramps `current_gain` toward `target_gain` per **frame** (not per sample, so L/R get identical gain) using a fixed per-frame slew rate or exponential one-pole smoothing (`alpha`).
   - Eliminates zipper clicks during BGM crossfades, master/bus volume sliders, **Spool** pause ducking, and spatial emitter movement — without relying on `PeriodicAccess`'s 5–10 ms jumps.
3. **`BusMixer` (~80 lines)** — *replaces `OutputStream`'s bare `DynamicMixer` for `Master`, `Music`, `Ambience`, and `Sfx` submix buses*:
   - Unlike `DynamicMixer`, **never returns `None`** when empty (emits `0.0` silence so the bus stays alive for the lifetime of the stream).
   - Applies a per-bus `SmoothedGain` + `AtomicBool` pause/mute gate (with short ~5 ms de-click fade-out before pausing on **Spool** pause, so pausing never pops!).
   - Accepts new frame-aligned stereo `f32` voices via a lock-free/bounded command queue drained once per audio buffer block (no per-sample `Mutex` locking!), optionally with a soft-clipper (`tanh` or clamp) on the `Master` bus to prevent clipping when many SFX stack.
   - Because each bus tracks its own category gain and `paused` flag, changing `Music` volume or scrubbing **Spool** touches the entire layer cleanly in one place.
4. **`EqualPowerStemGroup` (~70 lines, or composed from `LoopingSeekablePcm` + `SmoothedGainSource` + `BusMixer`)** — *for layered ambience & combat-intensity BGM crossfades*:
   - Holds N phase-locked `LoopingSeekablePcm` stems (e.g., `courtyard_calm`, `lantern_percussion`, `combat_intense`, all sharing the same sample rate, length, and loop boundaries; ambience layers like `twilight_wind`, `pond_water`, `cicadas` run on their own independent loop lengths).
   - Given `intensity: f32` in `[0.0, 1.0]`, computes equal-power gains: `calm = cos(t * FRAC_PI_2)`, `combat = sin(t * FRAC_PI_2)` (constant perceived loudness — avoids the ~3 dB dip of `Crossfade`'s linear ramp), feeding each stem's `SmoothedGainSource`.
   - On **Spool** **Unweave** / **Reweave** or scrub:
     - **Paused / scrubbing**: keep `Music` and `Ambience` softly ducked/paused (de-clicked via ~5 ms fade) and silence one-shot `Sfx` voices. When the user lands on a frame `tick` (`sim_time = tick * fixed_dt`), seek every phase-locked BGM stem and ambience loop deterministically to `sim_time % loop_duration` via `LoopingSeekablePcm::try_seek` (instant, zero decoder overhead!).
     - **One-shot SFX during scrubbing**: do not replay past SFX backwards; either skip them silently or trigger an optional subtle tactile paper/loom detent cue on frame scrub (decide in [#29](https://github.com/naiiytom/saan/issues/29)).

---

## Risks, Trade-Offs & Recommendations for [#27](https://github.com/naiiytom/saan/issues/27) & [#29](https://github.com/naiiytom/saan/issues/29)

1. **Rhai state discipline vs full `Scope` freedom (#27)**:
   - *Trade-off*: Requiring scripts to store persistent data in a validated `state` `Map` (and disabling closures) adds a tiny bit of ceremony vs free top-level `let` variables, but completely eliminates `Scope::clone()` aliasing, `serde` lossy stringification of `Vec3`/`FnPtr`/`TimeStamp`, `iter_raw()` reverse-order bugs, and the current `run_ast_with_scope` leak.
   - *Recommendation*: Adopt `fn on_init(ctx, state)`, `fn on_tick(ctx, state)`, `fn on_event(ctx, state, ev)` (+ optional `fn on_reload(ctx, state)`) invoked with `CallFnOptions::new().eval_ast(false).rewind_scope(true)`, with `set_allow_anonymous_fn(false)`, `set_strict_variables(true)`, and explicit `Limits` identical in debug & release.
2. **Command buffer flush location (#27)**:
   - *Trade-off*: Flushing inside `ScriptingWeftSystem` is fewer moving parts; splitting `ScriptCommandFlushWeftSystem` keeps `saan_script` from owning **Pattern** hydration and makes **Tension** explicit.
   - *Recommendation*: Start with a single `ScriptCommand` enum returned from `ScriptCtx` and flushed after the entity loop (or as a dedicated flush **Weft** pass once `spawn_pattern` lands).
3. **PCM RAM footprint vs streaming for `LoopingSeekablePcm` (#29)**:
   - *Trade-off*: Decoding a 2-minute stereo 44.1 kHz BGM stem to `f32` PCM uses `2 * 44100 * 120 * 4 ≈ 42 MB` per stem (3 stems ≈ 127 MB). Acceptable for desktop indie vertical slice (`"Lanterns of the Woven Shrine"`), or store `i16` samples (halving RAM to ~21 MB/stem!) and convert to `f32` on iteration. If music grows much larger, switch `rodio` from `vorbis` (`lewton`) to `symphonia-vorbis` (working around `total_duration()` bug in `0.19.0`) and stream only the music stems.
4. **Stereo `ChannelVolume` downmix & per-frame `AudioCue` spam (#29)**:
   - Normalize mono downmix by `1.0 / channels` in a thin stereo panner wrapper so stereo SFX don't clip +6 dB, and stop emitting `AudioCue` every tick for continuous looping emitters — drive persistent loops from `AudioEmitter3D` diffing keyed by `EntityId`.
5. **Reconcile `rhai` version spec**: update `saan_script/Cargo.toml` comment/pinning or `Cargo.lock` so team docs match whether `1.20` or `1.27` is the canonical target, and decide deliberately on `default-features = false` vs `features = ["std", "sync", "serde", "internals"]`.

---

## Primary Sources Cited

### Rhai (`v1.20.0` & `v1.27.0`)
- [`rhai@v1.20.0/Cargo.toml`](https://github.com/rhaiscript/rhai/blob/v1.20.0/Cargo.toml) — `default`, `std`, `sync`, `serde`, `internals`, `unchecked`, `no_closure`, `no_time`, `ahash/compile-time-rng` features
- [`rhai@v1.27.0/Cargo.toml`](https://github.com/rhaiscript/rhai/blob/v1.27.0/Cargo.toml) — `compact_str`, `grain`, and `Cargo.lock`-resolved crate features
- [`rhai@v1.20.0/src/lib.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/lib.rs) — `Map = BTreeMap<Identifier, Dynamic>` (line 311), `Identifier = SmartString` (line 272), `Locked` (`RefCell`/`RwLock`, line 278)
- [`rhai@v1.20.0/src/types/scope.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/types/scope.rs) — `Scope` thread safety (lines 24–27), `Clone` (lines 93–112), `set_or_push` (lines 627–645), `set_value` panic on const (line 681), `clone_visible` (lines 856–877), `iter` vs `iter_raw` reverse order (lines 904–914)
- [`rhai@v1.20.0/src/types/dynamic.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/types/dynamic.rs) — `Dynamic::clone` shallow `Union::Shared` clone (lines 824–854), `flatten_clone` (lines 1706–1714)
- [`rhai@v1.20.0/src/types/fn_ptr.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/types/fn_ptr.rs) — `FnPtr` fields `environ` and `fn_def` (lines 23–29)
- [`rhai@v1.20.0/src/serde/serialize.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/serde/serialize.rs) & [`rhai@v1.27.0/src/serde/serialize.rs`](https://github.com/rhaiscript/rhai/blob/v1.27.0/src/serde/serialize.rs) — lossy `FnPtr`/`TimeStamp`/`Variant` serialization, `Shared` unwrapping, `Scope::serialize` over `iter_inner()`
- [`rhai@v1.20.0/src/serde/deserialize.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/serde/deserialize.rs) — `DynamicVisitor` and `Scope` deserialization
- [`rhai@v1.20.0/src/api/limits.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/api/limits.rs) — `default_limits` (debug vs release), `Limits`, and all `set_max_*` methods
- [`rhai@v1.20.0/src/api/events.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/api/events.rs) — `on_progress` signature and contract (lines 240–248)
- [`rhai@v1.20.0/src/api/options.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/api/options.rs) — `set_allow_anonymous_fn`, `set_strict_variables`, `set_fail_on_invalid_map_property`
- [`rhai@v1.20.0/src/api/call_fn.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/api/call_fn.rs) — `CallFnOptions` defaults (`eval_ast: true`, `rewind_scope: true`, lines 17–26, 244–253)
- [`rhai@v1.20.0/src/api/run.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/api/run.rs) — `run_ast_with_scope` (lines 122–143)
- [`rhai@v1.20.0/src/types/error.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/types/error.rs) — `ErrorTooManyOperations` (line 97), `ErrorTerminated` (line 107)
- [`rhai@v1.20.0/src/eval/stmt.rs`](https://github.com/rhaiscript/rhai/blob/v1.20.0/src/eval/stmt.rs) — `track_operation` call sites (lines 269, 314, 327, 583, 722)

### `rodio` (`v0.19.0`) & `cpal` (`v0.15.3`)
- [`rodio@v0.19.0/Cargo.toml`](https://github.com/RustAudio/rodio/blob/v0.19.0/Cargo.toml) — `vorbis = ["lewton"]`, `wav = ["hound"]`, `symphonia-vorbis`, `symphonia-wav`
- [`rodio@v0.19.0/src/stream.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/stream.rs) — `OutputStream` & `OutputStreamHandle` (`Weak<DynamicMixerController<f32>>`)
- [`cpal@v0.15.3/src/platform/mod.rs`](https://github.com/RustAudio/cpal/blob/v0.15.3/src/platform/mod.rs) — `Stream` wrapped in `NotSendSyncAcrossAllPlatforms` (lines 73, 736)
- [`rodio@v0.19.0/src/sink.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/sink.rs) — `Sink::append` chain (lines 122–159), `try_seek` (lines 231–247), `get_pos` (lines 330–332)
- [`rodio@v0.19.0/src/spatial_sink.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/spatial_sink.rs) — `SpatialSink` (`periodic_access(10ms)`, lines 71–74)
- [`rodio@v0.19.0/src/source/spatial.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/spatial.rs) — `Spatial::set_positions` formula & `debug_assert!` (lines 49–70)
- [`rodio@v0.19.0/src/dynamic_mixer.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/dynamic_mixer.rs) — `mixer`, `UniformSourceIterator`, `try_seek` `NotSupported`, returns `None` when empty
- [`rodio@v0.19.0/src/source/mod.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/mod.rs) — complete `Source` trait combinators (no `fade_out`/`linear_gain_ramp`; `low_pass`/`high_pass` marked *"Probably buggy"*)
- [`rodio@v0.19.0/src/source/channel_volume.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/channel_volume.rs) — unnormalized `saturating_add` downmix, `try_seek` stale sample
- [`rodio@v0.19.0/src/source/fadein.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/fadein.rs) & [`crossfade.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/crossfade.rs) & [`take.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/take.rs) — linear `FadeIn`, `Crossfade` overlap-only, `as_millis()` fadeout
- [`rodio@v0.19.0/src/source/pausable.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/pausable.rs) & [`stoppable.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/stoppable.rs) & [`periodic.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/periodic.rs)
- [`rodio@v0.19.0/src/source/buffered.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/buffered.rs) & [`repeat.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/repeat.rs) & [`mix.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/mix.rs) — unbounded chunk buffer & `try_seek` `NotSupported`
- [`rodio@v0.19.0/src/source/amplify.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/amplify.rs) & [`speed.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/speed.rs) & [`position.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/source/position.rs)
- [`rodio@v0.19.0/src/decoder/wav.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/decoder/wav.rs) — `WavDecoder::try_seek` & `.unwrap()` in `new`
- [`rodio@v0.19.0/src/decoder/vorbis.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/decoder/vorbis.rs) — `VorbisDecoder::try_seek` unconditionally returns `NotSupported` (`lewton#73`), `total_duration() == None`
- [`rodio@v0.19.0/src/decoder/symphonia.rs`](https://github.com/RustAudio/rodio/blob/v0.19.0/src/decoder/symphonia.rs) — `SeekMode::Accurate` seeking & `total_duration()` `(1f64 / frac)` bug (line 173)
