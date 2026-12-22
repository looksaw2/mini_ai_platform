import { useEffect, useId, useRef, useState, type FormEvent } from "react";

import { ArrowRight } from "lucide-react";
import { readKubePriorityClasses } from "../api";
import { Button, fieldClass } from "./ui/Controls";
import { Notice } from "./ui/Notice";

export type SubmitInput = { name: string; gpu_count: number; priority: number; runtime_estimate_ms?: number; resource_name?: string; model?: string; min_memory_mib?: number; required_labels?: Record<string, string>; retry_on_node_failure?: boolean } | { manifest_yaml: string; priority_class_name?: string };

const exampleJob = `apiVersion: batch/v1
kind: Job
metadata:
  name: gpu-training
spec:
  backoffLimit: 0
  template:
    spec:
      restartPolicy: Never
      containers:
        - name: trainer
          image: example/trainer:latest
          resources:
            limits:
              nvidia.com/gpu: 1`;

const exampleDeployment = `apiVersion: apps/v1
kind: Deployment
metadata:
  name: model-server
spec:
  replicas: 1
  selector:
    matchLabels:
      app: model-server
  template:
    metadata:
      labels:
        app: model-server
    spec:
      containers:
        - name: model-server
          image: example/model-server:latest
          resources:
            limits:
              nvidia.com/gpu: 1`;

export function SubmitForm({ busy, cluster, readOnly = false, gpuResource = "nvidia.com/gpu", workloadMode = "simulation", hasKubernetesCluster = false, onSelectKubernetes, onSubmit }: {
  busy: boolean;
  cluster?: string;
  readOnly?: boolean;
  gpuResource?: string;
  workloadMode?: "simulation" | "kubernetes";
  hasKubernetesCluster?: boolean;
  onSelectKubernetes?: () => void;
  onSubmit: (input: SubmitInput) => void;
}) {
  const nameId = useId();
  const countId = useId();
  const [name, setName] = useState("");
  const [count, setCount] = useState("1");
  const [priority, setPriority] = useState("0");
  const [runtimeEstimate, setRuntimeEstimate] = useState("");
  const [resourceName, setResourceName] = useState("");
  const [model, setModel] = useState("");
  const [minimumMemory, setMinimumMemory] = useState("");
  const [nodeSelector, setNodeSelector] = useState("");
  const [priorityClasses, setPriorityClasses] = useState<string[]>([]);
  const [priorityClassesLoading, setPriorityClassesLoading] = useState(false);
  const [priorityClassName, setPriorityClassName] = useState("");
  const [retryOnNodeFailure, setRetryOnNodeFailure] = useState(false);
  const [yaml, setYaml] = useState("");
  const [yamlFileName, setYamlFileName] = useState("");
  const [mode, setMode] = useState<"form" | "yaml">("form");
  const [error, setError] = useState("");
  const yamlFileInput = useRef<HTMLInputElement>(null);
  const disabled = busy || readOnly;

  useEffect(() => {
    if (workloadMode !== "kubernetes" || !cluster) {
      setPriorityClasses([]);
      setPriorityClassName("");
      return;
    }
    let active = true;
    setPriorityClassesLoading(true);
    void readKubePriorityClasses(cluster)
      .then((classes) => { if (active) setPriorityClasses(classes); })
      .catch(() => { if (active) setPriorityClasses([]); })
      .finally(() => { if (active) setPriorityClassesLoading(false); });
    return () => { active = false; };
  }, [cluster, workloadMode]);

  async function loadYamlFile(file?: File) {
    if (!file) return;
    if (!/\.ya?ml$/i.test(file.name)) {
      setError("请选择 .yaml 或 .yml 文件。");
      setYamlFileName("");
      return;
    }
    if (file.size > 128 * 1024) {
      setError("YAML 文件不能超过 128 KiB。");
      setYamlFileName("");
      return;
    }
    try {
      const contents = await file.text();
      if (!contents.trim()) {
        setError("YAML 文件为空，请选择其他文件或粘贴内容。");
        setYamlFileName("");
        return;
      }
      setYaml(contents);
      setYamlFileName(file.name);
      setError("");
    } catch {
      setError("无法读取 YAML 文件，请重试或直接粘贴内容。");
      setYamlFileName("");
    }
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (disabled) return;
    if (mode === "yaml") {
      if (!yaml.trim()) {
        setError("请粘贴 Job 或 Deployment YAML。");
        return;
      }
      setError("");
      onSubmit({ manifest_yaml: yaml, ...(priorityClassName ? { priority_class_name: priorityClassName } : {}) });
      return;
    }
    const label = name.trim();
    const cards = Number(count);
    const taskPriority = Number(priority);
    if (!label) {
      setError("请输入任务名称。");
      return;
    }
    if (!Number.isSafeInteger(cards) || cards <= 0) {
      setError("GPU 卡数必须为正整数。");
      return;
    }
    if (!Number.isInteger(taskPriority) || taskPriority < -100 || taskPriority > 100) {
      setError("优先级必须是 -100 到 100 之间的整数。");
      return;
    }
    const runtimeEstimateMs = runtimeEstimate.trim() ? Number(runtimeEstimate) : undefined;
    if (runtimeEstimateMs !== undefined && (!Number.isSafeInteger(runtimeEstimateMs) || runtimeEstimateMs < 1 || runtimeEstimateMs > 2147483647)) {
      setError("运行时估计必须是 1 到 2147483647 毫秒之间的整数。");
      return;
    }
    const minimumMemoryMiB = minimumMemory.trim() ? Number(minimumMemory) : undefined;
    if (minimumMemoryMiB !== undefined && (!Number.isSafeInteger(minimumMemoryMiB) || minimumMemoryMiB <= 0)) {
      setError("最小显存必须是正整数 MiB。");
      return;
    }
    const requiredLabels: Record<string, string> = {};
    for (const line of nodeSelector.split(/\r?\n/).map((value) => value.trim()).filter(Boolean)) {
      const separator = line.indexOf("=");
      if (separator < 1) {
        setError("节点标签请按 key=value 每行填写。");
        return;
      }
      const key = line.slice(0, separator).trim();
      const value = line.slice(separator + 1).trim();
      if (!key || !value || key in requiredLabels) {
        setError("节点标签不能为空，也不能重复。");
        return;
      }
      requiredLabels[key] = value;
    }
    setError("");
    onSubmit({ name: label, gpu_count: cards, priority: taskPriority, ...(runtimeEstimateMs === undefined ? {} : { runtime_estimate_ms: runtimeEstimateMs }),
      ...(resourceName.trim() ? { resource_name: resourceName.trim() } : {}),
      ...(model.trim() ? { model: model.trim() } : {}),
      ...(minimumMemoryMiB ? { min_memory_mib: minimumMemoryMiB } : {}),
      ...(Object.keys(requiredLabels).length ? { required_labels: requiredLabels } : {}),
      ...(retryOnNodeFailure ? { retry_on_node_failure: true } : {}),
    });
  }

  return (
    <form className="space-y-3" onSubmit={submit} noValidate>
      {readOnly && <p role="status" className="rounded-lg border border-line bg-canvas px-3 py-2 text-xs text-muted">此集群由服务端配置为只读，任务写入已停用。</p>}
      {workloadMode === "simulation" && mode === "form" && <label className="flex items-start gap-2 rounded-lg border border-line bg-canvas/60 px-3 py-2.5 text-sm">
        <input aria-label="节点故障后重试一次" className="mt-0.5 accent-forest" type="checkbox" checked={retryOnNodeFailure}
          onChange={(event) => setRetryOnNodeFailure(event.target.checked)} disabled={disabled} />
        <span><span className="block font-medium">节点故障后自动重试</span><span className="mt-0.5 block text-xs text-muted">最多重试环境变量配置的次数；真实 Kubernetes 工作负载由 Kubernetes 自身恢复。</span></span>
      </label>}
      {workloadMode === "simulation" && (
        <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-[#b8c7ff] bg-[#f4f6ff] p-3.5">
          <div className="min-w-0">
            <p className="text-sm font-semibold text-[#263668]">YAML 工作负载</p>
            <p className="mt-1 text-xs leading-5 text-[#53618d]">Mock 按 GPU 请求模拟调度；真实集群会创建 Kubernetes 对象。</p>
          </div>
          {hasKubernetesCluster ? (
            <Button type="button" variant="outline" compact onClick={() => onSelectKubernetes?.()} disabled={disabled}>
              切到真实集群 <ArrowRight aria-hidden="true" className="size-3.5" />
            </Button>
          ) : (
            <span className="text-xs font-medium text-[#53618d]">Mock 模拟无需真实集群</span>
          )}
        </div>
      )}
      <div className="grid grid-cols-2 gap-1 rounded-xl bg-canvas p-1" role="tablist" aria-label="工作负载输入方式">
          {([["form", "表单"], ["yaml", "YAML"]] as const).map(([value, label]) => (
            <button key={value} type="button" role="tab" aria-selected={mode === value}
              className={`min-h-9 rounded-lg px-3 text-sm font-medium motion-safe:transition-colors ${mode === value ? "bg-white text-ink shadow-xs" : "text-muted hover:text-ink"}`}
              onClick={() => { setMode(value); setError(""); }} disabled={disabled}>{label}</button>
          ))}
      </div>
      {mode === "yaml" ? (
        <div className="space-y-3">
          {workloadMode === "kubernetes" && <label className="grid gap-1.5 text-sm font-medium">
            PriorityClass
            <select aria-label="PriorityClass" className={fieldClass} value={priorityClassName} onChange={(event) => setPriorityClassName(event.target.value)} disabled={disabled || priorityClassesLoading}>
              <option value="">使用 YAML 中的设置 / 集群默认值</option>
              {priorityClasses.map((name) => <option key={name} value={name}>{name}</option>)}
            </select>
            <span className="text-xs font-normal text-muted">{priorityClassesLoading ? "正在读取目标集群的 PriorityClass…" : priorityClasses.length ? "选择后会写入 Pod 模板的 priorityClassName。" : "集群未发现可列出的 PriorityClass；可在 YAML 中自行指定。"}</span>
          </label>}
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-line bg-canvas/65 p-3">
            <div className="min-w-0">
              <p className="text-sm font-medium">上传 YAML 文件，或粘贴到下方</p>
              <p className="mt-0.5 text-xs text-muted">单份 Job 或 Deployment 清单，最大 128 KiB</p>
            </div>
            <input ref={yamlFileInput} className="sr-only" type="file" accept=".yaml,.yml,application/yaml,text/yaml"
              aria-label="选择 YAML 文件" disabled={disabled}
              onChange={(event) => {
                const file = event.currentTarget.files?.[0];
                event.currentTarget.value = "";
                void loadYamlFile(file);
              }} />
            <Button type="button" variant="outline" compact onClick={() => yamlFileInput.current?.click()} disabled={disabled}>
              选择 YAML 文件
            </Button>
          </div>
          {yamlFileName && <p role="status" className="text-xs text-forest">已载入：{yamlFileName}</p>}
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="text-xs text-muted">快速填入示例</span>
            <div className="flex gap-1.5">
              <Button type="button" variant="ghost" compact disabled={disabled} onClick={() => {
                setYaml(exampleJob.replace("nvidia.com/gpu", () => gpuResource)); setYamlFileName(""); setError("");
              }}>Job 示例</Button>
              <Button type="button" variant="ghost" compact disabled={disabled} onClick={() => {
                setYaml(exampleDeployment.replace("nvidia.com/gpu", () => gpuResource)); setYamlFileName(""); setError("");
              }}>Deployment 示例</Button>
            </div>
          </div>
          <label className="grid gap-1.5 text-sm font-medium" htmlFor={nameId + "-yaml"}>
            Kubernetes YAML
            <textarea id={nameId + "-yaml"} className={`${fieldClass} min-h-72 resize-y font-mono text-xs leading-5`}
              spellCheck={false} autoCapitalize="off" autoCorrect="off" value={yaml}
              onChange={(event) => { setYaml(event.target.value); setYamlFileName(""); }} disabled={disabled}
              placeholder="选择 .yaml/.yml 文件，或粘贴一个 batch/v1 Job / apps/v1 Deployment 清单。" />
          </label>
        </div>
      ) : (
        <>
      <label className="grid gap-1.5 text-sm font-medium" htmlFor={nameId}>
        任务名称
        <input className={fieldClass} id={nameId} value={name} onChange={(event) => setName(event.target.value)} required />
      </label>
      <label className="grid gap-1.5 text-sm font-medium" htmlFor={countId}>
        GPU 卡数
        <input className={fieldClass} id={countId} type="number" min={1} step={1} value={count}
          onChange={(event) => setCount(event.target.value)} required />
      </label>
      {workloadMode === "simulation" && <div className="grid gap-3 rounded-xl border border-line bg-canvas/55 p-3 sm:grid-cols-2">
        <label className="grid gap-1.5 text-sm font-medium">Kubernetes 扩展资源名
          <input className={fieldClass} value={resourceName} onChange={(event) => setResourceName(event.target.value)} placeholder="nvidia.com/gpu" disabled={disabled} />
        </label>
        <label className="grid gap-1.5 text-sm font-medium">GPU 型号
          <input className={fieldClass} value={model} onChange={(event) => setModel(event.target.value)} placeholder="A100" disabled={disabled} />
        </label>
        <label className="grid gap-1.5 text-sm font-medium">每卡最小显存（MiB）
          <input className={fieldClass} inputMode="numeric" value={minimumMemory} onChange={(event) => setMinimumMemory(event.target.value)} placeholder="40960" disabled={disabled} />
        </label>
        <label className="grid gap-1.5 text-sm font-medium">节点标签（每行 key=value）
          <textarea className={`${fieldClass} min-h-20 resize-y font-mono text-xs`} value={nodeSelector} onChange={(event) => setNodeSelector(event.target.value)} placeholder="accelerator-zone=us-west-2a" disabled={disabled} />
        </label>
      </div>}
      {workloadMode === "simulation" && <label className="grid gap-1.5 text-sm font-medium" htmlFor={nameId + "-priority"}>
        优先级
        <input aria-label="优先级" className={fieldClass} id={nameId + "-priority"} type="number" min={-100} max={100} step={1} value={priority}
          onChange={(event) => setPriority(event.target.value)} />
        <span className="text-xs font-normal text-muted">范围 -100 到 100；等待越久，有效优先级逐步提高。</span>
      </label>}
      {workloadMode === "simulation" && mode === "form" && <label className="grid gap-1.5 text-sm font-medium" htmlFor={nameId + "-runtime-estimate"}>
        预计运行时长（毫秒，可选）
        <input aria-label="预计运行时长（毫秒）" className={fieldClass} id={nameId + "-runtime-estimate"} type="number" min={1} max={2147483647} step={1} value={runtimeEstimate} onChange={(event) => setRuntimeEstimate(event.target.value)} disabled={disabled} placeholder="留空时使用历史或环境回退值" />
        <span className="text-xs font-normal text-muted">用于估算队列开始时间；这不是任务超时设置。</span>
      </label>}
        </>
      )}
      <Button type="submit" disabled={disabled} className="w-full">{mode === "yaml" ? "提交 YAML" : "提交任务"} <ArrowRight aria-hidden="true" className="size-4" /></Button>
      {error && <Notice>{error}</Notice>}
    </form>
  );
}
