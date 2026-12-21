# 调度策略与前后端联测

## 如何切换

API 启动时从环境读取策略。同一部署的模拟集群使用同一组策略，各集群的节点、队列、锁和定时完成记录按 PostgreSQL schema 隔离。下面的示例假定已配置 [README](../README.md#启动与演示) 中的数据库和模拟集群。

```sh
SCHEDULER_CONCURRENCY_STRATEGY=node \
SCHEDULER_PLACEMENT_STRATEGY=first_fit \
SCHEDULER_QUEUE_POLICY=strict_fifo \
SIM_EXECUTION_MODE=timed SIM_TASK_DURATION_MS=30000 \
WEB_REFRESH_INTERVAL_MS=1000 \
cargo run --locked -p mini_ai_platform
```

| 环境变量 | 默认值 | 可选值及行为 |
|---|---|---|
| `SCHEDULER_PLACEMENT_STRATEGY` | `best_fit` | `best_fit` 优先空闲卡最少且足够的节点，保留大块空闲容量。 `first_fit` 按节点名选首个可用节点。 `worst_fit` 优先空闲卡最多的节点，可分散请求，也容易留下碎片。 |
| `SCHEDULER_TIE_BREAK` | `name_asc` | `name_asc` 或 `name_desc`。决定同分节点的名字顺序，也决定 First Fit 的扫描顺序。 |
| `SCHEDULER_QUEUE_POLICY` | `backfill` | `backfill` 按受理序号扫描，放不下的留在原位，继续后面的任务。 `strict_fifo` 遇到阻塞即停。 `smallest_first`、`largest_first` 先按卡数升序或降序，再按受理序号，允许跳过放不下的任务。 |
| `SCHEDULER_GPU_ORDER` | `lowest_first` | `lowest_first` 或 `highest_first`，决定模拟卡索引的分配和节点调整后的重排顺序。 |
| `SCHEDULER_CONCURRENCY_STRATEGY` | `node` | `global`、`node`、`gpu` 分别按集群、节点、GPU 槽位协调。详见[并发方案](scheduler-concurrency.md)。 |
| `SCHEDULER_RECONCILE_INTERVAL_MS` | `100` | 正整数毫秒。控制锁竞争后的队列重试及到期检查。全局锁配合手动完成时只需启动和写入时调度。 |
| `SIM_EXECUTION_MODE` | `manual` | `manual` 手动完成或取消。 `timed` 还会自动完成到期任务。模拟 Job 和 Deployment 都遵循这一约定。 |
| `SIM_TASK_DURATION_MS` | `60000` | 正整数毫秒，进入 RUNNING 时才设置截止时间。实际完成还取决于轮询和事务耗时。 |
| `SIM_GPU_RESOURCE` | `auto` | 兼容模式汇总名称含 gpu 的资源，不区分大小写。指定完整扩展资源名如 `vendor.test/accel` 时仅统计该键。两种 YAML 示例随所选集群更新。 |
| `WEB_REFRESH_INTERVAL_MS` | `0` | 0 保留初次加载、手动刷新和操作后刷新。1 到 2147483647 表示每次读取结束后等待的毫秒数。切换集群会取消旧定时器，写入期间暂停轮询。 |

未设置的值采用默认策略。非法枚举、空策略字符串、非法时长或超出浏览器定时器范围的刷新间隔会使 API 启动失败，并指出变量名。使用 [Compose](../deployment/docker/README.md) 或 [Kubernetes](../deployment/kubernetes/configmap.yaml) 时也由 API 读取这些变量。浏览器通过集群目录获得刷新间隔和 GPU 资源名，页面重新加载即可取新值，无需重新打包 Web。

## 一致性与取舍

- 多个副本必须使用一致的配置。变更政策时先暂停写入并停止旧副本，统一配置后启动新副本。不要让两套不同的调度器同时处理一个 schema。启动会重新扫描等待任务，已运行任务不因策略变更而迁移或抢占。
- 严格 FIFO 通过独占 `scheduler_guard` 协调受理和调度，包括 `node` 与 `gpu` 模式。这样后来的事务无法越过一个已取得受理序号、尚未提交的任务。代价是同一模拟集群内的写入串行，而且即使后面的任务放得下也可能闲置 GPU。其他策略在细粒度模式下按当前可见的队列和可锁定的槽位选点，锁争用时可能延迟或改变选点。持续的小任务或大任务可能让另一类任务等待很久，尚无等待时间上限。
- 定时模式用 PostgreSQL 的时间记录 `tasks.auto_complete_at`，副本重启不会重置它。各副本用同一套任务行锁和终态检查执行到期操作，状态变化、清除截止时间、释放槽位和补位在同一个事务中提交。改为手动模式会停止检查已有截止时间，切回定时模式时恢复检查。修改时长只影响之后开始运行的任务。手动模式下已运行且没有截止时间的任务仍需人工结束。
- 模拟任务把每 Pod 卡数乘以并行数作为单节点整卡需求。单节点足额、不超分、非法输入拒绝、终态不可反转、幂等重放和权限检查始终生效。真实 Kubernetes 按 Pod 调度，管理员可通过 `KUBE_CLUSTERS_JSON` 中的 `scheduler_name` 指定现有调度器，见[集群接入](kubernetes.md)。真实 GPU 使用情况不能从模拟槽位推算。

## 可复现的算法对比

在两台空节点上依次提交 1、1、1、1、2 卡，中间不释放。以默认节点名升序、允许跳过队首为前提。[验收测试](../crates/server/tests/acceptance.rs) 在三种锁模式下分别走 HTTP，并用 SQL 核对运行任务实际拥有的卡数、归属和终态释放。

| 选点算法 | 前四个 1 卡任务所在节点 | 最后 2 卡任务 | 使用量 |
|---|---|---|---|
| Best Fit | b、b、a、a | node-a 运行 | 6/6 |
| First Fit | a、a、a、a | node-b 运行 | 6/6 |
| Worst Fit | a、a、a、b | 两台各余 1 卡，等待 | 4/6 |

同一批请求在两个算法下得到相同利用率，节点分布不同。换成先申请 2 卡再申请 4 卡，Best Fit 会保留 node-a，First Fit 会先占用 node-a 的两张卡，使 4 卡任务排队。选点效果依赖负载。

在专用测试数据库上导出 `TEST_DATABASE_URL` 和 `TEST_BIND_ADDR=127.0.0.1:0`，按照 README 安装前端依赖与 Chromium 后运行以下命令。

```sh
cargo test --locked -p platform-scheduler
cargo test --locked -p mini_ai_platform --test acceptance -- --nocapture
cargo test --locked -p mini_ai_platform --test http_concurrency
cargo test --locked -p mini_ai_platform --test web_runtime -- --nocapture
for strategy in best_fit first_fit worst_fit
do
  SCHEDULER_CONCURRENCY_STRATEGY=node SCHEDULER_PLACEMENT_STRATEGY="$strategy" \
  SCHEDULER_BENCH_NODE_COUNT=10 SCHEDULER_BENCH_CONCURRENCY=64 \
  SCHEDULER_BENCH_OPERATIONS_PER_CLIENT=10 \
  cargo test --locked -p mini_ai_platform --test scheduler_benchmark -- --ignored --nocapture
done
```

本地 PostgreSQL 17、两个 API 进程、10 台各 4 卡的模拟节点、64 并发，三种算法各运行一次。每轮执行 640 个单卡任务的提交及完成，共 1,280 次 HTTP 写入。每轮结束都核对 640 个已完成任务且占用槽位为 0。下表是该次调试构建的观测值，不能据此推断生产吞吐或稳定的性能排名。

| 算法 | 写入/秒 | 提交 p95 | 排队 p95 | 完成 p95 |
|---|---:|---:|---:|---:|
| Best Fit | 534.94 | 222 ms | 141 ms | 222 ms |
| First Fit | 412.32 | 275 ms | 140 ms | 304 ms |
| Worst Fit | 470.35 | 205 ms | 125 ms | 233 ms |

[默认浏览器场景](../web/tests/e2e/lifecycle.spec.ts) 覆盖非法输入、4/2/1 卡排队补位、双标签页重复完成和取消、冲突刷新。不存在的任务无法从列表点选，测试通过浏览器测试客户端调用 API 验证 404。[策略浏览器场景](../web/tests/e2e/policies.spec.ts) 验证 First Fit、严格 FIFO、跨会话自动刷新和使用指定资源名的 YAML 提交。
