// @vitest-environment jsdom
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { applyKubeResource, deleteKubeResource, drainKubeNode, readKubePodLogs, readKubePulses, readKubeResource, readKubeResourceList, readKubeResources, readKubeUsedBy, readKubeXRay, reviewKubeAccess, reviewKubeRules, setKubeNodeScheduling, watchKubeResources } from "../api";
import { KubernetesConsole } from "./KubernetesConsole";
import type { ApiResource } from "../api-types";

vi.mock("../api", () => ({
  readKubeResources: vi.fn(),
  readKubeResourceList: vi.fn(),
  readKubePulses: vi.fn(),
  readKubePodLogs: vi.fn(),
  readKubeResource: vi.fn(),
  readKubeXRay: vi.fn(),
  readKubeUsedBy: vi.fn(),
  reviewKubeAccess: vi.fn(),
  reviewKubeRules: vi.fn(),
  applyKubeResource: vi.fn(),
  deleteKubeResource: vi.fn(),
  setKubeNodeScheduling: vi.fn(),
  drainKubeNode: vi.fn(),
  watchKubeResources: vi.fn(),
  kubePortForwardHttpUrl: (cluster: string, resource: "pods" | "services" | "deployments" | "statefulsets" | "daemonsets" | "replicasets", namespace: string, name: string, port: number) =>
    `/api/v1/clusters/${cluster}/${resource}/${namespace}/${name}/port-forward/${port}/http?path=%2F`,
}));

const resources = [
  { group: "core", version: "v1", resource: "namespaces", kind: "Namespace", namespaced: false, short_names: ["ns"], verbs: ["list"] },
  { group: "core", version: "v1", resource: "pods", kind: "Pod", namespaced: true, short_names: ["po", "pp"], verbs: ["list", "get", "watch", "patch", "delete"] },
  { group: "core", version: "v1", resource: "services", kind: "Service", namespaced: true, short_names: ["svc"], verbs: ["list", "get", "watch"] },
  { group: "core", version: "v1", resource: "events", kind: "Event", namespaced: true, short_names: ["ev"], verbs: ["list", "get"] },
  { group: "apps", version: "v1", resource: "deployments", kind: "Deployment", namespaced: true, short_names: ["deploy"], verbs: ["list", "get", "patch", "delete"] },
  { group: "apps", version: "v1", resource: "replicasets", kind: "ReplicaSet", namespaced: true, short_names: ["rs"], verbs: ["list", "get"] },
  { group: "apps", version: "v1", resource: "statefulsets", kind: "StatefulSet", namespaced: true, short_names: ["sts"], verbs: ["list", "get", "patch", "delete"] },
  { group: "apps", version: "v1", resource: "daemonsets", kind: "DaemonSet", namespaced: true, short_names: ["ds"], verbs: ["list", "get", "patch", "delete"] },
  { group: "batch", version: "v1", resource: "cronjobs", kind: "CronJob", namespaced: true, short_names: ["cj"], verbs: ["list", "get", "patch", "delete"] },
  { group: "batch", version: "v1", resource: "jobs", kind: "Job", namespaced: true, short_names: ["job"], verbs: ["list", "get", "patch", "delete"] },
  { group: "core", version: "v1", resource: "nodes", kind: "Node", namespaced: false, short_names: ["no"], verbs: ["list", "get", "patch"] },
  { group: "metrics.k8s.io", version: "v1beta1", resource: "nodes", kind: "NodeMetrics", namespaced: false, short_names: [], verbs: ["list", "get"] },
  { group: "metrics.k8s.io", version: "v1beta1", resource: "pods", kind: "PodMetrics", namespaced: true, short_names: [], verbs: ["list", "get"] },
  { group: "core", version: "v1", resource: "configmaps", kind: "ConfigMap", namespaced: true, short_names: ["cm"], verbs: ["list", "get", "delete"] },
];
const pod = {
  apiVersion: "v1",
  kind: "Pod",
  metadata: { name: "trainer-7", namespace: "training", creationTimestamp: "2026-12-22T01:00:00Z" },
  spec: { containers: [{ name: "worker" }] },
  status: { phase: "Running" },
};
const event = {
  apiVersion: "v1",
  kind: "Event",
  metadata: { name: "trainer-7.1", namespace: "training" },
  type: "Normal",
  reason: "Scheduled",
  message: "Successfully assigned trainer-7 to node-a",
  involvedObject: { name: "trainer-7" },
};
const service = {
  apiVersion: "v1",
  kind: "Service",
  metadata: { name: "trainer-service", namespace: "training" },
  spec: { ports: [{ port: 80, targetPort: 8080 }], selector: { app: "trainer" } },
};
const configMap = {
  apiVersion: "v1",
  kind: "ConfigMap",
  metadata: { name: "model-config", namespace: "training" },
  data: { model: "small" },
};
const deployment = {
  apiVersion: "apps/v1",
  kind: "Deployment",
  metadata: { name: "trainer-api", namespace: "training", uid: "deployment-uid", annotations: { "deployment.kubernetes.io/revision": "2" } },
  spec: {
    replicas: 1,
    selector: { matchLabels: { app: "trainer-api" } },
    template: { metadata: { labels: { app: "trainer-api" } }, spec: { containers: [{ name: "api", image: "trainer:v1" }] } },
  },
  status: { readyReplicas: 1 },
};
const statefulset = {
  apiVersion: "apps/v1",
  kind: "StatefulSet",
  metadata: { name: "worker-pool", namespace: "training" },
  spec: {
    replicas: 1,
    selector: { matchLabels: { app: "worker-pool" } },
    serviceName: "worker-pool",
    template: { metadata: { labels: { app: "worker-pool" } }, spec: { containers: [{ name: "worker", image: "worker:v1" }] } },
  },
};
const daemonset = {
  apiVersion: "apps/v1",
  kind: "DaemonSet",
  metadata: { name: "node-agent", namespace: "training" },
  spec: { selector: { matchLabels: { app: "node-agent" } }, template: { metadata: { labels: { app: "node-agent" } }, spec: { containers: [{ name: "agent", image: "agent:v1" }] } } },
};
const cronjob = {
  apiVersion: "batch/v1",
  kind: "CronJob",
  metadata: { name: "nightly", namespace: "training", uid: "cronjob-uid" },
  spec: {
    schedule: "0 0 * * *",
    jobTemplate: {
      metadata: { labels: { app: "nightly" } },
      spec: { template: { spec: { restartPolicy: "Never", containers: [{ name: "worker", image: "worker:v1" }] } } },
    },
  },
};
const node = {
  apiVersion: "v1",
  kind: "Node",
  metadata: { name: "worker-a", uid: "node-uid" },
  spec: { unschedulable: false, podCIDR: "10.0.0.0/24" },
  status: { conditions: [{ type: "Ready", status: "True" }] },
};
const nodeMetrics = {
  apiVersion: "metrics.k8s.io/v1beta1", kind: "NodeMetrics",
  metadata: { name: "worker-a" }, usage: { cpu: "750m", memory: "1Gi" },
};
const podMetrics = {
  apiVersion: "metrics.k8s.io/v1beta1", kind: "PodMetrics",
  metadata: { name: "trainer-7", namespace: "training" },
  containers: [{ name: "worker", usage: { cpu: "125m", memory: "256Mi" } }],
};

describe("KubernetesConsole", () => {
  afterEach(() => { document.body.replaceChildren(); vi.restoreAllMocks(); });

  beforeEach(() => {
    vi.mocked(readKubeResources).mockResolvedValue(resources);
    vi.mocked(readKubePulses).mockResolvedValue({
      nodes: { total: 2, ready: 1, unschedulable: 1 },
      pods: { total: 5, running: 2, pending: 1, failed: 1, succeeded: 1, unknown: 0 },
      workloads: [{ kind: "Deployment", total: 2, desired: 3, ready: 2, unavailable: 1 }],
      warnings: ["ReplicaSet 摘要不可用。"],
    });
    vi.mocked(readKubeResourceList).mockImplementation(async (_cluster, resource) => ({
      items: resource.resource === "namespaces"
        ? [{ metadata: { name: "training" } }, { metadata: { name: "default" } }]
        : resource.resource === "events" ? [event]
        : resource.resource === "configmaps" ? [configMap]
        : resource.resource === "services" ? [service]
        : resource.resource === "deployments" ? [deployment]
        : resource.resource === "replicasets" ? [
          { metadata: { name: "trainer-api-old", annotations: { "deployment.kubernetes.io/revision": "1" }, ownerReferences: [{ kind: "Deployment", uid: "deployment-uid", controller: true }] }, spec: { template: { metadata: { labels: { app: "trainer-api" } }, spec: { containers: [{ name: "api", image: "trainer:v1" }] } } } },
          { metadata: { name: "trainer-api-new", annotations: { "deployment.kubernetes.io/revision": "2" }, ownerReferences: [{ kind: "Deployment", uid: "deployment-uid", controller: true }] }, spec: { template: { metadata: { labels: { app: "trainer-api" } }, spec: { containers: [{ name: "api", image: "trainer:v2" }] } } } },
          { metadata: { name: "unrelated", annotations: { "deployment.kubernetes.io/revision": "9" }, ownerReferences: [{ kind: "Deployment", uid: "other-deployment", controller: true }] }, spec: { template: { spec: { containers: [{ name: "api", image: "unrelated:v9" }] } } } },
        ]
        : resource.resource === "statefulsets" ? [statefulset]
        : resource.resource === "daemonsets" ? [daemonset]
        : resource.resource === "cronjobs" ? [cronjob]
        : resource.group === "metrics.k8s.io" && resource.resource === "nodes" ? [nodeMetrics]
        : resource.group === "metrics.k8s.io" && resource.resource === "pods" ? [podMetrics]
        : resource.resource === "nodes" ? [node]
        : [pod],
      continue_token: null,
      resource_version: "12",
    }));
    vi.mocked(readKubeResource).mockImplementation(async (_cluster, resource) =>
      resource.kind === "Deployment" ? deployment : resource.kind === "CronJob" ? cronjob
        : resource.kind === "StatefulSet" ? statefulset : resource.kind === "DaemonSet" ? daemonset
        : resource.kind === "Service" ? service
        : resource.kind === "ConfigMap" ? configMap
        : resource.kind === "Node" ? node : pod);
    vi.mocked(readKubePodLogs).mockResolvedValue({ logs: "step 1: ready\n" });
    vi.mocked(reviewKubeAccess).mockResolvedValue({ allowed: false, denied: true, reason: "RBAC: denied", evaluation_error: null });
    vi.mocked(reviewKubeRules).mockResolvedValue({
      resource_rules: [{ verbs: ["get", "list"], api_groups: [""], resources: ["pods"], resource_names: [] }],
      non_resource_rules: [], incomplete: false, evaluation_error: null,
    });
    vi.mocked(applyKubeResource).mockImplementation(async (_cluster, resource) => resource.kind === "Job" ? {
      apiVersion: "batch/v1", kind: "Job", metadata: { name: "nightly-test", namespace: "training" }, spec: {},
    } : pod);
    vi.mocked(deleteKubeResource).mockResolvedValue(undefined);
    vi.mocked(setKubeNodeScheduling).mockImplementation(async (_cluster, _name, unschedulable) => ({
      ...node, spec: { ...node.spec, unschedulable },
    }));
    vi.mocked(drainKubeNode).mockResolvedValue({ node: "worker-a", cordoned: true, evicted: ["training/workload"], skipped: [], blocked: [] });
  });

  it("loads the selected namespace and shows object details", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);

    const row = await screen.findByRole("row", { name: /trainer-7 training Running/ });
    expect(screen.getByRole("option", { name: /Pod · pods/ }).textContent).toContain("alias: po");
    expect(screen.getByRole("option", { name: /Pod · pods/ }).textContent).toContain("pp");
    expect(readKubeResourceList).toHaveBeenCalledWith("prod", resources[0], expect.objectContaining({ limit: 1000 }));
    expect(readKubeResourceList).toHaveBeenCalledWith("prod", resources[1], expect.objectContaining({ namespace: "training" }));
    fireEvent.change(screen.getByRole("combobox", { name: "命名空间" }), { target: { value: "default" } });
    await waitFor(() => expect(readKubeResourceList).toHaveBeenCalledWith(
      "prod", resources[1], expect.objectContaining({ namespace: "default" }),
    ));
    fireEvent.click(within(row).getByRole("button", { name: "trainer-7" }));
    const detail = await screen.findByRole("region", { name: "trainer-7 详情" });
    expect(detail.textContent).toContain('"phase": "Running"');
  });

  it("applies configured custom column width, alignment and visibility", async () => {
    const configuredResources = resources.map((resource) => resource.kind === "ConfigMap"
      ? {
        ...resource,
        columns: [
          { name: "NAME", path: "metadata.name", width: 24, align: "right", hidden: false },
          { name: "OWNER", path: "data.owner", hidden: true },
        ],
      }
      : resource) as unknown as ApiResource[];
    vi.mocked(readKubeResources).mockResolvedValue(configuredResources);
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), { target: { value: "core/v1/configmaps" } });
    const table = await screen.findByRole("region", { name: "Kubernetes 资源表格" });
    const nameHeader = within(table).getByRole("columnheader", { name: "NAME" });
    expect(nameHeader.style.width).toBe("24ch");
    expect(nameHeader.style.textAlign).toBe("right");
    expect(within(table).queryByRole("columnheader", { name: /OWNER/ })).toBeNull();
  });

  it("uses namespace-specific custom columns for the selected namespace", async () => {
    const configuredResources = resources.map((resource) => resource.kind === "ConfigMap"
      ? {
        ...resource,
        columns: [
          { name: "NAME", path: "metadata.name" },
          { name: "OWNER", path: "data.owner", namespace: "training" },
        ],
      }
      : resource) as unknown as ApiResource[];
    vi.mocked(readKubeResources).mockResolvedValue(configuredResources);
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), { target: { value: "core/v1/configmaps" } });
    const table = await screen.findByRole("region", { name: "Kubernetes 资源表格" });
    expect(within(table).getByRole("columnheader", { name: "OWNER" })).toBeTruthy();
    expect(within(table).queryByRole("columnheader", { name: "NAME" })).toBeNull();
    fireEvent.change(screen.getByRole("combobox", { name: "命名空间" }), { target: { value: "default" } });
    expect(await within(table).findByRole("columnheader", { name: "NAME" })).toBeTruthy();
    expect(within(table).queryByRole("columnheader", { name: "OWNER" })).toBeNull();
  });

  it("shows wide-only custom columns when the wide view is enabled", async () => {
    const configuredResources = resources.map((resource) => resource.kind === "ConfigMap"
      ? {
        ...resource,
        columns: [
          { name: "NAME", path: "metadata.name" },
          { name: "GPU", path: "data.gpu", wide: true },
          { name: "PIN", path: "data.model", wide: true, always_visible: true },
        ],
      }
      : resource) as unknown as ApiResource[];
    vi.mocked(readKubeResources).mockResolvedValue(configuredResources);
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), { target: { value: "core/v1/configmaps" } });
    const table = await screen.findByRole("region", { name: "Kubernetes 资源表格" });
    expect(within(table).queryByRole("columnheader", { name: "GPU" })).toBeNull();
    expect(within(table).getByRole("columnheader", { name: "PIN" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "宽表格" }));
    expect(within(table).getByRole("columnheader", { name: "GPU" })).toBeTruthy();
  });

  it("adds Kubernetes Pod wide columns to the default resource view", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    const table = screen.getByRole("region", { name: "Kubernetes 资源表格" });
    expect(within(table).queryByRole("columnheader", { name: "节点" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "宽表格" }));
    expect(within(table).getByRole("columnheader", { name: "节点" })).toBeTruthy();
    expect(within(table).getByRole("columnheader", { name: "Pod IP" })).toBeTruthy();
    expect(within(table).getByRole("columnheader", { name: "重启数" })).toBeTruthy();
  });

  it("sorts the loaded resource table by a column in both directions", async () => {
    vi.mocked(readKubeResourceList).mockImplementation(async (_cluster, resource) => ({
      items: resource.resource === "namespaces" ? [{ metadata: { name: "training" } }]
        : resource.resource === "pods" ? [
          { metadata: { name: "trainer-z", namespace: "training" }, status: { phase: "Running" } },
          { metadata: { name: "trainer-a", namespace: "training" }, status: { phase: "Pending" } },
        ] : [],
      continue_token: null,
      resource_version: "12",
    }));
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    const region = await screen.findByRole("region", { name: "Kubernetes 资源表格" });
    await screen.findByRole("row", { name: /trainer-z training Running/ });
    const rowNames = () => within(region).getAllByRole("row").slice(1).map((row) => row.textContent);
    expect(rowNames()[0]).toContain("trainer-z");

    fireEvent.click(screen.getByRole("button", { name: "按名称排序" }));
    expect(rowNames()[0]).toContain("trainer-a");
    expect(region.querySelector("th[aria-sort='ascending']")?.textContent).toContain("名称");

    fireEvent.click(screen.getByRole("button", { name: "按名称排序（升序）" }));
    expect(rowNames()[0]).toContain("trainer-z");
    expect(region.querySelector("th[aria-sort='descending']")?.textContent).toContain("名称");
  });

  it("renders custom resource columns supplied by the configured cluster", async () => {
    const configured = resources.map((resource) => resource.resource === "pods" ? {
      ...resource,
      columns: [
        { name: "NAME", path: ".metadata.name" },
        { name: "NODE", path: ".spec.nodeName" },
        { name: "IMAGE", path: ".spec.containers[0].image" },
      ],
    } : resource);
    vi.mocked(readKubeResources).mockResolvedValue(configured);
    vi.mocked(readKubeResourceList).mockImplementation(async (_cluster, resource) => ({
      items: resource.resource === "namespaces" ? [{ metadata: { name: "training" } }]
        : resource.resource === "pods" ? [{
          metadata: { name: "trainer-7", namespace: "training" },
          spec: { nodeName: "worker-a", containers: [{ image: "trainer:v2" }] },
        }]
        : [],
      continue_token: null,
      resource_version: "12",
    }));
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    const region = await screen.findByRole("region", { name: "Kubernetes 资源表格" });
    expect(await within(region).findByRole("row", { name: /trainer-7 worker-a trainer:v2/ })).toBeTruthy();
    expect(within(region).getByRole("button", { name: "按NODE排序" })).toBeTruthy();
    expect(within(region).queryByRole("button", { name: /按命名空间排序/ })).toBeNull();
  });

  it("keeps resource navigation history and returns to the previous resource", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7 training Running/ });
    const back = screen.getByRole("button", { name: "返回上一个资源" });
    expect(back.hasAttribute("disabled")).toBe(true);

    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), { target: { value: "core/v1/services" } });
    await screen.findByRole("row", { name: /trainer-service training/ });
    expect(back.hasAttribute("disabled")).toBe(false);
    fireEvent.click(back);
    await screen.findByRole("row", { name: /trainer-7 training Running/ });
    expect(back.hasAttribute("disabled")).toBe(true);
  });

  it("offers safe global search, refresh and help shortcuts", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7 training Running/ });
    fireEvent.keyDown(window, { key: "?" });
    expect(await screen.findByRole("dialog", { name: "键盘快捷键" })).toBeTruthy();
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "键盘快捷键" })).toBeNull());

    fireEvent.keyDown(window, { key: "/" });
    const search = screen.getByRole("textbox", { name: "当前列表搜索" });
    expect(document.activeElement).toBe(search);
    search.blur();
    const podListCalls = () => vi.mocked(readKubeResourceList).mock.calls.filter(([, resource]) => resource.resource === "pods").length;
    const previousCalls = podListCalls();
    fireEvent.keyDown(window, { key: "r" });
    await waitFor(() => expect(podListCalls()).toBeGreaterThan(previousCalls));
  });

  it("marks the current page and bulk deletes each selected object with its UID", async () => {
    const firstPod = { ...pod, metadata: { ...pod.metadata, uid: "pod-uid-7" } };
    const secondPod = {
      apiVersion: "v1", kind: "Pod",
      metadata: { name: "trainer-8", namespace: "training", uid: "pod-uid-8" },
      status: { phase: "Pending" },
    };
    vi.mocked(readKubeResourceList).mockImplementation(async (_cluster, resource) => ({
      items: resource.resource === "namespaces" ? [{ metadata: { name: "training" } }]
        : resource.resource === "pods" ? [firstPod, secondPod] : [],
      continue_token: null,
      resource_version: "12",
    }));
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-8 training Pending/ });
    fireEvent.click(screen.getByRole("checkbox", { name: "选择当前页资源" }));
    const bulkDelete = screen.getByRole("button", { name: "删除已选择（2）" });
    fireEvent.click(bulkDelete);

    await waitFor(() => expect(deleteKubeResource).toHaveBeenCalledTimes(2));
    expect(deleteKubeResource).toHaveBeenCalledWith("prod", resources[1], "trainer-7", "training", "pod-uid-7");
    expect(deleteKubeResource).toHaveBeenCalledWith("prod", resources[1], "trainer-8", "training", "pod-uid-8");
    expect(window.confirm).toHaveBeenCalledWith(expect.stringContaining("2 个 Kubernetes 对象"));
  });

  it("keeps selections across loaded Kubernetes API pages", async () => {
    const firstPod = { ...pod, metadata: { ...pod.metadata, uid: "pod-uid-page-1" } };
    const secondPod = {
      apiVersion: "v1", kind: "Pod",
      metadata: { name: "trainer-8", namespace: "training", uid: "pod-uid-page-2" },
      status: { phase: "Pending" },
    };
    vi.mocked(readKubeResourceList).mockImplementation(async (_cluster, resource, query) => {
      if (resource.resource === "namespaces") return {
        items: [{ metadata: { name: "training" } }], continue_token: null, resource_version: null,
      };
      if (resource.resource === "pods") return query?.continue_token ? {
        items: [secondPod], continue_token: null, resource_version: "13",
      } : { items: [firstPod], continue_token: "page-2", resource_version: "12" };
      return { items: [], continue_token: null, resource_version: null };
    });
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.click(screen.getByRole("checkbox", { name: "选择 trainer-7" }));
    fireEvent.click(screen.getByRole("button", { name: "加载更多" }));
    await screen.findByRole("row", { name: /trainer-8 training Pending/ });
    expect(screen.getByRole("button", { name: "删除已选择（1）" })).toBeTruthy();
    fireEvent.click(screen.getByRole("checkbox", { name: "选择 trainer-8" }));
    fireEvent.click(screen.getByRole("button", { name: "删除已选择（2）" }));
    await waitFor(() => expect(deleteKubeResource).toHaveBeenCalledTimes(2));
    expect(deleteKubeResource).toHaveBeenCalledWith("prod", resources[1], "trainer-7", "training", "pod-uid-page-1");
    expect(deleteKubeResource).toHaveBeenCalledWith("prod", resources[1], "trainer-8", "training", "pod-uid-page-2");
  });

  it("keeps failed bulk-delete objects selected for retry", async () => {
    const firstPod = { ...pod, metadata: { ...pod.metadata, uid: "pod-uid-7" } };
    const secondPod = {
      apiVersion: "v1", kind: "Pod",
      metadata: { name: "trainer-8", namespace: "training", uid: "pod-uid-8" },
      status: { phase: "Pending" },
    };
    vi.mocked(readKubeResourceList).mockImplementation(async (_cluster, resource) => ({
      items: resource.resource === "namespaces" ? [{ metadata: { name: "training" } }]
        : resource.resource === "pods" ? [firstPod, secondPod] : [],
      continue_token: null,
      resource_version: "12",
    }));
    vi.mocked(deleteKubeResource).mockImplementation(async (_cluster, _resource, name) => {
      if (name === "trainer-8") throw new Error("UID changed");
    });
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-8 training Pending/ });
    fireEvent.click(screen.getByRole("checkbox", { name: "选择当前页资源" }));
    fireEvent.click(screen.getByRole("button", { name: "删除已选择（2）" }));

    expect(await screen.findByText(/已删除 1 项；1 项失败：UID changed/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "删除已选择（1）" })).toBeTruthy();
    expect((screen.getByRole("checkbox", { name: "选择 trainer-8" }) as HTMLInputElement).checked).toBe(true);
    expect((screen.getByRole("checkbox", { name: "选择 trainer-7" }) as HTMLInputElement).checked).toBe(false);
  });

  it("checks the configured cluster credential permission through Kubernetes authorization", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    const row = await screen.findByRole("row", { name: /trainer-7 training Running/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-7" }));
    await screen.findByRole("region", { name: "trainer-7 详情" });
    fireEvent.change(screen.getByRole("combobox", { name: "RBAC 操作" }), { target: { value: "delete" } });
    fireEvent.click(screen.getByRole("button", { name: "检查当前权限" }));
    await waitFor(() => expect(reviewKubeAccess).toHaveBeenCalled());
    expect(await screen.findByText(/拒绝 delete pods\/trainer-7/)).toBeTruthy();
    expect(reviewKubeAccess).toHaveBeenCalledWith("prod", {
      verb: "delete", api_group: "", resource: "pods", namespace: "training", name: "trainer-7",
    });
  });

  it("lists effective RBAC rules for the selected object namespace", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    const row = await screen.findByRole("row", { name: /trainer-7 training Running/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-7" }));
    await screen.findByRole("region", { name: "trainer-7 详情" });
    fireEvent.click(screen.getByRole("button", { name: "列出命名空间规则" }));
    expect(await screen.findByText(/verbs: get, list · groups:/)).toBeTruthy();
    expect(reviewKubeRules).toHaveBeenCalledWith("prod", "training");
  });

  it("shows cluster-wide node, Pod and workload Pulses from the API", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.click(screen.getByRole("button", { name: /集群总览.*Pulses/ }));
    const summary = await screen.findByRole("region", { name: "集群状态总览" });
    expect(await within(summary).findByText(/Ready 1\/2.*不可调度 1/)).toBeTruthy();
    expect(within(summary).getByText(/Running 2.*Pending 1.*Failed 1.*Succeeded 1/)).toBeTruthy();
    expect(within(summary).getByText(/Deployment: Ready 2\/3.*不可用 1/)).toBeTruthy();
    expect(within(summary).getByRole("status").textContent).toContain("ReplicaSet 摘要不可用");
    expect(readKubePulses).toHaveBeenCalledWith("prod");
  });

  it("loads owner relationships for a selected object and exposes them as navigable resources", async () => {
    vi.mocked(readKubeXRay).mockResolvedValue({
      root: {
        relation: "root", parent: null, depth: 0, group: "core", version: "v1", resource: "pods", kind: "Pod",
        namespace: "training", name: "trainer-7", object: pod,
      },
      related: [{
        relation: "owned-by", parent: "core/v1/pods/training/trainer-7", depth: 1,
        group: "apps", version: "v1", resource: "replicasets", kind: "ReplicaSet",
        namespace: "training", name: "trainer-rs", object: { metadata: { name: "trainer-rs", namespace: "training" } },
      }],
      warnings: [],
    });
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    const row = await screen.findByRole("row", { name: /trainer-7 training Running/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-7" }));
    const detail = await screen.findByRole("region", { name: "trainer-7 详情" });
    fireEvent.change(within(detail).getByRole("combobox", { name: "XRay 深度" }), { target: { value: "2" } });
    fireEvent.click(within(detail).getByRole("button", { name: "展开关系" }));
    const related = await within(detail).findByRole("button", { name: /owned-by.*ReplicaSet.*trainer-rs/ });
    expect(readKubeXRay).toHaveBeenCalledWith("prod", resources[1], "trainer-7", "training", 2);
    fireEvent.click(related);
    await waitFor(() => expect(readKubeResource).toHaveBeenCalledWith(
      "prod", resources[5], "trainer-rs", "training",
    ));
  });

  it("shows Pods that use a selected ConfigMap", async () => {
    vi.mocked(readKubeUsedBy).mockResolvedValue({
      root: {
        relation: "root", parent: null, depth: 0, group: "core", version: "v1", resource: "configmaps", kind: "ConfigMap",
        namespace: "training", name: "model-config", object: configMap,
      },
      related: [{
        relation: "used-by", parent: "core/v1/configmaps/training/model-config", depth: 1,
        group: "core", version: "v1", resource: "pods", kind: "Pod", namespace: "training", name: "trainer-7", object: pod,
      }],
      warnings: [],
    });
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), { target: { value: "core/v1/configmaps" } });
    const row = await screen.findByRole("row", { name: /model-config/ });
    fireEvent.click(within(row).getByRole("button", { name: "model-config" }));
    const detail = await screen.findByRole("region", { name: "model-config 详情" });
    fireEvent.click(within(detail).getByRole("button", { name: "查看使用者" }));
    expect(await within(detail).findByRole("button", { name: "Pod/trainer-7 · training" })).toBeTruthy();
    expect(readKubeUsedBy).toHaveBeenCalledWith("prod", resources.find((resource) => resource.kind === "ConfigMap"), "model-config", "training");
  });

  it("loads node and Pod container metrics when the Metrics API is available", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.click(screen.getByRole("button", { name: "集群指标" }));
    const metrics = await screen.findByRole("region", { name: "集群指标" });
    expect(await within(metrics).findByText("worker-a")).toBeTruthy();
    expect(within(metrics).getByText("750m")).toBeTruthy();
    expect(within(metrics).getByText("1Gi")).toBeTruthy();
    expect(within(metrics).getByText("trainer-7")).toBeTruthy();
    expect(within(metrics).getByText("worker")).toBeTruthy();
    expect(within(metrics).getByText("125m")).toBeTruthy();
    expect(within(metrics).getByText("256Mi")).toBeTruthy();
    expect(readKubeResourceList).toHaveBeenCalledWith("prod", resources[11], expect.objectContaining({ limit: 1000 }));
    expect(readKubeResourceList).toHaveBeenCalledWith("prod", resources[12], expect.objectContaining({
      namespace: "training", limit: 1000,
    }));
  });

  it("explains when the Metrics API is missing", async () => {
    vi.mocked(readKubeResources).mockResolvedValue(resources.filter((resource) => resource.group !== "metrics.k8s.io"));
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.click(screen.getByRole("button", { name: "集群指标" }));
    expect(await screen.findByText(/节点指标：metrics\.k8s\.io API 不可用/)).toBeTruthy();
  });

  it("loads the next Kubernetes API page without losing the first page", async () => {
    const nextPod = { ...pod, metadata: { ...pod.metadata, name: "trainer-8" } };
    vi.mocked(readKubeResourceList).mockImplementation(async (_cluster, resource, query) => {
      if (resource.resource === "namespaces") return {
        items: [{ metadata: { name: "training" } }], continue_token: null, resource_version: null,
      };
      if (resource.resource === "pods") return query?.continue_token ? {
        items: [nextPod], continue_token: null, resource_version: "13",
      } : { items: [pod], continue_token: "page-2", resource_version: "12" };
      return { items: [], continue_token: null, resource_version: null };
    });
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    expect(await screen.findByRole("row", { name: /trainer-7/ })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "加载更多" }));
    expect(await screen.findByRole("row", { name: /trainer-8/ })).toBeTruthy();
    expect(screen.getByRole("row", { name: /trainer-7/ })).toBeTruthy();
    expect(readKubeResourceList).toHaveBeenLastCalledWith("prod", resources[1], expect.objectContaining({
      namespace: "training", limit: 200, continue_token: "page-2",
    }));
  });

  it("shows Kubernetes RBAC errors instead of looking like an empty resource list", async () => {
    vi.mocked(readKubeResourceList).mockImplementation(async (_cluster, resource) => {
      if (resource.resource === "namespaces") return {
        items: [{ metadata: { name: "training" } }], continue_token: null, resource_version: null,
      };
      throw new Error("Kubernetes API returned HTTP 403 Forbidden");
    });
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    expect((await screen.findByRole("alert")).textContent).toContain("403 Forbidden");
    expect(screen.queryByText("没有匹配的资源。")).toBeNull();
  });

  it("copies a selected object into sanitized YAML under a new name", async () => {
    const prompt = vi.spyOn(window, "prompt").mockReturnValue("trainer-copy");
    vi.mocked(readKubeResource).mockResolvedValue({
      ...pod,
      metadata: {
        ...pod.metadata,
        uid: "pod-uid",
        resourceVersion: "99",
        finalizers: ["cleanup.example.test"],
        ownerReferences: [{ name: "trainer-controller" }],
      },
    });
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    const row = await screen.findByRole("row", { name: /trainer-7 training Running/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-7" }));
    const detail = await screen.findByRole("region", { name: "trainer-7 详情" });
    fireEvent.click(within(detail).getByRole("button", { name: "复制为新 YAML" }));

    const editor = screen.getByRole("textbox", { name: "对象 YAML" }) as HTMLTextAreaElement;
    const manifest = JSON.parse(editor.value);
    expect(manifest.metadata.name).toBe("trainer-copy");
    expect(manifest.metadata.namespace).toBe("training");
    expect(manifest.status).toBeUndefined();
    expect(manifest.metadata.uid).toBeUndefined();
    expect(manifest.metadata.resourceVersion).toBeUndefined();
    expect(manifest.metadata.finalizers).toBeUndefined();
    expect(manifest.metadata.ownerReferences).toBeUndefined();
    fireEvent.click(screen.getByRole("button", { name: "应用 YAML" }));
    await waitFor(() => expect(applyKubeResource).toHaveBeenCalledWith(
      "prod", resources[1], "training", editor.value,
    ));
    prompt.mockRestore();
  });

  it("loads Kubernetes events for the selected object", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    const row = await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-7" }));
    expect(await screen.findByText("Successfully assigned trainer-7 to node-a")).toBeTruthy();
    expect(readKubeResourceList).toHaveBeenCalledWith("prod", resources[3], expect.objectContaining({
      namespace: "training",
      field_selector: "involvedObject.name=trainer-7",
    }));
  });

  it("shows a related-event RBAC failure instead of claiming there are no events", async () => {
    vi.mocked(readKubeResourceList).mockImplementation(async (_cluster, resource) => {
      if (resource.resource === "namespaces") return {
        items: [{ metadata: { name: "training" } }], continue_token: null, resource_version: null,
      };
      if (resource.resource === "events") throw new Error("Kubernetes API returned HTTP 403 Forbidden");
      return { items: resource.resource === "pods" ? [pod] : [], continue_token: null, resource_version: "12" };
    });
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    const row = await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-7" }));
    const eventsRegion = await screen.findByRole("region", { name: "相关事件" });
    await waitFor(() => {
      expect(eventsRegion.textContent).toContain("403 Forbidden");
      expect(eventsRegion.textContent).not.toContain("当前对象没有可见事件。");
    });
  });

  it("reads current or previous container logs with timestamps", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    const row = await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-7" }));
    await screen.findByRole("region", { name: "Pod 容器日志" });
    fireEvent.click(screen.getByRole("checkbox", { name: "上一个容器" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "时间戳" }));
    fireEvent.click(screen.getByRole("button", { name: "读取日志" }));
    expect(await screen.findByText("step 1: ready")).toBeTruthy();
    expect(readKubePodLogs).toHaveBeenCalledWith("prod", "training", "trainer-7", {
      container: "worker", all_containers: false, previous: true, timestamps: true, tail_lines: 500,
    });
  });

  it("reads logs from every container in the selected Pod", async () => {
    vi.mocked(readKubePodLogs).mockResolvedValueOnce({
      logs: "--- container: worker ---\nstep 1: ready\n--- container: sidecar ---\nmetrics endpoint ready\n",
    });
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    const row = await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-7" }));
    await screen.findByRole("region", { name: "Pod 容器日志" });
    fireEvent.click(screen.getByRole("checkbox", { name: "所有容器" }));
    expect((screen.getByRole("textbox", { name: "日志容器" }) as HTMLInputElement).disabled).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "读取日志" }));
    expect(await screen.findByText(/metrics endpoint ready/)).toBeTruthy();
    expect(readKubePodLogs).toHaveBeenCalledWith("prod", "training", "trainer-7", {
      container: undefined, all_containers: true, previous: false, timestamps: false, tail_lines: 500,
    });
  });

  it("opens and closes an authenticated HTTP preview through Pod port-forwarding", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    const row = await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-7" }));
    const detail = await screen.findByRole("region", { name: "trainer-7 详情" });
    fireEvent.change(within(detail).getByRole("spinbutton", { name: "Pod 远端 HTTP 端口" }), {
      target: { value: "8080" },
    });
    fireEvent.click(within(detail).getByRole("button", { name: "打开 HTTP 预览" }));
    const preview = await within(detail).findByTitle("Pod HTTP 端口转发预览");
    expect(preview.getAttribute("src")).toContain("/api/v1/clusters/prod/pods/training/trainer-7/port-forward/8080/http");
    fireEvent.click(within(detail).getByRole("button", { name: "关闭 HTTP 预览" }));
    expect(within(detail).queryByTitle("Pod HTTP 端口转发预览")).toBeNull();
  });

  it("opens an HTTP preview for a Service using its service port", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), {
      target: { value: "core/v1/services" },
    });
    const row = await screen.findByRole("row", { name: /trainer-service/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-service" }));
    const detail = await screen.findByRole("region", { name: "trainer-service 详情" });
    fireEvent.change(within(detail).getByRole("spinbutton", { name: "Service 远端 HTTP 端口" }), {
      target: { value: "80" },
    });
    fireEvent.click(within(detail).getByRole("button", { name: "打开 HTTP 预览" }));
    const preview = await within(detail).findByTitle("Service HTTP 端口转发预览");
    expect(preview.getAttribute("src")).toContain("/services/training/trainer-service/port-forward/80/http");
  });

  it("opens an HTTP preview for a Deployment and lets the backend select a ready Pod", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), {
      target: { value: "apps/v1/deployments" },
    });
    await waitFor(() => expect(readKubeResourceList).toHaveBeenCalledWith(
      "prod", resources[4], expect.objectContaining({ namespace: "training" }),
    ));
    const row = await screen.findByRole("row", { name: /trainer-api/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-api" }));
    const detail = await screen.findByRole("region", { name: "trainer-api 详情" });
    fireEvent.change(within(detail).getByRole("spinbutton", { name: "Deployment 远端 HTTP 端口" }), {
      target: { value: "8080" },
    });
    fireEvent.click(within(detail).getByRole("button", { name: "打开 HTTP 预览" }));
    const preview = await within(detail).findByTitle("Deployment HTTP 端口转发预览");
    expect(preview.getAttribute("src")).toContain("/deployments/training/trainer-api/port-forward/8080/http");
  });

  it("starts and stops Pod log following", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    const row = await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-7" }));
    await screen.findByRole("region", { name: "Pod 容器日志" });
    const follow = screen.getByRole("checkbox", { name: "持续跟随（2 秒轮询）" });
    fireEvent.click(follow);
    expect((follow as HTMLInputElement).checked).toBe(true);
    await waitFor(() => expect(readKubePodLogs).toHaveBeenCalledWith("prod", "training", "trainer-7", {
      container: "worker", all_containers: false, previous: false, timestamps: false, tail_lines: 500,
    }));
    fireEvent.click(follow);
    expect((follow as HTMLInputElement).checked).toBe(false);
  });

  it("scales a selected Deployment through the shared apply API", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), { target: { value: "apps/v1/deployments" } });
    const row = await screen.findByRole("row", { name: /trainer-api/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-api" }));
    fireEvent.change(await screen.findByRole("spinbutton", { name: "目标副本数" }), { target: { value: "3" } });
    fireEvent.click(screen.getByRole("button", { name: "应用副本数" }));
    await waitFor(() => {
      const [, resource, namespace, manifest] = vi.mocked(applyKubeResource).mock.calls.at(-1)!;
      expect(resource.resource).toBe("deployments");
      expect(namespace).toBe("training");
      const spec = JSON.parse(manifest).spec;
      expect(spec.replicas).toBe(3);
      expect(spec.selector.matchLabels.app).toBe("trainer-api");
      expect(spec.template.spec.containers[0].image).toBe("trainer:v1");
    });
  });

  it("restarts a selected Deployment by changing its pod template annotation", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), { target: { value: "apps/v1/deployments" } });
    const row = await screen.findByRole("row", { name: /trainer-api/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-api" }));
    fireEvent.click(await screen.findByRole("button", { name: "重启工作负载" }));
    await waitFor(() => {
      const [, resource, namespace, manifest] = vi.mocked(applyKubeResource).mock.calls.at(-1)!;
      expect(resource.resource).toBe("deployments");
      expect(namespace).toBe("training");
      const spec = JSON.parse(manifest).spec;
      expect(spec.selector.matchLabels.app).toBe("trainer-api");
      expect(spec.template.spec.containers[0].image).toBe("trainer:v1");
      expect(spec.template.metadata.annotations["kubectl.kubernetes.io/restartedAt"]).toMatch(/^\d{4}-\d{2}-\d{2}T/);
    });
  });

  it("scales a selected StatefulSet and preserves its service name and template", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), { target: { value: "apps/v1/statefulsets" } });
    const row = await screen.findByRole("row", { name: /worker-pool/ });
    fireEvent.click(within(row).getByRole("button", { name: "worker-pool" }));
    fireEvent.change(await screen.findByRole("spinbutton", { name: "目标副本数" }), { target: { value: "3" } });
    fireEvent.click(screen.getByRole("button", { name: "应用副本数" }));
    await waitFor(() => expect(applyKubeResource).toHaveBeenCalled());
    const [, resource, namespace, yaml] = vi.mocked(applyKubeResource).mock.calls.at(-1)!;
    const manifest = JSON.parse(yaml);
    expect(resource.resource).toBe("statefulsets");
    expect(namespace).toBe("training");
    expect(manifest.spec.replicas).toBe(3);
    expect(manifest.spec.serviceName).toBe("worker-pool");
    expect(manifest.spec.template.spec.containers[0].image).toBe("worker:v1");
  });

  it("restarts a selected DaemonSet by annotating its pod template", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), { target: { value: "apps/v1/daemonsets" } });
    const row = await screen.findByRole("row", { name: /node-agent/ });
    fireEvent.click(within(row).getByRole("button", { name: "node-agent" }));
    fireEvent.click(await screen.findByRole("button", { name: "重启工作负载" }));
    await waitFor(() => expect(applyKubeResource).toHaveBeenCalled());
    const [, resource, namespace, yaml] = vi.mocked(applyKubeResource).mock.calls.at(-1)!;
    const manifest = JSON.parse(yaml);
    expect(resource.resource).toBe("daemonsets");
    expect(namespace).toBe("training");
    expect(manifest.spec.template.metadata.annotations["kubectl.kubernetes.io/restartedAt"]).toMatch(/^\d{4}-\d{2}-\d{2}T/);
  });

  it("shows owned Deployment revisions and applies the selected old pod template", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), { target: { value: "apps/v1/deployments" } });
    const row = await screen.findByRole("row", { name: /trainer-api/ });
    fireEvent.click(within(row).getByRole("button", { name: "trainer-api" }));
    const detail = await screen.findByRole("region", { name: "trainer-api 详情" });
    fireEvent.click(within(detail).getByRole("button", { name: "查看发布历史" }));

    const history = await screen.findByRole("region", { name: "Deployment 发布历史" });
    expect(history.textContent).toContain("trainer-api-old");
    expect(history.textContent).not.toContain("unrelated");
    expect(readKubeResourceList).toHaveBeenCalledWith("prod", resources[5], expect.objectContaining({
      namespace: "training", label_selector: "app=trainer-api",
    }));
    fireEvent.click(within(history).getByRole("button", { name: "回滚到 revision 1" }));
    await waitFor(() => expect(applyKubeResource).toHaveBeenCalled());
    const [, resource, namespace, yaml] = vi.mocked(applyKubeResource).mock.calls.at(-1)!;
    const manifest = JSON.parse(yaml);
    expect(resource.resource).toBe("deployments");
    expect(namespace).toBe("training");
    expect(manifest.spec.template.spec.containers[0].image).toBe("trainer:v1");
  });

  it("triggers a CronJob as a one-off Job from its template", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), { target: { value: "batch/v1/cronjobs" } });
    const row = await screen.findByRole("row", { name: /nightly/ });
    fireEvent.click(within(row).getByRole("button", { name: "nightly" }));
    fireEvent.click(await screen.findByRole("button", { name: "触发一次" }));
    await waitFor(() => expect(applyKubeResource).toHaveBeenCalled());
    const [, resource, namespace, yaml] = vi.mocked(applyKubeResource).mock.calls.at(-1)!;
    const manifest = JSON.parse(yaml);
    expect(resource.resource).toBe("jobs");
    expect(namespace).toBe("training");
    expect(manifest.kind).toBe("Job");
    expect(manifest.metadata.name).toMatch(/^nightly-[a-f0-9]{10}$/);
    expect(manifest.metadata.ownerReferences[0].uid).toBe("cronjob-uid");
    expect(manifest.spec.template.spec.containers[0].image).toBe("worker:v1");
  });

  it("cordons and uncordons a Kubernetes node through the server operation", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), { target: { value: "core/v1/nodes" } });
    const row = await screen.findByRole("row", { name: /worker-a/ });
    fireEvent.click(within(row).getByRole("button", { name: "worker-a" }));
    fireEvent.click(await screen.findByRole("button", { name: "停止调度" }));
    await waitFor(() => expect(setKubeNodeScheduling).toHaveBeenCalledWith("prod", "worker-a", true));
    await screen.findByRole("button", { name: "恢复调度" });
    fireEvent.click(screen.getByRole("button", { name: "恢复调度" }));
    await waitFor(() => expect(setKubeNodeScheduling).toHaveBeenCalledWith("prod", "worker-a", false));
  });

  it("drains a selected node with explicit data-loss options", async () => {
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("combobox", { name: "Kubernetes 资源" }), { target: { value: "core/v1/nodes" } });
    const row = await screen.findByRole("row", { name: /worker-a/ });
    fireEvent.click(within(row).getByRole("button", { name: "worker-a" }));
    await screen.findByRole("button", { name: "停止调度" });
    fireEvent.click(screen.getByRole("checkbox", { name: "允许驱逐无控制器 Pod" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "允许删除 emptyDir 数据" }));
    fireEvent.click(await screen.findByRole("button", { name: "排空节点" }));
    await waitFor(() => expect(drainKubeNode).toHaveBeenCalledWith("prod", "worker-a", {
      force: true, delete_emptydir_data: true,
    }));
    expect(await screen.findByRole("region", { name: "worker-a 详情" })).toBeTruthy();
    expect(await screen.findByLabelText("节点排空结果")).toBeTruthy();
  });

  it("uses a native Kubernetes watch and merges streamed object changes", async () => {
    const changed = {
      ...pod,
      metadata: { ...pod.metadata, name: "trainer-8", resourceVersion: "13" },
    };
    vi.mocked(watchKubeResources).mockImplementation(async (_cluster, _resource, _query, onEvent, signal, onOpen) => {
      onOpen?.();
      onEvent({ type: "ADDED", object: changed });
      await new Promise<void>((resolve) => signal.addEventListener("abort", () => resolve(), { once: true }));
    });
    const view = render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.click(screen.getByRole("checkbox", { name: "Kubernetes 实时 watch" }));
    expect(await screen.findByRole("row", { name: /trainer-8/ })).toBeTruthy();
    expect(watchKubeResources).toHaveBeenCalledWith(
      "prod", resources[1], expect.objectContaining({ namespace: "training", resource_version: "12" }),
      expect.any(Function), expect.any(AbortSignal), expect.any(Function),
    );
    view.unmount();
  });

  it("refetches resources with label selectors", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("textbox", { name: "标签选择器" }), { target: { value: "app=trainer" } });
    fireEvent.click(screen.getByRole("button", { name: "筛选" }));
    await waitFor(() => expect(readKubeResourceList).toHaveBeenLastCalledWith(
      "prod", resources[1], expect.objectContaining({ namespace: "training", label_selector: "app=trainer" }),
    ));
  });

  it("applies edited YAML through the Kubernetes resource API", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" />);
    await screen.findByRole("row", { name: /trainer-7/ });
    fireEvent.change(screen.getByRole("textbox", { name: "对象 YAML" }), {
      target: { value: "apiVersion: v1\nkind: Pod\nmetadata:\n  name: trainer-7\n" },
    });
    fireEvent.click(screen.getByRole("button", { name: "应用 YAML" }));
    await waitFor(() => expect(applyKubeResource).toHaveBeenCalledWith(
      "prod", resources[1], "training", "apiVersion: v1\nkind: Pod\nmetadata:\n  name: trainer-7\n",
    ));
  });

  it("keeps write controls disabled in read-only mode", async () => {
    render(<KubernetesConsole cluster="prod" defaultNamespace="training" readOnly />);
    await screen.findByRole("row", { name: /trainer-7/ });
    expect((screen.getByRole("button", { name: "应用 YAML" }) as HTMLButtonElement).disabled).toBe(true);
  });
});
