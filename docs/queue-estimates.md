# Queue start estimates

Every simulated task that remains queued receives a reason code, a point estimate of time until it can start, and a confidence level. The API and CLI expose these fields; the Web task list translates reason codes and describes when a configured fallback was used.

| Reason | Meaning |
| --- | --- |
| `NO_SINGLE_NODE_FIT` | No available node has one matching accelerator pool large enough for the request. GPUs are never combined across nodes or models. |
| `RESOURCE_OR_MODEL_UNAVAILABLE` | No available node advertises the requested resource and model. |
| `NODE_CONSTRAINT_MISMATCH` | The inventory exists, but no available node satisfies the memory or label selectors. |
| `QUEUE_POLICY_BLOCKED` | Capacity exists on one node, but current occupancy or the configured FIFO/backfill/priority policy prevents placement. |
| `TRANSIENT_CONTENTION` | A placement candidate was skipped after a concurrent node or GPU lock conflict. |

The estimator replays the configured scheduler policy over current per-node accelerator pools. It releases running tasks at their predicted completion time, applies the queue policy again, and predicts durations for newly replayed tasks. It uses the configured timed executor duration first, then a task's submitted `runtime_estimate_ms`, then the median of recent completed tasks in the exact resource/model/GPU-count bucket. When fewer than `QUEUE_ETA_MIN_HISTORY` samples exist it uses `QUEUE_ETA_FALLBACK_RUNTIME_MS` and marks the estimate `LOW`; it also reports `fallback_runtime_used: true`. `QUEUE_ETA_HISTORY_LIMIT` caps the recent completed-task sample window.

These settings are read from the environment. Values are bounded during startup: minimum history 1–100, history limit 1–500, fallback runtime 1–2,147,483,647 ms, and contention marker lifetime 1–300,000 ms (`QUEUE_ETA_CONTENTION_TTL_MS`). Example defaults are in `.env.example`, `deployment/docker/compose.env.example`, and the Kubernetes ConfigMap.

All times are relative point estimates, not deadlines. A missing estimate means that no finite release was visible in the current snapshot or that the request cannot fit the available inventory. Forecasts are recalculated from PostgreSQL state on each snapshot; replicas do not rely on local in-memory caches. The estimate can move as tasks finish, nodes change, or the queue policy changes.

Run estimator tests with:

```sh
cargo test -p platform-scheduler --test queue_estimates
```

The saved workload in `tests/fixtures/queue_eta_trace.json` is replayed by `crates/server/tests/queue_eta_trace.rs`. It checks the HIGH-confidence timed forecast against observed API scheduling time within the configured reconcile interval and records the observed absolute error in test output.
