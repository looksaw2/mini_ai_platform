import { expect, test } from "@playwright/test";
import type { Overview } from "../../src/api-types";

const api = process.env.E2E_API_BASE_URL;
if (!api) throw new Error("Set E2E_API_BASE_URL for the current test fixture");

test("browser drives the scheduler and checks each visible transition against the API", async ({ page, request }) => {
  async function snapshot(): Promise<Overview> {
    const response = await request.get(`${new URL(api!).origin}/api/v1/overview`);
    expect(response.ok()).toBeTruthy();
    return response.json();
  }

  function row(name: string) {
    return page.getByRole("row").filter({ has: page.getByRole("rowheader", { name, exact: true }) });
  }

  async function submit(name: string, count: number) {
    await page.getByLabel("任务名称").fill(name);
    await page.getByLabel("GPU 卡数").fill(String(count));
    const response = page.waitForResponse((res) => res.url().endsWith("/api/v1/clusters/simulation/tasks") && res.request().method() === "POST");
    await page.getByRole("button", { name: "提交任务" }).click();
    expect((await response).status()).toBe(201);
  }

  await page.goto("/");
  await expect(page.getByText("暂无任务")).toBeVisible();
  expect((await snapshot()).tasks).toEqual([]);

  await test.step("本地非法输入、满载和等待", async () => {
    const writes: string[] = [];
    page.on("request", (req) => { if (req.method() === "POST") writes.push(req.url()); });
    await page.getByRole("button", { name: "提交任务" }).click();
    await expect(page.getByRole("alert")).toContainText("任务名称");
    expect(writes).toEqual([]);
    expect((await snapshot()).tasks).toEqual([]);

    await submit("训练甲", 4);
    await expect(row("训练甲")).toContainText("node-a");
    await submit("训练乙", 2);
    await expect(row("训练乙")).toContainText("node-b");
    await submit("候补丙", 1);
    await expect(row("候补丙")).toContainText("等待中");
    await expect(row("候补丙")).toContainText("未分配");
    await expect(page.getByRole("status")).toContainText("已受理");
    const observed = await snapshot();
    expect(observed.nodes.map((node) => node.allocated)).toEqual([4, 2]);
    expect(observed.tasks.map((task) => task.status)).toEqual(["RUNNING", "RUNNING", "QUEUED"]);
  });

  await test.step("完成触发补位，取消释放占用", async () => {
    await page.getByRole("button", { name: "完成 训练甲" }).click();
    await expect(row("训练甲")).toContainText("已完成");
    await expect(row("候补丙")).toContainText("运行中");
    await expect(row("候补丙")).toContainText("node-a");
    await page.getByRole("button", { name: "取消 训练乙" }).click();
    await expect(row("训练乙")).toContainText("已取消");
    expect((await snapshot()).nodes.map((node) => [node.allocated, node.free])).toEqual([[1, 3], [0, 2]]);
    await expect(page.getByRole("meter", { name: "node-a GPU 占用" })).toHaveAttribute("value", "1");
    await expect(page.getByRole("meter", { name: "node-b GPU 占用" })).toHaveAttribute("value", "0");
  });

  await test.step("独立会话先结束，陈旧页面收到 409 并刷新", async () => {
    const task = (await snapshot()).tasks.find(({ name }) => name === "候补丙")!;
    const external = await request.post(`${new URL(api!).origin}/api/v1/tasks/${task.id}/complete`);
    expect(external.status()).toBe(200);
    await expect(row("候补丙")).toContainText("运行中");
    const conflict = page.waitForResponse((res) => res.url().endsWith(`/tasks/${task.id}/cancel`));
    await page.getByRole("button", { name: "取消 候补丙" }).click();
    expect((await conflict).status()).toBe(409);
    await expect(page.getByRole("alert")).toContainText("已完成");
    await expect(row("候补丙")).toContainText("已完成");
    await expect(page.getByRole("button", { name: "取消 候补丙" })).toHaveCount(0);
    expect((await snapshot()).nodes.map((node) => node.allocated)).toEqual([0, 0]);
  });
});
