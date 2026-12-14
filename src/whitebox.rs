//! ProBuilder-style editable whitebox meshes baked into serializable unions.
//!
//! The editable polygon mesh is stored in the union's `_RustudioWhitebox`
//! attribute; the render/collision mesh is stored in ordinary `MeshData2`, so
//! the result remains a normal Roblox `UnionOperation` when opened elsewhere.

use glam::{DVec3, Vec3};
use rbx_dom_weak::types::{Attributes, Enum, Ref, SharedString, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder};
use rustudio_core::doc::Document;
use rustudio_core::math::Xform;
use rustudio_engine::runtime::domains::geometry::{csg, ops};
use serde::{Deserialize, Serialize};

pub const MESH_ATTR: &str = "_RustudioWhitebox";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Mesh {
    pub vertices: Vec<[f32; 3]>,
    pub faces: Vec<Vec<usize>>,
}

fn inside_tri(p: (f64, f64), a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> bool {
    let cross = |u: (f64, f64), v: (f64, f64), w: (f64, f64)| {
        (v.0 - u.0) * (w.1 - u.1) - (v.1 - u.1) * (w.0 - u.0)
    };
    let ab = cross(a, b, p);
    let bc = cross(b, c, p);
    let ca = cross(c, a, p);
    ab >= -1e-9 && bc >= -1e-9 && ca >= -1e-9
}

/// Ear-clips a planar polygon in the plane of its normal, so concave
/// ProBuilder-style footprints bake correctly instead of fanning across holes.
fn triangulate_planar(points: &[DVec3], normal: DVec3) -> Vec<[DVec3; 3]> {
    if points.len() == 3 {
        return vec![[points[0], points[1], points[2]]];
    }
    let seed = if normal.x.abs() < 0.9 {
        DVec3::X
    } else {
        DVec3::Y
    };
    let u = normal.cross(seed).normalize_or_zero();
    let v = normal.cross(u).normalize_or_zero();
    if u.length_squared() < 0.5 || v.length_squared() < 0.5 {
        return Vec::new();
    }
    let flat: Vec<(f64, f64)> = points.iter().map(|p| (p.dot(u), p.dot(v))).collect();
    let mut ids: Vec<usize> = (0..flat.len()).collect();
    let area: f64 = (0..flat.len())
        .map(|i| {
            let a = flat[i];
            let b = flat[(i + 1) % flat.len()];
            a.0 * b.1 - b.0 * a.1
        })
        .sum::<f64>()
        * 0.5;
    if area < 0.0 {
        ids.reverse();
    }
    let mut out = Vec::new();
    let mut guard = flat.len() * flat.len();
    while ids.len() > 3 && guard > 0 {
        guard -= 1;
        let mut clipped = false;
        for k in 0..ids.len() {
            let ia = ids[(k + ids.len() - 1) % ids.len()];
            let ib = ids[k];
            let ic = ids[(k + 1) % ids.len()];
            let (a, b, c) = (flat[ia], flat[ib], flat[ic]);
            let cross = (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
            if cross <= 1e-10 {
                continue;
            }
            let contains = ids
                .iter()
                .copied()
                .any(|i| i != ia && i != ib && i != ic && inside_tri(flat[i], a, b, c));
            if contains {
                continue;
            }
            out.push([points[ia], points[ib], points[ic]]);
            ids.remove(k);
            clipped = true;
            break;
        }
        if !clipped {
            break;
        }
    }
    if ids.len() == 3 {
        out.push([points[ids[0]], points[ids[1]], points[ids[2]]]);
    }
    if out.len() == points.len().saturating_sub(2) {
        out
    } else {
        // A self-intersecting or numerically awkward polygon still gets a
        // visible best effort rather than disappearing from the bake.
        (1..points.len() - 1)
            .map(|i| [points[0], points[i], points[i + 1]])
            .collect()
    }
}

/// Undirected edge key: endpoints ordered low-to-high.
pub fn edge_key(a: usize, b: usize) -> (usize, usize) {
    if a < b {
        (a, b)
    } else {
        (b, a)
    }
}

/// Right-handed in-plane axes `(u, v)` with `u × v = normal`.
fn plane_axes(normal: Vec3) -> (Vec3, Vec3) {
    let seed = if normal.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
    let u = normal.cross(seed).normalize_or_zero();
    let v = normal.cross(u).normalize_or_zero();
    (u, v)
}

fn signed_area_2d(points: &[(f64, f64)]) -> f64 {
    let mut area = 0.0;
    for i in 0..points.len() {
        let a = points[i];
        let b = points[(i + 1) % points.len()];
        area += a.0 * b.1 - b.0 * a.1;
    }
    area * 0.5
}

/// Offsets a counter-clockwise polygon inward by `amount` (intersecting the
/// shifted edge lines). Returns `None` when an edge has zero length.
fn inset_polygon_2d(points: &[(f64, f64)], amount: f64) -> Option<Vec<(f64, f64)>> {
    let n = points.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let prev = points[(i + n - 1) % n];
        let cur = points[i];
        let next = points[(i + 1) % n];
        let d1 = (cur.0 - prev.0, cur.1 - prev.1);
        let d2 = (next.0 - cur.0, next.1 - cur.1);
        let l1 = (d1.0 * d1.0 + d1.1 * d1.1).sqrt();
        let l2 = (d2.0 * d2.0 + d2.1 * d2.1).sqrt();
        if l1 < 1e-9 || l2 < 1e-9 {
            return None;
        }
        let d1 = (d1.0 / l1, d1.1 / l1);
        let d2 = (d2.0 / l2, d2.1 / l2);
        // The interior of a counter-clockwise polygon is left of each edge.
        let n1 = (-d1.1, d1.0);
        let n2 = (-d2.1, d2.0);
        let a1 = (cur.0 + n1.0 * amount, cur.1 + n1.1 * amount);
        let a2 = (cur.0 + n2.0 * amount, cur.1 + n2.1 * amount);
        let cross = d1.0 * d2.1 - d1.1 * d2.0;
        if cross.abs() < 1e-9 {
            out.push(a1);
            continue;
        }
        let rhs = (a2.0 - a1.0, a2.1 - a1.1);
        let t = (rhs.0 * d2.1 - rhs.1 * d2.0) / cross;
        out.push((a1.0 + d1.0 * t, a1.1 + d1.1 * t));
    }
    Some(out)
}

/// Flips every face of a closed primitive when its signed volume came out
/// negative, so all primitives end up wound outward.
fn orient_outward(mesh: &mut Mesh) -> Result<(), String> {
    let tris = mesh.triangles([1.0; 3])?;
    let mut volume = 0.0_f64;
    for (t, _) in &tris {
        let a = t[0];
        let b = t[1];
        let c = t[2];
        volume += a.dot(b.cross(c)) / 6.0;
    }
    if volume.abs() < 1e-6 {
        return Err("shape has no enclosed volume".into());
    }
    if volume < 0.0 {
        for face in &mut mesh.faces {
            face.reverse();
        }
    }
    Ok(())
}

impl Mesh {
    fn v3(&self, i: usize) -> Result<Vec3, String> {
        self.vertices
            .get(i)
            .map(|p| Vec3::from(*p))
            .ok_or_else(|| format!("vertex {i} is outside the mesh"))
    }

    pub fn face_normal(&self, face: usize) -> Result<Vec3, String> {
        let idx = self
            .faces
            .get(face)
            .ok_or_else(|| format!("face {face} is outside the mesh"))?;
        if idx.len() < 3 {
            return Err(format!("face {face} needs at least 3 vertices"));
        }
        let mut n = Vec3::ZERO;
        for (i, &a) in idx.iter().enumerate() {
            let a = self.v3(a)?;
            let b = self.v3(idx[(i + 1) % idx.len()])?;
            n += Vec3::new(
                (a.y - b.y) * (a.z + b.z),
                (a.z - b.z) * (a.x + b.x),
                (a.x - b.x) * (a.y + b.y),
            );
        }
        if n.length_squared() < 1e-10 {
            return Err(format!("face {face} is degenerate"));
        }
        Ok(n.normalize())
    }

    /// Whether a local-space point lies inside `face`, including its boundary.
    /// Coplanar inset rings and caps overlap in plane equations but not in area,
    /// so viewport face picking needs this area test as well as the plane test.
    pub fn face_contains(&self, face: usize, point: Vec3, tolerance: f32) -> Result<bool, String> {
        let idx = self
            .faces
            .get(face)
            .ok_or_else(|| format!("face {face} is outside the mesh"))?;
        if idx.len() < 3 {
            return Err(format!("face {face} needs at least 3 vertices"));
        }
        let normal = self.face_normal(face)?;
        let centre = self.face_centroid(face)?;
        if (point - centre).dot(normal).abs() > tolerance {
            return Ok(false);
        }
        let seed = if normal.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
        let u = normal.cross(seed).normalize_or_zero();
        let v = normal.cross(u).normalize_or_zero();
        if u.length_squared() < 0.5 || v.length_squared() < 0.5 {
            return Ok(false);
        }
        let flat = |p: Vec3| {
            let d = p - centre;
            (d.dot(u), d.dot(v))
        };
        let p = flat(point);
        let poly: Vec<(f32, f32)> = idx.iter().map(|&i| self.v3(i).map(flat)).collect::<Result<_, _>>()?;
        let seg_dist = |a: (f32, f32), b: (f32, f32)| {
            let ab = (b.0 - a.0, b.1 - a.1);
            let len2 = ab.0 * ab.0 + ab.1 * ab.1;
            if len2 <= f32::EPSILON {
                return ((p.0 - a.0).powi(2) + (p.1 - a.1).powi(2)).sqrt();
            }
            let t = (((p.0 - a.0) * ab.0 + (p.1 - a.1) * ab.1) / len2).clamp(0.0, 1.0);
            let q = (a.0 + ab.0 * t, a.1 + ab.1 * t);
            ((p.0 - q.0).powi(2) + (p.1 - q.1).powi(2)).sqrt()
        };
        for i in 0..poly.len() {
            if seg_dist(poly[i], poly[(i + 1) % poly.len()]) <= tolerance {
                return Ok(true);
            }
        }
        let mut inside = false;
        for i in 0..poly.len() {
            let a = poly[i];
            let b = poly[(i + 1) % poly.len()];
            if (a.1 > p.1) != (b.1 > p.1) {
                let x = a.0 + (p.1 - a.1) * (b.0 - a.0) / (b.1 - a.1);
                if x > p.0 {
                    inside = !inside;
                }
            }
        }
        Ok(inside)
    }

    pub fn face_centroid(&self, face: usize) -> Result<Vec3, String> {
        let idx = self
            .faces
            .get(face)
            .ok_or_else(|| format!("face {face} is outside the mesh"))?;
        if idx.is_empty() {
            return Err(format!("face {face} is empty"));
        }
        let mut c = Vec3::ZERO;
        for &i in idx {
            c += self.v3(i)?;
        }
        Ok(c / idx.len() as f32)
    }

    fn bounds(&self) -> Result<(Vec3, Vec3), String> {
        if self.vertices.is_empty() {
            return Err("whitebox mesh has no vertices".into());
        }
        let mut lo = Vec3::splat(f32::MAX);
        let mut hi = Vec3::splat(f32::MIN);
        for p in &self.vertices {
            let p = Vec3::from(*p);
            if !p.is_finite() {
                return Err("whitebox mesh has a non-finite vertex".into());
            }
            lo = lo.min(p);
            hi = hi.max(p);
        }
        Ok((lo, hi))
    }

    fn validate(&self) -> Result<(), String> {
        self.bounds()?;
        for (fi, f) in self.faces.iter().enumerate() {
            if f.len() < 3 {
                return Err(format!("face {fi} needs at least 3 vertices"));
            }
            for &i in f {
                if i >= self.vertices.len() {
                    return Err(format!("face {fi} references missing vertex {i}"));
                }
            }
        }
        Ok(())
    }

    fn triangles(&self, color: [f32; 3]) -> Result<Vec<([DVec3; 3], [f32; 3])>, String> {
        self.validate()?;
        let mut out = Vec::new();
        for (fi, face) in self.faces.iter().enumerate() {
            let points: Vec<DVec3> = face
                .iter()
                .map(|&i| self.v3(i).map(|p| p.as_dvec3()))
                .collect::<Result<_, _>>()?;
            let normal = self.face_normal(fi)?.as_dvec3();
            for tri in triangulate_planar(&points, normal) {
                out.push((tri, color));
            }
        }
        if out.is_empty() {
            return Err("whitebox mesh has no faces".into());
        }
        Ok(out)
    }

    /// Bends one face. Kept for callers that address a single face by index.
    pub fn extrude_face(&mut self, face: usize, distance: f32) -> Result<(), String> {
        self.extrude_faces(&[face], distance)
    }

    /// ProBuilder-style region extrude: each selected face moves along its
    /// normal (vertices shared by several selected faces move along their
    /// averaged normal), new side walls are added only on the outer boundary
    /// of the selection, and the extruded caps keep their face indices.
    /// Negative distances push the faces inward to make a recess.
    pub fn extrude_faces(&mut self, faces: &[usize], distance: f32) -> Result<(), String> {
        if !distance.is_finite() || distance.abs() < 1e-5 {
            return Err("distance must be a non-zero number of studs".into());
        }
        let selected: std::collections::BTreeSet<usize> = faces.iter().copied().collect();
        if selected.is_empty() {
            return Err("select at least one face to extrude".into());
        }
        let mut normals = Vec::with_capacity(selected.len());
        for &face in &selected {
            if face >= self.faces.len() {
                return Err(format!("face {face} is outside the mesh"));
            }
            normals.push(self.face_normal(face)?);
        }
        let mut vertex_normal: std::collections::BTreeMap<usize, Vec3> = std::collections::BTreeMap::new();
        for (k, &face) in selected.iter().enumerate() {
            for &v in &self.faces[face] {
                *vertex_normal.entry(v).or_insert(Vec3::ZERO) += normals[k];
            }
        }
        let mut duplicate: std::collections::BTreeMap<usize, usize> = std::collections::BTreeMap::new();
        for (v, sum) in &vertex_normal {
            let dir = sum.normalize_or_zero();
            if dir.length_squared() < 0.5 {
                return Err("selected faces meet at a vertex with opposing normals".into());
            }
            let p = self.v3(*v)? + dir * distance;
            self.vertices.push(p.into());
            duplicate.insert(*v, self.vertices.len() - 1);
        }
        // A directed edge whose reverse is not also part of the selection lies
        // on the boundary, so it needs a side wall; internal edges do not.
        let mut directed: std::collections::BTreeSet<(usize, usize)> = std::collections::BTreeSet::new();
        for &face in &selected {
            let f = &self.faces[face];
            for i in 0..f.len() {
                directed.insert((f[i], f[(i + 1) % f.len()]));
            }
        }
        let mut walls = Vec::new();
        for &face in &selected {
            let f = self.faces[face].clone();
            for i in 0..f.len() {
                let a = f[i];
                let b = f[(i + 1) % f.len()];
                if directed.contains(&(b, a)) {
                    continue;
                }
                walls.push(vec![a, b, duplicate[&b], duplicate[&a]]);
            }
        }
        for &face in &selected {
            for v in self.faces[face].iter_mut() {
                *v = duplicate[v];
            }
        }
        self.faces.extend(walls);
        Ok(())
    }

    /// Scales `face` toward its centroid and turns the outer ring into faces.
    /// `factor` is the inset face's size as a fraction of the original (0.8 = 20% inset).
    pub fn inset_face(&mut self, face: usize, factor: f32) -> Result<usize, String> {
        if !factor.is_finite() || !(0.05..0.98).contains(&factor) {
            return Err("factor must be between 0.05 and 0.98".into());
        }
        self.inset_one(face, None, factor)?;
        Ok(face)
    }

    /// Insets every selected face: either by a distance in studs measured in
    /// from each edge (ProBuilder's default) or by percentage of the face.
    /// Each face gets its own inset ring and the inner face keeps its index.
    pub fn inset_faces(&mut self, faces: &[usize], amount: f32, as_percentage: bool) -> Result<(), String> {
        let selected: std::collections::BTreeSet<usize> = faces.iter().copied().collect();
        if selected.is_empty() {
            return Err("select at least one face to inset".into());
        }
        if !amount.is_finite() {
            return Err("inset amount must be a number".into());
        }
        for &face in &selected {
            if face >= self.faces.len() {
                return Err(format!("face {face} is outside the mesh"));
            }
        }
        if as_percentage {
            let factor = 1.0 - amount / 100.0;
            if !(0.02..=0.98).contains(&factor) {
                return Err("inset percentage must be between 2 and 98".into());
            }
            for &face in &selected {
                self.inset_one(face, None, factor)?;
            }
        } else {
            if amount <= 0.0 {
                return Err("inset distance must be positive".into());
            }
            for &face in &selected {
                self.inset_one(face, Some(amount), 0.0)?;
            }
        }
        Ok(())
    }

    fn inset_one(&mut self, face: usize, amount: Option<f32>, factor: f32) -> Result<(), String> {
        let n = self.face_normal(face)?;
        let centre = self.face_centroid(face)?;
        let old = self.faces[face].clone();
        let inner_points: Vec<Vec3> = match amount {
            Some(distance) => {
                let (u, v) = plane_axes(n);
                let flat: Vec<(f64, f64)> = old
                    .iter()
                    .map(|&i| {
                        let d = self.v3(i)? - centre;
                        Ok((d.dot(u) as f64, d.dot(v) as f64))
                    })
                    .collect::<Result<_, String>>()?;
                let area_before = signed_area_2d(&flat);
                if area_before <= 1e-12 {
                    return Err(format!("face {face} is degenerate"));
                }
                let inset = inset_polygon_2d(&flat, distance as f64)
                    .ok_or_else(|| format!("face {face} has a zero-length edge"))?;
                let area_after = signed_area_2d(&inset);
                let mut collapsed = area_after <= area_before * 0.001;
                if !collapsed {
                    for i in 0..flat.len() {
                        let j = (i + 1) % flat.len();
                        let ox = flat[j].0 - flat[i].0;
                        let oy = flat[j].1 - flat[i].1;
                        let nx = inset[j].0 - inset[i].0;
                        let ny = inset[j].1 - inset[i].1;
                        if nx * ox + ny * oy <= 0.0 {
                            collapsed = true;
                            break;
                        }
                    }
                }
                if collapsed {
                    return Err(format!("inset distance is too large for face {face}"));
                }
                inset
                    .iter()
                    .map(|&(x, y)| centre + u * x as f32 + v * y as f32)
                    .collect()
            }
            None => old
                .iter()
                .map(|&i| Ok(centre + (self.v3(i)? - centre) * factor))
                .collect::<Result<_, String>>()?,
        };
        let mut inner = Vec::with_capacity(old.len());
        for p in inner_points {
            self.vertices.push(p.into());
            inner.push(self.vertices.len() - 1);
        }
        for i in 0..old.len() {
            let j = (i + 1) % old.len();
            self.faces.push(vec![old[i], old[j], inner[j], inner[i]]);
        }
        self.faces[face] = inner;
        Ok(())
    }

    pub fn move_vertices(&mut self, vertices: &[usize], offset: Vec3) -> Result<(), String> {
        if vertices.is_empty() {
            return Err("vertices must not be empty".into());
        }
        if !offset.is_finite() {
            return Err("offset must be finite".into());
        }
        for &i in vertices {
            let p = self.v3(i)? + offset;
            self.vertices[i] = p.into();
        }
        Ok(())
    }

    /// Writes new positions for existing vertices (used by the transform
    /// gizmo when it edits selected elements in place).
    pub fn set_vertices(&mut self, vertices: &[usize], points: &[Vec3]) -> Result<(), String> {
        if vertices.len() != points.len() {
            return Err("vertex and point counts differ".into());
        }
        for (&i, p) in vertices.iter().zip(points) {
            if i >= self.vertices.len() {
                return Err(format!("vertex {i} is outside the mesh"));
            }
            if !p.is_finite() {
                return Err("vertex position must be finite".into());
            }
        }
        for (&i, p) in vertices.iter().zip(points) {
            self.vertices[i] = (*p).into();
        }
        Ok(())
    }

    pub fn vertex_position(&self, vertex: usize) -> Result<Vec3, String> {
        self.v3(vertex)
    }

    /// Planar triangles of one face, in the face's winding (for screen fills
    /// and hit testing of concave polygons).
    pub fn face_triangles(&self, face: usize) -> Result<Vec<[Vec3; 3]>, String> {
        let idx = self
            .faces
            .get(face)
            .ok_or_else(|| format!("face {face} is outside the mesh"))?;
        let points: Vec<DVec3> = idx
            .iter()
            .map(|&i| self.v3(i).map(|p| p.as_dvec3()))
            .collect::<Result<_, _>>()?;
        let normal = self.face_normal(face)?.as_dvec3();
        Ok(triangulate_planar(&points, normal)
            .into_iter()
            .map(|t| [t[0].as_vec3(), t[1].as_vec3(), t[2].as_vec3()])
            .collect())
    }

    pub fn bounds_of(&self) -> Result<(Vec3, Vec3), String> {
        self.bounds()
    }

    /// Undirected edges of every face, each pair ordered low-to-high, in a
    /// stable order (by lower vertex, then higher vertex).
    pub fn edges(&self) -> Vec<(usize, usize)> {
        let mut set = std::collections::BTreeSet::new();
        for face in &self.faces {
            for i in 0..face.len() {
                let a = face[i];
                let b = face[(i + 1) % face.len()];
                if a != b {
                    set.insert(edge_key(a, b));
                }
            }
        }
        set.into_iter().collect()
    }

    pub fn faces_using_edge(&self, a: usize, b: usize) -> Vec<usize> {
        let key = edge_key(a, b);
        let mut out = Vec::new();
        for (fi, face) in self.faces.iter().enumerate() {
            let uses = (0..face.len()).any(|i| {
                edge_key(face[i], face[(i + 1) % face.len()]) == key
            });
            if uses {
                out.push(fi);
            }
        }
        out
    }

    /// Vertices touched by a set of faces.
    pub fn vertices_of_faces(&self, faces: &[usize]) -> Vec<usize> {
        let mut set = std::collections::BTreeSet::new();
        for &f in faces {
            if let Some(face) = self.faces.get(f) {
                set.extend(face.iter().copied());
            }
        }
        set.into_iter().collect()
    }

    pub fn delete_face(&mut self, face: usize) -> Result<(), String> {
        self.delete_faces(&[face])
    }

    pub fn delete_faces(&mut self, faces: &[usize]) -> Result<(), String> {
        let selected: std::collections::BTreeSet<usize> = faces.iter().copied().collect();
        if selected.is_empty() {
            return Err("select at least one face to delete".into());
        }
        for &face in &selected {
            if face >= self.faces.len() {
                return Err(format!("face {face} is outside the mesh"));
            }
        }
        if selected.len() >= self.faces.len() {
            return Err("cannot delete every face of the mesh".into());
        }
        let mut out = Vec::with_capacity(self.faces.len() - selected.len());
        for (i, f) in self.faces.iter().enumerate() {
            if !selected.contains(&i) {
                out.push(f.clone());
            }
        }
        self.faces = out;
        self.compact_vertices();
        Ok(())
    }

    /// Drops vertices no face uses and renumbers the rest in order of first use.
    pub fn compact_vertices(&mut self) {
        let mut remap = vec![usize::MAX; self.vertices.len()];
        let mut keep: Vec<[f32; 3]> = Vec::new();
        for face in &mut self.faces {
            face.retain(|&v| v < remap.len());
            for v in face.iter_mut() {
                if remap[*v] == usize::MAX {
                    remap[*v] = keep.len();
                    keep.push(self.vertices[*v]);
                }
                *v = remap[*v];
            }
        }
        self.vertices = keep;
    }

    pub fn flip_face(&mut self, face: usize) -> Result<(), String> {
        self.flip_faces(&[face])
    }

    pub fn flip_faces(&mut self, faces: &[usize]) -> Result<(), String> {
        if faces.is_empty() {
            return Err("select at least one face to flip".into());
        }
        for &face in faces {
            let f = self
                .faces
                .get_mut(face)
                .ok_or_else(|| format!("face {face} is outside the mesh"))?;
            f.reverse();
        }
        Ok(())
    }

    /// Splits every selected face into one quad per corner using edge midpoints
    /// and the face centre; `steps` repeats the split on the new faces.
    /// Returns the indices of every face the subdivision produced.
    pub fn subdivide_faces(&mut self, faces: &[usize], steps: usize) -> Result<Vec<usize>, String> {
        let selected: std::collections::BTreeSet<usize> = faces.iter().copied().collect();
        if selected.is_empty() {
            return Err("select at least one face to subdivide".into());
        }
        if !(1..=6).contains(&steps) {
            return Err("subdivisions must be between 1 and 6".into());
        }
        for &face in &selected {
            if face >= self.faces.len() {
                return Err(format!("face {face} is outside the mesh"));
            }
        }
        let mut current: Vec<usize> = selected.into_iter().collect();
        for _ in 0..steps {
            let mut produced = Vec::new();
            let mut midpoint_cache: std::collections::HashMap<(usize, usize), usize> = std::collections::HashMap::new();
            for &face in &current {
                let ids = self.faces[face].clone();
                let n = ids.len();
                let centre = self.face_centroid(face)?;
                self.vertices.push(centre.into());
                let centre_id = self.vertices.len() - 1;
                let mut mids = Vec::with_capacity(n);
                for i in 0..n {
                    let a = ids[i];
                    let b = ids[(i + 1) % n];
                    let key = edge_key(a, b);
                    let mid = match midpoint_cache.get(&key) {
                        Some(&m) => m,
                        None => {
                            let p = (self.v3(a)? + self.v3(b)?) * 0.5;
                            self.vertices.push(p.into());
                            let m = self.vertices.len() - 1;
                            midpoint_cache.insert(key, m);
                            m
                        }
                    };
                    mids.push(mid);
                }
                let mut children = Vec::with_capacity(n);
                for i in 0..n {
                    let prev_mid = mids[(i + n - 1) % n];
                    let next_mid = mids[i];
                    children.push(vec![ids[i], next_mid, centre_id, prev_mid]);
                }
                self.faces[face] = children[0].clone();
                produced.push(face);
                for quad in children.into_iter().skip(1) {
                    self.faces.push(quad);
                    produced.push(self.faces.len() - 1);
                }
            }
            current = produced;
        }
        Ok(current)
    }

    /// Merges a selection of connected, coplanar faces into one polygon.
    /// Returns the merged face's index (the lowest index of the selection).
    pub fn merge_faces(&mut self, faces: &[usize]) -> Result<usize, String> {
        let selected: std::collections::BTreeSet<usize> = faces.iter().copied().collect();
        if selected.len() < 2 {
            return Err("select at least two faces to merge".into());
        }
        let mut normal = Vec3::ZERO;
        let mut anchor = Vec3::ZERO;
        for (k, &face) in selected.iter().enumerate() {
            if face >= self.faces.len() {
                return Err(format!("face {face} is outside the mesh"));
            }
            let n = self.face_normal(face)?;
            if k == 0 {
                normal = n;
                anchor = self.face_centroid(face)?;
            } else if n.dot(normal) < 0.9999 {
                return Err("merge needs coplanar faces facing the same way".into());
            }
        }
        for &face in &selected {
            let c = self.face_centroid(face)?;
            if (c - anchor).dot(normal).abs() > 1e-3 {
                return Err("merge needs coplanar faces facing the same way".into());
            }
        }
        // Cancel internal edges (each appears once in each direction); what is
        // left is the boundary of the group.
        let mut boundary: std::collections::BTreeSet<(usize, usize)> = std::collections::BTreeSet::new();
        for &face in &selected {
            let f = &self.faces[face];
            for i in 0..f.len() {
                let e = (f[i], f[(i + 1) % f.len()]);
                if !boundary.remove(&(e.1, e.0)) {
                    boundary.insert(e);
                }
            }
        }
        let mut next: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
        for &(a, b) in &boundary {
            if next.insert(a, b).is_some() {
                return Err("merge needs a single boundary (faces cannot form a ring or pinch at a vertex)".into());
            }
        }
        let start = boundary
            .iter()
            .next()
            .map(|&(a, _)| a)
            .ok_or("merge found no boundary")?;
        let mut loop_ids = vec![start];
        let mut cur = start;
        loop {
            let Some(&step) = next.get(&cur) else {
                return Err("faces are not connected by shared edges".into());
            };
            cur = step;
            if cur == start {
                break;
            }
            if loop_ids.len() > boundary.len() {
                return Err("merge boundary does not close".into());
            }
            loop_ids.push(cur);
        }
        if loop_ids.len() < 3 || loop_ids.len() != boundary.len() {
            return Err("faces are not one connected, hole-free region".into());
        }
        // Drop boundary vertices that only split a straight edge (for example
        // the midpoints left behind by Subdivide, or a split from CSG).
        let mut cleaned = Vec::with_capacity(loop_ids.len());
        for i in 0..loop_ids.len() {
            let prev = loop_ids[(i + loop_ids.len() - 1) % loop_ids.len()];
            let cur = loop_ids[i];
            let next = loop_ids[(i + 1) % loop_ids.len()];
            let d1 = (self.v3(cur)? - self.v3(prev)?).normalize_or_zero();
            let d2 = (self.v3(next)? - self.v3(cur)?).normalize_or_zero();
            if d1.cross(d2).length() > 1e-4 {
                cleaned.push(cur);
            }
        }
        if cleaned.len() < 3 {
            return Err("merge would leave fewer than three corners".into());
        }
        let loop_ids = cleaned;
        let target = *selected.iter().next().ok_or("no faces selected")?;
        let mut trial = self.clone();
        trial.faces[target] = loop_ids.clone();
        let merged_normal = trial.face_normal(target)?;
        if merged_normal.dot(normal) < 0.999 {
            return Err("merge would invert the merged face".into());
        }
        self.faces[target] = loop_ids;
        let mut to_remove: Vec<usize> = selected.into_iter().filter(|&f| f != target).collect();
        to_remove.sort_unstable_by(|a, b| b.cmp(a));
        for f in to_remove {
            self.faces.remove(f);
        }
        self.compact_vertices();
        Ok(target)
    }

    /// Merges vertices closer than `tolerance`, deleting faces that collapse.
    pub fn weld_vertices(&mut self, tolerance: f32) -> Result<usize, String> {
        if !tolerance.is_finite() || tolerance <= 0.0 {
            return Err("tolerance must be positive".into());
        }
        let mut remap: Vec<usize> = (0..self.vertices.len()).collect();
        let mut merged = 0;
        for i in 0..self.vertices.len() {
            if remap[i] != i {
                continue;
            }
            let a = Vec3::from(self.vertices[i]);
            for j in i + 1..self.vertices.len() {
                if remap[j] == j && a.distance(Vec3::from(self.vertices[j])) <= tolerance {
                    remap[j] = i;
                    merged += 1;
                }
            }
        }
        for face in &mut self.faces {
            for i in &mut *face {
                *i = remap[*i];
            }
            face.dedup();
            if face.len() > 1 && face.first() == face.last() {
                face.pop();
            }
        }
        self.faces.retain(|f| f.len() >= 3);
        self.validate()?;
        Ok(merged)
    }
}

pub fn cube(size: Vec3) -> Mesh {
    let (x, y, z) = (size.x * 0.5, size.y * 0.5, size.z * 0.5);
    Mesh {
        vertices: [
            [-x, -y, -z],
            [x, -y, -z],
            [x, y, -z],
            [-x, y, -z],
            [-x, -y, z],
            [x, -y, z],
            [x, y, z],
            [-x, y, z],
        ]
        .into(),
        faces: vec![
            vec![0, 3, 2, 1],
            vec![4, 5, 6, 7],
            vec![3, 7, 6, 2],
            vec![0, 1, 5, 4],
            vec![1, 2, 6, 5],
            vec![0, 4, 7, 3],
        ],
    }
}

/// A triangular prism rising from z+ low to z- high, useful as a ramp.
pub fn wedge(size: Vec3) -> Mesh {
    let (x, y, z) = (size.x * 0.5, size.y * 0.5, size.z * 0.5);
    Mesh {
        vertices: [
            [-x, -y, -z],
            [x, -y, -z],
            [-x, y, -z],
            [x, y, -z],
            [-x, -y, z],
            [x, -y, z],
        ]
        .into(),
        faces: vec![
            vec![0, 2, 3, 1],
            vec![0, 1, 5, 4],
            vec![0, 4, 2],
            vec![1, 3, 5],
            vec![2, 4, 5, 3],
        ],
    }
}

pub fn cylinder(size: Vec3, sides: usize) -> Result<Mesh, String> {
    if !(3..=128).contains(&sides) {
        return Err("sides must be between 3 and 128".into());
    }
    let (rx, ry, rz) = (size.x * 0.5, size.y * 0.5, size.z * 0.5);
    let mut vertices = Vec::with_capacity(sides * 2);
    for y in [-ry, ry] {
        for i in 0..sides {
            let a = i as f32 / sides as f32 * std::f32::consts::TAU;
            vertices.push([a.cos() * rx, y, a.sin() * rz]);
        }
    }
    let bottom: Vec<usize> = (0..sides).collect();
    let top: Vec<usize> = (sides..sides * 2).rev().collect();
    let mut faces = vec![bottom, top];
    for i in 0..sides {
        let j = (i + 1) % sides;
        faces.push(vec![i, sides + i, sides + j, j]);
    }
    Ok(Mesh { vertices, faces })
}

/// A ProBuilder-style poly shape: a flat XZ footprint extruded upward by `height`.
/// Points must be ordered clockwise or anticlockwise and describe a simple polygon.
pub fn prism(points: &[[f32; 2]], height: f32) -> Result<Mesh, String> {
    if points.len() < 3 {
        return Err("a prism needs at least 3 footprint points".into());
    }
    if !height.is_finite() || height.abs() < 0.001 {
        return Err("height must be non-zero".into());
    }
    let mut area = 0.0;
    for i in 0..points.len() {
        let a = points[i];
        let b = points[(i + 1) % points.len()];
        area += a[0] * b[1] - b[0] * a[1];
    }
    if area.abs() < 1e-6 {
        return Err("footprint area is zero".into());
    }
    if !polygon_is_simple(points) {
        return Err("footprint edges cross each other".into());
    }
    let ccw = area > 0.0;
    let mut vertices = Vec::with_capacity(points.len() * 2);
    for p in points {
        vertices.push([p[0], 0.0, p[1]]);
    }
    for p in points {
        vertices.push([p[0], height, p[1]]);
    }
    let n = points.len();
    let mut bottom: Vec<usize> = (0..n).collect();
    let mut top: Vec<usize> = (n..n * 2).collect();
    if ccw == height.is_sign_positive() {
        top.reverse();
    } else {
        bottom.reverse();
    }
    let mut faces = vec![bottom, top];
    for i in 0..n {
        let j = (i + 1) % n;
        let mut side = vec![i, j, n + j, n + i];
        if ccw == height.is_sign_positive() {
            side.reverse();
        }
        faces.push(side);
    }
    Ok(Mesh { vertices, faces })
}

/// Whether a closed 2D polygon has no crossing edges (touching edges count
/// as crossing). Adjacent edges sharing a corner are allowed.
pub fn polygon_is_simple(points: &[[f32; 2]]) -> bool {
    fn orient(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    }
    fn on_segment(a: [f32; 2], b: [f32; 2], p: [f32; 2]) -> bool {
        p[0] >= a[0].min(b[0]) - 1e-6
            && p[0] <= a[0].max(b[0]) + 1e-6
            && p[1] >= a[1].min(b[1]) - 1e-6
            && p[1] <= a[1].max(b[1]) + 1e-6
    }
    fn segments_touch(a: [f32; 2], b: [f32; 2], c: [f32; 2], d: [f32; 2]) -> bool {
        let o1 = orient(a, b, c);
        let o2 = orient(a, b, d);
        let o3 = orient(c, d, a);
        let o4 = orient(c, d, b);
        if (o1 > 1e-7 && o2 < -1e-7 || o1 < -1e-7 && o2 > 1e-7)
            && (o3 > 1e-7 && o4 < -1e-7 || o3 < -1e-7 && o4 > 1e-7)
        {
            return true;
        }
        (o1.abs() <= 1e-7 && on_segment(a, b, c))
            || (o2.abs() <= 1e-7 && on_segment(a, b, d))
            || (o3.abs() <= 1e-7 && on_segment(c, d, a))
            || (o4.abs() <= 1e-7 && on_segment(c, d, b))
    }
    let n = points.len();
    if n < 3 {
        return false;
    }
    for i in 0..n {
        let a = points[i];
        let b = points[(i + 1) % n];
        if (a[0] - b[0]).abs() < 1e-7 && (a[1] - b[1]).abs() < 1e-7 {
            return false;
        }
        for j in i + 2..n {
            if i == 0 && j == n - 1 {
                continue;
            }
            let c = points[j];
            let d = points[(j + 1) % n];
            if segments_touch(a, b, c, d) {
                return false;
            }
        }
    }
    true
}

/// Extrudes a closed 2D profile given as `(z, y)` points across `width` on X.
fn extrude_profile_x(profile: &[(f32, f32)], width: f32) -> Result<Mesh, String> {
    if profile.len() < 3 {
        return Err("a profile needs at least 3 points".into());
    }
    let half = width * 0.5;
    let n = profile.len();
    let mut vertices = Vec::with_capacity(n * 2);
    for &(z, y) in profile {
        vertices.push([-half, y, z]);
    }
    for &(z, y) in profile {
        vertices.push([half, y, z]);
    }
    let mut faces = Vec::with_capacity(n + 2);
    let left: Vec<usize> = (0..n).collect();
    let right: Vec<usize> = (n..n * 2).rev().collect();
    faces.push(left);
    faces.push(right);
    for i in 0..n {
        let j = (i + 1) % n;
        faces.push(vec![i, n + i, n + j, j]);
    }
    let mut mesh = Mesh { vertices, faces };
    orient_outward(&mut mesh)?;
    Ok(mesh)
}

/// ProBuilder-style staircase: `steps` treads rising from the front (z+) at
/// ground level to the back (z-) at full `size.y`.
pub fn stairs(size: Vec3, steps: usize) -> Result<Mesh, String> {
    if !(1..=64).contains(&steps) {
        return Err("steps must be between 1 and 64".into());
    }
    if !size.is_finite() || size.cmple(Vec3::ZERO).any() {
        return Err("size components must be positive".into());
    }
    let count = steps as f32;
    let half_d = size.z * 0.5;
    let run = size.z / count;
    let rise = size.y / count;
    let mut profile: Vec<(f32, f32)> = Vec::new();
    profile.push((half_d, 0.0));
    profile.push((-half_d, 0.0));
    profile.push((-half_d, size.y));
    for k in 0..steps {
        let z = -half_d + (k + 1) as f32 * run;
        profile.push((z, size.y - k as f32 * rise));
        if k + 1 < steps {
            profile.push((z, size.y - (k + 1) as f32 * rise));
        }
    }
    extrude_profile_x(&profile, size.x)
}

/// A half-ring arch standing on the ground: the semicircular opening has
/// radius `(size.x - thickness) / 2` and the outer curve radius `size.x / 2`,
/// rising `size.y`; extruded along Z by `size.z`. `wall` is the radial
/// thickness of the arch ring.
pub fn arch(size: Vec3, sides: usize, wall: f32) -> Result<Mesh, String> {
    if !(4..=128).contains(&sides) {
        return Err("sides must be between 4 and 128".into());
    }
    if !size.is_finite() || size.cmple(Vec3::ZERO).any() {
        return Err("size components must be positive".into());
    }
    let half_w = size.x * 0.5;
    let outer_r = half_w;
    let inner_r = outer_r - wall;
    if inner_r <= 0.01 || wall <= 0.0 {
        return Err("arch wall must be positive and thinner than half its width".into());
    }
    let scale_y = size.y / outer_r;
    let half_segments = sides.max(4);
    let mut profile: Vec<(f32, f32)> = Vec::new();
    for i in 0..=half_segments {
        let a = std::f32::consts::PI * i as f32 / half_segments as f32;
        profile.push((outer_r * a.cos(), outer_r * a.sin() * scale_y));
    }
    for i in (0..=half_segments).rev() {
        let a = std::f32::consts::PI * i as f32 / half_segments as f32;
        profile.push((inner_r * a.cos(), inner_r * a.sin() * scale_y));
    }
    extrude_profile_x(&profile, size.z)
}

pub fn cone(size: Vec3, sides: usize) -> Result<Mesh, String> {
    if !(3..=128).contains(&sides) {
        return Err("sides must be between 3 and 128".into());
    }
    if !size.is_finite() || size.cmple(Vec3::ZERO).any() {
        return Err("size components must be positive".into());
    }
    let (rx, ry, rz) = (size.x * 0.5, size.y * 0.5, size.z * 0.5);
    let mut vertices = Vec::with_capacity(sides + 1);
    for i in 0..sides {
        let a = i as f32 / sides as f32 * std::f32::consts::TAU;
        vertices.push([a.cos() * rx, -ry, a.sin() * rz]);
    }
    vertices.push([0.0, ry, 0.0]);
    let apex = sides;
    let mut faces = vec![(0..sides).collect::<Vec<_>>()];
    for i in 0..sides {
        faces.push(vec![i, apex, (i + 1) % sides]);
    }
    let mut mesh = Mesh { vertices, faces };
    orient_outward(&mut mesh)?;
    Ok(mesh)
}

/// UV sphere scaled to `size`, with `sides` around the equator and `rings`
/// bands from pole to pole.
pub fn sphere(size: Vec3, sides: usize, rings: usize) -> Result<Mesh, String> {
    if !(3..=128).contains(&sides) {
        return Err("sides must be between 3 and 128".into());
    }
    if !(2..=64).contains(&rings) {
        return Err("rings must be between 2 and 64".into());
    }
    if !size.is_finite() || size.cmple(Vec3::ZERO).any() {
        return Err("size components must be positive".into());
    }
    let (rx, ry, rz) = (size.x * 0.5, size.y * 0.5, size.z * 0.5);
    let mut vertices = Vec::new();
    vertices.push([0.0, ry, 0.0]);
    for r in 1..rings {
        let phi = std::f32::consts::PI * r as f32 / rings as f32;
        for i in 0..sides {
            let a = i as f32 / sides as f32 * std::f32::consts::TAU;
            vertices.push([rx * phi.sin() * a.cos(), ry * phi.cos(), rz * phi.sin() * a.sin()]);
        }
    }
    let north = 0usize;
    let south = vertices.len();
    vertices.push([0.0, -ry, 0.0]);
    let ring = |r: usize, i: usize| 1 + (r - 1) * sides + (i % sides);
    let mut faces = Vec::new();
    for i in 0..sides {
        faces.push(vec![north, ring(1, i), ring(1, i + 1)]);
    }
    for r in 1..rings - 1 {
        for i in 0..sides {
            faces.push(vec![ring(r, i), ring(r + 1, i), ring(r + 1, i + 1), ring(r, i + 1)]);
        }
    }
    for i in 0..sides {
        faces.push(vec![south, ring(rings - 1, i + 1), ring(rings - 1, i)]);
    }
    let mut mesh = Mesh { vertices, faces };
    orient_outward(&mut mesh)?;
    Ok(mesh)
}

/// Ring torus in the XZ plane: `size.y` is the tube diameter and
/// `min(size.x, size.z)` the outer diameter.
pub fn torus(size: Vec3, sides: usize, tube_sides: usize) -> Result<Mesh, String> {
    if !(8..=128).contains(&sides) {
        return Err("sides must be between 8 and 128".into());
    }
    if !(4..=64).contains(&tube_sides) {
        return Err("tube sides must be between 4 and 64".into());
    }
    if !size.is_finite() || size.cmple(Vec3::ZERO).any() {
        return Err("size components must be positive".into());
    }
    let tube = size.y * 0.5;
    let ring_radius = size.x.min(size.z) * 0.5 - tube;
    if ring_radius <= 0.01 {
        return Err("torus tube must be thinner than its outer diameter".into());
    }
    let mut vertices = Vec::with_capacity(sides * tube_sides);
    for i in 0..sides {
        let a = i as f32 / sides as f32 * std::f32::consts::TAU;
        for j in 0..tube_sides {
            let b = j as f32 / tube_sides as f32 * std::f32::consts::TAU;
            let radius = ring_radius + tube * b.cos();
            vertices.push([radius * a.cos(), tube * b.sin(), radius * a.sin()]);
        }
    }
    let idx = |i: usize, j: usize| (i % sides) * tube_sides + (j % tube_sides);
    let mut faces = Vec::with_capacity(sides * tube_sides);
    for i in 0..sides {
        for j in 0..tube_sides {
            faces.push(vec![idx(i, j), idx(i + 1, j), idx(i + 1, j + 1), idx(i, j + 1)]);
        }
    }
    let mut mesh = Mesh { vertices, faces };
    orient_outward(&mut mesh)?;
    Ok(mesh)
}

/// Hollow tube along Y: `size.x` / `size.z` are the outer diameters and
/// `wall` the radial wall thickness.
pub fn pipe(size: Vec3, sides: usize, wall: f32) -> Result<Mesh, String> {
    if !(3..=128).contains(&sides) {
        return Err("sides must be between 3 and 128".into());
    }
    if !size.is_finite() || size.cmple(Vec3::ZERO).any() {
        return Err("size components must be positive".into());
    }
    let (half, half_h) = (size.x * 0.5, size.y * 0.5);
    let half_z = size.z * 0.5;
    let inner_x = half - wall;
    let inner_z = half_z - wall;
    if !wall.is_finite() || inner_x <= 0.005 || inner_z <= 0.005 {
        return Err("pipe wall must be positive and thinner than half the outer size".into());
    }
    let ring = |i: usize| i as f32 / sides as f32 * std::f32::consts::TAU;
    // 0..sides: outer bottom, outer top, inner bottom, inner top.
    let mut vertices = Vec::with_capacity(sides * 4);
    for (y, rx, rz) in [(-half_h, half, half_z), (half_h, half, half_z), (-half_h, inner_x, inner_z), (half_h, inner_x, inner_z)] {
        for i in 0..sides {
            let a = ring(i);
            vertices.push([rx * a.cos(), y, rz * a.sin()]);
        }
    }
    let ob = |i: usize| i % sides;
    let ot = |i: usize| sides + i % sides;
    let ib = |i: usize| sides * 2 + i % sides;
    let it = |i: usize| sides * 3 + i % sides;
    let mut faces = Vec::with_capacity(sides * 4);
    for i in 0..sides {
        let j = i + 1;
        faces.push(vec![ob(i), ot(i), ot(j), ob(j)]); // outer wall, facing out
        faces.push(vec![ib(i), ib(j), it(j), it(i)]); // inner wall, facing the axis
        faces.push(vec![ot(i), it(i), it(j), ot(j)]); // top ring, facing up
        faces.push(vec![ob(i), ob(j), ib(j), ib(i)]); // bottom ring, facing down
    }
    let mesh = Mesh { vertices, faces };
    Ok(mesh)
}

/// Subdivided flat plane in the XZ plane facing +Y, `nx` by `nz` quads.
pub fn plane(size: Vec3, nx: usize, nz: usize) -> Result<Mesh, String> {
    if !(1..=64).contains(&nx) || !(1..=64).contains(&nz) {
        return Err("subdivisions must be between 1 and 64".into());
    }
    if !size.is_finite() || size.x <= 0.0 || size.z <= 0.0 {
        return Err("plane size must be positive".into());
    }
    let mut vertices = Vec::with_capacity((nx + 1) * (nz + 1));
    for iz in 0..=nz {
        for ix in 0..=nx {
            let x = (ix as f32 / nx as f32 - 0.5) * size.x;
            let z = (iz as f32 / nz as f32 - 0.5) * size.z;
            vertices.push([x, 0.0, z]);
        }
    }
    let id = |ix: usize, iz: usize| iz * (nx + 1) + ix;
    let mut faces = Vec::with_capacity(nx * nz);
    for iz in 0..nz {
        for ix in 0..nx {
            faces.push(vec![id(ix, iz), id(ix, iz + 1), id(ix + 1, iz + 1), id(ix + 1, iz)]);
        }
    }
    Ok(Mesh { vertices, faces })
}

/// Options for the ProBuilder-style shape library.
#[derive(Clone, Debug)]
pub struct ShapeOptions {
    /// Sides around round shapes (cylinder, cone, sphere, torus, pipe, arch).
    pub sides: usize,
    /// Sphere bands / torus tube sides.
    pub rings: usize,
    /// Stair steps or plane subdivisions.
    pub steps: usize,
    /// Radial wall thickness for pipes and arches (0 = automatic).
    pub wall: f32,
    /// Footprint `[x, z]` points for prism shapes.
    pub points: Vec<[f32; 2]>,
}

impl Default for ShapeOptions {
    fn default() -> Self {
        Self {
            sides: 16,
            rings: 8,
            steps: 4,
            wall: 0.0,
            points: Vec::new(),
        }
    }
}

/// Looks up a shape by its menu / MCP name.
pub fn shape(kind: &str, size: Vec3, opts: &ShapeOptions) -> Result<Mesh, String> {
    if !size.is_finite() || size.cmple(Vec3::splat(0.001)).any() {
        return Err("size components must be at least 0.001".into());
    }
    match kind {
        "box" | "cube" => Ok(cube(size)),
        "wedge" | "ramp" => Ok(wedge(size)),
        "cylinder" => cylinder(size, opts.sides),
        "prism" | "polyshape" | "poly" => prism(&opts.points, size.y),
        "stairs" | "stair" | "steps" => stairs(size, opts.steps),
        "cone" => cone(size, opts.sides),
        "sphere" | "ball" => sphere(size, opts.sides, opts.rings),
        "torus" => torus(size, opts.sides, opts.rings),
        "pipe" => {
            let wall = if opts.wall > 0.0 {
                opts.wall
            } else {
                size.x.min(size.z) * 0.15
            };
            pipe(size, opts.sides, wall)
        }
        "arch" => {
            let wall = if opts.wall > 0.0 {
                opts.wall
            } else {
                size.x * 0.2
            };
            arch(size, opts.sides, wall)
        }
        "plane" => plane(size, opts.steps, opts.steps),
        other => Err(format!("unknown whitebox shape {other:?}")),
    }
}

/// Names of every shape the library can build, in menu order.
pub const SHAPE_NAMES: &[&str] = &[
    "box", "stairs", "wedge", "prism", "cylinder", "cone", "sphere", "torus", "pipe", "arch", "plane",
];

fn mesh_polys(mesh: &Mesh, color: [f32; 3]) -> Result<Vec<csg::Poly>, String> {
    mesh.validate()?;
    let mut out = Vec::new();
    for face in &mesh.faces {
        let v: Vec<DVec3> = face
            .iter()
            .map(|&i| mesh.v3(i).map(|p| p.as_dvec3()))
            .collect::<Result<_, _>>()?;
        out.push(csg::Poly::new(v, color).ok_or("whitebox mesh contains a degenerate face")?);
    }
    Ok(out)
}

/// Returns a copy moved/rotated inside the same local space.
pub fn transformed(mesh: &Mesh, frame: Xform) -> Mesh {
    let mut out = mesh.clone();
    for p in &mut out.vertices {
        *p = frame.apply(Vec3::from(*p)).into();
    }
    out
}

#[derive(Clone, Copy)]
pub enum BooleanOp {
    Union,
    Subtract,
    Intersect,
}

/// Runs the engine's BSP CSG directly on two editable meshes and keeps the
/// resulting planar polygons editable instead of reducing them to loose triangles.
pub fn boolean(base: &Mesh, cutter: &Mesh, op: BooleanOp, color: [f32; 3]) -> Result<Mesh, String> {
    let a = mesh_polys(base, color)?;
    let b = mesh_polys(cutter, color)?;
    let polys = match op {
        BooleanOp::Union => csg::union(a, b),
        BooleanOp::Subtract => csg::subtract(a, b),
        BooleanOp::Intersect => csg::intersect(a, b),
    };
    let polys = csg::close_polys(&polys);
    if polys.is_empty() {
        return Err("boolean result is empty".into());
    }
    let mut vertices = Vec::new();
    let mut faces = Vec::with_capacity(polys.len());
    let mut remap: rustc_hash::FxHashMap<[u32; 3], usize> = rustc_hash::FxHashMap::default();
    for poly in &polys {
        let mut face = Vec::with_capacity(poly.v.len());
        for p in &poly.v {
            let v = [p.x as f32, p.y as f32, p.z as f32];
            let key = v.map(f32::to_bits);
            let id = *remap.entry(key).or_insert_with(|| {
                vertices.push(v);
                vertices.len() - 1
            });
            if face.last() != Some(&id) {
                face.push(id);
            }
        }
        if face.len() > 1 && face.first() == face.last() {
            face.pop();
        }
        if face.len() >= 3 {
            faces.push(face);
        }
    }
    if faces.is_empty() {
        return Err("boolean result is empty".into());
    }
    Ok(Mesh { vertices, faces })
}

fn bake_triangles(mesh: &Mesh, color: [f32; 3]) -> Result<Vec<([DVec3; 3], [f32; 3])>, String> {
    let polys = csg::close_polys(&mesh_polys(mesh, color)?);
    let mut out = Vec::new();
    for poly in &polys {
        if poly.v.len() < 3 {
            continue;
        }
        let normal = poly.normal();
        for tri in triangulate_planar(&poly.v, normal) {
            out.push((tri, color));
        }
    }
    if out.is_empty() {
        return Err("whitebox mesh has no faces".into());
    }
    Ok(out)
}

fn baked(mesh: &Mesh, color: [f32; 3]) -> Result<(Mesh, ops::Piece), String> {
    let tris = bake_triangles(mesh, color)?;
    let piece = ops::piece_in(
        &tris,
        Xform {
            pos: Vec3::ZERO,
            rot: glam::Mat3::IDENTITY,
        },
        true,
    )
    .map_err(|e| e.to_string())?;
    let center = piece.xf.pos;
    let mut centred = mesh.clone();
    for p in &mut centred.vertices {
        p[0] -= center.x;
        p[1] -= center.y;
        p[2] -= center.z;
    }
    Ok((centred, piece))
}

fn attrs_with_mesh(attrs: Option<Attributes>, mesh: &Mesh) -> Result<Attributes, String> {
    let mut attrs = attrs.unwrap_or_default();
    let json = serde_json::to_string(mesh).map_err(|e| format!("whitebox mesh JSON: {e}"))?;
    attrs.insert(MESH_ATTR.into(), Variant::String(json));
    Ok(attrs)
}

fn vector(size: Vec3) -> Variant {
    Variant::Vector3(rbx_dom_weak::types::Vector3::new(size.x, size.y, size.z))
}

fn append_baked_props(
    b: InstanceBuilder,
    piece: &ops::Piece,
    attrs: Attributes,
) -> InstanceBuilder {
    let mut b = b
        .with_property("CFrame", Variant::CFrame(piece.xf.to_cframe()))
        .with_property("Size", vector(piece.size))
        .with_property("InitialSize", vector(piece.size))
        .with_property(
            "MeshData2",
            Variant::SharedString(SharedString::new(piece.blob.clone())),
        )
        .with_property("UsePartColor", Variant::Bool(true))
        .with_property("SmoothingAngle", Variant::Float32(0.0))
        .with_property("TriangleCount", Variant::Int32(piece.tris as i32))
        .with_property("CollisionFidelity", Variant::Enum(Enum::from_u32(0)))
        .with_property("RenderFidelity", Variant::Enum(Enum::from_u32(0)))
        .with_property("FluidFidelity", Variant::Enum(Enum::from_u32(0)))
        .with_property("Attributes", Variant::Attributes(attrs));
    for (k, v) in piece.phys.dom_properties() {
        b = b.with_property(k, v);
    }
    b
}

/// A serializable whitebox union. `frame` is the desired pivot placement;
/// baking recentres it on the geometry exactly like a CSG result.
pub fn builder(
    mesh: &Mesh,
    frame: Xform,
    name: &str,
    color: [f32; 3],
) -> Result<InstanceBuilder, String> {
    let (centred, mut piece) = baked(mesh, color)?;
    piece.xf.pos = frame.pos + frame.rot * piece.xf.pos;
    piece.xf.rot = frame.rot;
    let attrs = attrs_with_mesh(None, &centred)?;
    let color = rbx_dom_weak::types::Color3uint8::new(
        (color[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (color[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (color[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    );
    let b = InstanceBuilder::new("UnionOperation")
        .with_name(if name.trim().is_empty() {
            "Whitebox"
        } else {
            name
        })
        .with_property("Anchored", Variant::Bool(true))
        .with_property("Color", Variant::Color3uint8(color));
    Ok(append_baked_props(b, &piece, attrs))
}

fn attr_text(v: &Variant) -> Option<&str> {
    match v {
        Variant::String(s) => Some(s),
        Variant::BinaryString(s) => std::str::from_utf8(s.as_ref()).ok(),
        _ => None,
    }
}

pub fn mesh_of(doc: &Document, r: Ref) -> Result<Mesh, String> {
    let Some(Variant::Attributes(attrs)) = doc.prop(r, "Attributes") else {
        return Err("selection is not a whitebox mesh".into());
    };
    let Some(json) = attrs.get(MESH_ATTR).and_then(attr_text) else {
        return Err("selection is not a whitebox mesh".into());
    };
    let mesh: Mesh =
        serde_json::from_str(json).map_err(|e| format!("invalid whitebox mesh data: {e}"))?;
    mesh.validate()?;
    Ok(mesh)
}

/// The editable mesh in the union's current local units. Scaling a union in
/// the viewport is treated as scaling its whitebox geometry; the next edit
/// bakes that scale into the editable vertices rather than discarding it.
pub fn editing_mesh(doc: &Document, r: Ref) -> Result<Mesh, String> {
    let mut mesh = mesh_of(doc, r)?;
    let (lo, hi) = mesh.bounds()?;
    let base = (hi - lo).max(Vec3::splat(0.0001));
    let size = match doc.prop(r, "Size") {
        Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
        _ => base,
    };
    let scale = size / base;
    if !scale.is_finite() || scale.cmplt(Vec3::splat(0.0001)).any() {
        return Err("whitebox union has an invalid Size".into());
    }
    for p in &mut mesh.vertices {
        p[0] *= scale.x;
        p[1] *= scale.y;
        p[2] *= scale.z;
    }
    Ok(mesh)
}

pub fn is_whitebox(doc: &Document, r: Ref) -> bool {
    matches!(doc.prop(r, "Attributes"), Some(Variant::Attributes(attrs)) if attrs.get(MESH_ATTR).and_then(attr_text).is_some())
}

fn color_of(doc: &Document, r: Ref) -> [f32; 3] {
    match doc.prop(r, "Color") {
        Some(Variant::Color3uint8(c)) => {
            [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0]
        }
        Some(Variant::Color3(c)) => [c.r, c.g, c.b],
        _ => [0.64, 0.64, 0.64],
    }
}

/// Rebakes `r` after replacing its editable mesh. Returns the property edits;
/// callers apply them through Document::set_props so undo stays one step.
pub fn bake_edit(
    doc: &Document,
    r: Ref,
    mesh: &Mesh,
) -> Result<Vec<(Ref, rbx_dom_weak::Ustr, Variant)>, String> {
    let frame = match doc.prop(r, "CFrame") {
        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
        _ => Xform {
            pos: Vec3::ZERO,
            rot: glam::Mat3::IDENTITY,
        },
    };
    bake_edit_with_frame(doc, r, mesh, frame)
}

/// Like [`bake_edit`], but places the geometry with an explicit union frame
/// instead of the one currently stored on the instance. Live gizmo drags
/// write their own updated CFrame every frame, so they must keep baking
/// against the frame the drag started from or the recentring offset would
/// accumulate each frame.
pub fn bake_edit_with_frame(
    doc: &Document,
    r: Ref,
    mesh: &Mesh,
    frame: Xform,
) -> Result<Vec<(Ref, rbx_dom_weak::Ustr, Variant)>, String> {
    if !doc.class_of(r).is_some_and(|c| c == "UnionOperation") {
        return Err("whitebox meshes are stored on UnionOperation instances".into());
    }
    let color = color_of(doc, r);
    let (centred, mut piece) = baked(mesh, color)?;
    piece.xf.pos = frame.pos + frame.rot * piece.xf.pos;
    piece.xf.rot = frame.rot;
    let attrs = match doc.prop(r, "Attributes") {
        Some(Variant::Attributes(a)) => Some(a),
        _ => None,
    };
    let attrs = attrs_with_mesh(attrs, &centred)?;
    let mut out = vec![
        (r, ustr("CFrame"), Variant::CFrame(piece.xf.to_cframe())),
        (r, ustr("Size"), vector(piece.size)),
        (r, ustr("InitialSize"), vector(piece.size)),
        (
            r,
            ustr("MeshData2"),
            Variant::SharedString(SharedString::new(piece.blob)),
        ),
        (r, ustr("TriangleCount"), Variant::Int32(piece.tris as i32)),
        (r, ustr("Attributes"), Variant::Attributes(attrs)),
    ];
    for (k, v) in piece.phys.dom_properties() {
        out.push((r, k, v));
    }
    Ok(out)
}

pub fn apply_edit(doc: &mut Document, r: Ref, mesh: &Mesh, label: &str) -> Result<(), String> {
    let edits = bake_edit(doc, r, mesh)?;
    doc.set_props(label, edits, None);
    Ok(())
}

pub fn info(mesh: &Mesh) -> serde_json::Value {
    let (lo, hi) = mesh.bounds().unwrap_or((Vec3::ZERO, Vec3::ZERO));
    serde_json::json!({
        "vertices": mesh.vertices.len(),
        "faces": mesh.faces.len(),
        "triangles": mesh.faces.iter().map(|f| f.len().saturating_sub(2)).sum::<usize>(),
        "bounds": { "min": lo.to_array(), "max": hi.to_array(), "size": (hi - lo).to_array() },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outward(mesh: &Mesh) -> bool {
        let centre =
            mesh.vertices.iter().map(|p| Vec3::from(*p)).sum::<Vec3>() / mesh.vertices.len() as f32;
        (0..mesh.faces.len()).all(|f| {
            let c = mesh.face_centroid(f).unwrap();
            mesh.face_normal(f).unwrap().dot(c - centre) > 0.0
        })
    }

    fn signed_volume(mesh: &Mesh) -> f32 {
        mesh.triangles([1.0; 3])
            .unwrap()
            .iter()
            .map(|(t, _)| {
                let a = Vec3::new(t[0].x as f32, t[0].y as f32, t[0].z as f32);
                let b = Vec3::new(t[1].x as f32, t[1].y as f32, t[1].z as f32);
                let c = Vec3::new(t[2].x as f32, t[2].y as f32, t[2].z as f32);
                a.dot(b.cross(c)) / 6.0
            })
            .sum()
    }

    #[test]
    fn primitive_faces_point_outward() {
        assert!(outward(&cube(Vec3::new(4.0, 2.0, 6.0))));
        assert!(outward(&cylinder(Vec3::new(4.0, 2.0, 4.0), 12).unwrap()));
        let up_prism = prism(&[[-2.0, -2.0], [2.0, -2.0], [2.0, 2.0], [-2.0, 2.0]], 3.0).unwrap();
        assert_eq!(up_prism.faces.len(), 6);
        assert!(outward(&up_prism));
        let down_prism =
            prism(&[[-2.0, -2.0], [2.0, -2.0], [2.0, 2.0], [-2.0, 2.0]], -3.0).unwrap();
        assert!(outward(&down_prism));
        assert!(outward(&wedge(Vec3::new(4.0, 2.0, 6.0))));
        assert!(signed_volume(&cube(Vec3::splat(4.0))) > 0.0);
        assert!(signed_volume(&up_prism) > 0.0);
        assert!(signed_volume(&down_prism) > 0.0);
    }

    #[test]
    fn extrude_adds_cap_and_side_faces() {
        let mut m = cube(Vec3::splat(4.0));
        m.extrude_face(2, 2.0).unwrap();
        assert_eq!(m.faces.len(), 10);
        assert_eq!(m.vertices.len(), 12);
        let (_, hi) = m.bounds().unwrap();
        assert_eq!(hi.y, 4.0);
        assert!((signed_volume(&m) - 96.0).abs() < 0.01);
        assert!(outward(&m));
    }

    #[test]
    fn inset_then_negative_extrude_makes_recess() {
        let mut m = cube(Vec3::splat(4.0));
        let face = m.inset_face(2, 0.5).unwrap();
        m.extrude_face(face, -1.0).unwrap();
        assert!(m.faces.len() >= 14);
        assert!(m.vertices.iter().any(|p| p[1] < 2.0 && p[1] > -2.0));
        let volume = signed_volume(&m);
        assert!((volume - 60.0).abs() < 0.01);
    }

    #[test]
    fn concave_prism_triangulates_inside_footprint() {
        let m = prism(
            &[
                [-2.0, -2.0],
                [2.0, -2.0],
                [2.0, 0.0],
                [0.0, 0.0],
                [0.0, 2.0],
                [-2.0, 2.0],
            ],
            2.0,
        )
        .unwrap();
        assert!(signed_volume(&m) > 0.0);
        let tris = m.triangles([1.0; 3]).unwrap();
        assert!(tris.len() > 10);
    }

    #[test]
    fn bake_serializes_mesh_and_round_trips_attribute() {
        let m = cube(Vec3::splat(4.0));
        let b = builder(
            &m,
            Xform {
                pos: Vec3::new(10.0, 2.0, 0.0),
                rot: glam::Mat3::IDENTITY,
            },
            "Test",
            [1.0; 3],
        )
        .unwrap();
        let mut dom = rbx_dom_weak::WeakDom::new(InstanceBuilder::new("DataModel"));
        let r = dom.insert(dom.root_ref(), b);
        let inst = dom.get_by_ref(r).unwrap();
        assert_eq!(inst.class, "UnionOperation");
        let Some(Variant::SharedString(blob)) = inst.properties.get(&ustr("MeshData2")) else {
            panic!("missing mesh")
        };
        let parsed = rustudio_core::mesh::parse(blob.data()).unwrap();
        assert_eq!(parsed.positions.len(), 36);
        assert_eq!(parsed.min, glam::Vec3::splat(-2.0));
        assert_eq!(parsed.max, glam::Vec3::splat(2.0));
        let Some(Variant::Attributes(attrs)) = inst.properties.get(&ustr("Attributes")) else {
            panic!("missing attrs")
        };
        assert!(matches!(attrs.get(MESH_ATTR), Some(Variant::String(_))));
    }

    #[test]
    fn apply_edit_rebakes_mesh_and_editable_attribute() {
        let mut doc = Document::new_place();
        let parent = doc.workspace().unwrap();
        let mut mesh = cube(Vec3::splat(4.0));
        let b = builder(
            &mesh,
            Xform {
                pos: Vec3::ZERO,
                rot: glam::Mat3::IDENTITY,
            },
            "EditTest",
            [1.0; 3],
        )
        .unwrap();
        let r = doc.insert(parent, b);
        mesh.extrude_face(2, 1.0).unwrap();
        apply_edit(&mut doc, r, &mesh, "test extrude").unwrap();
        let stored = mesh_of(&doc, r).unwrap();
        assert_eq!(stored.faces, mesh.faces);
        let (lo, hi) = stored.bounds().unwrap();
        assert_eq!(hi - lo, Vec3::new(4.0, 5.0, 4.0));
        let Some(Variant::SharedString(blob)) = doc.prop(r, "MeshData2") else {
            panic!("missing mesh")
        };
        let parsed = rustudio_core::mesh::parse(blob.data()).unwrap();
        assert_eq!(parsed.positions.len(), 60);
        assert_eq!(parsed.max.y, 2.5);
    }

    #[test]
    fn editing_mesh_includes_external_part_scaling() {
        let mut doc = Document::new_place();
        let parent = doc.workspace().unwrap();
        let mesh = cube(Vec3::splat(4.0));
        let b = builder(
            &mesh,
            Xform {
                pos: Vec3::ZERO,
                rot: glam::Mat3::IDENTITY,
            },
            "ScaleTest",
            [1.0; 3],
        )
        .unwrap();
        let r = doc.insert(parent, b);
        doc.set_props(
            "scale",
            vec![(
                r,
                ustr("Size"),
                Variant::Vector3(rbx_dom_weak::types::Vector3::new(8.0, 4.0, 2.0)),
            )],
            None,
        );
        let scaled = editing_mesh(&doc, r).unwrap();
        let (lo, hi) = scaled.bounds().unwrap();
        assert_eq!(hi - lo, Vec3::new(8.0, 4.0, 2.0));
    }

    #[test]
    fn boolean_subtract_produces_editable_mesh() {
        let a = cube(Vec3::splat(4.0));
        let b = cube(Vec3::new(2.0, 8.0, 2.0));
        let out = boolean(&a, &b, BooleanOp::Subtract, [1.0; 3]).unwrap();
        assert!(!out.faces.is_empty());
        assert!(out.triangles([1.0; 3]).unwrap().len() > 8);
        assert!(out.vertices.len() < out.faces.iter().map(Vec::len).sum::<usize>());
        assert!(out.faces.iter().any(|f| f.len() > 3));
        assert!((signed_volume(&out) - 48.0).abs() < 0.2);
    }

    #[test]
    fn face_contains_distinguishes_inset_cap_from_ring() {
        let mut m = cube(Vec3::splat(4.0));
        let cap = m.inset_face(2, 0.5).unwrap();
        assert!(m.face_contains(cap, Vec3::new(0.0, 2.0, 0.0), 0.01).unwrap());
        assert!(!m.face_contains(cap, Vec3::new(1.9, 2.0, 0.0), 0.01).unwrap());
        let ring = m.faces.len() - 2;
        assert!(m.face_contains(ring, Vec3::new(1.9, 2.0, 0.0), 0.01).unwrap());
        assert!(!m.face_contains(ring, Vec3::new(0.0, 2.0, 0.0), 0.01).unwrap());
    }

    #[test]
    fn saved_place_round_trip_keeps_editable_attribute() {
        let mut doc = Document::new_place();
        let parent = doc.workspace().unwrap();
        let mesh = cube(Vec3::splat(4.0));
        let b = builder(
            &mesh,
            Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY },
            "RoundTripWhitebox",
            [1.0; 3],
        )
        .unwrap();
        doc.insert(parent, b);
        let path = std::env::temp_dir().join(format!("rustudio-whitebox-roundtrip-{}.rbxl", std::process::id()));
        doc.save_to(&path).unwrap();
        let loaded = Document::open(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let ws = loaded.workspace().unwrap();
        let r = loaded.find_named(ws, "RoundTripWhitebox").unwrap();
        assert!(is_whitebox(&loaded, r));
        assert_eq!(mesh_of(&loaded, r).unwrap().faces, mesh.faces);
    }

    fn quad_mesh() -> Mesh {
        // A 4x4x4 cube whose top face (index 2) is a single quad.
        cube(Vec3::splat(4.0))
    }

    #[test]
    fn extrude_two_adjacent_faces_makes_one_region() {
        // Top (2) and right (+X, index 4) share the edge between vertices 2 and 6.
        let mut m = quad_mesh();
        let before_faces = m.faces.len();
        m.extrude_faces(&[2, 4], 1.0).unwrap();
        // 6 boundary edges remain after the shared edge cancels out.
        assert_eq!(m.faces.len(), before_faces + 6);
        let volume = signed_volume(&m);
        // Each selected face's cap moved out by 1 along a 45 degree diagonal,
        // and the corner shared by both moved once.
        assert!(volume > 64.0, "volume grew: {volume}");
        assert!(outward(&m));
        // Caps keep their indices.
        assert!(m.face_centroid(2).unwrap().y > 2.0);
        assert!(m.face_centroid(4).unwrap().x > 2.0);
    }

    #[test]
    fn extrude_rejects_bad_input_and_keeps_mesh_untouched() {
        let mut m = quad_mesh();
        let copy = m.clone();
        assert!(m.extrude_faces(&[], 1.0).is_err());
        assert!(m.extrude_faces(&[99], 1.0).is_err());
        assert!(m.extrude_faces(&[0], 0.0).is_err());
        assert_eq!(m.faces, copy.faces);
        assert_eq!(m.vertices, copy.vertices);
    }

    #[test]
    fn inset_by_distance_keeps_face_planar_and_shrinks_it() {
        let mut m = quad_mesh();
        let before = signed_volume(&m);
        m.inset_faces(&[2], 0.5, false).unwrap();
        assert_eq!(m.faces.len(), 10);
        let cap = m.face_centroid(2).unwrap();
        assert!((cap.y - 2.0).abs() < 1e-5);
        // Every cap vertex is 0.5 studs in from the original 4x4 top face.
        for &v in &m.faces[2] {
            let p = m.v3(v).unwrap();
            assert!((p.x.abs() - 1.5).abs() < 1e-4, "{p:?}");
            assert!((p.z.abs() - 1.5).abs() < 1e-4, "{p:?}");
        }
        assert!((signed_volume(&m) - before).abs() < 1e-3);
        assert!(outward(&m));
    }

    #[test]
    fn inset_by_percentage_and_oversized_inset() {
        let mut m = quad_mesh();
        m.inset_faces(&[2], 25.0, true).unwrap();
        for &v in &m.faces[2] {
            let p = m.v3(v).unwrap();
            assert!((p.x.abs() - 1.5).abs() < 1e-4);
        }
        let mut m = quad_mesh();
        assert!(m.inset_faces(&[2], 2.5, false).is_err());
        assert_eq!(m.faces.len(), 6);
        assert!(m.inset_faces(&[2], 0.0, false).is_err());
        assert!(m.inset_faces(&[2], 120.0, true).is_err());
    }

    #[test]
    fn inset_concave_prism_cap() {
        let mut m = prism(
            &[[-2.0, -2.0], [2.0, -2.0], [2.0, 0.0], [0.0, 0.0], [0.0, 2.0], [-2.0, 2.0]],
            2.0,
        )
        .unwrap();
        let top = (0..m.faces.len()).find(|&f| m.face_normal(f).unwrap().y > 0.9).unwrap();
        m.inset_faces(&[top], 0.25, false).unwrap();
        let c = m.face_centroid(top).unwrap();
        assert!(c.y > 0.99);
        assert!(outward(&m));
    }

    #[test]
    fn delete_faces_compacts_vertices() {
        let mut m = quad_mesh();
        m.delete_faces(&[0, 1]).unwrap();
        assert_eq!(m.faces.len(), 4);
        assert_eq!(m.vertices.len(), 8);
        let mut m = quad_mesh();
        assert!(m.delete_faces(&[0, 1, 2, 3, 4, 5]).is_err());
        assert!(m.delete_faces(&[42]).is_err());
        m.delete_face(3).unwrap();
        assert_eq!(m.faces.len(), 5);
    }

    #[test]
    fn delete_faces_drops_vertices_only_the_deleted_faces_used() {
        // Extrude a face, then delete the four side walls: the cap is left as
        // a separate floating face with its four own vertices.
        let mut m = quad_mesh();
        m.extrude_faces(&[2], 1.0).unwrap();
        m.delete_faces(&[6, 7, 8, 9]).unwrap();
        assert_eq!(m.faces.len(), 6);
        assert_eq!(m.vertices.len(), 12);
        // Deleting the floating cap as well leaves the open box and drops the
        // four cap-only vertices.
        m.delete_faces(&[2]).unwrap();
        assert_eq!(m.faces.len(), 5);
        assert_eq!(m.vertices.len(), 8);
    }

    #[test]
    fn flip_faces_reverses_winding() {
        let mut m = quad_mesh();
        let n = m.face_normal(2).unwrap();
        m.flip_faces(&[2]).unwrap();
        assert!((m.face_normal(2).unwrap() + n).length() < 1e-5);
        assert!(m.flip_faces(&[]).is_err());
        assert!(m.flip_faces(&[10]).is_err());
    }

    #[test]
    fn subdivide_faces_makes_quads_and_keeps_volume() {
        let mut m = quad_mesh();
        let before = signed_volume(&m);
        let out = m.subdivide_faces(&[2], 1).unwrap();
        assert_eq!(out.len(), 4);
        assert_eq!(m.faces.len(), 9);
        assert!(m.faces.iter().all(|f| f.len() == 4));
        assert!((signed_volume(&m) - before).abs() < 1e-3);
        assert!(outward(&m));
        // Subdividing two adjacent faces shares the edge midpoint.
        let mut m = quad_mesh();
        let out = m.subdivide_faces(&[2, 4], 1).unwrap();
        assert_eq!(out.len(), 8);
        let mid = (0..m.vertices.len())
            .find(|&i| (m.v3(i).unwrap() - Vec3::new(2.0, 2.0, 0.0)).length() < 1e-5)
            .expect("shared edge midpoint");
        assert_eq!(m.faces_using_edge(2, mid).len(), 2);
        assert_eq!(m.faces_using_edge(mid, 6).len(), 2);
        assert!(outward(&m));
        // Repeated subdivision multiplies faces by 4 each step.
        let mut m = quad_mesh();
        let out = m.subdivide_faces(&[2], 2).unwrap();
        assert_eq!(out.len(), 16);
        assert_eq!(m.faces.len(), 21);
        assert!(m.subdivide_faces(&[2], 0).is_err());
        assert!(m.subdivide_faces(&[], 1).is_err());
    }

    #[test]
    fn merge_faces_rebuilds_a_subdivided_top() {
        let mut m = quad_mesh();
        let children = m.subdivide_faces(&[2], 1).unwrap();
        let merged = m.merge_faces(&children).unwrap();
        assert_eq!(m.faces.len(), 6);
        let merged_face = &m.faces[merged];
        assert_eq!(merged_face.len(), 4);
        assert!((m.face_normal(merged).unwrap().y - 1.0).abs() < 1e-5);
        assert!(outward(&m));
        assert!((signed_volume(&m) - 64.0).abs() < 1e-3);
    }

    #[test]
    fn merge_faces_rejects_non_coplanar_or_disconnected() {
        let mut m = quad_mesh();
        // Top and bottom face opposite ways.
        assert!(m.merge_faces(&[2, 3]).is_err());
        // Top and +X face are perpendicular.
        assert!(m.merge_faces(&[2, 4]).is_err());
        // Two coplanar faces that do not touch: split top into 4, take diagonal pair.
        let children = m.subdivide_faces(&[2], 1).unwrap();
        // Quadrants 0 and 2 only touch at the centre vertex, not along an edge.
        assert!(m.merge_faces(&[children[0], children[2]]).is_err());
        assert!(m.merge_faces(&[2]).is_err());
    }

    #[test]
    fn edges_and_vertex_helpers() {
        let m = quad_mesh();
        let edges = m.edges();
        assert_eq!(edges.len(), 12);
        assert_eq!(m.faces_using_edge(0, 1).len(), 2);
        assert_eq!(m.vertices_of_faces(&[2]), vec![2, 3, 6, 7]);
    }

    #[test]
    fn set_vertices_moves_only_named_vertices() {
        let mut m = quad_mesh();
        m.set_vertices(&[0, 1], &[Vec3::new(1.0, 2.0, 3.0), Vec3::new(-1.0, 0.0, 0.5)]).unwrap();
        assert_eq!(m.vertex_position(0).unwrap(), Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(m.vertex_position(1).unwrap(), Vec3::new(-1.0, 0.0, 0.5));
        assert!(m.set_vertices(&[0], &[]).is_err());
        assert!(m.set_vertices(&[999], &[Vec3::ZERO]).is_err());
    }

    #[test]
    fn new_primitives_are_closed_and_outward() {
        // Every directed edge appears once and has a matching reverse edge.
        let is_closed = |mesh: &Mesh| -> bool {
            let mut directed: std::collections::HashMap<(usize, usize), usize> = std::collections::HashMap::new();
            for f in &mesh.faces {
                for i in 0..f.len() {
                    *directed.entry((f[i], f[(i + 1) % f.len()])).or_default() += 1;
                }
            }
            directed.iter().all(|(&(a, b), &count)| count == 1 && directed.get(&(b, a)) == Some(&1))
        };
        let size = Vec3::new(4.0, 3.0, 5.0);
        let stairs_mesh = stairs(Vec3::new(4.0, 3.0, 6.0), 3).unwrap();
        assert_eq!(stairs_mesh.faces.len(), 2 + 8);
        assert!(is_closed(&stairs_mesh));
        // Three 2-stud runs 3, 2 and 1 studs high across a 4-stud width.
        let a = signed_volume(&stairs_mesh);
        assert!((a - 4.0 * (2.0 * 3.0 + 2.0 * 2.0 + 2.0 * 1.0)).abs() < 0.01, "stairs volume {a}");

        let cone_mesh = cone(size, 24).unwrap();
        assert!(outward(&cone_mesh));
        assert!(is_closed(&cone_mesh));
        assert!((signed_volume(&cone_mesh) - std::f32::consts::PI * 2.0 * 2.5 * 3.0 / 3.0).abs() < 0.2);

        let sphere_mesh = sphere(Vec3::splat(4.0), 24, 12).unwrap();
        assert!(is_closed(&sphere_mesh));
        let sv = signed_volume(&sphere_mesh);
        assert!((sv - 4.0 / 3.0 * std::f32::consts::PI * 8.0).abs() < 1.1, "sphere volume {sv}");

        let torus_mesh = torus(Vec3::new(6.0, 2.0, 6.0), 24, 12).unwrap();
        assert!(is_closed(&torus_mesh));
        let tv = signed_volume(&torus_mesh);
        // A 24x12 faceted torus sits a few percent under the smooth volume.
        let expect = 2.0 * std::f32::consts::PI * std::f32::consts::PI * 2.0 * 1.0 * 1.0;
        assert!((tv - expect).abs() < expect * 0.07, "torus volume {tv} vs {expect}");

        let pipe_mesh = pipe(Vec3::new(4.0, 6.0, 4.0), 24, 0.5).unwrap();
        assert!(is_closed(&pipe_mesh));
        let pv = signed_volume(&pipe_mesh);
        let expect = std::f32::consts::PI * (2.0 * 2.0 - 1.5 * 1.5) * 6.0;
        assert!((pv - expect).abs() < 0.6, "pipe volume {pv} vs {expect}");
        // Every face normal of the pipe points out of the solid material.
        for fi in 0..pipe_mesh.faces.len() {
            let n = pipe_mesh.face_normal(fi).unwrap();
            let c = pipe_mesh.face_centroid(fi).unwrap();
            let radial = Vec3::new(c.x, 0.0, c.z).normalize_or_zero();
            match fi % 4 {
                0 => assert!(n.dot(radial) > 0.9, "outer wall {fi}"),
                1 => assert!(n.dot(radial) < -0.9, "inner wall {fi}"),
                2 => assert!(n.y > 0.9, "top ring {fi}"),
                _ => assert!(n.y < -0.9, "bottom ring {fi}"),
            }
        }

        let arch_mesh = arch(Vec3::new(6.0, 3.0, 2.0), 10, 1.0).unwrap();
        assert_eq!(arch_mesh.faces.len(), 2 + 2 * 10 + 2);
        assert!(is_closed(&arch_mesh));
        assert!(signed_volume(&arch_mesh) > 0.0);

        let plane_mesh = plane(Vec3::new(4.0, 1.0, 6.0), 2, 3).unwrap();
        assert_eq!(plane_mesh.faces.len(), 6);
        for fi in 0..plane_mesh.faces.len() {
            assert!((plane_mesh.face_normal(fi).unwrap().y - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn shape_library_names_resolve() {
        let opts = ShapeOptions {
            sides: 8,
            rings: 4,
            steps: 2,
            wall: 0.0,
            points: vec![[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]],
        };
        for name in SHAPE_NAMES {
            // The torus tube is size.y, so it needs a thinner Y than X/Z.
            let size = if *name == "torus" { Vec3::new(4.0, 1.0, 4.0) } else { Vec3::splat(4.0) };
            let mesh = shape(name, size, &opts).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(!mesh.faces.is_empty(), "{name} has faces");
            assert!(mesh.vertices.iter().all(|p| p.iter().all(|c| c.is_finite())));
            let lo = mesh.vertices.iter().fold([f32::MAX; 3], |a, p| [a[0].min(p[0]), a[1].min(p[1]), a[2].min(p[2])]);
            let hi = mesh.vertices.iter().fold([f32::MIN; 3], |a, p| [a[0].max(p[0]), a[1].max(p[1]), a[2].max(p[2])]);
            assert!((0..3).any(|k| hi[k] - lo[k] > 0.5), "{name} spans space");
        }
        assert!(shape("nope", Vec3::ONE, &opts).is_err());
        assert!(shape("box", Vec3::ZERO, &opts).is_err());
        assert!(shape("stairs", Vec3::ONE, &ShapeOptions { steps: 0, ..opts.clone() }).is_err());
        assert!(shape("torus", Vec3::new(4.0, 4.0, 4.0), &opts).is_err());
        assert!(shape("pipe", Vec3::new(4.0, 4.0, 4.0), &ShapeOptions { wall: 2.5, ..opts.clone() }).is_err());
    }

}
