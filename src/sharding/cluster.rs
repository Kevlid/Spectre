use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::{sync::mpsc, task::JoinSet};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use twilight_gateway::{Config, ShardId};

use crate::{
    BotState,
    sharding::{
        ManagerSignal,
        health::{ShardHealth, ShardHealthList, ShardStatus},
        supervisor::{ClusterContext, supervise},
    },
};

const STOP_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Cluster {
    pub context: Arc<ClusterContext>,
    pub health: ShardHealthList,
    shutdown: CancellationToken,
    tasks: JoinSet<()>,
}

impl Cluster {
    pub fn start(
        total: u32,
        config: Config,
        state: BotState,
        signals: mpsc::UnboundedSender<ManagerSignal>,
        tasks: TaskTracker,
    ) -> Self {
        Self::spawn(
            total,
            ClusterContext {
                generation: 0,
                config,
                state,
                dispatch: AtomicBool::new(true),
                signals,
                tasks,
            },
        )
    }

    pub fn replacement(&self, total: u32) -> Self {
        let current = &self.context;
        Self::spawn(
            total,
            ClusterContext {
                generation: current.generation + 1,
                state: current.state.clone(),
                config: current.config.clone(),
                signals: current.signals.clone(),
                tasks: current.tasks.clone(),
                dispatch: AtomicBool::new(false),
            },
        )
    }

    fn spawn(total: u32, context: ClusterContext) -> Self {
        let context = Arc::new(context);
        let shutdown = CancellationToken::new();

        let health: ShardHealthList = (0..total)
            .map(|number| Arc::new(ShardHealth::new(ShardId::new(number, total))))
            .collect();

        let mut tasks = JoinSet::new();
        for shard in health.iter() {
            tasks.spawn(supervise(context.clone(), shard.clone(), shutdown.clone()));
        }

        Self {
            context,
            health,
            shutdown,
            tasks,
        }
    }

    pub fn all_ready(&self) -> bool {
        self.health
            .iter()
            .all(|shard| shard.snapshot().status == ShardStatus::Active)
    }

    pub fn set_dispatch(&self, dispatch: bool) {
        self.context.dispatch.store(dispatch, Ordering::Release);
    }

    pub async fn stop(mut self) {
        self.set_dispatch(false);
        self.shutdown.cancel();
        let joined = async {
            while let Some(result) = self.tasks.join_next().await {
                if let Err(error) = result {
                    tracing::error!(%error, "shard supervisor failed");
                }
            }
        };
        if tokio::time::timeout(STOP_TIMEOUT, joined).await.is_err() {
            tracing::warn!(
                generation = self.context.generation,
                "shards did not stop in time, aborting"
            );
            self.tasks.shutdown().await;
        }
    }
}
