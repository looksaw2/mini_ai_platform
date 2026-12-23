# Kubernetes 故障验收

该验收运行独立的 `mini-ai-chaos` kind 集群。当前平台仍使用 PostgreSQL 中的模拟 GPU 库存。两个 Kubernetes worker 同时各自发布 4 和 2 个 `example.com/mock-gpu`，用于独立验证 kube-scheduler 的资源过滤。使用的探针是 CPU 容器。

## 复现

准备 Linux x86_64、Rust、Docker、Python 3、kind、kubectl 和 Helm。实验使用 kind 0.33.0／Kubernetes 1.37.0、Chaos Mesh 2.8.10 及 PostgreSQL 17.11。以下命令从仓库根目录执行。每轮完整验收使用新集群或全新实验数据库。推荐用封装脚本一次完成所有场景；脚本创建随机独立集群，通过当前 kube context 工作，结束时只删除自己创建的集群：

```sh
tests/chaos/run-isolated-lab.sh
```

可选设置 `KUBECTL`、`HELM` 和 `CI_KIND_NODE_IMAGE` 选择已校验的工具路径与镜像。要保存响应丢失重试的 JSONL 记录，可设置 `CHAOS_RETRY_RESULTS=/tmp/chaos-retry.jsonl`。

也可按下面步骤分阶段手动运行：

```sh
lab_dir="$(mktemp -d)"
export KUBECONFIG="$lab_dir/kubeconfig"
kind create cluster --name mini-ai-chaos --config tests/chaos/kind.yaml --kubeconfig "$KUBECONFIG"
tests/chaos/build-image.sh
tests/chaos/deploy-lab.sh
tests/chaos/install-chaos.sh
python3 tests/chaos/acceptance.py --context kind-mini-ai-chaos
```

脚本使用临时数据库凭证，API 配置通过环境变量注入。安装脚本预加载 amd64 镜像，以避免节点内拉取镜像干扰故障验收。NetworkChaos 只选择实验命名空间中的 API 和 PostgreSQL Pod，设 30 秒上限。断连观察结束后显式删除实验并等待恢复。PodChaos 定点选择一个 API Pod。实验结束后可以删除独立集群：

```sh
kind delete cluster --name mini-ai-chaos --kubeconfig "$KUBECONFIG"
```

[Chaos Mesh 安装](https://chaos-mesh.org/docs/production-installation-using-helm/) · [PodChaos](https://chaos-mesh.org/docs/simulate-pod-chaos-on-kubernetes/) · [NetworkChaos](https://chaos-mesh.org/docs/simulate-network-chaos-on-kubernetes/)

## 2026-12-23 M19 完整复验

`tests/chaos/run-isolated-lab.sh` 在新建的 `mini-ai-m19-chaos-*` kind 集群运行，使用 kind 0.33.0、Kubernetes 1.37.0、Helm 3.18.6、Chaos Mesh 2.8.10。完整退出码为 **0**，随机集群已清理。

| 场景 | 实际结果 |
|---|---|
| 两个模拟 worker 的 Kubernetes 容量 | A=4、B=2。4 卡和 2 卡探针完成，3 卡探针因 B 不足保持 Pending。 |
| Chaos Mesh 杀 API Pod | 目标旧 UID 消失；另一副本读取原任务，数据库记录和 GPU 槽位保持一致。 |
| Chaos Mesh PostgreSQL 网络分区 | `AllInjected=True`；API 查询在超时窗口内未应答；独立 SQL 行未变化；删除故障后 API 恢复。 |
| 已提交但响应丢失后的提交重试 | 空闲容量、满载排队、最后一张 GPU 三项均重放原 ID；SQL 只有一条任务；占用前后不变。客户端均未收到 HTTP 状态行，独立 SQL 约 1.37–1.40 秒确认提交，客户端约 12.17–12.34 秒超时。 |
| 完成与取消的响应丢失重试 | 两项返回 `already_applied`；终态、补位任务和 A=4/4、B=2/2 占用与数据库一致。 |
| 不同幂等键的对照提交 | 两条不同任务被创建，各占用一张 GPU，确认不同键不会被合并。 |
| 两 Pod 同键并发和请求体冲突 | 两副本分别返回 201/200 和同一任务 ID；仅一条任务、一个幂等记录与一张卡占用。复用该键改不同 GPU 数返回 409，数据库和占用未改变。 |

逐次结果见 [`m19-rerun-2026-12-23.jsonl`](results/m19-rerun-2026-12-23.jsonl)。这些验证使用 CPU 探针和模拟 extended resource，不测试物理 GPU 计算或数据库磁盘丢失。

## 2026-12-20 实测

验收最初单独提交，尚无 kubectl 和集群时未能启动。随后构建 API 镜像、创建隔离集群并安装 Chaos Mesh。完整运行退出码为 **0**。

| 验收条件 | 实测 |
|---|---|
| Kubernetes 模拟容量 | worker A 的 Allocatable 为 4，worker B 为 2。分别请求 4 和 2 的探针完成，请求在 B 上分配 3 个单位的探针保持 Pending，调度器报告资源不足。 |
| 实际杀掉一个 API Pod | Chaos Mesh 记录目标注入成功，`api-86756f98dd-dhp44` 的旧 UID 消失，Deployment 创建新 Pod。另一副本 UID 保持不变，读回故障前的 3 个任务。PostgreSQL 行与 API 快照和故障前一致。 |
| PostgreSQL 连接中断和恢复 | `NetworkChaos` 报告 `AllInjected=True`。断连时 API 查询在客户端 3 秒上限内未返回，独立直查数据库确认 3 行保持原样。删除分区后查询恢复为 HTTP 200，API 和 SQL 再次匹配。 |
| 恢复后分配 | 完成原 A 节点的 4 卡任务后，队中的 4 卡任务补位到 A。随后向两个 API 副本同时提交 1 卡任务。B 最后 1 卡只分给其中一个，另一个排队。最终保留 5 个已受理任务 ID，A 占 4/4、B 占 2/2。 |

数据库最终观察结果：

| 任务 | 申请卡数 | 状态 | 当前节点 |
|---|---:|---|---|
| chaos-original-a | 4 | COMPLETED | — |
| chaos-original-b | 1 | RUNNING | node-b |
| chaos-queued | 4 | RUNNING | node-a |
| chaos-last-1 | 1 | RUNNING | node-b |
| chaos-last-2 | 1 | QUEUED | — |

本轮覆盖已受理任务在 Pod 杀死和数据库网络断连后的保留，以及恢复后的分配。这次断连窗口内发送的是只读请求。写入已提交但回包丢失的重试见下节。使用的是网络分区，PostgreSQL Pod 未被删除。当前实验未使用物理 GPU，也未覆盖数据库持久卷丢失。

## 节点故障恢复验收

`tests/ci/node-failure-kind-acceptance.sh` 使用临时 kind 集群，为两个 worker 声明 4 和 2 个模拟 GPU 资源。它先把一个长运行 Job 调度到 node-a，停止对应的 Docker worker 容器，确认 Kubernetes 将节点标记为 NotReady，并等待 Job 在 node-b 创建替代 Pod。验收检查 Job UID 未变、旧 Pod UID 已消失、替代 Pod 运行在另一个节点，且任一时刻最多只有一个运行中的 GPU Pod；最后重新启动 worker 并确认节点恢复 Ready。

```sh
CI_KIND_NODE_IMAGE=kindest/node:v1.37.0 \
CI_JOB_IMAGE=busybox:1.37.0 \
KUBECTL=/tmp/mini-ai-e2e-tools/kubectl \
bash tests/ci/node-failure-kind-acceptance.sh
```

该 kind 验收验证 Kubernetes Job/Pod 的节点故障恢复。模拟集群的任务 attempt、事务性 GPU 释放、队列恢复和并发竞争由 `crates/server/tests/transactions.rs` 与 `http_tasks.rs` 的真实 PostgreSQL 验收覆盖；两个测试层分别检查平台模拟状态和 Kubernetes 原生 workload 状态。

## 已提交但回包丢失后的重试

本组在同一个 kind 集群创建单独的 `mini-ai-retry` 命名空间、数据库和两副本 API。先提交验收脚本，再部署夹具。本组只会清理专用数据库的任务表。原 `mini-ai-chaos` 验收数据不参与重试。

```sh
tests/chaos/deploy-retry.sh
python3 tests/chaos/retry_acceptance.py
```

每个故障用例先锁住 PostgreSQL 调度锁，发出请求，并通过 `pg_stat_activity` 和 `pg_blocking_pids` 确认 API 的写事务已开始等待。随后由 Chaos Mesh 切断该 API Pod 与客户端 Pod 的连接，API 到 PostgreSQL 的连接保持可用。确认 `AllInjected=True` 后释放锁，独立执行 SQL，确认写入已提交。客户端超时且没有收到 HTTP 状态行后解除分区，再发送重试。所有 POST 提交重试沿用相同请求体和 `Idempotency-Key`。每个场景都把 API 快照与数据库逐任务对照，并按运行任务重新计算占用。

### 修复前结果

修复前最终一轮的 5 次故障注入中，独立 SQL 均在发起请求后约 1.36–1.40 秒确认提交，客户端在约 12.16–12.18 秒超时，期间未收到任何 HTTP 状态行。

| 场景 | 实测 | 验收 |
|---|---|---|
| B 有空余，跨副本重试同一个提交 | 重试返回 201 和新 ID。两个任务均在 B 运行，B 占用 1 → 2。 | 失败 |
| 集群已满，向同一副本重试同一个提交 | 重试返回 201 和新 ID。两条任务记录都在排队，占用仍为 A 4/4、B 2/2。 | 失败 |
| 原请求占到最后一张卡，跨副本重试 | 原任务继续运行，重试返回 201 和新的排队任务，占用仍为 A 4/4、B 2/2。 | 失败 |
| 完成操作已提交，回包丢失后跨副本重试 | 200 `already_applied`，终态、补位任务和占用均保持一致。 | 通过 |
| 取消操作已提交，回包丢失后跨副本重试 | 200 `already_applied`，终态、补位任务和占用均保持一致。 | 通过 |
| 对照组，同一请求体用两个不同的键有意提交两次 | 两次 201、两个任务 ID，分别获得 1 卡。 | 通过 |

六项执行，三项通过。脚本以退出码 **1** 保留三个提交幂等用例的失败。实测没有超卖节点容量，但同一逻辑任务可以创建两次并额外消耗一张卡。修复前的提交路径每次生成新任务 ID，尚未持久化或检查 `Idempotency-Key`。完成及取消路径按已有任务终态判定重放。此轮记录保留修复前的基线。[写入实现](../../crates/postgres/src/mutations.rs) · [原始证据](retry-results.jsonl)

### 幂等修复后的复验

实现版本 `4965b4e` 在同一个 PostgreSQL 写事务中提交幂等键、任务和 GPU 分配。集群升级前的两条任务记录在迁移后逐字段一致。两副本均升级后，在同一个 kind 集群重跑完整验收。

| 场景 | 修复后实测 |
|---|---|
| B 有空余，跨副本重试提交 | 200，返回原任务 ID；一条任务记录，B 仍占 1 卡。 |
| 集群已满，原副本重试提交 | 200，仍是原排队任务；任务队列未新增，占用 A 4/4、B 2/2。 |
| 原请求占到最后一张卡，跨副本重试 | 200，仍是原运行任务；无新排队记录，占用 A 4/4、B 2/2。 |
| 完成操作回包丢失后跨副本重试 | 200 `already_applied`，原有补位与占用保持一致。 |
| 取消操作回包丢失后跨副本重试 | 200 `already_applied`，原有补位与占用保持一致。 |
| 对照组用不同的键有意提交两次 | 两次 201、两个任务 ID，各占 1 卡。 |

**原 6 项全部通过。** 前五项均在客户端超时前通过独立 SQL 确认提交，客户端没有收到 HTTP 状态行。三个提交重试在数据库中均只保留一条与原任务关联的幂等键记录。

另运行 `python3 tests/chaos/retry_acceptance.py --concurrent-only`。两个不同的 API Pod 对同一键和同一请求体的写事务均进入 PostgreSQL 锁等待后再放行，得到 201 和 200，返回同一任务 ID。独立 SQL 仅见一条任务记录、一条键记录和 1 卡占用。随后用同一个键提交不同卡数，得到 409 `IDEMPOTENCY_KEY_CONFLICT`，API 与 SQL 均确认任务和占用没有变化。

真实 PostgreSQL 的全套 Rust 测试共 64 项通过，Clippy 无告警。[修复后原始证据](retry-results-fixed.jsonl)
