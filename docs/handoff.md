# 交付清单

本地完整 P0 候选分支为 `codex/docs/handoff`。候选版本以该 ref 和 [验证记录](verification.md) 为准，人工签收后再登记交付 SHA。

| 项目 | 审阅位置或进度 |
|---|---|
| 实现及依赖 | [README](../README.md)、[环境示例](../.env.example) |
| 模块分支与计划 | [实施清单](IMPLEMENT.md)、[候选和合并前置](review-status.md) |
| 验收结果 | [干净副本验证](verification.md) |
| Kubernetes | [五问](kubernetes.md)、[Job 示例](../examples/kubernetes/render_gpu_job.py) |
| AI 使用 | [AI 使用说明](ai-usage.md) |
| 远端仓库、各 PR、评审身份读权限 | 当前 Git 仓库无远端配置。待提供远端和发布授权后记录真实链接及读权限。 |
| 人工批准与签收 | 待用户逐 PR 审阅具体版本，并确认最终交付版本。 |
| M8 | 独立候选 `codex/feat/recovery`。已执行单独的重启与压力测试，保留为选做候选。 |

在目标集群部署 Kubernetes 示例前，需要确认 GPU 驱动、设备插件和镜像兼容性。示例验证范围是离线结构与设计走查。模拟调度采用可跳过暂不可放置的规则，持续涌入小任务时大任务可能延迟。
