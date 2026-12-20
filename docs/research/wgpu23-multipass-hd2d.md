# Research: `wgpu` 23.0 Multi-Pass HDR, Sprite Texture Arrays, and `egui-wgpu` 0.30 Viewport Composition

- **Ticket**: [naiiytom/saan#18](https://github.com/naiiytom/saan/issues/18)
- **Parent Map**: [naiiytom/saan#17](https://github.com/naiiytom/saan/issues/17) (Saan 1.0 — The Tactile Living Loom)
- **Unblocks**: [#23](https://github.com/naiiytom/saan/issues/23) (Material, Sprite Atlas, and **Shaver** asset pipeline), [#24](https://github.com/naiiytom/saan/issues/24) (**Render Loom** pass graph and *"Paper, Bamboo & Lanternlight"* look contract)
- **Pinned Workspace Versions** (from `Cargo.lock`):
  - `wgpu` `23.0.1`, `wgpu-core` `23.0.1`, `wgpu-hal` `23.0.1`, `wgpu-types` `23.0.0`, `naga` `23.1.0`
  - `egui` `0.30.0`, `egui-wgpu` `0.30.0`, `egui-winit` `0.30.0`, `winit` `0.30.13`
  - Target platform: Windows desktop native (`wgpu::Backends::PRIMARY` — DX12 & Vulkan)

---

## Executive Summary & Recommendations

| Area | Decision for Saan 1.0 | Primary Reason |
|---|---|---|
| **HDR & Depth Targets** | Offscreen `Rgba16Float` color + `Depth32Float` (`RENDER_ATTACHMENT \| TEXTURE_BINDING`); optional `COPY_SRC` only if snapshots need it. | `Rgba16Float` is both renderable and linearly filterable in core WebGPU/`wgpu` 23.0 with **zero** extra `wgpu::Features`. |
| **Depth Read-Back for DOF** | Sample `Depth32Float` as `texture_depth_2d` using sampler-less `textureLoad` in post passes (no depth attachment bound). | Core WGSL forbids standard `sampler` on `texture_depth_2d`; `textureLoad` avoids copies and feature flags. |
| **HDR Bloom** | Progressive mip-chain downsample (13-tap + Karis average on mip 0→1) and 3×3 tent upsample via **render passes** on per-mip `TextureView`s (`RENDER_ATTACHMENT \| TEXTURE_BINDING`). | WebGPU/`wgpu` has no built-in `generate_mipmaps()`; fragment passes avoid `STORAGE_BINDING` format restrictions while delivering Jimenez (2014) firefly-free lantern bloom. |
| **Diorama Tilt Bokeh DOF** | Two-stage recommendation: half-res CoC + foreground-bleed guard feeding either **2-pass separable hexagonal/rhomboid bokeh** or **2-component Circular Separable Convolution (CSC) DOF** in half-res `Rgba16Float` MRTs. Prototype both before locking in [#24](https://github.com/naiiytom/saan/issues/24). | Avoids `O(r^2)` gather cost; stays within `Limits::default()` (`max_color_attachment_bytes_per_sample = 32` allows up to 4 × `Rgba16Float` MRTs). |
| **Filmic Tonemapping** | Default candidate: **Khronos PBR Neutral** or **AgX** (with subtle warm grade); compare against **ACES (Stephen Hill fit)** in the look-dev prototype. | Preserves handcrafted bamboo/paper albedos and prevents ACES hue-skew on bright yellow lanterns and blue shadows. |
| **Retiring Shader `kind` Branches** | **Bucketed `texture_2d_array<f32>`** (albedo `Rgba8UnormSrgb`, normal `Rgba8Unorm`, emissive `Rgba8UnormSrgb`) + material table storage/uniform buffer indexed by vertex/instance `material_index: u32`, paired with per-material `BindGroup`s for unique oversized textures. **Defer `binding_array`**. | Zero mipmap bleeding across sprites, hardware per-layer `ClampToEdge`, works under `Limits::default()` (`max_texture_array_layers = 256`, D3D12/Vk 1.4 = 2048), and avoids DX12 `FXC` vs `DXC` deployment and Tier-1 128-SRV traps. |
| **Editor Viewport Composition** | Render the **Render Loom** offscreen at `CentralPanel`'s **physical** pixel size into an `Rgba8UnormSrgb` LDR texture with `view_formats: &[Rgba8Unorm]`; register an `Rgba8Unorm` `TextureView` with `egui_wgpu::Renderer::register_native_texture` and swap on resize via `update_egui_texture_from_wgpu_texture`. Configure `saan_editor`'s swapchain as non-sRGB (`Bgra8Unorm` / `Rgba8Unorm`). | Zero duplicate render pipelines (`saan run` and `saan edit` share `GpuRenderer::encode_frame`), zero CPU readback stalls, exact picking/gizmo pixel alignment, zero `egui-wgpu` sRGB warning, and zero double-gamma risk. |

---

## Baseline Audit of Current Code

Exact gaps observed in the repository on `origin/main`:

- **`crates/saan_render/src/gpu.rs`**:
  - `InterlacedVertex` (`lines 12–21`) encodes material dispatch as `kind: f32` (`0.0` 3D mesh, `1.0` hero sheet, `2.0` procedural tree, `3.0` procedural lantern/particles, `4.0` ground shadow, `5.0` NDC HUD).
  - `create_depth_view` (`lines 1000–1020`) creates `Depth32Float` with `usage: wgpu::TextureUsages::RENDER_ATTACHMENT` only — it cannot be sampled by a DOF or soft-particle pass.
  - `GpuRenderer::new` (`lines 588–618`) requests `wgpu::Features::empty()` and `wgpu::Limits::default()`, selects an sRGB swapchain format (`.find(|f| f.is_srgb())`), and compiles `opaque_3d_pipeline` and `interlace_25d_pipeline` directly targeting `config.format` (`lines 920–964`). There is no offscreen HDR color target, bloom chain, DOF pass, or tonemap pass.
  - `interlace_25d_pipeline` (`lines 945–980`) enables `depth_write_enabled: true` alongside `wgpu::BlendState::ALPHA_BLENDING`. Hard alpha-cutout `Sprite25D` billboards (`discard`) need depth writes, but translucent particles, ground shadows, and health bars drawn in the same pipeline corrupt depth ordering behind them.
  - `sheet_texture` (`lines 653–688`) uploads one `64×24` `Rgba8UnormSrgb` flipbook with `mip_level_count: 1` and `FilterMode::Nearest` + `AddressMode::ClampToEdge`.
  - `encode_frame` (`lines 1089–1105`) calls `device.create_buffer_init` for every mesh and sprite vertex buffer each frame instead of retaining GPU geometry buffers.
  - Uses `wgpu` 23.0 API names (`wgpu::ImageCopyTexture`, `wgpu::ImageDataLayout`, flat `InstanceDescriptor`). Do **not** mix in `wgpu` 24+ names (`TexelCopyTextureInfo`, `BackendOptions`) unless upgrading the workspace.
- **`crates/saan_render/src/shaders.rs`**:
  - `HD2D_INTERLACE_WGSL` (`lines 9–236`) mixes shadow rendering, 3D meshes, hardcoded procedural `Sprite25D` branches (`lines 108–166`), fake inline bloom (`if (luma > 0.85)`, `lines 212–215`), fake inline DOF (`mix(lit, fog_color, coc * 0.55)`, `lines 226–232`), and NDC Inspector HUD (`lines 60, 75, 88`).
- **`crates/saan_editor/src/lib.rs`**:
  - Constructs `egui_wgpu::Renderer::new(&gpu.device, gpu.config.format, None, 1, false)` (`lines 570–576`), passing the sRGB swapchain format that causes `egui-wgpu` to emit its linear-framebuffer preference warning.
  - In `RedrawRequested` (`lines 698–737`), calls `gpu.encode_frame(&frame, &mut encoder, &view, ...)` to render full-window directly into the swapchain, then overlays `egui` with `LoadOp::Load`. Side/top/bottom panels obscure parts of the scene while `CentralPanel` (`lines 1047–1186`) projects ray picking and the 3-axis gizmo against `viewport_rect`, causing pixel misalignment between UI overlays and the 3D scene.
  - `WindowEvent::Resized` (`lines 596–600`) calls `gpu.resize(...)` without updating `CameraRig::aspect_ratio` (unlike `saan_render/src/window.rs:288–293`).

---

## 1. Multi-Pass Offscreen HDR Rendering in `wgpu` 23.0 & WGSL

### 1.1 Color & Depth Formats, Feature Flags, and Usage Flags

Under the W3C WebGPU specification ([WebGPU §Texture Format Capabilities](https://www.w3.org/TR/webgpu/)) and `wgpu` 23.0.1 ([`wgpu::TextureFormat`](https://docs.rs/wgpu/23.0.1/wgpu/enum.TextureFormat.html), [`wgpu::Features`](https://docs.rs/wgpu/23.0.1/wgpu/struct.Features.html)):

| Format | Core Render Attachment | Core Linear Filterable | Core `STORAGE_BINDING` | Required Feature Flag | Notes for Saan 1.0 |
|---|---|---|---|---|---|
| `Rgba16Float` | Yes (blendable) | Yes | Write-only (no read-write in core without tier/adapter feature) | **None** | **Recommended** for HDR scene color, bloom mip chain, and half-res DOF intermediates (8 bytes/sample). |
| `Rg11b10Ufloat` | No (core) | Yes | No | `Features::RG11B10UFLOAT_RENDERABLE` | Half the bandwidth (4 bytes/sample) and no alpha channel. Cannot carry CoC or premultiplied alpha in `.a`; skip unless profiling proves bandwidth-bound. |
| `Rgba32Float` | Yes | No (core) | Yes (write-only) | `Features::FLOAT32_FILTERABLE` (for linear filtering) | Overkill for diorama HDR (16 bytes/sample); halves MRT headroom under default limits. |
| `Depth32Float` | Yes (depth) | No (comparison only) | **No** | **None** | Already `GpuRenderer::DEPTH_FORMAT`. Supports `RENDER_ATTACHMENT \| TEXTURE_BINDING` (and `COPY_SRC` if needed). |

Key `wgpu` 23.0.1 limits ([`wgpu::Limits`](https://docs.rs/wgpu/23.0.1/wgpu/struct.Limits.html)):
- `Limits::default()` sets `max_color_attachments = 8` and `max_color_attachment_bytes_per_sample = 32`. Because `Rgba16Float` is 8 bytes/sample, a single pass can bind up to **4 simultaneous `Rgba16Float` MRTs** (e.g., for separable complex bokeh DOF) without raising device limits.
- `TextureUsages` required per target ([WebGPU §GPUTextureUsage](https://www.w3.org/TR/webgpu/)):
  - **Scene HDR Color** (`Rgba16Float`): `RENDER_ATTACHMENT | TEXTURE_BINDING` (add `COPY_SRC` only if **Spool** / debug capture reads frames back).
  - **Scene Depth** (`Depth32Float`): `RENDER_ATTACHMENT | TEXTURE_BINDING`. Add `COPY_SRC` only if copying depth to another texture/buffer.
  - **Bloom Mip-Chain** (`Rgba16Float`, `mip_level_count: 5..6`): `RENDER_ATTACHMENT | TEXTURE_BINDING`.
  - **Half-Res DOF Ping-Pong / MRT** (`Rgba16Float`): `RENDER_ATTACHMENT | TEXTURE_BINDING`.
  - **Viewport LDR Output** (for `saan_editor` or final capture, `Rgba8UnormSrgb`): `RENDER_ATTACHMENT | TEXTURE_BINDING`.

### 1.2 Reading Depth Safely (Read-Only Depth & `copy_texture_to_texture` Rules)

1. **Separate post-process pass (recommended for DOF/bloom)**:
   - Opaque 3D and alpha-cutout `Sprite25D` passes write depth (`StoreOp::Store`).
   - Subsequent fullscreen post-process passes (`DOF`, `Fog`, `Tonemap`) have `depth_stencil_attachment: None` and bind the `Depth32Float` `TextureView` as a regular `TEXTURE_BINDING` (`TextureSampleType::Depth`). No copy is needed.
2. **Simultaneous depth-test + depth-sample (e.g., soft translucent particles fading against 3D geometry)**:
   - In WebGPU, a pass can attach the depth texture as read-only (`depthReadOnly: true` in the WebGPU spec, [WebGPU §GPURenderPassDepthStencilAttachment](https://www.w3.org/TR/webgpu/)) while simultaneously binding it as `TEXTURE_BINDING` in the shader — provided the pipeline has `depth_write_enabled: false`.
   - In `wgpu` 23.0.1, `RenderPassDepthStencilAttachment` exposes `depth_ops: Option<Operations<f32>>` (with `depth_ops: None` denoting read-only depth access; note that read-only depth testing requires `depth_write_enabled: false` in `DepthStencilState`). Verify exact validation behavior in `wgpu` 23.0.1 before relying on simultaneous read-only depth test + sample in the translucent pass; if a backend quirk surfaces, fall back to a dedicated `COPY_SRC -> COPY_DST` depth copy.
3. **Depth copy caveat**:
   - Per the [WebGPU `copyTextureToTexture` validation rules](https://www.w3.org/TR/webgpu/), depth-or-stencil formats require **copy-compatible identical formats**, `sample_count == 1`, and **cannot** specify `aspect: TextureAspect::DepthOnly` — `aspect` must be `TextureAspect::All`. (`DepthOnly` is valid only for `copyTextureToBuffer` / `copyBufferToTexture`.)
4. **WGSL depth sampling rules** ([W3C WGSL Specification](https://www.w3.org/TR/WGSL/)):
   - `texture_depth_2d` **cannot** be sampled with a regular `sampler` using `textureSample` or `textureSampleLevel`.
   - Use **`sampler_comparison`** with `textureSampleCompare` / `textureSampleCompareLevel` for hardware PCF shadow maps (as `HD2D_INTERLACE_WGSL` already does at lines 178–181).
   - For raw depth reconstruction (CoC for **Diorama Tilt** DOF, linearizing view-space depth), use **sampler-less `textureLoad(scene_depth, vec2<u32>(pixel_coord), 0)`**, which returns a scalar `f32` directly and requires no uniform control flow.

### 1.3 Mip-Chain HDR Bloom (Downsample + Tent Upsample)

WebGPU and `wgpu` 23.0 provide **no** built-in mipmap generation API. Following Jorge Jimenez's *"Next Generation Post Processing in Call of Duty: Advanced Warfare"* ([SIGGRAPH 2014 Advances in Real-Time Rendering](https://www.iryoku.com/)), build bloom with fragment render passes operating on single-mip `TextureView`s (`TextureViewDescriptor { base_mip_level: i, mip_level_count: Some(1), .. }`):

1. **Allocate one `Rgba16Float` bloom texture** at half viewport resolution (`w/2 × h/2`), with `mip_level_count` = 5 or 6 (clamped to `1..=max_mip_levels`).
2. **Progressive Downsample (`mip 0` from scene HDR, then `mip i-1 -> mip i`)**:
   - Use Jimenez's **13-tap overlapping filter** (5 bilinear 4-texel clusters) covering 36 source texels to avoid box-filter aliasing and pulsing during camera motion.
   - Apply a **Karis average** (`weight = 1.0 / (1.0 + luma)`) specifically on the **first downsample (`scene HDR -> mip 0`)** so sub-pixel specular glints and tiny lantern embers do not flicker ("fireflies").
   - Optionally apply a soft-knee threshold on the first pass only so paper/bamboo surfaces under neutral sunlight stay unbloomed while lantern emissives (`> 1.0` linear) bloom warmly.
3. **Progressive Upsample (`mip N-1 -> ... -> mip 0`)**:
   - Sample `mip i` with a **9-tap 3×3 tent filter** (weights `[1,2,1; 2,4,2; 1,2,1] / 16`) using a `Linear` + `ClampToEdge` sampler.
   - Render into `mip i-1` with `LoadOp::Load` and **additive blending** (`src: One, dst: One, op: Add`), scaled by a small per-mip scatter weight / filter radius uniform.
   - Composite `mip 0` into scene HDR (or mix via `bloom_strength`, e.g., `0.04–0.12`) right before tonemapping.
4. **Why render passes instead of compute?**
   - Fragment passes use `RENDER_ATTACHMENT | TEXTURE_BINDING` (core WebGPU) and free hardware bilinear filtering + additive blend units.
   - Compute shaders would need `STORAGE_BINDING` on `Rgba16Float` (write-only in core; read-write requires adapter-specific features) and manual blend/load logic. Note: `wgpu` 23.0 release notes also call out faster render pass recording relative to compute pass recording ([`gfx-rs/wgpu` v23.0.0](https://github.com/gfx-rs/wgpu/releases/tag/v23.0.0)).

### 1.4 Separable Bokeh DOF for **Diorama Tilt**

Real-time **Diorama Tilt** needs clean miniature-tilt blur without haloing sharp foreground silhouettes or turning bright shrine lanterns into mushy squares:

| Approach | Passes / Targets | Visual Character | Risks & Trade-Offs |
|---|---|---|---|
| **Separable Gaussian / Tent Tilt-Shift** | 2 passes (H, V) in half-res `Rgba16Float` | Soft dreamy falloff; no crisp bokeh discs | Cheapest, but loses circular lantern highlights. |
| **Separable Hexagonal / Rhomboid Bokeh** (Barré-Brisebois / White) | 2–3 passes (vertical + 2 diagonal 1D directions into MRTs, min/add combine) | Crisp polygonal lantern bokeh with soft miniature edges | Small directional seams if diagonal offsets don't match aspect ratio; needs careful foreground CoC masking. |
| **Circular Separable Convolution (CSC) DOF** (Olli Niemitalo math; Kleber Garcia, [SIGGRAPH 2017](https://www.gdcvault.com/)) | 2 passes (H, V) in half-res `Rgba16Float` **MRTs** (complex real + imag pairs per harmonic component: 2 components = 4 × `Rgba16Float`, or RGB split into 2×2 MRTs) | True circular photographic bokeh discs; scales linearly (`O(r)`) with radius | Uses 16–32 bytes/sample MRT budget (maxes `Limits::default()` 32-byte cap at 4 × `Rgba16Float`); mild ringing with only 1–2 complex components; requires splitting near-field and far-field layers to avoid foreground halo bleed. |

**Recommendation for Saan 1.0**:
- Compute a half-res **Circle of Confusion (CoC)** buffer from linearized `textureLoad(scene_depth, ...)` combined with the **Diorama Tilt** screen-space focal band (tilt-shift band modulated by depth difference from `focus_distance` so characters standing on the focal plane stay razor sharp from head to toe!).
- Prototype **Hexagonal/Rhomboid separable** vs **2-component CSC DOF** inside the [#24](https://github.com/naiiytom/saan/issues/24) visual prototype ticket before locking the final pass count. Note `wgpu` 23.0's `max_color_attachment_bytes_per_sample = 32` fits 4 × `Rgba16Float` (4 × 8 = 32 bytes) **exactly** under `Limits::default()`.

### 1.5 Filmic Tonemapping & sRGB Swapchain Handling

Three primary-source operators compared for *"Paper, Bamboo & Lanternlight"*:

| Tonemapper | Primary Source | Highlight / Hue Behavior | Cost & Fit for Saan 1.0 |
|---|---|---|---|
| **Khronos PBR Neutral** | [`KhronosGroup/ToneMapping` — `pbrNeutral.glsl`](https://github.com/KhronosGroup/ToneMapping/blob/main/PBR_Neutral/pbrNeutral.glsl) & [README](https://github.com/KhronosGroup/ToneMapping/blob/main/PBR_Neutral/README.md) | 1:1 hue/saturation preservation below `startCompression = 0.8 - 0.04` (`0.76`); smooth roll-off and `desaturation = 0.15` above `0.76`. | ~10 ALU ops; zero LUT. **Strongest baseline** for preserving exact pixel-art and `.vox` palette colors. |
| **AgX** | [`sobotka/AgX`](https://github.com/sobotka/AgX) (Troy Sobotka; Blender 4.0 default view transform) | Inset/outset gamut matrices + sigmoid curve; desaturates intense highlights cleanly toward white without harsh clipping or garish hue twists; supports subtle Punch/Look contrast. | Small matrix + polynomial fit (or 1D/3D LUT). **Strongest cinematic option** for warm glowing lanternlight over deep twilight shadows. |
| **ACES Fitted (Stephen Hill)** | [`TheRealMJP/BakingLab` — `ACES.hlsl`](https://github.com/TheRealMJP/BakingLab) | High contrast filmic S-curve; characteristic hue skew (bright yellows shift orange/white, saturated blues shift toward magenta/purple). | Two 3×3 matrices + rational polynomial. Often **too contrasty / hue-shifting** for handcrafted bamboo/paper tones unless graded back. |

**sRGB output invariant**:
- Keep all lighting, shadow accumulation, bloom, DOF, fog, and tonemapping strictly in **linear HDR** (`Rgba16Float`).
- Write the tonemapped **linear `[0, 1]`** result to an **sRGB-aware render target** (`Bgra8UnormSrgb` / `Rgba8UnormSrgb`), letting GPU hardware apply linear→sRGB encoding **exactly once**. Never call `pow(c, 1.0/2.2)` inside a shader targeting an `*_srgb` format.
- Expose the tonemapper choice as a uniform toggle during the [#24](https://github.com/naiiytom/saan/issues/24) look-dev pass (defaulting to Khronos PBR Neutral vs AgX), optionally followed by a tiny `32³` color-grading LUT or lift/gamma/gain controls.

---

## 2. Retiring Hardcoded Shader `kind` Branches for `Sprite25D`

### 2.1 Comparison of Material/Texture Strategies

| Strategy | Draw-Call Batching | Mixed Dimensions | Mipmap Isolation | `wgpu` Features Needed | DX12 / Vulkan Caveats |
|---|---|---|---|---|---|
| **`texture_2d_array<f32>`** (bucketed by dimensions, e.g., `64×64`, `128×128`) | **Excellent** (1 draw per bucket; layer index in vertex/instance data) | No — all layers in one array share size & format | **Complete** (hardware clamps per layer; independent mip chains) | **None** (core WebGPU) | `Limits::default()` guarantees **256 layers**; D3D12 & Vulkan 1.4 guarantee **2048**. |
| **Packed 2D Texture Atlas** | **Excellent** (1 draw per atlas) | Yes (tightly packed UVs) | **Poor** — bleeds across neighbors; needs padding, edge extrusion & `maxLod` cap | **None** (core WebGPU) | `ClampToEdge` only clamps the outer atlas border, never sub-rects; cannot hardware-repeat tiled UVs. |
| **Per-Material `BindGroup`** | Moderate (1 draw/bind switch per material) | Yes (native per-asset size) | **Complete** | **None** (core WebGPU) | Simple & flexible for unique large textures (terrain, sky, hero portrait sheets, bespoke 3D props). |
| **`binding_array<texture_2d<f32>>`** (bindless) | Maximum (1 draw for heterogeneous textures) | Yes | **Complete** | `TEXTURE_BINDING_ARRAY` (+ usually `SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING` & `PARTIALLY_BOUND_BINDING_ARRAY`) | Native-only; DX12 FXC/DXC & Tier-1 pitfalls; strict WGSL uniformity rules (see §2.3). |

### 2.2 Windows DX12 / Vulkan Resource Limits

| Limit | `wgpu` 23.0 `Limits::default()` | Direct3D 12 Requirement | Vulkan Guaranteed Min |
|---|---|---|---|
| Max 2D texture width/height | `8,192` | `16,384` (`D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION`) | `4,096` (Vk 1.0) / `8,192` (Vk 1.4) |
| Max 2D texture array layers | **`256`** | **`2,048`** (`D3D12_REQ_TEXTURE2D_ARRAY_AXIS_DIMENSION`) | `256` (Vk 1.0) / **`2,048`** (Vk 1.4) |
| Max sampled textures / stage (non-array) | `16` | Tier 1: **`128`** SRVs/stage; Tier 2/3: full heap (`1,000,000+`) | `16` (Vk 1.0) / `200` (Roadmap) |
| Max samplers / stage | `16` | Tier 1: `16`; Tier 2/3: `2,048` | — |
| Max color attachment bytes / sample | `32` | — | — |

Primary sources: [`wgpu::Limits`](https://docs.rs/wgpu/23.0.1/wgpu/struct.Limits.html), Microsoft Learn [D3D12 Constants (`d3d12.h`)](https://learn.microsoft.com/en-us/windows/win32/direct3d12/constants) & [Hardware Tiers](https://learn.microsoft.com/en-us/windows/win32/direct3d12/hardware-support), Vulkan Spec [`VkPhysicalDeviceLimits`](https://docs.vulkan.org/spec/latest/chapters/limits.html).

*(Note: Raising `required_limits.max_texture_array_layers` to `adapter.limits().max_texture_array_layers.min(2048)` gives Saan up to 2,048 sprite layers per bucket on Windows DX12 / modern Vulkan while keeping a clean 256-layer fallback.)*

### 2.3 `binding_array` Caveats on Windows DX12 & Vulkan (`wgpu` 23.0.1 / `naga` 23.1)

1. **Native-only extensions**: `TEXTURE_BINDING_ARRAY`, `SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING`, and `PARTIALLY_BOUND_BINDING_ARRAY` are `wgpu` native extensions, not core WebGPU ([`wgpu::Features`](https://docs.rs/wgpu/23.0.1/wgpu/struct.Features.html)). On Vulkan they map to `VkPhysicalDeviceVulkan12Features` (`shaderSampledImageArrayNonUniformIndexing`, `descriptorBindingPartiallyBound`, `runtimeDescriptorArray`; [Vulkan Spec](https://docs.vulkan.org/spec/latest/chapters/features.html)).
2. **D3D12 Resource Binding Tiers**: Under Tier 1, SRVs are capped at **128 per shader stage** and every descriptor table slot must be populated (no sparse unbound holes unless filled with null descriptors). Only Tier 2/3 unlock full-heap SRV indexing ([Microsoft Learn — Hardware Tiers](https://learn.microsoft.com/en-us/windows/win32/direct3d12/hardware-support)).
3. **DX12 `FXC` vs `DXC` and `NonUniformResourceIndex`**:
   - Microsoft introduced `NonUniformResourceIndex` in **HLSL Shader Model 5.1** (D3D12 baseline) — omitting it for divergent per-pixel/per-instance descriptor array indices causes **undefined behavior, corruption, or driver crashes** ([Microsoft Learn — Resource binding in HLSL](https://learn.microsoft.com/en-us/windows/win32/direct3d12/resource-binding-in-hlsl)). Note: standard `Texture2DArray` (`texture_2d_array<f32>`) does **not** require `NonUniformResourceIndex` for varying layer indices!
   - In `wgpu` 23.0.1, `InstanceDescriptor` defaults to `Dx12Compiler::Fxc` (flat field on `wgpu 23.0.1`'s `InstanceDescriptor`, later nested under `backend_options` in `wgpu` 24+). Advanced descriptor-indexing / SM 6.x workloads increasingly require `Dx12Compiler::Dxc`, which forces shipping `dxcompiler.dll` + `dxil.dll` (or enabling `static-dxc`).
4. **WGSL derivative uniformity**:
   - Calling `textureSample` inside **non-uniform control flow** (e.g., branching on `in.material_id`, or varying a binding index per fragment) violates WGSL static uniformity analysis ([W3C WGSL Specification](https://www.w3.org/TR/WGSL/)).
   - With `texture_2d_array<f32>`, you **remove the branches entirely** and call `textureSample(albedo_array, pixel_sampler, uv, layer)` unconditionally — keeping control flow uniform! (If sampling inside a divergent branch is ever required, use `textureSampleLevel` with explicit LOD.)
5. **Tracking complexity**: `wgpu` has had ongoing bindless tracking issues across DX12/Vulkan/Metal (e.g., `gfx-rs/wgpu#3637` bindless tracking and `#2857` large binding-array heap/memory limits). For Saan 1.0's diorama scale (tens to a few hundred unique sprite sheets and voxel materials), `binding_array` adds driver/compiler surface area without clear payoff.

### 2.4 Normal Maps, Emissive Masks, and Pixel-Art Mipmap/Bleeding Rules

1. **Color-space encoding per map type** (per [glTF 2.0 Specification](https://registry.khronos.org/glTF/specs/2.0/glTF-2.0.html)):
   - **Albedo (`baseColorTexture`)**: `TextureFormat::Rgba8UnormSrgb` — hardware decodes sRGB→linear on sample. Alpha holds cutout coverage (`discard` threshold ~`0.5`).
   - **Normal map (`normalTexture`)**: **strictly `TextureFormat::Rgba8Unorm` (linear)** — tangent-space `(x, y, z)` packed into `[0, 1]` must **never** undergo sRGB decoding, which bends vectors and flattens lighting. On `Sprite25D` billboards, reconstruct the tangent basis from the billboard's camera-facing right/up/normal vectors (and flip `tangent.x` when mirroring a sprite horizontally!).
   - **Emissive mask / color (`emissiveTexture`)**: `Rgba8UnormSrgb` for RGB emissive colors (multiplied by a per-material linear HDR `emissive_strength: f32`, e.g., `2.0–6.0` for shrine lanterns so they drive mip-chain bloom cleanly), or `R8Unorm` / `Rgba8Unorm` if storing a single linear mask that tints from albedo.
2. **Preventing mipmap & edge bleeding on pixel-art `Sprite25D` billboards**:
   - **Use `texture_2d_array<f32>` over packed atlases whenever sprite frame dimensions match** (e.g., Aseprite sheets sliced into uniform cell layers): each array layer has an isolated mip chain and per-layer `AddressMode::ClampToEdge`, making inter-sprite bleeding mathematically impossible.
   - **If packing variable-sized sprites into a 2D atlas**: add **2–4 px border gutters**, **extrude** outer edge pixels into the gutter, and cap `SamplerDescriptor::lod_max_clamp` (or disable mipmaps) before the gutter collapses into a `1×1` mip.
   - **Alpha-color dilation (bleed fix)**: Transparent pixels stored as `(0, 0, 0, 0)` bleed dark gray/black fringes under linear filtering or mip downsampling. Have `saan_asset`'s **Shavers** dilate neighboring opaque RGB values outward into `alpha == 0` pixels (preserving `alpha = 0`), or store premultiplied alpha.
   - **Crisp pixel-art sampling**: Use `mag_filter: FilterMode::Nearest` and `address_mode_u/v: ClampToEdge`. For minification under **Diorama Tilt** pitch/zoom, test `min_filter: Nearest` (maximally crisp, can shimmer slightly while panning) vs `Linear` / shader-based pixel-art AA with `lod_max_clamp` and `mipmap_filter: Nearest` in the [#24](https://github.com/naiiytom/saan/issues/24) prototype.
   - **Split cutout vs translucent pipelines**: Retire the mixed `interlace_25d_pipeline` depth behavior (`gpu.rs:972`) by splitting into:
     - `CutoutSprite25DPipeline` (`alpha < 0.5 => discard`, `depth_write_enabled: true`, `BlendState::REPLACE`) — casts shadows and participates accurately in depth/DOF.
     - `Translucent25DPipeline` (soft ground contact shadows, spirit wisps, embers, floating world-space health bars; `depth_write_enabled: false`, `ALPHA_BLENDING` or additive for glow).
   - **Move the Inspector HUD out of `HD2D_INTERLACE_WGSL`**: Render HUD/diegetic UI in a final screen-space pass **after** tonemapping so text/bars stay crisp and unblurred by DOF or bloom.

### 2.5 Concrete Architecture Recommendation for `#23`

- Replace `InterlacedVertex.kind: f32` with a `material_id: u32` (plus optional `layer_index: u32`, or stored in a GPU `MaterialParams` uniform/storage buffer indexed by `material_id`).
- Store Aseprite/PNG sprite sheets in a small set of size-bucketed `texture_2d_array<f32>` triplets `(albedo_srgb, normal_unorm, emissive_srgb)` sharing identical `(width, height, layer_count)` per bucket — providing a `1×1` flat neutral fallback layer (`(0.5, 0.5, 1.0, 1.0)` normal, `(0, 0, 0, 1)` emissive) so sprites without custom normal/emissive maps need zero shader branches.
- Reserve per-material `BindGroup`s for unique oversized textures (terrain maps, skyboxes, bespoke glTF textures).
- Retain GPU vertex/index buffers inside `saan_render` keyed by **Shaver** asset handle instead of calling `create_buffer_init` every frame.

---

## 3. Clean Viewport Composition Inside `saan_editor` (`egui` 0.30 / `egui-wgpu` 0.30)

### 3.1 Comparison of Composition Strategies

| Strategy | Duplicate Pipelines? | CPU Readback Stall? | Picking / Gizmo Alignment | Resize & Clipping | Verdict |
|---|---|---|---|---|---|
| **Offscreen LDR texture + `register_native_texture` / `update_egui_texture_from_wgpu_texture`** | **No** — reuses `GpuRenderer::encode_frame` directly | **No** — GPU-only `TextureView` bind group | **Exact** — viewport aspect & NDC match `CentralPanel`'s rect | Cleanly clipped & laid out as an `egui::Image`; resize only when physical px change | **Recommended** |
| **`egui_wgpu::Callback` (`CallbackTrait` + `PaintCallback`)** | **No**, if rendering directly into egui's pass — **but** multi-pass HDR/bloom/DOF cannot run *inside* egui's already-open `RenderPass`! | No | Exact (uses `PaintCallbackInfo::viewport`) | Complex lifetime handling (`RenderPass<'static>` / `forget_lifetime`, `CallbackResources`), awkward multi-pass scheduling | Poor fit for multi-pass HDR **Render Loom** (better suited to simple single-pass overlays/3D gizmos) |
| **Full-window background pass + `LoadOp::Load` (current `saan_editor`)** | No | No | **Broken** — side/top/bottom panels shift `CentralPanel` relative to full-window NDC | Wastes GPU shading pixels hidden behind docked panels | **Retire** |

Primary sources: [`egui_wgpu::Renderer`](https://docs.rs/egui-wgpu/0.30.0/egui_wgpu/struct.Renderer.html), [`egui_wgpu::Callback`](https://docs.rs/egui-wgpu/0.30.0/egui_wgpu/struct.Callback.html).

### 3.2 Exact `egui-wgpu` 0.30.0 API & Lifecycle Pattern

In `egui-wgpu` `0.30.0`:
- `Renderer::register_native_texture(&mut self, device: &Device, texture: &TextureView, texture_filter: FilterMode) -> egui::TextureId` builds a `wgpu::BindGroup` around an existing `TextureView` using `egui`'s internal `texture_bind_group_layout` (or `register_native_texture_with_sampler_options` for full `SamplerDescriptor` control).
- `Renderer::update_egui_texture_from_wgpu_texture(&mut self, device: &Device, texture: &TextureView, texture_filter: FilterMode, id: egui::TextureId)` re-binds an **existing** `TextureId` to a newly allocated `TextureView` (e.g., after a panel resize) without allocating a new `TextureId` or touching the CPU.
- `Renderer::free_texture(&mut self, id: &egui::TextureId)` releases the cached bind group on teardown.

**Recommended per-frame execution (single `CommandEncoder`, zero stalls)**:
1. Run `egui_ctx.run(...)`: reserve `CentralPanel` (`Frame::none()`), compute `viewport_rect`, draw `ui.image((viewport_tex_id, viewport_rect.size()))`, then draw selection circles, tile brush footprint, and 3-axis move gizmo via `ui.painter_at(viewport_rect)` on top.
2. Convert `viewport_rect` to **physical pixels** using `full_output.pixels_per_point` (consistent with `ctx.tessellate(..., full_output.pixels_per_point)` at `saan_editor/src/lib.rs:696`; avoid mixing `win.scale_factor()` when egui zoom overrides it!).
3. If `(phys_w, phys_h)` changed (and both `> 0`), reallocate the **Render Loom**'s viewport-sized targets (`Rgba16Float` HDR, `Depth32Float`, bloom mip chain, DOF half-res targets, `Rgba8UnormSrgb` LDR output) and call `egui_renderer.update_egui_texture_from_wgpu_texture(&gpu.device, &ldr_egui_view, FilterMode::Linear, viewport_tex_id)`. Also update `CameraRig::aspect_ratio = phys_w as f32 / phys_h as f32`.
   - *Tip*: Wait for `pointer.any_down()` release or debounce tiny drags if resizing causes hitching during live sash dragging, or rely on immediate reallocation capped at one resize per frame.
4. Create **one** `wgpu::CommandEncoder`:
   - `gpu.encode_frame(&frame, &mut encoder, &ldr_render_view, elapsed)` (runs Shadow → Opaque3D → Cutout/Translucent 2.5D → Bloom → DOF → Tonemap into the offscreen LDR texture).
   - `egui_renderer.update_buffers(...)` and `egui_renderer.render(...)` into the swapchain view (now `LoadOp::Clear` is fine — no wasted full-window 3D render underneath!). `wgpu` tracks the transition of the viewport texture from `RENDER_ATTACHMENT` to `TEXTURE_BINDING` automatically between the two render passes.
5. `gpu.queue.submit(std::iter::once(encoder.finish())); output.present();` — zero `map_async`, zero `device.poll`, zero duplicate pipelines between `saan run` and `saan edit`.

### 3.3 Critical sRGB / Double-Gamma Pitfall in `egui-wgpu` 0.30.0

`egui-wgpu` inspects `output_color_format.is_srgb()` when building its pipeline ([`emilk/egui` `crates/egui-wgpu/src`](https://github.com/emilk/egui/tree/0.30.0/crates/egui-wgpu/src)):
- When targeting an **sRGB** swapchain (`Bgra8UnormSrgb` / `Rgba8UnormSrgb`), `egui-wgpu` logs `"Detected a linear (sRGBA aware) framebuffer ... egui prefers Rgba8Unorm or Bgra8Unorm"` and switches to `fs_main_linear_framebuffer`.
- When targeting a **non-sRGB** swapchain (`Bgra8Unorm` / `Rgba8Unorm`), `egui-wgpu` uses `fs_main_gamma_framebuffer` (its preferred gamma-space blending path for crisp UI text) and expects `register_native_texture` inputs to use **`Rgba8Unorm`** ([`Renderer::register_native_texture`](https://docs.rs/egui-wgpu/0.30.0/egui_wgpu/struct.Renderer.html)) so sampled bytes already hold sRGB-encoded values without hardware sRGB→linear decode.

**Clean, zero-duplication contract for both `saan run` and `saan edit`**:
- Keep `saan_render`'s final tonemap pass identical in both binaries: output **linear `[0, 1]`** into an sRGB render target (`config.format` in `saan run`, offscreen `Rgba8UnormSrgb` LDR texture in `saan edit`).
- In `saan edit`:
  - Configure `saan_editor`'s swapchain as **non-sRGB** (`Bgra8Unorm` or `Rgba8Unorm`).
  - Create the offscreen LDR viewport texture with:
    - `format: wgpu::TextureFormat::Rgba8UnormSrgb`
    - `view_formats: &[wgpu::TextureFormat::Rgba8Unorm]`
    - `usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING`
  - Create **two `TextureView`s** of that same texture:
    1. `ldr_render_view` (`format: Rgba8UnormSrgb`) — target for `GpuRenderer::encode_frame` (hardware encodes linear→sRGB once).
    2. `ldr_egui_view` (`format: Rgba8Unorm`) — passed to `egui_renderer.register_native_texture` (`egui`'s `fs_main_gamma_framebuffer` reads the sRGB bytes straight through and writes them to the non-sRGB swapchain without double-gamma!).
- **Verification check**: Add a visual check comparing a known linear mid-gray (`0.18` linear → `~0.46` sRGB, i.e., `#767676`) in both `saan run` and `saan edit` during the [#24](https://github.com/naiiytom/saan/issues/24) / editor milestone to confirm exact 1:1 gamma parity on DX12 and Vulkan.

---

## Risks & Open Questions for Downstream Tickets

1. **For [#23](https://github.com/naiiytom/saan/issues/23) (Material & Shaver Pipeline)**:
   - How should `saan_asset` bucket variable-sized Aseprite sheets (fixed power-of-two array buckets like `64×64` / `128×128` vs one array per character/archetype + per-material `BindGroup` fallback)?
   - Should normal/emissive maps be packed as separate `texture_2d_array` textures sharing `layer_index`, and should alpha-RGB dilation run automatically inside `saan_asset`'s **Shaver**?
   - Decide retained GPU buffer lifetime & hot-reload invalidation contract (replace the per-frame `create_buffer_init` in `saan_render/src/gpu.rs:1089–1105`).
2. **For [#24](https://github.com/naiiytom/saan/issues/24) (Render Loom DAG & Look Contract)**:
   - Side-by-side prototype comparison: **Hexagonal separable** vs **2-component CSC DOF** for **Diorama Tilt** lantern bokeh, and **Khronos PBR Neutral** vs **AgX** vs **ACES** for *"Paper, Bamboo & Lanternlight"*.
   - Confirm read-only depth testing validation behavior on `wgpu` 23.0.1 for the translucent water/particle pass (vs keeping a depth copy).
   - Verify exact `saan run` ↔ `saan edit` mid-gray parity under the dual-view `Rgba8UnormSrgb` / `Rgba8Unorm` contract on Windows DX12 and Vulkan.
3. **Future `wgpu` 24+ upgrade note**:
   - Upgrading beyond `wgpu` 23.0 will rename `ImageCopyTexture`/`ImageDataLayout` → `TexelCopyTextureInfo`/`TexelCopyBufferLayout` and nest `dx12_shader_compiler` inside `InstanceDescriptor::backend_options`. Keep all GPU calls cleanly inside `saan_render`.

---

## Primary Sources

1. W3C **WebGPU Specification** (texture format capabilities, `GPUTextureUsage`, `depthReadOnly`, `copyTextureToTexture` depth rules): <https://www.w3.org/TR/webgpu/>
2. W3C **WGSL Specification** (`texture_2d_array`, `texture_depth_2d`, `textureLoad`, `textureSample` derivative uniformity): <https://www.w3.org/TR/WGSL/>
3. **`wgpu` 23.0.1 API Docs** (`TextureFormat`, `Features`, `Limits`, `RenderPassDepthStencilAttachment`, `InstanceDescriptor`): <https://docs.rs/wgpu/23.0.1/wgpu/>
4. **`gfx-rs/wgpu` v23.0.0 Release Notes**: <https://github.com/gfx-rs/wgpu/releases/tag/v23.0.0>
5. **`egui-wgpu` 0.30.0 API Docs** (`Renderer::register_native_texture`, `update_egui_texture_from_wgpu_texture`, `free_texture`, `Callback`): <https://docs.rs/egui-wgpu/0.30.0/egui_wgpu/>
6. **`emilk/egui` 0.30.0 `crates/egui-wgpu/src`** (`renderer.rs` & `egui.wgsl` linear vs gamma framebuffer entry points): <https://github.com/emilk/egui/tree/0.30.0/crates/egui-wgpu/src>
7. Microsoft Learn **Direct3D 12 Constants (`d3d12.h`)** (`D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION = 16384`, `D3D12_REQ_TEXTURE2D_ARRAY_AXIS_DIMENSION = 2048`): <https://learn.microsoft.com/en-us/windows/win32/direct3d12/constants>
8. Microsoft Learn **Direct3D 12 Hardware Support / Resource Binding Tiers** (Tier 1 128 SRVs vs Tier 2/3 full heap 1M+): <https://learn.microsoft.com/en-us/windows/win32/direct3d12/hardware-support>
9. Microsoft Learn **Resource binding in HLSL** (`NonUniformResourceIndex`, Shader Model 5.1+ resource arrays): <https://learn.microsoft.com/en-us/windows/win32/direct3d12/resource-binding-in-hlsl>
10. Khronos **Vulkan Specification — Limits & Features** (`VkPhysicalDeviceLimits`, `VkPhysicalDeviceVulkan12Features`): <https://docs.vulkan.org/spec/latest/chapters/limits.html> and <https://docs.vulkan.org/spec/latest/chapters/features.html>
11. Khronos **glTF 2.0 Specification** (`baseColorTexture` & `emissiveTexture` sRGB; `normalTexture` linear): <https://registry.khronos.org/glTF/specs/2.0/glTF-2.0.html>
12. Khronos Group **PBR Neutral Tone Mapper** (`README.md` & `pbrNeutral.glsl`): <https://github.com/KhronosGroup/ToneMapping/blob/main/PBR_Neutral/README.md> and <https://github.com/KhronosGroup/ToneMapping/blob/main/PBR_Neutral/pbrNeutral.glsl>
13. Troy Sobotka **AgX** View Transform: <https://github.com/sobotka/AgX>
14. Stephen Hill ACES RRT+ODT Fit (`BakingLab/ACES.hlsl`): <https://github.com/TheRealMJP/BakingLab>
15. Jorge Jimenez, *"Next Generation Post Processing in Call of Duty: Advanced Warfare"*, SIGGRAPH 2014 (13-tap downsample, Karis average, 3×3 tent upsample bloom): <https://www.iryoku.com/>
16. Kleber Garcia, *"Circular Separable Convolution Depth of Field"*, SIGGRAPH 2017 Talks: <https://www.gdcvault.com/>
