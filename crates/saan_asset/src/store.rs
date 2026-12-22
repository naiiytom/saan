//! The Asset Store: every loaded Splint, by its path relative to the project's `assets/` folder.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use glam::{Vec3, Vec4};
use saan_core::{
    EntityBlueprint, FlipClip, FlipbookStrand, MeshPrimitive, PatternLibrary, ScenePattern, Sprite25D, World,
};

use crate::{AsepriteSheet, AssetError, MeshAssetData, RgbaTexture, VoxModel};

/// Files the engine itself draws, on top of whatever a scene names.
pub const ENGINE_ASSETS: [&str; 3] =
    ["sprites/slash.png", "sprites/spirit_wisp.png", "sprites/gloom_orb.png"];

/// Sounds under this prefix are synthesised by the audio engine, so they have no file.
const SYNTH_PREFIX: &str = "synth/";
/// Asking for `<image>#normal` returns a normal map derived from that image.
const NORMAL_SUFFIX: &str = "#normal";

#[derive(Debug, Clone)]
pub struct TextureSplint {
    pub image: RgbaTexture,
    /// Changes whenever the pixels do, so the renderer knows to upload again.
    pub version: u64,
}

#[derive(Debug, Clone)]
pub struct VoxSplint {
    pub model: VoxModel,
    pub version: u64,
}

type SheetClips = (u32, u32, BTreeMap<String, FlipClip>);

/// A file that changed on disk and was loaded again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetChange {
    pub path: String,
    /// The change affects play (prop shapes, clip timing), so recorded history no longer applies.
    pub restarts_spool: bool,
}

/// Owns every loaded asset. A file that fails to load is reported once and replaced by a placeholder;
/// a file that breaks while running keeps its last good version.
pub struct AssetStore {
    root: PathBuf,
    textures: HashMap<String, Arc<TextureSplint>>,
    voxels: HashMap<String, Arc<VoxSplint>>,
    meshes: HashMap<String, Arc<MeshAssetData>>,
    clips: HashMap<String, SheetClips>,
    /// Files being watched, with the time each was last written.
    watched: BTreeMap<String, Option<SystemTime>>,
    errors: BTreeMap<String, String>,
    next_version: u64,
}

impl AssetStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            textures: HashMap::new(),
            voxels: HashMap::new(),
            meshes: HashMap::new(),
            clips: HashMap::new(),
            watched: BTreeMap::new(),
            errors: BTreeMap::new(),
            next_version: 1,
        }
    }

    /// Finds the `assets/` folder by walking up from the scene file, then from the working directory.
    pub fn for_scene(scene: Option<&Path>) -> Self {
        let find = |start: PathBuf| {
            start.ancestors().find_map(|dir| {
                if dir.file_name().is_some_and(|n| n == "assets") {
                    return Some(dir.to_path_buf());
                }
                Some(dir.join("assets")).filter(|a| a.is_dir())
            })
        };
        let scene_dir = scene.and_then(|p| fs::canonicalize(p).ok());
        let root = scene_dir.and_then(find).or_else(|| find(std::env::current_dir().ok()?));
        Self::new(root.unwrap_or_else(|| PathBuf::from("assets")))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Everything that failed to load so far, by path.
    pub fn errors(&self) -> &BTreeMap<String, String> {
        &self.errors
    }

    /// Loads every asset the scene and the engine need. Problems end up in [`Self::errors`].
    pub fn load_scene(&mut self, pattern: &ScenePattern) {
        for path in scene_assets(pattern) {
            self.load(&path);
        }
    }

    fn load(&mut self, path: &str) {
        match path.rsplit('.').next().unwrap_or_default() {
            "png" => drop(self.texture(path)),
            "vox" => drop(self.voxel(path)),
            "obj" | "gltf" => drop(self.mesh(path)),
            "ogg" | "wav" | "rhai" => {
                if let Err(err) = fs::metadata(self.root.join(path)) {
                    self.report(path, &err.into());
                }
            }
            _ => self.report(path, &AssetError::Unsupported("unknown file type".into())),
        }
    }

    fn report(&mut self, path: &str, err: &AssetError) {
        if self.errors.insert(path.to_string(), err.to_string()).is_none() {
            eprintln!("[Saan Asset] {path}: {err}");
        }
    }

    fn bump(&mut self) -> u64 {
        self.next_version += 1;
        self.next_version
    }

    fn watch(&mut self, path: &str) {
        let modified = modified(&self.root.join(path));
        self.watched.insert(path.to_string(), modified);
    }

    /// An image, or a normal map derived from one with `<image>#normal`.
    pub fn texture(&mut self, id: &str) -> Arc<TextureSplint> {
        if let Some(found) = self.textures.get(id) {
            return Arc::clone(found);
        }
        let image = if let Some(base) = id.strip_suffix(NORMAL_SUFFIX) {
            self.texture(base).image.derive_normals()
        } else {
            self.watch(id);
            let loaded = read_png(&self.root.join(id)).unwrap_or_else(|err| {
                self.report(id, &err);
                RgbaTexture::placeholder()
            });
            self.load_clips(id);
            loaded
        };
        let splint = Arc::new(TextureSplint { image, version: self.bump() });
        self.textures.insert(id.to_string(), Arc::clone(&splint));
        splint
    }

    /// Reads the optional Aseprite `.json` next to a sprite sheet.
    fn load_clips(&mut self, image: &str) {
        let Some(sheet) = image.strip_suffix(".png").map(|stem| format!("{stem}.json")) else {
            return;
        };
        let path = self.root.join(&sheet);
        if !path.exists() {
            return;
        }
        self.watch(&sheet);
        match AsepriteSheet::load_from_file(&path) {
            Ok(parsed) => {
                self.clips.insert(image.to_string(), parsed.clips());
                self.errors.remove(&sheet);
            }
            Err(err) => self.report(&sheet, &err),
        }
    }

    pub fn voxel(&mut self, path: &str) -> Arc<VoxSplint> {
        if let Some(found) = self.voxels.get(path) {
            return Arc::clone(found);
        }
        self.watch(path);
        let model = VoxModel::load_from_file(&self.root.join(path)).unwrap_or_else(|err| {
            self.report(path, &err);
            placeholder_voxels()
        });
        let splint = Arc::new(VoxSplint { model, version: self.bump() });
        self.voxels.insert(path.to_string(), Arc::clone(&splint));
        splint
    }

    /// An `.obj` or `.gltf` mesh (geometry only).
    pub fn mesh(&mut self, path: &str) -> Arc<MeshAssetData> {
        if let Some(found) = self.meshes.get(path) {
            return Arc::clone(found);
        }
        // shortcut: .obj/.gltf edits need a restart, watch them when a scene uses one while authoring.
        let loaded = fs::read_to_string(self.root.join(path)).map_err(AssetError::from).and_then(|raw| {
            if path.ends_with(".gltf") {
                MeshAssetData::from_gltf_str(path, &raw)
            } else {
                MeshAssetData::from_obj_str(path, &raw)
            }
        });
        let mesh = Arc::new(loaded.unwrap_or_else(|err| {
            self.report(path, &err);
            placeholder_voxels().to_greedy_mesh(1.0, Vec3::new(0.5, 0.0, 0.5))
        }));
        self.meshes.insert(path.to_string(), Arc::clone(&mesh));
        mesh
    }

    /// Gives every flipbook, in the World and in its Pattern library, the clips of its sprite sheet.
    pub fn apply_clips(&mut self, world: &mut World) {
        let sheets: Vec<_> = world
            .query_pair::<FlipbookStrand, Sprite25D>()
            .into_iter()
            .map(|(e, _, sprite)| (e, sprite.texture_id.clone()))
            .collect();
        for (entity, sheet) in sheets {
            if let Some(flipbook) = world.get_strand_mut::<FlipbookStrand>(entity) {
                self.clip_flipbook(&sheet, flipbook);
            }
        }
        for (_, library) in world.query_mut::<PatternLibrary>() {
            for prefab in library.0.values_mut() {
                if let (Some(sprite), Some(flipbook)) = (&prefab.sprite_25d, &mut prefab.flipbook) {
                    self.clip_flipbook(&sprite.texture_id, flipbook);
                }
            }
        }
    }

    /// Removes clip timing that came from a sprite sheet, so saving a scene doesn't copy it into the scene file.
    pub fn strip_clips(&self, pattern: &mut ScenePattern) {
        for blueprint in pattern.entities.iter_mut().chain(pattern.prefabs.values_mut()) {
            if let (Some(sprite), Some(flipbook)) = (&blueprint.sprite_25d, &mut blueprint.flipbook)
                && self.clips.contains_key(&sprite.texture_id)
            {
                flipbook.clips.clear();
                flipbook.clip.clear();
            }
        }
    }

    fn clip_flipbook(&mut self, sheet: &str, flipbook: &mut FlipbookStrand) {
        self.texture(sheet);
        if let Some((columns, rows, clips)) = self.clips.get(sheet) {
            flipbook.columns = *columns;
            flipbook.rows = *rows;
            flipbook.clips = clips.clone();
            let playing = std::mem::take(&mut flipbook.clip);
            flipbook.play(if playing.is_empty() { "idle" } else { &playing });
        }
    }

    /// Reloads files that changed on disk. Call about twice a second.
    pub fn poll_reload(&mut self) -> Vec<AssetChange> {
        let changed: Vec<String> = self
            .watched
            .iter()
            .filter(|(path, seen)| {
                let now = modified(&self.root.join(path));
                now.is_some() && now != **seen
            })
            .map(|(path, _)| path.clone())
            .collect();

        let mut reloaded = Vec::new();
        for path in changed {
            self.watch(&path);
            self.errors.remove(&path);
            let full = self.root.join(&path);
            let result = if path.ends_with(".vox") {
                VoxModel::load_from_file(&full).map(|model| {
                    let version = self.bump();
                    self.voxels.insert(path.clone(), Arc::new(VoxSplint { model, version }));
                })
            } else if path.ends_with(".json") {
                self.load_clips(&path.replace(".json", ".png"));
                Ok(())
            } else {
                read_png(&full).map(|image| {
                    self.textures.remove(&format!("{path}{NORMAL_SUFFIX}"));
                    let version = self.bump();
                    self.textures.insert(path.clone(), Arc::new(TextureSplint { image, version }));
                })
            };
            match result {
                Ok(()) => {
                    let restarts_spool = !path.ends_with(".png");
                    reloaded.push(AssetChange { path, restarts_spool });
                }
                Err(err) => self.report(&path, &err),
            }
        }
        reloaded
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn read_png(path: &Path) -> Result<RgbaTexture, AssetError> {
    RgbaTexture::from_png_bytes(&fs::read(path)?)
}

fn placeholder_voxels() -> VoxModel {
    let mut model = VoxModel::new("missing", 1, 1, 1);
    model.palette[0] = [255, 0, 255, 255];
    model.voxels.push(crate::VoxelPoint { x: 0, y: 0, z: 0, color_index: 1 });
    model
}

/// Path of every file the scene and the engine need, relative to `assets/`.
pub fn scene_assets(pattern: &ScenePattern) -> BTreeSet<String> {
    let mut found: BTreeSet<String> = ENGINE_ASSETS.iter().map(|p| p.to_string()).collect();
    for blueprint in pattern.entities.iter().chain(pattern.prefabs.values()) {
        collect(blueprint, &mut found);
    }
    found
        .iter()
        .filter(|path| !path.starts_with(SYNTH_PREFIX))
        // A derived normal map comes from the image file itself.
        .map(|path| path.trim_end_matches(NORMAL_SUFFIX).to_string())
        .collect()
}

fn collect(blueprint: &EntityBlueprint, found: &mut BTreeSet<String>) {
    let mut add = |path: &Option<String>| found.extend(path.iter().cloned());
    if let Some(sprite) = &blueprint.sprite_25d {
        add(&Some(sprite.texture_id.clone()));
        add(&sprite.normal_map_id);
        add(&sprite.emissive_map_id);
    }
    if let Some(mesh) = &blueprint.mesh_3d {
        add(&mesh.material.albedo_map_id);
        add(&mesh.material.normal_map_id);
        add(&mesh.material.emissive_map_id);
        if let MeshPrimitive::Asset { path } | MeshPrimitive::Voxel { path, .. } = &mesh.primitive {
            add(&Some(path.clone()));
        }
    }
    if let Some(emitter) = &blueprint.audio_emitter {
        add(&Some(emitter.sound_id.clone()));
    }
    if let Some(script) = blueprint.script.as_ref().filter(|s| s.inline_source.is_none()) {
        add(&Some(script.script_path.clone()));
    }
    if let Some(stage) = &blueprint.stage {
        found.extend(stage.tracks.values().cloned());
        found.extend(stage.ambience.iter().chain(&stage.lantern_layer).map(|layer| layer.sound.replace("{n}", "1")));
    }
}

impl VoxSplint {
    /// The model as a mesh standing on its base, with `chips` carved out.
    pub fn to_mesh(&self, scale: f32, chips: &[Vec4]) -> MeshAssetData {
        self.model.to_chipped_mesh(scale, Vec3::new(0.5, 0.0, 0.5), chips)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn project_assets() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets")
    }

    fn scenes() -> Vec<(PathBuf, ScenePattern)> {
        fs::read_dir(project_assets().join("scenes"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .map(|path| (path.clone(), ScenePattern::load_from_file(&path).unwrap()))
            .collect()
    }

    #[test]
    fn every_shipped_scene_loads_without_placeholders() {
        for (path, pattern) in scenes() {
            let mut store = AssetStore::for_scene(Some(&path));
            store.load_scene(&pattern);
            assert!(store.errors().is_empty(), "{}: {:#?}", path.display(), store.errors());
        }
    }

    #[test]
    fn every_used_asset_has_a_cc0_credit() {
        #[derive(serde::Deserialize)]
        struct Credit {
            file: String,
            title: String,
            author: String,
            source: String,
            licence: String,
        }
        let raw = fs::read_to_string(project_assets().join("credits.json")).unwrap();
        let credits: Vec<Credit> = serde_json::from_str(&raw).unwrap();
        for c in &credits {
            assert_eq!(c.licence, "CC0-1.0", "{}", c.file);
            assert!(!c.title.is_empty() && !c.author.is_empty() && c.source.starts_with("https://"), "{}", c.file);
        }
        for (_, pattern) in scenes() {
            for asset in scene_assets(&pattern).iter().filter(|a| !a.ends_with(".rhai")) {
                assert!(credits.iter().any(|c| c.file == *asset), "{asset} has no entry in credits.json");
            }
        }
    }

    #[test]
    fn missing_files_are_reported_and_drawn_as_placeholders() {
        let mut store = AssetStore::new(project_assets());
        assert_eq!(store.texture("sprites/nope.png").image.width, 8);
        store.voxel("voxels/nope.vox");
        assert_eq!(store.errors().keys().collect::<Vec<_>>(), ["sprites/nope.png", "voxels/nope.vox"]);
    }

    #[test]
    fn a_broken_edit_keeps_the_last_good_texture_until_it_is_fixed() {
        let root = std::env::temp_dir().join(format!("saan_store_{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let file = root.join("a.png");
        let write = |bytes: &[u8], age: u64| {
            fs::write(&file, bytes).unwrap();
            let time = SystemTime::now() - Duration::from_secs(age);
            fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
        };
        let sprite = |name: &str| fs::read(project_assets().join("sprites").join(name)).unwrap();

        write(&sprite("lily.png"), 30);
        let mut store = AssetStore::new(&root);
        let first = store.texture("a.png");
        let first_normal = store.texture("a.png#normal").version;
        assert!(store.poll_reload().is_empty());

        write(b"not a png", 20);
        assert!(store.poll_reload().is_empty());
        assert_eq!(store.texture("a.png").version, first.version);
        assert!(store.errors().contains_key("a.png"));

        write(&sprite("slash.png"), 10);
        assert_eq!(store.poll_reload(), [AssetChange { path: "a.png".into(), restarts_spool: false }]);
        assert_eq!(store.texture("a.png").image.width, 40);
        assert_ne!(store.texture("a.png#normal").version, first_normal);
        assert!(store.errors().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn flipbooks_get_their_clips_from_the_sheet() {
        let mut world = World::new();
        let hero = world.spawn();
        world
            .weave_strand(hero, Sprite25D { texture_id: "sprites/hero.png".into(), ..Default::default() })
            .weave_strand(hero, FlipbookStrand::default());
        AssetStore::new(project_assets()).apply_clips(&mut world);
        let flipbook = world.get_strand_mut::<FlipbookStrand>(hero).unwrap();
        assert_eq!((flipbook.columns, flipbook.clip.as_str()), (9, "idle"));
        flipbook.play("walk");
        assert_eq!((flipbook.start_frame, flipbook.end_frame), (4, 7));
    }
}
