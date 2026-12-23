import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { expect, test, type Page } from "@playwright/test";
import { uploadWorkload } from "./upload";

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

async function waitForTaskStatus(
  page: Page,
  cluster: string,
  id: string,
  status: string,
  timeout = 100_000,
) {
  await expect.poll(async () => {
    const response = await page.request.get(`/api/v1/clusters/${cluster}/overview`);
    if (!response.ok()) return `HTTP ${response.status()}`;
    const overview = await response.json();
    return overview.tasks?.find((task: { id: string }) => task.id === id)?.status;
  }, { timeout }).toBe(status);
}

async function refreshClusterOverview(page: Page, cluster: string) {
  const response = page.waitForResponse((candidate) =>
    candidate.url().endsWith(`/api/v1/clusters/${cluster}/overview`)
    && candidate.request().method() === "GET");
  await page.getByRole("button", { name: "刷新状态" }).click();
  expect((await response).status()).toBe(200);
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
  await uploadWorkload(page, "mock-deployment.yml", yaml);
  const submitted = page.waitForResponse(response =>
    response.url().endsWith(`/api/v1/clusters/${cluster}/tasks`) && response.request().method() === "POST");
  await page.getByRole("button", { name: "提交 YAML" }).click();
  const response = await submitted;
  const body = await response.json();
  expect(response.status(), JSON.stringify(body)).toBe(201);
  const { task } = body;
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
  test.setTimeout(150_000);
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
  const submit = page.getByRole("region", { name: "新建任务" });
  await submit.getByLabel("任务名称").fill(name);
  await submit.getByLabel("GPU 卡数").fill("2");
  const submitted = page.waitForResponse(response =>
    response.url().endsWith(route) && response.request().method() === "POST");
  await page.getByRole("button", { name: "提交任务" }).click();
  const response = await submitted;
  expect(response.status()).toBe(201);
  const { task } = await response.json();
  const jobName = `mini-ai-${task.id.replaceAll("-", "")}`;
  const podSelector = `batch.kubernetes.io/job-name=${jobName}`;
  // The API commits the outbox intent first; Kubernetes creation is asynchronous.
  await expect.poll(
    () => kubectl("get", "job", jobName, "--ignore-not-found"),
    { timeout: 30_000 },
  ).not.toBe("");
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
    const podName = JSON.parse(kubectl("get", "pods", "-l", podSelector, "-o", "json")).items[0].metadata.name as string;
    await page.getByRole("tab", { name: "Kubernetes 资源" }).click();
    const podRow = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name: podName }) });
    await expect(podRow).toBeVisible();
    await podRow.getByRole("button", { name: podName }).click();
    const logResponse = page.waitForResponse((response) =>
      response.url().includes(`/pods/${required("E2E_JOB_NAMESPACE")}/${podName}/logs`) && response.request().method() === "GET");
    await page.getByRole("region", { name: `${podName} 详情` }).getByRole("button", { name: "读取日志" }).click();
    expect((await logResponse).status()).toBe(200);
    await expect(page.getByRole("region", { name: "Pod 容器日志" })).toContainText("没有日志内容。");
    await page.getByRole("tab", { name: "GPU 概览" }).click();
    await page.getByRole("button", { name: `取消 ${name}` }).click();
    await waitForTaskStatus(page, cluster, task.id, "CANCELED");
    await refreshClusterOverview(page, cluster);
    await expect(row).toContainText("已取消");
    await expect.poll(() => kubectl("get", "job", jobName, "--ignore-not-found"), { timeout: 50_000 }).toBe("");
    expect(kubectl("get", "pods", "-l", podSelector, "-o", "name")).toBe("");
    await page.getByRole("combobox", { name: "集群", exact: true }).selectOption("simulation");
    await expect(row).toHaveCount(0);
  } finally {
    kubectl("delete", "job", jobName, "--ignore-not-found", "--wait=false");
  }
});

test("Kubernetes resource browser discovers, applies and deletes a ConfigMap", async ({ page }) => {
  test.setTimeout(60_000);
  const kubectl = (...args: string[]) => execFileSync(required("E2E_KUBECTL"), [
    "--kubeconfig", required("E2E_KUBECONFIG"), "-n", required("E2E_JOB_NAMESPACE"), ...args,
  ], { encoding: "utf8" });
  const cluster = required("E2E_JOB_CLUSTER");
  const name = `k9s-${randomUUID().slice(0, 8)}`;
  await signIn(page, required("E2E_ADMIN_USERNAME"), required("E2E_ADMIN_PASSWORD"));
  await page.getByRole("combobox", { name: "集群", exact: true }).selectOption(cluster);
  await page.getByRole("tab", { name: "Kubernetes 资源" }).click();
  const resource = page.getByRole("combobox", { name: "Kubernetes 资源" });
  await expect(resource.locator("option[value='core/v1/configmaps']")).toHaveCount(1);
  await expect(resource.locator("option[value='core/v1/pods']")).toContainText("alias: po, pp");
  const pulsesResponse = page.waitForResponse((response) =>
    response.url().endsWith(`/api/v1/clusters/${cluster}/pulses`) && response.request().method() === "GET");
  await page.getByRole("button", { name: /集群总览.*Pulses/ }).click();
  const pulses = await pulsesResponse;
  expect(pulses.status()).toBe(200);
  const pulseBody = await pulses.json();
  expect(pulseBody.nodes).toMatchObject({ total: 3, ready: 3 });
  expect(pulseBody.pods.total).toBeGreaterThan(0);
  expect(pulseBody.warnings).toContain("Could not list Deployment resources; check deployments list RBAC access.");
  await expect(page.getByRole("region", { name: "集群状态总览" })).toContainText("Ready 3/3");
  await resource.selectOption("core/v1/configmaps");
  const ownerHeader = page.getByRole("columnheader", { name: "OWNER" });
  await expect(ownerHeader.getByRole("button", { name: "按OWNER排序" })).toBeVisible();
  expect(await ownerHeader.evaluate((element) => (element as HTMLElement).style.width)).toBe("24ch");
  await expect(ownerHeader).toHaveCSS("text-align", "right");
  await expect(page.getByRole("columnheader", { name: /HIDDEN/ })).toHaveCount(0);
  await expect(page.getByRole("columnheader", { name: "GLOBAL" })).toHaveCount(0);
  await expect(page.getByRole("columnheader", { name: "WIDE" })).toHaveCount(0);
  await page.getByRole("button", { name: "宽表格" }).click();
  await expect(page.getByRole("columnheader", { name: "WIDE" })).toBeVisible();
  await page.getByRole("textbox", { name: "对象 YAML" }).fill(`apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: ${name}\n  namespace: ${required("E2E_JOB_NAMESPACE")}\n  labels:\n    e2e-run: ${name}\ndata:\n  owner: browser-test\n`);
  const applied = page.waitForResponse((response) =>
    response.url().includes(`/resources/core/v1/configmaps`) && response.request().method() === "PUT");
  await page.getByRole("button", { name: "应用 YAML" }).click();
  expect((await applied).status()).toBe(200);
  await expect(page.getByRole("region", { name: `${name} 详情` })).toBeVisible();
  expect(JSON.parse(kubectl("get", "configmap", name, "-o", "json")).data.owner).toBe("browser-test");
  const permissionRequest = page.waitForResponse((response) =>
    response.url().endsWith(`/api/v1/clusters/${cluster}/authorization`) && response.request().method() === "POST");
  await page.getByRole("combobox", { name: "RBAC 操作" }).selectOption("update");
  await page.getByRole("button", { name: "检查当前权限" }).click();
  const permissionResponse = await permissionRequest;
  expect(permissionResponse.status()).toBe(200);
  expect(await permissionResponse.json()).toMatchObject({ allowed: false });
  await expect(page.getByRole("region", { name: "平台集群凭证 RBAC 权限" })).toContainText(`拒绝 update configmaps/${name}`);
  const rulesRequest = page.waitForResponse((response) =>
    response.url().endsWith(`/api/v1/clusters/${cluster}/authorization/rules`) && response.request().method() === "POST");
  await page.getByRole("button", { name: "列出命名空间规则" }).click();
  const rulesResponse = await rulesRequest;
  expect(rulesResponse.status()).toBe(200);
  const rulesBody = await rulesResponse.json();
  expect(rulesBody.resource_rules.some((rule: { resources: string[] }) => rule.resources.includes("configmaps"))).toBe(true);
  await expect(page.getByRole("region", { name: "有效 RBAC 规则" })).toContainText("resources: configmaps");

  const consumer = `${name}-consumer`;
  await resource.selectOption("core/v1/pods");
  await page.getByRole("textbox", { name: "对象 YAML" }).fill(`apiVersion: v1\nkind: Pod\nmetadata:\n  name: ${consumer}\n  namespace: ${required("E2E_JOB_NAMESPACE")}\nspec:\n  restartPolicy: Never\n  containers:\n    - name: reader\n      image: ${required("CI_JOB_IMAGE")}\n      command: ["/bin/sleep", "600"]\n      volumeMounts:\n        - name: model-config\n          mountPath: /etc/model\n  volumes:\n    - name: model-config\n      configMap:\n        name: ${name}\n`);
  const createdConsumer = page.waitForResponse((response) =>
    response.url().includes("/resources/core/v1/pods") && response.request().method() === "PUT");
  await page.getByRole("button", { name: "应用 YAML" }).click();
  expect((await createdConsumer).status()).toBe(200);
  await expect.poll(() => kubectl("get", "pod", consumer, "--ignore-not-found")).not.toBe("");
  await resource.selectOption("core/v1/configmaps");
  const usedByRow = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name, exact: true }) });
  await expect(usedByRow).toBeVisible();
  await usedByRow.getByRole("button", { name, exact: true }).click();
  const usedByResponse = page.waitForResponse((response) =>
    response.url().includes(`/resources/core/v1/configmaps/${name}/used-by`) && response.request().method() === "GET");
  await page.getByRole("button", { name: "查看使用者" }).click();
  const usedBy = await usedByResponse;
  expect(usedBy.status()).toBe(200);
  const usedByBody = await usedBy.json();
  expect(usedByBody.related.some((entry: { kind: string; name: string; relation: string }) =>
    entry.kind === "Pod" && entry.name === consumer && entry.relation === "used-by")).toBe(true);
  await expect(page.getByRole("region", { name: "资源使用者" })).toContainText(`Pod/${consumer}`);
  kubectl("delete", "pod", consumer, "--ignore-not-found", "--wait=false");

  await page.getByRole("textbox", { name: "标签选择器" }).fill(`e2e-run=${name}`);
  await page.getByRole("textbox", { name: "字段选择器" }).fill(`metadata.name=${name}`);
  const filtered = page.waitForResponse((response) =>
    response.url().includes(`/resources/core/v1/configmaps?`) && response.request().method() === "GET");
  await page.getByRole("button", { name: "筛选" }).click();
  const filterResponse = await filtered;
  expect(filterResponse.status()).toBe(200);
  const filterBody = await filterResponse.json();
  expect(filterBody.items.map((item: { metadata: { name: string } }) => item.metadata.name)).toEqual([name]);
  const parsedFilters = new URL(filterResponse.url()).searchParams;
  expect(parsedFilters.get("label_selector")).toBe(`e2e-run=${name}`);
  expect(parsedFilters.get("field_selector")).toBe(`metadata.name=${name}`);
  const filteredRow = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name }) });
  await expect(filteredRow).toBeVisible();
  await filteredRow.getByRole("button", { name }).click();
  await expect(page.getByRole("region", { name: `${name} 详情` })).toBeVisible();

  page.once("dialog", (dialog) => dialog.accept());
  const deleted = page.waitForResponse((response) =>
    response.url().includes(`/resources/core/v1/configmaps/${name}`) && response.request().method() === "DELETE");
  await page.getByRole("button", { name: "删除" }).click();
  expect((await deleted).status()).toBe(204);
  await expect.poll(() => kubectl("get", "configmap", name, "--ignore-not-found")).toBe("");

  await page.getByRole("textbox", { name: "标签选择器" }).fill("");
  await page.getByRole("textbox", { name: "字段选择器" }).fill("");
  const unfiltered = page.waitForResponse((response) =>
    response.url().includes(`/resources/core/v1/configmaps?`) && response.request().method() === "GET");
  await page.getByRole("button", { name: "筛选" }).click();
  expect((await unfiltered).status()).toBe(200);

  const watchedConfigMap = `watch-${randomUUID().slice(0, 8)}`;
  await resource.selectOption("core/v1/configmaps");
  await expect(page.getByRole("checkbox", { name: "Kubernetes 实时 watch" })).toBeVisible();
  const watchRequest = page.waitForRequest((request) =>
    request.url().includes("/watch/core/v1/configmaps"));
  await page.getByRole("checkbox", { name: "Kubernetes 实时 watch" }).check();
  await watchRequest;
  kubectl("create", "configmap", watchedConfigMap, "--from-literal=source=kind-watch");
  await expect(page.getByRole("row", { name: new RegExp(watchedConfigMap) })).toBeVisible();
  kubectl("delete", "configmap", watchedConfigMap, "--ignore-not-found", "--wait=false");

  const deployment = `web-scale-${randomUUID().slice(0, 8)}`;
  await resource.selectOption("apps/v1/deployments");
  await page.getByRole("textbox", { name: "对象 YAML" }).fill(`apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: ${deployment}\n  namespace: ${required("E2E_JOB_NAMESPACE")}\nspec:\n  replicas: 1\n  selector:\n    matchLabels:\n      app: ${deployment}\n  template:\n    metadata:\n      labels:\n        app: ${deployment}\n    spec:\n      containers:\n        - name: app\n          image: ${required("CI_JOB_IMAGE")}\n          command: ["/bin/sleep", "600"]\n        - name: sidecar\n          image: ${required("CI_JOB_IMAGE")}\n          command: ["/bin/sleep", "600"]\n`);
  const createdDeployment = page.waitForResponse((response) =>
    response.url().includes("/resources/apps/v1/deployments") && response.request().method() === "PUT");
  await page.getByRole("button", { name: "应用 YAML" }).click();
  expect((await createdDeployment).status()).toBe(200);
  const deploymentRow = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name: deployment }) });
  await expect(deploymentRow).toBeVisible();
  await deploymentRow.getByRole("button", { name: deployment }).click();
  const xrayResponse = page.waitForResponse((response) =>
    response.url().includes(`/resources/apps/v1/deployments/${deployment}/xray`) && response.request().method() === "GET");
  await page.getByRole("button", { name: "展开关系" }).click();
  const xray = await xrayResponse;
  expect(xray.status()).toBe(200);
  const xrayBody = await xray.json();
  expect(xrayBody.root.kind).toBe("Deployment");
  expect(xrayBody.related.some((entry: { kind: string; relation: string }) =>
    entry.kind === "ReplicaSet" && entry.relation === "selects")).toBe(true);
  await expect(page.getByRole("region", { name: "资源关系" }).getByRole("button", { name: /selects.*ReplicaSet/ })).toBeVisible();
  const replicaInput = page.getByRole("spinbutton", { name: "目标副本数" });
  await replicaInput.fill("2");
  await expect(replicaInput).toHaveValue("2");
  const scaled = page.waitForResponse((response) =>
    response.url().includes(`/resources/apps/v1/deployments`) && response.request().method() === "PUT");
  await page.getByRole("button", { name: "应用副本数" }).click();
  const scaleResponse = await scaled;
  expect(scaleResponse.status()).toBe(200);
  const scaleObject = await scaleResponse.json();
  expect(scaleObject.spec.replicas, JSON.stringify({ request: scaleResponse.request().postDataJSON(), response: scaleObject })).toBe(2);
  await expect.poll(() => kubectl("get", "deployment", deployment, "-o", "jsonpath={.spec.replicas}")).toBe("2");
  const restarted = page.waitForResponse((response) =>
    response.url().includes(`/resources/apps/v1/deployments`) && response.request().method() === "PUT");
  await page.getByRole("button", { name: "重启工作负载" }).click();
  expect((await restarted).status()).toBe(200);
  await expect.poll(() => kubectl("get", "deployment", deployment,
    "-o", "jsonpath={.spec.template.metadata.annotations.kubectl\\.kubernetes\\.io/restartedAt}")).toMatch(/^\d{4}-\d{2}-\d{2}T/);
  const rolloutHistory = page.waitForResponse((response) =>
    response.url().includes("/resources/apps/v1/replicasets") && response.request().method() === "GET");
  await page.getByRole("button", { name: "查看发布历史" }).click();
  expect((await rolloutHistory).status()).toBe(200);
  const history = page.getByRole("region", { name: "Deployment 发布历史" });
  await expect(history.getByRole("button", { name: "回滚到 revision 1" })).toBeVisible();
  const rolledBack = page.waitForResponse((response) =>
    response.url().includes("/resources/apps/v1/deployments") && response.request().method() === "PUT");
  await history.getByRole("button", { name: "回滚到 revision 1" }).click();
  expect((await rolledBack).status()).toBe(200);
  await expect.poll(() => kubectl("get", "deployment", deployment,
    "-o", "jsonpath={.spec.template.metadata.annotations.kubectl\\.kubernetes\\.io/restartedAt}")).toBe("");
  await expect.poll(() => kubectl("get", "pods", "-l", `app=${deployment}`, "-o", "jsonpath={.items[0].status.phase}")).toBe("Running");
  const remotePod = kubectl("get", "pods", "-l", `app=${deployment}`, "-o", "jsonpath={.items[0].metadata.name}");
  await resource.selectOption("core/v1/pods");
  const remotePodRow = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name: remotePod, exact: true }) });
  await expect(remotePodRow).toBeVisible();
  await remotePodRow.getByRole("button", { name: remotePod }).click();
  const allLogsRequest = page.waitForResponse((response) => {
    const url = new URL(response.url());
    return url.pathname.endsWith(`/pods/${required("E2E_JOB_NAMESPACE")}/${remotePod}/logs`)
      && url.searchParams.get("all_containers") === "true";
  });
  await page.getByRole("checkbox", { name: "所有容器" }).check();
  await page.getByRole("button", { name: "读取日志" }).click();
  const allLogsResponse = await allLogsRequest;
  expect(allLogsResponse.status()).toBe(200);
  const allLogs = await allLogsResponse.json();
  expect(allLogs.logs).toContain("--- container: app ---");
  expect(allLogs.logs).toContain("--- container: sidecar ---");
  await expect(page.getByRole("region", { name: "Pod 容器日志" })).toContainText("container: sidecar");
  await page.getByLabel("终端模式").selectOption("exec");
  await page.getByRole("textbox", { name: "终端命令参数" }).fill('["/bin/sh", "-c", "printf browser-exec-ok; exit 7"]');
  const execPath = `/pods/${required("E2E_JOB_NAMESPACE")}/${remotePod}/remote/exec`;
  const execSocket = page.waitForEvent("websocket", (socket) => socket.url().includes(execPath));
  await page.getByRole("button", { name: "打开终端" }).click();
  const execConnection = await execSocket;
  expect(JSON.parse(new URL(execConnection.url()).searchParams.get("command") ?? "null")).toEqual([
    "/bin/sh", "-c", "printf browser-exec-ok; exit 7",
  ]);
  await expect(page.getByRole("alert")).toContainText("命令退出码 7", { timeout: 20_000 });
  await page.getByRole("button", { name: "关闭终端" }).click();
  await expect.poll(() => execConnection.isClosed()).toBe(true);
  const attachSocket = page.waitForEvent("websocket", (socket) => socket.url().includes(`/pods/${required("E2E_JOB_NAMESPACE")}/${remotePod}/remote/attach`));
  await page.getByLabel("终端模式").selectOption("attach");
  await page.getByRole("button", { name: "打开终端" }).click();
  const attachConnection = await attachSocket;
  await expect(page.getByText("终端已连接 · stdin/TTY 已启用", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "关闭终端" }).click();
  await expect.poll(() => attachConnection.isClosed()).toBe(true);
  await resource.selectOption("apps/v1/deployments");
  const deploymentDetailsRow = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name: deployment, exact: true }) });
  await expect(deploymentDetailsRow).toBeVisible();
  await deploymentDetailsRow.getByRole("button", { name: deployment }).click();
  page.once("dialog", (dialog) => dialog.accept());
  const deletedDeployment = page.waitForResponse((response) =>
    response.url().includes(`/resources/apps/v1/deployments/${deployment}`) && response.request().method() === "DELETE");
  await page.getByRole("button", { name: "删除" }).click();
  expect((await deletedDeployment).status()).toBe(204);
  await expect.poll(() => kubectl("get", "deployment", deployment, "--ignore-not-found")).toBe("");

  const cronjob = `web-cron-${randomUUID().slice(0, 8)}`;
  await resource.selectOption("batch/v1/cronjobs");
  await page.getByRole("textbox", { name: "对象 YAML" }).fill(`apiVersion: batch/v1\nkind: CronJob\nmetadata:\n  name: ${cronjob}\n  namespace: ${required("E2E_JOB_NAMESPACE")}\nspec:\n  schedule: "0 0 1 1 *"\n  suspend: true\n  jobTemplate:\n    metadata:\n      labels:\n        app: ${cronjob}\n    spec:\n      template:\n        spec:\n          restartPolicy: Never\n          containers:\n            - name: app\n              image: ${required("CI_JOB_IMAGE")}\n              command: ["/bin/sleep", "600"]\n`);
  const createdCronJob = page.waitForResponse((response) =>
    response.url().includes("/resources/batch/v1/cronjobs") && response.request().method() === "PUT");
  await page.getByRole("button", { name: "应用 YAML" }).click();
  expect((await createdCronJob).status()).toBe(200);
  const cronjobRow = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name: cronjob }) });
  await expect(cronjobRow).toBeVisible();
  await cronjobRow.getByRole("button", { name: cronjob }).click();
  const triggered = page.waitForResponse((response) =>
    response.url().includes("/resources/batch/v1/jobs") && response.request().method() === "PUT");
  await page.getByRole("button", { name: "触发一次" }).click();
  const triggeredResponse = await triggered;
  expect(triggeredResponse.status()).toBe(200);
  const oneOffJob = await triggeredResponse.json();
  expect(oneOffJob.kind).toBe("Job");
  expect(oneOffJob.metadata.ownerReferences[0].name).toBe(cronjob);
  await expect.poll(() => kubectl("get", "job", oneOffJob.metadata.name, "-o", "jsonpath={.metadata.name}")).toBe(oneOffJob.metadata.name);
  kubectl("delete", "job", oneOffJob.metadata.name, "--ignore-not-found", "--wait=false");
  kubectl("delete", "cronjob", cronjob, "--ignore-not-found", "--wait=false");

  const nodeName = `${required("E2E_KIND_NAME")}-worker`;
  await resource.selectOption("core/v1/nodes");
  const nodeRow = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name: nodeName, exact: true }) });
  await expect(nodeRow).toBeVisible();
  await nodeRow.getByRole("button", { name: nodeName }).click();
  const cordoned = page.waitForResponse((response) =>
    response.url().includes(`/resources/core/v1/nodes/${nodeName}/scheduling`) && response.request().method() === "PUT");
  await page.getByRole("button", { name: "停止调度" }).click();
  expect((await cordoned).status()).toBe(200);
  await expect.poll(() => kubectl("get", "node", nodeName, "-o", "jsonpath={.spec.unschedulable}")).toBe("true");
  const uncordoned = page.waitForResponse((response) =>
    response.url().includes(`/resources/core/v1/nodes/${nodeName}/scheduling`) && response.request().method() === "PUT");
  await page.getByRole("button", { name: "恢复调度" }).click();
  expect((await uncordoned).status()).toBe(200);
  await expect.poll(() => kubectl("get", "node", nodeName, "-o", "jsonpath={.spec.unschedulable}")).not.toBe("true");

  const drainPod = `web-drain-${randomUUID().slice(0, 8)}`;
  await resource.selectOption("core/v1/pods");
  await page.getByRole("textbox", { name: "对象 YAML" }).fill(`apiVersion: v1\nkind: Pod\nmetadata:\n  name: ${drainPod}\n  namespace: ${required("E2E_JOB_NAMESPACE")}\nspec:\n  nodeName: ${nodeName}\n  terminationGracePeriodSeconds: 0\n  restartPolicy: Never\n  containers:\n    - name: sleep\n      image: ${required("CI_JOB_IMAGE")}\n      command: ["/bin/sleep", "600"]\n      volumeMounts:\n        - name: scratch\n          mountPath: /scratch\n  volumes:\n    - name: scratch\n      emptyDir: {}\n`);
  const createdDrainPod = page.waitForResponse((response) =>
    response.url().includes("/resources/core/v1/pods") && response.request().method() === "PUT");
  await page.getByRole("button", { name: "应用 YAML" }).click();
  expect((await createdDrainPod).status()).toBe(200);
  await expect.poll(() => kubectl("get", "pod", drainPod, "-o", "jsonpath={.spec.nodeName}")).toBe(nodeName);
  await resource.selectOption("core/v1/nodes");
  const drainNodeRow = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name: nodeName, exact: true }) });
  await drainNodeRow.getByRole("button", { name: nodeName }).click();
  await expect(page.getByRole("button", { name: "停止调度" })).toBeVisible();
  await page.getByRole("checkbox", { name: "允许驱逐无控制器 Pod" }).check();
  page.once("dialog", (dialog) => dialog.accept());
  const emptyDirGuard = page.waitForResponse((response) =>
    response.url().includes(`/nodes/${nodeName}/drain`) && response.request().method() === "POST");
  await page.getByRole("button", { name: "排空节点" }).click();
  expect((await emptyDirGuard).status()).toBe(409);
  await expect.poll(() => kubectl("get", "node", nodeName, "-o", "jsonpath={.spec.unschedulable}")).not.toBe("true");
  await page.getByRole("checkbox", { name: "允许删除 emptyDir 数据" }).check();
  page.once("dialog", (dialog) => dialog.accept());
  const drained = page.waitForResponse((response) =>
    response.url().includes(`/nodes/${nodeName}/drain`) && response.request().method() === "POST");
  await page.getByRole("button", { name: "排空节点" }).click();
  const drainResponse = await drained;
  expect(drainResponse.status()).toBe(200);
  expect((await drainResponse.json()).evicted).toContain(`${required("E2E_JOB_NAMESPACE")}/${drainPod}`);
  await expect.poll(() => kubectl("get", "pod", drainPod, "--ignore-not-found")).toBe("");
  await expect(page.getByRole("button", { name: "恢复调度" })).toBeVisible();
  page.once("dialog", (dialog) => dialog.accept());
  const finalUncordon = page.waitForResponse((response) =>
    response.url().includes(`/resources/core/v1/nodes/${nodeName}/scheduling`) && response.request().method() === "PUT");
  await page.getByRole("button", { name: "恢复调度" }).click();
  expect((await finalUncordon).status()).toBe(200);
});

test("Kubernetes console supports resource back navigation and keyboard shortcuts", async ({ page }) => {
  await signIn(page, required("E2E_ADMIN_USERNAME"), required("E2E_ADMIN_PASSWORD"));
  await page.getByRole("combobox", { name: "集群", exact: true }).selectOption(required("E2E_JOB_CLUSTER"));
  await page.getByRole("tab", { name: "Kubernetes 资源" }).click();
  const resource = page.getByRole("combobox", { name: "Kubernetes 资源" });
  await expect(resource).toHaveValue("core/v1/pods");

  await page.keyboard.press("?");
  await expect(page.getByRole("dialog", { name: "键盘快捷键" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog", { name: "键盘快捷键" })).toHaveCount(0);

  await page.keyboard.press("/");
  await expect(page.getByRole("textbox", { name: "当前列表搜索" })).toBeFocused();
  await page.getByRole("heading", { name: "Kubernetes 资源" }).click();
  const refresh = page.waitForResponse((response) =>
    response.url().includes("/resources/core/v1/pods") && response.request().method() === "GET");
  await page.keyboard.press("r");
  expect((await refresh).status()).toBe(200);

  await resource.selectOption("core/v1/configmaps");
  await expect(resource).toHaveValue("core/v1/configmaps");
  await page.getByRole("button", { name: "返回上一个资源" }).click();
  await expect(resource).toHaveValue("core/v1/pods");
});

test("Kubernetes console marks and deletes multiple ConfigMaps", async ({ page }) => {
  test.setTimeout(60_000);
  const kubectl = (...args: string[]) => execFileSync(required("E2E_KUBECTL"), [
    "--kubeconfig", required("E2E_KUBECONFIG"), "-n", required("E2E_JOB_NAMESPACE"), ...args,
  ], { encoding: "utf8" });
  const first = `bulk-${randomUUID().slice(0, 8)}`;
  const second = `bulk-${randomUUID().slice(0, 8)}`;
  try {
    kubectl("create", "configmap", first, "--from-literal=source=bulk-test");
    kubectl("create", "configmap", second, "--from-literal=source=bulk-test");
    await signIn(page, required("E2E_ADMIN_USERNAME"), required("E2E_ADMIN_PASSWORD"));
    await page.getByRole("combobox", { name: "集群", exact: true }).selectOption(required("E2E_JOB_CLUSTER"));
    await page.getByRole("tab", { name: "Kubernetes 资源" }).click();
    await page.getByRole("combobox", { name: "Kubernetes 资源" }).selectOption("core/v1/configmaps");
    await expect(page.getByRole("row", { name: new RegExp(first) })).toBeVisible();
    await expect(page.getByRole("row", { name: new RegExp(second) })).toBeVisible();
    await page.getByRole("checkbox", { name: `选择 ${first}` }).check();
    await page.getByRole("checkbox", { name: `选择 ${second}` }).check();
    page.once("dialog", (dialog) => dialog.accept());
    await page.getByRole("button", { name: "删除已选择（2）" }).click();
    await expect.poll(() => kubectl("get", "configmap", first, "--ignore-not-found")).toBe("");
    await expect.poll(() => kubectl("get", "configmap", second, "--ignore-not-found")).toBe("");
  } finally {
    kubectl("delete", "configmap", first, second, "--ignore-not-found", "--wait=false");
  }
});

test("Web Pod and Service port-forward previews return HTTP from a selected container", async ({ page }) => {
  test.setTimeout(60_000);
  const kubectl = (...args: string[]) => execFileSync(required("E2E_KUBECTL"), [
    "--kubeconfig", required("E2E_KUBECONFIG"), "-n", required("E2E_JOB_NAMESPACE"), ...args,
  ], { encoding: "utf8" });
  const cluster = required("E2E_JOB_CLUSTER");
  const namespace = required("E2E_JOB_NAMESPACE");
  const name = `web-forward-${randomUUID().slice(0, 8)}`;
  const service = `${name}-service`;
  try {
    kubectl("run", name, "--labels", `app=${name}`, "--image", required("CI_JOB_IMAGE"), "--restart=Never", "--command", "--",
      "/bin/sh", "-ec", "mkdir -p /www; printf 'mini-ai-port-forward-web-ok\\n' >/www/index.html; exec httpd -f -p 8080 -h /www");
    kubectl("wait", "--for=condition=Ready", `pod/${name}`, "--timeout=30s");
    await signIn(page, required("E2E_ADMIN_USERNAME"), required("E2E_ADMIN_PASSWORD"));
    await page.getByRole("combobox", { name: "集群", exact: true }).selectOption(cluster);
    await page.getByRole("tab", { name: "Kubernetes 资源" }).click();
    const podRow = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name }) });
    await expect(podRow).toBeVisible();
    await podRow.getByRole("button", { name }).click();
    const detail = page.getByRole("region", { name: `${name} 详情` });
    await detail.getByRole("spinbutton", { name: "Pod 远端 HTTP 端口" }).fill("8080");
    const forwarded = page.waitForResponse((response) =>
      response.url().includes(`/pods/${namespace}/${name}/port-forward/8080/http`));
    await detail.getByRole("button", { name: "打开 HTTP 预览" }).click();
    expect((await forwarded).status()).toBe(200);
    await expect(page.frameLocator('iframe[title="Pod HTTP 端口转发预览"]').locator("body"))
      .toContainText("mini-ai-port-forward-web-ok");
    await detail.getByRole("button", { name: "关闭 HTTP 预览" }).click();
    await expect(detail.getByTitle("Pod HTTP 端口转发预览")).toHaveCount(0);
    kubectl("expose", "pod", name, "--name", service, "--port=80", "--target-port=8080");
    await page.getByRole("combobox", { name: "Kubernetes 资源" }).selectOption("core/v1/services");
    const serviceRow = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name: service }) });
    await expect(serviceRow).toBeVisible();
    await serviceRow.getByRole("button", { name: service }).click();
    const serviceDetail = page.getByRole("region", { name: `${service} 详情` });
    await serviceDetail.getByRole("spinbutton", { name: "Service 远端 HTTP 端口" }).fill("80");
    const serviceForwarded = page.waitForResponse((response) =>
      response.url().includes(`/services/${namespace}/${service}/port-forward/80/http`));
    await serviceDetail.getByRole("button", { name: "打开 HTTP 预览" }).click();
    expect((await serviceForwarded).status()).toBe(200);
    await expect(page.frameLocator('iframe[title="Service HTTP 端口转发预览"]').locator("body"))
      .toContainText("mini-ai-port-forward-web-ok");
  } finally {
    kubectl("delete", "service", service, "--ignore-not-found", "--wait=false");
    kubectl("delete", "pod", name, "--ignore-not-found", "--wait=false");
  }
});

test("Web workload port-forward resolves a ready Deployment Pod", async ({ page }) => {
  test.setTimeout(60_000);
  const kubectl = (...args: string[]) => execFileSync(required("E2E_KUBECTL"), [
    "--kubeconfig", required("E2E_KUBECONFIG"), "-n", required("E2E_JOB_NAMESPACE"), ...args,
  ], { encoding: "utf8" });
  const cluster = required("E2E_JOB_CLUSTER");
  const namespace = required("E2E_JOB_NAMESPACE");
  const name = `web-forward-${randomUUID().slice(0, 8)}`;
  try {
    const deploymentYaml = `apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: ${name}\nspec:\n  replicas: 1\n  selector:\n    matchLabels:\n      app: ${name}\n  template:\n    metadata:\n      labels:\n        app: ${name}\n    spec:\n      containers:\n        - name: web\n          image: ${required("CI_JOB_IMAGE")}\n          command: ["/bin/sh", "-ec"]\n          args: ["mkdir -p /www; printf 'mini-ai-port-forward-workload-ok\\n' >/www/index.html; exec httpd -f -p 8080 -h /www"]\n          ports:\n            - name: http\n              containerPort: 8080\n`;
    execFileSync(required("E2E_KUBECTL"), ["--kubeconfig", required("E2E_KUBECONFIG"), "-n", namespace, "apply", "-f", "-"], {
      encoding: "utf8", input: deploymentYaml,
    });
    kubectl("wait", "--for=condition=Available", `deployment/${name}`, "--timeout=30s");
    await signIn(page, required("E2E_ADMIN_USERNAME"), required("E2E_ADMIN_PASSWORD"));
    await page.getByRole("combobox", { name: "集群", exact: true }).selectOption(cluster);
    await page.getByRole("tab", { name: "Kubernetes 资源" }).click();
    await page.getByRole("button", { name: "集群指标" }).click();
    await expect(page.getByText(/metrics\.k8s\.io API 不可用/).first()).toBeVisible();
    await page.getByRole("button", { name: "隐藏集群指标" }).click();
    await page.getByRole("combobox", { name: "Kubernetes 资源" }).selectOption("apps/v1/deployments");
    const row = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name }) });
    await expect(row).toBeVisible();
    await row.getByRole("button", { name }).click();
    const detail = page.getByRole("region", { name: `${name} 详情` });
    await detail.getByRole("combobox", { name: "XRay 深度" }).selectOption("4");
    await detail.getByRole("button", { name: "展开关系" }).click();
    const relations = detail.getByRole("region", { name: "资源关系" });
    await expect(relations).toContainText("ReplicaSet/");
    await expect(relations).toContainText("Pod/");
    await expect(relations).toContainText("Node/");
    await detail.getByRole("spinbutton", { name: "Deployment 远端 HTTP 端口" }).fill("8080");
    const forwarded = page.waitForResponse((response) =>
      response.url().includes(`/deployments/${namespace}/${name}/port-forward/8080/http`));
    await detail.getByRole("button", { name: "打开 HTTP 预览" }).click();
    expect((await forwarded).status()).toBe(200);
    await expect(page.frameLocator('iframe[title="Deployment HTTP 端口转发预览"]').locator("body"))
      .toContainText("mini-ai-port-forward-workload-ok");
  } finally {
    kubectl("delete", "deployment", name, "--ignore-not-found", "--wait=false");
  }
});

test("submits a GPU Deployment from YAML, replays without duplication and cancels it", async ({ page }) => {
  test.setTimeout(180_000);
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
  await uploadWorkload(page, "model-deployment.yaml", yaml);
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
    // Wait for the outbox worker to apply the accepted request to Kubernetes.
    await expect.poll(
      () => kubectl("get", "deployment", deploymentName, "--ignore-not-found"),
      { timeout: 30_000 },
    ).not.toBe("");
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
    await expect.poll(async () => {
      const response = await page.request.get(`/api/v1/clusters/${cluster}/tasks?name=${encodeURIComponent(name)}&limit=100`);
      const body = await response.json();
      return body.items?.find((entry: { id: string }) => entry.id === task.id)?.status;
    }, { timeout: 20_000 }).toBe("RUNNING");
    await page.getByRole("button", { name: "刷新状态" }).click();
    const row = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name }) });
    await expect(row).toContainText("Deployment");
    await expect(row).toContainText("运行中");
    await page.getByRole("button", { name: `取消 ${name}` }).click();
    await waitForTaskStatus(page, cluster, task.id, "CANCELED");
    await refreshClusterOverview(page, cluster);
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
    // The API commits the outbox intent before the worker creates the Job.
    await expect.poll(
      () => kubectl("get", "job", jobName, "--ignore-not-found"),
      { timeout: 30_000 },
    ).not.toBe("");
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
