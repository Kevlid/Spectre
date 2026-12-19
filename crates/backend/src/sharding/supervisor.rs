use futures_util::FutureExt;
use std::{
    panic::AssertUnwindSafe,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use tokio::sync::mpsc;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use twilight_gateway::{
    CloseFrame, Config, ConfigBuilder, Event, EventTypeFlags, Session, Shard, StreamExt,
};
use twilight_model::gateway::CloseCode;

use crate::{
    events::handle_event,
    sharding::{
        ManagerSignal,
        health::{ShardHealth, ShardStatus},
        standby,
    },
    state::AppState,
};

const BACKOFF_BASE: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
const HEALTHY_RESET_AFTER: Duration = Duration::from_secs(300);
const GRACEFUL_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

pub struct ClusterContext {
    pub generation: u64,
    pub config: Config,
    pub state: AppState,
    pub dispatch: AtomicBool,
    pub signals: mpsc::UnboundedSender<ManagerSignal>,
    pub tasks: TaskTracker,
}

struct ResumePoint {
    session: Session,
    resume_url: Option<String>,
}

enum ShardExit {
    Shutdown,
    Restart(Option<ResumePoint>),
    Closed(Option<u16>),
}

fn close_signal(code: CloseCode, shard: u32) -> Option<ManagerSignal> {
    match code {
        CloseCode::ShardingRequired | CloseCode::InvalidShard => Some(ManagerSignal::Reshard),
        _ if code.can_reconnect() => None,
        _ => Some(ManagerSignal::Fatal(format!(
            "shard {shard} closed fatally: {code}"
        ))),
    }
}

fn restart_delay(attempt: u32) -> Duration {
    let delay = BACKOFF_BASE
        .saturating_mul(1 << attempt.min(6))
        .min(BACKOFF_MAX);
    let jitter_range = (delay.as_millis() as u64 / 4).max(1);
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::from(elapsed.subsec_nanos()))
        .unwrap_or(0);
    delay + Duration::from_millis(seed % jitter_range)
}

fn build_shard(
    context: &ClusterContext,
    health: &ShardHealth,
    resume: Option<ResumePoint>,
) -> Shard {
    let mut builder = ConfigBuilder::from(context.config.clone());
    if let Some(resume) = resume {
        builder = builder.session(resume.session);
        if let Some(url) = resume.resume_url {
            builder = builder.resume_url(url);
        }
    }
    Shard::with_config(health.id, builder.build())
}

pub async fn supervise(
    context: Arc<ClusterContext>,
    health: Arc<ShardHealth>,
    shutdown: CancellationToken,
) {
    let shard_id = health.id;
    let mut resume = None;
    let mut attempt: u32 = 0;

    loop {
        if shutdown.is_cancelled() {
            break;
        }

        let shard = build_shard(&context, &health, resume.take());
        let started = Instant::now();
        let exit = AssertUnwindSafe(run_shard(shard, &context, &health, &shutdown))
            .catch_unwind()
            .await;
        if started.elapsed() >= HEALTHY_RESET_AFTER {
            attempt = 0;
        }

        match exit {
            Err(_) => tracing::error!(shard = shard_id.number(), "shard task crashed"),
            Ok(ShardExit::Shutdown) => break,
            Ok(ShardExit::Restart(point)) => {
                tracing::warn!(
                    shard = shard_id.number(),
                    resumable = point.is_some(),
                    "restarting unhealthy shard"
                );
                resume = point;
            }
            Ok(ShardExit::Closed(code)) => {
                if let Some(reason) = code.and_then(|value| CloseCode::try_from(value).ok())
                    && let Some(signal) = close_signal(reason, shard_id.number())
                {
                    tracing::error!(shard = shard_id.number(), %reason, "shard closed fatally");
                    health.set_status(ShardStatus::FatallyClosed);
                    let _ = context.signals.send(signal);
                    return;
                }
                tracing::warn!(shard = shard_id.number(), ?code, "shard closed");
            }
        }

        health.set_status(ShardStatus::Restarting);
        let delay = restart_delay(attempt);
        attempt = attempt.saturating_add(1);
        tracing::info!(
            shard = shard_id.number(),
            restarts = health.snapshot().restarts,
            delay_ms = delay.as_millis() as u64,
            "scheduling shard restart"
        );

        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = shutdown.cancelled() => break,
        }
    }

    health.set_status(ShardStatus::Stopped);
}

fn resume_point(shard: &Shard) -> Option<ResumePoint> {
    shard.session().cloned().map(|session| ResumePoint {
        session,
        resume_url: shard.resume_url().map(str::to_owned),
    })
}

async fn run_shard(
    mut shard: Shard,
    context: &ClusterContext,
    health: &ShardHealth,
    shutdown: &CancellationToken,
) -> ShardExit {
    health.touch(shard.state(), None);
    let mut close_code = None;

    loop {
        let item = tokio::select! {
            item = shard.next_event(EventTypeFlags::all()) => item,
            _ = shutdown.cancelled() => {
                close_gracefully(&mut shard).await;
                return ShardExit::Shutdown;
            }
            _ = health.restart.notified() => {
                if super::watchdog::unhealthy_reason(&health.snapshot()).is_some() {
                    return ShardExit::Restart(resume_point(&shard));
                }
                continue;
            }
        };

        let Some(item) = item else {
            return ShardExit::Closed(close_code);
        };

        let event = match item {
            Ok(event) => event,
            Err(source) => {
                health.set_status(shard.state().into());
                tracing::warn!(
                    shard = health.id.number(),
                    ?source,
                    "failed to receive event"
                );
                continue;
            }
        };

        health.touch(shard.state(), shard.latency().average());
        if let Event::GatewayClose(frame) = &event {
            close_code = frame.as_ref().map(|frame| frame.code);
        }

        if context.dispatch.load(Ordering::Acquire) {
            if let Ok(storage) = context.state.storage() {
                storage.update(&event);
            }
            let claimed_by_standby = context
                .state
                .standby()
                .is_ok_and(|standby| standby.process(&event).matched() != 0);
            let state = context.state.clone();
            context.tasks.spawn(async move {
                if !claimed_by_standby && let Some(interaction) = standby::expired_component(&event)
                {
                    if let Err(error) = standby::respond_expired(&state, interaction).await {
                        tracing::warn!(%error, "failed to respond to expired component");
                    }
                    return;
                }
                let kind = event.kind();
                if let Err(error) = handle_event(state, event).await {
                    tracing::error!(?kind, %error, "event handler failed");
                }
            });
        }
    }
}

async fn close_gracefully(shard: &mut Shard) {
    shard.close(CloseFrame::NORMAL);
    let drain = async {
        while let Some(item) = shard.next_event(EventTypeFlags::empty()).await {
            if matches!(item, Ok(Event::GatewayClose(_))) {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(GRACEFUL_CLOSE_TIMEOUT, drain).await;
}
