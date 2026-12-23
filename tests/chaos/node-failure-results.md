# M15 node failure acceptance evidence

Date: 2026-12-22 UTC

## PostgreSQL simulation and API

Commands run against an isolated PostgreSQL 17 test container:

```sh
TEST_DATABASE_URL=postgres://m15_test:m15_test_password@127.0.0.1:55434/m15_test \
  cargo test --locked -p mini_ai_platform --test transactions
TEST_DATABASE_URL=postgres://m15_test:m15_test_password@127.0.0.1:55434/m15_test \
TEST_BIND_ADDR=127.0.0.1:0 cargo test --locked -p mini_ai_platform --test http_tasks
```

Results: 13 transaction tests and 23 HTTP task tests passed. The new cases verify retry from node-a onto node-c, a retry budget of one, exhaustion to `FAILED`, idempotent repeated node-down, exact GPU slot release, promotion of the old queued head after a node outage, concurrent complete versus node-down with a single terminal winner, API failure fields, and admin-only outage control.

After retry budget exhaustion, SQL reported zero GPU slots owned by the failed task. The returned snapshot retained node-a with `available=false`; restoring it returned `available=true`. A failure on node-a retried the same task on node-c and kept the reason `NODE_UNAVAILABLE`. Its second node failure exhausted the budget and left the task `FAILED` with attempt count 2.

## Kubernetes worker failure

Command:

```sh
CI_KIND_NODE_IMAGE=kindest/node:v1.37.0 \
CI_JOB_IMAGE=busybox:1.37.0 \
KUBECTL=/tmp/mini-ai-e2e-tools/kubectl \
bash tests/ci/node-failure-kind-acceptance.sh
```

Observed in isolated kind cluster `mini-ai-node-failure-825a637e`:

| Transition | Observed state |
|---|---|
| Before outage | Job UID `86dfaebc-fa0f-4960-8afe-2519f503bcdc`; Pod `failure-recovery-n7b64`, UID `1d80e2d8-230c-4c09-8ba4-3229efe019cc`, ran on `mini-ai-node-failure-825a637e-worker` (4 simulated GPUs). |
| Worker stopped | Kubernetes reported the victim node `Ready=Unknown`; the old Pod was marked for deletion. |
| Recovery | Replacement Pod `failure-recovery-wx5gl`, UID `0e80a301-b9cc-44e8-ab66-1a9915a17f4f`, ran on `mini-ai-node-failure-825a637e-worker2` (2 simulated GPUs). The Job UID was unchanged and exactly one non-terminating GPU Pod was Running. |
| Worker restored | The victim node returned to Ready; the old Pod UID disappeared; exactly one non-terminating GPU Pod remained. |

## Existing Chaos Mesh suite

The existing PodChaos and PostgreSQL NetworkChaos acceptance scenarios ran in a fresh `mini-ai-m15-chaos` kind cluster with the suite's original workload and failure scenarios. The assertion was updated to compare the stable task fields while allowing newer optional API fields.

| Evidence | Result |
|---|---|
| Kubernetes fake GPU resources | node-a allocatable 4, node-b allocatable 2. Four requested on A and two on B completed; three requested on B remained Pending with `Unschedulable`. |
| PodChaos API kill | API Pod `api-7df78f9cb8-bxhj6`, UID `f75c87a5-b9b0-48e4-92ec-58e0d94895d6`, was killed. Its replacement became ready; the surviving API Pod served the same three tasks. |
| PostgreSQL partition | `NetworkChaos AllInjected=True`; the API read timed out during the partition; SQL rows were unchanged. After partition removal, API reads and writes recovered. |
| Post-recovery scheduling | Five task IDs were retained; the queued four-GPU task moved to node-a; one of the two concurrent one-GPU submissions received node-b's final card. Final allocation was A=4/4, B=2/2. |

Final independent SQL snapshot:

| Task ID | Name | GPUs | Status | Assigned node |
|---|---|---:|---|---|
| `9aa03894-7894-4c90-997d-df68f1bb219c` | chaos-original-a | 4 | COMPLETED | node-a |
| `20a293b3-6f57-45c1-bc18-8035d563a09b` | chaos-original-b | 1 | RUNNING | node-b |
| `ccfc0c79-7e57-42d0-a99c-604c62098fd2` | chaos-queued | 4 | RUNNING | node-a |
| `df1b1710-b132-45be-8af7-bf26e2115572` | chaos-last-1 | 1 | RUNNING | node-b |
| `b2e4c744-557c-498f-bb28-b00ba4e28761` | chaos-last-2 | 1 | QUEUED | — |

SQL slot ownership after recovery was node-a=4 and node-b=2. The native Job worker-failure check and the simulation database tests are separate layers: the former validates Kubernetes scheduling/replacement, while the latter validates durable task attempts and GPU-slot ownership.
