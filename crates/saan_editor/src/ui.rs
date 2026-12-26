//! The docked egui interface.

use egui::{Color32, Context, Pos2, ProgressBar, Rect, RichText, ScrollArea, Sense, Slider, Stroke, Ui};
use glam::{Quat, Vec2, Vec3};
use saan_asset::AssetStore;
use saan_core::{
    ActionState, ActionStateStrand, CameraRig, Collider3D, EntityId, EventWeftStrand, HealthStrand, LanternStrand,
    Loom, Mesh3D, Mood, NameStrand, PointLight, ScriptStrand, Simulation, Sprite25D, StageStrand, Transform, World,
    TICK_SECONDS,
};

use crate::{EditorState, EditorTool, SimulationMode, BRUSH_TILES};

const GOLD: Color32 = Color32::from_rgb(220, 180, 90);
const RED: Color32 = Color32::from_rgb(240, 80, 80);

/// Builds the docked egui workstation interface for the Saan Craft Editor.
pub fn build_editor_ui(ctx: &Context, state: &mut EditorState, sim: &mut Simulation, assets: &AssetStore) {
    egui::TopBottomPanel::top("top_panel").show(ctx, |ui| toolbar(ui, state, sim, assets));
    egui::TopBottomPanel::bottom("bottom_panel").default_height(110.0).show(ctx, |ui| {
        spool(ui, state, sim);
        status(ui, state, &sim.world);
    });
    egui::SidePanel::left("left_panel").default_width(230.0).show(ctx, |ui| {
        ScrollArea::vertical().id_salt("left_scroll").show(ui, |ui| {
            outliner(ui, state, &sim.world);
            palettes(ui, state, &mut sim.world);
            loom_panel(ui, sim);
        });
    });
    let dragging = ctx.input(|i| i.pointer.any_down());
    state.track_edits(&mut sim.world, dragging, |state, world| {
        egui::SidePanel::right("right_panel").default_width(270.0).show(ctx, |ui| {
            ScrollArea::vertical().id_salt("right_scroll").show(ui, |ui| {
                ui.heading("Strand Inspector");
                match state.selected_entity {
                    Some(selected) => inspector(ui, state, world, selected),
                    None => drop(ui.label("No entity selected.\nSelect one in the Outliner or click it in the viewport.")),
                }
                mood_studio(ui, state, world);
            });
        });
        egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| viewport(ui, state, world));
    });
}

fn toolbar(ui: &mut Ui, state: &mut EditorState, sim: &mut Simulation, assets: &AssetStore) {
    ui.horizontal(|ui| {
        ui.heading(RichText::new("Saan Craft Loom").color(GOLD));
        ui.separator();
        let playing = state.simulation_mode == SimulationMode::Playing;
        if ui.button(if playing { "⏸ Pause" } else { "▶ Play" }).clicked() {
            state.toggle_play();
        }
        if ui.button("⏭ Step").clicked() {
            state.simulation_mode = SimulationMode::StepOnce;
        }
        if ui.add_enabled(state.in_play(), egui::Button::new("⏹ Stop")).clicked() {
            state.stop(sim);
        }

        ui.separator();
        for (tool, label) in [
            (EditorTool::Select, "🔍 Select"),
            (EditorTool::TileBrush, "🖌 Tiles"),
            (EditorTool::Move, "✥ Move"),
            (EditorTool::Rotate, "⟳ Rotate"),
            (EditorTool::Scale, "⛶ Scale"),
        ] {
            ui.selectable_value(&mut state.active_tool, tool, label);
        }

        ui.separator();
        if ui.add_enabled(state.can_undo(), egui::Button::new("↩ Undo")).clicked() {
            state.undo(&mut sim.world);
        }
        if ui.add_enabled(state.can_redo(), egui::Button::new("↪ Redo")).clicked() {
            state.redo(&mut sim.world);
        }
        if ui.button("💾 Save .saan").clicked() {
            let _ = state.save_to_file(&sim.world, assets);
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let tension = sim.loom.inspect_tension();
            let (text, color) = if tension.is_taut() {
                (format!("● Taut ({} systems)", tension.system_count), Color32::from_rgb(80, 200, 120))
            } else {
                (format!("⚠ Hazards ({})", tension.hazards.len()), RED)
            };
            ui.label(RichText::new(text).color(color));
        });
    });
}

/// The Spool scrubber: drag to Unweave, then edit or play on to Reweave.
fn spool(ui: &mut Ui, state: &mut EditorState, sim: &mut Simulation) {
    let (oldest, newest) = sim.spool_range();
    ui.horizontal(|ui| {
        ui.label(RichText::new("Spool").strong().color(GOLD));
        if oldest == newest {
            ui.label("Press Play to start recording");
            return;
        }
        let mut tick = sim.tick();
        ui.spacing_mut().slider_width = (ui.available_width() - 190.0).max(120.0);
        let slider = Slider::new(&mut tick, oldest..=newest).show_value(false);
        let mut moved = ui.add(slider).changed();
        if ui.small_button("◀").clicked() {
            tick = tick.saturating_sub(1);
            moved = true;
        }
        if ui.small_button("▶").clicked() {
            tick += 1;
            moved = true;
        }
        let ago = newest.saturating_sub(tick) as f32 * TICK_SECONDS;
        ui.monospace(if ago > 0.0 { format!("-{ago:.2} s") } else { "now".to_string() });
        if moved && let Err(err) = state.scrub_to(sim, tick) {
            state.status_message = format!("Could not unweave: {err}");
        }
    });
}

fn status(ui: &mut Ui, state: &EditorState, world: &World) {
    ui.horizontal(|ui| {
        ui.label(&state.status_message);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let (at, cell) = (state.cursor_world_pos, state.brush_grid_pos);
            ui.monospace(format!("Cursor: [{:.1}, {:.1}, {:.1}] | Grid: ({}, {})", at.x, at.y, at.z, cell.0, cell.1));
        });
    });
    if let Some((_, bus)) = world.query::<EventWeftStrand>().next() {
        ScrollArea::vertical().id_salt("events").max_height(60.0).show(ui, |ui| {
            for event in bus.current_events.iter().rev().take(6) {
                ui.monospace(format!("~ {event:?}"));
            }
        });
    }
}

fn outliner(ui: &mut Ui, state: &mut EditorState, world: &World) {
    ui.heading("Entity Outliner");
    let entities: Vec<(EntityId, &str)> = world.query::<NameStrand>().map(|(e, name)| (e, name.0.as_str())).collect();
    let row = ui.text_style_height(&egui::TextStyle::Button) + ui.spacing().button_padding.y * 2.0;
    // Only the rows in view are built, since a scene holds hundreds of Warps.
    ScrollArea::vertical().id_salt("outliner").max_height(200.0).show_rows(ui, row, entities.len(), |ui, rows| {
        for (entity, name) in &entities[rows] {
            if ui.selectable_label(state.selected_entity == Some(*entity), format!("#{entity}: {name}")).clicked() {
                state.select(Some(*entity));
            }
        }
    });
}

fn palettes(ui: &mut Ui, state: &mut EditorState, world: &mut World) {
    ui.separator();
    ui.heading("Prefabs");
    ui.horizontal_wrapped(|ui| {
        for kind in EditorState::palette(world) {
            if ui.button(format!("+ {}", kind.replace('_', " "))).clicked() {
                state.spawn_prefab(&kind, world);
            }
        }
    });

    ui.separator();
    ui.heading("Tile Brush");
    ui.horizontal_wrapped(|ui| {
        for tile in BRUSH_TILES {
            ui.selectable_value(&mut state.brush_tile_type, tile, format!("{tile:?}"));
        }
    });
    ui.add(Slider::new(&mut state.brush_elevation, -2.0..=8.0).step_by(0.2).text("Elevation"));
}

/// The running systems, grouped into the batches that run in parallel.
fn loom_panel(ui: &mut Ui, sim: &mut Simulation) {
    ui.separator();
    ui.collapsing("Loom", |ui| {
        let muted = |loom: &Loom, name: &str| loom.nodes().iter().any(|(node, _)| node.name == name && node.muted);
        let mut change = None;
        for (i, batch) in sim.loom.batch_names().unwrap_or_default().iter().enumerate() {
            ui.label(RichText::new(format!("Batch {}", i + 1)).weak());
            for name in batch {
                let mut running = !muted(&sim.loom, name);
                if ui.checkbox(&mut running, *name).changed() {
                    change = Some((*name, !running));
                }
            }
        }
        if let Some((name, mute)) = change {
            sim.loom.set_muted(name, mute);
            // Recorded play ran under other rules.
            sim.restart_spool();
        }
    });
}

fn mood_studio(ui: &mut Ui, state: &mut EditorState, world: &mut World) {
    let Some((_, stage)) = world.query_mut::<StageStrand>().next() else {
        return;
    };
    if stage.moods.is_empty() {
        return;
    }
    ui.separator();
    ui.heading("Mood Studio");
    if !stage.moods.contains_key(&state.studio_mood) {
        state.studio_mood = stage.mood.clone();
    }
    ui.horizontal_wrapped(|ui| {
        for name in stage.moods.keys() {
            ui.selectable_value(&mut state.studio_mood, name.clone(), name);
        }
    });
    let shown = stage.mood == state.studio_mood && stage.blend >= 1.0;
    if ui.add_enabled(!shown, egui::Button::new("Show in viewport")).clicked() {
        stage.set_mood(&state.studio_mood, 0.0);
    }
    if let Some(mood) = stage.moods.get_mut(&state.studio_mood) {
        mood_sliders(ui, mood);
    }
}

fn mood_sliders(ui: &mut Ui, mood: &mut Mood) {
    let color = |ui: &mut Ui, label: &str, value: &mut Vec3| {
        ui.horizontal(|ui| {
            let mut rgb = value.to_array();
            if ui.color_edit_button_rgb(&mut rgb).changed() {
                *value = Vec3::from_array(rgb);
            }
            ui.label(label);
        });
    };
    color(ui, "Sun", &mut mood.sun_color);
    color(ui, "Ambient", &mut mood.ambient);
    color(ui, "Haze", &mut mood.haze_color);
    ui.add(Slider::new(&mut mood.sun_intensity, 0.0..=6.0).text("Sun strength"));
    ui.add(Slider::new(&mut mood.sun_direction.x, -1.0..=1.0).text("Sun east/west"));
    ui.add(Slider::new(&mut mood.sun_direction.y, -1.0..=-0.1).text("Sun height"));
    ui.add(Slider::new(&mut mood.sun_direction.z, -1.0..=1.0).text("Sun north/south"));
    ui.add(Slider::new(&mut mood.haze_density, 0.0..=0.1).text("Haze"));
    ui.add(Slider::new(&mut mood.exposure, 0.2..=3.0).text("Exposure"));
    ui.add(Slider::new(&mut mood.saturation, 0.0..=2.0).text("Saturation"));
    ui.add(Slider::new(&mut mood.bloom, 0.0..=1.0).text("Bloom"));
}

fn inspector(ui: &mut Ui, state: &mut EditorState, world: &mut World, selected: EntityId) {
    ui.label(format!("Entity: #{selected}"));
    // NameStrand
    if let Some(name) = world.get_strand_mut::<NameStrand>(selected) {
        ui.horizontal(|ui| {
            ui.label("Name:");
            ui.text_edit_singleline(&mut name.0);
        });
    }

    // Transform
    if let Some(trans) = world.get_strand_mut::<Transform>(selected) {
        ui.collapsing("Transform", |ui| {
            ui.horizontal(|ui| {
                ui.label("X");
                ui.add(egui::DragValue::new(&mut trans.translation.x).speed(0.1));
                ui.label("Y");
                ui.add(egui::DragValue::new(&mut trans.translation.y).speed(0.1));
                ui.label("Z");
                ui.add(egui::DragValue::new(&mut trans.translation.z).speed(0.1));
            });
            ui.horizontal(|ui| {
                ui.label("Scale");
                ui.add(egui::DragValue::new(&mut trans.scale.x).speed(0.05));
                ui.add(egui::DragValue::new(&mut trans.scale.y).speed(0.05));
                ui.add(egui::DragValue::new(&mut trans.scale.z).speed(0.05));
            });
            let (mut yaw, pitch, roll) = trans.rotation.to_euler(glam::EulerRot::YXZ);
            let mut yaw_deg = yaw.to_degrees();
            if ui.add(Slider::new(&mut yaw_deg, -180.0..=180.0).text("Yaw °")).changed() {
                yaw = yaw_deg.to_radians();
                trans.rotation = Quat::from_euler(glam::EulerRot::YXZ, yaw, pitch, roll);
            }
        });
    }

    // Collider3D
    if let Some(collider) = world.get_strand_mut::<Collider3D>(selected) {
        ui.collapsing("Collider3D", |ui| {
            ui.label(format!("Shape: {:?}", collider.shape));
            ui.checkbox(&mut collider.is_static, "Static Obstacle");
            ui.checkbox(&mut collider.fade_when_occluding_camera, "Occlusion Fade");
            ui.add(Slider::new(&mut collider.max_step_height, 0.0..=1.5).text("Max Step (m)"));
        });
    }

    // PointLight
    if let Some(light) = world.get_strand_mut::<PointLight>(selected) {
        ui.collapsing("PointLight", |ui| {
            ui.add(Slider::new(&mut light.intensity, 0.0..=15.0).text("Intensity"));
            ui.add(Slider::new(&mut light.radius, 0.5..=25.0).text("Radius"));
            let mut rgb = [light.color.x, light.color.y, light.color.z];
            if ui.color_edit_button_rgb(&mut rgb).changed() {
                light.color = Vec3::from_array(rgb);
            }
        });
    }

    // ScriptStrand
    if let Some(script) = world.get_strand_mut::<ScriptStrand>(selected) {
        ui.collapsing("ScriptStrand", |ui| {
            ui.checkbox(&mut script.enabled, "Enabled");
            ui.text_edit_singleline(&mut script.script_path);
        });
    }

    // HealthStrand
    if let Some(health) = world.get_strand_mut::<HealthStrand>(selected) {
        ui.collapsing("Health", |ui| {
            let frac = (health.current / health.max.max(1.0)).clamp(0.0, 1.0);
            ui.add(ProgressBar::new(frac).text(format!("{:.0} / {:.0}", health.current, health.max)));
            ui.horizontal(|ui| {
                if ui.button("-20 Dmg").clicked() {
                    health.take_damage(20.0);
                }
                if ui.button("+20 Heal").clicked() {
                    health.heal(20.0);
                }
            });
        });
    }

    // ActionStateStrand
    if let Some(action) = world.get_strand_mut::<ActionStateStrand>(selected) {
        ui.collapsing("Action State", |ui| {
            ui.label(format!("State: {:?}", action.state));
            ui.label(format!("Facing: [{:.2}, {:.2}]", action.facing_direction.x, action.facing_direction.y));
            if ui.button("Trigger Dash").clicked() {
                action.state = ActionState::Dash {
                    timer: action.dash_duration,
                    max_time: action.dash_duration,
                    direction: action.facing_direction,
                    speed: action.dash_speed,
                };
            }
            if ui.button("Trigger Attack").clicked() {
                action.state = ActionState::Attack {
                    combo_index: 1,
                    timer: 0.28,
                    max_time: 0.28,
                    has_spawned_hitbox: false,
                };
            }
        });
    }

    // Sprite25D
    if let Some(sprite) = world.get_strand_mut::<Sprite25D>(selected) {
        ui.collapsing("Sprite25D", |ui| {
            ui.label(format!("Texture: {}", sprite.texture_id));
            ui.checkbox(&mut sprite.casts_shadow, "Casts Shadow");
            ui.label(format!("Billboard: {:?}", sprite.billboard));
        });
    }

    // Mesh3D
    if let Some(mesh) = world.get_strand_mut::<Mesh3D>(selected) {
        ui.collapsing("Mesh3D", |ui| {
            ui.label(format!("Primitive: {:?}", mesh.primitive));
            ui.checkbox(&mut mesh.casts_shadow, "Casts Shadow");
            ui.checkbox(&mut mesh.receives_shadow, "Receives Shadow");
        });
    }

    // LanternStrand
    if let Some(lantern) = world.get_strand_mut::<LanternStrand>(selected) {
        ui.collapsing("Lantern", |ui| {
            ui.checkbox(&mut lantern.lit, "Lit");
            ui.add(Slider::new(&mut lantern.radius, 0.5..=12.0).text("Light radius"));
        });
    }
    ui.separator();

    ui.horizontal(|ui| {
        if ui.button("📋 Duplicate").clicked() {
            state.duplicate_selected(world);
        }
        if ui.button(RichText::new("🗑 Delete").color(RED)).clicked() {
            state.delete_selected(world);
        }
    });
}

/// Where a world position appears inside the `screen` area of the editor window.
fn on_screen(at: Vec3, camera: &CameraRig, screen: Rect) -> Option<Pos2> {
    let pixel = camera.pixel_of(at, Vec2::new(screen.width(), screen.height()))?;
    Some(Pos2::new(screen.left() + pixel.x, screen.top() + pixel.y))
}

/// Mouse work in the 3D view: picking, painting, gizmos and the free camera.
fn viewport(ui: &mut Ui, state: &mut EditorState, world: &mut World) {
    let ctx = ui.ctx().clone();
    let response = ui.allocate_rect(ui.max_rect(), Sense::click_and_drag());
    let painter = ui.painter_at(ui.max_rect());
    let screen = ui.max_rect();
    let camera = state.camera(world, screen.width() / screen.height().max(1.0));

    if let Some(pointer) = response.hover_pos().or_else(|| response.interact_pointer_pos()) {
        let pixel = Vec2::new(pointer.x - screen.left(), pointer.y - screen.top());
        let (origin, dir) = camera.ray_at(pixel, Vec2::new(screen.width(), screen.height()));
        state.update_cursor_from_ray(origin, dir);
        if response.clicked() && state.active_tool != EditorTool::TileBrush {
            state.pick_entity_along_ray(origin, dir, world);
        }
    }

    move_free_camera(&ctx, &response, state, camera);
    if state.active_tool == EditorTool::TileBrush {
        paint_tiles(&painter, &response, state, world, &camera, screen);
    }
    if let Some(selected) = state.selected_entity
        && let Some(at) = world.get_strand::<Transform>(selected).map(|t| t.translation)
        && let Some(centre) = on_screen(at, &camera, screen)
    {
        painter.circle_stroke(centre, 8.0, Stroke::new(2.0, Color32::from_rgb(250, 210, 80)));
        let drag = response.drag_delta();
        let dragged = response.dragged_by(egui::PointerButton::Primary);
        match state.active_tool {
            EditorTool::Move => {
                let tips = [Vec3::X, Vec3::Y, Vec3::Z].map(|axis| on_screen(at + axis * 1.4, &camera, screen));
                move_gizmo(&painter, &response, state, world, centre, tips);
            }
            EditorTool::Rotate if dragged => state.rotate_selected(drag.x * 0.01, world),
            EditorTool::Scale if dragged => state.scale_selected((drag.x * 0.005).exp(), world),
            _ => {}
        }
    }
}

/// Right-drag orbits, middle-drag pans and the wheel zooms. The scene's own camera stays as authored.
fn move_free_camera(ctx: &Context, response: &egui::Response, state: &mut EditorState, mut camera: CameraRig) {
    let drag = response.drag_delta();
    let scroll = if response.hovered() { ctx.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
    let offset = camera.eye - camera.target;
    if response.dragged_by(egui::PointerButton::Secondary) {
        camera.eye = camera.target + Quat::from_rotation_y(-drag.x * 0.008) * offset;
        camera.eye.y = (camera.eye.y + drag.y * 0.04).clamp(camera.target.y + 0.5, camera.target.y + 45.0);
    } else if response.dragged_by(egui::PointerButton::Middle) {
        let forward = (-offset).with_y(0.0).normalize_or_zero();
        let right = forward.cross(Vec3::Y);
        let pan = (forward * drag.y - right * drag.x) * 0.025;
        camera.eye += pan;
        camera.target += pan;
    } else if scroll.abs() > 0.1 {
        camera.eye = camera.target + offset.normalize_or_zero() * (offset.length() - scroll * 0.02).clamp(3.0, 60.0);
    } else {
        return;
    }
    if let saan_core::CameraProjection::DioramaTilt { focus_distance, .. } = &mut camera.projection {
        *focus_distance = camera.eye.distance(camera.target);
    }
    state.free_camera = Some(camera);
}

fn paint_tiles(
    painter: &egui::Painter,
    response: &egui::Response,
    state: &mut EditorState,
    world: &mut World,
    camera: &CameraRig,
    screen: Rect,
) {
    let (x, z) = state.brush_grid_pos;
    let centre = state.tile_centre(x, z);
    let half = crate::TILE_SIZE * 0.5;
    let corners: Vec<Pos2> = [(-half, -half), (half, -half), (half, half), (-half, half)]
        .iter()
        .filter_map(|(dx, dz)| on_screen(centre + Vec3::new(*dx, 0.0, *dz), camera, screen))
        .collect();
    if let [a, b, c, d] = corners[..] {
        painter.add(egui::Shape::closed_line(vec![a, b, c, d], Stroke::new(2.0, Color32::from_rgb(90, 230, 140))));
    }
    // One stroke is one undo step.
    let begins = response.clicked() || response.drag_started_by(egui::PointerButton::Primary);
    if begins {
        state.record_undo_snapshot(world);
    }
    let entered = response.dragged_by(egui::PointerButton::Primary) && state.last_painted != Some((x, z));
    if begins || entered {
        state.paint_tile_at(x, z, world);
        state.last_painted = Some((x, z));
    }
}

fn move_gizmo(
    painter: &egui::Painter,
    response: &egui::Response,
    state: &mut EditorState,
    world: &mut World,
    centre: Pos2,
    tips: [Option<Pos2>; 3],
) {
    let colors = [Color32::from_rgb(235, 75, 75), Color32::from_rgb(80, 220, 100), Color32::from_rgb(80, 145, 245)];
    let mut directions = [Vec2::ZERO; 3];
    for (axis, tip) in tips.into_iter().enumerate() {
        let Some(tip) = tip else {
            continue;
        };
        let width = if state.active_gizmo_axis == Some(axis) { 4.0 } else { 2.5 };
        painter.line_segment([centre, tip], Stroke::new(width, colors[axis]));
        painter.circle_filled(tip, 5.0, colors[axis]);
        painter.text(tip, egui::Align2::LEFT_BOTTOM, ["X", "Y", "Z"][axis], egui::FontId::monospace(12.0), colors[axis]);
        directions[axis] = Vec2::new(tip.x - centre.x, tip.y - centre.y).normalize_or_zero();
        if response.drag_started_by(egui::PointerButton::Primary)
            && response.interact_pointer_pos().is_some_and(|press| press.distance(tip) < 24.0)
        {
            state.active_gizmo_axis = Some(axis);
        }
    }
    if response.dragged_by(egui::PointerButton::Primary) {
        let drag = Vec2::new(response.drag_delta().x, response.drag_delta().y) * 0.02;
        let delta = match state.active_gizmo_axis {
            Some(axis) => Vec3::AXES[axis] * drag.dot(directions[axis]),
            None => Vec3::new(drag.x, 0.0, drag.y),
        };
        state.translate_selected(delta, world);
    }
    if response.drag_stopped() {
        state.active_gizmo_axis = None;
    }
}
