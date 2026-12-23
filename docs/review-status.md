# 主线实现与 PR 状态

当前实现以 GitHub `main` 为准。原题 M0–M9 基线已经在 M10 开始前进入主线；后续各项按 PR 独立验收并由用户逐 PR 审批。状态链接指向 GitHub 的最终记录。

| 范围 | PR | 状态与证据 |
|---|---:|---|
| M0–M9 原题基线 | — | 已在 M10 的基线 `471b321` 上；各阶段测试记录见[复验记录](verification.md)与[实施验收索引](implementation-evidence.md)。M8 原选做分支的测试已迁入当前 workspace，见 PR #15。 |
| M10 YAML、CLI、集群和地点 | [#1](https://github.com/looksaw2/mini_ai_platform/pull/1) | 已合入 `main`；合并提交 `0f447a7`。 |
| 并发策略与部署验收 | [#2](https://github.com/looksaw2/mini_ai_platform/pull/2) | 已合入 `main`；环境变量选择调度锁策略并补充 Compose、双进程和 kind 验收。 |
| Kubernetes Web/CLI 核心控制台 | [#3](https://github.com/looksaw2/mini_ai_platform/pull/3) | 已合入 `main`；资源浏览、工作负载操作和 CLI 验收记录见 `verification.md`。 |
| M11 优先级与老化 | [#4](https://github.com/looksaw2/mini_ai_platform/pull/4) | 已合入 `main`。 |
| M12 异构 GPU 清单与调度策略 | [#5](https://github.com/looksaw2/mini_ai_platform/pull/5) | 已合入 `main`。 |
| M13 PostgreSQL outbox 与多副本协调 | [#6](https://github.com/looksaw2/mini_ai_platform/pull/6) | 已合入 `main`。 |
| M14 `GpuWorkload` CRD 与控制器 | [#7](https://github.com/looksaw2/mini_ai_platform/pull/7) | 已合入 `main`。 |
| M15 节点故障恢复 | [#8](https://github.com/looksaw2/mini_ai_platform/pull/8) | 已合入 `main`。 |
| M16 排队原因与 ETA | [#10](https://github.com/looksaw2/mini_ai_platform/pull/10) | 已合入 `main`。 |
| M17 任务筛选、分页和详情 | [#11](https://github.com/looksaw2/mini_ai_platform/pull/11) | 已合入 `main`。 |
| M18 健康检查与 Prometheus 指标 | [#13](https://github.com/looksaw2/mini_ai_platform/pull/13) | 已合入 `main`；Controller 的真实 kind Service scrape 在 M19 集成验收中通过。 |
| M19 开放挑战集成验收 | [#14](https://github.com/looksaw2/mini_ai_platform/pull/14) | 已合入 `main`；该 PR head 的 GitHub Actions 5/5 检查通过，覆盖完整 Compose、kind、CLI/Web、Controller、节点故障和 Chaos Mesh 验收。 |
| M8 进程重启与混合负载回归 | [#15](https://github.com/looksaw2/mini_ai_platform/pull/15) | 本 PR 迁入当前 workspace 并通过本地 PostgreSQL 验收；GitHub 合并状态和检查以链接为准。 |

依赖关系保持原模块编号：M11 → M12 → M13 → M14 → M15 → M16 → M17 → M18 → M19；M8 是原题的独立 P1 验收，不重排 M0–M19。最终每项结果及剩余限制见[交付清单](handoff.md)。
