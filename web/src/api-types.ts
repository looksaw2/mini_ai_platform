export type ApiTaskStatus = "QUEUED" | "RUNNING" | "COMPLETED" | "CANCELED" | "FAILED" | "UNKNOWN" | "UNCONFIRMED";

export interface TaskView {
  id: string;
  name: string;
  gpu_count: number;
  status: ApiTaskStatus;
  current_node: string | null;
  kind?: "Job" | "Deployment";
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
  location?: NodeLocation | null;
}

export interface Overview {
  tasks: TaskView[];
  nodes: NodeView[];
}
