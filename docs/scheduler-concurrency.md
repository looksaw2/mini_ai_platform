# 模拟调度并发方案

## 可选策略

用 API 进程的 `SCHEDULER_CONCURRENCY_STRATEGY` 选择调度协调方式。所有实例共享 PostgreSQL；模式在进程启动时读取，默认 `node`。

| 值 | 协调方式 | 适合用来观察 |
|---|---|---|
| `global` | 基线。每个模拟调度写事务对 `scheduler_guard(id=1)` 取 `FOR UPDATE`，整个 schema 的提交、结束和库存写入互相等待。 | 与旧实现的吞吐和延迟对比。 |
| `node` | 普通任务写事务对配置行取兼容的 `FOR SHARE`，只竞争候选节点行和所选 GPU 槽位；不同节点可并行，同一节点有独立互斥。 | 多节点调度的默认方案。 |
| `gpu` | 普通任务写事务对配置行取 `FOR SHARE`，以 `simulated_gpus(node_id, gpu_index)` 行为分配单位；同节点上不同卡可以同时预留。 | 同一节点 GPU 争用下的细粒度对比。 |

选用 `SCHEDULER_QUEUE_POLICY=strict_fifo` 时，三个模式都会独占配置行，防止并发请求越过尚未提交的队首。其他组合和选点对照数据见[策略说明](scheduling-policies.md)。

任务仍只会完整分配到一台节点。设备槽位更新与任务状态更新在同一 PostgreSQL 事务中提交。任务结束按任务行加锁并释放它持有的槽位；相同幂等键按键取 advisory transaction lock。库存变更独占配置行，避免容量变化与任务分配交错。`global` 保留作基准；`node` 与 `gpu` 共享配置锁，依靠节点或 GPU 行锁避免超额分配。

细粒度锁争用可能让一次提交先返回 `QUEUED`。调度器会按 `SCHEDULER_RECONCILE_INTERVAL_MS` 重试队列，默认 `100` 毫秒；该间隔要求为正整数。服务副本可替换，互斥与队列恢复状态都在 PostgreSQL，不依赖本地进程锁。

真实 Kubernetes 集群不使用这套模拟 GPU 槽位表。Job / Deployment 的 GPU 请求仍交给对应 Kubernetes 集群调度。

## 可复现吞吐基准

基准由 `crates/server/tests/scheduler_benchmark.rs` 提供。它启动两个独立 API 进程，对空 PostgreSQL schema 并发执行提交和完成任务，输出循环数/秒、HTTP 写请求/秒、提交与完成延迟 p50/p95，以及 p95 排队等待。它不设硬编码吞吐门槛，因为本地数据库、CPU 和连接池会改变绝对值。

先确保 `TEST_DATABASE_URL` 指向专用测试库，测试账号可以创建和删除隔离 schema。各次调用使用独立 schema。

```sh
TEST_DATABASE_URL=postgresql://TEST_USER:TEST_PASSWORD@TEST_HOST:5432/TEST_DATABASE \
TEST_BIND_ADDR=127.0.0.1:0 \
SCHEDULER_CONCURRENCY_STRATEGY=global \
SCHEDULER_BENCH_CONCURRENCY=64 \
SCHEDULER_BENCH_OPERATIONS_PER_CLIENT=10 \
SCHEDULER_BENCH_NODE_COUNT=64 \
cargo test --locked -p mini_ai_platform --test scheduler_benchmark \
  scheduler_submit_complete_throughput -- --ignored --exact --nocapture
```

把 `SCHEDULER_CONCURRENCY_STRATEGY` 分别改成 `node` 和 `gpu`，在相同数据库和其余参数下各运行一次。基准变量默认值是并发数 `64`、每客户端循环 `10` 次、节点数等于并发数；循环各执行一次提交和完成，总计两次 API 写操作。用一台 4 卡模拟节点测单节点争用时，可将并发、循环和节点数设为 `16`、`4`、`1`。

## 本地观测

以下是本地 Docker PostgreSQL 上各运行一次的结果，用来检查策略差异和基准输出，不代表生产容量承诺。每个循环包含一笔提交和一笔完成。

| 场景 | 策略 | 并发 / 节点 | 循环数 | 写请求/秒 | 提交 p95 | 完成 p95 | 排队等待 p95 |
|---|---|---:|---:|---:|---:|---:|---:|
| 多节点 | `global` | 64 / 64 | 640 | 474 | 213 ms | 157 ms | 0 ms |
| 多节点 | `node` | 64 / 64 | 640 | 1,992 | 117 ms | 36 ms | 0 ms |
| 多节点 | `gpu` | 64 / 64 | 640 | 2,150 | 125 ms | 30 ms | 0 ms |
| 单节点争用 | `global` | 16 / 1 | 64 | 292 | 134 ms | 70 ms | 119 ms |
| 单节点争用 | `node` | 16 / 1 | 64 | 346 | 94 ms | 20 ms | 152 ms |
| 单节点争用 | `gpu` | 16 / 1 | 64 | 323 | 118 ms | 27 ms | 147 ms |

这些结果显示多节点负载下两种细粒度方案都高于全局锁基线；单节点小样本差距小，排队 p95 也受本地锁竞争影响。上线选型前应在目标 PostgreSQL、节点数、请求大小和并发数上重复多轮，并一起观察排队延迟、错误率和数据库等待事件。

## M19 复验与本地结果

64 客户端压力 trace 发现两类并发边界：跨多条 READ COMMITTED 读取组合任务和容量时，队列估算可能读到不一致时点；细粒度调度也可能在高竞争下以不同顺序更新 queued 行。当前修复把任务、节点、排队和运行估算输入放在同一只读 `REPEATABLE READ` 快照，并在 node/gpu 模式下对单个候选任务使用 `FOR UPDATE SKIP LOCKED`，在获取节点或 GPU 锁之前完成 task-row 竞争判定。队列唤醒不会再先批量更新全部 queued 任务的 contention 标记；成功分配时清除当前任务的 contention，过期标记按 `QUEUE_ETA_CONTENTION_TTL_MS` 处理。固定 seed 的 12 组策略矩阵和三个并发策略吞吐矩阵均通过，无 HTTP 错误或超配。

本次多节点 trace 在 2026-12-23 使用 64 客户端、每客户端 10 轮、64 个 4-GPU 节点，单轮提交并完成一项 1-GPU 任务，共 1,280 次写请求：

| 策略 | 写请求/秒 | 提交 p50/p95 | 完成 p50/p95 | 排队等待 p95 |
|---|---:|---:|---:|---:|
| `global` | 261.86 | 314 / 434 ms | 163 / 208 ms | 0 ms |
| `node` | 584.94 | 155 / 220 ms | 51 / 88 ms | 0 ms |
| `gpu` | 620.53 | 142 / 207 ms | 46 / 84 ms | 0 ms |

固定 seed `20261222` 的算法 trace 为 10 节点/40 卡、64 客户端 × 4 项操作、10 ms hold、5,000 ms starvation 阈值。覆盖 best-fit、first-fit、worst-fit 与 backfill、strict FIFO、smallest-first、largest-first 全部 12 种组合；每组都完成 256 项，观察到的 starvation count 均为 0，queue wait p95 范围为 1,030–1,884 ms。CPU、内核、Rust、PostgreSQL、节点分配分布、利用率及各组合完整数据见 [`tests/results/scheduler-policy-matrix-2026-12-23.json`](../tests/results/scheduler-policy-matrix-2026-12-23.json)；吞吐原始行与运行元数据见 [`tests/results/scheduler-throughput-2026-12-23.txt`](../tests/results/scheduler-throughput-2026-12-23.txt)。

硬件为 AMD Ryzen 5 7500F，Linux x86_64，12 个可用并行度，Rust 1.100.1 与 PostgreSQL 17.11。以上是一次本地开发机的可复现基线，不构成生产吞吐或容量承诺。
