/** The canvas screen's data: the project list, the open project's state, live entity events and writes with expect_rev. */
import type { ApiClient } from "@pacer/view-model/wire/api";
import type { ApiEvent } from "@pacer/view-model/wire/api";
import type { Anchor } from "@pacer/view-model/canvas/anchor";
import type { PublicAttachment } from "@pacer/view-model/wire/canvas";
import type { Thread } from "@pacer/view-model/wire/canvas";
import type { Batch } from "@pacer/view-model/wire/canvas";
import type { BoardState, ProjectState } from "@pacer/view-model/wire/canvas";
import type { BoardStatus } from "@pacer/view-model/wire/canvas";
import type { RevisionRow, SendMode } from "@pacer/view-model/wire/canvas";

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
export interface ProjectSummary { id: string; name: string; root: string; rev: number; boards: number; index_error: string | null }
/** canvas.project.get: the project state plus the token path its boards are served under. */
export type CanvasProjectState = ProjectState & { preview_base: string; attachments?: PublicAttachment[] };
/** An attached agent, and when this page last heard of it (ms): the service renews a waiting one every 30 s. */
export type SeenAttachment = PublicAttachment & { seenMs: number };
/** How a comment write went; `message` says why it did not. */
export interface CommentResult { ok: boolean; message?: string; thread?: Thread; batches?: Batch[] }
/** The fields canvas.board.set changes; null clears an optional one. */
export interface BoardPatch {
  title?: string; x?: number; y?: number; w?: number; h?: number;
  section?: string | null; viewport?: "phone" | "tablet" | "desktop" | null; status?: BoardStatus; variant_of?: string | null;
}
export type CanvasClient = Pick<ApiClient, "call">;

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
    if (state.value?.project.id !== next.project.id) { threads.value = []; threadsError.value = null; queuedReason.value = {}; }
    // What was known of an agent already is no news of it.
    const known = attachments.value;
    attachments.value = (next.attachments ?? []).map(a => ({ ...a, seenMs: known.find(k => k.projectId === a.projectId && k.view === a.view && k.attachedAt === a.attachedAt && k.lastSeenAt === a.lastSeenAt)?.seenMs ?? Date.now() }));
    state.value = next;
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
  /** Opens (registers) a project folder by absolute path and returns its id. */
  async function openFolder(path: string): Promise<string> {
    const opened = await client.call<ProjectState>("canvas.project.open", { path });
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

  function applyEvent(e: ApiEvent): void {
    const data = entityData(e.data);
    if (!data) return;
    const current = state.value;
    if (e.type === "canvas_comment") {
      if (!current || data.projectId !== current.project.id || typeof data.id !== "string") return;
      const held = threads.value.find(t => t.id === data.id);
      if (held && held.rev >= Number(data.rev)) return;
      // Events leave out what the person has not sent: only a whole thread is shown as it came.
      if (held && Array.isArray(data.comments) && isObj(data.anchor) && !("unsent" in data)) adoptThreads([data as unknown as Thread]);
      else void refreshThreads();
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
      };
      // Events can arrive out of order across service threads: an older revision than the one
      // held is stale and ignored (ruling R21).
      const at = projects.value.findIndex(p => p.id === id);
      if (at >= 0 && summary.rev < projects.value[at]!.rev) return;
      // A project opened elsewhere (another window, an agent) joins the list live.
      projects.value = at >= 0 ? projects.value.map((p, i) => i === at ? summary : p) : [...projects.value, summary];
      if (current?.project.id === id) {
        if (summary.rev < current.project.rev) return;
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
    projects, state, message, listError, list, open, setBoard, restore, revisions, openFolder, applyEvent,
  };
}
export type CanvasStore = ReturnType<typeof canvasStore>;
