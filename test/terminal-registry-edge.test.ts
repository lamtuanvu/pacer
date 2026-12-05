import { afterAll, expect, test } from "bun:test";
import {
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { toApiError } from "../src/api/errors";
import { parseOpParams } from "../src/api/ops";
import { CoreError } from "../src/core/errors";
import { isExecutorSession } from "../src/install/role";
import { resolveLoginShell, type ShellDeps } from "../src/terminal/login-shell";
import { closeTerminal, createTerminal, listTerminals, renameTerminal } from "../src/terminal/workspace";
import { fakeCtx } from "./helpers";

const GOLDEN = new URL("./fixtures/sessions/terminal-registry-edge.json", import.meta.url);
const NOW = 1_800_000_000.25;
const CREATE = { request_id: "one", kind: "shell" as const, cwd: "/" };
const ID = "11111111-1111-4111-8111-111111111111";

type Row = {
  label: string;
  op: string;
  params: unknown;
  env?: Record<string, string>;
  seed?: { requestsJson?: string; recordJson?: string };
  outcome: { result?: unknown; error?: { code: string; message: string; hint?: string }; thrown?: string };
  files: string[] | null;
};

const dirs: string[] = [];
const freshHome = () => {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "pacer-terminal-registry-edge-")));
  dirs.push(dir);
  return dir;
};

/** Login-shell lookup pinned to the macOS golden (`/bin/zsh`) so Linux CI matches. */
const DARWIN_ZSH: Partial<ShellDeps> = {
  platform: "darwin",
  username: "pacer",
  uid: 501,
  lookup: () => "UserShell: /bin/zsh\n",
  read: () => "/bin/zsh\n/bin/sh\n",
  executable: path => path === "/bin/zsh" || path === "/bin/sh",
};

function shape(home: string): string[] | null {
  const root = join(home, "terminals");
  if (!existsSync(root)) return null;
  const clean = (text: string) =>
    text.replaceAll(home, "<home>")
      .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<id>")
      .replace(/"title":"(bash|sh|fish)"/g, '"title":"zsh"');
  const file = (path: string) => `${(lstatSync(path).mode & 0o777).toString(8)} ${clean(readFileSync(path, "utf8"))}`;
  const records = readdirSync(root)
    .filter(name => /^[0-9a-f-]{36}$/.test(name))
    .map(name => file(join(root, name, "record.json")))
    .sort();
  const requests = existsSync(join(root, "requests.json")) ? [file(join(root, "requests.json"))] : [];
  return [`${(lstatSync(root).mode & 0o777).toString(8)}`, ...requests, ...records];
}

function nest(depth: number): string {
  if (depth <= 0) return JSON.stringify({ id: ID, kind: "shell", title: "zsh", cwd: "/tmp", createdAt: 1, rev: 1, state: "running" });
  return `{"nested":${nest(depth - 1)}}`;
}

type TerminalParams = { request_id?: string; kind?: "shell"; cwd?: string; id?: string; title?: string; expect_rev?: number };

async function referenceTerminalOp(ctx: ReturnType<typeof fakeCtx>, op: string, params: unknown) {
  const parsed = parseOpParams(ctx, op, params) as TerminalParams;
  if (isExecutorSession(ctx)) throw new CoreError("not_allowed", "Executor sessions cannot manage general terminals");
  switch (op) {
    case "terminal.list": return listTerminals(ctx);
    case "terminal.create": return createTerminal(ctx, { requestId: parsed.request_id!, kind: "shell", cwd: parsed.cwd, title: parsed.title ?? "zsh" }, {
      start: () => ({ error: "session host unavailable: run through pacer" }),
    });
    case "terminal.rename": return renameTerminal(ctx, parsed.id!, parsed.title!, parsed.expect_rev!);
    case "terminal.close": return closeTerminal(ctx, parsed.id!, parsed.expect_rev!);
    default: throw new CoreError("unknown_op", op);
  }
}

async function runRow(
  label: string,
  op: string,
  params: unknown,
  seed?: Row["seed"],
  env: Record<string, string> = {},
): Promise<Row> {
  const home = freshHome();
  mkdirSync(home, { recursive: true });
  const root = join(home, "terminals");
  if (seed?.requestsJson !== undefined) {
    mkdirSync(root, { recursive: true });
    writeFileSync(join(root, "requests.json"), seed.requestsJson, { mode: 0o600 });
  }
  if (seed?.recordJson !== undefined) {
    mkdirSync(join(root, ID), { recursive: true, mode: 0o700 });
    writeFileSync(join(root, ID, "record.json"), seed.recordJson, { mode: 0o600 });
  }
  const ctx = fakeCtx({ home, pacerHome: home, now: NOW, env });
  let outcome: Row["outcome"];
  try {
    const result = op === "login_shell"
      ? resolveLoginShell(env, DARWIN_ZSH)
      : await referenceTerminalOp(ctx, op, params);
    outcome = { result };
  } catch (error) {
    if (error instanceof Error && !(error as { code?: string }).code) {
      outcome = { thrown: error.message };
    } else {
      outcome = { error: toApiError(error) };
    }
  }
  return { label, op, params, ...(Object.keys(env).length ? { env } : {}), seed, outcome, files: shape(home) };
}

async function recordGoldens(): Promise<Row[]> {
  const rows: Row[] = [];
  const shellCases: Array<[string, Record<string, string | undefined>]> = [
    ["SHELL unset", {}],
    ["SHELL=/nonexistent", { SHELL: "/nonexistent" }],
    ["SHELL=relative", { SHELL: "relative" }],
  ];
  for (const [label, env] of shellCases) {
    const shell = resolveLoginShell(env, DARWIN_ZSH);
    rows.push({
      label: `login_shell ${label}`,
      op: "login_shell",
      params: env,
      outcome: { result: shell },
      files: null,
    });
  }

  const requestsCases: Array<[string, string, string[]]> = [
    ["requests [] request_id x", "[]", ["x", "length"]],
    ["requests str request_id x", "\"str\"", ["x", "length"]],
    ["requests null", "null", ["x"]],
    ["requests 42", "42", ["x"]],
    ["requests true", "true", ["x"]],
    ["requests malformed reservation", "{\"x\":{\"payload\":1,\"id\":\"y\"}}", ["x"]],
  ];
  for (const [label, requestsJson, requestIds] of requestsCases) {
    for (const request_id of requestIds) {
      rows.push(
        await runRow(`${label} create ${request_id}`, "terminal.create", { ...CREATE, request_id }, { requestsJson }),
      );
    }
  }

  rows.push(
    await runRow(
      "surrogate title terminal.list",
      "terminal.list",
      {},
      { recordJson: `{"id":"${ID}","kind":"shell","title":"\\ud800","rev":1,"state":"running","cwd":"/","createdAt":1}` },
    ),
  );
  rows.push(
    await runRow(
      "deep nesting 129 terminal.list",
      "terminal.list",
      {},
      { recordJson: nest(129) },
    ),
  );

  return rows;
}

test("terminal registry edge cases match TS golden", async () => {
  const rows = await recordGoldens();
  if (process.env.UPDATE_SESSION_GOLDENS === "1") {
    writeFileSync(GOLDEN, `${JSON.stringify(rows, null, 2)}\n`);
  }
  const expected = JSON.parse(readFileSync(GOLDEN, "utf8"));
  expect(rows).toEqual(expected);
}, 120_000);

afterAll(() => {
  for (const dir of dirs) rmSync(dir, { recursive: true, force: true });
});
