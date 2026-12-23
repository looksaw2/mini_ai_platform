# 实施验收索引

原题条目、主责和验收语义见[需求审计](../doc/plan/REQUIREMENT-AUDIT.md)。下表把实际候选中的验证入口映射回模块。分支上的源码与测试一同审查；最终候选的运行记录由交付复验填写。

| P0 证据 | 主责 | 验证入口 |
|---|---|---|
| 申请边界、四状态、资源口径 | A1、A2 · M1 | `cargo test --lib` |
| 队首跳过、稳定顺序、Best Fit | B1 · M2 | `cargo test --lib scheduler`，M6 复验 T7、T8、T10、T11 |
| SQL 约束、原子回滚、重放 | B2.1 · M3 | `cargo test --test transactions` |
| HTTP 入参、响应与查询；P0 末卡和终态竞态 | C1、B2.2.1 · M4 | `cargo test --test http_tasks --test http_overview --test http_concurrency` |
| 后端环境注入、共享状态交接 | C1.1.1、B2.1.3 · M4 | `cargo test --test runtime_contract` |
| Web 提交、操作、状态、两次乱序和配置注入 | C2 · M5 | `npm --prefix web run test -- --run`，`cargo test --test web_runtime t12a_web` |
| 独立 HTTP 场景、真实浏览器、全量联调 | D1 · M6 | `cargo test --test acceptance --test web_runtime`，并复验 M4/M5 入口 |
| 真实集群的五问和 GPU Job YAML | D2 · M7 | `cargo test --locked -p platform-kubernetes --lib`、`python3 tests/test_kubernetes_manifest.py` 与 Kubernetes 状态表走查 |
| API 进程重启后保留状态并恢复补位；混合负载检查 4/2 GPU 容量和任务身份 | B2.2.2 · M8 | `cargo test --locked -p mini_ai_platform --test m8_recovery --test m8_concurrency` |
| 复现、AI 使用说明、链接与签收 | E2 · M9 | 在干净副本运行文档命令；审批与访问核验由评审身份完成 |
| 用户追加的节点 YAML、Job/Deployment YAML、CLI、集群来源及 GPU 位置 | M10 | Rust workspace、Web 单测、TypeScript、构建、清单校验；CI 脚本运行 Keycloak + kind 浏览器与 CLI 验收 |

各实现分支遵循 [IMPLEMENT.md](IMPLEMENT.md) 的分支命名。T9a、T9b 分别跑单进程和双进程。T12a 分后端和 Web，T12b 会停掉两个正在运行的后端中的一个。
