//! COLLADA (`.dae`): mesh geometry (triangles, polylist, polygons, trifans, tristrips) placed
//! by the default visual scene's node transforms; `<unit>` and `<up_axis>` are applied so the
//! model comes out Z-up in millimeters.

use std::collections::HashMap;
use std::path::Path;

use roxmltree::{Document, Node, ParsingOptions};

use super::build::{self, Mat4, MeshBuilder};
use super::{LoadError, file_name};
use crate::model::ModelData;
use crate::xml::DOM_ITEM_BYTES;

const MAX_DEPTH: usize = 64;
/// DOM memory allowed per byte of file (generous: COLLADA is mostly long number lists).
const DOM_BYTES_PER_BYTE: u64 = 64;
const MIN_DOM_BUDGET: u64 = 64 << 20;
const MAX_DOM_BUDGET: u64 = 4 << 30;

pub fn parse_dae(path: &Path) -> Result<ModelData, LoadError> {
    let data = std::fs::read(path)?;
    parse_dae_bytes(&data, file_name(path))
}

fn bad(m: impl std::fmt::Display) -> LoadError {
    LoadError::invalid(format!("Invalid COLLADA file: {m}."))
}

pub fn parse_dae_bytes(data: &[u8], filename: String) -> Result<ModelData, LoadError> {
    let text = String::from_utf8_lossy(data);
    let budget = (data.len() as u64 * DOM_BYTES_PER_BYTE).clamp(MIN_DOM_BUDGET, MAX_DOM_BUDGET);
    crate::xml::check(text.as_bytes(), budget).map_err(bad)?;
    let doc = Document::parse_with_options(
        &text,
        ParsingOptions {
            allow_dtd: true,
            nodes_limit: u32::try_from(budget / DOM_ITEM_BYTES).unwrap_or(u32::MAX),
            ..Default::default()
        },
    )
    .map_err(bad)?;
    let root = doc.root_element();
    if root.tag_name().name() != "COLLADA" {
        return Err(bad("the root element is not <COLLADA>"));
    }
    let ids: HashMap<&str, Node> = root
        .descendants()
        .filter_map(|n| n.attribute("id").map(|id| (id, n)))
        .collect();
    let dae = Dae { ids: &ids };

    let asset = child(root, "asset");
    let meter = asset
        .and_then(|a| child(a, "unit"))
        .and_then(|u| u.attribute("meter"))
        .and_then(|m| m.trim().parse::<f64>().ok())
        .filter(|m| *m > 0.0 && m.is_finite())
        .unwrap_or(1.0);
    let up = asset
        .and_then(|a| child(a, "up_axis"))
        .and_then(|u| u.text())
        .unwrap_or("Y_UP")
        .trim()
        .to_string();
    let axis = match up.as_str() {
        "Z_UP" => build::IDENTITY,
        // X up: (x, y, z) → (-y, x, z)... then up is Z: rotate -90° about Y.
        "X_UP" => build::rotate_axis([0.0, 1.0, 0.0], -90.0),
        _ => build::Y_UP_TO_Z_UP,
    };
    let top = build::mul(&axis, &build::uniform_scale(meter * 1000.0));

    let mut b = MeshBuilder::default();
    let scene = child(root, "scene")
        .and_then(|s| child(s, "instance_visual_scene"))
        .and_then(|i| dae.target(i))
        .or_else(|| child(root, "library_visual_scenes").and_then(|l| child(l, "visual_scene")));
    match scene {
        Some(scene) => {
            for n in children(scene, "node") {
                dae.node(n, &top, 0, &mut b)?;
            }
        }
        None => {
            for g in root.descendants().filter(|n| is(*n, "geometry")) {
                dae.geometry(g, &top, &mut b)?;
            }
        }
    }
    b.finish("COLLADA (DAE)", filename)
}

fn is(n: Node, name: &str) -> bool {
    n.is_element() && n.tag_name().name() == name
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| is(*c, name))
}

fn children<'a, 'i>(n: Node<'a, 'i>, name: &'static str) -> impl Iterator<Item = Node<'a, 'i>> {
    n.children().filter(move |c| is(*c, name))
}

fn numbers(n: Node) -> Vec<f64> {
    n.text()
        .unwrap_or("")
        .split_ascii_whitespace()
        .filter_map(|t| t.parse().ok())
        .collect()
}

fn ints(n: Option<Node>) -> Vec<i64> {
    n.and_then(|n| n.text())
        .unwrap_or("")
        .split_ascii_whitespace()
        .filter_map(|t| t.parse().ok())
        .collect()
}

struct Dae<'d, 'a, 'i> {
    ids: &'d HashMap<&'a str, Node<'a, 'i>>,
}

impl<'a, 'i> Dae<'_, 'a, 'i> {
    /// Element named by a `url` / `source` attribute ("#id").
    fn target(&self, n: Node) -> Option<Node<'a, 'i>> {
        let r = n.attribute("url").or_else(|| n.attribute("source"))?;
        self.ids.get(r.strip_prefix('#').unwrap_or(r)).copied()
    }

    fn node(
        &self,
        n: Node<'a, 'i>,
        parent: &Mat4,
        depth: usize,
        b: &mut MeshBuilder,
    ) -> Result<(), LoadError> {
        if depth > MAX_DEPTH {
            return Err(bad("node hierarchy too deep (or cyclic)"));
        }
        let mut m = *parent;
        for t in n.children().filter(Node::is_element) {
            let v = numbers(t);
            let local = match (t.tag_name().name(), v.len()) {
                ("matrix", 16) => {
                    let mut out = [[0.0; 4]; 4];
                    for (i, x) in v.iter().enumerate() {
                        out[i / 4][i % 4] = *x;
                    }
                    out
                }
                ("translate", 3) => build::translate([v[0], v[1], v[2]]),
                ("rotate", 4) => build::rotate_axis([v[0], v[1], v[2]], v[3]),
                ("scale", 3) => build::scale([v[0], v[1], v[2]]),
                _ => continue,
            };
            m = build::mul(&m, &local);
        }
        for c in n.children().filter(Node::is_element) {
            match c.tag_name().name() {
                "instance_geometry" => {
                    if let Some(g) = self.target(c) {
                        self.geometry(g, &m, b)?;
                    }
                }
                "instance_node" => {
                    if let Some(t) = self.target(c) {
                        self.node(t, &m, depth + 1, b)?;
                    }
                }
                "node" => self.node(c, &m, depth + 1, b)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn geometry(&self, g: Node<'a, 'i>, m: &Mat4, b: &mut MeshBuilder) -> Result<(), LoadError> {
        let Some(mesh) = child(g, "mesh") else {
            return Ok(()); // splines, convex meshes
        };
        // Position source behind <vertices>, transformed once per <vertices> element.
        let mut cache: HashMap<&str, Vec<u32>> = HashMap::new();
        for prim in mesh.children().filter(Node::is_element) {
            let kind = prim.tag_name().name();
            if !matches!(
                kind,
                "triangles" | "polylist" | "polygons" | "trifans" | "tristrips"
            ) {
                continue;
            }
            let inputs: Vec<Node> = children(prim, "input").collect();
            let stride = inputs
                .iter()
                .filter_map(|i| i.attribute("offset")?.parse::<usize>().ok())
                .max()
                .map_or(1, |o| o + 1);
            let Some(vin) = inputs
                .iter()
                .find(|i| i.attribute("semantic") == Some("VERTEX"))
            else {
                continue;
            };
            let offset = vin
                .attribute("offset")
                .and_then(|o| o.parse().ok())
                .unwrap_or(0usize);
            let Some(vertices) = self.target(*vin) else {
                continue;
            };
            let id = vertices.attribute("id").unwrap_or("");
            if !cache.contains_key(id) {
                let Some(ids) = self.positions(vertices, m, b) else {
                    continue;
                };
                cache.insert(id, ids);
            }
            let pos = &cache[id];
            let resolve = |p: &[i64]| -> Vec<u32> {
                p.chunks_exact(stride)
                    .filter_map(|c| {
                        usize::try_from(c[offset])
                            .ok()
                            .and_then(|i| pos.get(i).copied())
                    })
                    .collect()
            };
            match kind {
                "triangles" => {
                    let v = resolve(&ints(child(prim, "p")));
                    for t in v.chunks_exact(3) {
                        b.triangle(t[0], t[1], t[2])?;
                    }
                }
                "polylist" => {
                    let v = resolve(&ints(child(prim, "p")));
                    let mut at = 0usize;
                    for n in ints(child(prim, "vcount")) {
                        let n = usize::try_from(n).unwrap_or(0);
                        let Some(poly) = v.get(at..at.saturating_add(n)) else {
                            break;
                        };
                        b.polygon(poly)?;
                        at += n;
                    }
                }
                "polygons" | "trifans" => {
                    for p in children(prim, "p") {
                        b.polygon(&resolve(&ints(Some(p))))?;
                    }
                }
                _ => {
                    for p in children(prim, "p") {
                        let v = resolve(&ints(Some(p)));
                        for t in 0..v.len().saturating_sub(2) {
                            if t % 2 == 0 {
                                b.triangle(v[t], v[t + 1], v[t + 2])?;
                            } else {
                                b.triangle(v[t + 1], v[t], v[t + 2])?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl<'a, 'i> Dae<'_, 'a, 'i> {
    fn positions(&self, vertices: Node<'a, 'i>, m: &Mat4, b: &mut MeshBuilder) -> Option<Vec<u32>> {
        let input =
            children(vertices, "input").find(|i| i.attribute("semantic") == Some("POSITION"))?;
        let src = self.target(input)?;
        let arr = child(src, "float_array")?;
        let stride = child(src, "technique_common")
            .and_then(|t| child(t, "accessor"))
            .and_then(|a| a.attribute("stride"))
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|s| *s >= 3)
            .unwrap_or(3);
        Some(
            numbers(arr)
                .chunks_exact(stride)
                .map(|p| b.vertex(build::apply(m, [p[0], p[1], p[2]])))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAE: &str = r##"<?xml version="1.0"?>
<COLLADA xmlns="http://www.collada.org/2005/11/COLLADASchema" version="1.4.1">
  <asset><unit meter="0.01"/><up_axis>Z_UP</up_axis></asset>
  <library_geometries><geometry id="g"><mesh>
    <source id="pos"><float_array id="pa" count="12">0 0 0 1 0 0 1 1 0 0 1 0</float_array>
      <technique_common><accessor source="#pa" count="4" stride="3"/></technique_common></source>
    <vertices id="v"><input semantic="POSITION" source="#pos"/></vertices>
    <polylist count="1"><input semantic="VERTEX" source="#v" offset="0"/>
      <input semantic="NORMAL" source="#n" offset="1"/>
      <vcount>4</vcount><p>0 0 1 0 2 0 3 0</p></polylist>
  </mesh></geometry></library_geometries>
  <library_visual_scenes><visual_scene id="s">
    <node><translate>10 0 0</translate><instance_geometry url="#g"/></node>
    <node><scale>2 2 2</scale><instance_geometry url="#g"/></node>
  </visual_scene></library_visual_scenes>
  <scene><instance_visual_scene url="#s"/></scene>
</COLLADA>"##;

    #[test]
    fn scene_with_instances_and_units() {
        let m = parse_dae_bytes(DAE.as_bytes(), "a.dae".into()).unwrap();
        // Two instances of a quad: 4 triangles. Centimeters → mm.
        assert_eq!(m.triangles.len(), 4);
        assert_eq!(m.bounds[0], [0.0, 110.0]);
        assert_eq!(m.bounds[1], [0.0, 20.0]);
        assert_eq!(m.format, "COLLADA (DAE)");
    }

    #[test]
    fn rejects_non_collada() {
        assert!(parse_dae_bytes(b"<x/>", "a.dae".into()).is_err());
        assert!(parse_dae_bytes(b"not xml", "a.dae".into()).is_err());
    }
}
