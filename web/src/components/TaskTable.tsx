import type { TaskView } from "../api-types";
import { TaskActions, type FinishAction } from "./TaskActions";

export type TaskTableProps = {
  tasks: TaskView[];
  busy: boolean;
  allowComplete?: boolean;
  onAction: (id: string, action: FinishAction) => void;
};

export const statusLabel = {
  QUEUED: "等待中",
  RUNNING: "运行中",
  COMPLETED: "已完成",
  CANCELED: "已取消",
  FAILED: "失败",
  UNKNOWN: "Job 已不可见",
  UNCONFIRMED: "提交待确认",
} as const;

export function TaskTable({ tasks, busy, onAction, allowComplete = true }: TaskTableProps) {
  return (
    <div className="table-scroll">
      <table aria-label="任务列表">
        <thead><tr><th>任务名称</th><th>GPU 卡数</th><th>状态</th>{allowComplete && <th>当前节点</th>}<th>操作</th></tr></thead>
        <tbody>
          {tasks.length === 0 && <tr><td colSpan={allowComplete ? 5 : 4}>暂无任务</td></tr>}
          {tasks.map((task) => (
            <tr key={task.id}>
              <th scope="row">{task.name}</th>
              <td>{task.gpu_count}</td>
              <td><span className="task-status" data-status={task.status}>{statusLabel[task.status]}</span></td>
              {allowComplete && <td>{task.current_node ?? "未分配"}</td>}
              <td><TaskActions task={task} busy={busy} allowComplete={allowComplete} onAction={onAction} /></td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
