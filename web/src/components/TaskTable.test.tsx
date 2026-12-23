// @vitest-environment jsdom
import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { TaskView } from "../api-types";
import { TaskTable } from "./TaskTable";

afterEach(cleanup);

const tasks: TaskView[] = [
  { id: "3", name: "同名", gpu_count: 4, status: "RUNNING", current_node: "node-a" },
  { id: "2", name: "同名", gpu_count: 2, status: "QUEUED", current_node: null },
  { id: "1", name: "结束", gpu_count: 1, status: "COMPLETED", current_node: null },
  { id: "4", name: "取消", gpu_count: 1, status: "CANCELED", current_node: null },
];

it("renders all four states, task order and distinct rows with the same name", () => {
  render(<TaskTable tasks={tasks} busy={false} onAction={vi.fn()} />);
  const rows = screen.getAllByRole("row").slice(1);
  expect(rows).toHaveLength(4);
  for (const [index, status] of ["运行中", "等待中", "已完成", "已取消"].entries()) {
    expect(within(rows[index]).getByText(status)).toBeTruthy();
  }
  expect(screen.getAllByText("同名")).toHaveLength(2);
  expect(screen.getAllByText("未分配")).toHaveLength(3);
});

it("updates a promoted task in place", () => {
  const onAction = vi.fn();
  const { rerender } = render(<TaskTable tasks={tasks} busy={false} onAction={onAction} />);
  const promoted = { ...tasks[1], status: "RUNNING", current_node: "node-b" } as const;
  rerender(<TaskTable tasks={[tasks[0], promoted, ...tasks.slice(2)]} busy={false} onAction={onAction} />);
  expect(within(screen.getAllByRole("row")[2]).getByText("node-b")).toBeTruthy();
  expect(screen.getAllByRole("row")).toHaveLength(5);
});

it("shows retry attempts and a readable node failure reason", () => {
  render(<TaskTable tasks={[{
    id: "retry",
    name: "retrying",
    gpu_count: 1,
    status: "RUNNING",
    current_node: "node-b",
    retry_on_node_failure: true,
    attempt_count: 2,
    failure_reason: "NODE_UNAVAILABLE",
  }]} busy={false} onAction={vi.fn()} />);
  expect(screen.getByText("尝试 2 次 · 节点故障可重试 · 上次失败：节点不可用")).toBeTruthy();
});

it("renders a localized queue reason, point estimate and fallback explanation", () => {
  render(<TaskTable tasks={[{
    id: "queued-estimate",
    name: "queued",
    gpu_count: 1,
    status: "QUEUED",
    current_node: null,
    queue_estimate: {
      reason: "QUEUE_POLICY_BLOCKED",
      estimated_start_in_ms: 12_500,
      confidence: "LOW",
      fallback_runtime_used: true,
    },
  }]} busy={false} onAction={vi.fn()} />);
  expect(screen.getByText(/受队列策略或占用阻塞/)).toBeTruthy();
  expect(screen.getByText(/预计约 13 秒后开始/)).toBeTruthy();
  expect(screen.getByText(/使用配置回退时长/)).toBeTruthy();
});
