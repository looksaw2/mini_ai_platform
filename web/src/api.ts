import type { Overview, TaskView } from "./api-types";
import type { ApiErrorBody, OperationResult } from "./components/OperationFeedback";
import type { SubmitInput } from "./components/SubmitForm";
import type { FinishAction } from "./components/TaskActions";

const root = "/api/v1";

export async function readOverview(): Promise<Overview | null> {
  try {
    const response = await fetch(`${root}/overview`, { cache: "no-store" });
    return response.ok ? await response.json() as Overview : null;
  } catch {
    return null;
  }
}

export async function mutate(
  command: { kind: "submit"; input: SubmitInput } | { kind: FinishAction; id: string },
): Promise<OperationResult> {
  const submit = command.kind === "submit";
  const path = submit ? "/tasks" : `/tasks/${encodeURIComponent(command.id)}/${command.kind}`;
  try {
    const response = await fetch(root + path, submit
      ? { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(command.input) }
      : { method: "POST" });
    if (!response.ok) {
      const body: { error?: ApiErrorBody } | null = await response.json().catch(() => null);
      return { kind: "rejected", status: response.status, error: body?.error };
    }
    const body: { task: TaskView; outcome?: "applied" | "already_applied" } = await response.json();
    if (response.status === 201 && body.task) return { kind: "accepted", task: body.task };
    if (response.status === 200 && body.task && body.outcome) {
      return { kind: "ended", task: body.task, outcome: body.outcome };
    }
  } catch {
    return { kind: "transport" };
  }
  return { kind: "transport" };
}
