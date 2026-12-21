use mini_ai_platform::{config::AppConfig, http, store};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> std::process::ExitCode {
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
            store::StoreError::InvalidSchema => "DB_SCHEMA: target schema is unavailable",
            store::StoreError::Migration(_) => "DB_SCHEMA: migrations failed",
            store::StoreError::StartupTimeout => {
                "DATABASE_URL: connection exceeded DB_POOL_ACQUIRE_TIMEOUT_SECONDS"
            }
            _ => "DATABASE_URL or DB_SCHEMA: database startup failed",
        })?;
    let router = http::configured_router(pool, database, &config.db_schema, config.pool).await?;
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
