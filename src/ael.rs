//! In-process AEL access for projects that carry a `.ael/` specification.
//!
//! The engine is linked from the pinned AEL fork in Cargo.toml and cached per
//! repository on the UI thread. These functions are synchronous, so MCP tools
//! expose the smaller map / contract / check queries rather than streaming a
//! full scan for every keystroke.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ael_engine::{
    CheckOptions, ContextOptions, Engine, EngineConfig, EngineResult, SnippetOptions,
};
use serde_json::{json, Value as J};

use crate::app::Editor;

pub const AEL_PIN: &str = "nsawill1405/ael@8b81312479515916dca7e3b89e3728da44bef9e1";

thread_local! {
    static ENGINES: RefCell<HashMap<PathBuf, Engine>> = RefCell::new(HashMap::new());
}

fn envelope<T: serde::Serialize>(root: &Path, report: &T) -> Result<J, String> {
    let mut out = serde_json::to_value(report).map_err(|e| e.to_string())?;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("root".into(), json!(root.display().to_string()));
        obj.insert("engine".into(), json!(AEL_PIN));
    }
    Ok(out)
}

fn with_engine<T>(
    root: &Path,
    f: impl FnOnce(&mut Engine) -> EngineResult<T>,
) -> Result<T, String> {
    ENGINES.with(|engines| {
        let mut engines = engines.borrow_mut();
        if !engines.contains_key(root) {
            let engine = Engine::new(EngineConfig::new(root)).map_err(|e| e.to_string())?;
            engines.insert(root.to_path_buf(), engine);
        }
        let engine = engines.get_mut(root).expect("engine inserted");
        engine.refresh_if_stale().map_err(|e| e.to_string())?;
        f(engine).map_err(|e| e.to_string())
    })
}

fn require_root(ed: &Editor) -> Result<PathBuf, String> {
    crate::agent_context::ael_root(ed).ok_or_else(|| {
        "no .ael/ specification was found above the open project or place file".to_string()
    })
}

fn workspace_root(ed: &Editor) -> Option<PathBuf> {
    let start = crate::agent_context::project_root(ed)?;
    Some(crate::project::repo_root(&start))
}

pub fn status_json(ed: &Editor) -> J {
    let root = crate::agent_context::ael_root(ed);
    json!({
        "active": root.is_some(),
        "root": root.as_ref().map(|p| p.display().to_string()),
        "workspace_root": workspace_root(ed).map(|p| p.display().to_string()),
        "linked": AEL_PIN,
        "in_process": true,
        "missing": if root.is_none() { "open or attach a project inside a repository with .ael/ to enable AEL contracts and checks" } else { "" },
    })
}

pub fn map_json(ed: &Editor) -> Result<J, String> {
    let root = require_root(ed)?;
    let report = with_engine(&root, |engine| engine.map())?;
    envelope(&root, &report)
}

fn repo_path(root: &Path, input: &str) -> String {
    let input = input.trim().trim_start_matches("./");
    let path = Path::new(input);
    if path.is_absolute() {
        path.strip_prefix(root)
            .ok()
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    } else {
        input.replace('\\', "/")
    }
}

pub fn contract_json(ed: &Editor, paths: Vec<String>) -> Result<J, String> {
    if paths.is_empty() {
        return Err("paths: one or more repository files or folders".into());
    }
    let root = require_root(ed)?;
    let paths: Vec<String> = paths.iter().map(|p| repo_path(&root, p)).collect();
    let report = with_engine(&root, |engine| engine.edit_contracts(&paths))?;
    envelope(&root, &report)
}

pub fn context_json(ed: &Editor, queries: Vec<String>, snippets: bool) -> Result<J, String> {
    if queries.is_empty() {
        return Err("queries: one or more AEL entities, files or symbols".into());
    }
    let root = require_root(ed)?;
    let opts = ContextOptions {
        snippets: snippets.then_some(SnippetOptions::default()),
        scope: Default::default(),
    };
    let report = with_engine(&root, |engine| engine.context(&queries, &opts))?;
    envelope(&root, &report)
}

pub fn scan_json(ed: &Editor) -> Result<J, String> {
    let root = workspace_root(ed)
        .ok_or_else(|| "no open project, attached File Sync folder, or place file".to_string())?;
    let report = with_engine(&root, |engine| engine.scan())?;
    envelope(&root, &report)
}

pub fn check_json(ed: &Editor, strict: bool, depth: bool, only_new: bool) -> Result<J, String> {
    let root = require_root(ed)?;
    let opts = CheckOptions {
        strict,
        depth,
        only_new,
        // Accepting a read-only `.ael/` change is a user decision, never an
        // editor automation default.
        yes: false,
        base: None,
    };
    let report = with_engine(&root, |engine| engine.check(&opts))?;
    let mut out = envelope(&root, &report)?;
    out["passed"] = json!(report.passed());
    out["readonly_spec_violation"] = json!(report.is_readonly_spec_violation());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_process_engine_scans_an_empty_folder() {
        let dir = std::env::temp_dir().join(format!("rustudio-ael-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut engine = Engine::new(EngineConfig::new(&dir)).unwrap();
        let scan = engine.scan().unwrap();
        let json = serde_json::to_value(scan).unwrap();
        assert!(json.is_object());
        let _ = std::fs::remove_dir_all(dir);
    }
}
