// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { NodeView } from "../api-types";
import { NodeEditor } from "./NodeEditor";

const api = vi.hoisted(() => ({
  changeNode: vi.fn().mockResolvedValue(undefined),
  changeNodeYaml: vi.fn().mockResolvedValue(undefined),
  setSimulatedNodeAvailability: vi.fn().mockResolvedValue(undefined),
}));

vi.mock("../api", () => api);
afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

const node: NodeView = { name: "node-a", total: 4, available: true };

it("lets an admin simulate a node outage and refresh the inventory", async () => {
  const refresh = vi.fn().mockResolvedValue(undefined);
  render(<NodeEditor cluster="simulation" nodes={[node]} onChanged={refresh} />);
  fireEvent.click(screen.getByRole("button", { name: "管理模拟节点" }));
  fireEvent.change(screen.getByLabelText("操作对象"), { target: { value: "node-a" } });
  fireEvent.click(screen.getByRole("button", { name: "模拟节点故障" }));
  await waitFor(() => expect(api.setSimulatedNodeAvailability).toHaveBeenCalledWith("simulation", "node-a", false));
  await waitFor(() => expect(refresh).toHaveBeenCalledOnce());
  expect(screen.getByText("节点已下线，运行任务已按重试策略处理。")).toBeTruthy();
});

it("offers restore for an unavailable simulated node", async () => {
  const refresh = vi.fn().mockResolvedValue(undefined);
  render(<NodeEditor cluster="simulation" nodes={[{ ...node, available: false }]} onChanged={refresh} />);
  fireEvent.click(screen.getByRole("button", { name: "管理模拟节点" }));
  fireEvent.change(screen.getByLabelText("操作对象"), { target: { value: "node-a" } });
  fireEvent.click(screen.getByRole("button", { name: "恢复节点" }));
  await waitFor(() => expect(api.setSimulatedNodeAvailability).toHaveBeenCalledWith("simulation", "node-a", true));
  await waitFor(() => expect(refresh).toHaveBeenCalledOnce());
});
