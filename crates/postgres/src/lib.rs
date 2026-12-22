use std::time::Duration;

mod identity;
mod jobs;
mod mutations;
mod overview;

pub use identity::PgSessions;
pub use jobs::PgJobs;
pub use mutations::{PgStore, SchedulerSettings};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulerConcurrencyStrategy {
    Global,
    Node,
    Gpu,
}

impl SchedulerConcurrencyStrategy {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "global" => Some(Self::Global),
            "node" => Some(Self::Node),
            "gpu" => Some(Self::Gpu),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Node => "node",
            Self::Gpu => "gpu",
        }
    }
}

use platform_application::StoreError;
use sqlx::{
    Connection, PgPool,
    migrate::{MigrateError, Migrator},
    postgres::{PgConnectOptions, PgConnection, PgPoolOptions},
};

static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

#[derive(Debug)]
pub enum ConnectionError {
    Database(sqlx::Error),
    Migration(MigrateError),
    InvalidSchema,
    StartupTimeout,
}

impl From<sqlx::Error> for ConnectionError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

pub(crate) fn database_error(error: sqlx::Error) -> StoreError {
    let unavailable = match &error {
        sqlx::Error::Io(_)
        | sqlx::Error::Tls(_)
        | sqlx::Error::PoolTimedOut
        | sqlx::Error::PoolClosed => true,
        sqlx::Error::Database(db) => db.code().is_some_and(|code| {
            code.starts_with("08") || matches!(code.as_ref(), "57P01" | "57P02" | "57P03")
        }),
        _ => false,
    };
    if unavailable {
        StoreError::Unavailable(Box::new(error))
    } else {
        StoreError::Database(Box::new(error))
    }
}

pub(crate) fn commit_error(error: sqlx::Error) -> StoreError {
    StoreError::Commit(Box::new(error))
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

pub async fn connect(database: PgConnectOptions, schema: &str) -> Result<PgPool, ConnectionError> {
    connect_with_settings(database, schema, PoolSettings::default()).await
}

pub async fn connect_with_settings(
    database: PgConnectOptions,
    schema: &str,
    settings: PoolSettings,
) -> Result<PgPool, ConnectionError> {
    if !valid_schema_name(schema) {
        return Err(ConnectionError::InvalidSchema);
    }

    let mut probe = tokio::time::timeout(
        settings.acquire_timeout,
        PgConnection::connect_with(&database),
    )
    .await
    .map_err(|_| ConnectionError::StartupTimeout)??;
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
        return Err(ConnectionError::InvalidSchema);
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
        return Err(ConnectionError::Migration(error));
    }
    Ok(pool)
}
