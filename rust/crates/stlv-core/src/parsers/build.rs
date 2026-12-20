//! Shared pieces of the scene-format readers (DAE, glTF, FBX, DXF, PLY): a mesh builder that
//! merges vertices while triangles are added, and 4x4 transforms.

use super::LoadError;
use crate::mesh::VertexDedup;
use crate::model::ModelData;

/// Most triangles (and line segments) one file may produce, instancing included.
pub const MAX_PRIMITIVES: usize = 60_000_000;

/// Row-major 4x4 matrix acting on column vectors (`p' = M p`).
pub type Mat4 = [[f64; 4]; 4];

pub const IDENTITY: Mat4 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

pub fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut m = [[0.0; 4]; 4];
    for (r, row) in m.iter_mut().enumerate() {
        for (c, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[r][k] * b[k][c]).sum();
        }
    }
    m
}

pub fn translate(t: [f64; 3]) -> Mat4 {
    let mut m = IDENTITY;
    m[0][3] = t[0];
    m[1][3] = t[1];
    m[2][3] = t[2];
    m
}

pub fn scale(s: [f64; 3]) -> Mat4 {
    let mut m = IDENTITY;
    m[0][0] = s[0];
    m[1][1] = s[1];
    m[2][2] = s[2];
    m
}

pub fn uniform_scale(s: f64) -> Mat4 {
    scale([s; 3])
}

/// Rotation by `deg` degrees about `axis` (normalized here).
pub fn rotate_axis(axis: [f64; 3], deg: f64) -> Mat4 {
    let len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
    if len == 0.0 || deg == 0.0 {
        return IDENTITY;
    }
    let [x, y, z] = axis.map(|a| a / len);
    let (s, c) = deg.to_radians().sin_cos();
    let t = 1.0 - c;
    [
        [t * x * x + c, t * x * y - s * z, t * x * z + s * y, 0.0],
        [t * x * y + s * z, t * y * y + c, t * y * z - s * x, 0.0],
        [t * x * z - s * y, t * y * z + s * x, t * z * z + c, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

/// Unit quaternion `[x, y, z, w]` as a rotation matrix.
pub fn quaternion(q: [f64; 4]) -> Mat4 {
    let n = q.iter().map(|v| v * v).sum::<f64>().sqrt();
    if n == 0.0 {
        return IDENTITY;
    }
    let [x, y, z, w] = q.map(|v| v / n);
    [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - z * w),
            2.0 * (x * z + y * w),
            0.0,
        ],
        [
            2.0 * (x * y + z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - x * w),
            0.0,
        ],
        [
            2.0 * (x * z - y * w),
            2.0 * (y * z + x * w),
            1.0 - 2.0 * (x * x + y * y),
            0.0,
        ],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

/// Converts a Y-up scene to the Z-up convention of 3D printing (and the other formats here):
/// (x, y, z) → (x, -z, y).
pub const Y_UP_TO_Z_UP: Mat4 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 0.0, -1.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

pub fn apply(m: &Mat4, p: [f64; 3]) -> [f32; 3] {
    let r = |i: usize| m[i][0] * p[0] + m[i][1] * p[1] + m[i][2] * p[2] + m[i][3];
    [r(0) as f32, r(1) as f32, r(2) as f32]
}

/// Collects triangles (or line segments) with merged vertices.
#[derive(Default)]
pub struct MeshBuilder {
    dedup: VertexDedup,
    pub triangles: Vec<[u32; 3]>,
    pub lines: Vec<[u32; 2]>,
}

impl MeshBuilder {
    pub fn vertex(&mut self, p: [f32; 3]) -> u32 {
        self.dedup.insert(p)
    }

    fn check(&self) -> Result<(), LoadError> {
        if self.triangles.len() + self.lines.len() >= MAX_PRIMITIVES {
            return Err(LoadError::invalid(
                "The model is too large (over 60 million triangles).",
            ));
        }
        Ok(())
    }

    /// Adds a triangle by vertex index; degenerate ones are dropped.
    pub fn triangle(&mut self, a: u32, b: u32, c: u32) -> Result<(), LoadError> {
        if a != b && b != c && a != c {
            self.check()?;
            self.triangles.push([a, b, c]);
        }
        Ok(())
    }

    /// Fan-triangulates a polygon of vertex indices.
    pub fn polygon(&mut self, idx: &[u32]) -> Result<(), LoadError> {
        for i in 1..idx.len().saturating_sub(1) {
            self.triangle(idx[0], idx[i], idx[i + 1])?;
        }
        Ok(())
    }

    pub fn line(&mut self, a: [f32; 3], b: [f32; 3]) -> Result<(), LoadError> {
        self.check()?;
        let (a, b) = (self.vertex(a), self.vertex(b));
        if a != b {
            self.lines.push([a, b]);
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.triangles.is_empty() && self.lines.is_empty()
    }

    /// The model; a file with faces shows only them (lines are kept for drawings without).
    pub fn finish(self, format: &str, filename: String) -> Result<ModelData, LoadError> {
        if self.is_empty() {
            return Err(LoadError::invalid(format!(
                "No valid geometry found in {format} file."
            )));
        }
        let lines = if self.triangles.is_empty() {
            self.lines
        } else {
            Vec::new()
        };
        let mut vertices = self.dedup.into_vertices();
        if lines.is_empty() {
            // Drop vertices only lines used.
            let mut used = vec![u32::MAX; vertices.len()];
            let mut kept = Vec::new();
            let mut triangles = self.triangles;
            for t in &mut triangles {
                for i in t.iter_mut() {
                    let slot = &mut used[*i as usize];
                    if *slot == u32::MAX {
                        *slot = kept.len() as u32;
                        kept.push(vertices[*i as usize]);
                    }
                    *i = *slot;
                }
            }
            vertices = kept;
            return Ok(ModelData::new(
                vertices,
                triangles,
                Vec::new(),
                format,
                filename,
            ));
        }
        Ok(ModelData::new(
            vertices,
            Vec::new(),
            lines,
            format,
            filename,
        ))
    }
}

/// Bytes of a little-endian file, with bounds-checked readers.
pub struct Reader<'a> {
    pub data: &'a [u8],
    pub pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], LoadError> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.data.len())
            .ok_or_else(|| LoadError::invalid("The file is truncated."))?;
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    pub fn u8(&mut self) -> Result<u8, LoadError> {
        Ok(self.bytes(1)?[0])
    }

    pub fn u32(&mut self) -> Result<u32, LoadError> {
        Ok(u32::from_le_bytes(
            self.bytes(4)?.try_into().unwrap_or_default(),
        ))
    }

    pub fn u64(&mut self) -> Result<u64, LoadError> {
        Ok(u64::from_le_bytes(
            self.bytes(8)?.try_into().unwrap_or_default(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transforms() {
        let p = apply(&rotate_axis([0.0, 0.0, 1.0], 90.0), [1.0, 0.0, 0.0]);
        assert!((p[0]).abs() < 1e-6 && (p[1] - 1.0).abs() < 1e-6);
        let q = quaternion([
            0.0,
            0.0,
            (45f64).to_radians().sin(),
            (45f64).to_radians().cos(),
        ]);
        let p = apply(&q, [1.0, 0.0, 0.0]);
        assert!((p[1] - 1.0).abs() < 1e-6);
        assert_eq!(apply(&Y_UP_TO_Z_UP, [1.0, 2.0, 3.0]), [1.0, -3.0, 2.0]);
        let m = mul(&translate([1.0, 0.0, 0.0]), &uniform_scale(2.0));
        assert_eq!(apply(&m, [1.0, 1.0, 1.0]), [3.0, 2.0, 2.0]);
    }

    #[test]
    fn builder_merges_and_skips_degenerate() {
        let mut b = MeshBuilder::default();
        // The repeated corner makes the first fan triangle degenerate.
        let v: Vec<u32> = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
        ]
        .into_iter()
        .map(|p| b.vertex(p))
        .collect();
        b.polygon(&v).unwrap();
        let m = b.finish("Test", "t".into()).unwrap();
        assert_eq!(m.vertices.len(), 3);
        assert_eq!(m.triangles.len(), 1);
    }
}
