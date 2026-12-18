/** Answers the service's requests for a board's layout, while the canvas screen shows that board's project: renders the
 *  board in a frame nobody sees, has the bridge measure it and uploads what it says. */
import { REPORT_MAX_BYTES, REPORT_POLL_MS, type LayoutReport } from "@pacer/protocol-schema/client/canvas/report-schema";
import type { ReportAction } from "@pacer/protocol-schema/client/params/clients-control";
import type { CanvasClient, CanvasProjectState } from "../../data/canvas";
import { startPolling, type SchedulePoll } from "../../data/poll";
import { isDesktop } from "../../data/desktop";
import { platform } from "../../platform";
import { previewOrigin, previewSrc } from "./BoardFrame";
import { connectFrame, type FrameBridge } from "./bridge-host";

/** Shorter than the service's own wait (REPORT_TIMEOUT_MS), so a page whose board hangs is free again before the next
 *  request. A request that waited has less. */
const PAGE_TIMEOUT_MS = 12000;
export interface ReportRequest { request_id: string; action: ReportAction }
type Measured = Pick<LayoutReport, "truncated" | "elements" | "pageBackground">;

function measure(src: string, { w, h }: { w: number; h: number }, ms: number, left: AbortSignal): Promise<Measured | undefined> {
  return new Promise(resolve => {
    const frame = document.createElement("iframe");
    frame.setAttribute("sandbox", "allow-scripts");
    frame.setAttribute("referrerpolicy", "no-referrer");
    frame.setAttribute("aria-hidden", "true");
    frame.tabIndex = -1;
    frame.inert = true;
    // Off screen, but laid out: a frame that is not displayed has nothing to measure.
    Object.assign(frame.style, { position: "fixed", top: "0", left: "-20000px", width: `${w}px`, height: `${h}px`, border: "0", pointerEvents: "none" });
    let bridge: FrameBridge | undefined, asked = false, over = false;
    const done = (measured?: Measured) => {
      if (over) return;
      over = true;
      clearTimeout(timer);
      bridge?.close();
      frame.remove();
      resolve(measured);
    };
    const timer = setTimeout(done, ms);
    left.addEventListener("abort", () => done(), { once: true });
    bridge = connectFrame(frame, {
      ready: () => { if (!asked) { asked = true; void bridge!.report().then(done); } },
      left: () => done(),
      located: () => {}, size: () => {}, scroll: () => {},
    });
    frame.src = src;
    document.body.append(frame);
  });
}

/** The upload's JSON, cut to the size the service takes. */
export function reportBody({ truncated, elements, pageBackground }: Measured): string {
  for (let keep = elements.length; ;) {
    const body = JSON.stringify({ v: 1, truncated: truncated || keep < elements.length, elements: elements.slice(0, keep), ...(pageBackground ? { pageBackground } : {}) });
    const bytes = new TextEncoder().encode(body).length;
    if (bytes <= REPORT_MAX_BYTES) return body;
    keep = Math.floor(keep * REPORT_MAX_BYTES / bytes * 0.98);
  }
}

export async function answerReport({ request_id, action }: ReportRequest, worker: string, api: CanvasClient, serviceOrigin: () => string | null | undefined, left: AbortSignal): Promise<void> {
  const state = await api.call<CanvasProjectState>("canvas.project.get", { id: action.project });
  const board = state.boards.find(b => b.view === action.view && b.id === action.board);
  if (!board || board.hash !== action.hash) throw Error("board_changed");
  if (left.aborted) throw Error("left");
  const measured = await measure(previewSrc(state.preview_base, board, action.hash, previewOrigin(isDesktop(), serviceOrigin()), action.theme), action.viewport, Math.min(PAGE_TIMEOUT_MS, action.timeout_ms), left);
  if (left.aborted) throw Error("left");
  if (!measured) throw Error("report_failed");
  const reply = await platform.request(`/v3/canvas/report/${request_id}`, {
    method: "POST", credentials: "same-origin", body: reportBody(measured),
    headers: { "Content-Type": "application/json", "X-Pacer-Client": "app", "X-Pacer-Client-Worker": worker },
  });
  if (!reply.ok) throw Error("report_failed");
}

/** Offers to answer report requests for one project until `stop`, which ends the one at hand; `poke` looks for one now. */
export function offerReports(api: CanvasClient, project: string, serviceOrigin: () => string | null | undefined, schedule?: SchedulePoll, answer = answerReport): { poke(): void; stop(): void } {
  const left = new AbortController();
  let worker: { client_id: string; worker_token: string } | undefined, busy = false, again = false;
  const look = async () => {
    try {
      worker ??= await api.call<{ client_id: string; worker_token: string }>("client.control.enroll", { kind: "app", window: "main", features: [`canvas.report:${project}`] });
      if (left.signal.aborted) return;
      const request = await api.call<ReportRequest | null>("client.control.claim", worker);
      if (!request) return;
      again = true; // another one may be waiting
      const { request_id } = request, { worker_token } = worker;
      let error = "client_failed";
      try { if (!left.signal.aborted) { await answer(request, worker_token, api, serviceOrigin, left.signal); error = ""; } } catch { /* the service only learns that it failed */ }
      await api.call("client.control.complete", { request_id, worker_token, ...(error ? { error } : { result: {} }) });
    } catch (e) {
      // The service restarted, or took this page for gone.
      if (worker && (e as { code?: string }).code === "not_allowed") { worker = undefined; again = true; }
    }
  };
  const poll = async () => {
    if (busy) { again = true; return; }
    busy = true;
    do { again = false; await look(); } while (again && !left.signal.aborted);
    busy = false;
  };
  const stop = startPolling(poll, REPORT_POLL_MS, schedule);
  return { poke: () => { if (!left.signal.aborted) void poll(); }, stop: () => { left.abort(); stop(); } };
}
