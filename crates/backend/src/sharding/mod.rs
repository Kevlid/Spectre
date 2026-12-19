mod cluster;
mod health;
mod standby;
mod supervisor;
mod watchdog;

use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use twilight_gateway::{ConfigBuilder, Intents, queue::InMemoryQueue};
use twilight_http::Client;
use twilight_model::gateway::connection_info::BotConnectionInfo;

use crate::{Result, state::AppState};

use cluster::Cluster;
use health::{ShardHealthList, ShardStatus};

const RESHARD_CHECK_INTERVAL: Duration = Duration::from_secs(8 * 60 * 60);
const IDENTIFY_INTERVAL: Duration = Duration::from_secs(5);
const READY_GRACE: Duration = Duration::from_secs(120);
const READY_POLL: Duration = Duration::from_secs(1);
const RESHARD_RETRY_BASE: Duration = Duration::from_secs(60);
const RESHARD_RETRY_MAX: Duration = Duration::from_secs(15 * 60);
const HANDLER_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

pub enum ManagerSignal {
    Reshard,
    Fatal(String),
}

async fn fetch_gateway(http: &Client) -> Result<BotConnectionInfo> {
    Ok(http.gateway().authed().await?.model().await?)
}

fn ready_timeout(total: u32, max_concurrency: u16) -> Duration {
    let buckets = total.div_ceil(u32::from(max_concurrency.max(1)));
    IDENTIFY_INTERVAL.saturating_mul(buckets) + READY_GRACE
}

async fn replacement_ready(
    health: &ShardHealthList,
    signals: &mut mpsc::UnboundedReceiver<ManagerSignal>,
) -> bool {
    let mut poll = tokio::time::interval(READY_POLL);
    loop {
        tokio::select! {
            biased;
            _ = signals.recv() => return false,
            _ = poll.tick() => {}
        }
        if health
            .iter()
            .all(|shard| shard.snapshot().status == ShardStatus::Active)
        {
            return true;
        }
    }
}

fn reshard_retry_delay(attempt: u32) -> Duration {
    RESHARD_RETRY_BASE
        .saturating_mul(1 << attempt.min(4))
        .min(RESHARD_RETRY_MAX)
}

struct ReshardRetry {
    at: tokio::time::Instant,
    attempt: u32,
}

struct ShardManager {
    queue: InMemoryQueue,
    stop: CancellationToken,
    cluster: Cluster,
    registry: watch::Sender<ShardHealthList>,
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

    async fn forced_reshard(&mut self, attempt: u32) -> Option<ReshardRetry> {
        if self.reshard(true).await {
            return None;
        }
        let delay = reshard_retry_delay(attempt);
        tracing::warn!(
            attempt = attempt + 1,
            retry_in_secs = delay.as_secs(),
            "forced resharding failed, retrying later"
        );
        Some(ReshardRetry {
            at: tokio::time::Instant::now() + delay,
            attempt: attempt + 1,
        })
    }

    async fn reshard(&mut self, forced: bool) -> bool {
        let gateway = async { fetch_gateway(self.cluster.context.state.http()?).await };
        let info = match gateway.await {
            Ok(info) => info,
            Err(error) => {
                tracing::warn!(%error, "failed to fetch gateway info for resharding");
                return false;
            }
        };
        self.update_queue(&info);

        let current = self.cluster.health.len() as u32;
        let target = if forced {
            info.shards.max(current + 1)
        } else {
            info.shards
        };
        if target <= current {
            tracing::debug!(current, recommended = info.shards, "no resharding needed");
            return true;
        }

        tracing::info!(from = current, to = target, forced, "resharding");
        let mut next = self.cluster.replacement(target);
        let timeout = ready_timeout(target, info.session_start_limit.max_concurrency);
        let ready = tokio::select! {
            _ = self.stop.cancelled() => false,
            _ = tokio::time::sleep(timeout) => false,
            ready = replacement_ready(&next.health, &mut next.signals) => ready,
        };
        if !ready {
            tracing::warn!(
                to = target,
                "replacement failed or cancelled, keeping current shards"
            );
            next.stop().await;
            return false;
        }

        let previous = std::mem::replace(&mut self.cluster, next);
        previous.set_dispatch(false);
        self.cluster.set_dispatch(true);
        self.registry.send_replace(self.cluster.health.clone());
        previous.stop().await;
        tracing::info!(shards = target, "resharding complete");
        true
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

pub async fn run(state: AppState, intents: Intents, shard_count: Option<u32>) -> Result<()> {
    let info = fetch_gateway(state.http()?).await?;
    let limit = &info.session_start_limit;
    let queue = InMemoryQueue::new(
        limit.max_concurrency,
        limit.remaining.min(limit.total),
        Duration::from_millis(limit.reset_after),
        limit.total,
    );
    let config = ConfigBuilder::new(state.environment.discord_bot_token.clone(), intents)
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

    let stop = CancellationToken::new();
    let shutdown = stop.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        shutdown.cancel();
    });

    let tasks = TaskTracker::new();
    let cluster = Cluster::start(total, config, state, tasks.clone(), 0);
    let (registry, health) = watch::channel(cluster.health.clone());
    let watchdog = tokio::spawn(watchdog::run(health));

    let mut manager = ShardManager {
        queue,
        stop,
        cluster,
        registry,
    };

    let mut reshard_timer = tokio::time::interval_at(
        tokio::time::Instant::now() + RESHARD_CHECK_INTERVAL,
        RESHARD_CHECK_INTERVAL,
    );
    reshard_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut reshard_retry: Option<ReshardRetry> = None;

    let result = loop {
        let retry_at = reshard_retry.as_ref().map(|retry| retry.at);
        tokio::select! {
            _ = manager.stop.cancelled() => {
                tracing::info!("shutdown requested");
                break Ok(());
            }
            Some(signal) = manager.cluster.signals.recv() => match signal {
                ManagerSignal::Fatal(reason) => break Err(reason.into()),
                ManagerSignal::Reshard if reshard_retry.is_none() => {
                    reshard_retry = manager.forced_reshard(0).await;
                }
                ManagerSignal::Reshard => {}
            },
            _ = tokio::time::sleep_until(retry_at.unwrap_or_else(tokio::time::Instant::now)),
                if retry_at.is_some() =>
            {
                let attempt = reshard_retry.as_ref().map_or(0, |retry| retry.attempt);
                reshard_retry = manager.forced_reshard(attempt).await;
            }
            _ = reshard_timer.tick(), if shard_count.is_none() && reshard_retry.is_none() => {
                manager.reshard(false).await;
            }
        }
    };

    watchdog.abort();
    manager.cluster.stop().await;
    tracing::info!("all shards stopped");

    tasks.close();
    if tokio::time::timeout(HANDLER_DRAIN_TIMEOUT, tasks.wait())
        .await
        .is_err()
    {
        tracing::warn!(
            pending = tasks.len(),
            "event handlers did not finish in time"
        );
    }
    result
}

#[test]
fn forced_reshard_delay_is_bounded() {
    assert_eq!(reshard_retry_delay(0), RESHARD_RETRY_BASE);
    assert_eq!(reshard_retry_delay(1), RESHARD_RETRY_BASE * 2);
    assert_eq!(reshard_retry_delay(u32::MAX), RESHARD_RETRY_MAX);
}

#[tokio::test]
async fn replacement_rejects_pending_failures_even_when_ready() {
    use std::sync::Arc;
    use twilight_gateway::ShardId;

    let health: ShardHealthList = Arc::new([Arc::new(health::ShardHealth::new(ShardId::ONE))]);
    health[0].set_status(ShardStatus::Active);
    let (sender, mut receiver) = mpsc::unbounded_channel();
    assert!(replacement_ready(&health, &mut receiver).await);
    for signal in [
        ManagerSignal::Fatal("failed".into()),
        ManagerSignal::Reshard,
    ] {
        sender.send(signal).unwrap();
        assert!(!replacement_ready(&health, &mut receiver).await);
    }
}
