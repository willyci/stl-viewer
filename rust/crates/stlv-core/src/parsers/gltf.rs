//! glTF 2.0 (`.gltf` JSON with embedded or side-by-side buffers, and binary `.glb`): the
//! triangle primitives of the default scene with node transforms. glTF is Y-up in meters; the
//! model is turned Z-up and scaled to millimeters like the 3D-printing formats.

use std::path::Path;

use base64::Engine;
use serde_json::Value;

use super::build::{self, Mat4, MeshBuilder};
use super::{LoadError, file_name};
use crate::model::ModelData;

const MAX_DEPTH: usize = 64;

pub fn parse_gltf(path: &Path) -> Result<ModelData, LoadError> {
    let data = std::fs::read(path)?;
    parse_gltf_bytes(&data, file_name(path), path.parent())
}

fn bad(m: impl std::fmt::Display) -> LoadError {
    LoadError::invalid(format!("Invalid glTF file: {m}."))
}

/// `dir`: where relative buffer files are looked up (`None`: only embedded buffers).
pub fn parse_gltf_bytes(
    data: &[u8],
    filename: String,
    dir: Option<&Path>,
) -> Result<ModelData, LoadError> {
    let (json, bin) = if data.starts_with(b"glTF") {
        split_glb(data)?
    } else {
        (data, None)
    };
    let doc: Value = serde_json::from_slice(json).map_err(bad)?;
    if let Some(req) = doc["extensionsRequired"].as_array()
        && req
            .iter()
            .any(|e| e.as_str() == Some("KHR_draco_mesh_compression"))
    {
        return Err(LoadError::invalid(
            "This glTF file uses Draco mesh compression, which is not supported.",
        ));
    }
    let mut buffers: Vec<Vec<u8>> = Vec::new();
    for (i, b) in arr(&doc["buffers"]).iter().enumerate() {
        buffers.push(match b["uri"].as_str() {
            None if i == 0 => bin
                .map(<[u8]>::to_vec)
                .ok_or_else(|| bad("missing GLB buffer"))?,
            None => Vec::new(),
            Some(uri) => load_uri(uri, dir)?,
        });
    }
    let g = Gltf { doc: &doc, buffers };
    let mut b = MeshBuilder::default();
    // Meters, Y-up → millimeters, Z-up.
    let root = build::mul(&build::Y_UP_TO_Z_UP, &build::uniform_scale(1000.0));
    let scene = doc["scene"].as_u64().unwrap_or(0) as usize;
    let roots: Vec<usize> = match doc["scenes"].get(scene) {
        Some(s) => arr(&s["nodes"]).iter().filter_map(idx).collect(),
        None => {
            // No scene: every node that is nobody's child.
            let nodes = arr(&doc["nodes"]);
            let children: std::collections::HashSet<usize> = nodes
                .iter()
                .flat_map(|n| arr(&n["children"]).iter().filter_map(idx))
                .collect();
            (0..nodes.len()).filter(|i| !children.contains(i)).collect()
        }
    };
    if roots.is_empty() && doc["nodes"].as_array().is_none_or(Vec::is_empty) {
        // Meshes without nodes: show them all untransformed.
        for m in 0..arr(&doc["meshes"]).len() {
            g.mesh(m, &root, &mut b)?;
        }
    }
    for n in roots {
        g.node(n, &root, 0, &mut b)?;
    }
    b.finish(
        if bin.is_some() {
            "glTF Binary (GLB)"
        } else {
            "glTF Model"
        },
        filename,
    )
}

fn arr(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}

fn idx(v: &Value) -> Option<usize> {
    v.as_u64().map(|i| i as usize)
}

fn split_glb(data: &[u8]) -> Result<(&[u8], Option<&[u8]>), LoadError> {
    let mut r = build::Reader::new(data);
    r.bytes(4)?;
    let _version = r.u32()?;
    let _length = r.u32()?;
    let mut json = None;
    let mut bin = None;
    while r.pos + 8 <= data.len() {
        let len = r.u32()? as usize;
        let kind = r.u32()?;
        let chunk = r.bytes(len)?;
        match kind {
            0x4E4F_534A => json = Some(chunk),
            0x004E_4942 if bin.is_none() => bin = Some(chunk),
            _ => {}
        }
    }
    Ok((json.ok_or_else(|| bad("no JSON chunk"))?, bin))
}

fn load_uri(uri: &str, dir: Option<&Path>) -> Result<Vec<u8>, LoadError> {
    if let Some(rest) = uri.strip_prefix("data:") {
        let (_, payload) = rest
            .split_once(";base64,")
            .ok_or_else(|| bad("unsupported data URI"))?;
        return base64::engine::general_purpose::STANDARD
            .decode(payload.trim())
            .map_err(bad);
    }
    if uri.contains("://") {
        return Err(bad("buffers on the web are not loaded"));
    }
    let dir = dir.ok_or_else(|| bad("external buffer"))?;
    let name = percent_decode(uri);
    // Only files beside the model (or below it).
    if Path::new(&name).components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    }) {
        return Err(bad("buffer outside the model's folder"));
    }
    std::fs::read(dir.join(&name)).map_err(|e| {
        LoadError::invalid(format!(
            "The glTF buffer file \"{name}\" could not be read: {e}."
        ))
    })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

struct Gltf<'a> {
    doc: &'a Value,
    buffers: Vec<Vec<u8>>,
}

impl Gltf<'_> {
    fn node(
        &self,
        n: usize,
        parent: &Mat4,
        depth: usize,
        b: &mut MeshBuilder,
    ) -> Result<(), LoadError> {
        if depth > MAX_DEPTH {
            return Err(bad("node hierarchy too deep (or cyclic)"));
        }
        let node = self.doc["nodes"]
            .get(n)
            .ok_or_else(|| bad("missing node"))?;
        let local = node_matrix(node);
        let world = build::mul(parent, &local);
        if let Some(m) = idx(&node["mesh"]) {
            self.mesh(m, &world, b)?;
        }
        for c in arr(&node["children"]).iter().filter_map(idx) {
            self.node(c, &world, depth + 1, b)?;
        }
        Ok(())
    }

    fn mesh(&self, m: usize, world: &Mat4, b: &mut MeshBuilder) -> Result<(), LoadError> {
        let mesh = self.doc["meshes"]
            .get(m)
            .ok_or_else(|| bad("missing mesh"))?;
        for prim in arr(&mesh["primitives"]) {
            let mode = prim["mode"].as_u64().unwrap_or(4);
            if !(4..=6).contains(&mode) {
                continue; // points and lines
            }
            let Some(pos) = idx(&prim["attributes"]["POSITION"]) else {
                continue;
            };
            let positions = self.accessor(pos)?;
            if positions.width < 3 {
                return Err(bad("POSITION is not a 3D vector"));
            }
            let ids: Vec<u32> = (0..positions.count)
                .map(|i| {
                    let p = positions.vec3(i);
                    b.vertex(build::apply(world, p))
                })
                .collect();
            let order: Vec<usize> = match idx(&prim["indices"]) {
                Some(a) => {
                    let ind = self.accessor(a)?;
                    (0..ind.count).map(|i| ind.get(i, 0) as usize).collect()
                }
                None => (0..ids.len()).collect(),
            };
            let at = |i: usize| ids.get(order[i]).copied();
            let n = order.len();
            let mut tri = |i: usize, j: usize, k: usize| -> Result<(), LoadError> {
                if let (Some(a), Some(c), Some(d)) = (at(i), at(j), at(k)) {
                    b.triangle(a, c, d)?;
                }
                Ok(())
            };
            match mode {
                4 => {
                    for t in 0..n / 3 {
                        tri(3 * t, 3 * t + 1, 3 * t + 2)?;
                    }
                }
                5 => {
                    for t in 0..n.saturating_sub(2) {
                        if t % 2 == 0 {
                            tri(t, t + 1, t + 2)?;
                        } else {
                            tri(t + 1, t, t + 2)?;
                        }
                    }
                }
                _ => {
                    for t in 1..n.saturating_sub(1) {
                        tri(0, t, t + 1)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn accessor(&self, a: usize) -> Result<Accessor<'_>, LoadError> {
        let acc = self.doc["accessors"]
            .get(a)
            .ok_or_else(|| bad("missing accessor"))?;
        let count = acc["count"].as_u64().ok_or_else(|| bad("accessor count"))? as usize;
        let ctype = acc["componentType"].as_u64().unwrap_or(5126);
        let size = match ctype {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            5125 | 5126 => 4,
            _ => return Err(bad("component type")),
        };
        let width = match acc["type"].as_str().unwrap_or("") {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            _ => return Err(bad("accessor type")),
        };
        let normalized = acc["normalized"].as_bool().unwrap_or(false);
        let Some(view_i) = idx(&acc["bufferView"]) else {
            // All zeros (sparse accessors are not applied).
            return Ok(Accessor {
                data: &[],
                stride: 0,
                count,
                width,
                ctype,
                size,
                normalized,
            });
        };
        let view = self.doc["bufferViews"]
            .get(view_i)
            .ok_or_else(|| bad("missing bufferView"))?;
        let buffer = self
            .buffers
            .get(idx(&view["buffer"]).unwrap_or(usize::MAX))
            .ok_or_else(|| bad("missing buffer"))?;
        let v_off = view["byteOffset"].as_u64().unwrap_or(0) as usize;
        let v_len = view["byteLength"].as_u64().unwrap_or(0) as usize;
        let view_data = buffer
            .get(v_off..v_off.saturating_add(v_len))
            .ok_or_else(|| bad("bufferView outside its buffer"))?;
        let stride = view["byteStride"]
            .as_u64()
            .map(|s| s as usize)
            .unwrap_or(size * width);
        let a_off = acc["byteOffset"].as_u64().unwrap_or(0) as usize;
        let data = view_data
            .get(a_off..)
            .ok_or_else(|| bad("accessor outside its bufferView"))?;
        if count > 0 {
            let need = (count - 1)
                .checked_mul(stride)
                .and_then(|x| x.checked_add(size * width))
                .ok_or_else(|| bad("accessor too large"))?;
            if need > data.len() {
                return Err(bad("accessor outside its bufferView"));
            }
        }
        Ok(Accessor {
            data,
            stride,
            count,
            width,
            ctype,
            size,
            normalized,
        })
    }
}

fn node_matrix(node: &Value) -> Mat4 {
    if let Some(m) = node["matrix"].as_array().filter(|m| m.len() == 16) {
        let v: Vec<f64> = m.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect();
        // Column-major in the file.
        let mut out = [[0.0; 4]; 4];
        for (c, col) in v.chunks(4).enumerate() {
            for (r, x) in col.iter().enumerate() {
                out[r][c] = *x;
            }
        }
        return out;
    }
    let vec = |k: &str, n: usize, d: f64| -> Vec<f64> {
        let v: Vec<f64> = arr(&node[k])
            .iter()
            .map(|x| x.as_f64().unwrap_or(d))
            .collect();
        if v.len() == n { v } else { vec![d; n] }
    };
    let t = vec("translation", 3, 0.0);
    let s = vec("scale", 3, 1.0);
    let r = if node["rotation"].as_array().is_some_and(|r| r.len() == 4) {
        vec("rotation", 4, 0.0)
    } else {
        vec![0.0, 0.0, 0.0, 1.0]
    };
    build::mul(
        &build::translate([t[0], t[1], t[2]]),
        &build::mul(
            &build::quaternion([r[0], r[1], r[2], r[3]]),
            &build::scale([s[0], s[1], s[2]]),
        ),
    )
}

struct Accessor<'a> {
    data: &'a [u8],
    stride: usize,
    count: usize,
    width: usize,
    ctype: u64,
    size: usize,
    normalized: bool,
}

impl Accessor<'_> {
    fn get(&self, i: usize, c: usize) -> f64 {
        if self.data.is_empty() {
            return 0.0;
        }
        let o = i * self.stride + c * self.size;
        let b = &self.data[o..o + self.size];
        let n = self.normalized;
        match self.ctype {
            5120 => {
                let v = f64::from(b[0] as i8);
                if n { (v / 127.0).max(-1.0) } else { v }
            }
            5121 => {
                let v = f64::from(b[0]);
                if n { v / 255.0 } else { v }
            }
            5122 => {
                let v = f64::from(i16::from_le_bytes([b[0], b[1]]));
                if n { (v / 32767.0).max(-1.0) } else { v }
            }
            5123 => {
                let v = f64::from(u16::from_le_bytes([b[0], b[1]]));
                if n { v / 65535.0 } else { v }
            }
            5125 => f64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            _ => f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        }
    }

    fn vec3(&self, i: usize) -> [f64; 3] {
        [self.get(i, 0), self.get(i, 1), self.get(i, 2)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One triangle (0,0,0) (1,0,0) (0,1,0) in meters, node moved +1 m along X.
    fn sample(uri: &str) -> String {
        format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
            "nodes":[{{"mesh":0,"translation":[1,0,0]}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],
            "accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}}],
            "bufferViews":[{{"buffer":0,"byteLength":36}}],
            "buffers":[{{"byteLength":36{uri}}}]}}"#
        )
    }

    fn tri_bytes() -> Vec<u8> {
        [0f32, 0., 0., 1., 0., 0., 0., 1., 0.]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect()
    }

    #[test]
    fn embedded_gltf() {
        let b64 = base64::engine::general_purpose::STANDARD.encode(tri_bytes());
        let json = sample(&format!(
            r#","uri":"data:application/octet-stream;base64,{b64}""#
        ));
        let m = parse_gltf_bytes(json.as_bytes(), "t.gltf".into(), None).unwrap();
        assert_eq!(m.triangles.len(), 1);
        // Meters → mm, moved 1 m along X; Y-up turned to Z-up.
        assert_eq!(m.bounds[0], [1000.0, 2000.0]);
        assert_eq!(m.bounds[2], [0.0, 1000.0]);
        assert_eq!(m.format, "glTF Model");
    }

    #[test]
    fn glb() {
        let mut json = sample("").into_bytes();
        while json.len() % 4 != 0 {
            json.push(b' ');
        }
        let bin = tri_bytes();
        let mut d = b"glTF".to_vec();
        d.extend(2u32.to_le_bytes());
        d.extend(((12 + 8 + json.len() + 8 + bin.len()) as u32).to_le_bytes());
        d.extend((json.len() as u32).to_le_bytes());
        d.extend(0x4E4F_534Au32.to_le_bytes());
        d.extend(&json);
        d.extend((bin.len() as u32).to_le_bytes());
        d.extend(0x004E_4942u32.to_le_bytes());
        d.extend(&bin);
        let m = parse_gltf_bytes(&d, "t.glb".into(), None).unwrap();
        assert_eq!(
            (m.triangles.len(), m.format.as_str()),
            (1, "glTF Binary (GLB)")
        );
    }

    #[test]
    fn rejects_bad_buffers() {
        let json = sample(r#","uri":"../secret.bin""#);
        assert!(parse_gltf_bytes(json.as_bytes(), "t.gltf".into(), Some(Path::new("."))).is_err());
        let short = sample(r#","uri":"data:application/octet-stream;base64,AAAA""#);
        assert!(parse_gltf_bytes(short.as_bytes(), "t.gltf".into(), None).is_err());
    }
}
