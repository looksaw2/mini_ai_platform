import { expect, test } from "@playwright/test";

test("first fit, strict FIFO and external completion are visible without clicking refresh", async ({ page, request }) => {
  const api = process.env.E2E_API_BASE_URL;
  if (!api) throw new Error("Missing API fixture");
  const row = (name: string) => page.getByRole("row").filter({ has: page.getByRole("rowheader", { name, exact: true }) });
  await page.goto("/");
  await page.getByLabel("任务名称").fill("首个任务");
  await page.getByLabel("GPU 卡数").fill("2");
  const created = page.waitForResponse(res => res.url().endsWith("/tasks") && res.request().method() === "POST");
  await page.getByRole("button", { name: "提交任务" }).click();
  const { task } = await (await created).json();
  await expect(row("首个任务")).toContainText("node-a");

  // A different client queues both requests even though node-b can fit the smaller one.
  for (const [name, gpu_count] of [["等待四卡", 4], ["等待一卡", 1]]) {
    const response = await request.post(`${api}/tasks`, { data: { name, gpu_count } });
    expect(response.status()).toBe(201);
    expect((await response.json()).task.status).toBe("QUEUED");
  }
  await expect(row("等待四卡")).toContainText("等待中");
  await expect(row("等待一卡")).toContainText("等待中");
  const completed = await request.post(`${api}/tasks/${task.id}/complete`);
  expect(completed.status()).toBe(200);
  await expect(row("首个任务")).toContainText("已完成");
  await expect(row("等待四卡")).toContainText("node-a");
  await expect(row("等待一卡")).toContainText("node-b");
  await expect(page.getByRole("meter", { name: "node-a GPU 占用" })).toHaveAttribute("value", "4");
  await expect(page.getByRole("meter", { name: "node-b GPU 占用" })).toHaveAttribute("value", "1");

  await page.getByRole("tab", { name: "YAML" }).click();
  for (const kind of ["Job", "Deployment"]) {
    await page.getByRole("button", { name: `${kind} 示例` }).click();
    await expect(page.getByRole("textbox", { name: "Kubernetes YAML" })).toHaveValue(/vendor\.test\/accel: 1/);
  }
  await page.getByRole("button", { name: "提交 YAML" }).click();
  await expect(row("model-server")).toContainText("node-b");
  await expect(page.getByRole("meter", { name: "node-b GPU 占用" })).toHaveAttribute("value", "2");
});
