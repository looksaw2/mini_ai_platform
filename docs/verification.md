# 交付候选复验

首次干净副本发现两套 Web 验收争用 Vite 项目锁。修复后重新从 Git 检出，按下表全量复验。复验源码与文档基线 `7583a91bc3b2e0880ae99927928ee8c2a3ddc41d`。该历史交付 ref 为 `codex/docs/handoff`。当前候选见[交付清单](handoff.md)。

## 调度策略与发布版浏览器联测

实现基线为 `b110211`，浏览器验收随后改为调用所选集群的接口。默认 Compose 没有启用旧版无集群前缀的路由。原测试读取 `/api/v1/overview` 得到 404，而 `/api/v1/clusters/simulation/overview` 返回 200。现在页面请求和独立核对请求都使用带集群 ID 的接口。

从干净检出按 [Compose 说明](../deployment/docker/README.md) 构建 API 和 Web 镜像。两套独立项目使用各自的临时凭据、数据库卷与随机本地端口。Chromium 通过 Nginx 访问发布版页面，结束后用 psql 检查 `tasks` 和 `simulated_gpus`。

| 场景 | 页面与接口 | 数据库读回 |
|---|---|---|
| 默认模拟集群 | 4、2、1 卡排队补位，另一个标签页重复完成和取消，过期操作返回 409 | 4 卡和 1 卡已完成，2 卡已取消。node-a、node-b 分别占用 0/4、0/2。 |
| 自定义集群 `qa-sim` | First Fit、严格 FIFO、150 ms 刷新、Deployment 使用 `vendor.test/accel` | 首个 2 卡任务已完成，后续 4、1、1 卡运行。两台节点分别占用 4/4 和 2/2。 |

[策略对比](scheduling-policies.md) 记录双 API 吞吐和碎片测试。独立的 Keycloak 与 kind 夹具通过六个浏览器场景，覆盖普通账号、管理员节点操作、模拟清单以及真实 Job 和 Deployment 的创建、重放与取消。CLI 重试同一请求只创建一个 Job。kind 节点使用 4 和 2 单位模拟扩展资源。

## 历史基线环境

Rust/Cargo 1.100.1，Node.js 26.13.0，npm 11.20.0，PostgreSQL 17.11，Python 3.14.10，PyYAML 6.0.5。使用 Playwright 自带 Chromium。专用 PostgreSQL 测试库与开发环境隔离，每个用例创建及清理独立 schema。测试由 `TEST_DATABASE_URL` 与 `TEST_BIND_ADDR` 注入；程序启动的配置和浏览器测试地址均由夹具传递。

## 执行记录

| 命令 | 实际结果 |
|---|---|
| `npm --prefix web ci` | 从锁文件安装成功。 |
| `cargo fmt --check` | 通过。 |
| `cargo test --locked -- --nocapture` | 60 项 Rust 单元与集成测试通过。包含真实 PostgreSQL、真实 HTTP、单进程和双进程 T9a/T9b、后端及 Web T12a、T12b、T1–T11 和浏览器。 |
| `cargo clippy --locked --all-targets -- -D warnings` | 通过。 |
| `npm --prefix web run test -- --run` | 7 个文件、24 项 Web 单测通过。 |
| 在 `web/` 中运行 `npx tsc --noEmit` | 通过。 |
| `npm --prefix web run build` | 静态构建通过。Web T12a 也验证了加载外部部署值前后产物不含部署标记。 |
| `python3 tests/test_kubernetes_manifest.py` | 2 项离线清单检查通过。 |

### 关键观测

- **T9a/T9b** 每个用例都先观察到两个写请求进入同一个 PostgreSQL guard 锁的等待链。T9a 两次 201，只有一项取得末卡；T9b 一次 200、一次 409，反向冲突拿到已确认终态，原任务落点保留历史含义且只有候补继续占用资源。通过独立 SQL 核对任务与节点，两个用例均覆盖单实例和双进程。
- **T12a** 后端逐项验证缺参、空值、非法值和目标 schema 不存在。配置指定的 schema 有可识别任务，另一个 schema 保持原记录。Web 验证同源代理、严格端口、禁止隐式加载 `.env`、静态包缺环境可构建且不嵌入部署值。
- **T12b** 两个独立进程的测试 PID 分别为 475539、475687，各自在不同空目录启动，共用同一隔离 schema。A 提交后启动 B。B 完成原 4 卡任务，两个进程读回同一结果。停止 A 后，B 能取消原 2 卡任务，最终 A 节点占 1 卡、B 节点空闲。
- **浏览器** 从空库提交 4、2、1 卡，验证等待及补位，完成和取消后逐项与后端直连接口对照。独立会话改变任务状态后，陈旧页面收到真实 409 并刷新。
- **M7** Job 清单结构、任务标签和两卡扩展资源通过离线检查。状态条件、断线重列和 Pending 场景按设计文档走查。
- **M8 历史候选** 独立分支 `codex/feat/recovery` 的候选 `fc72ae23f9d702a3ef3bcc43b0620853e7d20258` 曾通过重启、压力和 P0 并发复验。之后将两个验收用例迁移到当前 workspace，以本节的 M8 integrated verification 记录为准。

最终交付绑定用户审定的远端版本，审批和访问核验见[交付清单](handoff.md)。

## 分支候选复验

逐 PR 审阅时，以每组分支自己的候选和证据为准。M2–M4 收进了真实查询重叠期间、独立 SQL 与 schema 隔离的断言。M5–M6 收进了 Vite 测试临时项目隔离的修复，因此两个候选都重新在独立检出中执行。

| 节点 | 本地候选 SHA | 复验结果 |
|---|---|---|
| M1 | `fbe437e7deaa9961b3a0d696573da88febd85c46` | `cargo test --locked --lib`，18 项通过。 |
| M2–M4 | `14ca5ae2611efbb1f7e3a62f5cb2e1db69f291c9` | `cargo test --locked` 51 项通过，Clippy 通过。包含 T9a、T9b 的单／双进程、后端 T12a 和 T12b。 |
| M5–M6 | `4a263a4093a363a463278e1048afad8c036d7a34` | 60 项 Rust 测试通过，含真实 Chromium 和 Web T12a；24 项 Web 单测、Clippy、TypeScript 检查和静态构建通过。 |
| M7 | `972352af2a93d269e113ed6633f2af1ea55d6c6e` | 两项离线 Kubernetes YAML 检查通过。 |
| M8 历史候选 | `fc72ae23f9d702a3ef3bcc43b0620853e7d20258` | 原始重启/压力场景通过；当前主线复验见下面的 M8 集成记录。 |

## M8 进程重启与混合负载复验

将历史 M8 验收迁入当前 Rust workspace，避免它只存在于未合入的旧分支。测试使用隔离 PostgreSQL schema 和两个不同 API 子进程，不依赖进程内状态。改动在 [PR #15](https://github.com/looksaw2/mini_ai_platform/pull/15)；用例分别位于 `crates/server/tests/m8_recovery.rs` 与 `crates/server/tests/m8_concurrency.rs`。

| 验收 | 实测结果 |
|---|---|
| `m8_process_restart_preserves_queue_and_resumes_backfill` | 提交 4、2、4、1 卡任务，确认两个等待项；杀掉 API 子进程并用同一 PostgreSQL schema 启动新 PID。任务 ID、状态、节点和占用恢复一致；完成首个任务后，等待中的 4 卡任务获得 node-a，1 卡任务仍等待。 |
| `m8_mixed_load_preserves_gpu_capacity_and_task_identity` | 固定 seed `46675`，8 客户端各 32 次操作，共 256 次；152 次提交、57 次结束成功、47 次预期冲突。每次操作后核对任务 ID 唯一性、运行任务单节点归属、4/2 卡上限和 API 节点占用一致性；0 项不变量失败。 |
| Rust workspace | `cargo test --locked --workspace -- --test-threads=1`：283 passed、0 failed、4 ignored（2 项需 kind controller，2 项手工基准）。 |
| Rust 静态检查 | `cargo fmt --all -- --check` 与 `cargo clippy --locked --workspace --all-targets --all-features -- -D warnings` 通过。 |
| Web 回归 | `npm --prefix web ci` 通过、0 vulnerabilities；Vitest 100/100、TypeScript 检查和生产构建通过。 |

M8 是原 v0.2 的 P1 计划；该独立 PR 不改变 M0–M19 编号或依赖。

## M10 用户追加范围复验

本节记录独立分支 `codex/implement/m10-console-clusters` 的实现提交 `0cdc8a212727a654d5779ed8e269bbee4956afc3`；该分支已通过 [PR #1](https://github.com/looksaw2/mini_ai_platform/pull/1) 合入 `main`，合并提交为 `0f447a7`。M10 以 M2–M7 已在 main 为前置，不改变 M0–M9 编号。

| 检查 | 实际结果 |
|---|---|
| `cargo fmt --all -- --check` | 通过。 |
| `TEST_DATABASE_URL=postgresql://postgres:test@127.0.0.1:32786/mini_ai_ci TEST_BIND_ADDR=127.0.0.1:0 cargo test --locked --workspace` | 83 项 Rust 测试通过，使用隔离 PostgreSQL。 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | 通过。 |
| Web 单测、TypeScript 检查、生产构建 | 8 个测试文件、35 项通过；`npx tsc --noEmit` 和 `npm run build` 通过。 |
| `python3 tests/test_kubernetes_manifest.py` | 2 项检查通过。 |
| `bash tests/ci/console-e2e.sh` | 隔离 PostgreSQL、Keycloak 26.8.3、kind v1.37.0、kubectl 和 BusyBox 下，6 项 Playwright 浏览器测试通过；CLI YAML 提交、同请求重放、状态查询和仅创建一个 Job 的验收通过。 |

端到端验收以实际 API 和 PostgreSQL 记录核对同一请求重试未产生重复任务；kind 里的 GPU 是模拟 extended resource，用于验证 Kubernetes 工作流，不代表已连真实 GPU 或生产云集群。PR #1 已经用户审批并合入主线。

## K9s Web/CLI 核心版复验

分支 `codex/k9s-web-cli-parity` 在本机隔离 PostgreSQL、Keycloak 26.8.3 和 kind v1.37.0 下复验。当前工作树增加宽表格后再次运行了全量 Rust/Web 回归与隔离 kind 验收：

| 检查 | 实际结果 |
|---|---|
| `TEST_DATABASE_URL=... TEST_BIND_ADDR=127.0.0.1:0 cargo test --workspace` | 180 项 Rust 单元与集成测试通过，1 项手工吞吐基准按设计忽略。 |
| `cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo fmt --all -- --check` | 通过。 |
| Web `npm test -- --run`、`npx tsc --noEmit`、`npm run build` | 81 项 Web 单测通过；类型检查和生产构建通过。 |
| `bash tests/ci/console-e2e.sh` | 本轮隔离 kind 完整 Playwright 11/11 通过，浏览器实测资源返回、`/` 搜索、`r` 刷新、`?` 帮助及批量删除两个 ConfigMap；双容器 Pod 日志读回包含 `app` 和 `sidecar`，Web 资源选择器显示配置短名 `pp`。CLI 全套 acceptance 通过，实际用 `--sort-by .metadata.name` 排序筛选的 ConfigMap 结果；批量删除先拒绝确认并核实对象仍在，再用单个 `delete -y` 命令删除两个 ConfigMap；同时验证 `get pp`、`--all-containers` 日志及 `auth can-i --list`。 |

新增 RBAC 查询通过 Kubernetes `SelfSubjectAccessReview` 检查服务端预配置的集群凭证；它不模拟 Web 登录用户的 Kubernetes 身份。Pod `--all-containers` 先读取 Pod spec 再逐容器查询日志；`resource_aliases` 由 API discovery 同时提供给 Web 与 CLI。资源排序、导航历史、默认键盘快捷键和多对象删除通过单测和真实 kind 浏览器/CLI 联测。完整 K9s 功能差异仍以 [功能矩阵](k9s-parity.md) 为准。

本次继续扩展 XRay：Web 和 CLI 可请求 1–4 层关系深度，服务端以无状态 BFS 递归展开 owner、selector 命中资源和 Pod/Node 关系，最多返回 200 个关联对象，并在结果达到上限或 RBAC 阻止子查询时返回 warning。kind e2e 用真实 Deployment 资源验证 Web 选择深度 4 后显示 ReplicaSet、Pod、Node；CLI 同样输出完整 Deployment → ReplicaSet → Pod → Node 链路。资源浏览器 e2e 还使用随机 label 和 `metadata.name` field selector 并核对 Kubernetes API 只返回目标 ConfigMap。整个控制台脚本重新运行通过：11 项 Playwright 测试通过，随后 CLI 验收通过，脚本退出码为 0，并清理本轮创建的 kind 集群和数据库 schema。

### K9s Custom Views 自定义列与宽表格

每个集群可在 `KUBE_CLUSTERS_JSON.<cluster>.resource_columns` 按 GVR 配置 `{name,path,namespace,width,align,hidden,wide,always_visible}` 列定义。平台 discovery 将定义同时返回给 Web 和 CLI；选中 namespace 的专属列组优先于全局列组，未匹配时使用全局列组；没有全局列组时沿用默认列。width 限制 1–128，align 支持 `left`、`center`、`right`，hidden 列不会渲染；`wide:true` 仅在宽表格中显示，`always_visible:true` 在窄表格中保留；字段路径支持对象字段和数字数组索引。Web 提供宽表格切换，CLI 支持 `get -o wide`；宽表格会添加资源类型对应的常见额外列。运行时热加载仍未实现。

| 检查 | 实际结果 |
|---|---|
| `cargo test -p platform-kubernetes -p platform-http -p mini_ai_cli --lib` | 当前相关测试 87 项通过，含 namespace 列组优先级、全局 fallback、GVR/JSON 路径与列属性配置校验、wide/always-visible 显示规则、默认宽表格列、重复列名拒绝、CLI 数组索引和格式渲染。 |
| Web `npm test -- --run`、`npx tsc --noEmit`、`npm run build` | 81 项 Web 单测通过，类型检查和生产构建通过。 |
| kind `E2E_GREP='Kubernetes resource browser discovers' bash tests/ci/console-e2e.sh` | 1 项 Web e2e 和完整 CLI acceptance 通过；两端读取相同 `v1/configmaps` 列配置，在 `console-jobs` 选择 namespace 专属列组，浏览器核对 `OWNER` 宽度 `24ch`、右对齐、窄表格隐藏 `WIDE`，切到宽表格后显示它且隐藏列和全局列不存在；CLI 默认表格省略 `WIDE`，`get -o wide` 显示 `NAME / OWNER / WIDE` 并省略 HIDDEN/GLOBAL。整个 CLI acceptance 通过，临时 kind 集群和 schema 已清理。 |

自定义列属性单测验证宽度与右对齐、隐藏列不出现在浏览器表格或 CLI 输出、JSON discovery 保留列属性；kind e2e 使用同一列配置核对 OWNER 样式以及隐藏列不存在。

### K9s UsedBy 资源反查

Web 与 CLI 通过同一无状态 API 查询被资源引用的 Pod。支持 Secret 的普通/投射 volume、容器 env/envFrom 和 imagePullSecrets；ConfigMap 的 volume/projected/env/envFrom；PVC volume claim；ServiceAccount（含省略时默认的 `default`）。查询限定在资源 namespace，最多扫描 200 个 Pod，结果携带关系节点，分页截断及 RBAC 不足会返回 warning。CLI 命令为 `mini-ai used-by RESOURCE NAME --cluster ID [-n NAMESPACE]`。

| 检查 | 实际结果 |
|---|---|
| `cargo test -p platform-http -p mini_ai_cli --lib` | 57 项通过；HTTP 单测覆盖 Secret、ConfigMap、PVC、ServiceAccount 的引用路径及默认 ServiceAccount，CLI 单测覆盖命令解析。 |
| Web `npm test -- --run` | 77 项通过，新增 ConfigMap 使用 Pod 的按钮、结果渲染与 API 参数测试。 |
| `cargo fmt --all -- --check`、`cargo clippy -p platform-http -p mini_ai_cli -p mini_ai_platform --all-targets -- -D warnings` | 通过。 |
| Web `npx tsc --noEmit`、`npm run build` | 类型检查和生产构建通过。 |
| 隔离 kind `E2E_GREP='Kubernetes resource browser discovers'` | Web 1/1 通过；CLI acceptance 全套通过，实际创建挂载 ConfigMap 的 Pod 后，CLI `used-by` 返回该 Pod，浏览器也核对同一关联。临时集群和 schema 已清理。 |

随后执行 `cargo test --workspace` 全套回归：177 项通过、1 项手工吞吐基准忽略；Web 78 项通过。kind 验收使用 `/tmp/mini-ai-e2e-tools/kubectl` v1.37.0，下载文件通过官方 SHA-256 校验；没有改动预先存在的 kind 集群或 PostgreSQL 容器。

## M16 队列原因与开始时间估算

分支 `codex/implement/m16` 为 queued 任务返回有类型的阻塞原因、预计开始时间、置信度和是否使用回退时长。PostgreSQL 持久化 queued/start/terminal 时间、用户提交的运行时提示、最近实际运行的 GPU resource/model；快照按当前 node pool、队列策略和近期运行历史回放，不使用进程内缓存。Web 与 CLI 显示同一 API 字段。定时执行器时长、用户提示和 exact resource/model/GPU 数历史中位数优先于环境回退值；`QUEUE_ETA_MIN_HISTORY`、`QUEUE_ETA_HISTORY_LIMIT`、`QUEUE_ETA_FALLBACK_RUNTIME_MS`、`QUEUE_ETA_CONTENTION_TTL_MS` 均有启动范围校验。

| 验收 | 实际结果 |
|---|---|
| `TEST_DATABASE_URL=... TEST_BIND_ADDR=127.0.0.1:0 cargo test --locked --workspace` | 全部非忽略 Rust 单元/集成测试通过；4 项按现有标记忽略（2 项需 kind，2 项为手工基准）。包含 PostgreSQL 迁移、双进程锁、真实 API 和 Web 生命周期/策略浏览器验收。 |
| `cargo fmt --all -- --check`、`cargo clippy --locked --workspace --all-targets --all-features -- -D warnings` | 通过。 |
| `cargo test -p platform-scheduler --test queue_estimates` | 13 项通过，覆盖五种 reason、单节点/异构池边界、down node、Strict FIFO、老化、backfill 预留、历史中位数、timed/manual fallback 与数值溢出。 |
| PostgreSQL HTTP 任务测试 | 25 项通过；核对提交的 runtime estimate、queued reason/ETA/confidence、数据库 run/terminal 时间字段，以及 recent completed GPU bucket 的历史中位数。 |
| Web `npm test -- --run`、`npx tsc --noEmit`、`npm run build` | 97 项单测通过；类型检查与生产构建通过，含 runtime 提示输入校验和队列表格原因/ETA/LOW fallback 说明。 |
| 保存 workload trace 重复 5 次 | HIGH 定时场景绝对误差 34–40 ms（验收上限 100 ms + 25 ms reconcile tick）；LOW 手动完成/fallback 场景误差 8–15 ms（上限 75 ms + 10 ms tick）。两档置信度的观测均在验收窗口内。 |

完整命令、PostgreSQL 测试环境和剩余回归结果随 M16 PR 一并列出。这里的 ETA 是按当前状态反复计算的估计点，不构成完成时限保证。

## M17 任务筛选、分页和详情

Web 与 CLI 现在通过数据库分页 API 查询任务历史；筛选支持状态、名称、节点、GPU 资源、型号和创建时间，排序字段使用服务端白名单，游标按排序值与任务 ID 稳定续页。详情包括 GPU 分配、排队原因/ETA、Kubernetes UID 与 generation、执行尝试和状态变更。列表读 PostgreSQL 中最近确认的状态，因此 Kubernetes 提交和取消期间会如实短暂显示“等待中”或“取消中”，待后台观测确认后刷新为最终状态。

| 验收 | 实际结果 |
|---|---|
| `TEST_DATABASE_URL=... TEST_BIND_ADDR=127.0.0.1:0 cargo test --locked --workspace` | 全部启用的 Rust workspace 测试通过；4 项按设计忽略（2 项需要专用 kind controller 环境，2 项是手工基准）。涵盖模拟与 Kubernetes 的各项过滤、排序白名单、插入期间的游标连续性、空结果、无效游标、无会话拒绝、详情 404 和状态历史。 |
| `cargo fmt --all -- --check`、`cargo clippy --locked --workspace --all-targets --all-features -- -D warnings` | 通过。 |
| Web `npm test -- --run`、`npx tsc --noEmit`、`npm run build` | 13 个测试文件、100 项通过；类型检查和生产构建通过。 |
| `bash tests/ci/console-e2e.sh` | 隔离 kind/Keycloak/PostgreSQL：Playwright 11/11 通过；CLI 全套验收通过。浏览器实际提交并取消 Job 与 GPU Deployment YAML；CLI 对 Job 提交、相同 request ID 重放、`tasks list` 和 `tasks describe --json` 读取数据库记录，确认只有一个 Job。脚本退出码为 0，清理临时集群和 schema。 |
| Kubernetes 查询计划检查 | 5,000 行合成任务数据上运行 `EXPLAIN` 并刷新统计信息，确认常见任务列表/筛选查询使用新增的状态、时间、资源、名称与节点索引。 |

kind 使用可调度的模拟 extended resource，不代表真实 GPU 性能或生产集群验证。M17 已通过 PR #11 经用户审批并合入主线。

## M18 健康检查与 Prometheus 指标

`/livez` 独立于 PostgreSQL；`/readyz` 要求启动迁移已完成且 PostgreSQL 在 `HEALTH_DB_TIMEOUT_MS` 时限内应答 `SELECT 1`。`/metrics` 默认启用，可通过环境变量停用或改路径；平台 API 导出任务队列、GPU 容量/占用、队列等待、HTTP 请求、冲突和 Kubernetes outbox 指标。每个 PostgreSQL 集群的任务数、GPU 槽位和 outbox 指标在同一只读 repeatable-read 快照中读取。真实 Kubernetes GPU 统计从 Node allocatable 读取容量、从绑定到节点的受管 Pod GPU 请求读取占用，并按已发现的节点型号汇总。控制器在独立 9090 端口导出 reconcile/watch 错误计数。

| 验收 | 实际结果 |
|---|---|
| `TEST_DATABASE_URL=... TEST_BIND_ADDR=127.0.0.1:0 cargo test --locked --workspace` | 270 项通过，4 项按设计忽略（两项需要 kind，两项为手工基准）。含新健康指标 HTTP 验收、PostgreSQL 状态核对、16 个并发提交与 GPU 槽位核对、outbox 重试指标、动态抓取路径，以及 Kubernetes Pod/Node 型号分组测试。 |
| `cargo fmt --all -- --check`、`cargo clippy --locked --workspace --all-targets --all-features -- -D warnings` | 通过。 |
| `cargo build --locked --release -p mini_ai_platform -p platform-controller` | API 与 controller release 构建通过。 |
| `python3 tests/test_kubernetes_manifest.py`；Kubernetes/Compose YAML 解析；`docker compose --env-file deployment/docker/compose.env.example -f deployment/docker/compose.yaml config --quiet` | 离线 manifest 检查 2/2 通过；全部清单解析和 Compose 展开通过。 |
| PostgreSQL-backed HTTP metrics tests | 3/3 通过：startup false/true、数据库不可用及恢复、metrics 开关/自定义路径、模拟 GPU 6/4、提交期间抓取和最终 SQL/槽位一致性、远端任务/outbox backlog，以及不输出任务 ID/名称。 |

M18 原 PR 的环境没有可用 Kubernetes context，因此当时只覆盖了 controller scrape router。M19 后续通过 `tests/ci/controller-kind-acceptance.sh` 在干净 kind 集群部署两个 controller 副本，并从 controller Service 端口转发实际抓取 `/metrics`，断言 `mini_ai_controller_ready 1` 和 reconcile error counter；该遗漏已闭环。

## M19 开放挑战集成验收

本节记录 M19 集成候选上原题 A1–D5 全部 19 项开放挑战的复验。PR #14（`codex/implement/m19`，以 M18 为前置）已逐项审查并合入 `main`，合并提交为 `c661525a46af985d59fbfec7c9a6a93fc0c914e6`。依赖顺序为 PR #10（M16）→ #11（M17）→ #13（M18）→ #14（M19）。PR #14 的 5 个 GitHub Actions 检查均通过。kind 集群仅模拟 GPU extended resource，不代表物理 GPU 或云生产集群。

| 验收 | 实测结果 |
|---|---|
| Rust 格式、Clippy、全 workspace | `cargo fmt --all -- --check` 与 `cargo clippy --locked --workspace --all-targets --all-features -- -D warnings` 通过；隔离 PostgreSQL 下 `cargo test --locked --workspace -- --test-threads=1` 共 281 passed、0 failed、4 ignored（2 项需 kind controller、2 项手工基准）。 |
| Web 依赖、测试、类型检查、生产构建 | `npm --prefix web ci` 通过且报告 0 vulnerabilities；`npm test -- --run` 13 个测试文件、100 passed；`npx --no-install tsc --noEmit` 与 `npm run build` 通过。 |
| Compose clean E2E | `bash tests/ci/compose-e2e.sh` 从新建 PostgreSQL volume 构建并启动 API/Web，readiness、metrics、Web health 与 Playwright 2/2 通过；脚本清理自己创建的 Compose 项目。 |
| Keycloak、真实 kind Web/CLI E2E | `bash tests/ci/console-e2e.sh` 在隔离 PostgreSQL、Keycloak 26.8.3 和 kind v1.37.0 上 Playwright 11/11 通过；CLI 完整 acceptance 通过。覆盖注册权限、模拟节点编辑、YAML、Job/Deployment 幂等重放和取消、资源浏览器、Web workload port-forward；脚本清理集群与测试 schema。 |
| Controller kind 与 DB outbox | `tests/ci/controller-kind-acceptance.sh` 通过：两 controller 副本、Job/Deployment reconcile、重启与取消；从 controller Service 端口转发实际 scrape，断言 `mini_ai_controller_ready 1` 和 reconcile error counter。设置 `TEST_DATABASE_URL` 后，PostgreSQL-backed outbox kind test 1/1 通过。 |
| K8s worker 故障恢复 | `tests/ci/node-failure-kind-acceptance.sh` 通过：worker NotReady 后 Job 在另一 worker 创建替代 Pod，旧 Pod 终止，任一时刻只有一个非终止 GPU Pod，随后恢复节点并清理集群。 |
| Chaos Mesh 故障与重复请求 | `tests/chaos/run-isolated-lab.sh` 在全新 kind 集群实跑 API Pod kill、PostgreSQL NetworkChaos 断连与恢复；API 超时期间 SQL 行不变，恢复后任务和排队 GPU 正确。六种已提交但响应丢失场景、不同 key 控制组及双 API Pod 同 key 并发重放均核对 API/SQL/task key/GPU 占用，未重复创建任务或重复分配 GPU。8 条结果保存在 [`tests/chaos/results/m19-rerun-2026-12-23.jsonl`](../tests/chaos/results/m19-rerun-2026-12-23.jsonl)。 |
| 调度算法 trace 比较 | 固定 seed `20261222` 的 10 节点/40 GPU、64 客户端矩阵完成全部 12 个 placement × queue policy 组合；无场景超过 5 秒饥饿阈值。CPU、kernel、Rust、PostgreSQL、等待分布和节点分配原始数据在 [`tests/results/scheduler-policy-matrix-2026-12-23.json`](../tests/results/scheduler-policy-matrix-2026-12-23.json)。 |
| 并发策略吞吐 | 64 客户端、64 节点、每组 640 cycles / 1,280 writes：global 261.86 writes/s，node 584.94，gpu 620.53；p50/p95、等待时间及 PostgreSQL 17.11 在 [`tests/results/scheduler-throughput-2026-12-23.txt`](../tests/results/scheduler-throughput-2026-12-23.txt)。这是 AMD Ryzen 5 7500F/Linux 本地样本，不是生产容量承诺。 |
| Manifest 与发布包 | Kubernetes manifest 检查 2/2、native release packaging 检查 4/4、Compose config 和 `kubectl kustomize deployment/kubernetes` 通过；CI 已增加 Web/Rust、干净 Compose E2E、三平台 release build 与隔离 Chaos Mesh jobs。 |
| GitHub Actions | PR #14 head `379985aee0e32e0f17f3f228499df9343f9ecdb8` 的 Rust/Web/integration、Chaos Mesh、Windows、macOS x86-64 与 macOS arm64 检查 5/5 成功。最初 CI 暴露的冷 Docker 镜像预检问题已修复并包含在通过的候选中。 |

以上证据覆盖本计划 A1–A4、B1–B5、C1–C5、D1–D5。PR #10、#11、#13、#14 已逐 PR 审批并合入 `main`；完整 PR 记录见[主线实现与 PR 状态](review-status.md)。
