use std::{
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tokio::sync::{Notify, futures::Notified};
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

impl ShardStatus {
    const fn to_u8(self) -> u8 {
        match self {
            Self::Starting => 0,
            Self::Identifying => 1,
            Self::Resuming => 2,
            Self::Active => 3,
            Self::Disconnected => 4,
            Self::FatallyClosed => 5,
            Self::Restarting => 6,
            Self::Stopped => 7,
        }
    }

    const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Identifying,
            2 => Self::Resuming,
            3 => Self::Active,
            4 => Self::Disconnected,
            5 => Self::FatallyClosed,
            6 => Self::Restarting,
            7 => Self::Stopped,
            _ => Self::Starting,
        }
    }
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

const NO_LATENCY: u64 = u64::MAX;

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

pub struct ShardHealth {
    id: ShardId,
    status: AtomicU8,
    status_since_ms: AtomicU64,
    last_event_ms: AtomicU64,
    latency_ms: AtomicU64,
    restarts: AtomicU32,
    ready: AtomicBool,
    restart_requested: AtomicBool,
    restart: Notify,
}

impl ShardHealth {
    pub fn new(id: ShardId) -> Self {
        let now = now_millis();
        Self {
            id,
            status: AtomicU8::new(ShardStatus::Starting.to_u8()),
            status_since_ms: AtomicU64::new(now),
            last_event_ms: AtomicU64::new(now),
            latency_ms: AtomicU64::new(NO_LATENCY),
            restarts: AtomicU32::new(0),
            ready: AtomicBool::new(false),
            restart_requested: AtomicBool::new(false),
            restart: Notify::new(),
        }
    }

    pub const fn id(&self) -> ShardId {
        self.id
    }

    pub fn status(&self) -> ShardStatus {
        ShardStatus::from_u8(self.status.load(Ordering::Acquire))
    }

    pub fn set_status(&self, status: ShardStatus) {
        let previous = self.status.swap(status.to_u8(), Ordering::AcqRel);
        if previous != status.to_u8() {
            self.status_since_ms.store(now_millis(), Ordering::Release);
        }
    }

    pub fn touch(&self, state: ShardState, latency: Option<Duration>) {
        self.set_status(state.into());
        self.last_event_ms.store(now_millis(), Ordering::Release);
        if let Some(latency) = latency {
            self.latency_ms
                .store(latency.as_millis() as u64, Ordering::Release);
        }
    }

    pub fn since_last_event(&self) -> Duration {
        Duration::from_millis(
            now_millis().saturating_sub(self.last_event_ms.load(Ordering::Acquire)),
        )
    }

    pub fn status_age(&self) -> Duration {
        Duration::from_millis(
            now_millis().saturating_sub(self.status_since_ms.load(Ordering::Acquire)),
        )
    }

    pub fn latency(&self) -> Option<Duration> {
        match self.latency_ms.load(Ordering::Acquire) {
            NO_LATENCY => None,
            millis => Some(Duration::from_millis(millis)),
        }
    }

    pub fn restarts(&self) -> u32 {
        self.restarts.load(Ordering::Acquire)
    }

    pub fn record_restart(&self) {
        self.restarts.fetch_add(1, Ordering::AcqRel);
        self.set_status(ShardStatus::Restarting);
    }

    pub fn mark_ready(&self) {
        self.ready.store(true, Ordering::Release);
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn request_restart(&self) {
        self.restart_requested.store(true, Ordering::Release);
        self.restart.notify_one();
    }

    pub fn take_restart_request(&self) -> bool {
        self.restart_requested.swap(false, Ordering::AcqRel)
    }

    pub fn restart_notified(&self) -> Notified<'_> {
        self.restart.notified()
    }
}

pub type ShardHealthList = Arc<[Arc<ShardHealth>]>;

pub struct ShardRegistry {
    shards: RwLock<ShardHealthList>,
}

impl ShardRegistry {
    pub fn new() -> Self {
        Self {
            shards: RwLock::new(Arc::from(Vec::new())),
        }
    }

    pub fn publish(&self, shards: ShardHealthList) {
        match self.shards.write() {
            Ok(mut guard) => *guard = shards,
            Err(poisoned) => *poisoned.into_inner() = shards,
        }
    }

    pub fn snapshot(&self) -> ShardHealthList {
        match self.shards.read() {
            Ok(guard) => Arc::clone(&guard),
            Err(poisoned) => Arc::clone(&poisoned.into_inner()),
        }
    }
}
