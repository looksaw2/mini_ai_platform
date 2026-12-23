import * as Progress from "@radix-ui/react-progress";
import { Cpu } from "lucide-react";
import type { NodeView } from "../api-types";

export function NodeUsage({ nodes }: { nodes: NodeView[] }) {
  if (nodes.length === 0) return <p className="rounded-xl border border-dashed border-line p-5 text-sm text-muted">暂无可用 GPU 节点。</p>;
  return (
    <ul className="grid grid-cols-1 gap-3 sm:grid-cols-2">
      {nodes.map((node) => {
        const percent = Math.round((node.allocated ?? 0) / node.total * 100);
        return (
          <li className="min-w-0 rounded-xl border border-line bg-canvas/55 p-4 motion-safe:animate-enter motion-safe:transition-colors hover:bg-canvas" key={node.name}>
            <div className="flex items-start gap-3">
              <span className="grid size-8 shrink-0 place-items-center rounded-lg border border-line bg-white">
                <Cpu aria-hidden="true" className="size-4 text-forest" />
              </span>
              <div className="min-w-0 grow">
                <h3 className="font-mono text-sm font-medium break-all">{node.name}</h3>
                {node.available === false && <span className="mt-1 inline-flex rounded-full bg-rose-50 px-2 py-0.5 text-xs font-medium text-rose-800 ring-1 ring-rose-200">模拟故障 · 不参与调度</span>}
                <div className="mt-1 text-xs font-medium text-muted">{node.total} GPU</div>
                {node.location && <p className="mt-1 text-xs text-muted">{node.location.label}{node.location.zone ? ` · ${node.location.zone}` : ""}</p>}
                {node.accelerators?.map((pool) => <p key={`${pool.resource_name}/${pool.model}/${pool.memory_mib}`} className="mt-1 break-all text-xs text-muted">
                  {pool.model} · {pool.allocated === undefined ? `allocatable ${pool.total}` : `${pool.allocated}/${pool.total}`} · {pool.resource_name}{pool.memory_mib ? ` · ${Math.round(pool.memory_mib / 1024)} GiB` : ""}
                </p>)}
              </div>
            </div>
            {node.available === false ? <p className="mt-3 text-xs text-rose-700">节点已下线，GPU 不可分配。</p> : node.allocated === undefined ? (
              <p className="mt-3 text-xs text-muted">Kubernetes 可分配容量</p>
            ) : (
              <div className="mt-4 space-y-2">
                <div className="flex items-baseline justify-between gap-2 text-xs tabular-nums">
                  <span className="font-medium">已分配 {node.allocated} / {node.total}</span>
                  <span className="text-muted">空闲 {node.free} 卡</span>
                </div>
                <meter className="sr-only" min={0} max={node.total} value={node.allocated} aria-label={`${node.name} GPU 占用`} />
                <Progress.Root aria-hidden="true" value={percent} className="h-1.5 overflow-hidden rounded-full bg-forest/10">
                  <Progress.Indicator className="h-full w-full rounded-full bg-forest motion-safe:transition-transform motion-safe:duration-500"
                    style={{ transform: `translateX(${percent - 100}%)` }} />
                </Progress.Root>
              </div>
            )}
          </li>
        );
      })}
    </ul>
  );
}
