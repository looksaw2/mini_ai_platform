# Kubernetes 接入设计

本文描述由真实 GPU 集群执行任务的设计。当前可运行服务使用 PostgreSQL 保存模拟任务、排队和 GPU 占用。五问分别对应 D2.1.1–D2.2.2。

## D2.1.1 平台任务如何映射到 Job

一个需要结束的训练任务对应命名空间中的一个 `batch/v1 Job`，由 Job 控制器创建 Pod。示例选择 `parallelism: 1`、`completions: 1`、`backoffLimit: 0` 和 `restartPolicy: Never`，一次运行一个 Pod，容器退出即结束探测。实际训练可以采用同一映射，镜像与运行参数在提交时明确提供。

平台用自身任务 UUID 生成稳定的 Job 名称，在 Job 和 Pod 模板复制任务标签。创建返回后，把 `{task_id, namespace, job_name, job_uid}` 写入 PostgreSQL。若创建回包丢失，按命名空间和稳定名称读回并核对任务标签，再补记 UID。后续用 Job UID 与 Pod 的控制者 `ownerReferences` 做关联。资源重建时同名对象可能有不同 UID，先对账再更新映射。

示例 [gpu-job.yaml](../examples/kubernetes/gpu-job.yaml) 使用一个带 CUDA 用户态工具的容器执行 `nvidia-smi -L`。手工复用时在目标命名空间内指定新 Job 名和对应任务标签。验证对象结构可先用离线清单测试，实际 GPU 能否分配应由目标集群上的结果确认。[Kubernetes Job](https://kubernetes.io/docs/concepts/workloads/controllers/job/)
