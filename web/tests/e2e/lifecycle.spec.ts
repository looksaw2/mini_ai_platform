import { expect, test } from "@playwright/test";
import type { Overview } from "../../src/api-types";
import { simulationApi } from "./simulation";

test("browser drives the scheduler and checks each visible transition against the API", async ({ page, request }) => {
  async function snapshot(): Promise<Overview> {
    const response = await request.get(`${simulationApi}/overview`);
    expect(response.ok()).toBeTruthy();
    return response.json();
  }

  function row(name: string) {
    return page.getByRole("row").filter({ has: page.getByRole("rowheader", { name, exact: false }) });
  }

  async function submit(name: string, count: number) {
    const form = page.getByRole("region", { name: "新建任务" });
    await form.getByLabel("任务名称").fill(name);
    await form.getByLabel("GPU 卡数").fill(String(count));
    const response = page.waitForResponse((res) => new URL(res.url()).pathname === `${new URL(simulationApi).pathname}/tasks` && res.request().method() === "POST");
    await page.getByRole("button", { name: "提交任务" }).click();
    expect((await response).status()).toBe(201);
  }

  await page.goto("/");
  await expect(page.getByText("暂无任务")).toBeVisible();
  expect((await snapshot()).tasks).toEqual([]);

  await test.step("本地非法输入、满载和等待", async () => {
    const form = page.getByRole("region", { name: "新建任务" });
    const writes: string[] = [];
    page.on("request", (req) => { if (req.method() === "POST") writes.push(req.url()); });
    await page.getByRole("button", { name: "提交任务" }).click();
    await expect(page.getByRole("alert")).toContainText("任务名称");
    await form.getByLabel("任务名称").fill("非法申请");
    for (const value of ["0", "-1", "1.5"]) {
      await form.getByLabel("GPU 卡数").fill(value);
      await page.getByRole("button", { name: "提交任务" }).click();
      await expect(page.getByRole("alert")).toContainText("正整数");
    }
    expect(writes).toEqual([]);
    await form.getByLabel("GPU 卡数").fill("5");
    const rejected = page.waitForResponse(res => res.url().endsWith("/tasks") && res.request().method() === "POST");
    await page.getByRole("button", { name: "提交任务" }).click();
    expect((await rejected).status()).toBe(422);
    await expect(page.getByRole("alert")).toContainText("超过单节点容量");
    for (const action of ["complete", "cancel"]) {
      const missing = await request.post(`${simulationApi}/tasks/${crypto.randomUUID()}/${action}`);
      expect(missing.status()).toBe(404);
      expect((await missing.json()).error.code).toBe("TASK_NOT_FOUND");
    }
    expect((await snapshot()).tasks).toEqual([]);

    await submit("训练甲", 4);
    await expect(row("训练甲")).toContainText("node-a");
    await submit("训练乙", 2);
    await expect(row("训练乙")).toContainText("node-b");
    await submit("候补丙", 1);
    await expect(row("候补丙")).toContainText("等待中");
    await expect(row("候补丙")).toContainText("未分配");
    await expect(page.getByRole("region", { name: "新建任务" }).getByRole("status")).toContainText("已受理");
    const observed = await snapshot();
    expect(observed.nodes.map((node) => node.allocated)).toEqual([4, 2]);
    expect(observed.tasks.map((task) => task.status)).toEqual(["RUNNING", "RUNNING", "QUEUED"]);
  });

  await test.step("完成触发补位，取消释放占用，陈旧标签页重复操作不影响补位任务", async () => {
    const staleTab = await page.context().newPage();
    await staleTab.goto("/");
    await expect(staleTab.getByRole("button", { name: "完成 训练甲" })).toBeVisible();
    await page.getByRole("button", { name: "完成 训练甲" }).click();
    await expect(row("训练甲")).toContainText("已完成");
    await expect(row("候补丙")).toContainText("运行中");
    await expect(row("候补丙")).toContainText("node-a");
    async function repeat(label: string, action: string) {
      const before = await snapshot();
      const response = staleTab.waitForResponse(res => res.url().endsWith("/" + action));
      await staleTab.getByRole("button", { name: label }).click();
      const result = await response;
      expect(result.status()).toBe(200);
      expect((await result.json()).outcome).toBe("already_applied");
      await expect(staleTab.getByRole("region", { name: "任务列表" }).getByRole("status").filter({ hasText: "此操作已执行" })).toBeVisible();
      expect(await snapshot()).toEqual(before);
    }
    await repeat("完成 训练甲", "complete");
    await expect(staleTab.getByRole("button", { name: "完成 候补丙" })).toBeVisible();
    await page.getByRole("button", { name: "取消 训练乙" }).click();
    await expect(row("训练乙")).toContainText("已取消");
    await repeat("取消 训练乙", "cancel");
    await staleTab.close();
    expect((await snapshot()).nodes.map((node) => [node.allocated, node.free])).toEqual([[1, 3], [0, 2]]);
    await expect(page.getByRole("meter", { name: "node-a GPU 占用" })).toHaveAttribute("value", "1");
    await expect(page.getByRole("meter", { name: "node-b GPU 占用" })).toHaveAttribute("value", "0");
  });

  await test.step("独立会话先结束，陈旧页面收到 409 并刷新", async () => {
    const task = (await snapshot()).tasks.find(({ name }) => name === "候补丙")!;
    const external = await request.post(`${simulationApi}/tasks/${task.id}/complete`);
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

test("task browser filters, sorts, paginates and opens persisted task history", async ({ page, request }) => {
  const prefix = `m17-query-${crypto.randomUUID().slice(0, 8)}`;
  const created: { id: string; name: string }[] = [];
  try {
    for (let index = 0; index < 27; index++) {
      const name = `${prefix}-${String(index).padStart(2, "0")}`;
      const response = await request.post(`${simulationApi}/tasks`, {
        data: { name, gpu_count: 1, priority: index },
      });
      const body = await response.json();
      expect(response.status(), JSON.stringify(body)).toBe(201);
      created.push({ id: body.task.id, name });
    }

    await page.goto("/");
    const filters = page.getByRole("form", { name: "任务筛选" });
    await filters.getByLabel("任务名称", { exact: true }).fill(prefix);
    await page.getByRole("button", { name: "筛选" }).click();
    await expect(page.getByRole("rowheader", { name: created[26].name, exact: false })).toBeVisible();

    await page.getByRole("button", { name: "按任务名称排序" }).click();
    await expect(page.getByRole("rowheader", { name: created[0].name, exact: false })).toBeVisible();
    await expect(page.getByRole("rowheader", { name: created[26].name, exact: false })).toHaveCount(0);
    await page.getByRole("button", { name: "下一页" }).click();
    await expect(page.getByRole("rowheader", { name: created[25].name, exact: false })).toBeVisible();
    await expect(page.getByRole("rowheader", { name: created[26].name, exact: false })).toBeVisible();

    await page.getByRole("button", { name: "查看任务详情" }).first().click();
    const detail = page.getByRole("dialog", { name: "任务详情" });
    await expect(detail.getByRole("heading", { name: created[25].name, exact: true })).toBeVisible();
    await expect(detail.getByText("状态变更（", { exact: false })).toBeVisible();
    await page.getByRole("button", { name: "关闭" }).click();

    await filters.getByLabel("任务状态").selectOption("RUNNING");
    await page.getByRole("button", { name: "筛选" }).click();
    await expect(page.getByRole("row").filter({ hasText: "运行中" })).toHaveCount(6);
  } finally {
    await Promise.all(created.map(({ id }) => request.post(`${simulationApi}/tasks/${id}/cancel`)));
  }
});
