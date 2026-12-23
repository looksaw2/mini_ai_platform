import { useEffect, useRef, useState } from "react";
import { readTaskDetail, readTasks } from "../api";
import type { TaskDetail, TaskListQuery, TaskPage } from "../api-types";
import { TaskTable, statusLabel } from "./TaskTable";
import type { FinishAction } from "./TaskActions";
import { Button } from "./ui/Controls";

type SortField = NonNullable<TaskListQuery["sort"]>;
type SortOrder = NonNullable<TaskListQuery["order"]>;
type Filters = Pick<TaskListQuery, "status" | "name" | "node_id" | "resource_name" | "model" | "created_after" | "created_before">;

const emptyFilters: Filters = {};
const statuses = ["QUEUED", "RUNNING", "COMPLETED", "CANCELED", "FAILED"] as const;
const reasonLabels: Record<NonNullable<TaskDetail["task"]["queue_estimate"]>["reason"], string> = {
  NO_SINGLE_NODE_FIT: "单节点 GPU 数不足",
  RESOURCE_OR_MODEL_UNAVAILABLE: "资源或型号不可用",
  NODE_CONSTRAINT_MISMATCH: "节点约束不匹配",
  QUEUE_POLICY_BLOCKED: "受队列策略或占用阻塞",
  TRANSIENT_CONTENTION: "调度时发生并发竞争",
};

function toIso(value: string): string | undefined {
  if (!value) return undefined;
  const date = new Date(value);
  return Number.isNaN(date.valueOf()) ? undefined : date.toISOString();
}

function timestamp(value: number | null): string {
  return value === null ? "进行中" : new Date(value).toLocaleString();
}

export function TaskBrowser({ cluster, busy, onAction, readOnly = false, allowComplete = true, refreshToken = 0 }: {
  cluster: string;
  busy: boolean;
  onAction: (id: string, action: FinishAction) => void;
  readOnly?: boolean;
  allowComplete?: boolean;
  refreshToken?: number;
}) {
  const [draft, setDraft] = useState<Filters>({ ...emptyFilters });
  const [filters, setFilters] = useState<Filters>({ ...emptyFilters });
  const [sort, setSort] = useState<{ field: SortField; order: SortOrder }>({ field: "created_at", order: "desc" });
  const [cursors, setCursors] = useState<(string | undefined)[]>([undefined]);
  const [pageIndex, setPageIndex] = useState(0);
  const [page, setPage] = useState<TaskPage | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [detail, setDetail] = useState<TaskDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState("");
  const requestSequence = useRef(0);
  const detailSequence = useRef(0);

  useEffect(() => {
    const sequence = ++requestSequence.current;
    setLoading(true);
    setError("");
    const query: TaskListQuery = { ...filters, sort: sort.field, order: sort.order, limit: 25, cursor: cursors[pageIndex] };
    void readTasks(cluster, query).then((result) => {
      if (sequence === requestSequence.current) setPage(result);
    }).catch((reason: unknown) => {
      if (sequence === requestSequence.current) setError(reason instanceof Error ? reason.message : "读取任务失败。");
    }).finally(() => {
      if (sequence === requestSequence.current) setLoading(false);
    });
    return () => { ++requestSequence.current; };
  }, [cluster, filters, sort, cursors, pageIndex, refreshToken]);

  async function openDetail(id: string) {
    const sequence = ++detailSequence.current;
    setDetail(null);
    setDetailError("");
    setDetailLoading(true);
    try {
      const result = await readTaskDetail(cluster, id);
      if (sequence === detailSequence.current) setDetail(result);
    } catch (reason) {
      if (sequence === detailSequence.current) setDetailError(reason instanceof Error ? reason.message : "读取任务详情失败。");
    } finally {
      if (sequence === detailSequence.current) setDetailLoading(false);
    }
  }

  function applyFilters(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setFilters({
      ...draft,
      name: draft.name?.trim() || undefined,
      node_id: draft.node_id?.trim() || undefined,
      resource_name: draft.resource_name?.trim() || undefined,
      model: draft.model?.trim() || undefined,
      created_after: toIso(draft.created_after ?? ""),
      created_before: toIso(draft.created_before ?? ""),
    });
    setCursors([undefined]);
    setPageIndex(0);
  }

  function changeSort(field: SortField) {
    setSort((current) => ({ field, order: current.field === field && current.order === "asc" ? "desc" : "asc" }));
    setCursors([undefined]);
    setPageIndex(0);
  }

  const fieldClass = "min-w-0 rounded-lg border border-line bg-white px-3 py-2 text-sm outline-none focus:border-forest focus:ring-2 focus:ring-forest/15";
  return <div className="space-y-4">
    <form onSubmit={applyFilters} className="grid gap-2 rounded-xl border border-line bg-canvas/40 p-3 sm:grid-cols-2 xl:grid-cols-4" aria-label="任务筛选">
      <label className="grid gap-1 text-xs font-medium text-muted">任务名称<input className={fieldClass} aria-label="任务名称" value={draft.name ?? ""} onChange={(event) => setDraft({ ...draft, name: event.target.value })} /></label>
      <label className="grid gap-1 text-xs font-medium text-muted">任务状态<select className={fieldClass} aria-label="任务状态" value={draft.status ?? ""} onChange={(event) => setDraft({ ...draft, status: (event.target.value || undefined) as Filters["status"] })}><option value="">全部状态</option>{statuses.map((status) => <option key={status} value={status}>{statusLabel[status]}</option>)}</select></label>
      <label className="grid gap-1 text-xs font-medium text-muted">节点 ID<input className={fieldClass} aria-label="节点 ID" value={draft.node_id ?? ""} onChange={(event) => setDraft({ ...draft, node_id: event.target.value })} /></label>
      <label className="grid gap-1 text-xs font-medium text-muted">GPU 资源<input className={fieldClass} aria-label="GPU 资源" value={draft.resource_name ?? ""} onChange={(event) => setDraft({ ...draft, resource_name: event.target.value })} placeholder="nvidia.com/gpu" /></label>
      <label className="grid gap-1 text-xs font-medium text-muted">GPU 型号<input className={fieldClass} aria-label="GPU 型号" value={draft.model ?? ""} onChange={(event) => setDraft({ ...draft, model: event.target.value })} /></label>
      <label className="grid gap-1 text-xs font-medium text-muted">创建时间从<input className={fieldClass} aria-label="创建时间从" type="datetime-local" value={draft.created_after ?? ""} onChange={(event) => setDraft({ ...draft, created_after: event.target.value })} /></label>
      <label className="grid gap-1 text-xs font-medium text-muted">创建时间到<input className={fieldClass} aria-label="创建时间到" type="datetime-local" value={draft.created_before ?? ""} onChange={(event) => setDraft({ ...draft, created_before: event.target.value })} /></label>
      <div className="flex items-end"><Button type="submit" variant="accent">筛选</Button></div>
    </form>
    {error && <p role="alert" className="rounded-lg border border-rose-200 bg-rose-50 px-3 py-2 text-sm text-rose-800">{error}</p>}
    {loading && <p role="status" className="text-sm text-muted">正在读取任务…</p>}
    {page && <TaskTable tasks={page.items} busy={busy} readOnly={readOnly} allowComplete={allowComplete} onAction={onAction} onDetail={(id) => void openDetail(id)} sort={sort} onSort={changeSort} />}
    <nav className="flex items-center justify-between gap-3" aria-label="任务分页">
      <span className="text-xs text-muted">第 {pageIndex + 1} 页 · 每页最多 25 条</span>
      <div className="flex gap-2">
        <Button type="button" variant="outline" disabled={pageIndex === 0 || loading} onClick={() => setPageIndex((index) => Math.max(0, index - 1))}>上一页</Button>
        <Button type="button" variant="outline" disabled={!page?.next_cursor || loading} onClick={() => {
          if (!page?.next_cursor) return;
          setCursors((existing) => [...existing.slice(0, pageIndex + 1), page.next_cursor!]);
          setPageIndex((index) => index + 1);
        }}>下一页</Button>
      </div>
    </nav>
    {(detail || detailLoading || detailError) && <div className="fixed inset-0 z-50 flex justify-end bg-ink/35" role="presentation" onMouseDown={(event) => { if (event.target === event.currentTarget) { setDetail(null); setDetailError(""); } }}>
      <section className="h-full w-full max-w-xl overflow-y-auto border-l border-line bg-white p-5 shadow-2xl sm:p-7" role="dialog" aria-modal="true" aria-label="任务详情">
        <div className="flex items-center justify-between"><h2 className="text-lg font-semibold">任务详情</h2><Button type="button" variant="ghost" onClick={() => { ++detailSequence.current; setDetail(null); setDetailError(""); }}>关闭</Button></div>
        {detailLoading && <p role="status" className="mt-5 text-sm text-muted">正在读取任务详情…</p>}
        {detailError && <p role="alert" className="mt-5 text-sm text-rose-800">{detailError}</p>}
        {detail && <div className="mt-5 space-y-6 text-sm">
          <section className="space-y-2"><h3 className="font-semibold">{detail.task.name}</h3><p className="text-muted">状态：{statusLabel[detail.task.status]} · GPU：{detail.task.gpu_count} · 节点：{detail.allocation.node_id ?? detail.task.current_node ?? "未分配"}</p>
            {detail.task.queue_estimate && <p className="rounded-lg bg-amber-50 p-3 text-amber-950">{reasonLabels[detail.task.queue_estimate.reason]} · {detail.task.queue_estimate.estimated_start_in_ms === null ? "暂无可预测开始时间" : `预计 ${Math.ceil(detail.task.queue_estimate.estimated_start_in_ms / 1000)} 秒后开始`} · 可信度 {detail.task.queue_estimate.confidence}</p>}
            {detail.kubernetes && <p className="font-mono text-xs text-muted">Kubernetes UID：{detail.kubernetes.uid ?? "未观察到"} · generation：{detail.kubernetes.generation ?? "未观察到"}</p>}
          </section>
          <section><h3 className="mb-2 font-semibold">GPU 分配</h3><p>资源：{detail.allocation.resource_name ?? "—"} · 型号：{detail.allocation.model ?? "—"} · 卡位：{detail.allocation.gpu_indices.length ? detail.allocation.gpu_indices.join(", ") : "—"}</p></section>
          <section><h3 className="mb-2 font-semibold">执行尝试（{detail.attempts.length}）</h3><ol className="space-y-2">{detail.attempts.map((attempt) => <li key={attempt.attempt} className="rounded-lg border border-line p-3">尝试 {attempt.attempt} · {statusLabel[attempt.status]} · {attempt.node_id ?? "未分配"}<span className="mt-1 block text-xs text-muted">{timestamp(attempt.started_at_ms)} → {timestamp(attempt.ended_at_ms)}</span></li>)}</ol></section>
          <section><h3 className="mb-2 font-semibold">状态变更（{detail.transitions.length}）</h3><ol className="space-y-2">{detail.transitions.map((transition, index) => <li key={`${transition.changed_at_ms}-${index}`} className="rounded-lg border border-line p-3">{transition.from_status ? `${statusLabel[transition.from_status]} → ` : "初始状态 → "}{statusLabel[transition.to_status]}<span className="mt-1 block text-xs text-muted">{timestamp(transition.changed_at_ms)}{transition.node_id ? ` · ${transition.node_id}` : ""}{transition.failure_reason ? ` · ${transition.failure_reason}` : ""}</span></li>)}</ol></section>
        </div>}
      </section>
    </div>}
  </div>;
}
