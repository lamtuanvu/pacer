// Captures the exit codes of the TypeScript CLI for the verbs the Rust CLI framework ports.
// Run from the repository root: bun test/fixtures/cli-exit/capture.ts > test/fixtures/cli-exit/exit-codes.json
// A stub service answers every request with one scripted outcome; the CLI runs against a temporary home.
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const CODES = ["not_found", "unknown_op", "unknown_task", "invalid_input", "unknown_executor", "conflict", "not_allowed", "too_large",
  "internal", "unavailable", "rate_limited", "plugin_timeout", "plugin_unavailable", "plugin_refused", "capability_denied", "unknown_plugin"];
const STATUS: Record<string, number> = { invalid_input: 400, not_allowed: 403, unknown_op: 404, unknown_task: 404, unknown_executor: 404, not_found: 404, unknown_plugin: 404, capability_denied: 403, conflict: 409, too_large: 413, plugin_refused: 422, rate_limited: 429, internal: 500, unavailable: 503, plugin_unavailable: 503, plugin_timeout: 504 };

let outcome = "ok";
const server = Bun.serve({
  hostname: "127.0.0.1", port: 0,
  fetch(req) {
    const url = new URL(req.url);
    if (url.pathname === "/health") return new Response("ok", { headers: { "x-pacer": "1" } });
    if (url.pathname === "/v3/hello") return Response.json({ protocol: "3.0.0", pacer: "0", ops: ["task.list", "api.list", "api.describe"], events: [] });
    if (outcome === "plain_401") return new Response("unauthorized", { status: 401 });
    if (outcome === "plain_500") return new Response("boom", { status: 500 });
    if (outcome.startsWith("error:")) {
      const code = outcome.slice(6);
      return Response.json({ error: { code, message: `scripted ${code}`, hint: "scripted hint" } }, { status: STATUS[code] ?? 500 });
    }
    const op = decodeURIComponent(url.pathname.replace("/v3/ops/", ""));
    if (op === "api.list") return Response.json({ result: { ops: [{ name: "task.list", description: "d" }] } });
    return Response.json({ result: { op, ok: true } });
  },
  error() { return new Response(null, { status: 500 }); },
});

const root = mkdtempSync(join(tmpdir(), "pacer-cli-exit-"));
const home = join(root, "home"), pacerHome = join(root, "pacer-home");
mkdirSync(home); mkdirSync(pacerHome, { mode: 0o700 });
writeFileSync(join(pacerHome, "token"), "fixture-token\n", { mode: 0o600 });

async function run(args: string[], port: number, extra: Record<string, string> = {}): Promise<number> {
  const env: Record<string, string> = { PATH: process.env.PATH ?? "", HOME: home, PACER_HOME: pacerHome, PACER_PORT: String(port), ...extra };
  const proc = Bun.spawn(["bun", "src/cli.ts", ...args], { env, stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  await proc.exited;
  return proc.exitCode ?? -1;
}

const verbs: Record<string, string[]> = {
  "api call": ["api", "call", "task.list", "--json"],
  "api describe": ["api", "describe", "task.list", "--json"],
  "api list": ["api", "list", "--json"],
};
const result: Record<string, Record<string, number>> = {};
for (const [name, args] of Object.entries(verbs)) {
  const rows: Record<string, number> = {};
  const outcomes = ["ok", ...CODES.map(c => `error:${c}`), "plain_401", "plain_500"];
  for (const o of outcomes) { outcome = o; rows[o] = await run(args, server.port); }
  // Nothing listens on the selected port: no fallback to the local core.
  const dead = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response("") });
  const deadPort = dead.port; dead.stop(true);
  rows["no_service"] = await run(args, deadPort);
  result[name] = rows;
}
const usage: Record<string, number> = {};
const usageCases: Record<string, string[]> = {
  "api": ["api"], "api call without op": ["api", "call"], "api call bad flag": ["api", "call", "task.list", "--nope"],
  "api call bad op name": ["api", "call", "Bad Op"], "api call bad json": ["api", "call", "task.list", "--params", "{"],
  "api call params not object": ["api", "call", "task.list", "--params", "[]"], "api call both sources": ["api", "call", "task.list", "--params", "{}", "--params-file", "x"],
  "api call params file missing": ["api", "call", "task.list", "--params-file", "/nonexistent/params.json"],
  "pause without argument": ["pause"], "resume with argument": ["resume", "x"],
  "unknown command": ["nosuchverb"], "help": ["help"], "--help": ["--help"], "-h": ["-h"],
};
outcome = "ok";
for (const [name, args] of Object.entries(usageCases)) usage[name] = await run(args, server.port);
result["usage"] = usage;
// Role refusals: no network call is made.
const roles: Record<string, number> = {};
roles["executor without grant: api call"] = await run(["api", "call", "task.list"], server.port, { PACER_ROLE: "executor" });
roles["executor without grant: tasks"] = await run(["tasks"], server.port, { PACER_ROLE: "executor" });
roles["orchestrator without grant: api call"] = await run(["api", "call", "task.list"], server.port, { PACER_ROLE: "orchestrator" });
roles["orchestrator: delegate"] = await run(["delegate"], server.port, { PACER_ROLE: "orchestrator" });
roles["work grant: status"] = await run(["status"], server.port, { PACER_WORK_GRANT: "pwg_x" });
roles["work grant: tasks"] = await run(["tasks"], server.port, { PACER_WORK_GRANT: "pwg_x" });
roles["assistant grant: tasks"] = await run(["tasks"], server.port, { PACER_ASSISTANT_GRANT: "pag_x" });
result["roles"] = roles;
server.stop(true);
rmSync(root, { recursive: true, force: true });
console.log(JSON.stringify(result, null, 2));
