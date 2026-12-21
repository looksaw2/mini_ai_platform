# 拟议的共用实施约定

**状态**　待 M0 审查。业务约束来自[一级规划 v0.2](../../docs/mini-ai-platform-plan-v0.2.md)。本页细化文件路径、接口和验证环境，供各模块引用。

## 仓库与运行边界

| 路径 | 计划职责 |
|---|---|
| `crates/server/src/{config,composition,main}.rs` | 启动时从进程环境读取并校验配置，初始化数据库连接、应用迁移、绑定地址。测试使用同一个 Axum 路由构造入口。 |
| `crates/domain/src/{task,cluster}.rs` | 任务、节点、校验和纯状态规则。 |
| `crates/scheduler/src/{placement,queue}.rs` | 对容量视图和等待队列做纯决策。 |
| `crates/postgres/src/{lib,mutations,overview}.rs` | SQLx、PostgreSQL 写事务和快照查询。 |
| `migrations/0001_initial.sql` | 节点、任务、调度锁和初始数据。 |
| `crates/http/src/{lib,tasks,overview,error}.rs` | Axum 路由、操作和查询 DTO、HTTP 错误映射。 |
| `web/` | React、TypeScript、Vite、Vitest 和 Playwright。开发代理将同源 `/api` 请求送给后端。 |
| `tests/{common,fixtures}`、`tests/*.rs` | 隔离 PostgreSQL、真实 HTTP 请求、场景检查和复验标准。 |
| `docs/kubernetes.md`、`examples/kubernetes/render_gpu_job.py` | 未来集群设计与单 Pod Job 示例。 |

运行方式拟采用 Rust 2024、Cargo、Axum、Tokio、SQLx 和 PostgreSQL。前端使用 npm 锁依赖。精确工具链与依赖版本随实现分支写入锁文件和 README。模拟只维护两个同构整卡节点 `node-a=4`、`node-b=2`。任务通过人工结束。

## 环境变量与无状态服务 · P0

**只有进程环境提供外部配置。** 数据库连接地址和凭证、服务绑定、前端开发代理、测试目标等部署值都由启动环境注入。代码、镜像、配置文件和静态前端包不内置环境相关值。示例文件只列变量名和占位值，开发者可在启动前自行导出。正常必需参数缺失、为空或不合法时，启动应在对外提供服务前失败。错误指出变量名和错误类别，省略连接串、密码及其他敏感值。

| 环境变量 | 使用方 | 约定 |
|---|---|---|
| `DATABASE_URL` | Axum 后端 | 必填，PostgreSQL DSN，显式给出主机、端口、用户与数据库。需要密码的部署将密码放在 DSN 中。连接参数按该变量构造，不能由驱动再从本机密码文件或未列入约定的连接配置补齐。日志只显示错误类别。 |
| `DB_SCHEMA` | Axum 后端 | 必填，指定已创建且权限满足的非系统 schema。只接受预期的 ASCII 标识符，为池中每条连接设置并核对同一 search_path；迁移、锁记录、任务和查询使用同一 schema。无效或不存在时拒绝启动。 |
| `BIND_ADDR` | Axum 后端 | 必填，形如 `IP:port` 的监听地址。端口 `0` 在测试中由 OS 分配，测试从实际绑定结果获取地址。 |
| `WEB_HOST`、`WEB_PORT` | Vite 开发服务器 | 开发服务启动必填。开启严格端口，端口占用时报错。静态构建无需读取这两项。 |
| `API_TARGET` | 同源代理 | 需要代理时必填，目标必须为有效 HTTP(S) 地址。Vite 在服务端读取，浏览器始终请求同源 `/api/v1`。若部署使用外置代理，由部署环境为该代理提供上游地址，静态资源可以原样复用。 |
| `TEST_DATABASE_URL` | PostgreSQL 集成测试 | 必填，指向专用测试数据库。分配独立 schema，启动子进程时把测试 DSN 和该 schema 注入 `DATABASE_URL`、`DB_SCHEMA`。 |
| `TEST_BIND_ADDR` | 真实 HTTP 和进程测试 | 必填，测试监听地址，注入子进程的 `BIND_ADDR`。同测例启动两实例时用端口 `0`，分别取得 OS 分配的地址。纯领域测试无需连接配置。 |
| `E2E_WEB_BASE_URL`、`E2E_API_BASE_URL` | Playwright | 运行真实浏览器用例时必填，指向已为本轮启动的独立 Web 和 API。 |

新增外部参数时，先补此表与 README，再纳入对应启动组的集中解析与缺参、错误值验收。后端用 `AppConfig::from_env()` 统一读取并构造不可变配置。测试以独立子进程注入环境，或直接传入键值映射验证解析，避免并行用例互相修改进程环境。Vite 代理只从服务端 `process.env` 读部署参数，禁用其自动加载 `.env` 与向浏览器注入部署值。固定的 4、2 节点库存、API 路径和任务状态是题目业务约定，任务名称和需求卡数仍由请求提供。参见 [Vite 配置的 envDir 与 envPrefix](https://vite.dev/config/shared-options)。

解析后的后端配置为 `AppConfig { database_url: String, db_schema: String, bind_addr: SocketAddr }`。连接初始化仅使用前两项，监听只使用 `bind_addr`。Vite 开发服务器将自己的三个环境变量解析为 `WebDevConfig { host: string, port: number, apiTarget: URL }`。两类配置都属于进程，均不进入任务状态、HTTP 响应或静态前端包。

**后端无状态。** PostgreSQL 是任务、队列顺序、分配归属和调度互斥的唯一权威来源。进程只保留不可变配置、连接池、处理请求期间的临时数据。禁止用进程全局变量、内存队列、本地文件、轮询器私有状态或会话粘滞维持业务正确性。实例退出后，已提交任务与占用仍能由另一实例查询和修改。进程在事务完成前退出时，未提交的数据库变更整体回滚。

**验收。** T12a 分为后端启动与 Web 代理两部分，覆盖缺参、空值、错误值和非示例地址。T12b 从不同的空工作目录启动两个独立 API 进程，两者使用同一个测试 PostgreSQL schema。在 A 提交、B 查询和完成、A 复查，再停掉 A，确认 B 仍能操作同一队列与占用。T9a、T9b 对同实例和跨实例各跑一遍，防止两个运行中的进程各作出资源承诺。M4 验后端 T12a、T12b 和 T9a/T9b，M5 验 Web T12a，M6 重跑全部。T9c 仍是 P1 持续压力与重启专项。

## 领域与分配模型

| 数据概念 | 权威字段及类型 | 投影与所有权 |
|---|---|---|
| 任务 ID | PostgreSQL `tasks.id: UUID`；Rust `Task.id: TaskId`，包装 UUID | `QueuedTask.id` 沿用同一 ID。以任务为引用的 `Placement.task_id` 和 `ActiveAllocation.task_id` 也是这个 ID。HTTP `TaskView.id` 编码为 UUID 字符串。 |
| 卡数 | 校验中的 `CheckedSubmitFields.gpu_count: i64`；校验后 `ValidatedSubmit.gpu_count: u16`；持久化 `tasks.gpu_count: SMALLINT` | 单机上限检查在缩窄前运行。有效的 `Task.gpu_count`、`QueuedTask.gpu_count`、`ActiveAllocation.gpu_count` 都是 `u16`，在线上以 JSON 整数传递。 |
| 受理顺序 | `tasks.queue_seq: BIGINT`，由数据库在锁内插入时分配 | `Task.queue_seq` 和 `QueuedTask.queue_seq` 为 `i64`。用于排队与查询排序，不发送给浏览器。 |
| 状态 | PostgreSQL `tasks.status: TEXT`，使用大写枚举。Rust `Task.status: TaskStatus` 使用 `Queued / Running / Completed / Canceled` | HTTP `TaskView.status: ApiTaskStatus`，为 `QUEUED / RUNNING / COMPLETED / CANCELED` 四个字符串之一。页面显示标签是派生文本。 |
| 节点 ID 与落点 | `nodes.id: TEXT` 为主键；Rust 为 `NodeId`。字段 `tasks.assigned_node_id: TEXT NULL` 是历史落点外键，`Task.assigned_node_id: Option<NodeId>` 与之对应 | `TaskView.current_node: string \| null` 只暴露当前占用。运行时取节点 ID，其他状态为 `null`。其字符串值和 `NodeView.name` 是同一节点标识。 |
| 资源量 | `nodes.capacity: SMALLINT` 对应 `NodeSpec.capacity: u16`；`NodeCapacity { id: NodeId, total: u16, allocated: u16, free: u16 }` 是派生快照 | `total = capacity`，`allocated` 只聚合运行任务，且 `free = total - allocated`。轮内接受一个分配时同时增加该副本的 `allocated`、重算 `free`。HTTP `NodeView` 数值为 JSON 整数。 |

- `TaskId` 包装 UUID。任务同名允许，写操作按 ID 定位。任务排序使用数据库 `queue_seq BIGINT GENERATED ALWAYS AS IDENTITY UNIQUE`。持锁成功后才插入新任务，序号允许因回滚而不连续。
- `TaskStatus` 为 `Queued | Running | Completed | Canceled`，JSON 使用大写枚举。新任务以 `Queued` 插入，运行状态必须经调度获得。排队任务可取消，运行任务可完成或取消。终态重复同一动作返回 `already_applied`，相反动作返回 `TASK_STATE_CONFLICT`。排队时完成同样返回冲突。
- 任务行包含 `id, name, gpu_count, queue_seq, status, assigned_node_id`。运行和完成的任务必须有 `assigned_node_id`。等待必须为空，取消保留历史落点（若有）。有效占用只来自运行行，`current_node` 在其他状态一律为 `null`。节点累计占用从这些行求和，省去独立计数器及由此产生的双写。
- 校验顺序为 JSON 对象、名称、卡数类型及正数约束、单节点上限。HTTP 按此顺序检查字段形态，名称去两端空白后必须非空，卡数接收在有符号 64 位范围内的 JSON 整数。领域入口 `validate_submit(name: &str, gpu_count: i64, max_node_capacity: u16) -> Result<ValidatedSubmit, InputError>` 先在内部调用 `validate_fields`，再将所得 `CheckedSubmitFields { name: String, gpu_count: i64 }` 检查单节点上限，最后转换为 `ValidatedSubmit { name: String, gpu_count: u16 }`。超过 4 合法性校验失败，当前连 1 卡都放不下时则正常受理排队。
- 单节点 Best Fit 先按当前余量筛选，再按 `(分配后余量, 节点名)` 取最小值。有效提交及首次有效结束都用同一个回填过程。按 `queue_seq` 升序扫描，放不下的留在原位。每次成功放置立即减少该节点的本地余量，继续考虑后续任务。一次扫描足够，因为扫描中的分配只会减少余量。

## 事务与快照

应用先校验环境，初始化所选 schema 的连接与迁移，再按 `BIND_ADDR` 启动服务。库存和锁记录由版本化迁移首次建立。其他实例连接同一 schema 时复用其已提交记录，启动不得重新初始化任务、队列或占用。

迁移一次性种入节点及 `scheduler_guard(id=1)`。资源写入由 `PgStore::submit(&self, submit: ValidatedSubmit) -> Result<Task, StoreError>` 与 `PgStore::end(&self, id: TaskId, action: FinishAction) -> Result<EndResult, StoreError>` 两个异步方法统一承接。领域层输出三种 `EndDecision`，分别为 `Apply(TaskStatus)`、`AlreadyApplied`、`Conflict`。存储负责将其封装为 `EndResult { decision: EndDecision, task: Task }`。Apply 返回已提交的新状态，另外两个分支返回锁后观察的任务。目标不存在单独返回 `StoreError::NotFound`。领域层不组装存储结果或 HTTP 响应。

每次开 `READ COMMITTED` 事务，以单独语句 `SELECT id FROM scheduler_guard WHERE id = 1 FOR UPDATE` 获锁，之后才查任务和余量。等待锁后这些读取使用各自最新的已提交快照。若无锁记录，事务报错退出。

持锁顺序为读取和校验 → 插入或有效终态变更 → 读取等待和节点视图 → 应用全部放置 → 事务提交 → 返回对外结果。应用安置用任务 ID 和 `status='QUEUED'` 条件，行数异常就整体回滚。首次有效结束只改变目标行状态，释放量由读模型自然得出。冲突、重复动作和未找到目标都没有状态写入或补位。输入校验失败在进入事务前返回。已确认回滚时应无残余变更。连接断开或回包丢失时客户端可能无法知道有没有提交成功，应先刷新对账，提交请求不自动重放。

查询使用一个 SQL 语句，分别计算任务投影和节点占用，在同一语句中聚合成 `Overview`。占用以运行行和节点外键为准，使用单节点计数，按节点名稳定输出。节点与任务可在同一响应中核对。如果已分配量超过节点容量，查询结果判为不变量错误，回 `500 INTERNAL_ERROR`。数据库暂时不可用返回 `503 SERVICE_UNAVAILABLE`。

## HTTP 与页面接口

共用前缀为 `/api/v1`。任务响应 `TaskView` 有 `id: string`、`name: string`、`gpu_count: number`、`status: ApiTaskStatus`、`current_node: string | null`。节点视图 `NodeView` 有 `name: string`、`total: number`、`allocated: number`、`free: number`。查询视图 `Overview` 有 `tasks: TaskView[]` 和 `nodes: NodeView[]`。任务按受理顺序升序，序号仅在内部模型中使用。

| 请求 | 成功响应 | 失败或重放 |
|---|---|---|
| `POST /api/v1/tasks`，JSON `{"name":"训练","gpu_count":2}` | `201 {"task":TaskView}`，状态为 `RUNNING` 或 `QUEUED`。 | 同键同 JSON 返回 200 和原任务，同键异请求体返回 409。JSON 损坏或非对象提交新键时返回 400。名称、数量、上限错误返回 422。 |
| `POST /api/v1/tasks/{id}/complete` 或 `POST /api/v1/tasks/{id}/cancel` | `200 {"outcome":"applied","task":TaskView}`。同向重放返回 `200 {"outcome":"already_applied","task":TaskView}`。 | 格式错 400，合法 ID 不存在 404，状态冲突 409 并附当前任务。 |
| `GET /api/v1/overview` | `200 {"tasks":[...],"nodes":[...]}`。 | 查询失败返回明确错误。已有快照标为 `stale`，首次读取失败标为 `error`。 |

错误结构为 `ApiErrorEnvelope { error: ApiErrorBody }`，其中 `ApiErrorBody { code: ApiErrorCode, message: string, task: TaskView | null }` 的 `task` 字段始终存在，仅任务状态冲突会返回非空任务。字符串枚举 `ApiErrorCode` 包含 `INVALID_JSON`、`INVALID_TASK_ID`、`INVALID_NAME`、`INVALID_GPU_COUNT`、`GPU_REQUEST_EXCEEDS_NODE`、`TASK_NOT_FOUND`、`TASK_STATE_CONFLICT`、`INVALID_IDEMPOTENCY_KEY`、`IDEMPOTENCY_KEY_CONFLICT`、`SERVICE_UNAVAILABLE`、`INTERNAL_ERROR`。

页面用 ID 发动作并串行受理本页写操作。201（含排队）、200（含同向重放）和 409 后自动重取整份 `Overview`。输入错误只提示修正，404 或传输失败给出手动刷新提示，避免自动重发写请求。页面读状态统一为 `OverviewReadState { latestReadSeq: number, overview: Overview | null, phase: ReadPhase }`。初始为 `idle`，发起读取后为 `loading`，仅接受最新已发序号的成功或失败。成功得到 `fresh`。失败时有旧快照则保留并标 `stale`，没有旧快照则标 `error`。

## 验证约定

证据中的 `milestone_id` 表示 M0–M9，和调度模型的 `node_id` 无关。测试、逐节点证据、PR 审批均用 `candidate_sha` 绑定被测或被审版本。交付清单用 `delivery_sha` 标出实际交付版本，最终复验记录的 `candidate_sha` 与其相等。测试实例的临时地址和 PID 作为 `targets: [{ pid, base_url }]` 成对记录，避免两份平行清单错配。这些都是验收或审查工件。

- 领域和调度测试用 `cargo test --workspace --lib <测试名>`。跨 PostgreSQL 的用例要求显式 `TEST_DATABASE_URL` 指向专用测试数据库。辅助模块 `crates/server/tests/common/mod.rs` 为每个用例创建唯一 schema，连接池的每条连接都设置该 schema，迁移和清理都在该命名空间内。缺失配置、迁移失败或清理失败须可见。
- `crates/server/tests/common/mod.rs` 准备隔离数据库和按 `TEST_BIND_ADDR` 监听的实际 Axum 服务。HTTP 集成用例借同一个 `platform_http::router` 进入生产路由，并在结束时关闭该测试进程或服务任务。断言使用明确预期值，测试辅助函数只负责发请求、建夹具和读取实际状态。T12b 从两个独立进程接收实际监听地址，确认 PID 不同且连接同一隔离 schema，在两进程结束后清理该 schema。
- P0 并发测试使用专用池，控制连接在准备数据后占住调度锁，放行两条真实 HTTP 请求，用有超时的 PostgreSQL 等待状态检查确认两请求均到达锁边界，再释放锁。单实例和两个真实进程模式分别保留 HTTP 结果、查询快照、数据库独立读取与实际地址。跨进程模式要证明请求分别到了不同进程且竞争同一个数据库锁。到不了竞争窗口的测试应失败，超时也要释放锁并清理。
- 前端组件命令为 `npm --prefix web run test -- --run <测试文件>`。Web T12a 用 `npm --prefix web run test:runtime-env` 检查独立 Vite 进程、真实 API 代理和静态包。真实浏览器命令在 `web/` 运行 `npx playwright test tests/e2e/lifecycle.spec.ts`。两种运行时验收均使用本轮夹具创建的测试 schema 与启动的真实 Axum。测试启动步骤核对数据库来源及路由，地址经 `E2E_WEB_BASE_URL`、`E2E_API_BASE_URL` 注入，而非从一个任意已运行服务推断测试数据库归属。
- 各文件中的命令是实施后的验证入口。计划评审记录区分预期、已验证和失败，始终关联实际 commit。子计划在所属节点以当期证据验收。下游集成用例按 M4、M5–M6 等所属节点执行和复验，上游合并需要明确后续验收归属。
