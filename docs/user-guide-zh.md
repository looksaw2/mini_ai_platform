# Mini AI Computing Platform 操作截图指南

本指南按项目题目中的任务一至任务四演示实际操作。截图来自本地 Web 页面和真实 API；截图用的模拟集群与 Docker Compose 默认集群有相同的 `node-a` 4 卡、`node-b` 2 卡资源。模拟集群不会启动 GPU 程序或 Kubernetes Pod。

## 启动本地模拟环境

在仓库根目录启动 Docker Compose：

```sh
cd deployment/docker
[ -f .env ] || cp compose.env.example .env
docker compose --env-file .env up --build
```

浏览器打开 <http://127.0.0.1:8081>。Compose 默认没有启用 OIDC 时可直接进入模拟控制台；如果部署启用了 OIDC，先完成 SSO 登录。默认集群名是 `simulation`，本文截图使用的隔离验收实例显示为 `Walkthrough simulation`。

## 任务一：GPU 任务管理与调度

### 1. 选择模拟集群并检查节点

打开页面左侧“集群”下拉框，选择 `simulation`。确认“节点资源”显示 `node-a` 4 GPU、`node-b` 2 GPU，任务列表为空。

![模拟集群初始页面和 4/2 GPU 节点](assets/walkthrough-zh/01-console-empty.png)

### 2. 提交 4 卡任务

在“新建任务”中输入：

- **任务名称**：`训练甲`
- **GPU 卡数**：`4`

先确认表单内容，再点“提交任务”。提交后任务行显示“运行中”、当前节点 `node-a`；节点资源显示已分配 `4 / 4`。

![提交训练甲前填写名称和 4 张 GPU](assets/walkthrough-zh/04-form-train-4.png)

![训练甲运行在 node-a，node-a 已满](assets/walkthrough-zh/05-train-4-running.png)

### 3. 提交 2 卡任务

在同一表单输入 `推理乙` 和 `2`，点“提交任务”。任务运行在 `node-b`，因为该节点正好有 2 张空闲卡；两个任务分别在单一节点上，没有跨节点拆分。

![提交推理乙前填写名称和 2 张 GPU](assets/walkthrough-zh/06-form-infer-2.png)

![训练甲和推理乙分别占满 node-a 与 node-b](assets/walkthrough-zh/07-two-running.png)

### 4. 提交资源不足的任务

输入 `候补丙` 和 `1`，点“提交任务”。两台节点都已满，因此任务显示“等待中”，当前节点为“未分配”。任务不会把卡数拆到不同机器。

![提交候补丙前填写名称和 1 张 GPU](assets/walkthrough-zh/08-form-queued-1.png)

![候补丙进入等待队列，节点仍分别占用 4/4 和 2/2](assets/walkthrough-zh/09-one-queued.png)

### 5. 完成任务并观察自动补位

在“任务列表”里找到 `训练甲`，点该行“完成”。完成前按钮在任务行右侧：

![训练甲运行中，点击该行的“完成”](assets/walkthrough-zh/10-before-complete-train-4.png)

完成后，`训练甲` 变为“已完成”，释放 `node-a` 的 4 张卡；等待中的 `候补丙` 自动变为“运行中”，分配到 `node-a`。页面显示 `node-a` 占用 `1 / 4`、`node-b` 占用 `2 / 2`。

![训练甲完成后候补丙自动运行在 node-a](assets/walkthrough-zh/11-complete-auto-schedules-queued.png)

### 6. 取消任务并确认资源释放

找到仍在运行的 `推理乙`，点该行“取消”：

![推理乙运行中，点击该行的“取消”](assets/walkthrough-zh/12-before-cancel-infer-2.png)

任务变为“已取消”，`node-b` 回到 `0 / 2` 占用；`候补丙` 继续在 `node-a` 运行，占用 1 张卡。

![推理乙取消后 node-b 的 2 张卡恢复空闲](assets/walkthrough-zh/13-cancel-releases-gpu.png)

### 调度规则

默认节点选点算法是 **Best Fit**：只从单台空闲卡足够的节点中选择，并优先选放入后剩余空间更小的节点。上述例子里，4 卡任务只能放到 `node-a`，2 卡任务选择正好有 2 张空闲卡的 `node-b`。

默认队列策略是 **backfill**：先按有效优先级排序；某个任务当前放不下时保留它在队列中，并继续尝试后面的任务。模拟任务可设置 `priority`（默认 0，范围 -100 到 100）；任务每等待一个 `SCHEDULER_PRIORITY_AGING_INTERVAL_MS` 间隔，有效优先级增加 1。backfill 中等待达到 `SCHEDULER_MAX_BACKFILL_WAIT_MS` 的任务会为自身保留一个可容纳它的节点，同时允许后续任务使用其他节点。若设置 `SCHEDULER_QUEUE_POLICY=strict_fifo`，按有效优先级排在前面的任务一旦阻塞，就停止尝试后续任务。调度策略和可切换环境变量见[策略说明](scheduling-policies.md)。

## 任务二：Web 与 API 完整链路

任务一的截图同时展示了完整 Web 流程：在表单中输入值，点击提交，再从任务列表与节点卡片核对结果。前端通过 API 创建任务，成功后读取概览更新页面；完成和取消也会调用后端接口。任务列表不是前端静态数据。

接口链路如下，`{cluster_id}` 和 `{task_id}` 由当前选择及后端返回值替换：

- 提交任务：`POST /api/v1/clusters/{cluster_id}/tasks`，成功返回 `201`。
- 读取列表和 GPU 占用：`GET /api/v1/clusters/{cluster_id}/overview`。
- 完成或取消：`POST /api/v1/clusters/{cluster_id}/tasks/{task_id}/complete` 或 `/cancel`。

浏览器验收用例等待真实提交响应，再直接读取 overview API，并逐项核对任务状态、节点和占用数量。

如果 GPU 数不是正整数，表单会在浏览器端提示错误；`0` 的输入和提示如下。修正输入后再提交。

![输入 0 后的表单校验提示](assets/walkthrough-zh/02-invalid-gpu-zero.png)

申请数量超过任何单节点容量时，后端拒绝提交。输入名称 `超容量申请`、GPU 数 `5` 后点“提交任务”，页面显示“申请的 GPU 卡数超过单节点容量”，不会新增任务。

![5 卡申请被后端拒绝](assets/walkthrough-zh/03-invalid-gpu-over-capacity.png)

页面截图中的成功状态还由浏览器验收用例逐项与 API 概览响应比对。可按 README 的本地测试依赖说明安装前端依赖和 Playwright Chromium，然后在一个全新的、可丢弃的模拟数据库上执行：

```sh
cd web
E2E_WEB_BASE_URL=http://127.0.0.1:8081 \
E2E_API_BASE_URL=http://127.0.0.1:8081/api/v1 \
E2E_SIM_CLUSTER=simulation \
npx playwright test tests/e2e/lifecycle.spec.ts
```

该测试会写入任务记录，建议用新建的临时 Compose 数据卷或隔离 schema；不要对共享或生产数据库运行。

## 任务三：关键正确性验收

上面的真实 Web 操作已按题目顺序验证：4 卡任务到 `node-a`、2 卡任务到 `node-b`、1 卡任务排队、完成 4 卡任务后自动补位、取消后释放资源。自动化用例 [`lifecycle.spec.ts`](../web/tests/e2e/lifecycle.spec.ts) 还检查以下边界：

1. 空任务名以及 `0`、负数、小数不产生提交请求。
2. 5 卡申请得到 HTTP `422`；不存在的任务执行完成或取消得到 HTTP `404`。
3. 在另一标签页重复完成或取消同一个终态任务时，API 返回 `already_applied`，任务和节点概览与操作前完全一致，GPU 不会二次释放。
4. 另一个会话先完成任务后，过期页面的冲突操作得到 HTTP `409`，页面刷新为 API 中的终态。

任务列表里没有不存在的任务行，因此 UI 不会提供它的操作按钮。验收用例直接向真实 API 发送一个随机/不存在的任务 ID；例如完成操作返回 `404 TASK_NOT_FOUND`：

![对不存在的任务调用 complete，API 返回 HTTP 404 TASK_NOT_FOUND](assets/walkthrough-zh/21-missing-task-404.png)

如果要在 UI 中复现重复操作，先提交一个运行任务并在第二个标签页打开同一页面；在第一个标签页完成或取消后，再回第二个旧页面点同一个操作。它会提示“此操作已执行，任务状态已确认”，节点占用仍为 0。截图分别展示重复完成与重复取消：

![旧标签重复完成已结束任务，状态确认且节点仍空闲](assets/walkthrough-zh/19-repeat-complete-no-double-release.png)

![旧标签重复取消已结束任务，状态确认且节点仍空闲](assets/walkthrough-zh/20-repeat-cancel-no-double-release.png)

本地隔离环境实际运行结果为 **1 个 Playwright 浏览器场景通过**；这个场景内部覆盖以上多项断言和任务生命周期。测试报告截图：

![浏览器验收报告：通过 1 项、失败 0 项](assets/walkthrough-zh/18-automated-test-results.png)

## 任务四：Kubernetes 与集群基础设计

### 1. 在 YAML 表单上传 Job

在“新建任务”点击 **YAML** 标签，再点“选择 YAML 文件”，选仓库中的 [`examples/kubernetes/gpu-job.yaml`](../examples/kubernetes/gpu-job.yaml)。页面显示已载入文件名和 YAML 内容：

![YAML 标签、上传文件按钮和载入的 GPU Job 清单](assets/walkthrough-zh/14-yaml-upload-job.png)

点“提交 YAML”。截图所在的 `Walkthrough simulation` 是模拟集群，所以页面将清单解析为模拟任务，显示 `gpu-training-example` 运行中并分配 2 张卡；这一步没有创建 Kubernetes Job 或 Pod。

![Job YAML 在模拟集群中的受理结果](assets/walkthrough-zh/15-job-yaml-simulated.png)

### 2. 试用 Deployment 清单

点击“Deployment 示例”，检查 YAML 中 `apiVersion: apps/v1`、`kind: Deployment`、`replicas`、selector/labels 和 GPU limit，再点“提交 YAML”。

![Deployment 示例内容，提交前可编辑](assets/walkthrough-zh/16-deployment-yaml-example.png)

在模拟集群里，页面把 Deployment 的副本和每副本 GPU 需求换算成模拟占用；截图中的 `model-server` 是模拟任务。

![Deployment 清单在模拟集群中的受理结果](assets/walkthrough-zh/17-deployment-yaml-simulated.png)

### 3. 真实 Kubernetes 集群的操作边界

本文截图环境只配置了模拟集群，左侧下拉框里没有真实 Kubernetes 集群。部署管理员需要先通过 API 环境变量配置可选集群、namespace、GPU 扩展资源名称和凭证变量名；凭证值保存在服务端环境中。配置 SSO 后，登录用户只能从左侧“集群”下拉框选择管理员已配置的真实集群，不能在普通用户页面随意创建集群或输入凭证。

在真实集群中，先在左侧选择 Kubernetes 集群，再从 YAML 标签提交受支持的单个 `batch/v1 Job` 或 `apps/v1 Deployment`。平台 API 将对象提交到配置的 namespace；状态来自 Kubernetes API。取消平台创建的工作负载会请求删除相应 Kubernetes 对象。配置结构和安全边界见 [Kubernetes 接入文档](kubernetes.md) 与 [环境变量示例](../.env.example)。

GPU 资源通常在容器 `resources.limits` 中声明 `nvidia.com/gpu: 2`；若同时写 `requests`，二者取相同整数值。节点需要 GPU 驱动、容器运行时与 device plugin。Kubernetes Scheduler 要求同一 Pod 所在节点整体满足请求；两台节点各剩 1 卡也不能拼成一个 2 卡 Pod。

检查一直 Pending 的 Pod 时，先从资源浏览器或终端读对象与事件：

```sh
kubectl -n training get pods -o wide
kubectl -n training describe pod <pod-name>
kubectl -n training get events --sort-by=.lastTimestamp
kubectl describe node <gpu-node>
```

重点看 `FailedScheduling` 事件中的 GPU 不足、污点与 toleration、nodeSelector/affinity、PVC 约束和 schedulerName；再核对节点 `Allocatable` 是否有 `nvidia.com/gpu`，以及 device plugin 是否正常注册。模拟集群由平台模拟队列、单节点放置和释放；真实集群中的 Pod 选点由 Kubernetes Scheduler 完成，GPU 设备分配由 kubelet/device plugin 负责。

## 本指南实际验证范围

- Web 与 PostgreSQL API 在本机隔离 schema 中实际运行；节点容量、任务状态和占用通过 API 读回核对。
- Playwright 浏览器生命周期场景实际通过，包含重复终态操作、非法申请和不存在任务。
- Job/Deployment YAML 在模拟集群中实际上传并接受。
- 本指南没有向真实云上 Kubernetes 集群提交工作负载；模拟 YAML 截图不代表真实 GPU 或真实 Pod 已启动。
