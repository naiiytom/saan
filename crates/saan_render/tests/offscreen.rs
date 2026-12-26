//! Draws shipped scenes without a window and checks that the GPU accepts every pass.

mod common;

use std::path::Path;

use common::{describe, silent_session, stage, LIMIT};
use glam::Vec2;
use saan_asset::{AssetStore, RgbaTexture};
use saan_core::{InputStrand, World};
use saan_render::autoplay::Autoplayer;
use saan_render::gpu::{save_png, HeadlessRenderer};
use saan_render::session::GameSession;
use saan_render::{DisplayItem, RenderLoom};

/// `None` where there is no GPU, such as a plain CI runner.
fn renderer() -> Option<HeadlessRenderer> {
    HeadlessRenderer::new(960, 540).inspect_err(|err| eprintln!("skipped: {err}")).ok()
}

/// Draws the session's current state. With `SAAN_SHOTS=<dir>` the picture is also saved there.
fn shoot(gpu: &mut HeadlessRenderer, session: &mut GameSession, name: &str) {
    let device = gpu.scene.device.clone();
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    let frame = RenderLoom::hd2d_pipeline().extract_frame(&session.sim.world);
    gpu.render(&frame, &mut session.assets, session.sim.tick() as f32 / 60.0);
    assert_eq!(pollster::block_on(device.pop_error_scope()).map(|e| e.to_string()), None, "{name}");

    let image = gpu.read_back().unwrap();
    let brightness = |p: &[u8]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
    let (low, high) = image
        .pixels
        .chunks(4)
        .map(brightness)
        .fold((u32::MAX, 0), |(low, high), v| (low.min(v), high.max(v)));
    assert!(high > low + 100, "{name} came out blank");
    if let Some(dir) = std::env::var_os("SAAN_SHOTS") {
        save_png(&Path::new(&dir).join(format!("{name}.png")), &image).unwrap();
    }
}

#[test]
fn sample_scenes_render_without_validation_errors() {
    let Some(mut gpu) = renderer() else {
        return;
    };
    for name in ["arpg_shrine_clash", "diorama_sandbox"] {
        let mut session = silent_session(name);
        for _ in 0..60 {
            session.sim.step(InputStrand::default()).unwrap();
        }
        shoot(&mut gpu, &mut session, name);
    }
}

#[test]
fn a_game_draws_its_own_display_over_the_scene() {
    let Some(mut gpu) = renderer() else {
        return;
    };
    // One texel red, one green.
    let dir = std::env::temp_dir().join(format!("saan_display_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let image = RgbaTexture { width: 2, height: 1, pixels: vec![255, 0, 0, 255, 0, 255, 0, 255] };
    save_png(&dir.join("pair.png"), &image).unwrap();
    let mut assets = AssetStore::new(&dir);

    let mut frame = RenderLoom::hd2d_pipeline().extract_frame(&World::new());
    gpu.render(&frame, &mut assets, 0.0);
    let bare = gpu.read_back().unwrap();

    let white = [1.0; 4];
    let picture = |x: f32, uv: [f32; 4]| DisplayItem::Picture {
        at: Vec2::new(x, 100.0),
        size: Vec2::splat(20.0),
        texture: "pair.png".into(),
        uv,
        tint: white,
    };
    frame.display = vec![
        DisplayItem::Box { at: Vec2::splat(100.0), size: Vec2::new(20.0, 20.0), color: [0.0, 0.0, 1.0, 1.0] },
        picture(200.0, [0.0, 0.0, 1.0, 1.0]),
        picture(300.0, [0.5, 0.0, 1.0, 1.0]),
        // Later items cover earlier ones, whatever their kind.
        DisplayItem::Box { at: Vec2::new(310.0, 100.0), size: Vec2::splat(10.0), color: [0.0, 0.0, 1.0, 1.0] },
        DisplayItem::Text { at: Vec2::new(400.0, 100.0), scale: 2.0, color: white, text: "L".into() },
    ];
    let device = gpu.scene.device.clone();
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    gpu.render(&frame, &mut assets, 0.0);
    assert_eq!(pollster::block_on(device.pop_error_scope()).map(|e| e.to_string()), None);
    let drawn = gpu.read_back().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let at = |image: &RgbaTexture, x: u32, y: u32| {
        let i = ((y * image.width + x) * 4) as usize;
        [image.pixels[i], image.pixels[i + 1], image.pixels[i + 2]]
    };
    let (red, green, blue) = ([255, 0, 0], [0, 255, 0], [0, 0, 255]);
    for (x, y, color) in [
        (100, 100, blue),
        (119, 119, blue),
        (200, 110, red),
        (219, 110, green),
        (300, 110, green),
        (315, 105, blue),
        (315, 115, green),
        (403, 105, [255; 3]), // the stem of the L
    ] {
        assert_eq!(at(&drawn, x, y), color, "at {x}, {y}");
    }
    // The blur does not reach the display, so nothing outside it changes.
    for (x, y) in [(99, 110), (120, 110), (110, 99), (110, 120), (320, 110), (412, 103)] {
        assert_eq!(at(&drawn, x, y), at(&bare, x, y), "at {x}, {y}");
    }
}

#[test]
fn every_stage_of_the_slice_renders_without_validation_errors() {
    let Some(mut gpu) = renderer() else {
        return;
    };
    let mut session = silent_session("lanterns_of_the_woven_shrine");
    let mut player = Autoplayer::default();
    // (picture, lanterns lit, music, ticks to wait after that state begins)
    let mut moments = vec![
        ("0_opening", 0, "explore", 5),
        ("1_first_fight", 0, "combat", 60),
        ("2_one_lantern", 1, "explore", 20),
        ("3_two_lanterns", 2, "explore", 20),
        ("4_third_fight", 2, "combat", 90),
        ("5_finale", 3, "finale", 420),
        ("6_dawn", 3, "dawn", 500),
    ]
    .into_iter();
    let mut next = moments.next();
    for _ in 0..LIMIT {
        let Some((name, lit, track, wait)) = next else {
            return;
        };
        if stage(&session.sim.world).lit_count == lit && stage(&session.sim.world).track == track {
            for _ in 0..wait {
                session.sim.step(player.input(&session.sim.world)).unwrap();
            }
            shoot(&mut gpu, &mut session, name);
            next = moments.next();
        }
        session.sim.step(player.input(&session.sim.world)).unwrap();
    }
    panic!("never reached {next:?}: {}", describe(&session.sim.world));
}
