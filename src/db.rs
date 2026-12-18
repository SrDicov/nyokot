use crate::error::Result;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{QueryBuilder, Sqlite, SqliteConnection, SqlitePool};
use std::str::FromStr;
use std::time::Duration;

/// Shared SQLite pool.
pub type Db = SqlitePool;

/// Open SQLite in WAL mode, apply embedded migrations, and return the pool.
///
/// # Errors
/// Returns [`crate::error::Error::InvalidConfig`] for a bad URL, or
/// [`crate::error::Error::Db`]/[`crate::error::Error::Migrate`] on failure.
pub async fn connect(database_url: &str) -> Result<Db> {
    let opts = SqliteConnectOptions::from_str(database_url)
        .map_err(|e| crate::error::Error::InvalidConfig(format!("bad DATABASE_URL: {e}")))?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(opts)
        .await?;
    sqlx::migrate!().run(&pool).await?;
    Ok(pool)
}

/// Channels that must receive `event_type` for `repo_id`:
/// subscribed, not paused, and (no repo filters OR repo explicitly allowed).
///
/// # Errors
/// Returns [`crate::error::Error::Db`] if the query fails.
pub async fn resolve_channels(
    db: &Db,
    event_type: &str,
    repo_id: i64,
) -> Result<Vec<(String, String)>> {
    let rows = sqlx::query_as::<_, (String, String)>(
        "SELECT s.channel_id, s.platform
         FROM event_subscriptions s
         JOIN channel_configs c
           ON c.channel_id = s.channel_id AND c.platform = s.platform
         WHERE s.event_type = ?1
           AND c.paused = 0
           AND (NOT EXISTS (SELECT 1 FROM repo_filters f
                            WHERE f.channel_id = s.channel_id AND f.platform = s.platform)
                OR EXISTS (SELECT 1 FROM repo_filters f
                           WHERE f.channel_id = s.channel_id AND f.platform = s.platform
                             AND f.repo_id = ?2))",
    )
    .bind(event_type)
    .bind(repo_id)
    .fetch_all(db)
    .await?;
    Ok(rows)
}

/// Ensure the channel config row exists.
///
/// # Errors
/// Returns [`crate::error::Error::Db`] if an insert fails.
pub async fn ensure_guild_channel(
    conn: &mut SqliteConnection,
    platform: &str,
    guild_id: &str,
    channel_id: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT OR IGNORE INTO channel_configs(channel_id, guild_id, platform, paused)
         VALUES(?1, ?2, ?3, 0)",
    )
    .bind(channel_id)
    .bind(guild_id)
    .bind(platform)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Cache a repository id/name pair (ignored if already present).
///
/// # Errors
/// Returns [`crate::error::Error::Db`] if the insert fails.
pub async fn cache_repo(conn: &mut SqliteConnection, repo_id: i64, full_name: &str) -> Result<()> {
    sqlx::query("INSERT OR IGNORE INTO github_repos(repo_id, full_name) VALUES(?1, ?2)")
        .bind(repo_id)
        .bind(full_name)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Replace the channel's subscribed event kinds.
///
/// # Errors
/// Returns [`crate::error::Error::Db`] if the delete or insert fails.
pub async fn set_subscriptions(
    conn: &mut SqliteConnection,
    platform: &str,
    channel_id: &str,
    kinds: &[String],
) -> Result<()> {
    sqlx::query("DELETE FROM event_subscriptions WHERE channel_id = ?1 AND platform = ?2")
        .bind(channel_id)
        .bind(platform)
        .execute(&mut *conn)
        .await?;
    if !kinds.is_empty() {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "INSERT OR IGNORE INTO event_subscriptions(channel_id, platform, event_type) ",
        );
        qb.push_values(kinds, |mut b, k| {
            b.push_bind(channel_id)
                .push_bind(platform)
                .push_bind(k.as_str());
        });
        qb.build().execute(&mut *conn).await?;
    }
    Ok(())
}

/// Replace the channel's repository filters (empty = catch-all).
///
/// # Errors
/// Returns [`crate::error::Error::Db`] if the delete or insert fails.
pub async fn set_repo_filters(
    conn: &mut SqliteConnection,
    platform: &str,
    channel_id: &str,
    repo_ids: &[i64],
) -> Result<()> {
    sqlx::query("DELETE FROM repo_filters WHERE channel_id = ?1 AND platform = ?2")
        .bind(channel_id)
        .bind(platform)
        .execute(&mut *conn)
        .await?;
    if !repo_ids.is_empty() {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "INSERT OR IGNORE INTO repo_filters(channel_id, platform, repo_id) ",
        );
        qb.push_values(repo_ids, |mut b, id| {
            b.push_bind(channel_id).push_bind(platform).push_bind(*id);
        });
        qb.build().execute(&mut *conn).await?;
    }
    Ok(())
}

/// Per-channel pause state (approved semantics).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseState {
    Paused,
    Active,
}

/// Per-channel subscription summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelState {
    pub paused: bool,
    pub kinds: Vec<String>,
    pub filters: i64,
}

/// Pause or resume notifications for one channel.
///
/// # Errors
/// Returns [`crate::error::Error::Db`] if the update fails.
pub async fn set_paused(
    db: &Db,
    platform: &str,
    channel_id: &str,
    state: PauseState,
) -> Result<bool> {
    let r = sqlx::query(
        "UPDATE channel_configs SET paused = ?1 WHERE channel_id = ?2 AND platform = ?3",
    )
    .bind(matches!(state, PauseState::Paused))
    .bind(channel_id)
    .bind(platform)
    .execute(db)
    .await?;
    Ok(r.rows_affected() > 0)
}

/// Remove a channel's filters, subscriptions and config in one transaction.
///
/// # Errors
/// Returns [`crate::error::Error::Db`] if any delete fails; the transaction is rolled back.
pub async fn disconnect_channel(db: &Db, platform: &str, channel_id: &str) -> Result<bool> {
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM repo_filters WHERE channel_id = ?1 AND platform = ?2")
        .bind(channel_id)
        .bind(platform)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM event_subscriptions WHERE channel_id = ?1 AND platform = ?2")
        .bind(channel_id)
        .bind(platform)
        .execute(&mut *tx)
        .await?;
    let r = sqlx::query("DELETE FROM channel_configs WHERE channel_id = ?1 AND platform = ?2")
        .bind(channel_id)
        .bind(platform)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(r.rows_affected() > 0)
}

/// Fetch the stored state for one channel, or `None` if it is not linked.
///
/// # Errors
/// Returns [`crate::error::Error::Db`] if the queries fail.
pub async fn channel_state(
    db: &Db,
    platform: &str,
    channel_id: &str,
) -> Result<Option<ChannelState>> {
    let paused: Option<i32> = sqlx::query_scalar(
        "SELECT paused FROM channel_configs WHERE channel_id = ?1 AND platform = ?2",
    )
    .bind(channel_id)
    .bind(platform)
    .fetch_optional(db)
    .await?;
    let paused = match paused {
        Some(p) => p != 0,
        None => return Ok(None),
    };
    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT event_type FROM event_subscriptions WHERE channel_id = ?1 AND platform = ?2 ORDER BY 1",
    )
    .bind(channel_id)
    .bind(platform)
    .fetch_all(db)
    .await?;
    let nfilters: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM repo_filters WHERE channel_id = ?1 AND platform = ?2",
    )
    .bind(channel_id)
    .bind(platform)
    .fetch_one(db)
    .await?;
    Ok(Some(ChannelState {
        paused,
        kinds,
        filters: nfilters,
    }))
}
