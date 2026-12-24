//! # `saan_audio` — Pure-Rust Audio Playback Engine for Saan
//!
//! Plays one-off sounds for [`GameplayEvent::AudioCue`] and keeps a mix of looping music, ambience and
//! emitters in step with the scene's [`StageStrand`]. Without a sound device everything still runs, silently.

pub mod synth;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use rodio::source::{ChannelVolume, UniformSourceIterator};
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};
use saan_core::{
    Access, AudioEmitter3D, EventWeftStrand, GameplayEvent, Loom, LoomError, StageStrand, WeftSystem, World,
};

const MUSIC_VOLUME: f32 = 0.55;
/// Time for music and ambience to fade fully in or out; two tracks overlap for this long.
const CROSSFADE_SECONDS: f32 = 1.8;
const EMITTER_FADE_SECONDS: f32 = 0.25;
const MIX_RATE: u32 = 44_100;

/// One looping sound that should be audible now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoopLevel {
    /// Left and right gain.
    pub gain: [f32; 2],
    pub fade_seconds: f32,
}

/// Every loop that should be playing, by sound id.
pub type Mix = BTreeMap<String, LoopLevel>;

/// Works out the music and ambience for the scene's current state.
pub fn stage_mix(stage: &StageStrand) -> Mix {
    let level = |volume: f32| LoopLevel { gain: [volume; 2], fade_seconds: CROSSFADE_SECONDS };
    let mut mix = Mix::new();
    if let Some(sound) = stage.tracks.get(&stage.track) {
        mix.insert(sound.clone(), level(MUSIC_VOLUME));
    }
    for layer in &stage.ambience {
        mix.insert(layer.sound.clone(), level(layer.volume));
    }
    if let Some(layer) = &stage.lantern_layer {
        for n in 1..=stage.lit_count {
            mix.insert(layer.sound.replace("{n}", &n.to_string()), level(layer.volume));
        }
    }
    mix
}

/// The stage mix plus every looping emitter in earshot.
fn world_mix(world: &World) -> Mix {
    let mut mix = world.query::<StageStrand>().next().map(|(_, stage)| stage_mix(stage)).unwrap_or_default();
    for (_, emitter) in world.query::<AudioEmitter3D>().filter(|(_, e)| e.looping) {
        let gain = emitter.current_stereo_gain;
        if gain.iter().any(|g| *g > 0.005) {
            let entry = mix
                .entry(emitter.sound_id.clone())
                .or_insert(LoopLevel { gain: [0.0; 2], fade_seconds: EMITTER_FADE_SECONDS });
            // Several emitters of one sound share a voice, at the loudest of their levels.
            entry.gain = [entry.gain[0].max(gain[0]), entry.gain[1].max(gain[1])];
        }
    }
    mix
}

/// Commands sent to the background audio thread.
#[derive(Debug, Clone)]
pub enum AudioCommand {
    PlaySpatialSfx { sound_id: String, stereo_gain: [f32; 2] },
    SetMix(Mix),
    SetPaused(bool),
}

/// Target gain of a playing loop, shared with the audio callback.
struct VoiceGain([AtomicU32; 2]);

impl VoiceGain {
    fn set(&self, gain: [f32; 2]) {
        for (slot, value) in self.0.iter().zip(gain) {
            slot.store(value.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
        }
    }

    fn get(&self, ear: usize) -> f32 {
        f32::from_bits(self.0[ear].load(Ordering::Relaxed))
    }
}

/// A stereo source whose gain glides towards its target. It ends once it has faded to silence.
struct Fading<S> {
    inner: S,
    target: Arc<VoiceGain>,
    gain: [f32; 2],
    step: f32,
    ear: usize,
}

impl<S: Iterator<Item = f32>> Iterator for Fading<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let ear = self.ear;
        self.ear ^= 1;
        let target = self.target.get(ear);
        self.gain[ear] += (target - self.gain[ear]).clamp(-self.step, self.step);
        if ear == 0 && self.gain == [0.0; 2] && target == 0.0 && self.target.get(1) == 0.0 {
            return None;
        }
        Some(self.inner.next()? * self.gain[ear])
    }
}

impl<S: Iterator<Item = f32>> Source for Fading<S> {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        2
    }

    fn sample_rate(&self) -> u32 {
        MIX_RATE
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// State of the audio thread.
struct Mixer {
    device: OutputStreamHandle,
    root: PathBuf,
    sounds: HashMap<String, Option<Arc<[u8]>>>,
    loops: HashMap<String, (Sink, Arc<VoiceGain>)>,
    effects: Vec<Sink>,
}

impl Mixer {
    /// Encoded bytes of a sound, from the synthesiser or `assets/`. Missing files are reported once.
    fn bytes(&mut self, id: &str) -> Option<Arc<[u8]>> {
        let root = &self.root;
        let load = || {
            let loaded = synth::wav(id).map_or_else(|| fs::read(root.join(id)), Ok);
            loaded.inspect_err(|err| eprintln!("[Saan Audio] {id}: {err}")).ok().map(Arc::from)
        };
        self.sounds.entry(id.to_string()).or_insert_with(load).clone()
    }

    fn play(&mut self, id: &str, gain: [f32; 2]) {
        self.effects.retain(|sink| !sink.empty());
        if gain[0].max(gain[1]) < 0.005 {
            return;
        }
        if let Some(bytes) = self.bytes(id)
            && let Ok(source) = Decoder::new(Cursor::new(bytes))
            && let Ok(sink) = Sink::try_new(&self.device)
        {
            // Downmix to mono, then apply per-ear gains so left/right placement is audible.
            sink.append(ChannelVolume::new(source, gain.map(|g| g.clamp(0.0, 2.0)).to_vec()));
            self.effects.push(sink);
        }
    }

    fn set_mix(&mut self, mix: &Mix) {
        self.loops.retain(|_, (sink, _)| !sink.empty());
        for (id, (_, gain)) in &self.loops {
            gain.set(mix.get(id).map_or([0.0; 2], |level| level.gain));
        }
        for (id, level) in mix {
            if self.loops.contains_key(id) {
                continue;
            }
            if let Some(bytes) = self.bytes(id)
                && let Ok(source) = Decoder::new_looped(Cursor::new(bytes))
                && let Ok(sink) = Sink::try_new(&self.device)
            {
                let target = Arc::new(VoiceGain([AtomicU32::new(0), AtomicU32::new(0)]));
                target.set(level.gain);
                sink.append(Fading {
                    inner: UniformSourceIterator::<_, f32>::new(source, 2, MIX_RATE),
                    target: Arc::clone(&target),
                    gain: [0.0; 2],
                    step: 1.0 / (level.fade_seconds * MIX_RATE as f32),
                    ear: 0,
                });
                self.loops.insert(id.clone(), (sink, target));
            }
        }
    }

    fn set_paused(&self, paused: bool) {
        for sink in self.loops.values().map(|(sink, _)| sink).chain(&self.effects) {
            if paused { sink.pause() } else { sink.play() }
        }
    }
}

/// Handle to the audio thread.
#[derive(Clone)]
pub struct AudioEngine {
    tx: Sender<AudioCommand>,
}

impl AudioEngine {
    /// Opens the default output device on a dedicated thread. Sound files are read relative to `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let (tx, rx) = channel::<AudioCommand>();
        let root = root.into();
        std::thread::Builder::new()
            .name("saan-audio".to_string())
            .spawn(move || run_mixer(root, &rx))
            .expect("Failed to spawn saan-audio worker thread");
        Self { tx }
    }

    /// Plays a sound once with the given `[left, right]` gain.
    pub fn play_spatial_sfx(&self, sound_id: &str, stereo_gain: [f32; 2]) {
        let _ = self.tx.send(AudioCommand::PlaySpatialSfx { sound_id: sound_id.to_string(), stereo_gain });
    }

    /// Crossfades to a new set of loops.
    pub fn set_mix(&self, mix: Mix) {
        let _ = self.tx.send(AudioCommand::SetMix(mix));
    }

    pub fn set_paused(&self, paused: bool) {
        let _ = self.tx.send(AudioCommand::SetPaused(paused));
    }
}

fn run_mixer(root: PathBuf, commands: &Receiver<AudioCommand>) {
    let (_stream, device) = match OutputStream::try_default() {
        Ok(opened) => opened,
        Err(e) => {
            eprintln!("[Saan Audio] No audio output device ({e}); running silently");
            return;
        }
    };
    let mut mixer =
        Mixer { device, root, sounds: HashMap::new(), loops: HashMap::new(), effects: Vec::new() };
    while let Ok(command) = commands.recv() {
        match command {
            AudioCommand::PlaySpatialSfx { sound_id, stereo_gain } => mixer.play(&sound_id, stereo_gain),
            AudioCommand::SetMix(mix) => mixer.set_mix(&mix),
            AudioCommand::SetPaused(paused) => mixer.set_paused(paused),
        }
    }
}

/// Weft system that sends the tick's sounds and the current mix to the audio thread.
pub struct AudioPlaybackWeftSystem {
    engine: AudioEngine,
    last_mix: Mix,
}

impl AudioPlaybackWeftSystem {
    pub fn with_engine(engine: AudioEngine) -> Self {
        Self { engine, last_mix: Mix::new() }
    }
}

impl WeftSystem for AudioPlaybackWeftSystem {
    fn name(&self) -> &'static str {
        "audio_playback_rodio"
    }

    fn access(&self) -> Access {
        Access::new().reads::<AudioEmitter3D>().reads::<EventWeftStrand>().reads::<StageStrand>()
    }

    fn has_outside_effects(&self) -> bool {
        true
    }

    fn weave(&mut self, world: &mut World, _dt: f32) {
        let mix = world_mix(world);
        // A looping emitter already sounds through the mix, so its arrival cue would double it.
        let looping: HashSet<&str> =
            world.query::<AudioEmitter3D>().filter(|(_, e)| e.looping).map(|(_, e)| e.sound_id.as_str()).collect();
        for (_, bus) in world.query::<EventWeftStrand>() {
            for event in &bus.current_events {
                if let GameplayEvent::AudioCue { sound_id, stereo_gain, .. } = event
                    && !looping.contains(sound_id.as_str())
                {
                    self.engine.play_spatial_sfx(sound_id, *stereo_gain);
                }
            }
        }
        if mix != self.last_mix {
            self.engine.set_mix(mix.clone());
            self.last_mix = mix;
        }
    }
}

/// Registers the audio playback Weft system onto `loom` with proper dependency ordering.
pub fn register_audio_systems(loom: &mut Loom, engine: AudioEngine) -> Result<(), LoomError> {
    loom.add_system(AudioPlaybackWeftSystem::with_engine(engine))?;
    loom.add_ordering("positional_audio_3d", "audio_playback_rodio")?;
    if loom.has_system("stage_direction") {
        loom.add_ordering("stage_direction", "audio_playback_rodio")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use saan_core::AmbienceLayer;

    #[test]
    fn synthesised_sounds_are_valid_wav_and_not_silent() {
        for id in [
            "chime", "footstep", "swing", "impact", "clink", "chip", "collapse", "cast", "gloom", "lantern_hum_1",
            "lantern_hum_3",
        ] {
            let bytes = synth::wav(&format!("synth/{id}")).unwrap();
            let peak = Decoder::new(Cursor::new(bytes)).unwrap().map(|s| s.unsigned_abs()).max().unwrap();
            assert!(peak > 1_000, "{id} is silent");
        }
        assert!(synth::wav("synth/nope").is_none());
        assert!(synth::wav("audio/chime.ogg").is_none());
    }

    #[test]
    fn each_progress_state_selects_its_track_and_layers() {
        let layer = |sound: &str, volume| AmbienceLayer { sound: sound.into(), volume };
        let mut stage = StageStrand {
            tracks: ["explore", "combat", "finale", "dawn"].map(|t| (t.to_string(), format!("{t}.ogg"))).into(),
            ambience: vec![layer("wind.ogg", 0.4), layer("pond.ogg", 0.3)],
            lantern_layer: Some(layer("synth/lantern_hum_{n}", 0.2)),
            ..Default::default()
        };
        for (track, lit) in [("explore", 0), ("combat", 1), ("finale", 3), ("dawn", 3)] {
            stage.track = track.into();
            stage.lit_count = lit;
            let mix = stage_mix(&stage);
            assert_eq!(mix.len(), 3 + lit as usize, "{track}");
            assert_eq!(mix[&format!("{track}.ogg")].gain, [MUSIC_VOLUME; 2]);
            assert_eq!(mix.contains_key("synth/lantern_hum_3"), lit == 3);
        }
    }

    #[test]
    fn a_voice_glides_to_its_target_and_ends_when_faded_out() {
        let target = Arc::new(VoiceGain([AtomicU32::new(0), AtomicU32::new(0)]));
        target.set([1.0, 0.5]);
        let mut voice =
            Fading { inner: std::iter::repeat(1.0), target: Arc::clone(&target), gain: [0.0; 2], step: 0.1, ear: 0 };
        let rising: Vec<f32> = voice.by_ref().take(40).collect();
        assert!((rising[0] - 0.1).abs() < 1e-6);
        assert_eq!(rising[38..], [1.0, 0.5]);
        target.set([0.0, 0.0]);
        assert!((18..=24).contains(&voice.count()));
    }

    #[test]
    fn audio_engine_handles_headless_gracefully() {
        let engine = AudioEngine::new(".");
        engine.play_spatial_sfx("synth/chime", [0.0, 0.0]);
        engine.set_mix(Mix::new());
        engine.set_paused(true);
    }
}
