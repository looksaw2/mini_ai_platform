// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { TaskDetail, TaskPage } from "../api-types";
import { readTaskDetail, readTasks } from "../api";
import { TaskBrowser } from "./TaskBrowser";

vi.mock("../api", () => ({ readTasks: vi.fn(), readTaskDetail: vi.fn() }));
afterEach(() => { cleanup(); vi.resetAllMocks(); });

const task = { id: "task-1", name: "alpha", gpu_count: 2, status: "QUEUED" as const, current_node: null, created_at_ms: 1_700_000_000_000 };
const detail: TaskDetail = {
  task: { ...task, queue_estimate: { reason: "NO_SINGLE_NODE_FIT", estimated_start_in_ms: 8000, confidence: "LOW", fallback_runtime_used: true } },
  allocation: { node_id: null, resource_name: null, model: null, gpu_indices: [] },
  attempts: [{ attempt: 1, node_id: null, started_at_ms: 10, ended_at_ms: 20, status: "QUEUED" }],
  transitions: [{ from_status: null, to_status: "QUEUED", changed_at_ms: 10, node_id: null, attempt: 1, failure_reason: null }],
};

it("filters, sorts and navigates bounded cursor pages", async () => {
  vi.mocked(readTasks)
    .mockResolvedValueOnce({ items: [task], next_cursor: "page-2" })
    .mockResolvedValueOnce({ items: [{ ...task, id: "task-2", name: "beta" }], next_cursor: null })
    .mockResolvedValueOnce({ items: [task], next_cursor: "page-2" })
    .mockResolvedValueOnce({ items: [{ ...task, id: "task-2", name: "beta" }], next_cursor: null })
    .mockResolvedValueOnce({ items: [task], next_cursor: "page-2" });

  render(<TaskBrowser cluster="local" busy={false} onAction={vi.fn()} />);
  const row = await screen.findByRole("row", { name: /alpha/ });
  expect(within(row).getByText(new Date(task.created_at_ms).toLocaleString())).toBeTruthy();
  fireEvent.change(screen.getByLabelText("任务名称"), { target: { value: "beta" } });
  fireEvent.change(screen.getByLabelText("任务状态"), { target: { value: "QUEUED" } });
  fireEvent.click(screen.getByRole("button", { name: "筛选" }));
  await screen.findByText("beta");
  expect(readTasks).toHaveBeenLastCalledWith("local", expect.objectContaining({ name: "beta", status: "QUEUED", limit: 25 }));

  fireEvent.click(screen.getByRole("button", { name: "按任务名称排序" }));
  await waitFor(() => expect(readTasks).toHaveBeenLastCalledWith("local", expect.objectContaining({ sort: "name", order: "asc" })));
  fireEvent.click(screen.getByRole("button", { name: "下一页" }));
  await waitFor(() => expect(readTasks).toHaveBeenLastCalledWith("local", expect.objectContaining({ cursor: "page-2" })));
  fireEvent.click(screen.getByRole("button", { name: "上一页" }));
  await waitFor(() => expect(readTasks).toHaveBeenLastCalledWith("local", expect.objectContaining({ cursor: undefined })));
});

it("loads an allocation and transition history into a task detail drawer", async () => {
  vi.mocked(readTasks).mockResolvedValue({ items: [task], next_cursor: null });
  vi.mocked(readTaskDetail).mockResolvedValue(detail);
  render(<TaskBrowser cluster="cluster/a" busy={false} onAction={vi.fn()} />);
  const row = await screen.findByRole("row", { name: /alpha/ });
  fireEvent.click(within(row).getByRole("button", { name: "查看任务详情" }));
  expect(await screen.findByRole("dialog", { name: "任务详情" })).toBeTruthy();
  expect(readTaskDetail).toHaveBeenCalledWith("cluster/a", "task-1");
  expect(screen.getByText(/单节点 GPU 数不足/)).toBeTruthy();
  expect(screen.getByText("状态变更（1）")).toBeTruthy();
});

it("keeps the latest filter response when an older request resolves later", async () => {
  let resolveFirst!: (page: TaskPage) => void;
  vi.mocked(readTasks)
    .mockImplementationOnce(() => new Promise((resolve) => { resolveFirst = resolve; }))
    .mockResolvedValueOnce({ items: [{ ...task, id: "new", name: "newest" }], next_cursor: null });
  render(<TaskBrowser cluster="local" busy={false} onAction={vi.fn()} />);
  fireEvent.change(screen.getByLabelText("任务名称"), { target: { value: "new" } });
  fireEvent.click(screen.getByRole("button", { name: "筛选" }));
  await waitFor(() => expect(readTasks).toHaveBeenCalledTimes(2));
  await screen.findByText("newest");
  resolveFirst({ items: [{ ...task, id: "old", name: "stale" }], next_cursor: null });
  await waitFor(() => expect(screen.queryByText("stale")).toBeNull());
  expect(screen.getByText("newest")).toBeTruthy();
});
