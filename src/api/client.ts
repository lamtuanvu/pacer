import { callV2Op, v2Hello } from "./v2-compat";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import type { Status } from "../engine/status";
import { DEFAULT_PORT } from "../serve/constants";
import type { LinkSnapshot } from "../link/envelope";
import type { Ctx } from "../types";
import { eventsSince, liveSnapshot, liveV2Snapshot } from "./events";
import { callOp, type OpDeps } from "./ops";
import { helloBody, toApiError, type ApiEvent } from "./protocol";
import { ApiError, type ApiClient, type Hello } from "./client-types";
import { HttpClient } from "./http-client";
import { PLUGIN_CALL_OPS } from "./plugin-call-names";
import { enforcementParticipantRead } from "../workflow/run-grant";
export { ApiError, type ApiClient, type ApiErrorCode, type Hello } from "./client-types";
export { HttpClient } from "./http-client";
export { StdioClient } from "./stdio-client";

export async function connectClient(ctx: Ctx, o: { timeoutMs?: number; opDeps?: OpDeps; protocol?: 2 | 3; allowFallback?: boolean; op?: string } = {}): Promise<ApiClient> {
  // A grant client keeps the caller's timeout: a long operation (a comment wait, an assistant self-test) outlives the default.
  const timeout = o.timeoutMs !== undefined ? { timeoutMs: o.timeoutMs } : {};
  if(ctx.env.PACER_WORK_GRANT){
    return new HttpClient(`http://127.0.0.1:${ctx.env.PACER_PORT??DEFAULT_PORT}`,ctx.env.PACER_WORK_GRANT,{protocol:3,...timeout});
  }
  // Run grant: HTTP only with the prg_ bearer. Never the operator token file or in-process fallback (API-5b).
  if(ctx.env.PACER_RUN_GRANT){
    return new HttpClient(`http://127.0.0.1:${ctx.env.PACER_PORT??DEFAULT_PORT}`,ctx.env.PACER_RUN_GRANT,{protocol:3,...timeout});
  }
  // Strict step, enforcement credential only: the four reads stay in-process.
  // Any other op still requires a work grant and never uses the operator token.
  // The service accepts pet_ only for dispatch.enforcement.denied.
  if (o.op && enforcementParticipantRead(ctx, o.op)) {
    return new InProcessClient(() => ctx, { opDeps: o.opDeps, protocol: o.protocol ?? 3 });
  }
  // Orchestrator without a grant must not use the operator token (M1).
  if(ctx.env.PACER_ROLE==="orchestrator") {
    throw new ApiError("not_allowed", "PACER_ROLE=orchestrator requires a live PACER_RUN_GRANT");
  }
  if(ctx.env.PACER_ROLE==="executor") throw new ApiError("not_allowed","Executor client requires a scoped work grant");
  const fallback = () => {
    if (o.allowFallback === false) throw new ApiError("not_allowed", "The selected service is unavailable", "Start pacer serve on the selected PACER_PORT; local fallback is disabled.");
    return new InProcessClient(() => ctx, { opDeps: o.opDeps, protocol: o.protocol });
  };
  if (ctx.env.PACER_API === "inprocess") return fallback();
  try {
    const token = readFileSync(join(ctx.pacerHome, "token"), "utf8").trim();
    if (!token) return fallback();
    const base = `http://127.0.0.1:${ctx.env.PACER_PORT ?? DEFAULT_PORT}`;
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), o.timeoutMs ?? 300);
    try {
      const response = await fetch(`${base}/health`, { signal: controller.signal });
      await response.body?.cancel();
      if (response.status === 200 && response.headers.get("x-pacer") === "1") {
        return new HttpClient(base, token, { protocol: o.protocol, ...(o.timeoutMs !== undefined ? { timeoutMs: o.timeoutMs } : {}) });
      }
    } finally { clearTimeout(timer); }
  } catch { /* A missing token or unavailable daemon uses the local core. */ }
  return fallback();
}

export class InProcessClient implements ApiClient {
  readonly kind = "inprocess";
  private readonly timers = new Set<ReturnType<typeof setInterval>>();

  constructor(
    private readonly getCtx: () => Ctx,
    private readonly o: { opDeps?: OpDeps; pollMs?: number; protocol?: 2 | 3; status?: (c: Ctx) => Promise<Status> } = {},
  ) {}

  private liveCtx(): Ctx { return { ...this.getCtx(), now: Date.now() / 1000 }; }

  async hello(): Promise<Hello> { return this.o.protocol === 3 ? helloBody() : v2Hello(); }

  snapshot(): Promise<{ protocol: string; seq: number; snapshot: LinkSnapshot }> {
    return (this.o.protocol === 3 ? liveSnapshot : liveV2Snapshot)(this.liveCtx(), { status: this.o.status }) as unknown as ReturnType<ApiClient["snapshot"]>;
  }

  async call<T = unknown>(op: string, params?: unknown): Promise<T> {
    try {
      if (this.o.protocol === 3 && (op === "task.takeover" || /^(client\.control\.|desktop\.|session\.|canvas\.(board\.(report|screenshot)|check\.run)$)/.test(op) || PLUGIN_CALL_OPS.includes(op))) {
        throw new ApiError("not_allowed", "This operation requires a running service", "Start pacer serve; use an explicit PACER_PORT to select its authenticated connection.");
      }
      return await (this.o.protocol === 3 ? callOp : callV2Op)(this.liveCtx(), op, params, this.o.opDeps) as T;
    }
    catch (e) {
      if (e instanceof ApiError) throw e;
      const error = toApiError(e);
      throw new ApiError(error.code, error.message, error.hint);
    }
  }

  subscribe(since: number, onEvent: (e: ApiEvent) => void): () => void {
    let last = since;
    const timer = setInterval(() => {
      const batch = eventsSince(this.liveCtx(), last, this.o.protocol ?? 2);
      last = batch.last;
      for (const event of batch.events) {
        if (!this.timers.has(timer)) break;
        onEvent(event);
      }
    }, this.o.pollMs ?? 1000);
    this.timers.add(timer);
    return () => { clearInterval(timer); this.timers.delete(timer); };
  }

  close(): void {
    for (const timer of this.timers) clearInterval(timer);
    this.timers.clear();
  }
}
