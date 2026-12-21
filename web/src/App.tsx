import { useCallback, useEffect, useRef, useState } from "react";
import { mutate, readOverview, readSession, readClusters, logout, type Cluster, type ConsoleSession } from "./api";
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

  const label = clusters.find((cluster) => cluster.id === selected)?.label ?? "模拟集群";
  return (
    <main className="console">
      <nav className="console-nav" aria-label="控制台">
        <a className="brand" href="#console-title">
          <span className="brand-mark" aria-hidden="true" />
          Mini AI Platform
        </a>
        <div className="console-links">
          {session?.user && <>
            <span>{session.user.username}</span>
            <button type="button" onClick={async () => {
              try {
                await logout();
                setSession({ enabled: true, user: null });
                setClusters([]);
                setSelected("simulation");
              } catch { setError("退出失败，请重试。"); }
            }}>退出登录</button>
          </>}
        </div>
      </nav>
      {error && <p role="alert" className="snapshot-notice">{error}</p>}
      {session?.enabled && !session.user && (
        <header className="page-header">
          <div><h1 id="console-title">GPU 任务调度</h1><p>登录后选择集群并提交任务。</p></div>
          <a href="/api/v1/auth/login">登录或注册</a>
        </header>
      )}
      {session && (!session.enabled || session.user) &&
        <Dashboard key={selected} cluster={selected} label={label} clusters={clusters}
          select={setSelected} admin={session.user?.admin === true} />}
    </main>
  );
}

function Dashboard({ cluster, label, clusters, select, admin }: {
  cluster: string; label: string; clusters: Cluster[];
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

  return (
    <>
      <header className="page-header">
        <div>
          <span className="mode"><span aria-hidden="true" />{label}</span>
          <h1 id="console-title">GPU 任务调度</h1>
        </div>
        <div className="cluster-controls">
          {clusters.length > 0 && <label>集群 <select value={cluster}
            onChange={(event) => select(event.target.value)} disabled={busy}>
            {clusters.map((option) => <option key={option.id} value={option.id}>{option.label}</option>)}
          </select></label>}
          <button type="button" className="refresh" onClick={() => void refresh()}>刷新状态</button>
        </div>
      </header>

      {read.phase === "stale" && <p role="alert" className="snapshot-notice">数据未刷新，当前显示上次成功读取的记录。</p>}
      {read.phase === "error" && <p role="alert" className="snapshot-notice">读取状态失败，请刷新重试。</p>}
      {read.phase === "loading" && !read.overview && <p role="status">正在读取任务和节点状态…</p>}

      <section aria-labelledby="cluster-title">
        <h2 id="cluster-title">节点资源</h2>
        {read.overview && <NodeUsage nodes={read.overview.nodes} />}
        {admin && simulation && read.overview &&
          <NodeEditor nodes={read.overview.nodes} onChanged={refresh} />}
      </section>

      <section className="submission" aria-labelledby="submit-title">
        <h2 id="submit-title">新建任务</h2>
        <SubmitForm busy={busy} onSubmit={(input) => void write({ kind: "submit", input })} />
        {feedback && <OperationFeedback {...feedback} />}
      </section>

      <section aria-labelledby="tasks-title">
        <h2 id="tasks-title">任务列表</h2>
        {read.overview && <TaskTable tasks={read.overview.tasks} busy={busy} allowComplete={simulation}
          onAction={(id, action) => void write({ kind: action, id })} />}
      </section>
    </>
  );
}
