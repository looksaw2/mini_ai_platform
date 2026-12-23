# 交付清单

当前可复现版本位于 GitHub 仓库的 `main`。M0–M19 主线和 M8 重启/混合负载验收都纳入独立 PR 与自动化证据；PR 审批记录见[主线实现与 PR 状态](review-status.md)。

```sh
git clone https://github.com/looksaw2/mini_ai_platform.git
cd mini_ai_platform
git switch main
```

## 使用入口

- [中英文 README](../README.md)：产品功能、启动方法、Web、CLI、测试和限制。
- [Docker Compose 部署](../deployment/docker/README.md)：本地启动 PostgreSQL、API 和 Web。
- [Kubernetes 接入与排错](kubernetes.md)、[部署说明](../deployment/kubernetes/README.md)及 [GPU Job 示例](../examples/kubernetes/gpu-job.yaml)：CRD、控制器、GPU 声明和 Pending 排查。
- [完整验收记录](verification.md)：核心 4/2/1 排队补位、P0 双进程竞争、M8 进程重启/混合负载、Keycloak/kind、Web/CLI、Chaos Mesh 与构建结果。
- [原题需求对照](../doc/plan/REQUIREMENT-AUDIT.md)和[开放挑战 A–D 证据](mini-ai-platform-plan-v0.2.md#09-m19-开放挑战证据补充不改动原编号)。
- [AI 使用说明](ai-usage.md)。

在默认模拟集群中提交 4 卡、2 卡、1 卡任务：前两项分别落到 `node-a` 和 `node-b`，第三项等待；完成第一项后，第三项应自动获得资源。GPU 容量、集群来源与节点位置按项目环境配置说明注入。

## 已知范围

- kind 使用模拟 GPU extended resource；没有使用物理 GPU，也没有对阿里云、AWS 或火山引擎的生产凭证和网络做实测。
- 记录的 scheduler throughput 是本地可复现样本，不代表生产吞吐承诺。
- CLI/Web 提供 Kubernetes 常用控制台能力；K9s 自定义列配置在启动时读取，运行时热加载未实现。
- 发布归档包含 Linux、Windows、macOS Intel 和 macOS Apple Silicon 命令行二进制；它们不是签名的桌面安装器。
