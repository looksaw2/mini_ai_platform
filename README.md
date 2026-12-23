<p align="center">
  <img src="docs/assets/laundry-bun-logo.png" alt="Laundry Bun, the Mini AI Platform rabbit mascot" width="128" />
</p>

<h1 align="center">Mini AI Computing Platform</h1>

<p align="center">
  一个面向 GPU 工作负载的轻量平台：用 Web 或 CLI 提交任务，在模拟集群或预配置的 Kubernetes 集群中查看运行状态。
</p>

<p align="center">
  <a href="https://github.com/looksaw2/mini_ai_platform/actions/workflows/ci.yml"><img src="https://github.com/looksaw2/mini_ai_platform/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/looksaw2/mini_ai_platform/releases"><img src="https://img.shields.io/github/v/release/looksaw2/mini_ai_platform?display_name=tag" alt="Latest release" /></a>
  <img src="https://img.shields.io/badge/Rust-2024-orange" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/Web-React%20%2B%20Vite-149eca" alt="React and Vite" />
</p>

<p align="center"><a href="#简体中文">简体中文</a> · <a href="#english">English</a></p>

📄 [交付文档：开放挑战逐项设计说明](docs/open-challenges-design.md) · [Delivery document](docs/open-challenges-design.md)

## 简体中文

Mini AI Computing Platform 提供 GPU 任务提交、排队和集群查看界面。你可以先用模拟集群体验调度，也可以由管理员配置真实 Kubernetes 集群，在其中提交 Job 或 Deployment YAML。

本项目实现 GPU 工作负载管理和常用 Kubernetes 操作，不宣称与 K9s 完整功能兼容。

### 功能

- **Web 控制台**：选择集群和命名空间，提交任务，查看 GPU 与任务状态，取消模拟任务，并浏览 Kubernetes 资源。
- **GPU 调度模拟**：任务只会分配到一台容量足够的节点；资源不足时进入队列，资源释放后自动补位。
- **排队估算**：展示任务等待原因、预计开始时间和置信度；可提交运行时提示，缺少历史时使用环境配置的回退时长并明确标注。
- **模拟节点故障恢复**：管理员可模拟节点下线；可重试任务按 `SIM_NODE_FAILURE_RETRY_COUNT` 重新排队，超出预算的任务显示 `FAILED` 和失败原因。
- **Kubernetes YAML**：Web 和 CLI 均可提交 Job 或 Deployment 清单。模拟集群只模拟 GPU 需求；真实集群由 Kubernetes 创建和运行工作负载。
- **CLI**：设备码登录、提交 YAML、查询任务状态，并执行常用 Kubernetes 资源操作。
- **可靠性**：任务和资源状态保存在 PostgreSQL；提交请求可用幂等键安全重试。

### 页面预览

这是本地运行页面的实际截图，显示未登录入口；配置并登录 SSO 后，可从侧栏选择集群进入控制台。

<p align="center">
  <img src="docs/assets/web-login-screen.png" alt="Mini AI Platform local sign-in and cluster selection screen" width="1100" />
</p>

### 快速开始：Docker Compose

这是本地体验最简单的方式。需要安装 Docker Compose。

```sh
cd deployment/docker
cp compose.env.example .env
docker compose --env-file .env up --build
```

打开 <http://127.0.0.1:8081>。默认模拟集群包含 `node-a`（4 GPU）和 `node-b`（2 GPU）。关闭服务但保留数据：

```sh
docker compose --env-file .env down
```

只有在确认要删除本地数据库数据时才运行 `docker compose --env-file .env down -v`。

### 第一次使用

1. 打开 Web 页面；配置了 OIDC 时，先注册或登录。
2. 从左侧集群菜单选择 `simulation`，或选择管理员预先配置的 Kubernetes 集群。
3. 在任务区填写名称和 GPU 数量，或打开 YAML 提交入口粘贴/上传一个 Job 或 Deployment。
4. 在模拟集群中观察 `QUEUED`、`RUNNING` 等状态，并用完成或取消操作触发资源释放和队列调度。
5. 在真实 Kubernetes 集群中，资源状态来自 Kubernetes API；取消操作会删除本平台提交的工作负载。

模拟任务状态：`QUEUED`（等待资源）、`RUNNING`（占用 GPU）、`COMPLETED`（已完成）、`CANCELED`（已取消）、`FAILED`（节点故障重试耗尽）。一个任务不会跨节点拆分 GPU 需求。管理员可在节点编辑器中模拟节点故障；提交模拟任务时默认不重试，Web 可勾选重试，CLI 可传 `--retry-on-node-failure`。重试预算和 kind 验收记录见[调度说明](docs/scheduling-policies.md)与[节点故障验收](tests/chaos/node-failure-results.md)。

### 提交 Kubernetes YAML

Web 控制台可粘贴或上传单个 `.yaml` / `.yml` 文件。下面的示例也保存在 [`examples/kubernetes/gpu-job.yaml`](examples/kubernetes/gpu-job.yaml)：

```yaml
apiVersion: batch/v1
kind: Job
metadata:
  name: gpu-training-example
spec:
  completions: 1
  parallelism: 1
  backoffLimit: 0
  template:
    spec:
      restartPolicy: Never
      containers:
        - name: workload
          image: nvidia/cuda:12.4.1-base-ubuntu22.04
          command: ["nvidia-smi", "-L"]
          resources:
            requests:
              nvidia.com/gpu: 2
            limits:
              nvidia.com/gpu: 2
```

选择 `simulation` 时，平台根据清单计算 GPU 需求并创建模拟任务，不会访问 Kubernetes。选择真实集群时，平台向所选集群提交 Kubernetes 工作负载；需要节点已安装 GPU device plugin，且服务端凭证拥有对应 namespace 权限。

### 本地开发

需要 Rust stable（edition 2024）、Node.js/npm 和 PostgreSQL。数据库 schema 需要预先创建。模拟集群目录可用下面的配置：

```sh
cp .env.example .env
# 编辑 .env，填写 DATABASE_URL，并加入下面的本地模拟集群配置：
# DB_SCHEMA=mini_ai_dev
# SIM_CLUSTERS_JSON='{"simulation":{"label":"Local simulation","schema":"mini_ai_dev","initial_nodes":{"node-a":4,"node-b":2}}}'
# 在 PostgreSQL 中创建配置使用的 schema，例如：CREATE SCHEMA mini_ai_dev;
set -a; source .env; set +a
cargo run --locked -p mini_ai_platform
```

另开终端启动 Web：

```sh
set -a; source .env; set +a
npm --prefix web ci
npm --prefix web run dev
```

Vite 默认地址为 <http://127.0.0.1:5173>，API 默认监听 `127.0.0.1:8080`。`.env` 已被 Git 忽略；不要提交数据库密码、OIDC secret 或 Kubernetes 凭证。

### CLI 使用

CLI 可从源码安装。使用 OIDC 时，为 CLI 配置启用 Device Authorization Grant 的 public client：

```sh
cargo install --path crates/cli --locked
export MINI_AI_API_URL=http://127.0.0.1:8080
export OIDC_ISSUER_URL=https://auth.example.test/realms/mini-ai
export OIDC_CLI_CLIENT_ID=mini-ai-cli

mini-ai login
mini-ai submit --cluster simulation --file examples/kubernetes/gpu-job.yaml
mini-ai status --cluster simulation --task <task-id>
mini-ai api-resources --cluster research
mini-ai get pods --cluster research -n training -o wide
mini-ai logs trainer-7 --cluster research -n training --all-containers --tail 100
```

`mini-ai submit` 会打印任务 ID；用它调用 `status`。Kubernetes 资源命令的 `--cluster` 也可写为 `--context`。完整命令列表运行 `mini-ai --help` 查看。

### 配置真实集群

集群目录从 API 环境变量 `KUBE_CLUSTERS_JSON` 注入。凭证通过变量名引用，实际 Token 和 CA 不会发送给浏览器：

```sh
export KUBE_CLUSTERS_JSON='{"research":{"label":"Research","api_url":"https://k8s.example.test:6443","namespace":"training","gpu_resource":"nvidia.com/gpu","job_image":"nvidia/cuda:12.4.1-base-ubuntu22.04","token_env":"RESEARCH_K8S_TOKEN"}}'
export RESEARCH_K8S_TOKEN='set-this-in-your-local-secret-store'
```

集群连接和权限由部署环境负责配置。也可为节点提供 `node_locations`，在控制台地图上展示云厂商、区域和 GPU 节点地点。更多环境变量和完整集群 JSON 示例见 [`.env.example`](.env.example)。

### 测试与文档

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace  # 需要 TEST_DATABASE_URL 指向隔离测试数据库
TEST_BIND_ADDR=127.0.0.1:0 cargo test --locked -p mini_ai_platform --test m8_recovery --test m8_concurrency
npm --prefix web test -- --run
(cd web && npx tsc --noEmit)
npm --prefix web run build
```

更多资料：

- [Docker Compose 使用说明](deployment/docker/README.md)
- [逐步操作与验收截图指南（中文）](docs/user-guide-zh.md)
- [Kubernetes 图文说明（中文 HTML）](docs/kubernetes-guide-zh.html) · [页面预览截图](docs/assets/kubernetes-guide-zh-preview.png)
- [Kubernetes 部署说明](deployment/kubernetes/README.md)
- [GPU 调度策略](docs/scheduling-policies.md)
- [排队原因与开始时间估算](docs/queue-estimates.md)
- [并发策略与基准](docs/scheduler-concurrency.md)
- [Kubernetes 接入与排错](docs/kubernetes.md)
- [交付文档：开放挑战设计说明（动机、选型、取舍与验收）](docs/open-challenges-design.md)
- [验证记录](docs/verification.md)
- [K9s 风格功能覆盖矩阵](docs/k9s-parity.md)

欢迎通过 GitHub Issues 反馈问题，也欢迎提交包含测试的 Pull Request。提交代码前请先运行相关格式、测试和构建检查，不要把本机 `.env`、数据库凭证或集群访问令牌加入提交。

## English

Mini AI Computing Platform is a small GPU workload console. Use the Web UI or CLI to submit work, inspect scheduling and cluster state, and try the scheduler against a simulated cluster before connecting a real Kubernetes cluster.

The project focuses on GPU workload management and commonly used Kubernetes workflows. It does not claim full K9s feature parity.

### Features

- **Web console:** select a cluster and namespace, submit workloads, inspect GPU/task state, cancel simulated tasks, and browse Kubernetes resources.
- **GPU scheduling simulation:** each task fits on one node; tasks wait when capacity is unavailable and are retried when resources are released.
- **Queue estimates:** queued tasks show a reason, estimated start time and confidence; optional runtime hints and an explicitly labeled environment fallback inform the forecast.
- **Simulated node recovery:** admins can mark a simulation node unavailable; opted-in tasks are requeued up to `SIM_NODE_FAILURE_RETRY_COUNT`, then become `FAILED` with a reason.
- **Kubernetes YAML:** submit Job or Deployment manifests from the Web UI or CLI. The simulation estimates GPU demand; a real cluster creates the Kubernetes workload.
- **CLI:** sign in with device authorization, submit YAML, inspect task status, and run common Kubernetes resource operations.
- **Persistence and retries:** PostgreSQL stores task and resource state. Idempotency keys make uncertain submissions safe to retry.

### Screenshot

This is an actual screenshot of the local app's signed-out entry screen. After SSO is configured and you sign in, select a cluster from the sidebar to open the console.

<p align="center">
  <img src="docs/assets/web-login-screen.png" alt="Mini AI Platform local sign-in and cluster selection screen" width="1100" />
</p>

### Quick start with Docker Compose

Docker Compose is the quickest way to try the local simulation.

```sh
cd deployment/docker
cp compose.env.example .env
docker compose --env-file .env up --build
```

Open <http://127.0.0.1:8081>. The sample `simulation` cluster has `node-a` (4 GPUs) and `node-b` (2 GPUs). Stop the services and keep the database volume:

```sh
docker compose --env-file .env down
```

Run `docker compose --env-file .env down -v` only when you intend to delete local database data.

### First use

1. Open the Web app and register or sign in when OIDC is enabled.
2. Select `simulation` from the cluster menu, or choose a Kubernetes cluster provisioned by an administrator.
3. Enter a task name and GPU count, or open the YAML submission form and paste or upload a Job or Deployment manifest.
4. In simulation mode, inspect `QUEUED` and `RUNNING` tasks. Complete or cancel a task to release GPUs and trigger scheduling for waiting work.
5. In Kubernetes mode, status is read from the Kubernetes API. Cancel removes the workload submitted by this platform.

Simulated task states are `QUEUED`, `RUNNING`, `COMPLETED`, `CANCELED`, and `FAILED`. A task's GPU request is never split across nodes. Admins can simulate a node outage in the node editor; simulated tasks do not retry by default, the Web form has a retry option, and the CLI accepts `--retry-on-node-failure`. See the [scheduling guide](docs/scheduling-policies.md) and [node failure evidence](tests/chaos/node-failure-results.md).

### Submit Kubernetes YAML

The Web console accepts one `.yaml` or `.yml` file at a time. The example below is also available as [`examples/kubernetes/gpu-job.yaml`](examples/kubernetes/gpu-job.yaml):

```yaml
apiVersion: batch/v1
kind: Job
metadata:
  name: gpu-training-example
spec:
  completions: 1
  parallelism: 1
  backoffLimit: 0
  template:
    spec:
      restartPolicy: Never
      containers:
        - name: workload
          image: nvidia/cuda:12.4.1-base-ubuntu22.04
          command: ["nvidia-smi", "-L"]
          resources:
            requests:
              nvidia.com/gpu: 2
            limits:
              nvidia.com/gpu: 2
```

When you select `simulation`, the platform calculates the GPU demand and creates a simulated task without contacting Kubernetes. With a real cluster selected, the platform submits a Kubernetes workload. The cluster needs a GPU device plugin and the configured service account needs the required namespace permissions.

### Local development

Requirements: stable Rust (edition 2024), Node.js/npm, and PostgreSQL. Create the configured database schema before starting the API. A local simulation catalog can use:

```sh
cp .env.example .env
# Edit .env, set DATABASE_URL, and add the local simulation catalog:
# DB_SCHEMA=mini_ai_dev
# SIM_CLUSTERS_JSON='{"simulation":{"label":"Local simulation","schema":"mini_ai_dev","initial_nodes":{"node-a":4,"node-b":2}}}'
# Create the configured schema in PostgreSQL, for example: CREATE SCHEMA mini_ai_dev;
set -a; source .env; set +a
cargo run --locked -p mini_ai_platform
```

In a second terminal, start the Web app:

```sh
set -a; source .env; set +a
npm --prefix web ci
npm --prefix web run dev
```

Vite defaults to <http://127.0.0.1:5173>; the API listens on `127.0.0.1:8080`. `.env` is ignored by Git. Never commit database passwords, OIDC secrets, or Kubernetes credentials.

### CLI

Install the CLI from source. When using OIDC, configure a public client with the Device Authorization Grant enabled:

```sh
cargo install --path crates/cli --locked
export MINI_AI_API_URL=http://127.0.0.1:8080
export OIDC_ISSUER_URL=https://auth.example.test/realms/mini-ai
export OIDC_CLI_CLIENT_ID=mini-ai-cli

mini-ai login
mini-ai submit --cluster simulation --file examples/kubernetes/gpu-job.yaml
mini-ai status --cluster simulation --task <task-id>
mini-ai api-resources --cluster research
mini-ai get pods --cluster research -n training -o wide
mini-ai logs trainer-7 --cluster research -n training --all-containers --tail 100
```

`mini-ai submit` prints the task ID for `mini-ai status`. Kubernetes commands accept `--context` as an alias for `--cluster`. Run `mini-ai --help` for the full command list.

### Configure a real cluster

Provide the cluster catalog to the API through `KUBE_CLUSTERS_JSON`. Reference credentials by environment variable name; Kubernetes tokens and CA data stay on the server:

```sh
export KUBE_CLUSTERS_JSON='{"research":{"label":"Research","api_url":"https://k8s.example.test:6443","namespace":"training","gpu_resource":"nvidia.com/gpu","job_image":"nvidia/cuda:12.4.1-base-ubuntu22.04","token_env":"RESEARCH_K8S_TOKEN"}}'
export RESEARCH_K8S_TOKEN='set-this-in-your-local-secret-store'
```

The deployment environment provides network access and Kubernetes RBAC. Optional `node_locations` metadata places cloud regions and GPU nodes on the console map. See [`.env.example`](.env.example) for the available variables and a complete cluster entry.

### Tests and documentation

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace  # requires TEST_DATABASE_URL for an isolated test database
TEST_BIND_ADDR=127.0.0.1:0 cargo test --locked -p mini_ai_platform --test m8_recovery --test m8_concurrency
npm --prefix web test -- --run
(cd web && npx tsc --noEmit)
npm --prefix web run build
```

More details:

- [Docker Compose guide](deployment/docker/README.md)
- [Kubernetes visual guide (Chinese HTML)](docs/kubernetes-guide-zh.html) · [page preview](docs/assets/kubernetes-guide-zh-preview.png)
- [Kubernetes deployment guide](deployment/kubernetes/README.md)
- [GPU scheduling policies](docs/scheduling-policies.md)
- [Queue reasons and start-time estimates](docs/queue-estimates.md)
- [Concurrency strategies and benchmarks](docs/scheduler-concurrency.md)
- [Kubernetes integration and troubleshooting](docs/kubernetes.md)
- [Delivery document: Open challenges design rationale](docs/open-challenges-design.md)
- [Verification record](docs/verification.md)
- [K9s-inspired feature matrix](docs/k9s-parity.md)
- [Open-challenge coverage and per-item acceptance evidence](docs/mini-ai-platform-plan-v0.2.md#09-m19-open-challenge-evidence-addendum)
- [M19 integrated verification log](docs/verification.md#m19-integrated-audit)
- [Seeded scheduler policy results](tests/results/scheduler-policy-matrix-2026-12-23.json)
- [Three-strategy PostgreSQL throughput run](tests/results/scheduler-throughput-2026-12-23.txt)

Bug reports and pull requests are welcome. Please include tests with code changes, run the relevant formatting, test, and build checks, and keep local `.env` files, database credentials, and cluster tokens out of commits.

### 许可 / License

仓库目前没有 `LICENSE` 文件，尚未声明代码的开源许可。/ This repository does not currently include a `LICENSE` file or declare an open-source license.
