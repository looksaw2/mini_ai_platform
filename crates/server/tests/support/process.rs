use std::{net::SocketAddr, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::timeout,
};

pub struct ApiProcess {
    pub base_url: String,
    pub child: Child,
    _directory: tempfile::TempDir,
}

impl ApiProcess {
    #[allow(dead_code)] // Some test binaries only launch explicit policy combinations.
    pub async fn launch(database_url: &str, schema: &str) -> Self {
        Self::launch_configured(
            database_url,
            schema,
            &[("SCHEDULER_CONCURRENCY_STRATEGY", "global")],
        )
        .await
    }

    pub async fn launch_configured(
        database_url: &str,
        schema: &str,
        settings: &[(&str, &str)],
    ) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let mut bind: SocketAddr = std::env::var("TEST_BIND_ADDR")
            .expect("set TEST_BIND_ADDR")
            .parse()
            .expect("test listener address");
        bind.set_port(0);
        let mut child = Command::new(env!("CARGO_BIN_EXE_mini_ai_platform"))
            .current_dir(directory.path())
            .env_clear()
            .env("DATABASE_URL", database_url)
            .env("MINI_AI_DISABLE_DOTENV", "1")
            .env("DB_SCHEMA", schema)
            .env(
                "SIM_CLUSTERS_JSON",
                crate::common::simulation_fixture(schema),
            )
            .env("SIM_LEGACY_CLUSTER_ID", "simulation")
            .env("BIND_ADDR", bind.to_string())
            .envs(settings.iter().copied())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("start independent API process");
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let line = timeout(Duration::from_secs(10), lines.next_line())
            .await
            .expect("API readiness timeout")
            .expect("read API readiness")
            .expect("API process exited");
        let address: SocketAddr = line
            .strip_prefix("LISTENING ")
            .expect("readiness signal")
            .parse()
            .expect("API socket address");
        Self {
            base_url: format!("http://{address}/api/v1"),
            child,
            _directory: directory,
        }
    }
}
