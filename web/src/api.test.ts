import { afterEach, expect, it, vi } from "vitest";
import { readTaskDetail, readTasks } from "./api";
import type { TaskDetail, TaskPage } from "./api-types";

afterEach(() => vi.unstubAllGlobals());

it("reads a filtered task page from the selected cluster endpoint", async () => {
  const page: TaskPage = { items: [], next_cursor: "next-page" };
  const fetch = vi.fn().mockResolvedValue(Response.json(page));
  vi.stubGlobal("fetch", fetch);

  await expect(readTasks("local-lab", {
    status: "QUEUED",
    name: "gpu job",
    node_id: "node-a",
    resource_name: "nvidia.com/gpu",
    model: "A100",
    created_after: "2026-12-20T00:00:00Z",
    created_before: "2026-12-22T00:00:00Z",
    sort: "name",
    order: "asc",
    limit: 2,
    cursor: "opaque cursor",
  })).resolves.toEqual(page);

  const [path, options] = fetch.mock.calls[0] as [string, RequestInit];
  const url = new URL(path, "http://localhost");
  expect(url.pathname).toBe("/api/v1/clusters/local-lab/tasks");
  expect(url.searchParams.get("status")).toBe("QUEUED");
  expect(url.searchParams.get("name")).toBe("gpu job");
  expect(url.searchParams.get("node_id")).toBe("node-a");
  expect(url.searchParams.get("resource_name")).toBe("nvidia.com/gpu");
  expect(url.searchParams.get("model")).toBe("A100");
  expect(url.searchParams.get("created_after")).toBe("2026-12-20T00:00:00Z");
  expect(url.searchParams.get("created_before")).toBe("2026-12-22T00:00:00Z");
  expect(url.searchParams.get("sort")).toBe("name");
  expect(url.searchParams.get("order")).toBe("asc");
  expect(url.searchParams.get("limit")).toBe("2");
  expect(url.searchParams.get("cursor")).toBe("opaque cursor");
  expect(options).toEqual({ cache: "no-store" });
});

it("reads task details with an encoded id", async () => {
  const detail: TaskDetail = {
    task: { id: "job/a", name: "detail", gpu_count: 1, status: "RUNNING", current_node: "node-a" },
    allocation: { node_id: "node-a", resource_name: "nvidia.com/gpu", model: "A100", gpu_indices: [0] },
    attempts: [],
    transitions: [],
  };
  const fetch = vi.fn().mockResolvedValue(Response.json(detail));
  vi.stubGlobal("fetch", fetch);

  await expect(readTaskDetail("local-lab", "job/a")).resolves.toEqual(detail);
  expect(fetch.mock.calls[0][0]).toBe("/api/v1/clusters/local-lab/tasks/job%2Fa");
});
