//! Stanford PLY (ASCII, binary little- and big-endian): `vertex` x / y / z and `face`
//! vertex-index lists; other elements and properties are skipped. A file without faces
//! (a point cloud) is reported as having no geometry.

use std::path::Path;

use super::build::MeshBuilder;
use super::{LoadError, file_name, text};
use crate::model::ModelData;

pub fn parse_ply(path: &Path) -> Result<ModelData, LoadError> {
    let data = std::fs::read(path)?;
    parse_ply_bytes(&data, file_name(path))
}

#[derive(Clone, Copy, PartialEq)]
enum Encoding {
    Ascii,
    Little,
    Big,
}

#[derive(Clone, Copy)]
enum Scalar {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl Scalar {
    fn parse(name: &[u8]) -> Option<Self> {
        Some(match name {
            b"char" | b"int8" => Self::I8,
            b"uchar" | b"uint8" => Self::U8,
            b"short" | b"int16" => Self::I16,
            b"ushort" | b"uint16" => Self::U16,
            b"int" | b"int32" => Self::I32,
            b"uint" | b"uint32" => Self::U32,
            b"float" | b"float32" => Self::F32,
            b"double" | b"float64" => Self::F64,
            _ => return None,
        })
    }

    fn size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }
}

enum Prop {
    Scalar(Vec<u8>, Scalar),
    List(Vec<u8>, Scalar, Scalar),
}

impl Prop {
    fn name(&self) -> &[u8] {
        match self {
            Self::Scalar(n, _) | Self::List(n, _, _) => n,
        }
    }
}

struct Element {
    name: Vec<u8>,
    count: usize,
    props: Vec<Prop>,
}

/// Reads values one at a time from the body.
struct Body<'a> {
    data: &'a [u8],
    pos: usize,
    enc: Encoding,
}

impl Body<'_> {
    fn err() -> LoadError {
        LoadError::invalid("The PLY file is truncated or malformed.")
    }

    fn value(&mut self, t: Scalar) -> Result<f64, LoadError> {
        if self.enc == Encoding::Ascii {
            while self.pos < self.data.len() && text::is_space(self.data[self.pos]) {
                self.pos += 1;
            }
            let start = self.pos;
            while self.pos < self.data.len() && !text::is_space(self.data[self.pos]) {
                self.pos += 1;
            }
            return text::parse_float(&self.data[start..self.pos]).ok_or_else(Self::err);
        }
        let n = t.size();
        let b = self
            .data
            .get(self.pos..self.pos + n)
            .ok_or_else(Self::err)?;
        self.pos += n;
        let mut a = [0u8; 8];
        a[..n].copy_from_slice(b);
        if self.enc == Encoding::Big {
            a[..n].reverse();
        }
        Ok(match t {
            Scalar::I8 => f64::from(a[0] as i8),
            Scalar::U8 => f64::from(a[0]),
            Scalar::I16 => f64::from(i16::from_le_bytes([a[0], a[1]])),
            Scalar::U16 => f64::from(u16::from_le_bytes([a[0], a[1]])),
            Scalar::I32 => f64::from(i32::from_le_bytes([a[0], a[1], a[2], a[3]])),
            Scalar::U32 => f64::from(u32::from_le_bytes([a[0], a[1], a[2], a[3]])),
            Scalar::F32 => f64::from(f32::from_le_bytes([a[0], a[1], a[2], a[3]])),
            Scalar::F64 => f64::from_le_bytes(a),
        })
    }
}

pub fn parse_ply_bytes(data: &[u8], filename: String) -> Result<ModelData, LoadError> {
    let bad = |m: &str| LoadError::invalid(format!("Invalid PLY file: {m}."));
    if !data.starts_with(b"ply") {
        return Err(bad("missing the \"ply\" signature"));
    }
    let end = data
        .windows(10)
        .position(|w| w == b"end_header")
        .ok_or_else(|| bad("no end_header"))?;
    let mut body_start = end + 10;
    // The header ends with a single newline (\n, or \r\n).
    if data.get(body_start) == Some(&b'\r') {
        body_start += 1;
    }
    if data.get(body_start) == Some(&b'\n') {
        body_start += 1;
    }
    let mut enc = None;
    let mut elements: Vec<Element> = Vec::new();
    for line in text::lines(&data[..end]) {
        let t: Vec<&[u8]> = text::tokens(line).collect();
        match t.as_slice() {
            [b"format", f, ..] => {
                enc = Some(match *f {
                    b"ascii" => Encoding::Ascii,
                    b"binary_little_endian" => Encoding::Little,
                    b"binary_big_endian" => Encoding::Big,
                    _ => return Err(bad("unknown format")),
                })
            }
            [b"element", name, count] => elements.push(Element {
                name: name.to_vec(),
                count: std::str::from_utf8(count)
                    .ok()
                    .and_then(|c| c.parse().ok())
                    .ok_or_else(|| bad("bad element count"))?,
                props: Vec::new(),
            }),
            [b"property", b"list", ct, it, name] => {
                let p = Prop::List(
                    name.to_vec(),
                    Scalar::parse(ct).ok_or_else(|| bad("unknown type"))?,
                    Scalar::parse(it).ok_or_else(|| bad("unknown type"))?,
                );
                elements
                    .last_mut()
                    .ok_or_else(|| bad("property before element"))?
                    .props
                    .push(p);
            }
            [b"property", ty, name] => {
                let p = Prop::Scalar(
                    name.to_vec(),
                    Scalar::parse(ty).ok_or_else(|| bad("unknown type"))?,
                );
                elements
                    .last_mut()
                    .ok_or_else(|| bad("property before element"))?
                    .props
                    .push(p);
            }
            _ => {}
        }
    }
    let enc = enc.ok_or_else(|| bad("no format line"))?;
    let mut body = Body {
        data,
        pos: body_start,
        enc,
    };
    let mut points: Vec<[f32; 3]> = Vec::new();
    let mut b = MeshBuilder::default();
    let mut ids: Vec<u32> = Vec::new();
    let mut poly: Vec<u32> = Vec::new();
    for el in &elements {
        let is_vertex = el.name == b"vertex";
        let is_face = el.name == b"face";
        let axis = |p: &Prop| match p.name() {
            b"x" => Some(0),
            b"y" => Some(1),
            b"z" => Some(2),
            _ => None,
        };
        let face_list = el
            .props
            .iter()
            .position(|p| matches!(p.name(), b"vertex_indices" | b"vertex_index"));
        if is_vertex {
            // Bounded by the file size: every vertex takes at least one byte.
            points.reserve(el.count.min(data.len()));
        }
        for _ in 0..el.count {
            let mut p = [0.0f32; 3];
            for (pi, prop) in el.props.iter().enumerate() {
                match prop {
                    Prop::Scalar(_, t) => {
                        let v = body.value(*t)?;
                        if is_vertex && let Some(a) = axis(prop) {
                            p[a] = v as f32;
                        }
                    }
                    Prop::List(_, ct, it) => {
                        let n = body.value(*ct)?;
                        if !(0.0..=1e6).contains(&n) {
                            return Err(bad("bad list length"));
                        }
                        poly.clear();
                        for _ in 0..n as usize {
                            let v = body.value(*it)?;
                            if is_face && Some(pi) == face_list {
                                poly.push(if v >= 0.0 { v as u32 } else { u32::MAX });
                            }
                        }
                        if is_face && Some(pi) == face_list && poly.len() >= 3 {
                            if ids.is_empty() && !points.is_empty() {
                                ids = points.iter().map(|&q| b.vertex(q)).collect();
                            }
                            if poly.iter().all(|&i| (i as usize) < ids.len()) {
                                let mapped: Vec<u32> =
                                    poly.iter().map(|&i| ids[i as usize]).collect();
                                b.polygon(&mapped)?;
                            }
                        }
                    }
                }
            }
            if is_vertex {
                points.push(p);
            }
        }
    }
    if b.is_empty() && !points.is_empty() {
        return Err(LoadError::invalid(
            "This PLY file is a point cloud (no faces); only meshes can be shown.",
        ));
    }
    b.finish("PLY Mesh", filename)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASCII: &str = "ply\nformat ascii 1.0\nelement vertex 4\nproperty float x\n\
        property float y\nproperty float z\nproperty uchar red\nelement face 1\n\
        property list uchar int vertex_indices\nend_header\n\
        0 0 0 255\n1 0 0 0\n1 1 0 0\n0 1 0 0\n4 0 1 2 3\n";

    #[test]
    fn ascii_quad() {
        let m = parse_ply_bytes(ASCII.as_bytes(), "q.ply".into()).unwrap();
        assert_eq!((m.vertices.len(), m.triangles.len()), (4, 2));
        assert_eq!(m.format, "PLY Mesh");
    }

    #[test]
    fn binary_triangle() {
        let mut d = b"ply\nformat binary_little_endian 1.0\nelement vertex 3\nproperty float x\n\
            property float y\nproperty float z\nelement face 1\n\
            property list uchar uint vertex_indices\nend_header\n"
            .to_vec();
        for v in [[0f32, 0., 0.], [2., 0., 0.], [0., 3., 1.]] {
            for c in v {
                d.extend(c.to_le_bytes());
            }
        }
        d.push(3);
        for i in [0u32, 1, 2] {
            d.extend(i.to_le_bytes());
        }
        let m = parse_ply_bytes(&d, "t.ply".into()).unwrap();
        assert_eq!(m.triangles.len(), 1);
        assert_eq!(m.bounds[1], [0.0, 3.0]);
    }

    #[test]
    fn point_cloud_and_truncation() {
        let pc = "ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float y\n\
            property float z\nend_header\n1 2 3\n";
        assert!(
            parse_ply_bytes(pc.as_bytes(), "p.ply".into())
                .unwrap_err()
                .to_string()
                .contains("point cloud")
        );
        assert!(parse_ply_bytes(&ASCII.as_bytes()[..ASCII.len() - 6], "q.ply".into()).is_err());
    }
}
