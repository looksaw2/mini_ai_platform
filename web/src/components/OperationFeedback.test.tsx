// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import type { TaskView } from "../api-types";
import { OperationFeedback, shouldRefresh } from "./OperationFeedback";

afterEach(cleanup);

const queued: TaskView = { id: "1", name: "训练", gpu_count: 4, status: "QUEUED", current_node: null };

it("distinguishes queued acceptance, invalid input and temporarily unavailable service", () => {
  const { rerender } = render(<OperationFeedback operation="submit" result={{ kind: "accepted", task: queued }} />);
  expect(screen.getByRole("status").textContent).toContain("已受理");
  expect(screen.getByRole("status").textContent).toContain("等待");
  rerender(<OperationFeedback operation="submit" result={{
    kind: "rejected", status: 422, error: { code: "INVALID_NAME", message: "请输入任务名称。", task: null },
  }} />);
  expect(screen.getByRole("alert").textContent).toContain("请输入任务名称");
  rerender(<OperationFeedback operation="submit" result={{ kind: "rejected", status: 503 }} />);
  expect(screen.getByRole("alert").textContent).toContain("服务暂不可用");
});

it("reports the server's actual conflict state and refreshes only admitted writes or conflicts", () => {
  const conflict = {
    kind: "rejected", status: 409, error: { code: "TASK_STATE_CONFLICT", message: "", task: queued },
  } as const;
  render(<OperationFeedback operation="complete" result={conflict} />);
  expect(screen.getByRole("alert").textContent).toContain("等待中");
  expect(shouldRefresh(conflict)).toBe(true);
  expect(shouldRefresh({ kind: "accepted", task: queued })).toBe(true);
  expect(shouldRefresh({ kind: "ended", outcome: "already_applied", task: queued })).toBe(true);
  for (const status of [400, 404, 422, 500, 503]) {
    expect(shouldRefresh({ kind: "rejected", status })).toBe(false);
  }
  expect(shouldRefresh({ kind: "transport" })).toBe(false);
});

it("does not claim cancellation completed while Kubernetes is still deleting the workload", () => {
  render(<OperationFeedback operation="cancel" result={{
    kind: "ended", outcome: "applied", task: { ...queued, status: "CANCELING" },
  }} />);
  expect(screen.getByRole("status").textContent).toContain("等待 Kubernetes 确认");
  expect(screen.getByRole("status").textContent).not.toContain("任务已取消");
});
