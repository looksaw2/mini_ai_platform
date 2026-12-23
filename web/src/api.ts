import type { AccessReviewResponse, AccessRulesResponse, ApiResource, KubernetesWatchEvent, NodeLocation, Overview, PodLogView, PulseResponse, ResourcePage, TaskDetail, TaskListQuery, TaskPage, TaskView, XRayResponse } from "./api-types";
import type { ApiErrorBody, OperationResult } from "./components/OperationFeedback";
import type { SubmitInput } from "./components/SubmitForm";
import type { FinishAction } from "./components/TaskActions";

const root = "/api/v1";

export interface ConsoleSession { enabled: boolean; user: { username: string; admin: boolean } | null }
export interface Cluster {
  id: string;
  label: string;
  kind: "simulation" | "kubernetes";
  provider: string | null;
  region: string | null;
  default_namespace?: string | null;
  read_only?: boolean;
  gpu_resource?: string | null;
  refresh_interval_ms?: number;
}

async function read<T>(path: string): Promise<T> {
  const response = await fetch(root + path, { cache: "no-store" });
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    throw new Error(body?.error?.message ?? `Request failed (${response.status})`);
  }
  return await response.json() as T;
}
export function readSession() { return read<ConsoleSession>("/auth/session"); }
export function readClusters() { return read<Cluster[]>("/clusters"); }

export function readTasks(cluster: string, query: TaskListQuery = {}): Promise<TaskPage> {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value !== undefined && value !== "") params.set(key, String(value));
  }
  const suffix = params.size ? `?${params.toString()}` : "";
  return read<TaskPage>(`${clusterPrefix(cluster)}/tasks${suffix}`);
}

export function readTaskDetail(cluster: string, id: string): Promise<TaskDetail> {
  return read<TaskDetail>(`${clusterPrefix(cluster)}/tasks/${encodeURIComponent(id)}`);
}

export function readKubeResources(cluster: string): Promise<ApiResource[]> {
  return read<ApiResource[]>(`${clusterPrefix(cluster)}/resources`);
}

export async function readKubePriorityClasses(cluster: string): Promise<string[]> {
  const resources = await readKubeResources(cluster);
  const priorityClasses = resources.find((resource) =>
    resource.kind === "PriorityClass"
    && resource.group === "scheduling.k8s.io"
    && resource.version === "v1"
    && resource.resource === "priorityclasses"
    && resource.verbs.includes("list")
  );
  if (!priorityClasses) return [];
  const names: string[] = [];
  let continueToken: string | undefined;
  let pageCount = 0;
  do {
    if (++pageCount > 100) throw new Error("PriorityClass list exceeded the 100 page safety limit.");
    const page = await readKubeResourceList(cluster, priorityClasses, {
      limit: 500,
      continue_token: continueToken,
    });
    for (const item of page.items) {
      const name = (item.metadata as { name?: unknown } | undefined)?.name;
      if (typeof name === "string" && name.length > 0) names.push(name);
    }
    continueToken = page.continue_token ?? undefined;
  } while (continueToken);
  return [...new Set(names)].sort((left, right) => left.localeCompare(right));
}

export function readKubePulses(cluster: string): Promise<PulseResponse> {
  return read<PulseResponse>(`${clusterPrefix(cluster)}/pulses`);
}

export function reviewKubeAccess(cluster: string, request: {
  verb: string;
  api_group: string;
  resource: string;
  subresource?: string;
  namespace?: string;
  name?: string;
}): Promise<AccessReviewResponse> {
  return fetch(root + `${clusterPrefix(cluster)}/authorization`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(request),
  }).then(async (response) => {
    if (!response.ok) {
      const body = await response.json().catch(() => null);
      throw new Error(body?.error?.message ?? `Authorization review failed (${response.status})`);
    }
    return await response.json() as AccessReviewResponse;
  });
}

export function reviewKubeRules(cluster: string, namespace: string): Promise<AccessRulesResponse> {
  return fetch(root + `${clusterPrefix(cluster)}/authorization/rules`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ namespace }),
  }).then(async (response) => {
    if (!response.ok) {
      const body = await response.json().catch(() => null);
      throw new Error(body?.error?.message ?? `Authorization rules review failed (${response.status})`);
    }
    return await response.json() as AccessRulesResponse;
  });
}


export function readKubeResourceList(cluster: string, resource: ApiResource, query: {
  namespace?: string;
  label_selector?: string;
  field_selector?: string;
  limit?: number;
  continue_token?: string;
}): Promise<ResourcePage> {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value !== undefined && value !== "") params.set(key, String(value));
  }
  const suffix = params.size ? `?${params.toString()}` : "";
  return read<ResourcePage>(`${clusterPrefix(cluster)}/resources/${encodeURIComponent(resource.group)}/${encodeURIComponent(resource.version)}/${encodeURIComponent(resource.resource)}${suffix}`);
}

export async function watchKubeResources(
  cluster: string,
  resource: ApiResource,
  query: { namespace?: string; label_selector?: string; field_selector?: string; resource_version?: string },
  onEvent: (event: KubernetesWatchEvent) => void,
  signal: AbortSignal,
  onOpen?: () => void,
): Promise<void> {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value !== undefined && value !== "") params.set(key, value);
  }
  const response = await fetch(root + `${clusterPrefix(cluster)}/watch/${encodeURIComponent(resource.group)}/${encodeURIComponent(resource.version)}/${encodeURIComponent(resource.resource)}?${params}`, {
    cache: "no-store",
    signal,
  });
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    throw new Error(body?.error?.message ?? `Kubernetes watch failed (${response.status})`);
  }
  onOpen?.();
  if (!response.body) throw new Error("浏览器未提供 Kubernetes watch 响应流。");
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let pending = "";
  try {
    while (true) {
      const { done, value } = await reader.read();
      pending += decoder.decode(value, { stream: !done });
      let newline = pending.indexOf("\n");
      while (newline >= 0) {
        const line = pending.slice(0, newline).trim();
        pending = pending.slice(newline + 1);
        if (line) onEvent(JSON.parse(line) as KubernetesWatchEvent);
        newline = pending.indexOf("\n");
      }
      if (done) break;
    }
    if (pending.trim()) onEvent(JSON.parse(pending) as KubernetesWatchEvent);
  } finally {
    if (signal.aborted) await reader.cancel().catch(() => undefined);
    reader.releaseLock();
  }
}

export function readKubePodLogs(cluster: string, namespace: string, name: string, query: {
  container?: string;
  all_containers?: boolean;
  previous?: boolean;
  timestamps?: boolean;
  tail_lines?: number;
}): Promise<PodLogView> {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value !== undefined) params.set(key, String(value));
  }
  return read<PodLogView>(`${clusterPrefix(cluster)}/pods/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}/logs?${params.toString()}`);
}

export function kubePodRemoteUrl(cluster: string, namespace: string, name: string, options: {
  mode: "exec" | "attach";
  container?: string;
  command?: string[];
  stdin?: boolean;
  tty?: boolean;
}): string {
  const url = new URL(`${root}${clusterPrefix(cluster)}/pods/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}/remote/${options.mode}`, window.location.href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  if (options.container) url.searchParams.set("container", options.container);
  if (options.command?.length) url.searchParams.set("command", JSON.stringify(options.command));
  url.searchParams.set("stdin", String(options.stdin ?? true));
  url.searchParams.set("tty", String(options.tty ?? true));
  return url.toString();
}

export function kubePortForwardHttpUrl(
  cluster: string,
  resource: "pods" | "services" | "deployments" | "statefulsets" | "daemonsets" | "replicasets",
  namespace: string,
  name: string,
  port: number,
): string {
  if (!Number.isInteger(port) || port < 1 || port > 65_535) throw new Error("Pod 端口必须介于 1 到 65535。");
  const query = new URLSearchParams({ path: "/" });
  return `${root}${clusterPrefix(cluster)}/${resource}/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}/port-forward/${port}/http?${query}`;
}

export function readKubeResource(cluster: string, resource: ApiResource, name: string, namespace?: string): Promise<Record<string, unknown>> {
  const params = new URLSearchParams();
  if (namespace) params.set("namespace", namespace);
  const suffix = params.size ? `?${params.toString()}` : "";
  return read<Record<string, unknown>>(`${clusterPrefix(cluster)}/resources/${encodeURIComponent(resource.group)}/${encodeURIComponent(resource.version)}/${encodeURIComponent(resource.resource)}/${encodeURIComponent(name)}${suffix}`);
}

export function readKubeXRay(cluster: string, resource: ApiResource, name: string, namespace?: string, depth = 3): Promise<XRayResponse> {
  const params = new URLSearchParams();
  if (namespace) params.set("namespace", namespace);
  params.set("depth", String(depth));
  const suffix = params.size ? `?${params.toString()}` : "";
  return read<XRayResponse>(`${clusterPrefix(cluster)}/resources/${encodeURIComponent(resource.group)}/${encodeURIComponent(resource.version)}/${encodeURIComponent(resource.resource)}/${encodeURIComponent(name)}/xray${suffix}`);
}

export function readKubeUsedBy(cluster: string, resource: ApiResource, name: string, namespace?: string): Promise<XRayResponse> {
  const params = new URLSearchParams();
  if (namespace) params.set("namespace", namespace);
  const suffix = params.size ? `?${params.toString()}` : "";
  return read<XRayResponse>(`${clusterPrefix(cluster)}/resources/${encodeURIComponent(resource.group)}/${encodeURIComponent(resource.version)}/${encodeURIComponent(resource.resource)}/${encodeURIComponent(name)}/used-by${suffix}`);
}

export async function applyKubeResource(cluster: string, resource: ApiResource, namespace: string | undefined, manifestYaml: string): Promise<Record<string, unknown>> {
  const response = await fetch(root + `${clusterPrefix(cluster)}/resources/${encodeURIComponent(resource.group)}/${encodeURIComponent(resource.version)}/${encodeURIComponent(resource.resource)}`, {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ namespace, manifest_yaml: manifestYaml }),
  });
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    throw new Error(body?.error?.message ?? `Apply failed (${response.status})`);
  }
  return await response.json() as Record<string, unknown>;
}

export async function deleteKubeResource(cluster: string, resource: ApiResource, name: string, namespace: string | undefined, uid: string): Promise<void> {
  const params = new URLSearchParams({ uid });
  if (namespace) params.set("namespace", namespace);
  const response = await fetch(root + `${clusterPrefix(cluster)}/resources/${encodeURIComponent(resource.group)}/${encodeURIComponent(resource.version)}/${encodeURIComponent(resource.resource)}/${encodeURIComponent(name)}?${params}`, { method: "DELETE" });
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    throw new Error(body?.error?.message ?? `Delete failed (${response.status})`);
  }
}

export async function setKubeNodeScheduling(cluster: string, name: string, unschedulable: boolean): Promise<Record<string, unknown>> {
  const response = await fetch(root + `${clusterPrefix(cluster)}/resources/core/v1/nodes/${encodeURIComponent(name)}/scheduling`, {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ unschedulable }),
  });
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    throw new Error(body?.error?.message ?? `Node scheduling update failed (${response.status})`);
  }
  return await response.json() as Record<string, unknown>;
}

export async function drainKubeNode(cluster: string, name: string, options: {
  force?: boolean;
  delete_emptydir_data?: boolean;
} = {}): Promise<Record<string, unknown>> {
  const response = await fetch(root + `${clusterPrefix(cluster)}/nodes/${encodeURIComponent(name)}/drain`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(options),
  });
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    throw new Error(body?.error?.message ?? `Node drain failed (${response.status})`);
  }
  return await response.json() as Record<string, unknown>;
}

export async function logout() {
  const response = await fetch(root + "/auth/logout", { method: "POST" });
  if (!response.ok) throw new Error("Logout failed");
}

export async function changeNode(cluster: string, name: string, capacity: number | null, location?: NodeLocation | null) {
  const response = await fetch(root + clusterPrefix(cluster) + "/nodes/" + encodeURIComponent(name), capacity === null
    ? { method: "DELETE" }
    : { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ capacity, location }) });
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    throw new Error(body?.error?.message ?? "节点调整失败。");
  }
}

export async function changeNodeYaml(cluster: string, manifestYaml: string, existingName?: string) {
  const response = await fetch(root + clusterPrefix(cluster) + "/nodes", {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ manifest_yaml: manifestYaml, existing_name: existingName ?? null }),
  });
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    throw new Error(body?.error?.message ?? "节点 YAML 保存失败。");
  }
}

export async function setSimulatedNodeAvailability(cluster: string, name: string, available: boolean) {
  const response = await fetch(root + clusterPrefix(cluster) + "/nodes/" + encodeURIComponent(name) + "/availability", {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ available }),
  });
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    throw new Error(body?.error?.message ?? "节点状态更新失败。");
  }
}

function clusterPrefix(cluster: string) {
  return "/clusters/" + encodeURIComponent(cluster);
}

export async function readOverview(cluster: string): Promise<Overview | null> {
  try {
    const response = await fetch(`${root}${clusterPrefix(cluster)}/overview`, { cache: "no-store" });
    return response.ok ? await response.json() as Overview : null;
  } catch {
    return null;
  }
}

export async function mutate(
  command: { kind: "submit"; input: SubmitInput } | { kind: FinishAction; id: string },
  cluster: string,
  requestId?: string,
): Promise<OperationResult> {
  const submit = command.kind === "submit";
  const path = submit ? "/tasks" : `/tasks/${encodeURIComponent(command.id)}/${command.kind}`;
  try {
    const headers = new Headers();
    if (submit) {
      headers.set("Content-Type", "application/json");
      if (requestId) headers.set("Idempotency-Key", requestId);
    }
    const response = await fetch(root + clusterPrefix(cluster) + path, submit
      ? { method: "POST", headers, body: JSON.stringify({ ...command.input, request_id: requestId }) }
      : { method: "POST" });
    if (!response.ok) {
      const body: { error?: ApiErrorBody } | null = await response.json().catch(() => null);
      return { kind: "rejected", status: response.status, error: body?.error };
    }
    const body: { task: TaskView; outcome?: "applied" | "already_applied" | "replay_queued" } = await response.json();
    if (submit && body.task && (response.status === 201 || response.status === 200)) return { kind: "accepted", task: body.task };
    if (response.status === 200 && body.task && body.outcome) {
      return { kind: "ended", task: body.task, outcome: body.outcome };
    }
  } catch {
    return { kind: "transport" };
  }
  return { kind: "transport" };
}
