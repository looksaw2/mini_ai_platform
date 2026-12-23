import { expect, test } from "@playwright/test";
import { simulationApi } from "./simulation";
import { uploadWorkload } from "./upload";

test("YAML upload works while the globe module is still loading", async ({ page }) => {
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const globe = /\/Globe(?:-[^/]+)?\.(?:tsx|js)(?:\?.*)?$/;
  await page.route(globe, async route => {
    await gate;
    await route.continue();
  });
  try {
    const loading = page.waitForRequest(globe);
    await page.goto("/", { waitUntil: "domcontentloaded" });
    await loading;
    await page.getByRole("tab", { name: "YAML" }).click();
    await page.getByRole("button", { name: "Deployment 示例" }).click();
    const yaml = await page.getByRole("textbox", { name: "Kubernetes YAML" }).inputValue();
    await uploadWorkload(page, "model-deployment.yaml", yaml.replace("model-server", "slow-load"));
  } finally {
    release();
    await page.unrouteAll({ behavior: "wait" });
  }
});

test("first fit, strict FIFO and external completion are visible without clicking refresh", async ({ page, request }) => {
  const row = (name: string) => page.getByRole("row").filter({ has: page.getByRole("rowheader", { name }) });
  await page.goto("/");
  const submit = page.getByRole("region", { name: "新建任务" });
  await submit.getByLabel("任务名称").fill("首个任务");
  await submit.getByLabel("GPU 卡数").fill("2");
  const created = page.waitForResponse(res => res.url().endsWith("/tasks") && res.request().method() === "POST");
  await page.getByRole("button", { name: "提交任务" }).click();
  const { task } = await (await created).json();
  await expect(row("首个任务")).toContainText("node-a");

  // A different client queues both requests even though node-b can fit the smaller one.
  for (const [name, gpu_count] of [["等待四卡", 4], ["等待一卡", 1]]) {
    const response = await request.post(`${simulationApi}/tasks`, { data: { name, gpu_count } });
    expect(response.status()).toBe(201);
    expect((await response.json()).task.status).toBe("QUEUED");
  }
  await expect(row("等待四卡")).toContainText("等待中");
  await expect(row("等待一卡")).toContainText("等待中");
  const completed = await request.post(`${simulationApi}/tasks/${task.id}/complete`);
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
