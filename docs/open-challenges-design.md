# Mini AI Computing Platform 开放挑战设计说明

本文逐项解释原题开放挑战 A–D 共 19 项的设计动机、采用方案、取舍、限制和验收依据。它补充 [v0.2 一级规划](mini-ai-platform-plan-v0.2.md) 的实现映射与 [开放挑战完成计划](superpowers/plans/2026-12-22-open-challenges-completion.md) 的任务清单，重点回答“为什么这样设计”。

## 范围和事实边界

- 范围是原题选做挑战 A1–A4、B1–B5、C1–C5、D1–D5。编号保留原题字母，不把 M11–M19 的实现里程碑当作挑战编号。
- 文中“已实现”指当前 `main` 源码和仓库已有的验收记录；本文件本身不代表本次重新运行了全部测试。
- kind 验收使用模拟 GPU extended resource。它验证 Kubernetes 工作流和调度声明，不代表有物理 GPU，也不代表生产云集群验证。
- 真实 Kubernetes 负责真实 Pod 的设备分配；平台模拟调度器只负责模拟集群中的 GPU 槽位。

## 原题开放挑战逐项对照

下表“原题挑战原文”逐条照录题面，A–D 编号保持原顺序。每条右侧给出本项目的处理方式和选型理由；后续章节按同一编号展开设计动机、替代取舍、限制和验收证据。

| 编号 | 原题挑战原文 | 本项目处理方式与选择理由 |
|---|---|---|
| A1 | 多个请求同时提交任务，如何避免 GPU 超额分配？ | PostgreSQL 事务和行锁共同保护任务与卡槽；提供全局、节点、GPU 三种锁粒度，便于比较正确性、吞吐和排队延迟。 |
| A2 | 如果后端服务部署多个副本，如何避免任务被重复调度？ | 用数据库租约、稳定任务身份和幂等 reconcile 协调副本；进程内锁无法跨副本，也无法在重启后恢复。 |
| A3 | 服务重启后，如何恢复任务和 GPU 资源状态？ | 将队列、模拟槽位、Kubernetes 提交意图持久化；重启后依据 PostgreSQL 和 Kubernetes 观测对账，不依赖内存快照。 |
| A4 | 如何保证任务状态变化和资源分配的一致性？ | 模拟路径在单个事务中提交状态和槽位；Kubernetes 路径采用持久化意图、幂等重试和可见的不确定状态。 |
| B1 | 支持任务优先级。 | 增加有界优先级和等待时间老化；aging 用于降低固定优先级下低优先级任务长期饥饿的风险。 |
| B2 | 避免大任务长期排队或小任务长期被阻塞。 | 支持 FIFO、backfill 和大小策略，叠加 aging 与超龄节点预留；在公平性和资源利用率之间提供明确可选取舍。 |
| B3 | 考虑 GPU 节点碎片，优化资源分配策略。 | 对满足约束的单节点候选比较 Best Fit、First Fit、Worst Fit；用固定输入测量，不宣称单一算法普遍最优。 |
| B4 | 支持不同 GPU 型号及节点资源约束。 | 模拟器表示型号、资源名、显存和标签；真实集群使用 Kubernetes 扩展资源及节点亲和性，不伪造通用显存字段。 |
| B5 | 设计一个能够比较不同调度算法效果的测试。 | 通过固定 seed trace 比较策略、等待时间、利用率、吞吐和饥饿计数，并保存运行环境，避免只凭单一指标选型。 |
| C1 | 使用 Docker 打包应用。 | 提供 API/Web 镜像和 Compose，降低本地复现依赖差异；Compose 定位为演示和验收入口，不是生产高可用方案。 |
| C2 | 使用 Kubernetes 部署项目。 | 用仓库清单和 kind 验证 API、Web、RBAC 与工作负载；kind 可复现，不需要真实 GPU 或付费集群。 |
| C3 | 开发一个简单的 Kubernetes Controller。 | 用 `GpuWorkload` CRD 表达期望，由 Controller 幂等管理原生 Job/Deployment；设备分配仍交给 Kubernetes。 |
| C4 | 模拟节点故障，设计任务恢复机制。 | 模拟节点用事务和显式重试预算；真实集群等待 Pod/Job 观测，避免仅凭超时提前释放资源。 |
| C5 | 增加监控指标或健康检查。 | 分开 liveness、readiness 和 Prometheus 指标，并限制 label 基数和敏感字段，便于区分进程、数据库和对账状态。 |
| D1 | 展示任务排队原因和预估等待时间。 | 返回类型化阻塞原因、动态 ETA 和置信度；估算重放当前策略，历史样本不足时明确标记低置信度回退。 |
| D2 | 提供更直观的 GPU 集群可视化。 | 地球只绘制有配置坐标的节点；无坐标节点仍列在清单，避免从节点名或云区域猜测位置。 |
| D3 | 增加任务筛选、排序和详情。 | 服务端过滤、白名单排序、稳定游标分页和详情 API，避免无限制 overview 响应和不安全排序字段。 |
| D4 | 设计任务状态的自动刷新或实时更新。 | 采用可配置轮询和手动刷新，复用无状态 HTTP API；用有限延迟换取更少的连接状态和基础设施。 |
| D5 | 改善异常提示和操作反馈。 | 对输入错误、资源等待、冲突、超时、RBAC 和 Kubernetes 不确定状态分别反馈，避免把“请求已受理”误报成“资源已释放”。 |

## 总体架构与职责

选择 PostgreSQL 保存跨请求、跨副本需要共享的任务和模拟 GPU 槽位。API 副本保持无状态，因此重启或扩容不依赖本机缓存。模拟调度在数据库事务中分配资源；真实 Kubernetes 提交采用持久化意图和可重放对账，避免把一次 HTTP 成功响应误当成跨数据库与 Kubernetes 的原子提交。

```mermaid
flowchart LR
  User[算法工程师] --> Web[Web 控制台]
  User --> CLI[CLI]
  Web --> API[无状态 API 副本]
  CLI --> API
  API --> DB[(PostgreSQL)]
  API --> Sim[模拟调度器]
  Sim --> DB
  API --> Outbox[持久化 Kubernetes 意图]
  Outbox --> K8sAPI[Kubernetes API]
  K8sAPI --> CR[GpuWorkload CR]
  CR --> Ctrl[集群内 Controller]
  Ctrl --> Workload[原生 Job / Deployment]
  Workload --> Sched[Kubernetes Scheduler]
  Sched --> Device[节点 kubelet / GPU device plugin]
  API --> Obs["健康检查与指标：/livez、/readyz、/metrics"]
```

**职责边界：**模拟路径由平台选择模拟节点和卡槽；真实路径由 Kubernetes Scheduler 选择节点，由 kubelet 和 device plugin 分配设备。平台保留稳定任务 ID、集群对象 UID、提交意图和观测状态，用于 Web/CLI 查询、重试及取消核对。

## 关键流程图

### 多副本模拟调度

```mermaid
sequenceDiagram
  participant C1 as API 副本 A
  participant C2 as API 副本 B
  participant DB as PostgreSQL
  C1->>DB: 开始事务，锁定候选节点/卡槽
  C2->>DB: 开始事务，竞争同一容量行
  DB-->>C2: 等待、跳过已锁记录或无可用槽位
  C1->>DB: 同一事务写任务状态和卡槽归属
  C1->>DB: COMMIT
  DB-->>C2: 重新检查剩余容量
  C2->>DB: 仅在仍有足额单节点容量时分配
```

这里的互斥来自数据库共享状态和行锁，不来自某个 API 进程内的 mutex。`global`、`node`、`gpu` 三种策略由环境变量切换：全局模式便于比较且最容易理解，但会串行化写入；节点和 GPU 模式减少不相关请求的冲突，但实现和队列重试更复杂。

### Kubernetes 提交与最终收敛

```mermaid
sequenceDiagram
  participant U as Web / CLI
  participant API as 无状态 API
  participant DB as PostgreSQL
  participant W as Outbox worker
  participant K as Kubernetes API
  participant C as GpuWorkload Controller
  U->>API: 提交 Job / Deployment + 幂等键
  API->>DB: 同一事务写任务意图和 outbox
  API-->>U: 返回稳定任务 ID
  W->>DB: 领取带过期时间的租约
  W->>K: 创建稳定名称的 GpuWorkload / 原生对象
  K-->>W: 返回对象 UID 或不确定结果
  C->>K: 对账 CR 与原生 Job / Deployment
  W->>K: 重试前 GET 并核对标签、任务 ID 和 UID
  W->>DB: 只提交有观测证据的状态
  API-->>U: 查询到 SUBMITTING、RUNNING、CANCELING 或终态
```

这个流程明确采用**至少一次执行、幂等效果和最终收敛**，没有把 PostgreSQL 与 Kubernetes 描述为一个分布式 ACID 事务。创建/删除回包丢失时，平台保留不确定状态并通过稳定身份对账。

## A. 分布式与并发

### A1. 多个请求并发提交，避免 GPU 超额分配

| 项目 | 说明 |
|---|---|
| 原题挑战 | 多个请求同时提交任务，如何避免 GPU 超额分配？ |
| 问题与动机 | 多个 API 请求可能同时看到同一张卡空闲。如果“先读余量、再写任务”不是受协调的原子操作，两个请求可能同时取得同一资源。 |
| 采用方案 | 把任务状态和模拟 GPU 槽位放在 PostgreSQL；提交、结束和队列补位在事务中写入。通过 `SCHEDULER_CONCURRENCY_STRATEGY` 选择 `global`、`node` 或 `gpu` 协调粒度。任务仍必须在单个节点上满足完整 GPU 数量。 |
| 为什么这样选 | PostgreSQL 是持久状态来源；同一事务约束任务状态和卡槽，可在 API 多副本间共享协调。进程内锁无法保护其他副本。全局锁容易推理但会让写请求互相等待；细粒度策略允许按数据库和负载比较吞吐与排队延迟。 |
| 代价和边界 | 节点/GPU 行锁与竞争后的队列重试更复杂；严格 FIFO 需要更强协调，会牺牲部分并行度。同一数据库上的实例必须使用一致的锁策略配置。 |
| 验收依据 | 多进程竞争、容量不变量、同键重放和策略矩阵见 [并发方案](scheduler-concurrency.md)、[验收记录](verification.md)、`crates/server/tests/http_concurrency.rs` 和 `crates/server/tests/scheduler_benchmark.rs`。 |

### A2. 后端有多个副本，避免任务被重复调度

| 项目 | 说明 |
|---|---|
| 原题挑战 | 如果后端服务部署多个副本，如何避免任务被重复调度？ |
| 问题与动机 | 多个副本可以同时处理一个任务；进程内“已处理”标记既不能共享，也会随重启消失。真实集群提交还存在“数据库已提交但 Kubernetes 未收到请求”或“对象已创建但确认回包丢失”的窗口。 |
| 采用方案 | 任务和 outbox 意图在同一 PostgreSQL 事务提交。worker 通过租约和 `FOR UPDATE SKIP LOCKED` 领取记录；外部对象名由稳定任务 UUID 生成，重放时读取现有对象并校验任务标签和 UID。可选的 `GpuWorkload` Controller 也按稳定身份做幂等 reconcile。 |
| 为什么这样选 | outbox 关闭“任务已入库但提交指令丢失”的持久化缺口；数据库租约允许多个无状态 worker 分担工作；稳定对象名和核验把至少一次重放转成可安全重试的效果。一个固定 leader 或本机锁会增加单点状态和故障切换路径。 |
| 代价和边界 | 数据库与 Kubernetes 之间不是 exactly-once 或跨系统 ACID；系统使用至少一次重放，并把无法确认的结果显式保留为 `UNCONFIRMED`、`CANCELING` 或死信，等待重试/人工 replay。 |
| 验收依据 | 两 API/worker/Controller 副本、稳定对象、租约过期重领和提交/删除故障边界见 [Kubernetes 设计](kubernetes.md)、`crates/server/tests/kubernetes_outbox.rs` 和 `tests/ci/controller-kind-acceptance.sh`。 |

### A3. 服务重启后恢复任务和 GPU 资源状态

| 项目 | 说明 |
|---|---|
| 原题挑战 | 服务重启后，如何恢复任务和 GPU 资源状态？ |
| 问题与动机 | 只存内存的任务队列会在 API 进程退出时丢失；数据库里如果只保存任务却不保存/重建资源归属，也可能重启后重分配已占用的卡。 |
| 采用方案 | PostgreSQL 持久化任务、模拟槽位、排队顺序、对象关联和 outbox 状态。API 启动后从持久状态重新提供查询与调度；过期 worker 租约可由另一副本接管。模拟节点故障的重试预算也持久化；真实任务依据 Kubernetes 对象状态恢复或等待确认。 |
| 为什么这样选 | 服务应可被替换，不应把恢复正确性寄托在优雅关机、单副本或内存快照上。让数据库记录业务意图、Kubernetes 记录实际 Pod/设备事实，重启后可以对账而不是猜测。 |
| 代价和边界 | Kubernetes 暂时不可用、UID 改变或节点状态不确定时，不能仅凭超时释放真实资源；任务可能短暂停留在待确认状态。数据库恢复不等于真实 GPU workload 已经恢复，后者仍由 Job/Deployment 控制器管理。 |
| 验收依据 | API 进程重启前后状态及补位、混合负载不变量见 [M8 复验记录](verification.md) 与 `crates/server/tests/m8_recovery.rs`、`crates/server/tests/m8_concurrency.rs`；节点故障证据见 `tests/ci/node-failure-kind-acceptance.sh`。 |

### A4. 保证任务状态变化与资源分配一致

| 项目 | 说明 |
|---|---|
| 原题挑战 | 如何保证任务状态变化和资源分配的一致性？ |
| 问题与动机 | 任务可能已变成 `COMPLETED`，但卡槽仍显示占用；也可能先释放卡、后写终态，导致另一个任务取得资源时旧任务仍被认为运行。 |
| 采用方案 | 模拟路径把状态转换、槽位变化和队列补位放在同一数据库事务，终态操作幂等，重复完成/取消不会二次释放。真实 K8s 路径把“期望提交/取消”与“实际集群观测”分开，通过 outbox、稳定 UID 和条件状态逐步收敛。 |
| 为什么这样选 | 同一个数据库中的状态可以用事务保证原子性；数据库和 Kubernetes 无法参加同一个本地事务，因此必须将未知状态显式呈现，而不能伪装成同步成功。这样避免把“请求已接受”错误解释为“Pod 已停止、GPU 已释放”。 |
| 代价和边界 | 真实任务状态会短暂滞后；调用方需要理解 `SUBMITTING`、`CANCELING` 等中间态。平台不能对 Kubernetes 设备分配宣称数据库级原子性。 |
| 验收依据 | 事务/幂等用例见 `crates/server/tests/acceptance.rs`、`crates/server/tests/kubernetes_outbox.rs`；数据库提交后客户端未收到响应的重试验收见 `tests/chaos/retry_acceptance.py` 和 [M19 记录](verification.md)。 |

## B. 调度算法与资源效率

### B1. 支持任务优先级

| 项目 | 说明 |
|---|---|
| 原题挑战 | 支持任务优先级。 |
| 问题与动机 | 只有 FIFO 时，重要任务没有表达入口；直接按静态优先级排序则低优先级任务可能一直得不到资源。 |
| 采用方案 | 模拟任务可设置 `-100..=100` 优先级，默认 0。有效优先级按等待时间逐步增加；同优先级使用确定性的队列序号和策略排序。真实 Kubernetes 清单保留集群提供的 `PriorityClass` 名称，不把平台数字强行映射到集群策略。 |
| 为什么这样选 | 有限范围便于校验和稳定排序；aging 让等待时间参与优先级，减轻静态优先级造成的饥饿。Kubernetes PriorityClass 是集群级对象，平台不知道各集群的语义，所以应传递名称而不伪造数值映射。 |
| 代价和边界 | 优先级是调度顺序输入，不是资源保证；当没有符合约束的单节点容量时，提权也不会创造资源。每个集群需自行配置并授权 PriorityClass。 |
| 验收依据 | 优先级边界、老化提升、平局顺序和 Web/CLI/API 持久化见 M11 计划、队列测试及 [调度策略说明](scheduling-policies.md)。 |

### B2. 避免大任务或小任务长期饥饿

| 项目 | 说明 |
|---|---|
| 原题挑战 | 避免大任务长期排队或小任务长期被阻塞。 |
| 问题与动机 | 严格 FIFO 会因队首大任务暂时放不下而让其他可执行任务闲置资源；无条件跳过队首又可能让大任务永远等不到整块节点。 |
| 采用方案 | 支持 `strict_fifo`、`backfill`、`smallest_first`、`largest_first`；策略先应用有效优先级，再以稳定队列序号打破平局。backfill 可以跳过当前不适配任务，但等待超过 `SCHEDULER_MAX_BACKFILL_WAIT_MS` 后为它保留一个可满足的节点；优先级 aging 按配置逐步提升旧任务。 |
| 为什么这样选 | 把“公平”与“利用率”作为显式可比较的策略，而不是暗藏在遍历顺序里。超龄预留限制无限回填；允许后续任务使用别的节点，减少大任务等待时完全闲置的情况。 |
| 代价和边界 | strict FIFO 可能留空 GPU；backfill 可能延迟大任务；超龄保护会降低部分场景的吞吐。没有足额单节点容量或节点不释放时，任何队列策略都不能保证任务启动。 |
| 验收依据 | 队首跳过、老化、超龄预留与固定 seed 的策略矩阵见 [调度策略说明](scheduling-policies.md)、`crates/scheduler/tests/queue_eta_trace.rs` 和 `tests/results/scheduler-policy-matrix-2026-12-23.json`。 |

### B3. 考虑 GPU 节点碎片，优化放置策略

| 项目 | 说明 |
|---|---|
| 原题挑战 | 考虑 GPU 节点碎片，优化资源分配策略。 |
| 问题与动机 | 每个任务必须在同一节点拿到足额 GPU；如果小任务先占掉大节点的部分容量，后来大任务可能即使集群总空闲卡数够也无法运行。 |
| 采用方案 | 对满足任务硬约束的节点池比较 Best Fit、First Fit、Worst Fit。默认 Best Fit 优先选择放置后剩余容量较少但足够的节点，为大任务保留较完整节点；策略可按环境变量切换并用固定负载 trace 比较。 |
| 为什么这样选 | Best Fit 是简单、可解释的基线，适合本项目单节点不可拆分的需求；保留 First/Worst Fit 是为了展示策略影响并避免把一种算法误说成普遍最优。 |
| 代价和边界 | Best Fit 可能在不同任务尺寸下产生另一类碎片；结果依赖节点异构性、队列策略和任务到达分布。该项目没有把单次本地 benchmark 当成生产排名。 |
| 验收依据 | 异构/混合尺寸/碎片 trace、节点分配分布和利用率见 `crates/server/tests/scheduler_benchmark.rs`、[策略对照](scheduling-policies.md) 和固定种子结果 JSON。 |

### B4. 支持不同 GPU 型号及节点资源约束

| 项目 | 说明 |
|---|---|
| 原题挑战 | 支持不同 GPU 型号及节点资源约束。 |
| 问题与动机 | 仅有一个整数 GPU 数量无法区分型号、显存、厂商资源名或节点标签；真实集群中这些约束会决定 Pod 能否落点。 |
| 采用方案 | 模拟节点可配置多个 accelerator pool，含 resource name、model、count、可选 memory 和 labels；任务约束只匹配同一节点、同一请求资源/型号的完整池。真实集群的型号/拓扑条件由节点标签、扩展资源或用户 YAML affinity 表达。 |
| 为什么这样选 | 显式硬约束能避免把异构 GPU 当作可互换资源。Kubernetes 没有通用 GPU 显存字段，平台不将模拟显存冒充真实集群事实；使用集群已有标签和资源键，避免发明平台自己的设备分配协议。 |
| 代价和边界 | 模拟清单和迁移比单一 `gpuCapacity` 复杂；真实集群标签质量、device plugin 和厂商资源名由集群管理员负责。`gpuCapacity` 仅作为默认资源兼容入口。 |
| 验收依据 | 异构节点、最小显存、资源名、型号和标签过滤见 `crates/server/tests/http_tasks.rs`、`scheduler_benchmark.rs` 及 `tests/ci/console-e2e.sh`。 |

### B5. 设计测试比较调度算法效果

| 项目 | 说明 |
|---|---|
| 原题挑战 | 设计一个能够比较不同调度算法效果的测试。 |
| 问题与动机 | 算法可能在小型固定例子上看起来更好，却在并发、异构节点和不同任务尺寸下恶化等待时间或公平性。 |
| 采用方案 | 用固定 seed 生成可复现负载，覆盖放置策略与队列策略组合，并保存运行环境、吞吐、p50/p95/max 等待、利用率、节点分布和饥饿计数。并发基准同样保留原始结果。 |
| 为什么这样选 | 可重复输入让策略差异能被复核；报告多个指标避免单看吞吐或利用率得出片面结论。记录硬件和数据库版本，防止把一台开发机的数据当作平台容量承诺。 |
| 代价和边界 | 基准时间长，结果仍受 CPU、PostgreSQL、调试构建和负载分布影响；策略排名不能外推到生产集群。 |
| 验收依据 | [种子策略矩阵](../tests/results/scheduler-policy-matrix-2026-12-23.json)、[并发吞吐记录](../tests/results/scheduler-throughput-2026-12-23.txt) 和 `crates/server/tests/scheduler_benchmark.rs`。 |

## C. 云原生与基础设施

### C1. 使用 Docker 打包应用

| 项目 | 说明 |
|---|---|
| 原题挑战 | 使用 Docker 打包应用。 |
| 问题与动机 | 仅靠开发机已安装的 Rust、Node 和数据库版本难以复现；面试者或评审者需要容易启动的 API、Web 和 PostgreSQL 组合。 |
| 采用方案 | 提供 API 与 Web 镜像和 Docker Compose，数据库持久化到 volume，健康检查等待 API ready。可用 `.env` 配置外部依赖，`.env` 本身不提交。 |
| 为什么这样选 | Compose 足够覆盖单机演示与端到端验证，不需要先建设多节点平台。容器把构建和运行依赖固定下来，同时保留 Cargo/npm 本地开发入口。 |
| 代价和边界 | Compose 不是生产高可用部署；PostgreSQL volume 仍需要备份，镜像 tag、secret 管理和资源限制要由真实部署环境维护。 |
| 验收依据 | [Compose 文档](../deployment/docker/README.md)、镜像/编排文件和 `tests/ci/compose-e2e.sh` 的干净 volume 启动记录。 |

### C2. 使用 Kubernetes 部署项目

| 项目 | 说明 |
|---|---|
| 原题挑战 | 使用 Kubernetes 部署项目。 |
| 问题与动机 | 项目面向未来 GPU 集群，需证明 API、Web、CRD、Controller 和工作负载能按 Kubernetes 资源模型部署，并能复现验收过程。 |
| 采用方案 | 仓库提供 API/Web、RBAC、CRD、Controller 清单；用 kind 创建隔离集群并注册可调度的模拟 GPU extended resource，运行 Web/CLI 工作负载验收。 |
| 为什么这样选 | kind 可在普通开发机验证 API 交互、RBAC、控制器和生命周期，不要求付费云或真 GPU。真实任务依然由标准 Job/Deployment 与 Kubernetes Scheduler 工作。 |
| 代价和边界 | kind 不能验证 NVIDIA 驱动、device plugin、云厂商网络、生产 RBAC 或真实 GPU 性能；上线还要按目标集群补齐凭证、资源插件、配额和安全策略。 |
| 验收依据 | `deployment/kubernetes/`、`tests/ci/console-e2e.sh`、`controller-kind-acceptance.sh` 和 [集成验证记录](verification.md)。 |

![Web 控制台中的 YAML Job 提交入口；截图展示工作负载清单编辑，不代表真实 GPU 已分配](assets/walkthrough-zh/14-yaml-upload-job.png)

### C3. 开发简单的 Kubernetes Controller

| 项目 | 说明 |
|---|---|
| 原题挑战 | 开发一个简单的 Kubernetes Controller。 |
| 问题与动机 | 如果 API 直接创建和追踪多个 Kubernetes 对象，创建、重试、删除和状态回写逻辑会耦合在请求路径中，也不容易由多个实例安全恢复。 |
| 采用方案 | 增加 namespaced `GpuWorkload` CRD；持久化的 worker 创建稳定身份的 CR，Controller 以 level-triggered reconcile 管理 Job 或 Deployment 并回写条件。Controller 不自行发放 GPU。 |
| 为什么这样选 | CRD 表达平台期望状态，Controller 负责反复对账；丢失 watch 或进程重启后仍可由当前对象状态恢复。把 GPU 分配交给 Kubernetes Scheduler 和 device plugin，避免平台造第二套真实设备锁。 |
| 代价和边界 | 增加 CRD/Controller 镜像、RBAC、版本兼容和排障成本。单个集群需要自己的 Controller；平台与集群间仍采用最终收敛，不是分布式事务。 |
| 验收依据 | `crates/controller/`、`deployment/kubernetes/crd/gpuworkload.yaml`、`tests/ci/controller-kind-acceptance.sh`；覆盖重复 reconcile、重启、Job/Deployment 和取消。 |

### C4. 模拟节点故障并设计任务恢复

| 项目 | 说明 |
|---|---|
| 原题挑战 | 模拟节点故障，设计任务恢复机制。 |
| 问题与动机 | 节点失效后若继续分配会造成错误状态；若凭一次心跳超时就立即释放 GPU，则可能与仍在运行的容器发生重复占用。 |
| 采用方案 | 模拟路径用管理员操作将节点标为不可用，在事务内停止新分配、处理受影响任务、应用明确的重试预算并重新调度。真实路径等 Kubernetes Pod/Job 观测确认替代、终止或终态，不用模拟槽位推断实际释放。 |
| 为什么这样选 | 模拟层必须能确定性复现；真实集群需要服从 Kubernetes 控制器的重建和节点状态。把不确定状态保留下来比提前宣称“资源已空闲”安全。 |
| 代价和边界 | 节点修复可能需要等待 Kubernetes 超时和调度；失败重试次数耗尽会形成 `FAILED`。模拟节点恢复逻辑不等于生产级节点自动修复。 |
| 验收依据 | `tests/ci/node-failure-kind-acceptance.sh`、`tests/chaos/node-failure-results.md` 和 [M19 记录](verification.md)。 |

### C5. 增加监控指标或健康检查

| 项目 | 说明 |
|---|---|
| 原题挑战 | 增加监控指标或健康检查。 |
| 问题与动机 | 进程存活不代表数据库可用；只有一个泛化健康接口也无法区分 API 故障、数据库不可达和 Kubernetes outbox 积压。 |
| 采用方案 | `/livez` 只报告进程存活，`/readyz` 检查启动和 PostgreSQL，`/metrics` 输出有界标签的 Prometheus 指标；Controller 单独暴露指标。 |
| 为什么这样选 | 容器编排器需要明确 liveness 和 readiness；运维需要队列深度、GPU 容量/占用、请求时延和 reconciler 状态。限制 label 集合并过滤任务 ID、用户 ID、原始路径和 YAML，避免高基数和敏感信息泄露。 |
| 代价和边界 | 平台只暴露采集接口，不附带完整的 Prometheus、告警规则和长期存储部署；集群需要自行配置抓取、保留和告警。 |
| 验收依据 | [监控文档](deployment/monitoring.md)、`crates/http/src/health.rs`、`metrics.rs`、`crates/controller/` 指标及 M19 kind scrape 记录。 |

## D. 平台产品与用户体验

### D1. 展示排队原因和预估等待时间

| 项目 | 说明 |
|---|---|
| 原题挑战 | 展示任务排队原因和预估等待时间。 |
| 问题与动机 | 单独显示 `QUEUED` 无法说明是单节点容量不足、型号不匹配、标签约束、队列策略还是瞬时锁竞争；没有 ETA 则难以判断等待是否合理。 |
| 采用方案 | 返回类型化阻塞原因、预计开始时间、置信度和回退标志。估算器按当前节点池和队列策略重放；运行时长优先取 timed executor、用户提示和相同 resource/model/GPU 数历史中位数，样本不足时使用环境回退并标记低置信度。 |
| 为什么这样选 | 复用真实调度策略比按“队列长度 × 平均耗时”粗算更能表达单节点适配和 backfill；按同类资源分桶避免把不同 GPU 任务混成一个均值。标置信心比给出看似精确的截止承诺诚实。 |
| 代价和边界 | 每次状态变化都可能改变估计；无有限资源释放或申请永远放不下时没有有限 ETA。它是动态点估算，不是 SLA 或完成保证。 |
| 验收依据 | [排队估算说明](queue-estimates.md)、`crates/scheduler/tests/queue_estimates.rs`、`queue_eta_trace.rs` 和 M16 浏览器/CLI 验收。 |

### D2. 提供更直观的 GPU 集群可视化

| 项目 | 说明 |
|---|---|
| 原题挑战 | 提供更直观的 GPU 集群可视化。 |
| 问题与动机 | 节点表格适合精确查看资源，但不直观展示跨云厂商或区域的节点分布。节点地点也可能缺失，不能据节点名臆造地理位置。 |
| 采用方案 | 在控制台使用可旋转地球展示配置了经纬度的 GPU 节点；节点位置来自管理员配置的 cluster/node metadata。无坐标的节点保留在清单中并明确标记未配置，不生成假位置。 |
| 为什么这样选 | 地图只应该呈现可信的地点数据；环境变量/集群目录是配置边界，避免把云 region 简写误当经纬度。地球负责空间概览，表格继续提供准确容量和任务信息。 |
| 代价和边界 | 位置元数据需要维护；没有坐标的节点无法在地图上落点。图形化视图不是资源分配的权威来源，GPU 容量仍来自 API/Kubernetes。 |
| 验收依据 | `web/src/components/Globe.tsx`、`Globe.test.tsx` 和 `docs/mini-ai-platform-plan-v0.2.md` 的 D2 验收行。 |

![当前控制台地球与节点清单截图：node-a 和 node-b 未配置坐标，因此列在清单中而没有地图标记](assets/walkthrough-zh/11-complete-auto-schedules-queued.png)

### D3. 增加任务筛选、排序和详情

| 项目 | 说明 |
|---|---|
| 原题挑战 | 增加任务筛选、排序和详情。 |
| 问题与动机 | 任务历史增长后，返回完整 overview 会扩大响应，也让用户难以从名称、状态、节点和型号中定位任务。 |
| 采用方案 | 提供数据库端过滤、白名单排序、稳定游标分页和单任务详情；Web 与 CLI 使用相同查询接口。详情包括资源分配、运行尝试、Kubernetes UID/generation、排队原因和状态变更历史。 |
| 为什么这样选 | 服务端分页限制单次读取量；排序字段白名单避免把用户输入拼成 SQL；排序值加 task ID 组成稳定游标，避免插入新任务时翻页重复或漏项。统一 API 让 CLI 与 Web 对同一任务呈现一致信息。 |
| 代价和边界 | 更丰富的过滤需要数据库索引和查询计划维护；游标分页不提供任意页码跳转，详情只能说明平台已观察到的 Kubernetes 状态。 |
| 验收依据 | `crates/application/src/task_queries.rs`、`crates/postgres/src/overview.rs`、Web TaskBrowser、CLI tasks list/describe 测试及 [验证记录](verification.md)。 |

### D4. 设计任务状态自动刷新或实时更新

| 项目 | 说明 |
|---|---|
| 原题挑战 | 设计任务状态的自动刷新或实时更新。 |
| 问题与动机 | 多个用户或副本可以同时改变任务；页面缓存不刷新会显示过时容量，Kubernetes 状态本来又是异步收敛的。 |
| 采用方案 | Web 支持环境配置的轮询周期和手动刷新，在切换集群或写操作期间协调刷新；CLI 的状态查看使用 API 查询/轮询语义。API 副本不保存连接会话状态。 |
| 为什么这样选 | 轮询复用现有无状态 HTTP 查询路径，部署不需要另外建立 WebSocket 广播层或消息基础设施；对小型平台更容易在单副本、多副本和本地 Compose 下保持一致。 |
| 代价和边界 | 状态显示会有一个轮询间隔的延迟；间隔过短会增加 API/数据库读取。该方案不是逐事件推送，用户可手动刷新，部署者需按负载配置 `WEB_REFRESH_INTERVAL_MS`。 |
| 验收依据 | Web refresh loop、`App.test.tsx`、Playwright lifecycle 测试，以及 [环境变量/策略说明](scheduling-policies.md)。 |

### D5. 改善异常提示和操作反馈

| 项目 | 说明 |
|---|---|
| 原题挑战 | 改善异常提示和操作反馈。 |
| 问题与动机 | 把输入错误、资源不足、冲突、数据库不可用、Kubernetes 超时和 RBAC 拒绝统一成“提交失败”，会误导用户重复提交或误以为资源已经释放。 |
| 采用方案 | API 使用稳定错误分类和 HTTP 状态；Web/CLI 对输入校验、404、409、503、timeout、RBAC、Pending、控制器状态和幂等重放分别呈现可操作信息。对于不能确认的创建/取消，显示中间态及可核对原因。 |
| 为什么这样选 | 错误分类要能表达用户可修复的动作，也要保护一致性：一个已提交但响应丢失的任务应提示安全重试，同一个幂等键不能产生重复任务；删除请求被接受不等于 Kubernetes Pod 已停止。 |
| 代价和边界 | 新增错误码和界面状态需要同步维护；集群事件、RBAC 细节可能因权限不足而不完整，界面不能承诺平台没有观察到的原因。 |
| 验收依据 | `OperationFeedback.tsx`、API error mapping、`web/tests/e2e/lifecycle.spec.ts`、`tests/ci/console-e2e.sh` 和 M19 error-path 记录。 |

## 方案对照总览

| 挑战 | 主要决策 | 主要取舍 |
|---|---|---|
| A1–A4 | PostgreSQL 持久状态、事务/行锁、outbox、幂等对账 | 复杂度高于单进程内存方案，换取多副本一致性、重放和恢复能力；跨 DB/Kubernetes 仍是最终收敛 |
| B1–B5 | 有界优先级与 aging、多队列/放置策略、固定 seed trace | 可解释和可比较，但策略没有普遍最优解，结果受工作负载和环境影响 |
| C1–C5 | Compose 供本地复现；kind 验证 Kubernetes；Controller 管期望状态；健康/指标可观测 | 云原生链路可复现，但 kind 不替代真 GPU、驱动或云上验证 |
| D1–D5 | 有置信度 ETA、明确位置来源、数据库分页、配置轮询、类型化错误 | UX 信息更透明；预估会变化，轮询有延迟，地理数据和错误详情受配置/权限限制 |

## 图像证据说明

本文件复用了仓库现有的本地页面截图，不把截图当作物理 GPU 或云集群验收。第一张展示 YAML 编辑入口；第二张展示调度/节点/地球概览，其中节点未配置地点这一状态被明确呈现。具体运行结果仍以 API、数据库、kind 和测试记录为准。

完整证据入口：

- [M19 开放挑战集成验收](verification.md)
- [开放挑战实现与测试覆盖表](mini-ai-platform-plan-v0.2.md#09-m19-开放挑战证据补充不改动原编号)
- [调度策略和复现命令](scheduling-policies.md)
- [并发锁模式和基准](scheduler-concurrency.md)
- [Kubernetes 接入、取消与 Pending 排查](kubernetes.md)
- [排队原因与 ETA 算法](queue-estimates.md)
- [Controller、API 健康和 Prometheus 指标](deployment/monitoring.md)
