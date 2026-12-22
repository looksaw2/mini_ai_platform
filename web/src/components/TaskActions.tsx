import { Button } from "./ui/Controls";
import type { TaskView } from "../api-types";

export type FinishAction = "complete" | "cancel" | "replay";
export type TaskActionsProps = {
  task: TaskView;
  busy: boolean;
  readOnly?: boolean;
  allowComplete?: boolean;
  onAction: (id: string, action: FinishAction) => void;
};

export function TaskActions({ task, busy, readOnly = false, onAction, allowComplete = true }: TaskActionsProps) {
  if (task.reconciliation_dead) {
    return <div className="flex justify-end">
      <Button variant="ghost" compact type="button" disabled={busy || readOnly} aria-label={`重试协调 ${task.name}`}
        onClick={() => onAction(task.id, "replay")}>重试协调</Button>
    </div>;
  }
  if (task.status !== "QUEUED" && task.status !== "RUNNING" && task.status !== "UNCONFIRMED") return null;
  return (
    <div className="flex flex-wrap justify-end gap-1">
      {allowComplete && task.status === "RUNNING" && (
        <Button variant="ghost" compact type="button" disabled={busy || readOnly} aria-label={`完成 ${task.name}`}
          onClick={() => onAction(task.id, "complete")}>完成</Button>
      )}
      <Button variant="ghost" compact type="button" disabled={busy || readOnly} aria-label={`取消 ${task.name}`}
        onClick={() => onAction(task.id, "cancel")}>取消</Button>
    </div>
  );
}
