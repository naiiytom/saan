//! Small synthesised sounds, so that common effects need no files. Their ids start with `synth/`.

use std::f32::consts::TAU;

const RATE: u32 = 44_100;

fn noise(i: usize) -> f32 {
    let mut x = (i as u32).wrapping_mul(0x9E37_79B9) ^ 0x5bd1_e995;
    x ^= x >> 15;
    x = x.wrapping_mul(0x85eb_ca6b);
    x ^= x >> 13;
    x as f32 / u32::MAX as f32 * 2.0 - 1.0
}

/// Renders the sound named `id` as mono WAV bytes; `None` if there is no such sound.
pub fn wav(id: &str) -> Option<Vec<u8>> {
    let name = id.strip_prefix("synth/")?;
    // Each voice maps time and a noise sample to an amplitude.
    let render = |seconds: f32, voice: &dyn Fn(f32, f32) -> f32| {
        let samples: Vec<f32> = (0..(seconds * RATE as f32) as usize)
            .map(|i| voice(i as f32 / RATE as f32, noise(i)))
            .collect();
        encode(&samples)
    };
    let tone = |hz: f32, t: f32| (TAU * hz * t).sin();
    let decay = |rate: f32, t: f32| (-rate * t).exp();

    if let Some(n) = name.strip_prefix("lantern_hum_") {
        // Whole numbers of cycles in four seconds, so the loop has no seam.
        let root = [220.0, 330.0, 440.0, 554.25][n.parse::<usize>().ok()?.saturating_sub(1) % 4];
        return Some(render(4.0, &|t, _| {
            let swell = 0.75 + 0.25 * tone(0.25, t);
            (tone(root, t) + 0.35 * tone(root * 2.0, t) + 0.12 * tone(root * 3.0, t)) * 0.22 * swell
        }));
    }
    Some(match name {
        "chime" => render(1.8, &|t, _| {
            (tone(660.0, t) + 0.6 * tone(990.0, t) + 0.3 * tone(1_320.0, t)) * decay(2.6, t) * 0.3
        }),
        "footstep" => render(0.12, &|t, n| (tone(85.0, t) * 0.6 + n * 0.25) * decay(18.0, t) * 0.35),
        "swing" => render(0.16, &|t, n| n * (t / 0.16 * std::f32::consts::PI).sin().powi(2) * 0.22),
        "impact" => render(0.22, &|t, n| (tone(150.0 - 260.0 * t, t) * 0.7 + n * 0.45) * decay(20.0, t) * 0.7),
        "clink" => render(0.3, &|t, _| (tone(2_100.0, t) + 0.7 * tone(3_170.0, t)) * decay(16.0, t) * 0.25),
        "chip" => render(0.14, &|t, n| (n * 0.7 + tone(410.0, t) * 0.3) * decay(32.0, t) * 0.5),
        "collapse" => render(0.9, &|t, n| (n * 0.5 + tone(58.0, t) * 0.6) * decay(4.5, t) * 0.8),
        "cast" => render(0.4, &|t, _| tone(420.0 + 900.0 * t, t) * decay(7.0, t) * 0.3),
        "gloom" => render(0.45, &|t, n| (tone(240.0 - 260.0 * t, t) + n * 0.1) * decay(6.0, t) * 0.3),
        _ => return None,
    })
}

fn encode(samples: &[f32]) -> Vec<u8> {
    let data_len = samples.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // subchunk1 size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&1u16.to_le_bytes()); // Mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&((sample.clamp(-1.0, 1.0) * 32_767.0) as i16).to_le_bytes());
    }
    out
}
