import { Inbox } from "lucide-react";
import type { TaskView } from "../api-types";
import { TaskActions, type FinishAction } from "./TaskActions";

export type TaskTableProps = {
  tasks: TaskView[];
  busy: boolean;
  allowComplete?: boolean;
  readOnly?: boolean;
  onAction: (id: string, action: FinishAction) => void;
};

export const statusLabel = {
  QUEUED: "等待中",
  RUNNING: "运行中",
  COMPLETED: "已完成",
  CANCELED: "已取消",
  CANCELING: "取消中",
  FAILED: "失败",
  UNKNOWN: "工作负载已不可见",
  UNCONFIRMED: "提交待确认",
} as const;

const statusTone: Record<TaskView["status"], string> = {
  QUEUED: "bg-amber-50 text-amber-900 ring-amber-200",
  RUNNING: "bg-emerald-50 text-emerald-900 ring-emerald-200",
  COMPLETED: "bg-sky-50 text-sky-900 ring-sky-200",
  CANCELED: "bg-canvas text-muted ring-line",
  CANCELING: "bg-amber-50 text-amber-900 ring-amber-200",
  FAILED: "bg-rose-50 text-rose-900 ring-rose-200",
  UNKNOWN: "bg-canvas text-muted ring-line",
  UNCONFIRMED: "bg-amber-50 text-amber-900 ring-amber-200",
};

const queueReasonLabel: Record<NonNullable<TaskView["queue_estimate"]>["reason"], string> = {
  NO_SINGLE_NODE_FIT: "单节点 GPU 数不足",
  RESOURCE_OR_MODEL_UNAVAILABLE: "资源或型号不可用",
  NODE_CONSTRAINT_MISMATCH: "节点标签或显存约束不匹配",
  QUEUE_POLICY_BLOCKED: "受队列策略或占用阻塞",
  TRANSIENT_CONTENTION: "调度时发生并发竞争",
};

function formatEta(milliseconds: number | null): string {
  if (milliseconds === null) return "暂无可预测开始时间";
  if (milliseconds < 1_000) return "预计很快开始";
  if (milliseconds < 60_000) return `预计约 ${Math.ceil(milliseconds / 1_000)} 秒后开始`;
  return `预计约 ${Math.ceil(milliseconds / 60_000)} 分钟后开始`;
}

export function TaskTable({ tasks, busy, onAction, allowComplete = true, readOnly = false }: TaskTableProps) {
  if (tasks.length === 0) {
    return (
      <div className="rounded-xl border border-dashed border-line bg-canvas/50 py-9 text-center text-sm text-muted">
        <Inbox aria-hidden="true" className="mx-auto mb-2 size-5" />暂无任务
      </div>
    );
  }
  const cell = "px-4 py-3";
  return (
    <div className="overflow-x-auto rounded-xl border border-line" tabIndex={0} role="region" aria-label="任务表格">
      <table className="w-full min-w-[36rem] table-fixed text-left text-sm" aria-label="任务列表">
        <thead className="border-b border-line bg-canvas text-xs whitespace-nowrap text-muted">
          <tr>
            <th className={`${cell} w-[32%]`}>任务名称</th>
            <th className={cell}>类型</th>
            <th className={cell}>GPU 卡数</th>
            <th className={cell}>优先级</th>
            <th className={cell}>状态</th>
            {allowComplete && <th className={cell}>当前节点</th>}
            <th className={`${cell} w-28 text-right`}>操作</th>
          </tr>
        </thead>
        <tbody className="divide-y divide-line">
          {tasks.map((task) => (
            <tr key={task.id} className="hover:bg-canvas/65 motion-safe:transition-colors">
              <th scope="row" className={`${cell} font-medium wrap-anywhere`}>
                {task.name}
                {(task.model || task.resource_name || task.min_memory_mib || Object.keys(task.required_labels ?? {}).length > 0) && <span className="mt-1 block font-normal text-xs text-muted">
                  {[task.model, task.resource_name, task.min_memory_mib ? `${Math.round(task.min_memory_mib / 1024)} GiB/卡` : undefined,
                    ...Object.entries(task.required_labels ?? {}).map(([key, value]) => `${key}=${value}`)].filter(Boolean).join(" · ")}
                </span>}
                {(task.attempt_count !== undefined || task.retry_on_node_failure || task.failure_reason) && <span className="mt-1 block font-normal text-xs text-muted">
                  尝试 {task.attempt_count ?? (task.retry_on_node_failure ? 1 : 0)} 次{task.retry_on_node_failure ? " · 节点故障可重试" : ""}{task.failure_reason ? " · 上次失败：节点不可用" : ""}
                </span>}
                {task.queue_estimate && <span className="mt-1 block font-normal text-xs text-muted" title={task.queue_estimate.fallback_runtime_used ? "任务历史不足，使用 QUEUE_ETA_FALLBACK_RUNTIME_MS 配置值进行估算。" : undefined}>
                  {queueReasonLabel[task.queue_estimate.reason]} · {formatEta(task.queue_estimate.estimated_start_in_ms)} · 可信度 {task.queue_estimate.confidence}{task.queue_estimate.fallback_runtime_used ? " · 使用配置回退时长" : ""}
                </span>}
              </th>
              <td className={cell}><span className="rounded-full bg-canvas px-2 py-1 text-xs text-muted">{task.kind ?? "模拟任务"}</span></td>
              <td className={`${cell} tabular-nums`}>{task.gpu_count}</td>
              <td className={`${cell} text-xs tabular-nums`}>{task.priority_class_name ?? task.priority ?? "—"}</td>
              <td className={cell}>
                <span key={task.status} className={`inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 text-xs font-medium ring-1 ring-inset motion-safe:animate-enter ${statusTone[task.status]}`}>
                  <span aria-hidden="true" className="size-1.5 shrink-0 rounded-full bg-current opacity-70" />{statusLabel[task.status]}
                </span>
                {task.last_reconciliation_error && <p className="mt-1 max-w-56 text-xs text-rose-700" title={task.last_reconciliation_error}>{task.last_reconciliation_error}</p>}
              </td>
              {allowComplete && <td className={`${cell} font-mono text-xs text-muted wrap-anywhere`}>{task.current_node ?? "未分配"}</td>}
              <td className={cell}><TaskActions task={task} busy={busy} readOnly={readOnly} allowComplete={allowComplete} onAction={onAction} /></td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
