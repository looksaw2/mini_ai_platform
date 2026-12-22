import { FitAddon } from "@xterm/addon-fit";
import { Terminal } from "@xterm/xterm";
import { useEffect, useRef, useState } from "react";
import { kubePodRemoteUrl } from "../api";
import { Button, fieldClass, Select } from "./ui/Controls";
import "@xterm/xterm/css/xterm.css";

function channelFrame(channel: number, payload: Uint8Array): Uint8Array<ArrayBuffer> {
  const frame = new Uint8Array(new ArrayBuffer(payload.length + 1));
  frame[0] = channel;
  frame.set(payload, 1);
  return frame;
}

export function PodRemoteTerminal({ cluster, namespace, pod, container, readOnly }: {
  cluster: string;
  namespace: string;
  pod: string;
  container?: string;
  readOnly?: boolean;
}) {
  const [mode, setMode] = useState<"exec" | "attach">("exec");
  const [command, setCommand] = useState('["/bin/sh"]');
  const [open, setOpen] = useState(false);
  const [connected, setConnected] = useState(false);
  const [error, setError] = useState("");
  const host = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open || !host.current) return;
    let alive = true;
    const terminal = new Terminal({ convertEol: true, cursorBlink: true, fontFamily: "ui-monospace, monospace", fontSize: 13, scrollback: 5000 });
    const fit = new FitAddon();
    terminal.loadAddon(fit);
    terminal.open(host.current);
    fit.fit();
    setError("");
    setConnected(false);
    let url: string;
    try {
      const args = mode === "exec" ? JSON.parse(command) as unknown : [];
      if (!Array.isArray(args) || args.some((value) => typeof value !== "string") || (mode === "exec" && args.length === 0)) {
        throw new Error("exec 命令必须是非空的 JSON 字符串数组。");
      }
      url = kubePodRemoteUrl(cluster, namespace, pod, {
        mode,
        container,
        command: args as string[],
        stdin: true,
        tty: true,
      });
    } catch (reason) {
      const message = reason instanceof Error ? reason.message : "命令参数无效。";
      setError(message);
      terminal.writeln(`\r\n\x1b[31m${message}\x1b[0m`);
      return () => terminal.dispose();
    }
    const socket = new WebSocket(url);
    socket.binaryType = "arraybuffer";
    socket.onopen = () => {
      if (!alive) return;
      setConnected(true);
      terminal.writeln(`\x1b[90m连接到 ${namespace}/${pod} (${mode})\x1b[0m`);
      fit.fit();
      socket.send(channelFrame(4, new TextEncoder().encode(JSON.stringify({ Width: terminal.cols, Height: terminal.rows }))));
    };
    socket.onmessage = (event) => {
      if (!(event.data instanceof ArrayBuffer)) return;
      const frame = new Uint8Array(event.data);
      if (frame.length < 1) return;
      if (frame[0] === 1 || frame[0] === 2) terminal.write(frame.subarray(1));
      else if (frame[0] === 3) {
        try {
          const status = JSON.parse(new TextDecoder().decode(frame.subarray(1))) as { status?: string; message?: string; details?: { causes?: { reason?: string; message?: string }[] } };
          const cause = status.details?.causes?.find((item) => item.reason === "ExitCode");
          if (status.status !== "Success") setError(cause?.message ? `命令退出码 ${cause.message}` : status.message ?? "容器命令失败。");
        } catch { setError("无法解析容器命令退出状态。"); }
      }
    };
    socket.onerror = () => { if (alive) setError("终端连接失败，请检查 Pod 状态和 Kubernetes exec/attach RBAC。"); };
    socket.onclose = () => { if (alive) setConnected(false); };
    const dataSubscription = terminal.onData((data) => {
      if (socket.readyState === WebSocket.OPEN) socket.send(channelFrame(0, new TextEncoder().encode(data)));
    });
    const resizeSubscription = terminal.onResize(({ cols, rows }) => {
      if (socket.readyState === WebSocket.OPEN) socket.send(channelFrame(4, new TextEncoder().encode(JSON.stringify({ Width: cols, Height: rows }))));
    });
    const observer = new ResizeObserver(() => fit.fit());
    observer.observe(host.current);
    return () => {
      alive = false;
      observer.disconnect();
      dataSubscription.dispose();
      resizeSubscription.dispose();
      if (socket.readyState < WebSocket.CLOSING) socket.close(1000, "terminal closed");
      terminal.dispose();
    };
  }, [cluster, command, container, mode, namespace, open, pod]);

  return <section className="space-y-2" aria-label="Pod 交互终端">
    <h4 className="text-sm font-semibold">交互终端</h4>
    {!open ? <div className="flex flex-wrap items-end gap-2">
      <label className="text-xs text-muted">会话模式
        <Select aria-label="终端模式" className="ml-2 w-36" value={mode} disabled={readOnly} onChange={(event) => setMode(event.target.value as "exec" | "attach")}>
          <option value="exec">exec shell</option><option value="attach">attach</option>
        </Select>
      </label>
      {mode === "exec" && <label className="min-w-64 flex-1 text-xs text-muted">命令参数（JSON 数组）
        <input aria-label="终端命令参数" className={`${fieldClass} mt-1 font-mono text-xs`} value={command} disabled={readOnly}
          onChange={(event) => setCommand(event.target.value)} />
      </label>}
      <Button type="button" compact variant="outline" disabled={readOnly} onClick={() => setOpen(true)}>打开终端</Button>
    </div> : <div className="flex items-center justify-between gap-2 text-xs">
      <span role="status">{connected ? "终端已连接 · stdin/TTY 已启用" : error ? "终端连接有误" : "正在连接…"}</span>
      <Button type="button" compact variant="outline" onClick={() => setOpen(false)}>关闭终端</Button>
    </div>}
    {error && <p role="alert" className="text-xs text-rose-700">{error}</p>}
    {open && <div ref={host} className="h-80 overflow-hidden rounded-lg border border-line bg-[#0d1117] p-2" aria-label="容器终端" />}
  </section>;
}
