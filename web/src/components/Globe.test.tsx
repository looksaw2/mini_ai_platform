// @vitest-environment jsdom

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { Globe } from "./Globe";

afterEach(cleanup);

it("places GPU nodes with coordinates on the globe and labels each marker", () => {
  render(<Globe nodes={[
    { name: "node-a", total: 4, location: { label: "Seattle", region: "us-west", zone: null, latitude: 47.61, longitude: -122.33 } },
    { name: "node-b", total: 2, location: { label: "Singapore", region: "ap-southeast", zone: null, latitude: 1.35, longitude: 103.82 } },
  ]} />);

  expect(screen.getByRole("heading", { name: "GPU 节点分布" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "node-a，Seattle，4 张 GPU" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "node-b，Singapore，2 张 GPU" })).toBeTruthy();
});

it("reports nodes without coordinates beside the globe without inventing a map position", () => {
  render(<Globe nodes={[
    { name: "worker-unmapped", total: 1, location: { label: "待配置地点", region: null, zone: null, latitude: null, longitude: null } },
  ]} />);

  expect(screen.getByText("worker-unmapped")).toBeTruthy();
  expect(screen.getByText("待配置地点")).toBeTruthy();
  expect(document.querySelectorAll("[data-gpu-marker]")).toHaveLength(0);
});
