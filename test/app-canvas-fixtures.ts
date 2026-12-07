/** Canvas project fixtures shared by the canvas store and page tests. */
import type { BoardState, ProjectState } from "../src/canvas/scan";
import type { Thread } from "../src/canvas/comments";
import type { PublicAttachment } from "../src/canvas/attach";
import type { CanvasProjectState } from "../app/src/data/canvas";

export const PROJECT_ID = "cnv_abcdefghij";
export const OTHER_ID = "cnv_zyxwvutsrq";

export function boardState(id: string, over: Partial<BoardState> = {}): BoardState {
  return { id, file: `${id}.html`, title: id, x: 0, y: 0, w: 1200, h: 800, status: "draft", view: "base", hash: "a".repeat(64), incoming: false, ...over };
}

export function projectState(over: { boards?: BoardState[]; rev?: number; indexError?: string | null; id?: string; viewState?: "ok" | "missing"; sections?: ProjectState["sections"]; branch?: string | null } = {}): CanvasProjectState {
  const id = over.id ?? PROJECT_ID;
  const state: ProjectState = {
    project: { id, root: "/tmp/acme/design/signup-flow", repo: "/tmp/acme", relPath: "design/signup-flow", name: "Sign-up flow", token: "tok", rev: over.rev ?? 3, openedAt: 1, indexError: over.indexError ?? null, indexHash: null, commonDir: null, sendMode: "batch" },
    views: [{ projectId: id, view: "base", root: "/tmp/acme/design/signup-flow", taskId: null, state: over.viewState ?? "ok" }],
    boards: over.boards ?? [
      boardState("sign-in-a", { title: "Sign in · A", section: "sign-in", status: "ready" }),
      boardState("pricing", { title: "Pricing", x: 1280, status: "approved" }),
    ],
    sections: over.sections ?? [],
    branch: over.branch ?? null,
  };
  return { ...state, preview_base: `/canvas-preview/tok/` };
}

/** A comment thread with one comment by the person. */
export function thread(id: string, text: string, over: Omit<Partial<Thread>, "anchor"> & { anchor?: Partial<Thread["anchor"]> } = {}): Thread {
  const { anchor, ...rest } = over;
  return { id, projectId: PROJECT_ID, state: "open", delivery: "draft", rev: 0, createdAt: 1000, updatedAt: 1000,
    comments: [{ id: `ccm_${id}`, threadId: id, author: "human", text, at: 1000 }],
    ...rest, anchor: { board: "sign-in-a", view: "base", file: "sign-in-a.html", boardX: 100, boardY: 100, ...anchor } };
}
export function attachment(over: Partial<PublicAttachment> = {}): PublicAttachment {
  return { projectId: PROJECT_ID, view: "base", kind: "session", ref: "external:codex:s1", participant: "external:codex:s1", hookFamily: "codex", taskId: null,
    attachedAt: 1, lastSeenAt: 1, waitingUntil: null, stale: false, holder: null, waiting: false, ...over };
}

export type Call = { op: string; params: Record<string, unknown> };
export type Handler = (params: Record<string, unknown>) => unknown;

/** A fake ApiClient: each op answers from `handlers`, and every call is recorded. */
export function fakeClient(handlers: Record<string, Handler>) {
  const calls: Call[] = [];
  return {
    calls,
    client: {
      async call<T>(op: string, params: unknown = {}): Promise<T> {
        calls.push({ op, params: params as Record<string, unknown> });
        const handler = handlers[op];
        if (!handler) throw Object.assign(new Error(`unexpected op ${op}`), { code: "unknown_op" });
        return await handler(params as Record<string, unknown>) as T;
      },
    },
  };
}
