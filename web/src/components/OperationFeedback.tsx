import { Notice } from "./ui/Notice";
import type { TaskView } from "../api-types";
import type { FinishAction } from "./TaskActions";
import { statusLabel } from "./TaskTable";

export type Operation = "submit" | FinishAction;
export type ApiErrorBody = { code: string; message: string; task: TaskView | null };
export type OperationResult =
  | { kind: "accepted"; task: TaskView }
  | { kind: "ended"; outcome: "applied" | "already_applied" | "replay_queued"; task: TaskView }
  | { kind: "rejected"; status: number; error?: ApiErrorBody }
  | { kind: "transport" };

export function shouldRefresh(result: OperationResult): boolean {
  return result.kind === "accepted" || result.kind === "ended" ||
    (result.kind === "rejected" && result.status === 409);
}

function feedbackText(operation: Operation, result: OperationResult): string {
  switch (result.kind) {
    case "accepted":
      if (result.task.status === "QUEUED") return "任务已受理，等待调度。";
      if (result.task.status === "RUNNING") return "任务已受理并开始运行。";
      return `任务已受理，当前状态为${statusLabel[result.task.status]}。`;
    case "ended":
      if (result.outcome === "replay_queued") return "已重新排入后台协调队列。";
      if (operation === "cancel" && result.task.status === "CANCELING") {
        return "已请求取消，等待 Kubernetes 确认资源删除。";
      }
      if (result.outcome === "already_applied") return "此操作已执行，任务状态已确认。";
      return operation === "complete" ? "任务已完成。" : "任务已取消。";
    case "transport":
      return "连接中断，暂时无法确认操作结果。请手动刷新核对。";
    case "rejected":
      if (result.status === 409) {
        return result.error?.task
          ? `操作冲突，服务端当前状态为${statusLabel[result.error.task.status]}。`
          : result.error?.message ?? "任务状态已变化。";
      }
      if (result.status === 404) return "任务不存在。请手动刷新核对。";
      if (result.status === 503) return result.error?.message ?? "服务暂不可用。请手动刷新核对。";
      return result.error?.message ?? "操作未成功。";
  }
}

export function OperationFeedback({ operation, result }: { operation: Operation; result: OperationResult }) {
  const okay = result.kind === "accepted" || result.kind === "ended";
  return <Notice success={okay}>{feedbackText(operation, result)}</Notice>;
}
