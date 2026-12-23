# Health checks and Prometheus metrics

The API exposes unauthenticated health routes so Kubernetes and container health checks do not depend on browser authentication:

| Route | Meaning |
| --- | --- |
| `/livez` | The API process is serving requests. It does not depend on PostgreSQL. |
| `/readyz` | Startup completed and the primary PostgreSQL pool answered `SELECT 1`. |
| `/metrics` | Prometheus text exposition format, unless disabled. |

Configure the API with `METRICS_ENABLED` (`true` by default), `METRICS_PATH` (`/metrics`), `METRICS_MAX_GPU_SERIES` (256, range 1–4096), and `HEALTH_DB_TIMEOUT_MS` (2,000 ms, range 1–30,000). The metrics path accepts only a safe absolute route and cannot shadow health or API routes. Disabling metrics removes only the scrape route; health routes remain available.

The API exports:

- `mini_ai_process_up`, `mini_ai_database_up`, and `mini_ai_ready`;
- `mini_ai_task_queue_depth` and `mini_ai_tasks_running` by configured cluster;
- `mini_ai_gpu_capacity` and `mini_ai_gpu_allocated` by configured cluster, resource name, and GPU model;
- `mini_ai_queue_wait_seconds` (time from the latest queue entry to run start for simulated tasks);
- `mini_ai_http_requests_total` and `mini_ai_http_request_duration_seconds` with bounded route, method, and status-class labels;
- `mini_ai_task_submission_conflicts_total` for HTTP 409 submissions;
- `mini_ai_reconciliation_backlog` and `mini_ai_reconciliation_oldest_age_seconds` for Kubernetes outbox work;
- `mini_ai_metrics_collection_success` to distinguish an empty snapshot from a failed collection.

Task IDs, owner IDs, task names, raw paths, tokens, and YAML contents never become metric labels. Clusters are filtered against the configured cluster catalog. GPU series are capped by `METRICS_MAX_GPU_SERIES`; capacity beyond the cap is aggregated under `cluster="other",resource="other",model="other"`.

For Kubernetes clusters, capacity comes from Node allocatable resources and allocations come from platform managed Pods that have a node assignment. GPU requests are matched to the Node's reported resource/model; Pending Pods without a node and terminal Pods do not count as allocated. If one node reports multiple models under the same resource name, its allocation uses `model="unspecified"` because Kubernetes does not identify which model satisfied that request. Simulated clusters report their exact resource/model inventory.

The controller runs separately and exposes its own metrics listener. Configure `CONTROLLER_METRICS_BIND_ADDR` (default `0.0.0.0:9090`) and `CONTROLLER_METRICS_PATH` (default `/metrics`). It exports `mini_ai_controller_ready`, `mini_ai_controller_reconcile_errors_total`, and `mini_ai_controller_watch_errors_total`. Scrape that endpoint separately from the API so each controller replica's counters remain attributable to its process.

Example Prometheus jobs for a Kubernetes deployment:

```yaml
scrape_configs:
  - job_name: mini-ai-platform-api
    metrics_path: /metrics # Set this to METRICS_PATH when customized.
    static_configs:
      - targets: [api.mini-ai-platform.svc.cluster.local:8080]
  - job_name: mini-ai-platform-controller
    metrics_path: /metrics # Set this to CONTROLLER_METRICS_PATH when customized.
    static_configs:
      - targets: [mini-ai-platform-controller-metrics.mini-ai-platform.svc.cluster.local:9090]
```

The API Deployment uses `/livez` for startup and liveness and `/readyz` for readiness. Compose uses `/readyz` for the API health check and keeps PostgreSQL's own `pg_isready` probe. Example environment values are in [compose.env.example](../../deployment/docker/compose.env.example), and Kubernetes values are in [configmap.yaml](../../deployment/kubernetes/configmap.yaml).
