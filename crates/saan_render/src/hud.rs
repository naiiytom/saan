//! The on-screen display: health, lanterns, objective, prompts, dialogue cards and the inspector,
//! then whatever a game adds with [`DisplayItem`]s.

use std::ops::Range;

use bytemuck::{Pod, Zeroable};
use font8x8::legacy::BASIC_LEGACY;
use glam::Vec2;
use saan_core::StageStrand;
use serde::{Deserialize, Serialize};

use crate::RenderFrame;

/// One thing a game draws on the screen, sharp above the blur. Positions and sizes are in pixels,
/// counted from the top left, and colours are linear red, green, blue and opacity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DisplayItem {
    Box { at: Vec2, size: Vec2, color: [f32; 4] },
    /// One line of ASCII. Each character is a square of `8 * scale` pixels; whole scales look sharpest.
    Text { at: Vec2, scale: f32, color: [f32; 4], text: String },
    /// The part `uv` (left, top, right and bottom, each from 0 to 1) of an image in the `AssetStore`.
    Picture { at: Vec2, size: Vec2, texture: String, uv: [f32; 4], tint: [f32; 4] },
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct HudVertex {
    /// Pixels from the top left.
    pub position: [f32; 2],
    /// Position in the batch's picture or the font atlas; negative for a plain rectangle.
    pub uv: [f32; 2],
    pub color: [f32; 4],
}

/// Neighbouring vertices that are drawn together.
#[derive(Debug, PartialEq)]
pub struct HudBatch {
    /// The image to draw from; `None` for text and plain rectangles.
    pub picture: Option<String>,
    pub vertices: Range<u32>,
}

const GLYPHS_PER_ROW: usize = 16;
pub const ATLAS_SIZE: [u32; 2] = [128, 64];

const INK: [f32; 4] = [0.03, 0.02, 0.03, 0.82];
const PAPER: [f32; 4] = [0.8, 0.68, 0.48, 0.96];
const PAPER_INK: [f32; 4] = [0.05, 0.03, 0.03, 1.0];
const CREAM: [f32; 4] = [0.92, 0.84, 0.68, 1.0];
const EMBER: [f32; 4] = [1.0, 0.5, 0.12, 1.0];
const LEAF: [f32; 4] = [0.2, 0.62, 0.28, 1.0];
const BLOOD: [f32; 4] = [0.75, 0.1, 0.1, 1.0];
const GLOOM: [f32; 4] = [0.42, 0.16, 0.7, 1.0];
const DIM: [f32; 4] = [0.2, 0.17, 0.2, 1.0];

/// One byte per texel: the 128 ASCII glyphs, 16 to a row.
// shortcut: ASCII only, switch to a shaped font when the game needs Thai or other scripts.
pub fn font_atlas() -> Vec<u8> {
    let mut atlas = vec![0u8; (ATLAS_SIZE[0] * ATLAS_SIZE[1]) as usize];
    for (code, glyph) in BASIC_LEGACY.iter().enumerate() {
        let (left, top) = (code % GLYPHS_PER_ROW * 8, code / GLYPHS_PER_ROW * 8);
        for (y, row) in glyph.iter().enumerate() {
            for x in 0..8 {
                if row >> x & 1 == 1 {
                    atlas[(top + y) * ATLAS_SIZE[0] as usize + left + x] = 255;
                }
            }
        }
    }
    atlas
}

/// Splits text into lines of at most `columns` characters without breaking words.
fn wrap(text: &str, columns: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("starts with one line");
        if !line.is_empty() && line.len() + 1 + word.len() > columns {
            lines.push(word.to_string());
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    lines
}

struct Canvas {
    out: Vec<HudVertex>,
    batches: Vec<HudBatch>,
    size: Vec2,
    /// Screen pixels per font pixel.
    scale: f32,
}

impl Canvas {
    fn quad(&mut self, picture: Option<&str>, at: Vec2, size: Vec2, uv: [Vec2; 2], color: [f32; 4]) {
        let corner = |x: f32, y: f32| HudVertex {
            position: (at + size * Vec2::new(x, y)).to_array(),
            uv: (uv[0] + (uv[1] - uv[0]) * Vec2::new(x, y)).to_array(),
            color,
        };
        let [a, b, c, d] = [corner(0.0, 0.0), corner(1.0, 0.0), corner(1.0, 1.0), corner(0.0, 1.0)];
        let start = self.out.len() as u32;
        self.out.extend([a, b, c, a, c, d]);
        match self.batches.last_mut() {
            Some(last) if last.picture.as_deref() == picture => last.vertices.end = start + 6,
            _ => self.batches.push(HudBatch { picture: picture.map(str::to_string), vertices: start..start + 6 }),
        }
    }

    fn rect(&mut self, at: Vec2, size: Vec2, color: [f32; 4]) {
        self.quad(None, at, size, [Vec2::splat(-1.0); 2], color);
    }

    fn text(&mut self, at: Vec2, scale: f32, color: [f32; 4], text: &str) {
        let atlas = Vec2::new(ATLAS_SIZE[0] as f32, ATLAS_SIZE[1] as f32);
        for (i, ch) in text.chars().enumerate() {
            let code = if ch.is_ascii() { ch as usize } else { '?' as usize };
            let cell = Vec2::new((code % GLYPHS_PER_ROW) as f32, (code / GLYPHS_PER_ROW) as f32) * 8.0;
            let left = at + Vec2::new(i as f32 * 8.0 * scale, 0.0);
            self.quad(None, left, Vec2::splat(8.0 * scale), [cell / atlas, (cell + 8.0) / atlas], color);
        }
    }

    fn text_shadowed(&mut self, at: Vec2, scale: f32, color: [f32; 4], text: &str) {
        self.text(at + Vec2::splat(scale), scale, INK, text);
        self.text(at, scale, color, text);
    }

    fn centred(&mut self, y: f32, scale: f32, color: [f32; 4], text: &str) {
        let width = text.chars().count() as f32 * 8.0 * scale;
        self.text_shadowed(Vec2::new((self.size.x - width) * 0.5, y), scale, color, text);
    }

    fn bar(&mut self, at: Vec2, size: Vec2, fraction: f32, color: [f32; 4]) {
        let border = Vec2::splat(self.scale);
        self.rect(at - border, size + border * 2.0, INK);
        self.rect(at, Vec2::new(size.x * fraction.clamp(0.0, 1.0), size.y), color);
    }
}

/// Lays out the whole HUD, and the game's own display over it, for a target of `width` by `height` pixels.
pub fn layout(frame: &RenderFrame, width: u32, height: u32) -> (Vec<HudVertex>, Vec<HudBatch>) {
    let size = Vec2::new(width as f32, height as f32);
    let scale = (size.y / 360.0).round().max(1.0);
    let mut canvas = Canvas { out: Vec::new(), batches: Vec::new(), size, scale };

    for (at, fraction, team) in &frame.health_bars {
        // Full bars are clutter, and the hero's own is drawn in the corner.
        if *fraction >= 1.0 || *team == 0 {
            continue;
        }
        if let Some(at) = frame.camera.pixel_of(*at, size) {
            let bar = Vec2::new(22.0, 2.0) * scale;
            canvas.bar((at - Vec2::new(bar.x * 0.5, 0.0)).round(), bar, *fraction, BLOOD);
        }
    }

    let margin = 10.0 * scale;
    if let Some((_, health, _)) = frame.health_bars.iter().find(|(_, _, team)| *team == 0) {
        let at = Vec2::new(margin, size.y - margin - 6.0 * scale);
        canvas.bar(at, Vec2::new(90.0, 6.0) * scale, *health, LEAF);
    }
    if let Some(stage) = &frame.stage {
        stage_hud(&mut canvas, stage, margin);
    }
    if frame.inspector.as_ref().is_some_and(|i| i.visible) {
        inspector(&mut canvas, frame, margin);
    }
    for item in &frame.display {
        match item {
            DisplayItem::Box { at, size, color } => canvas.rect(*at, *size, *color),
            DisplayItem::Text { at, scale, color, text } => canvas.text(*at, *scale, *color, text),
            DisplayItem::Picture { at, size, texture, uv: [left, top, right, bottom], tint } => {
                canvas.quad(Some(texture), *at, *size, [Vec2::new(*left, *top), Vec2::new(*right, *bottom)], *tint);
            }
        }
    }
    (canvas.out, canvas.batches)
}

fn stage_hud(canvas: &mut Canvas, stage: &StageStrand, margin: f32) {
    let (size, scale) = (canvas.size, canvas.scale);
    for i in 0..stage.lantern_total {
        let at = Vec2::new(margin + i as f32 * 14.0 * scale, margin);
        let lit = i < stage.lit_count;
        canvas.rect(at, Vec2::new(10.0, 12.0) * scale, INK);
        let flame = if lit { EMBER } else { DIM };
        canvas.rect(at + Vec2::new(2.0, 3.0) * scale, Vec2::new(6.0, 7.0) * scale, flame);
        canvas.rect(at + Vec2::new(-1.0, 0.0) * scale, Vec2::new(12.0, 2.0) * scale, CREAM);
    }
    if !stage.objective.is_empty() {
        let y = margin + if stage.lantern_total > 0 { 18.0 * scale } else { 0.0 };
        canvas.text_shadowed(Vec2::new(margin, y), scale, CREAM, &stage.objective);
    }
    if let Some(boss) = &stage.boss {
        let bar = Vec2::new(220.0, 6.0) * scale;
        // Below the objective, which can be long enough to reach the middle.
        let top = margin + 34.0 * scale;
        let at = Vec2::new((size.x - bar.x) * 0.5, top + 12.0 * scale);
        canvas.centred(top, scale, CREAM, &boss.name);
        canvas.bar(at, bar, boss.health, if boss.immune { GLOOM } else { BLOOD });
        if boss.immune {
            canvas.centred(at.y + 10.0 * scale, scale, CREAM, "Untouchable outside lantern light");
        }
    }

    let card = stage.cards.front();
    if let Some(prompt) = stage.prompt.as_ref().filter(|_| card.is_none_or(|c| !c.holds_input)) {
        let y = size.y * 0.66;
        canvas.centred(y, scale, CREAM, &prompt.text);
        if prompt.progress > 0.0 {
            let bar = Vec2::new(80.0, 4.0) * scale;
            canvas.bar(Vec2::new((size.x - bar.x) * 0.5, y + 12.0 * scale), bar, prompt.progress, EMBER);
        }
    }
    if let Some(card) = card {
        // The card is 24 wider than its text, and keeps clear of both edges of a narrow view.
        let columns = ((size.x / scale - 32.0) / 8.0).floor().clamp(16.0, 52.0);
        let lines = wrap(&card.text, columns as usize);
        let hint = if card.holds_input { 14.0 } else { 0.0 };
        let paper = Vec2::new(columns * 8.0 + 24.0, 26.0 + lines.len() as f32 * 11.0 + hint) * scale;
        let at = Vec2::new((size.x - paper.x) * 0.5, size.y - paper.y - 24.0 * scale);
        canvas.rect(at + Vec2::splat(2.0 * scale), paper, INK);
        canvas.rect(at, paper, PAPER);
        canvas.rect(at, Vec2::new(3.0 * scale, paper.y), BLOOD);
        let left = at + Vec2::new(12.0, 8.0) * scale;
        canvas.text(left, scale, BLOOD, &card.speaker);
        for (i, line) in lines.iter().enumerate() {
            canvas.text(left + Vec2::new(0.0, 13.0 + i as f32 * 11.0) * scale, scale, PAPER_INK, line);
        }
        if card.holds_input {
            let label = "[F] continue";
            let x = paper.x - (label.len() as f32 * 8.0 + 10.0) * scale;
            canvas.text(at + Vec2::new(x, paper.y - 12.0 * scale), scale, BLOOD, label);
        }
    }
}

fn inspector(canvas: &mut Canvas, frame: &RenderFrame, margin: f32) {
    let Some(info) = &frame.inspector else {
        return;
    };
    let scale = (canvas.scale * 0.5).max(1.0);
    let lines = [
        format!("{:.0} fps  {:.1} ms", info.fps, info.frame_ms),
        format!("{} wefts, {}", info.active_system_count, if info.loom_taut { "taut" } else { "TENSION" }),
        format!("{} warps, {} lights", frame.entity_count, frame.lighting.point_lights.len()),
        format!("focus {:+.1}  blur {:+.2}  sun {:+.1}", info.focus_distance_delta, info.aperture_blur_delta, info.sun_intensity_delta),
    ];
    let columns = lines.iter().map(String::len).max().unwrap_or(0) as f32;
    let panel = Vec2::new(columns * 8.0 + 12.0, lines.len() as f32 * 11.0 + 9.0) * scale;
    let at = Vec2::new(canvas.size.x - panel.x - margin, margin);
    canvas.rect(at, panel, INK);
    for (i, line) in lines.iter().enumerate() {
        canvas.text(at + Vec2::new(6.0, 6.0 + i as f32 * 11.0) * scale, scale, CREAM, line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lines_wrap_between_words() {
        let lines = wrap("The gloom took the light from this place", 16);
        assert_eq!(lines, ["The gloom took", "the light from", "this place"]);
    }

    #[test]
    fn health_bars_follow_their_owner_in_a_tall_window() {
        let mut frame = crate::RenderLoom::hd2d_pipeline().extract_frame(&saan_core::World::new());
        let at = glam::Vec3::new(1.5, 1.0, 0.0);
        frame.health_bars = vec![(at, 0.5, 1)];
        let (vertices, _) = layout(&frame, 600, 900);
        frame.camera.aspect_ratio = 600.0 / 900.0;
        let x = (frame.camera.view_projection_matrix().project_point3(at).x * 0.5 + 0.5) * 600.0;
        // The first two corners are the ends of the bar's border.
        let middle = (vertices[0].position[0] + vertices[1].position[0]) * 0.5;
        assert!((middle - x).abs() <= 1.0, "{middle} is not {x}");
    }

    #[test]
    fn the_atlas_holds_upright_glyphs() {
        let atlas = font_atlas();
        let lit = |code: usize, x: usize, y: usize| atlas[(code / 16 * 8 + y) * 128 + code % 16 * 8 + x] == 255;
        // The top bar of an 'L' is empty and its foot is not.
        assert!(!lit('L' as usize, 5, 0) && lit('L' as usize, 5, 6));
    }
}
