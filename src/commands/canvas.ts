// `pacer canvas`: design canvas projects and boards from the terminal. Everything the
// canvas screen does except show the picture. Writes read the project's current rev
// first and pass it as expect_rev, like `pacer run` answers.
import { resolve } from "node:path";
import { connectClient } from "../api/client";
import { assertCallerCanInvoke } from "../api/caller-policy";
import { callOp, type OpDeps } from "../api/ops";
import type { BoardState, ProjectState } from "../canvas/scan";
import type { ProjectRow, RevisionRow } from "../canvas/store";
import { localHuman } from "../messaging/participants";
import type { Ctx } from "../types";
import { commandArgs } from "./accounts";
import type { Command, Result } from "./types";
import { terminalJson, terminalLine, terminalText } from "./terminal-text";

const USAGE = "usage: pacer canvas list | open <path> | create <path> --name <name> | show <id> | boards <id> | board get <id> <board> [--view <view>] | board set <id> <board> [--title <t>] [--status draft|ready|approved] [--x <n> --y <n> --w <n> --h <n>] [--section <s>] [--viewport phone|tablet|desktop] [--variant-of <board>|none] | board remove <id> <board> | revisions <id> <board> | restore <id> <board> <hash> | export <id> --out <dir> | close <id>";

/** Test hook: sees every operation call in order. */
export interface CanvasDeps extends OpDeps {
  onCall?: (op: string, params: Record<string, unknown>) => void;
  /** Test hook: whether stdin is a terminal, for the local-human check. */
  isTTY?: boolean;
}

async function call(ctx: Ctx, op: string, params: Record<string, unknown>, deps: CanvasDeps): Promise<unknown> {
  deps.onCall?.(op, params);
  assertCallerCanInvoke(ctx, op, params);
  // Approving is the person's. A person at a plain terminal (no executor, task or planner
  // session) is the local human, as for `pacer review` and `pacer msg confirm`: the call
  // runs in this process as `human`, because a forwarded call cannot carry that identity.
  if (op === "canvas.board.set" && params.status === "approved") {
    const human = localHuman(ctx, deps.isTTY ?? !!process.stdin.isTTY);
    if (human) return callOp(ctx, op, params, { ...deps, participant: human });
  }
  if (ctx.env.PACER_API === "inprocess") return callOp(ctx, op, params, deps);
  const client = await connectClient(ctx, { protocol: 3, opDeps: deps });
  try {
    return client.kind === "inprocess" ? await callOp(ctx, op, params, deps) : await client.call(op, params);
  } finally { client.close(); }
}

const projectLine = (p: Pick<ProjectRow, "id" | "name" | "root" | "rev" | "indexError">, extra: string[] = []): string =>
  terminalLine([p.id, p.name, `rev ${p.rev}`, p.root, ...extra, ...(p.indexError ? [`index error: ${p.indexError}`] : [])].join("  "));

const isoOrRaw = (at: number): string => {
  const d = new Date(at);
  return Number.isNaN(d.getTime()) ? String(at) : d.toISOString();
};

const boardLine = (b: BoardState): string =>
  terminalLine([b.id, b.status, b.view, b.problem ?? "-", b.title, ...(b.status_note ? [`(${b.status_note})`] : [])].join("  "));

function renderState(state: ProjectState): string {
  return [projectLine(state.project), ...state.boards.map(boardLine)].join("\n");
}

async function rev(ctx: Ctx, id: string, deps: CanvasDeps): Promise<number> {
  return (await call(ctx, "canvas.project.get", { id }, deps) as ProjectState).project.rev;
}

const num = (flags: Record<string, string | true>, key: string): number | undefined => {
  const v = flags[key];
  if (v === undefined) return undefined;
  const n = Number(v);
  if (typeof v !== "string" || v.trim() === "" || !Number.isFinite(n)) throw Error(USAGE);
  return n;
};

export async function canvasCmd(args: string[], ctx: Ctx, deps: CanvasDeps = {}): Promise<Result> {
  const [sub, ...rest] = args;
  const json = rest.includes("--json");
  const ok = (value: unknown, text: string): Result =>
    ({ code: 0, out: json ? terminalJson(value, 2) : text, err: "" });
  try {
    if (sub === "list") {
      const { pos } = commandArgs(rest, [], ["json"]);
      if (pos.length) throw Error(USAGE);
      const got = await call(ctx, "canvas.project.list", {}, deps) as { projects: (ProjectRow & { boards?: number })[] };
      return ok(got, got.projects.map(p => projectLine(p, p.boards === undefined ? [] : [`${p.boards} boards`])).join("\n"));
    }
    if (sub === "open") {
      const { pos } = commandArgs(rest, [], ["json"]);
      if (pos.length !== 1) throw Error(USAGE);
      const state = await call(ctx, "canvas.project.open", { path: resolve(pos[0]!) }, deps) as ProjectState;
      return ok(state, renderState(state));
    }
    if (sub === "create") {
      const { pos, flags } = commandArgs(rest, ["name"], ["json"]);
      if (pos.length !== 1 || typeof flags.name !== "string") throw Error(USAGE);
      const state = await call(ctx, "canvas.project.create", { path: resolve(pos[0]!), name: flags.name }, deps) as ProjectState;
      return ok(state, renderState(state));
    }
    if (sub === "show") {
      const { pos } = commandArgs(rest, [], ["json"]);
      if (pos.length !== 1) throw Error(USAGE);
      const state = await call(ctx, "canvas.project.get", { id: pos[0] }, deps) as ProjectState;
      return ok(state, renderState(state));
    }
    if (sub === "boards") {
      const { pos } = commandArgs(rest, [], ["json"]);
      if (pos.length !== 1) throw Error(USAGE);
      const got = await call(ctx, "canvas.board.list", { id: pos[0] }, deps) as { boards: BoardState[] };
      return ok(got, got.boards.map(boardLine).join("\n"));
    }
    if (sub === "board") {
      const [action, ...more] = rest;
      if (action === "get") {
        const { pos, flags } = commandArgs(more, ["view"], ["json"]);
        if (pos.length !== 2) throw Error(USAGE);
        const b = await call(ctx, "canvas.board.get", { id: pos[0], board: pos[1], ...(typeof flags.view === "string" ? { view: flags.view } : {}) }, deps) as BoardState & { preview_url?: string };
        return ok(b, [boardLine(b), terminalLine(`hash ${b.hash ?? "-"}`), terminalLine(`preview ${b.preview_url ?? "-"}`)].join("\n"));
      }
      if (action === "set") {
        const { pos, flags } = commandArgs(more, ["title", "status", "x", "y", "w", "h", "section", "viewport", "variant-of"], ["json"]);
        if (pos.length !== 2) throw Error(USAGE);
        if (flags.status !== undefined && !["draft", "ready", "approved"].includes(String(flags.status))) throw Error(USAGE);
        if (flags.viewport !== undefined && !["phone", "tablet", "desktop"].includes(String(flags.viewport))) throw Error(USAGE);
        const change: Record<string, unknown> = {};
        for (const key of ["title", "status", "section", "viewport"]) if (flags[key] !== undefined) change[key] = String(flags[key]);
        if (flags["variant-of"] !== undefined) change.variant_of = flags["variant-of"] === "none" ? null : String(flags["variant-of"]);
        for (const key of ["x", "y", "w", "h"]) { const n = num(flags, key); if (n !== undefined) change[key] = n; }
        if (!Object.keys(change).length) throw Error(USAGE);
        const state = await call(ctx, "canvas.board.set", { id: pos[0], board: pos[1], expect_rev: await rev(ctx, pos[0]!, deps), ...change }, deps) as ProjectState;
        return ok(state, renderState(state));
      }
      if (action === "remove") {
        const { pos } = commandArgs(more, [], ["json"]);
        if (pos.length !== 2) throw Error(USAGE);
        const state = await call(ctx, "canvas.board.remove", { id: pos[0], board: pos[1], expect_rev: await rev(ctx, pos[0]!, deps) }, deps) as ProjectState;
        return ok(state, renderState(state));
      }
      throw Error(USAGE);
    }
    if (sub === "revisions") {
      const { pos } = commandArgs(rest, [], ["json"]);
      if (pos.length !== 2) throw Error(USAGE);
      const got = await call(ctx, "canvas.board.revisions", { id: pos[0], board: pos[1] }, deps) as { revisions: RevisionRow[] };
      return ok(got, got.revisions.map(r => terminalLine(`${r.hash}  ${r.author}  ${isoOrRaw(r.at)}`)).join("\n"));
    }
    if (sub === "restore") {
      const { pos } = commandArgs(rest, [], ["json"]);
      if (pos.length !== 3) throw Error(USAGE);
      const state = await call(ctx, "canvas.board.restore", { id: pos[0], board: pos[1], hash: pos[2], expect_rev: await rev(ctx, pos[0]!, deps) }, deps) as ProjectState;
      return ok(state, renderState(state));
    }
    if (sub === "export") {
      const { pos, flags } = commandArgs(rest, ["out"], ["json"]);
      if (pos.length !== 1 || typeof flags.out !== "string") throw Error(USAGE);
      const got = await call(ctx, "canvas.project.export", { id: pos[0], out: resolve(flags.out) }, deps) as { out: string; files: number };
      return ok(got, terminalLine(`${got.out}  ${got.files} files`));
    }
    if (sub === "close") {
      const { pos } = commandArgs(rest, [], ["json"]);
      if (pos.length !== 1) throw Error(USAGE);
      const got = await call(ctx, "canvas.project.close", { id: pos[0] }, deps);
      return ok(got, terminalLine(`${pos[0]}  closed`));
    }
    throw Error(USAGE);
  } catch (e) { return { code: 2, out: "", err: terminalText(`pacer: ${e instanceof Error ? e.message : String(e)}`) }; }
}

export const COMMANDS: Command[] = [
  { name: "canvas", usage: "canvas list|open|create|show|boards|board get|board set|board remove|revisions|restore|export|close    design canvas projects and boards", run: (args, ctx) => canvasCmd(args, ctx) },
];
