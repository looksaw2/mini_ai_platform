# 交付清单

原题 M0–M9 基线已在 `main`。用户后来追加的 M10 候选分支为 `codex/implement/m10-console-clusters`；本轮验证记录见 [M10 复验](verification.md#m10-用户追加范围复验)。M10 尚待提交、推送和逐 PR 人工审批，不作为已签收交付版本。

| 项目 | 审阅位置或进度 |
|---|---|
| 实现及依赖 | [README](../README.md)、[环境示例](../.env.example) |
| 模块分支与计划 | [实施清单](IMPLEMENT.md)、[候选和合并前置](review-status.md) |
| 验收结果 | [干净副本验证](verification.md) |
| Kubernetes | [五问](kubernetes.md)、[两卡 Job YAML](../examples/kubernetes/gpu-job.yaml)、[Job 生成器](../examples/kubernetes/render_gpu_job.py) |
| AI 使用 | [AI 使用说明](ai-usage.md) |
| 远端仓库、各 PR、评审身份读权限 | [GitHub 仓库](https://github.com/looksaw2/mini_ai_platform) 的 `origin` 已配置；M10 PR 创建后在[候选与合并前置](review-status.md)登记链接与 SHA。 |
| 人工批准与签收 | M10 等待用户对草稿 PR 的具体 head commit 审阅；不合并，最终交付仍待用户确认。 |
| M8 | 独立候选 `codex/feat/recovery`。已执行单独的重启与压力测试，保留为选做候选。 |
| M10 | 模拟节点 YAML、模拟及真实 Job/Deployment YAML、CLI、环境配置的集群来源和 GPU 地点已实现并通过本轮自动验收；PR 与 SHA 建立后登记。 |

在目标集群部署 Kubernetes 示例前，需要确认 GPU 驱动、设备插件和镜像兼容性。示例验证范围是离线结构与设计走查。模拟调度采用可跳过暂不可放置的规则，持续涌入小任务时大任务可能延迟。
