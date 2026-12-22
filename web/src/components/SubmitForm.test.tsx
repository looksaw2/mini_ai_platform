// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { SubmitForm } from "./SubmitForm";

vi.mock("../api", () => ({
  readKubePriorityClasses: vi.fn().mockResolvedValue(["high-priority", "low-priority"]),
}));

afterEach(cleanup);

it("validates locally and keeps valid submissions typed", () => {
  const submit = vi.fn();
  render(<SubmitForm busy={false} onSubmit={submit} />);
  const button = screen.getByRole("button", { name: "提交任务" });
  fireEvent.click(button);
  expect(screen.getByRole("alert").textContent).toContain("任务名称");
  expect(submit).not.toHaveBeenCalled();

  fireEvent.change(screen.getByLabelText("任务名称"), { target: { value: "  模型训练  " } });
  fireEvent.change(screen.getByLabelText("GPU 卡数"), { target: { value: "1.5" } });
  fireEvent.click(button);
  expect(screen.getByRole("alert").textContent).toContain("正整数");
  expect(submit).not.toHaveBeenCalled();

  fireEvent.change(screen.getByLabelText("GPU 卡数"), { target: { value: "2" } });
  fireEvent.click(button);
  expect(submit).toHaveBeenCalledExactlyOnceWith({ name: "模型训练", gpu_count: 2, priority: 0 });
});

it("submits a bounded simulated task priority", () => {
  const submit = vi.fn();
  render(<SubmitForm busy={false} workloadMode="simulation" onSubmit={submit} />);
  fireEvent.change(screen.getByLabelText("任务名称"), { target: { value: "train" } });
  fireEvent.change(screen.getByLabelText("优先级"), { target: { value: "12" } });
  fireEvent.click(screen.getByRole("button", { name: "提交任务" }));
  expect(submit).toHaveBeenCalledExactlyOnceWith({ name: "train", gpu_count: 1, priority: 12 });
});

it("submits a positive user runtime estimate for queue forecasting", () => {
  const submit = vi.fn();
  render(<SubmitForm busy={false} workloadMode="simulation" onSubmit={submit} />);
  fireEvent.change(screen.getByLabelText("任务名称"), { target: { value: "timed-task" } });
  fireEvent.change(screen.getByLabelText("预计运行时长（毫秒）"), { target: { value: "12000" } });
  fireEvent.click(screen.getByRole("button", { name: "提交任务" }));
  expect(submit).toHaveBeenCalledExactlyOnceWith({ name: "timed-task", gpu_count: 1, priority: 0, runtime_estimate_ms: 12000 });
});

it("rejects an out of range runtime estimate", () => {
  const submit = vi.fn();
  render(<SubmitForm busy={false} workloadMode="simulation" onSubmit={submit} />);
  fireEvent.change(screen.getByLabelText("任务名称"), { target: { value: "invalid-runtime" } });
  fireEvent.change(screen.getByLabelText("预计运行时长（毫秒）"), { target: { value: "0" } });
  fireEvent.click(screen.getByRole("button", { name: "提交任务" }));
  expect(screen.getByRole("alert").textContent).toContain("运行时估计");
  expect(submit).not.toHaveBeenCalled();
});

it("includes the node failure retry policy only when selected for a simulated task", () => {
  const submit = vi.fn();
  render(<SubmitForm busy={false} workloadMode="simulation" onSubmit={submit} />);
  fireEvent.change(screen.getByLabelText("任务名称"), { target: { value: "retry-me" } });
  fireEvent.click(screen.getByLabelText("节点故障后重试一次"));
  fireEvent.click(screen.getByRole("button", { name: "提交任务" }));
  expect(submit).toHaveBeenCalledExactlyOnceWith({
    name: "retry-me",
    gpu_count: 1,
    priority: 0,
    retry_on_node_failure: true,
  });
});

it("submits hard accelerator model, memory, and node label constraints", () => {
  const submit = vi.fn();
  render(<SubmitForm busy={false} workloadMode="simulation" onSubmit={submit} />);
  fireEvent.change(screen.getByLabelText("任务名称"), { target: { value: "a100-training" } });
  fireEvent.change(screen.getByLabelText("Kubernetes 扩展资源名"), { target: { value: "vendor.test/gpu" } });
  fireEvent.change(screen.getByLabelText("GPU 型号"), { target: { value: "A100" } });
  fireEvent.change(screen.getByLabelText("每卡最小显存（MiB）"), { target: { value: "40960" } });
  fireEvent.change(screen.getByLabelText("节点标签（每行 key=value）"), { target: { value: "topology=west\naccelerator=a" } });
  fireEvent.click(screen.getByRole("button", { name: "提交任务" }));
  expect(submit).toHaveBeenCalledExactlyOnceWith({
    name: "a100-training",
    gpu_count: 1,
    priority: 0,
    resource_name: "vendor.test/gpu",
    model: "A100",
    min_memory_mib: 40960,
    required_labels: { topology: "west", accelerator: "a" },
  });
});

it("rejects simulated priority outside the supported range", () => {
  const submit = vi.fn();
  render(<SubmitForm busy={false} workloadMode="simulation" onSubmit={submit} />);
  fireEvent.change(screen.getByLabelText("任务名称"), { target: { value: "train" } });
  fireEvent.change(screen.getByLabelText("优先级"), { target: { value: "101" } });
  fireEvent.click(screen.getByRole("button", { name: "提交任务" }));
  expect(screen.getByRole("alert").textContent).toContain("-100 到 100");
  expect(submit).not.toHaveBeenCalled();
});

it("prevents a submission while another write is in progress", () => {
  const submit = vi.fn();
  render(<SubmitForm busy onSubmit={submit} />);
  const button = screen.getByRole<HTMLButtonElement>("button", { name: "提交任务" });
  expect(button.disabled).toBe(true);
  fireEvent.click(button);
  expect(submit).not.toHaveBeenCalled();
});

it("disables workload writes when the cluster is read-only", () => {
  const submit = vi.fn();
  render(<SubmitForm busy={false} readOnly onSubmit={submit} />);
  expect((screen.getByRole("button", { name: "提交任务" }) as HTMLButtonElement).disabled).toBe(true);
  fireEvent.click(screen.getByRole("button", { name: "提交任务" }));
  expect(submit).not.toHaveBeenCalled();
});

it("submits a Kubernetes Job or Deployment manifest without rewriting its YAML", () => {
  const submit = vi.fn();
  render(<SubmitForm busy={false} workloadMode="kubernetes" onSubmit={submit} />);
  fireEvent.click(screen.getByRole("tab", { name: "YAML" }));
  const yaml = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: trainer\n";
  fireEvent.change(screen.getByLabelText("Kubernetes YAML"), { target: { value: yaml } });
  fireEvent.click(screen.getByRole("button", { name: "提交 YAML" }));
  expect(submit).toHaveBeenCalledExactlyOnceWith({ manifest_yaml: yaml });
});

it("offers discovered Kubernetes PriorityClasses and submits the selection", async () => {
  const submit = vi.fn();
  render(<SubmitForm busy={false} cluster="production" workloadMode="kubernetes" onSubmit={submit} />);
  fireEvent.click(screen.getByRole("tab", { name: "YAML" }));
  const select = await screen.findByLabelText("PriorityClass");
  fireEvent.change(select, { target: { value: "high-priority" } });
  const yaml = "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: trainer\n";
  fireEvent.change(screen.getByLabelText("Kubernetes YAML"), { target: { value: yaml } });
  fireEvent.click(screen.getByRole("button", { name: "提交 YAML" }));
  expect(submit).toHaveBeenCalledExactlyOnceWith({ manifest_yaml: yaml, priority_class_name: "high-priority" });
});

it("loads a selected YAML file, keeps it editable, and submits its exact contents", async () => {
  const submit = vi.fn();
  render(<SubmitForm busy={false} workloadMode="kubernetes" onSubmit={submit} />);
  fireEvent.click(screen.getByRole("tab", { name: "YAML" }));

  const yaml = "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: trainer\n";
  const file = new File([yaml], "trainer.yml", { type: "text/yaml" });
  Object.defineProperty(file, "text", { value: async () => yaml });
  fireEvent.change(screen.getByLabelText("选择 YAML 文件"), { target: { files: [file] } });

  expect(await screen.findByText("已载入：trainer.yml")).toBeTruthy();
  expect((screen.getByLabelText("Kubernetes YAML") as HTMLTextAreaElement).value).toBe(yaml);
  fireEvent.click(screen.getByRole("button", { name: "提交 YAML" }));
  expect(submit).toHaveBeenCalledExactlyOnceWith({ manifest_yaml: yaml });
});

it("offers separate Job and Deployment YAML examples", () => {
  render(<SubmitForm busy={false} workloadMode="kubernetes" onSubmit={vi.fn()} />);
  fireEvent.click(screen.getByRole("tab", { name: "YAML" }));
  const textarea = screen.getByLabelText("Kubernetes YAML") as HTMLTextAreaElement;

  fireEvent.click(screen.getByRole("button", { name: "Job 示例" }));
  expect(textarea.value).toContain("kind: Job");
  fireEvent.click(screen.getByRole("button", { name: "Deployment 示例" }));
  expect(textarea.value).toContain("kind: Deployment");
});

it("rejects a file that is not named as YAML", async () => {
  render(<SubmitForm busy={false} workloadMode="kubernetes" onSubmit={vi.fn()} />);
  fireEvent.click(screen.getByRole("tab", { name: "YAML" }));
  const file = new File(["kind: Job"], "manifest.json", { type: "application/json" });
  fireEvent.change(screen.getByLabelText("选择 YAML 文件"), { target: { files: [file] } });
  expect((await screen.findByRole("alert")).textContent).toContain("请选择 .yaml 或 .yml 文件");
});

it("explains simulated YAML allocation and switches to a configured Kubernetes cluster", () => {
  const selectKubernetes = vi.fn();
  render(<SubmitForm busy={false} hasKubernetesCluster workloadMode="simulation" onSelectKubernetes={selectKubernetes} onSubmit={vi.fn()} />);

  expect(screen.getByText("YAML 工作负载")).toBeTruthy();
  expect(screen.getByText("Mock 按 GPU 请求模拟调度；真实集群会创建 Kubernetes 对象。")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "切到真实集群" }));
  expect(selectKubernetes).toHaveBeenCalledExactlyOnceWith();
});

it("explains that Mock YAML simulation does not need a real cluster", () => {
  render(<SubmitForm busy={false} workloadMode="simulation" onSubmit={vi.fn()} />);

  expect(screen.getByText("Mock 模拟无需真实集群")).toBeTruthy();
});

it("lets a simulated cluster submit a GPU Deployment YAML", () => {
  const submit = vi.fn();
  render(<SubmitForm busy={false} workloadMode="simulation" onSubmit={submit} />);
  fireEvent.click(screen.getByRole("tab", { name: "YAML" }));
  const yaml = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: mock-server\n";
  fireEvent.change(screen.getByLabelText("Kubernetes YAML"), { target: { value: yaml } });
  fireEvent.click(screen.getByRole("button", { name: "提交 YAML" }));
  expect(submit).toHaveBeenCalledExactlyOnceWith({ manifest_yaml: yaml });
});
