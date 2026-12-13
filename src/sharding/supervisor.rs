use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use tokio::sync::{mpsc, watch};
use twilight_gateway::{
    CloseFrame, Config, ConfigBuilder, Event, EventTypeFlags, Session, Shard, StreamExt,
};
use twilight_model::gateway::CloseCode;

use crate::{
    BotState,
    events::handle_event,
    sharding::{
        ManagerSignal,
        health::{ShardHealth, ShardStatus},
        standby,
    },
};

const BACKOFF_BASE: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
const HEALTHY_RESET_AFTER: Duration = Duration::from_secs(300);
const GRACEFUL_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

pub struct ClusterContext {
    pub generation: u64,
    pub config: Config,
    pub state: BotState,
    pub dispatch: AtomicBool,
    pub signals: mpsc::UnboundedSender<ManagerSignal>,
}

impl ClusterContext {
    fn dispatching(&self) -> bool {
        self.dispatch.load(Ordering::Acquire)
    }
}

struct ResumePoint {
    session: Session,
    resume_url: Option<String>,
}

enum ShardExit {
    Shutdown,
    Restart(Option<ResumePoint>),
    Closed(Option<u16>),
    Crashed,
}

enum CloseKind {
    Retry,
    Reshard(CloseCode),
    Fatal(CloseCode),
}

fn classify(code: Option<u16>) -> CloseKind {
    match code.and_then(|code| CloseCode::try_from(code).ok()) {
        Some(code @ (CloseCode::ShardingRequired | CloseCode::InvalidShard)) => {
            CloseKind::Reshard(code)
        }
        Some(code) if !code.can_reconnect() => CloseKind::Fatal(code),
        _ => CloseKind::Retry,
    }
}

struct Backoff {
    attempt: u32,
}

impl Backoff {
    const fn new() -> Self {
        Self { attempt: 0 }
    }

    const fn reset(&mut self) {
        self.attempt = 0;
    }

    fn next(&mut self) -> Duration {
        let exponent = self.attempt.min(6);
        self.attempt = self.attempt.saturating_add(1);
        let delay = BACKOFF_BASE.saturating_mul(1 << exponent).min(BACKOFF_MAX);
        let jitter_range = (delay.as_millis() as u64 / 4).max(1);
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| u64::from(elapsed.subsec_nanos()))
            .unwrap_or(0);
        delay + Duration::from_millis(seed % jitter_range)
    }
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
    Shard::with_config(health.id(), builder.build())
}

pub async fn supervise(
    context: Arc<ClusterContext>,
    health: Arc<ShardHealth>,
    mut shutdown: watch::Receiver<bool>,
) {
    let shard_id = health.id();
    let mut resume = None;
    let mut backoff = Backoff::new();

    loop {
        if *shutdown.borrow() {
            break;
        }

        let shard = build_shard(&context, &health, resume.take());
        let started = Instant::now();
        let task = tokio::spawn(run_shard(
            shard,
            Arc::clone(&context),
            Arc::clone(&health),
            shutdown.clone(),
        ));

        let exit = match task.await {
            Ok(exit) => exit,
            Err(error) => {
                tracing::error!(shard = shard_id.number(), %error, "shard task crashed");
                ShardExit::Crashed
            }
        };

        if started.elapsed() >= HEALTHY_RESET_AFTER {
            backoff.reset();
        }

        match exit {
            ShardExit::Shutdown => break,
            ShardExit::Restart(point) => {
                tracing::warn!(
                    shard = shard_id.number(),
                    resumable = point.is_some(),
                    "restarting unhealthy shard"
                );
                resume = point;
            }
            ShardExit::Closed(code) => match classify(code) {
                CloseKind::Retry => {
                    tracing::warn!(shard = shard_id.number(), ?code, "shard closed");
                }
                CloseKind::Reshard(code) => {
                    tracing::error!(shard = shard_id.number(), %code, "gateway requires resharding");
                    health.set_status(ShardStatus::FatallyClosed);
                    let _ = context.signals.send(ManagerSignal::Reshard {
                        generation: context.generation,
                    });
                    return;
                }
                CloseKind::Fatal(code) => {
                    tracing::error!(shard = shard_id.number(), %code, "shard closed fatally");
                    health.set_status(ShardStatus::FatallyClosed);
                    let _ = context.signals.send(ManagerSignal::Fatal(format!(
                        "shard {} closed fatally: {code}",
                        shard_id.number()
                    )));
                    return;
                }
            },
            ShardExit::Crashed => {}
        }

        health.record_restart();
        let delay = backoff.next();
        tracing::info!(
            shard = shard_id.number(),
            restarts = health.restarts(),
            delay_ms = delay.as_millis() as u64,
            "scheduling shard restart"
        );

        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = stopped(&mut shutdown) => break,
        }
    }

    health.set_status(ShardStatus::Stopped);
}

pub async fn stopped(shutdown: &mut watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|stop| *stop).await;
}

fn resume_point(shard: &Shard) -> Option<ResumePoint> {
    shard.session().cloned().map(|session| ResumePoint {
        session,
        resume_url: shard.resume_url().map(str::to_owned),
    })
}

async fn run_shard(
    mut shard: Shard,
    context: Arc<ClusterContext>,
    health: Arc<ShardHealth>,
    mut shutdown: watch::Receiver<bool>,
) -> ShardExit {
    health.take_restart_request();
    health.touch(shard.state(), None);
    let mut close_code = None;

    loop {
        let item = tokio::select! {
            item = shard.next_event(EventTypeFlags::all()) => item,
            _ = stopped(&mut shutdown) => {
                close_gracefully(&mut shard).await;
                return ShardExit::Shutdown;
            }
            _ = health.restart_notified() => {
                if health.take_restart_request() {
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
                tracing::warn!(
                    shard = health.id().number(),
                    ?source,
                    "failed to receive event"
                );
                continue;
            }
        };

        health.touch(shard.state(), shard.latency().average());
        match &event {
            Event::GatewayClose(frame) => close_code = frame.as_ref().map(|frame| frame.code),
            Event::Ready(_) => health.mark_ready(),
            _ => {}
        }

        context.state.cache.update(&event);

        if context.dispatching() {
            let claimed_by_standby = context.state.standby.process(&event).matched() != 0;
            let state = context.state.clone();
            tokio::spawn(async move {
                if !claimed_by_standby && standby::is_expired_component(&event) {
                    if let Err(error) = standby::respond_expired(&state, &event).await {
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
