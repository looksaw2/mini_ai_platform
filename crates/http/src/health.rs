use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

use async_trait::async_trait;
use axum::{
    body::Body,
    extract::State,
    http::{Request, Response, StatusCode, header},
    middleware::Next,
};
use platform_application::metrics::{PlatformMetricsSnapshot, QUEUE_WAIT_BUCKETS_MS};

use crate::ConsoleState;

const HTTP_DURATION_BUCKETS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

#[async_trait]
pub trait ReadinessProbe: Send + Sync {
    async fn database_ready(&self) -> bool;
}

#[async_trait]
pub trait MetricsSource: Send + Sync {
    async fn snapshot(&self) -> Result<PlatformMetricsSnapshot, ()>;
}

#[derive(Clone)]
pub struct HealthConfig {
    pub startup_ready: Arc<AtomicBool>,
    pub probe: Arc<dyn ReadinessProbe>,
    pub source: Arc<dyn MetricsSource>,
    pub metrics_enabled: bool,
    pub metrics_path: String,
    pub max_gpu_series: usize,
}

impl HealthConfig {
    pub fn new(
        probe: Arc<dyn ReadinessProbe>,
        source: Arc<dyn MetricsSource>,
        metrics_enabled: bool,
        metrics_path: String,
        max_gpu_series: usize,
    ) -> Self {
        Self {
            startup_ready: Arc::new(AtomicBool::new(true)),
            probe,
            source,
            metrics_enabled,
            metrics_path,
            max_gpu_series,
        }
    }
}

#[derive(Default)]
pub(crate) struct HttpMetrics {
    requests: Mutex<BTreeMap<(&'static str, &'static str, &'static str), u64>>,
    durations: Mutex<BTreeMap<&'static str, Histogram>>,
    submission_conflicts: AtomicU64,
}

#[derive(Default)]
struct Histogram {
    buckets: [u64; HTTP_DURATION_BUCKETS.len()],
    count: u64,
    sum_seconds: f64,
}

impl HttpMetrics {
    fn record(
        &self,
        route: &'static str,
        method: &'static str,
        status: &'static str,
        status_code: u16,
        elapsed_seconds: f64,
    ) {
        *self
            .requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry((route, method, status))
            .or_default() += 1;
        let mut durations = self
            .durations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let histogram = durations.entry(route).or_default();
        histogram.count += 1;
        histogram.sum_seconds += elapsed_seconds;
        for (index, bound) in HTTP_DURATION_BUCKETS.iter().enumerate() {
            if elapsed_seconds <= *bound {
                histogram.buckets[index] += 1;
            }
        }
        if route == "task_collection" && method == "POST" && status_code == 409 {
            self.submission_conflicts.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn render(&self, output: &mut String) {
        output.push_str("# HELP mini_ai_http_requests_total HTTP requests handled by route, method and status class.\n# TYPE mini_ai_http_requests_total counter\n");
        for ((route, method, status), count) in self
            .requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
        {
            output.push_str(&format!(
                "mini_ai_http_requests_total{{route=\"{route}\",method=\"{method}\",status_class=\"{status}\"}} {count}\n"
            ));
        }
        output.push_str("# HELP mini_ai_http_request_duration_seconds HTTP request duration.\n# TYPE mini_ai_http_request_duration_seconds histogram\n");
        for (route, histogram) in self
            .durations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
        {
            for (index, bound) in HTTP_DURATION_BUCKETS.iter().enumerate() {
                output.push_str(&format!(
                    "mini_ai_http_request_duration_seconds_bucket{{route=\"{route}\",le=\"{bound}\"}} {}\n",
                    histogram.buckets[index]
                ));
            }
            output.push_str(&format!(
                "mini_ai_http_request_duration_seconds_bucket{{route=\"{route}\",le=\"+Inf\"}} {}\nmini_ai_http_request_duration_seconds_sum{{route=\"{route}\"}} {}\nmini_ai_http_request_duration_seconds_count{{route=\"{route}\"}} {}\n",
                histogram.count, histogram.sum_seconds, histogram.count
            ));
        }
        output.push_str("# HELP mini_ai_task_submission_conflicts_total Conflicting task submissions.\n# TYPE mini_ai_task_submission_conflicts_total counter\n");
        output.push_str(&format!(
            "mini_ai_task_submission_conflicts_total {}\n",
            self.submission_conflicts.load(Ordering::Relaxed)
        ));
    }
}

pub(super) async fn livez() -> StatusCode {
    StatusCode::OK
}

pub(super) async fn readyz(State(state): State<ConsoleState>) -> (StatusCode, &'static str) {
    if !state.health.startup_ready.load(Ordering::Acquire)
        || !state.health.probe.database_ready().await
    {
        (StatusCode::SERVICE_UNAVAILABLE, "not ready\n")
    } else {
        (StatusCode::OK, "ready\n")
    }
}

pub(super) async fn metrics(State(state): State<ConsoleState>) -> Response<Body> {
    let database_up = state.health.probe.database_ready().await;
    let ready = state.health.startup_ready.load(Ordering::Acquire) && database_up;
    let snapshot = state.health.source.snapshot().await;
    let mut body = String::new();
    body.push_str("# HELP mini_ai_process_up Process is running.\n# TYPE mini_ai_process_up gauge\nmini_ai_process_up 1\n");
    body.push_str("# HELP mini_ai_database_up The primary PostgreSQL pool can execute a query.\n# TYPE mini_ai_database_up gauge\n");
    body.push_str(if database_up {
        "mini_ai_database_up 1\n"
    } else {
        "mini_ai_database_up 0\n"
    });
    body.push_str("# HELP mini_ai_ready Startup and primary database readiness.\n# TYPE mini_ai_ready gauge\n");
    body.push_str(if ready {
        "mini_ai_ready 1\n"
    } else {
        "mini_ai_ready 0\n"
    });
    match snapshot {
        Ok(snapshot) => {
            body.push_str("# HELP mini_ai_metrics_collection_success Whether platform metric collection succeeded.\n# TYPE mini_ai_metrics_collection_success gauge\nmini_ai_metrics_collection_success 1\n");
            let allowed_clusters = state
                .catalog
                .iter()
                .map(|cluster| cluster.id.as_str())
                .collect::<BTreeSet<_>>();
            render_platform_metrics(
                &mut body,
                &snapshot,
                &allowed_clusters,
                state.health.max_gpu_series,
            );
        }
        Err(()) => body.push_str("# HELP mini_ai_metrics_collection_success Whether platform metric collection succeeded.\n# TYPE mini_ai_metrics_collection_success gauge\nmini_ai_metrics_collection_success 0\n"),
    }
    state.http_metrics.render(&mut body);
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )
        .body(Body::from(body))
        .expect("static metrics response headers are valid")
}

fn render_platform_metrics(
    output: &mut String,
    snapshot: &PlatformMetricsSnapshot,
    allowed_clusters: &BTreeSet<&str>,
    max_gpu_series: usize,
) {
    output.push_str("# HELP mini_ai_task_queue_depth Tasks waiting for resources.\n# TYPE mini_ai_task_queue_depth gauge\n");
    output.push_str("# HELP mini_ai_tasks_running Tasks currently observed as running.\n# TYPE mini_ai_tasks_running gauge\n");
    output.push_str("# HELP mini_ai_gpu_capacity Configured allocatable GPU capacity.\n# TYPE mini_ai_gpu_capacity gauge\n");
    output.push_str("# HELP mini_ai_gpu_allocated GPU units requested by node-bound nonterminal platform Pods.\n# TYPE mini_ai_gpu_allocated gauge\n");
    output.push_str("# HELP mini_ai_reconciliation_backlog Pending or leased Kubernetes outbox records.\n# TYPE mini_ai_reconciliation_backlog gauge\n");
    output.push_str("# HELP mini_ai_reconciliation_oldest_age_seconds Age of the oldest pending or leased Kubernetes outbox record.\n# TYPE mini_ai_reconciliation_oldest_age_seconds gauge\n");
    output.push_str("# HELP mini_ai_queue_wait_seconds Time from task creation to first run.\n# TYPE mini_ai_queue_wait_seconds histogram\n");
    let mut gpu_series = 0usize;
    let mut overflow_capacity = 0u64;
    let mut overflow_allocated = 0u64;
    for cluster in &snapshot.clusters {
        if !allowed_clusters.contains(cluster.cluster_id.as_str()) {
            continue;
        }
        let cluster_label = safe_label(&cluster.cluster_id);
        output.push_str(&format!(
            "mini_ai_task_queue_depth{{cluster=\"{cluster_label}\"}} {}\nmini_ai_tasks_running{{cluster=\"{cluster_label}\"}} {}\nmini_ai_reconciliation_backlog{{cluster=\"{cluster_label}\"}} {}\nmini_ai_reconciliation_oldest_age_seconds{{cluster=\"{cluster_label}\"}} {}\n",
            cluster.queued_tasks,
            cluster.running_tasks,
            cluster.reconciliation_backlog,
            cluster.reconciliation_oldest_age_seconds
        ));
        for (index, bound_ms) in QUEUE_WAIT_BUCKETS_MS.iter().enumerate() {
            output.push_str(&format!(
                "mini_ai_queue_wait_seconds_bucket{{cluster=\"{cluster_label}\",le=\"{}\"}} {}\n",
                *bound_ms as f64 / 1000.0,
                cluster.queue_wait.buckets[index]
            ));
        }
        output.push_str(&format!(
            "mini_ai_queue_wait_seconds_bucket{{cluster=\"{cluster_label}\",le=\"+Inf\"}} {}\nmini_ai_queue_wait_seconds_sum{{cluster=\"{cluster_label}\"}} {}\nmini_ai_queue_wait_seconds_count{{cluster=\"{cluster_label}\"}} {}\n",
            cluster.queue_wait.count,
            cluster.queue_wait.sum_ms as f64 / 1000.0,
            cluster.queue_wait.count
        ));
        for gpu in &cluster.gpu {
            let capacity = gpu.capacity;
            let allocated = gpu.allocated;
            if gpu_series >= max_gpu_series {
                overflow_capacity = overflow_capacity.saturating_add(capacity);
                overflow_allocated = overflow_allocated.saturating_add(allocated);
                continue;
            }
            gpu_series += 1;
            let resource = safe_label(&gpu.resource_name);
            let model = safe_label(&gpu.model);
            output.push_str(&format!(
                "mini_ai_gpu_capacity{{cluster=\"{cluster_label}\",resource=\"{resource}\",model=\"{model}\"}} {capacity}\nmini_ai_gpu_allocated{{cluster=\"{cluster_label}\",resource=\"{resource}\",model=\"{model}\"}} {allocated}\n"
            ));
        }
    }
    if overflow_capacity != 0 || overflow_allocated != 0 {
        output.push_str(&format!(
            "mini_ai_gpu_capacity{{cluster=\"other\",resource=\"other\",model=\"other\"}} {overflow_capacity}\nmini_ai_gpu_allocated{{cluster=\"other\",resource=\"other\",model=\"other\"}} {overflow_allocated}\n"
        ));
    }
}

pub(super) async fn track_requests(
    State(state): State<ConsoleState>,
    request: Request<Body>,
    next: Next,
) -> Response<Body> {
    let route = route_label(request.uri().path(), &state.health.metrics_path);
    let method = method_label(request.method().as_str());
    let start = Instant::now();
    let response = next.run(request).await;
    state.http_metrics.record(
        route,
        method,
        status_label(response.status().as_u16()),
        response.status().as_u16(),
        start.elapsed().as_secs_f64(),
    );
    response
}

fn route_label(path: &str, metrics_path: &str) -> &'static str {
    if path == "/livez" || path == "/readyz" || path == metrics_path {
        "health"
    } else if path == "/api/v1/clusters" || path == "/api/v1/auth/session" {
        "catalog_or_session"
    } else if path.ends_with("/overview") {
        "overview"
    } else if path.ends_with("/tasks") {
        "task_collection"
    } else if path.contains("/tasks/") {
        "task_item"
    } else if path.starts_with("/api/v1/clusters/") {
        "cluster_api"
    } else {
        "other"
    }
}

fn method_label(method: &str) -> &'static str {
    match method {
        "GET" => "GET",
        "POST" => "POST",
        "PUT" => "PUT",
        "PATCH" => "PATCH",
        "DELETE" => "DELETE",
        _ => "OTHER",
    }
}

fn status_label(status: u16) -> &'static str {
    match status {
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        _ => "5xx",
    }
}

fn safe_label(value: &str) -> String {
    if value.chars().count() > 128 {
        return "other".into();
    }
    value
        .chars()
        .map(|character| match character {
            '\\' => "\\\\".to_owned(),
            '"' => "\\\"".to_owned(),
            '\n' => "\\n".to_owned(),
            '\r' => "_".to_owned(),
            character if character.is_control() => "_".to_owned(),
            character => character.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use platform_application::metrics::{ClusterMetrics, GpuUsageMetric};

    #[test]
    fn prometheus_labels_are_escaped_and_overlong_values_are_bounded() {
        assert_eq!(safe_label("a\"b\\c\nd\re"), "a\\\"b\\\\c\\nd_e");
        assert_eq!(safe_label(&"x".repeat(129)), "other");
    }

    #[test]
    fn route_and_method_labels_are_allowlisted_and_status_is_bounded() {
        assert_eq!(
            route_label("/api/v1/clusters/id/tasks/secret-id/cancel", "/metrics"),
            "task_item"
        );
        assert_eq!(method_label("TRACE"), "OTHER");
        assert_eq!(status_label(418), "4xx");
    }

    #[test]
    fn submission_conflicts_count_only_http_409() {
        let metrics = HttpMetrics::default();
        metrics.record("task_collection", "POST", "4xx", 400, 0.01);
        metrics.record("task_collection", "POST", "4xx", 409, 0.01);
        metrics.record("task_collection", "POST", "5xx", 500, 0.01);
        let mut output = String::new();
        metrics.render(&mut output);
        assert!(output.contains("mini_ai_task_submission_conflicts_total 1"));
    }

    #[test]
    fn platform_metrics_filter_unknown_clusters_and_cap_gpu_series() {
        let snapshot = PlatformMetricsSnapshot {
            clusters: vec![
                ClusterMetrics {
                    cluster_id: "known".into(),
                    queued_tasks: 2,
                    running_tasks: 1,
                    gpu: vec![
                        GpuUsageMetric {
                            resource_name: "nvidia.com/gpu".into(),
                            model: "A100".into(),
                            capacity: 8,
                            allocated: 3,
                        },
                        GpuUsageMetric {
                            resource_name: "vendor.test/accelerator".into(),
                            model: "B200".into(),
                            capacity: 4,
                            allocated: 2,
                        },
                    ],
                    ..ClusterMetrics::default()
                },
                ClusterMetrics {
                    cluster_id: "unconfigured-user-cluster".into(),
                    queued_tasks: 99,
                    ..ClusterMetrics::default()
                },
            ],
        };
        let allowed_clusters = BTreeSet::from(["known"]);
        let mut output = String::new();
        render_platform_metrics(&mut output, &snapshot, &allowed_clusters, 1);
        assert!(output.contains("mini_ai_task_queue_depth{cluster=\"known\"} 2"));
        assert!(!output.contains("unconfigured-user-cluster"));
        assert!(output.contains("cluster=\"other\",resource=\"other\",model=\"other\"} 4"));
        assert!(!output.contains("vendor.test/accelerator"));
    }
}
