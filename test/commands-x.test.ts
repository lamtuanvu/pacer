// `pacer x` and the plugin tools of pacer's MCP server, each a client of a running service.
import { afterAll, beforeAll, expect, test } from "bun:test";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { main } from "../src/cli";
import { pluginText, readPiped, xCmd } from "../src/commands/x";
import { createMcpServer } from "../src/mcp/server";
import { setPlannerTools } from "../src/plugins/tool-consent";
import type { Ctx } from "../src/types";
import { EXAMPLE, executor, ODD, service, type Service } from "./fixtures/plugin-tools";
import { fakeCtx } from "./helpers";

let s: Service;
beforeAll(async () => { s = await service(); });
afterAll(() => s.stop());
/** A test run has no terminal, so its `pacer x` is a planner session's: it needs the person's opt-in for the plugin (ruling P3-R16). */
const optedIn = (ids: string[], body: () => Promise<void>) => async () => {
  for (const id of ids) await setPlannerTools(s.ctx, id, true);
  try { await body(); } finally { for (const id of ids) await setPlannerTools(s.ctx, id, false); }
};
const noInput = { stdin: async () => undefined };
const as = (env: Record<string, string>, ctx = s.ctx): Ctx => ({ ...ctx, env: { ...ctx.env, ...env } });

/** The real CLI, as a process of its own. */
async function pacer(args: string[], options: { stdin?: string | "pipe"; env?: Record<string, string> } = {}) {
  const child = Bun.spawn([process.execPath, join(import.meta.dir, "../src/cli.ts"), ...args], {
    stdin: options.stdin === undefined ? "ignore" : options.stdin === "pipe" ? "pipe" : new Blob([options.stdin]), stdout: "pipe", stderr: "pipe",
    env: { PATH: process.env.PATH!, HOME: s.ctx.home, PACER_HOME: s.ctx.pacerHome, PACER_PORT: s.ctx.env.PACER_PORT!, PACER_NO_UPDATE_CHECK: "1", ...options.env },
  });
  // A child still running after 10 s is stopped, so a hang fails the test instead of outliving it.
  const stop = setTimeout(() => child.kill(), 10_000);
  try {
    const [out, err, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    return child.signalCode ? { out, err: `${err}[stopped: still running after 10 s]`, code: -1 } : { out, err, code };
  } finally { clearTimeout(stop); }
}

test("pacer x passes the arguments as typed and prints the output", optedIn([EXAMPLE, ODD], async () => {
  expect(await xCmd([EXAMPLE, "echo", "a", "b"], s.ctx, noInput)).toEqual({ code: 0, out: "a\nb\n", err: "" });
  const argv = ["--json", "--help", "-h", "--", "--yes", "", "a b", "$(id)", "*"];
  expect(JSON.parse((await xCmd([ODD, "dump", ...argv], s.ctx, noInput)).out)).toEqual({ argv });
}));

test("pacer x prints no escape sequences and returns the exit code", optedIn([ODD], async () => {
  expect(await xCmd([ODD, "color"], s.ctx, noInput)).toEqual({ code: 3, out: "red ok\n", err: "warn\n" });
  const broken = await xCmd([ODD, "broken"], s.ctx, noInput);
  expect(broken).toEqual({ code: 1, out: "", err: "pacer: plugin fx-odd: broken" });
  expect(pluginText("a\u001b]8;;http://x\u001b\\link\u001b]8;;\u001b\\\r\u0008\tb‮\n")).toBe("alink\tb\n");
  for (const text of ["\u001b", "\u001b[", "\u001b]0;open", "\u001b\u001b[[31m", "\u009b31m", "\u001b[\u001b[0m31m"]) expect(pluginText(text)).not.toMatch(/[\u0000-\u0008\u000b-\u001f\u007f-\u009f]/);
}));

test("pacer x reads what is piped in only with --stdin, in a process of its own", optedIn([EXAMPLE], async () => {
  expect(await pacer(["x", "--stdin", EXAMPLE, "count"], { stdin: "one\ntwo\n" })).toEqual({ out: "2\n", err: "", code: 0 });
  expect(await pacer(["x", EXAMPLE, "count"], { stdin: "one\ntwo\n" })).toEqual({ out: "", err: "count: no standard input\n", code: 2 });
  expect(await pacer(["x", EXAMPLE, "count"])).toEqual({ out: "", err: "count: no standard input\n", code: 2 });
  expect(await pacer(["x", EXAMPLE, "echo", "--help", "--version"])).toEqual({ out: "--help\n--version\n", err: "", code: 0 });
  const stream = (...parts: (string | Uint8Array)[]) => new Blob(parts as BlobPart[]).stream() as ReadableStream<Uint8Array>;
  expect(await readPiped(stream())).toBeUndefined();
  await expect(readPiped(stream("x".repeat(300 * 1024)))).rejects.toThrow(/over 256 KiB/);
  await expect(readPiped(stream(new Uint8Array([0xff, 0xfe])))).rejects.toThrow(/UTF-8/);
}));

test("pacer x neither waits on a standard input nobody closes nor stays after printing (an agent's shell: no terminal)", optedIn([EXAMPLE], async () => {
  // An agent's tool runs commands with standard input a pipe that stays open and no terminal: pacer x must not read it.
  const started = Date.now();
  expect(await pacer(["x", EXAMPLE, "echo", "hi"], { stdin: "pipe" })).toEqual({ out: "hi\n", err: "", code: 0 });
  // A closed standard input is no input either.
  expect(await pacer(["x", EXAMPLE, "echo", "hi"], { stdin: "" })).toEqual({ out: "hi\n", err: "", code: 0 });
  expect(Date.now() - started).toBeLessThan(15_000);
}), 30_000);

test("pacer x runs with a work grant and is refused to an executor without one and to an orchestrator", async () => {
  const task = executor(s.ctx);
  expect(await pacer(["x", EXAMPLE, "echo", "hi"], { env: { PACER_ROLE: "executor", PACER_WORK_GRANT: task.grant } })).toEqual({ out: "hi\n", err: "", code: 0 });
  expect((await pacer(["x", EXAMPLE, "echo", "hi"], { env: { PACER_ROLE: "executor", PACER_WORK_GRANT: `pwg_${"0".repeat(64)}` } })).code).toBe(1);
  for (const env of [{ PACER_ROLE: "executor" }, { PACER_ROLE: "orchestrator" }, { PACER_RUN_GRANT: `prg_${"0".repeat(64)}` }] as Record<string, string>[]) {
    expect((await xCmd([EXAMPLE, "echo", "hi"], as(env), noInput)).code).toBe(1);
    expect(await main(["x", EXAMPLE, "echo", "hi"], as(env))).toMatchObject({ out: "", code: env.PACER_ROLE === "executor" ? 1 : 2 });
  }
  const cwd = process.cwd();
  process.chdir(task.worktree);
  try { expect((await xCmd([EXAMPLE, "echo", "hi"], s.ctx, noInput)).err).toContain("work grant"); } finally { process.chdir(cwd); }
});

test("pacer x needs a service, and shows its usage without a command", async () => {
  const down = fakeCtx();
  for (const ctx of [down, as({ PACER_API: "inprocess" }), as({ PACER_ROLE: "executor", PACER_WORK_GRANT: `pwg_${"0".repeat(64)}` }, down)]) {
    const result = await xCmd([EXAMPLE, "echo"], ctx, noInput);
    expect(result).toMatchObject({ code: 1, out: "" });
    expect(result.err).toMatch(/service/);
  }
  expect(await xCmd([], s.ctx, noInput)).toMatchObject({ code: 2, err: expect.stringContaining("usage:") });
  for (const args of [[EXAMPLE], ["--help"], ["../x", "echo"], [EXAMPLE, "--help"]]) expect(await xCmd(args, s.ctx, noInput)).toMatchObject({ code: 2, err: expect.stringMatching(/^pacer x: |usage:/) });
});

async function mcp<T>(ctx: Ctx, use: (client: Client) => Promise<T>): Promise<T> {
  const server = createMcpServer(() => ctx), [clientSide, serverSide] = InMemoryTransport.createLinkedPair();
  await server.connect(serverSide);
  const client = new Client({ name: "test", version: "0.0.1" });
  await client.connect(clientSide);
  try { return await use(client); } finally { await client.close(); }
}
const pluginTools = async (client: Client) => (await client.listTools()).tools.filter(tool => tool.name.startsWith("plugin__"));
type Called = { isError?: boolean; content: { text: string }[] };

test("a planner's MCP server lists a plugin's tools only after the opt-in, and refuses a call before it", async () => {
  await mcp(s.ctx, async client => {
    const call = { name: `plugin__${EXAMPLE}__echo`, arguments: { text: "hi" } };
    expect(await pluginTools(client)).toEqual([]);
    const refused = await client.callTool(call) as Called;
    expect(refused.isError).toBe(true);
    expect(refused.content[0]!.text).toContain("pacer plugin tools");
    await setPlannerTools(s.ctx, EXAMPLE, true);
    try {
      const tools = await pluginTools(client);
      expect(tools.map(tool => tool.name)).toEqual(["echo", "read-file", "write-file"].map(name => `plugin__${EXAMPLE}__${name}`));
      expect(tools[0]!.description).toBe(`[plugin ${EXAMPLE}] Return the given text, and who pacer says is calling.`);
      expect(tools[0]!.inputSchema).toMatchObject({ type: "object", required: ["text"] });
      const called = await client.callTool(call) as Called;
      expect(called.content.map(block => block.text)).toEqual([expect.stringContaining(`content from the plugin "${EXAMPLE}"`), "planner: hi"]);
      expect(called.isError).toBe(false);
      // The host leaves the schema to the plugin: the call reaches it, marked as plugin content like any other.
      const loose = await client.callTool({ ...call, arguments: {} }) as Called;
      expect(loose.content[0]!.text).toContain(`content from the plugin "${EXAMPLE}"`);
      expect(loose.content[0]!.text).not.toContain("invalid input");
    } finally { await setPlannerTools(s.ctx, EXAMPLE, false); }
  });
});

test("an executor's MCP server calls tools with its grant, and errors are marked as the plugin's too", async () => {
  const task = executor(s.ctx);
  await mcp(as({ PACER_ROLE: "executor", PACER_WORK_GRANT: task.grant }), async client => {
    expect((await pluginTools(client)).length).toBeGreaterThan(3);
    expect((await client.callTool({ name: `plugin__${EXAMPLE}__echo`, arguments: { text: "hi" } }) as Called).content[1]!.text).toBe("executor: hi");
    const failed = await client.callTool({ name: `plugin__${ODD}__malformed`, arguments: {} }) as Called;
    expect(failed.isError).toBe(true);
    expect(failed.content[0]!.text).toContain(`content from the plugin "${ODD}"`);
    // pacer's own tools still answer.
    expect((await client.callTool({ name: "msg_inbox", arguments: {} }) as Called).isError).toBeFalsy();
  });
});

test("a service slow to answer its health check still lists its plugin tools", optedIn([EXAMPLE], async () => {
  // Forwards to the service, but answers /health only after `delay` ms; an ordinary client's probe gives up at 300 ms.
  let delay = 0;
  const slow = Bun.serve({
    port: 0, hostname: "127.0.0.1",
    async fetch(request) {
      const url = new URL(request.url);
      if (url.pathname === "/health") await Bun.sleep(delay);
      const headers = new Headers(request.headers);
      headers.delete("host");
      const body = request.method === "GET" || request.method === "HEAD" ? undefined : await request.arrayBuffer();
      const answer = await fetch(`${s.origin}${url.pathname}${url.search}`, { method: request.method, headers, body });
      return new Response(answer.body, { status: answer.status, headers: answer.headers });
    },
  });
  try {
    for (const wait of [0, 600]) {
      delay = wait;
      await mcp(as({ PACER_PORT: String(slow.port) }), async client => expect((await pluginTools(client)).length).toBe(3));
    }
  } finally { slow.stop(true); }
}));

test("an orchestrator, an ungranted executor and a session without a service get pacer's own tools only", async () => {
  await setPlannerTools(s.ctx, EXAMPLE, true);
  try {
    for (const ctx of [as({ PACER_ROLE: "executor" }), as({ PACER_ROLE: "orchestrator" }), as({ PACER_RUN_GRANT: `prg_${"0".repeat(64)}` }), fakeCtx()]) {
      await mcp(ctx, async client => {
        expect((await client.listTools()).tools.length).toBeGreaterThan(0);
        expect(await pluginTools(client)).toEqual([]);
        expect((await client.callTool({ name: `plugin__${EXAMPLE}__echo`, arguments: { text: "hi" } }) as Called).isError).toBe(true);
      });
    }
  } finally { await setPlannerTools(s.ctx, EXAMPLE, false); }
});

test("pluginText is linear in a hostile plugin's text", () => {
  for (const attack of ["\u009d".repeat(200_000), "\u001b]".repeat(100_000), "\u009b1".repeat(100_000), "\u001b[".repeat(100_000) + "0".repeat(100_000), "\u0090a".repeat(100_000)]) {
    const start = performance.now();
    pluginText(attack);
    expect(performance.now() - start).toBeLessThan(1500);
  }
  expect(pluginText("a\u009dtitle\u0007b\u001b[31mred\u001b[0m")).toBe("abred");
});

test("pacer x says in one line what is wrong with its arguments", async () => {
  const ctx = fakeCtx();
  const one = async (args: string[]) => { const r = await xCmd(args, ctx); expect(r.out).toBe(""); expect(r.err.trim().split("\n")).toHaveLength(1); return r; };
  expect((await one(["fx-tools"])).err).toContain("name a command of fx-tools");
  expect((await one(["Bad_Name", "echo"])).err).toContain("is not a plugin name");
  expect((await one(["fx-tools", "Bad Cmd"])).err).toContain("is not a command name");
  expect((await one(["fx-tools", "e\u001b[31mcho!"])).err).not.toContain("\u001b");
});
