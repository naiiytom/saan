//! Draws shipped scenes without a window and checks that the GPU accepts every pass.

mod common;

use std::path::Path;

use common::{describe, silent_session, stage, LIMIT};
use saan_core::InputStrand;
use saan_render::autoplay::Autoplayer;
use saan_render::gpu::{save_png, HeadlessRenderer};
use saan_render::session::GameSession;
use saan_render::RenderLoom;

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
