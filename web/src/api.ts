import type { NodeLocation, Overview, TaskView } from "./api-types";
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
  gpu_resource?: string | null;
  refresh_interval_ms?: number;
}

async function read<T>(path: string): Promise<T> {
  const response = await fetch(root + path, { cache: "no-store" });
  if (!response.ok) throw new Error("Request failed");
  return await response.json() as T;
}
export function readSession() { return read<ConsoleSession>("/auth/session"); }
export function readClusters() { return read<Cluster[]>("/clusters"); }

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
    const body: { task: TaskView; outcome?: "applied" | "already_applied" } = await response.json();
    if (submit && body.task && (response.status === 201 || response.status === 200)) return { kind: "accepted", task: body.task };
    if (response.status === 200 && body.task && body.outcome) {
      return { kind: "ended", task: body.task, outcome: body.outcome };
    }
  } catch {
    return { kind: "transport" };
  }
  return { kind: "transport" };
}
