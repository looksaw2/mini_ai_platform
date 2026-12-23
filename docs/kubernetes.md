# Kubernetes 接入设计

本文描述由真实 GPU 集群执行任务的设计。模拟任务由 PostgreSQL 保存队列和 GPU 占用；真实集群支持平台表单生成 Job，也接受受管 `batch/v1 Job` 与 `apps/v1 Deployment` YAML。Kubernetes Scheduler 根据 Pod 请求放置，PostgreSQL 保存用户、清单、稳定任务 ID 和 Kubernetes UID，用于重试、查询和取消。

## D2.1.1 平台任务如何映射到 Job

需要结束的训练任务对应命名空间中的一个 `batch/v1 Job`，由 Job 控制器创建 Pod。原表单继续按集群环境变量生成 Job；YAML 输入允许用户指定完整 Pod 模板。需要常驻的模型服务对应 `apps/v1 Deployment`，平台按 `replicas` × 每 Pod GPU 请求量显示资源需求，Deployment 达到期望可用副本数后显示运行中。Deployment 仍可取消，由平台删除 Deployment 并让控制器清理 Pod。

YAML 任务提交目前只接受单个 Job 或 Deployment，并且容器必须请求该集群配置的 GPU 扩展资源。Kubernetes 资源浏览使用 API discovery，可见集群允许发现的标准资源和 CRD，并可按资源 scope、命名空间及 Kubernetes selectors 查询。YAML 任务 API 仍只在 `KUBE_CLUSTERS_JSON` 指定的 namespace 创建受支持工作负载。

真实集群条目可设置 `"read_only":true`。服务端会拒绝任务提交和取消等写操作；Kubernetes RBAC 仍是底层的资源授权边界。默认值为 `false`。

平台用自身任务 UUID 生成稳定的资源名称，在 Job / Deployment 和 Pod 模板复制任务标签。提交和取消先在同一 PostgreSQL 事务中写入任务意图与 outbox 项，再由每个 API 副本可运行的 worker 处理。worker 用 `FOR UPDATE SKIP LOCKED` 领取带过期时间的租约，调用 Kubernetes 时不持有数据库行锁。默认直接创建原生 Job / Deployment；集群配置 `gpu_workload_controller=true` 时，worker 以稳定名称创建 `platform.mini-ai.io/v1alpha1 GpuWorkload`，由集群内 Controller 创建子工作负载并回报条件状态。控制器路径的重试同样读取并核对受管标签、任务 ID 和 UID；过期租约允许另一 API 副本接管，旧租约持有者不能提交状态。

取消也先持久化意图，再按保存的 UID 前置条件 DELETE。DELETE 成功只表示请求被接受；对象仍存在或处于 deletionTimestamp 时，任务继续显示 `CANCELING` 并按退避时间重试。只有后续 GET 观察到对象不存在才记为 `CANCELED`。无法确认的创建显示 `UNCONFIRMED`，UID 替换或持续失败会保留错误并进入可见的死信状态。任务所有者可调用 `POST /api/v1/clusters/{cluster}/tasks/{id}/replay` 重放死信项；每个租约仍只允许一个副本处理。

Outbox worker 的轮询周期、租约时长、最大尝试次数及退避上下限由 `.env.example` 中的 `KUBE_OUTBOX_*` 环境变量控制。此流程提供 PostgreSQL 与 Kubernetes 之间的至少一次重放和最终收敛，不声称跨系统 ACID。稳定对象名、UID 检查和 Kubernetes UID 删除前置条件共同避免重试造成重复对象或误删替换对象。

启用控制器模式时，先把 [CRD](../deployment/kubernetes/crd/gpuworkload.yaml) 与 [Controller/RBAC](../deployment/kubernetes/controller.yaml) 安装到对应的真实集群和任务命名空间，再在该集群条目设置 `gpu_workload_controller:true`。每个目标集群需运行自己的 Controller 副本；API 使用外部变量指定的 kubeconfig 等价 token/CA 连接目标集群，Controller 使用目标集群内的 ServiceAccount。Controller 只管理 Job、Deployment、Pod 和 GpuWorkload 状态，GPU 仍由 Kubernetes Scheduler 与 device plugin 分配。双副本基于 level-triggered watch 和 server-side apply 协作，不需要平台自行发放设备锁。CRD 的 `taskId` 与 `targetKind` 不能修改，Controller 只接受 namespace 内的受管 workload 模板。

[GPU Job YAML 示例](../examples/kubernetes/gpu-job.yaml) 展示两卡 Job 的资源声明。[生成器](../examples/kubernetes/render_gpu_job.py) 从环境变量读取命名空间、镜像、资源名、卡数、任务 ID 和 Job 名称；按 [环境变量样例](../.env.example) 注入参数，运行 `python3 examples/kubernetes/render_gpu_job.py` 可生成受管 Job JSON。平台提交时会接管名称、namespace 和任务标签。实际 GPU 分配结果以目标集群为准。[Kubernetes Job](https://kubernetes.io/docs/concepts/workloads/controllers/job/)

管理员可在 `KUBE_CLUSTERS_JSON` 的集群条目中注入 `"scheduler_name":"default-scheduler"` 或已安装的调度器名称。配置后，表单 Job 和上传的 Job / Deployment 均使用该值覆盖 `spec.template.spec.schedulerName`。省略时表单交给集群默认调度器，上传的清单保留自带的调度器选择。指定不存在的调度器可能使 Pod 一直 Pending，排查时先核对该字段及对应控制器是否运行。

## D2.1.2 两卡任务怎样申请设备

单个容器在 `resources.limits` 下声明整数 `nvidia.com/gpu: 2`。只写 limits 时对应的 request 取相同值。如显式声明 requests，也写 2。管理员在 GPU 节点安装匹配的驱动、容器运行时配置和 NVIDIA device plugin。插件向 kubelet 注册扩展资源，kubelet 再报告该节点的可分配量。

Scheduler 比较同一节点可分配量与现有 Pod 请求，选择能容纳整个 Pod 的节点。两台机器各剩 1 卡时，合计 2 卡仍无法放置这个 Pod。选点后，由目标节点的 kubelet 通过 device plugin 的设备分配接口为容器提供具体设备。[Kubernetes GPU 调度](https://kubernetes.io/docs/tasks/manage-gpus/scheduling-gpus/)

## D2.1.3 谁决定放置、分配和释放

| 环节 | 当前模拟 | 接入真实集群 |
|---|---|---|
| 受理 | 平台校验并写入 PostgreSQL 队列 | 平台校验、写任务与对象关联、提交 Job |
| 工作负载创建 | 平台处理状态转换 | Job 控制器维护 Pod |
| 选点 | 平台按注入的队列与选点策略处理，默认 Best Fit | Kubernetes Scheduler 绑定 Pod；示例留空 `nodeName` |
| 卡的分配和回收 | 平台在同一事务重算模拟占用 | kubelet 与设备插件管理容器运行期间的设备 |
| 结束与对账 | 人工结束或定时完成，PostgreSQL 记终态 | 查询集群对象状态，取消按 UID 发起删除并记录请求结果 |

YAML 提交 Job 和 Deployment 时，设备的最终选择和占用依然由 Kubernetes Scheduler、kubelet 与 device plugin 管理。Deployment 的 `availableReplicas` 用于前端状态，不代表平台自行锁住的卡数。

模拟库存和算法由环境注入，4/2 卡来自演示配置。真实模式沿用平台的受理与展示接口时，应以集群观察为设备事实。收到 Job 删除回包后继续确认受控 Pod 的状态，资源是否可重新使用以 kubelet 和集群观测为准。[Job 控制器与清理](https://kubernetes.io/docs/concepts/workloads/controllers/job/)

## D2.2.1 怎样同步结果并确认取消

后台 worker 持久化创建后观察到的 UID、generation 和状态；概览同时读取实时集群状态。Job 优先采用 `Complete` 和 `Failed` 条件，否则 `status.ready > 0` 时显示运行。Deployment 按 `availableReplicas` 是否达到目标判断。可用 `WEB_REFRESH_INTERVAL_MS` 配置页面轮询。服务副本重启后，数据库中的意图和租约仍在，过期项会被其他副本接管。集群暂不可用、对象 UID 改变或对象消失时，平台保留可核对状态，不把未知情况当作成功取消。

## D2.2.3 Pod 和 Service 端口转发

管理员可用 `mini-ai port-forward pod/POD LOCAL_PORT:REMOTE_PORT --context CLUSTER -n NAMESPACE` 转发 Pod TCP 端口，也可将目标写为 `service/SERVICE`。Service 映射左侧本地端口，右侧 Service `spec.ports[].port`；平台按 Service selector 选一个 Ready Pod，再用该 Service 端口对应的 `targetPort` 建立 Pod 隧道。无 selector、没有 Ready Pod、UDP 端口或无法解析命名 `targetPort` 时返回错误。监听默认绑定 `127.0.0.1`，可用 `--address` 指定 IP，`Ctrl-C` 结束监听。每个本地 TCP 连接临时打开一个服务端 WebSocket，再由 kube-rs 的 `Api::portforward` 调用 Kubernetes `/portforward`，双向搬运原始字节；平台不保存活动会话状态。

Web 端在 Pod 或 Service 详情输入远端 HTTP 端口后可打开请求级 HTTP 预览。Service 预览按 Service selector 和端口映射选 Ready Pod。预览走同一 Kubernetes 隧道，iframe 使用 sandbox，禁用脚本、表单和协议升级，并去掉平台 Cookie、Authorization 与上游 Set-Cookie。它适合查看简单 HTTP 页面；Web 浏览器没有本机 TCP 监听接口，所以任意 TCP 客户端场景使用 CLI。Deployment、StatefulSet 等工作负载尚不能直接作为转发目标。

集群 ServiceAccount 需在目标命名空间有 `pods/portforward` 的 `create` 权限；Service 目标还需读取 Service 及 selector 命中的 Pod（`services`、`pods` 的 `get` / `list`）。平台只允许管理员会话、只读集群会拒绝端口转发；连接断开后上游隧道随请求结束。kind 端到端验收覆盖 Web Pod/Service HTTP 页面响应与 CLI Pod/Service loopback HTTP 往返、Ctrl-C 停止。

下表和后续 LIST / WATCH 流程是增强设计，持续监听、Pod 级对账以及等待实际资源全部回收后才确认取消仍待实现。

| 证据 | 平台显示或动作 |
|---|---|
| 已记录 Job UID，目标容器尚未运行 | 保持等待，可显示 Pending 诊断 |
| 同一 UID 所属 Pod 的目标容器有 `state.running` | 更新为运行；Job 的 `active` 计数只作辅助 |
| Job 有 `Complete=True` | 保存成功终态；后续删除对象仍可复查 |
| Job 有 `Failed=True` | 保存集群失败和条件原因；真实模式扩展失败状态 |
| 平台已持久化取消意图，使用原 Job UID 发起删除，观测确认 Job 和所属 Pod 已停止 | 保存主动取消终态 |
| 单纯查不到 Job、同名 UID 已变化或删除等待超时 | 保留待核对，检查绑定 UID、所属 Pod、事件和已保存终态 |

取消先在共享数据库登记意图，再以 UID 前置条件请求 Job 前台级联删除。若取消期间读到同 UID 的已确定完成或失败，保存可证实的集群结果；缺少停止证据就继续核对。写终态时按平台任务和 Job UID 条件更新，覆盖已确认终态前需要对账。

1. 分别 LIST Jobs 和 Pods，保存每个集合响应的 `metadata.resourceVersion`。Pod 按控制者 UID 归属，Job 名称和任务标签用于辅助定位。
2. 从各自的集合版本 WATCH。先处理匹配对象、持久化已确认终态，再移动该集合游标。无关事件只移动游标。资源版本作为不透明字符串使用。
3. 普通断线从最近已处理游标续接。收到 HTTP 410 或 WATCH 的过期错误事件时，重新 LIST 该集合、重建观察视图，再用新版本 WATCH。进程替换允许直接从持久绑定和新 LIST 开始。

[Job 终态条件](https://kubernetes.io/docs/concepts/workloads/controllers/job/#terminal-job-conditions) · [API 的列表与 watch](https://kubernetes.io/docs/reference/using-api/api-concepts/#efficient-detection-of-changes)

## D2.2.2 Pod Pending 怎样排查

将观测整理为 `namespace`、`pod_name`、`pod_scheduled`、`node_name`、事件摘要和目标容器的 `waiting_reason`。在有权限的目标命名空间读取对象和事件：

```sh
kubectl -n "$K8S_NAMESPACE" describe pod "$K8S_POD"
kubectl -n "$K8S_NAMESPACE" get pod "$K8S_POD" -o yaml
```

| Pod 观测 | 排查顺序 |
|---|---|
| `PodScheduled=False`，无 `spec.nodeName`，事件有 `FailedScheduling: Insufficient nvidia.com/gpu` | 查看每台候选节点的 GPU Allocatable、已请求量；检查节点选择器、污点和容忍度。集群总量足够仍可能没有一台节点满足请求。 |
| 已有 `spec.nodeName`，容器 `waiting.reason=ImagePullBackOff` 或事件 `FailedMount` | 在已分配节点检查镜像引用、拉取凭据及卷绑定。若出现 sandbox 或设备错误，再检查节点运行时、kubelet 和插件事件。 |
| 落点条件或事件缺失，二者相互矛盾 | 先重新读取 Pod 与 Job UID，核对观测时间并补齐条件和事件，然后决定下一步。 |

离线执行 `cargo test --locked -p platform-kubernetes --lib`，确认仓库中的 YAML 示例可被平台解析；运行 `python3 tests/test_kubernetes_manifest.py`，核对 Job 生成器的 Job、Pod 模板、任务标签、未固定节点和两卡资源声明。表中的 Pending、运行、失败、主动取消和 WATCH 恢复是文档走查场景。集群运行证据应另留目标对象条件、事件和实际设备分配结果。[Kubernetes GPU 调度](https://kubernetes.io/docs/tasks/manage-gpus/scheduling-gpus/)
