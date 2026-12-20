# Kubernetes 故障验收

该验收运行独立的 `mini-ai-chaos` kind 集群。当前平台仍使用 PostgreSQL 中的模拟 GPU 库存。两个 Kubernetes worker 同时各自发布 4 和 2 个 `example.com/mock-gpu`，用于独立验证 kube-scheduler 的资源过滤。使用的探针是 CPU 容器。

## 复现

准备 Linux x86_64、Rust、Docker、Python 3、kind、kubectl 和 Helm。实验使用 kind 0.33.0／Kubernetes 1.37.0、Chaos Mesh 2.8.10 及 PostgreSQL 17.11。以下命令从仓库根目录执行。每轮完整验收使用新集群或全新实验数据库。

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

本轮覆盖已受理任务在 Pod 杀死和数据库网络断连后的保留，以及恢复后的分配。断连窗口内发送的是只读请求；写请求已提交但回包丢失时的客户端重试语义尚待单独验收。使用的是网络分区，PostgreSQL Pod 未被删除。当前实验未使用物理 GPU，也未覆盖数据库持久卷丢失。
