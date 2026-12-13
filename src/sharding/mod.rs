mod cluster;
mod health;
mod standby;
mod supervisor;
mod watchdog;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::sync::{mpsc, watch};
use twilight_gateway::{Config, ConfigBuilder, Intents, queue::InMemoryQueue};
use twilight_http::Client;
use twilight_model::gateway::connection_info::BotConnectionInfo;

use crate::{BotState, Result};

use cluster::Cluster;
pub use health::ShardRegistry;
use supervisor::stopped;

const RESHARD_CHECK_INTERVAL: Duration = Duration::from_secs(8 * 60 * 60);
const IDENTIFY_INTERVAL: Duration = Duration::from_secs(5);
const READY_GRACE: Duration = Duration::from_secs(120);
const READY_POLL: Duration = Duration::from_secs(1);

pub enum ManagerSignal {
    Reshard { generation: u64 },
    Fatal(String),
}

async fn fetch_gateway(http: &Client) -> Result<BotConnectionInfo> {
    Ok(http.gateway().authed().await?.model().await?)
}

fn ready_timeout(total: u32, max_concurrency: u16) -> Duration {
    let buckets = total.div_ceil(u32::from(max_concurrency.max(1)));
    IDENTIFY_INTERVAL.saturating_mul(buckets) + READY_GRACE
}

struct ShardManager {
    state: BotState,
    config: Config,
    queue: InMemoryQueue,
    signals: mpsc::UnboundedSender<ManagerSignal>,
    stop: watch::Receiver<bool>,
    cluster: Cluster,
    generation: u64,
}

impl ShardManager {
    fn update_queue(&self, info: &BotConnectionInfo) {
        let limit = &info.session_start_limit;
        self.queue.update(
            limit.max_concurrency,
            limit.remaining,
            Duration::from_millis(limit.reset_after),
            limit.total,
        );
    }

    async fn reshard(&mut self, forced: bool) {
        let info = match fetch_gateway(&self.state.http).await {
            Ok(info) => info,
            Err(error) => {
                tracing::warn!(%error, "failed to fetch gateway info for resharding");
                return;
            }
        };
        self.update_queue(&info);

        let current = self.cluster.total();
        let target = if forced {
            info.shards.max(current + 1)
        } else {
            info.shards
        };
        if target <= current {
            tracing::debug!(current, recommended = info.shards, "no resharding needed");
            return;
        }

        tracing::info!(from = current, to = target, forced, "resharding");
        let generation = self.generation + 1;
        let next = Cluster::start(
            generation,
            target,
            self.config.clone(),
            self.state.clone(),
            false,
            self.signals.clone(),
        );

        let deadline =
            Instant::now() + ready_timeout(target, info.session_start_limit.max_concurrency);
        while !next.all_ready() {
            if Instant::now() >= deadline {
                tracing::warn!(
                    to = target,
                    "new shards did not become ready in time, keeping current shards"
                );
                next.stop().await;
                return;
            }
            tokio::select! {
                _ = tokio::time::sleep(READY_POLL) => {}
                _ = stopped(&mut self.stop) => {
                    next.stop().await;
                    return;
                }
            }
        }

        let previous = std::mem::replace(&mut self.cluster, next);
        previous.set_dispatch(false);
        self.cluster.set_dispatch(true);
        self.generation = generation;
        self.state.shards.publish(self.cluster.health());
        previous.stop().await;
        tracing::info!(shards = target, "resharding complete");
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(error) => {
                tracing::warn!(%error, "failed to listen for SIGTERM");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

pub async fn run(
    state: BotState,
    token: String,
    intents: Intents,
    shard_count: Option<u32>,
) -> Result<()> {
    let info = fetch_gateway(&state.http).await?;
    let limit = &info.session_start_limit;
    let queue = InMemoryQueue::new(
        limit.max_concurrency,
        limit.remaining.min(limit.total),
        Duration::from_millis(limit.reset_after),
        limit.total,
    );
    let config = ConfigBuilder::new(token, intents)
        .queue(queue.clone())
        .build();

    let total = shard_count.unwrap_or(info.shards).max(1);
    tracing::info!(
        shards = total,
        recommended = info.shards,
        max_concurrency = limit.max_concurrency,
        session_starts_remaining = limit.remaining,
        "starting shards"
    );

    let (signals, mut signal_rx) = mpsc::unbounded_channel();
    let (stop_tx, stop) = watch::channel(false);
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = stop_tx.send(true);
    });

    let cluster = Cluster::start(
        0,
        total,
        config.clone(),
        state.clone(),
        true,
        signals.clone(),
    );
    state.shards.publish(cluster.health());
    let watchdog = tokio::spawn(watchdog::run(Arc::clone(&state.shards)));

    let mut manager = ShardManager {
        state,
        config,
        queue,
        signals,
        stop,
        cluster,
        generation: 0,
    };

    let mut reshard_timer = tokio::time::interval_at(
        tokio::time::Instant::now() + RESHARD_CHECK_INTERVAL,
        RESHARD_CHECK_INTERVAL,
    );
    reshard_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let result = loop {
        let mut stop = manager.stop.clone();
        tokio::select! {
            _ = stopped(&mut stop) => {
                tracing::info!("shutdown requested");
                break Ok(());
            }
            Some(signal) = signal_rx.recv() => match signal {
                ManagerSignal::Fatal(reason) => break Err(reason.into()),
                ManagerSignal::Reshard { generation } if generation == manager.generation => {
                    manager.reshard(true).await;
                }
                ManagerSignal::Reshard { .. } => {}
            },
            _ = reshard_timer.tick(), if shard_count.is_none() => {
                manager.reshard(false).await;
            }
        }
    };

    watchdog.abort();
    manager.cluster.stop().await;
    tracing::info!("all shards stopped");
    result
}
