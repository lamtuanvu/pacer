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
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createServer, type IncomingMessage, type Server } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { callOp } from "../../src/api/ops";
import { helloBody } from "../../src/api/protocol";
import { makeCtx } from "../../src/ctx";
import { cases as foundation } from "./cli/cases/foundation";
import { cases as tasks } from "./cli/cases/tasks";
import { cases as route } from "./cli/cases/route";
import { cases as adminReads } from "./cli/cases/admin-reads";
import { cases as dispatch } from "./cli/cases/dispatch";
import { cases as clients } from "./cli/cases/clients";
import { cases as hooks } from "./cli/cases/hooks";
import { cases as msg } from "./cli/cases/msg";
import { cases as attach } from "./cli/cases/attach";
import { outPath as sessionIoPath, record as recordSessionIo } from "./cli/session-io";

export type GoldenError = { code: string; message: string; hint?: string; reason?: string };
export type GoldenReply = {
  op: string;
  params: unknown;
  result?: unknown;
  error?: GoldenError;
  status?: number;
  auth?: string;
};
/** A raw HTTP response replayed alongside the op replies (e.g. /v3/attachments). */
export type GoldenRoute = {
  method: "GET" | "POST" | "DELETE";
  path: string;
  status?: number;
  headers?: Record<string, string>;
  body?: string;
  auth?: string;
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
  routes?: GoldenRoute[];
  /** Run from the copied PACER_HOME instead of HOME (for relative file paths). */
  cwd?: "home" | "user";
  /** Extra files written into the copied home, after the base home is copied. */
  seedFiles?: Record<string, string>;
  /** Relative PACER_HOME paths captured after the run, recorded as file triples. */
  files?: string[];
  /** Regex replacements applied to recorded op params, as well as to output. */
  normalizeParams?: [string, string][];
  normalize?: [string, string][];
};
type Expect = { code: number; stdout: string; stderr: string };
type Recorded = CliCase & { replies: GoldenReply[]; expect: Expect };

const root = resolve(import.meta.dir, "..", "..");
const cli = join(root, "src", "cli.ts");
const homeDir = join(root, "crates", "cli", "tests", "golden", "homes");
const outDir = join(root, "crates", "cli", "tests", "golden", "cli");
const check = process.argv.includes("--check");
/** One committed file per replay area, so a slice can be replayed independently. */
const areas: { name: string; cases: CliCase[] }[] = [
  { name: "foundation", cases: foundation },
  { name: "tasks", cases: tasks },
  { name: "route", cases: route },
  { name: "admin_reads", cases: adminReads },
  { name: "dispatch", cases: dispatch },
  { name: "clients", cases: clients },
  { name: "hooks", cases: hooks },
  { name: "msg", cases: msg },
  { name: "attach-replay", cases: attach },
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
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      fail(new Error(`golden CLI timed out: ${argv.join(" ")}`));
    }, 30_000);
    child.stdout.on("data", (chunk) => (stdout += chunk.toString()));
    child.stderr.on("data", (chunk) => (stderr += chunk.toString()));
    child.on("error", (error) => {
      clearTimeout(timer);
      fail(error);
    });
    child.on("close", (code) => {
      clearTimeout(timer);
      done({ code: code ?? 1, stdout, stderr });
    });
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
    const expandHomeFiles = (root: string) => {
      const walk = (dir: string) => {
        for (const entry of readdirSync(dir, { withFileTypes: true })) {
          const target = join(dir, entry.name);
          if (entry.isDirectory()) walk(target);
          else {
            const text = readFileSync(target, "utf8");
            if (text.includes("{{PACER_HOME}}")) {
              writeFileSync(target, text.replaceAll("{{PACER_HOME}}", root));
            }
          }
        }
      };
      walk(root);
    };
    expandHomeFiles(homeA);
    expandHomeFiles(homeB);
    const writeSeed = (root: string) => {
      for (const [rel, content] of Object.entries(item.seedFiles ?? {})) {
        const target = join(root, rel);
        mkdirSync(dirname(target), { recursive: true });
        writeFileSync(target, content.replaceAll("{{PACER_HOME}}", root));
      }
    };
    writeSeed(homeA);
    writeSeed(homeB);
    mkdirSync(userA, { recursive: true });
    mkdirSync(userB, { recursive: true });
    const resolveEnv = (home: string, user: string, extra: Record<string, string>) => {
      const env = envFor(home, user, extra);
      for (const [name, value] of Object.entries(env)) {
        if (value.includes("{{PACER_HOME}}")) {
          env[name] = value.replaceAll("{{PACER_HOME}}", home);
        }
      }
      return env;
    };
    const ctx = makeCtx({
      home: userB,
      pacerHome: homeB,
      // Ops must see the same case env as the CLI (e.g. CLAUDECODE for msg identity).
      env: resolveEnv(homeB, userB, item.env ?? {}),
      now: 1_800_000_000,
    });
    const declared: GoldenReply[] = [];
    const asError = (error: unknown): GoldenError => {
      const e = error as {
        code?: string;
        message: string;
        hint?: string;
        data?: { reason?: unknown };
      };
      const reason = typeof e.data?.reason === "string" ? e.data.reason : undefined;
      return {
        code: e.code ?? "internal",
        message: e.message,
        ...(e.hint ? { hint: e.hint } : {}),
        ...(reason ? { reason } : {}),
      };
    };
    for (const [op, params] of item.ops ?? []) {
      try {
        declared.push({ op, params, result: await callOp(ctx, op, params) });
      } catch (error) {
        declared.push({
          op,
          params,
          error: asError(error),
          status: 500,
        });
      }
    }
    declared.push(...(item.replies ?? []));

    let server: Server | undefined;
    let port: number | undefined;
    const received: GoldenReply[] = [];
    const receivedRoutes: GoldenRoute[] = [];
    const declaredRoutes = item.routes ?? [];
    if (item.service === "fake") {
      let next = 0;
      let routeNext = 0;
      server = createServer(async (request, response) => {
        const url = request.url ?? "";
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
          let reply = declared[next++];
          if (!reply) {
            try {
              reply = { op, params, result: await callOp(ctx, op, params) };
            } catch (error) {
              reply = {
                op,
                params,
                error: asError(error),
                status: 500,
              };
            }
          }
          const recorded: GoldenReply = { ...reply, op, params };
          // Only grant cases pin the bearer in the golden; that is the security assertion.
          if (item.env?.PACER_WORK_GRANT) {
            recorded.auth = request.headers.authorization;
          }
          received.push(recorded);
          if (reply.error) {
            response.writeHead(reply.status ?? 500, { "content-type": "application/json" });
            response.end(JSON.stringify({ error: reply.error }));
          } else {
            response.writeHead(200, { "content-type": "application/json" });
            response.end(JSON.stringify({ result: reply.result ?? {} }));
          }
          return;
        }
        const target = new URL(url, "http://localhost");
        if (
          ["GET", "POST", "DELETE"].includes(request.method ?? "") &&
          (target.pathname === "/v3/attachments" || target.pathname.startsWith("/v3/attachments/"))
        ) {
          const route = declaredRoutes[routeNext++];
          const auth = request.headers.authorization;
          const routeRecord: GoldenRoute = {
            method: (request.method ?? "GET") as GoldenRoute["method"],
            path: target.pathname,
            ...(route?.status !== undefined ? { status: route.status } : {}),
            ...(route?.headers ? { headers: route.headers } : {}),
            ...(route?.body !== undefined ? { body: route.body } : {}),
            ...(auth && item.env?.PACER_WORK_GRANT ? { auth } : {}),
          };
          receivedRoutes.push(routeRecord);
          if (request.method === "POST") await bodyOf(request);
          if (!route) {
            response.writeHead(404, { "content-type": "application/json" });
            response.end('{"error":{"code":"internal","message":"no replay route"}}');
            return;
          }
          const headers = { "content-type": "application/json", ...(route.headers ?? {}) };
          response.writeHead(route.status ?? 200, headers);
          response.end(route.body ?? "{}");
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

    const env = resolveEnv(homeA, userA, {
      ...(item.env ?? {}),
      ...(port ? { PACER_PORT: String(port) } : {}),
    });
    const cwd = item.cwd === "home" ? homeA : userA;
    const argv = item.argv.map((arg) => arg.replaceAll("{{PACER_HOME}}", homeA));
    const child = await runCli(argv, env, item.stdin ?? "", cwd);
    if (server) await new Promise<void>((done) => server!.close(() => done()));
    const apply = (text: string, rules: [string, string][]) =>
      rules.reduce(
        (value, [pattern, replacement]) => value.replace(new RegExp(pattern, "g"), replacement),
        text,
      );
    const normalize = (text: string) => apply(text, item.normalize ?? []);
    const expect: Expect = {
      code: child.code,
      stdout: normalize(child.stdout),
      stderr: normalize(child.stderr),
    };
    const paramsRules = item.normalizeParams ?? [];
    const replies = (received.length ? received : declared).map((reply) =>
      paramsRules.length
        ? (JSON.parse(apply(JSON.stringify(reply), paramsRules)) as GoldenReply)
        : reply,
    );
    const routes = receivedRoutes.map((route) => ({
      ...route,
      ...(paramsRules.length && route.body
        ? { body: apply(route.body, paramsRules) }
        : {}),
    }));
    const files = (item.files ?? []).flatMap((rel) => {
      const target = join(homeA, rel);
      return existsSync(target)
        ? [[rel, normalize(readFileSync(target, "utf8"))]]
        : [];
    });
    // Always write files as array of [rel, content] tuples, even if empty.
    const filesField = { files: files };
    return {
      ...item,
      replies,
      ...(routes.length ? { routes } : {}),
      ...filesField,
      expect,
    };
  } finally {
    rmSync(sandbox, { recursive: true, force: true });
  }
}

async function main() {
  let total = 0;
  for (const area of areas) {
    const built: Recorded[] = [];
    for (const item of area.cases) built.push(await record(item));
    const text = `${JSON.stringify({ schema: 1, cases: built }, null, 2)}\n`;
    const outPath = join(outDir, `${area.name}.json`);
    if (check) {
      const committed = readFileSync(outPath, "utf8");
      if (committed !== text) {
        console.error(`stale golden: ${outPath}`);
        process.exit(1);
      }
    } else {
      mkdirSync(outDir, { recursive: true });
      writeFileSync(outPath, text);
      console.log(`Recorded ${built.length} CLI goldens to ${outPath}`);
    }
    total += built.length;
  }
  const sessionIo = await recordSessionIo();
  const sessionText = `${JSON.stringify(sessionIo, null, 2)}\n`;
  if (check) {
    const committed = readFileSync(sessionIoPath, "utf8");
    if (committed !== sessionText) {
      console.error(`stale golden: ${sessionIoPath}`);
      process.exit(1);
    }
  } else {
    writeFileSync(sessionIoPath, sessionText);
    console.log(`Recorded session-io golden to ${sessionIoPath}`);
  }
  if (check) console.log(`CLI goldens are current (${total} cases).`);
}

await main();
