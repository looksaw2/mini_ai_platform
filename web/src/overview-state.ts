import type { Overview } from "./api-types";

export type ReadPhase = "idle" | "loading" | "fresh" | "stale" | "error";

export interface OverviewReadState {
  latestReadSeq: number;
  overview: Overview | null;
  phase: ReadPhase;
}

export const initialReadState: OverviewReadState = {
  latestReadSeq: 0,
  overview: null,
  phase: "idle",
};

export function beginRead(state: OverviewReadState, seq: number): OverviewReadState {
  return { ...state, latestReadSeq: seq, phase: "loading" };
}

export function settleRead(state: OverviewReadState, seq: number, result: Overview | null): OverviewReadState {
  if (seq !== state.latestReadSeq) return state;
  if (result) return { ...state, overview: result, phase: "fresh" };
  return { ...state, phase: state.overview ? "stale" : "error" };
}
