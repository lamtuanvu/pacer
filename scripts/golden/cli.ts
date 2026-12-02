/**
 * Golden recorder for the native CLI (`cargo xtask golden cli [--check]`).
 *
 * Each case runs the TypeScript CLI on a copied home and, when it needs a
 * service, against a fake v3 service that answers operations from the same
 * seeded home. The recorded fixture is replayed by `crates/pacer/tests/cli_golden.rs`.
 */
import { spawn } from "node:child_process";
import {
  cpSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createServer, type IncomingMessage, type Server } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { callOp } from "../../src/api/ops";
import { helloBody } from "../../src/api/protocol";
import { makeCtx } from "../../src/ctx";
import { cases as foundation } from "./cli/cases/foundation";
import { cases as dashboard } from "./cli/cases/dashboard";

export type GoldenError = { code: string; message: string; hint?: string };
export type GoldenReply = {
  op: string;
  params: unknown;
  result?: unknown;
  error?: GoldenError;
  status?: number;
  /** A fixed GET route (e.g. `/v3/snapshot`) answered from `result`. */
  path?: string;
};
export type CliCase = {
  name: string;
  argv: string[];
  env?: Record<string, string>;
  stdin?: string;
  home: string;
  service: "fake" | "none";
  ops?: [string, unknown][];
  replies?: GoldenReply[];
  normalize?: [string, string][];
};
type Expect = { code: number; stdout: string; stderr: string };
type Recorded = CliCase & { replies: GoldenReply[]; expect: Expect };

const root = resolve(import.meta.dir, "..", "..");
const cli = join(root, "src", "cli.ts");
const homeDir = join(root, "crates", "cli", "tests", "golden", "homes");
const outPath = (area: string) =>
  join(root, "crates", "cli", "tests", "golden", "cli", `${area}.json`);
const check = process.argv.includes("--check");
const areas: [string, CliCase[]][] = [
  ["foundation", foundation],
  ["dashboard", dashboard],
];

const envFor = (home: string, user: string, extra: Record<string, string>) => {
  const env: Record<string, string> = { ...process.env } as Record<string, string>;
  for (const name of [
    "NO_COLOR",
    "PACER_WORK_GRANT",
    "PACER_RUN_GRANT",
    "PACER_ASSISTANT_GRANT",
    "PACER_API",
    "PACER_PORT",
    "PACER_ROLE",
    "PACER_TASK_ID",
    "PACER_ENFORCEMENT_TOKEN",
    "PACER_ENFORCEMENT_MODE",
    "PACER_PLANNER_SESSION",
    "CLAUDECODE",
    "CODEX_THREAD_ID",
    "CODEX_SANDBOX",
  ]) {
    delete env[name];
  }
  Object.assign(env, {
    HOME: user,
    PACER_HOME: home,
    TZ: "Asia/Ho_Chi_Minh",
    PACER_NO_SELF_REPAIR: "1",
    PACER_CORE_ARGV: JSON.stringify([process.execPath, cli]),
    ...extra,
  });
  return env;
};

const bodyOf = async (request: IncomingMessage) => {
  let text = "";
  for await (const chunk of request) text += chunk.toString();
  return text;
};

function runCli(argv: string[], env: Record<string, string>, input: string, cwd: string): Promise<Expect> {
  return new Promise((done, fail) => {
    const child = spawn(process.execPath, [cli, ...argv], { cwd, env });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (chunk) => (stdout += chunk.toString()));
    child.stderr.on("data", (chunk) => (stderr += chunk.toString()));
    child.on("error", fail);
    child.on("close", (code) => done({ code: code ?? 1, stdout, stderr }));
    child.stdin.on("error", () => undefined);
    child.stdin.end(input);
  });
}

async function record(item: CliCase): Promise<Recorded> {
  const sandbox = mkdtempSync(join(tmpdir(), "pacer-golden-cli-"));
  const homeA = join(sandbox, "ts-home");
  const homeB = join(sandbox, "op-home");
  const userA = join(sandbox, "ts-user");
  const userB = join(sandbox, "op-user");
  try {
    cpSync(join(homeDir, item.home), homeA, { recursive: true });
    cpSync(join(homeDir, item.home), homeB, { recursive: true });
    mkdirSync(userA, { recursive: true });
    mkdirSync(userB, { recursive: true });
    const ctx = makeCtx({
      home: userB,
      pacerHome: homeB,
      env: envFor(homeB, userB, {}),
      now: 1_800_000_000,
    });
    const declared: GoldenReply[] = [];
    for (const [op, params] of item.ops ?? []) {
      try {
        declared.push({ op, params, result: await callOp(ctx, op, params) });
      } catch (error) {
        const e = error as { code?: string; message: string; hint?: string };
        declared.push({
          op,
          params,
          error: { code: e.code ?? "internal", message: e.message, ...(e.hint ? { hint: e.hint } : {}) },
          status: 500,
        });
      }
    }
    declared.push(...(item.replies ?? []));

    let server: Server | undefined;
    let port: number | undefined;
    const received: GoldenReply[] = [];
    if (item.service === "fake") {
      let next = 0;
      const fixed = (item.replies ?? []).filter(reply => reply.path);
      server = createServer(async (request, response) => {
        const url = request.url ?? "";
        const exact = fixed.find(reply => reply.path === url);
        if (request.method === "GET" && exact) {
          response.writeHead(200, { "content-type": "application/json" });
          response.end(JSON.stringify(exact.result ?? {}));
          return;
        }
        if (request.method === "GET" && url === "/health") {
          response.writeHead(200, { "x-pacer": "1", "content-type": "application/json" });
          response.end('{"ok":true}');
          return;
        }
        if (request.method === "GET" && url === "/v3/hello") {
          response.writeHead(200, { "content-type": "application/json" });
          response.end(JSON.stringify(helloBody()));
          return;
        }
        if (request.method === "POST" && url === "/v3/session/exchange") {
          response.writeHead(404, { "content-type": "application/json" });
          response.end("{}");
          return;
        }
        if (request.method === "POST" && url.startsWith("/v3/ops/")) {
          const op = decodeURIComponent(url.slice("/v3/ops/".length));
          const text = await bodyOf(request);
          const body = JSON.parse(text) as Record<string, unknown>;
          // TypeScript's dashboard client posts params directly; Rust wraps them.
          const params = Object.prototype.hasOwnProperty.call(body, "params")
            ? (body.params ?? {})
            : body;
          // Fixed GET routes are answered above and never consume an op reply.
          const opReplies = declared.filter(declaredReply => !declaredReply.path);
          let reply = opReplies[next++];
          if (!reply) {
            try {
              reply = { op, params, result: await callOp(ctx, op, params) };
            } catch (error) {
              const e = error as { code?: string; message: string; hint?: string };
              reply = {
                op,
                params,
                error: {
                  code: e.code ?? "internal",
                  message: e.message,
                  ...(e.hint ? { hint: e.hint } : {}),
                },
                status: 500,
              };
            }
          }
          const { path: _fixedPath, ...opReply } = reply;
          received.push({ ...opReply, op, params });
          if (reply.error) {
            response.writeHead(reply.status ?? 500, { "content-type": "application/json" });
            response.end(JSON.stringify({ error: reply.error }));
          } else {
            response.writeHead(200, { "content-type": "application/json" });
            response.end(JSON.stringify({ result: reply.result ?? {} }));
          }
          return;
        }
        response.writeHead(404, { "content-type": "application/json" });
        response.end("{}");
      });
      await new Promise<void>((done) => server!.listen(0, "127.0.0.1", done));
      const address = server.address();
      if (!address || typeof address === "string") throw Error("fake service has no port");
      port = address.port;
    }

    const env = envFor(
      homeA,
      userA,
      { ...(item.env ?? {}), ...(port ? { PACER_PORT: String(port) } : {}) },
    );
    const child = await runCli(item.argv, env, item.stdin ?? "", userA);
    if (server) await new Promise<void>((done) => server!.close(() => done()));
    const normalize = (text: string) =>
      (item.normalize ?? []).reduce(
        (value, [pattern, replacement]) => value.replace(new RegExp(pattern, "g"), replacement),
        text,
      );
    const expect: Expect = {
      code: child.code,
      stdout: normalize(child.stdout),
      stderr: normalize(child.stderr),
    };
    // Fixed GET routes must survive even when the command also made op calls.
    const fixedReplies = (item.replies ?? []).filter(reply => reply.path);
    const replies = fixedReplies.length
      ? [...fixedReplies, ...received]
      : received.length
        ? received
        : declared;
    return { ...item, replies, expect };
  } finally {
    rmSync(sandbox, { recursive: true, force: true });
  }
}

async function main() {
  for (const [area, cases] of areas) {
    const built: Recorded[] = [];
    for (const item of cases) built.push(await record(item));
    const text = `${JSON.stringify({ schema: 1, cases: built }, null, 2)}\n`;
    const path = outPath(area);
    if (check) {
      const committed = readFileSync(path, "utf8");
      if (committed !== text) {
        console.error(`stale golden: ${path}`);
        process.exit(1);
      }
      console.log(`CLI ${area} goldens are current (${built.length} cases).`);
      continue;
    }
    mkdirSync(join(path, ".."), { recursive: true });
    writeFileSync(path, text);
    console.log(`Recorded ${built.length} CLI ${area} goldens to ${path}`);
  }
}

await main();
