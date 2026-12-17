use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use twilight_gateway::{ShardId, ShardState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShardStatus {
    Starting,
    Identifying,
    Resuming,
    Active,
    Disconnected,
    FatallyClosed,
    Restarting,
    Stopped,
}

impl From<ShardState> for ShardStatus {
    fn from(state: ShardState) -> Self {
        match state {
            ShardState::Active => Self::Active,
            ShardState::Disconnected { .. } => Self::Disconnected,
            ShardState::FatallyClosed => Self::FatallyClosed,
            ShardState::Identifying => Self::Identifying,
            ShardState::Resuming => Self::Resuming,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Snapshot {
    pub status: ShardStatus,
    pub since: Instant,
    pub last_event: Instant,
    pub latency: Option<Duration>,
    pub restarts: u32,
}

pub struct ShardHealth {
    pub id: ShardId,
    metrics: Mutex<Snapshot>,
    pub restart: Notify,
}

impl ShardHealth {
    pub fn new(id: ShardId) -> Self {
        let now = Instant::now();
        Self {
            id,
            metrics: Mutex::new(Snapshot {
                status: ShardStatus::Starting,
                since: now,
                last_event: now,
                latency: None,
                restarts: 0,
            }),
            restart: Notify::new(),
        }
    }

    fn metrics(&self) -> MutexGuard<'_, Snapshot> {
        self.metrics
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub fn snapshot(&self) -> Snapshot {
        *self.metrics()
    }

    pub fn set_status(&self, status: ShardStatus) {
        self.metrics().transition(status);
    }

    pub fn touch(&self, state: ShardState, latency: Option<Duration>) {
        let mut metrics = self.metrics();
        metrics.transition(state.into());
        metrics.last_event = Instant::now();
        metrics.latency = latency.or(metrics.latency);
    }
}

impl Snapshot {
    fn transition(&mut self, status: ShardStatus) {
        if self.status != status {
            self.status = status;
            self.since = Instant::now();
            if status == ShardStatus::Restarting {
                self.restarts = self.restarts.saturating_add(1);
            }
        }
    }
}

pub type ShardHealthList = Arc<[Arc<ShardHealth>]>;

#[test]
fn readiness_tracks_the_current_session() {
    let shard = ShardHealth::new(ShardId::ONE);
    shard.touch(ShardState::Active, None);
    assert_eq!(shard.snapshot().status, ShardStatus::Active);
    shard.touch(
        ShardState::Disconnected {
            reconnect_attempts: 0,
        },
        None,
    );
    assert_eq!(shard.snapshot().status, ShardStatus::Disconnected);
    shard.set_status(ShardStatus::Restarting);
    assert_eq!(shard.snapshot().restarts, 1);
    shard.touch(ShardState::Resuming, None);
    assert_eq!(shard.snapshot().status, ShardStatus::Resuming);
}
