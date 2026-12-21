import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { expect, test, type Page } from "@playwright/test";

function required(name: string) {
  const value = process.env[name];
  if (!value) throw new Error(`Missing ${name}`);
  return value;
}

const origin = new URL(required("E2E_WEB_BASE_URL")).origin;

async function openIdentityProvider(page: Page) {
  await page.goto("/");
  await page.getByRole("link", { name: "登录或注册" }).click();
  await expect(page.locator("#username")).toBeVisible();
}

async function signIn(page: Page, username: string, password: string) {
  await openIdentityProvider(page);
  await page.locator("#username").fill(username);
  await page.locator("#password").fill(password);
  await page.locator("#kc-login").click();
  await expect(page.getByRole("button", { name: "退出登录" })).toBeVisible();
}

async function register(page: Page) {
  await openIdentityProvider(page);
  await page.locator("#kc-registration a").click();
  const username = `console-${randomUUID().slice(0, 8)}`;
  const password = `Test-${randomUUID()}`;
  await page.locator("#firstName").fill("Console");
  await page.locator("#lastName").fill("Test");
  await page.locator("#email").fill(`${username}@example.test`);
  await page.locator("#username").fill(username);
  await page.locator("#password").fill(password);
  await page.locator("#password-confirm").fill(password);
  await page.locator('form input[type="submit"], form button[type="submit"]').click();
  await expect(page.getByRole("button", { name: "退出登录" })).toBeVisible();
  return username;
}

test("Keycloak registration creates an ordinary account and the server rejects node edits", async ({ page }) => {
  expect((await page.request.get("/api/v1/overview")).status()).toBe(401);
  const username = await register(page);
  await expect(page.getByText(username, { exact: true })).toBeVisible();
  await expect(page.getByText("管理模拟节点")).toHaveCount(0);
  const edit = await page.request.put("/api/v1/nodes/ordinary-user", {
    headers: { origin }, data: { capacity: 8 },
  });
  expect(edit.status()).toBe(403);
  await page.getByRole("button", { name: "退出登录" }).click();
  await expect(page.getByRole("link", { name: "登录或注册" })).toBeVisible();
  expect((await page.request.get("/api/v1/overview")).status()).toBe(401);
});

test("administrator can add, resize and remove a simulated node", async ({ page }) => {
  await signIn(page, required("E2E_ADMIN_USERNAME"), required("E2E_ADMIN_PASSWORD"));
  const session = await page.request.get("/api/v1/auth/session").then((response) => response.json());
  expect(session.user?.admin).toBe(true);
  const name = `e2e-node-${randomUUID().slice(0, 8)}`;
  const nodeYaml = (capacity: number) => `apiVersion: mini-ai-platform/v1
kind: SimulatedNode
metadata:
  name: ${name}
spec:
  gpuCapacity: ${capacity}
  location:
    label: London
    latitude: 51.5
    longitude: -0.12
`;
  const crossOrigin = await page.request.put(`/api/v1/nodes/${name}`, {
    headers: { origin: "https://other.example.test" }, data: { capacity: 8 },
  });
  expect(crossOrigin.status()).toBe(403);
  await page.getByText("管理模拟节点").click();
  await page.getByRole("textbox", { name: "模拟节点 YAML" }).fill(nodeYaml(8));
  await page.getByRole("button", { name: "新增节点" }).click();
  const heading = page.getByRole("heading", { name });
  await expect(heading).toBeVisible();
  await expect(page.getByRole("button", { name: `${name}，London，8 张 GPU` })).toBeVisible();

  await page.getByLabel("操作对象").selectOption(name);
  await page.getByRole("textbox", { name: "模拟节点 YAML" }).fill(nodeYaml(6));
  await page.getByRole("button", { name: "保存 YAML" }).click();
  await expect(heading.locator("..")).toContainText("6 GPU");
  await page.getByRole("button", { name: "移除节点" }).click();
  await expect(heading).toHaveCount(0);
});

test("simulated cluster uploads Deployment YAML, allocates GPUs and replays once", async ({ page }) => {
  const cluster = "simulation";
  await signIn(page, required("E2E_ADMIN_USERNAME"), required("E2E_ADMIN_PASSWORD"));
  await page.getByRole("combobox", { name: "集群", exact: true }).selectOption(cluster);
  const yaml = `apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: mock-deployment\nspec:\n  replicas: 2\n  template:\n    spec:\n      containers:\n        - name: server\n          image: ${required("CI_JOB_IMAGE")}\n          resources:\n            limits:\n              ${required("E2E_GPU_RESOURCE")}: 1\n`;
  await page.getByRole("tab", { name: "YAML" }).click();
  await page.getByLabel("选择 YAML 文件").setInputFiles({
    name: "mock-deployment.yml", mimeType: "application/yaml", buffer: Buffer.from(yaml, "utf8"),
  });
  await expect(page.getByText("已载入：mock-deployment.yml")).toBeVisible();
  const submitted = page.waitForResponse(response =>
    response.url().endsWith(`/api/v1/clusters/${cluster}/tasks`) && response.request().method() === "POST");
  await page.getByRole("button", { name: "提交 YAML" }).click();
  const response = await submitted;
  expect(response.status()).toBe(201);
  const { task } = await response.json();
  expect(task.name).toBe("mock-deployment");
  expect(task.gpu_count).toBe(2);
  expect(task.status).toBe("RUNNING");
  expect(task.current_node).toBe("node-b");

  const replay = await page.request.post(`/api/v1/clusters/${cluster}/tasks`, {
    headers: { origin, "idempotency-key": response.request().headers()["idempotency-key"] },
    data: response.request().postDataJSON(),
  });
  expect(replay.status()).toBe(200);
  expect((await replay.json()).task.id).toBe(task.id);
  const snapshot = await page.request.get(`/api/v1/clusters/${cluster}/overview`);
  expect((await snapshot.json()).tasks.filter((entry: { id: string }) => entry.id === task.id)).toHaveLength(1);

  const row = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name: "mock-deployment" }) });
  await page.getByRole("button", { name: "取消 mock-deployment" }).click();
  await expect(row).toContainText("已取消");
});

test("configured kind cluster creates one Kubernetes Job on replay and cancels it", async ({ page, browser }) => {
  test.setTimeout(90_000);
  const kubectl = (...args: string[]) => execFileSync(required("E2E_KUBECTL"), [
    "--kubeconfig", required("E2E_KUBECONFIG"), "-n", required("E2E_JOB_NAMESPACE"), ...args,
  ], { encoding: "utf8" });
  const cluster = required("E2E_JOB_CLUSTER");
  await signIn(page, required("E2E_ADMIN_USERNAME"), required("E2E_ADMIN_PASSWORD"));
  await page.getByRole("combobox", { name: "集群", exact: true }).selectOption(cluster);
  const locations = page.getByRole("group", { name: "GPU 节点地球分布，可拖动旋转" });
  await expect(locations.getByRole("button", { name: /Seattle，4 张 GPU/ })).toBeVisible();
  await expect(locations.getByRole("button", { name: /Singapore，2 张 GPU/ })).toBeVisible();
  await expect(page.getByText("管理模拟节点")).toHaveCount(0);
  const route = `/api/v1/clusters/${cluster}/tasks`;
  const name = `kind-${randomUUID().slice(0, 8)}`;
  await page.getByLabel("任务名称").fill(name);
  await page.getByLabel("GPU 卡数").fill("2");
  const submitted = page.waitForResponse(response =>
    response.url().endsWith(route) && response.request().method() === "POST");
  await page.getByRole("button", { name: "提交任务" }).click();
  const response = await submitted;
  expect(response.status()).toBe(201);
  const { task } = await response.json();
  const jobName = `mini-ai-${task.id.replaceAll("-", "")}`;
  const podSelector = `batch.kubernetes.io/job-name=${jobName}`;
  const job = JSON.parse(kubectl("get", "job", jobName, "-o", "json"));
  const resource = required("E2E_GPU_RESOURCE");
  if (process.env.E2E_SCHEDULER_NAME) expect(job.spec.template.spec.schedulerName).toBe(process.env.E2E_SCHEDULER_NAME);
  expect(job.spec.backoffLimit).toBe(Number(process.env.E2E_JOB_BACKOFF_LIMIT ?? "0"));
  expect(job.spec.template.spec.containers[0].resources).toEqual({
    limits: { [resource]: "2" }, requests: { [resource]: "2" },
  });
  try {
    const replay = await page.request.post(route, {
      headers: { origin }, data: response.request().postDataJSON(),
    });
    expect(replay.status()).toBe(200);
    expect((await replay.json()).task.id).toBe(task.id);
    const jobs = JSON.parse(kubectl("get", "jobs", "-l", `mini-ai-platform-task=${task.id}`, "-o", "json"));
    expect(jobs.items).toHaveLength(1);
    const conflicting = await page.request.post(route, {
      headers: { origin }, data: { ...response.request().postDataJSON(), gpu_count: 1 },
    });
    expect(conflicting.status()).toBe(409);

    const other = await browser.newContext({ baseURL: origin });
    try {
      const stranger = await other.newPage();
      await register(stranger);
      const rejected = await stranger.request.post(`${route}/${task.id}/cancel`, { headers: { origin } });
      expect(rejected.status()).toBe(404);
      expect(kubectl("get", "job", jobName, "-o", "name")).toContain(jobName);
    } finally {
      await other.close();
    }

    await expect.poll(() => {
      const pods = JSON.parse(kubectl("get", "pods", "-l", podSelector, "-o", "json"));
      return pods.items.some((pod: { status: { phase: string } }) => pod.status.phase === "Running");
    }, { timeout: 20_000 }).toBe(true);
    await expect.poll(async () => {
      const snapshot = await page.request.get(`/api/v1/clusters/${cluster}/overview`);
      const body = await snapshot.json();
      return body.tasks?.find((entry: { id: string }) => entry.id === task.id)?.status;
    }, { timeout: 20_000 }).toBe("RUNNING");
    await page.getByRole("button", { name: "刷新状态" }).click();
    const row = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name }) });
    await expect(row).toContainText("运行中");
    await expect(page.getByRole("button", { name: `完成 ${name}` })).toHaveCount(0);
    await page.getByRole("button", { name: `取消 ${name}` }).click();
    await expect(row).toContainText("已取消");
    await expect.poll(() => kubectl("get", "job", jobName, "--ignore-not-found"), { timeout: 50_000 }).toBe("");
    expect(kubectl("get", "pods", "-l", podSelector, "-o", "name")).toBe("");
    await page.getByRole("combobox", { name: "集群", exact: true }).selectOption("simulation");
    await expect(row).toHaveCount(0);
  } finally {
    kubectl("delete", "job", jobName, "--ignore-not-found", "--wait=false");
  }
});

test("submits a GPU Deployment from YAML, replays without duplication and cancels it", async ({ page }) => {
  test.setTimeout(90_000);
  const kubectl = (...args: string[]) => execFileSync(required("E2E_KUBECTL"), [
    "--kubeconfig", required("E2E_KUBECONFIG"), "-n", required("E2E_JOB_NAMESPACE"), ...args,
  ], { encoding: "utf8" });
  const cluster = required("E2E_JOB_CLUSTER");
  await signIn(page, required("E2E_ADMIN_USERNAME"), required("E2E_ADMIN_PASSWORD"));
  await page.getByRole("combobox", { name: "集群", exact: true }).selectOption(cluster);
  const name = `yaml-${randomUUID().slice(0, 8)}`;
  const image = required("CI_JOB_IMAGE");
  const override = process.env.E2E_SCHEDULER_NAME ? "      schedulerName: submitted-scheduler\n" : "";
  const yaml = `apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: ${name}\nspec:\n  replicas: 1\n  selector:\n    matchLabels:\n      app: ${name}\n  template:\n    metadata:\n      labels:\n        app: ${name}\n    spec:\n${override}      containers:\n        - name: workload\n          image: ${image}\n          command: ["/bin/sleep"]\n          args: ["600"]\n          resources:\n            requests:\n              ${required("E2E_GPU_RESOURCE")}: 1\n            limits:\n              ${required("E2E_GPU_RESOURCE")}: 1\n`;
  await page.getByRole("tab", { name: "YAML" }).click();
  await page.getByLabel("选择 YAML 文件").setInputFiles({
    name: "model-deployment.yaml", mimeType: "application/yaml", buffer: Buffer.from(yaml, "utf8"),
  });
  await expect(page.getByRole("status")).toContainText("已载入：model-deployment.yaml");
  await expect(page.getByLabel("Kubernetes YAML")).toHaveValue(yaml);
  const submitted = page.waitForResponse(response =>
    response.url().endsWith(`/api/v1/clusters/${cluster}/tasks`) && response.request().method() === "POST");
  await page.getByRole("button", { name: "提交 YAML" }).click();
  const response = await submitted;
  expect(response.status()).toBe(201);
  const { task } = await response.json();
  expect(task.kind).toBe("Deployment");
  expect(task.gpu_count).toBe(1);
  const deploymentName = `mini-ai-${task.id.replaceAll("-", "")}`;
  const selector = `mini-ai-platform-task=${task.id}`;
  try {
    const deployment = JSON.parse(kubectl("get", "deployment", deploymentName, "-o", "json"));
    if (process.env.E2E_SCHEDULER_NAME) expect(deployment.spec.template.spec.schedulerName).toBe(process.env.E2E_SCHEDULER_NAME);
    expect(deployment.metadata.labels["app.kubernetes.io/managed-by"]).toBe("mini-ai-platform");
    expect(deployment.spec.selector.matchLabels["mini-ai-platform-task"]).toBe(task.id);
    const replay = await page.request.post(`/api/v1/clusters/${cluster}/tasks`, {
      headers: { origin }, data: response.request().postDataJSON(),
    });
    expect(replay.status()).toBe(200);
    expect((await replay.json()).task.id).toBe(task.id);
    expect(JSON.parse(kubectl("get", "deployments", "-l", selector, "-o", "json")).items).toHaveLength(1);
    const changedManifest = await page.request.post(`/api/v1/clusters/${cluster}/tasks`, {
      headers: { origin }, data: { ...response.request().postDataJSON(), manifest_yaml: yaml.replace("replicas: 1", "replicas: 2") },
    });
    expect(changedManifest.status()).toBe(409);
    const unsupported = await page.request.post(`/api/v1/clusters/${cluster}/tasks`, {
      headers: { origin }, data: { request_id: randomUUID(), manifest_yaml: "apiVersion: v1\nkind: Service\nmetadata:\n  name: not-supported\n" },
    });
    expect(unsupported.status()).toBe(422);
    const secretVolume = await page.request.post(`/api/v1/clusters/${cluster}/tasks`, {
      headers: { origin }, data: { request_id: randomUUID(), manifest_yaml: `apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: ${name}\nspec:\n  selector:\n    matchLabels:\n      app: ${name}\n  template:\n    metadata:\n      labels:\n        app: ${name}\n    spec:\n      volumes:\n        - name: credentials\n          projected:\n            sources:\n              - secret:\n                  name: shared-secret\n      containers:\n        - name: workload\n          image: ${image}\n          resources:\n            limits:\n              ${required("E2E_GPU_RESOURCE")}: 1\n` },
    });
    expect(secretVolume.status()).toBe(422);

    await expect.poll(() => JSON.parse(kubectl("get", "deployment", deploymentName, "-o", "json")).status?.availableReplicas ?? 0,
      { timeout: 20_000 }).toBe(1);
    await page.getByRole("button", { name: "刷新状态" }).click();
    const row = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name }) });
    await expect(row).toContainText("Deployment");
    await expect(row).toContainText("运行中");
    await page.getByRole("button", { name: `取消 ${name}` }).click();
    await expect(row).toContainText("已取消");
    await expect.poll(() => kubectl("get", "deployment", deploymentName, "--ignore-not-found"), { timeout: 50_000 }).toBe("");
  } finally {
    kubectl("delete", "deployment", deploymentName, "--ignore-not-found", "--wait=false");
  }
});

test("submits a GPU Job from YAML and keeps the object idempotent", async ({ page }) => {
  test.setTimeout(90_000);
  const kubectl = (...args: string[]) => execFileSync(required("E2E_KUBECTL"), [
    "--kubeconfig", required("E2E_KUBECONFIG"), "-n", required("E2E_JOB_NAMESPACE"), ...args,
  ], { encoding: "utf8" });
  const cluster = required("E2E_JOB_CLUSTER");
  await signIn(page, required("E2E_ADMIN_USERNAME"), required("E2E_ADMIN_PASSWORD"));
  await page.getByRole("combobox", { name: "集群", exact: true }).selectOption(cluster);
  const name = `yaml-job-${randomUUID().slice(0, 8)}`;
  const resource = required("E2E_GPU_RESOURCE");
  const yaml = `apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: ${name}\nspec:\n  parallelism: 1\n  completions: 1\n  backoffLimit: 0\n  template:\n    spec:\n      restartPolicy: Never\n      containers:\n        - name: workload\n          image: ${required("CI_JOB_IMAGE")}\n          command: ["/bin/sleep"]\n          args: ["600"]\n          resources:\n            requests:\n              ${resource}: 1\n            limits:\n              ${resource}: 1\n`;
  await page.getByRole("tab", { name: "YAML" }).click();
  await page.getByLabel("Kubernetes YAML").fill(yaml);
  const responsePromise = page.waitForResponse(response =>
    response.url().endsWith(`/api/v1/clusters/${cluster}/tasks`) && response.request().method() === "POST");
  await page.getByRole("button", { name: "提交 YAML" }).click();
  const response = await responsePromise;
  expect(response.status()).toBe(201);
  const { task } = await response.json();
  expect(task.kind).toBe("Job");
  const jobName = `mini-ai-${task.id.replaceAll("-", "")}`;
  const selector = `mini-ai-platform-task=${task.id}`;
  try {
    const job = JSON.parse(kubectl("get", "job", jobName, "-o", "json"));
    if (process.env.E2E_SCHEDULER_NAME) expect(job.spec.template.spec.schedulerName).toBe(process.env.E2E_SCHEDULER_NAME);
    expect(job.spec.template.spec.containers[0].resources.limits[resource]).toBe("1");
    const replay = await page.request.post(`/api/v1/clusters/${cluster}/tasks`, {
      headers: { origin }, data: response.request().postDataJSON(),
    });
    expect(replay.status()).toBe(200);
    expect(JSON.parse(kubectl("get", "jobs", "-l", selector, "-o", "json")).items).toHaveLength(1);
    await page.getByRole("button", { name: `取消 ${name}` }).click();
    await expect.poll(() => kubectl("get", "job", jobName, "--ignore-not-found"), { timeout: 50_000 }).toBe("");
  } finally {
    kubectl("delete", "job", jobName, "--ignore-not-found", "--wait=false");
  }
});
