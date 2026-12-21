import { useCallback, useEffect, useRef, useState } from "react";
import { mutate, readOverview } from "./api";
import { NodeUsage } from "./components/NodeUsage";
import { OperationFeedback, shouldRefresh, type Operation, type OperationResult } from "./components/OperationFeedback";
import { SubmitForm } from "./components/SubmitForm";
import { TaskTable } from "./components/TaskTable";
import { beginRead, initialReadState, settleRead } from "./overview-state";

export default function App() {
  const [read, setRead] = useState(initialReadState);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ operation: Operation; result: OperationResult } | null>(null);
  const readSeq = useRef(0);
  const writing = useRef(false);
  const mounted = useRef(false);

  const refresh = useCallback(async () => {
    const seq = ++readSeq.current;
    setRead((state) => beginRead(state, seq));
    const result = await readOverview();
    if (seq === readSeq.current && mounted.current) {
      setRead((state) => settleRead(state, seq, result));
    }
  }, []);

  useEffect(() => {
    mounted.current = true;
    void refresh();
    return () => {
      mounted.current = false;
      ++readSeq.current;
    };
  }, [refresh]);

  async function write(command: Parameters<typeof mutate>[0]) {
    if (writing.current) return;
    writing.current = true;
    setBusy(true);
    setFeedback(null);
    try {
      const result = await mutate(command);
      if (!mounted.current) return;
      setFeedback({ operation: command.kind, result });
      if (shouldRefresh(result)) await refresh();
    } finally {
      writing.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  return (
    <main className="console">
      <nav className="console-nav" aria-label="控制台">
        <a className="brand" href="#console-title">
          <span className="brand-mark" aria-hidden="true" />
          Mini AI Platform
        </a>
        <div className="console-links">
          <a href="#cluster-title">资源</a>
          <a href="#tasks-title">任务</a>
        </div>
      </nav>
      <header className="page-header">
        <div>
          <span className="mode"><span aria-hidden="true" />模拟集群</span>
          <h1 id="console-title">GPU 任务调度</h1>
        </div>
        <button type="button" className="refresh" onClick={() => void refresh()}>刷新状态</button>
      </header>

      {read.phase === "stale" && <p role="alert" className="snapshot-notice">数据未刷新，当前显示上次成功读取的记录。</p>}
      {read.phase === "error" && <p role="alert" className="snapshot-notice">读取状态失败，请刷新重试。</p>}
      {read.phase === "loading" && !read.overview && <p role="status">正在读取任务和节点状态…</p>}

      <section aria-labelledby="cluster-title">
        <h2 id="cluster-title">节点资源</h2>
        {read.overview && <NodeUsage nodes={read.overview.nodes} />}
      </section>

      <section className="submission" aria-labelledby="submit-title">
        <h2 id="submit-title">新建任务</h2>
        <SubmitForm busy={busy} onSubmit={(input) => void write({ kind: "submit", input })} />
        {feedback && <OperationFeedback {...feedback} />}
      </section>

      <section aria-labelledby="tasks-title">
        <h2 id="tasks-title">任务列表</h2>
        {read.overview && <TaskTable tasks={read.overview.tasks} busy={busy}
          onAction={(id, action) => void write({ kind: action, id })} />}
      </section>
    </main>
  );
}
