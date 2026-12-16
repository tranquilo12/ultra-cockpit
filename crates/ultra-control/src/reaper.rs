//! 60-second dual-clock sleep-aware reaper task running inside the single-writer daemon.

use std::time::Duration;

use tokio::sync::watch;
use tracing::{info, warn};

use crate::runtime::DaemonHandle;

pub async fn run_reaper_loop(daemon: DaemonHandle, mut shutdown: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(Duration::from_secs(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    info!("reaper shutting down cleanly");
                    return;
                }
            }
            _ = interval.tick() => {
                use ultra_engine::SleepDetection;
                match daemon.trigger_clock_tick().await {
                    Ok(SleepDetection::RebootDetected | SleepDetection::SleepGapDetected { .. })
                        if !crate::collectors::CollectorConfig::from_env().disabled => {
                        crate::collectors::collect_account(&daemon).await;
                    }
                    Err(e) => warn!("reaper clock tick failed: {e}"),
                    _ => {}
                }
            }
        }
    }
}
