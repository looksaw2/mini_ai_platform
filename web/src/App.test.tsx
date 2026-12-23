// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import App from "./App";
import type { Overview, TaskPage, TaskView } from "./api-types";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const original: TaskView = { id: "1", name: "训练甲", gpu_count: 4, status: "RUNNING", current_node: "node-a" };
const simulation = { id: "simulation", label: "模拟集群", kind: "simulation", provider: null, region: null };
const completed = { ...original, status: "COMPLETED", current_node: null } as const;

function overview(...tasks: TaskView[]): Overview {
  return {
    tasks,
    nodes: [{ name: "node-a", total: 4, allocated: tasks.some((task) => task.status === "RUNNING") ? 4 : 0, free: tasks.some((task) => task.status === "RUNNING") ? 0 : 4 }],
  };
}

function page(...items: TaskView[]): TaskPage { return { items, next_cursor: null }; }

it("refreshes after a real conflict response and removes stale action buttons", async () => {
  let overviewReads = 0;
  let taskReads = 0;
  const fetch = vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
    const path = String(input);
    if (path === "/api/v1/auth/session") return Promise.resolve(Response.json({ enabled: false, user: null }));
    if (path === "/api/v1/clusters") return Promise.resolve(Response.json([simulation]));
    if (path.endsWith("/overview")) return Promise.resolve(Response.json(overviewReads++ === 0 ? overview(original) : overview(completed)));
    if (path.includes("/tasks?") && init?.method !== "POST") return Promise.resolve(Response.json(taskReads++ === 0 ? page(original) : page(completed)));
    if (path.endsWith("/tasks/1/cancel")) return Promise.resolve(Response.json({ error: {
      code: "TASK_STATE_CONFLICT", message: "状态已变化", task: completed,
    } }, { status: 409 }));
    return Promise.reject(new Error(`Unexpected request: ${path}`));
  });
  vi.stubGlobal("fetch", fetch);
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "取消 训练甲" }));
  expect((await screen.findByRole("alert")).textContent).toContain("已完成");
  expect(await screen.findAllByText("已完成")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "取消 训练甲" })).toBeNull();
  expect(fetch.mock.calls.map(([path]) => String(path))).toContain("/api/v1/clusters/simulation/tasks?sort=created_at&order=desc&limit=25");
  expect(fetch.mock.calls.some(([path]) => String(path).endsWith("/tasks/1/cancel"))).toBe(true);
});

it("keeps the last snapshot after a failed refresh then clears the notice", async () => {
  let overviewReads = 0;
  let taskReads = 0;
  const fetch = vi.fn((input: RequestInfo | URL) => {
    const path = String(input);
    if (path === "/api/v1/auth/session") return Promise.resolve(Response.json({ enabled: false, user: null }));
    if (path === "/api/v1/clusters") return Promise.resolve(Response.json([simulation]));
    if (path.endsWith("/overview")) {
      if (overviewReads++ === 1) return Promise.reject(new Error("offline"));
      return Promise.resolve(Response.json(overview(overviewReads === 1 ? original : completed)));
    }
    if (path.includes("/tasks?")) return Promise.resolve(Response.json(taskReads++ === 0 ? page(original) : page(completed)));
    return Promise.reject(new Error(`Unexpected request: ${path}`));
  });
  vi.stubGlobal("fetch", fetch);
  render(<App />);
  await screen.findByText("训练甲");
  fireEvent.click(screen.getByRole("button", { name: "刷新状态" }));
  expect((await screen.findByRole("alert")).textContent).toContain("未刷新");
  expect((await screen.findAllByText("运行中")).length).toBeGreaterThan(0);
  fireEvent.click(screen.getByRole("button", { name: "刷新状态" }));
  await screen.findAllByText("已完成");
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
});

it("does not resend a failed write or refresh automatically", async () => {
  const fetch = vi.fn((input: RequestInfo | URL) => {
    const path = String(input);
    if (path === "/api/v1/auth/session") return Promise.resolve(Response.json({ enabled: false, user: null }));
    if (path === "/api/v1/clusters") return Promise.resolve(Response.json([simulation]));
    if (path.endsWith("/overview")) return Promise.resolve(Response.json(overview(original)));
    if (path.includes("/tasks?")) return Promise.resolve(Response.json(page(original)));
    if (path.endsWith("/tasks/1/complete")) return Promise.reject(new Error("connection dropped"));
    return Promise.reject(new Error(`Unexpected request: ${path}`));
  });
  vi.stubGlobal("fetch", fetch);
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "完成 训练甲" }));
  expect((await screen.findByRole("alert")).textContent).toContain("手动刷新");
  expect(fetch).toHaveBeenCalledTimes(5);
});

it("selects configured clusters from the sidebar and isolates displayed snapshots", async () => {
  const configured = [
    { ...simulation, id: "local-lab", label: "实验室模拟" },
    { id: "eks-prod", label: "训练 EKS", kind: "kubernetes", provider: "aws", region: "us-east-1" },
  ];
  const fetch = vi.fn((input: RequestInfo | URL) => {
    const path = String(input);
    if (path === "/api/v1/auth/session") {
      return Promise.resolve(Response.json({ enabled: true, user: { username: "tester", admin: true } }));
    }
    if (path === "/api/v1/clusters") return Promise.resolve(Response.json(configured));
    if (path === "/api/v1/clusters/local-lab/overview") return Promise.resolve(Response.json(overview(original)));
    if (path.startsWith("/api/v1/clusters/local-lab/tasks?")) return Promise.resolve(Response.json(page(original)));
    if (path === "/api/v1/clusters/eks-prod/resources") return Promise.resolve(Response.json([]));
    if (path === "/api/v1/clusters/eks-prod/overview") {
      return Promise.resolve(Response.json({ nodes: [{ name: "eks-worker", total: 8 }], tasks: [] }));
    }
    if (path.startsWith("/api/v1/clusters/eks-prod/tasks?")) return Promise.resolve(Response.json(page()));
    return Promise.reject(new Error(`Unexpected request: ${path}`));
  });
  vi.stubGlobal("fetch", fetch);
  render(<App />);
  await screen.findByText("训练甲");
  fireEvent.change(screen.getByRole("combobox", { name: "集群" }), { target: { value: "eks-prod" } });
  expect(await screen.findByRole("heading", { name: "eks-worker" })).toBeTruthy();
  expect(screen.queryByText("训练甲")).toBeNull();
  expect(screen.queryByText("管理模拟节点")).toBeNull();
  expect(screen.getByText("AWS / us-east-1")).toBeTruthy();
  expect(fetch.mock.calls.map(([path]) => path)).toEqual([
    "/api/v1/auth/session", "/api/v1/clusters",
    "/api/v1/clusters/local-lab/tasks?sort=created_at&order=desc&limit=25",
    "/api/v1/clusters/local-lab/overview",
    "/api/v1/clusters/eks-prod/resources",
    "/api/v1/clusters/eks-prod/tasks?sort=created_at&order=desc&limit=25",
    "/api/v1/clusters/eks-prod/overview",
  ]);
});

it("shows GPU location markers and a position on the homepage globe", async () => {
  const located = {
    tasks: [],
    nodes: [{ name: "worker-london", total: 4, allocated: 0, free: 4,
      location: { label: "London", region: "eu-west", zone: "eu-west-2a", latitude: 51.5, longitude: -0.12 } }],
  };
  const fetch = vi.fn((input: RequestInfo | URL) => {
    const path = String(input);
    if (path === "/api/v1/auth/session") return Promise.resolve(Response.json({ enabled: false, user: null }));
    if (path === "/api/v1/clusters") return Promise.resolve(Response.json([simulation]));
    if (path.endsWith("/overview")) return Promise.resolve(Response.json(located));
    if (path.includes("/tasks?")) return Promise.resolve(Response.json(page()));
    return Promise.reject(new Error(`Unexpected request: ${path}`));
  });
  vi.stubGlobal("fetch", fetch);
  render(<App />);
  expect(await screen.findByRole("heading", { name: "GPU 节点分布" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "worker-london，London，4 张 GPU" })).toBeTruthy();
});
