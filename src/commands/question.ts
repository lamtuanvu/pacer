// `pacer question`: escalate / get / list / convert structured run questions.
import { connectClient } from "../api/client";
import { assertCallerCanInvoke } from "../api/caller-policy";
import { callOp, type OpDeps } from "../api/ops";
import { commandArgs } from "./accounts";
import type { Command, Result } from "./types";
import type { Ctx } from "../types";
import { terminalJson } from "./terminal-text";

/** The line that tells a terminal user where a question's canvas is: only for an id of the canvas store's shape, since the text goes to a terminal. */
export function canvasHint(q: unknown): string | null {
  const canvas = (q as { link?: { canvas?: unknown } } | null)?.link?.canvas;
  return typeof canvas === "string" && /^cnv_[A-Za-z0-9]{1,64}$/.test(canvas) ? `canvas ${canvas}  open it with: pacer canvas show ${canvas}` : null;
}

const USAGE =
  "usage: pacer question escalate <id> --suggested <text> --reason <text> [--expect-rev N] | get <id> | list [--run <id>] [--status open|answered|withdrawn] | convert <task-id> [--json]";

async function call(ctx: Ctx, op: string, params: Record<string, unknown>, deps: OpDeps = {}): Promise<unknown> {
  assertCallerCanInvoke(ctx, op, params);
  const client = await connectClient(ctx, { protocol: 3, opDeps: deps });
  try {
    return client.kind === "inprocess" ? await callOp(ctx, op, params, deps) : await client.call(op, params);
  } finally {
    client.close();
  }
}

export async function questionCmd(args: string[], ctx: Ctx, deps: OpDeps = {}): Promise<Result> {
  const [sub, ...rest] = args;
  try {
    if (sub === "escalate") {
      const { pos, flags } = commandArgs(rest, ["suggested", "reason", "expect-rev"], ["json"]);
      if (pos.length !== 1 || !flags.suggested || !flags.reason) throw Error(USAGE);
      let expectRev = flags["expect-rev"] !== undefined ? Number(flags["expect-rev"]) : undefined;
      if (expectRev === undefined || Number.isNaN(expectRev)) {
        const current = await call(ctx, "question.get", { id: pos[0] }, deps) as { rev: number };
        expectRev = current.rev;
      }
      const result = await call(ctx, "question.escalate", {
        id: pos[0],
        suggested: String(flags.suggested),
        reason: String(flags.reason),
        expect_rev: expectRev,
      }, deps);
      return { code: 0, out: terminalJson(result, flags.json ? 2 : undefined), err: "" };
    }
    if (sub === "get") {
      const { pos, flags } = commandArgs(rest, [], ["json"]);
      if (pos.length !== 1) throw Error(USAGE);
      const result = await call(ctx, "question.get", { id: pos[0] }, deps);
      const hint = flags.json ? null : canvasHint(result);
      return { code: 0, out: [terminalJson(result, flags.json ? 2 : undefined), ...(hint ? [hint] : [])].join("\n"), err: "" };
    }
    if (sub === "list") {
      const { pos, flags } = commandArgs(rest, ["run", "status"], ["json"]);
      if (pos.length) throw Error(USAGE);
      const result = await call(ctx, "question.list", {
        ...(flags.run ? { run: String(flags.run) } : {}),
        ...(flags.status ? { status: String(flags.status) } : {}),
      }, deps);
      const hints = flags.json || !Array.isArray(result) ? [] : result.flatMap(q => { const hint = canvasHint(q); return hint ? [`${(q as { id: string }).id}: ${hint}`] : []; });
      return { code: 0, out: [terminalJson(result, flags.json ? 2 : undefined), ...hints].join("\n"), err: "" };
    }
    if (sub === "convert") {
      const { pos, flags } = commandArgs(rest, [], ["json"]);
      if (pos.length !== 1) throw Error(USAGE);
      const result = await call(ctx, "question.convert_prompt", { id: pos[0] }, deps);
      return { code: 0, out: terminalJson(result, flags.json ? 2 : undefined), err: "" };
    }
    throw Error(USAGE);
  } catch (e) {
    return { code: 2, out: "", err: e instanceof Error ? e.message : String(e) };
  }
}

export const COMMANDS: Command[] = [
  { name: "question", usage: USAGE, run: (args, ctx) => questionCmd(args, ctx) },
];
