mod composition;
mod config;

use config::AppConfig;
use platform_postgres::{self as store, ConnectionError};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    // Local development can keep process settings in the ignored .env file.
    // Variables already exported by the caller take precedence.
    if std::env::var_os("MINI_AI_DISABLE_DOTENV").is_none() {
        let _ = dotenvy::dotenv();
    }
    if let Err(message) = run().await {
        eprintln!("{message}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

async fn run() -> Result<(), String> {
    let config = AppConfig::from_env().map_err(|error| error.to_string())?;
    let database = config
        .database_options()
        .map_err(|error| error.to_string())?;
    let pool = store::connect_with_settings(database.clone(), &config.db_schema, config.pool)
        .await
        .map_err(|error| match error {
            ConnectionError::InvalidSchema => "DB_SCHEMA: target schema is unavailable",
            ConnectionError::Migration(_) => "DB_SCHEMA: migrations failed",
            ConnectionError::StartupTimeout => {
                "DATABASE_URL: connection exceeded DB_POOL_ACQUIRE_TIMEOUT_SECONDS"
            }
            _ => "DATABASE_URL or DB_SCHEMA: database startup failed",
        })?;
    let router = composition::router(
        pool,
        database,
        &config.db_schema,
        config.pool,
        config.scheduler_concurrency_strategy,
    )
    .await?;
    let listener = TcpListener::bind(config.bind_addr)
        .await
        .map_err(|_| "BIND_ADDR: cannot bind configured address")?;
    let address = listener
        .local_addr()
        .map_err(|_| "BIND_ADDR: cannot read bound address")?;
    println!("LISTENING {address}");
    axum::serve(listener, router)
        .await
        .map_err(|_| "HTTP service stopped unexpectedly".into())
}
