use std::{env, fmt, net::SocketAddr};

use percent_encoding::percent_decode_str;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use url::Url;

use crate::store::valid_schema_name;

pub struct AppConfig {
    pub database_url: String,
    pub db_schema: String,
    pub bind_addr: SocketAddr,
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
        Self::load(|name| env::var(name).ok())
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
        Ok(Self {
            database_url,
            db_schema,
            bind_addr,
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
}
