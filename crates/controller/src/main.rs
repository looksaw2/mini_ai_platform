use std::{
    env,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::{Router, extract::State, http::StatusCode, routing::get};
use futures_util::StreamExt;
use k8s_openapi::api::{apps::v1::Deployment, batch::v1::Job};
use kube::{
    Api, Client,
    runtime::{Controller, controller::Action, watcher},
};

use platform_controller::{GpuWorkload, kube_api::KubernetesApi, reconcile::reconcile_workload};

struct Context {
    client: Client,
    namespace: String,
    resync: Duration,
    retry: Duration,
    metrics: Arc<ControllerMetrics>,
}

#[derive(Default)]
struct ControllerMetrics {
    ready: AtomicBool,
    reconcile_errors: AtomicU64,
    watch_errors: AtomicU64,
}

impl ControllerMetrics {
    fn render(&self) -> String {
        format!(
            "# HELP mini_ai_controller_ready Controller startup readiness.\n# TYPE mini_ai_controller_ready gauge\nmini_ai_controller_ready {}\n# HELP mini_ai_controller_reconcile_errors_total GpuWorkload reconcile failures.\n# TYPE mini_ai_controller_reconcile_errors_total counter\nmini_ai_controller_reconcile_errors_total {}\n# HELP mini_ai_controller_watch_errors_total Kubernetes watcher stream failures.\n# TYPE mini_ai_controller_watch_errors_total counter\nmini_ai_controller_watch_errors_total {}\n",
            u8::from(self.ready.load(Ordering::Acquire)),
            self.reconcile_errors.load(Ordering::Relaxed),
            self.watch_errors.load(Ordering::Relaxed),
        )
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let namespace = env::var("POD_NAMESPACE")
        .or_else(|_| env::var("CONTROLLER_NAMESPACE"))
        .map_err(|_| "POD_NAMESPACE or CONTROLLER_NAMESPACE must be set")?;
    let resync = positive_seconds("CONTROLLER_RESYNC_SECONDS", 300)?;
    let retry = positive_seconds("CONTROLLER_RETRY_SECONDS", 5)?;
    let metrics_address = env::var("CONTROLLER_METRICS_BIND_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:9090".into())
        .parse::<SocketAddr>()
        .map_err(|_| "CONTROLLER_METRICS_BIND_ADDR must be an IP address and port")?;
    let metrics_path = env::var("CONTROLLER_METRICS_PATH").unwrap_or_else(|_| "/metrics".into());
    if !valid_metrics_path(&metrics_path) {
        return Err("CONTROLLER_METRICS_PATH must be a safe absolute path".into());
    }
    let client = Client::try_default().await?;
    let metrics = Arc::new(ControllerMetrics::default());
    let context = Arc::new(Context {
        client: client.clone(),
        namespace: namespace.clone(),
        resync: Duration::from_secs(resync),
        retry: Duration::from_secs(retry),
        metrics: metrics.clone(),
    });
    let workloads: Api<GpuWorkload> = Api::namespaced(client.clone(), &namespace);
    let jobs: Api<Job> = Api::namespaced(client.clone(), &namespace);
    let deployments: Api<Deployment> = Api::namespaced(client, &namespace);
    let listener = tokio::net::TcpListener::bind(metrics_address).await?;
    tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, metrics_router(metrics, metrics_path)).await {
            eprintln!("controller metrics server stopped: {error}");
        }
    });
    workloads.list(&Default::default()).await?;
    context.metrics.ready.store(true, Ordering::Release);
    let stream_metrics = context.metrics.clone();
    Controller::new(workloads, watcher::Config::default())
        .owns(jobs, watcher::Config::default())
        .owns(deployments, watcher::Config::default())
        .run(reconcile, error_policy, context)
        .for_each(|result| {
            let stream_metrics = stream_metrics.clone();
            async move {
                if let Err(error) = result {
                    eprintln!("controller watch/reconcile stream error: {error}");
                    record_watch_error(&stream_metrics);
                }
            }
        })
        .await;
    Ok(())
}

async fn reconcile(
    workload: Arc<GpuWorkload>,
    context: Arc<Context>,
) -> Result<Action, platform_controller::ReconcileError> {
    let api = KubernetesApi::new(context.client.clone(), context.namespace.clone());
    reconcile_workload(&api, &workload).await?;
    Ok(Action::requeue(context.resync))
}

fn error_policy(
    _: Arc<GpuWorkload>,
    error: &platform_controller::ReconcileError,
    context: Arc<Context>,
) -> Action {
    eprintln!("GpuWorkload reconcile failed: {error}");
    record_reconcile_error(&context.metrics);
    Action::requeue(context.retry)
}

fn record_reconcile_error(metrics: &ControllerMetrics) {
    metrics.reconcile_errors.fetch_add(1, Ordering::Relaxed);
}

fn record_watch_error(metrics: &ControllerMetrics) {
    metrics.watch_errors.fetch_add(1, Ordering::Relaxed);
}

fn metrics_router(metrics: Arc<ControllerMetrics>, metrics_path: String) -> Router {
    Router::new()
        .route("/livez", get(controller_livez))
        .route("/readyz", get(controller_readyz))
        .route(&metrics_path, get(controller_metrics))
        .with_state(metrics)
}

async fn controller_livez() -> StatusCode {
    StatusCode::OK
}

async fn controller_readyz(State(metrics): State<Arc<ControllerMetrics>>) -> StatusCode {
    if metrics.ready.load(Ordering::Acquire) {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

async fn controller_metrics(State(metrics): State<Arc<ControllerMetrics>>) -> String {
    metrics.render()
}

fn valid_metrics_path(path: &str) -> bool {
    path.len() <= 128
        && path.starts_with('/')
        && path.len() > 1
        && !matches!(path, "/livez" | "/readyz")
        && !path.contains("//")
        && path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-'))
}

fn positive_seconds(name: &str, default: u64) -> Result<u64, String> {
    match env::var(name) {
        Ok(value) => value
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0)
            .ok_or_else(|| format!("{name} must be a positive number")),
        Err(env::VarError::NotPresent) => Ok(default),
        Err(_) => Err(format!("{name} could not be read")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_metrics_have_fixed_low_cardinality_families() {
        let metrics = ControllerMetrics::default();
        metrics.ready.store(true, Ordering::Release);
        for _ in 0..3 {
            record_reconcile_error(&metrics);
        }
        for _ in 0..2 {
            record_watch_error(&metrics);
        }
        let output = metrics.render();
        assert!(output.contains("mini_ai_controller_ready 1"));
        assert!(output.contains("mini_ai_controller_reconcile_errors_total 3"));
        assert!(output.contains("mini_ai_controller_watch_errors_total 2"));
        assert!(!output.contains("task_id"));
        assert!(valid_metrics_path("/internal/metrics"));
        assert!(!valid_metrics_path("/readyz"));
        assert!(!valid_metrics_path("/metrics?raw=1"));
    }

    #[tokio::test]
    async fn controller_liveness_is_independent_of_startup_readiness() {
        let metrics = Arc::new(ControllerMetrics::default());
        assert_eq!(controller_livez().await, StatusCode::OK);
        assert_eq!(
            controller_readyz(State(metrics.clone())).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        metrics.ready.store(true, Ordering::Release);
        assert_eq!(
            controller_readyz(State(metrics.clone())).await,
            StatusCode::OK
        );
        let body = controller_metrics(State(metrics)).await;
        assert!(body.contains("mini_ai_controller_ready 1"));
    }

    #[tokio::test]
    async fn controller_scrape_router_serves_health_and_configured_metrics_path() {
        use axum::{body::to_bytes, http::Request};
        use tower::ServiceExt;

        let metrics = Arc::new(ControllerMetrics::default());
        let app = metrics_router(metrics.clone(), "/internal/metrics".into());
        let live = app
            .clone()
            .oneshot(
                Request::get("/livez")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(live.status(), StatusCode::OK);
        let metrics_response = app
            .oneshot(
                Request::get("/internal/metrics")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(metrics_response.status(), StatusCode::OK);
        let body = to_bytes(metrics_response.into_body(), 4096).await.unwrap();
        assert!(
            String::from_utf8(body.to_vec())
                .unwrap()
                .contains("mini_ai_controller_reconcile_errors_total 0")
        );
    }
}
