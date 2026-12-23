# Open Challenges Completion Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 完成题目开放挑战 A–D 的 19 项，并为每项提供自动化或可复现集群验收证据；既有完整项保留并复验，当前部分项和未实现项补到下述验收线。

**Architecture:** PostgreSQL remains the durable source of truth for simulated tasks, GPU slots, and real-cluster submission intents. A transactional outbox and idempotent reconciler bridge PostgreSQL with a per-cluster `GpuWorkload` Kubernetes custom resource; a stateless controller reconciles that resource to native Job or Deployment objects. The scheduler gains priority aging and typed accelerator constraints, while the Web/CLI expose queue diagnostics and task queries over stable APIs.

**Tech Stack:** Rust workspace (Axum, SQLx, kube-rs), PostgreSQL migrations, Kubernetes CRD/controller, React/TypeScript, CLI, Docker Compose, kind, Chaos Mesh, Playwright.

**Spec:** `docs/mini-ai-platform-plan-v0.2.md` plus the 19 optional challenge bullets supplied by the user and enumerated in this plan's coverage table.

## Global Constraints

- Preserve existing module IDs M0–M10; new work uses M11–M19 and existing A–E requirement IDs where a direct mapping exists.
- Every behavior change starts with a failing focused test; a module PR must pass its focused tests before review.
- Every PR is a separate `codex/implement/mNN` branch, states its upstream dependency SHA and module IDs, and remains unmerged until the user manually approves that exact PR revision.
- API instances remain stateless. Shared mutable work state belongs in PostgreSQL or Kubernetes; no in-process lock or task cache is authoritative.
- Every adjustable scheduler, estimator, health, or controller setting is read from environment variables. Keep secrets in environment-backed secrets, never source control or browser responses.
- Preserve the current simulated single-node GPU allocation invariant. A simulated task never mixes GPU models or spans nodes.
- Real-cluster GPU ownership is determined by Kubernetes. Do not report a released allocation or successful cancellation until observed Kubernetes state proves it.
- Keep existing Web, CLI, Docker, Kubernetes, and CI behavior compatible unless an API version and migration are explicitly reviewed.
- A runtime estimate is a prediction with a confidence label, not a completion guarantee. Always display the basis or low-confidence fallback.

## Review Focus

- API process exits after PostgreSQL commits an outbox item but before Kubernetes accepts it: replay must create one stable CR and one workload.
- Two API/controller replicas reconcile the same task concurrently: only one desired resource and one state transition may win.
- A Kubernetes delete response is lost or a node becomes NotReady: retain an uncertain state until UID and Pod observations prove cleanup or recovery.
- Priority aging, queue policy, resource constraints, and row-lock contention interact: no task is silently skipped forever or allocated to an ineligible node.
- Malformed, oversized, or adversarial node/task YAML and high-cardinality labels cannot bypass validation, overload SQL/API, or leak credentials/metrics.

---

## Coverage ledger

| User challenge | Owning module | Completion evidence |
|---|---|---|
| A1 concurrent submissions cannot overallocate | M0 baseline, M12 regression, M19 | Multi-process PostgreSQL race tests prove capacity and slot ownership invariants. |
| A2 multiple replicas cannot schedule a task twice | M13–M14 | Two API and two controller replicas race the same intent; SQL and Kubernetes each contain one logical task/workload. |
| A3 restart restores task and GPU state | M13–M15 | Kill API/reconciler/controller at each commit boundary and restart; compare API, DB, CRD, Job/Deployment, and slot state. |
| A4 task state and allocation remain consistent | M13–M14 | Simulation is transactionally atomic; real K8s converges through idempotent outbox/controller reconciliation with explicit uncertain states. |
| B1 task priority | M11 | API, Web, CLI, DB, and queue tests for bounded priority and stable tie-breaking. |
| B2 starvation prevention | M11 | Aging tests prove old eligible tasks overtake newer arrivals; long-run traces report bounded wait under stated load assumptions. |
| B3 fragmentation-aware placement | M12 | Heterogeneous single-node fixtures compare fit policies and verify no cross-node allocation. |
| B4 GPU models and node constraints | M12 | Model/resource/label selectors match only eligible nodes in simulator; real YAML constraints are preserved and observed in kind. |
| B5 algorithm comparison | M12, M19 | Repeatable seeded traces compare placement, utilization, queue wait, fairness, and throughput for every policy. |
| C1 Docker packaging | M19 | Build both images and launch the clean Compose stack; Web, API, DB, and health checks pass. |
| C2 Kubernetes deployment | M14, M19 | Apply CRD/controller/API/Web manifests to clean kind and complete Web/CLI workload flow. |
| C3 Kubernetes Controller | M14 | Controller unit tests and kind acceptance prove reconcile, idempotency, status, deletion, and restart behavior. |
| C4 node-failure recovery | M15 | Simulated-node failure tests plus kind worker NotReady/replacement scenario prove no duplicate GPU ownership and correct recovery. |
| C5 metrics or health checks | M18 | Probe and metrics endpoint tests plus Prometheus-format scrape and bounded labels. |
| D1 queue reasons and wait estimate | M16 | API/UI/CLI show a typed reason, ETA, and confidence for every queued task; deterministic traces verify estimator behavior. |
| D2 GPU cluster visualization | Existing M10, M19 regression | Location-configured, unmapped, heterogeneous, and failed nodes are represented correctly on the globe. |
| D3 task filtering, sorting, details | M17 | Server-side filters/order/pagination and Web/CLI details pass integration and browser tests. |
| D4 refresh or realtime state | Existing M10, M19 regression | Configured polling and manual refresh update task, queue, controller, and capacity state; race/stale-response tests pass. |
| D5 errors and operation feedback | Existing M10, M19 regression | Validation, conflict, timeout, retry, RBAC, pending, and controller-failure paths have actionable messages and tests. |

## Proposed dependency graph

```text
M11 Priority and aging ──┐
                         ├─ M12 Typed GPU inventory and policy traces ─┐
M13 Durable K8s intents ─┴─ M14 CRD and controller ── M15 Failure recovery ├─ M19 Full audit
                                                    ├─ M16 Queue reason/ETA ┤
                                                    ├─ M17 Task query/detail┤
                                                    └─ M18 Health/metrics ──┘
```

M13 may be developed after M11 but must merge before M14. M16 consumes scheduler timing and typed resource facts from M11–M12 and persistent K8s status from M13–M14. M17 and M18 may be developed after M16/M14 respectively, but M19 is the final integration gate. Each merge waits for user approval of that PR; approval of this plan does not approve any later PR merge.

## Work units

### Task 1: M11 — Priority scheduling and starvation prevention

**Goal:** expose task priority end-to-end and prevent queued work from being bypassed indefinitely under backfill or size-based policies.

**Files:** `migrations/0011_task_priority.sql`; `crates/domain/src/task.rs`; `crates/scheduler/src/queue.rs`; `crates/postgres/src/mutations.rs`; `crates/http/src/tasks.rs`; `crates/cli/src/lib.rs`; `web/src/components/SubmitForm.tsx`; related Rust, Web, and API tests; `docs/scheduling-policies.md`.

**Contract:** simulated task priority is an optional integer defaulting to `0`, valid range `-100..=100`. Order by effective priority `priority + floor(wait_ms / SCHEDULER_PRIORITY_AGING_INTERVAL_MS)`, descending. Then apply the selected queue policy's GPU-count ordering where relevant, then `queue_seq` ascending. `strict_fifo` stops at the first non-fitting item in that order. Backfill may skip a non-fitting item until its age reaches `SCHEDULER_MAX_BACKFILL_WAIT_MS`; then reserve one best eligible node for that task, while allowing later tasks to use other nodes. Size-based policies use effective priority before GPU-count ordering. Defaults are `60000` ms per aging step and `300000` ms maximum backfill age. Both settings are positive environment variables. Real Kubernetes submissions expose the target cluster's discoverable `PriorityClass` values and preserve the selected `priorityClassName`; do not invent a numeric-to-class mapping.

- [x] Add failing domain and scheduler tests: `priority_range_is_validated`, `aging_promotes_old_task_over_new_arrivals`, `priority_ties_keep_queue_sequence`, `strict_fifo_respects_priority_then_stops`, and `aged_backfill_reserves_one_node_without_blocking_other_nodes`.
- [x] Add PostgreSQL migration for `priority` and `queued_at`; test default/upgrade values for existing rows and reject priority values outside the public range before writes.
- [x] Add priority to simulated submission/read DTOs, CLI submit flags, and Web form; preserve idempotency conflict semantics when priority differs for a reused key. For Kubernetes, add a discovered `PriorityClass` selector to Web/CLI and test that YAML `priorityClassName` survives render, submit, and readback.
- [x] Implement effective-priority ordering and aged-backfill node reservation with checked integer/time arithmetic and deterministic tie-breaking; reject zero aging/maximum-wait settings at startup.
- [x] Run focused scheduler, acceptance, concurrency, CLI, and Web tests; then rerun `cargo test --locked --workspace -- --test-threads=1`, `cargo fmt --all -- --check`, `cargo clippy --locked --workspace --all-targets --all-features -- -D warnings`, `npm --prefix web run test -- --run`, and `npm --prefix web run build`.
- [x] Commit and open the M11 PR with queue-order examples and a starvation trace; do not merge before user approval.

### Task 2: M12 — Heterogeneous GPU inventory, constraints, and scheduler comparison

**Goal:** model distinct accelerator types per node and place each task only on a single node satisfying all hard constraints.

**Files:** `migrations/0012_typed_simulated_accelerators.sql`; `crates/domain/src/cluster.rs`; `crates/domain/src/task.rs`; `crates/scheduler/src/placement.rs`; `crates/scheduler/src/queue.rs`; `crates/postgres/src/mutations.rs`; `crates/http/src/inventory.rs`; `web/src/components/NodeEditor.tsx`; `web/src/components/SubmitForm.tsx`; `crates/server/tests/acceptance.rs`; `crates/server/tests/scheduler_benchmark.rs`; `tests/chaos/README.md`; focused tests.

**Contract:** simulated node YAML `mini-ai-platform/v1 SimulatedNode` gains `spec.labels` and `spec.accelerators[]` entries with `resource_name`, `model`, `count`, and optional `memory_mib`. A task may request one resource name/model, minimum memory per GPU, and required node labels. A task's requested GPUs must all have the same requested resource/model and fit on one eligible node. Resource/model/label facts are persisted, not process-local. Real K8s model constraints use explicit node labels/required affinity or vendor extended resources supported by that cluster; the platform does not assume a universal GPU-memory resource key. Existing simple `gpuCapacity` YAML remains accepted as a compatibility alias for the configured default resource.

- [x] Add failing YAML/domain/scheduler tests: `simulated_node_yaml_parses_multiple_gpu_models`, `task_requires_one_model_on_one_node`, `hard_node_labels_exclude_nonmatching_nodes`, `minimum_memory_filters_nodes`, and `legacy_gpu_capacity_maps_to_default_resource`.
- [x] Add SQL constraints and indexes for per-node accelerator slots; migrate current simulated slots without changing task ownership or capacity.
- [x] Make Best Fit/First Fit/Worst Fit score only eligible resource pools and preserve slot-level transactional locking.
- [x] Add Web node editor and task form controls for resource/model/labels; add matching CLI flags; show discovered real-cluster accelerator resources separately from simulated inventory.
- [x] Extend seeded workload traces to homogeneous, heterogeneous, fragmented, and mixed-size arrivals. Report utilization, makespan, queue-wait p50/p95/max, starvation count, and write throughput for every placement/queue policy combination.
- [x] Run Rust acceptance/concurrency, Web component/e2e tests, manifest parser tests, and the isolated 10-node/64-client benchmark with fixed seeds; store raw result files and environment metadata.
- [ ] Commit and manually review M12 before M13 begins its dependent integration.

### Task 3: M13 — Durable Kubernetes intents and restart-safe reconciliation

**Goal:** make PostgreSQL-to-Kubernetes submission, cancellation, and status synchronization retryable across crashes and replicas without claiming cross-system atomic transactions.

**Files:** `migrations/0013_kubernetes_outbox.sql`; `crates/application/src/jobs.rs`; `crates/postgres/src/jobs.rs`; `crates/server/src/composition.rs`; `crates/server/tests/kubernetes_outbox.rs`; `crates/http/src/kubernetes.rs`; `crates/http/src/lib.rs`; `crates/kubernetes/src/lib.rs`; `.env.example`; `tests/ci/console-e2e.sh`; Web status/action components; `docs/kubernetes.md`.

**Contract:** commit task intent plus outbox row in one PostgreSQL transaction. Outbox workers claim rows using leases and `FOR UPDATE SKIP LOCKED`; more than one stateless replica may run. Every external object name is derived from a stable task UUID and cluster/namespace. Replays GET and validate the object UID and task labels before acknowledging an item. Persist observed UID, generation, and monotonic state transitions. Unknown outcomes remain `SUBMITTING`/`UNCONFIRMED` or `CANCELING` until observed; never infer cancellation success from a successful DELETE request alone.

- [x] Add failing worker-crash boundary tests for process loss before send, after Kubernetes accepted create and returned a UID, after DB acknowledgment failure, and after DELETE acceptance. Two independent PostgreSQL-backed workers race and reclaim expired leases; kind confirms one stable Job and one confirmed deletion.
- [x] Add the outbox migration, environment-backed lease/retry settings, bounded backoff, dead-letter visibility, and owner-scoped replay action; active worker ownership stays in PostgreSQL leases.
- [x] Route create/delete intents through the worker; preserve request idempotency, stable object names, and UID preconditions on every replay.
- [x] Add a reconciler that observes Kubernetes UID/generation/status, applies conditional monotonic updates, and records observation time and actionable errors.
- [x] Run PostgreSQL multi-worker/lease tests, the full Rust HTTP concurrency suite, and isolated kind acceptance with two independent worker instances and forced lease expiry at create/delete boundaries.
- [x] Document eventual convergence and explicit uncertainty states, rather than distributed ACID; commit M13 and open a draft PR for manual review.

### Task 4: M14 — `GpuWorkload` CRD and Kubernetes Controller

**Goal:** add a small operator that reconciles the platform's desired GPU workloads into native Job/Deployment resources.

**Files:** `crates/controller/Cargo.toml`; `crates/controller/src/main.rs`; `crates/controller/src/reconcile.rs`; `crates/controller/src/status.rs`; workspace manifests; `deployment/kubernetes/crd/gpuworkload.yaml`; `deployment/kubernetes/controller.yaml`; controller RBAC and kustomization; controller unit tests; `docs/kubernetes.md`.

**Contract:** introduce namespaced `platform.mini-ai.io/v1alpha1 GpuWorkload`, with immutable task ID, target kind (`Job` or `Deployment`), validated workload template, and cancellation intent. Controller watches the configured namespace, reconciles by stable name, creates/patches a child workload with owner reference and task labels, and writes status conditions (`Accepted`, `Scheduled`, `Running`, `Succeeded`, `Failed`, `Canceling`, `Canceled`, `Unknown`). It never allocates GPU slots itself; Kubernetes Scheduler/device plugin do that. Controller configuration and cluster credentials come only from environment/Secrets.

- [x] Add failing fake-client reconcile tests for create, repeated reconcile, drift repair, invalid spec, Job completion/failure, Deployment availability, delete, UID replacement, and controller restart.
- [x] Add CRD schema validation and RBAC limited to the configured namespace and supported workload resources; enforce read-only policy through the existing platform API before CR creation/deletion.
- [x] Implement a level-based reconcile loop with bounded retries, watch resourceVersion recovery, resync, and idempotent server-side apply. Keep external side effects behind the M13 outbox contract.
- [x] Change real-cluster submit/cancel flows to create/update `GpuWorkload`; preserve simulated YAML execution paths without requiring a real cluster.
- [x] Add clean-kind acceptance that applies the CRD, runs two controller replicas, submits one Job and one Deployment, restarts a controller, and checks CR status, child UID, task API state, cancellation, and duplicate absence.
- [ ] Build controller image and manifests in CI; commit M14 and await approval.

### Task 5: M15 — Node failure and workload recovery

**Goal:** define and verify failure behavior for simulated GPU nodes and real Kubernetes nodes.

**Files:** `migrations/0014_node_failure_recovery.sql`; simulated-node availability and task domain model; PostgreSQL transactions; HTTP inventory/task DTOs; Web node editor and task table; CLI submission/status; kind worker acceptance; Chaos Mesh harness compatibility and evidence.

**Contract:** simulated node failure is an explicit admin operation. In one DB transaction, mark the node unavailable, stop new placement, and apply the configured retry budget to affected running tasks. A retry requeues the same logical task with a new queue sequence; increment the attempt count only when the next placement starts. Exhausted attempts become `FAILED` with `NODE_UNAVAILABLE`; release each slot exactly once and immediately reconcile the queue. Real Kubernetes tasks remain governed by Job/Deployment controllers; report observed or unknown state until Pod deletion, replacement, or terminal status is confirmed. Never assign a second workload to a GPU based only on an unconfirmed node failure.

- [x] Add failing transaction tests for node down/up with running and queued work, same-node retry prevention, retry budget exhaustion, duplicate failure events, and concurrent completion/failure races.
- [x] Add `SIM_NODE_FAILURE_RETRY_COUNT` (0–10, default 1) and the per-task retry flag; expose non-default retry policy, attempt count, and failure reason through API/Web/CLI while keeping default task payloads compatible.
- [x] Add kind worker failure acceptance: stop one worker container, verify Node NotReady and workload recovery on the other eligible worker where capacity permits, restore the worker, and compare Job/Pod UIDs and active GPU Pod count. PostgreSQL simulation state is checked in transaction/API integration tests.
- [x] Run the PodChaos and PostgreSQL partition scenarios plus the node-failure scenario; record task IDs, SQL slots, pod UIDs, node conditions, and outcomes in `tests/chaos/node-failure-results.md`.
- [ ] Commit M15 and await approval.

### Task 6: M16 — Queue reason and wait-time estimate

**Goal:** provide every queued task with a reason and a useful, qualified wait estimate.

**Files:** `migrations/0015_task_timing_estimates.sql`; `crates/domain/src/task.rs`; `crates/scheduler/src/queue.rs`; new estimator module; `crates/postgres/src/overview.rs`; `crates/http/src/overview.rs`; `crates/http/src/tasks.rs`; `web/src/components/TaskTable.tsx`; `web/src/components/OperationFeedback.tsx`; `crates/cli/src/lib.rs`; estimator tests.

**Contract:** persist queue-entered, run-started, and terminal timestamps plus optional user-supplied runtime estimate. Emit one reason code: `NO_SINGLE_NODE_FIT`, `RESOURCE_OR_MODEL_UNAVAILABLE`, `NODE_CONSTRAINT_MISMATCH`, `QUEUE_POLICY_BLOCKED`, or `TRANSIENT_CONTENTION`. Estimate start time by replaying the active queue policy against current node/resource occupancy and predicted releases. Running-task duration predictions use the median of the configured recent history bucket (resource/model/GPU count); before `QUEUE_ETA_MIN_HISTORY` samples, use environment-backed `QUEUE_ETA_FALLBACK_RUNTIME_MS` and mark confidence `LOW`. Include point estimate and confidence, not a guaranteed deadline.

- [x] Add failing estimator tests for each reason, priority aging, strict FIFO, backfill, heterogeneous nodes, timed/manual mode, missing history, and integer/time overflow.
- [x] Add timing columns/indexes and backfill existing rows with safe nullable semantics; write timestamps at the same transition boundaries as task state.
- [x] Implement deterministic queue replay and history bucketing; calculate and cache no process-local values (derive on read or persist versioned snapshots).
- [x] Add response fields and Web/CLI rendering with localized reason text, ETA, confidence, and a clear fallback explanation.
- [x] Validate on deterministic timed workloads (including the exact forecast start within one reconcile tick) and a replay of saved scheduler traces; record observed forecast error by confidence bucket.
- [x] Commit M16 and await approval (Draft PR #10 is open; merge remains pending manual approval).

### Task 7: M17 — Task filtering, sorting, pagination, and detail

**Goal:** make Web and CLI useful for large task histories without loading an unbounded overview payload.

**Files:** `crates/application/src/simulation.rs`; `crates/postgres/src/overview.rs`; `crates/http/src/lib.rs`; `crates/http/src/tasks.rs`; `crates/cli/src/lib.rs`; `web/src/api.ts`; `web/src/api-types.ts`; `web/src/App.tsx`; new task list/detail components and tests.

**Contract:** add `GET /api/v1/tasks` with validated filters `status`, `name`, `node_id`, `resource_name`, `model`, `created_after`, `created_before`; allowlisted sorts `created_at`, `priority`, `gpu_count`, `status`, `name`, and bounded cursor pagination. Add `GET /api/v1/tasks/{id}` for task attempts, queue reason/ETA, allocation, observed Kubernetes UID/generation, and transition history. Web supplies filter controls, sortable headers, paginated results, and a detail drawer. CLI supplies `tasks list` and `tasks describe`. Existing `/overview` remains bounded/backward compatible.

- [x] Add failing HTTP/SQL tests for each filter, sort allowlist, stable cursor under inserts, empty pages, invalid cursors, authorization, and detail 404.
- [x] Implement indexes and parameterized query construction; never interpolate untrusted sort fields.
- [x] Implement Web filters, sort state, page navigation, and detail drawer with refresh-race handling.
- [x] Implement matching CLI commands and machine-readable JSON output.
- [x] Run Web component tests, HTTP integration tests, browser E2E, CLI parser/integration tests, and verify query plans for indexed common filters.
- [x] Commit M17 and await approval (Draft PR #11 is open; merge remains pending manual approval).

### Task 8: M18 — Operational health and Prometheus metrics

**Goal:** expose service health and actionable bounded-cardinality platform metrics.

**Files:** `crates/http/src/lib.rs`; new health/metrics handler; `crates/server/src/composition.rs`; `crates/server/src/config.rs`; `deployment/docker/compose.yaml`; `deployment/kubernetes/api.yaml`; controller metrics wiring; new tests; `docs/deployment` operations docs.

**Contract:** unauthenticated `/livez` reports process liveness only; `/readyz` succeeds only if the primary PostgreSQL pool can execute `SELECT 1` and startup migrations are complete. `/metrics` emits Prometheus text format. Include queue depth, running count, GPU capacity/allocated by configured cluster/resource/model, queue-wait and request-duration histograms, submission conflicts, reconciliation backlog/age, controller errors, and health status. Labels are allowlisted, bounded, and exclude task IDs, user IDs, names, tokens, and arbitrary YAML fields. Scrape path and settings are environment-configured.

- [x] Add failing tests for startup-not-ready, DB unavailable, recovery, liveness independence, metric names/types, escaping, and label-cardinality allowlist.
- [x] Implement probes and metrics without leaking database/Kubernetes errors or credentials.
- [x] Add Compose and Kubernetes readiness/liveness/startup probes and a scrape example; keep API startup safe when metrics scraping is disabled if configured.
- [x] Run Rust tests and scrape a live API test process; assert metrics match SQL/task/slot snapshots during concurrent submits and failure reconciliation. The controller scrape router is covered directly; live controller startup in kind remains unverified in this environment.
- [x] Commit M18 and await approval (Draft PR #13 is based on M17 PR #11 at `83b4ac7`; merge remains pending manual approval).

### Task 9: M19 — Full challenge audit and delivery evidence

**Goal:** prove all 19 optional challenge bullets complete on the actual candidate revision and make the evidence easy to reproduce.

**Files:** `docs/mini-ai-platform-plan-v0.2.md` (append-only addendum, do not renumber original items); `docs/scheduler-concurrency.md`; `docs/scheduling-policies.md`; `docs/kubernetes.md`; `docs/k9s-parity.md`; `docs/verification.md`; `README.md`; `.github/workflows/ci.yml`; focused evidence scripts.

- [x] Add one traceable evidence row per A1–A4, B1–B5, C1–C5, D1–D5 linking implementation, test, command, and observed result.
- [x] Run `cargo fmt --all -- --check`, `cargo clippy --locked --workspace --all-targets --all-features -- -D warnings`, `cargo test --locked --workspace`, `npm --prefix web ci`, `npm --prefix web run test -- --run`, and `npm --prefix web run build` on the integrated candidate.
- [x] Run the isolated PostgreSQL multi-process concurrency suite; run Docker Compose from a clean environment; deploy API/Web/CRD/controller to fresh kind; run Web/CLI E2E and Chaos Mesh Pod, PostgreSQL partition, and node failure scenarios.
- [x] Run the seeded scheduler trace matrix on every policy and preserve raw output plus CPU/PostgreSQL/version metadata; do not use one local sample as a production throughput claim.
- [x] Check every coverage-ledger row against the integrated M19 candidate commit and attach its exact local acceptance evidence. PR CI and dependency approvals remain open gates.
- [x] Commit M19 evidence separately and open Draft PR #14 targeting M18 for final user review. PR CI and dependency approvals remain open gates; do not merge until the user approves each PR.

## Completion gate

The objective is complete only when every row in the coverage ledger has a passing test or a reproducible kind/Compose acceptance record on the reviewed PR revision, all CI jobs pass, the API/controller restart and node-failure scenarios have matching DB/Kubernetes evidence, and every PR has been individually approved and merged by the user. A queued, skipped, documented-only, or inferred result does not count as completion.

## Execution handoff

Implementation is authorized and proceeds sequentially in this session. Each module remains a separate `codex/implement/mNN` PR, and each PR requires the user's manual approval before merge. Dependent modules start from the latest approved dependency branch; no PR is merged automatically.
