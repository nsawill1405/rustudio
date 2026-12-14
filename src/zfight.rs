//! Native coplanar-face scan for block and editable whitebox geometry.
//!
//! This ports the read-only Studio scan in `tools/ZFightCheck.luau`: exact
//! block faces whose planes are within 0.005 studs and whose rectangles
//! overlap count as candidates. It is deliberately conservative: meshes,
//! unions without whitebox data, wedges, terrain and other non-block geometry
//! are reported as unsupported rather than guessed from bounds. Whitebox
//! unions use their editable planar faces and are conservative overlap
//! candidates, not exact polygon clipping results.

use glam::Vec3;
use rbx_dom_weak::types::Ref;
use rustudio_core::doc::{self, Document};
use rustudio_core::math::Xform;
use rustudio_physics::query_shapes;
use serde_json::{json, Value as J};

use crate::mcp::tree;

pub const PLANE_TOLERANCE: f32 = 0.005;
pub const EDGE_TOLERANCE: f32 = 0.001;
pub const PARALLEL_TOLERANCE: f32 = 0.0001;
const FACES: [&str; 6] = ["Right", "Top", "Back", "Left", "Bottom", "Front"];

#[derive(Clone)]
struct BoxPart {
    refr: Ref,
    path: String,
    pos: Vec3,
    axes: [Vec3; 3],
    half: [f32; 3],
    low: Vec3,
    high: Vec3,
}

struct PolyFace {
    path: String,
    label: String,
    normal: Vec3,
    center: Vec3,
    u: Vec3,
    v: Vec3,
    points: Vec<Vec3>,
    low: Vec3,
    high: Vec3,
}

fn poly_face(path: String, label: String, normal: Vec3, points: Vec<Vec3>) -> Option<PolyFace> {
    if points.len() < 3 || normal.length_squared() < 0.5 {
        return None;
    }
    let normal = normal.normalize();
    let seed = if normal.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
    let u = normal.cross(seed).normalize_or_zero();
    let v = normal.cross(u).normalize_or_zero();
    if u.length_squared() < 0.5 || v.length_squared() < 0.5 {
        return None;
    }
    let center = points.iter().copied().sum::<Vec3>() / points.len() as f32;
    let mut low = points[0];
    let mut high = points[0];
    for p in &points[1..] {
        low = low.min(*p);
        high = high.max(*p);
    }
    Some(PolyFace { path, label, normal, center, u, v, points, low, high })
}

fn fprop(doc: &Document, r: Ref, name: &str) -> Option<f32> {
    use rbx_dom_weak::types::Variant;
    match doc.prop(r, name)? {
        Variant::Float32(v) => Some(v),
        Variant::Float64(v) => Some(v as f32),
        Variant::Int32(v) => Some(v as f32),
        _ => None,
    }
}

fn make_box(doc: &Document, r: Ref) -> Option<BoxPart> {
    use rbx_dom_weak::types::Variant;
    let (Some(Variant::CFrame(cf)), Some(Variant::Vector3(size))) =
        (doc.prop(r, "CFrame"), doc.prop(r, "Size"))
    else {
        return None;
    };
    let xf = Xform::from_cframe(&cf);
    let axes = [xf.rot.x_axis, xf.rot.y_axis, xf.rot.z_axis];
    let half = [size.x * 0.5, size.y * 0.5, size.z * 0.5];
    let mut extent = Vec3::ZERO;
    for (i, axis) in axes.iter().enumerate() {
        extent += axis.abs() * half[i];
    }
    Some(BoxPart {
        refr: r,
        path: tree::path(doc, r),
        pos: xf.pos,
        axes,
        half,
        low: xf.pos - extent,
        high: xf.pos + extent,
    })
}

fn has_mesh_child(doc: &Document, r: Ref) -> bool {
    let Some(inst) = doc.dom.get_by_ref(r) else {
        return false;
    };
    inst.children().iter().any(|c| {
        doc.class_of(*c)
            .is_some_and(|class| doc::is_a(&class, "DataModelMesh"))
    })
}

fn whitebox_faces(doc: &Document, r: Ref) -> Option<Vec<PolyFace>> {
    use rbx_dom_weak::types::Variant;
    let mesh = crate::whitebox::editing_mesh(doc, r).ok()?;
    let Some(Variant::CFrame(cf)) = doc.prop(r, "CFrame") else { return None };
    let xf = Xform::from_cframe(&cf);
    let path = tree::path(doc, r);
    let mut out = Vec::new();
    for face in 0..mesh.faces.len() {
        let (Ok(normal), Ok(_)) = (mesh.face_normal(face), mesh.face_centroid(face)) else { continue };
        let points: Vec<Vec3> = mesh.faces[face]
            .iter()
            .filter_map(|&i| mesh.vertices.get(i))
            .map(|p| xf.apply(Vec3::from(*p)))
            .collect();
        let world_normal = (xf.rot * normal).normalize_or_zero();
        if let Some(face) = poly_face(path.clone(), format!("whitebox face {face}"), world_normal, points) {
            out.push(face);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn candidate_block(doc: &Document, r: Ref) -> Option<Option<BoxPart>> {
    let class = doc.class_of(r)?;
    if !doc::is_a(&class, "BasePart") || doc::is_a(&class, "Terrain") {
        return None;
    }
    if fprop(doc, r, "Transparency").unwrap_or(0.0) >= 1.0 {
        return None;
    }
    let block =
        doc::is_a(&class, "Part") && query_shapes::kind_of(doc, r, &class) == query_shapes::BOX;
    if !block || has_mesh_child(doc, r) {
        return Some(None);
    }
    Some(make_box(doc, r))
}

/// Collects candidate blocks and the number of visible BaseParts the exact
/// scan does not support. `root` itself is included when it is a part.
fn collect(doc: &Document, root: Ref) -> (Vec<BoxPart>, Vec<PolyFace>, usize) {
    let mut boxes = Vec::new();
    let mut polys = Vec::new();
    let mut skipped = 0usize;
    // rbx_dom_weak's descendants iterator includes the root itself.
    let refs: Vec<Ref> = doc.dom.descendants_of(root).map(|i| i.referent()).collect();
    for r in refs {
        if crate::whitebox::is_whitebox(doc, r) {
            match whitebox_faces(doc, r) {
                Some(mut faces) => polys.append(&mut faces),
                None => skipped += 1,
            }
            continue;
        }
        match candidate_block(doc, r) {
            Some(Some(b)) => boxes.push(b),
            Some(None) => skipped += 1,
            None => {}
        }
    }
    boxes
        .iter_mut()
        .for_each(|b| b.path = tree::path(doc, b.refr));
    (boxes, polys, skipped)
}

fn overlaps(a: &BoxPart, i: usize, b: &BoxPart, j: usize, delta: Vec3) -> bool {
    for k in 0..3 {
        if k == i {
            continue;
        }
        let axis = a.axes[k];
        let mut radius = a.half[k];
        for l in 0..3 {
            if l != j {
                radius += axis.dot(b.axes[l]).abs() * b.half[l];
            }
        }
        if radius - delta.dot(axis).abs() <= EDGE_TOLERANCE {
            return false;
        }
    }
    true
}

fn face_name(index: usize, sign: f32) -> &'static str {
    FACES[if sign > 0.0 { index } else { index + 3 }]
}

fn compare(a: &BoxPart, b: &BoxPart, hits: &mut Vec<J>) {
    let delta = b.pos - a.pos;
    for i in 0..3 {
        for j in 0..3 {
            let axis = a.axes[i];
            let other = b.axes[j];
            if axis.cross(other).length() > PARALLEL_TOLERANCE {
                continue;
            }
            let alignment = if axis.dot(other) >= 0.0 { 1.0 } else { -1.0 };
            for sign in [-1.0f32, 1.0] {
                let mut offset = delta + other * (alignment * sign * b.half[j]);
                offset -= axis * (sign * a.half[i]);
                let gap = offset.dot(axis).abs();
                if gap > PLANE_TOLERANCE {
                    continue;
                }
                if !overlaps(a, i, b, j, offset) || !overlaps(b, j, a, i, offset) {
                    continue;
                }
                hits.push(json!({
                    "a": a.path,
                    "face_a": face_name(i, sign),
                    "b": b.path,
                    "face_b": face_name(j, alignment * sign),
                    "gap": gap,
                    "position_a": [a.pos.x, a.pos.y, a.pos.z],
                    "position_b": [b.pos.x, b.pos.y, b.pos.z],
                }));
            }
        }
    }
}

fn box_face(b: &BoxPart, axis_index: usize, sign: f32) -> Option<PolyFace> {
    let normal = b.axes[axis_index] * sign;
    let center = b.pos + normal * b.half[axis_index];
    let ia = (axis_index + 1) % 3;
    let ib = (axis_index + 2) % 3;
    let u = b.axes[ia] * b.half[ia];
    let v = b.axes[ib] * b.half[ib];
    poly_face(
        b.path.clone(),
        face_name(axis_index, sign).to_string(),
        normal,
        vec![center + u + v, center + u - v, center - u - v, center - u + v],
    )
}

fn uv_range(face: &PolyFace, points: &[Vec3]) -> (f32, f32, f32, f32) {
    let mut min_u = f32::INFINITY;
    let mut max_u = f32::NEG_INFINITY;
    let mut min_v = f32::INFINITY;
    let mut max_v = f32::NEG_INFINITY;
    for p in points {
        let d = *p - face.center;
        let u = d.dot(face.u);
        let v = d.dot(face.v);
        min_u = min_u.min(u);
        max_u = max_u.max(u);
        min_v = min_v.min(v);
        max_v = max_v.max(v);
    }
    (min_u, max_u, min_v, max_v)
}

fn planar_overlap(a: &PolyFace, b: &PolyFace) -> Option<f32> {
    if a.normal.dot(b.normal) <= 0.0 || a.normal.cross(b.normal).length() > PARALLEL_TOLERANCE {
        return None;
    }
    let gap = (b.center - a.center).dot(a.normal).abs();
    if gap > PLANE_TOLERANCE {
        return None;
    }
    let (a_min_u, a_max_u, a_min_v, a_max_v) = uv_range(a, &a.points);
    let (b_min_u, b_max_u, b_min_v, b_max_v) = uv_range(a, &b.points);
    let overlaps_u = a_min_u <= b_max_u + EDGE_TOLERANCE && b_min_u <= a_max_u + EDGE_TOLERANCE;
    let overlaps_v = a_min_v <= b_max_v + EDGE_TOLERANCE && b_min_v <= a_max_v + EDGE_TOLERANCE;
    (overlaps_u && overlaps_v).then_some(gap)
}

fn bounds_close(a: &PolyFace, b: &PolyFace) -> bool {
    let gap = (a.low - b.high).max(b.low - a.high);
    gap.x <= PLANE_TOLERANCE && gap.y <= PLANE_TOLERANCE && gap.z <= PLANE_TOLERANCE
}

fn compare_poly(a: &PolyFace, b: &PolyFace, hits: &mut Vec<J>) {
    if a.path == b.path || !bounds_close(a, b) {
        return;
    }
    if let Some(gap) = planar_overlap(a, b) {
        hits.push(json!({
            "a": a.path,
            "face_a": a.label,
            "b": b.path,
            "face_b": b.label,
            "gap": gap,
            "position_a": [a.center.x, a.center.y, a.center.z],
            "position_b": [b.center.x, b.center.y, b.center.z],
            "kind": "whitebox-planar-candidate",
        }));
    }
}

/// Sweeps candidate boxes along X and compares overlapping pairs, then checks
/// whitebox planar faces against one another and against block faces.
fn scan(mut boxes: Vec<BoxPart>, polys: Vec<PolyFace>) -> Vec<J> {
    boxes.sort_by(|a, b| a.low.x.total_cmp(&b.low.x));
    let mut hits = Vec::new();
    for i in 0..boxes.len() {
        let a = boxes[i].clone();
        for b in boxes.iter().skip(i + 1) {
            if b.low.x > a.high.x + PLANE_TOLERANCE {
                break;
            }
            let gap = (a.low - b.high).max(b.low - a.high);
            if gap.y <= PLANE_TOLERANCE && gap.z <= PLANE_TOLERANCE {
                compare(&a, b, &mut hits);
            }
        }
    }
    for i in 0..polys.len() {
        for b in polys.iter().skip(i + 1) {
            compare_poly(&polys[i], b, &mut hits);
        }
    }
    for poly in &polys {
        for b in &boxes {
            for axis in 0..3 {
                for sign in [-1.0f32, 1.0] {
                    if let Some(face) = box_face(b, axis, sign) {
                        compare_poly(poly, &face, &mut hits);
                    }
                }
            }
        }
    }
    hits
}

pub fn scan_json(doc: &Document, root: Ref, root_name: &str, limit: usize) -> J {
    let (boxes, polys, skipped) = collect(doc, root);
    let blocks = boxes.len();
    let whitebox_faces = polys.len();
    let hits = scan(boxes, polys);
    let total = hits.len();
    let shown: Vec<J> = hits.into_iter().take(limit).collect();
    json!({
        "root": root_name,
        "blocks": blocks,
        "whitebox_faces": whitebox_faces,
        "unsupported_parts": skipped,
        "pairs": total,
        "shown": shown.len(),
        "plane_tolerance": PLANE_TOLERANCE,
        "edge_tolerance": EDGE_TOLERANCE,
        "hits": shown,
        "note": "Candidate same-facing block-face and whitebox planar-face overlaps only. Whitebox overlap uses planar bounds rather than exact polygon clipping, so inspect before editing; meshes, unions without whitebox data, wedges, terrain, decals, beams and distant surfaces need visual review.",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::{CFrame, Matrix3, Variant, Vector3};
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    fn part(dom: &mut WeakDom, parent: Ref, name: &str, pos: Vector3) -> Ref {
        dom.insert(
            parent,
            InstanceBuilder::new("Part")
                .with_name(name)
                .with_property(
                    "CFrame",
                    Variant::CFrame(CFrame::new(pos, Matrix3::identity())),
                )
                .with_property("Size", Variant::Vector3(Vector3::new(4.0, 4.0, 4.0)))
                .with_property(
                    "Shape",
                    Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1)),
                ),
        )
    }

    #[test]
    fn touching_edges_do_not_count() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let a = part(&mut dom, root, "A", Vector3::new(0.0, 0.0, 0.0));
        let b = part(&mut dom, root, "B", Vector3::new(0.0, 4.0, 0.0));
        assert!(a != b);
        let doc = Document::from_play_dom(dom, "zfight".into());
        let (boxes, _, skipped) = collect(&doc, root);
        assert_eq!(skipped, 0);
        assert!(scan(boxes, Vec::new()).is_empty());
    }

    #[test]
    fn coplanar_overlapping_faces_count() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        part(&mut dom, root, "A", Vector3::new(0.0, 0.0, 0.0));
        part(&mut dom, root, "B", Vector3::new(-0.001, 0.0, 0.0));
        let doc = Document::from_play_dom(dom, "zfight".into());
        let (boxes, _, _) = collect(&doc, root);
        assert!(!scan(boxes, Vec::new()).is_empty());
    }

    #[test]
    fn coplanar_whitebox_faces_count() {
        let mut doc = Document::new_place();
        let parent = doc.workspace().unwrap();
        for (name, x) in [("A", 0.0), ("B", 0.001)] {
            let mesh = crate::whitebox::cube(Vec3::splat(4.0));
            let b = crate::whitebox::builder(
                &mesh,
                Xform { pos: Vec3::new(x, 0.0, 0.0), rot: glam::Mat3::IDENTITY },
                name,
                [1.0; 3],
            )
            .unwrap();
            doc.insert(parent, b);
        }
        let out = scan_json(&doc, parent, "Workspace", 20);
        assert_eq!(out["whitebox_faces"].as_u64(), Some(12));
        assert!(out["pairs"].as_u64().unwrap() > 0);
    }

}
