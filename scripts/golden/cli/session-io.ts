/**
 * Record the TypeScript `session io` frames against a loopback WebSocket
 * server. The Rust test `crates/pacer/tests/session_io.rs` replays the same
 * server and asserts byte-exact stdout. Run by `scripts/golden/cli.ts`.
 */
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { sessionIoCommand } from "../../../src/commands/session-io";
import { FrameType, wire } from "../../../src/session/framing";

export type SessionIoErrorCase = {
  name: string;
  argv: string[];
  expect: { code: number; stdout: string; stderr: string };
};
export type SessionIoGolden = {
  schema: 1;
  argv: string[];
  stdin: string;
  auth: string;
  expect: { code: number; stdout: string; stderr: string };
  errorCases: SessionIoErrorCase[];
};

const root = resolve(import.meta.dir, "..", "..", "..");
export const outPath = join(root, "crates", "cli", "tests", "golden", "cli", "session-io.json");
export const ARGV = ["t-1", "--control", "--timeout", "2", "--json"];
export const STDIN = '{"type":"input","text":"x"}\n';

/** The server contract shared with the Rust replay test. */
export async function record(): Promise<SessionIoGolden> {
  let auth = "";
  let input = "";
  const output: Record<string, unknown>[] = [];
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request, instance) {
      auth = request.headers.get("authorization") ?? "";
      if (instance.upgrade(request)) return;
      return new Response("", { status: 400 });
    },
    websocket: {
      message(websocket, data) {
        if (typeof data === "string") {
          const value = JSON.parse(data) as { type?: string };
          if (value.type === "hello") {
            websocket.send(JSON.stringify({ type: "control", you: false }));
          }
          if (value.type === "take") {
            websocket.send(JSON.stringify({ type: "control", you: true }));
          }
        } else {
          input = Buffer.from(data).subarray(5).toString();
          websocket.send(wire(FrameType.output, Buffer.from("got it")));
          websocket.send(JSON.stringify({ type: "exit", code: 0 }));
        }
      },
    },
  });
  try {
    async function* lines() {
      yield STDIN.trimEnd();
    }
    const result = await sessionIoCommand(
      ARGV,
      {} as never,
      {
        endpoint: async () => ({ base: `http://127.0.0.1:${server.port}`, token: "test-token" }),
        input: lines(),
        emit: (event) => output.push(event),
      },
    );
    if (input !== "x") throw Error(`unexpected session input: ${input}; result=${JSON.stringify(result)}`);
    // Argument errors never reach the endpoint; record them byte-for-byte too.
    const errorCases: SessionIoErrorCase[] = [];
    for (const [name, argv] of [
      ["bad-id", ["bad id!"]],
      ["force-without-control", ["t-1", "--force"]],
      ["timeout-out-of-range", ["t-1", "--timeout", "0"]],
    ] as [string, string[]][]) {
      async function* empty() {}
      const outcome = await sessionIoCommand(argv, {} as never, {
        endpoint: async () => ({ base: "http://127.0.0.1:1", token: "unused" }),
        input: empty(),
        emit: () => {},
      });
      errorCases.push({
        name,
        argv,
        expect: {
          code: outcome.code,
          stdout: outcome.out,
          stderr: outcome.err ? `${outcome.err}\n` : "",
        },
      });
    }
    return {
      schema: 1,
      argv: ARGV,
      stdin: STDIN,
      auth,
      expect: {
        code: result.code,
        stdout: output.map((event) => JSON.stringify(event)).join("\n") + "\n",
        stderr: result.err ? `${result.err}\n` : "",
      },
      errorCases,
    };
  } finally {
    server.stop(true);
  }
}

export function current(): SessionIoGolden | null {
  try {
    return JSON.parse(readFileSync(outPath, "utf8")) as SessionIoGolden;
  } catch {
    return null;
  }
}
