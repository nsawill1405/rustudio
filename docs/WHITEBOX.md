# Whiteboxing (ProBuilder-style)

Whitebox meshes are editable planar polygon meshes that stay ordinary Roblox
`UnionOperation`s. The editable polygons live in the union's
`_RustudioWhitebox` attribute; the baked render and collision mesh lives in the
usual `MeshData2` + physics properties, so saved places open in Roblox Studio
as normal unions. Source: `src/whitebox.rs` (mesh operations and shape
library), `src/whitebox_edit.rs` (viewport picking, highlights, gizmo drags,
placement and actions), `src/whitebox_ui.rs` (dock panel and floating toolbar).

## Entering edit mode

Select a whitebox union and press **H**, or open the **Whitebox** panel
(Window > Whitebox) and click **Edit mode**. While edit mode is active a
compact ProBuilder-style toolbar floats at the top-left of the 3D view and the
whole-part selection outline is replaced by element highlights.

| Key | Action |
| --- | --- |
| `H` | Enter / leave whitebox edit mode |
| `1` / `2` / `3` | Vertex / Edge / Face select mode |
| `Del` | Delete the faces touched by the selected elements (when nothing is selected, deletes the object as usual) |
| `Esc` | Clear the element selection; with nothing selected, leave edit mode. Cancels shape placement / Poly Shape |
| `Enter` | Finish a Poly Shape footprint |
| `Backspace` | Remove the last Poly Shape corner |

## Selecting elements

* **Click** selects the element under the pointer; **Shift+click** adds or
  toggles an element; **Cmd/Ctrl+click** removes one.
* **Face mode** picks the frontmost face by ray hit (concave faces included).
  **Edge** and **Vertex** modes pick the nearest visible edge or vertex within
  a few pixels. An element is only picked and highlighted when it is not hidden
  behind another part or behind a nearer face of the same mesh.
* Hover paints the element in pale blue; selected faces get a translucent
  blue fill and outline, selected edges a thick blue line, selected vertices a
  blue disc. Hovering an already-selected element adds a pale outline / halo so
  it still reads as selected.
* Clicking another instance, or empty space, leaves edit mode and falls through
  to normal object selection.

## Transforming elements

With one or more elements selected, the Move / Scale / Rotate gizmo sits on the
selection's centre (or the part's frame and axes in Local mode) and transforms
only the vertices of the selection. With nothing selected the gizmo moves the
whole part as before.

* **Move** follows grid snapping (`Grid Snap` and its increment).
* **Rotate** follows rotation snapping; `Shift` drags without snapping.
* **Scale** grows only the side whose handle is dragged, keeping the opposite
  side fixed; hold **Ctrl** to scale symmetrically about the pivot and **Alt**
  to scale all three axes together.
* Every drag is live (re-baked each frame from the drag's starting mesh) and
  finishes as one undo step.

## Actions

The panel and floating toolbar expose the same actions; they are also
`whitebox_*` Studio actions (`--action whitebox_extrude@S`, MCP `ui_action`).

| Action | Modes | What it does |
| --- | --- | --- |
| **Extrude** | Face | Moves the selected faces along their normals by *Extrude distance* (negative makes a recess). Adjacent selected faces extrude as one region without internal walls; caps keep their face indices. |
| **Inset** | Face | Insets every selected face by *Inset* studs from each edge, or by percentage with the `%` toggle. |
| **Subdivide** | All | Splits each touched face into one quad per corner using shared edge midpoints and the face centre, repeated *Subdivide steps* times. The produced faces become the selection. |
| **Merge** | Face | Merges connected coplanar faces into one polygon (collinear boundary vertices are removed). |
| **Flip** | All | Reverses the winding / normals of the touched faces. |
| **Delete** | All | Deletes the selected faces (or every face the selected edges / vertices touch) and compacts unused vertices. |
| **Weld** | Vertex | Merges vertices closer than 0.001 studs. |
| **Grow / Shrink** | All | Adds touching elements / removes elements on the selection's boundary. |
| **Select all / Clear** | All | Selects every element in the current mode / clears the selection. |

## Creating shapes

The **New shape** grid creates whitebox unions in any of eleven shapes:

* **Cube**, **Stairs** (steps), **Ramp** (wedge), **Prism** (free footprint),
  **Cylinder**, **Cone**, **Sphere** (sides x rings), **Torus** (sides x rings;
  its Y size is the tube thickness), **Pipe** (sides, wall), **Arch** (sides,
  wall) and **Plane** (grid).

**Place in viewport** arms placement: clicking a surface puts the shape there,
resting on the surface with its local up along the surface normal, snapped to
the grid when Grid Snap is on. The tool stays armed so several shapes can be
placed in a row; `Esc` cancels.

**Prism** (or any time you click **Draw Poly Shape in viewport**) runs the
Poly Shape tool: click to drop footprint corners on the ground plane of the
first point (grid-snapped), click the first corner again, double-click or
press `Enter` to build the extrude by the panel's Y size, `Backspace` removes
the last corner. Finishing drops straight into edit mode on the new prism.
**At viewport centre** creates the current shape in front of the camera.

## Boolean cutter

The panel's Boolean section runs the engine's CSG (Subtract, Union or
Intersect) on the selected whitebox and a cutter box of the given size and
offset, and keeps the result as editable polygons.

## MCP tools

Agents drive the same mesh model through `whitebox_create`, `whitebox_info`
and `whitebox_edit`:

* `whitebox_create` accepts the full shape library (`shape`, `size`, `sides`,
  `rings`, `steps`, `wall`, `points`, `height`, `position`, `rotation`,
  `color`).
* `whitebox_edit` actions: `extrude_face`, `extrude_faces`, `inset_face`
  (factor), `inset_faces` (amount in studs or `as_percentage`),
  `subdivide_faces`, `delete_face`, `delete_faces`, `flip_face`,
  `flip_faces`, `merge_faces`, `move_vertices`, `weld_vertices`, `boolean`.
* `ui_action` / `--action` accept `whitebox`, `whitebox_toggle`,
  `whitebox_vertex|edge|face`, `whitebox_extrude`, `whitebox_inset`,
  `whitebox_subdivide`, `whitebox_delete_faces`, `whitebox_flip`,
  `whitebox_merge`, `whitebox_weld`, `whitebox_select_all`,
  `whitebox_clear_selection`, `whitebox_grow`, `whitebox_shrink`,
  `whitebox_arm`, `whitebox_poly`, `whitebox_cancel_armed`,
  `whitebox_create_centre`, `whitebox_boolean`.

## Limits

* Faces are expected to stay planar; every edit re-bakes triangles, collision
  geometry and the attribute through the same CSG path, so a whitebox can hold
  up to the engine's 20k-triangle CSG limit.
* Deleting faces, merging and welding renumber elements; the editor prunes its
  selection after undo/redo or outside edits.
* Bevel and edge-loop selection tools are not implemented yet.
