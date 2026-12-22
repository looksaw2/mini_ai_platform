// @vitest-environment jsdom
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PodRemoteTerminal } from "./PodRemoteTerminal";

const terminalMocks = vi.hoisted(() => ({ terminals: [] as Array<{ data?: (value: string) => void; writes: Uint8Array[] }> }));
vi.mock("@xterm/xterm", () => ({ Terminal: class {
  cols = 80;
  rows = 24;
  data: ((value: string) => void) | undefined;
  open = vi.fn();
  loadAddon = vi.fn();
  writeln = vi.fn();
  writes: Uint8Array[] = [];
  write(value: Uint8Array) { this.writes.push(value); }
  dispose = vi.fn();
  constructor() { terminalMocks.terminals.push(this); }
  onData(handler: (value: string) => void) { this.data = handler; return { dispose: vi.fn() }; }
  onResize() { return { dispose: vi.fn() }; }
} }));
vi.mock("@xterm/addon-fit", () => ({ FitAddon: class { fit = vi.fn(); } }));

class FakeWebSocket {
  static OPEN = 1;
  static CLOSING = 2;
  static CLOSED = 3;
  readyState = 0;
  binaryType = "";
  sent: Uint8Array[] = [];
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: ArrayBuffer }) => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: (() => void) | null = null;
  constructor(readonly url: string) { socketMocks.push(this); }
  send(data: Uint8Array) { this.sent.push(data); }
  close() { this.readyState = FakeWebSocket.CLOSED; }
  openSocket() { this.readyState = FakeWebSocket.OPEN; this.onopen?.(); }
}
const socketMocks: FakeWebSocket[] = [];

describe("PodRemoteTerminal", () => {
  beforeEach(() => {
    terminalMocks.terminals = [];
    socketMocks.length = 0;
    vi.stubGlobal("WebSocket", FakeWebSocket);
    vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  });
  afterEach(() => vi.unstubAllGlobals());

  it("opens an authenticated browser WebSocket using the API route and forwards stdin and terminal resize", async () => {
    render(<PodRemoteTerminal cluster="prod" namespace="training" pod="trainer-7" container="worker" />);
    fireEvent.click(screen.getByRole("button", { name: "打开终端" }));
    await waitFor(() => expect(socketMocks).toHaveLength(1));
    const url = new URL(socketMocks[0].url);
    expect(url.pathname).toBe("/api/v1/clusters/prod/pods/training/trainer-7/remote/exec");
    expect(url.searchParams.get("container")).toBe("worker");
    expect(JSON.parse(url.searchParams.get("command") ?? "null")).toEqual(["/bin/sh"]);
    expect(url.searchParams.get("stdin")).toBe("true");
    expect(url.searchParams.get("tty")).toBe("true");
    socketMocks[0].openSocket();
    expect(socketMocks[0].sent[0][0]).toBe(4);
    terminalMocks.terminals[0].data?.("echo ready\r");
    expect(socketMocks[0].sent.at(-1)?.[0]).toBe(0);
    expect(new TextDecoder().decode(socketMocks[0].sent.at(-1)?.subarray(1))).toBe("echo ready\r");
    const output = new TextEncoder().encode("container-output");
    const outputFrame = new Uint8Array(output.length + 1);
    outputFrame[0] = 1;
    outputFrame.set(output, 1);
    socketMocks[0].onmessage?.({ data: outputFrame.buffer });
    expect(new TextDecoder().decode(terminalMocks.terminals[0].writes[0])).toBe("container-output");
  });

  it("opens attach mode without an exec command and keeps read-only users from starting a session", async () => {
    const view = render(<PodRemoteTerminal cluster="prod" namespace="training" pod="trainer-7" readOnly />);
    expect((screen.getByRole("button", { name: "打开终端" }) as HTMLButtonElement).disabled).toBe(true);
    view.rerender(<PodRemoteTerminal cluster="prod" namespace="training" pod="trainer-7" />);
    fireEvent.change(screen.getByRole("combobox", { name: "终端模式" }), { target: { value: "attach" } });
    fireEvent.click(screen.getByRole("button", { name: "打开终端" }));
    await waitFor(() => expect(socketMocks).toHaveLength(1));
    const url = new URL(socketMocks[0].url);
    expect(url.pathname.endsWith("/remote/attach")).toBe(true);
    expect(url.searchParams.has("command")).toBe(false);
  });
});
