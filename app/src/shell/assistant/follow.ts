import { platform } from "../../platform";
import type { TurnView } from "@pacer/view-model/wire/assistant";
import { parseFrames, type StreamFrame } from "./model";

/** Reads the per-turn SSE stream until it ends. Rejects when streaming is unavailable, so the caller can poll instead. */
export async function readStream(turnId: string, onFrame: (frame: StreamFrame) => void, signal: AbortSignal): Promise<void> {
  const response = await platform.request(`/v3/assistant/turns/${encodeURIComponent(turnId)}/stream`, { credentials: "same-origin", signal });
  if (!response.ok || !response.body) throw new Error("no stream");
  const reader = response.body.getReader(), decoder = new TextDecoder();
  let buffer = "", done = false;
  while (!done) {
    const chunk = await reader.read();
    if (chunk.done) break;
    buffer += decoder.decode(chunk.value, { stream: true });
    const parsed = parseFrames(buffer);
    buffer = parsed.rest;
    for (const frame of parsed.frames) { onFrame(frame); if ("done" in frame) done = true; }
  }
}

const pause = (ms: number, signal: AbortSignal) => new Promise<void>(resolve => {
  const timer = setTimeout(resolve, ms);
  signal.addEventListener("abort", () => { clearTimeout(timer); resolve(); }, { once: true });
});

/**
 * How many times a turn is read before it is left running on the service, how many reads may fail in a row before that,
 * and the first wait after a failed read (it doubles, up to 5 s: about half a minute in all). Mutable only for a test page.
 */
export const followLimits = { rounds: 180, readFailures: 9, backoffMs: 500 };

/** Answers of the service that another read will not change. Everything else is taken as a dropped connection. */
const FINAL = new Set(["not_found", "not_allowed", "invalid_input", "unknown_op"]);

/**
 * Follows one turn until the service says it is no longer running, then returns it. The stream is joined again when it
 * drops mid-turn (its snapshot rebuilds the rows); after three failures in a row the turn is polled, and the items of each
 * read refresh the tool lines. A read that fails is tried again, within `followLimits`; only an answer that cannot change
 * (the turn is gone) is thrown. Returns null when `signal` aborts: nothing is reported for a follower that was detached.
 * `settled` is false when the rounds or reads ran out while the turn still ran; `turn` is then the last one read, if any.
 */
export async function followTurn(o: { call: <T>(op: string, params: unknown) => Promise<T>; turnId: string; signal: AbortSignal; onFrame: (frame: StreamFrame) => void; rounds?: number }): Promise<{ turn: TurnView; settled: true } | { turn: TurnView | null; settled: false } | null> {
  const { call, turnId, signal, onFrame } = o;
  let failures = 0, readFailures = 0, last: TurnView | null = null;
  for (let round = 0; round < (o.rounds ?? followLimits.rounds); round++) {
    if (failures < 3) {
      let received = false;
      try { await readStream(turnId, frame => { received = true; onFrame(frame); }, signal); if (received) failures = 0; }
      catch { if (signal.aborted) return null; failures++; }
    }
    if (signal.aborted) return null;
    // The finished turn is read from the service on `done`, not taken from the answer item, which streams before the store says done.
    let turn: TurnView;
    try { turn = await call<TurnView>("assistant.turn", { turnId }); }
    catch (error) {
      if (signal.aborted) return null;
      if (FINAL.has((error as { code?: string })?.code ?? "")) throw error;
      if (++readFailures >= followLimits.readFailures) break;
      await pause(Math.min(followLimits.backoffMs * 2 ** (readFailures - 1), 5000), signal);
      if (signal.aborted) return null;
      continue;
    }
    if (signal.aborted) return null;
    readFailures = 0;
    last = turn;
    if (turn.state !== "running") return { turn, settled: true };
    for (const item of turn.items ?? []) onFrame({ item });
    await pause(failures < 3 ? 300 : 700, signal);
  }
  return { turn: last, settled: false };
}
