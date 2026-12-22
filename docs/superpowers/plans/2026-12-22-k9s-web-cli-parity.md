# K9s Web and CLI Parity Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give the Web console and `mini-ai` CLI equivalent coverage of K9s Kubernetes resource discovery, observation, and management capabilities.

**Architecture:** Keep the API service stateless for cluster browsing. Add a shared Kubernetes console interface in `platform-application`, backed by Kubernetes API discovery and requests in `platform-kubernetes`; expose bounded, authenticated cluster routes in `platform-http`; consume those routes from both React and the CLI. Keep cluster credentials in server environment variables and let Kubernetes RBAC remain the final authorization boundary.

**Tech Stack:** Rust workspace (Axum, reqwest, serde), React 19, TypeScript, Vite, Kubernetes REST APIs, existing OIDC sessions.

**Spec:** `docs/k9s-parity.md`

## 4-hour core delivery cut

Time box ends 2026-12-22 14:31 UTC. Prioritize the P0 workflow in `docs/k9s-parity.md`: cluster/namespace selection, discovery and list/filter/watch, details/events, YAML object management, Pod logs/exec/attach, Pod/Service forwarding, workload scale/restart and Deployment rollout history/undo, CronJob trigger, and safe node actions. Spend the remaining time on missing core behavior, user-facing errors, and real Web/CLI kind evidence. Metrics/diagnostics integrations, plugins/skins, bulk marking, full UsedBy graphs, controller-target port-forwarding, and non-Deployment rollout history/undo are explicitly outside this time box; keep them visible as gaps.

## Global Constraints

- Keep the existing GPU task and scheduler APIs working.
- Every external cluster credential and policy must come from environment-backed server configuration.
- Never return Kubernetes tokens or CA contents to Web or CLI clients.
- Honor read-only configuration server-side for every write operation.
- Use test-first changes for behavior and protocol handling.
- Preserve stateless API replicas; do not store active context, resource selection, or stream state in PostgreSQL.
- Maintain the repository's Rust, Web, and CLI build/test conventions.

## Review Focus

- Untrusted GVR, namespace, resource name, query, YAML, and continuation inputs cannot escape a discovered API route.
- Cluster-scoped resources cannot be accidentally sent to namespaced endpoints, and namespaced resources can query one or all authorized namespaces.
- Kubernetes RBAC failures, API conflicts, stream cancellation, and missing optional APIs are returned as actionable errors.
- Read-only mode rejects write operations at the server even when a client sends requests directly.
- Long-lived logs, exec, attach, and port-forward streams close upstream on client disconnect and never expose service credentials.

---

## Work units

The full parity objective spans separate subsystems. Each unit should land as a working and testable increment. The coverage ledger is `docs/k9s-parity.md`.

### Unit 1: Shared resource model and Kubernetes discovery/query API

**Files:** `crates/application/src/jobs.rs` or a focused new module, `crates/kubernetes/src/lib.rs`, `crates/http/src/lib.rs`, `crates/http/src/kubernetes_console.rs`, `crates/server/src/composition.rs`.

- [x] Add tests for core and grouped GVR discovery, resource scope, short names, verbs, pagination, namespace selection, and rejection of an undiscovered GVR.
- [x] Implement `KubernetesConsoleBackend` resource discovery/list/detail methods and an HTTP fixture for API interactions.
- [x] Add authenticated resource catalog/list/detail routes; validate GVR and namespace against discovered resources.
- [ ] Verify response shapes, RBAC errors, pagination, and the existing task routes.

### Unit 2: Web resource navigator and object views

**Files:** `web/src/components/KubernetesConsole.tsx`, focused resource table/details components, `web/src/api.ts`, `web/src/api-types.ts`, `web/src/App.tsx`.

- [x] Add UI tests for namespace/resource selection, list refresh, selectors, object details, related Events, YAML apply, and read-only mode.
- [x] Add UI tests for Deployment scale/restart and one-off CronJob trigger.
- [x] Verify API continuation paging and visible Kubernetes RBAC-denied errors in the Web resource list.
- [x] Verify an Event RBAC denial is shown as an error, not a false empty result.
- [x] Add UI test for copying the selected object to sanitized, renamed YAML.
- [x] Add UI node cordon/uncordon controls with an isolated kind acceptance path.
- [x] Implement the initial resource browser using shared API routes; preserve the GPU dashboard as a dedicated view.
- [x] Verify the real kind resource browser apply/delete, scale, restart and CronJob trigger path.
- [ ] Verify remaining loading/empty, stale-resourceVersion, and malformed-object states.

### Unit 3: CLI resource commands and context selection

**Files:** `crates/cli/src/lib.rs`, focused command/parser modules, `README.md`, CLI integration tests.

- [x] Add parser tests for `api-resources`, `get`, `describe`, `events`, `--context`, `--namespace`, selectors, JSON/YAML output, and invalid input.
- [x] Add parser tests for `get -w`, `logs -f`, scale/restart, and CronJob trigger.
- [x] Add parser and kind acceptance for `cordon`/`uncordon`.
- [x] Implement `api-resources`, `get`, `describe`, `events`, `apply`, `edit`, `copy`, and `delete` against the shared API routes with table and machine-readable output.
- [x] Add `get -w`, `scale`, `restart`, and `trigger cronjobs` with parser and manifest tests.
- [x] Verify CLI discovery/describe/events/apply/edit/copy/get/scale/restart/CronJob trigger/delete and workload submission/status/logs against the isolated kind fixture.
- [x] Add and run `version`/`info` parser checks; confirm version and safe configuration summary output.
- [ ] Verify help text, exit codes, auth errors, and use alongside existing `submit`/`status`.

### Unit 4: Generic object actions and workload operations

**Files:** shared application/backend interfaces, Kubernetes API handlers, Web action components, CLI command modules.

- [x] Test scale/restart spec preservation and CronJob template-to-Job construction.
- [x] Verify Web StatefulSet scaling and DaemonSet restart; verify CLI Deployment/StatefulSet scale and Deployment/StatefulSet/DaemonSet restart against kind.
- [x] Implement scale/restart and CronJob trigger only where discovery reports the required verbs; keep delete UID-preconditioned and confirmation-gated in CLI.
- [x] Add Web and CLI tests for Deployment rollout history, owner filtering, and revision restore; verify Web and CLI history/undo against isolated kind.
- [ ] Test broader edit flows and all RBAC/error cases.
- [x] Implement CLI interactive YAML edit using `VISUAL`/`EDITOR`; sanitize server-managed fields and apply changed content through the shared API.
- [x] Implement Web copy-to-YAML and CLI `copy`; both strip status/server-managed metadata and require a new object name.
- [x] Implement Web and CLI Deployment rollout history/undo through the discovered ReplicaSet resource.
- [ ] Implement remaining workload and generic object actions.
- [ ] Verify Kubernetes conflicts, RBAC failures, stale resource versions, and namespace scope.

### Unit 5: Pod logs, exec, attach, and port forwarding

**Files:** Kubernetes stream adapter, Axum WebSocket/SSE routes, Web terminal/log views, CLI stream commands, dependency manifests.

- [x] Test current/previous log options, container selection, timestamps, tail bounds, and invalid Pod paths.
- [x] Implement bounded buffered Pod logs in Web and CLI through the shared API.
- [x] Add Web and CLI log-follow controls using bounded two-second log polls and de-duplicated CLI output.
- [x] Add native Kubernetes resource watch streams to Web and CLI; continue from resourceVersion after a clean stream close.
- [x] Verify in kind that Web and CLI receive ConfigMap changes created outside the platform.
- [ ] Verify expired resourceVersion recovery, watch RBAC denial, and cancellation across service replicas.
- [x] Implement follow streams, exec/attach sessions, terminal resize and Pod/Service port-forward lifecycle.
- [ ] Verify against a disposable Kubernetes cluster, including client disconnect and unavailable-container cases.

### Unit 6: Node actions, diagnostics, navigation, and customization

**Files:** Kubernetes operations, Web diagnostics/navigation, CLI help/config, environment configuration, documentation.

- [x] Test cordon/uncordon on an isolated kind node, including restoration to schedulable state.
- [x] Implement and kind-test Web/CLI drain, including force/emptyDir safeguards and waiting for Eviction completion.
- [x] Test PDB-blocked drain and operator retry after removing the PDB in kind.
- [ ] Verify core resource aliases, readonly settings, and configurable refresh.
- [ ] Defer metrics/Pulses/XRay/Popeye/Helm, plugins/skins, bulk marking, and full relationship navigation beyond the 4-hour core delivery cut.

### Unit 7: Coverage audit and delivery

**Files:** `docs/k9s-parity.md`, README, deployment documentation, CI workflows.

- [ ] Run Rust and Web suites plus focused Web/CLI kind acceptance for the P0 workflow.
- [ ] Update each matrix row only with evidence for both clients and server behavior.
- [ ] Report any remaining K9s feature differences explicitly; do not claim full parity while a row remains incomplete.
