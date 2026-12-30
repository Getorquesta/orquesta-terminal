use serde_json::{json, Value};
use std::sync::Arc;
use tauri::Emitter;

use crate::state::{AppState, DaemonInfo};

/// Resolve the orquesta-agent binary path.
///
/// `which()` alone is not enough: an app launched from the desktop (dock, .desktop
/// file, Spotlight) inherits a bare PATH that knows nothing about nvm, volta, fnm
/// or homebrew — so an `npm i -g orquesta-agent` that works fine in the user's
/// terminal is invisible here, and hook enrollment silently skips writing the
/// Claude hooks. So we also ask a login shell (same PATH as their terminal) and
/// finally look inside the version managers' install dirs ourselves.
pub fn resolve_orquesta_agent_bin() -> Option<String> {
    // Explicit override always wins.
    if let Ok(p) = std::env::var("ORQUESTA_AGENT_BIN") {
        if !p.is_empty() && std::path::Path::new(&p).exists() {
            return Some(p);
        }
    }

    if let Ok(path) = which::which("orquesta-agent") {
        return Some(path.to_string_lossy().to_string());
    }

    if let Some(path) = probe_login_shell() {
        return Some(path);
    }

    for dir in candidate_bin_dirs() {
        let candidate = dir.join(BIN_NAME);
        if candidate.exists() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }

    None
}

#[cfg(target_os = "windows")]
const BIN_NAME: &str = "orquesta-agent.cmd";
#[cfg(not(target_os = "windows"))]
const BIN_NAME: &str = "orquesta-agent";

/// Ask the user's login shell where the binary is — it sources their profile,
/// so nvm/volta/asdf shims are on its PATH even when ours is bare.
#[cfg(not(target_os = "windows"))]
fn probe_login_shell() -> Option<String> {
    use std::process::Command;

    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into());
    let out = Command::new(&shell)
        .args(["-lc", "command -v orquesta-agent"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_string();
    if path.is_empty() || !std::path::Path::new(&path).exists() {
        return None;
    }
    Some(path)
}

#[cfg(target_os = "windows")]
fn probe_login_shell() -> Option<String> {
    None
}

/// Directories a global npm install can land in, most specific first.
fn candidate_bin_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();

    if let Some(home) = dirs::home_dir() {
        for rel in [
            ".local/bin",
            ".npm-global/bin",
            ".npm-packages/bin",
            ".volta/bin",
            ".bun/bin",
            ".yarn/bin",
            "n/bin",
            "AppData/Roaming/npm",
        ] {
            dirs.push(home.join(rel));
        }

        // Version managers keep one bin dir per installed node — newest first.
        for (root, suffix) in [
            (home.join(".nvm/versions/node"), ""),
            (home.join(".local/share/fnm/node-versions"), "installation"),
            (home.join(".asdf/installs/nodejs"), ""),
        ] {
            let Ok(entries) = std::fs::read_dir(&root) else {
                continue;
            };
            let mut versions: Vec<std::path::PathBuf> =
                entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
            versions.sort();
            for version in versions.into_iter().rev() {
                dirs.push(version.join(suffix).join("bin"));
            }
        }
    }

    dirs.extend(
        ["/usr/local/bin", "/usr/bin", "/opt/homebrew/bin"]
            .iter()
            .map(std::path::PathBuf::from),
    );

    dirs
}

/// Check preflight status before starting a daemon.
///
/// Answers the takeover modal's one question: what would a second agent collide
/// with? So it LISTS the project's agents (dashboard's own online window) and
/// reports whether this machine already runs a daemon for it. It deliberately
/// does NOT mint an agent token — minting is a side effect, and a cancelled
/// pre-flight used to leave a stray `daemon-preflight` token on the project.
pub async fn preflight(
    api_url: &str,
    cli_token: &str,
    project_id: &str,
    state: &Arc<AppState>,
) -> Result<Value, String> {
    let local = {
        let daemons = state.daemons.lock().unwrap();
        daemons.get(project_id).map(|d| (d.running, d.pid))
    }; // MutexGuard dropped before any await
    let local_running = local.map(|(running, _)| running).unwrap_or(false);
    let local_pid = local.and_then(|(_, pid)| pid);

    let bin = resolve_orquesta_agent_bin();

    let base = if api_url.is_empty() {
        "https://getorquesta.com"
    } else {
        api_url
    };

    // Every failure below is REPORTED, never propagated: the modal offers
    // "you can still proceed", and an Err here would leave it spinning instead.
    let mut online: Vec<Value> = Vec::new();
    let mut error: Option<String> = None;

    if cli_token.is_empty() {
        error = Some("not signed in".into());
    } else {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;
        let resp = client
            .get(format!("{base}/api/orquesta-cli/projects/{project_id}/agents"))
            .header("Authorization", format!("Bearer {cli_token}"))
            .send()
            .await;
        match resp {
            Err(e) => error = Some(e.to_string()),
            Ok(r) if !r.status().is_success() => {
                error = Some(format!("HTTP {}", r.status().as_u16()));
            }
            Ok(r) => match r.json::<Value>().await {
                Err(e) => error = Some(e.to_string()),
                Ok(body) => {
                    let empty: Vec<Value> = Vec::new();
                    for a in body["agents"].as_array().unwrap_or(&empty) {
                        if a["online"] == Value::Bool(true) {
                            online.push(json!({
                                "id": a["id"],
                                "name": a["name"],
                                "lastSeen": a["lastSeen"],
                            }));
                        }
                    }
                }
            },
        }
    }

    if bin.is_none() {
        error = Some("orquesta-agent not found in PATH".into());
    }

    Ok(json!({
        "ok": error.is_none(),
        "projectId": project_id,
        "online": online,
        "localDaemon": { "running": local_running, "pid": local_pid },
        "bin": bin,
        "error": error,
    }))
}

/// Spawn orquesta-agent --daemon and pump its stdout/stderr to frontend.
pub async fn start_daemon(
    api_url: &str,
    cli_token: &str,
    project_id: &str,
    project_name: Option<&str>,
    cwd: Option<&str>,
    state: Arc<AppState>,
) -> Result<Value, String> {
    let bin = resolve_orquesta_agent_bin()
        .ok_or("orquesta-agent binary not found")?;

    // Mint a project-scoped token
    let base = if api_url.is_empty() {
        "https://getorquesta.com"
    } else {
        api_url
    };

    let client = crate::cloud::share_client()?;
    let token_resp = client
        .post(format!("{base}/api/orquesta-cli/projects/{project_id}/agent-token"))
        .header("Authorization", format!("Bearer {cli_token}"))
        .json(&json!({ "name": format!("daemon-{project_id}") }))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !token_resp.status().is_success() {
        return Err(format!("Failed to mint agent token: HTTP {}", token_resp.status()));
    }

    let token_body: Value = token_resp.json().await.map_err(|e| e.to_string())?;
    let oat_token = token_body["token"]
        .as_str()
        .ok_or("No token in response")?
        .to_string();
    let token_id = token_body["id"].as_str().unwrap_or("").to_string();
    let token_name = token_body["name"].as_str().unwrap_or("daemon").to_string();

    let work_dir = cwd
        .map(|s| s.to_string())
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().to_string_lossy().to_string());

    // Build command
    let mut cmd = tokio::process::Command::new(&bin);
    // The token goes by environment: argv is readable by every user (`ps`).
    cmd.arg("--daemon")
        .env("ORQUESTA_AGENT_TOKEN", &oat_token)
        .arg("--working-dir").arg(&work_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    if !base.contains("getorquesta.com") {
        cmd.arg("--api-url").arg(base);
    }

    let mut child = cmd.spawn().map_err(|e| format!("Failed to spawn daemon: {e}"))?;

    let pid = child.id();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    // Store daemon info
    {
        let mut daemons = state.daemons.lock().unwrap();
        daemons.insert(
            project_id.to_string(),
            DaemonInfo {
                project_id: project_id.to_string(),
                project_name: project_name.map(String::from),
                token_name,
                token_id: if token_id.is_empty() { None } else { Some(token_id) },
                cwd: work_dir,
                pid,
                started_at: now,
                log_tail: Vec::new(),
                running: true,
            },
        );
    }

    // Emit initial status
    state
        .app_handle
        .emit("daemon:status", json!({ "projectId": project_id, "running": true, "pid": pid }))
        .ok();

    // Pump stdout
    let state_out = Arc::clone(&state);
    let pid_out = project_id.to_string();
    if let Some(stdout) = child.stdout.take() {
        tauri::async_runtime::spawn(async move {
            use tokio::io::{AsyncBufReadExt, BufReader};
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                // Store in log_tail (last 100 lines)
                {
                    let mut daemons = state_out.daemons.lock().unwrap();
                    if let Some(d) = daemons.get_mut(&pid_out) {
                        d.log_tail.push(line.clone());
                        if d.log_tail.len() > 100 {
                            d.log_tail.remove(0);
                        }
                    }
                }
                state_out
                    .app_handle
                    .emit("daemon:log", json!({ "projectId": pid_out, "line": line }))
                    .ok();
            }
        });
    }

    // Pump stderr + watch for exit
    let state_err = Arc::clone(&state);
    let pid_err = project_id.to_string();
    if let Some(stderr) = child.stderr.take() {
        tauri::async_runtime::spawn(async move {
            use tokio::io::{AsyncBufReadExt, BufReader};
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                state_err
                    .app_handle
                    .emit("daemon:log", json!({ "projectId": pid_err, "line": line, "stderr": true }))
                    .ok();
            }
        });
    }

    // Watch for exit
    let state_exit = Arc::clone(&state);
    let pid_exit = project_id.to_string();
    tauri::async_runtime::spawn(async move {
        let _ = child.wait().await;
        {
            let mut daemons = state_exit.daemons.lock().unwrap();
            if let Some(d) = daemons.get_mut(&pid_exit) {
                d.running = false;
            }
        }
        state_exit
            .app_handle
            .emit("daemon:status", json!({ "projectId": pid_exit, "running": false }))
            .ok();
    });

    Ok(json!({
        "ok": true,
        "projectId": project_id,
        "pid": pid,
        "tokenName": token_body["name"],
        "message": match pid {
            Some(p) => format!("Agent started (pid {p})."),
            None => "Agent started.".to_string(),
        },
    }))
}

/// Signal a process tree to exit. `kill_on_drop` cannot do this for us: the
/// `Child` was moved into the exit-watch task, so dropping the map entry drops
/// nothing — the daemon kept running while the UI reported it stopped.
fn kill_pid(pid: u32) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let out = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .output();
    #[cfg(not(target_os = "windows"))]
    let out = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .output();

    match out {
        Ok(o) if o.status.success() => Ok(()),
        // Already gone counts as stopped.
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
            if err.contains("No such process") || err.contains("not found") {
                Ok(())
            } else {
                Err(err)
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Stop a running daemon.
pub fn stop_daemon(project_id: &str, state: &Arc<AppState>) -> Result<Value, String> {
    let pid = {
        let mut daemons = state.daemons.lock().unwrap();
        match daemons.remove(project_id) {
            Some(d) => d.pid,
            None => return Ok(json!({
                "ok": false,
                "reason": "not_found",
                "projectId": project_id,
                "message": "No local daemon is running for this project.",
            })),
        }
    };

    // A daemon we tracked but whose pid we never got: the entry is gone, so the
    // exit watcher will reap it — report stopped rather than leaving it listed.
    let killed = match pid {
        Some(p) => kill_pid(p),
        None => Ok(()),
    };
    state
        .app_handle
        .emit("daemon:status", json!({ "projectId": project_id, "running": false }))
        .ok();

    match killed {
        Ok(()) => Ok(json!({
            "ok": true,
            "projectId": project_id,
            "message": "Agent stopped.",
        })),
        Err(e) => Ok(json!({
            "ok": false,
            "projectId": project_id,
            "message": format!("Could not stop the agent: {e}"),
        })),
    }
}

/// Get status of one or all daemons.
pub fn daemon_status(project_id: Option<&str>, state: &Arc<AppState>) -> Value {
    let daemons = state.daemons.lock().unwrap();
    if let Some(pid) = project_id {
        if let Some(d) = daemons.get(pid) {
            json!({ "daemons": [d] })
        } else {
            json!({ "daemons": [] })
        }
    } else {
        let all: Vec<&DaemonInfo> = daemons.values().collect();
        json!({ "daemons": all })
    }
}

/// The CLIs `orquesta-agent adopt --cli` knows; anything else is `other`.
const ADOPT_CLIS: &[&str] = &["claude", "codex", "gemini", "kimi", "cursor", "kiro", "orquesta", "other"];

/// `--on` values adopt accepts: `microvm` or `host:<project slug or id>`.
/// `here` is not offered: on this machine the takeover above is the path.
fn adopt_target_ok(target: &str) -> bool {
    if target == "microvm" {
        return true;
    }
    match target.strip_prefix("host:") {
        Some(h) => h.len() <= 128 && h.starts_with(|c: char| c.is_ascii_alphanumeric()) && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        None => false,
    }
}

/// Move a pane's session to the Orquesta microVM or to another machine of the
/// org: runs `orquesta-agent adopt` in the pane's folder, which pushes a code
/// snapshot and files an adoption draft that a person approves in the
/// dashboard. Nothing is created until then, so this never starts anything.
///
/// The CLI token goes in the environment, never argv (it would show in `ps`);
/// the handoff summary goes on stdin.
#[allow(clippy::too_many_arguments)]
pub async fn adopt_session(
    api_url: &str,
    cli_token: &str,
    cwd: &str,
    target: &str,
    name: Option<&str>,
    summary: Option<&str>,
    cli: Option<&str>,
    session_id: Option<&str>,
) -> Result<Value, String> {
    if cli_token.is_empty() {
        return Err("not signed in".into());
    }
    if !adopt_target_ok(target) {
        return Err("target must be microvm or host:<project>".into());
    }
    if cwd.is_empty() || !std::path::Path::new(cwd).is_dir() {
        return Err("this pane has no working folder to move".into());
    }
    let summary = summary.map(str::trim).filter(|s| !s.is_empty());
    if target == "microvm" && summary.is_none() {
        return Err("the microVM continues from a handoff summary: write a few lines about where the work is".into());
    }
    let bin = resolve_orquesta_agent_bin().ok_or("orquesta-agent not found in PATH")?;
    let cli = cli
        .filter(|c| ADOPT_CLIS.contains(c))
        .unwrap_or("other");

    let mut cmd = tokio::process::Command::new(&bin);
    cmd.arg("adopt").arg("--on").arg(target).arg("--cli").arg(cli).arg("--json");
    if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.arg("--name").arg(n);
    }
    if summary.is_some() {
        cmd.arg("--summary-file").arg("-");
    }
    if cli == "claude" {
        if let Some(s) = session_id.filter(|s| s.len() == 36 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')) {
            cmd.arg("--session").arg(s);
        }
    }
    if !api_url.is_empty() {
        cmd.env("ORQUESTA_API_URL", api_url);
    }
    // adopt reads $ORQUESTA_TOKEN before any .orquesta.json, so the signed-in
    // account files it even in a folder bound to another project's token.
    cmd.env("ORQUESTA_TOKEN", cli_token)
        .env_remove("ORQUESTA_AGENT_TOKEN")
        .env_remove("ORQUESTA_API_KEY")
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|e| format!("Failed to run orquesta-agent adopt: {e}"))?;
    {
        use tokio::io::AsyncWriteExt;
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        if let Some(s) = summary {
            stdin.write_all(s.as_bytes()).await.map_err(|e| e.to_string())?;
        }
        drop(stdin);
    }
    // Pushing the snapshot is a git push: give a slow link room, not forever.
    let out = tokio::time::timeout(std::time::Duration::from_secs(600), child.wait_with_output())
        .await
        .map_err(|_| "orquesta-agent adopt took more than 10 minutes".to_string())?
        .map_err(|e| e.to_string())?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let last = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("orquesta-agent adopt failed")
            .trim()
            .trim_start_matches("orquesta-agent adopt: ")
            .to_string();
        return Err(last);
    }
    let parsed = stdout
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .ok_or("orquesta-agent adopt gave no result (needs orquesta-agent 0.2.311 or newer)")?;
    let approve_url = parsed["approveUrl"].as_str().unwrap_or_default().to_string();
    if approve_url.is_empty() {
        return Err("orquesta-agent adopt gave no approve link".into());
    }
    // The notes adopt printed (env files left out, transcript too large…) are
    // worth showing next to the link.
    let notes: Vec<String> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('[') && !l.starts_with("Pushing a snapshot"))
        .take(6)
        .map(String::from)
        .collect();
    Ok(json!({
        "ok": true,
        "id": parsed["id"],
        "approveUrl": approve_url,
        "expiresAt": parsed["expiresAt"],
        "target": target,
        "notes": notes,
    }))
}

#[cfg(test)]
mod adopt_tests {
    use super::adopt_target_ok;

    #[test]
    fn targets() {
        assert!(adopt_target_ok("microvm"));
        assert!(adopt_target_ok("host:notlogin"));
        assert!(adopt_target_ok("host:5a96a667-3d99-4f2a-b483-dd1216a42b26"));
        assert!(!adopt_target_ok("here"));
        assert!(!adopt_target_ok("host:"));
        assert!(!adopt_target_ok("host:a b"));
        assert!(!adopt_target_ok("host:--json"));
        assert!(!adopt_target_ok("--on"));
    }
}
