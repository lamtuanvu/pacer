/**
 * Call pacer operations in-process through the Rust binary, with no service and no TypeScript core.
 *
 * `pacer api --stdio` answers JSON-RPC 2.0 on stdin/stdout (docs/cli.md); with `PACER_CORE=off` every
 * operation is answered by the Rust build itself, and one the build does not serve yet fails as an error
 * rather than falling back to a TypeScript core. The child runs against a caller-owned temporary home:
 * `HOME` and `PACER_HOME` are both that home, and a home that is the real install is refused first.
 * Requests are sent one at a time because the transport runs concurrent requests concurrently.
 */
import { transitionalCoreArgv } from "./ts-core";
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { assertNotRealInstall } from "./real-install-guard";

export interface OpClientOptions {
  /** The Rust `pacer` executable (never the desktop executable, never the installed one). */
  binary: string;
  /** The temporary home: used as both HOME and PACER_HOME. */
  home: string;
  cwd?: string;
  /** Extra environment for the child, applied last. `undefined` removes a variable. */
  env?: Record<string, string | undefined>;
}

/** An operation error as the transport reports it: `code` is the stable pacer code (`invalid_input`, ...). */
export class OpError extends Error {
  constructor(readonly code: string, message: string, readonly hint?: string) { super(message); }
}

/** Agent CLIs an integration op might shell out to; stubs for these shadow any real one on PATH. */
export const AGENT_CLI_NAMES = ["claude", "codex", "cursor", "cursor-agent", "opencode"] as const;

/** Recording stubs for the agent CLIs: each logs its argv and exits 97. Returned dir goes first on PATH. */
export function agentCliStubs(): { dir: string; spawned(): string[]; remove(): void } {
  const dir = mkdtempSync(join(tmpdir(), "pacer-agent-stubs-"));
  const log = join(dir, "spawned.log");
  for (const name of AGENT_CLI_NAMES) {
    const path = join(dir, name);
    writeFileSync(path, `#!/bin/sh\nprintf '%s\\n' "${name} $*" >> '${log}'\nexit 97\n`, { mode: 0o700 });
    chmodSync(path, 0o700);
  }
  return {
    dir,
    spawned: () => existsSync(log) ? readFileSync(log, "utf8").split("\n").filter(Boolean) : [],
    remove: () => rmSync(dir, { recursive: true, force: true }),
  };
}

export interface OpClient {
  /** Agent CLI invocations recorded so far (a real agent CLI can never start: stubs come first on PATH). */
  spawnedAgents(): string[];
  call(op: string, params?: unknown): Promise<unknown>;
  close(): Promise<void>;
}

/** The Rust front door built in this checkout: `$CARGO_TARGET_DIR/debug/pacer`, or `<checkout>/target/debug/pacer`. */
export function frontDoorBinary(checkout: string, env: NodeJS.ProcessEnv = process.env): string {
  return join(env.CARGO_TARGET_DIR ?? join(checkout, "target"), "debug/pacer");
}

/** The minimal sandbox environment for an op child: the PATH, plus the temporary home for every home-relative setting. */
export function sandboxOpEnv(home: string, extra: Record<string, string | undefined> = {}): Record<string, string> {
  const env: Record<string, string | undefined> = {
    PATH: process.env.PATH,
    HOME: home, PACER_HOME: home,
    CODEX_HOME: join(home, ".codex"), CLAUDE_CONFIG_DIR: join(home, ".claude"),
    XDG_CONFIG_HOME: join(home, ".config"), XDG_DATA_HOME: join(home, ".local/share"),
    PACER_CORE: "off", PACER_NO_SELF_REPAIR: "1", PACER_NO_UPDATE_CHECK: "1", PACER_BACKEND: "direct",
    ...extra,
  };
  return Object.fromEntries(Object.entries(env).filter((entry): entry is [string, string] => entry[1] !== undefined));
}

export async function openOps(options: OpClientOptions): Promise<OpClient> {
  const home = resolve(options.home);
  assertNotRealInstall(home, "run pacer operations against it");
  // No op may start a real agent CLI (claude, codex, cursor, opencode): recording stubs shadow them on PATH.
  const stubs = agentCliStubs();
  const base = sandboxOpEnv(home, options.env);
  const env = { ...base, PATH: `${stubs.dir}:${base.PATH ?? "/usr/bin:/bin"}` };
  const child = Bun.spawn([options.binary, "api", "--stdio"], {
    cwd: options.cwd ?? home, env, stdin: "pipe", stdout: "pipe", stderr: "pipe", timeout: 120_000,
  });
  const stderr = new Response(child.stderr).text();
  const reader = child.stdout.getReader();
  const decoder = new TextDecoder();
  let buffer = "", nextId = 1;
  const request = async (method: string, params: unknown): Promise<unknown> => {
    const id = nextId++;
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    await child.stdin.flush();
    for (;;) {
      const at = buffer.indexOf("\n");
      if (at >= 0) {
        const line = buffer.slice(0, at);
        buffer = buffer.slice(at + 1);
        if (!line.trim()) continue;
        const reply = JSON.parse(line) as { id?: number; result?: unknown; error?: { message?: string; data?: { code?: string; hint?: string } } };
        if (reply.id !== id) continue; // an event notification or a late reply
        if (reply.error) throw new OpError(reply.error.data?.code ?? "internal", reply.error.message ?? "operation failed", reply.error.data?.hint);
        return reply.result;
      }
      const next = await reader.read();
      if (next.done) throw new Error(`pacer api --stdio ended before replying to ${method}: ${(await stderr).trim()}`);
      buffer += decoder.decode(next.value, { stream: true });
    }
  };
  try { await request("hello", { protocol: 3 }); } catch (error) { try { child.kill(); } catch { /* gone */ } stubs.remove(); throw error; }
  return {
    spawnedAgents: () => stubs.spawned(),
    call: (op, params = {}) => request(op, params),
    async close() {
      try { child.stdin.end(); } catch { /* already closed */ }
      await Promise.race([child.exited, Bun.sleep(5000).then(() => child.kill())]);
      const spawned = stubs.spawned();
      stubs.remove();
      // The ops under test must not run an agent CLI; a recorded start is a failure, not evidence.
      if (spawned.length) throw new Error(`an operation tried to start agent CLIs: ${spawned.join("; ")}`);
    },
  };
}

/** One operation in a fresh child. Use `openOps` for several calls that share state. */
export async function callOp(options: OpClientOptions, op: string, params: unknown = {}): Promise<unknown> {
  const client = await openOps(options);
  try { return await client.call(op, params); } finally { await client.close(); }
}

/**
 * Environment for an op the Rust build still hands to the TypeScript core (the agent integration ops:
 * their file plan lives in the TypeScript plugin host, `crates/install/src/agent_ops.rs`). It starts the core
 * from this checkout instead of `pacer-core` beside the binary, as the live sandbox does. Delete this with
 * the TypeScript core.
 */
export function transitionalCoreEnv(checkout: string): Record<string, string | undefined> {
  return { PACER_CORE: undefined, PACER_CORE_ARGV: JSON.stringify(transitionalCoreArgv(checkout, "This operation")) };
}
