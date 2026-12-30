use serde_json::{json, Value};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, State};

use crate::cloud;
use crate::state::AppState;

// ── PTY Commands ──────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn session_start(
    session_id: String,
    cli_type: Option<String>,
    rows: Option<u16>,
    cols: Option<u16>,
    cwd: Option<String>,
    resume_id: Option<String>,
    skip_permissions: Option<bool>,
    extra_args: Option<Vec<String>>,
    hosted_user_id: Option<String>,
    hosted_api_url: Option<String>,
    hosted_project_id: Option<String>,
    hosted_project_name: Option<String>,
    state: State<'_, Arc<AppState>>,
) -> Result<Value, String> {
    crate::pty::spawn_session(
        session_id,
        cli_type.unwrap_or_else(|| "shell".into()),
        rows.unwrap_or(24),
        cols.unwrap_or(80),
        cwd,
        resume_id,
        // Default to skipping permission prompts (the app's long-standing behaviour)
        // when Settings hasn't said otherwise.
        skip_permissions.unwrap_or(true),
        extra_args.unwrap_or_default(),
        hosted_user_id,
        hosted_api_url,
        hosted_project_id,
        hosted_project_name,
        Arc::clone(&state),
    )
    .await
}

#[tauri::command]
pub fn session_input(
    session_id: String,
    data: String,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    crate::pty::write_session(&session_id, &data, &state)
}

#[tauri::command]
pub fn session_resize(
    session_id: String,
    rows: u16,
    cols: u16,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    crate::pty::resize_session(&session_id, cols, rows, &state)
}

#[tauri::command]
pub fn session_end(
    session_id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    crate::pty::kill_session(&session_id, &state)
}

#[tauri::command]
pub fn session_force_end(
    session_id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    crate::pty::kill_session(&session_id, &state)
}

// ── Filesystem Commands ───────────────────────────────────────────────────────

#[tauri::command]
pub async fn fs_list_dir(
    path: Option<String>,
    state: State<'_, Arc<AppState>>,
) -> Result<Value, String> {
    let result = crate::fs::list_dir(path).await?;
    // Also emit event for backward-compat with fire-and-listen pattern
    state
        .app_handle
        .emit("fs:list-dir-result", result.clone())
        .ok();
    Ok(result)
}

#[tauri::command]
pub async fn fs_native_pick(
    app: AppHandle,
    start_dir: Option<String>,
) -> Result<Value, String> {
    use tauri_plugin_dialog::DialogExt;
    use tokio::sync::oneshot;

    let home = dirs::home_dir()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let start = start_dir.unwrap_or(home);

    let (tx, rx) = oneshot::channel();

    app.dialog()
        .file()
        .set_directory(&start)
        .pick_folder(move |path| {
            let _ = tx.send(path);
        });

    match rx.await {
        Ok(Some(p)) => Ok(json!({
            "ok": true,
            "path": p.to_string(),
            "available": true,
        })),
        _ => Ok(json!({
            "ok": false,
            "path": null,
            "available": true,
        })),
    }
}

// ── Git (pane header status, worktree per pane, review diff) ─────────────────

#[tauri::command]
pub async fn git_info(cwd: String) -> Result<Value, String> {
    crate::git::info(&cwd).await
}

#[tauri::command]
pub async fn git_worktree_create(cwd: String, name: Option<String>) -> Result<Value, String> {
    crate::git::worktree_create(&cwd, name).await
}

#[tauri::command]
pub async fn git_worktree_remove(path: String, force: Option<bool>) -> Result<Value, String> {
    crate::git::worktree_remove(&path, force.unwrap_or(false)).await
}

#[tauri::command]
pub async fn git_diff(cwd: String, base: Option<String>) -> Result<Value, String> {
    crate::git::diff(&cwd, base).await
}

// ── Hook Enrollment ───────────────────────────────────────────────────────────

#[tauri::command]
pub async fn hook_status(cwd: Option<String>) -> Result<Value, String> {
    let dir = hook_target_dir(cwd.as_deref());
    let orquesta_json = dir.join(".orquesta.json");

    match tokio::fs::read_to_string(&orquesta_json).await {
        Ok(raw) => {
            let cfg: Value = serde_json::from_str(&raw).unwrap_or_default();
            Ok(json!({
                "configured": true,
                "cwd": dir.to_string_lossy(),
                "projectId": cfg["projectId"],
                "projectName": cfg["projectName"],
                "apiUrl": cfg["apiUrl"],
            }))
        }
        Err(_) => Ok(json!({
            "configured": false,
            "cwd": dir.to_string_lossy(),
        })),
    }
}

#[tauri::command]
pub async fn hook_init_project(
    token: String,
    api_url: Option<String>,
    project_id: String,
    project_name: Option<String>,
    cwd: Option<String>,
) -> Result<Value, String> {
    let dir = hook_target_dir(cwd.as_deref());

    // Guard: do not enroll $HOME, however the path to it is spelled
    if is_home(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        return Ok(json!({
            "ok": false,
            "message": "Cannot enroll home directory — open this terminal in the project folder first.",
        }));
    }

    let api_url = api_url.unwrap_or_else(|| "https://getorquesta.com".into());

    // Write .orquesta.json
    let config = json!({
        "projectId": project_id,
        "projectName": project_name,
        "token": token,
        "apiUrl": api_url,
    });
    let orquesta_json = dir.join(".orquesta.json");
    write_private(&orquesta_json, &(serde_json::to_string_pretty(&config).unwrap() + "\n"))
        .map_err(|e| e.to_string())?;

    // .gitignore
    let gitignore_path = dir.join(".gitignore");
    let existing = tokio::fs::read_to_string(&gitignore_path)
        .await
        .unwrap_or_default();
    if !existing.contains(".orquesta.json") {
        let entry = "\n# Orquesta hook config (contains token)\n.orquesta.json\n";
        tokio::fs::write(&gitignore_path, existing + entry)
            .await
            .ok();
    }

    // .claude/settings.json — only if orquesta-agent is available
    let bin = crate::daemon::resolve_orquesta_agent_bin();
    let claude_hooked = if let Some(bin_path) = &bin {
        let claude_dir = dir.join(".claude");
        tokio::fs::create_dir_all(&claude_dir)
            .await
            .map_err(|e| e.to_string())?;

        let settings_path = claude_dir.join("settings.json");
        let raw = tokio::fs::read_to_string(&settings_path)
            .await
            .unwrap_or_else(|_| "{}".into());
        let mut settings: Value = serde_json::from_str(&raw).unwrap_or(json!({}));

        if !settings.is_object() {
            settings = json!({});
        }
        if !settings["hooks"].is_object() {
            settings["hooks"] = json!({});
        }
        let hooks = settings["hooks"].as_object_mut().unwrap();

        let hook_cmd = |event: &str| format!("{} hook {}", bin_path, event);
        let entries = [
            ("UserPromptSubmit", json!([{ "hooks": [{ "type": "command", "command": hook_cmd("prompt-submit") }] }])),
            ("PostToolUse", json!([{ "matcher": "Edit|Write|Bash|Read|Glob|Grep", "hooks": [{ "type": "command", "command": hook_cmd("tool-use"), "async": true }] }])),
            ("Stop", json!([{ "hooks": [{ "type": "command", "command": hook_cmd("stop") }] }])),
        ];

        // Merge, never replace: another tool (TrustOps, a user's own script) may
        // already own this event. Skipping the whole event when it exists — the
        // old behaviour — is why a project with a TrustOps PostToolUse hook never
        // reported tool use to the dashboard.
        for (event, entry) in &entries {
            match hooks.get_mut(*event).and_then(|v| v.as_array_mut()) {
                Some(existing) => {
                    let already = existing.iter().any(|e| {
                        e["hooks"]
                            .as_array()
                            .map(|hs| {
                                hs.iter().any(|h| {
                                    h["command"]
                                        .as_str()
                                        .map(|c| c.contains("orquesta-agent hook"))
                                        .unwrap_or(false)
                                })
                            })
                            .unwrap_or(false)
                    });
                    if !already {
                        existing.extend(entry.as_array().cloned().unwrap_or_default());
                    }
                }
                None => {
                    hooks.insert(event.to_string(), entry.clone());
                }
            }
        }

        tokio::fs::write(&settings_path, serde_json::to_string_pretty(&settings).unwrap() + "\n")
            .await
            .map_err(|e| e.to_string())?;

        true
    } else {
        false
    };

    let msg = if claude_hooked {
        format!(
            "Hooked \"{}\" — restart the CLI in this pane so prompts start logging.",
            project_name.as_deref().unwrap_or(&project_id)
        )
    } else {
        format!(
            "Enrolled \"{}\" for orquesta-cli. Install orquesta-agent to also log claude prompts.",
            project_name.as_deref().unwrap_or(&project_id)
        )
    };

    Ok(json!({
        "ok": true,
        "cwd": dir.to_string_lossy(),
        "message": msg,
        "configured": true,
        "projectId": project_id,
        "projectName": project_name,
        "claudeHooked": claude_hooked,
    }))
}

/// Replace `path` with a file only this user can read. The new file is renamed
/// into place, so a link at `path` is replaced, never written through.
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let tmp = std::path::PathBuf::from(tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .and_then(|_| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

fn is_home(dir: &std::path::Path) -> std::io::Result<bool> {
    let real = dir.canonicalize()?;
    Ok(dirs::home_dir().and_then(|h| h.canonicalize().ok()).is_some_and(|h| h == real))
}

fn hook_target_dir(cwd: Option<&str>) -> std::path::PathBuf {
    cwd.map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
}

// ── Terminal Sharing ──────────────────────────────────────────────────────────

#[tauri::command]
pub async fn terminal_share(
    session_id: String,
    project_id: String,
    api_url: String,
    cli_token: String,
    cli_type: Option<String>,
    cwd: Option<String>,
    label: Option<String>,
    allow_control: Option<bool>,
    state: State<'_, Arc<AppState>>,
) -> Result<Value, String> {
    use crate::state::SharedTerminalInfo;

    let cli_type_str = cli_type.unwrap_or_else(|| "shell".into());
    let channel = format!("agent:project-{project_id}");

    let info = SharedTerminalInfo {
        session_id: session_id.clone(),
        project_id: project_id.clone(),
        channel: channel.clone(),
        api_url: api_url.clone(),
        cli_token: cli_token.clone(),
        cli_type: cli_type_str.clone(),
        cwd: cwd.clone(),
        label: label.clone(),
        allow_control: allow_control.unwrap_or(false),
        buffer: String::new(),
    };

    {
        let mut shared = state.shared_terminals.lock().unwrap();
        shared.insert(session_id.clone(), info);
    }

    // Phase 5: Connect to cloud WebSocket and subscribe to the project channel
    let state_arc = Arc::clone(&state);
    let conn_result = crate::cloud::get_or_create_share_conn(
        &api_url,
        &cli_token,
        &project_id,
        &session_id,
        &state_arc,
    )
    .await;

    // Phase 5: Register the share via REST API (best-effort; don't fail the whole call)
    let registered = crate::cloud::register_share(
        &api_url,
        &cli_token,
        &project_id,
        &session_id,
        label.as_deref(),
        &cli_type_str,
        cwd.as_deref(),
        allow_control.unwrap_or(false),
    )
    .await;
    // Without its row the dashboard does not list this terminal: say why.
    if let Err(e) = &registered {
        eprintln!("[share] {session_id}: {e}");
    }

    // Phase 5: Emit session:started on the cloud channel
    {
        let key = crate::cloud::conn_key(&api_url, &cli_token, &project_id);
        let frame = crate::cloud::socketio_frame(&json!(["broadcast", {
            "channel": channel,
            "event": "session:started",
            "payload": { "sessionId": session_id, "label": label, "cliType": cli_type_str },
            "self": false,
        }]));
        let tx_opt = {
            let conns = state.cloud_conns.lock().unwrap();
            conns.get(&key).map(|c| c.tx.clone())
        };
        if let Some(tx) = tx_opt {
            let _ = tx.send(frame).await;
        }
    }

    // Emit share-status to frontend
    state
        .app_handle
        .emit(
            "terminal:share-status",
            json!({
                "sessionId": session_id,
                "shared": true,
                "projectId": project_id,
                "connected": conn_result.is_ok(),
                "registered": registered.is_ok(),
            }),
        )
        .ok();

    Ok(json!({
        "ok": true,
        "sessionId": session_id,
        "channel": channel,
        "projectId": project_id,
    }))
}

#[tauri::command]
pub async fn terminal_unshare(
    session_id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    // Phase 5: broadcast ended + REST PATCH + cleanup
    crate::cloud::stop_share(&session_id, &Arc::clone(&state)).await?;

    state
        .app_handle
        .emit(
            "terminal:share-status",
            json!({ "sessionId": session_id, "shared": false }),
        )
        .ok();

    Ok(())
}

#[tauri::command]
pub async fn terminal_share_control(
    session_id: String,
    allow_control: bool,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    // Flip it locally (this is what gates remote input), then mirror it to the
    // cloud row — otherwise the dashboard kept showing "view-only" and the
    // viewer never got its compose bar.
    let target = {
        let mut shared = state.shared_terminals.lock().unwrap();
        match shared.get_mut(&session_id) {
            Some(info) => {
                info.allow_control = allow_control;
                Some((
                    info.api_url.clone(),
                    info.cli_token.clone(),
                    info.project_id.clone(),
                ))
            }
            None => None,
        }
    };

    if let Some((api_url, cli_token, project_id)) = target {
        let _ = crate::cloud::patch_share(
            &api_url,
            &cli_token,
            &project_id,
            &session_id,
            Some(allow_control),
            None,
        )
        .await;
    }

    Ok(())
}

#[tauri::command]
pub fn terminal_cursor(
    session_id: String,
    id: String,
    name: String,
    color: String,
    x: f64,
    y: f64,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    // Update viewer tracking
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    {
        let mut viewers = state.session_viewers.lock().unwrap();
        let session_viewers = viewers.entry(session_id.clone()).or_default();
        session_viewers.insert(id.clone(), (name.clone(), now));
    }

    crate::cloud::maybe_broadcast_cursor(&session_id, &id, &name, &color, x, y, &state);
    Ok(())
}

// ── Daemon Commands ───────────────────────────────────────────────────────────

#[tauri::command]
pub async fn daemon_preflight(
    api_url: Option<String>,
    cli_token: String,
    project_id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<Value, String> {
    crate::daemon::preflight(
        &api_url.unwrap_or_default(),
        &cli_token,
        &project_id,
        &state,
    )
    .await
}

#[tauri::command]
pub async fn daemon_start(
    api_url: Option<String>,
    cli_token: String,
    project_id: String,
    project_name: Option<String>,
    cwd: Option<String>,
    state: State<'_, Arc<AppState>>,
) -> Result<Value, String> {
    crate::daemon::start_daemon(
        &api_url.unwrap_or_default(),
        &cli_token,
        &project_id,
        project_name.as_deref(),
        cwd.as_deref(),
        Arc::clone(&state),
    )
    .await
}

/// Move a pane's session to the microVM or another machine (adoption draft).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn daemon_adopt(
    api_url: Option<String>,
    cli_token: String,
    cwd: String,
    target: String,
    name: Option<String>,
    summary: Option<String>,
    cli: Option<String>,
    session_id: Option<String>,
) -> Result<Value, String> {
    crate::daemon::adopt_session(
        &api_url.unwrap_or_default(),
        &cli_token,
        &cwd,
        &target,
        name.as_deref(),
        summary.as_deref(),
        cli.as_deref(),
        session_id.as_deref(),
    )
    .await
}

#[tauri::command]
pub fn daemon_stop(
    project_id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<Value, String> {
    crate::daemon::stop_daemon(&project_id, &state)
}

#[tauri::command]
pub fn daemon_status_request(
    project_id: Option<String>,
    state: State<'_, Arc<AppState>>,
) -> Result<Value, String> {
    Ok(crate::daemon::daemon_status(project_id.as_deref(), &state))
}

// ── External Sessions ─────────────────────────────────────────────────────────

#[tauri::command]
pub async fn sessions_external_list() -> Result<Value, String> {
    crate::agent::list_external_sessions().await
}

#[tauri::command]
pub async fn sessions_external_attach(
    session_id: String,
    file: String,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    crate::agent::attach_external_session(session_id, file, Arc::clone(&state)).await
}

#[tauri::command]
pub fn sessions_external_detach(
    session_id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    crate::agent::detach_external_session(&session_id, &state);
    Ok(())
}

// ── Remote Sessions ───────────────────────────────────────────────────────────

/// (connection, channel) for a live remote session, or None once it is gone.
fn remote_target(session_id: &str, state: &Arc<AppState>) -> Option<(String, String)> {
    let remote_sessions = state.remote_sessions.lock().unwrap();
    remote_sessions
        .get(session_id)
        .map(|s| (s.conn_key.clone(), s.channel.clone()))
}

#[tauri::command]
pub async fn remote_list_agents(
    api_url: Option<String>,
    token: String,
    project_id: String,
) -> Result<Value, String> {
    let base = api_url.unwrap_or_else(|| "https://getorquesta.com".into());
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(format!("{base}/api/orquesta-cli/projects/{project_id}/agents"))
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    // A server without this route answers 404 with an HTML page, which used to
    // blow up in json() and reach the user as a bare "Failed to list agents".
    // Report what actually happened instead.
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    let body: Option<Value> = serde_json::from_str(&text).ok();
    if !status.is_success() {
        let msg = body
            .as_ref()
            .and_then(|b| b["error"].as_str().map(str::to_string))
            .unwrap_or_else(|| match status.as_u16() {
                404 => format!("{base} has no agents API — the server needs updating"),
                401 | 403 => "Not authorized for this project — sign in again".into(),
                code => format!("Server returned {code}"),
            });
        return Ok(json!({ "ok": false, "error": msg }));
    }
    // 200 with a body we can't read — a login page from a proxy, say. Without
    // this it fell through as `{}`, and the UI printed the same generic line
    // this whole function exists to avoid.
    match body {
        Some(b) => Ok(b),
        None => Ok(json!({
            "ok": false,
            "error": format!("{base} answered {} with something that isn't JSON", status.as_u16()),
        })),
    }
}

#[tauri::command]
pub async fn remote_start(
    api_url: Option<String>,
    token: String,
    project_id: String,
    cols: Option<u16>,
    rows: Option<u16>,
    target_agent_token_id: Option<String>,
    working_directory: Option<String>,
    resume: Option<bool>,
    state: State<'_, Arc<AppState>>,
) -> Result<Value, String> {
    let base = api_url.unwrap_or_else(|| "https://getorquesta.com".into());
    let session_id = format!("remote-{}", uuid::Uuid::new_v4());

    // Connect (or reuse) the cloud WebSocket for the viewer side
    let conn_key = cloud::get_or_create_remote_conn(
        &base, &token, &project_id, &session_id, &state,
    )
    .await?;

    // Ask the remote agent to start a session. Every agent on the project's
    // channel sees this; `targetAgentTokenId` is what makes the chosen one act.
    let channel = cloud::agent_channel(&project_id);
    cloud::remote_send(
        &conn_key,
        &channel,
        "session:start",
        json!({
            "sessionId": session_id,
            "projectId": project_id,
            "cols": cols.unwrap_or(220),
            "rows": rows.unwrap_or(50),
            "targetAgentTokenId": target_agent_token_id,
            "workingDirectory": working_directory,
            "resume": resume.unwrap_or(false),
        }),
        &state,
    )
    .await?;

    // Store the remote session
    {
        let mut remote_sessions = state.remote_sessions.lock().unwrap();
        remote_sessions.insert(
            session_id.clone(),
            crate::state::RemoteSession {
                session_id: session_id.clone(),
                project_id: project_id.clone(),
                channel,
                conn_key,
            },
        );
    }

    Ok(json!({ "ok": true, "sessionId": session_id }))
}

#[tauri::command]
pub async fn remote_input(
    session_id: String,
    input: String,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let target = remote_target(&session_id, &state);
    if let Some((key, channel)) = target {
        cloud::remote_send(
            &key,
            &channel,
            "session:input",
            // `input` + `raw` is the agent's contract (sendSessionInput);
            // anything under `data` was read as undefined and typed nothing.
            json!({ "sessionId": session_id, "input": input, "raw": true }),
            &state,
        )
        .await?;
    }
    Ok(())
}

#[tauri::command]
pub async fn remote_resize(
    session_id: String,
    cols: u16,
    rows: u16,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let target = remote_target(&session_id, &state);
    if let Some((key, channel)) = target {
        cloud::remote_send(
            &key,
            &channel,
            "session:resize",
            json!({ "sessionId": session_id, "cols": cols, "rows": rows }),
            &state,
        )
        .await?;
    }
    Ok(())
}

#[tauri::command]
pub async fn remote_detach(
    session_id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    // Detaching is purely local: the point is to stop viewing while the agent
    // keeps the PTY running. We used to broadcast `session:detach` here, but
    // nothing in the cloud stack listens for it — the agent handles only
    // start/input/resize/end/force_end — so it was a frame into the void.
    if let Some((key, _channel)) = remote_target(&session_id, &state) {
        cloud::remote_cleanup(&session_id, &key, &state);
    }
    Ok(())
}

#[tauri::command]
pub async fn remote_end(
    session_id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let target = remote_target(&session_id, &state);
    if let Some((key, channel)) = target {
        // Ask the agent to terminate the session
        let _ = cloud::remote_send(
            &key,
            &channel,
            "session:end",
            json!({ "sessionId": session_id }),
            &state,
        )
        .await;
        cloud::remote_cleanup(&session_id, &key, &state);
    }
    Ok(())
}

// ── Remote Desktop ────────────────────────────────────────────────────────────

/// The connection currently carrying a desktop, if this app is watching one.
fn rd_target(state: &Arc<AppState>) -> Option<(String, String)> {
    let viewer = state.rd_viewer.lock().unwrap();
    viewer.as_ref().map(|v| (v.conn_key.clone(), v.project_id.clone()))
}

/// Start watching a project's real desktop.
///
/// The desktop app authenticates with an org-scoped `oclt_`, which the relay
/// accepts for VIEWING once it has checked the project belongs to that
/// organization. Taking control is a separate request and needs the project's
/// pairing PIN — see `rd_control`.
#[tauri::command]
pub async fn rd_join(
    api_url: Option<String>,
    token: String,
    project_id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<Value, String> {
    let base = api_url.unwrap_or_else(|| "https://getorquesta.com".into());

    // One desktop at a time: frames carry no project id, so a second viewer
    // would interleave its chunks into the first one's picture.
    let previous = rd_target(&state);
    if let Some((old_key, old_project)) = previous {
        if old_project != project_id {
            let _ = cloud::rd_emit(&old_key, "rd:leave", json!({ "projectId": old_project }), &state).await;
            cloud::rd_cleanup(&old_key, &state);
        }
    }

    let conn_key = cloud::get_or_create_rd_conn(&base, &token, &project_id, &state).await?;

    // Register BEFORE the join so the first frame — which can arrive before
    // this await returns — finds a viewer to accumulate into.
    {
        let mut viewer = state.rd_viewer.lock().unwrap();
        *viewer = Some(crate::state::RdViewer {
            project_id: project_id.clone(),
            conn_key: conn_key.clone(),
            frame: String::new(),
            oversized: false,
        });
    }

    let result = cloud::rd_emit_ack(
        &conn_key,
        "rd:join",
        json!({ "projectId": project_id }),
        &state,
    )
    .await;

    match result {
        Ok(ack) => {
            // The relay refuses a project this token cannot reach. Don't leave
            // a viewer registered for a desktop we were not allowed to watch.
            if !ack["ok"].as_bool().unwrap_or(false) {
                *state.rd_viewer.lock().unwrap() = None;
                cloud::rd_cleanup(&conn_key, &state);
            }
            Ok(ack)
        }
        Err(e) => {
            *state.rd_viewer.lock().unwrap() = None;
            cloud::rd_cleanup(&conn_key, &state);
            Err(e)
        }
    }
}

/// Ask for (or give up) the keyboard and mouse.
///
/// `pin` is the project's pairing PIN. The relay requires one unconditionally
/// for a desktop-app socket — a browser socket is a person who just signed in,
/// an `oclt_` is a long-lived string in a config file — so control is refused
/// with `pinRequired` until the project has a PIN set and it is supplied here.
#[tauri::command]
pub async fn rd_control(
    pin: Option<String>,
    release: Option<bool>,
    state: State<'_, Arc<AppState>>,
) -> Result<Value, String> {
    let (conn_key, project_id) = match rd_target(&state) {
        Some(target) => target,
        None => return Ok(json!({ "ok": false, "error": "Not watching a desktop" })),
    };
    let mut payload = json!({ "projectId": project_id });
    if release.unwrap_or(false) {
        payload["release"] = json!(true);
    } else if let Some(pin) = pin.filter(|p| !p.is_empty()) {
        payload["pin"] = json!(pin);
    }
    cloud::rd_emit_ack(&conn_key, "rd:control", payload, &state).await
}

/// Send one computer-use action (click, type, scroll, …) to the desktop.
#[tauri::command]
pub async fn rd_input(
    input: Value,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    if let Some((conn_key, project_id)) = rd_target(&state) {
        cloud::rd_emit(
            &conn_key,
            "rd:input",
            json!({ "projectId": project_id, "input": input }),
            &state,
        )
        .await?;
    }
    Ok(())
}

/// Stop watching. Leaving the ROOM is what drops the agent's viewer count back
/// to zero, and the agent stops capturing the screen at zero — without this it
/// would keep encoding frames for nobody until the socket eventually died.
#[tauri::command]
pub async fn rd_leave(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    let target = { state.rd_viewer.lock().unwrap().take() };
    if let Some(viewer) = target {
        let _ = cloud::rd_emit(
            &viewer.conn_key,
            "rd:leave",
            json!({ "projectId": viewer.project_id }),
            &state,
        )
        .await;
        cloud::rd_cleanup(&viewer.conn_key, &state);
    }
    Ok(())
}

// ── External browser ──────────────────────────────────────────────────────────

/// A `mailto:` the webview may hand to the OS opener.
///
/// `mailto:` has to be allowed for "Request a plugin" to do anything at all,
/// but it is not as inert as it looks: some mail clients honour an `attach=`
/// (or `attachment=`) parameter and will attach a local file by path, which
/// turns "open a compose window" into "exfiltrate whatever path the caller
/// names". So the query is an allow-list — subject/body/cc/bcc and nothing
/// else — rather than a deny-list of the parameter names known to be abusable
/// today.
fn mailto_is_safe(url: &str) -> bool {
    let rest = match url.get("mailto:".len()..) {
        Some(r) => r,
        None => return false,
    };
    let (addr, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    // One plain address. No comma-separated list, no empty recipient.
    if addr.is_empty() || !addr.contains('@') || addr.contains(',') || addr.contains(';') {
        return false;
    }
    let Some(query) = query else { return true };
    query.split('&').all(|pair| {
        let key = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
        matches!(key.as_str(), "subject" | "body" | "cc" | "bcc")
    })
}

/// Open an http(s) URL — or a `mailto:` — in the user's real browser or mail
/// client.
///
/// The shell plugin is deliberately *not* exposed over IPC (see
/// `capabilities/default.json`): `shell:allow-open` hands the OS opener whatever
/// string the webview passes, files and executables included. Browser sign-in
/// still needs a browser, so this command does that one job and refuses
/// anything that isn't a plain web URL or a vetted `mailto:`.
#[tauri::command]
#[allow(deprecated)] // Shell::open is fine here; tauri-plugin-opener isn't a dep yet.
pub async fn open_external_url(app: AppHandle, url: String) -> Result<(), String> {
    let lower = url.to_ascii_lowercase();
    let is_web = lower.starts_with("http://") || lower.starts_with("https://");
    let is_mail = lower.starts_with("mailto:");
    if !(is_web || is_mail) {
        return Err("only http(s) and mailto: URLs can be opened".into());
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("invalid URL".into());
    }
    if is_mail && !mailto_is_safe(&url) {
        return Err("invalid mailto: URL".into());
    }

    // On Linux, run the opener ourselves with a cleaned environment: inside an
    // AppImage the plugin's spawn inherits $APPDIR's library paths and the
    // browser dies on launch. No shell is involved, and the URL is already
    // known to be a whitespace-free http(s) string.
    #[cfg(target_os = "linux")]
    {
        use std::process::{Command, Stdio};
        for opener in ["xdg-open", "/usr/bin/xdg-open"] {
            let mut cmd = Command::new(opener);
            cmd.arg(&url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .env_clear()
                .envs(crate::pty::spawn_env());
            if cmd.spawn().is_ok() {
                return Ok(());
            }
        }
    }

    tauri_plugin_shell::ShellExt::shell(&app)
        .open(url, None)
        .map_err(|e| e.to_string())
}

// ── Hosted Proxy ──────────────────────────────────────────────────────────────

/// Where the signed-in account's token may be sent. The API URL is the user's
/// to set (self-hosted servers, plain http on a LAN included), so there is no
/// list of hosts; the hosted service is https only, and link-local addresses
/// (cloud metadata) are never an Orquesta server.
fn hosted_url(url: &str) -> Result<reqwest::Url, String> {
    let bad = || "invalid API URL".to_string();
    let url = reqwest::Url::parse(url).map_err(|_| bad())?;
    let host = url.host_str().ok_or_else(bad)?.trim_end_matches('.').to_ascii_lowercase();
    let hosted = host == "getorquesta.com" || host.ends_with(".getorquesta.com");
    let ip = host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>().ok();
    let link_local = match ip {
        Some(std::net::IpAddr::V4(v4)) => v4.is_link_local(),
        Some(std::net::IpAddr::V6(v6)) => {
            v6.segments()[0] & 0xffc0 == 0xfe80 || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_link_local())
        }
        None => false,
    };
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && !hosted);
    if !scheme_ok || link_local || !url.username().is_empty() || url.password().is_some() {
        return Err(bad());
    }
    Ok(url)
}

/// Client for calls that carry the token: redirects stay on the same origin.
fn hosted_client(timeout_secs: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .connect_timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let same = attempt.previous().first().is_some_and(|u| u.origin() == attempt.url().origin());
            if !same {
                attempt.error("redirected to another origin")
            } else if attempt.previous().len() > 5 {
                attempt.error("too many redirects")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn hosted_proxy(
    url: String,
    token: String,
    method: Option<String>,
    body: Option<Value>,
) -> Result<Value, String> {
    let url = hosted_url(&url)?;
    let method = method.unwrap_or_else(|| "GET".into());
    // Every caller awaits this from the UI thread, and sign-in polls it in a
    // loop — a request that never comes back would leave the button spinning
    // forever, so give the whole exchange a hard ceiling.
    let client = hosted_client(20)?;

    let mut req = match method.to_uppercase().as_str() {
        "POST"   => client.post(url),
        "PATCH"  => client.patch(url),
        "DELETE" => client.delete(url),
        "PUT"    => client.put(url),
        _        => client.get(url),
    };

    req = req
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json");

    if let Some(b) = body {
        req = req.json(&b);
    }

    let resp = req.send().await.map_err(|e| e.to_string())?;
    json_or_error(resp).await
}

/// The JSON body of a successful answer, or the server's reason for refusing.
async fn json_or_error(resp: reqwest::Response) -> Result<Value, String> {
    let status = resp.status();
    let json_body: Value = resp.json().await.unwrap_or(json!({}));

    if status.is_client_error() || status.is_server_error() {
        let msg = json_body["error"]
            .as_str()
            .or_else(|| json_body["message"].as_str())
            .unwrap_or("Request failed")
            .to_string();
        return Err(msg);
    }

    Ok(json_body)
}

/// The server refuses anything larger (lib/upload.ts checks it before reading).
const MAX_UPLOAD_BYTES: usize = 20 * 1024 * 1024;

fn upload_bytes(data: String) -> Result<Vec<u8>, String> {
    use base64::Engine;
    let too_large = || format!("File is larger than {} MB", MAX_UPLOAD_BYTES / 1024 / 1024);
    // Checked on the text first, so an oversized one is never decoded.
    if data.len() > MAX_UPLOAD_BYTES.div_ceil(3) * 4 {
        return Err(too_large());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| "the file arrived damaged".to_string())?;
    if bytes.len() > MAX_UPLOAD_BYTES { Err(too_large()) } else { Ok(bytes) }
}

/// Upload a file as multipart field `file`. `data` is its content in base64.
#[tauri::command]
pub async fn hosted_upload(
    url: String,
    token: String,
    data: String,
    filename: Option<String>,
    content_type: Option<String>,
) -> Result<Value, String> {
    let url = hosted_url(&url)?;
    let client = hosted_client(300)?;
    // The name goes as browsers send it: the server's form parser refuses the
    // whole upload over a percent-encoded "año.pdf" or a backslash-escaped quote.
    let name = filename.unwrap_or_else(|| "upload".into())
        .replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A");
    let part = reqwest::multipart::Part::bytes(upload_bytes(data)?)
        .file_name(name)
        .mime_str(content_type.as_deref().unwrap_or("application/octet-stream"))
        .map_err(|e| e.to_string())?;

    let form = reqwest::multipart::Form::new().percent_encode_noop().part("file", part);

    let resp = client
        .post(url)
        .header("Authorization", format!("Bearer {token}"))
        .multipart(form)
        .send()
        .await
        .map_err(|e| e.to_string())?;

    json_or_error(resp).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_goes_to_an_api_url_only() {
        for ok in ["https://getorquesta.com/api/x", "http://localhost:3000/api", "http://192.168.1.20:3000", "https://orquesta.example.com"] {
            assert!(hosted_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://getorquesta.com/api", "http://eu.getorquesta.com", "file:///etc/passwd", "ftp://example.com",
            "http://169.254.169.254/latest", "http://[fe80::1]/", "http://[::ffff:169.254.169.254]/",
            "https://getorquesta.com@example.com/", "nope", "",
        ] {
            assert!(hosted_url(bad).is_err(), "{bad}");
        }
    }

    /// Through Tauri's own argument parsing, with the names lib/upload.ts sends.
    fn invoke_upload(args: Value) -> Result<Value, Value> {
        use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};
        let app = mock_builder()
            .invoke_handler(tauri::generate_handler![super::hosted_upload])
            .build(mock_context(noop_assets()))
            .unwrap();
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default()).build().unwrap();
        let request = tauri::webview::InvokeRequest {
            cmd: "hosted_upload".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: if cfg!(windows) { "http://tauri.localhost" } else { "tauri://localhost" }.parse().unwrap(),
            body: args.into(),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.to_string(),
        };
        get_ipc_response(&webview, request).map(|b| b.deserialize().unwrap())
    }

    /// Answers one request and hands back everything it received.
    fn receive_upload() -> (String, std::thread::JoinHandle<Vec<u8>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/files", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut tcp, _) = listener.accept().unwrap();
            let (mut got, mut chunk) = (Vec::new(), [0u8; 65536]);
            loop {
                let n = tcp.read(&mut chunk).unwrap();
                assert!(n > 0, "closed before the whole body");
                got.extend_from_slice(&chunk[..n]);
                let Some(head) = got.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                let text = String::from_utf8_lossy(&got[..head]).to_ascii_lowercase();
                let len: usize = text.split("content-length: ").nth(1).unwrap().lines().next().unwrap().parse().unwrap();
                if got.len() >= head + 4 + len {
                    break;
                }
            }
            let body = r#"{"attachment":{"id":"1"}}"#;
            write!(tcp, "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).unwrap();
            got
        });
        (url, server)
    }

    #[test]
    fn a_binary_file_arrives_intact() {
        use base64::Engine;
        let encode = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        // A PNG signature, every byte value, and a full-size file.
        let mut png = b"\x89PNG\r\n\x1a\n\0".to_vec();
        png.extend(0..=255u8);
        assert!(std::str::from_utf8(&png).is_err());
        let full: Vec<u8> = (0..MAX_UPLOAD_BYTES).map(|i| (i * 31 % 251) as u8).collect();

        for (file, mime) in [(&png, Some("image/png")), (&full, None), (&Vec::new(), None)] {
            let (url, server) = receive_upload();
            let answer = invoke_upload(json!({
                "url": url, "token": "test-token", "data": encode(file), "filename": "año \"1\".png", "contentType": mime,
            }));
            assert_eq!(answer, Ok(json!({ "attachment": { "id": "1" } })));

            let got = server.join().unwrap();
            let start = got.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            let part = got[start..].windows(4).position(|w| w == b"\r\n\r\n").unwrap() + start + 4;
            let head = String::from_utf8(got[..part].to_vec()).unwrap();
            assert!(head.to_ascii_lowercase().contains("authorization: bearer test-token"));
            assert!(head.contains(r#"name="file"; filename="año %221%22.png""#), "{head}");
            assert!(head.contains(&format!("Content-Type: {}", mime.unwrap_or("application/octet-stream"))), "{head}");
            let end = got[part..].len() - got.rsplit(|b| *b == b'\n').nth(1).unwrap().len() - 3;
            assert!(got[part..part + end] == file[..], "{} bytes changed on the way", file.len());
        }
    }

    #[test]
    fn a_bad_upload_never_leaves() {
        let send = |data: Value| invoke_upload(json!({ "url": "http://127.0.0.1:1", "token": "t", "data": data }));
        assert_eq!(send(json!("not base64!")), Err(json!("the file arrived damaged")));
        // One byte over once decoded, and far over.
        let over = MAX_UPLOAD_BYTES.div_ceil(3) * 4;
        assert_eq!(send(json!("A".repeat(over))), Err(json!("File is larger than 20 MB")));
        assert_eq!(send(json!("A".repeat(over + 4))), Err(json!("File is larger than 20 MB")));
        assert!(send(json!([137, 80])).is_err());
    }

    #[tokio::test]
    async fn a_refused_request_is_an_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn answer(status: &str, body: &str) -> Result<Value, String> {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let text = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            tokio::spawn(async move {
                let (mut tcp, _) = listener.accept().await.unwrap();
                let _ = tcp.read(&mut [0u8; 4096]).await;
                tcp.write_all(text.as_bytes()).await.unwrap();
            });
            json_or_error(hosted_client(5).unwrap().get(url).send().await.unwrap()).await
        }
        assert_eq!(answer("200 OK", r#"{"a":1}"#).await, Ok(json!({ "a": 1 })));
        assert_eq!(answer("413 Too Large", r#"{"error":"too big"}"#).await, Err("too big".into()));
        assert_eq!(answer("502 Bad Gateway", "<html>").await, Err("Request failed".into()));
    }

    #[cfg(unix)]
    #[test]
    fn the_enrolment_file_is_private_and_never_written_through_a_link() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("orq-hook-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (cfg, other) = (dir.join(".orquesta.json"), dir.join("other"));
        std::fs::write(&other, "untouched").unwrap();
        std::os::unix::fs::symlink(&other, &cfg).unwrap();

        write_private(&cfg, "{}").unwrap();
        let meta = std::fs::symlink_metadata(&cfg).unwrap();
        assert!(meta.is_file());
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "untouched");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "no temporary file left");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn home_is_recognised_through_a_link_too() {
        let home = dirs::home_dir().unwrap();
        let link = std::env::temp_dir().join(format!("orq-home-{}", uuid::Uuid::new_v4()));
        std::os::unix::fs::symlink(&home, &link).unwrap();
        let through_link = is_home(&link);
        std::fs::remove_file(&link).unwrap();
        assert!(through_link.unwrap());
        assert!(is_home(&home.join(".")).unwrap());
        assert!(!is_home(&std::env::temp_dir()).unwrap());
    }
}
