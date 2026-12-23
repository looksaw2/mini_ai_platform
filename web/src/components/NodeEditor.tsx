import * as Collapsible from "@radix-ui/react-collapsible";
import { ChevronDown, FileUp, SlidersHorizontal } from "lucide-react";
import { useRef, useState, type FormEvent } from "react";
import { changeNode, changeNodeYaml, setSimulatedNodeAvailability } from "../api";
import type { NodeView } from "../api-types";
import { Button, Select, fieldClass } from "./ui/Controls";
import { Notice } from "./ui/Notice";

const exampleYaml = `apiVersion: mini-ai-platform/v1
kind: SimulatedNode
metadata:
  name: gpu-node-seattle
spec:
  labels:
    accelerator-zone: us-west-2a
  accelerators:
    - resourceName: nvidia.com/gpu
      model: A100
      count: 4
      memoryMiB: 40960
  location:
    label: Seattle
    region: us-west-2
    zone: us-west-2a
    latitude: 47.61
    longitude: -122.33`;

function quoted(value: string) {
  return JSON.stringify(value);
}

function manifestFor(node?: NodeView) {
  if (!node) return exampleYaml;
  const location = node.location;
  const lines = [
    "apiVersion: mini-ai-platform/v1",
    "kind: SimulatedNode",
    "metadata:",
    `  name: ${node.name}`,
    "spec:",
  ];
  if (node.labels && Object.keys(node.labels).length > 0) {
    lines.push("  labels:");
    for (const [key, value] of Object.entries(node.labels)) lines.push(`    ${key}: ${quoted(value)}`);
  }
  lines.push("  accelerators:");
  for (const pool of node.accelerators?.length ? node.accelerators : [{ resource_name: "nvidia.com/gpu", model: "unspecified", total: node.total, memory_mib: null }]) {
    lines.push(`    - resourceName: ${quoted(pool.resource_name)}`, `      model: ${quoted(pool.model)}`, `      count: ${pool.total}`);
    if (pool.memory_mib != null) lines.push(`      memoryMiB: ${pool.memory_mib}`);
  }
  if (location) {
    lines.push("  location:", `    label: ${quoted(location.label)}`);
    if (location.region) lines.push(`    region: ${quoted(location.region)}`);
    if (location.zone) lines.push(`    zone: ${quoted(location.zone)}`);
    if (location.latitude != null) lines.push(`    latitude: ${location.latitude}`);
    if (location.longitude != null) lines.push(`    longitude: ${location.longitude}`);
  }
  return lines.join("\n");
}

export function NodeEditor({ cluster, nodes, onChanged }: { cluster: string; nodes: NodeView[]; onChanged: () => Promise<void> }) {
  const [selected, setSelected] = useState("");
  const [yaml, setYaml] = useState("");
  const [yamlFileName, setYamlFileName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const yamlFileInput = useRef<HTMLInputElement>(null);

  function select(value: string) {
    setSelected(value);
    setYaml(value ? manifestFor(nodes.find((node) => node.name === value)) : "");
    setYamlFileName("");
    setError("");
    setNotice("");
  }

  async function loadYamlFile(file?: File) {
    if (!file) return;
    if (!/\.ya?ml$/i.test(file.name)) {
      setError("请选择 .yaml 或 .yml 文件。");
      return;
    }
    if (file.size > 16 * 1024) {
      setError("模拟节点 YAML 不能超过 16 KiB。");
      return;
    }
    try {
      const contents = await file.text();
      if (!contents.trim()) {
        setError("YAML 文件为空，请选择其他文件或粘贴内容。");
        return;
      }
      setYaml(contents);
      setYamlFileName(file.name);
      setError("");
      setNotice("");
    } catch {
      setError("无法读取 YAML 文件，请重试或直接粘贴内容。");
    }
  }

  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    if (!yaml.trim()) {
      setError("请填写模拟节点 YAML。");
      return;
    }
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await changeNodeYaml(cluster, yaml, selected || undefined);
      await onChanged();
      setNotice(selected ? "节点 YAML 已保存。" : "节点已新增。");
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : "节点 YAML 保存失败。");
    } finally {
      setBusy(false);
    }
  }

  async function remove() {
    if (!selected || busy) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await changeNode(cluster, selected, null);
      select("");
      await onChanged();
      setNotice("节点已移除。");
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : "节点移除失败。");
    } finally {
      setBusy(false);
    }
  }

  async function toggleAvailability() {
    const node = nodes.find((candidate) => candidate.name === selected);
    if (!node || busy) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await setSimulatedNodeAvailability(cluster, selected, node.available === false);
      await onChanged();
      setNotice(node.available === false ? "节点已恢复上线。" : "节点已下线，运行任务已按重试策略处理。");
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : "节点状态更新失败。");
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
          <label className="grid gap-1.5 text-sm font-medium">操作对象
            <Select aria-label="操作对象" value={selected} onChange={(event) => select(event.target.value)} disabled={busy}>
              <option value="">新增节点</option>
              {nodes.map((node) => <option key={node.name} value={node.name}>{node.name}</option>)}
            </Select>
          </label>
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-line bg-canvas/65 p-3">
            <div className="min-w-0">
              <p className="text-sm font-medium">填写模拟节点 YAML，或上传文件</p>
              <p className="mt-0.5 text-xs text-muted">单个 SimulatedNode 清单，最大 16 KiB</p>
            </div>
            <input ref={yamlFileInput} className="sr-only" type="file" accept=".yaml,.yml,application/yaml,text/yaml"
              aria-label="选择模拟节点 YAML 文件" disabled={busy}
              onChange={(event) => {
                const file = event.currentTarget.files?.[0];
                event.currentTarget.value = "";
                void loadYamlFile(file);
              }} />
            <Button type="button" variant="outline" compact onClick={() => yamlFileInput.current?.click()} disabled={busy}>
              <FileUp aria-hidden="true" className="size-3.5" />选择 YAML 文件
            </Button>
          </div>
          {yamlFileName && <p role="status" className="text-xs text-forest">已载入：{yamlFileName}</p>}
          <div className="flex items-center justify-between gap-2">
            <span className="text-xs text-muted">也可以直接在编辑器里输入 YAML</span>
            <Button type="button" variant="ghost" compact disabled={busy} onClick={() => {
              setYaml(exampleYaml);
              setYamlFileName("");
              setError("");
              setNotice("");
            }}>填入示例 YAML</Button>
          </div>
          <label className="grid gap-1.5 text-sm font-medium">
            模拟节点 YAML
            <textarea aria-label="模拟节点 YAML" className={`${fieldClass} min-h-72 resize-y font-mono text-xs leading-5`}
              spellCheck={false} autoCapitalize="off" autoCorrect="off" value={yaml}
              onChange={(event) => { setYaml(event.target.value); setYamlFileName(""); setNotice(""); }} disabled={busy}
              placeholder={exampleYaml} />
          </label>
          <p className="text-xs leading-5 text-muted">可设置多个 GPU 资源池、型号、显存、节点标签和地球坐标。仅适用于模拟集群；真实集群容量从 Kubernetes 读取。</p>
          <div className="flex flex-wrap gap-2">
            <Button type="submit" compact disabled={busy}>{selected ? "保存 YAML" : "新增节点"}</Button>
            {selected && <Button variant="outline" compact type="button" onClick={() => void toggleAvailability()} disabled={busy}>
              {nodes.find((node) => node.name === selected)?.available === false ? "恢复节点" : "模拟节点故障"}
            </Button>}
            {selected && <Button variant="danger" compact type="button" onClick={() => void remove()} disabled={busy}>移除节点</Button>}
          </div>
          {error && <Notice>{error}</Notice>}
          {notice && <Notice success>{notice}</Notice>}
        </form>
      </Collapsible.Content>
    </Collapsible.Root>
  );
}
