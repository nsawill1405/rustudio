//! Whitebox panel: ProBuilder-style quick shapes and polygon edits.

use glam::Vec3;
use rustudio_core::math::Xform;

use crate::app::Editor;

pub struct WhiteboxPanel {
    shape: usize,
    size: [f32; 3],
    sides: usize,
    pub face: usize,
    distance: f32,
    factor: f32,
    points: String,
    cutter_size: [f32; 3],
    cutter_offset: [f32; 3],
    pub pick_face: bool,
    status: String,
}

impl Default for WhiteboxPanel {
    fn default() -> Self {
        Self {
            shape: 0,
            size: [4.0, 4.0, 4.0],
            sides: 16,
            face: 0,
            distance: 1.0,
            factor: 0.8,
            points: "-2,-2; 2,-2; 2,2; -2,2".into(),
            cutter_size: [2.0, 4.0, 2.0],
            cutter_offset: [0.0, 0.0, 0.0],
            pick_face: false,
            status: String::new(),
        }
    }
}

#[derive(Clone, Copy)]
enum Action {
    Create,
    Extrude,
    Inset,
    Subtract,
    Weld,
}

fn vec3_row(ui: &mut egui::Ui, label: &str, v: &mut [f32; 3]) {
    ui.horizontal(|ui| {
        ui.label(label);
        for (axis, x) in ["X", "Y", "Z"].into_iter().zip(v.iter_mut()) {
            ui.label(axis);
            ui.add(egui::DragValue::new(x).speed(0.1).max_decimals(3));
        }
    });
}

fn panel_contents(
    ui: &mut egui::Ui,
    state: &mut WhiteboxPanel,
    selected: Option<usize>,
) -> Option<Action> {
    let mut action = None;
    ui.heading("Create");
    egui::ComboBox::from_label("Shape")
        .selected_text(["Box", "Ramp", "Cylinder", "Poly shape"][state.shape])
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut state.shape, 0, "Box");
            ui.selectable_value(&mut state.shape, 1, "Ramp");
            ui.selectable_value(&mut state.shape, 2, "Cylinder");
            ui.selectable_value(&mut state.shape, 3, "Poly shape");
        });
    vec3_row(ui, "Size", &mut state.size);
    if state.shape == 2 {
        ui.horizontal(|ui| {
            ui.label("Sides");
            ui.add(egui::DragValue::new(&mut state.sides).range(3..=128));
        });
    }
    if state.shape == 3 {
        ui.label("Footprint x,z pairs separated by semicolons:");
        ui.text_edit_singleline(&mut state.points);
    }
    if ui.button("Create at viewport centre").clicked() {
        action = Some(Action::Create);
    }

    ui.separator();
    ui.heading("Edit selected");
    if let Some(faces) = selected {
        ui.horizontal(|ui| {
            ui.label("Face");
            ui.add(egui::DragValue::new(&mut state.face).range(0..=faces.saturating_sub(1)));
            ui.label(format!("of {faces}"));
        });
        ui.horizontal(|ui| {
            ui.label("Distance");
            ui.add(
                egui::DragValue::new(&mut state.distance)
                    .speed(0.1)
                    .max_decimals(3),
            );
            if ui.button("Extrude").clicked() {
                action = Some(Action::Extrude);
            }
            if ui
                .button(if state.pick_face {
                    "Click a face…"
                } else {
                    "Pick face"
                })
                .clicked()
            {
                state.pick_face = !state.pick_face;
            }
        });
        ui.horizontal(|ui| {
            ui.label("Inset factor");
            ui.add(
                egui::DragValue::new(&mut state.factor)
                    .speed(0.02)
                    .range(0.05..=0.98),
            );
            if ui.button("Inset").clicked() {
                action = Some(Action::Inset);
            }
        });
        ui.label("Cut a box through the selected mesh:");
        vec3_row(ui, "Cutter", &mut state.cutter_size);
        vec3_row(ui, "Offset", &mut state.cutter_offset);
        ui.horizontal(|ui| {
            if ui.button("Subtract cutter").clicked() {
                action = Some(Action::Subtract);
            }
            if ui.button("Weld close vertices").clicked() {
                action = Some(Action::Weld);
            }
        });
    } else {
        ui.label("Select a whitebox union to edit it.");
    }
    if !state.status.is_empty() {
        ui.separator();
        ui.label(&state.status);
    }
    action
}

impl Editor {
    pub fn whitebox_panel_ui(&mut self, ui: &mut egui::Ui) {
        let target = self
            .game
            .doc
            .selection
            .iter()
            .copied()
            .find(|&r| crate::whitebox::is_whitebox(&self.game.doc, r));
        let face_count = target
            .and_then(|r| crate::whitebox::editing_mesh(&self.game.doc, r).ok())
            .map(|m| m.faces.len());
        let Some(action) = panel_contents(ui, &mut self.whitebox, face_count) else {
            return;
        };
        let result = match action {
            Action::Create => self.whitebox_create_from_panel(),
            Action::Extrude => self.whitebox_edit_from_panel(target, |mesh, state| {
                mesh.extrude_face(
                    state.face.min(face_count.unwrap_or(1).saturating_sub(1)),
                    state.distance,
                )
            }),
            Action::Inset => self.whitebox_edit_from_panel(target, |mesh, state| {
                mesh.inset_face(
                    state.face.min(face_count.unwrap_or(1).saturating_sub(1)),
                    state.factor,
                )
                .map(|_| ())
            }),
            Action::Subtract => self.whitebox_subtract_from_panel(target),
            Action::Weld => self
                .whitebox_edit_from_panel(target, |mesh, _| mesh.weld_vertices(0.001).map(|_| ())),
        };
        match result {
            Ok(text) => self.whitebox.status = text,
            Err(e) => self.whitebox.status = e,
        }
    }

    fn whitebox_create_from_panel(&mut self) -> Result<String, String> {
        let state = &self.whitebox;
        let size = Vec3::from(state.size);
        if size.cmplt(Vec3::splat(0.001)).any() {
            return Err("size components must be positive".into());
        }
        let mesh = match state.shape {
            0 => crate::whitebox::cube(size),
            1 => crate::whitebox::wedge(size),
            2 => crate::whitebox::cylinder(size, state.sides)?,
            _ => {
                let mut points = Vec::new();
                for pair in state.points.split(';') {
                    let xy: Vec<&str> = pair.split(',').map(str::trim).collect();
                    if xy.len() != 2 {
                        return Err(
                            "poly shape points must be x,z pairs separated by semicolons".into(),
                        );
                    }
                    points.push([
                        xy[0]
                            .parse::<f32>()
                            .map_err(|_| "poly shape points must be numbers".to_string())?,
                        xy[1]
                            .parse::<f32>()
                            .map_err(|_| "poly shape points must be numbers".to_string())?,
                    ]);
                }
                crate::whitebox::prism(&points, size.y)?
            }
        };
        let pos = self.spawn_point(size);
        let b = crate::whitebox::builder(
            &mesh,
            Xform {
                pos,
                rot: glam::Mat3::IDENTITY,
            },
            "Whitebox",
            [0.64, 0.64, 0.64],
        )?;
        let parent = self.game.doc.workspace().ok_or("no Workspace")?;
        let r = self.game.doc.insert(parent, b);
        self.select_created(vec![r]);
        Ok(format!(
            "Created {}",
            crate::mcp::tree::path(&self.game.doc, r)
        ))
    }

    fn whitebox_edit_from_panel(
        &mut self,
        target: Option<rbx_dom_weak::types::Ref>,
        edit: impl FnOnce(&mut crate::whitebox::Mesh, &WhiteboxPanel) -> Result<(), String>,
    ) -> Result<String, String> {
        let r = target.ok_or("select a whitebox union first")?;
        let mut mesh = crate::whitebox::editing_mesh(&self.game.doc, r)?;
        edit(&mut mesh, &self.whitebox)?;
        crate::whitebox::apply_edit(&mut self.game.doc, r, &mesh, "Edit whitebox mesh")?;
        Ok(format!(
            "Updated {}",
            crate::mcp::tree::path(&self.game.doc, r)
        ))
    }

    fn whitebox_subtract_from_panel(
        &mut self,
        target: Option<rbx_dom_weak::types::Ref>,
    ) -> Result<String, String> {
        let r = target.ok_or("select a whitebox union first")?;
        let mut mesh = crate::whitebox::editing_mesh(&self.game.doc, r)?;
        let state = &self.whitebox;
        let cutter = crate::whitebox::cube(Vec3::from(state.cutter_size));
        let cutter = crate::whitebox::transformed(
            &cutter,
            Xform {
                pos: Vec3::from(state.cutter_offset),
                rot: glam::Mat3::IDENTITY,
            },
        );
        mesh = crate::whitebox::boolean(
            &mesh,
            &cutter,
            crate::whitebox::BooleanOp::Subtract,
            [1.0; 3],
        )?;
        crate::whitebox::apply_edit(&mut self.game.doc, r, &mesh, "Subtract whitebox cutter")?;
        Ok(format!("Cut {}", crate::mcp::tree::path(&self.game.doc, r)))
    }
}
