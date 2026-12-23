// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { TaskActions } from "./TaskActions";
import type { TaskView } from "../api-types";

afterEach(cleanup);

const task: TaskView = { id: "selected-id", name: "重复名称", status: "RUNNING", gpu_count: 1, current_node: "node-a" };

it("shows only the valid actions for each observed task status", () => {
  const action = vi.fn();
  const { rerender } = render(<TaskActions task={task} busy={false} onAction={action} />);
  fireEvent.click(screen.getByRole("button", { name: "完成 重复名称" }));
  expect(action).toHaveBeenCalledExactlyOnceWith("selected-id", "complete");
  for (const status of ["QUEUED", "COMPLETED", "CANCELED"] as const) {
    rerender(<TaskActions task={{ ...task, status }} busy={false} onAction={action} />);
    expect(screen.queryByRole("button", { name: "完成 重复名称" })).toBeNull();
    expect(Boolean(screen.queryByRole("button", { name: "取消 重复名称" }))).toBe(status === "QUEUED");
  }
});

it("disables both end actions while a write is in progress", () => {
  render(<TaskActions task={task} busy onAction={vi.fn()} />);
  expect(screen.getAllByRole<HTMLButtonElement>("button").map((button) => button.disabled)).toEqual([true, true]);
});

it("disables task cancellation for a read-only cluster", () => {
  render(<TaskActions task={task} busy={false} readOnly onAction={vi.fn()} />);
  expect((screen.getByRole("button", { name: "取消 重复名称" }) as HTMLButtonElement).disabled).toBe(true);
});

it("offers a manual replay action for a dead Kubernetes reconciliation", () => {
  const action = vi.fn();
  render(<TaskActions task={{ ...task, status: "UNKNOWN", reconciliation_dead: true }} busy={false} onAction={action} />);
  fireEvent.click(screen.getByRole("button", { name: "重试协调 重复名称" }));
  expect(action).toHaveBeenCalledExactlyOnceWith("selected-id", "replay");
});

it("does not offer a second cancellation while deletion is pending", () => {
  render(<TaskActions task={{ ...task, status: "CANCELING" }} busy={false} onAction={vi.fn()} />);
  expect(screen.queryByRole("button", { name: "取消 重复名称" })).toBeNull();
});
