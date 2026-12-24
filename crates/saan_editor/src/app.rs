//! The editor window: input, simulation, rendering and the egui overlay.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use glam::Vec3;
use saan_core::{CameraRig, ScenePattern};
use saan_render::gpu::GpuRenderer;
use saan_render::session::GameSession;
use saan_render::window::input_from_keys;
use saan_render::RenderLoom;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::{build_editor_ui, EditorState, SimulationMode};

/// Editor configuration options for launching the window.
#[derive(Debug, Clone)]
pub struct EditorOptions {
    pub width: u32,
    pub height: u32,
    pub scene_path: Option<PathBuf>,
    pub max_frames: Option<u32>,
}

impl Default for EditorOptions {
    fn default() -> Self {
        Self { width: 1280, height: 720, scene_path: None, max_frames: None }
    }
}

struct Viewport {
    window: Arc<Window>,
    gpu: GpuRenderer,
    egui_winit: egui_winit::State,
    egui_renderer: egui_wgpu::Renderer,
}

/// The interactive editor application handler.
pub struct SaanEditorApp {
    options: EditorOptions,
    session: GameSession,
    render_loom: RenderLoom,
    state: EditorState,
    egui_ctx: egui::Context,
    viewport: Option<Viewport>,
    held_keys: HashSet<KeyCode>,
    frame_counter: u32,
    started: Instant,
    last_frame: Instant,
}

impl SaanEditorApp {
    pub fn new(pattern: ScenePattern, options: EditorOptions) -> anyhow::Result<Self> {
        let session = GameSession::new(&pattern, options.scene_path.as_deref(), true)?;
        let mut state = EditorState::new(pattern.title.clone(), options.scene_path.clone());
        state.scene_description = pattern.description.clone();
        let missing = session.assets.errors().len();
        if missing > 0 {
            state.status_message = format!("{missing} assets did not load and show as magenta; see the console");
        }
        let now = Instant::now();
        Ok(Self {
            options,
            session,
            render_loom: RenderLoom::hd2d_pipeline(),
            state,
            egui_ctx: egui::Context::default(),
            viewport: None,
            held_keys: HashSet::new(),
            frame_counter: 0,
            started: now,
            last_frame: now,
        })
    }

    fn open_viewport(&self, event_loop: &ActiveEventLoop) -> anyhow::Result<Viewport> {
        let attrs = Window::default_attributes()
            .with_title(format!("Saan Craft Editor — {}", self.state.scene_title))
            .with_inner_size(LogicalSize::new(self.options.width, self.options.height));
        let window = Arc::new(event_loop.create_window(attrs)?);
        let gpu = GpuRenderer::new(Arc::clone(&window))?;
        let scale = Some(window.scale_factor() as f32);
        let egui_winit =
            egui_winit::State::new(self.egui_ctx.clone(), self.egui_ctx.viewport_id(), &window, scale, None, None);
        let egui_renderer = egui_wgpu::Renderer::new(&gpu.scene.device, gpu.config.format, None, 1, false);
        Ok(Viewport { window, gpu, egui_winit, egui_renderer })
    }

    fn key_pressed(&mut self, key: KeyCode) {
        let state = &mut self.state;
        let world = &mut self.session.sim.world;
        // While the game runs, the keyboard plays it.
        match key {
            KeyCode::Space => return state.toggle_play(),
            KeyCode::Escape if state.in_play() => return state.stop(&mut self.session.sim),
            _ if state.simulation_mode == SimulationMode::Playing => return,
            _ => {}
        }
        let mut nudge = |offset: Vec3| {
            state.record_undo_snapshot(world);
            state.translate_selected(offset, world);
        };
        match key {
            KeyCode::KeyI => nudge(Vec3::new(0.0, 0.0, -0.5)),
            KeyCode::KeyK => nudge(Vec3::new(0.0, 0.0, 0.5)),
            KeyCode::KeyJ => nudge(Vec3::new(-0.5, 0.0, 0.0)),
            KeyCode::KeyL => nudge(Vec3::new(0.5, 0.0, 0.0)),
            KeyCode::Escape => state.select(None),
            KeyCode::Tab => state.cycle_tool(),
            KeyCode::KeyT => state.cycle_tile_type(),
            KeyCode::KeyP => {
                state.record_undo_snapshot(world);
                let (x, z) = state.brush_grid_pos;
                state.paint_tile_at(x, z, world);
            }
            KeyCode::KeyS => drop(state.save_to_file(world, &self.session.assets)),
            KeyCode::KeyZ => drop(state.undo(world)),
            KeyCode::KeyY => drop(state.redo(world)),
            KeyCode::KeyD => drop(state.duplicate_selected(world)),
            KeyCode::Delete | KeyCode::Backspace => state.delete_selected(world),
            KeyCode::Digit1 => drop(state.spawn_prefab("sprite_hero", world)),
            KeyCode::Digit2 => drop(state.spawn_prefab("spirit_lantern", world)),
            KeyCode::Digit3 => drop(state.spawn_prefab("stone_cube", world)),
            _ => {}
        }
    }

    fn redraw(&mut self) -> anyhow::Result<()> {
        let now = Instant::now();
        let seconds = (now - self.last_frame).as_secs_f64();
        self.last_frame = now;
        self.frame_counter += 1;

        let reloaded = self.session.poll_reload(false);
        if let Some(line) = reloaded.last() {
            self.state.status_message = line.clone();
        }
        let input = input_from_keys(|key| self.held_keys.contains(&key));
        self.state.advance(&mut self.session.sim, seconds, input)?;
        if let Some(audio) = &self.session.audio {
            audio.set_paused(self.state.simulation_mode != SimulationMode::Playing);
        }

        let Some(Viewport { window, gpu, egui_winit, egui_renderer }) = &mut self.viewport else {
            return Ok(());
        };
        let raw_input = egui_winit.take_egui_input(window);
        let mut middle = egui::Rect::NOTHING;
        let ui = self.egui_ctx.run(raw_input, |ctx| {
            build_editor_ui(ctx, &mut self.state, &mut self.session.sim, &self.session.assets);
            middle = ctx.available_rect();
        });
        egui_winit.handle_platform_output(window, ui.platform_output);
        let shapes = self.egui_ctx.tessellate(ui.shapes, ui.pixels_per_point);

        // The scene goes between the panels, so they never cover the game's HUD.
        let size = [gpu.config.width, gpu.config.height];
        let pixel = |points: f32, max: u32| ((points * ui.pixels_per_point).round() as u32).min(max);
        let (x, y) = (pixel(middle.left(), size[0] - 1), pixel(middle.top(), size[1] - 1));
        let (right, bottom) = (pixel(middle.right(), size[0]), pixel(middle.bottom(), size[1]));
        let area = [x, y, right.saturating_sub(x).max(1), bottom.saturating_sub(y).max(1)];

        let mut view = self.session.sim.view();
        let camera = self.state.camera(&view, area[2] as f32 / area[3] as f32);
        if let Some((_, rig)) = view.query_mut::<CameraRig>().next() {
            *rig = camera;
        }
        let frame = self.render_loom.extract_frame(&view);

        let output = match gpu.surface.get_current_texture() {
            Ok(output) => output,
            Err(err @ wgpu::SurfaceError::OutOfMemory) => return Err(err.into()),
            Err(wgpu::SurfaceError::Timeout) => return Ok(()),
            Err(_) => {
                gpu.resize(gpu.config.width, gpu.config.height);
                return Ok(());
            }
        };
        let target = output.texture.create_view(&Default::default());
        let (device, queue) = (Arc::clone(&gpu.scene.device), Arc::clone(&gpu.scene.queue));
        let mut encoder = device.create_command_encoder(&Default::default());
        let elapsed = (now - self.started).as_secs_f32();
        gpu.scene.encode(&frame, &mut self.session.assets, &mut encoder, &target, area, elapsed);

        let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: size, pixels_per_point: ui.pixels_per_point };
        for (id, delta) in &ui.textures_delta.set {
            egui_renderer.update_texture(&device, &queue, *id, delta);
        }
        egui_renderer.update_buffers(&device, &queue, &mut encoder, &shapes, &screen);
        {
            let overlay = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Egui Workstation Overlay Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            egui_renderer.render(&mut overlay.forget_lifetime(), &shapes, &screen);
        }
        queue.submit([encoder.finish()]);
        output.present();
        for id in &ui.textures_delta.free {
            egui_renderer.free_texture(id);
        }
        Ok(())
    }
}

impl ApplicationHandler for SaanEditorApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.viewport.is_some() {
            return;
        }
        match self.open_viewport(event_loop) {
            Ok(viewport) => {
                viewport.window.request_redraw();
                self.viewport = Some(viewport);
            }
            Err(err) => {
                eprintln!("Failed to open the editor window: {err}");
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _window_id: WindowId, event: WindowEvent) {
        // A key released over a text field must still count as released.
        if let WindowEvent::KeyboardInput {
            event: KeyEvent { physical_key: PhysicalKey::Code(key), state: ElementState::Released, .. },
            ..
        } = &event
        {
            self.held_keys.remove(key);
        }
        if let Some(viewport) = &mut self.viewport
            && viewport.egui_winit.on_window_event(&viewport.window, &event).consumed
        {
            return;
        }

        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(viewport) = &mut self.viewport {
                    viewport.gpu.resize(size.width, size.height);
                }
            }
            WindowEvent::Focused(false) => self.held_keys.clear(),
            WindowEvent::KeyboardInput {
                event: KeyEvent { physical_key: PhysicalKey::Code(key), state: ElementState::Pressed, repeat, .. },
                ..
            } => {
                self.held_keys.insert(key);
                if !repeat {
                    self.key_pressed(key);
                }
            }
            WindowEvent::RedrawRequested => {
                if let Err(err) = self.redraw() {
                    // Keep the window open, so that unsaved work can still be saved.
                    self.state.simulation_mode = SimulationMode::Paused;
                    self.state.status_message = format!("Stopped: {err}");
                }
                if self.options.max_frames.is_some_and(|max| self.frame_counter >= max) {
                    event_loop.exit();
                } else if let Some(viewport) = &self.viewport {
                    viewport.window.request_redraw();
                }
            }
            _ => {}
        }
    }
}

/// Launches the interactive Saan Craft Editor window.
pub fn run_editor(pattern: ScenePattern, options: EditorOptions) -> anyhow::Result<()> {
    let event_loop = EventLoop::new()?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut app = SaanEditorApp::new(pattern, options)?;
    event_loop.run_app(&mut app)?;
    Ok(())
}
