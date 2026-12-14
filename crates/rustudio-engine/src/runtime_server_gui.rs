//! A play server's GUI layout, on demand.
//!
//! A server has no screen and draws no GUI: it lays a tree out when a script
//! reads one of its boxes (AbsoluteSize, AbsolutePosition, TextBounds and the
//! like; `ext::abs_now` works the read out), and from that read on lays the
//! tree out at each frame, firing Changed for the boxes that moved since the
//! last frame's layout. Studio 0.747, REE server gui_server:
//! - "signals three frames, no read 0 0 0": nothing laid out before a read;
//! - "just after the read 0 0 0", "a frame after the read 1 1 1": the read
//!   itself fires nothing, the next frame's layout does (from the zero box);
//! - "two frames after a resize, no read 2 2 1": a tree once read keeps being
//!   laid out; "read at once 140 70 ... a frame after 3 2 1": a read doesn't
//!   stand in for the frame's layout;
//! - "added to a gui read once through a frame signals 1": a read anywhere in
//!   a LayerCollector's tree lays that tree out; "a gui read once, then moved
//!   1": wherever it moves in the DataModel; "a gui read once, out and back
//!   0": not once it left the DataModel; "a frame read once in a folder 0":
//!   no LayerCollector, nothing laid out.
//! StyleQueries on a server see the sizes these frames laid out (REE server
//! style_queries: 0, 0 for a GUI never read).
//!
//! Nothing runs at a frame while no tree was read, nor while the place is
//! unchanged since the last layout.

use super::ext::{abs_now, AbsBox};
use super::{world, RunMode, Side, World};
use mlua::{Lua, Value};
use rbx_dom_weak::types::Ref;
use rustudio_core::doc;

#[derive(Default)]
pub struct ServerGui {
    /// The LayerCollectors a script read a box in or under.
    roots: rustc_hash::FxHashSet<Ref>,
    /// The boxes the last frame's layout gave (their Changed fired).
    laid: rustc_hash::FxHashMap<Ref, AbsBox>,
    /// The place's revision at that layout.
    rev: u64,
    /// A tree was read since: lay out at the next frame.
    due: bool,
}

/// Whether `w` lays its GUI out on demand: a play server (Studio's edit
/// DataModel lays out on its view).
pub(crate) fn on_demand(w: &World) -> bool {
    w.side == Side::Server && w.mode != RunMode::Edit
}

/// A script read a layout property of `r`: its LayerCollector's tree is laid
/// out from the next frame on.
pub(crate) fn note_read(w: &mut World, r: Ref) {
    if !on_demand(w) {
        return;
    }
    let d = w.d();
    let mut cur = r;
    let mut root = None;
    for _ in 0..64 {
        let Some(i) = d.dom.get_by_ref(cur) else { break };
        if doc::is_a(&i.class, "LayerCollector") {
            root = Some(cur);
            break;
        }
        cur = i.parent();
    }
    if let Some(root) = root {
        if w.server_gui.roots.insert(root) {
            w.server_gui.due = true;
        }
    }
}

/// The size the last frame's layout gave `r` (0, 0 when none did).
pub(crate) fn laid_size(w: &World, r: Ref) -> [f32; 2] {
    w.server_gui.laid.get(&r).map_or([0.0; 2], |b| b.size)
}

fn in_data_model(d: &doc::Document, r: Ref) -> bool {
    let top = d.dom.root_ref();
    let mut cur = r;
    for _ in 0..256 {
        if cur == top {
            return true;
        }
        match d.dom.get_by_ref(cur) {
            Some(i) => cur = i.parent(),
            None => return false,
        }
    }
    false
}

/// The frame's layout of the trees scripts read: fires Changed for every
/// box that moved since the last one.
pub fn step(lua: &Lua) -> mlua::Result<()> {
    let fires = {
        let mut w = world(lua)?;
        if w.server_gui.roots.is_empty() || !on_demand(&w) {
            return Ok(());
        }
        let rev = w.d().revision;
        if !w.server_gui.due && rev == w.server_gui.rev {
            return Ok(());
        }
        let mut roots = std::mem::take(&mut w.server_gui.roots);
        roots.retain(|&r| in_data_model(w.d(), r));
        let mut guis = Vec::new();
        {
            let d = w.d();
            let mut stack: Vec<Ref> = roots.iter().copied().collect();
            while let Some(r) = stack.pop() {
                let Some(i) = d.dom.get_by_ref(r) else { continue };
                if doc::is_a(&i.class, "GuiBase2d") {
                    guis.push(r);
                }
                stack.extend(i.children().iter().rev().copied());
            }
        }
        let mut laid = rustc_hash::FxHashMap::default();
        let mut fires: Vec<(Ref, &'static str)> = Vec::new();
        for r in guis {
            let now = abs_now(&mut w, r);
            let was = w.server_gui.laid.get(&r).copied().unwrap_or(AbsBox { pos: [0.0; 2], size: [0.0; 2], rot: 0.0 });
            if was.pos != now.pos {
                fires.push((r, "AbsolutePosition"));
            }
            if was.size != now.size {
                fires.push((r, "AbsoluteSize"));
            }
            if was.rot != now.rot {
                fires.push((r, "AbsoluteRotation"));
            }
            laid.insert(r, now);
        }
        let sg = &mut w.server_gui;
        sg.roots = roots;
        sg.laid = laid;
        sg.due = false;
        // (the place as laid out: what the Changed handlers change is next
        // frame's layout)
        sg.rev = rev;
        fires
    };
    if fires.is_empty() {
        return Ok(());
    }
    let mut w = world(lua)?;
    for (r, name) in fires {
        let pname = Value::String(lua.create_string(name)?);
        w.fire(r, "Changed", vec![pname]);
        w.fire(r, &format!("Changed:{name}"), vec![]);
    }
    Ok(())
}
