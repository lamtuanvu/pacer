/** How pacer's own separate processes (`pacer x`, the MCP server) call plugin tools and commands on the running service. */
import { localHuman } from "../messaging/participants";
import type { Ctx } from "../types";
import { assertCallerCanInvoke } from "./caller-policy";
import { ApiError, connectClient } from "./client";
import { HttpClient } from "./http-client";

/** `timeoutMs` bounds the service probe and the request; without it the probe gives up at the client's default 300 ms. */
export async function callPluginOp<T>(ctx: Ctx, op: string, params: Record<string, unknown>, signal?: AbortSignal, timeoutMs?: number): Promise<T> {
  // The service sees a call on the operator token as the planner's, so an executor session is refused here.
  assertCallerCanInvoke(ctx, op, params);
  const client = await connectClient(ctx, { protocol: 3, allowFallback: false, ...(timeoutMs !== undefined ? { timeoutMs } : {}) });
  const stop = () => client.close();
  if (signal?.aborted) stop();
  else signal?.addEventListener("abort", stop, { once: true });
  try {
    if (client instanceof HttpClient && localHuman(ctx) === "human") await client.useHumanSession();
    return await client.call<T>(op, params);
  } catch (error) {
    if (error instanceof ApiError || signal?.aborted) throw error;
    if (error instanceof Error && error.name === "TimeoutError") throw new ApiError("plugin_timeout", "pacer serve did not answer in time");
    throw new ApiError("not_allowed", "This operation requires a running service", "Start pacer serve, or open the pacer app.");
  } finally {
    signal?.removeEventListener("abort", stop);
    if (client instanceof HttpClient) await client.endHumanSession();
    client.close();
  }
}
