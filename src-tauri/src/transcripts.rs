//! Claude transcripts and session bundle files — "resume on another machine".
//!
//! A claude pane resumes its conversation from
//! `~/.claude/projects/<slug(cwd)>/<conversationId>.jsonl`. To open a saved
//! session on another computer, the export reads that transcript (the webview
//! redacts it and packs it into a bundle file the user saves), and the import
//! writes it back under the slug of the folder the pane will run in there.
//!
//! The file dialogs live here too, because the dialog/fs plugins are not
//! exposed over IPC (see capabilities/default.json): the webview only ever
//! gets the content of a file the user picked, never a path of its choosing.

use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

/// A transcript larger than this is left out of a bundle.
pub const MAX_TRANSCRIPT_BYTES: u64 = 25 * 1024 * 1024;
/// A bundle file larger than this is refused on import.
pub const MAX_BUNDLE_BYTES: u64 = 80 * 1024 * 1024;

/// Claude Code's project folder name for `cwd`: every character that is not
/// an ASCII letter or digit becomes `-` (`/home/kai` → `-home-kai`,
/// `C:\Users\kai` → `C--Users-kai`).
pub fn project_slug(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn is_uuid(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok() && id.len() == 36
}

pub fn projects_root() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".claude").join("projects"))
}

/// The newest `<id>.jsonl` under any project folder of `root`.
pub fn find_transcript(root: &Path, id: &str) -> Option<PathBuf> {
    if !is_uuid(id) {
        return None;
    }
    let file = format!("{id}.jsonl");
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join(&file))
        .filter(|p| p.is_file())
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
}

/// `file` as a real path, only if it is a transcript of `root`: a regular
/// `<project>/<session>.jsonl` once every symlink is resolved. The webview sends
/// this path back from the session list, so it is checked, not trusted.
pub fn resolve_transcript(root: &Path, file: &str) -> Result<PathBuf, String> {
    let denied = || "not a Claude session file".to_string();
    let root = root.canonicalize().map_err(|_| denied())?;
    let path = Path::new(file).canonicalize().map_err(|_| denied())?;
    let inside = path.parent().and_then(Path::parent) == Some(root.as_path());
    if inside && path.extension().is_some_and(|e| e == "jsonl") && path.is_file() {
        Ok(path)
    } else {
        Err(denied())
    }
}

/// The first `cwd` a transcript records (the folder claude ran in).
pub fn transcript_cwd(content: &str) -> Option<String> {
    content.lines().take(200).find_map(|line| {
        let v: Value = serde_json::from_str(line).ok()?;
        v.get("cwd")?.as_str().map(str::to_string)
    })
}

pub fn read_transcript(root: &Path, id: &str) -> Result<Value, String> {
    if !is_uuid(id) {
        return Err("not a conversation id".into());
    }
    let Some(path) = find_transcript(root, id) else {
        return Ok(json!({ "found": false }));
    };
    let bytes = path.metadata().map(|m| m.len()).unwrap_or(0);
    if bytes > MAX_TRANSCRIPT_BYTES {
        return Ok(json!({ "found": true, "tooLarge": true, "bytes": bytes }));
    }
    let content = std::fs::read_to_string(&path).map_err(|e| format!("read failed: {e}"))?;
    Ok(json!({
        "found": true,
        "bytes": bytes,
        "cwd": transcript_cwd(&content),
        "content": content,
    }))
}

/// Write an imported transcript as `<root>/<slug(cwd)>/<id>.jsonl`.
///
/// Never overwrites: if this conversation already exists anywhere on this
/// machine, the local copy wins and `existed: true` comes back. Every line must
/// be a JSON object, so a bundle cannot drop arbitrary bytes into ~/.claude.
pub fn write_transcript(root: &Path, id: &str, cwd: &str, content: &str) -> Result<Value, String> {
    if !is_uuid(id) {
        return Err("not a conversation id".into());
    }
    if cwd.trim().is_empty() {
        return Err("empty folder".into());
    }
    if content.len() as u64 > MAX_TRANSCRIPT_BYTES {
        return Err("transcript too large".into());
    }
    for (n, line) in content.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(line) {
            Ok(Value::Object(_)) => {}
            _ => return Err(format!("line {} is not a JSON object", n + 1)),
        }
    }
    if let Some(existing) = find_transcript(root, id) {
        return Ok(json!({ "ok": true, "existed": true, "path": existing.to_string_lossy() }));
    }
    let dir = root.join(project_slug(cwd));
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir failed: {e}"))?;
    let path = dir.join(format!("{id}.jsonl"));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&path).map_err(|e| format!("write failed: {e}"))?;
    f.write_all(content.as_bytes()).map_err(|e| format!("write failed: {e}"))?;
    Ok(json!({ "ok": true, "existed": false, "path": path.to_string_lossy() }))
}

// ── Tauri commands ────────────────────────────────────────────────────────────

#[tauri::command]
pub fn claude_transcript_read(conversation_id: String) -> Result<Value, String> {
    let root = projects_root().ok_or("no home folder")?;
    read_transcript(&root, &conversation_id)
}

#[tauri::command]
pub fn claude_transcript_write(
    conversation_id: String,
    cwd: Option<String>,
    content: String,
) -> Result<Value, String> {
    let root = projects_root().ok_or("no home folder")?;
    let cwd = cwd
        .filter(|c| !c.trim().is_empty())
        .or_else(|| dirs::home_dir().map(|h| h.to_string_lossy().to_string()))
        .ok_or("no folder")?;
    write_transcript(&root, &conversation_id, &cwd, &content)
}

/// Home folder plus which of `paths` exist here — for the import's folder map.
#[tauri::command]
pub fn session_paths_info(paths: Vec<String>) -> Value {
    let home = dirs::home_dir().map(|h| h.to_string_lossy().to_string());
    let exists: Vec<bool> = paths.iter().map(|p| Path::new(p).is_dir()).collect();
    json!({ "home": home, "exists": exists })
}

/// Ask where to save a bundle, then write `content` there.
#[tauri::command]
pub async fn session_bundle_save(
    app: tauri::AppHandle,
    file_name: String,
    content: String,
) -> Result<Value, String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut dialog = app
        .dialog()
        .file()
        .add_filter("Orquesta session", &["orqsession"])
        .set_file_name(&file_name);
    if let Some(home) = dirs::home_dir() {
        dialog = dialog.set_directory(home);
    }
    dialog.save_file(move |p| {
        let _ = tx.send(p);
    });
    let Ok(Some(picked)) = rx.await else {
        return Ok(json!({ "ok": false, "cancelled": true }));
    };
    let path = picked.into_path().map_err(|e| e.to_string())?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&path).map_err(|e| format!("write failed: {e}"))?;
    f.write_all(content.as_bytes()).map_err(|e| format!("write failed: {e}"))?;
    Ok(json!({ "ok": true, "path": path.to_string_lossy() }))
}

/// Ask for a bundle file and return its content.
#[tauri::command]
pub async fn session_bundle_open(app: tauri::AppHandle) -> Result<Value, String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut dialog = app
        .dialog()
        .file()
        .add_filter("Orquesta session", &["orqsession", "json"]);
    if let Some(home) = dirs::home_dir() {
        dialog = dialog.set_directory(home);
    }
    dialog.pick_file(move |p| {
        let _ = tx.send(p);
    });
    let Ok(Some(picked)) = rx.await else {
        return Ok(json!({ "ok": false, "cancelled": true }));
    };
    let path = picked.into_path().map_err(|e| e.to_string())?;
    let bytes = path.metadata().map(|m| m.len()).unwrap_or(0);
    if bytes > MAX_BUNDLE_BYTES {
        return Err(format!("file is too large ({} MB)", bytes / 1024 / 1024));
    }
    let content = std::fs::read_to_string(&path).map_err(|e| format!("read failed: {e}"))?;
    Ok(json!({ "ok": true, "path": path.to_string_lossy(), "content": content }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "1cfc4cef-d375-433e-bb66-3d4542211c57";

    fn tmp_root(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("orq-transcripts-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn only_transcripts_can_be_attached() {
        let base = tmp_root("attach");
        let root = base.join("projects");
        let project = root.join("-srv-app");
        std::fs::create_dir_all(project.join("sub")).unwrap();
        let ok = project.join(format!("{ID}.jsonl"));
        std::fs::write(&ok, "{}\n").unwrap();
        std::fs::write(project.join("notes.txt"), "x").unwrap();
        std::fs::write(project.join("sub").join("deep.jsonl"), "x").unwrap();
        std::fs::write(base.join("secret.jsonl"), "x").unwrap();
        let attach = |p: &Path| resolve_transcript(&root, p.to_str().unwrap());

        assert_eq!(attach(&ok).unwrap(), ok.canonicalize().unwrap());
        assert!(attach(&project.join("notes.txt")).is_err());
        assert!(attach(&project.join("sub").join("deep.jsonl")).is_err());
        assert!(attach(&base.join("secret.jsonl")).is_err());
        assert!(attach(&project.join("../../secret.jsonl")).is_err());
        assert!(attach(&project.join("missing.jsonl")).is_err());
        assert!(attach(&project).is_err());
        #[cfg(unix)]
        {
            let link = project.join("link.jsonl");
            std::os::unix::fs::symlink(base.join("secret.jsonl"), &link).unwrap();
            assert!(attach(&link).is_err());
        }
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn slug_matches_claude_code() {
        assert_eq!(project_slug("/home/kai"), "-home-kai");
        assert_eq!(project_slug("/home/kai/my.repo_x"), "-home-kai-my-repo-x");
        assert_eq!(project_slug("C:\\Users\\kai"), "C--Users-kai");
    }

    #[test]
    fn write_then_read_round_trip() {
        let root = tmp_root("rt");
        let content = "{\"type\":\"user\",\"cwd\":\"/srv/app\"}\n{\"type\":\"assistant\"}\n";
        let r = write_transcript(&root, ID, "/srv/app", content).unwrap();
        assert_eq!(r["existed"], false);
        assert!(root.join("-srv-app").join(format!("{ID}.jsonl")).is_file());
        let back = read_transcript(&root, ID).unwrap();
        assert_eq!(back["found"], true);
        assert_eq!(back["content"], content);
        assert_eq!(back["cwd"], "/srv/app");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn write_never_overwrites_an_existing_conversation() {
        let root = tmp_root("ow");
        std::fs::create_dir_all(root.join("-elsewhere")).unwrap();
        std::fs::write(root.join("-elsewhere").join(format!("{ID}.jsonl")), "{\"local\":1}\n").unwrap();
        let r = write_transcript(&root, ID, "/srv/app", "{\"imported\":1}\n").unwrap();
        assert_eq!(r["existed"], true);
        assert!(!root.join("-srv-app").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn write_rejects_bad_ids_and_non_json() {
        let root = tmp_root("bad");
        assert!(write_transcript(&root, "../../etc/passwd", "/x", "{}").is_err());
        assert!(write_transcript(&root, ID, "/x", "{}\nnot json\n").is_err());
        assert!(write_transcript(&root, ID, "/x", "[1,2]\n").is_err());
        assert!(read_transcript(&root, "nope").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_transcript_is_not_found() {
        let root = tmp_root("missing");
        assert_eq!(read_transcript(&root, ID).unwrap()["found"], false);
        let _ = std::fs::remove_dir_all(&root);
    }
}
