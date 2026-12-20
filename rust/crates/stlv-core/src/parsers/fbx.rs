//! Autodesk FBX, binary form (what Blender, Maya, 3ds Max and most sites export): mesh
//! geometry placed by the model hierarchy (translation, pre-rotation, rotation, scaling and
//! geometric offsets). The scene's up axis and unit are applied so the model comes out Z-up in
//! millimeters. Materials, textures and animation are ignored.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::build::{self, Mat4, MeshBuilder, Reader};
use super::{LoadError, file_name};
use crate::model::ModelData;

const MAGIC: &[u8] = b"Kaydara FBX Binary  \x00\x1a\x00";
const MAX_NESTING: usize = 64;
const MAX_DEPTH: usize = 64;
/// Largest inflated array (bytes).
const MAX_ARRAY_BYTES: usize = 1 << 30;

pub fn parse_fbx(path: &Path) -> Result<ModelData, LoadError> {
    let data = std::fs::read(path)?;
    parse_fbx_bytes(&data, file_name(path))
}

fn bad(m: impl std::fmt::Display) -> LoadError {
    LoadError::invalid(format!("Invalid FBX file: {m}."))
}

#[derive(Debug, Clone)]
enum Prop {
    Int(i64),
    Float(f64),
    Str(Vec<u8>),
    Ints(Vec<i64>),
    Floats(Vec<f64>),
    Other,
}

impl Prop {
    fn int(&self) -> Option<i64> {
        match self {
            Self::Int(i) => Some(*i),
            Self::Float(f) => Some(*f as i64),
            _ => None,
        }
    }

    fn float(&self) -> Option<f64> {
        match self {
            Self::Int(i) => Some(*i as f64),
            Self::Float(f) => Some(*f),
            _ => None,
        }
    }

    fn str(&self) -> &[u8] {
        match self {
            Self::Str(s) => s,
            _ => b"",
        }
    }
}

#[derive(Debug, Default)]
struct FbxNode {
    name: Vec<u8>,
    props: Vec<Prop>,
    children: Vec<FbxNode>,
}

impl FbxNode {
    fn child(&self, name: &[u8]) -> Option<&FbxNode> {
        self.children.iter().find(|c| c.name == name)
    }

    fn children<'a>(&'a self, name: &'a [u8]) -> impl Iterator<Item = &'a FbxNode> {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// `P` entries of the `Properties70` child: name → values after the 4 header strings.
    fn properties(&self) -> HashMap<&[u8], &[Prop]> {
        self.child(b"Properties70")
            .into_iter()
            .flat_map(|p| p.children(b"P"))
            .filter_map(|p| Some((p.props.first()?.str(), p.props.get(4..).unwrap_or(&[]))))
            .collect()
    }
}

fn vec3(props: &HashMap<&[u8], &[Prop]>, name: &[u8], default: f64) -> [f64; 3] {
    match props.get(name) {
        Some(v) if v.len() >= 3 => [0, 1, 2].map(|i| v[i].float().unwrap_or(default)),
        _ => [default; 3],
    }
}

pub fn parse_fbx_bytes(data: &[u8], filename: String) -> Result<ModelData, LoadError> {
    if !data.starts_with(MAGIC) {
        if data.starts_with(b"; FBX") || data.windows(9).take(4096).any(|w| w == b"FBXHeader") {
            return Err(LoadError::invalid(
                "This is a text (ASCII) FBX file; only binary FBX is supported. Re-export it as binary FBX.",
            ));
        }
        return Err(bad("missing the binary FBX signature"));
    }
    let mut r = Reader::new(data);
    r.bytes(MAGIC.len())?;
    let version = r.u32()?;
    let wide = version >= 7500;
    let mut top = Vec::new();
    while r.pos < data.len() {
        match read_node(&mut r, wide, 0)? {
            Some(n) => top.push(n),
            None => break,
        }
    }
    let root = FbxNode {
        children: top,
        ..Default::default()
    };
    scene(&root, filename)
}

/// One node record; `None` for the null record that ends a list.
fn read_node(r: &mut Reader, wide: bool, depth: usize) -> Result<Option<FbxNode>, LoadError> {
    if depth > MAX_NESTING {
        return Err(bad("nodes nested too deep"));
    }
    let (end, nprops, _plen) = if wide {
        (r.u64()?, r.u64()?, r.u64()?)
    } else {
        (
            u64::from(r.u32()?),
            u64::from(r.u32()?),
            u64::from(r.u32()?),
        )
    };
    let name_len = r.u8()? as usize;
    if end == 0 {
        return Ok(None);
    }
    let end = usize::try_from(end).map_err(|_| bad("bad record"))?;
    if end > r.data.len() || end <= r.pos {
        return Err(bad("bad record offset"));
    }
    let name = r.bytes(name_len)?.to_vec();
    let mut props = Vec::new();
    for _ in 0..nprops {
        if r.pos >= end {
            return Err(bad("bad property list"));
        }
        props.push(read_prop(r)?);
    }
    let mut children = Vec::new();
    while r.pos < end {
        match read_node(r, wide, depth + 1)? {
            Some(c) => children.push(c),
            None => break,
        }
    }
    r.pos = end;
    Ok(Some(FbxNode {
        name,
        props,
        children,
    }))
}

fn read_prop(r: &mut Reader) -> Result<Prop, LoadError> {
    let t = r.u8()?;
    let le = |b: &[u8]| -> [u8; 8] {
        let mut a = [0u8; 8];
        a[..b.len()].copy_from_slice(b);
        a
    };
    Ok(match t {
        b'Y' => Prop::Int(i64::from(i16::from_le_bytes(
            r.bytes(2)?.try_into().unwrap_or_default(),
        ))),
        b'C' => Prop::Int(i64::from(r.u8()?)),
        b'I' => Prop::Int(i64::from(r.u32()? as i32)),
        b'L' => Prop::Int(r.u64()? as i64),
        b'F' => Prop::Float(f64::from(f32::from_le_bytes(
            r.bytes(4)?.try_into().unwrap_or_default(),
        ))),
        b'D' => Prop::Float(f64::from_le_bytes(le(r.bytes(8)?))),
        b'S' | b'R' => {
            let n = r.u32()? as usize;
            let b = r.bytes(n)?;
            if t == b'S' {
                Prop::Str(b.to_vec())
            } else {
                Prop::Other
            }
        }
        b'f' | b'd' | b'l' | b'i' | b'b' => {
            let count = r.u32()? as usize;
            let encoding = r.u32()?;
            let len = r.u32()? as usize;
            let raw = r.bytes(len)?;
            let size = match t {
                b'd' | b'l' => 8,
                b'f' | b'i' => 4,
                _ => 1,
            };
            let want = count
                .checked_mul(size)
                .filter(|&n| n <= MAX_ARRAY_BYTES)
                .ok_or_else(|| bad("array too large"))?;
            let inflated;
            let bytes: &[u8] = if encoding == 1 {
                inflated = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(raw, want)
                    .map_err(|_| bad("corrupt compressed array"))?;
                &inflated
            } else {
                raw
            };
            if bytes.len() < want {
                return Err(bad("array shorter than its length"));
            }
            let chunks = bytes[..want].chunks_exact(size);
            match t {
                b'd' => Prop::Floats(chunks.map(|c| f64::from_le_bytes(le(c))).collect()),
                b'f' => Prop::Floats(
                    chunks
                        .map(|c| f64::from(f32::from_le_bytes([c[0], c[1], c[2], c[3]])))
                        .collect(),
                ),
                b'l' => Prop::Ints(chunks.map(|c| i64::from_le_bytes(le(c))).collect()),
                b'i' => Prop::Ints(
                    chunks
                        .map(|c| i64::from(i32::from_le_bytes([c[0], c[1], c[2], c[3]])))
                        .collect(),
                ),
                _ => Prop::Other,
            }
        }
        _ => return Err(bad("unknown property type")),
    })
}

/// Euler rotation (degrees) in FBX's default XYZ order: X applied first.
fn euler(r: [f64; 3]) -> Mat4 {
    build::mul(
        &build::rotate_axis([0.0, 0.0, 1.0], r[2]),
        &build::mul(
            &build::rotate_axis([0.0, 1.0, 0.0], r[1]),
            &build::rotate_axis([1.0, 0.0, 0.0], r[0]),
        ),
    )
}

fn inverse_euler(r: [f64; 3]) -> Mat4 {
    build::mul(
        &build::rotate_axis([1.0, 0.0, 0.0], -r[0]),
        &build::mul(
            &build::rotate_axis([0.0, 1.0, 0.0], -r[1]),
            &build::rotate_axis([0.0, 0.0, 1.0], -r[2]),
        ),
    )
}

struct Model {
    local: Mat4,
    /// Geometric (geometry-only) transform.
    geometric: Mat4,
}

fn scene(root: &FbxNode, filename: String) -> Result<ModelData, LoadError> {
    // Axis and unit.
    let settings = root
        .child(b"GlobalSettings")
        .map(FbxNode::properties)
        .unwrap_or_default();
    let get_int = |k: &[u8], d: i64| settings.get(k).and_then(|v| v.first()?.int()).unwrap_or(d);
    let unit_cm = settings
        .get(&b"UnitScaleFactor"[..])
        .and_then(|v| v.first()?.float())
        .filter(|f| *f > 0.0 && f.is_finite())
        .unwrap_or(1.0);
    let up = get_int(b"UpAxis", 1);
    let up_sign = get_int(b"UpAxisSign", 1);
    let mut axis = match up {
        2 => build::IDENTITY,
        0 => build::rotate_axis([0.0, 1.0, 0.0], -90.0),
        _ => build::Y_UP_TO_Z_UP,
    };
    if up_sign < 0 {
        axis = build::mul(&build::rotate_axis([1.0, 0.0, 0.0], 180.0), &axis);
    }
    let top = build::mul(&axis, &build::uniform_scale(unit_cm * 10.0));

    let objects = root
        .child(b"Objects")
        .ok_or_else(|| bad("no Objects section"))?;
    let mut geometries: HashMap<i64, &FbxNode> = HashMap::new();
    let mut models: HashMap<i64, Model> = HashMap::new();
    for o in &objects.children {
        let Some(id) = o.props.first().and_then(Prop::int) else {
            continue;
        };
        if o.name == b"Geometry" && o.props.get(2).is_some_and(|p| p.str() == b"Mesh") {
            geometries.insert(id, o);
        } else if o.name == b"Model" {
            let p = o.properties();
            let t = vec3(&p, b"Lcl Translation", 0.0);
            let rot = vec3(&p, b"Lcl Rotation", 0.0);
            let s = vec3(&p, b"Lcl Scaling", 1.0);
            let pre = vec3(&p, b"PreRotation", 0.0);
            let post = vec3(&p, b"PostRotation", 0.0);
            let local = build::mul(
                &build::translate(t),
                &build::mul(
                    &euler(pre),
                    &build::mul(
                        &euler(rot),
                        &build::mul(&inverse_euler(post), &build::scale(s)),
                    ),
                ),
            );
            let geometric = build::mul(
                &build::translate(vec3(&p, b"GeometricTranslation", 0.0)),
                &build::mul(
                    &euler(vec3(&p, b"GeometricRotation", 0.0)),
                    &build::scale(vec3(&p, b"GeometricScaling", 1.0)),
                ),
            );
            models.insert(id, Model { local, geometric });
        }
    }
    // Object-to-object connections: child → parents.
    let mut parents: HashMap<i64, Vec<i64>> = HashMap::new();
    if let Some(c) = root.child(b"Connections") {
        for conn in c.children(b"C") {
            if conn.props.first().is_some_and(|p| p.str() == b"OO")
                && let (Some(a), Some(b)) = (
                    conn.props.get(1).and_then(Prop::int),
                    conn.props.get(2).and_then(Prop::int),
                )
            {
                parents.entry(a).or_default().push(b);
            }
        }
    }
    let world = |mut id: i64| -> Result<Mat4, LoadError> {
        let mut m = build::IDENTITY;
        let mut seen = HashSet::new();
        // Walk up the model chain (a model has one parent model).
        loop {
            if !seen.insert(id) || seen.len() > MAX_DEPTH * 16 {
                return Err(bad("cyclic model hierarchy"));
            }
            let Some(model) = models.get(&id) else {
                break;
            };
            m = build::mul(&model.local, &m);
            match parents
                .get(&id)
                .and_then(|p| p.iter().find(|p| models.contains_key(p)))
            {
                Some(&p) => id = p,
                None => break,
            }
        }
        Ok(m)
    };

    let mut b = MeshBuilder::default();
    let mut ids = Vec::new();
    let mut poly = Vec::new();
    for (gid, g) in &geometries {
        let verts = match g.child(b"Vertices").and_then(|v| v.props.first()) {
            Some(Prop::Floats(v)) => v,
            _ => continue,
        };
        let index = match g.child(b"PolygonVertexIndex").and_then(|v| v.props.first()) {
            Some(Prop::Ints(v)) => v,
            _ => continue,
        };
        // Every model using this geometry (instances); unattached geometry shows as is.
        let owners: Vec<i64> = parents
            .get(gid)
            .map(|p| {
                p.iter()
                    .copied()
                    .filter(|p| models.contains_key(p))
                    .collect()
            })
            .unwrap_or_default();
        let placements: Vec<Mat4> = if owners.is_empty() {
            vec![top]
        } else {
            owners
                .iter()
                .map(|o| {
                    Ok(build::mul(
                        &top,
                        &build::mul(&world(*o)?, &models[o].geometric),
                    ))
                })
                .collect::<Result<_, LoadError>>()?
        };
        for m in &placements {
            ids.clear();
            ids.extend(
                verts
                    .chunks_exact(3)
                    .map(|p| b.vertex(build::apply(m, [p[0], p[1], p[2]]))),
            );
            poly.clear();
            for &i in index {
                // A negative index ends a polygon: its real value is -i - 1.
                let (v, last) = if i < 0 { (-i - 1, true) } else { (i, false) };
                if let Some(&id) = usize::try_from(v).ok().and_then(|v| ids.get(v)) {
                    poly.push(id);
                }
                if last {
                    b.polygon(&poly)?;
                    poly.clear();
                }
            }
        }
    }
    b.finish("FBX Model", filename)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes a 7.4 (32-bit offsets) record.
    fn node(out: &mut Vec<u8>, name: &str, props: &[Vec<u8>], children: impl FnOnce(&mut Vec<u8>)) {
        let start = out.len();
        out.extend([0u8; 12]);
        out.push(name.len() as u8);
        out.extend(name.as_bytes());
        let plen_start = out.len();
        for p in props {
            out.extend(p);
        }
        let plen = out.len() - plen_start;
        let before = out.len();
        children(out);
        if out.len() > before {
            out.extend([0u8; 13]);
        }
        let end = out.len() as u32;
        out[start..start + 4].copy_from_slice(&end.to_le_bytes());
        out[start + 4..start + 8].copy_from_slice(&(props.len() as u32).to_le_bytes());
        out[start + 8..start + 12].copy_from_slice(&(plen as u32).to_le_bytes());
    }

    fn s(v: &str) -> Vec<u8> {
        let mut p = vec![b'S'];
        p.extend((v.len() as u32).to_le_bytes());
        p.extend(v.as_bytes());
        p
    }

    fn l(v: i64) -> Vec<u8> {
        let mut p = vec![b'L'];
        p.extend(v.to_le_bytes());
        p
    }

    fn d(v: f64) -> Vec<u8> {
        let mut p = vec![b'D'];
        p.extend(v.to_le_bytes());
        p
    }

    fn darr(v: &[f64], zlib: bool) -> Vec<u8> {
        let raw: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
        let data = if zlib {
            miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6)
        } else {
            raw
        };
        let mut p = vec![b'd'];
        p.extend((v.len() as u32).to_le_bytes());
        p.extend(u32::from(zlib).to_le_bytes());
        p.extend((data.len() as u32).to_le_bytes());
        p.extend(data);
        p
    }

    fn iarr(v: &[i32]) -> Vec<u8> {
        let mut p = vec![b'i'];
        p.extend((v.len() as u32).to_le_bytes());
        p.extend(0u32.to_le_bytes());
        p.extend(((v.len() * 4) as u32).to_le_bytes());
        p.extend(v.iter().flat_map(|x| x.to_le_bytes()));
        p
    }

    fn sample(zlib: bool) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend(7400u32.to_le_bytes());
        node(&mut out, "GlobalSettings", &[], |o| {
            node(o, "Properties70", &[], |o| {
                node(
                    o,
                    "P",
                    &[s("UpAxis"), s("int"), s("Integer"), s(""), {
                        let mut p = vec![b'I'];
                        p.extend(2i32.to_le_bytes());
                        p
                    }],
                    |_| {},
                );
                node(
                    o,
                    "P",
                    &[
                        s("UnitScaleFactor"),
                        s("double"),
                        s("Number"),
                        s(""),
                        d(0.1),
                    ],
                    |_| {},
                );
            });
        });
        node(&mut out, "Objects", &[], |o| {
            node(
                o,
                "Geometry",
                &[l(1), s("quad\0\x01Geometry"), s("Mesh")],
                |o| {
                    node(
                        o,
                        "Vertices",
                        &[darr(
                            &[0., 0., 0., 1., 0., 0., 1., 1., 0., 0., 1., 0.],
                            zlib,
                        )],
                        |_| {},
                    );
                    node(o, "PolygonVertexIndex", &[iarr(&[0, 1, 2, -4])], |_| {});
                },
            );
            node(o, "Model", &[l(2), s("m\0\x01Model"), s("Mesh")], |o| {
                node(o, "Properties70", &[], |o| {
                    node(
                        o,
                        "P",
                        &[
                            s("Lcl Translation"),
                            s("Lcl Translation"),
                            s(""),
                            s("A"),
                            d(5.0),
                            d(0.0),
                            d(0.0),
                        ],
                        |_| {},
                    );
                });
            });
        });
        node(&mut out, "Connections", &[], |o| {
            node(o, "C", &[s("OO"), l(1), l(2)], |_| {});
            node(o, "C", &[s("OO"), l(2), l(0)], |_| {});
        });
        out.extend([0u8; 13]);
        out
    }

    #[test]
    fn binary_scene() {
        for zlib in [false, true] {
            let m = parse_fbx_bytes(&sample(zlib), "q.fbx".into()).unwrap();
            assert_eq!(m.triangles.len(), 2, "zlib {zlib}");
            // Z-up, units of 0.1 cm = 1 mm, moved 5 along X.
            assert_eq!(m.bounds[0], [5.0, 6.0]);
            assert_eq!(m.bounds[1], [0.0, 1.0]);
        }
    }

    #[test]
    fn rejects_ascii_and_truncated() {
        let e = parse_fbx_bytes(
            b"; FBX 7.4.0 project file\nFBXHeaderExtension: {",
            "a.fbx".into(),
        );
        assert!(e.unwrap_err().to_string().contains("ASCII"));
        let s = sample(true);
        assert!(parse_fbx_bytes(&s[..s.len() / 2], "a.fbx".into()).is_err());
    }
}
