//! Interactive `winit` + `wgpu` viewport runner for `saan run`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use glam::Vec3;
use saan_core::{InputStrand, InspectorStrand, NameStrand, ScenePattern, Transform};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::gpu::GpuRenderer;
use crate::session::GameSession;
use crate::RenderLoom;

/// Options for launching the interactive Saan window.
#[derive(Debug, Clone)]
pub struct WindowOptions {
    pub width: u32,
    pub height: u32,
    pub max_frames: Option<u32>,
    pub watch_path: Option<PathBuf>,
}

impl Default for WindowOptions {
    fn default() -> Self {
        Self { width: 1280, height: 720, max_frames: None, watch_path: None }
    }
}

/// Turns held keys into the player's input for this tick. Shared with the editor's play mode.
pub fn input_from_keys(held: impl Fn(KeyCode) -> bool) -> InputStrand {
    use KeyCode::*;
    let any = |keys: &[KeyCode]| keys.iter().any(|k| held(*k));
    let axis = |plus: &[KeyCode], minus: &[KeyCode]| f32::from(i8::from(any(plus)) - i8::from(any(minus)));
    InputStrand {
        move_axis: Vec3::new(axis(&[KeyD, ArrowRight], &[KeyA, ArrowLeft]), 0.0, axis(&[KeyW, ArrowUp], &[KeyS, ArrowDown])),
        orbit_yaw: axis(&[KeyE], &[KeyQ]) * 1.4,
        zoom_delta: axis(&[KeyR], &[KeyV]) * 0.8,
        paused: false,
        attack: any(&[KeyJ, KeyZ]),
        dash: any(&[KeyK, ShiftLeft]),
        cast_spell: any(&[KeyL, KeyX]),
        interact: any(&[KeyF, KeyH]),
    }
}

/// The action key a mouse button stands in for, so that both are held the same way.
fn key_for_button(button: MouseButton) -> Option<KeyCode> {
    match button {
        MouseButton::Left => Some(KeyCode::KeyJ),
        MouseButton::Right => Some(KeyCode::KeyL),
        _ => None,
    }
}

struct SaanApp {
    base_title: String,
    options: WindowOptions,
    session: GameSession,
    render_loom: RenderLoom,
    window: Option<Arc<Window>>,
    gpu: Option<GpuRenderer>,
    pressed_keys: HashSet<KeyCode>,
    /// Lives outside the World: the overlay must not become part of the recorded game.
    inspector: InspectorStrand,
    start_instant: Instant,
    last_frame: Instant,
    frame_counter: u32,
}

impl SaanApp {
    fn new(pattern: &ScenePattern, options: WindowOptions) -> anyhow::Result<Self> {
        let session = GameSession::new(pattern, options.watch_path.as_deref(), true)?;
        for (path, error) in session.assets.errors() {
            eprintln!("{path}: {error}");
        }
        let tension = session.sim.loom.inspect_tension();
        let now = Instant::now();
        Ok(Self {
            base_title: pattern.title.clone(),
            options,
            inspector: InspectorStrand {
                visible: false,
                loom_taut: tension.is_taut(),
                active_system_count: tension.system_count,
                ..Default::default()
            },
            session,
            render_loom: RenderLoom::hd2d_pipeline(),
            window: None,
            gpu: None,
            pressed_keys: HashSet::new(),
            start_instant: now,
            last_frame: now,
            frame_counter: 0,
        })
    }

    fn update_inspector(&mut self, dt: f32) {
        let axis = |plus, minus| {
            f32::from(i8::from(self.pressed_keys.contains(&plus)) - i8::from(self.pressed_keys.contains(&minus))) * dt
        };
        let focus = axis(KeyCode::BracketRight, KeyCode::BracketLeft) * 4.0;
        let blur = axis(KeyCode::Equal, KeyCode::Minus) * 0.6;
        let sun = axis(KeyCode::Period, KeyCode::Comma) * 1.2;
        let insp = &mut self.inspector;
        insp.frame_ms = dt * 1000.0;
        insp.fps = insp.fps * 0.9 + (1.0 / dt.max(0.0001)) * 0.1;
        insp.focus_distance_delta = (insp.focus_distance_delta + focus).clamp(-9.0, 15.0);
        insp.aperture_blur_delta = (insp.aperture_blur_delta + blur).clamp(-0.75, 1.25);
        insp.sun_intensity_delta = (insp.sun_intensity_delta + sun).clamp(-2.0, 3.0);
    }

    fn update_title(&self) {
        let Some(win) = &self.window else {
            return;
        };
        if !self.inspector.visible {
            win.set_title(&self.base_title);
            return;
        }
        let world = &self.session.sim.world;
        let named: Vec<_> = world.query::<NameStrand>().collect();
        let index = self.inspector.selected_entity_idx % named.len().max(1);
        let (name, pos) = named.get(index).map_or(("none", Vec3::ZERO), |(e, n)| {
            (n.0.as_str(), world.get_strand::<Transform>(*e).map_or(Vec3::ZERO, |t| t.translation))
        });
        win.set_title(&format!(
            "Saan (สาน) — {} | {:.0} FPS | Loom: {} sys (Taut={}) | Entity[{index}]: '{name}' ({:.1},{:.1},{:.1}) | DOF Focus:{:+.1}m Blur:{:+.2} [Tab:HUD 1/2:Select [/]:DOF -/+:Blur]",
            self.base_title,
            self.inspector.fps,
            self.inspector.active_system_count,
            self.inspector.loom_taut,
            pos.x,
            pos.y,
            pos.z,
            self.inspector.focus_distance_delta,
            self.inspector.aperture_blur_delta,
        ));
    }

    fn key_pressed(&mut self, code: KeyCode) {
        let selected = &mut self.inspector.selected_entity_idx;
        match code {
            KeyCode::Space => {
                let paused = !self.session.sim.paused;
                self.session.set_paused(paused);
            }
            KeyCode::Tab | KeyCode::F1 => self.inspector.visible = !self.inspector.visible,
            KeyCode::Digit1 => *selected = selected.wrapping_sub(1),
            KeyCode::Digit2 => *selected = selected.wrapping_add(1),
            _ => {}
        }
        self.pressed_keys.insert(code);
    }

    /// Advances and draws one frame. Returns whether to keep running.
    fn redraw(&mut self) -> anyhow::Result<bool> {
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32();
        self.last_frame = now;
        self.update_inspector(dt.clamp(0.001, 0.1));
        for line in self.session.poll_reload(true) {
            println!("{line}");
        }
        let input = input_from_keys(|key| self.pressed_keys.contains(&key));
        self.session.sim.advance(f64::from(dt), input)?;

        let mut frame = self.render_loom.extract_frame(&self.session.sim.view());
        frame.inspector = Some(self.inspector.clone());
        if self.frame_counter.is_multiple_of(15) {
            self.update_title();
        }
        if let Some(gpu) = &mut self.gpu {
            let elapsed = (now - self.start_instant).as_secs_f32();
            match gpu.render(&frame, &mut self.session.assets, elapsed) {
                Ok(()) | Err(wgpu::SurfaceError::Timeout) => {}
                Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                    gpu.resize(gpu.config.width, gpu.config.height);
                }
                Err(err @ wgpu::SurfaceError::OutOfMemory) => return Err(err.into()),
            }
        }

        self.frame_counter += 1;
        if self.options.max_frames.is_some_and(|max| self.frame_counter >= max) {
            println!("Completed {} rendered frames in wgpu viewport; exiting.", self.frame_counter);
            return Ok(false);
        }
        Ok(true)
    }
}

impl ApplicationHandler for SaanApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title(&self.base_title)
            .with_inner_size(LogicalSize::new(self.options.width, self.options.height));
        let opened = event_loop
            .create_window(attrs)
            .map_err(anyhow::Error::from)
            .and_then(|win| {
                let win = Arc::new(win);
                Ok((GpuRenderer::new(Arc::clone(&win))?, win))
            });
        match opened {
            Ok((gpu, win)) => {
                win.request_redraw();
                self.window = Some(win);
                self.gpu = Some(gpu);
            }
            Err(err) => {
                eprintln!("Failed to open the game window: {err}");
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _window_id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(gpu) = &mut self.gpu {
                    gpu.resize(size.width, size.height);
                }
            }
            // Key releases are not delivered to an unfocused window.
            WindowEvent::Focused(false) => self.pressed_keys.clear(),
            WindowEvent::KeyboardInput {
                event: KeyEvent { physical_key: PhysicalKey::Code(code), state, repeat: false, .. },
                ..
            } => match state {
                ElementState::Pressed if code == KeyCode::Escape => event_loop.exit(),
                ElementState::Pressed => self.key_pressed(code),
                ElementState::Released => {
                    self.pressed_keys.remove(&code);
                }
            },
            WindowEvent::MouseInput { state, button, .. } => {
                if let Some(key) = key_for_button(button) {
                    match state {
                        ElementState::Pressed => self.pressed_keys.insert(key),
                        ElementState::Released => self.pressed_keys.remove(&key),
                    };
                }
            }
            WindowEvent::RedrawRequested => match self.redraw() {
                Ok(true) => {
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                }
                Ok(false) => event_loop.exit(),
                Err(err) => {
                    eprintln!("Stopped: {err}");
                    event_loop.exit();
                }
            },
            _ => {}
        }
    }
}

/// Launches the interactive `winit` + `wgpu` window for the given [`ScenePattern`].
pub fn run_windowed(pattern: ScenePattern, options: WindowOptions) -> anyhow::Result<()> {
    let event_loop = EventLoop::new()?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut app = SaanApp::new(&pattern, options)?;
    event_loop.run_app(&mut app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_and_left_hand_keys_reach_every_action() {
        let left = key_for_button(MouseButton::Left);
        let right = key_for_button(MouseButton::Right);
        assert!(input_from_keys(|k| Some(k) == left).attack);
        assert!(input_from_keys(|k| Some(k) == right).cast_spell);
        assert!(input_from_keys(|k| k == KeyCode::ShiftLeft).dash);
        let interact = input_from_keys(|k| k == KeyCode::KeyF);
        assert!(interact.interact && interact.zoom_delta == 0.0);
    }
}
