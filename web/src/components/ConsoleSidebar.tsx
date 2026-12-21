import { Boxes, Layers3, ListTodo, Server } from "lucide-react";
import type { Cluster } from "../api";
import { Select } from "./ui/Controls";

const clusterKinds = [
  { id: "simulation", label: "模拟集群" },
  { id: "kubernetes", label: "真实 Kubernetes 集群" },
] as const;

const providers: Record<string, string> = {
  alicloud: "阿里云", aws: "AWS", volcengine: "火山引擎", local: "本地",
};

export function ConsoleSidebar({ clusters, selected, onSelect, busy, signedOut, loading }: {
  clusters: Cluster[];
  selected?: Cluster;
  onSelect: (id: string) => void;
  busy: boolean;
  signedOut: boolean;
  loading: boolean;
}) {
  const location = selected && [
    selected.provider && (providers[selected.provider] ?? selected.provider),
    selected.region,
  ].filter(Boolean).join(" / ");

  return (
    <aside aria-label="侧边栏" className="rounded-2xl border border-line bg-white p-4 lg:sticky lg:top-5">
      <h2 className="mb-3 flex items-center gap-2 text-sm font-semibold">
        <Boxes aria-hidden="true" className="size-4 text-forest" />集群
      </h2>
      <Select aria-label="集群" className="w-full" value={selected?.id ?? ""}
        disabled={busy || !clusters.length} onChange={(event) => onSelect(event.target.value)}>
        {!selected && <option value="">{signedOut ? "登录后选择集群" : loading ? "正在加载集群…" : "暂无可用集群"}</option>}
        {clusterKinds.map((kind) => {
          const group = clusters.filter((cluster) => cluster.kind === kind.id);
          return group.length > 0 && <optgroup key={kind.id} label={kind.label}>
            {group.map((cluster) => <option key={cluster.id} value={cluster.id}>{cluster.label}</option>)}
          </optgroup>;
        })}
      </Select>
      {location && <p className="mt-2 text-xs break-words text-muted">{location}</p>}

      {selected && (
        <nav aria-label="集群页面" className="mt-3 flex flex-wrap gap-1 border-t border-line pt-3 lg:flex-col">
          {[
            { id: "console-title", label: "概览", Icon: Layers3 },
            { id: "cluster-title", label: "节点资源", Icon: Server },
            { id: "tasks-title", label: "任务列表", Icon: ListTodo },
          ].map(({ id, label, Icon }) => (
            <a key={id} href={`#${id}`} className="flex items-center gap-2 rounded-lg px-2 py-2 text-sm text-muted hover:bg-canvas hover:text-ink motion-safe:transition-colors">
              <Icon aria-hidden="true" className="size-4 shrink-0" />{label}
            </a>
          ))}
        </nav>
      )}
    </aside>
  );
}
