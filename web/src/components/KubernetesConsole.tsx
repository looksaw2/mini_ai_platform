import { Box, Gauge, RefreshCw, RotateCw, Search, X } from "lucide-react";
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { applyKubeResource, deleteKubeResource, drainKubeNode, kubePortForwardHttpUrl, readKubePodLogs, readKubePulses, readKubeResource, readKubeResourceList, readKubeResources, readKubeUsedBy, readKubeXRay, reviewKubeAccess, reviewKubeRules, setKubeNodeScheduling, watchKubeResources } from "../api";
import type { AccessReviewResponse, AccessRulesResponse, ApiResource, PulseResponse, ResourcePage, XRayObject, XRayResponse } from "../api-types";
import { Button, Select, fieldClass } from "./ui/Controls";

const PodRemoteTerminal = lazy(() => import("./PodRemoteTerminal").then((module) => ({ default: module.PodRemoteTerminal })));

const resourceId = (resource: ApiResource) => `${resource.group}/${resource.version}/${resource.resource}`;
const metadataOf = (item: Record<string, unknown>) => {
  const value = item.metadata;
  return value && typeof value === "object" ? value as Record<string, unknown> : {};
};
const objectKey = (item: Record<string, unknown>) => {
  const metadata = metadataOf(item);
  return `${String(metadata.namespace ?? "")}/${String(metadata.name ?? "")}`;
};
function copyManifestForYaml(item: Record<string, unknown>, name: string) {
  const manifest = JSON.parse(JSON.stringify(item)) as Record<string, unknown>;
  delete manifest.status;
  const metadata = metadataOf(manifest);
  metadata.name = name;
  for (const field of [
    "creationTimestamp", "deletionTimestamp", "deletionGracePeriodSeconds", "generation",
    "finalizers", "managedFields", "ownerReferences", "resourceVersion", "selfLink", "uid",
  ]) delete metadata[field];
  return JSON.stringify(manifest, null, 2);
}
const textAt = (item: Record<string, unknown>, path: string[]): string => {
  let value: unknown = item;
  for (const key of path) {
    if (!value || typeof value !== "object") return "";
    value = (value as Record<string, unknown>)[key];
  }
  return typeof value === "string" ? value : "";
};
function resourceColumnValue(item: Record<string, unknown>, path: string): string {
  let value: unknown = item;
  for (const component of path.replace(/^\./, "").split(".")) {
    if (!component) return "-";
    const fieldEnd = component.indexOf("[") >= 0 ? component.indexOf("[") : component.length;
    const field = component.slice(0, fieldEnd);
    if (field) {
      if (!value || typeof value !== "object") return "-";
      value = (value as Record<string, unknown>)[field];
    }
    let rest = component.slice(fieldEnd);
    while (rest) {
      const match = /^\[(\d+)\]/.exec(rest);
      if (!match || !Array.isArray(value)) return "-";
      value = value[Number(match[1])];
      rest = rest.slice(match[0].length);
    }
  }
  if (value === undefined || value === null) return "-";
  if (typeof value === "string" || typeof value === "number" || typeof value === "boolean") return String(value);
  return JSON.stringify(value);
}
type DeploymentRevision = {
  revision: number;
  name: string;
  changeCause: string;
  podTemplate: Record<string, unknown>;
};
function deploymentRevisions(items: Record<string, unknown>[], deploymentUid: string): DeploymentRevision[] {
  return items.flatMap((item) => {
    const metadata = metadataOf(item);
    const owners = Array.isArray(metadata.ownerReferences) ? metadata.ownerReferences : [];
    const isOwned = owners.some((owner) => owner && typeof owner === "object"
      && (owner as Record<string, unknown>).kind === "Deployment"
      && (owner as Record<string, unknown>).uid === deploymentUid
      && (owner as Record<string, unknown>).controller === true);
    const annotations = metadata.annotations && typeof metadata.annotations === "object"
      ? metadata.annotations as Record<string, unknown> : {};
    const revision = Number(annotations["deployment.kubernetes.io/revision"]);
    const spec = item.spec && typeof item.spec === "object" ? item.spec as Record<string, unknown> : {};
    const template = spec.template;
    if (!isOwned || !Number.isSafeInteger(revision) || revision < 1 || !template || typeof template !== "object") return [];
    return [{
      revision,
      name: String(metadata.name ?? "ReplicaSet"),
      changeCause: typeof annotations["kubernetes.io/change-cause"] === "string"
        ? annotations["kubernetes.io/change-cause"] as string : "<none>",
      podTemplate: template as Record<string, unknown>,
    }];
  }).sort((left, right) => left.revision - right.revision);
}
function labelSelectorFromMatchLabels(value: unknown): string | undefined {
  if (!value || typeof value !== "object") return undefined;
  const pairs = Object.entries(value as Record<string, unknown>)
    .filter((entry): entry is [string, string] => typeof entry[1] === "string")
    .map(([key, label]) => `${key}=${label}`)
    .sort();
  return pairs.length > 0 ? pairs.join(",") : undefined;
}

async function readAllMetricItems(
  cluster: string,
  resource: ApiResource,
  namespace?: string,
): Promise<Record<string, unknown>[]> {
  const items: Record<string, unknown>[] = [];
  let continueToken: string | undefined;
  do {
    const page = await readKubeResourceList(cluster, resource, {
      namespace: resource.namespaced ? namespace : undefined,
      limit: 1000,
      continue_token: continueToken,
    });
    items.push(...page.items);
    continueToken = page.continue_token ?? undefined;
  } while (continueToken);
  return items;
}

function ClusterMetrics({ cluster, resources, namespace, revision, onRefresh }: {
  cluster: string;
  resources: ApiResource[];
  namespace: string;
  revision: number;
  onRefresh: () => void;
}) {
  const [nodeMetrics, setNodeMetrics] = useState<Record<string, unknown>[]>([]);
  const [podMetrics, setPodMetrics] = useState<Record<string, unknown>[]>([]);
  const [nodeError, setNodeError] = useState("");
  const [podError, setPodError] = useState("");
  const [loading, setLoading] = useState(true);
  const nodeResource = resources.find((entry) => entry.group === "metrics.k8s.io" && entry.resource === "nodes");
  const podResource = resources.find((entry) => entry.group === "metrics.k8s.io" && entry.resource === "pods");

  useEffect(() => {
    let live = true;
    setLoading(true);
    const load = async (resource: ApiResource | undefined, selectedNamespace?: string) => {
      if (!resource) return { items: [], error: "metrics.k8s.io API 不可用；请检查 Metrics Server 和 discovery 权限。" };
      if (!resource.verbs.includes("list")) return { items: [], error: "当前 Kubernetes 凭证没有 list 指标的权限。" };
      try {
        return { items: await readAllMetricItems(cluster, resource, selectedNamespace), error: "" };
      } catch (reason) {
        return {
          items: [],
          error: reason instanceof Error ? reason.message : "读取 Kubernetes 指标失败。",
        };
      }
    };
    void Promise.all([
      load(nodeResource),
      load(podResource, namespace || undefined),
    ]).then(([nodes, pods]) => {
      if (!live) return;
      setNodeMetrics(nodes.items);
      setPodMetrics(pods.items);
      setNodeError(nodes.error);
      setPodError(pods.error);
      setLoading(false);
    });
    return () => { live = false; };
  }, [cluster, namespace, nodeResource, podResource, revision]);

  return <section className="space-y-3 rounded-xl border border-line bg-canvas/60 p-3 sm:p-4" aria-label="集群指标">
    <div className="flex flex-wrap items-center justify-between gap-3">
      <div>
        <h3 className="font-semibold">集群资源指标</h3>
        <p className="text-xs text-muted">CPU 与内存用量来自 Kubernetes Metrics API；Pod 指标跟随当前命名空间。</p>
      </div>
      <Button type="button" compact variant="outline" disabled={loading} onClick={onRefresh}>
        <RefreshCw aria-hidden="true" className={`size-3.5 ${loading ? "motion-safe:animate-spin" : ""}`} />刷新指标
      </Button>
    </div>
    {loading && <p role="status" className="text-xs text-muted">正在读取 metrics.k8s.io…</p>}
    {!loading && <div className="grid gap-4 xl:grid-cols-2">
      <section className="space-y-2" aria-label="节点指标">
        <h4 className="text-sm font-semibold">节点</h4>
        {nodeError ? <p role="status" className="text-xs text-rose-700">节点指标：{nodeError}</p> : nodeMetrics.length === 0
          ? <p className="text-xs text-muted">没有可见的节点指标。</p>
          : <div className="overflow-x-auto rounded-lg border border-line bg-white"><table className="w-full text-left text-xs">
            <thead className="border-b border-line bg-canvas text-muted"><tr><th className="px-3 py-2">节点</th><th className="px-3 py-2">CPU</th><th className="px-3 py-2">内存</th></tr></thead>
            <tbody className="divide-y divide-line">{nodeMetrics.map((item, index) => <tr key={`${String(metadataOf(item).name ?? "node")}-${index}`}>
              <th className="px-3 py-2 font-medium">{String(metadataOf(item).name ?? "-")}</th>
              <td className="px-3 py-2">{textAt(item, ["usage", "cpu"]) || "-"}</td>
              <td className="px-3 py-2">{textAt(item, ["usage", "memory"]) || "-"}</td>
            </tr>)}</tbody>
          </table></div>}
      </section>
      <section className="space-y-2" aria-label="Pod 容器指标">
        <h4 className="text-sm font-semibold">Pod 容器</h4>
        {podError ? <p role="status" className="text-xs text-rose-700">Pod 指标：{podError}</p> : podMetrics.length === 0
          ? <p className="text-xs text-muted">当前命名空间没有可见的 Pod 指标。</p>
          : <div className="overflow-x-auto rounded-lg border border-line bg-white"><table className="w-full text-left text-xs">
            <thead className="border-b border-line bg-canvas text-muted"><tr><th className="px-3 py-2">Pod</th><th className="px-3 py-2">容器</th><th className="px-3 py-2">CPU</th><th className="px-3 py-2">内存</th></tr></thead>
            <tbody className="divide-y divide-line">{podMetrics.flatMap((item, itemIndex) => {
              const metadata = metadataOf(item);
              const entries = Array.isArray(item.containers) ? item.containers : [];
              return entries.map((container, containerIndex) => {
                const fields = container && typeof container === "object" ? container as Record<string, unknown> : {};
                const usage = fields.usage && typeof fields.usage === "object" ? fields.usage as Record<string, unknown> : {};
                return <tr key={`${String(metadata.name ?? "pod")}-${String(fields.name ?? containerIndex)}-${itemIndex}`}>
                  <th className="px-3 py-2 font-medium">{String(metadata.name ?? "-")}</th>
                  <td className="px-3 py-2">{String(fields.name ?? "-")}</td>
                  <td className="px-3 py-2">{typeof usage.cpu === "string" ? usage.cpu : "-"}</td>
                  <td className="px-3 py-2">{typeof usage.memory === "string" ? usage.memory : "-"}</td>
                </tr>;
              });
            })}</tbody>
          </table></div>}
      </section>
    </div>}
  </section>;
}

function ClusterPulses({ cluster, revision, refreshIntervalMs, onRefresh }: {
  cluster: string;
  revision: number;
  refreshIntervalMs: number;
  onRefresh: () => void;
}) {
  const [pulses, setPulses] = useState<PulseResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [tick, setTick] = useState(0);
  useEffect(() => {
    if (refreshIntervalMs < 1000) return;
    const timer = window.setInterval(() => setTick((value) => value + 1), refreshIntervalMs);
    return () => window.clearInterval(timer);
  }, [refreshIntervalMs]);
  useEffect(() => {
    let live = true;
    setLoading(true);
    setError("");
    void readKubePulses(cluster).then((result) => {
      if (live) setPulses(result);
    }).catch((reason: unknown) => {
      if (live) {
        setPulses(null);
        setError(reason instanceof Error ? reason.message : "读取集群状态失败。");
      }
    }).finally(() => { if (live) setLoading(false); });
    return () => { live = false; };
  }, [cluster, revision, tick]);

  return <section className="space-y-3 rounded-xl border border-line bg-canvas/60 p-3 sm:p-4" aria-label="集群状态总览">
    <div className="flex flex-wrap items-center justify-between gap-3">
      <div>
        <h3 className="font-semibold">集群状态总览 · Pulses</h3>
        <p className="text-xs text-muted">节点、Pod 和主要工作负载的实时状态摘要。</p>
      </div>
      <Button type="button" compact variant="outline" disabled={loading} onClick={onRefresh}>
        <RefreshCw aria-hidden="true" className={`size-3.5 ${loading ? "motion-safe:animate-spin" : ""}`} />刷新总览
      </Button>
    </div>
    {loading && <p role="status" className="text-xs text-muted">正在汇总 Kubernetes 状态…</p>}
    {error && <p role="alert" className="text-xs text-rose-700">{error}</p>}
    {!loading && pulses && <>
      <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-3">
        <div className="rounded-lg border border-line bg-white p-3 text-sm">
          <h4 className="text-xs font-semibold text-muted">Nodes</h4>
          {pulses.nodes ? <p className="mt-1">Ready {pulses.nodes.ready}/{pulses.nodes.total} · 不可调度 {pulses.nodes.unschedulable}</p>
            : <p className="mt-1 text-muted">节点摘要不可用</p>}
        </div>
        <div className="rounded-lg border border-line bg-white p-3 text-sm">
          <h4 className="text-xs font-semibold text-muted">Pods</h4>
          {pulses.pods ? <p className="mt-1">Running {pulses.pods.running} · Pending {pulses.pods.pending} · Failed {pulses.pods.failed} · Succeeded {pulses.pods.succeeded} · Unknown {pulses.pods.unknown}</p>
            : <p className="mt-1 text-muted">Pod 摘要不可用</p>}
        </div>
        <div className="rounded-lg border border-line bg-white p-3 text-sm sm:col-span-2 xl:col-span-1">
          <h4 className="text-xs font-semibold text-muted">工作负载可用副本</h4>
          {pulses.workloads.length === 0 ? <p className="mt-1 text-muted">没有可见的工作负载摘要。</p>
            : <ul className="mt-1 space-y-1">{pulses.workloads.map((workload) => <li key={workload.kind}>
              {workload.kind}: Ready {workload.ready}/{workload.desired} · 不可用 {workload.unavailable} · 对象 {workload.total}
            </li>)}</ul>}
        </div>
      </div>
      {pulses.warnings.map((warning) => <p key={warning} role="status" className="text-xs text-amber-700">{warning}</p>)}
    </>}
  </section>;
}

export function KubernetesConsole({ cluster, defaultNamespace, refreshIntervalMs = 0, readOnly = false }: {
  cluster: string;
  defaultNamespace?: string | null;
  refreshIntervalMs?: number;
  readOnly?: boolean;
}) {
  const [resources, setResources] = useState<ApiResource[]>([]);
  const [active, setActive] = useState<ApiResource | null>(null);
  const [resourceHistory, setResourceHistory] = useState<string[]>([]);
  const [namespaces, setNamespaces] = useState<string[]>([]);
  const [namespace, setNamespace] = useState(defaultNamespace ?? "");
  const [selector, setSelector] = useState("");
  const [fieldSelector, setFieldSelector] = useState("");
  const [appliedSelector, setAppliedSelector] = useState("");
  const [appliedFieldSelector, setAppliedFieldSelector] = useState("");
  const [page, setPage] = useState<ResourcePage | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [search, setSearch] = useState("");
  const [sort, setSort] = useState<{ path: string; direction: "asc" | "desc" } | null>(null);
  const [wideView, setWideView] = useState(false);
  const [keyboardHelpOpen, setKeyboardHelpOpen] = useState(false);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const [selected, setSelected] = useState<Record<string, unknown> | null>(null);
  const [marked, setMarked] = useState<Record<string, Record<string, unknown>>>({});
  const [xray, setXray] = useState<XRayResponse | null>(null);
  const [xrayDepth, setXrayDepth] = useState(3);
  const [xrayLoading, setXrayLoading] = useState(false);
  const [xrayError, setXrayError] = useState("");
  const [usedBy, setUsedBy] = useState<XRayResponse | null>(null);
  const [usedByLoading, setUsedByLoading] = useState(false);
  const [usedByError, setUsedByError] = useState("");
  const [accessVerb, setAccessVerb] = useState("get");
  const [accessReview, setAccessReview] = useState<AccessReviewResponse | null>(null);
  const [accessReviewLoading, setAccessReviewLoading] = useState(false);
  const [accessReviewError, setAccessReviewError] = useState("");
  const [accessRules, setAccessRules] = useState<AccessRulesResponse | null>(null);
  const [accessRulesLoading, setAccessRulesLoading] = useState(false);
  const [accessRulesError, setAccessRulesError] = useState("");
  const [objectEvents, setObjectEvents] = useState<Record<string, unknown>[]>([]);
  const [objectEventsError, setObjectEventsError] = useState("");
  const [container, setContainer] = useState("");
  const [allContainers, setAllContainers] = useState(false);
  const [portForwardPort, setPortForwardPort] = useState("8080");
  const [portForwardPreview, setPortForwardPreview] = useState("");
  const [scaleReplicas, setScaleReplicas] = useState(1);
  const [deploymentHistory, setDeploymentHistory] = useState<DeploymentRevision[] | null>(null);
  const [previousLogs, setPreviousLogs] = useState(false);
  const [timestampLogs, setTimestampLogs] = useState(false);
  const [podLogs, setPodLogs] = useState("");
  const [logsRead, setLogsRead] = useState(false);
  const [followLogs, setFollowLogs] = useState(false);
  const [watchEnabled, setWatchEnabled] = useState(false);
  const [watchConnected, setWatchConnected] = useState(false);
  const [drainForce, setDrainForce] = useState(false);
  const [drainDeleteEmptyDir, setDrainDeleteEmptyDir] = useState(false);
  const [drainReport, setDrainReport] = useState<Record<string, unknown> | null>(null);
  const [logLoading, setLogLoading] = useState(false);
  const [logError, setLogError] = useState("");
  const logRequestActive = useRef(false);
  const [successMessage, setSuccessMessage] = useState("");
  const [yamlText, setYamlText] = useState("");
  const [writing, setWriting] = useState(false);
  const [revision, setRevision] = useState(0);
  const [metricsOpen, setMetricsOpen] = useState(false);
  const [metricsRevision, setMetricsRevision] = useState(0);
  const [pulsesOpen, setPulsesOpen] = useState(false);
  const [pulsesRevision, setPulsesRevision] = useState(0);

  useEffect(() => {
    let live = true;
    setResourceHistory([]);
    void readKubeResources(cluster).then((found) => {
      if (!live) return;
      setResources(found);
      setActive(found.find((entry) => entry.group === "core" && entry.resource === "pods") ?? found[0] ?? null);
    }).catch((reason: unknown) => {
      if (live) setError(reason instanceof Error ? reason.message : "无法读取 Kubernetes API 资源。");
    });
    return () => { live = false; };
  }, [cluster]);

  const namespaceResource = useMemo(() => resources.find((entry) =>
    entry.group === "core" && entry.resource === "namespaces"), [resources]);
  const jobsResource = useMemo(() => resources.find((entry) =>
    entry.kind === "Job" && entry.group === "batch"), [resources]);
  useEffect(() => {
    if (!namespaceResource) return;
    let live = true;
    void readKubeResourceList(cluster, namespaceResource, { limit: 1000 }).then((result) => {
      if (!live) return;
      setNamespaces(result.items.map((item) => String(metadataOf(item).name ?? "")).filter(Boolean).sort());
    }).catch(() => {
      if (live) setNamespaces(defaultNamespace ? [defaultNamespace] : []);
    });
    return () => { live = false; };
  }, [cluster, namespaceResource, defaultNamespace]);

  const refresh = useCallback(async () => {
    if (!active) return;
    setLoading(true);
    setError("");
    try {
      const result = await readKubeResourceList(cluster, active, {
        namespace: active.namespaced && namespace ? namespace : undefined,
        label_selector: appliedSelector || undefined,
        field_selector: appliedFieldSelector || undefined,
        limit: 200,
      });
      setPage(result);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "资源读取失败。");
      setPage(null);
    } finally {
      setLoading(false);
    }
  }, [active, appliedFieldSelector, appliedSelector, cluster, namespace]);

  useEffect(() => { void refresh(); }, [refresh, revision]);
  useEffect(() => { setMarked({}); }, [active, cluster, namespace]);
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        if (keyboardHelpOpen) setKeyboardHelpOpen(false);
        else if (selected) setSelected(null);
        else if (document.activeElement === searchInputRef.current) setSearch("");
        return;
      }
      const target = event.target;
      if (target instanceof HTMLElement && (target.isContentEditable
        || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName))) return;
      if (event.ctrlKey || event.metaKey || event.altKey) return;
      if (event.key === "/") {
        event.preventDefault();
        searchInputRef.current?.focus();
      } else if (event.key === "?") {
        setKeyboardHelpOpen((open) => !open);
      } else if (event.key.toLowerCase() === "r") {
        event.preventDefault();
        setRevision((value) => value + 1);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [keyboardHelpOpen, selected]);
  useEffect(() => {
    if (!watchEnabled || !active?.verbs.includes("watch") || !page?.resource_version) {
      setWatchConnected(false);
      return;
    }
    let live = true;
    const controller = new AbortController();
    let cursor = page.resource_version;
    const query = {
      namespace: active.namespaced && namespace ? namespace : undefined,
      label_selector: appliedSelector || undefined,
      field_selector: appliedFieldSelector || undefined,
    };
    setWatchConnected(false);
    const keyOf = (item: Record<string, unknown>) => {
      const metadata = metadataOf(item);
      return `${String(metadata.namespace ?? "")}/${String(metadata.name ?? "")}`;
    };
    const connect = async () => {
      while (live) {
        try {
          await watchKubeResources(cluster, active, { ...query, resource_version: cursor }, (event) => {
            if (event.type === "ERROR") {
              const message = typeof event.object.message === "string" ? event.object.message : "Kubernetes watch 返回错误。";
              throw new Error(message);
            }
            const metadata = metadataOf(event.object);
            if (typeof metadata.resourceVersion === "string") cursor = metadata.resourceVersion;
            if (event.type === "BOOKMARK") return;
            setPage((current) => {
              if (!current) return current;
              const key = keyOf(event.object);
              const items = current.items.filter((item) => keyOf(item) !== key);
              if (event.type !== "DELETED") items.push(event.object);
              return { ...current, items };
            });
          }, controller.signal, () => setWatchConnected(true));
          if (live) await new Promise((resolve) => window.setTimeout(resolve, 1_000));
        } catch (reason) {
          if (!live || controller.signal.aborted) return;
          setError(reason instanceof Error ? reason.message : "Kubernetes watch 中断。");
          setWatchEnabled(false);
          return;
        }
      }
    };
    void connect();
    return () => {
      live = false;
      controller.abort();
    };
  }, [active, appliedFieldSelector, appliedSelector, cluster, namespace, page?.resource_version, watchEnabled]);
  useEffect(() => {
    if (!active) return;
    const apiVersion = active.group === "core" ? active.version : `${active.group}/${active.version}`;
    setYamlText(JSON.stringify({ apiVersion, kind: active.kind, metadata: { name: "example" } }, null, 2));
  }, [active]);
  useEffect(() => {
    if (refreshIntervalMs < 1000) return;
    let active = true;
    let timer = 0;
    const poll = () => {
      timer = window.setTimeout(async () => {
        await refresh();
        if (active) poll();
      }, refreshIntervalMs);
    };
    poll();
    return () => { active = false; window.clearTimeout(timer); };
  }, [refresh, refreshIntervalMs]);

  useEffect(() => {
    const selectedMetadata = selected ? metadataOf(selected) : null;
    const name = typeof selectedMetadata?.name === "string" ? selectedMetadata.name : "";
    const eventResource = resources.find((entry) => entry.group === "core" && entry.resource === "events");
    if (!name || !eventResource) {
      setObjectEvents([]);
      setObjectEventsError("");
      return;
    }
    let live = true;
    setObjectEventsError("");
    const objectNamespace = typeof selectedMetadata?.namespace === "string" ? selectedMetadata.namespace : undefined;
    void readKubeResourceList(cluster, eventResource, {
      namespace: eventResource.namespaced ? objectNamespace : undefined,
      field_selector: `involvedObject.name=${name}`,
      limit: 100,
    }).then((result) => {
      if (live) setObjectEvents(result.items);
    }).catch((reason: unknown) => {
      if (live) {
        setObjectEvents([]);
        setObjectEventsError(reason instanceof Error ? reason.message : "Kubernetes Event 读取失败。");
      }
    });
    return () => { live = false; };
  }, [cluster, resources, selected]);

  const visibleItems = (page?.items ?? []).filter((item) => {
    const name = String(metadataOf(item).name ?? "");
    const ns = String(metadataOf(item).namespace ?? "");
    return `${name} ${ns} ${textAt(item, ["status", "phase"])}`.toLowerCase().includes(search.toLowerCase());
  }).slice().sort((left, right) => {
    if (!sort) return 0;
    const valueAt = (item: Record<string, unknown>) => {
      const value = resourceColumnValue(item, sort.path);
      return value === "-" ? null : value;
    };
    const leftValue = valueAt(left);
    const rightValue = valueAt(right);
    if (leftValue === null) return rightValue === null ? 0 : 1;
    if (rightValue === null) return -1;
    const comparison = leftValue.localeCompare(rightValue, undefined, { numeric: true, sensitivity: "base" });
    return sort.direction === "asc" ? comparison : -comparison;
  });
  const sortButton = (path: string, label: string) => <button type="button"
    aria-label={`按${label}排序${sort?.path === path ? (sort.direction === "asc" ? "（升序）" : "（降序）") : ""}`}
    onClick={() => setSort((current) => current?.path === path
      ? { path, direction: current.direction === "asc" ? "desc" : "asc" }
      : { path, direction: "asc" })}
    className="rounded text-left hover:text-ink focus-visible:outline-forest">
    {label}{sort?.path === path ? (sort.direction === "asc" ? " ↑" : " ↓") : ""}
  </button>;
  const namespaceColumns = active?.namespaced && namespace
    ? active.columns?.filter((column) => column.namespace === namespace) ?? []
    : [];
  const configuredColumns = namespaceColumns.length > 0
    ? namespaceColumns
    : active?.columns?.filter((column) => column.namespace == null) ?? [];
  const defaultWideColumns: Array<{ title: string; path: string }> = active?.kind === "Pod"
    ? [
      { title: "节点", path: "spec.nodeName" },
      { title: "Pod IP", path: "status.podIP" },
      { title: "重启数", path: "status.containerStatuses[0].restartCount" },
    ]
    : active?.kind === "Service"
      ? [
        { title: "类型", path: "spec.type" },
        { title: "Cluster IP", path: "spec.clusterIP" },
        { title: "端口", path: "spec.ports[0].port" },
      ]
      : active && ["Deployment", "StatefulSet", "ReplicaSet", "DaemonSet"].includes(active.kind)
        ? [
          { title: "就绪副本", path: "status.readyReplicas" },
          { title: "更新副本", path: "status.updatedReplicas" },
          { title: "可用副本", path: "status.availableReplicas" },
        ]
        : active?.kind === "Node"
          ? [
            { title: "Kubelet", path: "status.nodeInfo.kubeletVersion" },
            { title: "CPU", path: "status.capacity.cpu" },
            { title: "内存", path: "status.capacity.memory" },
          ]
          : [
            { title: "UID", path: "metadata.uid" },
            { title: "标签", path: "metadata.labels" },
          ];
  const tableColumns: Array<{ title: string; path: string; width?: number; align?: "left" | "center" | "right" }> = configuredColumns.length
    ? [
      ...configuredColumns.filter((column) => !column.hidden
        && (!column.wide || wideView || column.always_visible)).map((column) => ({
      title: column.name,
      path: column.path,
      width: column.width ?? undefined,
      align: column.align ?? "left",
      })),
      ...(wideView ? defaultWideColumns.filter((column) => !configuredColumns.some((configured) =>
        configured.name === column.title || configured.path.replace(/^\./, "") === column.path)) : []),
    ]
    : [
      { title: "名称", path: "metadata.name" },
      { title: "命名空间", path: "metadata.namespace" },
      { title: "状态", path: "status.phase" },
      { title: "创建时间", path: "metadata.creationTimestamp" },
      ...(wideView ? defaultWideColumns : []),
    ];
  const nodeUnschedulable = selected?.spec !== null && typeof selected?.spec === "object"
    && (selected.spec as Record<string, unknown>).unschedulable === true;
  const allVisibleMarked = visibleItems.length > 0 && visibleItems.every((item) => marked[objectKey(item)]);

  function navigateResource(next: ApiResource | null) {
    if (!next) return;
    if (active && resourceId(active) !== resourceId(next)) {
      setResourceHistory((history) => [...history, resourceId(active)].slice(-30));
    }
    setActive(next);
    setSelected(null);
  }

  function goBack() {
    const previousId = resourceHistory.at(-1);
    if (!previousId) return;
    const previous = resources.find((entry) => resourceId(entry) === previousId);
    setResourceHistory((history) => history.slice(0, -1));
    if (previous) {
      setActive(previous);
      setSelected(null);
    }
  }

  async function openObject(item: Record<string, unknown>, resource: ApiResource | null = active) {
    if (!resource) return;
    const metadata = metadataOf(item);
    const name = typeof metadata.name === "string" ? metadata.name : "";
    if (!name) return;
    const objectNamespace = typeof metadata.namespace === "string" ? metadata.namespace : undefined;
    navigateResource(resource);
    setSelected(null);
    setXray(null);
    setXrayError("");
    setUsedBy(null);
    setUsedByError("");
    setAccessReview(null);
    setAccessReviewError("");
    setAccessRules(null);
    setAccessRulesError("");
    setDeploymentHistory(null);
    setPortForwardPreview("");
    setObjectEvents([]);
    setObjectEventsError("");
    setPodLogs("");
    setLogsRead(false);
    setFollowLogs(false);
    try {
      const object = await readKubeResource(cluster, resource, name, objectNamespace);
      setSelected(object);
      setYamlText(JSON.stringify(object, null, 2));
      const specValue = object.spec;
      const replicaValue = specValue && typeof specValue === "object"
        ? (specValue as Record<string, unknown>).replicas : null;
      setScaleReplicas(typeof replicaValue === "number" ? replicaValue : 1);
      setPodLogs("");
      setLogsRead(false);
      setLogError("");
      const spec = object.spec;
      const containers = spec && typeof spec === "object" ? (spec as Record<string, unknown>).containers : null;
      const firstContainer = Array.isArray(containers) && containers[0] && typeof containers[0] === "object"
        ? (containers[0] as Record<string, unknown>).name : null;
      setContainer(typeof firstContainer === "string" ? firstContainer : "");
      setPortForwardPort("8080");
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "对象详情读取失败。");
    }
  }

  async function loadXRay() {
    if (!active || !selected || xrayLoading) return;
    const metadata = metadataOf(selected);
    const name = typeof metadata.name === "string" ? metadata.name : "";
    if (!name) return;
    const objectNamespace = typeof metadata.namespace === "string" ? metadata.namespace : undefined;
    setXrayLoading(true);
    setXrayError("");
    try {
      setXray(await readKubeXRay(cluster, active, name, objectNamespace, xrayDepth));
    } catch (reason) {
      setXrayError(reason instanceof Error ? reason.message : "读取资源关系失败。");
    } finally {
      setXrayLoading(false);
    }
  }

  async function loadUsedBy() {
    if (!active || !selected || usedByLoading) return;
    if (!["Secret", "ConfigMap", "PersistentVolumeClaim", "ServiceAccount"].includes(active.kind)) return;
    const metadata = metadataOf(selected);
    const name = typeof metadata.name === "string" ? metadata.name : "";
    if (!name) return;
    const objectNamespace = typeof metadata.namespace === "string" ? metadata.namespace : undefined;
    setUsedByLoading(true);
    setUsedByError("");
    try {
      setUsedBy(await readKubeUsedBy(cluster, active, name, objectNamespace));
    } catch (reason) {
      setUsedByError(reason instanceof Error ? reason.message : "读取资源使用者失败。");
    } finally {
      setUsedByLoading(false);
    }
  }

  async function checkAccess() {
    if (!active || !selected || accessReviewLoading) return;
    const metadata = metadataOf(selected);
    const name = typeof metadata.name === "string" ? metadata.name : undefined;
    const objectNamespace = typeof metadata.namespace === "string" ? metadata.namespace : undefined;
    setAccessReviewLoading(true);
    setAccessReview(null);
    setAccessReviewError("");
    try {
      setAccessReview(await reviewKubeAccess(cluster, {
        verb: accessVerb,
        api_group: active.group === "core" ? "" : active.group,
        resource: active.resource,
        namespace: objectNamespace,
        name,
      }));
    } catch (reason) {
      setAccessReviewError(reason instanceof Error ? reason.message : "RBAC 权限检查失败。");
    } finally {
      setAccessReviewLoading(false);
    }
  }

  async function loadAccessRules() {
    if (!active || !selected || accessRulesLoading) return;
    const objectNamespace = typeof metadataOf(selected).namespace === "string"
      ? String(metadataOf(selected).namespace) : namespace;
    if (!objectNamespace) {
      setAccessRulesError("查看规则需要选择命名空间。");
      return;
    }
    setAccessRulesLoading(true);
    setAccessRules(null);
    setAccessRulesError("");
    try {
      setAccessRules(await reviewKubeRules(cluster, objectNamespace));
    } catch (reason) {
      setAccessRulesError(reason instanceof Error ? reason.message : "读取 RBAC rules 失败。");
    } finally {
      setAccessRulesLoading(false);
    }
  }

  async function openRelatedObject(node: XRayObject) {
    const resource = resources.find((candidate) => candidate.group === node.group
      && candidate.version === node.version && candidate.resource === node.resource);
    if (!resource) {
      setXrayError(`${node.kind} API 不在当前集群的 discovery 列表中。`);
      return;
    }
    await openObject(node.object, resource);
  }

  const fetchPodLogs = useCallback(async () => {
    if (!selected || active?.kind !== "Pod" || logRequestActive.current) return;
    const metadata = metadataOf(selected);
    const name = typeof metadata.name === "string" ? metadata.name : "";
    const objectNamespace = typeof metadata.namespace === "string" ? metadata.namespace : "";
    if (!name || !objectNamespace) return;
    logRequestActive.current = true;
    setLogLoading(true);
    setLogError("");
    try {
      const result = await readKubePodLogs(cluster, objectNamespace, name, {
        container: allContainers ? undefined : container || undefined,
        all_containers: allContainers,
        previous: previousLogs,
        timestamps: timestampLogs,
        tail_lines: 500,
      });
      setPodLogs(result.logs);
      setLogsRead(true);
    } catch (reason) {
      setLogError(reason instanceof Error ? reason.message : "读取容器日志失败。");
      setFollowLogs(false);
    } finally {
      logRequestActive.current = false;
      setLogLoading(false);
    }
  }, [active, allContainers, cluster, container, previousLogs, selected, timestampLogs]);

  useEffect(() => {
    if (!followLogs || active?.kind !== "Pod" || !selected) return;
    const timer = window.setInterval(() => { void fetchPodLogs(); }, 2_000);
    return () => window.clearInterval(timer);
  }, [active?.kind, fetchPodLogs, followLogs, selected]);

  async function scaleSelected() {
    if (!active || !selected || readOnly || writing || !["Deployment", "StatefulSet", "ReplicaSet"].includes(active.kind)) return;
    const metadata = metadataOf(selected);
    const name = typeof metadata.name === "string" ? metadata.name : "";
    if (!name) return;
    const objectNamespace = typeof metadata.namespace === "string" ? metadata.namespace : undefined;
    const apiVersion = active.group === "core" ? active.version : `${active.group}/${active.version}`;
    const currentSpec = selected.spec && typeof selected.spec === "object"
      ? selected.spec as Record<string, unknown> : {};
    const manifest = {
      apiVersion,
      kind: active.kind,
      metadata: { name, ...(objectNamespace ? { namespace: objectNamespace } : {}) },
      spec: { ...currentSpec, replicas: scaleReplicas },
    };
    setWriting(true);
    setError("");
    try {
      const object = await applyKubeResource(cluster, active, objectNamespace, JSON.stringify(manifest, null, 2));
      setSelected(object);
      setYamlText(JSON.stringify(object, null, 2));
      setRevision((value) => value + 1);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "调整副本数失败。");
    } finally {
      setWriting(false);
    }
  }

  async function restartSelected() {
    if (!active || !selected || readOnly || writing || !["Deployment", "StatefulSet", "DaemonSet"].includes(active.kind)) return;
    const metadata = metadataOf(selected);
    const name = typeof metadata.name === "string" ? metadata.name : "";
    if (!name) return;
    const objectNamespace = typeof metadata.namespace === "string" ? metadata.namespace : undefined;
    const apiVersion = active.group === "core" ? active.version : `${active.group}/${active.version}`;
    const currentSpec = selected.spec && typeof selected.spec === "object"
      ? selected.spec as Record<string, unknown> : {};
    const currentTemplate = currentSpec.template && typeof currentSpec.template === "object"
      ? currentSpec.template as Record<string, unknown> : {};
    const currentTemplateMetadata = currentTemplate.metadata && typeof currentTemplate.metadata === "object"
      ? currentTemplate.metadata as Record<string, unknown> : {};
    const currentAnnotations = currentTemplateMetadata.annotations && typeof currentTemplateMetadata.annotations === "object"
      ? currentTemplateMetadata.annotations as Record<string, unknown> : {};
    const manifest = {
      apiVersion,
      kind: active.kind,
      metadata: { name, ...(objectNamespace ? { namespace: objectNamespace } : {}) },
      spec: {
        ...currentSpec,
        template: {
          ...currentTemplate,
          metadata: {
            ...currentTemplateMetadata,
            annotations: { ...currentAnnotations, "kubectl.kubernetes.io/restartedAt": new Date().toISOString() },
          },
        },
      },
    };
    setWriting(true);
    setError("");
    try {
      const object = await applyKubeResource(cluster, active, objectNamespace, JSON.stringify(manifest, null, 2));
      setSelected(object);
      setYamlText(JSON.stringify(object, null, 2));
      setRevision((value) => value + 1);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "重启工作负载失败。");
    } finally {
      setWriting(false);
    }
  }

  async function loadDeploymentHistory() {
    if (!selected || active?.kind !== "Deployment") return;
    const replicaSets = resources.find((entry) => entry.group === "apps" && entry.kind === "ReplicaSet");
    if (!replicaSets?.verbs.includes("list")) {
      setError("当前 Kubernetes 凭证没有列出 ReplicaSet 的权限。");
      return;
    }
    const metadata = metadataOf(selected);
    const name = typeof metadata.name === "string" ? metadata.name : "";
    const objectNamespace = typeof metadata.namespace === "string" ? metadata.namespace : namespace;
    const uid = typeof metadata.uid === "string" ? metadata.uid : "";
    if (!name || !objectNamespace || !uid) {
      setError("Deployment 缺少名称、命名空间或 UID，无法读取发布历史。");
      return;
    }
    setWriting(true);
    setError("");
    setDeploymentHistory(null);
    try {
      const spec = selected.spec && typeof selected.spec === "object" ? selected.spec as Record<string, unknown> : {};
      const selector = spec.selector && typeof spec.selector === "object"
        ? (spec.selector as Record<string, unknown>).matchLabels : undefined;
      const result = await readKubeResourceList(cluster, replicaSets, {
        namespace: objectNamespace,
        label_selector: labelSelectorFromMatchLabels(selector),
        limit: 200,
      });
      setDeploymentHistory(deploymentRevisions(result.items, uid));
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "Deployment 发布历史读取失败。");
    } finally {
      setWriting(false);
    }
  }

  async function rollbackDeployment(revision: DeploymentRevision) {
    if (!selected || !active || active.kind !== "Deployment" || readOnly || writing) return;
    const metadata = metadataOf(selected);
    const name = typeof metadata.name === "string" ? metadata.name : "";
    const objectNamespace = typeof metadata.namespace === "string" ? metadata.namespace : namespace;
    const spec = selected.spec && typeof selected.spec === "object" ? selected.spec as Record<string, unknown> : {};
    if (!name || !objectNamespace || !active.verbs.includes("patch")) return;
    const manifest = {
      apiVersion: `${active.group}/${active.version}`,
      kind: "Deployment",
      metadata: { name, namespace: objectNamespace },
      spec: { ...spec, template: revision.podTemplate },
    };
    setWriting(true);
    setError("");
    setSuccessMessage("");
    try {
      const object = await applyKubeResource(cluster, active, objectNamespace, JSON.stringify(manifest, null, 2));
      setSelected(object);
      setYamlText(JSON.stringify(object, null, 2));
      setSuccessMessage(`已将 Deployment ${name} 回滚到 revision ${revision.revision}。`);
      setRevision((value) => value + 1);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "Deployment 回滚失败。");
    } finally {
      setWriting(false);
    }
  }

  async function triggerCronJob() {
    if (!selected || !jobsResource || readOnly || writing || active?.kind !== "CronJob") return;
    const cronjobMetadata = metadataOf(selected);
    const name = typeof cronjobMetadata.name === "string" ? cronjobMetadata.name : "";
    const objectNamespace = typeof cronjobMetadata.namespace === "string" ? cronjobMetadata.namespace : namespace;
    const spec = selected.spec && typeof selected.spec === "object" ? selected.spec as Record<string, unknown> : {};
    const template = spec.jobTemplate && typeof spec.jobTemplate === "object"
      ? spec.jobTemplate as Record<string, unknown> : {};
    const jobSpec = template.spec && typeof template.spec === "object" ? template.spec as Record<string, unknown> : null;
    if (!name || !jobSpec) {
      setError("CronJob 缺少可用的 jobTemplate.spec。");
      return;
    }
    const templateMetadata = template.metadata && typeof template.metadata === "object"
      ? template.metadata as Record<string, unknown> : {};
    const ownerReferences = Array.isArray(templateMetadata.ownerReferences)
      ? templateMetadata.ownerReferences : [];
    const suffix = crypto.randomUUID().replaceAll("-", "").slice(0, 10);
    const jobName = `${name.slice(0, 52)}-${suffix}`;
    const manifest = {
      apiVersion: `${jobsResource.group}/${jobsResource.version}`,
      kind: jobsResource.kind,
      metadata: {
        ...templateMetadata,
        name: jobName,
        ...(objectNamespace ? { namespace: objectNamespace } : {}),
        ownerReferences: cronjobMetadata.uid ? [...ownerReferences, {
          apiVersion: active.group === "core" ? active.version : `${active.group}/${active.version}`,
          kind: "CronJob",
          name,
          uid: cronjobMetadata.uid,
          controller: true,
          blockOwnerDeletion: true,
        }] : ownerReferences,
      },
      spec: jobSpec,
    };
    setWriting(true);
    setError("");
    setSuccessMessage("");
    try {
      await applyKubeResource(cluster, jobsResource, objectNamespace || undefined, JSON.stringify(manifest, null, 2));
      setSuccessMessage(`已创建 Job ${jobName}。切换到 Jobs 查看运行状态。`);
      setRevision((value) => value + 1);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "手动触发 CronJob 失败。");
    } finally {
      setWriting(false);
    }
  }

  async function updateNodeScheduling(unschedulable: boolean) {
    if (!selected || active?.kind !== "Node" || readOnly || writing) return;
    const name = String(metadataOf(selected).name ?? "");
    if (!name) return;
    setWriting(true);
    setError("");
    setSuccessMessage("");
    try {
      const object = await setKubeNodeScheduling(cluster, name, unschedulable);
      setSelected(object);
      setYamlText(JSON.stringify(object, null, 2));
      setSuccessMessage(unschedulable ? `节点 ${name} 已停止调度。` : `节点 ${name} 已恢复调度。`);
      setRevision((value) => value + 1);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "节点调度状态修改失败。");
    } finally {
      setWriting(false);
    }
  }

  async function drainSelectedNode() {
    if (!selected || active?.kind !== "Node" || readOnly || writing) return;
    const name = String(metadataOf(selected).name ?? "");
    if (!name || !window.confirm(`排空节点 ${name}？节点会停止接收新 Pod，并通过 Kubernetes Eviction API 排空可驱逐的 Pod。`)) return;
    setWriting(true);
    setError("");
    setSuccessMessage("");
    setDrainReport(null);
    try {
      const report = await drainKubeNode(cluster, name, {
        force: drainForce,
        delete_emptydir_data: drainDeleteEmptyDir,
      });
      const updated = await readKubeResource(cluster, active, name);
      setSelected(updated);
      setYamlText(JSON.stringify(updated, null, 2));
      setDrainReport(report);
      const evicted = Array.isArray(report.evicted) ? report.evicted.length : 0;
      const blocked = Array.isArray(report.blocked) ? report.blocked.length : 0;
      setSuccessMessage(`节点 ${name} 已停止调度；请求驱逐 ${evicted} 个 Pod，${blocked} 个 Pod 仍被阻止或等待 PDB。`);
      setRevision((value) => value + 1);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "节点排空失败。");
    } finally {
      setWriting(false);
    }
  }

  async function applyYaml() {
    if (!active || readOnly || writing) return;
    const selectedNamespace = selected ? metadataOf(selected).namespace : undefined;
    const targetNamespace = active.namespaced
      ? (typeof selectedNamespace === "string" ? selectedNamespace : namespace || undefined)
      : undefined;
    setWriting(true);
    setError("");
    try {
      const object = await applyKubeResource(cluster, active, targetNamespace, yamlText);
      setSelected(object);
      setYamlText(JSON.stringify(object, null, 2));
      setRevision((value) => value + 1);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "YAML 应用失败。");
    } finally {
      setWriting(false);
    }
  }

  function copySelectedToYaml() {
    if (!selected || !active || readOnly || writing) return;
    const source = String(metadataOf(selected).name ?? "");
    const name = window.prompt("副本的新名称", source ? `${source}-copy` : "");
    if (name === null) return;
    const target = name.trim();
    if (!target || target === source) {
      setError("请输入与源对象不同的副本名称。");
      return;
    }
    setError("");
    setSuccessMessage("副本 YAML 已准备好；检查内容后点击“应用 YAML”创建对象。");
    setYamlText(copyManifestForYaml(selected, target));
  }

  async function deleteSelected() {
    if (!active || !selected || readOnly || writing) return;
    const metadata = metadataOf(selected);
    const name = typeof metadata.name === "string" ? metadata.name : "";
    const uid = typeof metadata.uid === "string" ? metadata.uid : "";
    const objectNamespace = typeof metadata.namespace === "string" ? metadata.namespace : undefined;
    if (!name || !uid || !window.confirm(`删除 ${name}？此操作不能撤销。`)) return;
    setWriting(true);
    setError("");
    try {
      await deleteKubeResource(cluster, active, name, objectNamespace, uid);
      setSelected(null);
      setRevision((value) => value + 1);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "删除资源失败。");
    } finally {
      setWriting(false);
    }
  }

  async function deleteMarked() {
    if (!active || readOnly || writing || !active.verbs.includes("delete")) return;
    const entries = Object.values(marked);
    if (entries.length === 0) return;
    if (!window.confirm(`删除 ${entries.length} 个 Kubernetes 对象？此操作不能撤销。`)) return;
    setWriting(true);
    setError("");
    setSuccessMessage("");
    try {
      const results = await Promise.allSettled(entries.map(async (item) => {
        const metadata = metadataOf(item);
        const name = typeof metadata.name === "string" ? metadata.name : "";
        const uid = typeof metadata.uid === "string" ? metadata.uid : "";
        const objectNamespace = typeof metadata.namespace === "string" ? metadata.namespace : undefined;
        if (!name || !uid) throw new Error("对象缺少名称或 UID，无法安全删除。");
        await deleteKubeResource(cluster, active, name, objectNamespace, uid);
        return objectKey(item);
      }));
      const deleted = results.flatMap((result) => result.status === "fulfilled" ? [result.value] : []);
      const failures = results.flatMap((result) => result.status === "rejected"
        ? [result.reason instanceof Error ? result.reason.message : "未知错误"] : []);
      setMarked((current) => {
        const next = { ...current };
        for (const key of deleted) delete next[key];
        return next;
      });
      if (selected && deleted.includes(objectKey(selected))) setSelected(null);
      if (failures.length > 0) {
        setError(`已删除 ${deleted.length} 项；${failures.length} 项失败：${failures.join("；")}`);
      } else {
        setSuccessMessage(`已删除 ${deleted.length} 个 Kubernetes 对象。`);
      }
      if (deleted.length > 0) setRevision((value) => value + 1);
    } finally {
      setWriting(false);
    }
  }

  async function loadMore() {
    if (!active || !page?.continue_token) return;
    setLoading(true);
    try {
      const next = await readKubeResourceList(cluster, active, {
        namespace: active.namespaced && namespace ? namespace : undefined,
        label_selector: appliedSelector || undefined,
        field_selector: appliedFieldSelector || undefined,
        limit: 200,
        continue_token: page.continue_token,
      });
      setPage({ ...next, items: [...page.items, ...next.items] });
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "下一页读取失败。");
    } finally {
      setLoading(false);
    }
  }

  return (
    <section className="space-y-4 rounded-2xl border border-line bg-white p-4 sm:p-5" aria-labelledby="kube-console-title">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h2 id="kube-console-title" className="flex items-center gap-2 font-semibold">
          <Box aria-hidden="true" className="size-4 text-forest" />Kubernetes 资源
        </h2>
        <Button type="button" variant="outline" compact onClick={() => setRevision((value) => value + 1)} disabled={loading || !active}>
          <RefreshCw aria-hidden="true" className={`size-3.5 ${loading ? "motion-safe:animate-spin" : ""}`} />刷新
        </Button>
        <Button type="button" variant="outline" compact aria-label="返回上一个资源" onClick={goBack} disabled={resourceHistory.length === 0}>
          ← 返回
        </Button>
        <Button type="button" variant="outline" compact aria-expanded={keyboardHelpOpen} onClick={() => setKeyboardHelpOpen((open) => !open)}>
          快捷键 ?
        </Button>
        <Button type="button" variant="outline" compact aria-expanded={metricsOpen}
          onClick={() => setMetricsOpen((value) => !value)}>
          <Gauge aria-hidden="true" className="size-3.5" />{metricsOpen ? "隐藏集群指标" : "集群指标"}
        </Button>
        <Button type="button" variant="outline" compact aria-expanded={pulsesOpen}
          onClick={() => setPulsesOpen((value) => !value)}>
          {pulsesOpen ? "隐藏集群总览" : "集群总览 · Pulses"}
        </Button>
      </div>

      {keyboardHelpOpen && <section role="dialog" aria-modal="true" aria-labelledby="kube-shortcut-title"
        className="space-y-3 rounded-xl border border-line bg-canvas p-4">
        <div className="flex items-center justify-between gap-3">
          <h3 id="kube-shortcut-title" className="font-semibold">键盘快捷键</h3>
          <Button type="button" variant="ghost" compact onClick={() => setKeyboardHelpOpen(false)}>关闭</Button>
        </div>
        <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 text-sm">
          <dt><kbd>/</kbd></dt><dd>聚焦当前页搜索</dd>
          <dt><kbd>r</kbd></dt><dd>刷新当前资源</dd>
          <dt><kbd>Esc</kbd></dt><dd>关闭帮助或详情；在搜索框清空搜索</dd>
          <dt><kbd>?</kbd></dt><dd>打开或关闭快捷键说明</dd>
        </dl>
        <p className="text-xs text-muted">输入框和终端聚焦时不会触发全局快捷键。</p>
      </section>}

      {metricsOpen && <ClusterMetrics cluster={cluster} resources={resources} namespace={namespace}
        revision={metricsRevision} onRefresh={() => setMetricsRevision((value) => value + 1)} />}
      {pulsesOpen && <ClusterPulses cluster={cluster} revision={pulsesRevision} refreshIntervalMs={refreshIntervalMs}
        onRefresh={() => setPulsesRevision((value) => value + 1)} />}

      <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-4">
        <label className="space-y-1 text-xs font-medium text-muted">
          资源类型
          <Select aria-label="Kubernetes 资源" className="w-full" value={active ? resourceId(active) : ""}
            onChange={(event) => {
              navigateResource(resources.find((entry) => resourceId(entry) === event.target.value) ?? null);
            }}>
            {resources.map((entry) => <option key={resourceId(entry)} value={resourceId(entry)}>
              {entry.kind} · {entry.resource} ({entry.group}/{entry.version}){entry.short_names.length > 0 ? ` · alias: ${entry.short_names.join(", ")}` : ""}
            </option>)}
          </Select>
        </label>
        <label className="space-y-1 text-xs font-medium text-muted">
          命名空间
          <Select aria-label="命名空间" className="w-full" value={active?.namespaced ? namespace : ""}
            disabled={!active?.namespaced} onChange={(event) => setNamespace(event.target.value)}>
            <option value="">所有命名空间</option>
            {namespaces.map((name) => <option key={name} value={name}>{name}</option>)}
          </Select>
        </label>
        <label className="space-y-1 text-xs font-medium text-muted">
          标签选择器
          <input className={fieldClass} aria-label="标签选择器" value={selector} placeholder="app=trainer"
            onChange={(event) => setSelector(event.target.value)} />
        </label>
        <label className="space-y-1 text-xs font-medium text-muted">
          字段选择器
          <input className={fieldClass} aria-label="字段选择器" value={fieldSelector} placeholder="status.phase=Running"
            onChange={(event) => setFieldSelector(event.target.value)} />
        </label>
      </div>
      <div className="flex flex-wrap gap-2">
        <Button type="button" compact onClick={() => {
          setAppliedSelector(selector.trim());
          setAppliedFieldSelector(fieldSelector.trim());
          setSelected(null);
        }}><Search aria-hidden="true" className="size-3.5" />筛选</Button>
        <label className="min-w-48 flex-1">
          <span className="sr-only">当前列表搜索</span>
          <input ref={searchInputRef} className={fieldClass} aria-label="当前列表搜索" value={search} placeholder="搜索当前页名称或状态"
            onChange={(event) => setSearch(event.target.value)} />
        </label>
        <Button type="button" compact variant="outline" aria-pressed={wideView}
          onClick={() => setWideView((value) => !value)}>宽表格</Button>
        {active?.verbs.includes("watch") && <label className="flex items-center gap-2 px-2 text-xs text-muted">
          <input type="checkbox" checked={watchEnabled} onChange={(event) => setWatchEnabled(event.target.checked)} />
          Kubernetes 实时 watch
        </label>}
      </div>
      {Object.keys(marked).length > 0 && <div className="flex flex-wrap items-center gap-2 rounded-lg border border-line bg-canvas/50 px-3 py-2 text-sm">
        <span aria-live="polite">已选择 {Object.keys(marked).length} 项</span>
        <Button type="button" variant="danger" compact disabled={readOnly || writing || !active?.verbs.includes("delete")}
          onClick={() => void deleteMarked()}>删除已选择（{Object.keys(marked).length}）</Button>
        <Button type="button" variant="ghost" compact disabled={writing} onClick={() => setMarked({})}>清除选择</Button>
      </div>}
      {watchEnabled && <p role="status" className="text-xs text-muted">
        {watchConnected ? "已连接 Kubernetes watch；服务端最长 5 分钟后会自动重连。" : "正在连接 Kubernetes watch…"}
      </p>}

      {error && <p role="alert" className="rounded-lg border border-rose-200 bg-rose-50 px-3 py-2 text-sm text-rose-800">{error}</p>}
      {successMessage && <p role="status" className="rounded-lg border border-emerald-200 bg-emerald-50 px-3 py-2 text-sm text-emerald-800">{successMessage}</p>}
      {loading && <p role="status" className="text-sm text-muted">正在读取资源…</p>}
      {!loading && !error && visibleItems.length === 0 && <p className="rounded-xl border border-dashed border-line bg-canvas/50 py-8 text-center text-sm text-muted">没有匹配的资源。</p>}
      {visibleItems.length > 0 && <div className="overflow-x-auto rounded-xl border border-line" role="region" aria-label="Kubernetes 资源表格" tabIndex={0}>
        <table className="w-full min-w-[40rem] text-left text-sm" aria-label="Kubernetes 资源列表">
          <thead className="border-b border-line bg-canvas text-xs text-muted"><tr>
            <th className="w-10 px-3 py-2.5"><input type="checkbox" aria-label="选择当前页资源" checked={allVisibleMarked}
              onChange={(event) => setMarked((current) => {
                const next = { ...current };
                for (const item of visibleItems) {
                  if (event.target.checked) next[objectKey(item)] = item;
                  else delete next[objectKey(item)];
                }
                return next;
              })} /></th>
            {tableColumns.map((column) => <th key={`${column.title}:${column.path}`}
              aria-sort={sort?.path === column.path ? (sort.direction === "asc" ? "ascending" : "descending") : "none"}
              className="px-3 py-2.5" style={{ width: column.width ? `${column.width}ch` : undefined, textAlign: column.align ?? "left" }}>{sortButton(column.path, column.title)}</th>)}
          </tr></thead>
          <tbody className="divide-y divide-line">
            {visibleItems.map((item, index) => {
              const metadata = metadataOf(item);
              const name = String(metadata.name ?? `resource-${index}`);
              const ns = String(metadata.namespace ?? "-");
              return <tr key={`${ns}/${name}`} className="hover:bg-canvas/60">
                <td className="px-3 py-2.5"><input type="checkbox" aria-label={`选择 ${name}`} checked={Boolean(marked[objectKey(item)])}
                  onChange={(event) => setMarked((current) => {
                    const key = objectKey(item);
                    const next = { ...current };
                    if (event.target.checked) next[key] = item;
                    else delete next[key];
                    return next;
                  })} /></td>
                {tableColumns.map((column, columnIndex) => {
                  const value = resourceColumnValue(item, column.path);
                  return columnIndex === 0
                    ? <th key={`${column.title}:${column.path}`} scope="row" className="px-3 py-2.5 font-medium"
                      style={{ width: column.width ? `${column.width}ch` : undefined, textAlign: column.align ?? "left" }}>
                      <button type="button" className="rounded text-left text-forest underline-offset-2 hover:underline focus-visible:outline-forest" onClick={() => void openObject(item)}>{value}</button>
                    </th>
                    : <td key={`${column.title}:${column.path}`} className="px-3 py-2.5 text-muted"
                      style={{ width: column.width ? `${column.width}ch` : undefined, textAlign: column.align ?? "left" }}>{value}</td>;
                })}
              </tr>;
            })}
          </tbody>
        </table>
      </div>}
      {page?.continue_token && <Button type="button" variant="outline" compact onClick={() => void loadMore()} disabled={loading}>加载更多</Button>}

      {selected && <section className="space-y-3 rounded-xl border border-line bg-canvas/60 p-3 sm:p-4" aria-label={`${String(metadataOf(selected).name ?? "资源")} 详情`}>
        <div className="flex flex-wrap items-center justify-between gap-3">
          <h3 className="font-semibold">{String(metadataOf(selected).name ?? "资源")} 详情</h3>
          <div className="flex gap-2">
            <label className="flex items-center gap-2 text-xs text-muted">关系深度
              <Select aria-label="XRay 深度" value={String(xrayDepth)} onChange={(event) => setXrayDepth(Number(event.target.value))}>
                {[1, 2, 3, 4].map((depth) => <option key={depth} value={depth}>{depth}</option>)}
              </Select>
            </label>
            <Button type="button" variant="outline" compact disabled={xrayLoading} onClick={() => void loadXRay()}>
              {xrayLoading ? "正在展开…" : xray ? "刷新关系" : "展开关系"}
            </Button>
            {active && ["Secret", "ConfigMap", "PersistentVolumeClaim", "ServiceAccount"].includes(active.kind) &&
              <Button type="button" variant="outline" compact disabled={usedByLoading} onClick={() => void loadUsedBy()}>
                {usedByLoading ? "正在查找…" : usedBy ? "刷新使用者" : "查看使用者"}
              </Button>}
            <Button type="button" variant="outline" compact disabled={readOnly || writing || !active?.verbs.includes("patch")}
              onClick={() => copySelectedToYaml()}>复制为新 YAML</Button>
            <Button type="button" variant="danger" compact disabled={readOnly || writing || !active?.verbs.includes("delete")} onClick={() => void deleteSelected()}>删除</Button>
            <Button type="button" variant="ghost" compact aria-label="关闭详情" onClick={() => setSelected(null)}><X aria-hidden="true" className="size-4" />关闭</Button>
          </div>
        </div>
        <pre className="max-h-[24rem] overflow-auto rounded-lg bg-ink p-3 text-xs leading-5 text-green-100"><code>{JSON.stringify(selected, null, 2)}</code></pre>
        <section className="space-y-2 rounded-lg border border-line bg-white p-3" aria-label="平台集群凭证 RBAC 权限">
          <h4 className="text-sm font-semibold">平台集群凭证 RBAC 权限</h4>
          <p className="text-xs text-muted">结果对应服务端为此集群配置的 Kubernetes 凭证。</p>
          <div className="flex flex-wrap items-center gap-2">
            <label className="text-xs text-muted">操作
              <select aria-label="RBAC 操作" className={`${fieldClass} ml-2`} value={accessVerb} onChange={(event) => setAccessVerb(event.target.value)}>
                {["get", "list", "watch", "create", "update", "patch", "delete"].map((verb) => <option key={verb} value={verb}>{verb}</option>)}
              </select>
            </label>
            <Button type="button" compact variant="outline" disabled={accessReviewLoading} onClick={() => void checkAccess()}>
              {accessReviewLoading ? "正在查询…" : "检查当前权限"}
            </Button>
            <Button type="button" compact variant="outline" disabled={accessRulesLoading} onClick={() => void loadAccessRules()}>
              {accessRulesLoading ? "正在读取规则…" : "列出命名空间规则"}
            </Button>
          </div>
          {accessReviewError && <p role="alert" className="text-xs text-rose-700">{accessReviewError}</p>}
          {accessReview && <p role="status" className={`text-xs ${accessReview.allowed ? "text-emerald-700" : "text-amber-700"}`}>
            {accessReview.allowed ? "允许" : "拒绝"} {accessVerb} {active?.resource ?? "resource"}{typeof metadataOf(selected).name === "string" ? `/${String(metadataOf(selected).name)}` : ""}
            {accessReview.reason ? ` · ${accessReview.reason}` : ""}
            {accessReview.evaluation_error ? ` · ${accessReview.evaluation_error}` : ""}
          </p>}
          {accessRulesError && <p role="alert" className="text-xs text-rose-700">{accessRulesError}</p>}
          {accessRules && <section className="space-y-1 text-xs" aria-label="有效 RBAC 规则">
            {accessRules.resource_rules.map((rule, index) => <p key={`resource-${index}`}>
              verbs: {rule.verbs.join(", ")} · groups: {rule.api_groups.join(", ")} · resources: {rule.resources.join(", ")}
              {rule.resource_names.length ? ` · names: ${rule.resource_names.join(", ")}` : ""}
            </p>)}
            {accessRules.non_resource_rules.map((rule, index) => <p key={`url-${index}`}>
              URLs: {rule.non_resource_urls.join(", ")} · verbs: {rule.verbs.join(", ")}
            </p>)}
            {accessRules.resource_rules.length + accessRules.non_resource_rules.length === 0 && <p>没有返回规则。</p>}
            {accessRules.incomplete && <p role="status" className="text-amber-700">Kubernetes 标记此规则集为不完整。</p>}
            {accessRules.evaluation_error && <p role="status" className="text-amber-700">{accessRules.evaluation_error}</p>}
          </section>}
        </section>
        {xrayError && <p role="alert" className="text-xs text-rose-700">{xrayError}</p>}
        {xray && <section className="space-y-2" aria-label="资源关系">
          <h4 className="text-sm font-semibold">资源关系</h4>
          {xray.related.length === 0 && xray.warnings.length === 0
            ? <p className="text-xs text-muted">没有发现可见的直接关系。</p>
            : <ul className="space-y-1">
              {xray.related.map((node) => <li key={`${node.group}/${node.version}/${node.resource}/${node.namespace ?? ""}/${node.name}`} style={{ paddingLeft: `${node.depth * 12}px` }}>
                <Button type="button" compact variant="ghost" onClick={() => void openRelatedObject(node)}>
                  {node.relation} · {node.kind}/{node.name}{node.namespace ? ` · ${node.namespace}` : ""}
                </Button>
              </li>)}
            </ul>}
          {xray.warnings.map((warning) => <p key={warning} role="status" className="text-xs text-amber-700">{warning}</p>)}
        </section>}
        {usedByError && <p role="alert" className="text-xs text-rose-700">{usedByError}</p>}
        {usedBy && <section className="space-y-2" aria-label="资源使用者">
          <h4 className="text-sm font-semibold">资源使用者</h4>
          {usedBy.related.length === 0 && usedBy.warnings.length === 0
            ? <p className="text-xs text-muted">没有发现可见的 Pod 引用此资源。</p>
            : <ul className="space-y-1">
              {usedBy.related.map((node) => <li key={`${node.group}/${node.version}/${node.resource}/${node.namespace ?? ""}/${node.name}`}>
                <Button type="button" compact variant="ghost" onClick={() => void openRelatedObject(node)}>
                  {node.kind}/{node.name}{node.namespace ? ` · ${node.namespace}` : ""}
                </Button>
              </li>)}
            </ul>}
          {usedBy.warnings.map((warning) => <p key={warning} role="status" className="text-xs text-amber-700">{warning}</p>)}
        </section>}
        <section className="space-y-2" aria-label="相关事件">
          <h4 className="text-sm font-semibold">相关事件</h4>
          {objectEventsError ? <p role="status" className="text-xs text-rose-700">事件读取失败：{objectEventsError}</p> :
            objectEvents.length === 0 ? <p className="text-xs text-muted">当前对象没有可见事件。</p> :
              <ul className="space-y-2">
                {objectEvents.map((event, index) => {
                const reason = typeof event.reason === "string" ? event.reason : "Event";
                const type = typeof event.type === "string" ? event.type : "Normal";
                const message = typeof event.message === "string" ? event.message
                  : typeof event.note === "string" ? event.note : "";
                const eventMetadata = metadataOf(event);
                return <li key={`${String(eventMetadata.name ?? reason)}-${index}`} className="rounded-lg border border-line bg-white px-3 py-2 text-xs">
                  <p className="font-medium">{type} · {reason}</p>
                  {message && <p className="mt-1 text-muted">{message}</p>}
                </li>;
                })}
              </ul>}
        </section>
        {active?.kind === "Pod" && <section className="space-y-2" aria-label="Pod 容器日志">
          <h4 className="text-sm font-semibold">容器日志</h4>
          <div className="flex flex-wrap items-center gap-2">
            <label className="text-xs text-muted">容器
              <input className={`${fieldClass} ml-2 w-40`} aria-label="日志容器" value={container} onChange={(event) => setContainer(event.target.value)} disabled={allContainers} />
            </label>
            <label className="flex items-center gap-1 text-xs text-muted"><input type="checkbox" checked={allContainers}
              onChange={(event) => setAllContainers(event.target.checked)} />所有容器</label>
            <label className="flex items-center gap-1 text-xs text-muted"><input type="checkbox" checked={previousLogs}
              onChange={(event) => { setPreviousLogs(event.target.checked); if (event.target.checked) setFollowLogs(false); }} />上一个容器</label>
            <label className="flex items-center gap-1 text-xs text-muted"><input type="checkbox" checked={timestampLogs} onChange={(event) => setTimestampLogs(event.target.checked)} />时间戳</label>
            <label className="flex items-center gap-1 text-xs text-muted"><input type="checkbox" checked={followLogs}
              onChange={(event) => {
                const enabled = event.target.checked && !previousLogs;
                setFollowLogs(enabled);
                if (enabled) void fetchPodLogs();
              }} />持续跟随（2 秒轮询）</label>
            <Button type="button" compact variant="outline" disabled={logLoading} onClick={() => void fetchPodLogs()}>{logLoading ? "正在读取…" : "读取日志"}</Button>
          </div>
          {logError && <p role="alert" className="text-xs text-rose-700">{logError}</p>}
          <pre aria-label="Pod 日志内容" className="max-h-64 overflow-auto rounded-lg bg-ink p-3 text-xs leading-5 text-green-100"><code>{podLogs || (logsRead ? "没有日志内容。" : "尚未读取日志。")}</code></pre>
        </section>}
        {active && ["Pod", "Service", "Deployment", "StatefulSet", "DaemonSet", "ReplicaSet"].includes(active.kind) && <section className="space-y-2" aria-label={`${active.kind} 端口转发`}>
          <h4 className="text-sm font-semibold">{active.kind} HTTP 端口转发</h4>
          <p className="text-xs text-muted">通过请求级 Kubernetes 隧道预览 HTTP；workload 目标会选择一个 Ready Pod。预览禁用页面脚本和协议升级。完整 TCP 转发请使用 mini-ai CLI。</p>
          <div className="flex flex-wrap items-end gap-2">
            <label className="text-xs font-medium text-muted">远端 HTTP 端口
              <input aria-label={`${active.kind} 远端 HTTP 端口`} className={`${fieldClass} ml-2 w-32`} type="number" min={1} max={65_535}
                value={portForwardPort} onChange={(event) => setPortForwardPort(event.target.value)} disabled={readOnly || writing} />
            </label>
            <Button type="button" compact variant="outline" disabled={readOnly || writing}
              onClick={() => {
              const remotePort = Number(portForwardPort);
                if (!Number.isInteger(remotePort) || remotePort < 1 || remotePort > 65_535) {
                  setError("远端端口必须介于 1 到 65535。");
                  return;
                }
                setError("");
                const resource = {
                  Pod: "pods",
                  Service: "services",
                  Deployment: "deployments",
                  StatefulSet: "statefulsets",
                  DaemonSet: "daemonsets",
                  ReplicaSet: "replicasets",
                }[active.kind] as "pods" | "services" | "deployments" | "statefulsets" | "daemonsets" | "replicasets";
                setPortForwardPreview(kubePortForwardHttpUrl(
                  cluster,
                  resource,
                  String(metadataOf(selected).namespace ?? namespace),
                  String(metadataOf(selected).name ?? ""),
                  remotePort,
                ));
              }}>打开 HTTP 预览</Button>
            {portForwardPreview && <Button type="button" compact variant="ghost" onClick={() => setPortForwardPreview("")}>关闭 HTTP 预览</Button>}
          </div>
          {portForwardPreview && <iframe title={`${active.kind} HTTP 端口转发预览`} src={portForwardPreview} sandbox="" referrerPolicy="no-referrer"
            className="h-80 w-full rounded-lg border border-line bg-white" />}
        </section>}
        {active?.kind === "Pod" && <Suspense fallback={<p className="text-xs text-muted">正在载入交互终端…</p>}><PodRemoteTerminal
          cluster={cluster}
          namespace={String(metadataOf(selected).namespace ?? namespace)}
          pod={String(metadataOf(selected).name ?? "")}
          container={container || undefined}
          readOnly={readOnly}
        /></Suspense>}
        {active && ["Deployment", "StatefulSet", "ReplicaSet", "DaemonSet"].includes(active.kind) &&
          <section className="flex flex-wrap items-end gap-2" aria-label="调整副本数">
            {["Deployment", "StatefulSet", "ReplicaSet"].includes(active.kind) && <label className="text-xs font-medium text-muted">副本数
              <input aria-label="目标副本数" className={`${fieldClass} ml-2 w-28`} type="number" min={0} max={10_000}
                value={scaleReplicas}
                onInput={(event) => setScaleReplicas(Number(event.currentTarget.value))}
                onChange={(event) => setScaleReplicas(Number(event.currentTarget.value))}
                disabled={readOnly || writing} />
            </label>}
            {["Deployment", "StatefulSet", "ReplicaSet"].includes(active.kind) && <Button type="button" compact variant="outline" disabled={readOnly || writing || !active.verbs.includes("patch")}
              onClick={() => void scaleSelected()}>{writing ? "正在调整…" : "应用副本数"}</Button>}
            {["Deployment", "StatefulSet", "DaemonSet"].includes(active.kind) && <Button type="button" compact variant="outline" disabled={readOnly || writing || !active.verbs.includes("patch")}
              onClick={() => void restartSelected()}><RotateCw aria-hidden="true" className="size-3.5" />{writing ? "正在重启…" : "重启工作负载"}</Button>}
            {active.kind === "Deployment" && <Button type="button" compact variant="outline" disabled={writing}
              onClick={() => void loadDeploymentHistory()}>{writing ? "正在读取…" : "查看发布历史"}</Button>}
          </section>}
        {active?.kind === "Deployment" && deploymentHistory && <section className="space-y-2" aria-label="Deployment 发布历史">
          <h4 className="text-sm font-semibold">发布历史</h4>
          {deploymentHistory.length === 0 ? <p className="text-xs text-muted">没有可见的 ReplicaSet 发布历史。</p> :
            <ul className="space-y-2">
              {deploymentHistory.map((entry) => <li key={`${entry.revision}/${entry.name}`} className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-line bg-white px-3 py-2 text-xs">
                <span>revision {entry.revision} · {entry.name} · {entry.changeCause}</span>
                <Button type="button" compact variant="outline" disabled={readOnly || writing || !active.verbs.includes("patch")}
                  onClick={() => void rollbackDeployment(entry)}>回滚到 revision {entry.revision}</Button>
              </li>)}
            </ul>}
        </section>}
        {active?.kind === "CronJob" && <Button type="button" compact variant="outline"
          disabled={readOnly || writing || !jobsResource?.verbs.includes("patch")}
          onClick={() => void triggerCronJob()}>{writing ? "正在创建 Job…" : "触发一次"}</Button>}
        {active?.kind === "Node" && <Button type="button" compact variant="outline"
          disabled={readOnly || writing || !active.verbs.includes("patch")}
          onClick={() => void updateNodeScheduling(!nodeUnschedulable)}>
          {nodeUnschedulable ? "恢复调度" : "停止调度"}
        </Button>}
        {active?.kind === "Node" && <section className="space-y-2" aria-label="节点排空">
          <div className="flex flex-wrap gap-3 text-xs text-muted">
            <label className="flex items-center gap-1"><input type="checkbox" checked={drainForce}
              disabled={readOnly || writing} onChange={(event) => setDrainForce(event.target.checked)} />允许驱逐无控制器 Pod</label>
            <label className="flex items-center gap-1"><input type="checkbox" checked={drainDeleteEmptyDir}
              disabled={readOnly || writing} onChange={(event) => setDrainDeleteEmptyDir(event.target.checked)} />允许删除 emptyDir 数据</label>
          </div>
          <Button type="button" compact variant="danger" disabled={readOnly || writing}
            onClick={() => void drainSelectedNode()}>{writing ? "正在排空…" : "排空节点"}</Button>
          {drainReport && <pre aria-label="节点排空结果" className="max-h-48 overflow-auto rounded-lg bg-ink p-3 text-xs text-green-100">{JSON.stringify(drainReport, null, 2)}</pre>}
        </section>}
      </section>}

      {active && <section className="space-y-3 rounded-xl border border-line bg-canvas/60 p-3 sm:p-4" aria-labelledby="kube-yaml-title">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h3 id="kube-yaml-title" className="font-semibold">YAML 创建 / 编辑</h3>
          <Button type="button" compact disabled={readOnly || writing || !active.verbs.includes("patch")} onClick={() => void applyYaml()}>
            {writing ? "正在应用…" : "应用 YAML"}
          </Button>
        </div>
        {readOnly && <p className="text-xs text-muted">此集群只读，或当前账号没有管理员权限。</p>}
        <textarea aria-label="对象 YAML" className={`${fieldClass} min-h-64 resize-y font-mono text-xs leading-5`} spellCheck={false}
          value={yamlText} onChange={(event) => setYamlText(event.target.value)} disabled={readOnly || writing} />
      </section>}

      {active && <p className="text-xs text-muted">{active.group}/{active.version} · {active.namespaced ? "Namespaced" : "Cluster-scoped"} · {active.verbs.join(", ")}</p>}
    </section>
  );
}
