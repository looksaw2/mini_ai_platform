export type ApiTaskStatus = "QUEUED" | "RUNNING" | "COMPLETED" | "CANCELED" | "FAILED" | "UNKNOWN" | "UNCONFIRMED";

export interface TaskView {
  id: string;
  name: string;
  gpu_count: number;
  status: ApiTaskStatus;
  current_node: string | null;
}

export interface NodeView {
  name: string;
  total: number;
  allocated?: number;
  free?: number;
}

export interface Overview {
  tasks: TaskView[];
  nodes: NodeView[];
}
