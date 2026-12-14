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

    /// Moves `face` along its normal and closes the new side walls. Negative
    /// distances inset into the existing shape, like ProBuilder's extrude in reverse.
    pub fn extrude_face(&mut self, face: usize, distance: f32) -> Result<(), String> {
        if !distance.is_finite() || distance.abs() < 1e-5 {
            return Err("distance must be a non-zero number of studs".into());
        }
        let n = self.face_normal(face)?;
        let centre = self.face_centroid(face)?;
        let old = self
            .faces
            .get(face)
            .ok_or_else(|| format!("face {face} is outside the mesh"))?
            .clone();
        let mut new_ids = Vec::with_capacity(old.len());
        for &i in &old {
            let p = self.v3(i)? + n * distance;
            self.vertices.push(p.into());
            new_ids.push(self.vertices.len() - 1);
        }
        for i in 0..old.len() {
            let j = (i + 1) % old.len();
            let mut side = vec![old[i], old[j], new_ids[j], new_ids[i]];
            let a = self.v3(side[0])?;
            let b = self.v3(side[1])?;
            let c = self.v3(side[2])?;
            let normal = (b - a).cross(c - a).normalize_or_zero();
            let side_centre =
                (self.v3(side[0])? + self.v3(side[1])? + self.v3(side[2])? + self.v3(side[3])?)
                    * 0.25;
            if normal.dot(side_centre - centre) * distance.signum() < 0.0 {
                side.reverse();
            }
            self.faces.push(side);
        }
        self.faces[face] = new_ids;
        Ok(())
    }

    /// Scales `face` toward its centroid and turns the outer ring into faces.
    /// `factor` is the inset face's size as a fraction of the original (0.8 = 20% inset).
    pub fn inset_face(&mut self, face: usize, factor: f32) -> Result<usize, String> {
        if !factor.is_finite() || !(0.05..0.98).contains(&factor) {
            return Err("factor must be between 0.05 and 0.98".into());
        }
        let centre = self.face_centroid(face)?;
        let old = self
            .faces
            .get(face)
            .ok_or_else(|| format!("face {face} is outside the mesh"))?
            .clone();
        let mut inner = Vec::with_capacity(old.len());
        for &i in &old {
            let p = centre + (self.v3(i)? - centre) * factor;
            self.vertices.push(p.into());
            inner.push(self.vertices.len() - 1);
        }
        for i in 0..old.len() {
            let j = (i + 1) % old.len();
            self.faces.push(vec![old[i], old[j], inner[j], inner[i]]);
        }
        self.faces[face] = inner;
        Ok(face)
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

    pub fn delete_face(&mut self, face: usize) -> Result<(), String> {
        if face >= self.faces.len() {
            return Err(format!("face {face} is outside the mesh"));
        }
        self.faces.remove(face);
        if self.faces.is_empty() {
            return Err("cannot delete the mesh's last face".into());
        }
        Ok(())
    }

    pub fn flip_face(&mut self, face: usize) -> Result<(), String> {
        let f = self
            .faces
            .get_mut(face)
            .ok_or_else(|| format!("face {face} is outside the mesh"))?;
        f.reverse();
        Ok(())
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
    if !doc.class_of(r).is_some_and(|c| c == "UnionOperation") {
        return Err("whitebox meshes are stored on UnionOperation instances".into());
    }
    let color = color_of(doc, r);
    let (centred, mut piece) = baked(mesh, color)?;
    let frame = match doc.prop(r, "CFrame") {
        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
        _ => Xform {
            pos: Vec3::ZERO,
            rot: glam::Mat3::IDENTITY,
        },
    };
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

}
