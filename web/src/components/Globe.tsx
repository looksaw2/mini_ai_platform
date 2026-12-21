import { useEffect, useId, useMemo, useRef, useState, type PointerEvent } from "react";
import { feature, mesh } from "topojson-client";
import { geoGraticule10, geoOrthographic, geoPath } from "d3-geo";
import type { GeometryCollection, Topology } from "topojson-specification";
import { Globe2, MapPin, Minus, Pause, Play, Plus, RotateCcw } from "lucide-react";
import countryData from "world-atlas/countries-110m.json";
import type { NodeView } from "../api-types";

const width = 840;
const height = 660;
const center: [number, number] = [414, 338];
const radius = 282;
const countryTopology = countryData as unknown as Topology;
const countries = feature(countryTopology, countryTopology.objects.countries as GeometryCollection);
const countryBorders = mesh(countryTopology, countryTopology.objects.countries as GeometryCollection, (left, right) => left !== right);
const colors = ["#a6ef72", "#66d8ee", "#f5c365", "#db8af1", "#ff8e77", "#7b9cff"];
const stars = Array.from({ length: 82 }, (_, index) => ({
  x: (index * 173.37 + 29) % width,
  y: (index * 97.13 + 11) % height,
  r: index % 7 === 0 ? 1.3 : 0.7,
  alpha: 0.15 + (index % 5) * 0.045,
}));

type Rotation = [longitude: number, latitude: number, roll: number];
type Drag = { x: number; y: number; rotation: Rotation };

function geoName(node: NodeView) {
  return node.location?.label ?? node.location?.zone ?? node.location?.region ?? "地点未配置";
}

function hasCoordinates(node: NodeView): node is NodeView & {
  location: NonNullable<NodeView["location"]> & { latitude: number; longitude: number };
} {
  return node.location?.latitude != null && node.location.longitude != null;
}

function limit(value: number, minimum: number, maximum: number) {
  return Math.max(minimum, Math.min(maximum, value));
}

export function Globe({ nodes }: { nodes: NodeView[] }) {
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const [rotation, setRotation] = useState<Rotation>([-170, -3, 0]);
  const [zoom, setZoom] = useState(1);
  const [spinning, setSpinning] = useState(true);
  const [selected, setSelected] = useState<string | null>(null);
  const drag = useRef<Drag | null>(null);
  const positioned = nodes.filter(hasCoordinates);
  const unmapped = nodes.filter((node) => !hasCoordinates(node));
  const projection = useMemo(() => geoOrthographic()
    .scale(radius * zoom)
    .translate(center)
    .clipAngle(90)
    .rotate(rotation), [rotation, zoom]);
  const path = useMemo(() => geoPath(projection), [projection]);
  const spherePath = useMemo(() => path({ type: "Sphere" }) ?? "", [path]);
  const landPath = useMemo(() => path(countries) ?? "", [path]);
  const bordersPath = useMemo(() => path(countryBorders) ?? "", [path]);
  const graticulePath = useMemo(() => path(geoGraticule10()) ?? "", [path]);

  useEffect(() => {
    if (!spinning) return;
    const timer = window.setInterval(() => {
      if (!drag.current) setRotation((current) => [current[0] - 0.11, current[1], current[2]]);
    }, 55);
    return () => window.clearInterval(timer);
  }, [spinning]);

  function pointerDown(event: PointerEvent<SVGSVGElement>) {
    if ((event.target as Element).closest("[data-gpu-marker]")) return;
    drag.current = { x: event.clientX, y: event.clientY, rotation };
    setSpinning(false);
    event.currentTarget.setPointerCapture(event.pointerId);
  }

  function pointerMove(event: PointerEvent<SVGSVGElement>) {
    if (!drag.current) return;
    const start = drag.current;
    setRotation([
      start.rotation[0] + (event.clientX - start.x) * 0.28,
      limit(start.rotation[1] - (event.clientY - start.y) * 0.2, -65, 65),
      start.rotation[2],
    ]);
  }

  function pointerUp() {
    drag.current = null;
  }

  return (
    <section className="overflow-hidden rounded-[1.6rem] border border-[#30312e] bg-[#090a09] text-[#f4f4f0] shadow-[0_24px_80px_rgba(8,12,10,0.12)]" aria-labelledby={`${uid}-title`}>
      <div className="grid lg:grid-cols-[minmax(0,1fr)_19.5rem]">
        <div className="relative min-h-[35rem] overflow-hidden bg-[#090a09] sm:min-h-[39rem]">
          <div className="pointer-events-none absolute inset-0 bg-[radial-gradient(ellipse_at_48%_48%,rgba(78,89,74,0.19),transparent_59%)]" />
          <div className="relative z-10 flex flex-wrap items-start justify-between gap-4 px-5 pt-5 sm:px-8 sm:pt-7">
            <div>
              <p className="text-[10px] font-semibold tracking-[0.24em] text-[#a6ef72]/70">MINI AI PLATFORM / INFRASTRUCTURE</p>
              <h2 id={`${uid}-title`} className="mt-2 flex items-center gap-2 text-xl font-semibold tracking-tight sm:text-2xl">
                <Globe2 aria-hidden="true" className="size-5 text-[#a6ef72]" />GPU 节点分布
              </h2>
              <p className="mt-1 text-xs text-[#a3a49f]">按节点位置查看集群 GPU 容量</p>
            </div>
            <div className="rounded-xl border border-white/10 bg-white/[0.035] px-3.5 py-2.5 text-right backdrop-blur-sm">
              <p className="text-[10px] tracking-[0.15em] text-[#a3a49f]">LOCATED GPU</p>
              <p className="mt-0.5 text-lg font-semibold tabular-nums text-[#d2f8b1]">
                {positioned.reduce((sum, node) => sum + node.total, 0)} <span className="text-xs font-medium text-[#a3a49f]">/ {nodes.reduce((sum, node) => sum + node.total, 0)} GPU</span>
              </p>
            </div>
          </div>

          <svg viewBox={`0 0 ${width} ${height}`} role="group" aria-label="GPU 节点地球分布，可拖动旋转" onPointerDown={pointerDown}
            onPointerMove={pointerMove} onPointerUp={pointerUp} onPointerCancel={pointerUp}
            className="absolute inset-0 h-full w-full touch-none cursor-grab select-none active:cursor-grabbing">
            <defs>
              <radialGradient id={`${uid}-ocean`} cx="32%" cy="25%" r="78%">
                <stop offset="0" stopColor="#333532" />
                <stop offset="0.52" stopColor="#1d1f1c" />
                <stop offset="0.84" stopColor="#111310" />
                <stop offset="1" stopColor="#080908" />
              </radialGradient>
              <linearGradient id={`${uid}-land`} x1="0" y1="0" x2="1" y2="1">
                <stop offset="0" stopColor="#f0f0ea" />
                <stop offset="0.46" stopColor="#c5c6bf" />
                <stop offset="1" stopColor="#898c85" />
              </linearGradient>
              <radialGradient id={`${uid}-shade`} cx="28%" cy="22%" r="81%">
                <stop offset="0.43" stopColor="#000" stopOpacity="0" />
                <stop offset="0.73" stopColor="#030403" stopOpacity="0.18" />
                <stop offset="1" stopColor="#020302" stopOpacity="0.82" />
              </radialGradient>
              <radialGradient id={`${uid}-halo`}>
                <stop offset="0.78" stopColor="#b6f28a" stopOpacity="0" />
                <stop offset="0.91" stopColor="#b6f28a" stopOpacity="0.08" />
                <stop offset="1" stopColor="#b6f28a" stopOpacity="0.19" />
              </radialGradient>
              <filter id={`${uid}-shadow`} x="-40%" y="-40%" width="180%" height="180%">
                <feGaussianBlur in="SourceAlpha" stdDeviation="15" />
                <feOffset dy="12" />
                <feComponentTransfer><feFuncA type="linear" slope="0.55" /></feComponentTransfer>
                <feMerge><feMergeNode /><feMergeNode in="SourceGraphic" /></feMerge>
              </filter>
              <filter id={`${uid}-pin-glow`} x="-250%" y="-250%" width="600%" height="600%">
                <feGaussianBlur stdDeviation="4" result="blur" />
                <feMerge><feMergeNode in="blur" /><feMergeNode in="SourceGraphic" /></feMerge>
              </filter>
              <clipPath id={`${uid}-clip`}><circle cx={center[0]} cy={center[1]} r={radius * zoom} /></clipPath>
            </defs>

            {stars.map((star, index) => <circle key={`star-${index}`} cx={star.x} cy={star.y} r={star.r}
              fill="#d9e0d1" opacity={star.alpha} />)}
            <circle cx={center[0]} cy={center[1]} r={radius * zoom + 10} fill={`url(#${uid}-halo)`} />
            <path d={spherePath} fill={`url(#${uid}-ocean)`} filter={`url(#${uid}-shadow)`} />
            <g clipPath={`url(#${uid}-clip)`}>
              <path d={graticulePath} fill="none" stroke="#c4c8bd" strokeOpacity="0.12" strokeWidth="0.7" />
              <path d={landPath} fill={`url(#${uid}-land)`} stroke="#d8d8d1" strokeOpacity="0.35" strokeWidth="0.75" strokeLinejoin="round" />
              <path d={bordersPath} fill="none" stroke="#74766f" strokeOpacity="0.31" strokeWidth="0.55" />
              <path d={spherePath} fill={`url(#${uid}-shade)`} />
              {positioned.map((node, index) => {
                const point = projection([node.location.longitude, node.location.latitude]);
                if (!point) return null;
                const color = colors[index % colors.length];
                const selectedNode = selected === node.name;
                const labelWidth = limit(node.name.length * 7 + 74, 118, 184);
                const labelX = limit(point[0] + (point[0] < center[0] ? 17 : -labelWidth - 17), 16, width - labelWidth - 16);
                const labelY = limit(point[1] - 17, 94, height - 50);
                const targetX = point[0] < labelX ? labelX : point[0] > labelX + labelWidth ? labelX + labelWidth : limit(point[0], labelX + 8, labelX + labelWidth - 8);
                return (
                  <g key={node.name} data-gpu-marker role="button" tabIndex={0}
                    aria-label={`${node.name}，${geoName(node)}，${node.total} 张 GPU`}
                    onClick={() => setSelected(selectedNode ? null : node.name)}
                    onKeyDown={(event) => { if (event.key === "Enter" || event.key === " ") setSelected(selectedNode ? null : node.name); }}
                    className="cursor-pointer outline-none">
                    <path d={`M${point[0]},${point[1]} Q${(point[0] + targetX) / 2},${point[1] - 24} ${targetX},${labelY + 16}`}
                      fill="none" stroke={color} strokeOpacity="0.72" strokeWidth="1.2" />
                    <circle cx={point[0]} cy={point[1]} r={selectedNode ? 12 : 9} fill={color} fillOpacity="0.2" />
                    <circle cx={point[0]} cy={point[1]} r={selectedNode ? 5.5 : 4} fill={color} stroke="#10120f" strokeWidth="1.5"
                      filter={`url(#${uid}-pin-glow)`} />
                    <rect x={labelX} y={labelY} width={labelWidth} height="32" rx="16" fill="#111310" fillOpacity="0.94"
                      stroke={color} strokeOpacity={selectedNode ? "0.95" : "0.52"} strokeWidth="1.2" />
                    <circle cx={labelX + 15} cy={labelY + 16} r="3.5" fill={color} />
                    <text x={labelX + 26} y={labelY + 20} fill="#f2f3ef" fontSize="10.5" fontWeight="600">{node.name}</text>
                    <text x={labelX + labelWidth - 10} y={labelY + 20} fill={color} fontSize="9.5" textAnchor="end">{node.total} GPU</text>
                    <title>{`${node.name} · ${geoName(node)} · ${node.total} GPU`}</title>
                  </g>
                );
              })}
            </g>
            <circle cx={center[0]} cy={center[1]} r={radius * zoom} fill="none" stroke="#d9ded0" strokeOpacity="0.18" strokeWidth="1" />
          </svg>

          <div className="absolute bottom-4 left-4 z-10 flex items-center gap-1 rounded-xl border border-white/10 bg-[#111310]/85 p-1 backdrop-blur sm:bottom-6 sm:left-7">
            <button type="button" className="grid size-8 place-items-center rounded-lg text-[#d0d2cb] hover:bg-white/10 hover:text-white"
              aria-label="缩小地球" title="缩小地球" onClick={() => setZoom((value) => limit(value - 0.12, 0.8, 1.3))}><Minus className="size-4" /></button>
            <button type="button" className="grid size-8 place-items-center rounded-lg text-[#d0d2cb] hover:bg-white/10 hover:text-white"
              aria-label={spinning ? "暂停地球旋转" : "继续地球旋转"} title={spinning ? "暂停旋转" : "继续旋转"}
              onClick={() => setSpinning((value) => !value)}>{spinning ? <Pause className="size-4" /> : <Play className="size-4" />}</button>
            <button type="button" className="grid size-8 place-items-center rounded-lg text-[#d0d2cb] hover:bg-white/10 hover:text-white"
              aria-label="放大地球" title="放大地球" onClick={() => setZoom((value) => limit(value + 0.12, 0.8, 1.3))}><Plus className="size-4" /></button>
            <button type="button" className="grid size-8 place-items-center rounded-lg text-[#d0d2cb] hover:bg-white/10 hover:text-white"
              aria-label="重置地球视角" title="重置视角" onClick={() => { setRotation([-170, -3, 0]); setZoom(1); }}><RotateCcw className="size-4" /></button>
          </div>
          <p className="absolute right-5 bottom-6 z-10 hidden text-[11px] text-[#a3a49f] sm:block">拖动旋转地球 · 点击节点查看容量</p>
        </div>

        <aside className="relative z-10 border-t border-white/10 bg-[#10110f] p-4 sm:p-5 lg:border-t-0 lg:border-l">
          <div className="flex items-start justify-between gap-3">
            <div>
              <p className="text-[10px] font-semibold tracking-[0.2em] text-[#a6ef72]/70">CLUSTER INVENTORY</p>
              <h3 className="mt-1 text-base font-semibold">节点清单</h3>
            </div>
            <span className="rounded-full border border-white/10 bg-white/5 px-2.5 py-1 text-[11px] tabular-nums text-[#b9bbb4]">{nodes.length} NODES</span>
          </div>
          <ul className="mt-5 space-y-2.5">
            {nodes.length === 0 && <li className="rounded-xl border border-dashed border-white/15 px-3 py-5 text-sm text-[#a3a49f]">当前集群没有可用 GPU 节点。</li>}
            {nodes.map((node, index) => {
              const located = hasCoordinates(node);
              const active = selected === node.name;
              return (
                <li key={node.name}>
                  <button type="button" aria-pressed={active} onClick={() => setSelected(active ? null : node.name)}
                    className={`flex w-full items-center gap-3 rounded-xl border px-3 py-3 text-left motion-safe:transition-colors ${active ? "border-white/25 bg-white/[0.09]" : "border-white/[0.07] bg-white/[0.025] hover:border-white/15 hover:bg-white/[0.055]"}`}>
                    <span className="grid size-9 shrink-0 place-items-center rounded-xl" style={{ color: colors[index % colors.length], backgroundColor: `${colors[index % colors.length]}16` }}>
                      <MapPin aria-hidden="true" className="size-4" />
                    </span>
                    <span className="min-w-0 grow">
                      <span className="block truncate text-xs font-semibold text-[#f0f1ec]">{node.name}</span>
                      <span className="mt-1 block truncate text-[11px] text-[#a3a49f]">{geoName(node)}{node.location?.region ? ` · ${node.location.region}` : ""}</span>
                    </span>
                    <span className="shrink-0 text-right">
                      <span className="block text-sm font-semibold tabular-nums" style={{ color: colors[index % colors.length] }}>{node.total}</span>
                      <span className="text-[9px] tracking-wider text-[#858780]">GPU</span>
                    </span>
                  </button>
                  {!located && <p className="ml-12 mt-1 text-[10px] text-amber-200/80">需配置经纬度后显示在地图上</p>}
                </li>
              );
            })}
          </ul>
          <div className="mt-5 rounded-xl border border-white/[0.07] bg-white/[0.025] p-3.5">
            <div className="flex items-center justify-between text-[11px]">
              <span className="text-[#a3a49f]">已定位节点</span>
              <span className="font-medium tabular-nums text-[#d8d9d3]">{positioned.length} / {nodes.length}</span>
            </div>
            <div className="mt-2 h-1 overflow-hidden rounded-full bg-white/10">
              <div className="h-full rounded-full bg-[#a6ef72] motion-safe:transition-[width]" style={{ width: nodes.length ? `${positioned.length / nodes.length * 100}%` : "0%" }} />
            </div>
          </div>
        </aside>
      </div>
    </section>
  );
}
