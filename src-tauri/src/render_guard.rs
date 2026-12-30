//! Keeps the window alive when the GPU driver takes the webview down with it.
//!
//! WebKitGTK renders the page in a separate `WebKitWebProcess`. On some Linux
//! graphics stacks that process segfaults *inside the driver* — observed on a
//! GeForce GTX 1660 Ti driven by Mesa 25.2.8 / NVK, where the whole backtrace
//! sits in `libgallium`:
//!
//! ```text
//! WebKitWebProces[1745601]: segfault at 0 ... in libgallium-25.2.8.so
//! #0..#7  libgallium-25.2.8-0ubuntu0.24.04.2.so
//! ```
//!
//! The Tauri process survives, so the app does not exit and nothing is logged:
//! the user is left with a dead window and no way to tell why. Measured on the
//! affected machine, the crash lands 25-45 s after launch — *after* the page
//! has painted — so a "did the frontend come up?" probe misses it entirely.
//! Liveness of the renderer process is the only signal that catches both the
//! never-painted case and the painted-then-died one.
//!
//! Recovery is to take WebKit off the GPU path. `WEBKIT_DISABLE_DMABUF_RENDERER`
//! is NOT enough — it was tried on the affected machine and crashed identically,
//! and so did `WEBKIT_DISABLE_COMPOSITING_MODE`, because accelerated compositing
//! still goes through Mesa. `LIBGL_ALWAYS_SOFTWARE=1` moves rendering to
//! llvmpipe and the renderer then stays up indefinitely. That is what this
//! module escalates to.
//!
//! The choice is sticky, but not forever. A driver that crashes once crashes
//! every time, so flip-flopping per launch would hand the user a dead window on
//! every other start. But software rendering costs a whole core while a TUI
//! agent redraws, so a false positive is expensive too: a PC with a perfectly
//! good GPU sat in software mode for two months because ONE launch was killed
//! before its renderer was confirmed. Hence:
//!
//! - Software mode needs evidence: the watchdog seeing the renderer die (or
//!   never appear), or [`UNCONFIRMED_BEFORE_SOFTWARE`] launches in a row that
//!   never confirmed one. A single unconfirmed launch is usually a kill or a
//!   power cut, not the driver.
//! - Software mode records the graphics stack it gave up on
//!   ([`graphics_fingerprint`]). When that changes (driver, Mesa or kernel
//!   update), or after [`PROBE_BASE_DAYS`] days doubling with each failed retry,
//!   one launch retries the GPU. If the renderer survives
//!   [`PROBE_CONFIRM`], the app is back on the GPU; if not, the watchdog
//!   restarts it in software as before.
//! - The user can ask for that retry from the notice (`render_try_gpu`), and
//!   `ORQUESTA_FORCE_GPU=1` still forces it from the shell.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// How the webview was told to render this launch.
pub const MODE_GPU: &str = "gpu";
pub const MODE_SOFTWARE: &str = "software";

/// The renderer must show up within this long, or it never will.
const RENDERER_GRACE: Duration = Duration::from_secs(30);
/// How often the watchdog looks.
const POLL_INTERVAL: Duration = Duration::from_secs(3);
/// Consecutive misses before a renderer counts as gone. Two polls, so a read of
/// /proc that races the process table cannot on its own trigger a restart.
const MISSES_BEFORE_DEAD: u32 = 2;
/// Launches in a row that never confirmed a renderer before giving up on the
/// GPU. One is noise (kill -9, power cut, a hang in something unrelated).
pub const UNCONFIRMED_BEFORE_SOFTWARE: u32 = 2;
/// A GPU retry counts as good once its renderer has lived this long. The crash
/// this module exists for lands 25-45 s after launch, after the first paint.
const PROBE_CONFIRM: Duration = Duration::from_secs(120);
/// Days in software mode before retrying the GPU with an unchanged stack,
/// doubled per failed retry, capped at [`PROBE_MAX_DAYS`].
pub const PROBE_BASE_DAYS: i64 = 7;
pub const PROBE_MAX_DAYS: i64 = 90;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderState {
    /// The mode the NEXT launch should use.
    pub mode: String,
    /// How many launches lost their renderer.
    pub failures: u32,
    /// Set at launch, cleared when the renderer is confirmed alive. True at
    /// startup means the previous launch never got a working renderer.
    pub pending: bool,
    pub last_launch: Option<String>,
    pub last_failure: Option<String>,
    /// Why we are in software mode, in words, for the UI and for support.
    pub reason: Option<String>,
    /// Launches in a row that never confirmed a renderer, while on the GPU.
    #[serde(default)]
    pub unconfirmed: u32,
    /// The graphics stack software mode was chosen on. A different one is
    /// worth a GPU retry. None (older state files) counts as different.
    #[serde(default)]
    pub gpu_fingerprint: Option<String>,
    /// Retries of the GPU that failed since software mode was chosen.
    #[serde(default)]
    pub failed_probes: u32,
    /// The current launch is a GPU retry that is not confirmed yet. `mode`
    /// stays "software" on disk until it is, so a crash mid-retry lands the
    /// next launch back in software without anything else having to run.
    #[serde(default)]
    pub probing: bool,
}

impl Default for RenderState {
    fn default() -> Self {
        Self {
            mode: MODE_GPU.to_string(),
            failures: 0,
            pending: false,
            last_launch: None,
            last_failure: None,
            reason: None,
            unconfirmed: 0,
            gpu_fingerprint: None,
            failed_probes: 0,
            probing: false,
        }
    }
}

fn state_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("com.orquesta.terminal").join("render-state.json"))
}

fn log_path() -> Option<PathBuf> {
    Some(dirs::data_dir()?.join("com.orquesta.terminal").join("logs").join("render.log"))
}

pub fn read_state() -> RenderState {
    let Some(path) = state_path() else { return RenderState::default() };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn write_state(state: &RenderState) {
    let Some(path) = state_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(state) {
        let _ = replace_file(&path, &json);
    }
}

/// Write beside `path` and rename over it: a process killed halfway leaves the
/// previous state readable, not half a file that parses as "no state".
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn replace_file(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, text)
        .and_then(|_| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

/// Append one line to the render log, rotating at 512 KB.
///
/// This module's whole failure mode is invisibility: on the affected machine the
/// app wrote nothing to disk at all, and the crash had to be recovered from
/// `coredumpctl`. So every decision here leaves a line behind.
pub fn log_line(line: &str) {
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let entry = format!("[{stamp}] {line}\n");
    eprint!("[render-guard] {line}\n");

    let Some(path) = log_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 512 * 1024 {
            let _ = std::fs::rename(&path, path.with_extension("log.1"));
        }
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(entry.as_bytes());
    }
}

/// Pick the render mode for this launch and apply it to the environment.
///
/// MUST run before Tauri initializes GTK/WebKit — the variables are read when
/// the webview is created, so setting them later has no effect.
#[cfg(target_os = "linux")]
pub fn apply_render_mode() -> String {
    // WebKitGTK's DMABUF renderer paints a black window on several Linux setups
    // (NVIDIA proprietary drivers, VMs, some Mesa versions), where the app runs
    // but never composites. Cheap, so it stays on unconditionally; it is simply
    // not sufficient for the driver crash this module handles.
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    forget_inherited_software();

    // The user's own choice always wins, and is never persisted over: someone
    // debugging with an explicit variable does not want it remembered.
    if std::env::var_os("LIBGL_ALWAYS_SOFTWARE").is_some() {
        log_line("launch: LIBGL_ALWAYS_SOFTWARE set by the environment — leaving it alone");
        return MODE_SOFTWARE.to_string();
    }

    // Escape hatch from the shell; the notice's button does the same.
    if std::env::var("ORQUESTA_FORCE_GPU").map(|v| v != "0").unwrap_or(false) {
        log_line("launch: ORQUESTA_FORCE_GPU set — clearing software mode and the failure count");
        let state = RenderState { last_launch: Some(now()), pending: true, ..RenderState::default() };
        write_state(&state);
        // Once per launch from the shell: a restart inherits it, and would come
        // back to the same driver crash forever.
        std::env::remove_var("ORQUESTA_FORCE_GPU");
        return MODE_GPU.to_string();
    }

    let fingerprint = graphics_fingerprint();
    let (mut state, launch) = decide_launch(read_state(), &fingerprint, chrono::Local::now());
    for line in &launch.log {
        log_line(line);
    }

    if launch.mode == MODE_SOFTWARE {
        std::env::set_var("LIBGL_ALWAYS_SOFTWARE", "1");
        std::env::set_var(SOFTWARE_IS_OURS, "1");
    }
    PROBING.store(state.probing, Ordering::SeqCst);

    state.pending = true;
    state.last_launch = Some(now());
    write_state(&state);

    log_line(&format!(
        "launch: render mode = {}{} (failures={}, unconfirmed={})",
        launch.mode,
        if state.probing { " (retrying the GPU)" } else { "" },
        state.failures,
        state.unconfirmed
    ));
    launch.mode
}

/// Marks a LIBGL_ALWAYS_SOFTWARE that this module set. A restart inherits the
/// environment, and without the mark our own choice would read as the user's.
#[cfg(target_os = "linux")]
const SOFTWARE_IS_OURS: &str = "ORQUESTA_RENDER_AUTO";

#[cfg(target_os = "linux")]
fn forget_inherited_software() {
    if std::env::var_os(SOFTWARE_IS_OURS).is_some() {
        std::env::remove_var(SOFTWARE_IS_OURS);
        std::env::remove_var("LIBGL_ALWAYS_SOFTWARE");
    }
}

/// Relaunch the app. Called from the main thread, `AppHandle::restart` skips
/// the exit events, so what they do is done here first. Never returns.
#[cfg(target_os = "linux")]
fn relaunch(app: &tauri::AppHandle) {
    use tauri::Manager;
    // Not a crash: keep the watchdog from reading the exit as one.
    mark_shutdown();
    if let Some(state) = app.try_state::<std::sync::Arc<crate::state::AppState>>() {
        crate::cloud::stop_all_shares_blocking(&state);
    }
    app.restart();
}

/// This launch is a GPU retry that has not been confirmed yet.
static PROBING: AtomicBool = AtomicBool::new(false);

/// What [`decide_launch`] chose, and why, for the log.
#[derive(Debug)]
pub struct Launch {
    pub mode: String,
    pub log: Vec<String>,
}

/// Put `state` into software mode after a failure on the GPU.
fn enter_software(state: &mut RenderState, fingerprint: &str, reason: &str, at: &str) {
    state.mode = MODE_SOFTWARE.to_string();
    state.failures += 1;
    state.last_failure = Some(at.to_string());
    state.reason = Some(format!("{reason}; rendering in software"));
    state.gpu_fingerprint = Some(fingerprint.to_string());
    state.unconfirmed = 0;
    state.probing = false;
}

/// Record a GPU retry that failed: stay in software, wait longer next time.
fn probe_failed(state: &mut RenderState, fingerprint: &str, reason: &str, at: &str) {
    state.failures += 1;
    state.failed_probes += 1;
    state.last_failure = Some(at.to_string());
    state.reason = Some(format!("{reason}; rendering in software"));
    state.gpu_fingerprint = Some(fingerprint.to_string());
    state.probing = false;
}

/// Days to wait, with an unchanged graphics stack, before the next GPU retry.
pub fn probe_interval_days(failed_probes: u32) -> i64 {
    PROBE_BASE_DAYS
        .saturating_mul(1i64 << failed_probes.min(16))
        .min(PROBE_MAX_DAYS)
}

/// Pick this launch's mode from the stored state. Pure, so it can be tested:
/// the caller applies the environment and writes the state back.
pub fn decide_launch(
    mut state: RenderState,
    fingerprint: &str,
    now: chrono::DateTime<chrono::Local>,
) -> (RenderState, Launch) {
    let at = now.to_rfc3339();
    let mut log = Vec::new();

    // A GPU retry left over from the previous launch. `pending` still set means
    // its renderer never even came up: on a driver known to be bad, call that
    // a failure. Otherwise it came up but the app closed before the retry was
    // confirmed, which says nothing either way: it runs again.
    if state.probing {
        if state.pending {
            probe_failed(&mut state, fingerprint, "the GPU retry never confirmed a renderer", &at);
            log.push("launch: previous GPU retry never confirmed a renderer — staying in software".into());
        } else {
            state.probing = false;
            log.push("launch: previous GPU retry closed before it was confirmed — retrying".into());
        }
    } else if state.pending && state.mode != MODE_SOFTWARE {
        // Counted now because the launch that suffered it could not count it
        // itself: the process was killed or the machine lost power before the
        // watchdog's first look. Once is usually exactly that, not the driver.
        state.unconfirmed += 1;
        log.push(format!(
            "launch: previous run never confirmed a renderer ({} in a row)",
            state.unconfirmed
        ));
        if state.unconfirmed >= UNCONFIRMED_BEFORE_SOFTWARE {
            let reason = format!(
                "the webview renderer failed to start on {} launches in a row",
                state.unconfirmed
            );
            enter_software(&mut state, fingerprint, &reason, &at);
        }
    }
    state.pending = false;

    if state.mode != MODE_SOFTWARE {
        return (state, Launch { mode: MODE_GPU.to_string(), log });
    }

    // State files from before 0.1.49 have no fingerprint: they went to
    // software on a single unconfirmed launch, so they get a retry too.
    let changed = state.gpu_fingerprint.as_deref() != Some(fingerprint);
    let waited = state
        .last_failure
        .as_deref()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|t| now.signed_duration_since(t).num_days())
        .unwrap_or(i64::MAX);
    let due = waited >= probe_interval_days(state.failed_probes);

    if changed || due {
        state.probing = true;
        log.push(if changed {
            "launch: graphics stack changed since software mode was chosen — retrying the GPU".into()
        } else {
            format!("launch: {waited} days in software mode — retrying the GPU")
        });
        return (state, Launch { mode: MODE_GPU.to_string(), log });
    }

    (state, Launch { mode: MODE_SOFTWARE.to_string(), log })
}

/// What the GPU path depends on, as one comparable string: the kernel (which
/// carries nouveau/amdgpu/i915), the DRM drivers bound to each card, the
/// proprietary NVIDIA module's version and the installed Mesa's libgallium.
/// Read from /proc and /sys only: it runs before GTK, on every launch.
#[cfg(target_os = "linux")]
pub fn graphics_fingerprint() -> String {
    use std::collections::BTreeSet;
    let mut parts = Vec::new();

    if let Ok(k) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
        parts.push(format!("kernel={}", k.trim()));
    }

    let mut drivers = BTreeSet::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            // card0, card1 — not the connectors (card0-HDMI-A-1).
            if !name.starts_with("card") || name.contains('-') {
                continue;
            }
            if let Ok(link) = std::fs::read_link(e.path().join("device").join("driver")) {
                if let Some(d) = link.file_name() {
                    drivers.insert(d.to_string_lossy().to_string());
                }
            }
        }
    }
    parts.push(format!("drm={}", drivers.into_iter().collect::<Vec<_>>().join(",")));

    if let Ok(v) = std::fs::read_to_string("/sys/module/nvidia/version") {
        parts.push(format!("nvidia={}", v.trim()));
    }

    let mut gallium = BTreeSet::new();
    for dir in ["/usr/lib/x86_64-linux-gnu", "/usr/lib/aarch64-linux-gnu", "/usr/lib64", "/usr/lib"] {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with("libgallium-") && name.ends_with(".so") {
                    gallium.insert(name);
                }
            }
        }
    }
    if !gallium.is_empty() {
        parts.push(format!("mesa={}", gallium.into_iter().collect::<Vec<_>>().join(",")));
    }

    parts.join(";")
}

#[cfg(not(target_os = "linux"))]
pub fn apply_render_mode() -> String {
    MODE_GPU.to_string()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn now() -> String {
    chrono::Local::now().to_rfc3339()
}

/// Set as soon as the app is on its way out.
///
/// Quitting kills the renderer too, and the watchdog cannot tell that apart
/// from a driver crash — so without this flag closing the window would count as
/// a graphics failure and, worse, relaunch the app the user just closed.
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

/// Called from the window/exit events. Idempotent.
pub fn mark_shutdown() {
    if SHUTTING_DOWN.swap(true, Ordering::SeqCst) {
        return;
    }
    // Closed before the watchdog's first look: this launch says nothing about
    // the driver. Left pending, the next launch would count it as a crash and
    // pin the app to software rendering for good.
    #[cfg(target_os = "linux")]
    if LAUNCHED.get().is_some_and(|t| t.elapsed() <= POLL_INTERVAL) {
        let mut state = read_state();
        if state.pending {
            state.pending = false;
            write_state(&state);
            log_line("closed before the renderer check — not counted as a failure");
        }
    }
}

/// When the watchdog started.
#[cfg(target_os = "linux")]
static LAUNCHED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_shutting_down() -> bool {
    SHUTTING_DOWN.load(Ordering::SeqCst)
}

/// Is a `WebKitWebProcess` of ours running?
///
/// `comm` is capped at 15 characters by the kernel, so the renderer shows up as
/// `WebKitWebProces` — and the network process as `WebKitNetworkPr`, which is
/// why the match is on the prefix and not on a contains().
#[cfg(target_os = "linux")]
fn renderer_alive() -> bool {
    let me = std::process::id();
    let Ok(entries) = std::fs::read_dir("/proc") else { return false };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str() else { continue };
        if !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };

        // comm is parenthesised and may itself contain spaces or parens, so the
        // fields after it are found from the LAST ')'.
        let Some(open) = stat.find('(') else { continue };
        let Some(close) = stat.rfind(')') else { continue };
        if close <= open {
            continue;
        }
        if !stat[open + 1..close].starts_with("WebKitWebProces") {
            continue;
        }
        // After the ')': state, then ppid.
        let mut rest = stat[close + 1..].split_whitespace();
        let _state = rest.next();
        if rest.next().and_then(|p| p.parse::<u32>().ok()) == Some(me) {
            return true;
        }
    }
    false
}

/// Watch the renderer for the life of the app, and escalate if it dies.
#[cfg(target_os = "linux")]
pub fn start_watchdog(app: tauri::AppHandle, booted_mode: String) {
    let _ = LAUNCHED.set(std::time::Instant::now());
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let mut seen: Option<std::time::Instant> = None;
        let mut misses = 0u32;

        loop {
            std::thread::sleep(POLL_INTERVAL);

            if is_shutting_down() {
                return;
            }

            if renderer_alive() {
                match seen {
                    None => {
                        seen = Some(std::time::Instant::now());
                        // The renderer is up, so this launch worked. Clearing
                        // `pending` here — rather than at exit — is what makes
                        // a kill -9 or a power cut indistinguishable from a
                        // clean run, instead of counting as a graphics failure.
                        let mut state = read_state();
                        state.pending = false;
                        state.unconfirmed = 0;
                        write_state(&state);
                        log_line(&format!(
                            "renderer up after {:?} in {booted_mode} mode",
                            started.elapsed()
                        ));
                    }
                    // A GPU retry is only good once it outlives the window in
                    // which the known driver crash lands.
                    Some(up) if PROBING.load(Ordering::SeqCst) && up.elapsed() >= PROBE_CONFIRM => {
                        PROBING.store(false, Ordering::SeqCst);
                        let state = RenderState {
                            last_launch: read_state().last_launch,
                            ..RenderState::default()
                        };
                        write_state(&state);
                        log_line(&format!(
                            "GPU retry confirmed after {:?} — back to GPU rendering",
                            up.elapsed()
                        ));
                    }
                    Some(_) => {}
                }
                misses = 0;
                continue;
            }

            if seen.is_none() {
                if started.elapsed() < RENDERER_GRACE {
                    continue;
                }
                log_line("renderer never appeared within the grace period");
                escalate(&app, &booted_mode, "the webview renderer never started");
                return;
            }

            misses += 1;
            if misses < MISSES_BEFORE_DEAD {
                continue;
            }

            log_line(&format!(
                "renderer died after {:?} in {booted_mode} mode",
                started.elapsed()
            ));
            escalate(&app, &booted_mode, "the webview renderer crashed");
            return;
        }
    });
}

#[cfg(not(target_os = "linux"))]
pub fn start_watchdog(_app: tauri::AppHandle, _booted_mode: String) {}

/// Record the failure and, if there is somewhere better to go, restart into it.
#[cfg(target_os = "linux")]
fn escalate(app: &tauri::AppHandle, booted_mode: &str, what: &str) {
    // Belt and braces around the shutdown flag: if there is no window left,
    // the renderer is gone because the app is closing, not because it crashed.
    // Getting this wrong relaunches an app the user deliberately quit.
    use tauri::Manager;
    if is_shutting_down() || app.webview_windows().is_empty() {
        log_line("renderer gone while the app was closing — not a graphics failure");
        return;
    }

    let mut state = read_state();
    state.pending = false; // the failure is now recorded explicitly
    let fingerprint = graphics_fingerprint();

    if PROBING.swap(false, Ordering::SeqCst) {
        // `mode` is still "software" on disk; only the retry bookkeeping moves.
        probe_failed(&mut state, &fingerprint, &format!("{what} again on the GPU retry"), &now());
        write_state(&state);
        log_line(&format!(
            "GPU retry failed — restarting in software, next retry in {} days",
            probe_interval_days(state.failed_probes)
        ));
        relaunch(app);
        return;
    }

    if booted_mode == MODE_SOFTWARE {
        state.failures += 1;
        state.last_failure = Some(now());
        state.reason = Some(format!("{what}; rendering in software"));
        // Software rendering does not touch the GPU driver, so there is no
        // further fallback to try. Restarting would only loop.
        write_state(&state);
        log_line("already in software mode — not restarting, there is nothing left to fall back to");
        return;
    }

    enter_software(&mut state, &fingerprint, what, &now());
    write_state(&state);
    log_line("restarting with LIBGL_ALWAYS_SOFTWARE=1");

    relaunch(app);
}

/// What the frontend needs to explain a degraded session to the user.
#[derive(Serialize)]
pub struct RenderDiagnostics {
    pub mode: String,
    /// Whether THIS process renders on the CPU. `mode` is what the next launch
    /// will use, and misses a LIBGL_ALWAYS_SOFTWARE set by the user.
    pub software: bool,
    pub failures: u32,
    pub reason: Option<String>,
    pub last_failure: Option<String>,
    pub log_path: Option<String>,
}

/// The notice's "Try the GPU" button: forget the failures and relaunch on the
/// GPU. If the driver is still bad the watchdog brings the app back in
/// software, exactly as on the first crash.
#[tauri::command]
pub fn render_try_gpu(app: tauri::AppHandle) {
    #[cfg(target_os = "linux")]
    {
        let state = RenderState::default();
        write_state(&state);
        log_line("user asked to retry the GPU — relaunching");
        relaunch(&app);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = app;
}

#[tauri::command]
pub fn render_diagnostics() -> RenderDiagnostics {
    let state = read_state();
    RenderDiagnostics {
        mode: state.mode,
        software: cfg!(target_os = "linux")
            && std::env::var("LIBGL_ALWAYS_SOFTWARE")
                .is_ok_and(|v| matches!(v.as_str(), "1" | "true" | "yes" | "y")),
        failures: state.failures,
        reason: state.reason,
        last_failure: state.last_failure,
        log_path: log_path().map(|p| p.to_string_lossy().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    const FP: &str = "kernel=6.8.0;drm=amdgpu;mesa=libgallium-25.2.8.so";

    fn at(day: u32) -> chrono::DateTime<chrono::Local> {
        chrono::Local.with_ymd_and_hms(2026, 12, day, 12, 0, 0).unwrap()
    }

    fn software_since(day: u32, fp: Option<&str>) -> RenderState {
        RenderState {
            mode: MODE_SOFTWARE.into(),
            failures: 1,
            last_failure: Some(at(day).to_rfc3339()),
            gpu_fingerprint: fp.map(Into::into),
            ..RenderState::default()
        }
    }

    #[test]
    fn state_is_replaced_whole() {
        let dir = std::env::temp_dir().join(format!("orq-render-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("render-state.json");
        std::fs::write(&path, "a much longer previous content").unwrap();
        replace_file(&path, "{}").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file left");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_our_own_software_choice_is_forgotten() {
        std::env::remove_var(SOFTWARE_IS_OURS);
        std::env::set_var("LIBGL_ALWAYS_SOFTWARE", "1");
        forget_inherited_software();
        assert!(std::env::var_os("LIBGL_ALWAYS_SOFTWARE").is_some(), "the user's own variable stays");
        std::env::set_var(SOFTWARE_IS_OURS, "1");
        forget_inherited_software();
        assert!(std::env::var_os("LIBGL_ALWAYS_SOFTWARE").is_none());
        assert!(std::env::var_os(SOFTWARE_IS_OURS).is_none());
    }

    #[test]
    fn one_unconfirmed_launch_stays_on_gpu() {
        let state = RenderState { pending: true, ..RenderState::default() };
        let (state, launch) = decide_launch(state, FP, at(10));
        assert_eq!(launch.mode, MODE_GPU);
        assert_eq!(state.mode, MODE_GPU);
        assert_eq!(state.unconfirmed, 1);
    }

    #[test]
    fn two_unconfirmed_launches_in_a_row_go_software() {
        let state = RenderState { pending: true, unconfirmed: 1, ..RenderState::default() };
        let (state, launch) = decide_launch(state, FP, at(10));
        assert_eq!(launch.mode, MODE_SOFTWARE);
        assert_eq!(state.mode, MODE_SOFTWARE);
        assert_eq!(state.gpu_fingerprint.as_deref(), Some(FP));
        assert!(!state.probing);
    }

    #[test]
    fn legacy_software_state_without_fingerprint_retries_gpu() {
        // The exact file that kept a working Radeon in software for two months.
        let state = software_since(1, None);
        let (state, launch) = decide_launch(state, FP, at(2));
        assert_eq!(launch.mode, MODE_GPU);
        assert!(state.probing);
        assert_eq!(state.mode, MODE_SOFTWARE, "stays software on disk until confirmed");
    }

    #[test]
    fn same_stack_waits_before_retrying() {
        let (_, launch) = decide_launch(software_since(1, Some(FP)), FP, at(5));
        assert_eq!(launch.mode, MODE_SOFTWARE);
        let (state, launch) = decide_launch(software_since(1, Some(FP)), FP, at(8));
        assert_eq!(launch.mode, MODE_GPU);
        assert!(state.probing);
    }

    #[test]
    fn changed_stack_retries_at_once() {
        let (state, launch) =
            decide_launch(software_since(10, Some(FP)), "kernel=6.8.0;drm=amdgpu;mesa=libgallium-25.3.0.so", at(10));
        assert_eq!(launch.mode, MODE_GPU);
        assert!(state.probing);
    }

    #[test]
    fn retry_whose_renderer_never_came_up_backs_off() {
        let mut state = software_since(1, Some(FP));
        state.probing = true;
        state.pending = true;
        let (state, launch) = decide_launch(state, FP, at(10));
        assert_eq!(launch.mode, MODE_SOFTWARE);
        assert_eq!(state.failed_probes, 1);
        assert!(!state.probing);
        // Next retry only after the doubled interval.
        let (_, launch) = decide_launch(state.clone(), FP, at(23));
        assert_eq!(launch.mode, MODE_SOFTWARE);
        let (_, launch) = decide_launch(state, FP, at(24));
        assert_eq!(launch.mode, MODE_GPU);
    }

    #[test]
    fn retry_closed_before_confirmation_runs_again() {
        let mut state = software_since(1, Some(FP));
        state.probing = true;
        state.pending = false;
        let (state, launch) = decide_launch(state, FP, at(10));
        assert_eq!(launch.mode, MODE_GPU);
        assert!(state.probing);
        assert_eq!(state.failed_probes, 0);
    }

    #[test]
    fn unconfirmed_software_launch_says_nothing_about_the_gpu() {
        let mut state = software_since(10, Some(FP));
        state.pending = true;
        let (state, launch) = decide_launch(state, FP, at(11));
        assert_eq!(launch.mode, MODE_SOFTWARE);
        assert_eq!(state.unconfirmed, 0);
        assert_eq!(state.failures, 1);
    }

    #[test]
    fn interval_doubles_and_caps() {
        assert_eq!(probe_interval_days(0), 7);
        assert_eq!(probe_interval_days(1), 14);
        assert_eq!(probe_interval_days(3), 56);
        assert_eq!(probe_interval_days(4), 90);
        assert_eq!(probe_interval_days(40), 90);
    }

    #[test]
    fn old_state_file_still_parses() {
        let json = r#"{"mode":"software","failures":1,"pending":false,
            "last_launch":"2026-12-18T22:30:32-03:00",
            "last_failure":"2026-10-11T07:31:52-03:00",
            "reason":"the GPU driver crashed the webview renderer; rendering in software"}"#;
        let state: RenderState = serde_json::from_str(json).unwrap();
        assert_eq!(state.gpu_fingerprint, None);
        assert!(!state.probing);
    }
}
