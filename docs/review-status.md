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

M9 的本地候选为 `codex/docs/handoff`，当前完整 SHA 以该分支为准。[分支复验记录](verification.md#分支候选复验)关联各组候选的实际结果。M8 在 M6 后由用户决定是否纳入。工作区当前没有配置 Git 远端，远端链接和审批记录待补。

## 审阅与签收记录

每个 PR 提交审阅前填入实际远端链接、完整候选 SHA、直接前置的合并 SHA 和当前候选的验证记录。批准或退回由用户填写并绑定同一 SHA。若候选变更影响已审内容，重新运行受影响的用例并提交新候选审批。

M9 至少等待 M5–M6 和 M7 的 PR 合入。用户选做 M8 时追加其合并 SHA 和证据。最终交付回读以交付 SHA 为准，历史 PR 的测试结果用于追溯。
