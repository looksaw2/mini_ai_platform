# Kubernetes 接入设计

本文描述由真实 GPU 集群执行任务的设计。当前可运行服务使用 PostgreSQL 保存模拟任务、排队和 GPU 占用。五问分别对应 D2.1.1–D2.2.2。

## D2.1.1 平台任务如何映射到 Job

一个需要结束的训练任务对应命名空间中的一个 `batch/v1 Job`，由 Job 控制器创建 Pod。示例选择 `parallelism: 1`、`completions: 1`、`backoffLimit: 0` 和 `restartPolicy: Never`，一次运行一个 Pod，容器退出即结束探测。实际训练可以采用同一映射，镜像与运行参数在提交时明确提供。

平台用自身任务 UUID 生成稳定的 Job 名称，在 Job 和 Pod 模板复制任务标签。创建返回后，把 `{task_id, namespace, job_name, job_uid}` 写入 PostgreSQL。若创建回包丢失，按命名空间和稳定名称读回并核对任务标签，再补记 UID。后续用 Job UID 与 Pod 的控制者 `ownerReferences` 做关联。资源重建时同名对象可能有不同 UID，先对账再更新映射。

[GPU Job 生成器](../examples/kubernetes/render_gpu_job.py) 从环境变量读取命名空间、镜像、资源名、卡数、任务 ID 和 Job 名称。按 [环境变量样例](../.env.example) 注入参数，运行 `python3 examples/kubernetes/render_gpu_job.py` 输出 Kubernetes Job。实际 GPU 分配结果以目标集群为准。[Kubernetes Job](https://kubernetes.io/docs/concepts/workloads/controllers/job/)

## D2.1.2 两卡任务怎样申请设备

单个容器在 `resources.limits` 下声明整数 `nvidia.com/gpu: 2`。只写 limits 时对应的 request 取相同值。如显式声明 requests，也写 2。管理员在 GPU 节点安装匹配的驱动、容器运行时配置和 NVIDIA device plugin。插件向 kubelet 注册扩展资源，kubelet 再报告该节点的可分配量。

Scheduler 比较同一节点可分配量与现有 Pod 请求，选择能容纳整个 Pod 的节点。两台机器各剩 1 卡时，合计 2 卡仍无法放置这个 Pod。选点后，由目标节点的 kubelet 通过 device plugin 的设备分配接口为容器提供具体设备。[Kubernetes GPU 调度](https://kubernetes.io/docs/tasks/manage-gpus/scheduling-gpus/)

## D2.1.3 谁决定放置、分配和释放

| 环节 | 当前模拟 | 接入真实集群 |
|---|---|---|
| 受理 | 平台校验并写入 PostgreSQL 队列 | 平台校验、写任务与对象关联、提交 Job |
| 工作负载创建 | 平台处理状态转换 | Job 控制器维护 Pod |
| 选点 | 平台按同一队列和 Best Fit 处理 | Kubernetes Scheduler 绑定 Pod；示例留空 `nodeName` |
| 卡的分配和回收 | 平台在同一事务重算模拟占用 | kubelet 与设备插件管理容器运行期间的设备 |
| 结束与对账 | 人工完成或取消，PostgreSQL 记终态 | 真实完成依据 Job；平台发起取消、观察 Pod 停止并写终态 |

模拟 Best Fit 及固定 4/2 库存留在模拟策略。真实模式沿用平台的受理与展示接口时，应以集群观察为设备事实。收到 Job 删除回包后继续确认受控 Pod 的状态，资源是否可重新使用以 kubelet 和集群观测为准。[Job 控制器与清理](https://kubernetes.io/docs/concepts/workloads/controllers/job/)

## D2.2.1 怎样同步结果并确认取消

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

离线执行 `python3 tests/test_kubernetes_manifest.py`，核对 Job、Pod 模板、任务标签、未固定节点和两卡资源声明。表中的 Pending、运行、失败、主动取消和 WATCH 恢复是文档走查场景。集群运行证据应另留目标对象条件、事件和实际设备分配结果。[Kubernetes GPU 调度](https://kubernetes.io/docs/tasks/manage-gpus/scheduling-gpus/)
