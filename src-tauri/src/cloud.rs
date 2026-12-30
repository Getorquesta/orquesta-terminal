// Phase 5: Full cloud WebSocket bridge via tokio-tungstenite + EIO4/Socket.io v4

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::net::TcpStream;
use tokio_tungstenite::{connect_async_tls_with_config, tungstenite::Message, MaybeTlsStream, WebSocketStream};

use crate::state::{Alive, AppState, CloudConn, RdViewer, SharedTerminalInfo};

// ── Helpers ───────────────────────────────────────────────────────────────────

/// The cloud's realtime relay. Hosted Orquesta splits the two services:
/// getorquesta.com answers REST only — its /socket.io just hits Next, whose
/// server never handles the upgrade, so the connection hangs open until the
/// user gives up. Self-hosted OSS serves both from one origin, so only the
/// cloud host is remapped.
const CLOUD_WS_URL: &str = "wss://ws.getorquesta.com";

/// Host part of a base URL, without scheme, path or trailing slash.
fn url_host(url: &str) -> &str {
    url.trim_end_matches('/')
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("")
}

/// Derive the WebSocket URL from an API base URL.
/// "https://getorquesta.com"  → "wss://ws.getorquesta.com"  (see CLOUD_WS_URL)
/// "https://ws.getorquesta.com" → "wss://ws.getorquesta.com"
/// "http://localhost:3000"    → "ws://localhost:3000"
fn to_ws_url(api_url: &str) -> String {
    if matches!(url_host(api_url), "getorquesta.com" | "www.getorquesta.com") {
        return CLOUD_WS_URL.to_string();
    }
    let api_url = api_url.trim_end_matches('/');
    if let Some(rest) = api_url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = api_url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        api_url.to_string()
    }
}

/// The EIO4 SOCKET_CONNECT frame carrying our credentials.
///
/// The packet's JSON payload *is* `socket.handshake.auth` — socket.io does not
/// unwrap an "auth" key for you. Nesting one (`40{"auth":{"cliToken":…}}`) left
/// the relay reading an undefined token and answering
/// `44{"message":"No auth credentials"}`.
fn connect_frame(cli_token: &str) -> String {
    format!("40{}", json!({ "cliToken": cli_token }))
}

/// Turn a socket.io CONNECT_ERROR frame (`44{"message":"…"}`) into its message.
fn connect_error_message(frame: &str) -> String {
    serde_json::from_str::<Value>(frame.trim_start_matches("44"))
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| frame.to_string())
}

/// Give up on a WebSocket that never completes its handshake.
///
/// `connect_async` has no timeout of its own: pointed at an endpoint that
/// accepts the TCP+TLS connection and then never answers the upgrade (which is
/// exactly what an API host fronted by nginx does), it waits forever and the
/// awaiting IPC call never resolves.
const WS_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Same ceiling for the socket.io handshake that follows the upgrade: a relay
/// that upgrades and then says nothing would hang the caller just the same.
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Hard ceiling for one REST call about a share. The heartbeat makes them one
/// after another, so a single server that never answers would stop them all.
const REST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// HTTP client whose every request ends, answered or not.
pub(crate) fn rest_client(timeout: std::time::Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())
}

pub(crate) fn share_client() -> Result<reqwest::Client, String> {
    rest_client(REST_TIMEOUT)
}

/// Build a canonical connection key from the base parameters.
pub fn conn_key(api_url: &str, token: &str, project_id: &str) -> String {
    format!("{api_url}:{token}:{project_id}")
}

/// A fresh liveness flag for a socket that has just connected.
fn new_alive() -> Alive {
    Arc::new(AtomicBool::new(true))
}

/// Take a ref on the cached connection under `key`, if it is still usable.
///
/// Returns false when the caller has to build a new socket — either there was
/// none, or the one we had is dead. Dead conns are evicted here because nothing
/// else does it: a network drop or a relay restart only ends the socket's tasks,
/// and reusing the leftover entry sends every frame into a void that reports
/// success. That turned one lost connection into "remote sessions are broken
/// until you restart the app".
fn claim_live_conn(conns: &mut HashMap<String, CloudConn>, key: &str, session_id: &str) -> bool {
    match conns.get_mut(key) {
        Some(conn) if conn.alive.load(Ordering::Relaxed) => {
            conn.refs.insert(session_id.to_string());
            true
        }
        Some(_) => {
            conns.remove(key);
            false
        }
        None => false,
    }
}

// ── CloudSocket ───────────────────────────────────────────────────────────────

/// Handle to an active cloud WebSocket connection.
pub struct CloudSocket {
    /// Send raw WS text frames to the socket.
    pub tx: mpsc::Sender<Message>,
    /// Session IDs currently using this connection.
    pub refs: HashSet<String>,
    /// Cleared by the reader/writer tasks when the socket dies. See [`Alive`].
    pub alive: Alive,
}

// ── handshake ─────────────────────────────────────────────────────────────────

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Run the EIO4 handshake on a socket that has just been upgraded, giving up
/// after `limit`.
async fn handshake(
    sink: &mut SplitSink<Ws, Message>,
    stream: &mut SplitStream<Ws>,
    cli_token: &str,
    limit: std::time::Duration,
) -> Result<(), String> {
    tokio::time::timeout(limit, handshake_frames(sink, stream, cli_token))
        .await
        .map_err(|_| "Cloud handshake timed out".to_string())?
}

async fn handshake_frames(
    sink: &mut SplitSink<Ws, Message>,
    stream: &mut SplitStream<Ws>,
    cli_token: &str,
) -> Result<(), String> {
    // 1. Receive ENGINE_OPEN  `0{"sid":"...","pingInterval":...,"pingTimeout":...}`
    let open_msg = stream
        .next()
        .await
        .ok_or("WS closed before ENGINE_OPEN")?
        .map_err(|e| format!("WS read error: {e}"))?;
    let open_text = match &open_msg {
        Message::Text(t) => t.as_str().to_string(),
        _ => return Err("Expected text for ENGINE_OPEN".into()),
    };
    if !open_text.starts_with('0') {
        return Err(format!("Unexpected EIO4 open frame: {open_text}"));
    }

    // 2. Send SOCKET_CONNECT  `40{"cliToken":"..."}`
    let connect_frame = connect_frame(cli_token);
    sink.send(Message::Text(connect_frame.into()))
        .await
        .map_err(|e| format!("WS send SOCKET_CONNECT: {e}"))?;

    // 3. Receive SOCKET_CONNECT_OK `40` (or error `44{...}`)
    let ok_msg = stream
        .next()
        .await
        .ok_or("WS closed before SOCKET_CONNECT_OK")?
        .map_err(|e| format!("WS read error: {e}"))?;
    let ok_text = match &ok_msg {
        Message::Text(t) => t.as_str().to_string(),
        _ => return Err("Expected text for SOCKET_CONNECT_OK".into()),
    };
    if ok_text.starts_with("44") {
        return Err(format!("Cloud auth rejected: {}", connect_error_message(&ok_text)));
    }
    if !ok_text.starts_with("40") {
        return Err(format!("Unexpected SOCKET_CONNECT frame: {ok_text}"));
    }

    Ok(())
}

// ── connect_socket ────────────────────────────────────────────────────────────

/// Establish a raw EIO4/Socket.io v4 WebSocket connection and return a
/// `CloudSocket` whose `tx` channel drives the write half.
///
/// EIO4 handshake sequence:
///   ← `0{...}` (ENGINE_OPEN)
///   → `40{"auth":{"cliToken":"..."}}` (SOCKET_CONNECT)
///   ← `40` (SOCKET_CONNECT_OK)
///
/// After the handshake a background task runs that:
///   • replies to PING (`2`) with PONG (`3`)
///   • dispatches `42[...]` Socket.io events to `handle_socketio_event`
pub async fn connect_socket(
    api_url: &str,
    cli_token: &str,
    project_id: &str,
    state: Arc<AppState>,
) -> Result<CloudSocket, String> {
    let ws_base = to_ws_url(api_url);
    let url = format!("{ws_base}/socket.io/?EIO=4&transport=websocket");

    let (ws_stream, _) = tokio::time::timeout(
        WS_CONNECT_TIMEOUT,
        connect_async_tls_with_config(&url, None, false, None),
    )
    .await
    .map_err(|_| format!("WS connect timed out: {ws_base}"))?
    .map_err(|e| format!("WS connect failed: {e}"))?;

    let (mut sink, mut stream) = ws_stream.split();
    handshake(&mut sink, &mut stream, cli_token, HANDSHAKE_TIMEOUT).await?;

    // ── Spawn writer task ─────────────────────────────────────────────────────

    let (tx, mut rx) = mpsc::channel::<Message>(256);
    let alive = new_alive();

    let alive_writer = Arc::clone(&alive);
    tauri::async_runtime::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if sink.send(msg).await.is_err() {
                break;
            }
        }
        alive_writer.store(false, Ordering::Relaxed);
    });

    // ── Spawn reader task ─────────────────────────────────────────────────────

    let tx_reader = tx.clone();
    let alive_reader = Arc::clone(&alive);
    let project_id_owned = project_id.to_string();
    tauri::async_runtime::spawn(async move {
        while let Some(result) = stream.next().await {
            match result {
                Err(_) => break,
                Ok(Message::Close(_)) => break,
                Ok(Message::Ping(data)) => {
                    // Respond to WS-level pings
                    let _ = tx_reader.send(Message::Pong(data)).await;
                }
                Ok(Message::Text(text)) => {
                    let text_str = text.as_str().to_string();
                    if text_str == "2" {
                        // EIO4 PING → send PONG
                        let _ = tx_reader.send(Message::Text("3".into())).await;
                    } else if let Some(rest) = text_str.strip_prefix("42") {
                        let rest = rest.to_string();
                        handle_socketio_event(
                            &rest,
                            &project_id_owned,
                            &tx_reader,
                            &state,
                        )
                        .await;
                    }
                    // 41 = SOCKET_DISCONNECT, 2 handled, rest ignored
                }
                Ok(_) => {} // binary / pong frames ignored
            }
        }
        alive_reader.store(false, Ordering::Relaxed);
    });

    Ok(CloudSocket { tx, refs: HashSet::new(), alive })
}

// ── handle_socketio_event ─────────────────────────────────────────────────────

/// Dispatch an incoming Socket.io event payload (the part after the `42` prefix).
async fn handle_socketio_event(
    payload: &str,
    project_id: &str,
    tx: &mpsc::Sender<Message>,
    state: &Arc<AppState>,
) {
    // Payload is a JSON array: `["event_name", {...}]`
    let arr: Value = match serde_json::from_str(payload) {
        Ok(v) => v,
        Err(_) => return,
    };
    let event = match arr.get(0).and_then(|v| v.as_str()) {
        Some(e) => e.to_string(),
        None => return,
    };
    let data = arr.get(1).cloned().unwrap_or(Value::Null);

    // Every event below is about one shared terminal, and this connection only
    // speaks for its own project: ignore sessions shared with another one.
    {
        let shared = state.shared_terminals.lock().unwrap();
        let session_id = data["sessionId"].as_str().unwrap_or("");
        if !shared_with_project(&shared, session_id, project_id) {
            return;
        }
    }

    match event.as_str() {
        "session:input" => {
            let session_id = data["sessionId"].as_str().unwrap_or("").to_string();
            // The dashboard viewer sends the bytes as `input`; the local cockpit
            // (and older bridges) send them as `data`. Accept either — reading
            // only one of them silently swallowed every remote keystroke.
            let input = data["input"]
                .as_str()
                .or_else(|| data["data"].as_str())
                .unwrap_or("")
                .to_string();

            // Check allow_control before writing
            let allow = {
                let shared = state.shared_terminals.lock().unwrap();
                shared
                    .get(&session_id)
                    .map(|i| i.allow_control)
                    .unwrap_or(false)
            };

            if allow && !session_id.is_empty() {
                use std::io::Write as IoWrite;
                let mut sessions = state.sessions.lock().unwrap();
                if let Some(sess) = sessions.get_mut(&session_id) {
                    let _ = sess.writer.write_all(input.as_bytes());
                }
            }
        }

        "session:resize" => {
            let session_id = data["sessionId"].as_str().unwrap_or("").to_string();
            let cols = data["cols"].as_u64().unwrap_or(80) as u16;
            let rows = data["rows"].as_u64().unwrap_or(24) as u16;

            let allow = {
                let shared = state.shared_terminals.lock().unwrap();
                shared
                    .get(&session_id)
                    .map(|i| i.allow_control)
                    .unwrap_or(false)
            };

            if allow && !session_id.is_empty() {
                let _ = crate::pty::resize_session(&session_id, cols, rows, state);
            }
        }

        "session:viewer_join" => {
            let session_id = data["sessionId"].as_str().unwrap_or("").to_string();
            let (viewer_id, viewer_name) = viewer_identity(&data);

            if session_id.is_empty() || viewer_id.is_empty() {
                return;
            }

            let now = now_ms();
            {
                let mut viewers = state.session_viewers.lock().unwrap();
                viewers
                    .entry(session_id.clone())
                    .or_default()
                    .insert(viewer_id.clone(), (viewer_name.clone(), now));
            }

            emit_viewers_update(&session_id, state);

            // Replay our scrollback so the joiner starts with a full screen.
            send_scrollback(&session_id, &viewer_id, tx, state).await;
        }

        "session:viewer_leave" => {
            let session_id = data["sessionId"].as_str().unwrap_or("").to_string();
            let (viewer_id, _) = viewer_identity(&data);

            if session_id.is_empty() || viewer_id.is_empty() {
                return;
            }

            {
                let mut viewers = state.session_viewers.lock().unwrap();
                if let Some(sv) = viewers.get_mut(&session_id) {
                    sv.remove(&viewer_id);
                }
            }

            emit_viewers_update(&session_id, state);
        }

        "session:sync_request" => {
            let session_id = data["sessionId"].as_str().unwrap_or("").to_string();
            let (viewer_id, _) = viewer_identity(&data);

            send_scrollback(&session_id, &viewer_id, tx, state).await;
        }

        // A dashboard watcher's pointer — hand it to the cockpit UI, which draws
        // the peer cursors over the pane.
        "terminal:cursor" => {
            let session_id = data["sessionId"].as_str().unwrap_or("").to_string();
            if session_id.is_empty() {
                return;
            }
            let is_shared = {
                let shared = state.shared_terminals.lock().unwrap();
                shared.contains_key(&session_id)
            };
            if is_shared {
                use tauri::Emitter;
                let _ = state.app_handle.emit("terminal:cursor", data.clone());
            }
        }

        _ => {} // unknown event, ignore
    }
}

/// Whether `session_id` is currently shared, and shared with `project_id`.
fn shared_with_project(
    shared: &HashMap<String, SharedTerminalInfo>,
    session_id: &str,
    project_id: &str,
) -> bool {
    shared.get(session_id).is_some_and(|i| i.project_id == project_id)
}

/// Pull a viewer's id/name out of an event payload.
///
/// The dashboard viewer nests them (`{viewer: {id, name}}`); the local cockpit
/// sends them flat (`viewerId`/`viewerName`). Reading only the flat form made
/// every dashboard `viewer_join` bail on an empty id — no presence badge, and
/// (worse) no scrollback replay, so the remote terminal stayed blank.
fn viewer_identity(data: &Value) -> (String, String) {
    let id = data["viewerId"]
        .as_str()
        .or_else(|| data["viewer"]["id"].as_str())
        .or_else(|| data["id"].as_str())
        .unwrap_or("")
        .to_string();
    let name = data["viewerName"]
        .as_str()
        .or_else(|| data["viewer"]["name"].as_str())
        .or_else(|| data["name"].as_str())
        .unwrap_or("Anonymous")
        .to_string();
    (id, name)
}

/// Replay a shared terminal's captured scrollback to a (re)joining viewer.
///
/// Goes out as a normal `broadcast` on the SAME project channel the live output
/// uses — a mid-stream joiner has no history otherwise, and an idle pane emits
/// nothing new, so without this the viewer just shows an empty black box.
/// `viewerId` is echoed back so each viewer can ignore somebody else's replay.
async fn send_scrollback(
    session_id: &str,
    viewer_id: &str,
    tx: &mpsc::Sender<Message>,
    state: &Arc<AppState>,
) {
    if session_id.is_empty() {
        return;
    }
    let info = {
        let shared = state.shared_terminals.lock().unwrap();
        shared
            .get(session_id)
            .map(|i| (i.channel.clone(), i.buffer.clone()))
    };
    let (channel, scrollback) = match info {
        Some(v) => v,
        None => return,
    };
    // Replay is useless without the geometry it was rendered at: the viewer has
    // to size its terminal to the host's, or every TUI redraw under-erases and
    // the prompt line stacks instead of overwriting.
    let (cols, rows) = session_geometry(session_id, state);
    let frame = socketio_frame(&json!([
        "broadcast",
        {
            "channel": channel,
            "event": "session:sync",
            "payload": {
                "sessionId": session_id,
                "viewerId": viewer_id,
                "cols": cols,
                "rows": rows,
                "data": scrollback
            },
            "self": false
        }
    ]));
    let _ = tx.send(Message::Text(frame.into())).await;
}

// ── get_or_create_share_conn ──────────────────────────────────────────────────

/// Return the conn_key for the cloud connection for a project, creating it if
/// it doesn't exist yet.  Also subscribes to the project channel on first connect.
pub async fn get_or_create_share_conn(
    api_url: &str,
    cli_token: &str,
    project_id: &str,
    session_id: &str,
    state: &Arc<AppState>,
) -> Result<String, String> {
    let key = conn_key(api_url, cli_token, project_id);

    // Reuse the connection we have — unless it died, in which case reconnect.
    let already_connected = {
        let mut conns = state.cloud_conns.lock().unwrap();
        claim_live_conn(&mut conns, &key, session_id)
    };

    if !already_connected {
        // Build the connection
        let socket = connect_socket(api_url, cli_token, project_id, Arc::clone(state)).await?;

        // Subscribe to the project channel
        let channel = format!("agent:project-{project_id}");
        let sub_frame = socketio_frame(&json!(["subscribe", { "channel": channel }]));
        socket
            .tx
            .send(Message::Text(sub_frame.into()))
            .await
            .map_err(|e| format!("subscribe send: {e}"))?;

        // Bridge Message channel → String channel for CloudConn compatibility
        let (str_tx, mut str_rx) = mpsc::channel::<String>(256);
        let raw_tx = socket.tx.clone();
        let alive_bridge = Arc::clone(&socket.alive);

        tauri::async_runtime::spawn(async move {
            while let Some(s) = str_rx.recv().await {
                if raw_tx.send(Message::Text(s.into())).await.is_err() {
                    // The writer task is gone — say so instead of silently
                    // dropping this frame and every one after it.
                    alive_bridge.store(false, Ordering::Relaxed);
                    break;
                }
            }
        });

        {
            let mut conns = state.cloud_conns.lock().unwrap();
            let mut refs = HashSet::new();
            refs.insert(session_id.to_string());
            conns.insert(
                key.clone(),
                CloudConn { tx: str_tx, refs, alive: socket.alive },
            );
        }
    }

    Ok(key)
}

// ── register_share ────────────────────────────────────────────────────────────

/// POST to the REST API to register a new shared-terminal entry.
pub async fn register_share(
    api_url: &str,
    cli_token: &str,
    project_id: &str,
    session_id: &str,
    label: Option<&str>,
    cli_type: &str,
    cwd: Option<&str>,
    allow_control: bool,
) -> Result<(), String> {
    let url = format!("{api_url}/api/orquesta-cli/projects/{project_id}/shared-terminals");
    let body = json!({
        "sessionId": session_id,
        "label": label.unwrap_or(session_id),
        "cliType": cli_type,
        "cwd": cwd.unwrap_or(""),
        "allowControl": allow_control,
        "status": "active",
    });

    let client = share_client()?;
    let resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {cli_token}"))
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("register_share REST: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("register_share {status}: {text}"));
    }

    Ok(())
}

// ── patch_share ───────────────────────────────────────────────────────────────

/// PATCH a shared-terminal row: refresh its heartbeat, flip control, or close it.
///
/// The endpoint is the COLLECTION route with `sessionId` in the body — there is
/// no `/shared-terminals/{sessionId}` sub-route. Addressing one (as the close
/// path used to) 404s, which is why a stopped share stayed `active` in the
/// dashboard forever.
pub async fn patch_share(
    api_url: &str,
    cli_token: &str,
    project_id: &str,
    session_id: &str,
    allow_control: Option<bool>,
    status: Option<&str>,
) -> Result<(), String> {
    let url = format!("{api_url}/api/orquesta-cli/projects/{project_id}/shared-terminals");
    let mut body = json!({ "sessionId": session_id });
    if let Some(allow) = allow_control {
        body["allowControl"] = json!(allow);
    }
    if let Some(s) = status {
        body["status"] = json!(s);
    }

    let client = share_client()?;
    let resp = client
        .patch(&url)
        .header("Authorization", format!("Bearer {cli_token}"))
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("patch_share REST: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("patch_share {status}: {text}"));
    }

    Ok(())
}

// ── heartbeat_shares ──────────────────────────────────────────────────────────

/// Keep every active share's `last_active_at` fresh.
///
/// Without this the row's timestamp only ever moved when the share was created,
/// so the dashboard could not tell a live terminal from one whose cockpit was
/// quit, crashed or rebooted — every share it ever saw stayed green forever.
/// The dashboard treats a share with no heartbeat for a few minutes as offline.
pub async fn heartbeat_shares(state: &Arc<AppState>) {
    let shares: Vec<(String, String, String, String)> = {
        let shared = state.shared_terminals.lock().unwrap();
        shared
            .values()
            .map(|i| {
                (
                    i.api_url.clone(),
                    i.cli_token.clone(),
                    i.project_id.clone(),
                    i.session_id.clone(),
                )
            })
            .collect()
    };

    for (api_url, cli_token, project_id, session_id) in shares {
        let _ = patch_share(&api_url, &cli_token, &project_id, &session_id, None, None).await;

        // A dropped socket is silent: the PTY keeps running, the row keeps
        // heartbeating, and the watchers just never see another byte. Rebuild it
        // here (get_or_create_share_conn evicts the dead entry and re-subscribes).
        let key = conn_key(&api_url, &cli_token, &project_id);
        let alive = {
            let conns = state.cloud_conns.lock().unwrap();
            conns
                .get(&key)
                .map(|c| c.alive.load(Ordering::Relaxed))
                .unwrap_or(false)
        };
        if !alive {
            let _ =
                get_or_create_share_conn(&api_url, &cli_token, &project_id, &session_id, state)
                    .await;
        }
    }
}

// ── maybe_broadcast_cursor ────────────────────────────────────────────────────

/// Mirror this cockpit's own pointer to the watchers, if the pane is shared.
///
/// The dashboard viewer already broadcasts (and renders) `terminal:cursor`, so
/// without this half the multiplayer cursors only worked watcher↔watcher and
/// the person actually driving the terminal was invisible.
pub fn maybe_broadcast_cursor(
    session_id: &str,
    id: &str,
    name: &str,
    color: &str,
    x: f64,
    y: f64,
    state: &Arc<AppState>,
) {
    let info_opt = {
        let shared = state.shared_terminals.lock().unwrap();
        shared.get(session_id).map(|i| {
            (
                i.channel.clone(),
                i.api_url.clone(),
                i.cli_token.clone(),
                i.project_id.clone(),
            )
        })
    };

    let (channel, api_url, cli_token, project_id) = match info_opt {
        Some(v) => v,
        None => return,
    };

    let key = conn_key(&api_url, &cli_token, &project_id);
    let frame = socketio_frame(&json!([
        "broadcast",
        {
            "channel": channel,
            "event": "terminal:cursor",
            "payload": {
                "sessionId": session_id,
                "id": id,
                "name": name,
                "color": color,
                "x": x,
                "y": y
            },
            "self": false
        }
    ]));

    let state_clone = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        let tx_opt = {
            let conns = state_clone.cloud_conns.lock().unwrap();
            conns.get(&key).map(|c| c.tx.clone())
        };
        if let Some(tx) = tx_opt {
            let _ = tx.send(frame).await;
        }
    });
}

// ── Scrollback ────────────────────────────────────────────────────────────────

/// How much of a shared terminal's output is kept for viewers who join late.
const MAX_SCROLLBACK_BYTES: usize = 200_000;

/// Drop the oldest output so `buffer` holds at most `max` bytes.
///
/// The cut moves forward to the next character boundary: `String::drain` panics
/// inside a multi-byte character, and a panic ends the app in release builds.
fn trim_scrollback(buffer: &mut String, max: usize) {
    if buffer.len() <= max {
        return;
    }
    let mut cut = buffer.len() - max;
    while !buffer.is_char_boundary(cut) {
        cut += 1;
    }
    buffer.drain(..cut);
}

// ── maybe_broadcast_output ────────────────────────────────────────────────────

/// Mirror PTY output to cloud if this session is being shared.
pub fn maybe_broadcast_output(session_id: &str, data: &str, state: &Arc<AppState>) {
    // Collect what we need while holding the lock, then drop it before any send
    let info_opt = {
        let shared = state.shared_terminals.lock().unwrap();
        shared.get(session_id).map(|i| {
            (
                i.session_id.clone(),
                i.channel.clone(),
                i.api_url.clone(),
                i.cli_token.clone(),
                i.project_id.clone(),
            )
        })
    };

    let (sid, channel, api_url, cli_token, project_id) = match info_opt {
        Some(v) => v,
        None => return,
    };

    // Update scrollback buffer (max 200 KB)
    {
        let mut shared = state.shared_terminals.lock().unwrap();
        if let Some(info) = shared.get_mut(&sid) {
            info.buffer.push_str(data);
            trim_scrollback(&mut info.buffer, MAX_SCROLLBACK_BYTES);
        }
    }

    // Send the broadcast frame via the cloud connection
    let key = conn_key(&api_url, &cli_token, &project_id);
    let frame = socketio_frame(&json!([
        "broadcast",
        {
            "channel": channel,
            "event": "session:output",
            "payload": { "sessionId": sid, "data": data },
            "self": false
        }
    ]));

    let state_clone = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        let tx_opt = {
            let conns = state_clone.cloud_conns.lock().unwrap();
            conns.get(&key).map(|c| c.tx.clone())
        };
        if let Some(tx) = tx_opt {
            let _ = tx.send(frame).await;
        }
    });
}

/// The current size of a live PTY session, defaulting to 80x24 if it is gone.
fn session_geometry(session_id: &str, state: &Arc<AppState>) -> (u16, u16) {
    let sessions = state.sessions.lock().unwrap();
    sessions
        .get(session_id)
        .map(|s| (s.cols, s.rows))
        .unwrap_or((80, 24))
}

// ── maybe_broadcast_geometry ──────────────────────────────────────────────────

/// Tell shared viewers the host terminal's new size.
///
/// Only the host's size is authoritative — a view-only viewer never sends
/// `session:resize` (that path is gated on control), so without this the two
/// sides silently disagree forever.
pub fn maybe_broadcast_geometry(session_id: &str, cols: u16, rows: u16, state: &Arc<AppState>) {
    let info_opt = {
        let shared = state.shared_terminals.lock().unwrap();
        shared.get(session_id).map(|i| {
            (
                i.session_id.clone(),
                i.channel.clone(),
                i.api_url.clone(),
                i.cli_token.clone(),
                i.project_id.clone(),
            )
        })
    };

    let (sid, channel, api_url, cli_token, project_id) = match info_opt {
        Some(v) => v,
        None => return,
    };

    let key = conn_key(&api_url, &cli_token, &project_id);
    let frame = socketio_frame(&json!([
        "broadcast",
        {
            "channel": channel,
            "event": "session:geometry",
            "payload": { "sessionId": sid, "cols": cols, "rows": rows },
            "self": false
        }
    ]));

    let state_clone = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        let tx_opt = {
            let conns = state_clone.cloud_conns.lock().unwrap();
            conns.get(&key).map(|c| c.tx.clone())
        };
        if let Some(tx) = tx_opt {
            let _ = tx.send(frame).await;
        }
    });
}

// ── maybe_broadcast_ended ─────────────────────────────────────────────────────

/// Announce session ended on the cloud channel.
pub fn maybe_broadcast_ended(session_id: &str, state: &Arc<AppState>) {
    let info_opt = {
        let shared = state.shared_terminals.lock().unwrap();
        shared.get(session_id).map(|i| {
            (
                i.session_id.clone(),
                i.channel.clone(),
                i.api_url.clone(),
                i.cli_token.clone(),
                i.project_id.clone(),
            )
        })
    };

    let (sid, channel, api_url, cli_token, project_id) = match info_opt {
        Some(v) => v,
        None => return,
    };

    let key = conn_key(&api_url, &cli_token, &project_id);
    let frame = socketio_frame(&json!([
        "broadcast",
        {
            "channel": channel,
            "event": "session:ended",
            "payload": { "sessionId": sid },
            "self": false
        }
    ]));

    let state_clone = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        let tx_opt = {
            let conns = state_clone.cloud_conns.lock().unwrap();
            conns.get(&key).map(|c| c.tx.clone())
        };
        if let Some(tx) = tx_opt {
            let _ = tx.send(frame).await;
        }
    });
}

// ── stop_share ────────────────────────────────────────────────────────────────

/// Broadcast session:ended, PATCH status=closed via REST, remove from state,
/// and disconnect the cloud connection if no sessions remain.
pub async fn stop_share(session_id: &str, state: &Arc<AppState>) -> Result<(), String> {
    // Broadcast ended first
    maybe_broadcast_ended(session_id, state);

    // Collect info for REST call before removing from state
    let info_opt = {
        let shared = state.shared_terminals.lock().unwrap();
        shared.get(session_id).map(|i| {
            (
                i.api_url.clone(),
                i.cli_token.clone(),
                i.project_id.clone(),
                i.session_id.clone(),
            )
        })
    };

    if let Some((api_url, cli_token, project_id, sid)) = info_opt {
        // PATCH status=closed so the dashboard drops it from the live list.
        let _ = patch_share(&api_url, &cli_token, &project_id, &sid, None, Some("closed")).await;

        // Decrement refs; disconnect if refs == 0
        let key = conn_key(&api_url, &cli_token, &project_id);
        let should_remove = {
            let mut conns = state.cloud_conns.lock().unwrap();
            if let Some(conn) = conns.get_mut(&key) {
                conn.refs.remove(session_id);
                conn.refs.is_empty()
            } else {
                false
            }
        };
        if should_remove {
            let mut conns = state.cloud_conns.lock().unwrap();
            conns.remove(&key);
        }
    }

    // Remove from shared_terminals
    {
        let mut shared = state.shared_terminals.lock().unwrap();
        shared.remove(session_id);
    }

    Ok(())
}

// ── stop_all_shares_blocking ──────────────────────────────────────────────────

/// Close every live share before the process exits. Quitting the app never
/// reached `stop_share`: the PTY reader loops die with the process, so their
/// spawned `stop_share` futures were dropped and every row stayed `active` —
/// the guest kept the terminal open until the dashboard's 3-minute heartbeat
/// window expired, which is the "still accessible after I closed the app"
/// report (QA-28). Blocks the exit path for at most a few seconds; a PATCH
/// that does not make it is no worse than what happened before.
pub fn stop_all_shares_blocking(state: &Arc<AppState>) {
    let ids: Vec<String> = state.shared_terminals.lock().unwrap().keys().cloned().collect();
    if ids.is_empty() {
        return;
    }
    let st = Arc::clone(state);
    let work = async move {
        let stops = ids.iter().map(|sid| stop_share(sid, &st));
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            futures_util::future::join_all(stops),
        )
        .await;
    };
    // `block_on` on the runtime's own worker thread would deadlock, so hand it
    // to a plain OS thread and wait for that instead.
    let done = std::thread::spawn(move || tauri::async_runtime::block_on(work));
    let _ = done.join();
}

// ── prune_stale_viewers ───────────────────────────────────────────────────────

/// Prune viewers that haven't sent a heartbeat in 70 seconds.
pub fn prune_stale_viewers(state: &Arc<AppState>) {
    let now = now_ms();
    let mut viewers = state.session_viewers.lock().unwrap();
    for session_viewers in viewers.values_mut() {
        session_viewers.retain(|_, (_, last_seen)| now.saturating_sub(*last_seen) < 70_000);
    }
}

// ── Private helpers ───────────────────────────────────────────────────────────

/// Format a Socket.io v4 text event frame: `42<json_array>`
pub(crate) fn socketio_frame(arr: &Value) -> String {
    format!("42{arr}")
}

/// Current time as milliseconds since UNIX epoch.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Emit `terminal:viewers` to the frontend with the current viewer list for a session.
fn emit_viewers_update(session_id: &str, state: &Arc<AppState>) {
    use tauri::Emitter;

    let viewers_snapshot: Vec<Value> = {
        let viewers = state.session_viewers.lock().unwrap();
        viewers
            .get(session_id)
            .map(|sv| {
                sv.iter()
                    .map(|(id, (name, _))| json!({ "id": id, "name": name }))
                    .collect()
            })
            .unwrap_or_default()
    };

    state
        .app_handle
        .emit(
            "terminal:viewers",
            json!({ "sessionId": session_id, "viewers": viewers_snapshot }),
        )
        .ok();
}

// ── Remote Sessions (cockpit / viewer side) ───────────────────────────────────

/// Dispatch incoming Socket.io events on the remote (viewer) connection to the frontend.
async fn handle_remote_event(payload: &str, state: &Arc<AppState>) {
    use tauri::Emitter;

    let arr: Value = match serde_json::from_str(payload) {
        Ok(v) => v,
        Err(_) => return,
    };
    let event = match arr.get(0).and_then(|v| v.as_str()) {
        Some(e) => e.to_string(),
        None => return,
    };
    let data = arr.get(1).cloned().unwrap_or(Value::Null);

    match event.as_str() {
        // Agent confirmed the session started — relay to frontend
        "session:started" | "remote:started" => {
            let _ = state.app_handle.emit("remote:started", &data);
        }
        // Agent sent terminal output — relay to frontend
        "session:output" | "remote:output" => {
            let _ = state.app_handle.emit("remote:output", &data);
        }
        // The agent refused or failed to spawn — relay so the UI stops waiting
        "session:error" | "remote:error" => {
            let _ = state.app_handle.emit("remote:error", &data);
        }
        // Session ended on the agent side — relay and clean up
        "session:ended" | "remote:ended" => {
            let session_id = data["sessionId"].as_str().unwrap_or("").to_string();
            let _ = state.app_handle.emit("remote:ended", &data);
            if !session_id.is_empty() {
                // Drop the connection ref as well. Forgetting only the session
                // left the socket pinned open by a ref no one would ever
                // release — the same cleanup an explicit End does.
                let conn_key = {
                    let remote_sessions = state.remote_sessions.lock().unwrap();
                    remote_sessions.get(&session_id).map(|s| s.conn_key.clone())
                };
                match conn_key {
                    Some(key) => remote_cleanup(&session_id, &key, state),
                    None => {
                        state.remote_sessions.lock().unwrap().remove(&session_id);
                    }
                }
            }
        }
        // ── Remote Desktop ────────────────────────────────────────────────
        // A screen frame arrives split across several `rd:frame` messages
        // because one PNG is far larger than the relay's per-message ceiling.
        // Reassemble here rather than in the webview: the frontend would
        // otherwise pay one IPC crossing per chunk instead of one per frame.
        "rd:frame" => {
            let chunk = data["chunk"].as_str().unwrap_or("");
            let last = data["last"].as_bool().unwrap_or(false);
            let complete = {
                let mut viewer = state.rd_viewer.lock().unwrap();
                match viewer.as_mut() {
                    // No viewer means the pane closed while frames were still
                    // in flight; dropping them is the correct answer.
                    None => None,
                    Some(v) => push_frame_chunk(v, chunk, last, MAX_FRAME_BYTES),
                }
            };
            if let Some(png_base64) = complete {
                let _ = state.app_handle.emit("remote:rd-frame", json!({ "data": png_base64 }));
            }
        }
        "rd:status" => {
            let _ = state.app_handle.emit("remote:rd-status", &data);
        }
        "rd:viewers" => {
            let _ = state.app_handle.emit("remote:rd-viewers", &data);
        }
        _ => {}
    }
}

/// Largest base64 screen frame we will reassemble. A 4K PNG is a few MB; this
/// only stops a stream that never sends `last` from growing without end.
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// Add one `rd:frame` chunk; returns the whole frame once `last` arrives.
///
/// A frame that outgrows `max` is dropped entirely, up to and including its
/// `last` chunk, so the next frame starts clean.
fn push_frame_chunk(v: &mut RdViewer, chunk: &str, last: bool, max: usize) -> Option<String> {
    if v.frame.len() + chunk.len() > max {
        v.oversized = true;
        v.frame = String::new();
    }
    if !v.oversized {
        v.frame.push_str(chunk);
    }
    if !last {
        return None;
    }
    let frame = std::mem::take(&mut v.frame);
    if std::mem::take(&mut v.oversized) { None } else { Some(frame) }
}

/// Hand a socket.io ack back to whoever is waiting on it.
///
/// `rest` is what follows the `43` packet type: an ack id then a JSON array of
/// the callback's arguments, e.g. `7[{"ok":true}]`.
fn resolve_ack(rest: &str, state: &Arc<AppState>) {
    let split = rest.find('[').unwrap_or(0);
    let (id_part, body) = rest.split_at(split);
    let ack_id: u64 = match id_part.parse() {
        Ok(id) => id,
        Err(_) => return,
    };
    let args: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(_) => return,
    };
    let first = args.get(0).cloned().unwrap_or(Value::Null);
    let waiter = state.rd_acks.lock().unwrap().remove(&ack_id);
    if let Some(tx) = waiter {
        let _ = tx.send(first);
    }
}

/// Open a WebSocket to the cloud *as a viewer* (cockpit side).
/// The reader task dispatches remote:* events to the frontend via `app_handle.emit`.
async fn connect_remote_socket(
    api_url: &str,
    cli_token: &str,
    state: Arc<AppState>,
) -> Result<CloudSocket, String> {
    let ws_base = to_ws_url(api_url);
    let url = format!("{ws_base}/socket.io/?EIO=4&transport=websocket");

    let (ws_stream, _) = tokio::time::timeout(
        WS_CONNECT_TIMEOUT,
        connect_async_tls_with_config(&url, None, false, None),
    )
    .await
    .map_err(|_| format!("Remote WS connect timed out: {ws_base}"))?
    .map_err(|e| format!("Remote WS connect: {e}"))?;

    let (mut sink, mut stream) = ws_stream.split();

    // 1. ENGINE_OPEN
    let open_msg = stream
        .next()
        .await
        .ok_or("Remote WS closed before ENGINE_OPEN")?
        .map_err(|e| format!("Remote WS read: {e}"))?;
    let open_text = match &open_msg {
        Message::Text(t) => t.as_str().to_string(),
        _ => return Err("Remote WS: expected text for ENGINE_OPEN".into()),
    };
    if !open_text.starts_with('0') {
        return Err(format!("Remote WS: unexpected EIO4 open: {open_text}"));
    }

    // 2. SOCKET_CONNECT
    let connect_frame = connect_frame(cli_token);
    sink.send(Message::Text(connect_frame.into()))
        .await
        .map_err(|e| format!("Remote WS: send SOCKET_CONNECT: {e}"))?;

    // 3. SOCKET_CONNECT_OK
    let ok_msg = stream
        .next()
        .await
        .ok_or("Remote WS closed before SOCKET_CONNECT_OK")?
        .map_err(|e| format!("Remote WS read: {e}"))?;
    let ok_text = match &ok_msg {
        Message::Text(t) => t.as_str().to_string(),
        _ => return Err("Remote WS: expected text for SOCKET_CONNECT_OK".into()),
    };
    if ok_text.starts_with("44") {
        return Err(format!("Remote cloud auth rejected: {}", connect_error_message(&ok_text)));
    }
    if !ok_text.starts_with("40") {
        return Err(format!("Remote WS: unexpected SOCKET_CONNECT frame: {ok_text}"));
    }

    let (tx, mut rx) = mpsc::channel::<Message>(256);
    let alive = new_alive();

    let alive_writer = Arc::clone(&alive);
    tauri::async_runtime::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if sink.send(msg).await.is_err() {
                break;
            }
        }
        alive_writer.store(false, Ordering::Relaxed);
    });

    let tx_reader = tx.clone();
    let alive_reader = Arc::clone(&alive);
    tauri::async_runtime::spawn(async move {
        while let Some(result) = stream.next().await {
            match result {
                Err(_) | Ok(Message::Close(_)) => break,
                Ok(Message::Ping(data)) => {
                    let _ = tx_reader.send(Message::Pong(data)).await;
                }
                Ok(Message::Text(text)) => {
                    let text_str = text.as_str().to_string();
                    if text_str == "2" {
                        let _ = tx_reader.send(Message::Text("3".into())).await;
                    } else if let Some(rest) = text_str.strip_prefix("42") {
                        let rest = rest.to_string();
                        handle_remote_event(&rest, &state).await;
                    } else if let Some(rest) = text_str.strip_prefix("43") {
                        // A reply to an emit of ours. `rd:control` is answered
                        // this way and no other, so dropping these would turn
                        // every PIN refusal into an unexplained silence.
                        resolve_ack(rest, &state);
                    }
                }
                Ok(_) => {}
            }
        }
        alive_reader.store(false, Ordering::Relaxed);
    });

    Ok(CloudSocket { tx, refs: HashSet::new(), alive })
}

/// The channel a project's agents live on. Everything about an interactive
/// session — start, input, resize, end, and the output coming back — travels
/// on it; the dashboard's own InteractiveSession uses the same one.
pub fn agent_channel(project_id: &str) -> String {
    format!("agent:project-{project_id}")
}

/// Return the conn_key for the remote (viewer) connection, creating it if needed.
/// Subscribes to `agent:project-{project_id}` channel on first connect.
pub async fn get_or_create_remote_conn(
    api_url: &str,
    cli_token: &str,
    project_id: &str,
    session_id: &str,
    state: &Arc<AppState>,
) -> Result<String, String> {
    // Use a distinct key namespace so remote and share conns don't collide.
    let key = format!("remote::{}", conn_key(api_url, cli_token, project_id));

    // Reuse the connection we have — unless it died, in which case reconnect.
    let already_connected = {
        let mut conns = state.remote_conns.lock().unwrap();
        claim_live_conn(&mut conns, &key, session_id)
    };

    if !already_connected {
        let socket = connect_remote_socket(api_url, cli_token, Arc::clone(state)).await?;

        // Join the agents' channel — being in the room is what makes the relay
        // deliver session:started / session:output back to us.
        let channel = agent_channel(project_id);
        let sub_frame = socketio_frame(&json!(["subscribe", { "channel": channel }]));
        socket
            .tx
            .send(Message::Text(sub_frame.into()))
            .await
            .map_err(|e| format!("remote subscribe: {e}"))?;

        // Bridge Message channel → String channel for CloudConn compatibility
        let (str_tx, mut str_rx) = mpsc::channel::<String>(256);
        let raw_tx = socket.tx.clone();
        let alive_bridge = Arc::clone(&socket.alive);
        tauri::async_runtime::spawn(async move {
            while let Some(s) = str_rx.recv().await {
                if raw_tx.send(Message::Text(s.into())).await.is_err() {
                    alive_bridge.store(false, Ordering::Relaxed);
                    break;
                }
            }
        });

        {
            let mut conns = state.remote_conns.lock().unwrap();
            let mut refs = HashSet::new();
            refs.insert(session_id.to_string());
            conns.insert(
                key.clone(),
                CloudConn { tx: str_tx, refs, alive: socket.alive },
            );
        }
    }

    Ok(key)
}

/// Send an event to a project's agents via an active remote (viewer) connection.
///
/// The relay is a plain pub/sub: it only understands `subscribe` / `broadcast`
/// / `presence:*` and silently drops anything else. Emitting `session:start`
/// as a bare event — which is what this used to do — therefore reached nobody,
/// and the modal waited on a reply that could never come.
pub async fn remote_send(
    conn_key: &str,
    channel: &str,
    event: &str,
    data: Value,
    state: &Arc<AppState>,
) -> Result<(), String> {
    let frame = socketio_frame(&json!([
        "broadcast",
        { "channel": channel, "event": event, "payload": data, "self": false }
    ]));
    let tx = {
        let conns = state.remote_conns.lock().unwrap();
        conns
            .get(conn_key)
            // A dead socket still accepts frames into the bridge for a moment;
            // say the connection is gone rather than pretend this was sent.
            .filter(|c| c.alive.load(Ordering::Relaxed))
            .map(|c| c.tx.clone())
    };
    match tx {
        Some(tx) => tx.send(frame).await.map_err(|e| format!("remote_send {event}: {e}")),
        None => Err(format!("Lost the connection to the cloud — reopen the session ({event})")),
    }
}

// ── Remote Desktop ────────────────────────────────────────────────────────────

/// Ref name for the remote-desktop viewer's hold on a cloud connection. The
/// conn map is keyed by session id; the desktop viewer is not a session, so it
/// takes this one fixed ref and releases it on leave.
const RD_REF: &str = "remote-desktop";

/// Connection key for the desktop viewer. Kept in its own namespace so opening
/// a desktop never disturbs a terminal session sharing the same project, and
/// closing one cannot tear down the other's socket.
fn rd_conn_key(api_url: &str, cli_token: &str, project_id: &str) -> String {
    format!("rd::{}", conn_key(api_url, cli_token, project_id))
}

/// Connect (or reuse) the socket this app watches a desktop through.
///
/// Unlike `get_or_create_remote_conn` this does NOT subscribe to the project's
/// agent channel: the rd:* protocol is handled by the relay itself, and joining
/// the agent channel would additionally pour every other session's terminal
/// output into a connection that only wants screen frames.
pub async fn get_or_create_rd_conn(
    api_url: &str,
    cli_token: &str,
    project_id: &str,
    state: &Arc<AppState>,
) -> Result<String, String> {
    let key = rd_conn_key(api_url, cli_token, project_id);

    let already_connected = {
        let mut conns = state.remote_conns.lock().unwrap();
        claim_live_conn(&mut conns, &key, RD_REF)
    };

    if !already_connected {
        let socket = connect_remote_socket(api_url, cli_token, Arc::clone(state)).await?;

        let (str_tx, mut str_rx) = mpsc::channel::<String>(256);
        let raw_tx = socket.tx.clone();
        let alive_bridge = Arc::clone(&socket.alive);
        tauri::async_runtime::spawn(async move {
            while let Some(s) = str_rx.recv().await {
                if raw_tx.send(Message::Text(s.into())).await.is_err() {
                    alive_bridge.store(false, Ordering::Relaxed);
                    break;
                }
            }
        });

        let mut refs = HashSet::new();
        refs.insert(RD_REF.to_string());
        state.remote_conns.lock().unwrap().insert(
            key.clone(),
            CloudConn { tx: str_tx, refs, alive: socket.alive },
        );
    }

    Ok(key)
}

/// The sender for a live conn, or an error naming what went wrong.
fn live_conn_tx(conn_key: &str, state: &Arc<AppState>) -> Result<mpsc::Sender<String>, String> {
    let conns = state.remote_conns.lock().unwrap();
    conns
        .get(conn_key)
        .filter(|c| c.alive.load(Ordering::Relaxed))
        .map(|c| c.tx.clone())
        .ok_or_else(|| "Lost the connection to the cloud — reopen the desktop".to_string())
}

/// Emit a BARE socket.io event, with no `broadcast` envelope.
///
/// Everything on the agent channel travels as a pub/sub broadcast, which is why
/// `remote_send` wraps it. The rd:* protocol is different: the relay handles
/// `rd:join` / `rd:input` / `rd:control` on the socket itself, and a broadcast
/// carrying one of those names would be forwarded to the room as data and acted
/// on by nobody.
pub async fn rd_emit(
    conn_key: &str,
    event: &str,
    data: Value,
    state: &Arc<AppState>,
) -> Result<(), String> {
    let tx = live_conn_tx(conn_key, state)?;
    let frame = format!("42{}", json!([event, data]));
    tx.send(frame).await.map_err(|e| format!("rd_emit {event}: {e}"))
}

/// Emit and wait for the relay's ack.
///
/// `rd:control` reports a required or wrong PIN only through the ack, so this
/// is the one place a refusal can be read. A timeout is an answer too: the UI
/// must say the relay never replied rather than leave a button spinning.
pub async fn rd_emit_ack(
    conn_key: &str,
    event: &str,
    data: Value,
    state: &Arc<AppState>,
) -> Result<Value, String> {
    let tx = live_conn_tx(conn_key, state)?;
    let ack_id = state.rd_ack_seq.fetch_add(1, Ordering::Relaxed);
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    state.rd_acks.lock().unwrap().insert(ack_id, ack_tx);

    let frame = format!("42{ack_id}{}", json!([event, data]));
    if let Err(e) = tx.send(frame).await {
        // Take the waiter back out, or it leaks for the life of the app.
        state.rd_acks.lock().unwrap().remove(&ack_id);
        return Err(format!("rd_emit {event}: {e}"));
    }

    match tokio::time::timeout(std::time::Duration::from_secs(10), ack_rx).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(_)) => Err(format!("{event}: the connection dropped before the relay answered")),
        Err(_) => {
            state.rd_acks.lock().unwrap().remove(&ack_id);
            Err(format!("{event}: the relay did not answer"))
        }
    }
}

/// Drop this app's hold on the desktop connection.
pub fn rd_cleanup(conn_key: &str, state: &Arc<AppState>) {
    let mut conns = state.remote_conns.lock().unwrap();
    let empty = match conns.get_mut(conn_key) {
        Some(conn) => {
            conn.refs.remove(RD_REF);
            conn.refs.is_empty()
        }
        None => false,
    };
    if empty {
        conns.remove(conn_key);
    }
}

/// Remove a remote session from state and decrement the conn's ref count.
/// Drops the connection if no sessions remain.
pub fn remote_cleanup(session_id: &str, conn_key: &str, state: &Arc<AppState>) {
    {
        let mut remote_sessions = state.remote_sessions.lock().unwrap();
        remote_sessions.remove(session_id);
    }
    let should_remove = {
        let mut conns = state.remote_conns.lock().unwrap();
        if let Some(conn) = conns.get_mut(conn_key) {
            conn.refs.remove(session_id);
            conn.refs.is_empty()
        } else {
            false
        }
    };
    if should_remove {
        let mut conns = state.remote_conns.lock().unwrap();
        conns.remove(conn_key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_api_host_maps_to_the_relay() {
        // getorquesta.com/socket.io never answers the upgrade — pointing the
        // socket there is what left "Open" spinning forever.
        assert_eq!(to_ws_url("https://getorquesta.com"), CLOUD_WS_URL);
        assert_eq!(to_ws_url("https://getorquesta.com/"), CLOUD_WS_URL);
        assert_eq!(to_ws_url("https://www.getorquesta.com"), CLOUD_WS_URL);
        assert_eq!(to_ws_url("https://ws.getorquesta.com"), CLOUD_WS_URL);
    }

    #[test]
    fn self_hosted_origins_are_left_alone() {
        // OSS serves REST and socket.io from one origin.
        assert_eq!(to_ws_url("http://localhost:3000"), "ws://localhost:3000");
        assert_eq!(to_ws_url("https://orquesta.example.com"), "wss://orquesta.example.com");
    }

    #[test]
    fn agents_share_one_channel_per_project() {
        assert_eq!(agent_channel("abc"), "agent:project-abc");
    }

    #[test]
    fn credentials_sit_at_the_top_of_the_connect_packet() {
        // socket.io hands the packet payload straight to handshake.auth. An
        // "auth" wrapper made the relay answer "No auth credentials".
        assert_eq!(connect_frame("oclt_x"), r#"40{"cliToken":"oclt_x"}"#);
        // Quotes in a token would otherwise break out of the JSON.
        assert_eq!(connect_frame("a\"b"), r#"40{"cliToken":"a\"b"}"#);
    }

    /// A cached connection, alive or not.
    fn conn(alive: bool) -> CloudConn {
        CloudConn {
            tx: mpsc::channel::<String>(1).0,
            refs: HashSet::new(),
            alive: Arc::new(AtomicBool::new(alive)),
        }
    }

    #[test]
    fn a_live_connection_is_reused_and_takes_the_ref() {
        let mut conns = HashMap::new();
        conns.insert("k".to_string(), conn(true));

        assert!(claim_live_conn(&mut conns, "k", "sess-1"));
        assert!(conns["k"].refs.contains("sess-1"));
    }

    #[test]
    fn a_dead_connection_is_evicted_so_the_caller_reconnects() {
        // Nothing else ever removes it: a network drop or a relay restart only
        // ends the socket's tasks. Reusing the leftover entry is what made
        // remote sessions stay broken until the app was restarted.
        let mut conns = HashMap::new();
        conns.insert("k".to_string(), conn(false));

        assert!(!claim_live_conn(&mut conns, "k", "sess-1"));
        assert!(!conns.contains_key("k"));
    }

    #[test]
    fn an_unknown_key_means_connect() {
        let mut conns = HashMap::new();
        assert!(!claim_live_conn(&mut conns, "k", "sess-1"));
    }

    #[test]
    fn a_rejected_connect_reads_as_its_message() {
        assert_eq!(
            connect_error_message(r#"44{"message":"Invalid CLI token"}"#),
            "Invalid CLI token"
        );
        // Anything unparseable is passed through rather than swallowed.
        assert_eq!(connect_error_message("44garbage"), "44garbage");
    }

    /// A terminal shared with `project_id`.
    fn shared(project_id: &str) -> SharedTerminalInfo {
        SharedTerminalInfo {
            session_id: "sess-1".into(),
            project_id: project_id.into(),
            channel: agent_channel(project_id),
            api_url: "http://localhost:3000".into(),
            cli_token: "oclt_x".into(),
            cli_type: "shell".into(),
            cwd: None,
            label: None,
            allow_control: true,
            buffer: String::new(),
        }
    }

    #[test]
    fn events_only_reach_sessions_shared_with_their_project() {
        let map = HashMap::from([("sess-1".to_string(), shared("proj-a"))]);
        assert!(shared_with_project(&map, "sess-1", "proj-a"));
        assert!(!shared_with_project(&map, "sess-1", "proj-b"));
        assert!(!shared_with_project(&map, "sess-2", "proj-a"));
        assert!(!shared_with_project(&map, "", "proj-a"));
    }

    #[test]
    fn scrollback_is_trimmed_between_characters() {
        // Three bytes per character, so a 10-byte limit lands inside one.
        let mut buf = "─".repeat(5);
        trim_scrollback(&mut buf, 10);
        assert_eq!(buf, "─".repeat(3));

        let mut ascii = "abcdef".to_string();
        trim_scrollback(&mut ascii, 4);
        assert_eq!(ascii, "cdef");

        let mut short = "─".to_string();
        trim_scrollback(&mut short, 10);
        assert_eq!(short, "─");
    }

    #[test]
    fn a_frame_past_the_limit_is_dropped_and_the_next_one_is_whole() {
        let mut v = RdViewer {
            project_id: "proj-a".into(),
            conn_key: "k".into(),
            frame: String::new(),
            oversized: false,
        };
        assert_eq!(push_frame_chunk(&mut v, "abc", false, 8), None);
        assert_eq!(push_frame_chunk(&mut v, "def", true, 8).as_deref(), Some("abcdef"));

        assert_eq!(push_frame_chunk(&mut v, "12345", false, 8), None);
        assert_eq!(push_frame_chunk(&mut v, "67890", false, 8), None);
        assert!(v.frame.is_empty());
        assert_eq!(push_frame_chunk(&mut v, "tail", true, 8), None);
        assert_eq!(push_frame_chunk(&mut v, "next", true, 8).as_deref(), Some("next"));
    }

    /// Upgrade one connection, send `frames`, then stay open and silent.
    async fn relay(frames: &'static [&'static str]) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            for f in frames {
                ws.send(Message::Text((*f).into())).await.unwrap();
            }
            std::future::pending::<()>().await;
        });
        url
    }

    async fn try_handshake(frames: &'static [&'static str]) -> Result<(), String> {
        let (ws, _) = tokio_tungstenite::connect_async(relay(frames).await).await.unwrap();
        let (mut sink, mut stream) = ws.split();
        let limit = std::time::Duration::from_millis(300);
        // The outer limit only keeps a regression from hanging the suite.
        tokio::time::timeout(limit * 20, handshake(&mut sink, &mut stream, "oclt_x", limit))
            .await
            .expect("the handshake never ended")
    }

    #[tokio::test]
    async fn a_silent_relay_ends_the_handshake() {
        assert_eq!(try_handshake(&[]).await.unwrap_err(), "Cloud handshake timed out");
        assert_eq!(try_handshake(&["0{}"]).await.unwrap_err(), "Cloud handshake timed out");
    }

    #[tokio::test]
    async fn a_relay_that_answers_is_accepted_or_refused() {
        assert_eq!(try_handshake(&["0{}", "40{}"]).await, Ok(()));
        assert_eq!(
            try_handshake(&["0{}", r#"44{"message":"nope"}"#]).await.unwrap_err(),
            "Cloud auth rejected: nope"
        );
    }

    #[tokio::test]
    async fn a_server_that_never_answers_ends_the_request() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _held = listener.accept().await;
            std::future::pending::<()>().await;
        });
        let limit = std::time::Duration::from_millis(300);
        let sent = tokio::time::timeout(limit * 20, rest_client(limit).unwrap().get(url).send());
        assert!(sent.await.expect("the request never ended").unwrap_err().is_timeout());
    }
}
