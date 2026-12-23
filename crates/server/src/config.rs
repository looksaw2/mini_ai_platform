use std::{env, fmt, net::SocketAddr, time::Duration};

use percent_encoding::percent_decode_str;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use url::Url;

use platform_postgres::{
    PoolSettings, SchedulerConcurrencyStrategy, SchedulerSettings, valid_schema_name,
};

pub struct AppConfig {
    pub database_url: String,
    pub db_schema: String,
    pub bind_addr: SocketAddr,
    pub pool: PoolSettings,
    pub scheduler: SchedulerSettings,
    pub simulation_resource: Option<String>,
    pub refresh_interval_ms: u32,
    pub metrics_enabled: bool,
    pub metrics_path: String,
    pub metrics_max_gpu_series: usize,
    pub health_db_timeout_ms: u32,
}

#[derive(Debug)]
pub struct ConfigError {
    variable: &'static str,
    reason: &'static str,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.variable, self.reason)
    }
}

impl AppConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::load(|name| env::var_os(name).map(|value| value.into_string().unwrap_or_default()))
    }

    fn load(read: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let required = |variable: &'static str| {
            read(variable)
                .filter(|value| !value.trim().is_empty())
                .ok_or(ConfigError {
                    variable,
                    reason: "required environment value is missing or empty",
                })
        };
        let database_url = required("DATABASE_URL")?;
        parse_database_url(&database_url).ok_or_else(invalid_database_url)?;

        let db_schema = required("DB_SCHEMA")?;
        if !valid_schema_name(&db_schema) {
            return Err(ConfigError {
                variable: "DB_SCHEMA",
                reason: "invalid schema name",
            });
        }

        let bind_addr = required("BIND_ADDR")?.parse().map_err(|_| ConfigError {
            variable: "BIND_ADDR",
            reason: "expected an IP address and port",
        })?;
        let strategy = read("SCHEDULER_CONCURRENCY_STRATEGY").unwrap_or_else(|| "node".into());
        let scheduler_concurrency_strategy =
            SchedulerConcurrencyStrategy::parse(&strategy).ok_or(ConfigError {
                variable: "SCHEDULER_CONCURRENCY_STRATEGY",
                reason: "expected global, node or gpu",
            })?;
        let number = |name, default| numeric_setting(read(name), name, default);
        let policy = platform_scheduler::SchedulingPolicy {
            placement: policy_setting(
                &read,
                "SCHEDULER_PLACEMENT_STRATEGY",
                "expected best_fit, first_fit or worst_fit",
            )?,
            queue: policy_setting(
                &read,
                "SCHEDULER_QUEUE_POLICY",
                "expected backfill, strict_fifo, smallest_first or largest_first",
            )?,
            tie_break: policy_setting(
                &read,
                "SCHEDULER_TIE_BREAK",
                "expected name_asc or name_desc",
            )?,
            gpu_order: policy_setting(
                &read,
                "SCHEDULER_GPU_ORDER",
                "expected lowest_first or highest_first",
            )?,
            priority_aging_interval_ms: u64::from(number(
                "SCHEDULER_PRIORITY_AGING_INTERVAL_MS",
                platform_scheduler::DEFAULT_PRIORITY_AGING_INTERVAL_MS as u32,
            )?),
            max_backfill_wait_ms: u64::from(number(
                "SCHEDULER_MAX_BACKFILL_WAIT_MS",
                platform_scheduler::DEFAULT_MAX_BACKFILL_WAIT_MS as u32,
            )?),
        };
        let duration_ms = number("SIM_TASK_DURATION_MS", 60_000)?;
        let node_failure_retry_count = bounded_numeric_setting(
            read("SIM_NODE_FAILURE_RETRY_COUNT"),
            "SIM_NODE_FAILURE_RETRY_COUNT",
            1,
            10,
        )? as u8;
        let queue_eta_min_history = positive_bounded_numeric_setting(
            read("QUEUE_ETA_MIN_HISTORY"),
            "QUEUE_ETA_MIN_HISTORY",
            3,
            100,
        )? as u16;
        let queue_eta_history_limit = positive_bounded_numeric_setting(
            read("QUEUE_ETA_HISTORY_LIMIT"),
            "QUEUE_ETA_HISTORY_LIMIT",
            50,
            500,
        )? as u16;
        let queue_eta_fallback_runtime_ms = positive_bounded_numeric_setting(
            read("QUEUE_ETA_FALLBACK_RUNTIME_MS"),
            "QUEUE_ETA_FALLBACK_RUNTIME_MS",
            60_000,
            2_147_483_647,
        )?;
        let queue_eta_contention_ttl_ms = positive_bounded_numeric_setting(
            read("QUEUE_ETA_CONTENTION_TTL_MS"),
            "QUEUE_ETA_CONTENTION_TTL_MS",
            5_000,
            300_000,
        )?;
        let task_duration_ms = match read("SIM_EXECUTION_MODE").as_deref() {
            None | Some("manual") => None,
            Some("timed") => Some(duration_ms),
            _ => {
                return Err(ConfigError {
                    variable: "SIM_EXECUTION_MODE",
                    reason: "expected manual or timed",
                });
            }
        };
        let simulation_resource = match read("SIM_GPU_RESOURCE") {
            None => None,
            Some(key) if key == "auto" => None,
            Some(key)
                if key.split_once('/').is_some_and(|(domain, name)| {
                    !domain.is_empty()
                        && !name.is_empty()
                        && key.len() <= 317
                        && domain
                            .bytes()
                            .chain(name.bytes())
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
                }) =>
            {
                Some(key)
            }
            _ => {
                return Err(ConfigError {
                    variable: "SIM_GPU_RESOURCE",
                    reason: "expected auto or a resource key such as nvidia.com/gpu",
                });
            }
        };
        let refresh_interval_ms = match read("WEB_REFRESH_INTERVAL_MS") {
            None => 0,
            Some(value) => value
                .parse::<u32>()
                .ok()
                .filter(|&ms| ms <= i32::MAX as u32)
                .ok_or(ConfigError {
                    variable: "WEB_REFRESH_INTERVAL_MS",
                    reason: "expected an integer from 0 to 2147483647",
                })?,
        };
        let metrics_enabled = match read("METRICS_ENABLED").as_deref() {
            None | Some("true") => true,
            Some("false") => false,
            _ => {
                return Err(ConfigError {
                    variable: "METRICS_ENABLED",
                    reason: "expected true or false",
                });
            }
        };
        let metrics_path = read("METRICS_PATH").unwrap_or_else(|| "/metrics".into());
        if !valid_metrics_path(&metrics_path) {
            return Err(ConfigError {
                variable: "METRICS_PATH",
                reason: "expected a safe absolute path outside the API and health routes",
            });
        }
        let metrics_max_gpu_series = positive_bounded_numeric_setting(
            read("METRICS_MAX_GPU_SERIES"),
            "METRICS_MAX_GPU_SERIES",
            256,
            4096,
        )? as usize;
        let health_db_timeout_ms = positive_bounded_numeric_setting(
            read("HEALTH_DB_TIMEOUT_MS"),
            "HEALTH_DB_TIMEOUT_MS",
            2_000,
            30_000,
        )?;
        let pool = PoolSettings {
            max_connections: number("DB_POOL_MAX_CONNECTIONS", 10)?,
            acquire_timeout: Duration::from_secs(u64::from(number(
                "DB_POOL_ACQUIRE_TIMEOUT_SECONDS",
                30,
            )?)),
            idle_timeout: Duration::from_secs(u64::from(number(
                "DB_POOL_IDLE_TIMEOUT_SECONDS",
                600,
            )?)),
            max_lifetime: Duration::from_secs(u64::from(number(
                "DB_POOL_MAX_LIFETIME_SECONDS",
                1800,
            )?)),
        };
        Ok(Self {
            database_url,
            db_schema,
            bind_addr,
            pool,
            scheduler: SchedulerSettings {
                concurrency: scheduler_concurrency_strategy,
                policy,
                task_duration_ms,
                node_failure_retry_count,
                queue_eta_min_history,
                queue_eta_history_limit,
                queue_eta_fallback_runtime_ms,
                queue_eta_contention_ttl_ms,
            },
            simulation_resource,
            refresh_interval_ms,
            metrics_enabled,
            metrics_path,
            metrics_max_gpu_series,
            health_db_timeout_ms,
        })
    }

    pub fn database_options(&self) -> Result<PgConnectOptions, ConfigError> {
        // SQLx has no setters to clear these inherited connection settings.
        for variable in ["PGOPTIONS", "PGSSLROOTCERT", "PGSSLCERT", "PGSSLKEY"] {
            if env::var_os(variable).is_some() {
                return Err(ConfigError {
                    variable,
                    reason: "unexpected driver setting; configure the connection through DATABASE_URL",
                });
            }
        }
        let database = parse_database_url(&self.database_url).ok_or_else(invalid_database_url)?;
        let mut options = PgConnectOptions::new_without_pgpass()
            .host(&database.host)
            .port(database.port)
            .username(&database.user)
            .password(&database.password)
            .database(&database.name)
            .application_name(&database.application_name)
            .ssl_mode(database.ssl_mode);

        for (key, value) in database.certificates {
            options = match key.as_str() {
                "sslrootcert" => options.ssl_root_cert(value),
                "sslcert" => options.ssl_client_cert(value),
                "sslkey" => options.ssl_client_key(value),
                _ => unreachable!("validated certificate option"),
            };
        }
        Ok(options)
    }
}

fn valid_metrics_path(path: &str) -> bool {
    path.len() <= 128
        && path.starts_with('/')
        && path.len() > 1
        && !path.starts_with("/api/")
        && !matches!(path, "/livez" | "/readyz")
        && !path.contains("//")
        && path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-'))
}

fn policy_setting<T: serde::de::DeserializeOwned + Default>(
    read: &impl Fn(&str) -> Option<String>,
    variable: &'static str,
    reason: &'static str,
) -> Result<T, ConfigError> {
    let Some(value) = read(variable) else {
        return Ok(T::default());
    };
    T::deserialize(serde::de::value::StrDeserializer::<serde::de::value::Error>::new(&value))
        .map_err(|_| ConfigError { variable, reason })
}

fn numeric_setting(
    value: Option<String>,
    name: &'static str,
    default: u32,
) -> Result<u32, ConfigError> {
    match value {
        None => Ok(default),
        Some(value) => value
            .parse::<u32>()
            .ok()
            .filter(|value| *value > 0)
            .ok_or(ConfigError {
                variable: name,
                reason: "expected a positive integer",
            }),
    }
}

fn bounded_numeric_setting(
    value: Option<String>,
    variable: &'static str,
    default: u32,
    maximum: u32,
) -> Result<u32, ConfigError> {
    match value {
        None => Ok(default),
        Some(value) => value
            .parse::<u32>()
            .ok()
            .filter(|parsed| *parsed <= maximum)
            .ok_or(ConfigError {
                variable,
                reason: "expected an integer within the supported range",
            }),
    }
}

fn positive_bounded_numeric_setting(
    value: Option<String>,
    variable: &'static str,
    default: u32,
    maximum: u32,
) -> Result<u32, ConfigError> {
    let parsed = bounded_numeric_setting(value, variable, default, maximum)?;
    if parsed == 0 {
        return Err(ConfigError {
            variable,
            reason: "expected an integer within the supported range",
        });
    }
    Ok(parsed)
}

pub(crate) fn positive_env(name: &'static str, default: u32) -> Result<u32, &'static str> {
    let value = match env::var(name) {
        Ok(value) => Some(value),
        Err(env::VarError::NotPresent) => None,
        Err(_) => return Err(name),
    };
    numeric_setting(value, name, default).map_err(|_| name)
}

fn invalid_database_url() -> ConfigError {
    ConfigError {
        variable: "DATABASE_URL",
        reason: "expected a PostgreSQL URL with explicit host, port, user and database",
    }
}

struct DatabaseUrl {
    host: String,
    port: u16,
    user: String,
    password: String,
    name: String,
    application_name: String,
    ssl_mode: PgSslMode,
    certificates: Vec<(String, String)>,
}

fn parse_database_url(value: &str) -> Option<DatabaseUrl> {
    let url = Url::parse(value).ok()?;
    if !matches!(url.scheme(), "postgres" | "postgresql") || url.fragment().is_some() {
        return None;
    }
    let hostname = url
        .host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']');
    let port = url.port().filter(|&port| port > 0)?;
    let database_name = url.path().strip_prefix('/')?;
    if hostname.is_empty()
        || url.username().is_empty()
        || database_name.is_empty()
        || database_name.contains('/')
    {
        return None;
    }
    let decode = |field| {
        percent_decode_str(field)
            .decode_utf8()
            .ok()
            .filter(|field| !field.contains('\0'))
            .map(|field| field.into_owned())
    };

    let mut database = DatabaseUrl {
        host: hostname.into(),
        port,
        user: decode(url.username())?,
        password: decode(url.password().unwrap_or_default())?,
        name: decode(database_name)?,
        application_name: "mini_ai_platform".into(),
        ssl_mode: PgSslMode::Prefer,
        certificates: Vec::new(),
    };
    for (key, value) in url.query_pairs() {
        if value.is_empty() || value.contains('\0') {
            return None;
        }
        match key.as_ref() {
            "application_name" => database.application_name = value.into_owned(),
            "sslmode" => database.ssl_mode = value.parse().ok()?,
            "sslrootcert" | "sslcert" | "sslkey" => {
                database
                    .certificates
                    .push((key.into_owned(), value.into_owned()));
            }
            _ => return None,
        }
    }
    Some(database)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_parses_explicit_postgres_url() {
        let db =
            parse_database_url("postgres://a%40b:p%3Aq@[::1]:5437/a%20db?application_name=probe")
                .unwrap();
        assert_eq!(db.host, "::1");
        assert_eq!(db.port, 5437);
        assert_eq!(db.user, "a@b");
        assert_eq!(db.password, "p:q");
        assert_eq!(db.name, "a db");
        assert_eq!(db.application_name, "probe");
    }

    #[test]
    fn database_pool_settings_use_injected_values() {
        let config = AppConfig::load(|name| {
            Some(
                match name {
                    "DATABASE_URL" => "postgres://user@db.example:5432/demo",
                    "DB_SCHEMA" => "example",
                    "BIND_ADDR" => "127.0.0.1:0",
                    "DB_POOL_MAX_CONNECTIONS" => "3",
                    "DB_POOL_ACQUIRE_TIMEOUT_SECONDS" => "7",
                    "DB_POOL_IDLE_TIMEOUT_SECONDS" => "70",
                    "DB_POOL_MAX_LIFETIME_SECONDS" => "350",
                    _ => return None,
                }
                .into(),
            )
        })
        .unwrap();
        assert_eq!(config.pool.max_connections, 3);
        assert_eq!(config.pool.acquire_timeout.as_secs(), 7);
        assert_eq!(config.pool.idle_timeout.as_secs(), 70);
        assert_eq!(config.pool.max_lifetime.as_secs(), 350);
        assert!(numeric_setting(Some("0".into()), "DB_POOL_MAX_CONNECTIONS", 10).is_err());
    }

    #[test]
    fn metrics_settings_are_environment_configured_and_paths_are_safe() {
        let load = |enabled: &str, path: &str, series: &str| {
            AppConfig::load(|name| match name {
                "DATABASE_URL" => Some("postgres://user@db.example:5432/demo".into()),
                "DB_SCHEMA" => Some("example".into()),
                "BIND_ADDR" => Some("127.0.0.1:0".into()),
                "METRICS_ENABLED" => Some(enabled.into()),
                "METRICS_PATH" => Some(path.into()),
                "METRICS_MAX_GPU_SERIES" => Some(series.into()),
                _ => None,
            })
        };
        let config = load("false", "/internal/metrics", "12").unwrap();
        assert!(!config.metrics_enabled);
        assert_eq!(config.metrics_path, "/internal/metrics");
        assert_eq!(config.metrics_max_gpu_series, 12);
        assert!(load("yes", "/metrics", "12").is_err());
        assert!(load("true", "/api/v1/secret", "12").is_err());
        assert!(load("true", "/readyz", "12").is_err());
        assert!(load("true", "/bad?x=1", "12").is_err());
        assert!(load("true", "/metrics", "0").is_err());
        assert!(load("true", "/metrics", "4097").is_err());
    }

    #[test]
    fn readiness_database_timeout_is_bounded_and_injectable() {
        let load = |timeout: Option<&str>| {
            AppConfig::load(|name| match name {
                "DATABASE_URL" => Some("postgres://user@db.example:5432/demo".into()),
                "DB_SCHEMA" => Some("example".into()),
                "BIND_ADDR" => Some("127.0.0.1:0".into()),
                "HEALTH_DB_TIMEOUT_MS" => timeout.map(str::to_owned),
                _ => None,
            })
        };
        assert_eq!(load(None).unwrap().health_db_timeout_ms, 2_000);
        assert_eq!(load(Some("5000")).unwrap().health_db_timeout_ms, 5_000);
        assert!(load(Some("0")).is_err());
        assert!(load(Some("30001")).is_err());
    }

    #[test]
    fn config_rejects_dsn_that_would_use_driver_defaults() {
        for dsn in [
            "postgres://localhost:5432/app",
            "postgres://user@localhost/app",
            "postgres://user@:5432/app",
            "postgres://user@localhost:5432/",
        ] {
            assert!(parse_database_url(dsn).is_none(), "{dsn}");
        }
    }

    #[test]
    fn scheduler_concurrency_strategy_is_selected_from_environment() {
        let load = |strategy: Option<&str>| {
            AppConfig::load(|name| {
                Some(
                    match name {
                        "DATABASE_URL" => "postgres://user@db.example:5432/demo",
                        "DB_SCHEMA" => "example",
                        "BIND_ADDR" => "127.0.0.1:0",
                        "SCHEDULER_CONCURRENCY_STRATEGY" => return strategy.map(str::to_owned),
                        _ => return None,
                    }
                    .into(),
                )
            })
        };
        assert_eq!(
            load(None).unwrap().scheduler.concurrency,
            SchedulerConcurrencyStrategy::Node
        );
        assert_eq!(
            load(Some("global")).unwrap().scheduler.concurrency,
            SchedulerConcurrencyStrategy::Global
        );
        assert_eq!(
            load(Some("gpu")).unwrap().scheduler.concurrency,
            SchedulerConcurrencyStrategy::Gpu
        );
        assert_eq!(
            load(Some("unknown")).err().unwrap().to_string(),
            "SCHEDULER_CONCURRENCY_STRATEGY: expected global, node or gpu"
        );
    }

    #[test]
    fn priority_aging_settings_are_positive_environment_values() {
        let load = |interval: &str, maximum_wait: &str| {
            AppConfig::load(|name| match name {
                "DATABASE_URL" => Some("postgres://user@db.example:5432/demo".into()),
                "DB_SCHEMA" => Some("example".into()),
                "BIND_ADDR" => Some("127.0.0.1:0".into()),
                "SCHEDULER_PRIORITY_AGING_INTERVAL_MS" => Some(interval.into()),
                "SCHEDULER_MAX_BACKFILL_WAIT_MS" => Some(maximum_wait.into()),
                _ => None,
            })
        };
        let config = load("12000", "90000").unwrap();
        assert_eq!(config.scheduler.policy.priority_aging_interval_ms, 12_000);
        assert_eq!(config.scheduler.policy.max_backfill_wait_ms, 90_000);
        assert_eq!(
            load("0", "90000").err().unwrap().to_string(),
            "SCHEDULER_PRIORITY_AGING_INTERVAL_MS: expected a positive integer"
        );
        assert_eq!(
            load("12000", "0").err().unwrap().to_string(),
            "SCHEDULER_MAX_BACKFILL_WAIT_MS: expected a positive integer"
        );
    }

    #[test]
    fn node_failure_retry_budget_is_environment_configured_and_bounded() {
        let load = |retry_count: Option<&str>| {
            AppConfig::load(|name| match name {
                "DATABASE_URL" => Some("postgres://user@db.example:5432/demo".into()),
                "DB_SCHEMA" => Some("example".into()),
                "BIND_ADDR" => Some("127.0.0.1:0".into()),
                "SIM_NODE_FAILURE_RETRY_COUNT" => retry_count.map(str::to_owned),
                _ => None,
            })
        };
        assert_eq!(load(None).unwrap().scheduler.node_failure_retry_count, 1);
        assert_eq!(
            load(Some("0")).unwrap().scheduler.node_failure_retry_count,
            0
        );
        assert_eq!(
            load(Some("10")).unwrap().scheduler.node_failure_retry_count,
            10
        );
        assert_eq!(
            load(Some("11")).err().unwrap().to_string(),
            "SIM_NODE_FAILURE_RETRY_COUNT: expected an integer within the supported range"
        );
        assert!(load(Some("once")).is_err());
    }

    #[test]
    fn queue_eta_history_and_fallback_are_environment_configured_and_bounded() {
        let load = |minimum: &str, limit: &str, fallback: &str, contention: &str| {
            AppConfig::load(|name| match name {
                "DATABASE_URL" => Some("postgres://user@db.example:5432/demo".into()),
                "DB_SCHEMA" => Some("example".into()),
                "BIND_ADDR" => Some("127.0.0.1:0".into()),
                "QUEUE_ETA_MIN_HISTORY" => Some(minimum.into()),
                "QUEUE_ETA_HISTORY_LIMIT" => Some(limit.into()),
                "QUEUE_ETA_FALLBACK_RUNTIME_MS" => Some(fallback.into()),
                "QUEUE_ETA_CONTENTION_TTL_MS" => Some(contention.into()),
                _ => None,
            })
        };
        let config = load("5", "80", "45000", "12000").unwrap();
        assert_eq!(config.scheduler.queue_eta_min_history, 5);
        assert_eq!(config.scheduler.queue_eta_history_limit, 80);
        assert_eq!(config.scheduler.queue_eta_fallback_runtime_ms, 45_000);
        assert_eq!(config.scheduler.queue_eta_contention_ttl_ms, 12_000);
        assert!(load("0", "80", "45000", "5000").is_err());
        assert!(load("5", "501", "45000", "5000").is_err());
        assert!(load("5", "80", "0", "5000").is_err());
        assert!(load("5", "80", "45000", "300001").is_err());
    }
}
