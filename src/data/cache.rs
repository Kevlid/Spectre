use std::{sync::Arc, time::Duration};

use moka::future::Cache;
use sqlx::PgPool;

use crate::{
    Result,
    data::{GuildModel, GuildSettings, fetch_guild},
};

const CACHE_CAPACITY: u64 = 10_000;

pub struct DataCache {
    guilds: Cache<i64, Arc<GuildModel>>,
    guild_settings: Cache<i64, Arc<GuildSettings>>,
}

fn build_cache<V: Clone + Send + Sync + 'static>(ttl: Duration) -> Cache<i64, V> {
    Cache::builder()
        .max_capacity(CACHE_CAPACITY)
        .time_to_live(ttl)
        .time_to_idle(ttl / 2)
        .build()
}

impl DataCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            guilds: build_cache(ttl),
            guild_settings: build_cache(ttl),
        }
    }

    //Ive been at this for so long this shit is pissing me off! 12/9/26 14:46 EDT
    pub async fn guild(&self, pool: &PgPool, guild_id: i64) -> Result<Arc<GuildModel>> {
        self.guilds
            .try_get_with(guild_id, async {
                fetch_guild(pool, guild_id).await.map(Arc::new)
            })
            .await
            .map_err(|error| error.to_string().into())
    }

    pub async fn guild_settings(&self, pool: &PgPool, guild_id: i64) -> Result<Arc<GuildSettings>> {
        self.guild_settings
            .try_get_with(guild_id, async {
                GuildSettings::fetch(pool, guild_id).await.map(Arc::new)
            })
            .await
            .map_err(|error| error.to_string().into())
    }

    pub async fn invalidate_guild(&self, guild_id: i64) {
        self.guilds.invalidate(&guild_id).await;
        self.guild_settings.invalidate(&guild_id).await;
    }
}

#[cfg(test)]
#[sqlx::test(migrations = "./src/migrations")]
#[ignore = "requires a disposable PostgreSQL server with database creation privileges"]
async fn guild_data_is_served_from_cache_until_invalidated(pool: PgPool) -> Result<()> {
    let cache = DataCache::new(Duration::from_secs(60));
    let guild_id = i64::MAX >> 2;

    let first = cache.guild(&pool, guild_id).await?;
    let settings = cache.guild_settings(&pool, guild_id).await?;
    assert!(Arc::ptr_eq(&first, &cache.guild(&pool, guild_id).await?));
    assert!(Arc::ptr_eq(
        &settings,
        &cache.guild_settings(&pool, guild_id).await?
    ));

    cache.invalidate_guild(guild_id).await;
    assert!(!Arc::ptr_eq(&first, &cache.guild(&pool, guild_id).await?));
    assert!(!Arc::ptr_eq(
        &settings,
        &cache.guild_settings(&pool, guild_id).await?
    ));
    Ok(())
}
