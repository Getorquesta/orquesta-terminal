use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use portable_pty::{CommandBuilder, PtySize};
use serde_json::json;
use tauri::Emitter;

use crate::state::{AppState, PtySession};

/// The user's real login-shell PATH, computed once and cached.
///
/// A GUI launch (from a `.desktop` file / AppImage) does NOT source the user's
/// shell profile, so the app process's PATH lacks nvm / npm-global / `~/.local/bin`.
/// That makes installed CLIs (claude, orquesta, kimi, …) look "not installed" and
/// unrunnable. We ask the login+interactive shell for its PATH once and reuse it
/// for both detection and the spawned PTY environment. AppImage mount segments are
/// stripped so we never reintroduce the poisoned paths.
fn login_shell_path() -> Option<&'static str> {
    // Windows has no login shell and no `SHELL`: a GUI launch already inherits
    // the user's full PATH from the registry, so there is nothing to recover.
    #[cfg(windows)]
    {
        return None;
    }
    #[cfg(not(windows))]
    {
    static PATH: OnceLock<Option<String>> = OnceLock::new();
    PATH.get_or_init(|| {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into());
        let out = std::process::Command::new(&shell)
            .args(["-lic", "printf %s \"$PATH\""])
            .output()
            .ok()?;
        let raw = String::from_utf8_lossy(&out.stdout);
        let appdir = std::env::var("APPDIR").ok();
        let cleaned = strip_mount_paths(raw.trim(), appdir.as_deref(), "/tmp/.mount_");
        if cleaned.is_empty() { None } else { Some(cleaned) }
    })
    .as_deref()
    }
}

/// The interactive shell to fall back to on this platform.
///
/// Windows defines no `SHELL`, so the old `unwrap_or("/bin/bash")` handed
/// `spawn_command` a path that cannot exist there — the spawn failed, the
/// frontend swallowed the rejection, and the pane sat on "Connecting…" forever.
/// Prefer PowerShell, then whatever `ComSpec` names, then plain `cmd.exe`.
fn default_shell() -> String {
    #[cfg(windows)]
    {
        if let Ok(p) = which::which("powershell.exe") {
            return p.to_string_lossy().into_owned();
        }
        if let Ok(p) = which::which("pwsh.exe") {
            return p.to_string_lossy().into_owned();
        }
        return std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into())
    }
}

/// A shell invocation that prints a "not installed" notice and then stays open.
///
/// The POSIX form (`-c 'printf …; exec $SHELL'`) has no Windows equivalent —
/// neither PowerShell nor cmd has `exec` — so each platform gets its own.
fn not_installed_command(bin: &str, install_hint: &str) -> (String, Vec<String>) {
    let shell = default_shell();
    #[cfg(windows)]
    {
        let lower = shell.to_lowercase();
        if lower.contains("powershell") || lower.contains("pwsh") {
            let msg = format!(
                "Write-Host ''; Write-Host '  {bin} is not installed.' -ForegroundColor Yellow; Write-Host '  {install_hint}'; Write-Host ''"
            );
            return (shell, vec!["-NoExit".into(), "-Command".into(), msg]);
        }
        let msg = format!("echo.&echo   {bin} is not installed.&echo   {install_hint}&echo.");
        return (shell, vec!["/K".into(), msg]);
    }
    #[cfg(not(windows))]
    {
        let msg = format!(
            r#"printf '\r\n\033[1;33m  {bin} is not installed.\033[0m\r\n  {install_hint}\r\n\r\n'; exec {shell}"#
        );
        (shell, vec!["-c".to_string(), msg])
    }
}

/// Absolute path to `bin`, searching the login-shell PATH first (so GUI launches
/// resolve nvm/npm-global installs) and falling back to the app's own PATH.
pub(crate) fn resolve_bin(bin: &str) -> Option<String> {
    let cwd = std::env::current_dir().unwrap_or_default();
    if let Some(p) = login_shell_path() {
        if let Ok(path) = which::which_in(bin, Some(p), &cwd) {
            return Some(path.to_string_lossy().into_owned());
        }
    }
    which::which(bin).ok().map(|p| p.to_string_lossy().into_owned())
}

/// If `bin` is installed, return its absolute path directly; otherwise return a
/// shell that prints a friendly "not installed" message and then stays open.
fn cli_or_shell(bin: &str, install_hint: &str, args: Vec<String>, env_extras: Vec<(String, String)>) -> (String, Vec<String>, Vec<(String, String)>) {
    if let Some(abs) = resolve_bin(bin) {
        return (abs, args, env_extras);
    }
    let (shell, shell_args) = not_installed_command(bin, install_hint);
    (shell, shell_args, env_extras)
}

/// Same as [`cli_or_shell`], but prepends a fixed subcommand ahead of the
/// caller's args — some CLIs print their help and exit when launched bare.
fn cli_or_shell_sub(bin: &str, sub: &str, install_hint: &str, args: Vec<String>, env_extras: Vec<(String, String)>) -> (String, Vec<String>, Vec<(String, String)>) {
    let mut with_sub = vec![sub.to_string()];
    with_sub.extend(args);
    cli_or_shell(bin, install_hint, with_sub, env_extras)
}

/// Remove the AppImage mount segments from a `PATH`-style (`:`-separated) value.
/// Returns the remaining real-system segments joined back together (may be empty).
fn strip_mount_paths(value: &str, appdir: Option<&str>, mount_prefix: &str) -> String {
    value
        .split(':')
        .filter(|seg| {
            !seg.is_empty()
                && !seg.contains(mount_prefix)
                && appdir.map_or(true, |d| !seg.starts_with(d))
        })
        .collect::<Vec<_>>()
        .join(":")
}

/// Build the environment for a spawned PTY.
///
/// When Orquesta Terminal runs as an AppImage, its runtime exports variables
/// (`PYTHONHOME`, `PYTHONPATH`, `LD_LIBRARY_PATH`, `GTK_PATH`, …) pointing into
/// the read-only mount at `$APPDIR` (`/tmp/.mount_*`). Inheriting those into a
/// user's shell hijacks system tools — e.g. `python3` dies with
/// `ModuleNotFoundError: No module named 'encodings'`. Here we drop the runtime's
/// own vars, prefer any `<VAR>_ORIG` backup the runtime stashed, and strip mount
/// path segments from the rest (dropping vars that end up empty). Outside an
/// AppImage the environment is passed through unchanged.
/// See [`build_pty_env`]. Auth and config vars (CLAUDE_CODE_OAUTH_TOKEN, …)
/// are not on this list and pass through.
const CLAUDE_SESSION_MARKERS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SSE_PORT",
];

pub(crate) fn build_pty_env(env_extras: &[(String, String)]) -> Vec<(String, String)> {
    const MOUNT_PREFIX: &str = "/tmp/.mount_";
    // Variables the AppImage runtime uses for its own bookkeeping — never forward.
    const RUNTIME_VARS: &[&str] = &["APPDIR", "APPIMAGE", "ARGV0", "OWD"];

    let appdir = std::env::var("APPDIR").ok();
    let is_appimage = appdir.is_some() || std::env::var("APPIMAGE").is_ok();

    let mut result: Vec<(String, String)> = Vec::new();
    for (k, v) in std::env::vars() {
        // Markers a Claude Code session sets for its own children. If the app
        // was launched from inside one, a claude pane would inherit them and
        // run as a "child session" with transcript saving off — so its
        // conversation could never be resumed or moved to another machine.
        if CLAUDE_SESSION_MARKERS.contains(&k.as_str()) {
            continue;
        }
        if !is_appimage {
            result.push((k, v));
            continue;
        }
        if RUNTIME_VARS.contains(&k.as_str()) || k.ends_with("_ORIG") {
            continue;
        }
        // Prefer the original value the runtime backed up, if any.
        let value = std::env::var(format!("{k}_ORIG")).ok().unwrap_or(v);
        let points_into_mount = value.contains(MOUNT_PREFIX)
            || appdir.as_deref().map_or(false, |d| value.contains(d));
        if points_into_mount {
            let cleaned = strip_mount_paths(&value, appdir.as_deref(), MOUNT_PREFIX);
            if cleaned.is_empty() {
                continue; // e.g. PYTHONHOME/PYTHONPATH with no real counterpart
            }
            result.push((k, cleaned));
        } else {
            result.push((k, value));
        }
    }

    // Replace PATH with the user's login-shell PATH so a GUI-launched app can still
    // find nvm / npm-global / ~/.local/bin CLIs inside the terminal.
    if let Some(p) = login_shell_path() {
        result.retain(|(k, _)| k != "PATH");
        result.push(("PATH".to_string(), p.to_string()));
    }

    for (k, v) in env_extras {
        result.push((k.clone(), v.clone()));
    }
    result
}

/// Environment for a child spawned outside a PTY — the browser opener, mainly.
///
/// Same cleanup as [`build_pty_env`]: a browser started with the AppImage
/// runtime's `LD_LIBRARY_PATH` pointing into `/tmp/.mount_*` usually refuses to
/// start at all, which would look exactly like "sign-in does nothing".
pub fn spawn_env() -> Vec<(String, String)> {
    build_pty_env(&[])
}

/// The "skip every permission prompt" flag for a CLI, where the CLI documents one.
/// Only wired for CLIs whose flag is real & documented — everything else relies on
/// the free-form Extra arguments in Settings instead of a guessed flag.
fn yolo_flag(cli: &str) -> Option<&'static str> {
    match cli {
        "claude" => Some("--dangerously-skip-permissions"),
        "gemini" => Some("--yolo"),
        "codex"  => Some("--dangerously-bypass-approvals-and-sandbox"),
        _ => None,
    }
}

/// Does Claude Code already hold a transcript for conversation `id`?
///
/// Claude writes one `<id>.jsonl` per conversation under
/// `~/.claude/projects/<encoded cwd>/`. Every project folder is checked rather
/// than re-deriving the cwd encoding, which differs between CLI versions and
/// platforms; ids are uuids, so a hit in another folder is the same conversation.
fn claude_session_exists(id: &str) -> bool {
    if !is_uuid(id) {
        // Not a uuid: never let it become part of a path.
        return false;
    }
    let Some(home) = dirs::home_dir() else { return false };
    let projects = home.join(".claude").join("projects");
    let Ok(entries) = std::fs::read_dir(&projects) else { return false };
    let file = format!("{id}.jsonl");
    entries
        .flatten()
        .any(|e| e.path().join(&file).is_file())
}

fn is_uuid(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok() && id.len() == 36
}

/// The args that pin a claude pane to conversation `id`.
///
/// The app assigns every claude pane its conversation id up front. Until the
/// first message is sent Claude has written nothing for it, and `--resume` on
/// an id with no transcript fails ("No conversation found") — so a pane that
/// was opened and never used starts that same id fresh with `--session-id`
/// instead. Once the transcript exists, the pane resumes it.
fn claude_session_args(id: &str, exists: bool) -> Vec<String> {
    if exists {
        vec!["--resume".into(), id.into()]
    } else if is_uuid(id) {
        vec!["--session-id".into(), id.into()]
    } else {
        // An imported id that is not a uuid and has no transcript: nothing to
        // resume and not valid for --session-id. Start a fresh conversation.
        Vec::new()
    }
}

/// Args that make a non-claude CLI resume conversation `id`, around the user's
/// own `base` flags. None when the CLI cannot resume by id (orquesta only has
/// `--continue`) or the id is not one: the pane then starts fresh.
fn resume_args(cli_type: &str, id: &str, base: &[String]) -> Option<Vec<String>> {
    if !crate::history::is_session_id(id) {
        return None;
    }
    let mut args = base.to_vec();
    match cli_type {
        "codex" => {
            args.insert(0, "resume".into());
            args.push(id.into());
        }
        "gemini" => args.extend(["--resume".into(), id.into()]),
        "kimi" | "opencode" => args.extend(["--session".into(), id.into()]),
        _ => return None,
    }
    Some(args)
}

/// Resolve CLI command + args from a cliType string.
///
/// `skip_permissions` toggles the CLI's documented "skip all prompts" flag (see
/// `yolo_flag`); `extra_args` are user-configured flags appended verbatim. Both
/// come from the Settings panel, per CLI.
fn resolve_command(
    cli_type: &str,
    resume_id: Option<&str>,
    skip_permissions: bool,
    extra_args: &[String],
    hosted_user_id: Option<&str>,
    hosted_api_url: Option<&str>,
    hosted_project_id: Option<&str>,
    hosted_project_name: Option<&str>,
) -> (String, Vec<String>, Vec<(String, String)>) {
    let mut env_extras: Vec<(String, String)> = Vec::new();

    // Which project THIS pane belongs to. orquesta-cli resolves the project as
    // `.orquesta.json` → ORQUESTA_PROJECT_ID → the global config, but its
    // "Connected to:" banner only ever read the global config — so a second
    // pane bound to another project reported correctly and displayed nothing.
    if let Some(pid) = hosted_project_id {
        env_extras.push(("ORQUESTA_PROJECT_ID".into(), pid.into()));
    }
    // The name is display-only: without it the CLI can still name the project,
    // but only by its truncated uuid.
    if let Some(name) = hosted_project_name {
        if !name.is_empty() {
            env_extras.push(("ORQUESTA_PROJECT_NAME".into(), name.into()));
        }
    }

    if let Some(uid) = hosted_user_id {
        env_extras.push(("ORQUESTA_HOSTED_USER_ID".into(), uid.into()));
        // The self-reporters read ORQUESTA_REPORT_USER_ID, NOT the _HOSTED_ name:
        // orquesta-cli (config-sync.ts) and the Claude Code hook (orquesta-agent
        // hook.ts) both send it as `userId` so the server attributes the prompt
        // to the human driving this cockpit instead of to the reporting token's
        // owner. Without it the server falls back to the token's created_by —
        // and for a legacy token minted with created_by NULL, to an arbitrary
        // org member, which is how Oscar's prompts showed up as Fernando's.
        env_extras.push(("ORQUESTA_REPORT_USER_ID".into(), uid.into()));
    }
    if let Some(url) = hosted_api_url {
        env_extras.push(("ORQUESTA_HOSTED_API_URL".into(), url.into()));
    }

    // Common arg prefix: the yolo flag (if enabled & supported) then user extras.
    let mut base: Vec<String> = Vec::new();
    if skip_permissions {
        if let Some(flag) = yolo_flag(cli_type) {
            base.push(flag.to_string());
        }
    }
    base.extend(extra_args.iter().cloned());
    if let Some(args) = resume_id.and_then(|id| resume_args(cli_type, id, &base)) {
        base = args;
    }

    match cli_type {
        "claude" => {
            let mut args = base;
            // A user who put their own --continue/--resume/--session-id in the
            // Extra arguments picked the conversation themselves; claude rejects
            // two of them together.
            let user_picked = args.iter().any(|a| {
                matches!(a.as_str(), "-c" | "--continue" | "-r" | "--resume" | "--session-id")
                    || a.starts_with("--resume=")
                    || a.starts_with("--session-id=")
            });
            if let (Some(rid), false) = (resume_id, user_picked) {
                args.extend(claude_session_args(rid, claude_session_exists(rid)));
            }
            let cmd = resolve_bin("claude").unwrap_or_else(|| "claude".into());
            (cmd, args, env_extras)
        }
        "orquesta" => cli_or_shell("orquesta", "npm i -g orquesta-cli", base, env_extras),
        "kimi"     => cli_or_shell("kimi",     "npm i -g @moonshot-ai/kimi-cli", base, env_extras),
        "kiro"     => cli_or_shell_sub("kiro-cli", "chat", "curl -fsSL https://cli.kiro.dev/install | bash", base, env_extras),
        "opencode" => cli_or_shell("opencode", "npm i -g opencode", base, env_extras),
        "gemini"   => cli_or_shell("gemini",   "npm i -g @google/gemini-cli", base, env_extras),
        "codex"    => cli_or_shell("codex",    "npm i -g @openai/codex", base, env_extras),
        "aider"    => cli_or_shell("aider",    "pip install aider-chat", base, env_extras),
        "continue" => cli_or_shell("continue", "npm i -g continue", base, env_extras),
        _ => (default_shell(), base, env_extras),
    }
}

/// Numbers every spawn. See [`PtySession::generation`].
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Drop `session_id` now that the process of `generation` has exited. Returns
/// false, touching nothing, when the id already belongs to a newer process:
/// that one is still running, so the session has not ended.
fn end_session(sessions: &Mutex<HashMap<String, PtySession>>, session_id: &str, generation: u64) -> bool {
    let mut sessions = sessions.lock().unwrap();
    if sessions.get(session_id).is_some_and(|s| s.generation != generation) {
        return false;
    }
    sessions.remove(session_id);
    true
}

/// Spawn a new PTY session and start streaming output to the frontend.
pub async fn spawn_session(
    session_id: String,
    cli_type: String,
    rows: u16,
    cols: u16,
    cwd: Option<String>,
    resume_id: Option<String>,
    skip_permissions: bool,
    extra_args: Vec<String>,
    hosted_user_id: Option<String>,
    hosted_api_url: Option<String>,
    hosted_project_id: Option<String>,
    hosted_project_name: Option<String>,
    state: Arc<AppState>,
) -> Result<serde_json::Value, String> {
    let (cmd, args, env_extras) = resolve_command(
        &cli_type,
        resume_id.as_deref(),
        skip_permissions,
        &extra_args,
        hosted_user_id.as_deref(),
        hosted_api_url.as_deref(),
        hosted_project_id.as_deref(),
        hosted_project_name.as_deref(),
    );

    let pty_system = portable_pty::native_pty_system();

    let pty_size = PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    };

    let pair = pty_system
        .openpty(pty_size)
        .map_err(|e| format!("Failed to open PTY: {e}"))?;

    let mut command = CommandBuilder::new(&cmd);
    for arg in &args {
        command.arg(arg);
    }

    // Set working directory
    let work_dir = cwd
        .clone()
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().to_string_lossy().into());
    command.cwd(&work_dir);

    // Inherit environment and add extras, stripping AppImage-injected vars
    // (PYTHONHOME, LD_LIBRARY_PATH, …) that would otherwise hijack system tools.
    command.env_clear();
    for (k, v) in build_pty_env(&env_extras) {
        command.env(k, v);
    }
    command.env("TERM", "xterm-256color");

    let child = pair
        .slave
        .spawn_command(command)
        .map_err(|e| format!("Failed to spawn {cmd}: {e}"))?;

    let pid = child.process_id();
    let killer = child.clone_killer();

    // Clone master for writing (stored in state)
    let writer = pair
        .master
        .take_writer()
        .map_err(|e| format!("Failed to get PTY writer: {e}"))?;

    // Clone master for reading (used in background task)
    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("Failed to clone PTY reader: {e}"))?;

    // Store session
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    {
        let mut sessions = state.sessions.lock().unwrap();
        sessions.insert(
            session_id.clone(),
            PtySession {
                generation,
                writer,
                master: pair.master,
                cli_type: cli_type.clone(),
                cwd: work_dir.clone(),
                pid,
                killer: Some(killer),
                cols,
                rows,
            },
        );
    }

    // Emit session:started
    state
        .app_handle
        .emit(
            "session:started",
            json!({
                "sessionId": session_id,
                "pid": pid,
                "cwd": work_dir,
                "cliType": cli_type,
            }),
        )
        .ok();

    // Spawn background reader task
    let state_clone = Arc::clone(&state);
    let sid = session_id.clone();
    tauri::async_runtime::spawn_blocking(move || {
        output_reader_loop(sid, generation, reader, child, state_clone);
    });

    Ok(json!({
        "ok": true,
        "sessionId": session_id,
        "pid": pid,
    }))
}

fn output_reader_loop(
    session_id: String,
    generation: u64,
    mut reader: Box<dyn Read + Send>,
    mut child: Box<dyn portable_pty::Child + Send>,
    state: Arc<AppState>,
) {
    // 64 KB rather than 4 KB. A TUI agent (claude, orquesta) repaints its whole
    // frame on every tick, so a small buffer turned one repaint into a dozen
    // `session:output` events — each one a separate JSON payload across the
    // Tauri IPC bridge and a separate xterm write on the webview's main thread.
    // A larger read coalesces a burst into one event without adding any latency
    // (read() still returns as soon as anything is available), which is the
    // single cheapest cut to the renderer's per-event overhead.
    let mut buf = [0u8; 65536];
    // A multi-byte UTF-8 char can straddle two reads. from_utf8_lossy would turn
    // each half into U+FFFD, permanently corrupting box-drawing and emoji in the
    // pane, so hold an incomplete trailing sequence back for the next round.
    let mut carry: Vec<u8> = Vec::new();
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => {
                // PTY closed — wait for exit status
                let exit_code = child.wait().ok().map(|s| s.exit_code());

                // Remove from sessions map, unless the id was started again.
                if !end_session(&state.sessions, &session_id, generation) {
                    break;
                }

                state
                    .app_handle
                    .emit(
                        "session:ended",
                        json!({
                            "sessionId": session_id,
                            "exitCode": exit_code,
                        }),
                    )
                    .ok();

                // Mirror to cloud if shared — and INVALIDATE the share, not just
                // announce it. Broadcasting `session:ended` alone left the row
                // `active` in the DB and the entry in `shared_terminals`, so a
                // guest opening the link afterwards still got the full scrollback
                // replayed to them: a zombie session outliving its own terminal.
                {
                    let sid = session_id.clone();
                    let st = Arc::clone(&state);
                    tauri::async_runtime::spawn(async move {
                        let _ = crate::cloud::stop_share(&sid, &st).await;
                    });
                }

                break;
            }
            Ok(n) => {
                // Re-attach whatever partial char the previous read cut off.
                let chunk: &[u8] = if carry.is_empty() {
                    &buf[..n]
                } else {
                    carry.extend_from_slice(&buf[..n]);
                    &carry[..]
                };
                // Decode as far as we can; stash any incomplete tail sequence.
                let (data, keep) = match std::str::from_utf8(chunk) {
                    Ok(s) => (s.to_string(), Vec::new()),
                    Err(e) => {
                        let good = e.valid_up_to();
                        // `error_len() == None` means "ran out of input mid-char"
                        // — that tail is genuinely incomplete, so carry it. A
                        // Some(_) is real garbage; let the lossy pass mark it.
                        if e.error_len().is_none() {
                            (
                                String::from_utf8_lossy(&chunk[..good]).into_owned(),
                                chunk[good..].to_vec(),
                            )
                        } else {
                            (String::from_utf8_lossy(chunk).to_string(), Vec::new())
                        }
                    }
                };
                carry = keep;
                if data.is_empty() {
                    continue;
                }

                // Emit to frontend
                state
                    .app_handle
                    .emit(
                        "session:output",
                        json!({
                            "sessionId": session_id,
                            "data": data,
                        }),
                    )
                    .ok();

                // Mirror to cloud if shared
                crate::cloud::maybe_broadcast_output(&session_id, &data, &state);
            }
        }
    }
}

/// Write data into a running PTY.
pub fn write_session(session_id: &str, data: &str, state: &AppState) -> Result<(), String> {
    let mut sessions = state.sessions.lock().unwrap();
    let session = sessions
        .get_mut(session_id)
        .ok_or_else(|| format!("Session not found: {session_id}"))?;

    use std::io::Write;
    session
        .writer
        .write_all(data.as_bytes())
        .map_err(|e| e.to_string())?;

    Ok(())
}

/// Resize a running PTY.
pub fn resize_session(
    session_id: &str,
    cols: u16,
    rows: u16,
    state: &Arc<AppState>,
) -> Result<(), String> {
    let mut sessions = state.sessions.lock().unwrap();
    // A resize can race ahead of session_start (the frontend delays the start by
    // ~100ms to settle the pane size) or land just after a session ends. Resizing
    // a session that isn't in the map is a harmless no-op — treat it as success
    // instead of an error so it doesn't spam the console. (Input still errors.)
    let Some(session) = sessions.get_mut(session_id) else {
        return Ok(());
    };
    session.cols = cols;
    session.rows = rows;

    // Actually resize the PTY (TIOCSWINSZ) so TUI apps see the real terminal size
    // and redraw correctly — otherwise their frames don't clear and output doubles.
    session
        .master
        .resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("Failed to resize PTY: {e}"))?;
    drop(sessions);

    // Shared viewers render at the host's geometry, so they need every change.
    crate::cloud::maybe_broadcast_geometry(session_id, cols, rows, state);

    state
        .app_handle
        .emit(
            "session:resized",
            serde_json::json!({ "sessionId": session_id, "cols": cols, "rows": rows }),
        )
        .ok();

    Ok(())
}

/// Kill a PTY session.
///
/// Dropping the PtySession closes the PTY master, so the process gets SIGHUP.
/// That is not enough on its own: claude catches SIGHUP and keeps running, so
/// closing or restoring over a claude pane left an orphan claude behind — a
/// second process on the same conversation, both writing its transcript. After
/// a short grace period whatever is still alive in the pane's process group is
/// sent SIGTERM, then SIGKILL (Windows: TerminateProcess).
pub fn kill_session(session_id: &str, state: &AppState) -> Result<(), String> {
    let removed = state.sessions.lock().unwrap().remove(session_id);
    if let Some(session) = removed {
        // The rest of the session (writer, master) drops at the end of this
        // block: that is the hangup.
        let (pid, killer) = {
            let s = session;
            (s.pid, s.killer)
        };
        std::thread::spawn(move || {
            std::thread::sleep(HANGUP_GRACE);
            #[cfg(unix)]
            {
                drop(killer);
                if let Some(pid) = pid {
                    terminate_group(pid, TERM_GRACE);
                }
            }
            #[cfg(not(unix))]
            {
                let _ = pid;
                if let Some(mut k) = killer {
                    let _ = k.kill();
                }
            }
        });
    }
    Ok(())
}

/// How long a pane gets to exit on SIGHUP before it is terminated.
const HANGUP_GRACE: std::time::Duration = std::time::Duration::from_millis(1500);
/// How long SIGTERM gets before SIGKILL.
const TERM_GRACE: std::time::Duration = std::time::Duration::from_millis(2000);

/// SIGTERM, then SIGKILL, the process group led by `pid` (portable-pty runs
/// every child under setsid, so the pane's pid is its group id). Returns
/// whether anything was still alive to signal.
#[cfg(unix)]
pub(crate) fn terminate_group(pid: u32, grace: std::time::Duration) -> bool {
    let Ok(pgid) = i32::try_from(pid) else { return false };
    if pgid <= 1 {
        return false;
    }
    let alive = || unsafe { libc::kill(-pgid, 0) } == 0;
    if !alive() {
        return false;
    }
    unsafe { libc::kill(-pgid, libc::SIGTERM) };
    let deadline = std::time::Instant::now() + grace;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
        if !alive() {
            return true;
        }
    }
    unsafe { libc::kill(-pgid, libc::SIGKILL) };
    true
}

#[cfg(all(test, unix))]
mod kill_tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    fn spawn_hup_ignoring_group() -> std::process::Child {
        // Its own process group, ignoring SIGHUP like claude does.
        std::process::Command::new("sh")
            .args(["-c", "trap '' HUP; sleep 30 & wait"])
            .process_group(0)
            .spawn()
            .unwrap()
    }

    #[test]
    fn terminates_a_group_that_ignores_hangup() {
        let mut child = spawn_hup_ignoring_group();
        let pid = child.id();
        std::thread::sleep(std::time::Duration::from_millis(200));
        unsafe { libc::kill(-(pid as i32), libc::SIGHUP) };
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(child.try_wait().unwrap().is_none(), "should survive SIGHUP");
        assert!(terminate_group(pid, std::time::Duration::from_millis(500)));
        let status = child.wait().unwrap();
        assert!(!status.success());
        // The backgrounded sleep in the same group is gone too.
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_ne!(unsafe { libc::kill(-(pid as i32), 0) }, 0);
    }

    #[test]
    fn leaves_dead_groups_alone() {
        let mut child = std::process::Command::new("true").process_group(0).spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!terminate_group(pid, std::time::Duration::from_millis(100)));
    }
}

#[cfg(test)]
mod generation_tests {
    use super::*;

    fn session(generation: u64) -> PtySession {
        let size = PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 };
        let master = portable_pty::native_pty_system().openpty(size).unwrap().master;
        PtySession {
            generation,
            writer: Box::new(std::io::sink()),
            master,
            cli_type: "shell".into(),
            cwd: String::new(),
            pid: None,
            killer: None,
            cols: 80,
            rows: 24,
        }
    }

    #[test]
    fn an_old_process_never_ends_the_session_that_replaced_it() {
        let sessions = Mutex::new(HashMap::from([("s".to_string(), session(2))]));
        assert!(!end_session(&sessions, "s", 1));
        assert!(sessions.lock().unwrap().contains_key("s"));

        assert!(end_session(&sessions, "s", 2));
        assert!(sessions.lock().unwrap().is_empty());
        // Closed by the user first: its end is still announced.
        assert!(end_session(&sessions, "s", 2));
    }
}

#[cfg(test)]
mod claude_session_tests {
    use super::*;

    const ID: &str = "3f2b8c1e-9a4d-4e7b-8c2a-1d5e6f7a8b9c";

    #[test]
    fn resumes_an_existing_transcript() {
        assert_eq!(claude_session_args(ID, true), vec!["--resume", ID]);
    }

    #[test]
    fn pins_a_fresh_conversation_to_the_same_id() {
        assert_eq!(claude_session_args(ID, false), vec!["--session-id", ID]);
    }

    #[test]
    fn other_clis_resume_by_id_with_the_users_flags() {
        let base = vec!["--yolo".to_string()];
        assert_eq!(resume_args("codex", ID, &base).unwrap(), vec!["resume", "--yolo", ID]);
        assert_eq!(resume_args("gemini", ID, &base).unwrap(), vec!["--yolo", "--resume", ID]);
        assert_eq!(resume_args("opencode", "ses_1", &[]).unwrap(), vec!["--session", "ses_1"]);
        assert!(resume_args("orquesta", ID, &base).is_none());
        assert!(resume_args("codex", "--help", &base).is_none());
    }

    #[test]
    fn drops_a_non_uuid_id_with_no_transcript() {
        assert!(claude_session_args("../../etc/passwd", false).is_empty());
        assert!(!claude_session_exists("../../etc/passwd"));
    }
}
