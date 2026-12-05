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
import { callOp } from "../src/api/ops";
import { resolveLoginShell, type ShellDeps } from "../src/terminal/login-shell";
import { createTerminal, listTerminals } from "../src/terminal/workspace";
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

function shape(home: string): string[] | null {
  const root = join(home, "terminals");
  if (!existsSync(root)) return null;
  const clean = (text: string) =>
    text.replaceAll(home, "<home>").replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<id>");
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
    const result = await callOp(ctx, op, params);
    outcome = { result };
  } catch (error) {
    if (error instanceof Error && !(error as { code?: string }).code) {
      outcome = { thrown: error.message };
    } else {
      outcome = { error: toApiError(error) };
    }
  }
  return { label, op, params, env: Object.keys(env).length ? env : undefined, seed, outcome, files: shape(home) };
}

async function recordGoldens(): Promise<Row[]> {
  const rows: Row[] = [];
  const shellCases: Array<[string, Record<string, string | undefined>, Partial<ShellDeps>?]> = [
    ["SHELL unset", {}],
    ["SHELL=/nonexistent", { SHELL: "/nonexistent" }],
    ["SHELL=relative", { SHELL: "relative" }],
  ];
  for (const [label, env, overrides] of shellCases) {
    const shell = resolveLoginShell(env, overrides);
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
