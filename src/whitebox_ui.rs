//! Whitebox dock panel and the floating in-viewport toolbar: ProBuilder-style
//! shape library, element modes and contextual mesh actions. The session state
//! lives here; picking, highlights, drags and actions live in
//! `whitebox_edit.rs` and the mesh operations in `whitebox.rs`.

use egui::{Pos2, Rect, RichText, Stroke};
use glam::Vec3;
use rbx_dom_weak::types::Ref;
use rustudio_engine::theme;

use crate::app::Editor;
use crate::whitebox::{BooleanOp, Mesh, ShapeOptions};
use crate::whitebox_edit::{Armed, Element, ElementMode, ElementSelection};

pub struct ShapeDef {
    pub id: &'static str,
    pub label: &'static str,
    pub tip: &'static str,
}

/// Shapes in the New Shape grid, in menu order.
pub const SHAPES: &[ShapeDef] = &[
    ShapeDef { id: "box", label: "Cube", tip: "Box block" },
    ShapeDef { id: "stairs", label: "Stairs", tip: "Steps rising from front to back (Steps)" },
    ShapeDef { id: "wedge", label: "Ramp", tip: "Wedge ramp rising from front to back" },
    ShapeDef { id: "prism", label: "Prism", tip: "Custom footprint prism — draw it with Poly Shape" },
    ShapeDef { id: "cylinder", label: "Cylinder", tip: "Cylinder around the Y axis (Sides)" },
    ShapeDef { id: "cone", label: "Cone", tip: "Cone pointing up (Sides)" },
    ShapeDef { id: "sphere", label: "Sphere", tip: "Sphere (Sides × Rings)" },
    ShapeDef { id: "torus", label: "Torus", tip: "Torus in the XZ plane; Y is the tube thickness (Sides × Rings)" },
    ShapeDef { id: "pipe", label: "Pipe", tip: "Hollow pipe along Y (Sides, Wall)" },
    ShapeDef { id: "arch", label: "Arch", tip: "Semicircular arch on the ground (Sides, Wall)" },
    ShapeDef { id: "plane", label: "Plane", tip: "Flat grid floor facing up (Subdivisions)" },
];

pub struct WhiteboxPanel {
    // ---- edit session
    pub editing: bool,
    pub target: Option<Ref>,
    pub mode: ElementMode,
    pub selection: ElementSelection,
    pub hover: Option<Element>,
    pub seen_journal: u64,

    // ---- creation
    /// Index into [`SHAPES`].
    pub shape: usize,
    pub armed: Option<Armed>,
    pub poly_points: Vec<Vec3>,
    pub poly_base_y: Option<f32>,
    pub poly_last_click: Option<(rustudio_core::time::Instant, Pos2)>,

    // ---- shape parameters
    pub size: [f32; 3],
    sides: usize,
    rings: usize,
    steps: usize,
    wall: f32,
    points: String,

    // ---- action parameters
    pub distance: f32,
    pub inset: f32,
    pub inset_percent: bool,
    pub subdivide_steps: usize,
    cutter_size: [f32; 3],
    cutter_offset: [f32; 3],
    boolean_op: usize,

    pub status: String,
}

impl Default for WhiteboxPanel {
    fn default() -> Self {
        Self {
            editing: false,
            target: None,
            mode: ElementMode::Face,
            selection: ElementSelection::default(),
            hover: None,
            seen_journal: 0,
            shape: 0,
            armed: None,
            poly_points: Vec::new(),
            poly_base_y: None,
            poly_last_click: None,
            size: [4.0, 4.0, 4.0],
            sides: 16,
            rings: 8,
            steps: 4,
            wall: 0.0,
            points: "-2,-2; 2,-2; 2,2; -2,2".into(),
            distance: 1.0,
            inset: 0.5,
            inset_percent: false,
            subdivide_steps: 1,
            cutter_size: [2.0, 4.0, 2.0],
            cutter_offset: [0.0, 0.0, 0.0],
            boolean_op: 0,
            status: String::new(),
        }
    }
}

impl WhiteboxPanel {
    pub fn shape_def(&self) -> &'static ShapeDef {
        &SHAPES[self.shape.min(SHAPES.len() - 1)]
    }

    pub fn parse_points(&self) -> Result<Vec<[f32; 2]>, String> {
        let text = self.points.trim();
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for pair in text.split(';') {
            let pair = pair.trim();
            if pair.is_empty() {
                continue;
            }
            let xy: Vec<&str> = pair.split(',').map(str::trim).collect();
            if xy.len() != 2 {
                return Err("Footprint points are x,z pairs separated by semicolons".into());
            }
            let x = xy[0].parse::<f32>().map_err(|_| "Footprint points must be numbers".to_string())?;
            let z = xy[1].parse::<f32>().map_err(|_| "Footprint points must be numbers".to_string())?;
            if !x.is_finite() || !z.is_finite() {
                return Err("Footprint points must be finite numbers".into());
            }
            out.push([x, z]);
        }
        Ok(out)
    }

    pub fn shape_options(&self) -> Result<ShapeOptions, String> {
        Ok(ShapeOptions {
            sides: self.sides,
            rings: self.rings,
            steps: self.steps,
            wall: self.wall,
            // Only prism footprints use the panel's text field; other shapes
            // ignore it so a half-typed footprint never blocks them.
            points: if self.shape_def().id == "prism" {
                self.parse_points()?
            } else {
                Vec::new()
            },
        })
    }
}

fn vec3_row(ui: &mut egui::Ui, label: &str, v: &mut [f32; 3], speed: f64) {
    ui.horizontal(|ui| {
        ui.label(label);
        for (axis, x) in ["X", "Y", "Z"].into_iter().zip(v.iter_mut()) {
            ui.label(RichText::new(axis).small().color(theme::text_dim()));
            ui.add(egui::DragValue::new(x).speed(speed).max_decimals(3));
        }
    });
}

/// A small enabled-aware action button that pushes its action id when clicked.
fn action_button(ui: &mut egui::Ui, label: &str, enabled: bool, tip: &str, id: &'static str, out: &mut Vec<&'static str>) {
    let resp = ui.add_enabled(enabled, egui::Button::new(label));
    if resp.on_hover_text(tip).clicked() {
        out.push(id);
    }
}

fn mode_button(ui: &mut egui::Ui, state: &WhiteboxPanel, mode: ElementMode, id: &'static str, out: &mut Vec<&'static str>) {
    let label = format!("{} {}", mode.label(), mode.key());
    let tip = format!("{} select mode ({})", mode.label(), mode.key());
    let resp = ui.add(egui::Button::new(label).selected(state.mode == mode && state.editing));
    if resp.on_hover_text(tip).clicked() {
        out.push(id);
    }
}

impl Editor {
    pub fn whitebox_panel_ui(&mut self, ui: &mut egui::Ui) {
        self.whitebox_sync_session();
        let mut actions: Vec<&'static str> = Vec::new();

        let target = self.whitebox_target();
        let target_path = target.map(|r| crate::mcp::tree::path(&self.game.doc, r));
        let mesh_info: Option<Mesh> = target.and_then(|r| crate::whitebox::editing_mesh(&self.game.doc, r).ok());
        let face_count = mesh_info.as_ref().map(|m| m.faces.len()).unwrap_or(0);
        let vertex_count = mesh_info.as_ref().map(|m| m.vertices.len()).unwrap_or(0);
        let edge_count = mesh_info.as_ref().map(|m| m.edges().len()).unwrap_or(0);
        let editing = self.whitebox.editing && target.is_some();

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let state = &mut self.whitebox;
            ui.add_space(4.0);

            // ---- edit mode header
            ui.horizontal(|ui| {
                let label = if editing { "Exit edit mode" } else { "Edit mode" };
                let resp = ui.add(egui::Button::new(RichText::new(label).strong()).selected(editing));
                if resp.on_hover_text("Toggle whitebox element editing (H)").clicked() {
                    actions.push("whitebox_toggle");
                }
                match &target_path {
                    Some(path) => {
                        let name = path.rsplit('.').next().unwrap_or(path);
                        ui.label(RichText::new(name).color(theme::text_dim())).on_hover_text(path);
                    }
                    None => {
                        ui.label(RichText::new("No whitebox selected").color(theme::text_dim()));
                    }
                }
            });

            if !editing {
                ui.label(
                    RichText::new("Select a whitebox mesh and press Edit mode (H), or place a new shape below.")
                        .small()
                        .color(theme::text_dim()),
                );
            } else {
                // ---- element mode
                ui.add_space(2.0);
                ui.label(RichText::new("ELEMENT MODE").small().strong().color(theme::text_dim()));
                ui.horizontal(|ui| {
                    mode_button(ui, state, ElementMode::Vertex, "whitebox_vertex", &mut actions);
                    mode_button(ui, state, ElementMode::Edge, "whitebox_edge", &mut actions);
                    mode_button(ui, state, ElementMode::Face, "whitebox_face", &mut actions);
                });
                ui.label(
                    RichText::new("Click to select · Shift adds · ⌘ removes · drag the gizmo to transform")
                        .small()
                        .color(theme::text_dim()),
                );

                // ---- contextual actions
                ui.add_space(4.0);
                ui.label(RichText::new("ACTIONS").small().strong().color(theme::text_dim()));
                let mode = state.mode;
                let faces = state.selection.faces.len();
                let count = state.selection.count(mode);
                let all_count = match mode {
                    ElementMode::Face => face_count,
                    ElementMode::Edge => edge_count,
                    ElementMode::Vertex => vertex_count,
                };
                let can_extrude = mode == ElementMode::Face && faces > 0;
                let can_inset = mode == ElementMode::Face && faces > 0;
                let can_merge = mode == ElementMode::Face && faces >= 2;
                let can_flip = count > 0;
                let can_subdivide = count > 0;
                let can_delete = count > 0 && !(mode == ElementMode::Face && faces >= face_count);
                let can_grow = count > 0;
                let can_shrink = count > 0;
                let can_select_all = count < all_count;

                ui.horizontal_wrapped(|ui| {
                    match mode {
                        ElementMode::Face => {
                            action_button(ui, "Extrude", can_extrude, "Extrude the selected faces along their normals by the distance below", "whitebox_extrude", &mut actions);
                            action_button(ui, "Inset", can_inset, "Inset the selected faces by the amount below", "whitebox_inset", &mut actions);
                            action_button(ui, "Subdivide", can_subdivide, "Split each selected face into a grid of quads", "whitebox_subdivide", &mut actions);
                        }
                        ElementMode::Edge => {
                            action_button(ui, "Subdivide", can_subdivide, "Subdivide every face that uses the selected edges", "whitebox_subdivide", &mut actions);
                            action_button(ui, "Delete", can_delete, "Delete the faces that use the selected edges (Del)", "whitebox_delete_faces", &mut actions);
                        }
                        ElementMode::Vertex => {
                            action_button(ui, "Weld", true, "Merge vertices closer than 0.001 studs", "whitebox_weld", &mut actions);
                            action_button(ui, "Delete", can_delete, "Delete the faces that use the selected vertices (Del)", "whitebox_delete_faces", &mut actions);
                        }
                    }
                    if mode != ElementMode::Vertex {
                        action_button(ui, "Flip", can_flip, "Reverse the winding (normals) of the selected faces", "whitebox_flip", &mut actions);
                    }
                    if mode == ElementMode::Face {
                        action_button(ui, "Merge", can_merge, "Merge selected connected coplanar faces into one polygon", "whitebox_merge", &mut actions);
                        action_button(ui, "Delete", can_delete, "Delete the selected faces (Del)", "whitebox_delete_faces", &mut actions);
                    }
                    ui.separator();
                    action_button(ui, "Grow", can_grow, "Add the elements that touch the current selection", "whitebox_grow", &mut actions);
                    action_button(ui, "Shrink", can_shrink, "Remove the elements on the selection's boundary", "whitebox_shrink", &mut actions);
                    action_button(ui, "Select all", can_select_all, "Select every element in this mode", "whitebox_select_all", &mut actions);
                    action_button(ui, "Clear", count > 0, "Clear the element selection (Esc)", "whitebox_clear_selection", &mut actions);
                });

                // ---- numeric settings
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("Extrude");
                    ui.add(egui::DragValue::new(&mut state.distance).speed(0.1).max_decimals(3)).on_hover_text("Extrude distance in studs (negative pushes inward)");
                    ui.label(RichText::new("studs").small().color(theme::text_dim()));
                });
                ui.horizontal(|ui| {
                    ui.label("Inset");
                    let range = if state.inset_percent { 2.0..=90.0 } else { 0.01..=1000.0 };
                    ui.add(egui::DragValue::new(&mut state.inset).speed(0.05).range(range).max_decimals(3));
                    let toggle = ui.add(egui::Button::new("%").selected(state.inset_percent));
                    if toggle.on_hover_text("Inset by percentage of each face instead of studs").clicked() {
                        state.inset_percent = !state.inset_percent;
                        state.inset = if state.inset_percent { 20.0 } else { 0.5 };
                    }
                    ui.label(RichText::new(if state.inset_percent { "of each face" } else { "studs from each edge" }).small().color(theme::text_dim()));
                });
                ui.horizontal(|ui| {
                    ui.label("Subdivide");
                    ui.add(egui::DragValue::new(&mut state.subdivide_steps).range(1..=6));
                    ui.label(RichText::new("steps").small().color(theme::text_dim()));
                });

                // ---- selection readout
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "Selected: {count} {} · mesh: {vertex_count} vertices, {edge_count} edges, {face_count} faces",
                        mode.label().to_lowercase()
                    ))
                    .small()
                    .color(theme::text_dim()),
                );
            }

            // ---- new shape
            ui.add_space(8.0);
            ui.separator();
            ui.label(RichText::new("NEW SHAPE").small().strong().color(theme::text_dim()));
            egui::Grid::new("whitebox_shapes").num_columns(3).spacing([4.0, 4.0]).show(ui, |ui| {
                for (i, def) in SHAPES.iter().enumerate() {
                    if i > 0 && i % 3 == 0 {
                        ui.end_row();
                    }
                    let resp = ui.add(egui::Button::new(def.label).selected(state.shape == i));
                    if resp.on_hover_text(def.tip).clicked() {
                        state.shape = i;
                    }
                }
            });
            let def = state.shape_def();
            vec3_row(ui, "Size", &mut state.size, 0.1);
            match def.id {
                "cylinder" | "cone" => {
                    ui.horizontal(|ui| {
                        ui.label("Sides");
                        ui.add(egui::DragValue::new(&mut state.sides).range(3..=128));
                    });
                }
                "sphere" => {
                    ui.horizontal(|ui| {
                        ui.label("Sides");
                        ui.add(egui::DragValue::new(&mut state.sides).range(3..=128));
                        ui.label("Rings");
                        ui.add(egui::DragValue::new(&mut state.rings).range(2..=64));
                    });
                }
                "torus" => {
                    ui.horizontal(|ui| {
                        ui.label("Sides");
                        ui.add(egui::DragValue::new(&mut state.sides).range(8..=128));
                        ui.label("Rings");
                        ui.add(egui::DragValue::new(&mut state.rings).range(4..=64));
                    });
                }
                "pipe" | "arch" => {
                    ui.horizontal(|ui| {
                        ui.label("Sides");
                        ui.add(egui::DragValue::new(&mut state.sides).range(3..=128));
                        ui.label("Wall");
                        ui.add(egui::DragValue::new(&mut state.wall).speed(0.05).range(0.0..=50.0).max_decimals(3)).on_hover_text("Wall thickness in studs (0 picks a sensible default)");
                    });
                }
                "stairs" => {
                    ui.horizontal(|ui| {
                        ui.label("Steps");
                        ui.add(egui::DragValue::new(&mut state.steps).range(1..=64));
                    });
                }
                "plane" => {
                    ui.horizontal(|ui| {
                        ui.label("Grid");
                        ui.add(egui::DragValue::new(&mut state.steps).range(1..=64));
                        ui.label(RichText::new("×").color(theme::text_dim()));
                        ui.add(egui::DragValue::new(&mut state.steps).range(1..=64));
                    });
                }
                "prism" => {
                    ui.label(RichText::new("Footprint (x,z pairs; semicolons) or draw it in the viewport:").small().color(theme::text_dim()));
                    ui.text_edit_singleline(&mut state.points);
                }
                _ => {}
            }
            ui.add_space(2.0);
            let place_label = if def.id == "prism" {
                "Draw Poly Shape in viewport".to_string()
            } else {
                format!("Place {} in viewport", def.label)
            };
            let armed = state.armed.is_some();
            ui.horizontal_wrapped(|ui| {
                let place = ui.add(egui::Button::new(RichText::new(place_label).strong()).selected(armed));
                if place.on_hover_text("Click a surface in the viewport to place the shape there (Esc cancels)").clicked() {
                    actions.push("whitebox_arm");
                }
                if armed {
                    if ui.button("Cancel").on_hover_text("Leave placement mode (Esc)").clicked() {
                        actions.push("whitebox_cancel_armed");
                    }
                }
                if ui.button("At viewport centre").on_hover_text("Create the shape in front of the camera at the viewport centre").clicked() {
                    actions.push("whitebox_create_centre");
                }
            });
            if armed {
                let hint = if state.armed == Some(Armed::Poly) {
                    format!(
                        "{} corner{} placed · Enter builds, Esc cancels",
                        state.poly_points.len(),
                        if state.poly_points.len() == 1 { "" } else { "s" }
                    )
                } else {
                    "Click a surface in the viewport to place · Esc cancels".to_string()
                };
                ui.label(RichText::new(hint).small().color(theme::accent()));
            }

            // ---- boolean
            ui.add_space(8.0);
            ui.separator();
            ui.label(RichText::new("BOOLEAN CUTTER").small().strong().color(theme::text_dim()));
            ui.horizontal(|ui| {
                ui.label("Operation");
                egui::ComboBox::from_id_salt("whitebox_bool_op")
                    .selected_text(["Subtract", "Union", "Intersect"][state.boolean_op.min(2)])
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut state.boolean_op, 0, "Subtract");
                        ui.selectable_value(&mut state.boolean_op, 1, "Union");
                        ui.selectable_value(&mut state.boolean_op, 2, "Intersect");
                    });
            });
            vec3_row(ui, "Cutter", &mut state.cutter_size, 0.1);
            vec3_row(ui, "Offset", &mut state.cutter_offset, 0.1);
            let resp = ui.add_enabled(target.is_some(), egui::Button::new("Apply boolean to selected whitebox"));
            if resp.on_hover_text("Runs the engine CSG on the editable mesh and keeps the result as editable polygons").clicked() {
                actions.push("whitebox_boolean");
            }

            if !state.status.is_empty() {
                ui.add_space(6.0);
                ui.label(RichText::new(&state.status).small().color(theme::text_dim()));
            }
            ui.add_space(4.0);
        });

        let ctx = ui.ctx().clone();
        for action in actions {
            self.ui_action(&ctx, action);
        }
    }

    /// Compact ProBuilder-style toolbar floating over the top-left of the 3D
    /// viewport while a whitebox is being edited.
    pub fn whitebox_toolbar_ui(&mut self, ui: &egui::Ui, rect: Rect) {
        let Some(_target) = self.whitebox_target() else { return };
        let ctx = ui.ctx().clone();
        let mode = self.whitebox.mode;
        let face_count = self.whitebox_edit_counts().2;
        let faces = self.whitebox.selection.faces.len();
        let count = self.whitebox.selection.count(mode);
        let can_extrude = mode == ElementMode::Face && faces > 0;
        let can_inset = mode == ElementMode::Face && faces > 0;
        let can_merge = mode == ElementMode::Face && faces >= 2;
        let can_subdivide = count > 0;
        let can_delete = count > 0 && !(mode == ElementMode::Face && faces >= face_count);
        let can_grow = count > 0;
        let can_shrink = count > 0;
        let mut actions: Vec<&'static str> = Vec::new();
        let max_width = (rect.width() - 24.0).max(160.0);
        egui::Area::new(egui::Id::new("whitebox_toolbar"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.min + egui::vec2(10.0, 10.0))
            .show(&ctx, |ui| {
                ui.set_max_width(max_width);
                egui::Frame::new()
                    .fill(theme::panel())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::symmetric(6, 4))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Whitebox").strong().color(theme::text_dim()));
                            ui.separator();
                            for (m, id) in [
                                (ElementMode::Vertex, "whitebox_vertex"),
                                (ElementMode::Edge, "whitebox_edge"),
                                (ElementMode::Face, "whitebox_face"),
                            ] {
                                let resp = ui.add(egui::Button::new(format!("{} {}", m.label(), m.key())).selected(mode == m));
                                if resp.on_hover_text(format!("{} select mode ({})", m.label(), m.key())).clicked() {
                                    actions.push(id);
                                }
                            }
                            ui.separator();
                            match mode {
                                ElementMode::Face => {
                                    action_button(ui, "Extrude", can_extrude, "Extrude the selected faces by the panel's distance", "whitebox_extrude", &mut actions);
                                    action_button(ui, "Inset", can_inset, "Inset the selected faces by the panel's amount", "whitebox_inset", &mut actions);
                                    action_button(ui, "Subdivide", can_subdivide, "Subdivide the selected faces", "whitebox_subdivide", &mut actions);
                                    action_button(ui, "Merge", can_merge, "Merge coplanar connected faces", "whitebox_merge", &mut actions);
                                    action_button(ui, "Flip", count > 0, "Flip face normals", "whitebox_flip", &mut actions);
                                    action_button(ui, "Delete", can_delete, "Delete the selected faces (Del)", "whitebox_delete_faces", &mut actions);
                                }
                                ElementMode::Edge => {
                                    action_button(ui, "Subdivide", can_subdivide, "Subdivide the faces using the selected edges", "whitebox_subdivide", &mut actions);
                                    action_button(ui, "Flip", count > 0, "Flip the normals of faces using the selected edges", "whitebox_flip", &mut actions);
                                    action_button(ui, "Delete", can_delete, "Delete the faces using the selected edges (Del)", "whitebox_delete_faces", &mut actions);
                                }
                                ElementMode::Vertex => {
                                    action_button(ui, "Weld", true, "Weld vertices closer than 0.001 studs", "whitebox_weld", &mut actions);
                                    action_button(ui, "Delete", can_delete, "Delete the faces using the selected vertices (Del)", "whitebox_delete_faces", &mut actions);
                                }
                            }
                            ui.separator();
                            action_button(ui, "Grow", can_grow, "Grow the selection to touching elements", "whitebox_grow", &mut actions);
                            action_button(ui, "Shrink", can_shrink, "Shrink the selection from its boundary", "whitebox_shrink", &mut actions);
                            action_button(ui, "All", count < self.whitebox_selection_total(mode), "Select all elements in this mode", "whitebox_select_all", &mut actions);
                            action_button(ui, "None", count > 0, "Clear the element selection (Esc)", "whitebox_clear_selection", &mut actions);
                            ui.separator();
                            if ui.button("Done").on_hover_text("Leave whitebox edit mode (H)").clicked() {
                                actions.push("whitebox_toggle");
                            }
                        });
                    });
            });
        for action in actions {
            self.ui_action(&ctx, action);
        }
    }

    fn whitebox_edit_counts(&self) -> (usize, usize, usize) {
        let Some(r) = self.whitebox_target() else { return (0, 0, 0) };
        match crate::whitebox::editing_mesh(&self.game.doc, r) {
            Ok(mesh) => (mesh.vertices.len(), mesh.edges().len(), mesh.faces.len()),
            Err(_) => (0, 0, 0),
        }
    }

    fn whitebox_selection_total(&self, mode: ElementMode) -> usize {
        let (v, e, f) = self.whitebox_edit_counts();
        match mode {
            ElementMode::Vertex => v,
            ElementMode::Edge => e,
            ElementMode::Face => f,
        }
    }

    /// Creates the panel's current shape at the viewport spawn point (also
    /// used by `whitebox_create` when no position is given through the panel).
    pub fn whitebox_create_centre(&mut self) -> Result<String, String> {
        let def = self.whitebox.shape_def();
        let size = Vec3::from(self.whitebox.size);
        if size.cmple(Vec3::splat(0.001)).any() || !size.is_finite() {
            return Err("Size components must be positive numbers".into());
        }
        let opts = self.whitebox.shape_options()?;
        let mesh = crate::whitebox::shape(def.id, size, &opts)?;
        let pos = self.spawn_point(size);
        let label = def.label;
        let message = self.whitebox_insert_mesh(label, mesh, rustudio_core::math::Xform { pos, rot: glam::Mat3::IDENTITY })?;
        // Drop straight into edit mode on the new object.
        if let Some(&r) = self.game.doc.selection.first() {
            if crate::whitebox::is_whitebox(&self.game.doc, r) {
                self.whitebox.editing = true;
                self.whitebox.target = Some(r);
                self.whitebox.selection.clear();
                self.whitebox.hover = None;
                self.whitebox.armed = None;
                self.whitebox.poly_points.clear();
                self.whitebox.poly_base_y = None;
                self.whitebox.seen_journal = self.game.doc.journal_end();
            }
        }
        Ok(message)
    }

    /// Applies the Boolean cutter box from the panel to the selected whitebox.
    pub fn whitebox_boolean_from_panel(&mut self) -> Result<String, String> {
        let r = self
            .whitebox_target()
            .or_else(|| {
                self.game
                    .doc
                    .selection
                    .iter()
                    .copied()
                    .find(|&r| crate::whitebox::is_whitebox(&self.game.doc, r))
            })
            .ok_or("Select a whitebox union first")?;
        let state = &self.whitebox;
        let cutter_size = Vec3::from(state.cutter_size);
        if cutter_size.cmple(Vec3::splat(0.001)).any() || !cutter_size.is_finite() {
            return Err("Cutter size components must be positive".into());
        }
        let cutter = crate::whitebox::cube(cutter_size);
        let cutter = crate::whitebox::transformed(
            &cutter,
            rustudio_core::math::Xform {
                pos: Vec3::from(state.cutter_offset),
                rot: glam::Mat3::IDENTITY,
            },
        );
        let op = match state.boolean_op {
            1 => BooleanOp::Union,
            2 => BooleanOp::Intersect,
            _ => BooleanOp::Subtract,
        };
        let label = match state.boolean_op {
            1 => "Union whitebox cutter",
            2 => "Intersect whitebox cutter",
            _ => "Subtract whitebox cutter",
        };
        let mesh = crate::whitebox::editing_mesh(&self.game.doc, r)?;
        let edited = crate::whitebox::boolean(&mesh, &cutter, op, [1.0; 3])?;
        crate::whitebox::apply_edit(&mut self.game.doc, r, &edited, label)?;
        self.whitebox.seen_journal = self.game.doc.journal_end();
        self.whitebox.selection.clear();
        self.whitebox.hover = None;
        Ok(format!("{} — {} faces", label, edited.faces.len()))
    }
}
