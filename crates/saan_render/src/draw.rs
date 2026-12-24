//! Turns a [`RenderFrame`] into batches of instances that share one mesh and one material.

use std::collections::BTreeMap;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use saan_asset::{AssetStore, MeshAssetData};
use saan_core::{BillboardMode, MeshPrimitive};

use crate::{MeshDrawItem, RenderFrame, Sprite25DDrawItem};

/// One corner of a retained mesh, in the mesh's own space.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct MeshVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub color: [f32; 4],
    pub emissive: f32,
}

/// Everything that differs between two draws of the same mesh.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct Instance {
    pub model: [[f32; 4]; 4],
    pub tint: [f32; 4],
    pub uv_rect: [f32; 4],
    /// Emissive strength, palette glow, sway, flags.
    pub params: [f32; 4],
}

const FLAG_CARD: u32 = 1;
const FLAG_EMISSIVE_MAP: u32 = 2;
const FLAG_NO_SHADOW: u32 = 4;

/// Identifies a retained mesh. Sizes are stored as bits so they can be compared exactly.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum GeometryKey {
    /// A unit card, `x` in `[0, 1]` and `y` in `[0, 1]`.
    Card,
    Plane { size: [u32; 2], tiling: u32 },
    Cube { size: [u32; 3], tiling: u32 },
    Voxel { path: String, scale: u32, version: u64, chips: Vec<[u32; 4]> },
    Asset { path: String },
}

/// The images of one material; `None` uses a neutral default.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct MaterialKey {
    pub albedo: Option<String>,
    pub normal: Option<String>,
    pub emissive: Option<String>,
}

type Batches = BTreeMap<(GeometryKey, MaterialKey), Vec<Instance>>;

/// All draws of a frame.
#[derive(Debug, Default)]
pub struct DrawList {
    pub opaque: Batches,
    pub shadow: Batches,
    pub water: Vec<(GeometryKey, Instance)>,
    /// Height of the water surface the mirror pass reflects about.
    pub water_level: Option<f32>,
    /// See-through effects, furthest first.
    pub glow: Vec<(MaterialKey, Instance)>,
}

fn bits<const N: usize>(values: [f32; N]) -> [u32; N] {
    values.map(f32::to_bits)
}

impl DrawList {
    pub fn build(frame: &RenderFrame, assets: &mut AssetStore) -> Self {
        let mut list = Self::default();
        for item in &frame.meshes_3d {
            list.add_mesh(item, assets);
        }
        for sprite in &frame.sprites_25d {
            list.add_sprite(sprite, frame);
        }
        list.add_particles(frame);
        list
    }

    fn add_mesh(&mut self, item: &MeshDrawItem, assets: &mut AssetStore) {
        let material = &item.material;
        let tiling = material.tiling.to_bits();
        let geometry = match &item.primitive {
            MeshPrimitive::GroundPlane { width, depth } | MeshPrimitive::Water { width, depth } => {
                GeometryKey::Plane { size: bits([*width, *depth]), tiling }
            }
            MeshPrimitive::Cube { size } => GeometryKey::Cube { size: bits(size.to_array()), tiling },
            MeshPrimitive::Voxel { path, scale } => GeometryKey::Voxel {
                path: path.clone(),
                scale: scale.to_bits(),
                version: assets.voxel(path).version,
                chips: item.chips.iter().map(|c| bits(c.to_array())).collect(),
            },
            MeshPrimitive::Asset { path } => GeometryKey::Asset { path: path.clone() },
        };
        let mut flags = 0;
        if material.emissive_map_id.is_some() {
            flags |= FLAG_EMISSIVE_MAP;
        }
        if !item.receives_shadow {
            flags |= FLAG_NO_SHADOW;
        }
        let instance = Instance {
            model: item.world_matrix.to_cols_array_2d(),
            tint: material.base_color.to_array(),
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            params: [material.emissive_strength, item.glow, 0.0, flags as f32],
        };
        if matches!(item.primitive, MeshPrimitive::Water { .. }) {
            self.water_level = Some(item.world_matrix.w_axis.y);
            self.water.push((geometry, instance));
            return;
        }
        let maps = material_key(&material.albedo_map_id, &material.normal_map_id, &material.emissive_map_id);
        if item.casts_shadow {
            self.shadow.entry((geometry.clone(), maps.clone())).or_default().push(instance);
        }
        self.opaque.entry((geometry, maps)).or_default().push(instance);
    }

    fn add_sprite(&mut self, sprite: &Sprite25DDrawItem, frame: &RenderFrame) {
        let anchor = Mat4::from_translation(-sprite.pivot.extend(0.0));
        let maps = material_key(&Some(sprite.texture_id.clone()), &sprite.normal_map_id, &sprite.emissive_map_id);
        let mut flags = FLAG_CARD;
        if sprite.emissive_map_id.is_some() {
            flags |= FLAG_EMISSIVE_MAP;
        }
        let instance = Instance {
            model: (sprite.world_matrix * anchor).to_cols_array_2d(),
            tint: sprite.tint.to_array(),
            uv_rect: sprite.uv_rect,
            params: [sprite.emissive_strength, 0.0, sprite.sway, flags as f32],
        };
        if sprite.emissive_strength > 0.0 && !sprite.casts_shadow {
            self.glow.push((maps, instance));
            return;
        }
        if sprite.casts_shadow {
            let mut caster = instance;
            if sprite.billboard_mode != BillboardMode::WorldPlane {
                // Turn the caster to face the sun, or its shadow would thin out to a line.
                let sun = frame.mood.sun_direction;
                let turn = Quat::from_rotation_y((-sun.x).atan2(-sun.z));
                let scale = Vec3::new(sprite.size.x, sprite.size.y, 1.0);
                let foot = sprite.world_matrix.w_axis.truncate();
                caster.model =
                    (Mat4::from_scale_rotation_translation(scale, turn, foot) * anchor).to_cols_array_2d();
            }
            self.shadow.entry((GeometryKey::Card, maps.clone())).or_default().push(caster);
        }
        self.opaque.entry((GeometryKey::Card, maps)).or_default().push(instance);
    }

    fn add_particles(&mut self, frame: &RenderFrame) {
        let forward = (frame.camera.eye - frame.camera.target).normalize_or(Vec3::Z);
        let facing = Quat::from_mat3(&glam::Mat3::from_cols(
            frame.camera.up.cross(forward).normalize_or(Vec3::X),
            forward.cross(frame.camera.up.cross(forward).normalize_or(Vec3::X)),
            forward,
        ));
        for p in &frame.particles {
            let anchor = Mat4::from_translation(Vec3::new(-0.5, -0.5, 0.0));
            let model = Mat4::from_scale_rotation_translation(Vec3::splat(p.size), facing, p.position) * anchor;
            let instance = Instance {
                model: model.to_cols_array_2d(),
                tint: p.color,
                uv_rect: [0.0, 0.0, 1.0, 1.0],
                params: [0.6, 0.0, 0.0, FLAG_CARD as f32],
            };
            self.glow.push((MaterialKey::default(), instance));
        }
        let eye = frame.camera.eye;
        let distance = |i: &Instance| Vec4::from_array(i.model[3]).truncate().distance_squared(eye);
        self.glow.sort_by(|a, b| distance(&b.1).total_cmp(&distance(&a.1)));
    }
}

/// Uses the image's derived normal map when the material names none.
fn material_key(albedo: &Option<String>, normal: &Option<String>, emissive: &Option<String>) -> MaterialKey {
    MaterialKey {
        albedo: albedo.clone(),
        normal: normal.clone().or_else(|| albedo.as_ref().map(|id| format!("{id}#normal"))),
        emissive: emissive.clone(),
    }
}

/// Builds the vertices of a retained mesh.
pub fn build_geometry(key: &GeometryKey, assets: &mut AssetStore) -> Vec<MeshVertex> {
    let vertex = |position: Vec3, normal: Vec3, uv: Vec2| MeshVertex {
        position: position.to_array(),
        normal: normal.to_array(),
        uv: uv.to_array(),
        color: [1.0; 4],
        emissive: 0.0,
    };
    // Corners run counter-clockwise from the bottom left; `size` is in texture repeats.
    let quad = |corners: [Vec3; 4], normal: Vec3, size: Vec2| {
        let uv = [Vec2::new(0.0, size.y), size, Vec2::new(size.x, 0.0), Vec2::ZERO];
        [0, 1, 2, 0, 2, 3].map(|i| vertex(corners[i], normal, uv[i]))
    };
    let flat = |hx: f32, hz: f32, y: f32| {
        [Vec3::new(-hx, y, hz), Vec3::new(hx, y, hz), Vec3::new(hx, y, -hz), Vec3::new(-hx, y, -hz)]
    };
    let from_mesh = |mesh: &MeshAssetData| {
        let convert = |v: &saan_asset::ShavedVertex3D| MeshVertex {
            position: v.position.to_array(),
            normal: v.normal.to_array(),
            uv: v.uv.to_array(),
            color: v.color,
            emissive: v.emissive,
        };
        mesh.vertices.iter().map(convert).collect::<Vec<_>>()
    };

    match key {
        GeometryKey::Card => quad([Vec3::ZERO, Vec3::X, Vec3::new(1.0, 1.0, 0.0), Vec3::Y], Vec3::Z, Vec2::ONE).to_vec(),
        GeometryKey::Plane { size, tiling } => {
            let [w, d] = size.map(f32::from_bits);
            quad(flat(w * 0.5, d * 0.5, 0.0), Vec3::Y, Vec2::new(w, d) * f32::from_bits(*tiling)).to_vec()
        }
        GeometryKey::Cube { size, tiling } => {
            let size = Vec3::from_array(size.map(f32::from_bits));
            let h = size * 0.5;
            let tiling = f32::from_bits(*tiling);
            let mut out = quad(flat(h.x, h.z, h.y), Vec3::Y, Vec2::new(size.x, size.z) * tiling).to_vec();
            for quarter in 0..4 {
                let turn = Quat::from_rotation_y(quarter as f32 * std::f32::consts::FRAC_PI_2);
                let (across, out_by) = if quarter % 2 == 0 { (h.x, h.z) } else { (h.z, h.x) };
                let corners = [(-across, -h.y), (across, -h.y), (across, h.y), (-across, h.y)]
                    .map(|(x, y)| turn * Vec3::new(x, y, out_by));
                out.extend(quad(corners, turn * Vec3::Z, Vec2::new(across * 2.0, size.y) * tiling));
            }
            let [a, b, c, d] = flat(h.x, h.z, -h.y);
            out.extend(quad([d, c, b, a], Vec3::NEG_Y, Vec2::new(size.x, size.z) * tiling));
            out
        }
        GeometryKey::Voxel { path, scale, chips, .. } => {
            let chips: Vec<Vec4> = chips.iter().map(|c| Vec4::from_array(c.map(f32::from_bits))).collect();
            from_mesh(&assets.voxel(path).to_mesh(f32::from_bits(*scale), &chips))
        }
        GeometryKey::Asset { path } => from_mesh(&assets.mesh(path)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RenderLoom;
    use saan_core::{ChipStrand, Mesh3D, ScenePattern, World};

    #[test]
    fn repeated_props_share_one_batch_and_chips_split_off_their_own_mesh() {
        let mut world = World::new();
        ScenePattern::arpg_shrine_clash("Batches").weave_into_world(&mut world);
        let prop = Mesh3D {
            primitive: MeshPrimitive::Voxel { path: "voxels/pillar.vox".into(), scale: 0.1 },
            material: Default::default(),
            casts_shadow: true,
            receives_shadow: true,
        };
        let pillars: Vec<_> = (0..3)
            .map(|i| {
                let e = world.spawn();
                world
                    .weave_strand(e, saan_core::Transform::from_xyz(i as f32, 0.0, 0.0))
                    .weave_strand(e, prop.clone());
                e
            })
            .collect();
        let mut assets = AssetStore::for_scene(None);
        let batches = |world: &World, assets: &mut AssetStore| {
            let frame = RenderLoom::hd2d_pipeline().extract_frame(world);
            let mut sizes: Vec<(usize, usize)> = DrawList::build(&frame, assets)
                .opaque
                .iter()
                .filter(|((g, _), _)| matches!(g, GeometryKey::Voxel { path, .. } if path.contains("pillar")))
                .map(|((g, _), instances)| (instances.len(), build_geometry(g, assets).len()))
                .collect();
            sizes.sort();
            sizes
        };
        let whole = batches(&world, &mut assets);
        assert_eq!(whole.len(), 1);
        assert_eq!(whole[0].0, 3);

        let chip = ChipStrand {
            chips: vec![Vec4::new(0.0, 2.0, 0.4, 0.4)],
            hits_left: None,
            collapsed: false,
            debris_color: [1.0; 4],
        };
        world.weave_strand(pillars[0], chip);
        let split = batches(&world, &mut assets);
        assert_eq!(split.iter().map(|b| b.0).collect::<Vec<_>>(), [1, 2]);
        assert_ne!(split[0].1, split[1].1);
    }
}
