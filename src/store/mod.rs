use std::time::Duration;

mod mutations;
mod overview;

pub use mutations::{EndResult, PgStore, SubmitResult};
pub use overview::Snapshot;

use sqlx::{
    Connection, PgPool,
    migrate::{MigrateError, Migrator},
    postgres::{PgConnectOptions, PgConnection, PgPoolOptions},
};

static MIGRATOR: Migrator = sqlx::migrate!();

#[derive(Debug)]
pub enum StoreError {
    Database(sqlx::Error),
    Migration(MigrateError),
    InvalidSchema,
    StartupTimeout,
    InvalidSubmissionJson,
    InvalidSubmission(crate::domain::task::InputError),
    IdempotencyKeyConflict,
    NotFound,
    NodeNotFound,
    InvalidNodeCapacity,
    NodeInUse,
    QueueWouldStrand,
    Invariant,
    Commit(sqlx::Error),
}

impl From<sqlx::Error> for StoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

pub fn valid_schema_name(schema: &str) -> bool {
    let mut bytes = schema.bytes();
    schema.len() <= 63
        && !schema.starts_with("pg_")
        && schema != "information_schema"
        && bytes
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

#[derive(Clone, Copy)]
pub struct PoolSettings {
    pub max_connections: u32,
    pub acquire_timeout: Duration,
    pub idle_timeout: Duration,
    pub max_lifetime: Duration,
}

impl Default for PoolSettings {
    fn default() -> Self {
        Self {
            max_connections: 10,
            acquire_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(600),
            max_lifetime: Duration::from_secs(1800),
        }
    }
}

pub async fn connect(database: PgConnectOptions, schema: &str) -> Result<PgPool, StoreError> {
    connect_with_settings(database, schema, PoolSettings::default()).await
}

pub async fn connect_with_settings(
    database: PgConnectOptions,
    schema: &str,
    settings: PoolSettings,
) -> Result<PgPool, StoreError> {
    if !valid_schema_name(schema) {
        return Err(StoreError::InvalidSchema);
    }

    let mut probe = tokio::time::timeout(
        settings.acquire_timeout,
        PgConnection::connect_with(&database),
    )
    .await
    .map_err(|_| StoreError::StartupTimeout)??;
    let available: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM pg_catalog.pg_namespace
            WHERE nspname = $1 AND pg_catalog.has_schema_privilege(oid, 'USAGE')
        )",
    )
    .bind(schema)
    .fetch_one(&mut probe)
    .await?;
    probe.close().await?;
    if !available {
        return Err(StoreError::InvalidSchema);
    }

    let schema = schema.to_owned();
    let pool = PgPoolOptions::new()
        .max_connections(settings.max_connections)
        .acquire_timeout(settings.acquire_timeout)
        .idle_timeout(settings.idle_timeout)
        .max_lifetime(settings.max_lifetime)
        .after_connect(move |connection, _| {
            let schema = schema.clone();
            Box::pin(async move {
                sqlx::query(
                    "SELECT pg_catalog.set_config('search_path', pg_catalog.quote_ident($1), false)",
                )
                .bind(&schema)
                .execute(&mut *connection)
                .await?;
                let current_schema: Option<String> = sqlx::query_scalar("SELECT pg_catalog.current_schema()")
                    .fetch_one(connection)
                    .await?;
                if current_schema.as_deref() != Some(schema.as_str()) {
                    return Err(sqlx::Error::Protocol("configured schema is unavailable".into()));
                }
                Ok(())
            })
        })
        .connect_with(database)
        .await?;
    if let Err(error) = MIGRATOR.run(&pool).await {
        pool.close().await;
        return Err(StoreError::Migration(error));
    }
    Ok(pool)
}
