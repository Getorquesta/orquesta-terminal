use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tauri::AppHandle;

// ── PTY Sessions ─────────────────────────────────────────────────────────────

pub struct PtySession {
    /// Which spawn this is. An id can be started again while the reader of its
    /// previous process is still winding down (see pty::end_session).
    pub generation: u64,
    pub writer: Box<dyn std::io::Write + Send>,
    // Kept so the PTY can be resized after spawn (TUI apps like orquesta-cli
    // redraw based on the reported terminal size; a stale size garbles output).
    pub master: Box<dyn portable_pty::MasterPty + Send>,
    pub cli_type: String,
    pub cwd: String,
    pub pid: Option<u32>,
    /// Terminates the child where a hangup is not enough (see pty::kill_session).
    pub killer: Option<Box<dyn portable_pty::ChildKiller + Send + Sync>>,
    // The PTY's current size. A shared viewer has to render at exactly this
    // geometry: TUI apps redraw by "move up N lines and erase", counting lines
    // against THIS width, so a viewer of a different width under-erases and
    // every redraw stacks a new copy of the prompt instead of overwriting it.
    pub cols: u16,
    pub rows: u16,
}

// ── Shared Terminals ─────────────────────────────────────────────────────────

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedTerminalInfo {
    pub session_id: String,
    pub project_id: String,
    pub channel: String,
    pub api_url: String,
    pub cli_token: String,
    pub cli_type: String,
    pub cwd: Option<String>,
    pub label: Option<String>,
    pub allow_control: bool,
    pub buffer: String,
}

// ── Daemon ───────────────────────────────────────────────────────────────────

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonInfo {
    pub project_id: String,
    pub project_name: Option<String>,
    pub token_name: String,
    pub token_id: Option<String>,
    pub cwd: String,
    pub pid: Option<u32>,
    pub started_at: u64,
    pub log_tail: Vec<String>,
    pub running: bool,
}

// ── Cloud connections ─────────────────────────────────────────────────────────
// NOTE: rust_socketio client added in Phase 5. Using Arc<tokio::sync::Mutex> placeholder.

pub struct CloudConn {
    // Sender for frames to the cloud WebSocket (Phase 5: replace with rust_socketio client)
    pub tx: tokio::sync::mpsc::Sender<String>,
    pub refs: HashSet<String>,
    /// Cleared by the socket's own tasks once it can no longer carry frames.
    ///
    /// Nothing else notices a dead connection: the reader and writer tasks just
    /// exit, the entry stays in the map, and the bridge in between swallows the
    /// send error — so every later frame vanishes and `remote_send` still
    /// reports success. Callers must check this before reusing a cached conn.
    pub alive: Alive,
}

/// Shared liveness flag for a cloud socket. See [`CloudConn::alive`].
pub type Alive = Arc<std::sync::atomic::AtomicBool>;

// ── Remote sessions ───────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct RemoteSession {
    pub session_id: String,
    pub project_id: String,
    pub channel: String,
    pub conn_key: String,
}

// ── Remote Desktop ────────────────────────────────────────────────────────────

/// The one project whose real desktop this app is currently watching.
///
/// The relay's `rd:frame` carries `{ seq, last, chunk }` and no project id —
/// a browser tab has one socket and one desktop, so it never needed one.
/// Reassembling two projects' chunk streams off a single reader would splice
/// them into garbage, so the app watches one desktop at a time and this says
/// which. Opening a second desktop pane replaces the first.
pub struct RdViewer {
    pub project_id: String,
    pub conn_key: String,
    /// The frame currently arriving: its chunks so far, in order, until `last`.
    pub frame: String,
    /// The frame arriving outgrew the limit; skip the rest of it.
    pub oversized: bool,
}

// ── External JSONL tailers ────────────────────────────────────────────────────

pub struct FileTailer {
    pub abort: tokio::sync::oneshot::Sender<()>,
}

// ── App State ─────────────────────────────────────────────────────────────────

pub struct AppState {
    pub sessions: Mutex<HashMap<String, PtySession>>,
    pub shared_terminals: Mutex<HashMap<String, SharedTerminalInfo>>,
    pub cloud_conns: Mutex<HashMap<String, CloudConn>>,
    pub remote_sessions: Mutex<HashMap<String, RemoteSession>>,
    pub remote_conns: Mutex<HashMap<String, CloudConn>>,
    pub daemons: Mutex<HashMap<String, DaemonInfo>>,
    pub session_viewers: Mutex<HashMap<String, HashMap<String, (String, u64)>>>,
    pub file_tailers: Mutex<HashMap<String, FileTailer>>,
    pub rd_viewer: Mutex<Option<RdViewer>>,
    /// Pending socket.io acks, by ack id. `rd:control` answers ONLY through an
    /// ack — a wrong or missing PIN arrives as `{ ok: false, pinRequired }` and
    /// nowhere else — so a fire-and-forget emit would render every refusal as
    /// silence.
    pub rd_acks: Mutex<HashMap<u64, tokio::sync::oneshot::Sender<serde_json::Value>>>,
    pub rd_ack_seq: std::sync::atomic::AtomicU64,
    pub app_handle: AppHandle,
}

impl AppState {
    pub fn new(app_handle: AppHandle) -> Arc<Self> {
        Arc::new(Self {
            sessions: Mutex::new(HashMap::new()),
            shared_terminals: Mutex::new(HashMap::new()),
            cloud_conns: Mutex::new(HashMap::new()),
            remote_sessions: Mutex::new(HashMap::new()),
            remote_conns: Mutex::new(HashMap::new()),
            daemons: Mutex::new(HashMap::new()),
            session_viewers: Mutex::new(HashMap::new()),
            file_tailers: Mutex::new(HashMap::new()),
            rd_viewer: Mutex::new(None),
            rd_acks: Mutex::new(HashMap::new()),
            rd_ack_seq: std::sync::atomic::AtomicU64::new(1),
            app_handle,
        })
    }
}
