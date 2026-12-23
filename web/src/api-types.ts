export type ApiTaskStatus = "QUEUED" | "RUNNING" | "COMPLETED" | "CANCELED" | "CANCELING" | "FAILED" | "UNKNOWN" | "UNCONFIRMED";

export interface TaskView {
  id: string;
  name: string;
  gpu_count: number;
  priority?: number;
  priority_class_name?: string;
  status: ApiTaskStatus;
  current_node: string | null;
  resource_name?: string | null;
  model?: string | null;
  min_memory_mib?: number | null;
  required_labels?: Record<string, string>;
  kind?: "Job" | "Deployment";
  last_reconciliation_error?: string | null;
  reconciliation_dead?: boolean;
  retry_on_node_failure?: boolean;
  attempt_count?: number;
  failure_reason?: "NODE_UNAVAILABLE" | null;
  runtime_estimate_ms?: number;
  queue_estimate?: {
    reason: "NO_SINGLE_NODE_FIT" | "RESOURCE_OR_MODEL_UNAVAILABLE" | "NODE_CONSTRAINT_MISMATCH" | "QUEUE_POLICY_BLOCKED" | "TRANSIENT_CONTENTION";
    estimated_start_in_ms: number | null;
    confidence: "LOW" | "MEDIUM" | "HIGH";
    fallback_runtime_used: boolean;
  };
  created_at_ms?: number;
}

export interface TaskListQuery {
  status?: ApiTaskStatus;
  name?: string;
  node_id?: string;
  resource_name?: string;
  model?: string;
  created_after?: string;
  created_before?: string;
  sort?: "created_at" | "priority" | "gpu_count" | "status" | "name";
  order?: "asc" | "desc";
  limit?: number;
  cursor?: string;
}

export interface TaskPage {
  items: TaskView[];
  next_cursor: string | null;
}

export interface TaskDetail {
  task: TaskView;
  allocation: {
    node_id: string | null;
    resource_name: string | null;
    model: string | null;
    gpu_indices: number[];
  };
  attempts: {
    attempt: number;
    node_id: string | null;
    started_at_ms: number;
    ended_at_ms: number | null;
    status: ApiTaskStatus;
  }[];
  transitions: {
    from_status: ApiTaskStatus | null;
    to_status: ApiTaskStatus;
    changed_at_ms: number;
    node_id: string | null;
    attempt: number;
    failure_reason: string | null;
  }[];
  kubernetes?: {
    uid: string | null;
    generation: number | null;
  };
}

export interface NodeLocation {
  label: string;
  region: string | null;
  zone: string | null;
  latitude: number | null;
  longitude: number | null;
}

export interface NodeView {
  name: string;
  total: number;
  allocated?: number;
  free?: number;
  available?: boolean;
  labels?: Record<string, string>;
  accelerators?: AcceleratorView[];
  location?: NodeLocation | null;
}

export interface AcceleratorView {
  resource_name: string;
  model: string;
  memory_mib?: number | null;
  total: number;
  allocated?: number;
  free?: number;
}

export interface Overview {
  tasks: TaskView[];
  nodes: NodeView[];
}

export interface ApiResource {
  group: string;
  version: string;
  resource: string;
  kind: string;
  namespaced: boolean;
  short_names: string[];
  verbs: string[];
  columns?: ResourceColumn[];
}

export interface ResourceColumn {
  name: string;
  path: string;
  namespace?: string | null;
  width?: number | null;
  align?: "left" | "center" | "right" | null;
  hidden?: boolean;
  wide?: boolean;
  always_visible?: boolean;
}

export interface ResourcePage {
  items: Record<string, unknown>[];
  continue_token: string | null;
  resource_version: string | null;
}

export interface XRayObject {
  relation: string;
  parent: string | null;
  depth: number;
  group: string;
  version: string;
  resource: string;
  kind: string;
  namespace: string | null;
  name: string;
  object: Record<string, unknown>;
}

export interface XRayResponse {
  root: XRayObject;
  related: XRayObject[];
  warnings: string[];
}

export interface PulseResponse {
  nodes: { total: number; ready: number; unschedulable: number } | null;
  pods: { total: number; running: number; pending: number; failed: number; succeeded: number; unknown: number } | null;
  workloads: { kind: string; total: number; desired: number; ready: number; unavailable: number }[];
  warnings: string[];
}

export interface AccessReviewResponse {
  allowed: boolean;
  denied: boolean;
  reason: string | null;
  evaluation_error: string | null;
}

export interface AccessRulesResponse {
  resource_rules: { verbs: string[]; api_groups: string[]; resources: string[]; resource_names: string[] }[];
  non_resource_rules: { verbs: string[]; non_resource_urls: string[] }[];
  incomplete: boolean;
  evaluation_error: string | null;
}


export interface KubernetesWatchEvent {
  type: "ADDED" | "MODIFIED" | "DELETED" | "BOOKMARK" | "ERROR" | string;
  object: Record<string, unknown>;
}

export interface PodLogView { logs: string }
