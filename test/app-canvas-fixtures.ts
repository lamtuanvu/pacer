/** Canvas project fixtures shared by the canvas store and page tests. */
import type { BoardState, ProjectState } from "../src/canvas/scan";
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
