import { Activity, Layers3, ListTodo, Plus, RefreshCw, Server, Timer } from "lucide-react";
import { lazy, Suspense, useCallback, useEffect, useRef, useState } from "react";
import { mutate, readOverview, readSession, readClusters, logout, type Cluster, type ConsoleSession } from "./api";
import { ConsoleHero, ConsoleNav } from "./components/ConsoleHeader";
import { ConsoleSidebar } from "./components/ConsoleSidebar";
import { Button } from "./components/ui/Controls";
import { Notice } from "./components/ui/Notice";
import { NodeEditor } from "./components/NodeEditor";
import { NodeUsage } from "./components/NodeUsage";
import { OperationFeedback, shouldRefresh, type Operation, type OperationResult } from "./components/OperationFeedback";
import { SubmitForm } from "./components/SubmitForm";
import { TaskBrowser } from "./components/TaskBrowser";
import { KubernetesConsole } from "./components/KubernetesConsole";
import { beginRead, initialReadState, settleRead } from "./overview-state";

const Globe = lazy(() => import("./components/Globe").then(({ Globe }) => ({ default: Globe })));

export default function App() {
  const [session, setSession] = useState<ConsoleSession | null>(null);
  const [clusters, setClusters] = useState<Cluster[]>([]);
  const [selectedId, setSelectedId] = useState("");
  const [busy, setBusy] = useState(false);
  const [catalogLoading, setCatalogLoading] = useState(true);
  const [error, setError] = useState("");
  useEffect(() => {
    let active = true;
    void (async () => {
      try {
        const result = await readSession();
        if (!active) return;
        setSession(result);
        if (!result.enabled || result.user) {
          const available = await readClusters();
          if (active) setClusters(available);
        }
      } catch {
        if (active) setError("无法读取登录或集群状态，请刷新页面。");
      } finally {
        if (active) setCatalogLoading(false);
      }
    })();
    return () => { active = false; };
  }, []);

  const selected = clusters.find((cluster) => cluster.id === selectedId)
    ?? clusters[0];
  const kubernetesCluster = clusters.find((cluster) => cluster.kind === "kubernetes");

  return (
    <main className="mx-auto max-w-[96rem] px-4 pb-14 sm:px-8">
      <ConsoleNav username={session?.user?.username} onLogout={async () => {
        try {
          await logout();
          setSession({ enabled: true, user: null });
          setClusters([]);
          setSelectedId("");
          setError("");
        } catch { setError("退出失败，请重试。"); }
      }} />
      <div className="mt-5 grid items-start gap-4 sm:mt-7 lg:grid-cols-[14rem_minmax(0,1fr)] lg:gap-5 xl:grid-cols-[15rem_minmax(0,1fr)]">
        <ConsoleSidebar clusters={clusters} selected={selected} onSelect={setSelectedId} busy={busy}
          signedOut={session?.enabled === true && !session.user} loading={catalogLoading} />
        <div className="min-w-0 space-y-5 sm:space-y-6">
          {error && <Notice>{error}</Notice>}
          {session?.enabled && !session.user && <ConsoleHero guest />}
          {selected && <Dashboard key={selected.id} cluster={selected} admin={session?.user?.admin === true}
            onBusy={setBusy} hasKubernetesCluster={Boolean(kubernetesCluster)}
            onSelectKubernetes={() => { if (kubernetesCluster) setSelectedId(kubernetesCluster.id); }} />}
          {!catalogLoading && !selected && session && (!session.enabled || session.user) && !error &&
            <Notice>此部署没有配置可用集群。</Notice>}
        </div>
      </div>
    </main>
  );
}

function Dashboard({ cluster, admin, onBusy, hasKubernetesCluster, onSelectKubernetes }: {
  cluster: Cluster; admin: boolean; onBusy: (busy: boolean) => void;
  hasKubernetesCluster: boolean; onSelectKubernetes: () => void;
}) {
  const [read, setRead] = useState(initialReadState);
  const [busy, setBusy] = useState(false);
  const [taskRefreshVersion, setTaskRefreshVersion] = useState(0);
  const [feedback, setFeedback] = useState<{ operation: Operation; result: OperationResult } | null>(null);
  const [view, setView] = useState<"overview" | "resources">("overview");
  const readSeq = useRef(0);
  const writing = useRef(false);
  const mounted = useRef(false);
  const hasSuccessfulOverview = useRef(false);

  const refresh = useCallback(async () => {
    const seq = ++readSeq.current;
    setRead((state) => beginRead(state, seq));
    const result = await readOverview(cluster.id);
    if (seq === readSeq.current && mounted.current) {
      setRead((state) => settleRead(state, seq, result));
      if (result && hasSuccessfulOverview.current) setTaskRefreshVersion((version) => version + 1);
      if (result) hasSuccessfulOverview.current = true;
      setFeedback((previous) => {
        if (!result || previous?.result.kind !== "accepted") return previous;
        const submitted = previous.result.task;
        const current = result.tasks.find((task) => task.id === submitted.id);
        return current && current.status !== submitted.status ? null : previous;
      });
    }
  }, [cluster.id]);

  useEffect(() => {
    mounted.current = true;
    void refresh();
    return () => {
      mounted.current = false;
      ++readSeq.current;
    };
  }, [refresh]);

  // Wait for the last read to finish before scheduling another one.
  useEffect(() => {
    const delay = cluster.refresh_interval_ms;
    if (!delay || busy || read.phase === "idle" || read.phase === "loading") return;
    const timer = window.setTimeout(() => {
      if (!writing.current) void refresh();
    }, delay);
    return () => window.clearTimeout(timer);
  }, [cluster.refresh_interval_ms, read, busy, refresh]);

  const pending = useRef<{ signature: string; id: string } | null>(null);
  const simulation = cluster.kind === "simulation";

  async function write(command: Parameters<typeof mutate>[0]) {
    if (writing.current) return;
    writing.current = true;
    setBusy(true);
    onBusy(true);
    setFeedback(null);
    try {
      if (command.kind === "submit") {
        const signature = JSON.stringify(command.input);
        if (pending.current?.signature !== signature) {
          pending.current = { signature, id: crypto.randomUUID() };
        }
      }
      const result = await mutate(command, cluster.id, pending.current?.id);
      if (result.kind === "accepted") pending.current = null;
      if (!mounted.current) return;
      setFeedback({ operation: command.kind, result });
      if (shouldRefresh(result)) await refresh();
    } finally {
      writing.current = false;
      onBusy(false);
      if (mounted.current) setBusy(false);
    }
  }

  const snapshot = read.overview;
  const loading = read.phase === "loading";

  return (
    <>
      <ConsoleHero label={cluster.label}>
        <div className="mt-6">
          <Button type="button" variant="accent" onClick={() => void refresh()} disabled={loading}>
            <RefreshCw aria-hidden="true" className={`size-4 ${loading ? "motion-safe:animate-spin" : ""}`} />刷新状态
          </Button>
        </div>
      </ConsoleHero>

      {cluster.kind === "kubernetes" && <div className="flex gap-2" role="tablist" aria-label="集群功能">
        <button type="button" role="tab" aria-selected={view === "overview"} className={`rounded-lg px-4 py-2 text-sm font-medium motion-safe:transition-colors ${view === "overview" ? "bg-ink text-white" : "border border-line bg-white text-muted hover:text-ink"}`} onClick={() => setView("overview")}>GPU 概览</button>
        <button type="button" role="tab" aria-selected={view === "resources"} className={`rounded-lg px-4 py-2 text-sm font-medium motion-safe:transition-colors ${view === "resources" ? "bg-ink text-white" : "border border-line bg-white text-muted hover:text-ink"}`} onClick={() => setView("resources")}>Kubernetes 资源</button>
      </div>}

      {view === "resources" && cluster.kind === "kubernetes" ?
        <KubernetesConsole cluster={cluster.id} defaultNamespace={cluster.default_namespace} refreshIntervalMs={cluster.refresh_interval_ms} readOnly={cluster.read_only || !admin} /> : <>

      {read.phase === "stale" && <Notice>数据未刷新，当前显示上次成功读取的记录。</Notice>}
      {read.phase === "error" && <Notice>读取状态失败，请刷新重试。</Notice>}
      {loading && !snapshot && <p role="status" className="text-sm text-muted">正在读取任务和节点状态…</p>}
      {snapshot && <Suspense fallback={<div role="status" className="min-h-80 animate-pulse rounded-2xl border border-line bg-canvas" /> }>
        <Globe nodes={snapshot.nodes} />
      </Suspense>}
      {snapshot && (
        <dl className="grid grid-cols-3 divide-x divide-line overflow-hidden rounded-2xl border border-line bg-white motion-safe:animate-enter">
          {[
            { title: "GPU 容量", value: snapshot.nodes.reduce((total, node) => total + node.total, 0), icon: Layers3 },
            { title: "运行任务", value: snapshot.tasks.filter(({ status }) => status === "RUNNING").length, icon: Activity },
            { title: "排队任务", value: snapshot.tasks.filter(({ status }) => status === "QUEUED").length, icon: Timer },
          ].map(({ title, value, icon: Icon }) => (
            <div key={title} className="px-3 py-3.5 sm:px-5 sm:py-4">
              <dt className="flex items-center gap-2 text-xs font-medium text-muted sm:text-sm">
                <Icon aria-hidden="true" className="hidden size-4 text-forest sm:block" />{title}
              </dt>
              <dd className="mt-1 text-2xl font-semibold tabular-nums sm:text-3xl">{value}</dd>
            </div>
          ))}
        </dl>
      )}

      <div className="grid items-start gap-5 xl:grid-cols-[minmax(0,1.8fr)_minmax(19rem,1fr)]">
        <section className="min-w-0 space-y-4 rounded-2xl border border-line bg-white p-4 sm:p-5" aria-labelledby="cluster-title">
          <h2 id="cluster-title" className="flex items-center gap-2 font-semibold">
            <Server aria-hidden="true" className="size-4 text-forest" />节点资源
          </h2>
          {snapshot && <NodeUsage nodes={snapshot.nodes} />}
          {admin && simulation && snapshot && <NodeEditor cluster={cluster.id} nodes={snapshot.nodes} onChanged={refresh} />}
        </section>

        <section className="min-w-0 space-y-4 rounded-2xl border border-line bg-white p-4 sm:p-5" aria-labelledby="submit-title">
          <h2 id="submit-title" className="flex items-center gap-2 font-semibold">
            <Plus aria-hidden="true" className="size-4 text-forest" />新建任务
          </h2>
          <SubmitForm busy={busy} cluster={cluster.id} readOnly={cluster.kind === "kubernetes" && cluster.read_only === true} gpuResource={cluster.gpu_resource ?? undefined} workloadMode={cluster.kind} hasKubernetesCluster={hasKubernetesCluster}
            onSelectKubernetes={onSelectKubernetes} onSubmit={(input) => void write({ kind: "submit", input })} />
          {feedback?.operation === "submit" && <OperationFeedback {...feedback} />}
        </section>
      </div>

      <section className="min-w-0 space-y-4 rounded-2xl border border-line bg-white p-4 sm:p-5" aria-labelledby="tasks-title">
        <h2 id="tasks-title" className="flex items-center gap-2 font-semibold">
          <ListTodo aria-hidden="true" className="size-4 text-forest" />任务列表
        </h2>
        {feedback && feedback.operation !== "submit" && <OperationFeedback {...feedback} />}
        <TaskBrowser cluster={cluster.id} busy={busy} readOnly={cluster.kind === "kubernetes" && cluster.read_only === true} allowComplete={simulation}
          refreshToken={taskRefreshVersion} onAction={(id, action) => void write({ kind: action, id })} />
      </section>
      </>}
    </>
  );
}
