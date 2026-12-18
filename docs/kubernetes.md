# Kubernetes 接入设计

本文描述由真实 GPU 集群执行任务的设计。当前可运行服务使用 PostgreSQL 保存模拟任务、排队和 GPU 占用。五问分别对应 D2.1.1–D2.2.2。

## D2.1.1 平台任务如何映射到 Job

一个需要结束的训练任务对应命名空间中的一个 `batch/v1 Job`，由 Job 控制器创建 Pod。示例选择 `parallelism: 1`、`completions: 1`、`backoffLimit: 0` 和 `restartPolicy: Never`，一次运行一个 Pod，容器退出即结束探测。实际训练可以采用同一映射，镜像与运行参数在提交时明确提供。

平台用自身任务 UUID 生成稳定的 Job 名称，在 Job 和 Pod 模板复制任务标签。创建返回后，把 `{task_id, namespace, job_name, job_uid}` 写入 PostgreSQL。若创建回包丢失，按命名空间和稳定名称读回并核对任务标签，再补记 UID。后续用 Job UID 与 Pod 的控制者 `ownerReferences` 做关联。资源重建时同名对象可能有不同 UID，先对账再更新映射。

示例 [gpu-job.yaml](../examples/kubernetes/gpu-job.yaml) 使用一个带 CUDA 用户态工具的容器执行 `nvidia-smi -L`。手工复用时在目标命名空间内指定新 Job 名和对应任务标签。验证对象结构可先用离线清单测试，实际 GPU 能否分配应由目标集群上的结果确认。[Kubernetes Job](https://kubernetes.io/docs/concepts/workloads/controllers/job/)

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
