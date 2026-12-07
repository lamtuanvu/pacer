/** The canvas screen's data: the project list, the open project's state, live entity events and writes with expect_rev. */
import type { ApiClient } from "../../../src/api/client-types";
import type { ApiEvent } from "../../../src/api/protocol";
import type { BoardState, ProjectState } from "../../../src/canvas/scan";
import type { BoardStatus } from "../../../src/canvas/schema";
import type { RevisionRow } from "../../../src/canvas/store";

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
export type CanvasProjectState = ProjectState & { preview_base: string };
/** The fields canvas.board.set changes; null clears an optional one. */
export interface BoardPatch {
  title?: string; x?: number; y?: number; w?: number; h?: number;
  section?: string | null; viewport?: "phone" | "tablet" | "desktop" | null; status?: BoardStatus; variant_of?: string | null;
}
export type CanvasClient = Pick<ApiClient, "call">;

export const CONFLICT_MESSAGE = "The canvas changed while you were working. It now shows the latest version; make your change again.";

type Keyed = Record<string, unknown>;
const isObj = (v: unknown): v is Keyed => typeof v === "object" && v !== null && !Array.isArray(v);
const boardKey = (b: Pick<BoardState, "view" | "id">) => `${b.view}/${b.id}`;
const errorCode = (e: unknown): string | undefined => isObj(e) && typeof e.code === "string" ? e.code : undefined;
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
    if (ticket === opening) state.value = next;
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
      if (errorCode(e) === "conflict") {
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

  function applyEvent(e: ApiEvent): void {
    const data = entityData(e.data);
    if (!data) return;
    const current = state.value;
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
          project: { ...current.project, name: summary.name, root: summary.root || current.project.root, rev: summary.rev, indexError: summary.index_error },
          ...(Array.isArray(data.views) ? { views: data.views as ProjectState["views"] } : {}),
          ...(Array.isArray(data.sections) ? { sections: data.sections as ProjectState["sections"] } : {}),
          ...("branch" in data ? { branch: typeof data.branch === "string" ? data.branch : null } : {}),
        };
      }
    }
  }

  return { projects, state, message, listError, list, open, setBoard, restore, revisions, openFolder, applyEvent };
}
export type CanvasStore = ReturnType<typeof canvasStore>;
