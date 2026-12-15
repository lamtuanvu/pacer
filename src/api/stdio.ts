import { CoreError } from "../core/errors";
import type { Ctx } from "../types";
import { liveSnapshot, eventsSince } from "./events";
import { callOp, type OpDeps } from "./ops";
import { connectClient } from "./client";
import { helloBody, rpcError, NEEDS_HELLO, NEEDS_PROTOCOL_3, REMOVED_PROTOCOL_2 } from "./protocol";

/** Concurrent, line-delimited JSON-RPC; EOF stops events and drains requests. */
export async function runStdio(
  ctx: Ctx | (() => Ctx), input: AsyncIterable<string>, write: (line: string) => void,
  o: { opDeps?: OpDeps; pollMs?: number; nativeConfigKey?: string } = {},
): Promise<void> {
  const getCtx = typeof ctx === "function" ? ctx : () => ctx;
  const send = (message: unknown) => write(`${JSON.stringify(message)}\n`);
  const pending = new Set<Promise<void>>();
  let timer: ReturnType<typeof setInterval> | undefined;
  let last = 0;
  // Nothing is served until `hello` negotiates protocol 3; protocol 2 was removed (S8.2).
  let protocol:3|undefined;
  const poll = () => {
    const batch = eventsSince(getCtx(), last);
    for (const event of batch.events) send({ jsonrpc: "2.0", method: "event", params: event });
    last = batch.last;
  };
  const handle = async (line: string) => {
    let request: unknown;
    try { request = JSON.parse(line); }
    catch {
      send({ jsonrpc: "2.0", id: null, error: { code: -32700, message: "Parse error" } });
      return;
    }
    if (!request || typeof request !== "object" || Array.isArray(request)) {
      send({ jsonrpc: "2.0", id: null, error: { code: -32600, message: "Invalid Request" } });
      return;
    }
    const r = request as Record<string, unknown>;
    const hasId = Object.hasOwn(r, "id");
    if (r.jsonrpc !== "2.0" || typeof r.method !== "string" ||
        (hasId && r.id !== null && typeof r.id !== "string" && typeof r.id !== "number")) {
      send({ jsonrpc: "2.0", id: null, error: { code: -32600, message: "Invalid Request" } });
      return;
    }
    try {
      let result: unknown;
      switch (r.method) {
        case "_internal.native-config.finish": {
          const key = o.nativeConfigKey;
          if (!key || !r.params || typeof r.params !== "object" || (r.params as {key?: unknown}).key !== key || getCtx().env.PACER_WORK_GRANT) {
            throw new CoreError("unknown_op", "unknown operation");
          }
          const {finishNativeConfigEdit} = await import("../core/accounts");
          await finishNativeConfigEdit(getCtx(), (r.params as {op?: unknown}).op);
          result = null;
          break;
        }
        case "_internal.config-host.parts": {
          const key = o.nativeConfigKey;
          if (!key || !r.params || typeof r.params !== "object" || (r.params as { key?: unknown }).key !== key || getCtx().env.PACER_WORK_GRANT) {
            throw new CoreError("unknown_op", "unknown operation");
          }
          const { configHostParts } = await import("./config-host-bridge");
          result = configHostParts(getCtx());
          break;
        }
        case "_internal.account-list.parts": {
          const key = o.nativeConfigKey;
          if (!key || !r.params || typeof r.params !== "object" || (r.params as { key?: unknown }).key !== key || getCtx().env.PACER_WORK_GRANT) {
            throw new CoreError("unknown_op", "unknown operation");
          }
          const { accountListParts } = await import("./account-list-bridge");
          result = await accountListParts(getCtx());
          break;
        }
        case "_internal.host-read.parts": {
          const key = o.nativeConfigKey;
          if (!key || !r.params || typeof r.params !== "object" || (r.params as { key?: unknown }).key !== key || getCtx().env.PACER_WORK_GRANT) {
            throw new CoreError("unknown_op", "unknown operation");
          }
          const alias = (r.params as { alias?: unknown }).alias;
          const { hostReadParts, hostReadDetailParts } = await import("./host-read-bridge");
          if (typeof alias === "string" && alias) {
            result = await hostReadDetailParts(getCtx(), alias);
          } else {
            result = hostReadParts(getCtx());
          }
          break;
        }
        case "_internal.snapshot-probe.parts": {
          const key = o.nativeConfigKey;
          if (!key || !r.params || typeof r.params !== "object" || (r.params as { key?: unknown }).key !== key || getCtx().env.PACER_WORK_GRANT) {
            throw new CoreError("unknown_op", "unknown operation");
          }
          const { key: _key, ...params } = r.params as Record<string, unknown>;
          const { snapshotProbeParts, parseSnapshotProbeOpts } = await import("./snapshot-probe-bridge");
          result = await snapshotProbeParts(getCtx(), parseSnapshotProbeOpts(params));
          break;
        }
        case "_internal.msg.effects": {
          const key = o.nativeConfigKey;
          if (!key || !r.params || typeof r.params !== "object" || (r.params as { key?: unknown }).key !== key || getCtx().env.PACER_WORK_GRANT) {
            throw new CoreError("unknown_op", "unknown operation");
          }
          const { msgEffectsBridge } = await import("./msg-bridge");
          result = await msgEffectsBridge(getCtx(), (r.params as { request?: unknown }).request, o.opDeps?.spawnRunner);
          break;
        }
        case "_internal.host.effects": {
          const key = o.nativeConfigKey;
          if (!key || !r.params || typeof r.params !== "object" || (r.params as { key?: unknown }).key !== key || getCtx().env.PACER_WORK_GRANT) {
            throw new CoreError("unknown_op", "unknown operation");
          }
          const { hostEffectsBridge } = await import("./host-effects-bridge");
          result = await hostEffectsBridge(getCtx(), (r.params as { request?: unknown }).request, o.opDeps);
          break;
        }
        case "_internal.assistant.turn": {
          const key = o.nativeConfigKey;
          if (!key || !r.params || typeof r.params !== "object" || (r.params as { key?: unknown }).key !== key || getCtx().env.PACER_WORK_GRANT) {
            throw new CoreError("unknown_op", "unknown operation");
          }
          const { assistantTurnBridge, ASSISTANT_TURN_MAX } = await import("./assistant-turn-bridge");
          if (Buffer.byteLength(line) > ASSISTANT_TURN_MAX) throw new CoreError("too_large", "request exceeds 256 KiB");
          result = await assistantTurnBridge(getCtx(), (r.params as { request?: unknown }).request);
          break;
        }
        case "_internal.setup.effects": {
          const key = o.nativeConfigKey;
          if (!key || !r.params || typeof r.params !== "object" || (r.params as { key?: unknown }).key !== key || getCtx().env.PACER_WORK_GRANT) {
            throw new CoreError("unknown_op", "unknown operation");
          }
          const { setupEffectsBridge } = await import("./setup-bridge");
          result = await setupEffectsBridge(getCtx(), (r.params as { request?: unknown }).request, o.opDeps);
          break;
        }
        case "_internal.setup.check": {
          const key = o.nativeConfigKey;
          if (!key || !r.params || typeof r.params !== "object" || (r.params as { key?: unknown }).key !== key || getCtx().env.PACER_WORK_GRANT) {
            throw new CoreError("unknown_op", "unknown operation");
          }
          const snapshotProbe = (r.params as { snapshotProbe?: unknown }).snapshotProbe;
          const { setupCheckBridge } = await import("./setup-check-bridge");
          result = await setupCheckBridge(getCtx(), typeof snapshotProbe === "boolean" ? snapshotProbe : undefined);
          break;
        }
        case "_internal.plugins": {
          // The front door's plugin channel: the HTTP door's `/_internal/plugins`, sealed by the sync key.
          const key = o.nativeConfigKey;
          if (!key || !r.params || typeof r.params !== "object" || (r.params as { key?: unknown }).key !== key || getCtx().env.PACER_WORK_GRANT || protocol !== 3) {
            throw new CoreError("unknown_op", "unknown operation");
          }
          const { pluginNativeRequest } = await import("../serve/plugin-native");
          result = await pluginNativeRequest(getCtx(), (r.params as { request?: unknown }).request, { stdio: true });
          break;
        }
        case "_internal.setup.doctor": {
          const key = o.nativeConfigKey;
          if (!key || !r.params || typeof r.params !== "object" || (r.params as { key?: unknown }).key !== key || getCtx().env.PACER_WORK_GRANT) {
            throw new CoreError("unknown_op", "unknown operation");
          }
          const { setupDoctorBridge } = await import("./setup-doctor-bridge");
          result = await setupDoctorBridge(getCtx(), r.params);
          break;
        }
        case "_internal.desktop.update": {
          const key = o.nativeConfigKey;
          if (!key || !r.params || typeof r.params !== "object" || (r.params as { key?: unknown }).key !== key || getCtx().env.PACER_WORK_GRANT) {
            throw new CoreError("unknown_op", "unknown operation");
          }
          const { updateBridge } = await import("./desktop-update-bridge");
          result = await updateBridge(getCtx(), r.params);
          break;
        }
        case "hello": {
          const params=r.params??{};
          if(!params||typeof params!=="object"||Array.isArray(params))throw new CoreError("invalid_input","hello params must be an object");
          const version=(params as Record<string,unknown>).protocol;
          if(version===2)throw new CoreError("invalid_input",REMOVED_PROTOCOL_2);
          if(version!==3)throw new CoreError("invalid_input",NEEDS_PROTOCOL_3);
          protocol=3;
          result = helloBody();
          break;
        }
        case "snapshot": {
          if (protocol !== 3) throw new CoreError("invalid_input", NEEDS_HELLO);
          if (getCtx().env.PACER_WORK_GRANT) throw new CoreError("not_allowed", "Work grants cannot read a global snapshot");
          result = await liveSnapshot(getCtx()); break;
        }
        case "subscribe": {
          if (protocol !== 3) throw new CoreError("invalid_input", NEEDS_HELLO);
          if (getCtx().env.PACER_WORK_GRANT) throw new CoreError("not_allowed", "Work grants cannot subscribe to global events");
          const params = r.params ?? {};
          if (typeof params !== "object" || Array.isArray(params)) throw new CoreError("invalid_input", "subscribe params must be an object");
          const since = (params as Record<string, unknown>).since ?? 0;
          if (typeof since !== "number" || !Number.isSafeInteger(since) || since < 0) throw new CoreError("invalid_input", "since must be a non-negative integer");
          clearInterval(timer);
          last = since;
          result = { subscribed: true, last: eventsSince(getCtx(), last).last };
          timer = setInterval(poll, o.pollMs ?? 500);
          break;
        }
        default: {
          if (protocol !== 3) throw new CoreError("invalid_input", NEEDS_HELLO);
          if (getCtx().env.PACER_WORK_GRANT) {
            const client = await connectClient(getCtx(), { protocol: 3 });
            try { result = await client.call(r.method, r.params ?? {}); } finally { client.close(); }
          } else result = await callOp(getCtx(), r.method, r.params ?? {}, o.opDeps);
        }
      }
      if (hasId) send({ jsonrpc: "2.0", id: r.id, result });
    } catch (e) {
      if (hasId) send({ jsonrpc: "2.0", id: r.id, error: rpcError(e) });
    }
  };
  try {
    for await (const line of input) {
      const task = handle(line);
      pending.add(task);
      void task.finally(() => pending.delete(task));
    }
  } finally {
    clearInterval(timer);
    await Promise.all(pending);
  }
}
