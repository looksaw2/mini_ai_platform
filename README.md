# Mini AI Computing Platform

用浏览器提交 GPU 任务、查看等待与节点占用，并完成或取消模拟任务。模拟集群和真实 Kubernetes 集群都能提交或上传 Job / Deployment YAML：Mock 从 Pod GPU 请求与 `parallelism` / `replicas` 计算 GPU 数并模拟调度，真实集群则创建 Kubernetes 工作负载。模拟节点可配置地点和经纬度，首页地球会显示可定位的 GPU 节点。模拟库存由 `SIM_CLUSTERS_JSON` 的初始节点配置建立，管理员可在控制台增删节点、调整容量。申请只在同一节点足额分配。默认按受理序号扫描队列，临时放不下的任务保留原位。可通过环境变量切换[选点、排队、GPU 索引、完成和刷新策略](docs/scheduling-policies.md)。

Rust/Axum 提供 HTTP，SQLx/PostgreSQL 保存任务和跨进程调度锁。提交、结束、释放和补位在同一写事务处理；节点占用与任务列表来自一份快照。React 前端走同源 `/api/v1`，Vite 开发服务通过环境配置代理。API 进程可以使用同一个 schema 互相接替。

## Workspace 结构

| Crate | 职责 |
| --- | --- |
| `platform-domain` | 任务状态、节点容量和输入规则。 |
| `platform-scheduler` | 三种选点算法、四种队列策略和确定性的平局规则。计算过程只读取领域数据。 |
| `platform-application` | 模拟任务、登录会话、Kubernetes workload 接口，以及持久化提交、重试和取消用例。 |
| `platform-postgres` | SQLx、迁移、模拟调度事务、Job 记录和会话持久化。 |
| `platform-oidc` | OIDC 协议、授权码交换、令牌和用户信息校验。 |
| `platform-kubernetes` | Kubernetes API、Job 清单、节点和 Job 状态读取。 |
| `platform-http` | Axum 路由、认证中间件、API 请求与响应。运行时接收应用层接口。 |
| `mini_ai_platform` | 读取环境配置，组装适配器并启动服务。 |
| `mini_ai_cli` | Keycloak 设备码登录，提交 workload YAML，并按任务 ID 查询状态。 |

```mermaid
graph TD
    Server[mini_ai_platform] --> HTTP[platform-http]
    Server --> PG[platform-postgres]
    Server --> OIDC[platform-oidc]
    Server --> Kube[platform-kubernetes]
    HTTP --> App[platform-application]
    PG --> App
    OIDC --> App
    Kube --> App
    PG --> Scheduler[platform-scheduler]
    Scheduler --> Domain[platform-domain]
    App --> Domain
```

模拟调度的幂等键、任务状态和容量分配仍共用 PostgreSQL 事务。Kubernetes Job / Deployment 记录的锁也覆盖同一次提交或取消。迁移保存在根目录 `migrations/`，发布二进制仍名为 `mini_ai_platform`。前端位于 `web/`。

模拟调度默认用 Best Fit 让本次分配后剩余卡数最少的节点先接任务，尽量保留完整的大节点给大任务；队列按受理顺序扫描，但暂时放不下的队首会跳过，以免小任务闲置其他节点。代价是持续到来的小任务可能延长大任务等待。

运行示例和三种算法的测试结果见[调度策略与前后端联测](docs/scheduling-policies.md)。严格 FIFO 会阻塞队尾，并串行协调同一模拟集群的写入。使用其他队列策略时，模拟调度的并发实现可通过 `SCHEDULER_CONCURRENCY_STRATEGY` 切换：`global` 保留单 guard 基线，`node` 按节点协调，`gpu` 按模拟 GPU 槽位协调。默认 `node`；细粒度模式以短周期队列重试修复锁争用产生的暂时排队。设计和可复现实测见[调度并发方案](docs/scheduler-concurrency.md)。

## 准备环境

需要 Rust 2024 工具链、Node.js 和 npm、PostgreSQL。离线 Kubernetes 清单检查需要 Python 3。浏览器验收使用 Playwright Chromium。实际复验版本见[验证记录](docs/verification.md)。

| 使用方 | 环境变量 | 值 |
|---|---|---|
| API | `DATABASE_URL` | 包含主机、端口、用户和数据库的 PostgreSQL URL；密码通过 URL 提供。支持 `application_name`、`sslmode`、`sslrootcert`、`sslcert`、`sslkey` 查询选项。 |
| API | `DB_SCHEMA` | 数据库中预先创建且该身份有使用与迁移权限的 schema；小写 ASCII 标识符。 |
| API | `BIND_ADDR` | `IP:port`；端口 0 可由系统选择。 |
| API | `SCHEDULER_CONCURRENCY_STRATEGY` | `global`、`node` 或 `gpu`；默认 `node`。基准对比时为所有 API 副本设置相同值。 |
| API | `SCHEDULER_RECONCILE_INTERVAL_MS` | 排队重试和到期检查间隔，正整数毫秒，默认 `100`。 |
| API | `SCHEDULER_PLACEMENT_STRATEGY` | `best_fit`（默认）、`first_fit`、`worst_fit`。 |
| API | `SCHEDULER_QUEUE_POLICY` | `backfill`（默认）、`strict_fifo`、`smallest_first`、`largest_first`。 |
| API | `SCHEDULER_TIE_BREAK`、`SCHEDULER_GPU_ORDER` | 节点名 `name_asc`（默认）或 `name_desc`，卡索引 `lowest_first`（默认）或 `highest_first`。 |
| API | `SIM_EXECUTION_MODE`、`SIM_TASK_DURATION_MS` | `manual`（默认）或 `timed`，定时完成从任务开始运行计时，默认 60000 毫秒。 |
| API | `SIM_GPU_RESOURCE` | `auto`（默认）或完整的资源名，如 `nvidia.com/gpu`。 |
| API | `WEB_REFRESH_INTERVAL_MS` | 默认 `0` 关闭定时刷新。设置为正数后，Web 按毫秒间隔拉取状态。 |
| Vite 开发与预览 | `WEB_HOST`、`WEB_PORT`、`API_TARGET` | 监听地址与 API 上游源地址。端口占用时报错。 |
| 集成测试 | `TEST_DATABASE_URL`、`TEST_BIND_ADDR` | 独立测试库与监听地址。测试账号需要创建、使用及清理隔离 schema 的权限；双进程夹具使用动态端口。 |
| 直接运行浏览器或代理测试 | `E2E_WEB_BASE_URL`、`E2E_API_BASE_URL`、`E2E_SIM_CLUSTER` | 同一轮独立夹具启动的 Web 和 API 地址，以及初始选中的模拟集群 ID（默认 `simulation`）。用 `cargo test -p mini_ai_platform --test web_runtime` 时由夹具注入。 |

开发和测试使用不同 PostgreSQL 数据库。先复制 `.env.example` 为本地 `.env`，填写数据库连接，再用已配置的客户端身份创建开发 schema，例如 `CREATE SCHEMA mini_ai_dev;`，并确认连接身份可迁移它。`.env` 被 Git 忽略；Rust API 和 CLI 启动时加载它，已有 shell 环境变量优先。启动 Vite 前执行 `set -a; source .env; set +a`，使 Web 进程也收到这些环境变量。不要把含密码的配置纳入版本库。

## 启动与演示

模拟演示前，启用环境变量样例中的 `SIM_CLUSTERS_JSON` 并预建所用 schema。然后从仓库根目录分别启动后端和 Web。

```sh
[ -f .env ] || cp .env.example .env
# 编辑 .env，填写 DATABASE_URL 和 DB_SCHEMA
set -a; source .env; set +a
cargo run --locked -p mini_ai_platform
```

```sh
set -a; source .env; set +a
npm --prefix web ci
npm --prefix web run dev
```

把后端启动输出中的 `LISTENING` 地址用于 `API_TARGET`，再打开 Vite 输出的页面地址。复用环境变量样例中的模拟库存时，可切换到 `simulation` 后提交 4 卡、2 卡和 1 卡任务验证排队与补位。需要直接核对模拟快照时，请求 `/api/v1/clusters/simulation/overview`。

## 容器部署

Docker Compose 与 Kubernetes 部署文件位于 [`deployment/`](deployment/)。Compose 可启动 PostgreSQL、API 和 Web；Kubernetes 清单部署 API 与 Web，并连接预先创建 schema 的 PostgreSQL。本地演示可直接按 [Compose 说明](deployment/docker/README.md) 启动三项服务，无需手工创建数据库或安装 Rust 和 Node.js。

## 提交重试

调用 `POST /api/v1/clusters/<集群 ID>/tasks` 时，可以为一次逻辑提交设置一个 `Idempotency-Key`。首次受理返回 `201`。同一个键配相同 JSON 请求体会返回 `200`、原任务 ID 和当前任务状态。对象字段顺序与 JSON 格式空白不参与比较。同一个键配不同请求体会返回 `409 IDEMPOTENCY_KEY_CONFLICT`。未提供此标头的提交仍按独立任务处理。

键和任务一同保存在该 PostgreSQL schema 内。发生客户端超时时，重试应沿用原键和请求体。[故障验收](tests/chaos/README.md)

## 运行验收

```sh
npm --prefix web ci
(cd web && npx playwright install chromium)
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
npm --prefix web run test -- --run
(cd web && npx tsc --noEmit)
npm --prefix web run build
python3 tests/test_kubernetes_manifest.py
```

`cargo test --locked --workspace` 使用专用数据库和监听配置，覆盖真实 API、单进程及双进程竞态、实例交接、Web 代理和 Chromium。仅运行纯 Rust 单测可用 `cargo test --locked --workspace --lib`。仅运行浏览器与真实代理验收可用 `cargo test --locked -p mini_ai_platform --test web_runtime -- --nocapture`。

使用 [Compose 发布版浏览器验收](deployment/docker/README.md#browser-acceptance-against-the-packaged-web-ui) 可直接验证静态页面、Nginx、API 和 PostgreSQL 的完整链路。Web 开发配置不参与静态构建，静态产物位于 `web/dist`。部署静态产物时，由服务端代理将同源的 `/api/v1` 路由到后端。

## GitHub Actions

流水线以 workspace 为 Rust 的检查范围，发布物使用 `crates/server` 构建的 API。集成验收集中在 `crates/server/tests/`，真实 Keycloak/kind 夹具在 `tests/ci/`。借鉴 [tyrchen/rust-template 的工作流](https://github.com/tyrchen/rust-template/blob/master/.github/workflows/build.yml)，按项目实际的依赖与运行方式组织检查和发布。

- [CI](.github/workflows/ci.yml) 在 PR、`main` 或 `master` 推送和手动触发时执行。依次检查 Rust 格式、Clippy、前端类型和单测，运行 PostgreSQL 与 Chromium 回归、离线 Job 模板检查，并用临时 Keycloak 和独立 kind 集群验证注册、模拟 GPU 地点、Mock YAML 调度、真实 Job / Deployment YAML 提交、幂等重放与取消。kind 使用模拟扩展资源。Chaos Mesh 故障注入继续由 [独立验收](tests/chaos/README.md) 执行。
- [Release](.github/workflows/release.yml) 由 `vX.Y.Z` 标签触发。标签须指向默认分支历史中的提交，并与 `Cargo.toml` 和 `web/package.json` 的版本一致。通过同一套 CI 后，生成 Linux x86-64、Windows x86-64、macOS Intel x86-64 和 macOS Apple Silicon arm64 的 API 与 CLI 压缩包，以及一份通用 Web 静态文件包和 `SHA256SUMS`，然后创建 GitHub Release 草稿，供人工审核发布。API/CLI 包是未签名的命令行服务程序，不是 Windows 安装器或 macOS `.app`。部署时继续从运行环境注入数据库、SSO 和 Kubernetes 配置。

GitHub 上配置受保护分支时，可把 `Rust, Web and integration tests` 设为必需检查，同时保留逐 PR 人工审批。发布产物中的 Linux API 在 Ubuntu 24.04 上构建，部署主机须提供兼容的系统运行库。

## 范围与审查

- 模拟任务可由人工结束，也支持定时完成。模拟调度保留 v0.2 的单节点整卡分配和无抢占。持续的小任务可能延长大任务等待。
- [Kubernetes 接入设计](docs/kubernetes.md)、[两卡 Job YAML](examples/kubernetes/gpu-job.yaml)和[Job 生成器](examples/kubernetes/render_gpu_job.py)描述真实集群的职责、状态与诊断。
- [一级规划 v0.2](docs/mini-ai-platform-plan-v0.2.md) · [实施与测试清单](docs/IMPLEMENT.md) · [验收索引](docs/implementation-evidence.md) · [AI 使用说明](docs/ai-usage.md) · [候选与审批](docs/review-status.md)

## 登录与集群接入

- 在 Keycloak 建立应用专用 Realm，按需启用 User registration。创建启用 Standard flow 的机密 OIDC 客户端，要求 S256 PKCE，将有效重定向 URI 设为 `APP_PUBLIC_URL/api/v1/auth/callback`。给客户端配置 Group Membership mapper，将完整组路径写入 UserInfo 中由 `OIDC_GROUPS_CLAIM` 配置的数组字段。将模拟节点管理员加入 `OIDC_ADMIN_GROUP`，注册用户默认使用普通权限。也可接入提供相同 UserInfo 声明的 OIDC 服务。
- 通过环境变量配置 OIDC、公开源地址和集群名单。正式环境的公开地址与 issuer 使用 HTTPS，前端同源反代 `/api`，保留浏览器 `Origin`。认证后的写请求必须携带正确的 `Origin`。登录事务和会话存于 PostgreSQL，会话有效期受 ID Token 到期时间限制。控制台退出会清除平台会话。
- 集群名单由管理员部署时配置。每个集群的服务账号需要对 Nodes 的 `list` 权限，以及在工作负载命名空间对 Jobs 的 `list`、`get`、`create`、`delete` 权限。可给该 Namespace 配置资源配额与 Pod 安全策略。使用环境变量注入证书和 Token，在 Token 到期前滚动更新 API 实例。
- 节点卡数读取 Kubernetes `status.allocatable` 中配置的扩展资源。默认示例资源使用 `nvidia.com/gpu`，调度、GPU 分配与进程运行由 Kubernetes 和设备插件负责。任务用集群预配置镜像，按卡数生成 GPU requests/limits。用户可操作自己提交的真实集群任务。取消调用 Kubernetes 前台级联删除，Pod 回收由 Kubernetes 异步执行。
- 模拟节点容量由 PostgreSQL 保存。运行中任务占用会阻止节点移除或缩容，调整也须保留至少一个能容纳每项已排队任务的节点。移除节点保留历史任务引用。未配置 OIDC 时仍可运行现有本地模拟流程，模拟节点管理要求管理员会话。

Keycloak 客户端配置见 [OIDC 端点与流程](https://www.keycloak.org/securing-apps/oidc-layers)，Job 与级联清理行为见 [Kubernetes Jobs](https://kubernetes.io/docs/concepts/workloads/controllers/job/)。

### CLI

CLI 使用 Keycloak Device Authorization Grant 登录。另建一个 public OIDC client，启用 Device Authorization Grant，并为它配置同样的 Group Membership mapper；不需要 client secret。API 会向同一 Realm 的 UserInfo 验证 CLI access token。给 CLI 进程配置 `MINI_AI_API_URL`、`OIDC_ISSUER_URL` 和 `OIDC_CLI_CLIENT_ID`：

```sh
export MINI_AI_API_URL=https://gpu.example.test
export OIDC_ISSUER_URL=https://auth.example.test/realms/mini-ai
export OIDC_CLI_CLIENT_ID=mini-ai-cli
cargo install --path crates/cli --locked
mini-ai login
mini-ai version
mini-ai info
mini-ai submit --cluster research --file ./deployment.yaml
# 按提交输出的 task ID 查看状态
mini-ai status --cluster research --task 8d85a735-c266-4f51-8a20-1fc30027c7af
# 浏览服务端按 RBAC 可发现的 API resources
mini-ai api-resources --context research
mini-ai get pods --context research -n training -l app=trainer -o yaml
mini-ai get pods --context research -n training --sort-by .metadata.name
mini-ai describe pods trainer-7 --context research -n training
mini-ai xray deployments trainer-api --context research -n training --depth 4
mini-ai used-by configmaps model-config --context research -n training
mini-ai events --context research -n training --field-selector type=Warning
mini-ai logs trainer-7 --context research -n training --container worker --previous --timestamps --tail 200
mini-ai exec trainer-7 --context research -n training --container worker --stdin --tty -- /bin/sh
mini-ai attach trainer-7 --context research -n training --container worker --stdin --tty
mini-ai port-forward pod/trainer-7 18080:8080 --context research -n training
mini-ai port-forward service/trainer-api 18080:80 --context research -n training
mini-ai get pods --context research -n training -w
mini-ai scale deployments trainer-api --context research -n training --replicas 3
mini-ai restart deployments trainer-api --context research -n training
mini-ai rollout history deployments trainer-api --context research -n training
mini-ai rollout undo deployments trainer-api --context research -n training --to-revision 2
mini-ai trigger cronjobs nightly --context research -n training
mini-ai cordon research-worker-1 --context research
mini-ai uncordon research-worker-1 --context research
mini-ai drain research-worker-1 --context research --force --delete-emptydir-data
mini-ai get deployments --context research -A --field-selector metadata.name=trainer
mini-ai apply --context research --file ./configmap.yaml -n training
mini-ai edit configmaps trainer-config --context research -n training
mini-ai copy configmaps trainer-config trainer-config-debug --context research -n training
mini-ai delete configmaps example --context research -n training # 会先询问确认
```

`mini-ai login` 会显示验证网址和一次性代码；CLI 保存的 token 文件权限为当前用户专用，`mini-ai logout` 会删除它。自动化环境可直接注入 `MINI_AI_ACCESS_TOKEN`。`mini-ai info` 只显示 API/OIDC 地址与认证配置提示，不打印 token。提交时会输出 `request_id`；网络结果不确定时，重试可带原来的 `--request-id`，以复用同一任务。

Kubernetes 资源命令通过同一服务端目录访问预配置集群；`--context` 是 `--cluster` 的别名。默认命名空间来自集群目录，也可用 `-n` 覆盖；集群范围资源不接受命名空间参数。`describe` 会列出对象字段和相关 Event；`xray` 展开 owner、selector 和节点关系；`used-by` 可从 Secret、ConfigMap、PVC 或 ServiceAccount 找到同 namespace 内引用它的 Pod，识别 volume、projected volume、env/envFrom 和 imagePullSecrets。`logs` 支持指定容器或 `--all-containers`、previous、timestamps、tail 和 `-f`，日志 follow 每两秒读取一次新尾部；`get -w` 使用 Kubernetes 原生 watch 流并在 API 连接到期后续接 resourceVersion；Web 资源表也可显式打开实时 watch。Web 表头可对名称、命名空间、状态和创建时间排序当前已加载项目，并通过“返回”回到上一个资源；`/` 聚焦搜索、`r` 刷新、`?` 显示快捷键、`Esc` 关闭帮助/详情或清空搜索，输入框和终端聚焦时快捷键不会触发。CLI `get --sort-by .metadata.name` 对完整查询列表升序排序。`exec` 和 `attach` 支持 stdin、TTY 和容器选择。`port-forward` 支持 Pod 和 Service 的双向 TCP 隧道；Service 端口会按 selector 解析到 Ready Pod 和对应 `targetPort`。CLI 默认只监听 `127.0.0.1`，按 `Ctrl-C` 停止，可用 `--address` 显式指定监听 IP。Web 提供 sandbox HTTP 预览，脚本和协议升级被禁用。`scale` 支持 Deployment、StatefulSet 和 ReplicaSet；`restart` 支持 Deployment、StatefulSet 和 DaemonSet；Deployment 可读取 ReplicaSet revision 历史并按 revision 或上一版本回滚；`trigger cronjobs` 从 CronJob 模板创建一次性 Job；`cordon` 和 `uncordon` 切换节点是否接收新 Pod；`drain` 先 cordon，再通过 Eviction API 驱逐符合安全条件的 Pod，并最多等待 60 秒确认 Pod 删除。非控制器管理的 Pod 需要 `--force`，含 `emptyDir` 的 Pod 需要 `--delete-emptydir-data`；静态 Pod、DaemonSet Pod 和终态 Pod 会跳过，PDB 阻止的 Pod 会在结果中报告。`apply` 使用 Kubernetes server-side apply；`edit` 先读取对象、从 `VISUAL` 或 `EDITOR` 打开临时 YAML，编辑器命令以参数形式启动不经 shell，保存后再 server-side apply；未修改时不发送写请求。`copy` 读取对象、移除状态和服务端管理字段，再用新名称通过 server-side apply 创建副本。`delete` 先显示交互确认；脚本场景可显式加 `-y`。当前 Web/CLI 的 K9s 覆盖进度和未完成项见 [功能矩阵](docs/k9s-parity.md)。

Web 资源表支持当前已加载页的多选和批量删除，失败项会保留为选择状态；CLI 可用 `mini-ai delete configmaps first second --context research -n training` 一次删除多个同类资源，并在不带 `-y` 时先确认名称列表。每个对象仍用 UID 前置条件删除。跨分页选择和批量编辑暂未实现。

`auth can-i VERB RESOURCE[/SUBRESOURCE]` 使用 Kubernetes `SelfSubjectAccessReview` 检查单项权限；`auth can-i --list` 用 `SelfSubjectRulesReview` 列出命名空间内有效的资源规则。两项查询都检查服务端预配置的集群凭证，不会把 Web 登录用户冒充成 Kubernetes 用户。

### 部署时注入集群目录

| 环境变量 | 配置 |
| --- | --- |
| `SIM_CLUSTERS_JSON` | 模拟集群目录，每项包含 `label`、`schema`，以及可选的 `provider`、`region`、`initial_nodes` 和 `node_locations`。每个模拟集群使用同一个 `DATABASE_URL` 下的独立 PostgreSQL schema。 |
| `KUBE_CLUSTERS_JSON` | Kubernetes 集群目录，每项包含 `label`、`api_url`、`namespace`、`gpu_resource`、`job_image` 和 `token_env`，以及可选的 `provider`、`region`、`node_locations`、`resource_aliases`、`resource_columns`、`ca_pem_env`、`scheduler_name`、`job_command`、`job_args`、`request_timeout_seconds`、`job_backoff_limit` 和服务端强制的 `read_only`。 |

- 两份目录的键是稳定的集群 ID，须全局唯一。前端侧边栏从 API 取目录。真实集群的地址、证书和 Token 仅由后端读取。提供商和地域是显示信息，可分别填 `alicloud`、`aws`、`volcengine` 或自定义名称。后端使用 Kubernetes API 和 Kubernetes RBAC。部署环境需要访问目标 API Server。可通过环境变量引用 Kubernetes ServiceAccount Bearer Token，并按有效期滚动更新凭据。各云的网络入口由部署方配置。[阿里云 ACK](https://www.alibabacloud.com/help/en/ack/ack-managed-and-ack-dedicated/user-guide/access-clusters) · [AWS EKS](https://docs.aws.amazon.com/us_en/eks/latest/userguide/cluster-endpoint.html) · [火山引擎 VKE](https://docs.volcengine.com/docs/vke/connecting-to-a-cluster?lang=zh)
- `resource_aliases` 是可选的 GVR 短名映射，例如 `{"pp":"v1/pods","dep":"apps/v1/deployments"}`。core 资源可用 `v1/pods`，分组资源使用 `group/version/resource`。服务端只向 discovery 中实际存在的 GVR 添加别名；与集群资源名、Kind 或已有短名冲突的配置会忽略。Web 资源选择器显示别名，CLI 的 `get`、`describe`、`logs` 等资源参数按同一 discovery 短名解析。
- `resource_columns` 可选地按 GVR 为 Web 与 CLI 配置同一组表格列，例如 `{"v1/pods":[{"name":"NODE","path":".spec.nodeName","width":24,"align":"left"},{"name":"IMAGE","path":".spec.containers[0].image","width":48,"align":"center"},{"name":"UID","path":".metadata.uid","hidden":true}]}`。自定义列存在时替换默认列；列可带 `namespace`，选中该命名空间时使用匹配列组，否则使用无 `namespace` 的全局列组；没有全局列组时沿用默认列。Web 的“宽表格”和 CLI `get -o wide` 会显示标准扩展列及自定义的 `wide:true` 列；`always_visible:true` 可让 wide 列同时出现在窄表格。路径支持对象字段和数字数组索引，缺失值显示为 `-`；width 为 1–128，align 为 `left`、`center` 或 `right`，hidden 默认为 false。路径无效、同一列组内列名重复、列组全部隐藏、宽度或对齐值无效会拒绝启动。
- 模拟集群的 schema 由部署方预建。首次绑定时，`initial_nodes` 为没有节点和任务的 schema 指定启动库存。之后库存、任务、幂等键和调度锁都在该集群的 schema 中，重启保留管理员调整与历史。
- 模拟集群管理员可在侧栏的节点管理器粘贴或上传 `mini-ai-platform/v1`、`kind: SimulatedNode` YAML，设置 `metadata.name`、`spec.gpuCapacity` 和可选的 `spec.location`。例如：

  ```yaml
  apiVersion: mini-ai-platform/v1
  kind: SimulatedNode
  metadata:
    name: gpu-worker-seattle
  spec:
    gpuCapacity: 4
    location:
      label: Seattle
      region: us-west-2
      zone: us-west-2a
      latitude: 47.61
      longitude: -122.33
  ```

  真实集群节点不能从控制台编辑，GPU 容量从 Kubernetes 读取。
- Web/CLI 通用资源列表、详情和写入使用运行环境配置的 Kubernetes ServiceAccount；应用 YAML 需要对应资源的 `create` 与 `patch` 权限，删除需要 `delete`，读操作需要 `get` / `list`，实时 watch 还需要 `watch`，读取 Pod 日志需要 `get` `pods` 与 `get` `pods/log`。Pod exec/attach 需要 `pods/exec` 或 `pods/attach` 的 `get`、`create`；Pod 端口转发需要 `pods/portforward` `create`，Service 端口转发还需要 `services` 和 selector 命中的 `pods` 的 `get` / `list`。节点 cordon/drain 需要 nodes `patch`、集群范围 pods `list`，以及 core API group 的 `pods/eviction` `create` 权限。生产环境应按目标 namespace 与实际资源范围配置最小 RBAC。
- `node_locations` 是按节点名配置的地点对象，包含 `label` 和可选的 `region`、`zone`、`latitude`、`longitude`。真实集群会读取 Kubernetes 的 region / zone 标签；经纬度从 `node_locations` 注入。管理员也可在模拟节点编辑器中维护地点。没有坐标的 GPU 节点会列在地球旁边，但不会被放到猜测的位置。
- 模拟和 Kubernetes 模式都支持粘贴或上传单个 `.yaml` / `.yml` 文件，内容须为一个带 GPU 请求的 `batch/v1 Job` 或 `apps/v1 Deployment`，文件不能超过 128 KiB。Mock 只计算该清单的 GPU 需求并创建模拟任务，不会联系 Kubernetes API。真实集群会锁定 namespace、生成自己的对象名与关联标签，并将工作负载保存到 PostgreSQL，保证相同请求重试复用同一对象。真实集群拒绝特权容器、host network / PID / IPC、hostPath、Secret 挂载或引用、节点直绑和自选 ServiceAccount。取消 Deployment 会以前台级联删除它及其 Pod。每个集群凭据至少需要读取节点与 namespace 中的 Jobs、Deployments，并创建、删除这些工作负载。
- 未设置 `SIM_CLUSTERS_JSON` 或设为空对象时，不创建模拟集群和示例库存。部署升级时请将原模拟集群的 ID 和 schema 放入目录。迁移只清理没有绑定、没有任务且精确匹配旧示例的节点，已绑定库存和历史数据会保留。通过 `SIM_LEGACY_CLUSTER_ID` 显式指定模拟集群，可继续使用旧的无集群前缀 API。通过 `DEFAULT_CLUSTER_ID` 可指定侧边栏初始集群。

| 运行参数 | 环境变量与默认值 |
| --- | --- |
| 每个 PostgreSQL schema 连接池 | `DB_POOL_MAX_CONNECTIONS=10`、`DB_POOL_ACQUIRE_TIMEOUT_SECONDS=30`、`DB_POOL_IDLE_TIMEOUT_SECONDS=600`、`DB_POOL_MAX_LIFETIME_SECONDS=1800` |
| 模拟调度并发与队列重试 | `SCHEDULER_CONCURRENCY_STRATEGY=node`、`SCHEDULER_RECONCILE_INTERVAL_MS=100`；方案含义和基准命令见[调度并发方案](docs/scheduler-concurrency.md) |
| OIDC | `OIDC_HTTP_TIMEOUT_SECONDS=10`、`OIDC_LOGIN_TTL_SECONDS=600`、`OIDC_SESSION_TTL_SECONDS=3600`、`OIDC_GROUPS_CLAIM=groups`。会话仍受 ID Token 到期时间限制。 |
| Kubernetes | `KUBE_HTTP_TIMEOUT_SECONDS=10`。也可在各集群 JSON 中单独设置 `request_timeout_seconds`。Job 失败重试次数通过每个集群的 `job_backoff_limit` 配置，默认 0 次。 |
| Vite 开发与预览 | 两种模式都读取 `WEB_HOST`、`WEB_PORT` 和 `API_TARGET`。`API_TARGET` 填 API 服务源地址，例如 `http://127.0.0.1:8080`。纯静态构建不写入部署地址，部署时由同源反向代理转发 `/api`。 |

将配置从 [环境变量样例](.env.example) 注入相应的进程，修改后重启进程。

### Keycloak 和 kind 验收

使用启用自助注册的测试 Realm、上述管理员账号以及一个专用 kind 工作负载命名空间。验收集群需要两个节点分别暴露 4 和 2 单位的测试扩展资源，工作负载镜像须能启动长运行进程。测试会注册测试账号，并创建和清除 Job 与 Deployment。如果集群在 `KUBE_CLUSTERS_JSON` 配置了 `scheduler_name`，可设置 `E2E_SCHEDULER_NAME` 以核对创建的工作负载实际使用的调度器。设置 `E2E_WEB_BASE_URL`、`E2E_ADMIN_USERNAME`、`E2E_ADMIN_PASSWORD`、`E2E_KUBECTL`、`E2E_KUBECONFIG`、`E2E_JOB_NAMESPACE`、`E2E_JOB_CLUSTER` 和 `E2E_GPU_RESOURCE` 后，从 `web/` 执行下面的验收命令。如果测试集群设置了非默认重试次数，通过 `E2E_JOB_BACKOFF_LIMIT` 提供预期值。

```sh
npx playwright test tests/e2e/console.spec.ts --trace off
```
