//! Stage Strands: the mood, music, dialogue and prompts that a scene script directs.
//!
//! Scripts write a single [`StageStrand`]; the renderer, the HUD and the audio engine only read it.

use std::collections::{BTreeMap, VecDeque};

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::ecs::{Access, World};
use crate::loom::WeftSystem;
use crate::strands::InputStrand;

/// One time-of-day look: light, haze and colour grade.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mood {
    pub sun_color: Vec3,
    pub sun_intensity: f32,
    pub sun_direction: Vec3,
    pub ambient: Vec3,
    pub haze_color: Vec3,
    /// Haze gathered per metre of distance.
    pub haze_density: f32,
    pub exposure: f32,
    pub saturation: f32,
    pub bloom: f32,
}

impl Default for Mood {
    fn default() -> Self {
        Self {
            sun_color: Vec3::new(1.0, 0.88, 0.72),
            sun_intensity: 2.2,
            sun_direction: Vec3::new(-0.45, -0.8, -0.35),
            ambient: Vec3::new(0.22, 0.25, 0.32),
            haze_color: Vec3::new(0.14, 0.16, 0.24),
            haze_density: 0.012,
            exposure: 1.0,
            saturation: 1.0,
            bloom: 0.12,
        }
    }
}

impl Mood {
    pub fn lerp(&self, to: &Mood, t: f32) -> Mood {
        let f = |a: f32, b: f32| a + (b - a) * t;
        Mood {
            sun_color: self.sun_color.lerp(to.sun_color, t),
            sun_intensity: f(self.sun_intensity, to.sun_intensity),
            sun_direction: self.sun_direction.lerp(to.sun_direction, t),
            ambient: self.ambient.lerp(to.ambient, t),
            haze_color: self.haze_color.lerp(to.haze_color, t),
            haze_density: f(self.haze_density, to.haze_density),
            exposure: f(self.exposure, to.exposure),
            saturation: f(self.saturation, to.saturation),
            bloom: f(self.bloom, to.bloom),
        }
    }
}

/// One line of dialogue, shown as a paper card.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DialogueCard {
    pub speaker: String,
    pub text: String,
    pub seconds_left: f32,
    /// The player cannot act while the card is up, and dismisses it with interact.
    pub holds_input: bool,
}

/// An on-screen action prompt, with hold progress in `[0, 1]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Prompt {
    pub text: String,
    pub progress: f32,
}

/// The finale enemy's health bar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BossBar {
    pub name: String,
    pub health: f32,
    /// Shown differently, so the player can tell hits are doing nothing.
    pub immune: bool,
}

/// A looping background sound that is always present in the scene.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AmbienceLayer {
    pub sound: String,
    pub volume: f32,
}

/// A relightable lantern. Its light slows enemies and exposes the Gloom Warden.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LanternStrand {
    pub lit: bool,
    pub radius: f32,
}

/// Everything the scene is currently presenting to the player.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StageStrand {
    pub moods: BTreeMap<String, Mood>,
    pub mood: String,
    pub blend_from: Mood,
    /// Progress from `blend_from` to `mood`, in `[0, 1]`.
    pub blend: f32,
    pub blend_seconds: f32,

    /// Track name to sound file.
    pub tracks: BTreeMap<String, String>,
    pub track: String,
    pub ambience: Vec<AmbienceLayer>,
    /// Added once for every lit lantern.
    pub lantern_layer: Option<AmbienceLayer>,

    pub lit_count: u32,
    pub lantern_total: u32,
    pub objective: String,
    pub cards: VecDeque<DialogueCard>,
    pub prompt: Option<Prompt>,
    pub boss: Option<BossBar>,
    pub finished: bool,
    pub interact_was_down: bool,
}

impl StageStrand {
    /// The look on screen right now, part-way through a blend if one is running.
    pub fn current_mood(&self) -> Mood {
        let target = self.moods.get(&self.mood).copied().unwrap_or_default();
        self.blend_from.lerp(&target, self.blend.clamp(0.0, 1.0))
    }

    pub fn set_mood(&mut self, mood: &str, seconds: f32) {
        self.blend_from = self.current_mood();
        self.mood = mood.to_string();
        self.blend = if seconds > 0.0 { 0.0 } else { 1.0 };
        self.blend_seconds = seconds;
    }

    pub fn holds_input(&self) -> bool {
        self.cards.front().is_some_and(|c| c.holds_input)
    }
}

/// Weft system that advances mood blends and dialogue cards.
pub struct StageWeftSystem;

impl WeftSystem for StageWeftSystem {
    fn name(&self) -> &'static str {
        "stage_direction"
    }

    fn access(&self) -> Access {
        Access::new().reads::<InputStrand>().writes::<StageStrand>()
    }

    fn weave(&mut self, world: &mut World, dt: f32) {
        let interact = world.query::<InputStrand>().next().is_some_and(|(_, i)| i.interact);
        for (_, stage) in world.query_mut::<StageStrand>() {
            if stage.blend < 1.0 {
                stage.blend = (stage.blend + dt / stage.blend_seconds.max(0.001)).min(1.0);
            }
            let pressed = interact && !stage.interact_was_down;
            stage.interact_was_down = interact;
            if let Some(card) = stage.cards.front_mut() {
                card.seconds_left -= dt;
                if card.seconds_left <= 0.0 || (card.holds_input && pressed) {
                    stage.cards.pop_front();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_mood_starts_from_the_look_on_screen() {
        let dark = Mood { exposure: 0.2, ..Mood::default() };
        let mut stage = StageStrand {
            moods: [("day".into(), Mood::default()), ("night".into(), dark)].into(),
            mood: "day".into(),
            blend: 1.0,
            ..Default::default()
        };
        stage.set_mood("night", 2.0);
        assert_eq!(stage.current_mood().exposure, 1.0);
        stage.blend = 0.5;
        assert!((stage.current_mood().exposure - 0.6).abs() < 1e-5);
    }

    #[test]
    fn holding_interact_dismisses_only_one_card() {
        let card = |text: &str| DialogueCard {
            speaker: "Keeper".into(),
            text: text.into(),
            seconds_left: 60.0,
            holds_input: true,
        };
        let mut world = World::new();
        let input = world.spawn();
        world.weave_strand(input, InputStrand { interact: true, ..Default::default() });
        let stage = world.spawn();
        world.weave_strand(stage, StageStrand { cards: [card("a"), card("b")].into(), ..Default::default() });
        for _ in 0..10 {
            StageWeftSystem.weave(&mut world, 0.016);
        }
        assert_eq!(world.get_strand::<StageStrand>(stage).unwrap().cards.len(), 1);
    }
}
