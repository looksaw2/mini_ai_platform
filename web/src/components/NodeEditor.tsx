import * as Collapsible from "@radix-ui/react-collapsible";
import { ChevronDown, SlidersHorizontal } from "lucide-react";
import { useState, type FormEvent } from "react";
import { changeNode } from "../api";
import type { NodeView } from "../api-types";
import { Button, Select, fieldClass } from "./ui/Controls";
import { Notice } from "./ui/Notice";

export function NodeEditor({ cluster, nodes, onChanged }: { cluster: string; nodes: NodeView[]; onChanged: () => Promise<void> }) {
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
      await changeNode(cluster, name, remove ? null : Number(capacity));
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
    <Collapsible.Root className="overflow-hidden rounded-xl border border-line">
      <Collapsible.Trigger className="group flex min-h-11 w-full items-center justify-between gap-3 px-3 text-sm font-medium hover:bg-canvas focus-visible:outline-inset">
        <span className="flex items-center gap-2"><SlidersHorizontal aria-hidden="true" className="size-4 text-forest" />管理模拟节点</span>
        <ChevronDown aria-hidden="true" className="size-4 group-data-[state=open]:rotate-180 motion-safe:transition-transform" />
      </Collapsible.Trigger>
      <Collapsible.Content className="overflow-hidden motion-safe:data-[state=open]:animate-panel-in motion-safe:data-[state=closed]:animate-panel-out">
        <form className="space-y-3 border-t border-line p-3" onSubmit={save}>
          <div className="grid gap-3 sm:grid-cols-3">
            <label className="grid gap-1.5 text-sm font-medium">操作对象
              <Select aria-label="操作对象" value={selected} onChange={(event) => select(event.target.value)} disabled={busy}>
                <option value="">新增节点</option>
                {nodes.map((node) => <option key={node.name} value={node.name}>{node.name}</option>)}
              </Select>
            </label>
            <label className="grid gap-1.5 text-sm font-medium">节点名称
              <input className={fieldClass} value={name} onChange={(event) => setName(event.target.value)}
                readOnly={Boolean(selected)} required maxLength={63} pattern="[a-z0-9](?:[a-z0-9\x2d]*[a-z0-9])?" disabled={busy} />
            </label>
            <label className="grid gap-1.5 text-sm font-medium">节点容量
              <input className={fieldClass} type="number" value={capacity} onChange={(event) => setCapacity(event.target.value)}
                required min={1} max={32767} step={1} disabled={busy} />
            </label>
          </div>
          <div className="flex flex-wrap gap-2">
            <Button type="submit" compact disabled={busy}>{selected ? "保存容量" : "新增节点"}</Button>
            {selected && <Button variant="danger" compact type="button" onClick={() => void change(true)} disabled={busy}>移除节点</Button>}
          </div>
          {error && <Notice>{error}</Notice>}
          {notice && <Notice success>{notice}</Notice>}
        </form>
      </Collapsible.Content>
    </Collapsible.Root>
  );
}
