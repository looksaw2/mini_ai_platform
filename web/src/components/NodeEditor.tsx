import { useState, type FormEvent } from "react";
import { changeNode } from "../api";
import type { NodeView } from "../api-types";

export function NodeEditor({ nodes, onChanged }: { nodes: NodeView[]; onChanged: () => Promise<void> }) {
  const [selected, setSelected] = useState("");
  const [name, setName] = useState("");
  const [capacity, setCapacity] = useState("1");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");

  function select(value: string) {
    setSelected(value);
    setName(value);
    setCapacity(String(nodes.find((node) => node.name === value)?.total ?? 1));
    setError("");
    setNotice("");
  }

  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    await change(false);
  }

  async function change(remove: boolean) {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await changeNode(name, remove ? null : Number(capacity));
      if (remove) select("");
      await onChanged();
      setNotice(remove ? "节点已移除。" : "节点已保存。");
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : "节点调整失败。");
    } finally {
      setBusy(false);
    }
  }

  return (
    <details className="node-editor">
      <summary>管理模拟节点</summary>
      <form className="submit-form" onSubmit={save}>
        <label>操作对象
          <select value={selected} onChange={(event) => select(event.target.value)} disabled={busy}>
            <option value="">新增节点</option>
            {nodes.map((node) => <option key={node.name} value={node.name}>{node.name}</option>)}
          </select>
        </label>
        <label>节点名称
          <input value={name} onChange={(event) => setName(event.target.value)} readOnly={Boolean(selected)}
            required maxLength={63} pattern="[a-z0-9](?:[a-z0-9\x2d]*[a-z0-9])?" disabled={busy} />
        </label>
        <label>节点容量
          <input type="number" value={capacity} onChange={(event) => setCapacity(event.target.value)}
            required min={1} max={32767} step={1} disabled={busy} />
        </label>
        <button type="submit" disabled={busy}>{selected ? "保存容量" : "新增节点"}</button>
        {selected && <button type="button" onClick={() => void change(true)} disabled={busy}>移除节点</button>}
        {error && <p role="alert" className="form-error">{error}</p>}
        {notice && <p role="status" className="form-error">{notice}</p>}
      </form>
    </details>
  );
}
