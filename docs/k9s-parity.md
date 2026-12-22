# K9s Web 与 CLI 功能覆盖

目标是让 Web 和 `mini-ai` CLI 都能管理 K9s 可管理的 Kubernetes 资源与常用操作。K9s 以 Kubernetes API discovery 为资源基础，并提供资源浏览、筛选、上下文/命名空间切换、YAML/详情、日志、容器交互、端口转发和集群操作。本表记录项目的验收范围，不代表功能已经完成。

参考：[K9s README 与键位说明](https://github.com/derailed/k9s)、[官方 Commands 文档](https://k9scli.io/topics/commands/)。

## 本轮 4 小时核心版范围

本轮交付时间盒截至 **2026-12-22 14:31 UTC**。用户已将范围收敛为本节列出的核心功能；本轮不继续实现下表中核心版之外的 K9s 扩展。核心目标是让常用 Kubernetes 排障与变更流程可从 Web 和 CLI 操作，并用隔离 kind 验收。P0 包括集群/命名空间选择、API discovery、资源列表/筛选/watch、对象详情与事件、YAML apply/edit/copy/delete、Pod logs/exec/attach、Pod/Service 端口转发（Web 提供 sandbox HTTP 预览，CLI 提供通用 TCP）、Deployment/StatefulSet/ReplicaSet 的 scale、Deployment/StatefulSet/DaemonSet restart、Deployment rollout history/undo、CronJob 手动触发，以及节点 cordon/uncordon/drain。

当前覆盖动态 API resource 浏览、多跳 XRay（最多 4 层、200 个关联对象）、Secret/ConfigMap/PVC/ServiceAccount 的 UsedBy Pod 反查，以及已加载资源页多选/批量删除。跨分页选择、K9s 完整快捷键/面板兼容、Popeye/Helm、插件和皮肤、Deployment 以外控制器的 rollout history/undo、GPU 设备级利用率、事件汇总和控制面健康仍未覆盖。矩阵会持续记录差异，不能把当前项目描述成完整 K9s parity。

### 核心流程验收快照

| 核心流程 | 当前证据 | 状态 |
| --- | --- | --- |
| 选择集群/命名空间、发现和浏览资源 | Web namespace/alias/pagination 单测；隔离 kind Web/CLI 真实资源查询与变更 | 已验证 |
| 搜索和服务端过滤 | Web kind e2e 同时传 label selector 与 `metadata.name` field selector，核对 API 仅返回目标对象；CLI kind e2e 验证 label selector 和 Events field selector | 已验证 |
| 查看对象和管理 YAML | Web kind ConfigMap apply/delete；CLI kind edit/copy；RBAC 拒绝和 Event 错误显示单测 | 已验证 |
| Pod 日志、终端和端口转发 | CLI kind 日志、exec/attach、Pod/Service/Deployment TCP；Web kind Pod/Service/Deployment sandbox HTTP 预览 | 已验证 |
| 工作负载操作 | Web kind Deployment scale/restart/history/undo/CronJob；CLI kind Deployment 与 StatefulSet scale、Deployment/StatefulSet/DaemonSet restart | 已验证 |
| 节点操作 | Web kind cordon/drain；CLI kind safe drain、PDB 阻挡与解除后的重试 | 已验证 |

## 验收矩阵

状态：`未实现`、`进行中`、`已实现`。只有 Web、CLI、API/配置和验收条件同时完成后，条目才可标为 `已实现`。

| 能力 | Web | CLI | API / 配置 | 验收条件 | 状态 |
| --- | --- | --- | --- | --- | --- |
| 集群上下文与命名空间 | 集群/命名空间选择器 | `--context`、`--namespace` | 服务端只返回预配置集群，命名空间受 Kubernetes RBAC 约束 | Web 单测确认 namespace 切换会重新请求所选 namespace；隔离 kind e2e 在 Web 与 CLI 中切换到预配置集群后执行真实资源操作 | 进行中 |
| Kubernetes API discovery | 动态 API 资源目录，含 CRD，并显示集群原生和自定义短名 | `api-resources`、按短名查资源 | 读取 `/api`、`/apis`，按 GVR、scope、verbs、shortNames 建目录；`KUBE_CLUSTERS_JSON` 集群条目可配 `resource_aliases`，并合并到 discovery 响应 | Web/CLI kind e2e 使用同一 `pp -> v1/pods` 配置；CLI `get pp` 查询真实 Pod；单测覆盖 grouped/core GVR 与别名冲突；新增 CRD 无需改前端资源枚举即可浏览 | 已实现 |
| 资源列表和刷新 | 表格、分页/续页、按集群配置刷新或启动原生 watch；可按名称、命名空间、状态、创建时间升降序排序当前已加载页 | 表格/JSON/YAML 输出；`get -w` 使用 Kubernetes watch 流；`get --sort-by .FIELD.PATH` 对完整查询结果升序排序 | 支持 namespaced 与 cluster-scoped 资源、API continuation、resourceVersion 续接；stream 状态不落服务端；CLI 排序仅用于非 watch 查询 | 能列出 RBAC 允许的标准资源和 CRD；分页无遗漏；watch 持续接收变化且在连接到期后续接；Web 双向排序及 CLI 路径排序验收通过 | 进行中 |
| 搜索与过滤 | Kubernetes label/field selector 请求服务端过滤；文本搜索只筛当前加载页 | label/field selector | 过滤参数透传并校验 | kind 浏览器验收同时传 label 与 `metadata.name` field selector，并核对 API 返回只含目标对象；CLI kind 实测覆盖 label selector 及 Events field selector | 进行中 |
| 详情与关系 | describe、YAML/JSON、事件；可配置深度 1–4 展开 owner、selector 命中资源和 Pod/Node；Secret、ConfigMap、PVC、ServiceAccount 可查看引用它们的 Pod | `get`/`describe`/`xray --depth 1..4`/`used-by`/`yaml`/`events` | XRay 无状态 BFS；UsedBy 限定同 namespace 扫描最多 200 个 Pod，识别 volume/projected/env/imagePullSecret/PVC/ServiceAccount 引用并返回截断或 RBAC warning | Web 和 CLI kind e2e 均创建真实 ConfigMap 使用 Pod 并核对 UsedBy 返回；单测覆盖各引用类型；任意自定义关系和 UsedBy 跨分页仍缺 | 进行中 |
| 常规对象管理 | YAML 创建/编辑、复制为新 YAML、删除；对当前已加载资源页多选并批量删除 | `apply`、`edit`、`copy`、`delete RESOURCE NAME [NAME...]`；edit 用 `VISUAL`/`EDITOR` 临时文件再提交 | server-side apply、剥离服务端字段、删除确认、只读模式；每项删除带 UID 前置条件 | Web 单测覆盖部分失败后保留失败项供重试，kind e2e 验证选择并删除两个 ConfigMap；CLI kind e2e 验证拒绝确认会保留对象、一次命令删除两个 ConfigMap；多选只作用于已加载列表，跨页选择和批量编辑仍未实现；API RBAC 与只读策略生效；冲突和拒绝有明确错误 | 进行中 |
| Pod 日志 | 当前/previous、单容器或所有容器、时间戳、tail；follow 每 2 秒轮询 | `logs` 支持 `--container`/`--all-containers`、previous、timestamps、tail、`-f` | all-containers 先读取 Pod spec 再逐容器读取日志；需要 `get` `pods` 与 `get` `pods/log`；follow 通过重复读取并去重输出，非原生流 | Web 单测及 kind 双容器 Pod 验收 all-containers；CLI kind 验收单容器和 all-containers 日志；previous/follow 已有 CLI/Web 验收 | 进行中 |
| Pod 容器交互 | xterm exec/attach，stdin 与 TTY resize | `exec`、`attach`，支持 stdin、TTY、resize 和退出码 | 通过 WebSocket v5 channel 转发到 Kubernetes；命令数组用 JSON 字段传输，限制参数数量和长度 | kind 浏览器验收 exec 退出码、attach 建连和主动关闭；CLI 验收 stdin、输出、非零退出码、attach 输出及 Pod 删除后的关闭；单元覆盖 Web channel 输入/输出与 resize | 已实现 |
| 端口转发 | 选中 Pod、Service、Deployment、StatefulSet、DaemonSet 或 ReplicaSet 后提供 sandbox HTTP 预览；关闭预览即停止后续请求 | `port-forward pod/NAME|service/NAME|deployment/NAME|statefulset/NAME|daemonset/NAME|replicaset/NAME LOCAL:REMOTE`，支持对象目标、TCP 双向流、Ctrl-C 停止，默认 bind `127.0.0.1` | 认证 API；目标 Pod `portforward` create；Service/workload `get`、Pod `list` RBAC；Service 端口映射 `targetPort`；workload selector 支持 `matchLabels` 和 `matchExpressions`，选择 Running/Ready Pod；每条 TCP 连接临时建立 Kubernetes WebSocket 隧道，不保存服务端会话 | kind 验收 Web Pod/Service/Deployment HTTP 正文和 CLI Pod/Service/Deployment loopback HTTP 往返/停止；单测覆盖四种 workload resource 路由、selector 解析和无 Ready Pod；HTTP 预览不执行脚本、不转发 WebSocket | 已实现 |
| 工作负载操作 | scale Deployment/StatefulSet/ReplicaSet；restart Deployment/StatefulSet/DaemonSet；Deployment 发布历史与按 revision 回滚；手动触发 CronJob | CLI `scale`、`restart`、`rollout history/undo deployments`、`trigger cronjobs` | 读取现有 spec 后 server-side apply，Deployment 历史读取其受 UID ownerReference 约束的 ReplicaSet；undo 只恢复 Pod template；受 get/list/patch RBAC 控制 | Web 单测覆盖 StatefulSet scale 和 DaemonSet restart；CLI kind 验收 StatefulSet scale/restart、DaemonSet restart；Web/CLI kind 验收 Deployment history/undo 并以 kubectl 核对旧模板；其他控制器 rollout 历史仍未完成 | 进行中 |
| RBAC 权限诊断 | 选中对象后检查某项权限，或列出当前命名空间有效规则 | `auth can-i VERB RESOURCE[/SUBRESOURCE]`、`auth can-i --list` | 服务端转发 Kubernetes `SelfSubjectAccessReview` 和 `SelfSubjectRulesReview`；当前检查的是预配置集群凭证，不是 Web 登录用户的 Kubernetes 身份；namespace/RBAC 由 Kubernetes 控制 | 单测覆盖参数校验、subresource/namespace 透传及规则解析；Web kind 验收未授权操作和 namespace 规则；CLI kind 验收 Pod list allowed、Secret get not allowed 及 rules list；尚无 K9s 完整 RBAC 对象编辑/绑定视图 | 进行中 |
| 节点操作 | 详情中切换停止/恢复调度；管理员可 drain | `cordon NODE`、`uncordon NODE`、`drain NODE [--force] [--delete-emptydir-data]` | cordon 用 JSON merge patch；drain 先做安全预检，再调用 Eviction API；管理员/只读检查和 Kubernetes RBAC | kind 中验证 Web/CLI 安全前置条件、驱逐完成、PDB 阻挡及清除 PDB 后重试；静态/DaemonSet/终态 Pod 由单元用例验证 | 进行中 |
| 集群诊断 | Pulses 节点 Ready/不可调度、Pod phase、工作负载可用副本摘要；可刷新节点及当前命名空间 Pod 容器 CPU/内存指标 | `pulses`、`top nodes`、`top pods [-A] [--containers]` | 动态 discovery + 无状态 `/pulses` 汇总最多 2,000 个对象/类别；RBAC 拒绝与分页截断以 warning 返回；指标从 `metrics.k8s.io` 普通 list API 读取 | CLI 单测验证参数/quantity；HTTP 单测覆盖 Node、Pod、workload 汇总；Web 单测覆盖 Pulses 及指标；隔离 kind Web/CLI e2e 验证 Node 统计及 Pod RBAC warning；仍缺 GPU 使用率、事件和控制面健康汇总 | 进行中 |
| 操作导航 | 资源选择、最近资源返回、已加载列表多选；`/` 搜索、`r` 刷新、`?` 帮助、`Esc` 关闭详情/帮助或清空搜索 | 子命令、help、version、info；`delete RESOURCE NAME [NAME...]` 批量删同类对象 | 每个 `KUBE_CLUSTERS_JSON` 集群可用 `resource_aliases` 注入 GVR 短名；默认快捷键固定，用户自定义 hotkeys 尚未实现 | Web/CLI kind e2e 验证选择并删除多个对象；Web 单测验证资源返回、帮助、搜索及刷新；discovery aliases 两端一致；跨页选择和共享/可配置 hotkeys 尚缺 | 进行中 |
| 配置与扩展 | 按 GVR 展示环境注入列；支持宽度、文字对齐、隐藏与 namespace override；刷新和主题管理仍缺 | discovery 同步取得列；`get`、`get -w` 支持宽度、对齐、隐藏和 `-n` namespace override | `KUBE_CLUSTERS_JSON.<cluster>.resource_columns`，字段路径支持对象字段与数字数组索引，width 限制 1–128，align 支持 left/center/right | Web 与 CLI 单测覆盖 namespace 专属列、全局 fallback、width/alignment/hidden；kind e2e 由两端读取同一 namespace scoped ConfigMap 列配置 | 进行中 |
| 外部工具集成 | Popeye/Helm 集成入口或兼容输出 | 相应子命令/插件 | 通过明示的可选依赖配置，缺失时可解释 | 原生 XRay 已提供一跳关系浏览；Popeye、Helm、插件和皮肤仍未实现 | 未实现 |

## 边界与安全要求

- Web 和 CLI 只访问服务端预配置集群；集群凭证不下发到浏览器。
- 服务端无请求级 Kubernetes 状态；当前上下文、查询和 watch 游标由客户端提交，持久化只用于现有任务与登录会话。
- 每个 API 动作仍受集群 Kubernetes RBAC 限制。只读集群配置会在服务端拒绝所有写操作，不能只依赖 UI 隐藏按钮。
- 多集群配置及可变策略从环境变量读取。集群 token/CA 使用现有 `token_env`、`ca_pem_env` 模式，不能写入仓库或 API 响应。
- Web 与 CLI 共用资源发现、查询和动作 API，避免两边分别维护资源类型清单。
- drain 跳过静态 Pod、DaemonSet Pod 与终态 Pod；普通未托管 Pod 需 `--force`，使用 `emptyDir` 需 `--delete-emptydir-data`。kind 验收确认 PDB 导致的 429 会报告为阻挡项，并在解除 PDB 后再次调用可完成驱逐；目前不会自动重试 PDB，Eviction 已接受后最多等 60 秒确认 Pod 删除。
- 端口转发需管理员 Web 会话及可写集群配置。Web HTTP 预览使用 sandbox iframe，不允许脚本、表单或协议升级，也剥离平台凭证 Cookie/Authorization 和上游 Set-Cookie；通用双向 TCP 通过 CLI 提供，默认仅监听 loopback。Kubernetes 连接通过 kube-rs `Api::portforward` 和集群 CA 校验完成，目标流只在请求生命周期内存在。
- “全部功能”验收必须逐行更新本表并提供 Web/CLI 的可复现证据。未完成的整合项不得标记完成。
