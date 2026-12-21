import { Activity, Layers3, ListTodo, Plus, RefreshCw, Server, Timer } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { mutate, readOverview, readSession, readClusters, logout, type Cluster, type ConsoleSession } from "./api";
import { ConsoleHero, ConsoleNav } from "./components/ConsoleHeader";
import { Button, Select } from "./components/ui/Controls";
import { Notice } from "./components/ui/Notice";
import { NodeEditor } from "./components/NodeEditor";
import { NodeUsage } from "./components/NodeUsage";
import { OperationFeedback, shouldRefresh, type Operation, type OperationResult } from "./components/OperationFeedback";
import { SubmitForm } from "./components/SubmitForm";
import { TaskTable } from "./components/TaskTable";
import { beginRead, initialReadState, settleRead } from "./overview-state";

export default function App() {
  const [session, setSession] = useState<ConsoleSession | null>(null);
  const [clusters, setClusters] = useState<Cluster[]>([]);
  const [selected, setSelected] = useState("simulation");
  const [error, setError] = useState("");
  useEffect(() => {
    let active = true;
    void (async () => {
      try {
        const result = await readSession();
        if (!active) return;
        setSession(result);
        if (result.user) {
          const available = await readClusters();
          if (active) setClusters(available);
        }
      } catch {
        if (active) setError("无法读取登录或集群状态，请刷新页面。");
      }
    })();
    return () => { active = false; };
  }, []);

  return (
    <main className="mx-auto max-w-7xl px-4 pb-14 sm:px-8">
      <ConsoleNav username={session?.user?.username} onLogout={async () => {
        try {
          await logout();
          setSession({ enabled: true, user: null });
          setClusters([]);
          setSelected("simulation");
          setError("");
        } catch { setError("退出失败，请重试。"); }
      }} />
      <div className="mt-5 space-y-5 sm:mt-7 sm:space-y-6">
        {error && <Notice>{error}</Notice>}
        {session?.enabled && !session.user && <ConsoleHero guest />}
        {session && (!session.enabled || session.user) &&
          <Dashboard key={selected} cluster={selected} clusters={clusters}
            select={setSelected} admin={session.user?.admin === true} />}
      </div>
    </main>
  );
}

function Dashboard({ cluster, clusters, select, admin }: {
  cluster: string; clusters: Cluster[];
  select: (value: string) => void; admin: boolean;
}) {
  const [read, setRead] = useState(initialReadState);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ operation: Operation; result: OperationResult } | null>(null);
  const readSeq = useRef(0);
  const writing = useRef(false);
  const mounted = useRef(false);

  const refresh = useCallback(async () => {
    const seq = ++readSeq.current;
    setRead((state) => beginRead(state, seq));
    const result = await readOverview(cluster);
    if (seq === readSeq.current && mounted.current) {
      setRead((state) => settleRead(state, seq, result));
    }
  }, [cluster]);

  useEffect(() => {
    mounted.current = true;
    void refresh();
    return () => {
      mounted.current = false;
      ++readSeq.current;
    };
  }, [refresh]);

  const pending = useRef<{ signature: string; id: string } | null>(null);
  const simulation = cluster === "simulation";

  async function write(command: Parameters<typeof mutate>[0]) {
    if (writing.current) return;
    writing.current = true;
    setBusy(true);
    setFeedback(null);
    try {
      if (command.kind === "submit" && !simulation) {
        const signature = JSON.stringify(command.input);
        if (pending.current?.signature !== signature) {
          pending.current = { signature, id: crypto.randomUUID() };
        }
      }
      const result = await mutate(command, cluster, pending.current?.id);
      if (result.kind === "accepted") pending.current = null;
      if (!mounted.current) return;
      setFeedback({ operation: command.kind, result });
      if (shouldRefresh(result)) await refresh();
    } finally {
      writing.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  const snapshot = read.overview;
  const loading = read.phase === "loading";

  return (
    <>
      <ConsoleHero label={simulation ? "模拟调度" : "Kubernetes Job"}>
        <div className="mt-6 flex flex-wrap items-center gap-2 sm:gap-3">
          {clusters.length > 0 && <Select aria-label="集群" value={cluster} className="max-w-full sm:min-w-40"
            onChange={(event) => select(event.target.value)} disabled={busy}>
            {clusters.map((option) => <option key={option.id} value={option.id}>{option.label}</option>)}
          </Select>}
          <Button type="button" variant="accent" onClick={() => void refresh()} disabled={loading}>
            <RefreshCw aria-hidden="true" className={`size-4 ${loading ? "motion-safe:animate-spin" : ""}`} />刷新状态
          </Button>
        </div>
      </ConsoleHero>

      {read.phase === "stale" && <Notice>数据未刷新，当前显示上次成功读取的记录。</Notice>}
      {read.phase === "error" && <Notice>读取状态失败，请刷新重试。</Notice>}
      {loading && !snapshot && <p role="status" className="text-sm text-muted">正在读取任务和节点状态…</p>}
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
          {admin && simulation && snapshot && <NodeEditor nodes={snapshot.nodes} onChanged={refresh} />}
        </section>

        <section className="min-w-0 space-y-4 rounded-2xl border border-line bg-white p-4 sm:p-5" aria-labelledby="submit-title">
          <h2 id="submit-title" className="flex items-center gap-2 font-semibold">
            <Plus aria-hidden="true" className="size-4 text-forest" />新建任务
          </h2>
          <SubmitForm busy={busy} onSubmit={(input) => void write({ kind: "submit", input })} />
          {feedback?.operation === "submit" && <OperationFeedback {...feedback} />}
        </section>
      </div>

      <section className="min-w-0 space-y-4 rounded-2xl border border-line bg-white p-4 sm:p-5" aria-labelledby="tasks-title">
        <h2 id="tasks-title" className="flex items-center gap-2 font-semibold">
          <ListTodo aria-hidden="true" className="size-4 text-forest" />任务列表
        </h2>
        {feedback && feedback.operation !== "submit" && <OperationFeedback {...feedback} />}
        {snapshot && <TaskTable tasks={snapshot.tasks} busy={busy} allowComplete={simulation}
          onAction={(id, action) => void write({ kind: action, id })} />}
      </section>
    </>
  );
}
