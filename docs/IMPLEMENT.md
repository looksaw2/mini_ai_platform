# Mini AI Computing Platform · v0.2 实施计划与验收记录

**当前状态**　原题模块 M0–M9、用户追加 M10 以及独立 P1 的 M8 重启/混合负载验收均已实现；M11–M19 开放挑战已逐 PR 验收并合入主线。本候选包含 M8 验收测试和交付记录。下面保留原模块编号，已完成项已勾选；实际结果见[复验记录](verification.md)和[PR 状态表](review-status.md)。

**架构**　Rust 领域与调度保持纯逻辑。无状态 Axum API 通过 PostgreSQL 共享任务与 GPU 分配，调度写入由数据库协调。React 通过同源接口读写；真实 Kubernetes 工作负载由 PostgreSQL outbox、`GpuWorkload` CRD 和控制器持续协调。

**依据**　[一级规划](mini-ai-platform-plan-v0.2.md)、[分模块规格](../doc/plan/README.md)、[字段与接口约定](../doc/plan/CONTRACTS.md)、[人工审批与证据](../doc/plan/PR-REVIEW.md)。

## 分支与执行

- 原计划按 `codex/implement/<小写模块编号>` 独立开发。合并记录见[PR 状态表](review-status.md)，包含 M8、M10 和 M11–M19；每个 PR 均由用户逐项审批后合并。
- 每项行为采用独立输入和明确期望验收。领域规则、SQL 并发、真实进程重启、代理、浏览器与 kind 各由对应层级测试覆盖；文档模块按下表场景核验。
- 环境变量、无状态、4/2 固定库存、队首可跳过但序号不变、同事务释放与补位、T9a/T9b 双模式、T12a 两端和 T12b 交接都是 P0。

## 测试设计优先顺序

1. M1 用 Rust 单测固定身份、字段校验、单机上限、四状态矩阵、库存、落点与占用。
2. M2 用 Rust 单测固定候选过滤、Best Fit 并列、较早可放优先及轮内容量扣减。M3 用真实 PostgreSQL 验证 SQL 约束、事务失败和重放。
3. M4 先写配置解析、DTO、错误映射等边界测试，再验真实 HTTP、共享锁和实例替换。M5 先写组件与读取乱序用例，再验同源代理。M6 重跑真实链路及浏览器。
4. M0、M7、M9 按文档与证据检查验收。M8 现由独立进程重启和混合负载测试覆盖。

## 逐模块测试和交接

### A1.1.1 任务身份

[实施规格](../doc/plan/A/A1.1.1.md) · 分支 `codex/implement/a1.1.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `task_id_roundtrip` | 新建 ID，序列化后再解析 | 结果相同，格式错误的字符串解析失败。 |
| `same_name_tasks_end_by_id` | 提交两项同名 1 卡任务，按第一项 ID 取消 | 两个 ID 不同，第一项 CANCELED，第二项 RUNNING，剩余占用为 1。 |

**验证入口**　M1 运行 cargo test --lib task_id_roundtrip。M4 运行 cargo test --test http_tasks same_name_tasks_end_by_id。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### A1.1.2 输入有效性

[实施规格](../doc/plan/A/A1.1.2.md) · 分支 `codex/implement/a1.1.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `validate_submit_fields` | 分别使用全空白名、0、-1 和带空白有效名 | 前 3 个拒绝，最后一个存去空白后的名称。 |
| `reject_input_without_writes` | 提交 1.5、字符串数字与缺字段，再读取快照 | 返回 422 和可区分错误码，任务及占用与提交前相同。 |

**验证入口**　M1 运行 cargo test --lib validate_submit_fields。M4 运行 cargo test --test http_tasks reject_input_without_writes。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### A1.1.3 静态可行性

[实施规格](../doc/plan/A/A1.1.3.md) · 分支 `codex/implement/a1.1.3`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `validate_single_node_limit` | 用上限 4 验证 4、5、6、i64::MAX | 仅 4 成功，其他返回上限错误。 |
| `reject_impossible_but_queue_busy` | 让两节点满载，再分别提交 5 卡和 1 卡 | 5 卡返回 422 且不入队。1 卡返回 201 QUEUED。 |

**验证入口**　分别运行 cargo test --lib validate_single_node_limit 和 M4 的 cargo test --test http_tasks reject_impossible_but_queue_busy。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### A1.1 申请边界

[实施规格](../doc/plan/A/A1.1.md) · 分支 `codex/implement/a1.1`

| 前置 | 操作 | 预期 |
|---|---|---|
| 固定节点容量 4、2。 | 验证两个同名合法申请，再验证 5 卡、空名和小数。 | 合法申请各有独立 ID。三类非法申请均在状态写入前拒绝。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### A1.2.1 有效转换

[实施规格](../doc/plan/A/A1.2.1.md) · 分支 `codex/implement/a1.2.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `task_transition_matrix` | 遍历 QUEUED、RUNNING 和两种结束动作 | 结果依次为应用取消、冲突、应用完成、应用取消，并覆盖 RUNNING 只可由 QUEUED 进入。 |
| `queued_complete_conflicts` | 满载时提交等待任务，再调用 complete | 返回冲突，保持 QUEUED，其他占用不变。 |

**验证入口**　运行 cargo test --lib task_transition_matrix。M4 运行 cargo test --test http_tasks queued_complete_conflicts。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### A1.2.2 终态保护

[实施规格](../doc/plan/A/A1.2.2.md) · 分支 `codex/implement/a1.2.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `finished_task_decision_matrix` | 遍历两终态和两种结束动作 | 每个终态的同向操作返回 AlreadyApplied，反向返回 Conflict。 |
| `terminal_action_preserves_winner` | 先完成正在运行的任务，再取消该 ID | HTTP 409 携带 COMPLETED。没有第二次释放。 |

**验证入口**　M1 运行 cargo test --lib finished_task_decision_matrix。M4 运行 cargo test --test http_tasks terminal_action_preserves_winner。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### A1.2 生命周期

[实施规格](../doc/plan/A/A1.2.md) · 分支 `codex/implement/a1.2`

| 前置 | 操作 | 预期 |
|---|---|---|
| 任务从队列经调度到 RUNNING。 | 完成一次、重复完成、再发取消。 | 依次返回有效完成、已执行、冲突，状态保持 COMPLETED。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### A2.1.1 初始库存

[实施规格](../doc/plan/A/A2.1.1.md) · 分支 `codex/implement/a2.1.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `fixed_cluster_inventory` | 读取固定规格和上限 | 只有 node-a 4、node-b 2，总量 6，上限 4。 |
| `fresh_db_has_fixed_nodes` | 对空测试 schema 应用迁移并查询 | 返回同样的两行，重复启动不多种行。 |

**验证入口**　M1 运行 cargo test --lib fixed_cluster_inventory。M3 运行 cargo test --test transactions fresh_db_has_fixed_nodes。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### A2.1.2 单节点约束

[实施规格](../doc/plan/A/A2.1.2.md) · 分支 `codex/implement/a2.1.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `no_cross_node_fit` | A 总 4 已占 2、B 总 2 已占 0，尝试 4 卡 | 两个 fits 都为 false。 |
| `fit_uses_node_boundary` | 用同一夹具试 2 卡，并构造占用超过容量的节点 | 两节点均可放下 2 卡，无效占用被拒绝。 |

**验证入口**　运行 cargo test --lib no_cross_node_fit 和 cargo test --lib fit_uses_node_boundary。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### A2.1 节点容量

[实施规格](../doc/plan/A/A2.1.md) · 分支 `codex/implement/a2.1`

| 前置 | 操作 | 预期 |
|---|---|---|
| 两节点规格 4、2，A 已占 2。 | 检查节点余量及 4 卡需求可放性。 | 余量分别为 2、2，所有节点均无法承接 4 卡。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### A2.2.1 足额独占

[实施规格](../doc/plan/A/A2.2.1.md) · 分支 `codex/implement/a2.2.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `running_has_one_full_allocation` | 放置 4 卡任务到 A，随后使它完成 | 运行时有效占用恰一份 4 卡，完成后为零并保留可审计的历史落点。 |
| `invalid_allocation_fails` | 构造 RUNNING 无落点或 A 合计 5 卡 | 返回不变量错误。 |

**验证入口**　运行 cargo test --lib running_has_one_full_allocation 与 cargo test --lib invalid_allocation_fails。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### A2.2.2 使用量口径

[实施规格](../doc/plan/A/A2.2.2.md) · 分支 `codex/implement/a2.2.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `resource_view_counts_only_running` | A 有 1 卡运行和 3 卡完成历史，B 有取消历史和等待任务 | A 为 4／1／3，B 为 2／0／2，顺序稳定。 |
| `resource_view_empty` | 空任务集合 | 两节点均出现，已分配为零。 |

**验证入口**　运行 cargo test --lib resource_view_counts_only_running 与 cargo test --lib resource_view_empty。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### A2.2 分配归属

[实施规格](../doc/plan/A/A2.2.md) · 分支 `codex/implement/a2.2`

| 前置 | 操作 | 预期 |
|---|---|---|
| A 中一项运行 1 卡，一项完成曾占 3 卡，B 无运行任务。 | 遍历任务和节点视图。 | A 当前只占 1 卡，B 为零，完成任务只有历史落点。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### B1.1.1 候选资格

[实施规格](../doc/plan/B/B1.1.1.md) · 分支 `codex/implement/b1.1.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `eligible_nodes_rejects_fragmentation` | 两个节点各剩 2，申请 4 | 候选列表为空。 |
| `eligible_nodes_exact_fit` | A 余 1、B 余 2，申请 2 | 候选只含 B。 |

**验证入口**　运行 cargo test --lib eligible_nodes。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### B1.1.2 Best Fit 与平局

[实施规格](../doc/plan/B/B1.1.2.md) · 分支 `codex/implement/b1.1.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `best_fit_keeps_four_gpu_node` | 空集群先算 2 卡，再在更新余量后算 4 卡 | 依次选择 B、A，满足 T11。 |
| `best_fit_tie_by_node_name` | 按 B、A 输入两个各余 2 的节点，申请 1 | 选择 node-a，改变输入次序仍选择 A。 |

**验证入口**　运行 cargo test --lib best_fit。M6 运行 cargo test --test acceptance t11_best_fit。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### B1.1 节点选择

[实施规格](../doc/plan/B/B1.1.md) · 分支 `codex/implement/b1.1`

| 前置 | 操作 | 预期 |
|---|---|---|
| 空集群 4、2；额外准备两节点各空 2 的夹具。 | 分别运行先 2 后 4 和碎片 4 的选点。 | 前者结果 B、A，后者候选为空。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### B1.2.1 队列次序与跳过队首

[实施规格](../doc/plan/B/B1.2.1.md) · 分支 `codex/implement/b1.2.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `queue_skips_blocked_head` | A 满、B 空 2，队列依次为 4、1 卡 | 只输出后一个任务到 B，旧 4 卡保持原序号。 |
| `queue_prioritizes_oldest_feasible` | 只余 1 卡，两条 1 卡等待按序号逆序输入 | 只安排序号较小的任务。 |
| `queue_spends_each_node_capacity_once` | A 无余量、B 余 2 卡，两项均申请 2 卡 | 本轮仅输出一条落到 B 的分配。后一次择点从更新后的轮内容量视图读取。 |

**验证入口**　运行 `cargo test --lib queue_`，覆盖队首跳过、受理顺序和逐台余量变化。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### B1.2.2 重新评估与多任务补位

[实施规格](../doc/plan/B/B1.2.2.md) · 分支 `codex/implement/b1.2.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `release_starts_all_fitting_jobs` | 集群满载，排队两项 1 卡，再取消 A 的 4 卡任务 | 两项同轮转 RUNNING on A，A 占 2／4，B 占 2／2。 |
| `repeated_end_does_not_reschedule` | 完成和补位成功后重放结束 | 无新状态变更，已补位任务保持原占用。 |

**验证入口**　M2 运行 `cargo test --lib queue`。M3 在专用测试库运行 `cargo test --test transactions release_starts_all_fitting_jobs` 和 `cargo test --test transactions repeated_end_does_not_reschedule`。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### B1.2 等待与唤醒

[实施规格](../doc/plan/B/B1.2.md) · 分支 `codex/implement/b1.2`

| 前置 | 操作 | 预期 |
|---|---|---|
| 满载，队列先 4 卡后 1 卡。 | 先释放 B，再释放原 A 的 4 卡。 | B 先接 1 卡，4 卡顺序不变并最终在 A 补位。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### B2.1.1 事务与串行写入

[实施规格](../doc/plan/B/B2.1.1.md) · 分支 `codex/implement/b2.1.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `schedule_rollback_preserves_original_state` | 满载且有可补位任务，用测试触发器中止补位后调用 complete | 原任务仍 RUNNING，接替任务仍 QUEUED，占用不变，对外失败。 |
| `committed_end_includes_backfill` | 移除测试故障再完成 | 原任务终结、接替任务运行在同一已提交结果中。 |

**验证入口**　设置 `TEST_DATABASE_URL`，运行 `cargo test --test transactions schedule_rollback_preserves_original_state` 和 `cargo test --test transactions committed_end_includes_backfill`。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### B2.1.2 资源释放与重放

[实施规格](../doc/plan/B/B2.1.2.md) · 分支 `codex/implement/b2.1.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `replay_keeps_replacement_allocation` | B 的 2 卡任务取消后等待任务接手 B，再重放原取消 | 返回 already_applied，接替者仍 RUNNING，B 仍 2／2。 |
| `cancel_queued_does_not_release` | 满载时取消等待任务 | 目标 CANCELED 且无落点，所有运行占用不变。 |

**验证入口**　运行 cargo test --test transactions replay_keeps_replacement_allocation 和 cargo test --test transactions cancel_queued_does_not_release，使用专用测试库。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### B2.1.3 持久状态与回读

[实施规格](../doc/plan/B/B2.1.3.md) · 分支 `codex/implement/b2.1.3`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `persisted_state_survives_reconnect` | 满载、追加等待并保留终态历史后重建连接池 | 任务、顺序、当前占用和历史值一致，后续结束可补位。 |
| `db_rejects_invalid_state_node_pair` | 在独立测试事务插入没有节点的 RUNNING 行 | SQL 约束报错，坏行未提交。 |
| `t12b_two_processes_share_state` | 两个真正独立的子进程共享同一隔离 schema，跨进程执行提交、查询、完成和取消 | 两侧状态一致，停掉发起提交的进程后另一个仍可继续处理，1 卡接替者未丢失或多占。 |

**验证入口**　运行 `cargo test --test transactions persisted_state_survives_reconnect`、`cargo test --test transactions db_rejects_invalid_state_node_pair`。M4 在显式测试环境中运行 `cargo test --test runtime_contract t12b_two_processes_share_state`。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### B2.1 变更与留存

[实施规格](../doc/plan/B/B2.1.md) · 分支 `codex/implement/b2.1`

| 前置 | 操作 | 预期 |
|---|---|---|
| A 满载且有 4 卡等待，B 满载。 | 注入补位失败再结束 A，确认回滚后清除故障并重试。 | 第一次原任务仍运行，等待仍排队。第二次原任务终结，接替任务足额运行且回读一致。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### B2.2.1 P0 并发竞争

[实施规格](../doc/plan/B/B2.2.1.md) · 分支 `codex/implement/b2.2.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `t9a_last_gpu_is_allocated_once` | 两请求同步争最后 1 卡 | 一个新任务 RUNNING on B，一个 QUEUED 无节点，占用 4／4、2／2。 |
| `t9b_concurrent_end_has_one_winner` | 并发终结 A 运行任务并重放 | 原任务终态唯一，4 卡接替者一直在 A，再提交 1 卡仍等待。 |

**验证入口**　设置 `TEST_DATABASE_URL` 与 `TEST_BIND_ADDR` 后运行 `cargo test --test http_concurrency`。两种模式分别留证，M6 重跑同一入口。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### B2.2.2 P1 重启恢复与压力

[实施规格](../doc/plan/B/B2.2.2.md) · 分支 `codex/implement/b2.2.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `m8_process_restart_preserves_queue_and_resumes_backfill` | 有 RUNNING 和 QUEUED 时替换服务进程并结束一项运行任务 | 重启前后快照一致，旧等待项后来能运行。 |
| `m8_mixed_load_preserves_gpu_capacity_and_task_identity` | 执行有固定种子和并发度的混合操作 | 所有已验证快照满足容量、状态和占用不变量。 |

**验证入口**　设置隔离的 `TEST_DATABASE_URL` 与 `TEST_BIND_ADDR=127.0.0.1:0`，运行 `cargo test --locked -p mini_ai_platform --test m8_recovery --test m8_concurrency`；M4 的 `http_concurrency` 作为 P0 并发回归另行运行。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### B2.2 并发与恢复

[实施规格](../doc/plan/B/B2.2.md) · 分支 `codex/implement/b2.2`

| 前置 | 操作 | 预期 |
|---|---|---|
| 单实例与双进程两组夹具，各自使用独立 PostgreSQL schema。 | 分别制造末卡提交竞争和并发结束。 | 两种部署方式下末卡和终态各有一个胜者，节点容量与有效占用始终相容。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### C1.1.1 提交受理反馈

[实施规格](../doc/plan/C/C1.1.1.md) · 分支 `codex/implement/c1.1.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `submit_reports_running_or_queued` | 空库提交 4、2、1 卡 | 三个响应均 201，状态依次 RUNNING、RUNNING、QUEUED，落点为 A、B、null。 |
| `submit_reports_input_errors` | 在同一视图下提交 5 卡、空名和损坏 JSON | 依次为 422 上限、422 名称、400 JSON 错误，快照不变。 |
| `submit_reports_name_error_first` | 同一个 JSON 对象里名称为空白，gpu_count 又不是整数 | 返回 422 INVALID_NAME，按已约定的字段顺序在写入前拒绝。 |
| `t12a_backend_requires_environment` | 独立进程逐项移除、置空或填错 `DATABASE_URL`、`DB_SCHEMA` 和 `BIND_ADDR` | 退出失败且无就绪信号，错误包含变量名，测试 DSN 中的敏感片段不出现。 |
| `t12a_backend_binds_from_environment` | 两个测试 schema 各有不同标记任务，通过环境选择其中一个并指定监听地址 | 在给定地址或请求的 OS 分配端口能调用 `GET /api/v1/overview`。只看见选定 schema 的标记，另一个 schema 无变更。 |

**验证入口**　设置 `TEST_DATABASE_URL` 和 `TEST_BIND_ADDR`，运行 `cargo test --test http_tasks submit_reports` 及 `cargo test --test runtime_contract t12a_backend`。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### C1.1.2 完成与取消反馈

[实施规格](../doc/plan/C/C1.1.2.md) · 分支 `codex/implement/c1.1.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `end_reports_replay_and_conflict` | 完成运行任务、再完成、再取消 | 200 applied、200 already_applied、409 含 COMPLETED。 |
| `end_rejects_completing_queued_task` | 对满载时排队的任务调用 complete | 409，`error.task.status` 为 `QUEUED`，`current_node` 为 `null`，任务和节点占用保持不变。 |
| `end_rejects_missing_id` | 对 complete、cancel 分别使用坏 UUID 和有效但未命中 UUID | 两条路由均返回 400 INVALID_TASK_ID 或 404 TASK_NOT_FOUND，均有 `error.task: null`，可读视图不变。 |

**验证入口**　运行 cargo test --test http_tasks end_reports 与 cargo test --test http_tasks end_rejects。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### C1.1 任务操作 API

[实施规格](../doc/plan/C/C1.1.md) · 分支 `codex/implement/c1.1`

| 前置 | 操作 | 预期 |
|---|---|---|
| 空集群，HTTP 可访问。 | 先提交 4、2、1，再完成首项、重放并尝试相反动作。 | 受理状态分别为运行、运行、排队。完成自动补位，重放成功但无变化，相反动作冲突。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### C1.2.1 任务查询视图

[实施规格](../doc/plan/C/C1.2.1.md) · 分支 `codex/implement/c1.2.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `overview_task_current_node` | 运行任务有节点，终态任务保存历史节点，等待任务无节点 | 只 RUNNING 输出非空 current_node，任务按受理顺序返回。 |
| `overview_tasks_empty_array` | 查询初始化数据库 | tasks 是 []。 |

**验证入口**　运行 cargo test --test http_overview overview_task。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### C1.2.2 集群查询视图

[实施规格](../doc/plan/C/C1.2.2.md) · 分支 `codex/implement/c1.2.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `overview_nodes_include_idle` | A 占 1、B 空闲 | 两行分别为 total/allocated/free 4/1/3 和 2/0/2。 |
| `overview_reads_consistent_snapshot` | 写操作与多次 overview 读取交错 | 每份响应的任务与占用吻合，并至少观察到变更前后的状态。 |
| `overview_rejects_unavailable_or_invalid_state` | 分别测试数据库连接不可用与测试库人为制造的超额占用 | 分别返回 503 和 500，不伪造空集群或负余量。 |

**验证入口**　运行 `cargo test --test http_overview overview_`，使用专用测试库并提供真实 HTTP 测试地址。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### C1.2 任务与节点查询 API

[实施规格](../doc/plan/C/C1.2.md) · 分支 `codex/implement/c1.2`

| 前置 | 操作 | 预期 |
|---|---|---|
| A 中一项 RUNNING 1 卡和一项历史已完成，B 空闲。 | 读 GET /api/v1/overview 并交叉计算占用。 | A 已分配 1、空闲 3，B 已分配 0、空闲 2，终态行 current_node 为 null。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### C2.1.1 任务提交入口

[实施规格](../doc/plan/C/C2.1.1.md) · 分支 `codex/implement/c2.1.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `form_rejects_invalid_count` | 输入空名、1.5 或 5，尝试提交 | 显示对应提示，没有发出 API 写请求。 |
| `form_accepts_queued_task` | 发出提交，延迟 201 QUEUED 响应。在响应到达前再次点击。 | 等待显示为受理成功。第一次请求进行中不发第二次请求。 |

**验证入口**　运行 npm --prefix web run test -- --run src/components/TaskForm.test.tsx。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### C2.1.2 任务完成与取消控件

[实施规格](../doc/plan/C/C2.1.2.md) · 分支 `codex/implement/c2.1.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `task_actions_match_status` | 遍历四状态并检查可访问按钮 | 动作依次为仅取消、完成和取消、无、无。 |
| `stale_task_action_refreshes` | 发送取消，服务端返回 409 和 COMPLETED | 显示真实终态，最新快照里不再出现结束按钮。 |

**验证入口**　运行 npm --prefix web run test -- --run src/components/TaskActions.test.tsx。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### C2.1 提交与任务控制

[实施规格](../doc/plan/C/C2.1.md) · 分支 `codex/implement/c2.1`

| 前置 | 操作 | 预期 |
|---|---|---|
| 浏览器已有 RUNNING 任务，保留了旧页面快照。 | 提交等待任务，在另一独立会话完成占卡任务，再从仍旧的页面尝试取消原任务。 | 服务返回冲突，旧页面提示真实终态并刷新，候补任务显示新的落点，原任务的结束按钮消失。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### C2.2.1 任务列表与状态展示

[实施规格](../doc/plan/C/C2.2.1.md) · 分支 `codex/implement/c2.2.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `table_renders_four_states` | 给四状态与两个同名任务 | 四种状态可辨，两行不合并，非运行节点未分配。 |
| `table_renders_promoted_task` | 把一个任务从 QUEUED/no node 更新为 RUNNING/node-a | 同一 ID 行更新显示，其他行保留。 |

**验证入口**　运行 npm --prefix web run test -- --run src/components/TaskTable.test.tsx。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### C2.2.2 节点展示与整份快照刷新

[实施规格](../doc/plan/C/C2.2.2.md) · 分支 `codex/implement/c2.2.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `latest_overview_wins` | 后发读取先成功，让较早读取分别迟到成功、迟到失败 | 新任务及两个节点数据保留，旧失败不得把 phase 改为 stale 或 error。 |
| `overview_failure_phase` | 分别让首次读取与已有成功快照后的最新读取失败 | 首次失败为 error；已有快照时保留其原值并标 stale。 |
| `nodes_render_allocated_and_free` | 取得 A 1／4、B 2／2 的快照 | 同时显示 A 空 3、B 空 0，任务与节点吻合。 |
| `t12a_web_env_proxy` | 真实代理访问夹具 API，再分别缺参、提供无效值、保留有效 `.env` 文件或占用端口 | 按外部环境生效。无效配置立即退出，`.env` 内容不补齐缺失值。 |
| `t12a_web_build_is_deployment_independent` | 无开发监听变量也可构建，再用假代理地址和假凭证标记复验 | 静态包无上述标记，应用使用同源相对 API。 |

**验证入口**　运行 `npm --prefix web run test -- --run src/App.test.tsx`。在独立测试 API 启动后执行 `npm --prefix web run test:runtime-env`，M5 验收、M6 重跑。记录真实监听、代理和构建检查，不记录注入的凭证。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### C2.2.3 异常提示和恢复

[实施规格](../doc/plan/C/C2.2.3.md) · 分支 `codex/implement/c2.2.3`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `feedback_distinguishes_queued_from_failure` | 分别模拟 201 QUEUED、422 和 503 | 分别显示已受理、输入错误与服务不可用。 |
| `feedback_preserves_last_snapshot` | 已有数据后刷新失败，再恢复并刷新 | 失败时保留旧数据并提示未刷新，成功后整份更新并清除提示。C2.2.2 独立验首次无快照的 error。 |

**验证入口**　运行 npm --prefix web run test -- --run src/components/OperationFeedback.test.tsx 与相关 App 用例。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### C2.2 状态与反馈

[实施规格](../doc/plan/C/C2.2.md) · 分支 `codex/implement/c2.2`

| 前置 | 操作 | 预期 |
|---|---|---|
| 旧快照显示满载并存在等待项。 | 完成运行任务，返回新快照后让旧请求迟到。 | 后续仍显示等待项已在正确节点运行，新资源量不被旧响应覆盖。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### D1.1.1 4、2、1 卡与释放补位

[实施规格](../doc/plan/D/D1.1.1.md) · 分支 `codex/implement/d1.1.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `t1_to_t4_submission_and_backfill` | 在空库按 4、2、1、完成首项走完整序列 | 每一步任务状态、节点归属、已分配、空闲和总量全部相符。 |
| `t1_to_t4_read_consistency` | 在每次写入后计算快照中 RUNNING 的每节点卡数 | 每份数据都与 allocated 等价，等待项没有占用。 |

**验证入口**　设置 `TEST_DATABASE_URL` 和 `TEST_BIND_ADDR`，运行 `cargo test --test acceptance t1_to_t4`，覆盖主序列和读视图一致性断言。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### D1.1.2 结束重放与错误回归

[实施规格](../doc/plan/D/D1.1.2.md) · 分支 `codex/implement/d1.1.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `t5_replay_after_reassignment` | 重复完成甲与重复取消乙都发生在资源已补位后 | 没有额外释放，接替者都维持运行，反向动作保留原终态。 |
| `t6_invalid_and_missing_are_unchanged` | 逐项发送损坏 JSON 和非法申请，对两个结束路由分别发送坏 ID 和未知 ID | 返回 400、422 或 404 的确切类别，其他任务和容量不变。 |

**验证入口**　运行 cargo test --test acceptance t5_ 与 cargo test --test acceptance t6_，设置专用 TEST_DATABASE_URL。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### D1.1 核心验收

[实施规格](../doc/plan/D/D1.1.md) · 分支 `codex/implement/d1.1`

| 前置 | 操作 | 预期 |
|---|---|---|
| 新测试库，无任务。 | 执行 4、2、1 卡、完成首项、结束重放和非法操作。 | 符合 T1–T6 每步预期，状态与资源一致。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### D1.2.1 约束与并发回归

[实施规格](../doc/plan/D/D1.2.1.md) · 分支 `codex/implement/d1.2.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `t7_fragmentation_and_queued_cancel` | 按夹具造出两侧各空 2，申请 4 后取消 | 任务曾 QUEUED 后 CANCELED，A 占 2／4、B 0／2 不变。 |
| `t8_release_fills_multiple` | 满载、排两个 1 卡，取消 A | 两者都在 A，A 2／4、B 2／2。 |
| `t10_skip_head_then_recover` | 满载、排 4 和 1，先结束 B 再结束 A | 1 卡先在 B，4 卡等待后在 A 启动，两个节点每步均匹配。 |
| `t11_best_fit` | 空库提交 2、4 | 两者分别落 B、A。 |

**验证入口**　设置 `TEST_DATABASE_URL` 与 `TEST_BIND_ADDR`，运行 `cargo test --test acceptance`、`cargo test --test http_concurrency`、`cargo test --test runtime_contract`。准备可核对的测试 API 与 Web 环境后运行 `npm --prefix web run test:runtime-env`。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### D1.2.2 浏览器真实链路

[实施规格](../doc/plan/D/D1.2.2.md) · 分支 `codex/implement/d1.2.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `browser_drives_real_scheduler` | 通过 UI 从空载提交 4、2、1，完成甲，再取消乙 | 浏览器显示排队与补位，API 对照得到 A 1／4、B 0／2，终态及落点正确。 |
| `browser_reads_api_after_mutations` | 在每个动作后用测试进程请求后端 | 页面和后端快照匹配，验证未使用网络拦截伪造业务响应。 |
| `browser_reports_invalid_and_stale_action` | 提交非法数量。另开会话先完成原运行任务，从旧页面尝试取消 | 非法输入可纠正，已有任务和占用不变。过时动作得到冲突提示，刷新后看到真实终态。 |

**验证入口**　先按 E2 准备测试库和 Playwright Chromium，在 web/ 运行 npx playwright test tests/e2e/lifecycle.spec.ts。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### D1.2 跨模块验证

[实施规格](../doc/plan/D/D1.2.md) · 分支 `codex/implement/d1.2`

| 前置 | 操作 | 预期 |
|---|---|---|
| 两个独立初始环境分别用于真实 API 和浏览器。 | 先做碎片、队首跳过与竞态，再走 UI 的等待与补位。 | 所有约束用例通过，页面与服务的终态和资源相符。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### D2.1.1 Pod 或 Job 映射

[实施规格](../doc/plan/D/D2.1.1.md) · 分支 `codex/implement/d2.1.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `job_manifest_contract` | 解析示例 YAML 检查字段层级 | batch/v1 Job，Pod spec 包含 restartPolicy 与单容器，parallelism 和 completions 为 1。 |
| `job_mapping_review` | 用一项 2 卡任务对照文档和 YAML | 能跟踪平台 ID 至 Job、Pod 及一个节点上的 2 卡请求。 |

**验证入口**　离线使用 Python 3 与 PyYAML 解析示例并逐项审阅 spec.template.spec。M7 记录字段检查。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### D2.1.2 GPU 资源声明与分配

[实施规格](../doc/plan/D/D2.1.2.md) · 分支 `codex/implement/d2.1.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `gpu_request_limits_review` | 离线检查示例的 GPU 声明 | limits.nvidia.com/gpu 为 2。若再写 requests，值相等。 |
| `gpu_per_node_explanation` | 复演总量够但单台不足的场景 | 正文明确只依据同一节点可提供的资源放置。 |

**验证入口**　人工审查示例与 Kubernetes GPU 官方说明，并记录单节点反例。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### D2.1.3 模拟与真实集群分工

[实施规格](../doc/plan/D/D2.1.3.md) · 分支 `codex/implement/d2.1.3`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `kubernetes_responsibility_review` | 从平台提交走到容器启动及取消 | 每个环节都指向单一责任方，删除 Job 与设备回收的时点区分清楚。 |

**验证入口**　按任务生命周期逐步人工走读责任表，核对示例没有 nodeName。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### D2.1 工作负载及集群分工

[实施规格](../doc/plan/D/D2.1.md) · 分支 `codex/implement/d2.1`

| 前置 | 操作 | 预期 |
|---|---|---|
| 平台任务申请 2 张卡。 | 对照 JSON 概念、Job YAML 和责任表走查从提交到容器启动。 | YAML 的卡数、单 Pod 语义与责任表一致，无双重资源承诺。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### D2.2.1 真实任务状态同步

[实施规格](../doc/plan/D/D2.2.1.md) · 分支 `codex/implement/d2.2.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `job_state_table_review` | 用 Pending、Running、Job Complete、Job Failed、主动删除、无取消请求但 Job 缺失逐行检查 | 每个状态有独立证据，失败和缺失不会被当成主动取消。 |
| `watch_relist_review` | 模拟 watch 中断且 resourceVersion 过期 | 文档指引重新 LIST 再建立 watch，防止漏掉终态。 |

**验证入口**　对照 Kubernetes Job 和 API Concepts 官方资料，人工执行一轮状态表走查。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### D2.2.2 Pending 诊断

[实施规格](../doc/plan/D/D2.2.2.md) · 分支 `codex/implement/d2.2.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `pending_unscheduled_case` | PodScheduled=False，事件 Insufficient nvidia.com/gpu | 先检查可用扩展资源和单节点容量。 |
| `pending_bound_case` | 已分配 node-b，事件 ImagePullBackOff 或 FailedMount | 先排查镜像引用、拉取凭据或卷事件，区分于未调度。 |
| `pending_unknown_case` | 落点条件和事件都不足以判断 | 先补查 Pod 状态和事件，保留信息不足分支。 |

**验证入口**　按上表人工走通命令、观测结果及下一步。无集群时将证据标为文档走查。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### D2.2 状态与排障

[实施规格](../doc/plan/D/D2.2.md) · 分支 `codex/implement/d2.2`

| 前置 | 操作 | 预期 |
|---|---|---|
| 同一份 Job 示意先未落点，随后落点但镜像拉取失败。 | 按诊断步骤阅读事件，再按状态表判断平台显示。 | 两步都能区分等待原因。终态依据 Job 条件或已确认取消，而非对象存在。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### E1.1.1 范围与责任归属

[实施规格](../doc/plan/E/E1.1.1.md) · 分支 `codex/implement/e1.1.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `requirements_trace_review` | 以原题每个必做分组和 AI 使用要求为输入 | 全部能定位主责和可查看的预期证据，没有归属歧义。 |
| `trace_concurrency_gate` | 查末卡争抢与并发终态 | B2.2.1、T9a/T9b 和 M2–M4 PR 的门槛都明确。 |
| `trace_runtime_gate` | 查每类进程环境配置及无状态交接 | M4 后端 T12a/T12b、M5 Web T12a、M6 全部复验、M9 独立复现都有实际证据入口。 |

**验证入口**　核对 doc/plan/README.md 的模块索引与验收矩阵，并逐条检查源码计划的相对链接。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### E1.1.2 分歧与计划修订

[实施规格](../doc/plan/E/E1.1.2.md) · 分支 `codex/implement/e1.1.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `revision_traces_downstream` | 模拟修改队首跳过策略 | 能够定位受理语义、Web 提示和 T10，写出旧新版及审批状态。 |

**验证入口**　走查 doc/plan/DECISIONS.md 的一条完整记录，将受影响 ID 与索引和验收表核对。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### E1.1 计划基线

[实施规格](../doc/plan/E/E1.1.md) · 分支 `codex/implement/e1.1`

| 前置 | 操作 | 预期 |
|---|---|---|
| v0.1 留队首策略未定，v0.2 允许跳过。 | 从决定记录追踪 B1.2、C1、C2、D1。 | 找到新的 T10 期望、受影响行为及待批准版本。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### E1.2.1 分支与提交轨迹

[实施规格](../doc/plan/E/E1.2.1.md) · 分支 `codex/implement/e1.2.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `pr_group_trace_review` | 审 M2–M4 的样表 | 能分别从 M2、M3、M4 跳到证据和候选提交，每组直接前置明确。 |

**验证入口**　计划审查对照索引 DAG 和 PR 样表。实现后审查时查看 git log --oneline 与实际 PR 变更。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### E1.2.2 逐 PR 人工审计

[实施规格](../doc/plan/E/E1.2.2.md) · 分支 `codex/implement/e1.2.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `pr_approval_revision_review` | 草稿候选已批准，随后修正关键代码并产生新 commit | 旧批准不自动覆盖更新版本，影响项重新复验并获得批准。 |
| `optional_m8_dependency_review` | 分别审查纳入与不纳入 M8 的 M9 | 选做时明确等待其合并。不选时只规定两条 P0 直接前置。 |

**验证入口**　按 PR 样表走查两个候选版本及 M8 两路径，实施后从 PR 实际记录核对批准人、commit 和状态。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### E1.2 分支与人工审批

[实施规格](../doc/plan/E/E1.2.md) · 分支 `codex/implement/e1.2`

| 前置 | 操作 | 预期 |
|---|---|---|
| M2–M4 候选已测，M5–M6 需要合并。 | 核对前置提交、候选 SHA 和人工审批记录。 | 只有依赖已合入且当前候选获批才允许合并，证据分节点可查。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### E2.1.1 README 与本地启动

[实施规格](../doc/plan/E/E2.1.1.md) · 分支 `codex/implement/e2.1.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `readme_from_fresh_workspace` | 按 README 在临时环境准备依赖和空库 | 前后端启动后真实 API 返回两节点，浏览器完成主线。 |
| `readme_tests_are_runnable` | 按 README 配置专用测试库并运行所列命令 | 实际测试入口与文档一致，失败能从错误信息定位依赖。 |

**验证入口**　由 E2.1.2 从干净副本逐条复演命令。README 补充实际有效的版本和端口。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### E2.1.2 干净环境独立复验

[实施规格](../doc/plan/E/E2.1.2.md) · 分支 `codex/implement/e2.1.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `handoff_clean_run` | 从干净副本按 README 获得两个真实服务 | 可提交任务、看到等待并触发补位，API 和 UI 数据相符。 |
| `handoff_verification_matches_commit` | 检查所有测试输出和演示证据 | 记录指向该候选 commit，包含后端与 Web 环境配置、跨实例竞争与交接的实际结果和已知限制。 |

**验证入口**　按 README 注入变量，执行 `cargo test --locked`、前端组件测试、`npm --prefix web run test:runtime-env` 及 Playwright 主线。使用隔离的开发和测试库，结果与候选 commit 记录于 `docs/verification.md`。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### E2.1 复现与文档

[实施规格](../doc/plan/E/E2.1.md) · 分支 `codex/implement/e2.1`

| 前置 | 操作 | 预期 |
|---|---|---|
| 陌生评审环境，只有 README 可用。 | 按说明启动并跑 Web 关键操作和自动化用例。 | 无隐含前提，操作及测试结果可与文档对应。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### E2.2.1 AI 使用说明

[实施规格](../doc/plan/E/E2.2.1.md) · 分支 `codex/implement/e2.2.1`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `ai_report_traceability_review` | 逐条抽查工具、协助、纠错、验证四问 | 实际事件和计划设想清楚分开，关键结论有证据入口。 |

**验证入口**　人工对照计划审查记录、PR 证据及 docs/verification.md。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### E2.2.2 最终提交与已知风险

[实施规格](../doc/plan/E/E2.2.2.md) · 分支 `codex/implement/e2.2.2`

| 用例 | 前置与操作 | 预期结果 |
|---|---|---|
| `handoff_links_versions_review` | 以评审视角打开仓库和核心 PR，检查候选 commit | 链接可读且 PR 与测试结果指向交付版本。 |
| `handoff_open_issues_review` | 检查 M8 取舍和其余未完成事项 | P0 缺口阻断 M9 通过。截止时如仍有缺口，实际提交材料保留未完成原因、风险和下一步。 |

**验证入口**　核对 git rev-parse HEAD、前置 PR 状态、交付链接和 docs/verification.md。私有仓库按指定评审身份验证只读访问。

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

### E2.2 审计与交付

[实施规格](../doc/plan/E/E2.2.md) · 分支 `codex/implement/e2.2`

| 前置 | 操作 | 预期 |
|---|---|---|
| 准备同一 commit 的 README、YAML、AI 说明和测试记录。 | 从评审账号读链接，按交付清单追溯验证和风险。 | 源码、PR、测试和文档对应同一候选，缺口有明确说明。 |

- [x] 先编写并执行测试，或按用例做文档走查。
- [x] 完成本项交付，复验并保留候选证据。

## M10　用户追加的平台扩展

**直接前置**　M2–M7（在 M10 开发时已是 `main` 基线）。M10 使用独立分支 `codex/implement/m10-console-clusters`，并通过 PR #1 经用户审批后合入 `main`。

| 验收用例 | 操作 | 预期结果 |
|---|---|---|
| `simulated_node_yaml_lifecycle` | 管理员在模拟集群提交节点 YAML，再改容量并删除；普通用户尝试修改。 | 管理员操作生效并更新 GPU 位置，普通用户由服务端拒绝；模拟节点配置保存到 PostgreSQL。 |
| `simulated_workload_yaml_idempotency` | 在模拟集群上传 Job 与 Deployment YAML，以同一请求标识重试，再取消。 | YAML 被解析成平台 GPU 任务，副本 GPU 数计入需求；重试只返回原任务，不重复分配。 |
| `kubernetes_workload_yaml_idempotency` | 在 kind 上传 Job 与 Deployment YAML，重放提交并取消。 | 真实集群中各创建一个对应对象；重试不产生第二个对象，取消删除受管理对象。 |
| `cli_submit_status` | CLI 经 Keycloak 获取身份，提交 YAML、用相同 request id 重试并查询状态。 | 输出一个稳定任务 ID；数据库及集群里只有一个任务，状态查询返回 API 实际结果。 |
| `cluster_location_configuration` | 从环境变量配置模拟与真实集群的 provider、region 及节点位置。 | 侧边栏显示所选集群来源，GPU 节点经 API 返回坐标并显示在地球上；真实容量读取 Kubernetes。 |

**验证入口**　`TEST_DATABASE_URL=... TEST_BIND_ADDR=127.0.0.1:0 cargo test --locked --workspace`；`cargo clippy --locked --workspace --all-targets -- -D warnings`；在 `web/` 中运行 `npm test -- --run`、`npx tsc --noEmit` 和 `npm run build`；`python3 tests/test_kubernetes_manifest.py`。真实 Keycloak/kind 端到端场景运行 `tests/ci/console-e2e.sh`，需要 Docker、kind、kubectl 和隔离 PostgreSQL。

- [x] 验收用例先于实现并保留红绿证据。
- [x] 全量测试、PR 证据及人工审批对应同一个 M10 候选 commit。
