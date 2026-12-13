use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
};
use twilight_gateway::{Config, ShardId};

use crate::{
    BotState,
    sharding::{
        ManagerSignal,
        health::{ShardHealth, ShardHealthList},
        supervisor::{ClusterContext, supervise},
    },
};

const STOP_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Cluster {
    context: Arc<ClusterContext>,
    health: ShardHealthList,
    shutdown: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl Cluster {
    pub fn start(
        generation: u64,
        total: u32,
        config: Config,
        state: BotState,
        dispatch: bool,
        signals: mpsc::UnboundedSender<ManagerSignal>,
    ) -> Self {
        let context = Arc::new(ClusterContext {
            generation,
            config,
            state,
            dispatch: AtomicBool::new(dispatch),
            signals,
        });
        let (shutdown, _) = watch::channel(false);

        let health: ShardHealthList = (0..total)
            .map(|number| Arc::new(ShardHealth::new(ShardId::new(number, total))))
            .collect();

        let tasks = health
            .iter()
            .map(|shard| {
                tokio::spawn(supervise(
                    Arc::clone(&context),
                    Arc::clone(shard),
                    shutdown.subscribe(),
                ))
            })
            .collect();

        Self {
            context,
            health,
            shutdown,
            tasks,
        }
    }

    pub fn total(&self) -> u32 {
        self.health.len() as u32
    }

    pub fn health(&self) -> ShardHealthList {
        Arc::clone(&self.health)
    }

    pub fn all_ready(&self) -> bool {
        self.health.iter().all(|shard| shard.is_ready())
    }

    pub fn set_dispatch(&self, dispatch: bool) {
        self.context.dispatch.store(dispatch, Ordering::Release);
    }

    pub async fn stop(mut self) {
        self.set_dispatch(false);
        let _ = self.shutdown.send(true);
        let tasks = std::mem::take(&mut self.tasks);
        let aborts: Vec<_> = tasks.iter().map(JoinHandle::abort_handle).collect();
        let joined = async {
            for task in tasks {
                let _ = task.await;
            }
        };
        if tokio::time::timeout(STOP_TIMEOUT, joined).await.is_err() {
            tracing::warn!(
                generation = self.context.generation,
                "shards did not stop in time, aborting"
            );
            for abort in aborts {
                abort.abort();
            }
        }
    }
}
