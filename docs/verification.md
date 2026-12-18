# 交付候选复验

首次干净副本发现两套 Web 验收争用 Vite 项目锁。修复后重新从 Git 检出，按下表全量复验。复验源码与文档基线 `7583a91bc3b2e0880ae99927928ee8c2a3ddc41d`。本文件单独记录证据，最新本地交付 ref 为 `codex/docs/handoff`。

## 环境

Rust/Cargo 1.100.1，Node.js 26.13.0，npm 11.20.0，PostgreSQL 17.11，Python 3.14.10，PyYAML 6.0.5。使用 Playwright 自带 Chromium。专用 PostgreSQL 测试库与开发环境隔离，每个用例创建及清理独立 schema。测试由 `TEST_DATABASE_URL` 与 `TEST_BIND_ADDR` 注入；程序启动的配置和浏览器测试地址均由夹具传递。

## 执行记录

| 命令 | 实际结果 |
|---|---|
| `npm --prefix web ci` | 从锁文件安装成功。 |
| `cargo fmt --check` | 通过。 |
| `cargo test --locked -- --nocapture` | 60 项 Rust 单元与集成测试通过。包含真实 PostgreSQL、真实 HTTP、单进程和双进程 T9a/T9b、后端及 Web T12a、T12b、T1–T11 和浏览器。 |
| `cargo clippy --locked --all-targets -- -D warnings` | 通过。 |
| `npm --prefix web run test -- --run` | 7 个文件、24 项 Web 单测通过。 |
| 在 `web/` 中运行 `npx tsc --noEmit` | 通过。 |
| `npm --prefix web run build` | 静态构建通过。Web T12a 也验证了加载外部部署值前后产物不含部署标记。 |
| `python3 tests/test_kubernetes_manifest.py` | 2 项离线清单检查通过。 |

### 关键观测

- **T9a/T9b** 每个用例都先观察到两个写请求进入同一个 PostgreSQL guard 锁的等待链。T9a 两次 201，只有一项取得末卡；T9b 一次 200、一次 409，反向冲突拿到已确认终态，原任务落点保留历史含义且只有候补继续占用资源。通过独立 SQL 核对任务与节点，两个用例均覆盖单实例和双进程。
- **T12a** 后端逐项验证缺参、空值、非法值和目标 schema 不存在。配置指定的 schema 有可识别任务，另一个 schema 保持原记录。Web 验证同源代理、严格端口、禁止隐式加载 `.env`、静态包缺环境可构建且不嵌入部署值。
- **T12b** 两个独立进程的测试 PID 分别为 475539、475687，各自在不同空目录启动，共用同一隔离 schema。A 提交后启动 B。B 完成原 4 卡任务，两个进程读回同一结果。停止 A 后，B 能取消原 2 卡任务，最终 A 节点占 1 卡、B 节点空闲。
- **浏览器** 从空库提交 4、2、1 卡，验证等待及补位，完成和取消后逐项与后端直连接口对照。独立会话改变任务状态后，陈旧页面收到真实 409 并刷新。
- **M7** Job 清单结构、任务标签和两卡扩展资源通过离线检查。状态条件、断线重列和 Pending 场景按设计文档走查。
- **M8 选做** 独立分支 `codex/feat/recovery` 的候选 `ad38386cae1b41a4ea18e437bcbab1e213d3cf5d` 单独通过重启、压力和 P0 并发复验。固定种子 46675、8 个并发客户端完成 256 次写请求，其中 47 次预期冲突，未观测到约束违反。该候选与本 P0 交付分支分开审查。

最终交付绑定用户审定的远端版本，审批和访问核验见[交付清单](handoff.md)。
