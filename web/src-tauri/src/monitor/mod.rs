//! Background kiln monitor.
//!
//! A single in-process poller (the "supervisor") owns all kiln state: it polls
//! the firmware `/api/status` endpoint, records a rolling temperature history,
//! detects state transitions, and fires local notifications on error / complete
//! / connection loss. The frontend reads this state through Tauri commands and
//! live events instead of polling the Pico itself, so there is exactly one
//! poller hitting the (2-connection-limited) controller.
//!
//! When the kiln becomes active (RUNNING / TUNING / a profile scheduled), the
//! frontend promotes monitoring to the `tauri-plugin-background-service`
//! foreground service, which keeps the OS process (and therefore this same
//! supervisor task) alive while the app is backgrounded. See `service.rs`.

pub mod commands;
pub mod service;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::watch;

/// Rolling history retention window (4 hours).
const HISTORY_MAX_AGE_MS: i64 = 4 * 60 * 60 * 1000;
/// Hard cap on retained samples (defensive; ~2880 at 5s over 4h).
const HISTORY_MAX_POINTS: usize = 6000;
/// Grace period a "connection lost while active" must persist before alerting.
const CONN_LOST_ALERT_MS: i64 = 10 * 60 * 1000;
/// Persist the history file at most this often.
const HISTORY_PERSIST_INTERVAL_MS: i64 = 30 * 1000;
/// The history file is append-only; it is rewritten (compacted) once this many
/// rows that already left the in-memory window pile up in it. ~1.4 h of 5 s
/// samples at steady state, so the full-file rewrite happens about once an hour
/// instead of every 30 s.
const HISTORY_COMPACT_SLACK: usize = 1000;
/// Consecutive failed polls before the data counts as stale (UI banner,
/// "unreachable" notification). One miss is routine on a busy 2-connection
/// controller; two in a row (>= ~15 s at the RUNNING cadence) is an outage.
const STALE_AFTER_FAILURES: u32 = 2;
/// HTTP request timeout for a status poll.
const POLL_TIMEOUT_MS: u64 = 10_000;
/// TCP connect timeout. On a LAN the connect either completes in well under a
/// second or the kiln is off-network; failing fast keeps the radio from being
/// held awake for the full request timeout on every offline attempt.
const CONNECT_TIMEOUT_MS: u64 = 3_000;
/// Ceiling for the offline retry delay (see `backoff_delay`).
const OFFLINE_MAX_DELAY: Duration = Duration::from_secs(60);
/// After a control command the firmware can take a second or two to reflect the
/// new state, so a refresh kicks off a short window of fast polls instead of a
/// single (likely-still-stale) poll.
const REFRESH_BURST_MS: i64 = 12_000;
const BURST_INTERVAL: Duration = Duration::from_millis(1500);

/// A single temperature sample served to the frontend live chart.
#[derive(Debug, Clone, Serialize)]
pub struct HistoryPoint {
    /// Wall-clock time, epoch milliseconds (monotonic across the buffer).
    pub t: i64,
    pub temp: f64,
    /// Setpoint; `None` when idle / natural cooling (SSR off).
    pub target: Option<f64>,
    pub state: String,
}

/// Health snapshot that drives the "service not running" toast in the app.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MonitoringStatus {
    /// The supervisor poll loop is alive and can poll the configured URL (false
    /// without a URL, or with one it cannot poll, see `last_error`).
    pub running: bool,
    /// Kiln is in an active state (RUNNING / TUNING / scheduled) — the
    /// foreground service should be running.
    pub active: bool,
    /// Last status poll succeeded.
    pub reachable: bool,
    /// The last reading is out of date: `STALE_AFTER_FAILURES` polls failed in
    /// a row. The UI must not present it as live.
    pub stale: bool,
    pub url: Option<String>,
    pub last_error: Option<String>,
    /// Epoch ms of the last successful poll.
    pub last_ok: Option<i64>,
    /// Age of the last successful poll when this snapshot was taken.
    pub last_ok_age_ms: Option<i64>,
}

impl MonitoringStatus {
    /// Equality ignoring the always-moving `last_ok` / age, so the monitoring
    /// event fires on a real health change and not on every successful poll.
    fn same_health(&self, other: &Self) -> bool {
        Self {
            last_ok: None,
            last_ok_age_ms: None,
            ..self.clone()
        } == Self {
            last_ok: None,
            last_ok_age_ms: None,
            ..other.clone()
        }
    }
}

/// Latest raw `/api/status` plus how trustworthy it still is. Returned by
/// `get_kiln_status` so a frozen RUNNING temperature can't masquerade as live.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KilnSnapshot {
    pub status: Value,
    pub stale: bool,
    /// Age of this reading (ms since the poll that produced it).
    pub age_ms: i64,
}

struct MonitorState {
    url: Option<String>,
    /// Raw `/api/status` JSON from the last successful poll, passed through to
    /// the frontend verbatim (it already models `KilnStatus`).
    latest: Option<Value>,
    last_state: Option<String>,
    is_active: bool,
    reachable: bool,
    last_error: Option<String>,
    last_ok: Option<i64>,
    /// Epoch ms of the first failure in the current outage (for the 10-min
    /// connection-lost alert). Cleared on any success.
    first_fail: Option<i64>,
    conn_lost_alerted: bool,
    history: Vec<HistoryPoint>,
    last_persist: i64,
    /// Last rendered ongoing-notification text; skip re-posting when unchanged.
    last_notif: Option<String>,
    /// Epoch ms until which the supervisor polls at `BURST_INTERVAL` (set by a
    /// refresh so a control action is reflected quickly).
    burst_until: i64,
    /// Consecutive failed polls; drives the offline backoff. Cleared on success.
    consecutive_failures: u32,
    /// Rows currently in the history file (including ones already evicted from
    /// `history`); 0 forces the next persist to rewrite the whole file.
    persisted_rows: usize,
    /// Timestamp of the newest sample already in the history file.
    persisted_t: i64,
    /// Health last pushed as `kiln://monitoring`, to emit on change only.
    last_health: Option<MonitoringStatus>,
}

impl MonitorState {
    fn new() -> Self {
        Self {
            url: None,
            latest: None,
            last_state: None,
            is_active: false,
            reachable: false,
            last_error: None,
            last_ok: None,
            first_fail: None,
            conn_lost_alerted: false,
            history: Vec::new(),
            last_persist: 0,
            last_notif: None,
            burst_until: 0,
            consecutive_failures: 0,
            persisted_rows: 0,
            persisted_t: 0,
            last_health: None,
        }
    }
}

struct Inner {
    state: Mutex<MonitorState>,
    /// Set while the foreground-service keepalive is engaged.
    fgs_active: AtomicBool,
    http: reqwest::Client,
    data_dir: Mutex<Option<std::path::PathBuf>>,
    /// Wakes the supervisor loop for an immediate poll (refresh requests, URL
    /// changes). With nothing to poll the loop waits on this alone.
    wake: tokio::sync::Notify,
    /// Mirrors `MonitorState::is_active` so the foreground service can sleep
    /// until it flips instead of polling a flag on a timer.
    active_tx: watch::Sender<bool>,
    /// Serialises history-file I/O (blocking pool tasks could otherwise reorder).
    io_lock: Mutex<()>,
}

impl Inner {
    // Release builds use `panic = "abort"` (see Cargo.toml), so a panic never
    // unwinds past a held lock and a poisoned mutex is unreachable: unwrap.
    fn st(&self) -> std::sync::MutexGuard<'_, MonitorState> {
        self.state.lock().expect("monitor state lock poisoned")
    }

    fn dir(&self) -> std::sync::MutexGuard<'_, Option<std::path::PathBuf>> {
        self.data_dir.lock().expect("monitor dir lock poisoned")
    }
}

#[derive(Clone)]
pub struct Monitor {
    inner: Arc<Inner>,
}

/// A transition-derived alert to fire after releasing the state lock.
enum Alert {
    Error(String),
    Complete,
    ConnectionLost,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Active = something worth keeping the foreground service alive for.
fn compute_active(status: &Value) -> bool {
    let state = status.get("state").and_then(Value::as_str).unwrap_or("");
    if matches!(state, "RUNNING" | "TUNING") {
        return true;
    }
    // A pending scheduled profile keeps us watching even while IDLE.
    status
        .get("scheduled_profile")
        .map(|v| !v.is_null())
        .unwrap_or(false)
}

/// Why `url` can't be polled, if it can't. reqwest is built without TLS (the
/// firmware serves plain HTTP), so an `https://` address would otherwise fail
/// as an opaque connect error on every poll.
fn unsupported_url_reason(url: &str) -> Option<&'static str> {
    url.get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        .then_some("Background monitoring only supports http:// kiln addresses (https:// is not supported).")
}

/// Build the health snapshot for `st` at time `now`.
fn build_health(st: &MonitorState, now: i64) -> MonitoringStatus {
    let unsupported = st.url.as_deref().and_then(unsupported_url_reason);
    MonitoringStatus {
        running: st.url.is_some() && unsupported.is_none(),
        active: st.is_active,
        reachable: st.reachable,
        stale: st.consecutive_failures >= STALE_AFTER_FAILURES,
        url: st.url.clone(),
        last_error: unsupported
            .map(str::to_string)
            .or_else(|| st.last_error.clone()),
        last_ok: st.last_ok,
        last_ok_age_ms: st.last_ok.map(|t| (now - t).max(0)),
    }
}

impl Monitor {
    pub fn new() -> Self {
        // No TLS config: reqwest is built without it (see Cargo.toml).
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(CONNECT_TIMEOUT_MS))
            .timeout(Duration::from_millis(POLL_TIMEOUT_MS))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(MonitorState::new()),
                fgs_active: AtomicBool::new(false),
                http,
                data_dir: Mutex::new(None),
                wake: tokio::sync::Notify::new(),
                active_tx: watch::channel(false).0,
                io_lock: Mutex::new(()),
            }),
        }
    }

    /// Wire up the app data dir and rehydrate persisted URL + history. Called
    /// once during `setup()`.
    pub fn attach<R: Runtime>(&self, app: &AppHandle<R>) {
        if let Ok(dir) = app.path().app_data_dir() {
            let _ = std::fs::create_dir_all(&dir);
            *self.inner.dir() = Some(dir.clone());
            // Restore URL.
            if let Ok(url) = std::fs::read_to_string(dir.join("kiln_url.txt")) {
                let url = url.trim().to_string();
                if !url.is_empty() {
                    self.inner.st().url = Some(url);
                }
            }
            // Restore history (best effort).
            if let Ok(csv) = std::fs::read_to_string(dir.join("kiln_history.csv")) {
                let loaded = load_history_csv(&csv, now_ms());
                let mut st = self.inner.st();
                st.persisted_t = loaded.points.last().map_or(0, |p| p.t);
                // A file that doesn't end in a newline (killed mid-append) would
                // glue the next appended row onto the torn one: rewrite it.
                st.persisted_rows = if loaded.clean { loaded.file_rows } else { 0 };
                st.history = loaded.points;
            }
        }
    }

    pub fn set_fgs_active(&self, active: bool) {
        self.inner.fgs_active.store(active, Ordering::SeqCst);
        if !active {
            // Force a fresh notification render on the next promotion.
            self.inner.st().last_notif = None;
        }
    }

    /// Watch the "kiln is active" flag (the foreground service sleeps on it).
    pub fn subscribe_active(&self) -> watch::Receiver<bool> {
        self.inner.active_tx.subscribe()
    }

    fn set_active(&self, st: &mut MonitorState, active: bool) {
        st.is_active = active;
        self.inner.active_tx.send_if_modified(|v| {
            let changed = *v != active;
            *v = active;
            changed
        });
    }

    pub fn get_url(&self) -> Option<String> {
        self.inner.st().url.clone()
    }

    /// Update the polled URL. Resets history when the target changes (different
    /// kiln) and persists both to disk so a `START_STICKY` relaunch — which has
    /// no webview to re-supply the URL — can keep polling.
    pub fn set_url(&self, url: Option<String>) {
        let url = url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
        let dir = self.inner.dir().clone();
        {
            let mut st = self.inner.st();
            if st.url == url {
                return;
            }
            st.url = url.clone();
            // Different kiln → stale history.
            st.history.clear();
            st.latest = None;
            st.last_state = None;
            st.reachable = false;
            st.last_ok = None;
            st.last_error = None;
            st.first_fail = None;
            st.conn_lost_alerted = false;
            st.consecutive_failures = 0;
            st.persisted_rows = 0;
            st.persisted_t = 0;
            self.set_active(&mut st, false);
        }
        if let Some(dir) = dir {
            match &url {
                Some(u) => {
                    let _ = std::fs::write(dir.join("kiln_url.txt"), u);
                }
                None => {
                    let _ = std::fs::remove_file(dir.join("kiln_url.txt"));
                }
            }
            // Serialised with history writes so an in-flight append of the old
            // kiln's rows can't recreate the file after this delete.
            let _io = self.inner.io_lock.lock().expect("io lock poisoned");
            let _ = std::fs::remove_file(dir.join("kiln_history.csv"));
        }
        // Poll the new target now (or go back to sleep if there is none).
        self.inner.wake.notify_one();
    }

    pub fn snapshot_status(&self) -> Option<KilnSnapshot> {
        let st = self.inner.st();
        let status = st.latest.clone()?;
        Some(KilnSnapshot {
            status,
            stale: st.consecutive_failures >= STALE_AFTER_FAILURES,
            age_ms: st.last_ok.map_or(0, |t| (now_ms() - t).max(0)),
        })
    }

    /// The newest `limit` samples (all of them without a limit); the UI shows a
    /// few hundred of the up-to-6000 retained, so don't ship the rest.
    pub fn history(&self, limit: Option<usize>) -> Vec<HistoryPoint> {
        let st = self.inner.st();
        let start = limit.map_or(0, |n| st.history.len().saturating_sub(n));
        st.history[start..].to_vec()
    }

    pub fn monitoring_status(&self) -> MonitoringStatus {
        build_health(&self.inner.st(), now_ms())
    }

    /// Emit `kiln://monitoring` only when the health changed since the last
    /// emission; a frontend that missed one re-reads via `monitoring_status`.
    fn emit_monitoring_if_changed<R: Runtime>(&self, app: &AppHandle<R>) {
        let health = {
            let mut st = self.inner.st();
            let health = build_health(&st, now_ms());
            if st.last_health.as_ref().is_some_and(|p| p.same_health(&health)) {
                return;
            }
            st.last_health = Some(health.clone());
            health
        };
        let _ = app.emit("kiln://monitoring", health);
    }

    /// A URL the supervisor can actually poll.
    fn pollable_url(&self) -> Option<String> {
        self.get_url()
            .filter(|u| unsupported_url_reason(u).is_none())
    }

    /// Poll interval for the current state.
    fn cadence(&self) -> Duration {
        let (state, failures) = {
            let st = self.inner.st();
            (
                st.latest
                    .as_ref()
                    .and_then(|v| v.get("state").and_then(Value::as_str))
                    .map(str::to_string),
                st.consecutive_failures,
            )
        };
        let base = match state.as_deref() {
            Some("TUNING") => Duration::from_secs(2),
            Some("RUNNING") => Duration::from_secs(5),
            Some("ERROR") => Duration::from_secs(15),
            _ => Duration::from_secs(30),
        };
        backoff_delay(base, failures)
    }

    /// Request the supervisor to poll now and enter a short fast-poll burst, so
    /// a control action shows up quickly despite the firmware's update lag.
    /// Goes through the single loop rather than polling here, preserving the
    /// one-poller-per-kiln invariant.
    ///
    /// A no-op while the kiln is failing: the UI re-nudges on every status
    /// refetch while it has no data, and honouring that would turn the offline
    /// backoff into a 1.5 s poll loop. A URL change wakes the loop by itself.
    pub fn request_refresh(&self) {
        {
            let mut st = self.inner.st();
            if st.consecutive_failures > 0 {
                return;
            }
            st.burst_until = now_ms() + REFRESH_BURST_MS;
        }
        self.inner.wake.notify_one();
    }

    /// Delay before the next poll: fast during a refresh burst, otherwise the
    /// state-dependent cadence.
    fn next_delay(&self) -> Duration {
        if now_ms() < self.inner.st().burst_until {
            BURST_INTERVAL
        } else {
            self.cadence()
        }
    }

    /// One poll cycle. Never holds the state lock across the network await.
    async fn poll_once<R: Runtime>(&self, app: &AppHandle<R>) {
        let Some(url) = self.pollable_url() else {
            // No URL, or one we can't poll: nothing to do but report it.
            self.emit_monitoring_if_changed(app);
            return;
        };

        let result = self
            .inner
            .http
            .get(format!("{}/api/status", url.trim_end_matches('/')))
            .send()
            .await;

        let outcome = match result {
            Ok(resp) if resp.status().is_success() => {
                resp.json::<Value>().await.map_err(|e| e.to_string())
            }
            Ok(resp) => Err(format!("HTTP {}", resp.status().as_u16())),
            Err(e) => Err(e.to_string()),
        };

        match outcome {
            Ok(status) => self.on_poll_ok(app, status),
            Err(err) => self.on_poll_err(app, err),
        }
    }

    fn on_poll_ok<R: Runtime>(&self, app: &AppHandle<R>, status: Value) {
        let ts = now_ms();
        let state_str = status
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("UNKNOWN")
            .to_string();
        let is_active = compute_active(&status);

        let mut alerts: Vec<Alert> = Vec::new();
        let point = status_to_point(&status, ts, &state_str);
        let should_persist;

        {
            let mut st = self.inner.st();
            self.set_active(&mut st, is_active);

            // Transition detection (only after we've seen a prior state).
            if let Some(prev) = st.last_state.clone() {
                if prev != state_str {
                    match state_str.as_str() {
                        "ERROR" => {
                            let msg = status
                                .get("error_message")
                                .or_else(|| status.get("error"))
                                .and_then(Value::as_str)
                                .unwrap_or("The kiln entered an error state.")
                                .to_string();
                            alerts.push(Alert::Error(msg));
                        }
                        "COMPLETE" => alerts.push(Alert::Complete),
                        _ => {}
                    }
                }
            }

            st.latest = Some(status.clone());
            st.last_state = Some(state_str.clone());
            st.reachable = true;
            st.last_ok = Some(ts);
            st.last_error = None;
            st.consecutive_failures = 0;
            st.first_fail = None;
            st.conn_lost_alerted = false;

            push_history(&mut st.history, point.clone());

            let due = ts - st.last_persist >= HISTORY_PERSIST_INTERVAL_MS;
            should_persist = due;
            if due {
                st.last_persist = ts;
            }
        }

        if should_persist {
            self.persist_history();
        }

        let _ = app.emit("kiln://status", &status);
        let _ = app.emit("kiln://sample", &point);
        self.emit_monitoring_if_changed(app);

        // After an outage an idle kiln has no content of its own; replace the
        // "unreachable" text instead of leaving it up until the service demotes.
        let content = notification_content(&status).or_else(|| {
            let st = self.inner.st();
            st.last_notif
                .as_deref()
                .is_some_and(|k| k.starts_with(UNREACHABLE_TITLE))
                .then(|| ("Monitoring kiln".to_string(), "Kiln reachable again".to_string()))
        });
        self.update_notification(app, content);
        self.fire_alerts(app, alerts);
    }

    /// Push live notification content to the Android foreground service. The
    /// service re-posts its own notification (same id) from within its own
    /// context, which reliably updates it in place — including while the app is
    /// backgrounded/locked. Only fires while the service is active and when the
    /// content actually changed.
    fn update_notification<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        content: Option<(String, String)>,
    ) {
        if !self.inner.fgs_active.load(Ordering::SeqCst) {
            return;
        }
        let Some((title, body)) = content else {
            return;
        };
        {
            let mut st = self.inner.st();
            let key = format!("{title}\n{body}");
            if st.last_notif.as_deref() == Some(key.as_str()) {
                return;
            }
            st.last_notif = Some(key);
        }
        tauri_plugin_background_service::update_notification(app, &title, &body);
    }

    fn on_poll_err<R: Runtime>(&self, app: &AppHandle<R>, err: String) {
        let ts = now_ms();
        let mut alerts: Vec<Alert> = Vec::new();
        let unreachable_notification;
        {
            let mut st = self.inner.st();
            st.reachable = false;
            st.consecutive_failures = st.consecutive_failures.saturating_add(1);
            st.last_error = Some(err);
            if st.first_fail.is_none() {
                st.first_fail = Some(ts);
            }
            // Only alert when we lose a kiln that was actively firing.
            let outage = st.first_fail.map(|f| ts - f).unwrap_or(0);
            if st.is_active && !st.conn_lost_alerted && outage >= CONN_LOST_ALERT_MS {
                st.conn_lost_alerted = true;
                alerts.push(Alert::ConnectionLost);
            }
            // The ongoing notification must not keep showing a frozen RUNNING
            // temperature once the outage is real.
            unreachable_notification = (st.consecutive_failures >= STALE_AFTER_FAILURES)
                .then(|| unreachable_content(st.latest.as_ref(), st.last_ok.map(|t| ts - t)));
        }
        self.emit_monitoring_if_changed(app);
        self.update_notification(app, unreachable_notification);
        self.fire_alerts(app, alerts);
    }

    fn fire_alerts<R: Runtime>(&self, app: &AppHandle<R>, alerts: Vec<Alert>) {
        for alert in alerts {
            let (title, body) = match alert {
                Alert::Error(msg) => ("Kiln error", msg),
                Alert::Complete => (
                    "Firing complete",
                    "The kiln has finished its firing schedule.".to_string(),
                ),
                Alert::ConnectionLost => (
                    "Kiln unreachable",
                    "Lost connection to the kiln for over 10 minutes while firing.".to_string(),
                ),
            };
            let _ = app.notification().builder().title(title).body(body).show();
        }
    }

    /// Write the samples gathered since the last persist. Append-only; the
    /// file is rewritten only to compact (see `plan_persist`).
    fn persist_history(&self) {
        let dir = self.inner.dir().clone();
        let Some(dir) = dir else {
            return;
        };
        // Keep the disk write off the poll task's executor thread. Planning
        // happens inside the task, under `io_lock` (order: io_lock, then state):
        // each task plans from the state as it is when it actually writes, so
        // blocking-pool reordering can't replay a stale plan.
        let monitor = self.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let _io = monitor.inner.io_lock.lock().expect("io lock poisoned");
            let plan = {
                let mut st = monitor.inner.st();
                let plan = plan_persist(&st.history, st.persisted_rows, st.persisted_t);
                match &plan {
                    PersistPlan::Nothing => {}
                    PersistPlan::Append { rows, .. } => st.persisted_rows += rows,
                    PersistPlan::Rewrite { rows, .. } => st.persisted_rows = *rows,
                }
                if !matches!(plan, PersistPlan::Nothing) {
                    st.persisted_t = st.history.last().map_or(0, |p| p.t);
                }
                plan
            };
            if apply_persist(&dir, &plan).is_err() {
                // Unknown file contents: rewrite it whole next time.
                monitor.inner.st().persisted_rows = 0;
            }
        });
    }

    /// Spawn the always-on supervisor poll loop. Runs for the life of the
    /// process; while the foreground service is engaged the OS keeps the
    /// process (and this task) alive in the background.
    pub fn spawn_supervisor<R: Runtime>(&self, app: AppHandle<R>) {
        let monitor = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                monitor.poll_once(&app).await;
                if monitor.pollable_url().is_none() {
                    // Nothing to poll: sleep until a URL is set, no timer.
                    monitor.inner.wake.notified().await;
                    continue;
                }
                let delay = monitor.next_delay();
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = monitor.inner.wake.notified() => {}
                }
            }
        });
    }
}

impl Default for Monitor {
    fn default() -> Self {
        Self::new()
    }
}

/// Retry delay after `failures` consecutive failed polls: the state cadence
/// doubles per failure up to `OFFLINE_MAX_DELAY` (never shortened below `base`).
/// Keeps recovery detection within a minute while cutting the poll rate (and
/// radio wakeups) of an unreachable kiln from the state cadence (e.g. 720/h at
/// 5 s) to ~60/h.
fn backoff_delay(base: Duration, failures: u32) -> Duration {
    if failures == 0 {
        return base;
    }
    let scaled = base.saturating_mul(1u32 << failures.min(10));
    scaled.min(OFFLINE_MAX_DELAY.max(base))
}

fn push_history(history: &mut Vec<HistoryPoint>, point: HistoryPoint) {
    push_history_at(history, point, now_ms());
}

fn push_history_at(history: &mut Vec<HistoryPoint>, point: HistoryPoint, now: i64) {
    // Enforce a strictly-increasing timeline: drop non-advancing samples so a
    // backward clock adjustment can't corrupt the cutoff-based eviction below.
    if let Some(last) = history.last() {
        if point.t <= last.t {
            return;
        }
    }
    history.push(point);
    let cutoff = now - HISTORY_MAX_AGE_MS;
    if let Some(idx) = history.iter().position(|p| p.t >= cutoff) {
        if idx > 0 {
            history.drain(0..idx);
        }
    }
    if history.len() > HISTORY_MAX_POINTS {
        let overflow = history.len() - HISTORY_MAX_POINTS;
        history.drain(0..overflow);
    }
}

const UNREACHABLE_TITLE: &str = "Kiln unreachable";

/// Ongoing-notification text once the kiln stopped answering: say so, with the
/// last reading and its age (minute granularity so it re-posts rarely).
fn unreachable_content(latest: Option<&Value>, age_ms: Option<i64>) -> (String, String) {
    let temp = latest
        .and_then(|s| s.get("current_temp"))
        .and_then(Value::as_f64);
    let body = match (temp, age_ms) {
        (Some(c), Some(age)) => format!(
            "Last reading {c:.0}\u{b0}C \u{b7} {} ago",
            format_countdown(age / 1000)
        ),
        _ => "No reading received yet".to_string(),
    };
    (UNREACHABLE_TITLE.to_string(), body)
}

/// Compact wall of text for the ongoing notification, or `None` when there is
/// nothing active worth showing.
fn notification_content(status: &Value) -> Option<(String, String)> {
    let state = status.get("state").and_then(Value::as_str).unwrap_or("");
    let temp = status.get("current_temp").and_then(Value::as_f64);
    let target = status
        .get("target_temp")
        .and_then(Value::as_f64)
        .filter(|t| *t > 0.0);

    let temp_target = |t: Option<f64>| -> String {
        match (temp, t) {
            (Some(c), Some(tg)) => format!("{c:.0}\u{b0}C \u{2192} {tg:.0}\u{b0}C"),
            (Some(c), None) => format!("{c:.0}\u{b0}C"),
            _ => String::new(),
        }
    };

    match state {
        "RUNNING" => {
            let title = status
                .get("profile_name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|p| format!("Firing: {p}"))
                .unwrap_or_else(|| "Kiln firing".to_string());
            let mut body = temp_target(target);
            if let (Some(idx), Some(total)) = (
                status.get("step_index").and_then(Value::as_i64),
                status.get("total_steps").and_then(Value::as_i64),
            ) {
                if total > 0 {
                    body.push_str(&format!(" \u{b7} Step {}/{}", idx + 1, total));
                }
            }
            Some((title, body))
        }
        "TUNING" => Some(("PID tuning".to_string(), temp_target(target))),
        _ => {
            let sched = status.get("scheduled_profile").filter(|v| !v.is_null())?;
            let secs = sched
                .get("seconds_until_start")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let body = match sched.get("profile_filename").and_then(Value::as_str) {
                Some(name) if !name.is_empty() => {
                    let name = name.trim_end_matches(".json");
                    format!("Starts in {} \u{b7} {name}", format_countdown(secs))
                }
                _ => format!("Starts in {}", format_countdown(secs)),
            };
            Some(("Firing scheduled".to_string(), body))
        }
    }
}

fn format_countdown(secs: i64) -> String {
    if secs <= 0 {
        return "moments".to_string();
    }
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        "less than a minute".to_string()
    }
}

fn status_to_point(status: &Value, ts: i64, state: &str) -> HistoryPoint {
    let temp = status
        .get("current_temp")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let target = status
        .get("target_temp")
        .and_then(Value::as_f64)
        .filter(|t| *t > 0.0);
    HistoryPoint {
        t: ts,
        temp,
        target,
        state: state.to_string(),
    }
}

const HISTORY_CSV_HEADER: &str = "t_ms,temp,target,state\n";

fn history_rows_to_csv(points: &[HistoryPoint]) -> String {
    let mut out = String::new();
    for p in points {
        let target = p.target.map(|t| t.to_string()).unwrap_or_default();
        out.push_str(&format!("{},{},{},{}\n", p.t, p.temp, target, p.state));
    }
    out
}

fn history_to_csv(history: &[HistoryPoint]) -> String {
    format!("{HISTORY_CSV_HEADER}{}", history_rows_to_csv(history))
}

/// What the next history write should be. The on-disk format is the same CSV
/// the old rewrite-everything code produced (header + one row per sample), so
/// either version reads the other's file; append-only just leaves evicted rows
/// in it until the next compaction (readers drop them by the retention cutoff).
enum PersistPlan {
    Nothing,
    Append { csv: String, rows: usize },
    Rewrite { csv: String, rows: usize },
}

fn plan_persist(history: &[HistoryPoint], file_rows: usize, persisted_t: i64) -> PersistPlan {
    if history.is_empty() {
        return PersistPlan::Nothing;
    }
    // `history` is strictly increasing in `t` (see `push_history_at`).
    let new = &history[history.partition_point(|p| p.t <= persisted_t)..];
    if file_rows == 0 || file_rows + new.len() > history.len() + HISTORY_COMPACT_SLACK {
        return PersistPlan::Rewrite {
            csv: history_to_csv(history),
            rows: history.len(),
        };
    }
    if new.is_empty() {
        return PersistPlan::Nothing;
    }
    PersistPlan::Append {
        csv: history_rows_to_csv(new),
        rows: new.len(),
    }
}

/// Execute a plan. Compaction goes through a temp file + rename so a kill
/// mid-write can't leave a truncated history.
fn apply_persist(dir: &std::path::Path, plan: &PersistPlan) -> std::io::Result<()> {
    use std::io::Write;
    let path = dir.join("kiln_history.csv");
    match plan {
        PersistPlan::Nothing => Ok(()),
        PersistPlan::Rewrite { csv, .. } => {
            let tmp = dir.join("kiln_history.csv.tmp");
            std::fs::write(&tmp, csv)?;
            std::fs::rename(&tmp, &path)
        }
        PersistPlan::Append { csv, .. } => {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            if f.metadata()?.len() == 0 {
                f.write_all(HISTORY_CSV_HEADER.as_bytes())?;
            }
            f.write_all(csv.as_bytes())
        }
    }
}

struct LoadedHistory {
    points: Vec<HistoryPoint>,
    /// Data rows in the file, before retention filtering.
    file_rows: usize,
    /// The file ends on a row boundary (safe to append to).
    clean: bool,
}

fn load_history_csv(csv: &str, now: i64) -> LoadedHistory {
    let file_rows = csv.lines().skip(1).filter(|l| !l.is_empty()).count();
    let clean = csv.ends_with('\n');
    LoadedHistory {
        points: parse_history_csv(csv, now),
        file_rows,
        clean,
    }
}

fn parse_history_csv(csv: &str, now: i64) -> Vec<HistoryPoint> {
    let mut points = Vec::new();
    let mut last_t = i64::MIN;
    for line in csv.lines().skip(1) {
        let cols: Vec<&str> = line.split(',').collect();
        if cols.len() < 4 {
            continue;
        }
        let Ok(t) = cols[0].parse::<i64>() else {
            continue;
        };
        // Same strictly-increasing rule as `push_history_at`: appended runs from
        // before a backward clock step must not break the sorted invariant.
        if t <= last_t {
            continue;
        }
        last_t = t;
        let temp = cols[1].parse::<f64>().unwrap_or(0.0);
        let target = cols[2].parse::<f64>().ok();
        points.push(HistoryPoint {
            t,
            temp,
            target,
            state: cols[3].to_string(),
        });
    }
    // Drop anything already outside the retention window.
    let cutoff = now - HISTORY_MAX_AGE_MS;
    points.retain(|p| p.t >= cutoff);
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_identity_when_reachable() {
        for secs in [2, 5, 15, 30] {
            let base = Duration::from_secs(secs);
            assert_eq!(backoff_delay(base, 0), base);
        }
    }

    #[test]
    fn backoff_doubles_then_caps_at_one_minute() {
        let base = Duration::from_secs(5);
        let secs: Vec<u64> = (0..8).map(|n| backoff_delay(base, n).as_secs()).collect();
        assert_eq!(secs, [5, 10, 20, 40, 60, 60, 60, 60]);
    }

    #[test]
    fn backoff_never_shortens_a_slow_cadence() {
        let base = Duration::from_secs(90);
        assert_eq!(backoff_delay(base, 3), base);
        assert_eq!(backoff_delay(Duration::from_secs(30), 1), OFFLINE_MAX_DELAY);
    }

    #[test]
    fn backoff_survives_huge_failure_counts() {
        assert_eq!(backoff_delay(Duration::from_secs(5), u32::MAX), OFFLINE_MAX_DELAY);
    }

    fn pt(t: i64) -> HistoryPoint {
        HistoryPoint {
            t,
            temp: 20.0 + (t % 1000) as f64 / 10.0,
            target: Some(1000.5),
            state: "RUNNING".to_string(),
        }
    }

    #[test]
    fn https_is_rejected_with_a_reason_and_not_running() {
        assert!(unsupported_url_reason("https://kiln.lan").is_some());
        assert!(unsupported_url_reason("HTTPS://kiln.lan").is_some());
        assert!(unsupported_url_reason("http://192.168.1.50").is_none());
        assert!(unsupported_url_reason("192.168.1.50").is_none());
        assert!(unsupported_url_reason("http").is_none());

        let mut st = MonitorState::new();
        st.url = Some("https://kiln.lan".to_string());
        let h = build_health(&st, 0);
        assert!(!h.running);
        assert!(h.last_error.unwrap().contains("https://"));
        st.url = Some("http://kiln.lan".to_string());
        assert!(build_health(&st, 0).running);
    }

    #[test]
    fn stale_after_two_failures_and_age_reported() {
        let mut st = MonitorState::new();
        st.url = Some("http://k".to_string());
        st.last_ok = Some(1_000);
        st.consecutive_failures = 1;
        let h = build_health(&st, 61_000);
        assert!(!h.stale);
        assert_eq!(h.last_ok_age_ms, Some(60_000));
        st.consecutive_failures = 2;
        assert!(build_health(&st, 61_000).stale);
    }

    #[test]
    fn health_equality_ignores_poll_timestamps_only() {
        let mut st = MonitorState::new();
        st.url = Some("http://k".to_string());
        st.reachable = true;
        st.last_ok = Some(1_000);
        let a = build_health(&st, 2_000);
        st.last_ok = Some(6_000);
        let b = build_health(&st, 7_000);
        assert!(a.same_health(&b), "a new poll alone must not re-emit");
        st.consecutive_failures = 2;
        assert!(!a.same_health(&build_health(&st, 7_000)));
    }

    #[test]
    fn unreachable_notification_names_the_outage() {
        let latest = serde_json::json!({"state": "RUNNING", "current_temp": 1043.6});
        let (title, body) = unreachable_content(Some(&latest), Some(190_000));
        assert_eq!(title, "Kiln unreachable");
        assert_eq!(body, "Last reading 1044\u{b0}C \u{b7} 3m ago");
        assert_eq!(unreachable_content(None, None).1, "No reading received yet");
    }

    #[test]
    fn refresh_does_not_defeat_the_offline_backoff() {
        let m = Monitor::new();
        m.request_refresh();
        assert!(m.inner.st().burst_until > 0, "online refresh starts a burst");
        {
            let mut st = m.inner.st();
            st.burst_until = 0;
            st.consecutive_failures = 1;
        }
        m.request_refresh();
        assert_eq!(m.inner.st().burst_until, 0, "offline refresh must not burst");
        assert!(m.next_delay() >= Duration::from_secs(60));
    }

    #[test]
    fn history_limit_returns_the_newest_samples() {
        let m = Monitor::new();
        m.inner.st().history = (1..=10).map(|i| pt(i * 1000)).collect();
        assert_eq!(m.history(None).len(), 10);
        let tail = m.history(Some(3));
        assert_eq!(tail.iter().map(|p| p.t).collect::<Vec<_>>(), [8000, 9000, 10000]);
        assert_eq!(m.history(Some(99)).len(), 10);
        assert!(m.history(Some(0)).is_empty());
    }

    #[test]
    fn csv_round_trips_and_old_files_still_load() {
        let now = 10_000_000;
        let h: Vec<_> = (1..=5).map(|i| pt(now - 10_000 + i * 1000)).collect();
        let loaded = load_history_csv(&history_to_csv(&h), now);
        assert_eq!(loaded.points.len(), 5);
        assert_eq!(loaded.file_rows, 5);
        assert!(loaded.clean);
        assert_eq!(loaded.points[2].target, Some(1000.5));
        // Torn last row: not safe to append to.
        let torn = format!("{}12,3", history_to_csv(&h));
        assert!(!load_history_csv(&torn, now).clean);
    }

    #[test]
    fn load_drops_expired_and_non_advancing_rows() {
        let now = 100 * HISTORY_MAX_AGE_MS;
        let csv = format!(
            "{HISTORY_CSV_HEADER}1,1,,X\n{a},2,,X\n{b},3,,X\n{a},4,,X\n",
            a = now - 1000,
            b = now - 500
        );
        let loaded = load_history_csv(&csv, now);
        assert_eq!(loaded.file_rows, 4);
        assert_eq!(loaded.points.iter().map(|p| p.temp).collect::<Vec<_>>(), [2.0, 3.0]);
    }

    #[test]
    fn persist_appends_then_compacts() {
        let h: Vec<_> = (1..=4).map(|i| pt(i * 5000)).collect();
        // Fresh file: full write.
        assert!(matches!(plan_persist(&h, 0, 0), PersistPlan::Rewrite { rows: 4, .. }));
        // Up to date: nothing to do.
        assert!(matches!(plan_persist(&h, 4, 20_000), PersistPlan::Nothing));
        // Two new samples: append just those.
        match plan_persist(&h, 2, 10_000) {
            PersistPlan::Append { csv, rows } => {
                assert_eq!(rows, 2);
                assert_eq!(csv.lines().count(), 2);
                assert!(csv.starts_with("15000,"));
            }
            _ => panic!("expected append"),
        }
        // Too many evicted rows still in the file: compact.
        let rows = h.len() + HISTORY_COMPACT_SLACK;
        assert!(matches!(plan_persist(&h, rows, 20_000), PersistPlan::Nothing));
        assert!(matches!(
            plan_persist(&h, rows, 15_000),
            PersistPlan::Rewrite { rows: 4, .. }
        ));
    }

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("kiln-hist-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn persisted_file_reloads_identically_after_appends_and_compaction() {
        let dir = scratch_dir("reload");
        let now = 50 * HISTORY_MAX_AGE_MS;
        let (mut h, mut rows, mut pt_t) = (Vec::new(), 0usize, 0i64);
        for i in 0..40 {
            push_history_at(&mut h, pt(now - 400_000 + i * 5_000), now);
            if i % 6 == 5 {
                let plan = plan_persist(&h, rows, pt_t);
                match &plan {
                    PersistPlan::Append { rows: n, .. } => rows += n,
                    PersistPlan::Rewrite { rows: n, .. } => rows = *n,
                    PersistPlan::Nothing => {}
                }
                pt_t = h.last().unwrap().t;
                apply_persist(&dir, &plan).unwrap();
            }
        }
        let csv = std::fs::read_to_string(dir.join("kiln_history.csv")).unwrap();
        let loaded = load_history_csv(&csv, now);
        assert!(loaded.clean);
        assert_eq!(loaded.points.len(), 36);
        assert_eq!(loaded.points.last().unwrap().t, h[35].t);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 8 h of a RUNNING kiln at the 5 s cadence, persisted every 30 s at the
    /// 4 h retention: bytes written per hour, old rewrite-all vs append+compact.
    #[test]
    fn persistence_bytes_per_hour_drop() {
        let step = 5_000;
        let hours = 8;
        let start = 1_000 * HISTORY_MAX_AGE_MS;
        let (mut h, mut rows, mut pt_t) = (Vec::new(), 0usize, 0i64);
        let (mut old_bytes, mut new_bytes, mut last_persist) = (0usize, 0usize, 0i64);
        let (mut old_last_hr, mut new_last_hr) = (0usize, 0usize);
        let total = hours * 3_600_000 / step;
        for i in 0..total {
            let now = start + i * step;
            push_history_at(&mut h, pt(now), now);
            if now - last_persist >= HISTORY_PERSIST_INTERVAL_MS {
                last_persist = now;
                let old = history_to_csv(&h).len();
                let plan = plan_persist(&h, rows, pt_t);
                let new = match &plan {
                    PersistPlan::Nothing => 0,
                    PersistPlan::Append { csv, rows: n } => {
                        rows += n;
                        csv.len()
                    }
                    PersistPlan::Rewrite { csv, rows: n } => {
                        rows = *n;
                        csv.len()
                    }
                };
                pt_t = h.last().unwrap().t;
                old_bytes += old;
                new_bytes += new;
                if i >= total - 3_600_000 / step {
                    old_last_hr += old;
                    new_last_hr += new;
                }
            }
        }
        println!(
            "history bytes/hour (steady state, last hour of {hours} h): old {old_last_hr}, new {new_last_hr} ({}x less)",
            old_last_hr / new_last_hr.max(1)
        );
        println!("history bytes over {hours} h: old {old_bytes}, new {new_bytes}");
        assert!(new_last_hr * 20 < old_last_hr);
    }

    #[test]
    fn active_watch_only_fires_on_change() {
        let m = Monitor::new();
        let mut rx = m.subscribe_active();
        assert!(!*rx.borrow_and_update());
        {
            let mut st = m.inner.st();
            m.set_active(&mut st, false);
        }
        assert!(!rx.has_changed().unwrap());
        {
            let mut st = m.inner.st();
            m.set_active(&mut st, true);
        }
        assert!(rx.has_changed().unwrap());
        assert!(*rx.borrow_and_update());
    }
}
