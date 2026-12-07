/** Answers the service's request for a board's layout: renders the board in a frame nobody sees, has the bridge measure it
 *  and uploads what it says. Loaded only when a request arrives. */
import { REPORT_MAX_BYTES, type LayoutReport } from "../../../../src/canvas/report-schema";
import type { BrowserApi } from "../../data/api";
import type { CanvasProjectState } from "../../data/canvas";
import type { ReportRequest } from "../../data/control";
import { isDesktop } from "../../data/desktop";
import { platform } from "../../platform";
import { previewOrigin, previewSrc } from "./BoardFrame";
import { connectFrame, type FrameBridge } from "./bridge-host";

/** Shorter than the service's own wait (REPORT_TIMEOUT_MS), so a page whose board hangs is free again before the next request. */
const PAGE_TIMEOUT_MS = 12000;
type Measured = Pick<LayoutReport, "truncated" | "elements">;

function measure(src: string, { w, h }: { w: number; h: number }, ms: number): Promise<Measured | undefined> {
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
export function reportBody({ truncated, elements }: Measured): string {
  for (let keep = elements.length; ;) {
    const body = JSON.stringify({ v: 1, truncated: truncated || keep < elements.length, elements: elements.slice(0, keep) });
    const bytes = new TextEncoder().encode(body).length;
    if (bytes <= REPORT_MAX_BYTES) return body;
    keep = Math.floor(keep * REPORT_MAX_BYTES / bytes * 0.98);
  }
}

export async function answerReport({ request_id, action }: ReportRequest, worker: string, api: Pick<BrowserApi, "call">, serviceOrigin: () => string | null | undefined, timeoutMs = PAGE_TIMEOUT_MS): Promise<void> {
  const state = await api.call<CanvasProjectState>("canvas.project.get", { id: action.project });
  const board = state.boards.find(b => b.view === action.view && b.id === action.board);
  if (board?.hash !== action.hash) throw Error("board_changed");
  const measured = await measure(previewSrc(state.preview_base, board, action.hash, previewOrigin(isDesktop(), serviceOrigin()), action.theme), action.viewport, timeoutMs);
  if (!measured) throw Error("report_failed");
  const reply = await platform.request(`/v3/canvas/report/${request_id}`, {
    method: "POST", credentials: "same-origin", body: reportBody(measured),
    headers: { "Content-Type": "application/json", "X-Pacer-Client": "app", "X-Pacer-Client-Worker": worker },
  });
  if (!reply.ok) throw Error("report_failed");
}
