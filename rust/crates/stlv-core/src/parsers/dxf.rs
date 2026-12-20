//! AutoCAD DXF (text form). Surfaces come from 3DFACE, polyface and polygon-mesh POLYLINEs and
//! MESH entities; a drawing without any is shown as lines (LINE, POLYLINE, LWPOLYLINE with
//! bulges, CIRCLE, ARC, ELLIPSE, SPLINE). Block INSERTs (and MINSERT grids) are expanded;
//! `$INSUNITS` scales to millimeters. ACIS solids (3DSOLID, REGION, BODY) cannot be read.

use std::collections::HashMap;
use std::f64::consts::TAU;
use std::path::Path;

use super::build::{self, Mat4, MeshBuilder};
use super::{LoadError, file_name};
use crate::model::ModelData;

const MAX_INSERT_DEPTH: usize = 16;
const MAX_GRID: i64 = 10_000;
/// Segments of a full circle.
const CIRCLE_SEGMENTS: usize = 72;

pub fn parse_dxf(path: &Path) -> Result<ModelData, LoadError> {
    let data = std::fs::read(path)?;
    parse_dxf_bytes(&data, file_name(path))
}

fn bad(m: impl std::fmt::Display) -> LoadError {
    LoadError::invalid(format!("Invalid DXF file: {m}."))
}

type Group<'a> = (i32, &'a str);

/// An entity's own groups plus, for POLYLINE / INSERT, the VERTEX / ATTRIB records after it.
struct Ent<'a> {
    kind: &'a str,
    g: &'a [Group<'a>],
    sub: Vec<&'a [Group<'a>]>,
}

impl Ent<'_> {
    fn f(&self, code: i32) -> Option<f64> {
        get_f(self.g, code)
    }

    fn fd(&self, code: i32, d: f64) -> f64 {
        self.f(code).unwrap_or(d)
    }

    fn i(&self, code: i32) -> i64 {
        get_f(self.g, code).map_or(0, |v| v as i64)
    }

    fn point(&self, base: i32) -> [f64; 3] {
        [
            self.fd(base, 0.0),
            self.fd(base + 10, 0.0),
            self.fd(base + 20, 0.0),
        ]
    }

    fn s(&self, code: i32) -> Option<&str> {
        self.g.iter().find(|g| g.0 == code).map(|g| g.1.trim())
    }

    /// Object coordinate system of 2D entities (extrusion direction, codes 210/220/230).
    fn ocs(&self) -> Mat4 {
        let n = [self.fd(210, 0.0), self.fd(220, 0.0), self.fd(230, 1.0)];
        ocs(n)
    }
}

fn get_f(g: &[Group], code: i32) -> Option<f64> {
    g.iter()
        .find(|x| x.0 == code)
        .and_then(|x| x.1.trim().parse().ok())
}

/// The DXF "arbitrary axis algorithm".
fn ocs(n: [f64; 3]) -> Mat4 {
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if len == 0.0 || (n[0] == 0.0 && n[1] == 0.0 && n[2] > 0.0) {
        return build::IDENTITY;
    }
    let n = n.map(|v| v / len);
    let cross = |a: [f64; 3], b: [f64; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let ax = if n[0].abs() < 1.0 / 64.0 && n[1].abs() < 1.0 / 64.0 {
        cross([0.0, 1.0, 0.0], n)
    } else {
        cross([0.0, 0.0, 1.0], n)
    };
    let l = (ax[0] * ax[0] + ax[1] * ax[1] + ax[2] * ax[2])
        .sqrt()
        .max(1e-12);
    let ax = ax.map(|v| v / l);
    let ay = cross(n, ax);
    [
        [ax[0], ay[0], n[0], 0.0],
        [ax[1], ay[1], n[1], 0.0],
        [ax[2], ay[2], n[2], 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

pub fn parse_dxf_bytes(data: &[u8], filename: String) -> Result<ModelData, LoadError> {
    if data.starts_with(b"AutoCAD Binary DXF") {
        return Err(LoadError::invalid(
            "This is a binary DXF file; only text DXF is supported. Save it as ASCII DXF.",
        ));
    }
    let text = String::from_utf8_lossy(data);
    let mut lines = text.lines();
    let mut groups: Vec<Group> = Vec::new();
    while let Some(code) = lines.next() {
        let Some(value) = lines.next() else { break };
        let code = code.trim();
        if code.is_empty() && value.trim().is_empty() {
            continue;
        }
        let code: i32 = code.parse().map_err(|_| bad("expected a group code"))?;
        groups.push((code, value));
    }
    if !groups.iter().any(|g| g.0 == 0 && g.1.trim() == "SECTION") {
        return Err(bad("no SECTION found"));
    }

    // Sections.
    let mut header: &[Group] = &[];
    let mut blocks_g: &[Group] = &[];
    let mut entities_g: &[Group] = &[];
    let mut i = 0;
    while i < groups.len() {
        if groups[i] == (0, "SECTION") || (groups[i].0 == 0 && groups[i].1.trim() == "SECTION") {
            let name = groups.get(i + 1).map(|g| g.1.trim()).unwrap_or("");
            let start = i + 2;
            let end = (start..groups.len())
                .find(|&j| groups[j].0 == 0 && groups[j].1.trim() == "ENDSEC")
                .unwrap_or(groups.len());
            match name {
                "HEADER" => header = &groups[start..end],
                "BLOCKS" => blocks_g = &groups[start..end],
                "ENTITIES" => entities_g = &groups[start..end],
                _ => {}
            }
            i = end + 1;
        } else {
            i += 1;
        }
    }

    // $INSUNITS → millimeters.
    let units = header
        .iter()
        .position(|g| g.0 == 9 && g.1.trim() == "$INSUNITS")
        .and_then(|p| header.get(p + 1))
        .and_then(|g| g.1.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let mm = match units {
        1 => 25.4,
        2 => 304.8,
        5 => 10.0,
        6 => 1000.0,
        7 => 1_000_000.0,
        8 => 0.000_025_4,
        9 => 0.0254,
        10 => 914.4,
        14 => 100.0,
        _ => 1.0,
    };

    let mut blocks: HashMap<String, ([f64; 3], Vec<Ent>)> = HashMap::new();
    let block_ents = split(blocks_g);
    let mut current: Option<(String, [f64; 3], Vec<Ent>)> = None;
    for e in block_ents {
        match e.kind {
            "BLOCK" => {
                let name = e.s(2).unwrap_or("").to_string();
                current = Some((name, e.point(10), Vec::new()));
            }
            "ENDBLK" => {
                if let Some((n, base, ents)) = current.take() {
                    blocks.insert(n, (base, ents));
                }
            }
            _ => {
                if let Some((_, _, ents)) = current.as_mut() {
                    ents.push(e);
                }
            }
        }
    }
    let ents = split(entities_g);
    let d = Dxf { blocks: &blocks };
    let mut b = MeshBuilder::default();
    let top = build::uniform_scale(mm);
    let mut acis = false;
    for e in &ents {
        d.entity(e, &top, 0, &mut b, &mut acis)?;
    }
    if b.is_empty() && acis {
        return Err(LoadError::invalid(
            "This DXF holds only 3D solids (ACIS data), which cannot be shown. Export it as STL, or as a DXF mesh.",
        ));
    }
    let label = if b.triangles.is_empty() {
        "DXF Drawing"
    } else {
        "DXF Mesh"
    };
    b.finish(label, filename)
}

/// Splits a section into entities at code-0 records; VERTEX / ATTRIB / SEQEND attach to the
/// POLYLINE or INSERT before them.
fn split<'a>(g: &'a [Group<'a>]) -> Vec<Ent<'a>> {
    let mut starts: Vec<usize> = g
        .iter()
        .enumerate()
        .filter(|(_, x)| x.0 == 0)
        .map(|(i, _)| i)
        .collect();
    starts.push(g.len());
    let mut out: Vec<Ent> = Vec::new();
    let mut open = false;
    for w in starts.windows(2) {
        let (s, e) = (w[0], w[1]);
        let kind = g[s].1.trim();
        let body = &g[s + 1..e];
        match kind {
            "VERTEX" | "ATTRIB" if open => {
                if let Some(last) = out.last_mut() {
                    last.sub.push(body);
                }
            }
            "SEQEND" => open = false,
            _ => {
                open = matches!(kind, "POLYLINE" | "INSERT");
                out.push(Ent {
                    kind,
                    g: body,
                    sub: Vec::new(),
                });
            }
        }
    }
    out
}

struct Dxf<'b, 'a> {
    blocks: &'b HashMap<String, ([f64; 3], Vec<Ent<'a>>)>,
}

impl Dxf<'_, '_> {
    fn entity(
        &self,
        e: &Ent,
        m: &Mat4,
        depth: usize,
        b: &mut MeshBuilder,
        acis: &mut bool,
    ) -> Result<(), LoadError> {
        let line = |b: &mut MeshBuilder, m: &Mat4, p: [f64; 3], q: [f64; 3]| {
            b.line(build::apply(m, p), build::apply(m, q))
        };
        match e.kind {
            "3DFACE" => {
                let c = [e.point(10), e.point(11), e.point(12), e.point(13)];
                let ids: Vec<u32> = c.iter().map(|p| b.vertex(build::apply(m, *p))).collect();
                b.triangle(ids[0], ids[1], ids[2])?;
                b.triangle(ids[0], ids[2], ids[3])?;
            }
            "LINE" => line(b, m, e.point(10), e.point(11))?,
            "CIRCLE" | "ARC" => {
                let om = build::mul(m, &e.ocs());
                let c = e.point(10);
                let r = e.fd(40, 0.0);
                let (a0, a1) = if e.kind == "CIRCLE" {
                    (0.0, 360.0)
                } else {
                    let (s, mut t) = (e.fd(50, 0.0), e.fd(51, 360.0));
                    while t <= s {
                        t += 360.0;
                    }
                    (s, t)
                };
                let pts = arc(c, r, a0.to_radians(), a1.to_radians());
                for w in pts.windows(2) {
                    line(b, &om, w[0], w[1])?;
                }
            }
            "ELLIPSE" => {
                let c = e.point(10);
                let major = e.point(11);
                let n = [e.fd(210, 0.0), e.fd(220, 0.0), e.fd(230, 1.0)];
                let ratio = e.fd(40, 1.0);
                let (s, mut t) = (e.fd(41, 0.0), e.fd(42, TAU));
                while t <= s {
                    t += TAU;
                }
                // Minor axis = (normal × major) · ratio.
                let minor = [
                    (n[1] * major[2] - n[2] * major[1]) * ratio,
                    (n[2] * major[0] - n[0] * major[2]) * ratio,
                    (n[0] * major[1] - n[1] * major[0]) * ratio,
                ];
                let steps = ((t - s) / TAU * CIRCLE_SEGMENTS as f64).ceil().max(2.0) as usize;
                let pts: Vec<[f64; 3]> = (0..=steps)
                    .map(|k| {
                        let a = s + (t - s) * k as f64 / steps as f64;
                        let (sn, cs) = a.sin_cos();
                        [0, 1, 2].map(|i| c[i] + major[i] * cs + minor[i] * sn)
                    })
                    .collect();
                for w in pts.windows(2) {
                    line(b, m, w[0], w[1])?;
                }
            }
            "LWPOLYLINE" => {
                let om = build::mul(m, &e.ocs());
                let z = e.fd(38, 0.0);
                let closed = e.i(70) & 1 != 0;
                // (x, y, bulge) in order.
                let mut verts: Vec<[f64; 3]> = Vec::new();
                for &(code, v) in e.g {
                    let v: f64 = v.trim().parse().unwrap_or(0.0);
                    match code {
                        10 => verts.push([v, 0.0, 0.0]),
                        20 => {
                            if let Some(p) = verts.last_mut() {
                                p[1] = v;
                            }
                        }
                        42 => {
                            if let Some(p) = verts.last_mut() {
                                p[2] = v;
                            }
                        }
                        _ => {}
                    }
                }
                poly_lines(b, &om, &verts, z, closed)?;
            }
            "POLYLINE" => self.polyline(e, m, b)?,
            "MESH" => {
                let mut verts: Vec<u32> = Vec::new();
                let mut faces: Vec<i64> = Vec::new();
                let mut pending: Option<[f64; 3]> = None;
                // 93 starts the face list (90 entries); 94 (edges) and 95 (creases) end it.
                let mut in_faces = false;
                for &(code, v) in e.g {
                    let f: f64 = v.trim().parse().unwrap_or(0.0);
                    match code {
                        93 => in_faces = true,
                        94 | 95 => in_faces = false,
                        10 => pending = Some([f, 0.0, 0.0]),
                        20 => {
                            if let Some(p) = pending.as_mut() {
                                p[1] = f;
                            }
                        }
                        30 => {
                            if let Some(p) = pending.take() {
                                verts.push(b.vertex(build::apply(m, [p[0], p[1], f])));
                            }
                        }
                        90 if in_faces => faces.push(f as i64),
                        _ => {}
                    }
                }
                let mut k = 0;
                while k < faces.len() {
                    let n = usize::try_from(faces[k]).unwrap_or(0);
                    let Some(f) = faces.get(k + 1..k + 1 + n) else {
                        break;
                    };
                    let ids: Vec<u32> = f
                        .iter()
                        .filter_map(|&i| {
                            usize::try_from(i).ok().and_then(|i| verts.get(i).copied())
                        })
                        .collect();
                    b.polygon(&ids)?;
                    k += n + 1;
                }
            }
            "SPLINE" => {
                // Fit points when given, otherwise the control polygon (an approximation).
                let pts = |base: i32| -> Vec<[f64; 3]> {
                    let mut out: Vec<[f64; 3]> = Vec::new();
                    for &(code, v) in e.g {
                        let v: f64 = v.trim().parse().unwrap_or(0.0);
                        if code == base {
                            out.push([v, 0.0, 0.0]);
                        } else if code == base + 10 {
                            if let Some(p) = out.last_mut() {
                                p[1] = v;
                            }
                        } else if code == base + 20
                            && let Some(p) = out.last_mut()
                        {
                            p[2] = v;
                        }
                    }
                    out
                };
                let fit = pts(11);
                let p = if fit.len() >= 2 { fit } else { pts(10) };
                for w in p.windows(2) {
                    line(b, m, w[0], w[1])?;
                }
            }
            "INSERT" => {
                if depth >= MAX_INSERT_DEPTH {
                    return Err(bad("blocks nested too deep"));
                }
                let Some((base, ents)) = e.s(2).and_then(|n| self.blocks.get(n)) else {
                    return Ok(());
                };
                let at = e.point(10);
                let s = [e.fd(41, 1.0), e.fd(42, 1.0), e.fd(43, 1.0)];
                let rot = e.fd(50, 0.0);
                let (cols, rows) = (e.i(70).max(1), e.i(71).max(1));
                if cols.saturating_mul(rows) > MAX_GRID {
                    return Err(bad("MINSERT grid too large"));
                }
                let (dc, dr) = (e.fd(44, 0.0), e.fd(45, 0.0));
                let om = build::mul(m, &e.ocs());
                for r in 0..rows {
                    for c in 0..cols {
                        let local = build::mul(
                            &build::translate(at),
                            &build::mul(
                                &build::rotate_axis([0.0, 0.0, 1.0], rot),
                                &build::mul(
                                    &build::translate([c as f64 * dc, r as f64 * dr, 0.0]),
                                    &build::mul(
                                        &build::scale(s),
                                        &build::translate(base.map(|v| -v)),
                                    ),
                                ),
                            ),
                        );
                        let world = build::mul(&om, &local);
                        for child in ents {
                            self.entity(child, &world, depth + 1, b, acis)?;
                        }
                    }
                }
            }
            "3DSOLID" | "REGION" | "BODY" | "SURFACE" => *acis = true,
            _ => {}
        }
        Ok(())
    }

    fn polyline(&self, e: &Ent, m: &Mat4, b: &mut MeshBuilder) -> Result<(), LoadError> {
        let flags = e.i(70);
        let vert = |g: &[Group]| {
            [
                get_f(g, 10).unwrap_or(0.0),
                get_f(g, 20).unwrap_or(0.0),
                get_f(g, 30).unwrap_or(0.0),
            ]
        };
        let vflags = |g: &[Group]| get_f(g, 70).map_or(0, |v| v as i64);
        if flags & 64 != 0 {
            // Polyface mesh: position vertices, then face records (1-based, sign = edge visibility).
            let mut ids: Vec<u32> = Vec::new();
            for g in &e.sub {
                let vf = vflags(g);
                if vf & 64 != 0 {
                    ids.push(b.vertex(build::apply(m, vert(g))));
                } else if vf & 128 != 0 {
                    let face: Vec<u32> = [71, 72, 73, 74]
                        .iter()
                        .filter_map(|&c| get_f(g, c))
                        .map(|v| v.abs() as usize)
                        .filter(|&v| v > 0)
                        .filter_map(|v| ids.get(v - 1).copied())
                        .collect();
                    b.polygon(&face)?;
                }
            }
        } else if flags & 16 != 0 {
            // M x N polygon mesh.
            let (mc, nc) = (e.i(71).max(0) as usize, e.i(72).max(0) as usize);
            let ids: Vec<u32> = e
                .sub
                .iter()
                .map(|g| b.vertex(build::apply(m, vert(g))))
                .collect();
            if mc * nc > ids.len() || mc < 2 || nc < 2 {
                return Ok(());
            }
            let (close_m, close_n) = (flags & 1 != 0, flags & 32 != 0);
            let rows = if close_m { mc } else { mc - 1 };
            let cols = if close_n { nc } else { nc - 1 };
            for i in 0..rows {
                for j in 0..cols {
                    let (i2, j2) = ((i + 1) % mc, (j + 1) % nc);
                    let q = [
                        ids[i * nc + j],
                        ids[i2 * nc + j],
                        ids[i2 * nc + j2],
                        ids[i * nc + j2],
                    ];
                    b.polygon(&q)?;
                }
            }
        } else {
            // 2D (in its OCS, with bulges) or 3D polyline.
            let is3d = flags & 8 != 0;
            let om = if is3d { *m } else { build::mul(m, &e.ocs()) };
            let z = if is3d { 0.0 } else { e.point(10)[2] };
            let verts: Vec<[f64; 3]> = e
                .sub
                .iter()
                .map(|g| {
                    let p = vert(g);
                    if is3d {
                        p
                    } else {
                        [p[0], p[1], get_f(g, 42).unwrap_or(0.0)]
                    }
                })
                .collect();
            if is3d {
                let n = verts.len();
                for k in 0..n.saturating_sub(1) + usize::from(flags & 1 != 0 && n > 2) {
                    b.line(
                        build::apply(&om, verts[k]),
                        build::apply(&om, verts[(k + 1) % n]),
                    )?;
                }
            } else {
                poly_lines(b, &om, &verts, z, flags & 1 != 0)?;
            }
        }
        Ok(())
    }
}

/// Points along an arc (angles in radians, a1 > a0).
fn arc(c: [f64; 3], r: f64, a0: f64, a1: f64) -> Vec<[f64; 3]> {
    let steps = ((a1 - a0) / TAU * CIRCLE_SEGMENTS as f64).ceil().max(1.0) as usize;
    (0..=steps)
        .map(|k| {
            let a = a0 + (a1 - a0) * k as f64 / steps as f64;
            [c[0] + r * a.cos(), c[1] + r * a.sin(), c[2]]
        })
        .collect()
}

/// A 2D polyline of (x, y, bulge) at height `z`; bulges become arcs.
fn poly_lines(
    b: &mut MeshBuilder,
    m: &Mat4,
    v: &[[f64; 3]],
    z: f64,
    closed: bool,
) -> Result<(), LoadError> {
    let n = v.len();
    let segs = if closed && n > 2 {
        n
    } else {
        n.saturating_sub(1)
    };
    for k in 0..segs {
        let (p, q) = (v[k], v[(k + 1) % n]);
        let bulge = p[2];
        let (a, c) = ([p[0], p[1], z], [q[0], q[1], z]);
        if bulge.abs() < 1e-9 {
            b.line(build::apply(m, a), build::apply(m, c))?;
            continue;
        }
        // Bulge = tan(θ/4): the arc from a to c sweeps θ (counter-clockwise when positive).
        let theta = 4.0 * bulge.atan();
        let chord = ((c[0] - a[0]).powi(2) + (c[1] - a[1]).powi(2)).sqrt();
        if chord == 0.0 {
            continue;
        }
        let dir = [(c[0] - a[0]) / chord, (c[1] - a[1]) / chord];
        // Centre: from the chord's middle along its left normal by (chord/2) / tan(θ/2).
        let off = chord / 2.0 / (theta / 2.0).tan();
        let center = [
            (a[0] + c[0]) / 2.0 - dir[1] * off,
            (a[1] + c[1]) / 2.0 + dir[0] * off,
            z,
        ];
        let r = (chord / (2.0 * (theta / 2.0).sin())).abs();
        let a0 = (a[1] - center[1]).atan2(a[0] - center[0]);
        let steps = (theta.abs() / TAU * CIRCLE_SEGMENTS as f64).ceil().max(1.0) as usize;
        let pts: Vec<[f64; 3]> = (0..=steps)
            .map(|k| {
                let ang = a0 + theta * k as f64 / steps as f64;
                [center[0] + r * ang.cos(), center[1] + r * ang.sin(), z]
            })
            .collect();
        for w in pts.windows(2) {
            b.line(build::apply(m, w[0]), build::apply(m, w[1]))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dxf(header: &str, blocks: &str, entities: &str) -> String {
        format!(
            "0\nSECTION\n2\nHEADER\n{header}0\nENDSEC\n0\nSECTION\n2\nBLOCKS\n{blocks}0\nENDSEC\n\
             0\nSECTION\n2\nENTITIES\n{entities}0\nENDSEC\n0\nEOF\n"
        )
    }

    const FACE: &str = "0\n3DFACE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n1\n21\n0\n31\n0\n\
        12\n1\n22\n1\n32\n0\n13\n0\n23\n1\n33\n0\n";

    #[test]
    fn faces_with_units_and_blocks() {
        let blocks = format!("0\nBLOCK\n2\nB\n10\n0\n20\n0\n30\n0\n{FACE}0\nENDBLK\n");
        let ents = format!("{FACE}0\nINSERT\n2\nB\n10\n5\n20\n0\n30\n0\n41\n2\n42\n2\n43\n2\n");
        let s = dxf("9\n$INSUNITS\n70\n5\n", &blocks, &ents);
        let m = parse_dxf_bytes(s.as_bytes(), "a.dxf".into()).unwrap();
        assert_eq!(m.triangles.len(), 4);
        assert_eq!(m.format, "DXF Mesh");
        // Centimeters: the insert at x=5 scaled 2 → 5..7 cm = 50..70 mm.
        assert_eq!(m.bounds[0], [0.0, 70.0]);
    }

    #[test]
    fn drawing_lines_and_bulge() {
        // A unit square with one half-circle side (bulge 1 between (1,0) and (1,1)).
        let ents = "0\nLINE\n10\n0\n20\n0\n30\n0\n11\n3\n21\n0\n31\n0\n\
            0\nLWPOLYLINE\n90\n2\n70\n0\n10\n1\n20\n0\n42\n1\n10\n1\n20\n1\n\
            0\nCIRCLE\n10\n10\n20\n10\n30\n0\n40\n2\n";
        let m = parse_dxf_bytes(dxf("", "", ents).as_bytes(), "d.dxf".into()).unwrap();
        assert!(m.is_toolpath());
        assert_eq!(m.format, "DXF Drawing");
        // The circle reaches x = 12; the bulge arc bows to x = 1.5.
        assert!((m.bounds[0][1] - 12.0).abs() < 1e-4);
        let arc_max = m
            .vertices
            .iter()
            .filter(|v| v[1] > 0.01 && v[1] < 0.99 && v[0] < 5.0)
            .map(|v| v[0])
            .fold(0.0f32, f32::max);
        assert!((arc_max - 1.5).abs() < 0.01, "{arc_max}");
    }

    #[test]
    fn polyface_and_acis() {
        let pf = "0\nPOLYLINE\n66\n1\n70\n64\n\
            0\nVERTEX\n10\n0\n20\n0\n30\n0\n70\n192\n0\nVERTEX\n10\n1\n20\n0\n30\n0\n70\n192\n\
            0\nVERTEX\n10\n0\n20\n1\n30\n0\n70\n192\n0\nVERTEX\n10\n0\n20\n0\n30\n0\n70\n128\n71\n1\n72\n2\n73\n-3\n0\nSEQEND\n";
        let m = parse_dxf_bytes(dxf("", "", pf).as_bytes(), "p.dxf".into()).unwrap();
        assert_eq!(m.triangles.len(), 1);
        let solid = dxf("", "", "0\n3DSOLID\n1\nabc\n");
        let e = parse_dxf_bytes(solid.as_bytes(), "s.dxf".into())
            .unwrap_err()
            .to_string();
        assert!(e.contains("ACIS"), "{e}");
        assert!(parse_dxf_bytes(b"AutoCAD Binary DXF\r\n\x1a\0", "b.dxf".into()).is_err());
    }
}
