//! File Sync over the MCP server (src/mcp): what an agent needs to know
//! what the window has — the attached project, what waits, what differs
//! between the files and the place, the log — and to attach, apply or
//! detach. Every call is checked by the MCP gate first (tool groups, live
//! writes, the person's confirmation).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rbx_dom_weak::types::Variant;
use serde_json::{json, Value as J};

use crate::project::{FileKind, Origin};

use super::plan::{self, Scope};
use super::settings::{AskDeletes, Initial, LogLevel, Prompts};
use super::Reason;
use crate::app::Editor;

fn s<'a>(a: &'a J, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str())
}

fn flag(a: &J, k: &str, d: bool) -> bool {
    a.get(k).and_then(|v| v.as_bool()).unwrap_or(d)
}

fn line_json(l: &plan::Line, rel: &dyn Fn(&std::path::Path) -> String, with_diff: bool, limit: usize) -> J {
    let mut j = json!({ "change": l.kind, "path": l.path, "class": l.class });
    if let Some(p) = &l.prop {
        j["property"] = json!(p);
    }
    if let Some(f) = &l.file {
        j["file"] = json!(rel(f));
    }
    if l.instances > 1 {
        j["instances"] = json!(l.instances);
    }
    match (&l.old, &l.new, l.prop.as_deref()) {
        (Some(old), Some(new), Some("Source")) => {
            let rows = super::diff::diff(old, new, 2);
            let (plus, minus) = super::diff::stat(&rows);
            j["lines_added"] = json!(plus);
            j["lines_removed"] = json!(minus);
            if with_diff {
                let text: Vec<String> = rows
                    .iter()
                    .take(limit)
                    .map(|r| match r {
                        super::diff::Row::Same(t) => format!("  {t}"),
                        super::diff::Row::Add(t) => format!("+ {t}"),
                        super::diff::Row::Del(t) => format!("- {t}"),
                        super::diff::Row::Fold(n) => format!("@@ {n} unchanged @@"),
                    })
                    .collect();
                j["diff"] = json!(text.join("\n"));
            }
        }
        (Some(old), Some(new), _) => {
            j["from"] = json!(old);
            j["to"] = json!(new);
        }
        _ => {}
    }
    j
}

fn script_file(origin: &Origin) -> Option<&Path> {
    match origin {
        Origin::File { file, kind, .. } if matches!(kind, FileKind::Server | FileKind::Client | FileKind::Module) => Some(file),
        Origin::Dir { init: Some((file, kind)), .. } if matches!(kind, FileKind::Server | FileKind::Client | FileKind::Module) => Some(file),
        _ => None,
    }
}

fn line_count(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        0
    } else {
        bytes.iter().filter(|b| **b == b'\n').count() + usize::from(bytes.last() != Some(&b'\n'))
    }
}

fn source_verification(ed: &Editor, att: &super::Attached) -> J {
    let mut checked = 0usize;
    let mut mismatches = Vec::new();
    for (r, origin) in &att.st.map {
        let Some(file) = script_file(origin) else { continue };
        let Some(Variant::String(source)) = ed.game.doc.prop(*r, "Source") else { continue };
        let disk = att.st.disk.get(file).cloned().or_else(|| std::fs::read(file).ok());
        let Some(disk) = disk else { continue };
        checked += 1;
        let disk_lines = line_count(&disk);
        let source_lines = line_count(source.as_bytes());
        if source.as_bytes() != disk.as_slice() {
            mismatches.push(json!({
                "instance": crate::mcp::tree::path(&ed.game.doc, *r),
                "file": att.rel(file),
                "source_bytes": source.len(),
                "disk_bytes": disk.len(),
                "source_lines": source_lines,
                "disk_lines": disk_lines,
            }));
        }
    }
    json!({
        "checked_scripts": checked,
        "mismatches": mismatches.len(),
        "mismatch_details": mismatches.into_iter().take(100).collect::<Vec<_>>(),
    })
}

fn duplicate_folder_warnings(ed: &Editor, att: &super::Attached) -> Vec<J> {
    let doc = &ed.game.doc;
    let mut scoped = std::collections::HashSet::new();
    for r in att.st.map.keys() {
        if doc.dom.get_by_ref(*r).is_some() {
            scoped.extend(doc.dom.ancestors_of(*r).map(|i| i.referent()));
        }
    }
    let mut out = Vec::new();
    for parent in doc.dom.descendants() {
        if !scoped.contains(&parent.referent()) {
            continue;
        }
        let mut names: HashMap<String, Vec<rbx_dom_weak::types::Ref>> = HashMap::new();
        for child in parent.children() {
            let Some(class) = doc.class_of(*child) else { continue };
            if !rustudio_core::doc::is_a(&class, "Folder") {
                continue;
            }
            let Some(inst) = doc.dom.get_by_ref(*child) else { continue };
            names.entry(inst.name.to_string()).or_default().push(*child);
        }
        for (name, refs) in names {
            if refs.len() > 1 {
                out.push(json!({
                    "parent": crate::mcp::tree::path(doc, parent.referent()),
                    "name": name,
                    "copies": refs.len(),
                    "first": crate::mcp::tree::path(doc, refs[0]),
                }));
            }
        }
    }
    out.sort_by(|a, b| a["first"].as_str().cmp(&b["first"].as_str()));
    out.truncate(100);
    out
}

impl Editor {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn mcp_project_bootstrap(&mut self, a: &J) -> Result<J, String> {
        let parent = match s(a, "parent") {
            Some(p) => {
                let p = PathBuf::from(p);
                if !p.is_absolute() {
                    return Err("parent must be an absolute path".into());
                }
                p
            }
            None => crate::project_bootstrap::default_parent(&self.game.doc),
        };
        let name = s(a, "name")
            .map(str::to_owned)
            .unwrap_or_else(|| crate::project_bootstrap::default_name(&self.game.doc));
        let opts = crate::project_bootstrap::BootstrapOptions {
            parent,
            name,
            github: flag(a, "github", false),
            private: flag(a, "private", true),
        };
        self.game.sync_camera_to_doc();
        let report = crate::project_bootstrap::bootstrap(&self.game.doc, &opts)?;
        let attach = self.file_sync_attach(&report.export.project_file, Initial::Place);
        let mut warnings = report.warnings.clone();
        warnings.extend(report.export.warnings.iter().cloned());
        let attach_error = attach.as_ref().err().cloned();
        if let Err(e) = attach {
            warnings.push(format!("project created, but File Sync did not attach: {e}"));
        }
        Ok(json!({
            "dir": report.dir.display().to_string(),
            "project": report.export.project_file.display().to_string(),
            "scripts": report.export.scripts,
            "folders": report.export.folders,
            "models": report.export.models,
            "git_initialized": report.git_initialized,
            "git_committed": report.git_committed,
            "github_remote": report.github_remote,
            "file_sync_attached": attach_error.is_none(),
            "attach_error": attach_error,
            "warnings": warnings,
        }))
    }

    pub(crate) fn file_sync_mcp_configure(&mut self, a: &J) -> Result<J, String> {
        fn bool_field(v: Option<&J>, key: &str, out: &mut bool) -> Result<(), String> {
            if let Some(v) = v {
                *out = v.as_bool().ok_or_else(|| format!("{key}: true or false"))?;
            }
            Ok(())
        }
        fn usize_field(v: Option<&J>, key: &str, min: u64, out: &mut usize) -> Result<(), String> {
            if let Some(v) = v {
                let n = v.as_u64().ok_or_else(|| format!("{key}: a non-negative integer"))?;
                if n < min {
                    return Err(format!("{key}: at least {min}"));
                }
                *out = n as usize;
            }
            Ok(())
        }

        let mut next = self.file_sync.settings.clone();
        if let Some(v) = s(a, "on_attach") {
            next.initial = Initial::parse(v).ok_or("on_attach: preview, files or place")?;
        }
        if let Some(v) = s(a, "prompts") {
            next.prompts = match v {
                "always" => Prompts::Always,
                "threshold" => Prompts::Threshold,
                "never" => Prompts::Never,
                _ => return Err("prompts: always, threshold or never".into()),
            };
        }
        if let Some(v) = s(a, "ask_deletes") {
            next.ask_deletes = match v {
                "always" => AskDeletes::Always,
                "live" => AskDeletes::Live,
                "never" => AskDeletes::Never,
                _ => return Err("ask_deletes: always, live or never".into()),
            };
        }
        if let Some(v) = s(a, "log_level") {
            next.log_level = match v {
                "error" => LogLevel::Error,
                "warn" => LogLevel::Warn,
                "info" => LogLevel::Info,
                "verbose" => LogLevel::Verbose,
                _ => return Err("log_level: error, warn, info or verbose".into()),
            };
        }
        bool_field(a.get("auto_attach"), "auto_attach", &mut next.auto_attach)?;
        bool_field(a.get("hydrate"), "hydrate", &mut next.hydrate)?;
        bool_field(a.get("keep_unknowns"), "keep_unknowns", &mut next.keep_unknowns)?;
        bool_field(a.get("keep_unknowns_live"), "keep_unknowns_live", &mut next.keep_unknowns_live)?;
        bool_field(a.get("two_way"), "two_way", &mut next.two_way)?;
        bool_field(a.get("syncback_props"), "syncback_props", &mut next.syncback_props)?;
        bool_field(a.get("code_only"), "code_only", &mut next.code_only)?;
        bool_field(a.get("open_in_editor"), "open_in_editor", &mut next.open_in_editor)?;
        usize_field(a.get("threshold"), "threshold", 0, &mut next.threshold)?;
        usize_field(a.get("live_batch"), "live_batch", 0, &mut next.live_batch)?;
        usize_field(a.get("diff_lines"), "diff_lines", 1, &mut next.diff_lines)?;

        if next != self.file_sync.settings {
            self.file_sync.settings = next;
            self.file_sync.save_settings();
        }
        let s = &self.file_sync.settings;
        Ok(json!({
            "saved": true,
            "settings": {
                "on_attach": s.initial.key(),
                "auto_attach": s.auto_attach,
                "hydrate": s.hydrate,
                "keep_unknowns": s.keep_unknowns,
                "keep_unknowns_live": s.keep_unknowns_live,
                "two_way": s.two_way,
                "syncback_props": s.syncback_props,
                "code_only": s.code_only,
                "open_in_editor": s.open_in_editor,
                "prompts": format!("{:?}", s.prompts).to_lowercase(),
                "threshold": s.threshold,
                "ask_deletes": format!("{:?}", s.ask_deletes).to_lowercase(),
                "live_batch": s.live_batch,
                "diff_lines": s.diff_lines,
                "log_level": format!("{:?}", s.log_level).to_lowercase(),
            }
        }))
    }

    pub(crate) fn file_sync_mcp_status(&self, a: &J) -> J {
        let fs = &self.file_sync;
        let status = format!("{:?}", fs.status()).to_lowercase();
        let (_, text) = self.file_sync_status_text();
        let logs = a.get("log_lines").and_then(|v| v.as_u64()).unwrap_or(30) as usize;
        let log: Vec<J> = fs
            .log
            .iter()
            .rev()
            .take(logs)
            .rev()
            .map(|e| json!({ "at": e.at, "level": e.settings_label(), "text": e.text, "file": e.file, "status": e.status, "ok": e.ok }))
            .collect();
        let Some(att) = &fs.att else {
            return json!({
                "status": status,
                "summary": text,
                "attached": false,
                "remembered_for_this_place": self.file_sync_place_key().and_then(|(k, _)| fs.settings.remembered_for(&k).map(|r| r.project.display().to_string())),
                "log": log,
            });
        };
        let rel = |p: &std::path::Path| att.rel(p);
        let pending = fs.pending.as_ref().map(|p| {
            json!({
                "reason": format!("{:?}", p.reason).to_lowercase(),
                "message": p.reason.text(p.lines.len(), fs.settings.threshold),
                "creates": p.counts.0, "sets": p.counts.1, "deletes": p.counts.2,
                "changes": p.lines.iter().take(200).map(|l| line_json(l, &rel, false, 0)).collect::<Vec<_>>(),
                "notes": p.notes,
                "next": "file_sync_apply applies it (planned again against the files as they are now); file_sync_apply with skip=true drops it",
            })
        });
        let commits: Vec<J> = fs.commits.iter().map(|c| json!({ "script": c.path, "sent": c.sent, "conflict": c.conflict, "seconds": c.since.elapsed().as_secs_f32() })).collect();
        let verification = source_verification(self, att);
        let duplicate_folders = duplicate_folder_warnings(self, att);
        json!({
            "status": status,
            "summary": text,
            "attached": true,
            "project": att.st.file.display().to_string(),
            "place": att.place_label,
            "place_key": att.place_key,
            "live_team_create": att.live,
            "instances_from_files": att.st.map.len(),
            "changes_applied": att.applied,
            "seconds_since_last_sync": att.last_sync.as_ref().map(|(t, _)| t.elapsed().as_secs_f32()),
            "last_sync": att.last_sync.as_ref().map(|(_, s)| s.clone()),
            "waiting_for_play_to_stop": att.deferred.is_some(),
            "mappings": att.mappings.iter().map(|m| json!({ "place": m.place, "disk": m.disk, "in_place": m.has, "class": m.class, "files": m.files })).collect::<Vec<_>>(),
            "source_verification": verification,
            "duplicate_folder_warnings": duplicate_folders,
            "pending": pending,
            "live_script_commits": commits,
            "error": fs.error,
            "settings": {
                "on_attach": fs.settings.initial.key(),
                "two_way_sync": fs.settings.two_way,
                "keep_unknowns": fs.settings.keep_unknowns_for(att.live),
                "live_hydrate": fs.settings.hydrate,
                "prompts": format!("{:?}", fs.settings.prompts).to_lowercase(),
                "threshold": fs.settings.threshold,
            },
            "log": log,
        })
    }

    pub(crate) fn file_sync_mcp_diff(&mut self, a: &J) -> Result<J, String> {
        let with_diff = a.get("source_diffs").and_then(|v| v.as_bool()).unwrap_or(false);
        let limit = a.get("diff_lines").and_then(|v| v.as_u64()).unwrap_or(200) as usize;
        let lines = self.file_sync_drift().ok_or("No project is attached (file_sync_attach), or it can't be read")?;
        let att = self.file_sync.att.as_ref().unwrap();
        let rel = |p: &std::path::Path| att.rel(p);
        Ok(json!({
            "differences": lines.len(),
            "note": "What \"files win\" would change in the place now (nothing was changed). Instances inside mapped folders that no file describes are listed as `delete unknown` only when Keep Unknowns is off.",
            "changes": lines.iter().take(500).map(|l| line_json(l, &rel, with_diff, limit)).collect::<Vec<_>>(),
        }))
    }

    pub(crate) fn file_sync_mcp_attach(&mut self, a: &J) -> Result<J, String> {
        let p = a.get("project").and_then(|v| v.as_str()).ok_or("project: a *.project.json, a folder with one, or a plain Script Sync folder")?;
        let p = PathBuf::from(p);
        if !p.is_absolute() {
            return Err("\"project\" must be an absolute path".into());
        }
        let initial = match a.get("on_attach").and_then(|v| v.as_str()) {
            Some(s) => Initial::parse(s).ok_or("on_attach: \"preview\", \"files\" or \"place\"")?,
            None => self.file_sync.settings.initial,
        };
        let remember = a.get("remember").and_then(|v| v.as_bool()).unwrap_or(true);
        let before = self.file_sync.remember;
        self.file_sync.remember = remember;
        let r = self.file_sync_attach(&p, initial);
        self.file_sync.remember = before;
        let summary = r?;
        let mut out = self.file_sync_mcp_status(&json!({ "log_lines": 10 }));
        out["attached_now"] = json!(summary);
        Ok(out)
    }

    pub(crate) fn file_sync_mcp_apply(&mut self, a: &J) -> Result<J, String> {
        if self.file_sync.att.is_none() {
            return Err("No project is attached".into());
        }
        if a.get("skip").and_then(|v| v.as_bool()).unwrap_or(false) {
            if self.file_sync.pending.is_none() {
                return Err("Nothing is waiting".into());
            }
            self.file_sync_answer(false);
            return Ok(self.file_sync_mcp_status(&json!({ "log_lines": 5 })));
        }
        let all = a.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
        let log_from = self.file_sync.log.back().map_or(0, |e| e.id);
        if all {
            // The agent's own OK (the MCP gate asked the person when it should).
            self.file_sync.pending = None;
            self.file_sync_run(Scope::All, false, Some(Reason::Always));
            if self.file_sync.pending.is_none() {
                return Ok(json!({ "applied": 0, "note": "the place already has what the files have" }));
            }
        } else if self.file_sync.pending.is_none() {
            return Err("Nothing is waiting; pass all=true to make the place match every file now".into());
        }
        self.file_sync_answer(true);
        let applied: Vec<J> = self
            .file_sync
            .log
            .iter()
            .filter(|e| e.id > log_from)
            .map(|e| json!({ "level": e.settings_label(), "text": e.text, "file": e.file, "status": e.status }))
            .collect();
        let live = self.file_sync.att.as_ref().is_some_and(|a| a.live);
        Ok(json!({
            "log": applied,
            "next": if live { "Live place: script commits are followed in file_sync_status (live_script_commits); team_create_wait waits for the session to settle." } else { "" },
        }))
    }

    pub(crate) fn file_sync_mcp_detach(&mut self, a: &J) -> Result<J, String> {
        if self.file_sync.att.is_none() {
            return Err("No project is attached".into());
        }
        let forget = a.get("forget").and_then(|v| v.as_bool()).unwrap_or(false);
        self.file_sync_detach(forget);
        Ok(json!({ "detached": true, "forgotten": forget }))
    }
}

impl super::LogEntry {
    fn settings_label(&self) -> &'static str {
        match self.level {
            super::settings::LogLevel::Error => "error",
            super::settings::LogLevel::Warn => "warn",
            super::settings::LogLevel::Info => "info",
            super::settings::LogLevel::Verbose => "verbose",
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::app::{Harness, RustudioApp};

    #[test]
    fn mcp_file_sync_configure_updates_and_reports_settings() {
        let ctx = egui::Context::default();
        let mut app = RustudioApp::new_in(&ctx, None, None, None, Harness::test_empty(), false);
        let ed = &mut app.ed;
        let out = ed
            .file_sync_mcp_configure(&serde_json::json!({
                "on_attach": "files",
                "two_way": true,
                "syncback_props": true,
                "code_only": false,
                "prompts": "never",
                "threshold": 12,
                "ask_deletes": "never",
                "live_batch": 10,
                "log_level": "verbose"
            }))
            .unwrap();
        assert_eq!(out["settings"]["on_attach"], "files");
        assert_eq!(out["settings"]["two_way"], true);
        assert_eq!(out["settings"]["syncback_props"], true);
        assert_eq!(out["settings"]["prompts"], "never");
        assert_eq!(out["settings"]["threshold"], 12);
        assert_eq!(out["settings"]["ask_deletes"], "never");
        assert_eq!(out["settings"]["live_batch"], 10);
        assert!(ed.file_sync.settings.two_way);
        assert!(!ed.file_sync.settings.code_only);
        assert!(ed.file_sync_mcp_configure(&serde_json::json!({ "prompts": "sometimes" })).is_err());
        assert_eq!(ed.file_sync.settings.threshold, 12);
    }
}
