use std::time::Duration;
use tokio::sync::watch;

use crate::sharding::health::{ShardHealthList, ShardStatus, Snapshot};

const CHECK_INTERVAL: Duration = Duration::from_secs(30);
const STALE_AFTER: Duration = Duration::from_secs(120);
const STUCK_RESUMING_AFTER: Duration = Duration::from_secs(300);
const SUMMARY_EVERY_CHECKS: u64 = 10;

pub(super) fn unhealthy_reason(shard: &Snapshot) -> Option<&'static str> {
    match shard.status {
        ShardStatus::Resuming if shard.since.elapsed() > STUCK_RESUMING_AFTER => {
            Some("stuck resuming")
        }
        ShardStatus::Active | ShardStatus::Resuming if shard.last_event.elapsed() > STALE_AFTER => {
            Some("no gateway events received")
        }
        _ => None,
    }
}

pub async fn run(registry: watch::Receiver<ShardHealthList>) {
    let mut ticker = tokio::time::interval(CHECK_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut checks: u64 = 0;

    loop {
        ticker.tick().await;
        checks = checks.wrapping_add(1);

        let shards = registry.borrow().clone();
        let mut active = 0usize;
        let mut restarts = 0u64;
        let mut latency_total = Duration::ZERO;
        let mut latency_samples = 0u32;

        for health in shards.iter() {
            let shard = health.snapshot();
            let status = shard.status;
            if status == ShardStatus::Active {
                active += 1;
            }
            restarts += u64::from(shard.restarts);
            if let Some(latency) = shard.latency {
                latency_total += latency;
                latency_samples += 1;
            }

            if let Some(reason) = unhealthy_reason(&shard) {
                tracing::warn!(
                    shard = health.id.number(),
                    ?status,
                    idle_secs = shard.last_event.elapsed().as_secs(),
                    restarts = shard.restarts,
                    reason,
                    "shard unhealthy, requesting restart"
                );
                health.restart.notify_one();
            } else if status != ShardStatus::Active {
                tracing::debug!(
                    shard = health.id.number(),
                    ?status,
                    status_secs = shard.since.elapsed().as_secs(),
                    "shard not active"
                );
            }
        }

        if checks.is_multiple_of(SUMMARY_EVERY_CHECKS) {
            let average_latency_ms = latency_total
                .checked_div(latency_samples)
                .map(|latency| latency.as_millis() as u64);
            tracing::info!(
                total = shards.len(),
                active,
                restarts,
                ?average_latency_ms,
                "shard health"
            );
        }
    }
}
