// `pacer canvas`: design canvas projects and boards from the terminal. Everything the
// canvas screen does except show the picture. Writes read the project's current rev
// first and pass it as expect_rev, like `pacer run` answers.
import { copyFileSync } from "node:fs";
import { resolve } from "node:path";
import { ApiError, connectClient } from "../api/client";
import { assertCallerCanInvoke } from "../api/caller-policy";
import { callOp, type OpDeps } from "../api/ops";
import { assertCanvasPathAllowed } from "../api/ops-canvas";
import type { Attachment } from "../canvas/attach";
import type { Thread } from "../canvas/comments";
import type { BoardState, ProjectState } from "../canvas/scan";
import type { Screenshot } from "../canvas/screenshot";
import type { ProjectRow, RevisionRow } from "../canvas/store";
import { localHuman } from "../messaging/participants";
import { isExecutorSession } from "../install/role";
import { spawnRunner } from "../tasks/api";
import type { Ctx } from "../types";
import { commandArgs } from "./accounts";
import type { Command, Result } from "./types";
import { terminalJson, terminalLine, terminalText } from "./terminal-text";

const USAGE = "usage: pacer canvas list | open <path> | create <path> --name <name> | show <id> | boards <id> | board get <id> <board> [--view <view>] | board set <id> <board> [--title <t>] [--status draft|ready|approved] [--x <n> --y <n> --w <n> --h <n>] [--section <s>] [--viewport phone|tablet|desktop] [--variant-of <board>|none] | board remove <id> <board> | revisions <id> <board> | restore <id> <board> <hash> | export <id> --out <dir> | close <id> | screenshot <id> <board> [--view <view>] [--viewport <w>x<h>] [--theme light|dark] [--out <file>] | set <id> --send-mode batch|immediate | attach <id> [--view <view>] [--lease <lease>] | detach <id> --lease <lease> [--view <view>] | comments <id> [--board <b>] [--state open|addressed|resolved] [--lease <lease>] | reply <thread> <text> [--lease <lease>] | addressed <thread> --revision <hash> | resolve <thread> | reopen <thread> | comment <id> <board> <text> [--at <x>,<y>] [--view <view>] | send <id> [--new-agent] [--view <view>] | wait <id> --lease <lease> [--view <view>] [--confirm <hand_over>] [--timeout <s>] | -- <text> (after --, the rest is text: pacer canvas reply <thread> -- <text>)";

/** Test hook: sees every operation call in order. */
export interface CanvasDeps extends OpDeps {
  onCall?: (op: string, params: Record<string, unknown>) => void;
  /** Test hook: whether stdin is a terminal, for the local-human check. */
  isTTY?: boolean;
}

/** A planner-delegated executor has no work grant, and its client may not use the operator token: its canvas work runs in this process, under its scope (ruling P3-R9). */
export const inProcessExecutor = (ctx: Ctx): boolean => isExecutorSession(ctx) && !ctx.env.PACER_WORK_GRANT;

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
  // An executor is never `human`: its identity comes from its environment.
  if (ctx.env.PACER_API === "inprocess" || inProcessExecutor(ctx)) return callOp(ctx, op, params, { ...deps, ...(inProcessExecutor(ctx) ? { participant: undefined } : {}) });
  const client = await connectClient(ctx, { protocol: 3, opDeps: deps });
  try {
    return client.kind === "inprocess" ? await callOp(ctx, op, params, deps) : await client.call(op, params);
  } finally { client.close(); }
}

/**
 * Comments, attachments and hand-over run in this process, like `pacer msg`: the caller's identity comes
 * from this process's environment, which a service handling a forwarded call would not see, and a lease
 * belongs to the participant that attached. The person is the caller only from a terminal that is neither
 * an executor nor a planner session, and never with a lease, which only agents hold; an agent environment is its
 * own participant, which the person-only operations refuse.
 */
async function local(ctx: Ctx, op: string, params: Record<string, unknown>, deps: CanvasDeps): Promise<any> {
  deps.onCall?.(op, params);
  assertCallerCanInvoke(ctx, op, params);
  return callOp(ctx, op, params, { spawnRunner, ...deps, participant: params.lease !== undefined ? undefined : localHuman(ctx, deps.isTTY ?? !!process.stdin.isTTY) });
}

/** Only the service takes one: in this process the client refuses it. */
async function screenshot(ctx: Ctx, params: Record<string, unknown>, deps: CanvasDeps): Promise<Screenshot> {
  deps.onCall?.("canvas.board.screenshot", params);
  assertCallerCanInvoke(ctx, "canvas.board.screenshot", params);
  // Requests are answered in this process, so no service is needed: an executor takes it here, under its scope.
  if (inProcessExecutor(ctx)) return await callOp(ctx, "canvas.board.screenshot", params, { ...deps, participant: undefined }) as Screenshot;
  const client = await connectClient(ctx, { protocol: 3, opDeps: deps });
  try { return await client.call<Screenshot>("canvas.board.screenshot", params); }
  catch (e) { throw e instanceof ApiError && e.hint ? Error(`${e.message}: ${e.hint}`) : e; }
  finally { client.close(); }
}

const threadLines = (t: Thread): string[] => [
  terminalLine([t.id, t.state, t.delivery, `${t.anchor.board}@${t.anchor.view}`, ...(t.sentTo ? [`to ${t.sentTo}`] : [])].join("  ")),
  ...t.comments.map(c => terminalLine(`    ${c.author}: ${c.text}`)),
];
const renderThreads = (threads: Thread[]): string => threads.flatMap(threadLines).join("\n");

const SEND_MODES = ["batch", "immediate"];
const THREAD_STATES = ["open", "addressed", "resolved"];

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
  // Everything after a bare `--` is positional, so a comment or reply that looks like a flag can be sent.
  const cut = args.indexOf("--"), tail = cut < 0 ? [] : args.slice(cut + 1);
  const [sub, ...rest] = cut < 0 ? args : args.slice(0, cut);
  const parse = (a: string[], values: string[], booleans: string[]) => { const r = commandArgs(a, values, booleans); r.pos.push(...tail); return r; };
  const json = rest.includes("--json");
  const ok = (value: unknown, text: string): Result =>
    ({ code: 0, out: json ? terminalJson(value, 2) : text, err: "" });
  try {
    if (sub === "list") {
      const { pos } = parse(rest, [], ["json"]);
      if (pos.length) throw Error(USAGE);
      const got = await call(ctx, "canvas.project.list", {}, deps) as { projects: (ProjectRow & { boards?: number })[] };
      return ok(got, got.projects.map(p => projectLine(p, p.boards === undefined ? [] : [`${p.boards} boards`])).join("\n"));
    }
    if (sub === "open") {
      const { pos } = parse(rest, [], ["json"]);
      if (pos.length !== 1) throw Error(USAGE);
      const state = await call(ctx, "canvas.project.open", { path: resolve(pos[0]!) }, deps) as ProjectState;
      return ok(state, renderState(state));
    }
    if (sub === "create") {
      const { pos, flags } = parse(rest, ["name"], ["json"]);
      if (pos.length !== 1 || typeof flags.name !== "string") throw Error(USAGE);
      const state = await call(ctx, "canvas.project.create", { path: resolve(pos[0]!), name: flags.name }, deps) as ProjectState;
      return ok(state, renderState(state));
    }
    if (sub === "show") {
      const { pos } = parse(rest, [], ["json"]);
      if (pos.length !== 1) throw Error(USAGE);
      const state = await call(ctx, "canvas.project.get", { id: pos[0] }, deps) as ProjectState;
      return ok(state, renderState(state));
    }
    if (sub === "boards") {
      const { pos } = parse(rest, [], ["json"]);
      if (pos.length !== 1) throw Error(USAGE);
      const got = await call(ctx, "canvas.board.list", { id: pos[0] }, deps) as { boards: BoardState[] };
      return ok(got, got.boards.map(boardLine).join("\n"));
    }
    if (sub === "board") {
      const [action, ...more] = rest;
      if (action === "get") {
        const { pos, flags } = parse(more, ["view"], ["json"]);
        if (pos.length !== 2) throw Error(USAGE);
        // In this process: which copy of a board it is depends on the caller.
        const b = await local(ctx, "canvas.board.get", { id: pos[0], board: pos[1], ...(typeof flags.view === "string" ? { view: flags.view } : {}) }, deps) as BoardState & { preview_url?: string };
        return ok(b, [boardLine(b), terminalLine(`hash ${b.hash ?? "-"}`), terminalLine(`preview ${b.preview_url ?? "-"}`)].join("\n"));
      }
      if (action === "set") {
        const { pos, flags } = parse(more, ["title", "status", "x", "y", "w", "h", "section", "viewport", "variant-of"], ["json"]);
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
        const { pos } = parse(more, [], ["json"]);
        if (pos.length !== 2) throw Error(USAGE);
        const state = await call(ctx, "canvas.board.remove", { id: pos[0], board: pos[1], expect_rev: await rev(ctx, pos[0]!, deps) }, deps) as ProjectState;
        return ok(state, renderState(state));
      }
      throw Error(USAGE);
    }
    if (sub === "revisions") {
      const { pos } = parse(rest, [], ["json"]);
      if (pos.length !== 2) throw Error(USAGE);
      const got = await call(ctx, "canvas.board.revisions", { id: pos[0], board: pos[1] }, deps) as { revisions: RevisionRow[] };
      return ok(got, got.revisions.map(r => terminalLine(`${r.hash}  ${r.author}  ${isoOrRaw(r.at)}`)).join("\n"));
    }
    if (sub === "restore") {
      const { pos } = parse(rest, [], ["json"]);
      if (pos.length !== 3) throw Error(USAGE);
      const state = await call(ctx, "canvas.board.restore", { id: pos[0], board: pos[1], hash: pos[2], expect_rev: await rev(ctx, pos[0]!, deps) }, deps) as ProjectState;
      return ok(state, renderState(state));
    }
    if (sub === "export") {
      const { pos, flags } = parse(rest, ["out"], ["json"]);
      if (pos.length !== 1 || typeof flags.out !== "string") throw Error(USAGE);
      // In this process: the export lists the comments the caller may see, and the person sees their own drafts.
      const got = await local(ctx, "canvas.project.export", { id: pos[0], out: resolve(flags.out) }, deps) as { out: string; files: number };
      return ok(got, terminalLine(`${got.out}  ${got.files} files`));
    }
    if (sub === "close") {
      const { pos } = parse(rest, [], ["json"]);
      if (pos.length !== 1) throw Error(USAGE);
      const got = await call(ctx, "canvas.project.close", { id: pos[0] }, deps);
      return ok(got, terminalLine(`${pos[0]}  closed`));
    }
    if (sub === "screenshot") {
      const { pos, flags } = parse(rest, ["view", "viewport", "theme", "out"], ["json"]);
      const size = flags.viewport === undefined ? undefined : /^(\d{1,5})x(\d{1,5})$/.exec(String(flags.viewport));
      if (pos.length !== 2 || size === null || (flags.theme !== undefined && !["light", "dark"].includes(String(flags.theme)))) throw Error(USAGE);
      const out = typeof flags.out === "string" ? resolve(flags.out) : undefined;
      if (out !== undefined) assertCanvasPathAllowed(ctx, out);
      const got = await screenshot(ctx, {
        id: pos[0], board: pos[1], ...(typeof flags.view === "string" ? { view: flags.view } : {}),
        ...(size ? { viewport: { w: Number(size[1]), h: Number(size[2]) } } : {}), ...(flags.theme !== undefined ? { theme: flags.theme } : {}),
      }, deps);
      if (out !== undefined) copyFileSync(got.path, out);
      const shown = { ...got, path: out ?? got.path };
      return ok(shown, terminalLine(`${shown.path}  ${shown.width}x${shown.height}`));
    }
    if (sub === "set") {
      const { pos, flags } = parse(rest, ["send-mode"], ["json"]);
      if (pos.length !== 1 || !SEND_MODES.includes(String(flags["send-mode"]))) throw Error(USAGE);
      const state = await local(ctx, "canvas.project.set", { id: pos[0], send_mode: flags["send-mode"] }, deps) as ProjectState;
      return ok(state, renderState(state));
    }
    if (sub === "attach") {
      const { pos, flags } = parse(rest, ["view", "lease"], ["json"]);
      if (pos.length !== 1) throw Error(USAGE);
      const got = await local(ctx, "canvas.attach", { id: pos[0], ...(typeof flags.view === "string" ? { view: flags.view } : {}), ...(typeof flags.lease === "string" ? { lease: flags.lease } : {}) }, deps) as { attachment: Attachment };
      const a = got.attachment;
      return ok(got, terminalLine(`lease ${a.lease}  view ${a.view}  ${a.participant}`));
    }
    if (sub === "detach") {
      const { pos, flags } = parse(rest, ["view", "lease"], ["json"]);
      if (pos.length !== 1 || typeof flags.lease !== "string") throw Error(USAGE);
      const got = await local(ctx, "canvas.detach", { id: pos[0], lease: flags.lease, ...(typeof flags.view === "string" ? { view: flags.view } : {}) }, deps) as { detached: boolean };
      return ok(got, terminalLine(`${pos[0]}  ${got.detached ? "detached" : "not attached"}`));
    }
    if (sub === "comments") {
      const { pos, flags } = parse(rest, ["board", "state", "lease"], ["json"]);
      if (pos.length !== 1 || (flags.state !== undefined && !THREAD_STATES.includes(String(flags.state)))) throw Error(USAGE);
      const got = await local(ctx, "canvas.comment.list", { id: pos[0], ...(typeof flags.board === "string" ? { board: flags.board } : {}), ...(typeof flags.state === "string" ? { state: flags.state } : {}), ...(typeof flags.lease === "string" ? { lease: flags.lease } : {}) }, deps) as { threads: Thread[]; more: boolean };
      return ok(got, renderThreads(got.threads) + (got.more ? "\n(more)" : ""));
    }
    if (sub === "reply") {
      const { pos, flags } = parse(rest, ["lease"], ["json"]);
      if (pos.length !== 2) throw Error(USAGE);
      const got = await local(ctx, "canvas.comment.reply", { thread: pos[0], text: pos[1], ...(typeof flags.lease === "string" ? { lease: flags.lease } : {}) }, deps) as { thread: Thread };
      return ok(got, renderThreads([got.thread]));
    }
    if (sub === "addressed") {
      const { pos, flags } = parse(rest, ["revision"], ["json"]);
      if (pos.length !== 1 || typeof flags.revision !== "string") throw Error(USAGE);
      const got = await local(ctx, "canvas.comment.setState", { thread: pos[0], state: "addressed", revision: flags.revision }, deps) as { thread: Thread };
      return ok(got, renderThreads([got.thread]));
    }
    if (sub === "resolve" || sub === "reopen") {
      const { pos } = parse(rest, [], ["json"]);
      if (pos.length !== 1) throw Error(USAGE);
      const got = await local(ctx, "canvas.comment.setState", { thread: pos[0], state: sub === "resolve" ? "resolved" : "open" }, deps) as { thread: Thread };
      return ok(got, renderThreads([got.thread]));
    }
    if (sub === "comment") {
      const { pos, flags } = parse(rest, ["at", "view"], ["json"]);
      if (pos.length !== 3) throw Error(USAGE);
      const at = flags.at === undefined ? [0, 0] : String(flags.at).split(",").map(n => n.trim() === "" ? NaN : Number(n));
      if (at.length !== 2 || !at.every(Number.isFinite)) throw Error(USAGE);
      const view = typeof flags.view === "string" ? flags.view : "base";
      const board = await local(ctx, "canvas.board.get", { id: pos[0], board: pos[1], view }, deps) as BoardState;
      const got = await local(ctx, "canvas.comment.add", { id: pos[0], anchor: { board: board.id, view: board.view, file: board.file, boardX: at[0], boardY: at[1] }, text: pos[2] }, deps) as { thread: Thread };
      return ok(got, renderThreads([got.thread]));
    }
    if (sub === "send") {
      const { pos, flags } = parse(rest, ["view"], ["json", "new-agent"]);
      if (pos.length !== 1) throw Error(USAGE);
      const got = await local(ctx, "canvas.comment.send", { id: pos[0], ...(typeof flags.view === "string" ? { view: flags.view } : {}), ...(flags["new-agent"] ? { new_agent: true } : {}) }, deps) as { batches: { id: string; view: string; path: string; error?: string }[]; threads: Thread[] };
      return ok(got, [...got.batches.map(b => terminalLine(`${b.id}  ${b.view}  ${b.path}${b.error ? `  (${b.error})` : ""}`)), renderThreads(got.threads)].join("\n"));
    }
    if (sub === "wait") {
      const { pos, flags } = parse(rest, ["lease", "view", "confirm", "timeout"], ["json"]);
      if (pos.length !== 1 || typeof flags.lease !== "string") throw Error(USAGE);
      const timeout = num(flags, "timeout");
      if (timeout !== undefined && (!Number.isInteger(timeout) || timeout < 1 || timeout > 3000)) throw Error(USAGE);
      const got = await local(ctx, "canvas.comment.wait", {
        id: pos[0], lease: flags.lease, ...(typeof flags.view === "string" ? { view: flags.view } : {}),
        // An absent confirm is left out, never sent empty.
        ...(typeof flags.confirm === "string" ? { confirm: flags.confirm } : {}), ...(timeout !== undefined ? { timeout_s: timeout } : {}),
      }, deps) as { threads: Thread[]; hand_over: string | null; timedOut: boolean };
      const shown = { threads: got.threads, hand_over: got.hand_over, timedOut: got.timedOut };
      return ok(shown, got.threads.length
        ? [renderThreads(got.threads), terminalLine(`hand_over ${got.hand_over}  (confirm before editing: pacer canvas wait ${pos[0]} --lease <lease> --confirm <hand_over>, or list or reply with --lease)`)].join("\n")
        : "no comments");
    }
    throw Error(USAGE);
  } catch (e) { return { code: 2, out: "", err: terminalText(`pacer: ${e instanceof Error ? e.message : String(e)}`) }; }
}

export const COMMANDS: Command[] = [
  { name: "canvas", usage: "canvas list|open|create|show|boards|board get|board set|board remove|revisions|restore|export|close|screenshot|set|attach|detach|comments|reply|addressed|resolve|reopen|comment|send|wait    design canvas projects, boards and comments", run: (args, ctx) => canvasCmd(args, ctx) },
];
