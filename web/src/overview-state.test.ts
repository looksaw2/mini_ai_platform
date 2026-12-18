import { describe, expect, it } from "vitest";
import type { Overview } from "./api-types";
import { beginRead, initialReadState, settleRead } from "./overview-state";

const empty: Overview = { tasks: [], nodes: [] };
const occupied: Overview = {
  tasks: [{ id: "1", name: "训练", gpu_count: 1, status: "RUNNING", current_node: "node-a" }],
  nodes: [{ name: "node-a", total: 4, allocated: 1, free: 3 }],
};

describe("overview read state", () => {
  it("updates task rows and capacities together from the latest result", () => {
    const state = beginRead(beginRead(initialReadState, 1), 2);
    expect(state.phase).toBe("loading");
    expect(settleRead(state, 2, occupied)).toEqual({
      latestReadSeq: 2, overview: occupied, phase: "fresh",
    });
  });

  it("ignores old successes and failures both before and after the latest success", () => {
    const waiting = beginRead(beginRead(initialReadState, 1), 2);
    expect(settleRead(waiting, 1, empty)).toBe(waiting);
    const fresh = settleRead(waiting, 2, occupied);
    expect(settleRead(fresh, 1, empty)).toBe(fresh);
    expect(settleRead(fresh, 1, null)).toBe(fresh);
  });

  it("keeps the old snapshot when the newest read fails", () => {
    const fresh = settleRead(beginRead(initialReadState, 1), 1, occupied);
    const stale = settleRead(beginRead(fresh, 2), 2, null);
    expect(stale).toEqual({ latestReadSeq: 2, overview: occupied, phase: "stale" });
  });

  it("reports an initial read failure without inventing an empty snapshot", () => {
    const state = settleRead(beginRead(initialReadState, 1), 1, null);
    expect(state).toEqual({ latestReadSeq: 1, overview: null, phase: "error" });
  });
});
