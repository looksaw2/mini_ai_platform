# AI 使用说明

| 工具 | 实际协助事项 | 产物或复查入口 |
|---|---|---|
| Codex 与本地 Superpowers 技能 | 把 v0.2 转成模块分支和测试清单。按失败用例、实现、回归的顺序组织领域、事务和 UI 工作。 | [IMPLEMENT.md](IMPLEMENT.md)、本地 `codex/implement/*` 分支历史 |
| Codex、Shell、Cargo、npm 和 PostgreSQL | 实现领域规则、调度、持久化、HTTP 和页面；运行单元、SQL、并发和进程测试。 | [验收索引](implementation-evidence.md)、`tests/`、`web/src/` |
| Playwright | 用真实 Chromium 操作 Vite 代理后的 API，独立查询状态，并复演陈旧页面上的 409。 | `web/tests/e2e/lifecycle.spec.ts`、[验证记录](verification.md) |
| 浏览搜索与 PyYAML | 对照 Kubernetes 官方文档，核对工作负载、GPU 声明、终态和 watch 恢复，并解析示例 YAML。 | [Kubernetes 设计](kubernetes.md)、`tests/test_kubernetes_manifest.py` |

实现曾假设连接池回调能及时报告 schema 不存在。实际子进程测试出现超时后，改为先检查 schema 再建立池。检查 SQLx 的 URL 解析实现也发现驱动存在补读本机配置的路径，因此显式构造连接选项并用 T12a 复验。两个改动及影响范围记在[决定记录](../doc/plan/DECISIONS.md)。

用户确定外部配置从环境注入、后端无状态，批准仍绑定具体 PR 候选。Kubernetes 当前证据来自文档走查和离线清单检查。远端评审、合并和最终签收的状态以[候选与审批](review-status.md)为准。
