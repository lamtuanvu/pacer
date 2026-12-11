/** The canvas screen's data: the project list, the open project's state, live entity events and writes with expect_rev. */
import type { ApiClient } from "../../../src/api/client-types";
import type { ApiEvent } from "../../../src/api/protocol";
import type { Anchor } from "../../../src/canvas/anchor";
import type { PublicAttachment } from "../../../src/canvas/attach";
import type { Thread } from "../../../src/canvas/comments";
import type { Batch } from "../../../src/canvas/deliver";
import type { ReviewContext } from "../../../src/canvas/run-link";
import type { BoardState, ProjectState } from "../../../src/canvas/scan";
import type { BoardStatus } from "../../../src/canvas/schema";
import type { RevisionRow, SendMode } from "../../../src/canvas/store";
import type { Finding } from "../../../src/canvas/finding-rows";
import type { KindInfo, KindPreview } from "../../../src/canvas/kinds";
import type { Attempt } from "../../../src/canvas/shots";
import type { StoredVerifyResult } from "../../../src/canvas/verify-schema";

/** The last verify that failed before it made a result, as `canvas.board.get` returns it (`attempt`). */
export type { Attempt };
/** The latest comparison of a board as `canvas.board.get` returns it (`compared`), with the pictures' ids. */
export interface Compared {
  result: StoredVerifyResult;
  /** The board changed after the comparison: its result describes older content. */
  stale: boolean;
  shots: { built: string | null; board: string | null; viewport: { w: number; h: number }; theme: "light" | "dark"; at: number } | null;
}

/** A minimal observable value: the app has no signals library, so the store keeps its own. */
export interface Signal<T> { value: T; subscribe(listener: (value: T) => void): () => void }
export function signal<T>(initial: T): Signal<T> {
  let current = initial;
  const listeners = new Set<(value: T) => void>();
  return {
    get value() { return current; },
    set value(next: T) { if (Object.is(next, current)) return; current = next; for (const l of [...listeners]) l(next); },
    subscribe(listener) { listeners.add(listener); return () => { listeners.delete(listener); }; },
  };
}

/** One row of canvas.project.list, and the value of a canvas_project event. */
export interface ProjectSummary {
  id: string; name: string; root: string; rev: number; boards: number; index_error: string | null;
  /** Base boards waiting for the person's review (status ready) and approved; absent from an older service. */
  ready?: number; approved?: number;
  /** A Claude Design export opened read-only: agents cannot change it. */
  read_only?: boolean;
}
/** canvas.project.get: the project state plus the token path its boards are served under. */
export type CanvasProjectState = ProjectState & {
  preview_base: string; attachments?: PublicAttachment[];
  /** The canvas kinds whose check plugins answer for this project; absent from an older service. */
  check_kinds?: string[];
  /** The workflow run the project belongs to, for the person: its review context. Null or absent when none. */
  run?: ({ runId: string; step: string; status: string } & ReviewContext) | null;
  /** The latest build run of each board, for the person; absent from an older service. */
  builds?: BuildRun[];
  /** A Claude Design export opened read-only: its boards are shown, nothing is written to it. */
  read_only?: boolean;
  export?: { format: string; version: number; title: string };
};
/** A board's latest build run (`builds` in canvas.project.get): the board content it was started for, and how the run stands. */
export interface BuildRun { board: string; runId: string; hash: string; at: number; workflow: string; status: string }
/** An attached agent, and when this page last heard of it (ms): the service renews a waiting one every 30 s. */
export type SeenAttachment = PublicAttachment & { seenMs: number };
/** How a comment write went; `message` says why it did not. */
export interface CommentResult { ok: boolean; message?: string; thread?: Thread; batches?: Batch[] }
/** The fields canvas.board.set changes; null clears an optional one. */
export interface BoardPatch {
  title?: string; x?: number; y?: number; w?: number; h?: number;
  section?: string | null; viewport?: "phone" | "tablet" | "desktop" | null; status?: BoardStatus; variant_of?: string | null;
}
/** What `canvas.kind.start` takes, and what it answers with. */
export interface StartParams { kind: string; repo: string; brief: string; title?: string; inputs?: { variants: number }; /** Turn the kind on first: the person's consent, given in the dialog. */ enable?: boolean }
export interface StartedRun { run_id: string; kind: string; workflow: string; variants: number | null; project_path: string; /** The project registered for the run; absent from an older service, null when none could be. */ project_id?: string | null }
export type CanvasClient = Pick<ApiClient, "call">;

/** What the design plugin's `system-read` returns for a project that has a system (the plugin owns the type; the app reads only these fields). */
export interface SystemView {
  tokens: {
    color: Record<string, { light: string; dark?: string }>; fontFamily: Record<string, string>;
    fontSize: number[]; fontWeight: number[]; lineHeight: number[]; space: number[]; radius: number[];
  };
  files: { tokens: string; css: string | null; rules: string | null };
  components: { name: string; example: string }[];
  source: string | null; sourceHash: string | null;
}
type PluginToolResult = { isError?: boolean; content?: { type?: string; text?: string }[] };
export type { Finding, KindInfo, KindPreview };
/** What `canvas.kind.build` answers: the run it started (or the one already running for the same boards). */
export interface BuildStarted { run: { id: string }; workflow: string; boards: string[]; handoff: string[] }

export const CONFLICT_MESSAGE = "The canvas changed while you were working. It now shows the latest version; make your change again.";
export const THREAD_CONFLICT_MESSAGE = "This comment changed while you were writing. It now shows the latest version; your text is kept.";

type Keyed = Record<string, unknown>;
const isObj = (v: unknown): v is Keyed => typeof v === "object" && v !== null && !Array.isArray(v);
const boardKey = (b: Pick<BoardState, "view" | "id">) => `${b.view}/${b.id}`;
const errorCode = (e: unknown): string | undefined => isObj(e) && typeof e.code === "string" ? e.code : undefined;
const REQUEST_LOST = /^(TypeError: )?(Failed to fetch|Load failed|NetworkError)/i;
/** The service names the findings gate in `data.reason`, so it is told apart from a stale revision (both are `conflict`). */
const FINDINGS_BLOCK = "findings_block";
const isFindingsGate = (e: unknown): boolean => isObj(e) && isObj(e.data) && e.data.reason === FINDINGS_BLOCK;
const errorText = (e: unknown): string => e instanceof Error ? e.message : String(e);

/** Event data arrives as the entity value ({ id, removed } when gone); the {kind, id, value} envelope is unwrapped. */
function entityData(data: unknown): Keyed | null {
  if (!isObj(data)) return null;
  if (typeof data.kind === "string" && typeof data.id === "string" && ("value" in data || data.removed === true)) {
    return data.removed === true ? { id: data.id, removed: true } : isObj(data.value) ? { ...data.value, ...(typeof data.value.id === "string" ? {} : { id: data.id }) } : null;
  }
  return data;
}

export function canvasStore(client: CanvasClient) {
  const projects = signal<ProjectSummary[]>([]);
  const state = signal<CanvasProjectState | null>(null);
  const message = signal<string | null>(null);
  /** Why the project list could not be read; null once it has been. */
  const listError = signal<string | null>(null);
  /** The open project's comment threads as the person sees them, oldest first. */
  const threads = signal<Thread[]>([]);
  const threadsError = signal<string | null>(null);
  const attachments = signal<SeenAttachment[]>([]);
  /** What the check plugins found in the open project's boards, as they are now. */
  const findings = signal<Finding[]>([]);
  const findingsError = signal<string | null>(null);
  /** The canvas kinds plugins offer; null until read, and when this service does not list them. */
  const kinds = signal<KindInfo[] | null>(null);
  /** Why the kinds could not be read last time; the last good list stays in `kinds`. */
  const kindsError = signal<string | null>(null);
  /** Why a view's comments are still queued, as the service last said. */
  const queuedReason = signal<Record<string, string>>({});
  /** Threads whose state the service refused to change for this client: it does not act for the person there. */
  const refused = signal<ReadonlySet<string>>(new Set());
  let opening = 0;

  /** Reads the project list. A failure lands in `listError` (the list keeps what it had) instead of throwing. */
  async function list(): Promise<void> {
    try {
      const result = await client.call<{ projects: ProjectSummary[] }>("canvas.project.list", {});
      projects.value = Array.isArray(result?.projects) ? result.projects : [];
      listError.value = null;
    } catch (e) {
      listError.value = errorText(e);
    }
  }
  async function open(id: string): Promise<void> {
    const ticket = ++opening;
    const next = await client.call<CanvasProjectState>("canvas.project.get", { id });
    if (ticket !== opening) return;
    if (state.value?.project.id !== next.project.id) { threads.value = []; threadsError.value = null; queuedReason.value = {}; findings.value = []; findingsError.value = null; }
    // What was known of an agent already is no news of it.
    const known = attachments.value;
    attachments.value = (next.attachments ?? []).map(a => ({ ...a, seenMs: known.find(k => k.projectId === a.projectId && k.view === a.view && k.attachedAt === a.attachedAt && k.lastSeenAt === a.lastSeenAt)?.seenMs ?? Date.now() }));
    state.value = next;
  }
  /** Reads the open project's run and build runs again (`run`, `builds` in canvas.project.get), keeping the rest of the state. A failure keeps what was shown. */
  async function refreshRun(): Promise<void> {
    const id = state.value?.project.id;
    if (!id) return;
    try {
      const next = await client.call<CanvasProjectState>("canvas.project.get", { id });
      const current = state.value;
      if (current?.project.id !== id) return;
      // The build runs too: the Build tab shows how a board's build run stands.
      const same = JSON.stringify(current.run ?? null) === JSON.stringify(next.run ?? null) && JSON.stringify(current.builds ?? []) === JSON.stringify(next.builds ?? []);
      if (!same) state.value = { ...current, run: next.run ?? null, builds: next.builds ?? [] };
    } catch { /* the next run event reads it again */ }
  }
  /** Adopt a state a write returned (settled, without preview_base). */
  const adopt = (next: ProjectState) => {
    const current = state.value;
    if (!current || next?.project?.id !== current.project.id) return;
    state.value = { ...next, preview_base: current.preview_base };
  };
  /** A write that takes expect_rev; failures land in `message` instead of throwing. */
  async function write(op: string, params: Keyed): Promise<boolean> {
    const current = state.value;
    if (!current) return false;
    message.value = null;
    try {
      adopt(await client.call<ProjectState>(op, { id: current.project.id, ...params, expect_rev: current.project.rev }));
      return true;
    } catch (e) {
      if (errorCode(e) === "conflict" && isFindingsGate(e)) {
        // Not a stale revision: nothing to refetch. The service's reason names the findings (a plugin's words are attributed to it there).
        message.value = errorText(e);
      } else if (errorCode(e) === "conflict") {
        message.value = CONFLICT_MESSAGE;
        try { await open(current.project.id); } catch (again) { message.value = `${CONFLICT_MESSAGE} ${errorText(again)}`; }
      } else {
        message.value = errorText(e);
      }
      return false;
    }
  }
  /** Changes a board's index entry. A conflict refetches the project and says so in `message`. */
  async function setBoard(board: string, patch: BoardPatch): Promise<void> { await write("canvas.board.set", { board, ...patch }); }
  /** Writes a recorded revision back to the board's file as a new revision. */
  const restore = (board: string, hash: string) => write("canvas.board.restore", { board, hash });
  async function revisions(board: string, view?: string): Promise<RevisionRow[]> {
    const current = state.value;
    if (!current) return [];
    const result = await client.call<{ revisions: RevisionRow[] }>("canvas.board.revisions", { id: current.project.id, board, ...(view ? { view } : {}) });
    return Array.isArray(result?.revisions) ? result.revisions : [];
  }
  /** Opens (registers) a project folder by absolute path and returns its id. A Claude Design export needs a mode: read-only, or import a copy (whose id is returned). */
  async function openFolder(path: string, mode?: "read_only" | "import"): Promise<string> {
    const opened = await client.call<ProjectState>("canvas.project.open", { path, ...(mode ? { mode } : {}) });
    return opened.project.id;
  }

  /** Adopts threads the service returned: never an older revision than the one held. */
  function adoptThreads(next: Thread[]): void {
    const held = new Map(threads.value.map(t => [t.id, t])), own = state.value?.project.id;
    for (const t of next) if (t.projectId === own && t.rev >= (held.get(t.id)?.rev ?? 0)) held.set(t.id, t);
    threads.value = [...held.values()];
  }
  async function readThreads(id: string): Promise<void> {
    const list: Thread[] = [];
    for (;;) {
      const after = list.at(-1)?.id;
      const page = await client.call<{ threads: Thread[]; more: boolean }>("canvas.comment.list", { id, ...(after ? { after } : {}) });
      list.push(...page.threads);
      if (!page.more || !page.threads.length) break;
    }
    if (state.value?.project.id !== id) return;
    // The service's order, then threads written since the read began; none is ever deleted.
    const held = new Map(threads.value.map(t => [t.id, t]));
    const read = list.map(t => { const h = held.get(t.id); held.delete(t.id); return h && h.rev > t.rev ? h : t; });
    threads.value = [...read, ...held.values()];
    threadsError.value = null;
  }
  let reading: Promise<void> | null = null, readAgain = false;
  /** Reads the open project's threads. Asked again meanwhile, it reads once more at the end. A failure lands in `threadsError`. */
  function refreshThreads(): Promise<void> {
    if (reading) { readAgain = true; return reading; }
    return reading = (async () => {
      do {
        readAgain = false;
        const id = state.value?.project.id;
        if (!id) break;
        try { await readThreads(id); } catch (e) { threadsError.value = errorText(e); }
      } while (readAgain);
    })().finally(() => { reading = null; });
  }
  const commentProblem = (op: string, e: unknown): string => {
    const said = errorText(e);
    if (REQUEST_LOST.test(said)) return "The service could not be reached. Try again.";
    return op === "canvas.comment.add" && /^unknown board /.test(said) ? "This board is no longer on the canvas. Your text is kept for another board." : said;
  };
  /** Comments whose save failed, by what they say and where: saved again they carry the same id, so one that did arrive is stored once. */
  const unsure = new Map<string, string>();
  async function writeOnce(op: string, params: Keyed, what: unknown[]): Promise<CommentResult> {
    const key = JSON.stringify([op, ...what]), request_id = unsure.get(key) ?? globalThis.crypto?.randomUUID?.() ?? `${Date.now()}-${Math.random()}`;
    unsure.set(key, request_id);
    const result = await commentWrite(op, { ...params, request_id });
    if (result.ok) unsure.delete(key);
    return result;
  }
  /** A comment write: what it returns is shown, and a failure is returned, not thrown, so no text is lost. */
  async function commentWrite(op: string, params: Keyed): Promise<CommentResult> {
    try {
      const r = await client.call<{ thread?: Thread; threads?: Thread[]; batch?: Batch; batches?: Batch[] }>(op, params);
      const batches = r.batches ?? (r.batch ? [r.batch] : []), shown = params.id === undefined || params.id === state.value?.project.id;
      if (batches.length && shown) {
        const reasons = { ...queuedReason.value };
        for (const b of batches) if (b.error) reasons[b.view] = b.error; else delete reasons[b.view];
        queuedReason.value = reasons;
      }
      adoptThreads([...(r.threads ?? []), ...(r.thread ? [r.thread] : [])]);
      return { ok: true, thread: r.thread, batches };
    } catch (e) {
      if (errorCode(e) === "not_allowed" && typeof params.thread === "string" && op === "canvas.comment.setState") refused.value = new Set([...refused.value, params.thread]);
      if (errorCode(e) !== "conflict" || params.expect_rev === undefined) return { ok: false, message: commentProblem(op, e) };
      await refreshThreads();
      return { ok: false, message: THREAD_CONFLICT_MESSAGE };
    }
  }
  const projectParam = () => ({ id: state.value?.project.id });
  const addComment = (anchor: Anchor, text: string) => writeOnce("canvas.comment.add", { ...projectParam(), anchor, text }, [state.value?.project.id, anchor, text]);
  const replyTo = (t: Thread, text: string) => writeOnce("canvas.comment.reply", { thread: t.id, text, expect_rev: t.rev }, [t.id, text]);
  const setThreadState = (t: Thread, to: "open" | "resolved") => commentWrite("canvas.comment.setState", { thread: t.id, state: to, expect_rev: t.rev });
  /** Sends the person's drafts, of the open project unless `project` says; `newAgent` starts a task for them instead of using the attached agent. */
  const sendComments = (o: { project?: string; view?: string; threads?: string[]; newAgent?: boolean } = {}) =>
    commentWrite("canvas.comment.send", { ...(o.project ? { id: o.project } : projectParam()), ...(o.view ? { view: o.view } : {}), ...(o.threads ? { threads: o.threads } : {}), ...(o.newAgent ? { new_agent: true } : {}) });
  async function setSendMode(mode: SendMode): Promise<CommentResult> {
    try {
      adopt(await client.call<ProjectState>("canvas.project.set", { ...projectParam(), send_mode: mode }));
      return { ok: true };
    } catch (e) { return { ok: false, message: commentProblem("canvas.project.set", e) }; }
  }

  /** Reads the open project's findings. A failure lands in `findingsError`. */
  async function readFindings(): Promise<void> {
    const id = state.value?.project.id;
    if (!id) return;
    try {
      const result = await client.call<{ findings: Finding[] }>("canvas.finding.list", { id });
      if (state.value?.project.id !== id) return;
      findings.value = Array.isArray(result?.findings) ? result.findings : [];
      findingsError.value = null;
    } catch (e) { findingsError.value = errorText(e); }
  }
  /** Reads which canvas kinds exist and which are on. A failure keeps the last good list and says why in `kindsError`; only a service without the operation leaves `kinds` null. */
  async function readKinds(): Promise<void> {
    try {
      const result = await client.call<{ kinds: KindInfo[] }>("canvas.kind.list", {});
      kinds.value = Array.isArray(result?.kinds) ? result.kinds : null;
      kindsError.value = null;
    } catch (e) {
      if (errorCode(e) === "unknown_op") { kinds.value = null; kindsError.value = null; }
      else kindsError.value = errorText(e);
    }
  }
  /** The person's override: marks the board ready although block findings are open. Kept by the service for this content only. */
  const overrideReady = (board: string) => write("canvas.board.set", { board, status: "ready", override_findings: true });

  /** One plugin tool called as the person. Its words are data; a failure throws with the plugin's own message. */
  async function callTool(plugin: string, tool: string, input: Keyed): Promise<string> {
    const result = await client.call<PluginToolResult>("plugin.tool.call", { plugin, tool, input });
    const out = (result?.content ?? []).map(part => String(part?.text ?? "")).join("\n");
    if (result?.isError) throw new Error(out || `${tool} failed`);
    return out;
  }
  /** Reads again which kinds are on, which kinds answer for the open project (`check_kinds`) and its findings. One read runs at a time; a request made meanwhile makes it run once more. */
  let refreshing: Promise<void> | null = null, again = false;
  function refreshChecks(): Promise<void> {
    if (refreshing) { again = true; return refreshing; }
    const run = (async () => {
      do {
        again = false;
        const id = state.value?.project.id;
        if (!id) return;
        await readKinds();
        try {
          const next = await client.call<CanvasProjectState>("canvas.project.get", { id });
          const current = state.value;
          if (current?.project.id === id) state.value = { ...current, check_kinds: next.check_kinds };
        } catch { /* the next event reads it again */ }
        await readFindings();
      } while (again);
    })().finally(() => { refreshing = null; });
    refreshing = run;
    return run;
  }
  /** The check plugin of the open project's own kind (`check_kinds`) that is on; with none named, the first that is on. */
  const systemKind = () => {
    const own = state.value?.check_kinds;
    const on = kinds.value?.filter(k => k.enabled) ?? [];
    return (own?.length ? on.find(k => own.includes(k.kind)) ?? null : on[0]) ?? null;
  };
  const systemPlugin = () => systemKind()?.plugin ?? null;
  const notOn = () => {
    const own = state.value?.check_kinds;
    const named = kinds.value?.find(k => own?.includes(k.kind)) ?? kinds.value?.[0];
    return new Error(`${named?.title ?? "This kind"} is not turned on`);
  };
  /** The design system of the open project, or null when it has none. */
  async function readSystem(): Promise<SystemView | null> {
    const plugin = systemPlugin(), id = state.value?.project.id;
    if (!plugin || !id) throw notOn();
    const parsed = JSON.parse(await callTool(plugin, "system-read", { project: id })) as { system: SystemView | null };
    return parsed.system ?? null;
  }
  /** Creates the design system (or, with `force`, extracts it again from its source). `plugin` defaults to the one that is on. */
  async function initSystem(mode: "create" | "extract", force = false, plugin: string | null = systemPlugin()): Promise<void> {
    const id = state.value?.project.id;
    if (!plugin || !id) throw notOn();
    await callTool(plugin, "system-init", { project: id, mode, ...(force ? { force: true } : {}) });
  }
  /** The latest comparison of a board with the screen built from it (null when there is none), and the last verify that failed before a result (null when none did). A failure throws. */
  async function readCompared(board: Pick<BoardState, "id" | "view">): Promise<{ compared: Compared | null; attempt: Attempt | null }> {
    const id = state.value?.project.id;
    if (!id) return { compared: null, attempt: null };
    const got = await client.call<{ compared?: Compared; attempt?: Attempt }>("canvas.board.get", { id, board: board.id, view: board.view });
    return { compared: got?.compared ?? null, attempt: got?.attempt ?? null };
  }
  /**
   * The two pictures of a comparison as blobs, read through the API client like every other call (the desktop page cannot load the
   * service's address in an image, and its policy allows `blob:`). The caller makes object URLs from them and revokes those.
   */
  async function readPictures(board: Pick<BoardState, "id" | "view">): Promise<{ ids: { built: string | null; board: string | null }; built: Blob | null; board: Blob | null }> {
    const id = state.value?.project.id;
    const none = { ids: { built: null, board: null }, built: null, board: null };
    if (!id) return none;
    // One picture per call, so each answer stays within the service's budget for one response.
    type Got = { compared?: { shots?: { built: string | null; board: string | null } | null; pictures?: { built: string | null; board: string | null } } };
    const read = (role: "built" | "board") => client.call<Got>("canvas.board.get", { id, board: board.id, view: board.view, pictures: role });
    const [built, boardPicture] = await Promise.all([read("built"), read("board")]);
    const shots = built?.compared?.shots;
    // Both answers must be of the same run: a later run between the two calls shows none until the next read.
    if (!shots || boardPicture?.compared?.shots?.built !== shots.built || boardPicture?.compared?.shots?.board !== shots.board) return none;
    const blob = (b64: string | null | undefined): Blob | null => {
      if (!b64) return null;
      try { const bin = atob(b64), bytes = new Uint8Array(bin.length); for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i); return new Blob([bytes], { type: "image/png" }); } catch { return null; }
    };
    return { ids: { built: shots.built, board: shots.board }, built: blob(built.compared?.pictures?.built), board: blob(boardPicture.compared?.pictures?.board) };
  }
  /** Hands boards off and starts a build run, as the person. A failure throws with the service's own words. */
  async function buildBoards(boards: string[]): Promise<BuildStarted> {
    const id = state.value?.project.id;
    if (!id) throw new Error("No project is open");
    return client.call<BuildStarted>("canvas.kind.build", { id, boards });
  }
  /** Checks the board again, now: best effort, the findings arrive as events. */
  function recheck(board: string): void {
    const id = state.value?.project.id;
    if (id) void Promise.resolve().then(() => client.call("canvas.check.run", { id, board })).catch(() => { /* the next change to the board checks it again */ });
  }
  /** Starts the kind's workflow for a brief (the person only; the service picks the project folder). A refusal throws with its code and words. */
  const startKind = (params: StartParams) => client.call<StartedRun>("canvas.kind.start", params);
  const previewKind = (kind: string) => client.call<KindPreview>("canvas.kind.enable", { kind, preview: true });
  /** What a kind change did is known from the answer: a later failed read does not undo it. */
  const setEnabled = (kind: string, enabled: boolean) => { if (kinds.value) kinds.value = kinds.value.map(k => k.kind === kind ? { ...k, enabled } : k); };
  /** The service refused a start because the kind is off: believe it over the list read earlier. */
  const markKindOff = (kind: string) => setEnabled(kind, false);
  async function enableKind(kind: string): Promise<void> { await client.call("canvas.kind.enable", { kind }); setEnabled(kind, true); await refreshChecks(); }
  async function disableKind(kind: string): Promise<void> { await client.call("canvas.kind.disable", { kind }); setEnabled(kind, false); findings.value = []; await refreshChecks(); }

  function applyEvent(e: ApiEvent): void {
    const data = entityData(e.data);
    if (!data) return;
    const current = state.value;
    // A plugin turned on or off, or a project's own kind changed: the Findings and System tabs follow, with no reload.
    if (e.type === "plugin") { if (current && kinds.value !== null) void refreshChecks(); return; }
    if (e.type === "canvas_comment") {
      if (!current || data.projectId !== current.project.id || typeof data.id !== "string") return;
      const held = threads.value.find(t => t.id === data.id);
      if (held && held.rev >= Number(data.rev)) return;
      // Events leave out what the person has not sent: only a whole thread is shown as it came.
      if (held && Array.isArray(data.comments) && isObj(data.anchor) && !("unsent" in data)) adoptThreads([data as unknown as Thread]);
      else void refreshThreads();
      return;
    }
    if (e.type === "canvas_finding") {
      if (!current) return;
      const own = current.project.id, id = typeof data.id === "string" ? data.id : "";
      // The removed form names the board in its id: `<project>/<view>/<board>`.
      const named = id.startsWith(`${own}/`) ? id.slice(own.length + 1) : "", cut = named.lastIndexOf("/");
      const view = data.removed === true ? (cut > 0 ? named.slice(0, cut) : null) : typeof data.view === "string" && data.projectId === own ? data.view : null;
      const board = data.removed === true ? (cut > 0 ? named.slice(cut + 1) : null) : typeof data.board === "string" ? data.board : null;
      if (view === null || board === null) return;
      const rest = findings.value.filter(f => !(f.view === view && f.board === board));
      findings.value = data.removed === true || !Array.isArray(data.findings) ? rest : [...rest, ...(data.findings as Finding[]).filter(f => f.projectId === own)];
      return;
    }
    if (e.type === "canvas_attachment") {
      if (!current) return;
      const own = current.project.id;
      // Like a board's, the event's data may be the bare value, without the entity's id.
      const view = data.projectId === own && typeof data.view === "string" ? data.view : typeof data.id === "string" && data.id.startsWith(`${own}/`) ? data.id.slice(own.length + 1) : null;
      if (view === null) return;
      const rest = attachments.value.filter(a => a.view !== view);
      attachments.value = data.removed === true ? rest : [...rest, { ...data as unknown as PublicAttachment, seenMs: Date.now() }];
      return;
    }
    if (e.type === "canvas_board") {
      if (!current) return;
      const own = current.project.id;
      if (data.removed === true) {
        const id = typeof data.id === "string" ? data.id : "";
        if (!id.startsWith(`${own}/`)) return;
        const key = id.slice(own.length + 1);
        const boards = current.boards.filter(b => boardKey(b) !== key);
        if (boards.length !== current.boards.length) state.value = { ...current, boards };
        return;
      }
      if (data.projectId !== own || typeof data.id !== "string" || typeof data.view !== "string") return;
      const { projectId: _project, ...rest } = data;
      const board = rest as unknown as BoardState, key = boardKey(board);
      const at = current.boards.findIndex(b => boardKey(b) === key);
      const boards = at < 0 ? [...current.boards, board] : current.boards.map((b, i) => i === at ? board : b);
      state.value = { ...current, boards };
      return;
    }
    if (e.type === "canvas_project") {
      const id = typeof data.id === "string" ? data.id : null;
      if (!id) return;
      if (data.removed === true) {
        projects.value = projects.value.filter(p => p.id !== id);
        if (current?.project.id === id) state.value = null;
        return;
      }
      const summary: ProjectSummary = {
        id, name: String(data.name ?? ""), root: String(data.root ?? ""), rev: Number(data.rev ?? 0),
        boards: Number(data.boards ?? 0), index_error: typeof data.index_error === "string" ? data.index_error : null,
        ...(typeof data.ready === "number" ? { ready: data.ready } : {}), ...(typeof data.approved === "number" ? { approved: data.approved } : {}),
        ...(data.read_only === true ? { read_only: true } : {}),
      };
      // Events can arrive out of order across service threads: an older revision than the one
      // held is stale and ignored (ruling R21).
      const at = projects.value.findIndex(p => p.id === id);
      if (at >= 0 && summary.rev < projects.value[at]!.rev) return;
      // A project opened elsewhere (another window, an agent) joins the list live.
      projects.value = at >= 0 ? projects.value.map((p, i) => i === at ? summary : p) : [...projects.value, summary];
      if (current?.project.id === id) {
        if (summary.rev < current.project.rev) return;
        if (kinds.value !== null) void refreshChecks();
        // A gap means project events were missed: refetch the whole state rather than patch it.
        if (summary.rev > current.project.rev + 1) { void open(id).catch(() => { /* the next event or reconnect refetches */ }); return; }
        state.value = {
          ...current,
          project: { ...current.project, name: summary.name, root: summary.root || current.project.root, rev: summary.rev, indexError: summary.index_error,
            ...(data.send_mode === "batch" || data.send_mode === "immediate" ? { sendMode: data.send_mode } : {}) },
          ...(Array.isArray(data.views) ? { views: data.views as ProjectState["views"] } : {}),
          ...(Array.isArray(data.sections) ? { sections: data.sections as ProjectState["sections"] } : {}),
          ...("branch" in data ? { branch: typeof data.branch === "string" ? data.branch : null } : {}),
        };
      }
    }
  }

  return {
    threads, threadsError, attachments, queuedReason, refused, refreshThreads, addComment, replyTo, setThreadState, sendComments, setSendMode,
    findings, findingsError, readFindings, kinds, kindsError, readKinds, overrideReady, readSystem, initSystem, recheck, readCompared, readPictures, buildBoards, previewKind, enableKind, disableKind, startKind, markKindOff,
    projects, state, message, listError, list, open, refreshRun, setBoard, restore, revisions, openFolder, applyEvent,
  };
}
export type CanvasStore = ReturnType<typeof canvasStore>;
