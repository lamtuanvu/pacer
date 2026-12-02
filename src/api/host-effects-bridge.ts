import * as core from "../core";
import { CoreError } from "../core/errors";
import type { Ctx } from "../types";
import type { OpDeps } from "./ops";

/** Whole operations still owned by Core, plus the two narrow effects composed by the Rust front door. */
const KINDS: readonly string[] = [
  "host.check", "host.clean", "host.repo.setup", "host.terminal",
  "host.clean.effect", "host.terminal.effect",
];

/** Native host.check, host.clean, host.repo.setup and host.terminal: Core runs the reference operation of the same name,
 * so its parameter validation, job, SSH effects through the bundled host-runner and remote-caller plugins, host-check and
 * usage-cache writes, errors and reply are those of a forwarded request. The request carries only that operation's
 * params; the remote scripts, argv and one-use grants are derived by Core exactly as for the forwarded call. Callers set
 * no deadline: a forwarded request has none, and setup's local checkout probes and the SSH steps can outlast one. */
export async function hostEffectsBridge(ctx: Ctx, request: unknown, deps: OpDeps = {}): Promise<unknown> {
  const r = request && typeof request === "object" && !Array.isArray(request) ? request as Record<string, unknown> : {};
  if (typeof r.kind !== "string" || !KINDS.includes(r.kind) || Object.keys(r).some(key => key !== "kind" && key !== "params")) {
    throw new CoreError("invalid_input", "host effect required");
  }
  const params = (r.params && typeof r.params === "object" && !Array.isArray(r.params) ? r.params : {}) as Record<string, unknown>;
  if (r.kind === "host.clean.effect") {
    // Rust owns the job and the reply; Core only runs the SSH cleanup, returning {removed, kept}.
    return core.hosts.clean(ctx, String(params.alias ?? ""));
  }
  if (r.kind === "host.terminal.effect") {
    // Rust owns validation and terminal_ssh's argv/title; Core only opens the window. An app
    // cookie caller (the B8-0 rule, now applied in the front door) gets the built-in terminal.
    const { openInTerminal } = await import("../terminal/open");
    const opener = deps.openTerminal ?? deps.openInTerminal ?? openInTerminal;
    return opener(ctx, {
      argv: Array.isArray(params.argv) ? params.argv.map(String) : [],
      title: String(params.title ?? ""),
      ...(params.target ? {target: params.target as "builtin"} : {}),
    });
  }
  const { callOp } = await import("./ops");
  return callOp(ctx, r.kind, r.params ?? {}, deps);
}
