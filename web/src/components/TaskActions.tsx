import type { TaskView } from "../api-types";

export type FinishAction = "complete" | "cancel";
export type TaskActionsProps = {
  task: TaskView;
  busy: boolean;
  onAction: (id: string, action: FinishAction) => void;
};

export function TaskActions({ task, busy, onAction }: TaskActionsProps) {
  if (task.status === "COMPLETED" || task.status === "CANCELED") return null;
  return (
    <div className="task-actions">
      {task.status === "RUNNING" && (
        <button type="button" disabled={busy} aria-label={`完成 ${task.name}`}
          onClick={() => onAction(task.id, "complete")}>完成</button>
      )}
      <button type="button" disabled={busy} aria-label={`取消 ${task.name}`}
        onClick={() => onAction(task.id, "cancel")}>取消</button>
    </div>
  );
}
