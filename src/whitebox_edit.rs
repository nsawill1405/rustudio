//! ProBuilder-style whitebox editing inside the viewport: hover and click
//! selection of faces, edges and vertices, translucent element highlights,
//! gizmo drags that move / rotate / scale only the selected elements, shape
//! placement, and the mesh edit actions shared by the panel, the floating
//! viewport toolbar and the `whitebox_*` Studio actions.

use std::collections::BTreeSet;

use egui::{Color32, Pos2, Rect, Stroke};
use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{Ref, Variant};
use rustudio_core::math::{snap, Ray, Xform};

use crate::app::{Editor, Tool};
use crate::viewport::Handle;
use crate::whitebox::{self, edge_key, Mesh};

/// How close (in screen pixels) the pointer must be to pick an edge.
const EDGE_PICK_PX: f32 = 9.0;
/// How close (in screen pixels) the pointer must be to pick a vertex.
const VERTEX_PICK_PX: f32 = 11.0;
/// Plane tolerance for ray hits on a face (local studs).
const FACE_HIT_TOLERANCE: f32 = 0.01;
/// Depth slack when testing whether another part hides a mesh element.
const OCCLUSION_EPS: f32 = 0.05;
/// ProBuilder-style selection blue, readable over any UI theme.
pub const SELECT_COLOR: Color32 = Color32::from_rgb(72, 142, 255);
pub const HOVER_COLOR: Color32 = Color32::from_rgb(190, 220, 255);
const FACE_SELECT_FILL: Color32 = Color32::from_rgba_premultiplied(22, 44, 84, 150);
const FACE_HOVER_FILL: Color32 = Color32::from_rgba_premultiplied(46, 58, 80, 120);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ElementMode {
    Vertex,
    Edge,
    #[default]
    Face,
}

impl ElementMode {
    pub fn label(self) -> &'static str {
        match self {
            ElementMode::Vertex => "Vertex",
            ElementMode::Edge => "Edge",
            ElementMode::Face => "Face",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            ElementMode::Vertex => "1",
            ElementMode::Edge => "2",
            ElementMode::Face => "3",
        }
    }
}

/// One selectable mesh element. Edge endpoints are always ordered low-to-high.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub enum Element {
    Vertex(usize),
    Edge(usize, usize),
    Face(usize),
}

#[derive(Clone, Default, Debug)]
pub struct ElementSelection {
    pub vertices: BTreeSet<usize>,
    pub edges: BTreeSet<(usize, usize)>,
    pub faces: BTreeSet<usize>,
}

impl ElementSelection {
    pub fn clear(&mut self) {
        self.vertices.clear();
        self.edges.clear();
        self.faces.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.vertices.is_empty() && self.edges.is_empty() && self.faces.is_empty()
    }

    pub fn count(&self, mode: ElementMode) -> usize {
        match mode {
            ElementMode::Vertex => self.vertices.len(),
            ElementMode::Edge => self.edges.len(),
            ElementMode::Face => self.faces.len(),
        }
    }

    pub fn contains(&self, el: Element) -> bool {
        match el {
            Element::Vertex(v) => self.vertices.contains(&v),
            Element::Edge(a, b) => self.edges.contains(&edge_key(a, b)),
            Element::Face(f) => self.faces.contains(&f),
        }
    }

    pub fn insert(&mut self, el: Element) {
        match el {
            Element::Vertex(v) => {
                self.vertices.insert(v);
            }
            Element::Edge(a, b) => {
                self.edges.insert(edge_key(a, b));
            }
            Element::Face(f) => {
                self.faces.insert(f);
            }
        }
    }

    pub fn remove(&mut self, el: Element) {
        match el {
            Element::Vertex(v) => {
                self.vertices.remove(&v);
            }
            Element::Edge(a, b) => {
                self.edges.remove(&edge_key(a, b));
            }
            Element::Face(f) => {
                self.faces.remove(&f);
            }
        }
    }

    pub fn toggle(&mut self, el: Element) {
        if self.contains(el) {
            self.remove(el);
        } else {
            self.insert(el);
        }
    }

    pub fn elements(&self, mode: ElementMode) -> Vec<Element> {
        match mode {
            ElementMode::Vertex => self.vertices.iter().map(|&v| Element::Vertex(v)).collect(),
            ElementMode::Edge => self.edges.iter().map(|&(a, b)| Element::Edge(a, b)).collect(),
            ElementMode::Face => self.faces.iter().map(|&f| Element::Face(f)).collect(),
        }
    }
}

/// What the next click in the viewport does while a creation tool is armed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Armed {
    /// Place the shape chosen in the panel on the surface under the pointer.
    Shape,
    /// Drop footprint corners on a ground plane; Enter or the first point closes.
    Poly,
}

/// ProBuilder-style mesh edit actions (also exposed as `whitebox_*` Studio actions).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WhiteboxAction {
    Extrude,
    Inset,
    Subdivide,
    DeleteFaces,
    FlipNormals,
    MergeFaces,
    WeldVertices,
    SelectAll,
    ClearSelection,
    GrowSelection,
    ShrinkSelection,
}

/// Live transform of selected mesh elements driven by the Move / Rotate /
/// Scale gizmo. The start mesh is kept and each update writes `start + delta`
/// so live re-baking never accumulates float drift.
#[derive(Clone)]
pub struct WhiteboxDrag {
    pub r: Ref,
    pub handle: Handle,
    pub mode: ElementMode,
    pub origin: Vec3,
    pub axes: Mat3,
    pub start_param: f32,
    pub last_angle: f32,
    pub turned: f32,
    pub center_px: Pos2,
    pub start_mesh: Mesh,
    pub start_xform: Xform,
    pub vertex_ids: Vec<usize>,
    /// Pivot in the mesh's local space.
    pub local_pivot: Vec3,
    /// Signed distance from the pivot to the farthest selected vertex along
    /// the dragged axis (and the opposite side), used as the scale reference.
    pub side_extent: [f32; 2],
    pub amount: f32,
    pub moved: bool,
    pub primary_touch: Option<egui::TouchId>,
    pub primary_last_pos: Pos2,
    /// Property values before the drag: `(name, old value)`.
    pub start_props: Vec<(rbx_dom_weak::Ustr, Option<Variant>)>,
}

/// Screen-space pick order: the closest element on screen wins; elements within
/// 1.5 px of each other are ordered by depth so the nearer one wins ties.
fn compare_candidates(
    x: &(f32, f32, Element, Vec3),
    y: &(f32, f32, Element, Vec3),
) -> std::cmp::Ordering {
    if (x.0 - y.0).abs() <= 1.5 {
        x.1.total_cmp(&y.1)
    } else {
        x.0.total_cmp(&y.0)
    }
}

fn rotate_vec(v: Vec3, axis: Vec3, radians: f32) -> Vec3 {
    Mat3::from_axis_angle(axis.normalize_or_zero(), radians) * v
}

/// Nearest hit of a camera ray against the front faces of a whitebox mesh,
/// returning `(ray distance, face index)`.
fn ray_mesh_faces(mesh: &Mesh, xf: &Xform, ray: &Ray, pick_back: bool) -> Option<(f32, usize)> {
    let inv = xf.rot.transpose();
    let origin = inv * (ray.origin - xf.pos);
    let dir = inv * ray.dir;
    let mut best: Option<(f32, usize)> = None;
    for face in 0..mesh.faces.len() {
        let Ok(normal) = mesh.face_normal(face) else { continue };
        let Ok(centre) = mesh.face_centroid(face) else { continue };
        let denom = normal.dot(dir);
        if !pick_back && denom > -1e-6 {
            continue;
        }
        if denom.abs() < 1e-7 {
            continue;
        }
        let t = normal.dot(centre - origin) / denom;
        if t <= 0.0 || best.is_some_and(|(bt, _)| t >= bt) {
            continue;
        }
        let hit = origin + dir * t;
        if mesh.face_contains(face, hit, FACE_HIT_TOLERANCE).unwrap_or(false) {
            best = Some((t, face));
        }
    }
    best
}

/// Whether another face of the same whitebox sits between the camera and
/// `target_world` (local-space plane test against every front-facing face that
/// is not in `skip_faces`). Gives concave shapes and recesses correct visibility.
fn mesh_self_occludes(mesh: &Mesh, xf: &Xform, cam: Vec3, target_world: Vec3, skip_faces: &[usize]) -> bool {
    let inv = xf.rot.transpose();
    let target = inv * (target_world - xf.pos);
    let origin = inv * (cam - xf.pos);
    let delta = target - origin;
    let dist = delta.length();
    if dist < 1e-4 {
        return false;
    }
    let dir = delta / dist;
    for face in 0..mesh.faces.len() {
        if skip_faces.contains(&face) {
            continue;
        }
        let (Ok(n), Ok(c)) = (mesh.face_normal(face), mesh.face_centroid(face)) else { continue };
        // Only front-facing surfaces are drawn, so only they can hide anything.
        if n.dot(origin - c) <= 0.0 {
            continue;
        }
        let denom = n.dot(dir);
        if denom.abs() < 1e-7 {
            continue;
        }
        let t = n.dot(c - origin) / denom;
        if t <= 1e-3 || t >= dist - 0.02 {
            continue;
        }
        let hit = origin + dir * t;
        if mesh.face_contains(face, hit, 0.004).unwrap_or(false) {
            return true;
        }
    }
    false
}

impl Editor {
    /// The whitebox union whose elements are being edited, if the edit
    /// session is active and valid. `None` during Play or when the target
    /// stopped being a selected whitebox mesh.
    pub fn whitebox_target(&self) -> Option<Ref> {
        if !self.whitebox.editing || self.game.play.is_some() {
            return None;
        }
        let r = self.whitebox.target?;
        if self.game.doc.selection.contains(&r) && whitebox::is_whitebox(&self.game.doc, r) {
            Some(r)
        } else {
            None
        }
    }

    pub fn whitebox_xform(&self, r: Ref) -> Option<Xform> {
        match self.game.doc.prop(r, "CFrame") {
            Some(Variant::CFrame(cf)) => Some(Xform::from_cframe(&cf)),
            _ => None,
        }
    }

    /// Keeps the edit session honest: exits when the target is gone, no
    /// longer selected or no longer a whitebox, and prunes element indices
    /// that an undo, redo or agent edit made stale.
    pub fn whitebox_sync_session(&mut self) {
        if !self.whitebox.editing {
            return;
        }
        let Some(r) = self.whitebox.target else {
            self.whitebox_exit_edit();
            return;
        };
        let doc = &self.game.doc;
        let valid = doc.exists(r)
            && doc.selection.contains(&r)
            && whitebox::is_whitebox(doc, r)
            && self.game.play.is_none();
        if !valid {
            self.whitebox_exit_edit();
            return;
        }
        let journal = doc.journal_end();
        if self.whitebox.seen_journal != journal && self.whitebox_drag.is_none() {
            self.whitebox.seen_journal = journal;
            if let Ok(mesh) = whitebox::editing_mesh(doc, r) {
                let edges: BTreeSet<(usize, usize)> = mesh.edges().into_iter().collect();
                self.whitebox.selection.faces.retain(|&f| f < mesh.faces.len());
                self.whitebox.selection.vertices.retain(|&v| v < mesh.vertices.len());
                self.whitebox.selection.edges.retain(|e| edges.contains(e));
                if let Some(h) = self.whitebox.hover {
                    let alive = match h {
                        Element::Vertex(v) => v < mesh.vertices.len(),
                        Element::Edge(a, b) => edges.contains(&edge_key(a, b)),
                        Element::Face(f) => f < mesh.faces.len(),
                    };
                    if !alive {
                        self.whitebox.hover = None;
                    }
                }
            }
        }
    }

    pub fn whitebox_toggle_edit(&mut self) {
        if self.whitebox.editing {
            self.whitebox_exit_edit();
            return;
        }
        let target = self
            .game
            .doc
            .selection
            .iter()
            .copied()
            .find(|&r| whitebox::is_whitebox(&self.game.doc, r));
        match target {
            Some(r) => {
                self.whitebox.editing = true;
                self.whitebox.target = Some(r);
                self.whitebox.selection.clear();
                self.whitebox.hover = None;
                self.whitebox.armed = None;
                self.whitebox.poly_points.clear();
                self.whitebox.seen_journal = self.game.doc.journal_end();
                self.whitebox.status = format!(
                    "Editing {} — click a face to select it (Shift adds, ⌘ removes)",
                    crate::mcp::tree::path(&self.game.doc, r)
                );
            }
            None => {
                self.whitebox.status =
                    "Select a whitebox mesh first, or create one from the shape buttons.".into();
            }
        }
    }

    pub fn whitebox_exit_edit(&mut self) {
        self.whitebox.editing = false;
        self.whitebox.target = None;
        self.whitebox.selection.clear();
        self.whitebox.hover = None;
        self.whitebox.poly_points.clear();
        if self.whitebox.armed == Some(Armed::Poly) {
            self.whitebox.armed = None;
        }
        self.whitebox_drag = None;
    }

    pub fn whitebox_set_mode(&mut self, mode: ElementMode) {
        if self.whitebox_target().is_none() {
            self.whitebox.mode = mode;
            return;
        }
        if self.whitebox.mode != mode {
            self.whitebox.mode = mode;
            self.whitebox.hover = None;
            let count = self.whitebox.selection.count(mode);
            self.whitebox.status = if count == 0 {
                format!("{} select mode", mode.label())
            } else {
                format!("{} select mode — {} selected", mode.label(), count)
            };
        }
    }

    pub fn whitebox_clear_selection(&mut self) {
        self.whitebox.selection.clear();
        self.whitebox.status = "Selection cleared".into();
    }

    pub fn whitebox_selection_count(&self) -> usize {
        self.whitebox.selection.count(self.whitebox.mode)
    }

    /// Vertices moved by the transform gizmo for the current element selection.
    /// Empty when no element is selected (then the gizmo moves the whole part).
    pub fn whitebox_affected_vertices(&self, r: Ref) -> Option<Vec<usize>> {
        if self.whitebox_target() != Some(r) {
            return None;
        }
        let mesh = whitebox::editing_mesh(&self.game.doc, r).ok()?;
        let ids: BTreeSet<usize> = match self.whitebox.mode {
            ElementMode::Vertex => self.whitebox.selection.vertices.clone(),
            ElementMode::Edge => self
                .whitebox
                .selection
                .edges
                .iter()
                .flat_map(|&(a, b)| [a, b])
                .collect(),
            ElementMode::Face => self
                .whitebox
                .selection
                .faces
                .iter()
                .flat_map(|&f| mesh.faces.get(f).cloned().unwrap_or_default())
                .collect(),
        };
        let ids: Vec<usize> = ids
            .into_iter()
            .filter(|&v| v < mesh.vertices.len())
            .collect();
        Some(ids)
    }

    /// Gizmo placement while elements are selected: the selection's centre in
    /// world space, the part's axes in Local mode (world axes otherwise) and
    /// the farthest selected vertex on each side of the pivot.
    pub fn whitebox_gizmo_frame(&self) -> Option<(Vec3, Mat3, Vec3)> {
        let r = self.whitebox_target()?;
        let ids = self.whitebox_affected_vertices(r)?;
        if ids.is_empty() {
            return None;
        }
        let xf = self.whitebox_xform(r)?;
        let mesh = whitebox::editing_mesh(&self.game.doc, r).ok()?;
        let pivot_local = match self.whitebox.mode {
            ElementMode::Face if !self.whitebox.selection.faces.is_empty() => {
                let mut sum = Vec3::ZERO;
                let mut count = 0usize;
                for &f in &self.whitebox.selection.faces {
                    if let Ok(c) = mesh.face_centroid(f) {
                        sum += c;
                        count += 1;
                    }
                }
                if count == 0 {
                    Vec3::ZERO
                } else {
                    sum / count as f32
                }
            }
            _ => {
                let mut sum = Vec3::ZERO;
                for &v in &ids {
                    sum += mesh.vertex_position(v).unwrap_or(Vec3::ZERO);
                }
                sum / ids.len() as f32
            }
        };
        let origin = xf.apply(pivot_local);
        let axes = if self.game.local_space {
            xf.rot
        } else {
            Mat3::IDENTITY
        };
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for &v in &ids {
            let p = xf.apply(mesh.vertex_position(v).ok()?);
            let rel = axes.transpose() * (p - origin);
            lo = lo.min(rel);
            hi = hi.max(rel);
        }
        let half = hi.max(-lo).max(Vec3::ZERO);
        Some((origin, axes, half))
    }

    /// Distance along `ray` to the nearest visible part other than `ignore`.
    fn whitebox_ray_distance_except(&self, ray: &Ray, ignore: Ref) -> f32 {
        let mut best = f32::INFINITY;
        self.game
            .scene
            .raycast_candidates(ray.origin, ray.dir, f32::INFINITY, |_idx, sp, max_t| {
                if sp.r == ignore || sp.draw.alpha <= 0.02 {
                    return max_t;
                }
                if let Some((t, _)) = self.ray_part(ray, sp) {
                    if t > 0.0 && t < max_t {
                        best = t;
                        return t;
                    }
                }
                max_t
            });
        best
    }

    /// Whether the straight segment from the camera to `world` is blocked by
    /// another part.
    pub(crate) fn whitebox_point_hidden(&self, ignore: Ref, world: Vec3) -> bool {
        let cam = self.game.cam.pos;
        let delta = world - cam;
        let length = delta.length();
        if length < 1e-4 {
            return false;
        }
        let ray = Ray {
            origin: cam,
            dir: delta / length,
        };
        self.whitebox_ray_distance_except(&ray, ignore) < length - OCCLUSION_EPS
    }

    /// Exact element under the pointer on the edited whitebox: the frontmost
    /// face by ray hit (Face mode), or the closest visible edge / vertex in
    /// screen space (Edge / Vertex mode).
    pub fn whitebox_pick(&self, rect: Rect, pointer: Pos2, r: Ref, mode: ElementMode) -> Option<Element> {
        let xf = self.whitebox_xform(r)?;
        let mesh = whitebox::editing_mesh(&self.game.doc, r).ok()?;
        let ray = self.game.cam.ray(rect, pointer);
        match mode {
            ElementMode::Face => {
                let (t, face) = ray_mesh_faces(&mesh, &xf, &ray, false)?;
                if self.whitebox_ray_distance_except(&ray, r) < t - OCCLUSION_EPS {
                    return None;
                }
                Some(Element::Face(face))
            }
            ElementMode::Edge => self.whitebox_pick_edges(rect, pointer, r, &mesh, &xf),
            ElementMode::Vertex => self.whitebox_pick_vertices(rect, pointer, r, &mesh, &xf),
        }
    }

    fn whitebox_face_faces_camera(mesh: &Mesh, xf: &Xform, face: usize, cam: Vec3) -> bool {
        let Ok(normal) = mesh.face_normal(face) else { return false };
        let Ok(centre) = mesh.face_centroid(face) else { return false };
        let world_centre = xf.apply(centre);
        let world_normal = xf.rot * normal;
        world_normal.dot(cam - world_centre) > 1e-5
    }

    fn whitebox_pick_edges(
        &self,
        rect: Rect,
        pointer: Pos2,
        r: Ref,
        mesh: &Mesh,
        xf: &Xform,
    ) -> Option<Element> {
        let cam = &self.game.cam;
        let edges = mesh.edges();
        let mut candidates: Vec<(f32, f32, Element, Vec3)> = Vec::new();
        for (a, b) in edges {
            let adjacent = mesh.faces_using_edge(a, b);
            let faces_camera = adjacent
                .iter()
                .any(|&f| Self::whitebox_face_faces_camera(mesh, xf, f, cam.pos));
            if !faces_camera {
                continue;
            }
            let (Ok(pa), Ok(pb)) = (mesh.vertex_position(a), mesh.vertex_position(b)) else { continue };
            let (wa, wb) = (xf.apply(pa), xf.apply(pb));
            let (Some(sa), Some(sb)) = (cam.project(rect, wa), cam.project(rect, wb)) else { continue };
            let ab = sb - sa;
            let len2 = ab.length_sq();
            let t = if len2 < 1e-6 {
                0.0
            } else {
                ((pointer - sa).dot(ab) / len2).clamp(0.0, 1.0)
            };
            let closest = sa + ab * t;
            let dist = (pointer - closest).length();
            if dist > EDGE_PICK_PX {
                continue;
            }
            let world = wa.lerp(wb, t);
            let depth = (world - cam.pos).length();
            candidates.push((dist, depth, Element::Edge(a, b), world));
        }
        // Closest on screen first; a slightly farther edge in front wins ties.
        candidates.sort_by(compare_candidates);
        for (_, _, element, world) in candidates.into_iter().take(8) {
            if let Element::Edge(a, b) = element {
                let skip = mesh.faces_using_edge(a, b);
                if self.whitebox_element_point_visible(r, mesh, xf, world, &skip) {
                    return Some(element);
                }
            }
        }
        None
    }

    fn whitebox_pick_vertices(
        &self,
        rect: Rect,
        pointer: Pos2,
        r: Ref,
        mesh: &Mesh,
        xf: &Xform,
    ) -> Option<Element> {
        let cam = &self.game.cam;
        let mut visible_vert = vec![false; mesh.vertices.len()];
        for face in 0..mesh.faces.len() {
            if Self::whitebox_face_faces_camera(mesh, xf, face, cam.pos) {
                for &v in &mesh.faces[face] {
                    if v < visible_vert.len() {
                        visible_vert[v] = true;
                    }
                }
            }
        }
        let mut candidates: Vec<(f32, f32, Element, Vec3)> = Vec::new();
        for (i, &seen) in visible_vert.iter().enumerate() {
            if !seen {
                continue;
            }
            let Ok(p) = mesh.vertex_position(i) else { continue };
            let world = xf.apply(p);
            let Some(sp) = cam.project(rect, world) else { continue };
            let dist = (pointer - sp).length();
            if dist > VERTEX_PICK_PX {
                continue;
            }
            let depth = (world - cam.pos).length();
            candidates.push((dist, depth, Element::Vertex(i), world));
        }
        candidates.sort_by(compare_candidates);
        for (_, _, element, world) in candidates.into_iter().take(8) {
            if let Element::Vertex(v) = element {
                let skip: Vec<usize> = (0..mesh.faces.len()).filter(|&f| mesh.faces[f].contains(&v)).collect();
                if self.whitebox_element_point_visible(r, mesh, xf, world, &skip) {
                    return Some(element);
                }
            }
        }
        None
    }

    /// Updates the hovered element from the pointer position (called once per
    /// frame after input handling; `pointer` is `None` over UI, during drags
    /// and while playing).
    pub fn update_whitebox_hover(&mut self, rect: Rect, pointer: Option<Pos2>) {
        let Some(r) = self.whitebox_target() else {
            self.whitebox.hover = None;
            return;
        };
        let Some(p) = pointer.filter(|p| rect.contains(*p)) else {
            self.whitebox.hover = None;
            return;
        };
        if self.drag.is_some()
            || self.whitebox_drag.is_some()
            || self.part_drag.is_some()
            || self.marquee.is_some()
        {
            self.whitebox.hover = None;
            return;
        }
        let mode = self.whitebox.mode;
        let hover = self.whitebox_pick(rect, p, r, mode);
        if hover != self.whitebox.hover {
            self.whitebox.hover = hover;
        }
    }

    /// Handles a viewport click while a whitebox is being edited. Returns
    /// `true` when the click belonged to element editing (and must not reach
    /// the normal object selection / drag code). `add` is Shift (toggle into
    /// the selection), `remove` is Cmd/Ctrl (take out).
    pub fn whitebox_click_select(&mut self, rect: Rect, pointer: Pos2, add: bool, remove: bool) -> bool {
        let Some(r) = self.whitebox_target() else {
            return false;
        };
        let mode = self.whitebox.mode;
        if let Some(element) = self.whitebox_pick(rect, pointer, r, mode) {
            let selection = &mut self.whitebox.selection;
            if remove {
                selection.remove(element);
            } else if add {
                selection.toggle(element);
            } else {
                selection.clear();
                selection.insert(element);
            }
            self.whitebox.hover = Some(element);
            let count = self.whitebox.selection.count(mode);
            self.whitebox.status = format!("{} {}{} selected", count, mode.label().to_lowercase(), if count == 1 { "" } else { "s" });
            return true;
        }
        // Not on an element: decide between clearing the element selection and
        // handing the click back so another object (or nothing) is selected.
        let under = self.pick(rect, pointer, true);
        match under {
            Some(other) if other == r => {
                if !add && !remove {
                    self.whitebox.selection.clear();
                    self.whitebox.status = "Selection cleared".into();
                }
                true
            }
            _ => {
                self.whitebox_exit_edit();
                false
            }
        }
    }

    // ------------------------------------------------------------ drag

    pub fn whitebox_drag_active(&self) -> bool {
        self.whitebox_target().is_some()
            && self.whitebox_gizmo_frame().is_some()
    }

    /// Starts a gizmo drag that transforms the selected elements instead of
    /// the part. Returns `false` when there was nothing to move.
    pub fn start_whitebox_drag(
        &mut self,
        rect: Rect,
        handle: Handle,
        pointer: Pos2,
        touch_id: Option<egui::TouchId>,
    ) -> bool {
        let Some(r) = self.whitebox_target() else { return false };
        let Some((origin, axes, _)) = self.whitebox_gizmo_frame() else { return false };
        let Some(xf) = self.whitebox_xform(r) else { return false };
        let Ok(mesh) = whitebox::editing_mesh(&self.game.doc, r) else { return false };
        let Some(vertex_ids) = self.whitebox_affected_vertices(r) else { return false };
        if vertex_ids.is_empty() {
            return false;
        }
        let dir = axes.col(handle.axis) * handle.sign;
        let ray = self.game.cam.ray(rect, pointer);
        let (start_param, last_angle, center_px, turned) = match handle.tool {
            Tool::Move | Tool::Scale => {
                let Some(t) = ray.closest_on_line(origin, dir) else { return false };
                (t, 0.0, pointer, 0.0)
            }
            Tool::Rotate => {
                let Some(center) = self.game.cam.project(rect, origin) else { return false };
                let angle = (pointer.y - center.y).atan2(pointer.x - center.x);
                (0.0, angle, center, 0.0)
            }
            _ => return false,
        };
        let local_pivot = xf.rot.transpose() * (origin - xf.pos);
        // Side extents along the dragged axis for scaling: [negative side, positive side].
        let axis_world = axes.col(handle.axis);
        let mut extent = [0.0_f32; 2];
        for &v in &vertex_ids {
            let Ok(p) = mesh.vertex_position(v) else { continue };
            let along = (xf.apply(p) - origin).dot(axis_world);
            if along >= 0.0 {
                extent[1] = extent[1].max(along);
            } else {
                extent[0] = extent[0].max(-along);
            }
        }
        let prop_names: Vec<rbx_dom_weak::Ustr> = whitebox::bake_edit(&self.game.doc, r, &mesh)
            .map(|edits| edits.into_iter().map(|(_, k, _)| k).collect())
            .unwrap_or_default();
        let start_props: Vec<_> = prop_names
            .into_iter()
            .map(|k| (k, self.game.doc.prop(r, k.as_str())))
            .collect();
        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
        self.whitebox.hover = None;
        self.whitebox_drag = Some(WhiteboxDrag {
            r,
            handle,
            mode: self.whitebox.mode,
            origin,
            axes,
            start_param,
            last_angle,
            turned,
            center_px,
            start_mesh: mesh,
            start_xform: xf,
            vertex_ids,
            local_pivot,
            side_extent: extent,
            amount: 0.0,
            moved: false,
            primary_touch: touch_id,
            primary_last_pos: pointer,
            start_props,
        });
        true
    }

    pub fn update_whitebox_drag(
        &mut self,
        rect: Rect,
        pointer: Pos2,
        symmetric: bool,
        uniform: bool,
        no_snap: bool,
    ) {
        let Some(drag) = self.whitebox_drag.as_mut() else { return };
        drag.primary_last_pos = pointer;
        let dir = drag.axes.col(drag.handle.axis) * drag.handle.sign;
        let ray = self.game.cam.ray(rect, pointer);
        let move_inc = if self.game.snap_move && !no_snap && self.game.move_inc > 0.0 {
            self.game.move_inc
        } else {
            0.0
        };
        let rotate_inc = if self.game.snap_rotate && !no_snap && self.game.rotate_inc > 0.0 {
            self.game.rotate_inc
        } else {
            0.0
        };
        let amount = match drag.handle.tool {
            Tool::Move => {
                let Some(t) = ray.closest_on_line(drag.origin, dir) else { return };
                let raw = t - drag.start_param;
                if move_inc > 0.0 { snap(raw, move_inc) } else { raw }
            }
            Tool::Scale => {
                let Some(t) = ray.closest_on_line(drag.origin, dir) else { return };
                let raw = t - drag.start_param;
                if move_inc > 0.0 { snap(raw, move_inc) } else { raw }
            }
            Tool::Rotate => {
                if let Some(live_center) = self.game.cam.project(rect, drag.origin) {
                    if (live_center - drag.center_px).length_sq() > 0.25 {
                        drag.center_px = live_center;
                        drag.last_angle = (pointer.y - live_center.y).atan2(pointer.x - live_center.x);
                    }
                }
                let a = (pointer.y - drag.center_px.y).atan2(pointer.x - drag.center_px.x);
                let pi = std::f32::consts::PI;
                drag.turned += (a - drag.last_angle + pi).rem_euclid(2.0 * pi) - pi;
                drag.last_angle = a;
                let axis = drag.axes.col(drag.handle.axis);
                let facing = axis.dot(self.game.cam.pos - drag.origin) > 0.0;
                let mut deg = drag.turned.to_degrees();
                if facing {
                    deg = -deg;
                }
                if rotate_inc > 0.0 { snap(deg, rotate_inc) } else { deg }
            }
            _ => return,
        };
        drag.amount = amount;
        // Build the transformed copy of the start mesh in local space.
        let mut mesh = drag.start_mesh.clone();
        let inv_rot = drag.start_xform.rot.transpose();
        let local_pivot = drag.local_pivot;
        let axis_index = drag.handle.axis;
        match drag.handle.tool {
            Tool::Move => {
                let local_delta = inv_rot * (dir * amount);
                for &v in &drag.vertex_ids {
                    if let Ok(p) = drag.start_mesh.vertex_position(v) {
                        let _ = mesh.set_vertices(&[v], &[p + local_delta]);
                    }
                }
            }
            Tool::Rotate => {
                let local_axis = (inv_rot * drag.axes.col(axis_index)).normalize_or_zero();
                for &v in &drag.vertex_ids {
                    if let Ok(p) = drag.start_mesh.vertex_position(v) {
                        let rotated = local_pivot + rotate_vec(p - local_pivot, local_axis, amount.to_radians());
                        let _ = mesh.set_vertices(&[v], &[rotated]);
                    }
                }
            }
            Tool::Scale => {
                // Like Studio's scale handles: dragging one handle grows only
                // its own side by `amount` studs (the opposite side stays
                // put); Ctrl scales both sides symmetrically about the pivot;
                // Alt scales all three axes by the same factor.
                let total = drag.side_extent[0] + drag.side_extent[1];
                let extent = if total > 1e-3 { total } else { 1.0 };
                let (factor, anchor) = if symmetric {
                    ((1.0 + amount * 2.0 / extent).max(0.01), drag.origin)
                } else {
                    let fixed_side = if drag.handle.sign >= 0.0 {
                        drag.side_extent[0]
                    } else {
                        drag.side_extent[1]
                    };
                    let anchor = drag.origin - dir * fixed_side;
                    ((1.0 + amount / extent).max(0.01), anchor)
                };
                let axes_to_scale: Vec<usize> = if uniform {
                    (0..3).collect()
                } else {
                    vec![axis_index]
                };
                for &v in &drag.vertex_ids {
                    let Ok(p) = drag.start_mesh.vertex_position(v) else { continue };
                    let mut world_rel = drag.start_xform.apply(p) - anchor;
                    for &axis in &axes_to_scale {
                        let a = drag.axes.col(axis);
                        let along = world_rel.dot(a);
                        world_rel += a * (along * (factor - 1.0));
                    }
                    let new_world = anchor + world_rel;
                    let new_local = inv_rot * (new_world - drag.start_xform.pos);
                    let _ = mesh.set_vertices(&[v], &[new_local]);
                }
            }
            _ => {}
        }
        drag.moved |= amount.abs() > 1e-4;
        let r = drag.r;
        let start_xform = drag.start_xform;
        if let Ok(edits) = whitebox::bake_edit_with_frame(&self.game.doc, r, &mesh, start_xform) {
            for (_, name, value) in edits {
                self.game.doc.set_prop_live(r, name, value);
            }
        }
    }

    pub fn finish_whitebox_drag(&mut self) {
        let Some(drag) = self.whitebox_drag.take() else { return };
        if !drag.moved {
            return;
        }
        let r = drag.r;
        if !self.game.doc.exists(r) {
            return;
        }
        let mut changes = Vec::new();
        for (name, old) in &drag.start_props {
            let Some(new) = self.game.doc.prop(r, name.as_str()) else { continue };
            if old.as_ref() != Some(&new) {
                changes.push((r, *name, old.clone(), new));
            }
        }
        if changes.is_empty() {
            return;
        }
        let label = match drag.handle.tool {
            Tool::Move => "Move whitebox elements",
            Tool::Rotate => "Rotate whitebox elements",
            Tool::Scale => "Scale whitebox elements",
            _ => "Transform whitebox elements",
        };
        self.game.doc.record_props(label, changes);
        self.whitebox.seen_journal = self.game.doc.journal_end();
        let unit = if drag.handle.tool == Tool::Rotate { "°" } else { " studs" };
        self.whitebox.status = format!("{} {:+.2}{unit}", drag.handle.tool.label(), drag.amount);
    }

    pub fn cancel_whitebox_drag(&mut self) {
        let Some(drag) = self.whitebox_drag.take() else { return };
        if !drag.moved || !self.game.doc.exists(drag.r) {
            return;
        }
        // Put the start mesh back without recording undo.
        if let Ok(edits) = whitebox::bake_edit_with_frame(&self.game.doc, drag.r, &drag.start_mesh, drag.start_xform) {
            for (_, name, value) in edits {
                self.game.doc.set_prop_live(drag.r, name, value);
            }
        }
    }
}

/// Helper shared by the viewport HUD and tests: degrees / studs readout text.
pub fn drag_readout(drag: &WhiteboxDrag) -> String {
    let unit = if drag.handle.tool == Tool::Rotate { "°" } else { " studs" };
    format!("{}: {:+.2}{unit}", drag.handle.tool.label(), drag.amount)
}

// ------------------------------------------------------------------ actions

impl Editor {
    /// Faces an action works on: the selected faces in Face mode, or every
    /// face touching the selected edges / vertices in the other modes.
    fn whitebox_action_faces(&self, mesh: &Mesh) -> Result<Vec<usize>, String> {
        let selection = &self.whitebox.selection;
        match self.whitebox.mode {
            ElementMode::Face => {
                if selection.faces.is_empty() {
                    return Err("Select at least one face first".into());
                }
                Ok(selection
                    .faces
                    .iter()
                    .copied()
                    .filter(|&f| f < mesh.faces.len())
                    .collect())
            }
            ElementMode::Edge => {
                let mut out = BTreeSet::new();
                for &(a, b) in &selection.edges {
                    for f in mesh.faces_using_edge(a, b) {
                        out.insert(f);
                    }
                }
                if out.is_empty() {
                    return Err("Select at least one edge first".into());
                }
                Ok(out.into_iter().collect())
            }
            ElementMode::Vertex => {
                let mut out = BTreeSet::new();
                for (fi, face) in mesh.faces.iter().enumerate() {
                    if face.iter().any(|v| selection.vertices.contains(v)) {
                        out.insert(fi);
                    }
                }
                if out.is_empty() {
                    return Err("Select at least one vertex first".into());
                }
                Ok(out.into_iter().collect())
            }
        }
    }

    /// Runs a `whitebox_*` Studio action id (menus, the panel, the floating
    /// toolbar, `--action NAME@S` and MCP `ui_action`). Returns `false` for
    /// ids that are not whitebox actions.
    pub fn whitebox_action_dispatch(&mut self, action: &str) -> bool {
        use WhiteboxAction as A;
        match action {
            "whitebox_toggle" => self.whitebox_toggle_edit(),
            "whitebox_vertex" => self.whitebox_set_mode(ElementMode::Vertex),
            "whitebox_edge" => self.whitebox_set_mode(ElementMode::Edge),
            "whitebox_face" => self.whitebox_set_mode(ElementMode::Face),
            "whitebox_extrude" => {
                self.whitebox_run_action(A::Extrude);
            }
            "whitebox_inset" => {
                self.whitebox_run_action(A::Inset);
            }
            "whitebox_subdivide" => {
                self.whitebox_run_action(A::Subdivide);
            }
            "whitebox_delete_faces" => {
                self.whitebox_run_action(A::DeleteFaces);
            }
            "whitebox_flip" => {
                self.whitebox_run_action(A::FlipNormals);
            }
            "whitebox_merge" => {
                self.whitebox_run_action(A::MergeFaces);
            }
            "whitebox_weld" => {
                self.whitebox_run_action(A::WeldVertices);
            }
            "whitebox_select_all" => {
                self.whitebox_run_action(A::SelectAll);
            }
            "whitebox_clear_selection" => {
                self.whitebox_run_action(A::ClearSelection);
            }
            "whitebox_grow" => {
                self.whitebox_run_action(A::GrowSelection);
            }
            "whitebox_shrink" => {
                self.whitebox_run_action(A::ShrinkSelection);
            }
            "whitebox_arm" => self.whitebox_arm_shape(),
            "whitebox_poly" => self.whitebox_start_poly(),
            "whitebox_cancel_armed" => self.whitebox_cancel_armed(),
            "whitebox_create_centre" => {
                self.whitebox.status = match self.whitebox_create_centre() {
                    Ok(message) => message,
                    Err(message) => message,
                };
            }
            "whitebox_boolean" => {
                self.whitebox.status = match self.whitebox_boolean_from_panel() {
                    Ok(message) => message,
                    Err(message) => message,
                };
            }
            _ => return false,
        }
        true
    }

    /// Delete key while editing a whitebox: removes the faces the selection
    /// touches. Returns `false` when there is nothing selected (so the normal
    /// Delete action runs).
    pub fn whitebox_delete_shortcut(&mut self) -> bool {
        if self.whitebox_target().is_none() || self.whitebox.selection.is_empty() {
            return false;
        }
        self.whitebox_run_action(WhiteboxAction::DeleteFaces);
        true
    }

    /// Runs one whitebox action on the edit session; the status line reports
    /// the result. Returns `true` when the action changed or reported something.
    pub fn whitebox_run_action(&mut self, action: WhiteboxAction) -> bool {
        let Some(r) = self.whitebox_target() else {
            self.whitebox.status =
                "Enter whitebox edit mode first: select a whitebox mesh and press H.".into();
            return false;
        };
        match self.whitebox_apply_action(r, action) {
            Ok(message) => {
                self.whitebox.status = message;
                true
            }
            Err(message) => {
                self.whitebox.status = message;
                false
            }
        }
    }

    /// Whether an action can run right now (drives enabled buttons and the
    /// `whitebox_*` Studio action state).
    pub fn whitebox_action_enabled(&self, action: WhiteboxAction) -> bool {
        let Some(r) = self.whitebox_target() else { return false };
        let Ok(mesh) = whitebox::editing_mesh(&self.game.doc, r) else { return false };
        let count = self.whitebox.selection.count(self.whitebox.mode);
        match action {
            WhiteboxAction::SelectAll => match self.whitebox.mode {
                ElementMode::Vertex => self.whitebox.selection.vertices.len() < mesh.vertices.len(),
                ElementMode::Edge => self.whitebox.selection.edges.len() < mesh.edges().len(),
                ElementMode::Face => self.whitebox.selection.faces.len() < mesh.faces.len(),
            },
            WhiteboxAction::ClearSelection => count > 0,
            WhiteboxAction::GrowSelection | WhiteboxAction::ShrinkSelection => count > 0,
            WhiteboxAction::Extrude | WhiteboxAction::Inset => {
                self.whitebox.mode == ElementMode::Face && !self.whitebox.selection.faces.is_empty()
            }
            WhiteboxAction::MergeFaces => {
                self.whitebox.mode == ElementMode::Face && self.whitebox.selection.faces.len() >= 2
            }
            WhiteboxAction::FlipNormals => count > 0,
            WhiteboxAction::Subdivide => count > 0,
            WhiteboxAction::DeleteFaces => {
                if count == 0 {
                    false
                } else {
                    match self.whitebox.mode {
                        ElementMode::Face => self.whitebox.selection.faces.len() < mesh.faces.len(),
                        _ => true,
                    }
                }
            }
            WhiteboxAction::WeldVertices => true,
        }
    }

    fn whitebox_apply_action(&mut self, r: Ref, action: WhiteboxAction) -> Result<String, String> {
        let mesh = whitebox::editing_mesh(&self.game.doc, r)?;
        let mode = self.whitebox.mode;
        match action {
            WhiteboxAction::ClearSelection => {
                self.whitebox.selection.clear();
                Ok("Selection cleared".into())
            }
            WhiteboxAction::SelectAll => {
                match mode {
                    ElementMode::Vertex => {
                        self.whitebox.selection.vertices = (0..mesh.vertices.len()).collect();
                    }
                    ElementMode::Edge => {
                        self.whitebox.selection.edges = mesh.edges().into_iter().collect();
                    }
                    ElementMode::Face => {
                        self.whitebox.selection.faces = (0..mesh.faces.len()).collect();
                    }
                }
                let n = self.whitebox.selection.count(mode);
                Ok(format!("Selected all {n} {}{}", mode.label().to_lowercase(), if n == 1 { "" } else { "s" }))
            }
            WhiteboxAction::GrowSelection => {
                self.whitebox_grow_selection(&mesh)?;
                let n = self.whitebox.selection.count(mode);
                Ok(format!("Grew selection to {n}"))
            }
            WhiteboxAction::ShrinkSelection => {
                self.whitebox_shrink_selection(&mesh)?;
                let n = self.whitebox.selection.count(mode);
                Ok(format!("Shrank selection to {n}"))
            }
            WhiteboxAction::Extrude => {
                if mode != ElementMode::Face {
                    return Err("Extrude works on faces — press 3 for Face mode".into());
                }
                let faces = self.whitebox_action_faces(&mesh)?;
                let distance = self.whitebox.distance;
                let mut edited = mesh;
                edited.extrude_faces(&faces, distance)?;
                whitebox::apply_edit(&mut self.game.doc, r, &edited, "Extrude whitebox faces")?;
                self.whitebox.seen_journal = self.game.doc.journal_end();
                Ok(format!(
                    "Extruded {} face{} by {distance:+.2} studs",
                    faces.len(),
                    if faces.len() == 1 { "" } else { "s" }
                ))
            }
            WhiteboxAction::Inset => {
                if mode != ElementMode::Face {
                    return Err("Inset works on faces — press 3 for Face mode".into());
                }
                let faces = self.whitebox_action_faces(&mesh)?;
                let amount = self.whitebox.inset;
                let percent = self.whitebox.inset_percent;
                let mut edited = mesh;
                edited.inset_faces(&faces, amount, percent)?;
                whitebox::apply_edit(&mut self.game.doc, r, &edited, "Inset whitebox faces")?;
                self.whitebox.seen_journal = self.game.doc.journal_end();
                Ok(if percent {
                    format!("Inset {} face{} by {amount:.1}%", faces.len(), if faces.len() == 1 { "" } else { "s" })
                } else {
                    format!(
                        "Inset {} face{} by {amount:.2} studs",
                        faces.len(),
                        if faces.len() == 1 { "" } else { "s" }
                    )
                })
            }
            WhiteboxAction::Subdivide => {
                let faces = self.whitebox_action_faces(&mesh)?;
                let steps = self.whitebox.subdivide_steps.clamp(1, 6);
                let mut edited = mesh;
                let produced = edited.subdivide_faces(&faces, steps)?;
                whitebox::apply_edit(&mut self.game.doc, r, &edited, "Subdivide whitebox faces")?;
                self.whitebox.seen_journal = self.game.doc.journal_end();
                self.whitebox.mode = ElementMode::Face;
                self.whitebox.selection.clear();
                self.whitebox.selection.faces = produced.iter().copied().collect();
                Ok(format!(
                    "Subdivided {} face{} into {} faces",
                    faces.len(),
                    if faces.len() == 1 { "" } else { "s" },
                    produced.len()
                ))
            }
            WhiteboxAction::DeleteFaces => {
                let faces = self.whitebox_action_faces(&mesh)?;
                if faces.len() >= mesh.faces.len() {
                    return Err("That would delete every face — delete the whole whitebox instead".into());
                }
                let mut edited = mesh;
                edited.delete_faces(&faces)?;
                whitebox::apply_edit(&mut self.game.doc, r, &edited, "Delete whitebox faces")?;
                self.whitebox.seen_journal = self.game.doc.journal_end();
                self.whitebox.selection.clear();
                self.whitebox.hover = None;
                Ok(format!(
                    "Deleted {} face{}",
                    faces.len(),
                    if faces.len() == 1 { "" } else { "s" }
                ))
            }
            WhiteboxAction::FlipNormals => {
                let faces = self.whitebox_action_faces(&mesh)?;
                let mut edited = mesh;
                edited.flip_faces(&faces)?;
                whitebox::apply_edit(&mut self.game.doc, r, &edited, "Flip whitebox face normals")?;
                self.whitebox.seen_journal = self.game.doc.journal_end();
                Ok(format!(
                    "Flipped {} face{}",
                    faces.len(),
                    if faces.len() == 1 { "" } else { "s" }
                ))
            }
            WhiteboxAction::MergeFaces => {
                if mode != ElementMode::Face {
                    return Err("Merge works on faces — press 3 for Face mode".into());
                }
                let faces = self.whitebox_action_faces(&mesh)?;
                let mut edited = mesh;
                let merged = edited.merge_faces(&faces)?;
                whitebox::apply_edit(&mut self.game.doc, r, &edited, "Merge whitebox faces")?;
                self.whitebox.seen_journal = self.game.doc.journal_end();
                self.whitebox.selection.clear();
                self.whitebox.selection.faces.insert(merged);
                Ok(format!(
                    "Merged {} faces into one",
                    faces.len()
                ))
            }
            WhiteboxAction::WeldVertices => {
                let mut edited = mesh;
                let merged = edited.weld_vertices(0.001)?;
                if merged == 0 {
                    return Ok("No vertices were within 0.001 studs".into());
                }
                whitebox::apply_edit(&mut self.game.doc, r, &edited, "Weld whitebox vertices")?;
                self.whitebox.seen_journal = self.game.doc.journal_end();
                self.whitebox.selection.clear();
                self.whitebox.hover = None;
                Ok(format!("Welded {merged} vertices"))
            }
        }
    }

    fn whitebox_grow_selection(&mut self, mesh: &Mesh) -> Result<(), String> {
        let mode = self.whitebox.mode;
        let selection = &mut self.whitebox.selection;
        match mode {
            ElementMode::Face => {
                if selection.faces.is_empty() {
                    return Err("Select a face first".into());
                }
                let mut add = Vec::new();
                for face in 0..mesh.faces.len() {
                    if selection.faces.contains(&face) {
                        continue;
                    }
                    let loop_ids = &mesh.faces[face];
                    let touches = (0..loop_ids.len()).any(|i| {
                        let a = loop_ids[i];
                        let b = loop_ids[(i + 1) % loop_ids.len()];
                        mesh.faces_using_edge(a, b)
                            .iter()
                            .any(|f| selection.faces.contains(f))
                    });
                    if touches {
                        add.push(face);
                    }
                }
                if add.is_empty() {
                    return Err("Every face is already selected".into());
                }
                selection.faces.extend(add);
            }
            ElementMode::Edge => {
                if selection.edges.is_empty() {
                    return Err("Select an edge first".into());
                }
                let mut vertices = BTreeSet::new();
                for &(a, b) in &selection.edges {
                    vertices.insert(a);
                    vertices.insert(b);
                }
                let add: Vec<(usize, usize)> = mesh
                    .edges()
                    .into_iter()
                    .filter(|e| {
                        !selection.edges.contains(e)
                            && (vertices.contains(&e.0) || vertices.contains(&e.1))
                    })
                    .collect();
                if add.is_empty() {
                    return Err("Every edge is already selected".into());
                }
                selection.edges.extend(add);
            }
            ElementMode::Vertex => {
                if selection.vertices.is_empty() {
                    return Err("Select a vertex first".into());
                }
                let mut add = Vec::new();
                for (a, b) in mesh.edges() {
                    let in_a = selection.vertices.contains(&a);
                    let in_b = selection.vertices.contains(&b);
                    if in_a && !in_b {
                        add.push(b);
                    } else if in_b && !in_a {
                        add.push(a);
                    }
                }
                if add.is_empty() {
                    return Err("Every vertex is already selected".into());
                }
                selection.vertices.extend(add);
            }
        }
        Ok(())
    }

    fn whitebox_shrink_selection(&mut self, mesh: &Mesh) -> Result<(), String> {
        let mode = self.whitebox.mode;
        let selection = &mut self.whitebox.selection;
        match mode {
            ElementMode::Face => {
                if selection.faces.is_empty() {
                    return Err("Select a face first".into());
                }
                if selection.faces.len() == mesh.faces.len() {
                    return Err("Everything is selected — there is no boundary to shrink from".into());
                }
                // Boundary faces have an edge whose other face is not selected.
                let boundary: Vec<usize> = selection
                    .faces
                    .iter()
                    .copied()
                    .filter(|&face| {
                        let Some(loop_ids) = mesh.faces.get(face) else { return true };
                        (0..loop_ids.len()).any(|i| {
                            let a = loop_ids[i];
                            let b = loop_ids[(i + 1) % loop_ids.len()];
                            mesh.faces_using_edge(a, b)
                                .iter()
                                .any(|f| !selection.faces.contains(f))
                        })
                    })
                    .collect();
                if boundary.is_empty() {
                    return Err("No boundary faces to remove".into());
                }
                for f in boundary {
                    selection.faces.remove(&f);
                }
            }
            ElementMode::Edge => {
                if selection.edges.is_empty() {
                    return Err("Select an edge first".into());
                }
                let all = mesh.edges();
                let outside: BTreeSet<(usize, usize)> = all
                    .iter()
                    .copied()
                    .filter(|e| !selection.edges.contains(e))
                    .collect();
                if outside.is_empty() {
                    return Err("Everything is selected — there is no boundary to shrink from".into());
                }
                let boundary: Vec<(usize, usize)> = selection
                    .edges
                    .iter()
                    .copied()
                    .filter(|&(a, b)| {
                        outside
                            .iter()
                            .any(|&(x, y)| x == a || x == b || y == a || y == b)
                    })
                    .collect();
                if boundary.is_empty() {
                    return Err("No boundary edges to remove".into());
                }
                for e in boundary {
                    selection.edges.remove(&e);
                }
            }
            ElementMode::Vertex => {
                if selection.vertices.is_empty() {
                    return Err("Select a vertex first".into());
                }
                if selection.vertices.len() == mesh.vertices.len() {
                    return Err("Everything is selected — there is no boundary to shrink from".into());
                }
                let boundary: Vec<usize> = selection
                    .vertices
                    .iter()
                    .copied()
                    .filter(|&v| {
                        mesh.edges().iter().any(|&(a, b)| {
                            (a == v && !selection.vertices.contains(&b))
                                || (b == v && !selection.vertices.contains(&a))
                        })
                    })
                    .collect();
                if boundary.is_empty() {
                    return Err("No boundary vertices to remove".into());
                }
                for v in boundary {
                    selection.vertices.remove(&v);
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- placement

impl Editor {
    fn whitebox_snap_scalar(&self, value: f32) -> f32 {
        if self.game.snap_move && self.game.move_inc > 0.0 {
            snap(value, self.game.move_inc)
        } else {
            value
        }
    }

    /// Nearest surface under the pointer (any visible part, else the ground
    /// plane y = 0): world hit point and outward normal.
    pub fn whitebox_surface_point(&self, rect: Rect, pointer: Pos2) -> Option<(Vec3, Vec3)> {
        let ray = self.game.cam.ray(rect, pointer);
        let mut best: Option<(f32, Vec3)> = None;
        self.game
            .scene
            .raycast_candidates(ray.origin, ray.dir, f32::INFINITY, |_idx, sp, max_t| {
                if sp.draw.alpha <= 0.02 {
                    return max_t;
                }
                if let Some((t, normal)) = self.ray_part(&ray, sp) {
                    if t > 0.0 && t < max_t {
                        best = Some((t, normal));
                        return t;
                    }
                }
                max_t
            });
        if let Some((t, normal)) = best {
            return Some((ray.at(t), normal));
        }
        if ray.dir.y.abs() > 1e-4 {
            let t = -ray.origin.y / ray.dir.y;
            if t > 0.0 {
                return Some((ray.at(t), Vec3::Y));
            }
        }
        None
    }

    pub fn whitebox_arm_shape(&mut self) {
        let index = self.whitebox.shape.min(crate::whitebox_ui::SHAPES.len() - 1);
        let def = &crate::whitebox_ui::SHAPES[index];
        if def.id == "prism" {
            self.whitebox_start_poly();
            return;
        }
        self.whitebox.armed = Some(Armed::Shape);
        self.whitebox.poly_points.clear();
        self.whitebox.poly_base_y = None;
        self.whitebox.status = format!(
            "Click in the viewport to place a {} on the surface under the pointer — Esc cancels",
            def.label
        );
    }

    pub fn whitebox_start_poly(&mut self) {
        self.whitebox.shape = crate::whitebox_ui::SHAPES
            .iter()
            .position(|s| s.id == "prism")
            .unwrap_or(3);
        self.whitebox.armed = Some(Armed::Poly);
        self.whitebox.poly_points.clear();
        self.whitebox.poly_base_y = None;
        self.whitebox.poly_last_click = None;
        self.whitebox.status =
            "Poly Shape: click to drop footprint corners; click the first point, double-click or press Enter to build; Esc cancels"
                .into();
    }

    pub fn whitebox_cancel_armed(&mut self) {
        self.whitebox.armed = None;
        self.whitebox.poly_points.clear();
        self.whitebox.poly_base_y = None;
        self.whitebox.poly_last_click = None;
    }

    /// Places the armed shape at the snapped surface point under the pointer.
    pub fn whitebox_place_shape(&mut self, rect: Rect, pointer: Pos2) -> bool {
        if self.whitebox.armed != Some(Armed::Shape) {
            return false;
        }
        let Some((hit, normal)) = self.whitebox_surface_point(rect, pointer) else {
            self.whitebox.status = "Point at a surface or the ground to place the shape".into();
            return true;
        };
        let snapped_normal = if normal.y.abs() >= 0.6 {
            Vec3::new(0.0, normal.y.signum(), 0.0)
        } else if normal.x.abs() >= normal.z.abs() {
            Vec3::new(normal.x.signum(), 0.0, 0.0)
        } else {
            Vec3::new(0.0, 0.0, normal.z.signum())
        };
        let hit = Vec3::new(
            self.whitebox_snap_scalar(hit.x),
            self.whitebox_snap_scalar(hit.y),
            self.whitebox_snap_scalar(hit.z),
        );
        let result = self.whitebox_build_at(hit, snapped_normal, None);
        match result {
            Ok(message) => {
                self.whitebox.status = message;
                true
            }
            Err(message) => {
                self.whitebox.status = message;
                true
            }
        }
    }

    /// Builds the panel's current shape sitting on `hit` with its local +Y
    /// along `normal`. `polygon` overrides the prism footprint (world-space
    /// corners on the horizontal plane through `hit`).
    fn whitebox_build_at(
        &mut self,
        hit: Vec3,
        normal: Vec3,
        polygon: Option<&[Vec3]>,
    ) -> Result<String, String> {
        let state = &self.whitebox;
        let index = state.shape.min(crate::whitebox_ui::SHAPES.len() - 1);
        let def = &crate::whitebox_ui::SHAPES[index];
        let size = Vec3::from(state.size);
        if size.cmple(Vec3::splat(0.001)).any() || !size.is_finite() {
            return Err("Size components must be positive numbers".into());
        }
        let opts = state.shape_options()?;
        let mesh = if let Some(world_points) = polygon {
            let cx = world_points.iter().map(|p| p.x).sum::<f32>() / world_points.len() as f32;
            let cz = world_points.iter().map(|p| p.z).sum::<f32>() / world_points.len() as f32;
            let local: Vec<[f32; 2]> = world_points.iter().map(|p| [p.x - cx, p.z - cz]).collect();
            let prism_mesh = whitebox::prism(&local, size.y)?;
            let frame = Xform {
                pos: Vec3::new(cx, hit.y + size.y * 0.5, cz),
                rot: Mat3::IDENTITY,
            };
            return self.whitebox_insert_mesh(def.label, prism_mesh, frame);
        } else {
            whitebox::shape(def.id, size, &opts)?
        };
        let rot = Mat3::from_quat(glam::Quat::from_rotation_arc(Vec3::Y, normal.normalize_or_zero()));
        // `builder` puts the mesh's bounds centre at `frame.pos + frame.rot * c0`
        // where c0 is the mesh's own bounds centre; solve for the frame that
        // leaves the shape resting on the surface.
        let (lo, hi) = mesh.bounds_of()?;
        let centre = (lo + hi) * 0.5;
        let half_height = (hi.y - lo.y) * 0.5;
        let frame_pos = hit + normal * half_height - rot * centre;
        self.whitebox_insert_mesh(def.label, mesh, Xform { pos: frame_pos, rot })
    }

    pub(crate) fn whitebox_insert_mesh(&mut self, label: &str, mesh: Mesh, frame: Xform) -> Result<String, String> {
        let builder = whitebox::builder(&mesh, frame, "Whitebox", [0.64, 0.64, 0.64])?;
        let parent = self.game.doc.workspace().ok_or("no Workspace")?;
        let r = self.game.doc.insert(parent, builder);
        self.select_created(vec![r]);
        Ok(format!(
            "Placed {label} — {} ({} faces)",
            crate::mcp::tree::path(&self.game.doc, r),
            mesh.faces.len()
        ))
    }

    /// A click in the viewport while the Poly Shape tool is armed: drops a
    /// footprint corner on the ground plane of the first point, closes on the
    /// first point / a double-click, and builds the prism.
    pub fn whitebox_poly_click(&mut self, rect: Rect, pointer: Pos2) -> bool {
        if self.whitebox.armed != Some(Armed::Poly) {
            return false;
        }
        let ray = self.game.cam.ray(rect, pointer);
        let base_y = match self.whitebox.poly_base_y {
            Some(y) => y,
            None => {
                let Some((hit, _)) = self.whitebox_surface_point(rect, pointer) else {
                    self.whitebox.status =
                        "Point at a surface or the ground to start the footprint".into();
                    return true;
                };
                let y = self.whitebox_snap_scalar(hit.y);
                self.whitebox.poly_base_y = Some(y);
                self.whitebox.poly_points.push(Vec3::new(self.whitebox_snap_scalar(hit.x), y, self.whitebox_snap_scalar(hit.z)));
                self.whitebox.poly_last_click = Some((rustudio_core::time::Instant::now(), pointer));
                self.whitebox.status = "Poly Shape: click to add the next corner; click the first point or press Enter to build".into();
                return true;
            }
        };
        if ray.dir.y.abs() < 1e-5 {
            return true;
        }
        let t = (base_y - ray.origin.y) / ray.dir.y;
        if t <= 0.0 {
            return true;
        }
        let hit = ray.at(t);
        let point = Vec3::new(self.whitebox_snap_scalar(hit.x), base_y, self.whitebox_snap_scalar(hit.z));
        let double_click = self.whitebox.poly_last_click.is_some_and(|(at, pos)| {
            at.elapsed().as_secs_f32() <= 0.4 && (pos - pointer).length() <= 8.0
        });
        self.whitebox.poly_last_click = Some((rustudio_core::time::Instant::now(), pointer));
        if self.whitebox.poly_points.len() >= 3 {
            if let Some(first) = self.game.cam.project(rect, self.whitebox.poly_points[0]) {
                if (first - pointer).length() <= 12.0 {
                    self.whitebox_finish_poly();
                    return true;
                }
            }
        }
        if double_click && self.whitebox.poly_points.len() >= 3 {
            self.whitebox_finish_poly();
            return true;
        }
        // Ignore a corner dropped on top of the previous one (a double-click's
        // second press lands on the same spot).
        let previous = self.whitebox.poly_points.last().copied();
        if previous.is_some_and(|p| (p - point).length() < 0.05) {
            return true;
        }
        self.whitebox.poly_points.push(point);
        true
    }

    /// Closes the Poly Shape footprint and builds the extruded prism, then
    /// drops straight into edit mode on the new object.
    pub fn whitebox_finish_poly(&mut self) {
        if self.whitebox.poly_points.len() < 3 {
            self.whitebox.status = "A footprint needs at least 3 corners".into();
            return;
        }
        let points = self.whitebox.poly_points.clone();
        let base_y = self.whitebox.poly_base_y.unwrap_or(0.0);
        match self.whitebox_build_at(Vec3::new(0.0, base_y, 0.0), Vec3::Y, Some(&points)) {
            Ok(message) => {
                self.whitebox_cancel_armed();
                self.whitebox.status = message;
                if let Some(&r) = self.game.doc.selection.first() {
                    if whitebox::is_whitebox(&self.game.doc, r) {
                        self.whitebox.editing = true;
                        self.whitebox.target = Some(r);
                        self.whitebox.selection.clear();
                        self.whitebox.hover = None;
                        self.whitebox.seen_journal = self.game.doc.journal_end();
                    }
                }
            }
            Err(message) => {
                self.whitebox.status = message;
            }
        }
    }

    /// A viewport left-click while a creation tool is armed. Returns `true`
    /// when the click was consumed by the tool.
    pub fn whitebox_click_armed(&mut self, rect: Rect, pointer: Pos2) -> bool {
        match self.whitebox.armed {
            Some(Armed::Shape) => self.whitebox_place_shape(rect, pointer),
            Some(Armed::Poly) => self.whitebox_poly_click(rect, pointer),
            None => false,
        }
    }
}

// ----------------------------------------------------------------- overlay

impl Editor {
    /// Whether a point on the edited whitebox is visible from the camera:
    /// not hidden behind another part and not behind a nearer front-facing
    /// face of the mesh itself. `skip_faces` are the faces the point lies on.
    fn whitebox_element_point_visible(
        &self,
        r: Ref,
        mesh: &Mesh,
        xf: &Xform,
        world: Vec3,
        skip_faces: &[usize],
    ) -> bool {
        !self.whitebox_point_hidden(r, world)
            && !mesh_self_occludes(mesh, xf, self.game.cam.pos, world, skip_faces)
    }

    /// A face is paintable when it faces the camera and at least half of its
    /// triangle centres are visible (so a face peeking around a corner still
    /// highlights, while a face buried behind a wall or the mesh does not).
    fn whitebox_face_paintable(&self, r: Ref, mesh: &Mesh, xf: &Xform, face: usize) -> bool {
        if !Self::whitebox_face_faces_camera(mesh, xf, face, self.game.cam.pos) {
            return false;
        }
        let Ok(tris) = mesh.face_triangles(face) else { return false };
        if tris.is_empty() {
            return false;
        }
        let mut visible = 0usize;
        for tri in &tris {
            let centre = (tri[0] + tri[1] + tri[2]) / 3.0;
            if self.whitebox_element_point_visible(r, mesh, xf, xf.apply(centre), &[face]) {
                visible += 1;
            }
        }
        visible * 2 >= tris.len()
    }

    fn whitebox_edge_paintable(&self, r: Ref, mesh: &Mesh, xf: &Xform, a: usize, b: usize) -> bool {
        let skip = mesh.faces_using_edge(a, b);
        let faces_camera = skip
            .iter()
            .any(|&f| Self::whitebox_face_faces_camera(mesh, xf, f, self.game.cam.pos));
        if !faces_camera {
            return false;
        }
        let (Ok(pa), Ok(pb)) = (mesh.vertex_position(a), mesh.vertex_position(b)) else { return false };
        let mut visible = 0usize;
        for t in [0.25_f32, 0.5, 0.75] {
            let p = xf.apply(pa.lerp(pb, t));
            if self.whitebox_element_point_visible(r, mesh, xf, p, &skip) {
                visible += 1;
            }
        }
        visible >= 2
    }

    fn whitebox_vertex_paintable(&self, r: Ref, mesh: &Mesh, xf: &Xform, v: usize) -> bool {
        let skip: Vec<usize> = (0..mesh.faces.len()).filter(|&f| mesh.faces[f].contains(&v)).collect();
        let faces_camera = skip
            .iter()
            .any(|&f| Self::whitebox_face_faces_camera(mesh, xf, f, self.game.cam.pos));
        if !faces_camera {
            return false;
        }
        match mesh.vertex_position(v) {
            Ok(p) => self.whitebox_element_point_visible(r, mesh, xf, xf.apply(p), &skip),
            Err(_) => false,
        }
    }

    /// Fills one face as a single seamless `egui::Mesh` (no anti-aliased seams
    /// along triangulation edges) and strokes its outline.
    fn paint_whitebox_face(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        mesh: &Mesh,
        xf: &Xform,
        face: usize,
        fill: Color32,
        stroke: Stroke,
    ) {
        let cam = &self.game.cam;
        if let Ok(tris) = mesh.face_triangles(face) {
            let mut mesh_fill = egui::Mesh::default();
            for tri in tris {
                let (Some(a), Some(b), Some(c)) = (
                    cam.project(rect, xf.apply(tri[0])),
                    cam.project(rect, xf.apply(tri[1])),
                    cam.project(rect, xf.apply(tri[2])),
                ) else {
                    continue;
                };
                let start = mesh_fill.vertices.len() as u32;
                mesh_fill.colored_vertex(a, fill);
                mesh_fill.colored_vertex(b, fill);
                mesh_fill.colored_vertex(c, fill);
                mesh_fill.add_triangle(start, start + 1, start + 2);
            }
            if !mesh_fill.is_empty() {
                painter.add(egui::Shape::mesh(mesh_fill));
            }
        }
        if let Some(ids) = mesh.faces.get(face) {
            let mut outline = Vec::with_capacity(ids.len());
            let mut complete = true;
            for &v in ids {
                match mesh.vertex_position(v).ok().and_then(|p| cam.project(rect, xf.apply(p))) {
                    Some(sp) => outline.push(sp),
                    None => {
                        complete = false;
                        break;
                    }
                }
            }
            if complete && outline.len() >= 2 {
                painter.add(egui::Shape::closed_line(outline, stroke));
            }
        }
    }

    /// ProBuilder-style element highlights for the whitebox being edited,
    /// plus the Poly Shape / placement preview when a creation tool is armed.
    /// Replaces the old numbered-dot debug overlay: selected elements are
    /// filled / stroked in selection blue, the hovered element in pale blue,
    /// painted far-to-near and only where they are actually visible.
    pub fn draw_whitebox_edit_overlay(&self, painter: &egui::Painter, rect: Rect, pointer: Option<Pos2>) {
        let clipped = painter.with_clip_rect(rect);
        if let Some(r) = self.whitebox_target() {
            if let (Ok(mesh), Some(xf)) = (whitebox::editing_mesh(&self.game.doc, r), self.whitebox_xform(r)) {
                let cam = &self.game.cam;
                let mode = self.whitebox.mode;
                let selection = &self.whitebox.selection;
                let hover = self.whitebox.hover;
                match mode {
                    ElementMode::Face => {
                        // Far faces first so a nearer selected face paints over
                        // a farther one.
                        let mut faces: Vec<(f32, usize)> = selection
                            .faces
                            .iter()
                            .copied()
                            .filter(|&f| f < mesh.faces.len())
                            .filter_map(|f| {
                                let c = xf.apply(mesh.face_centroid(f).ok()?);
                                Some(((c - cam.pos).length_squared(), f))
                            })
                            .collect();
                        faces.sort_by(|a, b| b.0.total_cmp(&a.0));
                        for (_, face) in faces {
                            if self.whitebox_face_paintable(r, &mesh, &xf, face) {
                                self.paint_whitebox_face(
                                    &clipped,
                                    rect,
                                    &mesh,
                                    &xf,
                                    face,
                                    FACE_SELECT_FILL,
                                    Stroke::new(1.6, SELECT_COLOR),
                                );
                            }
                        }
                        if let Some(Element::Face(face)) = hover {
                            if face < mesh.faces.len() && self.whitebox_face_paintable(r, &mesh, &xf, face) {
                                // A hovered face that is already selected keeps its
                                // blue fill and only picks up a pale outline, so it
                                // still reads as selected.
                                let (fill, stroke) = if selection.faces.contains(&face) {
                                    (Color32::from_rgba_premultiplied(0, 0, 0, 0), Stroke::new(1.8, HOVER_COLOR))
                                } else {
                                    (FACE_HOVER_FILL, Stroke::new(1.6, HOVER_COLOR))
                                };
                                self.paint_whitebox_face(&clipped, rect, &mesh, &xf, face, fill, stroke);
                            }
                        }
                    }
                    ElementMode::Edge => {
                        let paint_edge = |a: usize, b: usize, color: Color32, width: f32| {
                            let (Ok(pa), Ok(pb)) = (mesh.vertex_position(a), mesh.vertex_position(b)) else { return };
                            let (Some(sa), Some(sb)) = (cam.project(rect, xf.apply(pa)), cam.project(rect, xf.apply(pb))) else { return };
                            if width >= 2.8 {
                                clipped.line_segment([sa, sb], Stroke::new(4.6, Color32::from_black_alpha(110)));
                            }
                            clipped.line_segment([sa, sb], Stroke::new(width, color));
                        };
                        let mut edges: Vec<(f32, usize, usize)> = selection
                            .edges
                            .iter()
                            .copied()
                            .filter_map(|(a, b)| {
                                let (pa, pb) = (mesh.vertex_position(a).ok()?, mesh.vertex_position(b).ok()?);
                                let mid = xf.apply((pa + pb) * 0.5);
                                Some(((mid - cam.pos).length_squared(), a, b))
                            })
                            .collect();
                        edges.sort_by(|x, y| y.0.total_cmp(&x.0));
                        for (_, a, b) in edges {
                            if self.whitebox_edge_paintable(r, &mesh, &xf, a, b) {
                                paint_edge(a, b, SELECT_COLOR, 2.8);
                            }
                        }
                        if let Some(Element::Edge(a, b)) = hover {
                            if self.whitebox_edge_paintable(r, &mesh, &xf, a, b) {
                                if selection.edges.contains(&(a, b)) {
                                    // Selected + hovered: pale core over the blue stroke.
                                    paint_edge(a, b, HOVER_COLOR, 1.3);
                                } else {
                                    paint_edge(a, b, HOVER_COLOR, 2.8);
                                }
                            }
                        }
                    }
                    ElementMode::Vertex => {
                        let paint_vertex = |v: usize, color: Color32, radius: f32| {
                            let Ok(p) = mesh.vertex_position(v) else { return };
                            let Some(sp) = cam.project(rect, xf.apply(p)) else { return };
                            clipped.circle_filled(sp, radius + 1.6, Color32::from_black_alpha(150));
                            clipped.circle_filled(sp, radius, color);
                            clipped.circle_stroke(sp, radius, Stroke::new(1.4, Color32::WHITE));
                        };
                        for &v in &selection.vertices {
                            if v >= mesh.vertices.len() {
                                continue;
                            }
                            if self.whitebox_vertex_paintable(r, &mesh, &xf, v) {
                                paint_vertex(v, SELECT_COLOR, 4.6);
                            }
                        }
                        if let Some(Element::Vertex(v)) = hover {
                            if v < mesh.vertices.len() && self.whitebox_vertex_paintable(r, &mesh, &xf, v) {
                                if selection.vertices.contains(&v) {
                                    // Selected + hovered: pale halo around the blue dot.
                                    if let Ok(p) = mesh.vertex_position(v) {
                                        if let Some(sp) = cam.project(rect, xf.apply(p)) {
                                            clipped.circle_stroke(sp, 8.2, Stroke::new(1.8, HOVER_COLOR));
                                        }
                                    }
                                } else {
                                    paint_vertex(v, HOVER_COLOR, 5.4);
                                }
                            }
                        }
                    }
                }
            }
        }
        // Poly Shape footprint preview: placed corners, rubber band to the
        // pointer on the footprint plane, closing hint to the first corner.
        if self.whitebox.armed == Some(Armed::Poly) {
            let cam = &self.game.cam;
            let points: Vec<Vec3> = self.whitebox.poly_points.clone();
            let mut preview = points.clone();
            if let Some(p) = pointer.filter(|p| rect.contains(*p)) {
                if let Some(base_y) = self.whitebox.poly_base_y {
                    let ray = cam.ray(rect, p);
                    if ray.dir.y.abs() > 1e-5 {
                        let t = (base_y - ray.origin.y) / ray.dir.y;
                        if t > 0.0 {
                            let hit = ray.at(t);
                            preview.push(Vec3::new(
                                self.whitebox_snap_scalar(hit.x),
                                base_y,
                                self.whitebox_snap_scalar(hit.z),
                            ));
                        }
                    }
                } else if let Some((hit, _)) = self.whitebox_surface_point(rect, p) {
                    preview.push(Vec3::new(
                        self.whitebox_snap_scalar(hit.x),
                        self.whitebox_snap_scalar(hit.y),
                        self.whitebox_snap_scalar(hit.z),
                    ));
                }
            }
            let screen: Vec<Pos2> = preview
                .iter()
                .filter_map(|w| cam.project(rect, *w))
                .collect();
            for pair in screen.windows(2) {
                clipped.line_segment([pair[0], pair[1]], Stroke::new(2.0, SELECT_COLOR));
            }
            if screen.len() >= 3 {
                let first = screen[0];
                let last = *screen.last().unwrap();
                clipped.line_segment([last, first], Stroke::new(1.2, Color32::from_rgba_unmultiplied(72, 142, 255, 120)));
            }
            for (i, sp) in screen.iter().enumerate() {
                let is_first = i == 0;
                let radius = if is_first { 5.5 } else { 3.8 };
                clipped.circle_filled(*sp, radius + 1.5, Color32::from_black_alpha(150));
                clipped.circle_filled(*sp, radius, if is_first { HOVER_COLOR } else { SELECT_COLOR });
                clipped.circle_stroke(*sp, radius, Stroke::new(1.3, Color32::WHITE));
            }
            // Height guide: a vertical stalk from the first corner showing the
            // extrusion height that Enter will build.
            if let (Some(&first_world), Some(first_screen)) = (preview.first(), screen.first()) {
                let top = first_world + Vec3::new(0.0, self.whitebox.size[1], 0.0);
                if let Some(top_screen) = cam.project(rect, top) {
                    clipped.line_segment([*first_screen, top_screen], Stroke::new(1.4, Color32::from_rgba_unmultiplied(190, 220, 255, 170)));
                    clipped.circle_filled(top_screen, 3.0, HOVER_COLOR);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Tool;
    use glam::Vec3;

    fn whitebox_editor(pos: Vec3) -> (crate::app::RustudioApp, Ref, Rect) {
        let ctx = egui::Context::default();
        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false);
        let ed = &mut app.ed;
        ed.game.doc = rustudio_core::doc::Document::new_place();
        ed.game.scene = rustudio_render::scene::Scene::default();
        ed.game.cam = rustudio_render::camera::Camera::default();
        ed.game.cam.pos = pos + Vec3::new(0.0, 2.5, 14.0);
        ed.game.cam.yaw = 0.0;
        ed.game.cam.pitch = 12.0;
        ed.game.snap_move = false;
        ed.game.snap_rotate = false;
        ed.game.local_space = false;
        ed.tool = Tool::Move;
        let ws = ed.game.doc.workspace().unwrap();
        // new_place() ships a Baseplate and SpawnLocation; drop them so only
        // the whitebox is in the scene and occlusion tests are about the mesh.
        let blockers: Vec<Ref> = ed
            .game
            .doc
            .dom
            .get_by_ref(ws)
            .map(|i| {
                i.children()
                    .iter()
                    .copied()
                    .filter(|c| ed.game.doc.class_of(*c).is_some_and(|k| rustudio_core::doc::is_a(k.as_str(), "BasePart")))
                    .collect()
            })
            .unwrap_or_default();
        if !blockers.is_empty() {
            ed.game.doc.remove(&blockers);
        }
        let mesh = whitebox::cube(Vec3::splat(4.0));
        let builder = whitebox::builder(
            &mesh,
            Xform { pos, rot: Mat3::IDENTITY },
            "WB",
            [0.64, 0.64, 0.64],
        )
        .unwrap();
        let r = ed.game.doc.insert(ws, builder);
        ed.game.scene.sync(&mut ed.game.doc);
        ed.select(vec![r]);
        ed.whitebox_toggle_edit();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        (app, r, rect)
    }

    fn stored_mesh(ed: &Editor, r: Ref) -> Mesh {
        whitebox::editing_mesh(&ed.game.doc, r).unwrap()
    }

    #[test]
    fn face_picking_and_click_selection_with_modifiers() {
        let (mut app, r, rect) = whitebox_editor(Vec3::ZERO);
        let ed = &mut app.ed;
        assert!(ed.whitebox_target().is_some());
        // The +Z face (index 1) faces the camera straight on.
        let front = ed.game.cam.project(rect, Vec3::new(0.0, 0.0, 2.0)).unwrap();
        assert_eq!(ed.whitebox_pick(rect, front, r, ElementMode::Face), Some(Element::Face(1)));
        // The +Y face (index 2) is visible from above.
        let top = ed.game.cam.project(rect, Vec3::new(0.0, 2.0, 0.0)).unwrap();
        assert_eq!(ed.whitebox_pick(rect, top, r, ElementMode::Face), Some(Element::Face(2)));
        // The -Z face is culled from the back.
        assert_eq!(ed.whitebox_pick(rect, front, r, ElementMode::Face).map(|e| e == Element::Face(0)), Some(false));

        assert!(ed.whitebox_click_select(rect, front, false, false));
        assert_eq!(ed.whitebox.selection.count(ElementMode::Face), 1);
        assert!(ed.whitebox.selection.contains(Element::Face(1)));
        // Shift-click adds.
        assert!(ed.whitebox_click_select(rect, top, true, false));
        assert_eq!(ed.whitebox.selection.count(ElementMode::Face), 2);
        // Shift-click again toggles off.
        assert!(ed.whitebox_click_select(rect, top, true, false));
        assert_eq!(ed.whitebox.selection.count(ElementMode::Face), 1);
        // Plain click on another face replaces the selection.
        assert!(ed.whitebox_click_select(rect, top, false, false));
        assert_eq!(ed.whitebox.selection.count(ElementMode::Face), 1);
        assert!(ed.whitebox.selection.contains(Element::Face(2)));
        // Cmd/Ctrl-click removes.
        assert!(ed.whitebox_click_select(rect, top, false, true));
        assert_eq!(ed.whitebox.selection.count(ElementMode::Face), 0);
        // In Vertex mode, clicking the whitebox away from any vertex clears
        // the element selection but stays in edit mode; clicking sky leaves it.
        let corner = ed.game.cam.project(rect, Vec3::new(2.0, -2.0, 2.0)).unwrap();
        assert!(ed.whitebox_click_select(rect, corner, false, false));
        assert_eq!(ed.whitebox.selection.count(ElementMode::Face), 1);
        ed.whitebox_set_mode(ElementMode::Vertex);
        assert!(ed.whitebox_click_select(rect, corner, false, false));
        assert_eq!(ed.whitebox.selection.count(ElementMode::Vertex), 1);
        assert!(ed.whitebox_click_select(rect, front, false, false));
        assert!(ed.whitebox_target().is_some());
        assert_eq!(ed.whitebox.selection.count(ElementMode::Vertex), 0);
        assert!(!ed.whitebox_click_select(rect, Pos2::new(5.0, 5.0), false, false));
        assert!(ed.whitebox_target().is_none());
        assert!(!ed.whitebox.editing);
    }

    #[test]
    fn edge_and_vertex_picking_respects_mode_and_visibility() {
        let (mut app, r, rect) = whitebox_editor(Vec3::ZERO);
        let ed = &mut app.ed;
        ed.whitebox_set_mode(ElementMode::Edge);
        let hover = ed.whitebox_pick(rect, rect.center(), r, ElementMode::Edge);
        assert!(hover.is_none() || matches!(hover, Some(Element::Edge(_, _))));
        // Bottom-front edge (vertices 4 and 5 at y=-2, z=+2).
        let mid = ed.game.cam.project(rect, Vec3::new(0.0, -2.0, 2.0)).unwrap();
        let picked = ed.whitebox_pick(rect, mid, r, ElementMode::Edge);
        assert_eq!(picked, Some(Element::Edge(4, 5)));
        assert!(ed.whitebox_click_select(rect, mid, false, false));
        assert!(ed.whitebox.selection.contains(Element::Edge(4, 5)));
        // The hidden bottom-back edge at z=-2 is not pickable through the cube.
        let back = ed.game.cam.project(rect, Vec3::new(0.0, -2.0, -2.0)).unwrap();
        assert_ne!(ed.whitebox_pick(rect, back, r, ElementMode::Edge), Some(Element::Edge(0, 1)));

        ed.whitebox_set_mode(ElementMode::Vertex);
        let corner = ed.game.cam.project(rect, Vec3::new(2.0, -2.0, 2.0)).unwrap();
        let picked = ed.whitebox_pick(rect, corner + egui::vec2(2.0, 1.0), r, ElementMode::Vertex);
        assert_eq!(picked, Some(Element::Vertex(5)));
        assert!(ed.whitebox_click_select(rect, corner, false, false));
        assert!(ed.whitebox.selection.contains(Element::Vertex(5)));
        // A back corner behind the cube is not picked through it.
        let far = ed.game.cam.project(rect, Vec3::new(-2.0, -2.0, -2.0)).unwrap();
        let picked = ed.whitebox_pick(rect, far, r, ElementMode::Vertex);
        assert_ne!(picked, Some(Element::Vertex(0)));
        assert!(picked.is_none(), "back corner should be hidden: {picked:?}");
    }

    #[test]
    fn hover_tracks_pointer_and_clears_over_sky() {
        let (mut app, _r, rect) = whitebox_editor(Vec3::ZERO);
        let ed = &mut app.ed;
        let front = ed.game.cam.project(rect, Vec3::new(0.0, 0.0, 2.0)).unwrap();
        ed.update_whitebox_hover(rect, Some(front));
        assert_eq!(ed.whitebox.hover, Some(Element::Face(1)));
        ed.update_whitebox_hover(rect, Some(Pos2::new(5.0, 5.0)));
        assert_eq!(ed.whitebox.hover, None);
        // No hover while a gizmo drag is active or the pointer is None.
        ed.update_whitebox_hover(rect, Some(front));
        ed.update_whitebox_hover(rect, None);
        assert_eq!(ed.whitebox.hover, None);
    }

    #[test]
    fn extrude_inset_subdivide_merge_flip_delete_actions() {
        let (mut app, r, rect) = whitebox_editor(Vec3::ZERO);
        let ed = &mut app.ed;
        let _ = rect;
        // Face mode, nothing selected: actions refuse and keep the mesh.
        ed.whitebox.distance = 1.0;
        assert!(!ed.whitebox_run_action(WhiteboxAction::Extrude));
        assert!(ed.whitebox.status.contains("Select at least one face"));
        assert_eq!(stored_mesh(ed, r).faces.len(), 6);

        ed.whitebox.selection.faces.insert(1);
        ed.whitebox.distance = 1.0;
        assert!(ed.whitebox_run_action(WhiteboxAction::Extrude));
        let mesh = stored_mesh(ed, r);
        assert_eq!(mesh.faces.len(), 10);
        assert_eq!(mesh.vertices.len(), 12);
        // The extruded cap stays selected at index 1 and sits 1 stud further out.
        assert!(ed.whitebox.selection.contains(Element::Face(1)));
        // bake_edit recentres the union on its bounds, so the 5-stud-deep
        // solid spans z = -2.5 .. 2.5 and the cap sits at 2.5.
        assert!((mesh.face_centroid(1).unwrap().z - 2.5).abs() < 1e-4);
        assert!(((mesh.bounds_of().unwrap().1.z - mesh.bounds_of().unwrap().0.z) - 5.0).abs() < 1e-4);
        assert!(ed.whitebox_action_enabled(WhiteboxAction::Inset));

        // Undo brings back the 6-face cube as one step.
        ed.undo();
        let mesh = stored_mesh(ed, r);
        assert_eq!(mesh.faces.len(), 6);
        ed.whitebox.selection.faces.clear();
        ed.whitebox.selection.faces.insert(1);

        // Inset by distance, then subdivide, merge, flip and delete.
        ed.whitebox.inset = 0.5;
        ed.whitebox.inset_percent = false;
        assert!(ed.whitebox_run_action(WhiteboxAction::Inset));
        let mesh = stored_mesh(ed, r);
        assert_eq!(mesh.faces.len(), 10);
        assert_eq!(mesh.faces[1].len(), 4);
        for &v in &mesh.faces[1] {
            let p = mesh.vertex_position(v).unwrap();
            assert!((p.x.abs() - 1.5).abs() < 1e-4);
            assert!((p.y.abs() - 1.5).abs() < 1e-4);
        }
        // Subdivide the inset face once: 4 quads replace it and are selected.
        ed.whitebox.subdivide_steps = 1;
        assert!(ed.whitebox_run_action(WhiteboxAction::Subdivide));
        assert_eq!(stored_mesh(ed, r).faces.len(), 13);
        assert_eq!(ed.whitebox.selection.count(ElementMode::Face), 4);
        // Merge them back into the single inset face.
        assert!(ed.whitebox_run_action(WhiteboxAction::MergeFaces));
        let mesh = stored_mesh(ed, r);
        assert_eq!(mesh.faces.len(), 10);
        assert_eq!(ed.whitebox.selection.faces.len(), 1);
        let merged = *ed.whitebox.selection.faces.iter().next().unwrap();
        // Flip reverses the normal of the selected face.
        let before = mesh.face_normal(merged).unwrap();
        assert!(ed.whitebox_run_action(WhiteboxAction::FlipNormals));
        let after = stored_mesh(ed, r).face_normal(merged).unwrap();
        assert!((before + after).length() < 1e-4);
        // Delete removes the selected face and clears the selection.
        assert!(ed.whitebox_run_action(WhiteboxAction::DeleteFaces));
        let mesh = stored_mesh(ed, r);
        assert_eq!(mesh.faces.len(), 9);
        assert_eq!(ed.whitebox.selection.count(ElementMode::Face), 0);
        // Weld is always available and leaves a clean mesh alone.
        assert!(ed.whitebox_run_action(WhiteboxAction::WeldVertices));
        assert!(ed.whitebox.status.contains("No vertices"));
    }

    #[test]
    fn edge_and_vertex_mode_actions_delete_touching_faces() {
        let (mut app, r, _rect) = whitebox_editor(Vec3::ZERO);
        let ed = &mut app.ed;
        ed.whitebox_set_mode(ElementMode::Edge);
        ed.whitebox.selection.edges.insert((4, 5));
        assert!(!ed.whitebox_action_enabled(WhiteboxAction::Extrude));
        assert!(ed.whitebox_run_action(WhiteboxAction::Subdivide));
        // Faces 1 (+Z) and 3 (-Y) touch the edge and were subdivided into 8.
        assert_eq!(stored_mesh(ed, r).faces.len(), 6 - 2 + 8);
        assert_eq!(ed.whitebox.mode, ElementMode::Face);
        assert_eq!(ed.whitebox.selection.count(ElementMode::Face), 8);
        ed.undo();
        ed.whitebox.mode = ElementMode::Vertex;
        ed.whitebox.selection.clear();
        ed.whitebox.selection.vertices.insert(5);
        // Vertex 5 belongs to faces +Z, +X and -Y.
        ed.whitebox_run_action(WhiteboxAction::DeleteFaces);
        assert_eq!(stored_mesh(ed, r).faces.len(), 3);
        assert_eq!(ed.whitebox.selection.count(ElementMode::Face), 0);
    }

    #[test]
    fn grow_and_shrink_selection_in_all_modes() {
        let (mut app, _r, _rect) = whitebox_editor(Vec3::ZERO);
        let ed = &mut app.ed;
        // Faces: one face grows to itself plus its four neighbours.
        ed.whitebox.selection.faces.insert(1);
        assert!(ed.whitebox_run_action(WhiteboxAction::GrowSelection));
        assert_eq!(ed.whitebox.selection.faces.len(), 5);
        assert!(ed.whitebox_run_action(WhiteboxAction::ShrinkSelection));
        assert_eq!(ed.whitebox.selection.faces, [1].into_iter().collect());
        assert!(ed.whitebox_run_action(WhiteboxAction::SelectAll));
        assert_eq!(ed.whitebox.selection.faces.len(), 6);
        assert!(!ed.whitebox_action_enabled(WhiteboxAction::ShrinkSelection) || ed.whitebox_run_action(WhiteboxAction::ShrinkSelection) == false);
        assert!(ed.whitebox_run_action(WhiteboxAction::ClearSelection));
        assert_eq!(ed.whitebox.selection.count(ElementMode::Face), 0);

        // Edges: grow adds every edge sharing a vertex, shrink removes boundaries.
        ed.whitebox_set_mode(ElementMode::Edge);
        ed.whitebox.selection.edges.insert((4, 5));
        assert!(ed.whitebox_run_action(WhiteboxAction::GrowSelection));
        // Endpoint 4 has 3 edges, endpoint 5 has 3; one is shared → 5 edges.
        assert_eq!(ed.whitebox.selection.edges.len(), 5);
        assert!(ed.whitebox_run_action(WhiteboxAction::ShrinkSelection));
        assert_eq!(ed.whitebox.selection.edges.len(), 1);
        assert!(ed.whitebox.selection.edges.contains(&(4, 5)));

        // Vertices: grow adds the three neighbours of a cube corner.
        ed.whitebox_set_mode(ElementMode::Vertex);
        ed.whitebox.selection.vertices.insert(0);
        assert!(ed.whitebox_run_action(WhiteboxAction::GrowSelection));
        assert_eq!(ed.whitebox.selection.vertices.len(), 4);
        assert!(ed.whitebox_run_action(WhiteboxAction::ShrinkSelection));
        assert_eq!(ed.whitebox.selection.vertices.len(), 1);
        assert!(ed.whitebox.selection.vertices.contains(&0));
    }

    #[test]
    fn gizmo_frame_sits_on_selected_elements() {
        let (mut app, r, _rect) = whitebox_editor(Vec3::new(4.0, 2.0, 0.0));
        let ed = &mut app.ed;
        // No element selected: normal part gizmo at the part's CFrame.
        let (origin, axes, _) = ed.gizmo_frame().unwrap();
        assert!((origin - Vec3::new(4.0, 2.0, 0.0)).length() < 1e-3);
        assert_eq!(axes, Mat3::IDENTITY);
        // +Z face centre in world space.
        ed.whitebox.selection.faces.insert(1);
        let (origin, axes, half) = ed.gizmo_frame().unwrap();
        assert!((origin - Vec3::new(4.0, 2.0, 2.0)).length() < 1e-3, "{origin:?}");
        assert_eq!(axes, Mat3::IDENTITY);
        assert!((half - Vec3::new(2.0, 2.0, 0.0)).length() < 1e-3);
        // Local space turns the gizmo with the part.
        ed.game.local_space = true;
        let turned = Xform {
            pos: Vec3::new(4.0, 2.0, 0.0),
            rot: Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2),
        };
        ed.game.doc.set_props(
            "rotate",
            vec![(r, rbx_dom_weak::ustr("CFrame"), Variant::CFrame(turned.to_cframe()))],
            None,
        );
        let (_, axes, _) = ed.gizmo_frame().unwrap();
        assert!((axes * Vec3::X - Vec3::NEG_Z).length() < 1e-3, "axis turned: {:?}", axes);
    }

    #[test]
    fn move_gizmo_drag_moves_only_selected_face_vertices_as_one_undo_step() {
        let (mut app, r, rect) = whitebox_editor(Vec3::ZERO);
        let ed = &mut app.ed;
        ed.tool = Tool::Move;
        ed.whitebox.selection.faces.insert(1);
        let (origin, axes, _) = ed.gizmo_frame().unwrap();
        let start_ptr = ed.game.cam.project(rect, origin).unwrap();
        let handle = Handle { tool: Tool::Move, axis: 1, sign: 1.0 };
        assert!(ed.start_whitebox_drag(rect, handle, start_ptr, None));
        // Drag up by exactly one stud in world space.
        let end_ptr = ed.game.cam.project(rect, origin + Vec3::Y).unwrap();
        // Several updates in one drag (as a real mouse sends) must not drift
        // the union: every live bake starts from the CFrame at drag start.
        ed.update_whitebox_drag(rect, end_ptr, false, false, true);
        let first_cframe = match ed.game.doc.prop(r, "CFrame") { Some(Variant::CFrame(cf)) => cf, _ => panic!("no CFrame") };
        for _ in 0..4 {
            ed.update_whitebox_drag(rect, end_ptr, false, false, true);
        }
        let last_cframe = match ed.game.doc.prop(r, "CFrame") { Some(Variant::CFrame(cf)) => cf, _ => panic!("no CFrame") };
        assert!((first_cframe.position.x - last_cframe.position.x).abs() < 1e-4 && (first_cframe.position.y - last_cframe.position.y).abs() < 1e-4, "CFrame drifted: {:?} -> {:?}", first_cframe.position, last_cframe.position);
        let drag_amount = ed.whitebox_drag.as_ref().unwrap().amount;
        assert!((drag_amount - 1.0).abs() < 0.08, "amount {drag_amount}");
        ed.finish_whitebox_drag();
        let final_cframe = match ed.game.doc.prop(r, "CFrame") { Some(Variant::CFrame(cf)) => cf, _ => panic!("no CFrame") };
        assert!(final_cframe.position.x.abs() < 1e-3, "union stays near its original x: {:?}", final_cframe.position);
        assert!(ed.whitebox_drag.is_none());
        // The baked render/collision mesh was rewritten too.
        let Some(Variant::SharedString(blob)) = ed.game.doc.prop(r, "MeshData2") else { panic!("missing MeshData2") };
        let parsed = rustudio_core::mesh::parse(blob.data()).unwrap();
        assert_eq!(parsed.positions.len(), 36);
        assert!((parsed.max.x - 2.0).abs() < 1e-3 && (parsed.min.x + 2.0).abs() < 1e-3, "{:?} {:?}", parsed.min, parsed.max);
        assert!((parsed.max.y - 2.5).abs() < 0.12 && (parsed.min.y + 2.5).abs() < 0.12, "{:?} {:?}", parsed.min, parsed.max);
        let mesh = stored_mesh(ed, r);
        // Only the four vertices of the front face moved: z stayed on the
        // front plane (2.0) and they rose 1 stud (from -2..2 to -1..3).
        // bake_edit recentres on bounds (now -2..3, centre 0.5), so the front
        // corners sit at -1.5 and 2.5 and the back face at z = -2.0.
        let mut front_min_y = f32::MAX;
        let mut front_max_y = f32::MIN;
        for &v in &mesh.faces[1] {
            let p = mesh.vertex_position(v).unwrap();
            assert!((p.z - 2.0).abs() < 1e-3, "{p:?}");
            front_min_y = front_min_y.min(p.y);
            front_max_y = front_max_y.max(p.y);
        }
        assert!((front_min_y + 1.5).abs() < 0.12 && (front_max_y - 2.5).abs() < 0.12, "{front_min_y}..{front_max_y}");
        for &v in &mesh.faces[0] {
            let p = mesh.vertex_position(v).unwrap();
            assert!((p.z + 2.0).abs() < 1e-3);
        }
        // Undo restores the original cube in one step.
        ed.undo();
        let mesh = stored_mesh(ed, r);
        assert!((mesh.face_centroid(1).unwrap().z - 2.0).abs() < 1e-4);
        for p in &mesh.vertices {
            assert!((Vec3::from(*p).abs() - Vec3::splat(2.0)).length() < 1e-3);
        }
        assert!(ed.whitebox.selection.contains(Element::Face(1)));
    }

    #[test]
    fn rotate_and_scale_gizmo_drags_transform_selected_elements() {
        let (mut app, r, rect) = whitebox_editor(Vec3::ZERO);
        let ed = &mut app.ed;
        ed.whitebox.selection.faces.insert(1);

        // Rotate the front face 90 degrees clockwise on screen about +Y: the
        // square at z = 2 swings edge-on, reaching from z = 0 to z = 4 on x = 0.
        ed.tool = Tool::Rotate;
        let (origin, _, _) = ed.gizmo_frame().unwrap();
        let center = ed.game.cam.project(rect, origin).unwrap();
        let p0 = center + egui::vec2(60.0, 0.0);
        let handle = Handle { tool: Tool::Rotate, axis: 1, sign: 1.0 };
        assert!(ed.start_whitebox_drag(rect, handle, p0, None));
        let p1 = center + egui::vec2(0.0, 60.0);
        ed.update_whitebox_drag(rect, p1, false, false, true);
        let turned = ed.whitebox_drag.as_ref().unwrap().amount;
        assert!((turned.abs() - 90.0).abs() < 1.5, "turned {turned}");
        ed.finish_whitebox_drag();
        let mesh = stored_mesh(ed, r);
        let mut min_z = f32::MAX;
        let mut max_z = f32::MIN;
        for &v in &mesh.faces[1] {
            let p = mesh.vertex_position(v).unwrap();
            assert!(p.x.abs() < 0.1, "edge-on after the quarter turn: {p:?}");
            min_z = min_z.min(p.z);
            max_z = max_z.max(p.z);
        }
        // The swung face spans z = 0..4 before baking; recentring the -2..4
        // bounds to -3..3 leaves the face at -1..3.
        assert!((max_z - 3.0).abs() < 0.1 && (min_z + 1.0).abs() < 0.1, "z range {min_z}..{max_z}");
        ed.undo();

        // Scale the front face by dragging its +X handle 1 stud outward: the
        // face is 4 wide around the pivot, so it grows 2 -> 3 on that side.
        ed.tool = Tool::Scale;
        let handle = Handle { tool: Tool::Scale, axis: 0, sign: 1.0 };
        let start_ptr = ed.game.cam.project(rect, origin + Vec3::X * 2.0).unwrap();
        let end_ptr = ed.game.cam.project(rect, origin + Vec3::X * 3.0).unwrap();
        assert!(ed.start_whitebox_drag(rect, handle, start_ptr, None));
        ed.update_whitebox_drag(rect, end_ptr, false, false, true);
        let amount = ed.whitebox_drag.as_ref().unwrap().amount;
        assert!((amount - 1.0).abs() < 0.12, "scale amount {amount}");
        ed.finish_whitebox_drag();
        let mesh = stored_mesh(ed, r);
        let mut min_x = f32::MAX;
        let mut max_x = f32::MIN;
        for &v in &mesh.faces[1] {
            let p = mesh.vertex_position(v).unwrap();
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            // z of the scaled face is still the plane z = 2.
            assert!((p.z - 2.0).abs() < 1e-3);
        }
        // Was 4 studs wide (-2..2); the +X side grew by the dragged stud.
        assert!(((max_x - min_x) - 5.0).abs() < 0.25, "x range {min_x}..{max_x}");
    }

    #[test]
    fn placing_a_shape_snaps_a_cube_onto_the_surface_and_enters_edit_mode() {
        let (mut app, _r, rect) = whitebox_editor(Vec3::ZERO);
        let ed = &mut app.ed;
        // Aim at the top face of the existing cube.
        let top = ed.game.cam.project(rect, Vec3::new(0.0, 2.0, 0.0)).unwrap();
        ed.whitebox.shape = 0; // Cube
        ed.whitebox.size = [2.0, 2.0, 2.0];
        ed.whitebox_arm_shape();
        assert_eq!(ed.whitebox.armed, Some(Armed::Shape));
        assert!(ed.whitebox_place_shape(rect, top));
        assert_eq!(ed.whitebox.armed, Some(Armed::Shape), "stays armed for more shapes");
        let placed = ed.game.doc.selection[0];
        assert!(whitebox::is_whitebox(&ed.game.doc, placed));
        let mesh = whitebox::editing_mesh(&ed.game.doc, placed).unwrap();
        assert_eq!(mesh.faces.len(), 6);
        assert!((mesh.bounds_of().unwrap().1 - mesh.bounds_of().unwrap().0 - Vec3::splat(2.0)).length() < 1e-3);
        // Its bottom sits on the original top face: world y in [2, 4].
        let xf = ed.whitebox_xform(placed).unwrap();
        let (lo, hi) = mesh.bounds_of().unwrap();
        let world_lo = xf.apply(lo);
        let world_hi = xf.apply(hi);
        assert!((world_lo.y - 2.0).abs() < 1e-3, "{world_lo:?}");
        assert!((world_hi.y - 4.0).abs() < 1e-3, "{world_hi:?}");
        ed.whitebox_cancel_armed();
        assert_eq!(ed.whitebox.armed, None);
    }

    #[test]
    fn poly_shape_click_sequence_builds_an_extruded_prism() {
        let (mut app, _r, rect) = whitebox_editor(Vec3::ZERO);
        let ed = &mut app.ed;
        // Look down more steeply at the ground plane so all clicks hit it.
        ed.game.cam.pos = Vec3::new(-7.0, 24.0, 14.0);
        ed.game.cam.pitch = 55.0;
        ed.game.scene.sync(&mut ed.game.doc);
        ed.whitebox.size = [4.0, 3.0, 4.0];
        ed.whitebox_start_poly();
        assert_eq!(ed.whitebox.armed, Some(Armed::Poly));
        let corners = [
            Vec3::new(-10.0, 0.0, -2.0),
            Vec3::new(-4.0, 0.0, -2.0),
            Vec3::new(-4.0, 0.0, 2.0),
            Vec3::new(-10.0, 0.0, 2.0),
        ];
        for c in corners {
            let p = ed.game.cam.project(rect, c).unwrap();
            assert!(ed.whitebox_poly_click(rect, p));
        }
        ed.whitebox_finish_poly();
        assert_eq!(ed.whitebox.armed, None);
        assert!(ed.whitebox.editing, "poly shape drops into edit mode on the new prism");
        let r = ed.whitebox_target().expect("new prism selected for editing");
        let mesh = whitebox::editing_mesh(&ed.game.doc, r).unwrap();
        assert_eq!(mesh.faces.len(), 6, "prism: 2 caps + 4 sides");
        let (lo, hi) = mesh.bounds_of().unwrap();
        assert!(((hi.x - lo.x) - 6.0).abs() < 1e-3);
        assert!(((hi.y - lo.y) - 3.0).abs() < 1e-3);
        assert!(((hi.z - lo.z) - 4.0).abs() < 1e-3);
    }

    #[test]
    fn deleting_with_no_selection_leaves_object_delete_alone() {
        let (mut app, _r, _rect) = whitebox_editor(Vec3::ZERO);
        let ed = &mut app.ed;
        assert!(!ed.whitebox_delete_shortcut());
        ed.whitebox.selection.faces.insert(0);
        assert!(ed.whitebox_delete_shortcut());
        assert_eq!(stored_mesh(ed, _r).faces.len(), 5);
    }
}
