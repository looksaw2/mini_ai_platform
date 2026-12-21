# 本地候选与人工审批

各行是本地可复查的候选，不代表远端 PR 或人工批准。测试和提交归属见[实施证据索引](implementation-evidence.md)。

| 节点 | 本地分支 | 候选提交 | 直接前置 | 本节点验收证据 | 人工审批 |
|---|---|---|---|---|---|
| M0 | `codex/plan/baseline` | `98d75389417141327cc0045a81e97f54c8623fc3` | 初始主线 | v0.2、模块规格及审查样表 | 待审 |
| M1 | `codex/feat/domain` | `fbe437e7deaa9961b3a0d696573da88febd85c46` | M0 | 领域校验与资源单测 | 待审 |
| M2 | `codex/feat/job-service` | `14ca5ae2611efbb1f7e3a62f5cb2e1db69f291c9` | M1 | Best Fit、候选和队列单测 | 待审 |
| M3 | `codex/feat/job-service` | `14ca5ae2611efbb1f7e3a62f5cb2e1db69f291c9` | M1 | SQL 约束、回滚、重放 | 待审 |
| M4 | `codex/feat/job-service` | `14ca5ae2611efbb1f7e3a62f5cb2e1db69f291c9` | M1 | 真实 HTTP、T9a/T9b 双模式、后端 T12a 和 T12b | 待审 |
| M5 | `codex/feat/console` | `4a263a4093a363a463278e1048afad8c036d7a34` | M2–M4 | Web T12a、组件与真实浏览器 | 待审 |
| M6 | `codex/feat/console` | `4a263a4093a363a463278e1048afad8c036d7a34` | M2–M4 | 核心验收与跨模块复验 | 待审 |
| M7 | `codex/docs/kubernetes` | `972352af2a93d269e113ed6633f2af1ea55d6c6e` | M0 | 设计五问、离线清单检查 | 待审 |
| M10 | `codex/implement/m10-console-clusters` | `0cdc8a212727a654d5779ed8e269bbee4956afc3` | M2–M7（已在 main） | [PR #1](https://github.com/looksaw2/mini_ai_platform/pull/1)；Keycloak + kind 浏览器验收、CLI、Rust/Web 测试与构建，见[复验记录](verification.md#m10-用户追加范围复验) | 已随 `2c18d5a` 合入 `0f447a7` |

M9 的历史本地候选为 `codex/docs/handoff`，该分支的复验结果见[分支复验记录](verification.md#分支候选复验)。M8 在 M6 后由用户决定是否纳入。M10 由用户后来追加，独立分支从 `471b321` 的 main 基线创建，代码提交已推送至 `origin` 并建立[草稿 PR #1](https://github.com/looksaw2/mini_ai_platform/pull/1)。表中 SHA 保留原实现记录，后续修正和发布工作流已随 `2c18d5a` 合入 `main`。

本轮候选 `codex/configurable-platform-policies` 包含已有并发方案 `094d552` 和部署清单 `8882b87`。选点和队列扩展沿用 M2–M6 的模块职责，Kubernetes 调度器配置沿用 M10。新候选的合并仍需逐 PR 人工审批。复验见[策略对比与浏览器流程](scheduling-policies.md)。

## 审阅与签收记录

每个 PR 提交审阅前填入实际远端链接、完整候选 SHA、直接前置的合并 SHA 和当前候选的验证记录。批准或退回由用户填写并绑定同一 SHA。若候选变更影响已审内容，重新运行受影响的用例并提交新候选审批。

M9 至少等待 M5–M6 和 M7 的 PR 合入。用户选做 M8 时追加其合并 SHA 和证据；最终交付纳入 M10 时，还须核对 M10 当前候选。最终交付回读以交付 SHA 为准，历史 PR 的测试结果用于追溯。
