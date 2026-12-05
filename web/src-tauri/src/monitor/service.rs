//! Foreground-service keepalive.
//!
//! On Android, `startService()` runs this in the app's own process/Tokio
//! runtime and keeps that process alive (`START_STICKY`) with a persistent
//! notification while the app is backgrounded. The actual polling is done by
//! the always-on supervisor in `mod.rs`; this service only needs to (a) exist
//! to hold the process open, and (b) stop itself once the kiln settles back to
//! an idle state so the persistent notification goes away.
//!
//! (b) is event-driven: the service sleeps on the monitor's "kiln active"
//! watch and only arms a single `DEMOTE_GRACE` timer while the kiln is idle,
//! so an active firing costs zero service wakeups (it used to tick every 15 s
//! just to read the flag).

use std::time::Duration;

use async_trait::async_trait;
use tauri::Runtime;
use tauri_plugin_background_service::{BackgroundService, ServiceContext, ServiceError};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::Monitor;

/// How long the kiln must stay non-active before the foreground service
/// demotes itself (covers the COMPLETE → IDLE tail).
const DEMOTE_GRACE: Duration = Duration::from_secs(60);

pub struct KilnMonitorService {
    monitor: Monitor,
}

impl KilnMonitorService {
    pub fn new(monitor: Monitor) -> Self {
        Self { monitor }
    }
}

/// Return when the service should end: on shutdown, when the kiln has been
/// continuously non-active for `grace`, or when the monitor is gone. Any flip
/// of the flag restarts the wait, so an idle blip during a firing never demotes.
async fn wait_for_idle_grace(
    active: &mut watch::Receiver<bool>,
    shutdown: &CancellationToken,
    grace: Duration,
) {
    loop {
        let is_active = *active.borrow_and_update();
        tokio::select! {
            _ = shutdown.cancelled() => return,
            // Only armed while idle; an active kiln waits on the flag alone.
            _ = tokio::time::sleep(grace), if !is_active => return,
            changed = active.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}

#[async_trait]
impl<R: Runtime> BackgroundService<R> for KilnMonitorService {
    async fn init(&mut self, _ctx: &ServiceContext<R>) -> Result<(), ServiceError> {
        self.monitor.set_fgs_active(true);
        Ok(())
    }

    async fn run(&mut self, ctx: &ServiceContext<R>) -> Result<(), ServiceError> {
        // Idle settled → returning ends run() and tears down the foreground
        // service; the supervisor keeps polling in-process.
        let mut active = self.monitor.subscribe_active();
        wait_for_idle_grace(&mut active, &ctx.shutdown, DEMOTE_GRACE).await;
        Ok(())
    }
}

impl Drop for KilnMonitorService {
    fn drop(&mut self) {
        self.monitor.set_fgs_active(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRACE: Duration = Duration::from_secs(60);

    async fn finished_within(
        rx: &mut watch::Receiver<bool>,
        token: &CancellationToken,
        d: Duration,
    ) -> bool {
        tokio::time::timeout(d, wait_for_idle_grace(rx, token, GRACE))
            .await
            .is_ok()
    }

    #[tokio::test(start_paused = true)]
    async fn demotes_after_the_grace_when_idle() {
        let (tx, mut rx) = watch::channel(false);
        let token = CancellationToken::new();
        let waiter = tokio::spawn(async move {
            wait_for_idle_grace(&mut rx, &token, GRACE).await;
        });
        tokio::time::sleep(Duration::from_secs(59)).await;
        assert!(!waiter.is_finished());
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(waiter.is_finished());
        drop(tx);
    }

    #[tokio::test(start_paused = true)]
    async fn never_demotes_while_active() {
        let (_tx, mut rx) = watch::channel(true);
        let token = CancellationToken::new();
        // Ten virtual hours with no timer armed and no wakeups.
        assert!(!finished_within(&mut rx, &token, Duration::from_secs(36_000)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_blip_restarts_the_grace() {
        let (tx, mut rx) = watch::channel(false);
        let token = CancellationToken::new();
        let waiter = tokio::spawn(async move {
            wait_for_idle_grace(&mut rx, &token, GRACE).await;
        });
        tokio::time::sleep(Duration::from_secs(50)).await;
        tx.send(true).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        tx.send(false).unwrap();
        tokio::time::sleep(Duration::from_secs(59)).await;
        assert!(!waiter.is_finished(), "grace must restart from the blip");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(waiter.is_finished());
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_ends_the_wait() {
        let (_tx, mut rx) = watch::channel(true);
        let token = CancellationToken::new();
        token.cancel();
        assert!(finished_within(&mut rx, &token, Duration::from_secs(1)).await);
    }
}
