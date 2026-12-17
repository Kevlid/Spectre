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
    sharding::{
        ManagerSignal,
        health::{ShardHealth, ShardHealthList},
        supervisor::{ClusterContext, supervise},
    },
    state::AppState,
};

const STOP_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Cluster {
    pub context: Arc<ClusterContext>,
    pub health: ShardHealthList,
    pub signals: mpsc::UnboundedReceiver<ManagerSignal>,
    shutdown: CancellationToken,
    tasks: JoinSet<()>,
}

impl Cluster {
    pub fn start(
        total: u32,
        config: Config,
        state: AppState,
        tasks: TaskTracker,
        generation: u64,
    ) -> Self {
        let (signals, receiver) = mpsc::unbounded_channel();
        let context = Arc::new(ClusterContext {
            generation,
            config,
            state,
            dispatch: AtomicBool::new(generation == 0),
            signals,
            tasks,
        });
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
            signals: receiver,
            health,
            shutdown,
            tasks,
        }
    }

    pub fn replacement(&self, total: u32) -> Self {
        let current = &self.context;
        Self::start(
            total,
            current.config.clone(),
            current.state.clone(),
            current.tasks.clone(),
            current.generation + 1,
        )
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
