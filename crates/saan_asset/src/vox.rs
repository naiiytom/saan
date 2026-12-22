//! # MagicaVoxel `.vox` Parser & 3D Greedy Mesher
//!
//! Parses MagicaVoxel `.vox` RIFF chunk hierarchies (`MAIN`, `SIZE`, `XYZI`, `RGBA`)
//! and compiles them into optimized, depth-lit 3D meshes using 3D greedy meshing.

use std::fs;
use std::path::Path;

use glam::{Vec2, Vec3, Vec4, Vec4Swizzles};

use crate::{AssetError, MeshAssetData, ShavedVertex3D};

/// A single voxel point in MagicaVoxel coordinate space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoxelPoint {
    pub x: u8,
    pub y: u8,
    pub z: u8,
    /// 1-based palette index (1..=255). 0 is empty/air.
    pub color_index: u8,
}

/// A parsed MagicaVoxel model containing dimensions, voxel points, and a 256-color RGBA palette.
#[derive(Debug, Clone)]
pub struct VoxModel {
    pub name: String,
    pub size_x: u32,
    pub size_y: u32,
    pub size_z: u32,
    pub voxels: Vec<VoxelPoint>,
    pub palette: [[u8; 4]; 256],
    /// Glow of each palette colour, from the file's `_emit` materials.
    pub emission: [f32; 256],
}

impl VoxModel {
    /// Creates an empty voxel model with the given bounds and default palette.
    pub fn new(name: impl Into<String>, size_x: u32, size_y: u32, size_z: u32) -> Self {
        Self {
            name: name.into(),
            size_x,
            size_y,
            size_z,
            voxels: Vec::new(),
            palette: Self::default_palette(),
            emission: [0.0; 256],
        }
    }

    /// Default 256-color RGBA palette with rich earth, stone, foliage, bamboo, and gold tones.
    pub fn default_palette() -> [[u8; 4]; 256] {
        let mut palette = [[255u8; 4]; 256];

        // 1..16: Grays / Stones
        for i in 1..=16 {
            let shade = ((i as f32 / 16.0) * 220.0 + 35.0) as u8;
            palette[i - 1] = [shade, shade, (shade as f32 * 1.05).min(255.0) as u8, 255];
        }

        // 17..32: Woods / Bamboo / Earth Browns
        for i in 17..=32 {
            let t = (i - 17) as f32 / 15.0;
            let r = (60.0 + t * 140.0) as u8;
            let g = (40.0 + t * 105.0) as u8;
            let b = (25.0 + t * 60.0) as u8;
            palette[i - 1] = [r, g, b, 255];
        }

        // 33..48: Greens / Moss / Foliage
        for i in 33..=48 {
            let t = (i - 33) as f32 / 15.0;
            let r = (25.0 + t * 65.0) as u8;
            let g = (65.0 + t * 155.0) as u8;
            let b = (30.0 + t * 75.0) as u8;
            palette[i - 1] = [r, g, b, 255];
        }

        // 49..64: Golds / Embers / Shrines
        for i in 49..=64 {
            let t = (i - 49) as f32 / 15.0;
            let r = (200.0 + t * 55.0) as u8;
            let g = (140.0 + t * 95.0) as u8;
            let b = (30.0 + t * 50.0) as u8;
            palette[i - 1] = [r, g, b, 255];
        }

        // 65..255: Smooth HSV rainbow sweep
        for i in 65..=255 {
            let hue = (i - 65) as f32 / 190.0 * 6.0;
            let x = (1.0 - (hue % 2.0 - 1.0).abs()).clamp(0.0, 1.0);
            let (r, g, b) = match hue as i32 {
                0 => (1.0, x, 0.0),
                1 => (x, 1.0, 0.0),
                2 => (0.0, 1.0, x),
                3 => (0.0, x, 1.0),
                4 => (x, 0.0, 1.0),
                _ => (1.0, 0.0, x),
            };
            palette[i - 1] = [(r * 230.0) as u8, (g * 230.0) as u8, (b * 230.0) as u8, 255];
        }

        palette
    }

    /// Parses a MagicaVoxel `.vox` byte buffer into a [`VoxModel`].
    pub fn from_bytes(name: impl Into<String>, bytes: &[u8]) -> Result<Self, AssetError> {
        if bytes.len() < 8 {
            return Err(AssetError::InvalidVox(
                "Buffer too short for VOX header".into(),
            ));
        }

        if &bytes[0..4] != b"VOX " {
            return Err(AssetError::InvalidVox("Missing 'VOX ' magic header".into()));
        }

        let mut offset = 8;
        let mut model_name = name.into();
        let mut size_x = 16u32;
        let mut size_y = 16u32;
        let mut size_z = 16u32;
        let mut voxels = Vec::new();
        let mut palette = Self::default_palette();
        let mut emission = [0.0f32; 256];

        // Read MAIN chunk
        if offset + 12 > bytes.len() {
            return Err(AssetError::InvalidVox("Missing MAIN chunk header".into()));
        }
        let main_id = &bytes[offset..offset + 4];
        if main_id != b"MAIN" {
            return Err(AssetError::InvalidVox("Root chunk must be MAIN".into()));
        }

        let main_content_len = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let main_children_len = u32::from_le_bytes(bytes[offset + 8..offset + 12].try_into().unwrap()) as usize;
        offset += 12 + main_content_len;

        let end_of_children = (offset + main_children_len).min(bytes.len());

        while offset + 12 <= end_of_children {
            let chunk_id = &bytes[offset..offset + 4];
            let content_len = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
            let children_len = u32::from_le_bytes(bytes[offset + 8..offset + 12].try_into().unwrap()) as usize;
            offset += 12;

            if offset + content_len > bytes.len() {
                break;
            }
            let chunk_content = &bytes[offset..offset + content_len];

            match chunk_id {
                b"SIZE" if chunk_content.len() >= 12 => {
                    // Voxel coords are u8, so sizes above 256 are unusable; capping also stops a bad header from allocating a huge grid.
                    size_x = u32::from_le_bytes(chunk_content[0..4].try_into().unwrap()).clamp(1, 256);
                    size_y = u32::from_le_bytes(chunk_content[4..8].try_into().unwrap()).clamp(1, 256);
                    size_z = u32::from_le_bytes(chunk_content[8..12].try_into().unwrap()).clamp(1, 256);
                }
                b"XYZI" if chunk_content.len() >= 4 => {
                    let num_voxels = u32::from_le_bytes(chunk_content[0..4].try_into().unwrap()) as usize;
                    let mut cur = 4;
                    for _ in 0..num_voxels {
                        if cur + 4 > chunk_content.len() {
                            break;
                        }
                        voxels.push(VoxelPoint {
                            x: chunk_content[cur],
                            y: chunk_content[cur + 1],
                            z: chunk_content[cur + 2],
                            color_index: chunk_content[cur + 3],
                        });
                        cur += 4;
                    }
                }
                b"RGBA" if chunk_content.len() >= 1024 => {
                    for (color, rgba) in palette.iter_mut().zip(chunk_content.chunks_exact(4)) {
                        color.copy_from_slice(rgba);
                    }
                }
                b"MATL" => {
                    if let Some((color_index, glow)) = parse_emissive_material(chunk_content) {
                        emission[color_index as usize - 1] = glow;
                    }
                }
                _ => {}
            }

            offset += content_len + children_len;
        }

        if model_name.is_empty() {
            model_name = "vox_model".to_string();
        }

        Ok(Self {
            name: model_name,
            size_x,
            size_y,
            size_z,
            voxels,
            palette,
            emission,
        })
    }

    /// Loads a `.vox` file from disk.
    pub fn load_from_file(path: &Path) -> Result<Self, AssetError> {
        let bytes = fs::read(path)?;
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("vox_model");
        Self::from_bytes(name, &bytes)
    }

    /// Encodes this model into valid MagicaVoxel `.vox` binary byte format.
    pub fn encode_vox_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        // Header
        out.extend_from_slice(b"VOX ");
        out.extend_from_slice(&150u32.to_le_bytes());

        // SIZE chunk
        let mut size_content = Vec::new();
        size_content.extend_from_slice(&self.size_x.to_le_bytes());
        size_content.extend_from_slice(&self.size_y.to_le_bytes());
        size_content.extend_from_slice(&self.size_z.to_le_bytes());

        // XYZI chunk
        let mut xyzi_content = Vec::new();
        xyzi_content.extend_from_slice(&(self.voxels.len() as u32).to_le_bytes());
        for v in &self.voxels {
            xyzi_content.push(v.x);
            xyzi_content.push(v.y);
            xyzi_content.push(v.z);
            xyzi_content.push(v.color_index);
        }

        // RGBA chunk
        let mut rgba_content = Vec::new();
        for col in &self.palette {
            rgba_content.extend_from_slice(col);
        }

        let children_len = (12 + size_content.len()) + (12 + xyzi_content.len()) + (12 + rgba_content.len());

        // MAIN chunk header
        out.extend_from_slice(b"MAIN");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(children_len as u32).to_le_bytes());

        // Write SIZE
        out.extend_from_slice(b"SIZE");
        out.extend_from_slice(&(size_content.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&size_content);

        // Write XYZI
        out.extend_from_slice(b"XYZI");
        out.extend_from_slice(&(xyzi_content.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&xyzi_content);

        // Write RGBA
        out.extend_from_slice(b"RGBA");
        out.extend_from_slice(&(rgba_content.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&rgba_content);

        out
    }

    /// Converts this voxel model into an optimized 3D mesh using 3D greedy meshing.
    ///
    /// - `scale`: world-space units per voxel (e.g. `0.1` for 10cm voxels).
    /// - `pivot`: normalized origin anchor (e.g. `Vec3::new(0.5, 0.0, 0.5)` for bottom-center).
    pub fn to_greedy_mesh(&self, scale: f32, pivot: Vec3) -> MeshAssetData {
        self.to_chipped_mesh(scale, pivot, &[])
    }

    /// Like [`Self::to_greedy_mesh`], leaving out voxels whose centre lies inside a chip
    /// (centre in metres from the pivot, radius in `w`).
    pub fn to_chipped_mesh(&self, scale: f32, pivot: Vec3, chips: &[Vec4]) -> MeshAssetData {
        // Map MagicaVoxel coordinate axes to Saan 3D engine coordinate axes:
        // Vox X -> Saan X (width)
        // Vox Y -> Saan Z (depth)
        // Vox Z -> Saan Y (height)
        let dim_x = self.size_x as usize;
        let dim_y = self.size_z as usize; // Height
        let dim_z = self.size_y as usize; // Depth

        if dim_x == 0 || dim_y == 0 || dim_z == 0 || self.voxels.is_empty() {
            return MeshAssetData {
                name: self.name.clone(),
                vertices: Vec::new(),
            };
        }

        // Fill 3D density grid (0 = air, 1..=255 = palette index)
        let mut grid = vec![0u8; dim_x * dim_y * dim_z];
        let idx_fn = |x: usize, y: usize, z: usize| -> usize {
            (z * dim_y + y) * dim_x + x
        };

        let pivot_offset = Vec3::new(
            dim_x as f32 * pivot.x,
            dim_y as f32 * pivot.y,
            dim_z as f32 * pivot.z,
        );

        for v in &self.voxels {
            let sx = v.x as usize;
            let sy = v.z as usize; // Vox Z is Saan height Y
            let sz = v.y as usize; // Vox Y is Saan depth Z
            let centre = (Vec3::new(sx as f32, sy as f32, sz as f32) + 0.5 - pivot_offset) * scale;
            let chipped = chips.iter().any(|c| centre.distance_squared(c.xyz()) < c.w * c.w);
            if !chipped && sx < dim_x && sy < dim_y && sz < dim_z {
                grid[idx_fn(sx, sy, sz)] = v.color_index;
            }
        }

        let mut vertices: Vec<ShavedVertex3D> = Vec::new();

        let get_color = |palette_idx: u8| -> ([f32; 4], f32) {
            if palette_idx == 0 {
                return ([1.0, 1.0, 1.0, 1.0], 0.0);
            }
            let c = self.palette[(palette_idx - 1) as usize];
            // Palettes are authored in sRGB, while vertex colours are lit as linear light.
            let linear = |channel: u8| (f32::from(channel) / 255.0).powf(2.2);
            let color = [linear(c[0]), linear(c[1]), linear(c[2]), f32::from(c[3]) / 255.0];
            (color, self.emission[(palette_idx - 1) as usize])
        };

        let mut push_quad = |p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, normal: Vec3, (color, emissive): ([f32; 4], f32)| {
            let q0 = (p0 - pivot_offset) * scale;
            let q1 = (p1 - pivot_offset) * scale;
            let q2 = (p2 - pivot_offset) * scale;
            let q3 = (p3 - pivot_offset) * scale;

            vertices.push(ShavedVertex3D { position: q0, normal, uv: Vec2::ZERO, color, emissive });
            vertices.push(ShavedVertex3D { position: q1, normal, uv: Vec2::ZERO, color, emissive });
            vertices.push(ShavedVertex3D { position: q2, normal, uv: Vec2::ZERO, color, emissive });

            vertices.push(ShavedVertex3D { position: q0, normal, uv: Vec2::ZERO, color, emissive });
            vertices.push(ShavedVertex3D { position: q2, normal, uv: Vec2::ZERO, color, emissive });
            vertices.push(ShavedVertex3D { position: q3, normal, uv: Vec2::ZERO, color, emissive });
        };

        // 1. Top (+Y) and Bottom (-Y) faces
        for y in 0..dim_y {
            // +Y Top
            let mut mask = vec![0u8; dim_x * dim_z];
            for z in 0..dim_z {
                for x in 0..dim_x {
                    let c = grid[idx_fn(x, y, z)];
                    if c > 0 && (y + 1 == dim_y || grid[idx_fn(x, y + 1, z)] == 0) {
                        mask[z * dim_x + x] = c;
                    }
                }
            }
            greedy_mesh_2d(&mut mask, dim_x, dim_z, |u, v, w, h, col_idx| {
                let y_pos = (y + 1) as f32;
                let p0 = Vec3::new(u as f32, y_pos, (v + h) as f32);
                let p1 = Vec3::new((u + w) as f32, y_pos, (v + h) as f32);
                let p2 = Vec3::new((u + w) as f32, y_pos, v as f32);
                let p3 = Vec3::new(u as f32, y_pos, v as f32);
                push_quad(p0, p1, p2, p3, Vec3::Y, get_color(col_idx));
            });

            // -Y Bottom
            let mut mask = vec![0u8; dim_x * dim_z];
            for z in 0..dim_z {
                for x in 0..dim_x {
                    let c = grid[idx_fn(x, y, z)];
                    if c > 0 && (y == 0 || grid[idx_fn(x, y - 1, z)] == 0) {
                        mask[z * dim_x + x] = c;
                    }
                }
            }
            greedy_mesh_2d(&mut mask, dim_x, dim_z, |u, v, w, h, col_idx| {
                let y_pos = y as f32;
                let p0 = Vec3::new(u as f32, y_pos, v as f32);
                let p1 = Vec3::new((u + w) as f32, y_pos, v as f32);
                let p2 = Vec3::new((u + w) as f32, y_pos, (v + h) as f32);
                let p3 = Vec3::new(u as f32, y_pos, (v + h) as f32);
                push_quad(p0, p1, p2, p3, Vec3::NEG_Y, get_color(col_idx));
            });
        }

        // 2. Right (+X) and Left (-X) faces
        for x in 0..dim_x {
            // +X Right
            let mut mask = vec![0u8; dim_z * dim_y];
            for y in 0..dim_y {
                for z in 0..dim_z {
                    let c = grid[idx_fn(x, y, z)];
                    if c > 0 && (x + 1 == dim_x || grid[idx_fn(x + 1, y, z)] == 0) {
                        mask[y * dim_z + z] = c;
                    }
                }
            }
            greedy_mesh_2d(&mut mask, dim_z, dim_y, |u, v, w, h, col_idx| {
                let x_pos = (x + 1) as f32;
                let p0 = Vec3::new(x_pos, v as f32, u as f32);
                let p1 = Vec3::new(x_pos, v as f32, (u + w) as f32);
                let p2 = Vec3::new(x_pos, (v + h) as f32, (u + w) as f32);
                let p3 = Vec3::new(x_pos, (v + h) as f32, u as f32);
                push_quad(p0, p1, p2, p3, Vec3::X, get_color(col_idx));
            });

            // -X Left
            let mut mask = vec![0u8; dim_z * dim_y];
            for y in 0..dim_y {
                for z in 0..dim_z {
                    let c = grid[idx_fn(x, y, z)];
                    if c > 0 && (x == 0 || grid[idx_fn(x - 1, y, z)] == 0) {
                        mask[y * dim_z + z] = c;
                    }
                }
            }
            greedy_mesh_2d(&mut mask, dim_z, dim_y, |u, v, w, h, col_idx| {
                let x_pos = x as f32;
                let p0 = Vec3::new(x_pos, v as f32, (u + w) as f32);
                let p1 = Vec3::new(x_pos, v as f32, u as f32);
                let p2 = Vec3::new(x_pos, (v + h) as f32, u as f32);
                let p3 = Vec3::new(x_pos, (v + h) as f32, (u + w) as f32);
                push_quad(p0, p1, p2, p3, Vec3::NEG_X, get_color(col_idx));
            });
        }

        // 3. Front (+Z) and Back (-Z) faces
        for z in 0..dim_z {
            // +Z Front
            let mut mask = vec![0u8; dim_x * dim_y];
            for y in 0..dim_y {
                for x in 0..dim_x {
                    let c = grid[idx_fn(x, y, z)];
                    if c > 0 && (z + 1 == dim_z || grid[idx_fn(x, y, z + 1)] == 0) {
                        mask[y * dim_x + x] = c;
                    }
                }
            }
            greedy_mesh_2d(&mut mask, dim_x, dim_y, |u, v, w, h, col_idx| {
                let z_pos = (z + 1) as f32;
                let p0 = Vec3::new(u as f32, v as f32, z_pos);
                let p1 = Vec3::new((u + w) as f32, v as f32, z_pos);
                let p2 = Vec3::new((u + w) as f32, (v + h) as f32, z_pos);
                let p3 = Vec3::new(u as f32, (v + h) as f32, z_pos);
                push_quad(p0, p1, p2, p3, Vec3::Z, get_color(col_idx));
            });

            // -Z Back
            let mut mask = vec![0u8; dim_x * dim_y];
            for y in 0..dim_y {
                for x in 0..dim_x {
                    let c = grid[idx_fn(x, y, z)];
                    if c > 0 && (z == 0 || grid[idx_fn(x, y, z - 1)] == 0) {
                        mask[y * dim_x + x] = c;
                    }
                }
            }
            greedy_mesh_2d(&mut mask, dim_x, dim_y, |u, v, w, h, col_idx| {
                let z_pos = z as f32;
                let p0 = Vec3::new((u + w) as f32, v as f32, z_pos);
                let p1 = Vec3::new(u as f32, v as f32, z_pos);
                let p2 = Vec3::new(u as f32, (v + h) as f32, z_pos);
                let p3 = Vec3::new((u + w) as f32, (v + h) as f32, z_pos);
                push_quad(p0, p1, p2, p3, Vec3::NEG_Z, get_color(col_idx));
            });
        }

        MeshAssetData {
            name: self.name.clone(),
            vertices,
        }
    }

}

/// 2D Greedy Meshing algorithm on a rectangular mask.
/// Finds adjacent identical non-zero values and expands them into maximum-area quads.
fn greedy_mesh_2d<F>(mask: &mut [u8], dim_u: usize, dim_v: usize, mut on_quad: F)
where
    F: FnMut(usize, usize, usize, usize, u8),
{
    for v in 0..dim_v {
        for u in 0..dim_u {
            let col = mask[v * dim_u + u];
            if col == 0 {
                continue;
            }

            // Expand width along u
            let mut w = 1;
            while u + w < dim_u && mask[v * dim_u + (u + w)] == col {
                w += 1;
            }

            // Expand height along v
            let mut h = 1;
            'grow_h: while v + h < dim_v {
                for du in 0..w {
                    if mask[(v + h) * dim_u + (u + du)] != col {
                        break 'grow_h;
                    }
                }
                h += 1;
            }

            // Clear merged region in mask
            for dv in 0..h {
                for du in 0..w {
                    mask[(v + dv) * dim_u + (u + du)] = 0;
                }
            }

            on_quad(u, v, w, h, col);
        }
    }
}

/// Reads a `MATL` chunk. Returns the 1-based palette index and glow if the material is emissive.
fn parse_emissive_material(chunk: &[u8]) -> Option<(u8, f32)> {
    let int_at = |at: usize| Some(i32::from_le_bytes(chunk.get(at..at + 4)?.try_into().ok()?));
    let text_at = |at: usize| {
        let len = usize::try_from(int_at(at)?).ok()?;
        let end = at.checked_add(4)?.checked_add(len)?;
        Some((std::str::from_utf8(chunk.get(at + 4..end)?).ok()?, end))
    };

    let color_index = u8::try_from(int_at(0)?).ok().filter(|i| *i > 0)?;
    let (mut emissive, mut emit, mut flux) = (false, 0.0f32, 0.0f32);
    let mut at = 8;
    for _ in 0..int_at(4)? {
        let (key, next) = text_at(at)?;
        let (value, next) = text_at(next)?;
        at = next;
        match key {
            "_type" => emissive = value == "_emit",
            "_emit" => emit = value.parse().unwrap_or(0.0),
            "_flux" => flux = value.parse().unwrap_or(0.0),
            _ => {}
        }
    }
    let glow = emit * (1.0 + flux);
    (emissive && glow.is_finite()).then_some((color_index, glow.clamp(0.0, 16.0)))
}
