# 交付清单

[GitHub 仓库](https://github.com/looksaw2/mini_ai_platform) 的 `main` 已在 `0f447a7` 合入 [M10 PR #1](https://github.com/looksaw2/mini_ai_platform/pull/1)。本次待审的[功能分支](https://github.com/looksaw2/mini_ai_platform/tree/codex/configurable-platform-policies) 还包括调度并发、容器部署、可切换策略与浏览器联测。复现这些功能时请检出该分支。

```sh
git clone --branch codex/configurable-platform-policies https://github.com/looksaw2/mini_ai_platform.git
cd mini_ai_platform
```

按 [Docker Compose](../deployment/docker/README.md) 说明启动 PostgreSQL、Rust API 和 Web。首次启动使用没有任务的演示集群时，依次提交 4 卡、2 卡、1 卡任务。前两项分别占满 node-a 与 node-b，第三项等待。完成第一项后，第三项应在 node-a 运行。

| 项目 | 审阅位置或进度 |
|---|---|
| 实现及依赖 | [README](../README.md)、[环境示例](../.env.example) |
| 模块分支与计划 | [实施清单](IMPLEMENT.md)、[候选和合并前置](review-status.md) |
| 验收结果 | [干净副本验证](verification.md)、[调度算法与浏览器联测](scheduling-policies.md) |
| Kubernetes | [五问](kubernetes.md)、[两卡 Job YAML](../examples/kubernetes/gpu-job.yaml)、[Job 生成器](../examples/kubernetes/render_gpu_job.py) |
| AI 使用 | [AI 使用说明](ai-usage.md) |
| 远端仓库、各 PR、评审身份读权限 | [GitHub 仓库](https://github.com/looksaw2/mini_ai_platform) 的 `origin` 已配置；[M10 PR #1](https://github.com/looksaw2/mini_ai_platform/pull/1) 与实现 SHA 已在[候选和合并前置](review-status.md)登记。 |
| 人工批准与签收 | 新策略分支的合并由用户按 PR 审查，最终签收绑定审定的提交。 |
| M8 | 独立候选 `codex/feat/recovery`。已执行单独的重启与压力测试，保留为选做候选。 |
| M10 | 模拟节点 YAML、模拟及真实 Job/Deployment YAML、CLI、环境配置的集群来源和 GPU 地点已实现并通过本轮自动验收；实现 SHA、PR 和证据见[候选审批表](review-status.md)及[复验记录](verification.md#m10-用户追加范围复验)。 |

在目标集群部署 Kubernetes 示例前，需要确认 GPU 驱动、设备插件和镜像兼容性。示例清单通过离线验证，临时 kind 集群以模拟扩展资源验证 Job 和 Deployment。物理 GPU 和云厂商网络未在该环境验证。默认调度允许跳过队首，持续涌入小任务时大任务可能延迟。切换严格 FIFO 可避免后续小任务插队，但会使部分 GPU 暂时闲置。
