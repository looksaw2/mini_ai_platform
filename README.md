# Mini AI Computing Platform

用浏览器提交 GPU 任务、查看等待与节点占用，并完成或取消任务。模拟库存固定为 `node-a` 4 卡、`node-b` 2 卡。申请只在同一节点足额分配。调度从数据库受理序号最早的任务开始扫描，临时放不下的任务保留原位；每次分配按 Best Fit，余量并列时按节点名称。

Rust/Axum 提供 HTTP，SQLx/PostgreSQL 保存任务和跨进程调度锁。提交、结束、释放和补位在同一写事务处理；节点占用与任务列表来自一份快照。React 前端走同源 `/api/v1`，Vite 开发服务通过环境配置代理。API 进程可以使用同一个 schema 互相接替。

## 准备环境

需要 Rust 2024 工具链、Node.js 和 npm、PostgreSQL。离线 Kubernetes 清单检查需要 Python 3 与 PyYAML。浏览器验收使用 Playwright Chromium。实际复验版本见[验证记录](docs/verification.md)。

| 使用方 | 环境变量 | 值 |
|---|---|---|
| API | `DATABASE_URL` | 包含主机、端口、用户和数据库的 PostgreSQL URL；密码通过 URL 提供。支持 `application_name`、`sslmode`、`sslrootcert`、`sslcert`、`sslkey` 查询选项。 |
| API | `DB_SCHEMA` | 数据库中预先创建且该身份有使用与迁移权限的 schema；小写 ASCII 标识符。 |
| API | `BIND_ADDR` | `IP:port`；端口 0 可由系统选择。 |
| Vite 开发服务 | `WEB_HOST`、`WEB_PORT`、`API_TARGET` | 开发服务监听地址与 API 上游。端口占用时报错。 |
| 集成测试 | `TEST_DATABASE_URL`、`TEST_BIND_ADDR` | 独立测试库与监听地址。测试账号需要创建、使用及清理隔离 schema 的权限；双进程夹具使用动态端口。 |
| 直接运行浏览器或代理测试 | `E2E_WEB_BASE_URL`、`E2E_API_BASE_URL` | 同一轮独立夹具启动的 Web 和 API 地址。用 `cargo test --test web_runtime` 时由夹具注入。 |

开发和测试使用不同 PostgreSQL 数据库。用已配置的客户端身份创建开发 schema，例如 `CREATE SCHEMA mini_ai_dev;`，并确认连接身份可迁移它。将 [.env.example](.env.example) 中的占位值替换后显式导出，程序只读取进程环境。不要把含密码的配置纳入版本库。

## 启动与演示

从仓库根目录执行，后端和 Web 分别运行在两个终端：

```sh
cargo run --locked
```

```sh
npm --prefix web ci
npm --prefix web run dev
```

把后端启动输出中的 `LISTENING` 地址用于 `API_TARGET`，再打开 Vite 输出的页面地址。用 `curl "$API_TARGET/api/v1/overview"` 可独立读取同一个快照。先提交 4 卡任务甲、2 卡任务乙，再提交 1 卡任务丙。丙应显示等待。完成甲后丙自动在 A 运行，A 已分配 1 卡，B 已分配 2 卡。取消乙后 B 变为空闲。

## 提交重试

调用 `POST /api/v1/tasks` 时，可以为一次逻辑提交设置一个 `Idempotency-Key`。首次受理返回 `201`。同一个键配相同 JSON 请求体会返回 `200`、原任务 ID 和当前任务状态。对象字段顺序与 JSON 格式空白不参与比较。同一个键配不同请求体会返回 `409 IDEMPOTENCY_KEY_CONFLICT`。未提供此标头的提交仍按独立任务处理。

键和任务一同保存在该 PostgreSQL schema 内。发生客户端超时时，重试应沿用原键和请求体。[故障验收](tests/chaos/README.md)

## 运行验收

```sh
npm --prefix web ci
(cd web && npx playwright install chromium)
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
npm --prefix web run test -- --run
(cd web && npx tsc --noEmit)
npm --prefix web run build
python3 tests/test_kubernetes_manifest.py
```

`cargo test --locked` 使用专用数据库和监听配置，覆盖真实 API、单进程及双进程竞态、实例交接、Web 代理和 Chromium。仅运行纯 Rust 单测可用 `cargo test --locked --lib`。仅运行浏览器与真实代理验收可用 `cargo test --locked --test web_runtime -- --nocapture`。

Web 开发配置不参与静态构建，静态产物位于 `web/dist`。部署静态产物时，由服务端代理将同源的 `/api/v1` 路由到后端。

## 范围与审查

- 当前任务结束由人工触发。固定库存、单节点整卡分配和无抢占都来自 v0.2 题设。持续的小任务可能延长大任务等待。
- [Kubernetes 接入设计](docs/kubernetes.md)和[Job 示例](examples/kubernetes/gpu-job.yaml)描述真实集群的职责、状态与诊断。
- [一级规划 v0.2](docs/mini-ai-platform-plan-v0.2.md) · [实施与测试清单](docs/IMPLEMENT.md) · [验收索引](docs/implementation-evidence.md) · [候选与审批](docs/review-status.md)
