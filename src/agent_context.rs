//! Project and memory notes made available to rustudio's agents.
//!
//! The notes stay where they are: `AGENTS.md` beside the project, the
//! `ServerStorage/AGENTS.md` ModuleScript inside the place, and Markdown files
//! under the optional memory folder from Studio Settings. This module only
//! reads them and shapes them for the assistant prompt and MCP resources.

use std::path::{Component, Path, PathBuf};

use rbx_dom_weak::types::Variant;
use serde_json::{json, Value as J};

use crate::app::Editor;

const NOTE_CAP: usize = 64 * 1024;
const MEMORY_FILE_CAP: usize = 256 * 1024;
const MEMORY_LIST_CAP: usize = 200;
const PROMPT_NOTE_CAP: usize = 8 * 1024;

#[derive(Clone, Debug)]
pub struct MemoryFile {
    pub rel: String,
    pub path: PathBuf,
    pub title: String,
    pub size: u64,
}

fn clip(s: &str, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s.to_string(), false);
    }
    let mut end = max.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{}…", &s[..end]), true)
}

fn read_note(path: &Path) -> Option<(String, bool)> {
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(clip(&text, NOTE_CAP))
}

pub fn memory_root() -> Option<PathBuf> {
    rustudio_core::rustudio_settings::agent_memory_dir().filter(|p| p.is_dir())
}

/// The folder whose instructions apply: an open project, else the attached
/// File Sync project, else the folder containing the open place file.
pub fn project_root(ed: &Editor) -> Option<PathBuf> {
    if let Some(p) = ed.project.as_ref() {
        return Some(p.root.clone());
    }
    if let Some(att) = ed.file_sync.att.as_ref() {
        return Some(att.st.root.clone());
    }
    ed.game
        .doc
        .path
        .as_ref()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
}

fn root_agents_file(ed: &Editor) -> Option<PathBuf> {
    let start = project_root(ed)?;
    for dir in start.ancestors().take(12) {
        let file = dir.join("AGENTS.md");
        if file.is_file() {
            return Some(file);
        }
    }
    None
}

/// The nearest repository root with an `.ael/` specification, if this
/// project is inside one.
pub fn ael_root(ed: &Editor) -> Option<PathBuf> {
    let start = project_root(ed)?;
    start
        .ancestors()
        .take(16)
        .find(|dir| dir.join(".ael").is_dir())
        .map(Path::to_path_buf)
}

fn studio_agents_source(ed: &Editor) -> Option<String> {
    let doc = &ed.game.doc;
    let root = doc.dom.root_ref();
    let storage = doc.find_child(root, "ServerStorage")?;
    let storage_inst = doc.dom.get_by_ref(storage)?;
    for child in storage_inst.children() {
        let Some(inst) = doc.dom.get_by_ref(*child) else {
            continue;
        };
        if inst.name != "AGENTS.md" || inst.class != "ModuleScript" {
            continue;
        }
        if let Some(Variant::String(src)) = doc.prop(*child, "Source") {
            if !src.trim().is_empty() {
                return Some(src);
            }
        }
    }
    None
}

fn notes_json(ed: &Editor) -> J {
    let mut out = json!({});
    if let Some(path) = root_agents_file(ed) {
        if let Some((text, truncated)) = read_note(&path) {
            out["project"] = json!({
                "path": path.display().to_string(),
                "text": text,
                "truncated": truncated,
            });
        }
    }
    if let Some(src) = studio_agents_source(ed) {
        let (text, truncated) = clip(&src, NOTE_CAP);
        out["place"] = json!({
            "path": "ServerStorage.AGENTS.md",
            "text": text,
            "truncated": truncated,
        });
    }
    if let Some(root) = memory_root() {
        out["memory_dir"] = json!(root.display().to_string());
    }
    if let Some(root) = ael_root(ed) {
        out["ael_root"] = json!(root.display().to_string());
    }
    out
}

/// The agent-note portion of this window's MCP session JSON.
pub fn session_json(ed: &Editor) -> J {
    notes_json(ed)
}

/// A compact prompt block for the embedded assistant. It carries the project
/// instructions themselves; memory notes are discovered through the MCP tools.
pub fn prompt_block(ed: &Editor) -> String {
    let notes = notes_json(ed);
    let mut out = String::new();
    if let Some(project) = notes.get("project") {
        let path = project["path"].as_str().unwrap_or("AGENTS.md");
        let text = project["text"].as_str().unwrap_or("");
        let (text, truncated) = clip(text, PROMPT_NOTE_CAP);
        out.push_str(&format!("\nProject instructions from {path}:\n{text}\n"));
        if truncated {
            out.push_str("[project instructions truncated; read the full resource before relying on omitted details]\n");
        }
    }
    if let Some(place) = notes.get("place") {
        let text = place["text"].as_str().unwrap_or("");
        let (text, truncated) = clip(text, PROMPT_NOTE_CAP);
        out.push_str(&format!(
            "\nStudio project instructions from ServerStorage/AGENTS.md:\n{text}\n"
        ));
        if truncated {
            out.push_str("[place instructions truncated; read the full resource before relying on omitted details]\n");
        }
    }
    if let Some(root) = notes.get("memory_dir").and_then(|v| v.as_str()) {
        out.push_str(&format!(
            "\nA local Markdown memory folder is configured at {root}. Use agent_memory_search and agent_memory_read for relevant workflow lessons before editing; do not assume it is project-specific truth without checking it.\n"
        ));
    }
    if cfg!(any(target_os = "linux", target_os = "macos")) && notes.get("ael_root").is_some() {
        out.push_str("\nThis project has an .ael specification. Use ael_map to orient before structural work, ael_contract for every file before editing it, and ael_check after edits. Never change .ael/ or bound tests merely to silence a failure.\n");
    }
    out
}

/// A shorter form for MCP initialize instructions.
pub fn instructions_block(info: &J) -> String {
    let agent = info.get("agent").cloned().unwrap_or_else(|| json!({}));
    let mut out = String::new();
    for key in ["project", "place"] {
        if let Some(note) = agent.get(key) {
            let where_ = note["path"].as_str().unwrap_or("project notes");
            let text = note["text"].as_str().unwrap_or("");
            let (text, truncated) = clip(text, PROMPT_NOTE_CAP);
            out.push_str(&format!("\n\nProject instructions from {where_}:\n{text}"));
            if truncated {
                out.push_str("\n[truncated; use resources/read for the full note]");
            }
        }
    }
    if agent.get("memory_dir").is_some() {
        out.push_str("\n\nA local Markdown memory folder is configured. Use agent_memory_search and agent_memory_read, or the rustudio://memory/ resources, for workflow lessons.");
    }
    if cfg!(any(target_os = "linux", target_os = "macos")) && agent.get("ael_root").is_some() {
        out.push_str("\n\nThis project has an .ael specification. Use ael_map to orient, ael_contract for files before editing, and ael_check after edits.");
    }
    out
}

fn hidden_or_noise(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "target" | "node_modules" | "dist" | "build")
}

fn scan_dir(dir: &Path, root: &Path, depth: usize, out: &mut Vec<MemoryFile>) {
    if depth > 8 || out.len() >= MEMORY_LIST_CAP {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if out.len() >= MEMORY_LIST_CAP {
            return;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if hidden_or_noise(&name) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            scan_dir(&path, root, depth + 1, out);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let title = memory_title(&path).unwrap_or_else(|| {
            path.file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| rel.clone())
        });
        out.push(MemoryFile {
            rel,
            path,
            title,
            size,
        });
    }
}

fn memory_title(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(8192)]);
    let mut frontmatter = false;
    for (i, line) in text.lines().take(40).enumerate() {
        let line = line.trim();
        if i == 0 && line == "---" {
            frontmatter = true;
            continue;
        }
        if frontmatter && line == "---" {
            frontmatter = false;
            continue;
        }
        if frontmatter {
            if let Some(v) = line.strip_prefix("title:") {
                let v = v.trim().trim_matches('"');
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        } else if let Some(v) = line.strip_prefix("# ") {
            if !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

pub fn memory_files() -> Vec<MemoryFile> {
    let Some(root) = memory_root() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    scan_dir(&root, &root, 0, &mut out);
    out
}

fn safe_memory_path(rel: &str) -> Option<PathBuf> {
    let root = memory_root()?.canonicalize().ok()?;
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return None;
    }
    let path = root.join(rel_path).canonicalize().ok()?;
    path.starts_with(&root).then_some(path)
}

pub fn read_memory(rel: &str) -> Result<J, String> {
    let path = safe_memory_path(rel).ok_or_else(|| format!("no memory note named {rel}"))?;
    let meta = std::fs::metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() > MEMORY_FILE_CAP as u64 {
        return Err(format!(
            "{} is too large to read through MCP",
            path.display()
        ));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(json!({
        "path": rel,
        "title": memory_title(&path).unwrap_or_else(|| rel.to_string()),
        "bytes": text.len(),
        "text": text,
    }))
}

fn snippet(text: &str, needle: &str) -> String {
    let lower = text.to_lowercase();
    let Some(pos) = lower.find(needle) else {
        return text.chars().take(180).collect();
    };
    let start = pos.saturating_sub(70);
    let end = (pos + needle.len() + 110).min(text.len());
    let mut s = start;
    while s > 0 && !text.is_char_boundary(s) {
        s -= 1;
    }
    let mut e = end;
    while e < text.len() && !text.is_char_boundary(e) {
        e += 1;
    }
    format!(
        "{}{}{}",
        if s > 0 { "…" } else { "" },
        &text[s..e],
        if e < text.len() { "…" } else { "" }
    )
}

pub fn search_memory(query: &str, limit: usize) -> J {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    let mut hits = Vec::new();
    if terms.is_empty() {
        return json!({ "query": query, "hits": hits });
    }
    for file in memory_files() {
        if file.size > MEMORY_FILE_CAP as u64 {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file.path) else {
            continue;
        };
        let hay_title = file.title.to_lowercase();
        let hay_text = text.to_lowercase();
        let mut score = 0usize;
        let mut first_term = "";
        for term in &terms {
            let in_title = hay_title.matches(term).count() * 4;
            let in_text = hay_text.matches(term).count();
            if in_title + in_text > 0 && first_term.is_empty() {
                first_term = term;
            }
            score += in_title + in_text;
        }
        if score > 0 {
            hits.push(json!({
                "path": file.rel,
                "title": file.title,
                "score": score,
                "snippet": snippet(&text, first_term),
            }));
        }
    }
    hits.sort_by(|a, b| {
        b["score"]
            .as_u64()
            .cmp(&a["score"].as_u64())
            .then_with(|| a["path"].as_str().cmp(&b["path"].as_str()))
    });
    hits.truncate(limit.clamp(1, 50));
    json!({ "query": query, "hits": hits })
}

fn pct_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'/') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn pct_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn memory_uri(rel: &str) -> String {
    format!("rustudio://memory/{}", pct_encode(rel))
}

/// MCP resource list built from the window's session info plus the configured
/// memory folder. Resource reads use the same URIs.
pub fn resource_list(info: &J) -> J {
    let mut resources = Vec::new();
    let agent = info.get("agent").cloned().unwrap_or_else(|| json!({}));
    if agent.get("project").is_some() {
        resources.push(json!({
            "uri": "rustudio://agent-notes/project",
            "name": "Project AGENTS.md",
            "description": "Project instructions read from the nearest AGENTS.md on disk",
            "mimeType": "text/markdown",
        }));
    }
    if agent.get("place").is_some() {
        resources.push(json!({
            "uri": "rustudio://agent-notes/place",
            "name": "ServerStorage AGENTS.md",
            "description": "Project instructions stored in the open place",
            "mimeType": "text/markdown",
        }));
    }
    for file in memory_files() {
        resources.push(json!({
            "uri": memory_uri(&file.rel),
            "name": file.title,
            "description": file.rel,
            "mimeType": "text/markdown",
        }));
    }
    json!({ "resources": resources })
}

fn note_content(uri: &str, note: &J) -> J {
    json!({
        "contents": [{
            "uri": uri,
            "mimeType": "text/markdown",
            "text": note["text"].as_str().unwrap_or(""),
        }]
    })
}

pub fn resource_read(info: &J, uri: &str) -> Result<J, String> {
    let agent = info.get("agent").cloned().unwrap_or_else(|| json!({}));
    match uri {
        "rustudio://agent-notes/project" => agent
            .get("project")
            .map(|n| note_content(uri, n))
            .ok_or_else(|| "this window has no project AGENTS.md".into()),
        "rustudio://agent-notes/place" => agent
            .get("place")
            .map(|n| note_content(uri, n))
            .ok_or_else(|| "this place has no ServerStorage/AGENTS.md".into()),
        _ => {
            let Some(encoded) = uri.strip_prefix("rustudio://memory/") else {
                return Err(format!("unknown resource {uri}"));
            };
            let rel =
                pct_decode(encoded).ok_or_else(|| format!("bad memory resource URI {uri}"))?;
            let note = read_memory(&rel)?;
            Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/markdown",
                    "text": note["text"].as_str().unwrap_or(""),
                }]
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_round_trip() {
        let rel = "Roblox/Roblox Script Sync.md";
        assert_eq!(pct_decode(&pct_encode(rel)), Some(rel.to_string()));
    }

    #[test]
    fn project_notes_are_resources() {
        let info = json!({
            "agent": {
                "project": {"path": "AGENTS.md", "text": "project rules"},
                "place": {"path": "ServerStorage.AGENTS.md", "text": "place rules"},
            }
        });
        let list = resource_list(&info);
        assert_eq!(list["resources"].as_array().unwrap().len(), 2);
        let read = resource_read(&info, "rustudio://agent-notes/project").unwrap();
        assert_eq!(read["contents"][0]["text"], "project rules");
    }

    #[test]
    fn rejects_parent_memory_paths() {
        assert!(Path::new("../secret.md")
            .components()
            .any(|c| matches!(c, Component::ParentDir)));
    }
}
