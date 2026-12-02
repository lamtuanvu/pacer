import { expect, test } from "bun:test";
import { act } from "preact/test-utils";
import type { BrowserApi } from "../app/src/data/api";
import { initialState } from "../app/src/data/store";
import { resetWorkspaceDismissForTests, WorkspaceList } from "../app/src/screens/workspace/WorkspaceList";
import { TaskContext } from "../app/src/screens/task-shared";
import { WorkspaceIdentity } from "../app/src/workspace/state";
import type { ClientTask } from "../src/view-model/snapshot";
import { domText, installDom, mount, tick, unmount } from "./app-setup-health-dom";

type Node = any;
const all = (root: Node): Node[] => root.childNodes.filter((n: Node) => n.nodeType === 1).flatMap((n: Node) => [n, ...all(n)]);
const click = (node: Node) => node.click("click");
function fire(node: Node, type: string) {
  const ev = { type, bubbles: true, cancelable: true, defaultPrevented: false, target: node, currentTarget: node, preventDefault() { ev.defaultPrevented = true; }, stopPropagation() {} };
  (node.l?.[`${type}false`] ?? node.l?.[`${type}true`] ?? node.l?.[type] ?? node._listeners?.[type])?.call(node, ev);
}
async function dismissViaMore(nodes: () => Node[], title: string) {
  const more = nodes().find(n => n.getAttribute?.("aria-label") === `More actions for ${title}`);
  expect(more).toBeTruthy();
  await act(async () => { click(more!); await tick(); });
  const item = nodes().find(n => n.getAttribute?.("role") === "menuitem" && /Dismiss/.test(domText(n)));
  expect(item).toBeTruthy();
  await act(async () => { click(item!); await tick(); await tick(); });
}

function stubBrowserApis(dom: ReturnType<typeof installDom>) {
  const Observer = class { observe() {} unobserve() {} disconnect() {} };
  const previous = {
    ResizeObserver: (globalThis as { ResizeObserver?: unknown }).ResizeObserver,
    cancelAnimationFrame: (globalThis as { cancelAnimationFrame?: unknown }).cancelAnimationFrame,
  };
  (globalThis as { ResizeObserver: unknown }).ResizeObserver = Observer;
  (globalThis as { cancelAnimationFrame: unknown }).cancelAnimationFrame = () => {};
  const win = (globalThis as unknown as { window?: Record<string, unknown> }).window;
  if (win) Object.assign(win, { ResizeObserver: Observer, cancelAnimationFrame: () => {} });
  const create = dom.doc.createElement.bind(dom.doc);
  dom.doc.createElement = ((tag: string) => Object.assign(create(tag), {
    getBoundingClientRect: () => ({ top: 0, left: 0, bottom: 28, right: 80, width: 80, height: 28 }),
    offsetLeft: 0,
    offsetTop: 0,
    dataset: {},
  })) as typeof dom.doc.createElement;
  const restore = dom.restore.bind(dom);
  dom.restore = () => {
    try {
      if (previous.ResizeObserver) (globalThis as { ResizeObserver: unknown }).ResizeObserver = previous.ResizeObserver;
      else delete (globalThis as { ResizeObserver?: unknown }).ResizeObserver;
      if (previous.cancelAnimationFrame) (globalThis as { cancelAnimationFrame: unknown }).cancelAnimationFrame = previous.cancelAnimationFrame;
      else delete (globalThis as { cancelAnimationFrame?: unknown }).cancelAnimationFrame;
    } finally {
      restore();
    }
  };
}

async function openList(options: {
  tasks?: ClientTask[];
  selecting?: boolean;
  selected?: string;
  onClearSelection?: () => void;
  onRestoreSelection?: (id: string) => void;
} = {}) {
  resetWorkspaceDismissForTests();
  const dom = installDom();
  stubBrowserApis(dom);
  const now = Math.floor(Date.now() / 1000);
  const tasks = options.tasks ?? [
    { id: "stop", goal: "Stopped task", title: "Stopped task", state: "failed", executor: "codex", updatedAt: now - 120, rev: 2, host: null, repo: { key: "r", label: "acme/api", path: "/tmp" } },
    { id: "done", goal: "Done task", title: "Done task", state: "done", executor: "claude", updatedAt: now - 180, rev: 3, host: null, repo: { key: "r", label: "acme/api", path: "/tmp" }, review: { accepted: true, kind: null, note: null, at: now } },
  ] as ClientTask[];
  const api = {
    call: async (op: string) => {
      if (op === "task.get") return { ...tasks[0], attempts: [], work: false };
      if (op === "dispatch.tree") return { nodes: [], totals: { tokens: null } };
      return {};
    },
  } as unknown as BrowserApi;
  const state = {
    ...initialState(),
    connected: true,
    snapshot: { ...(initialState().snapshot as object), tasks, attention: [] } as never,
    features: { readModel: true, ops: new Set(["task.dismiss", "task.stop", "task.get", "dispatch.tree"]) },
  };
  await mount(dom, (
    <WorkspaceIdentity.Provider value={`test-list-${Math.random().toString(36).slice(2)}`}>
      <TaskContext.Provider value={{ state, api }}>
        <WorkspaceList
          query={{ repo: null, scope: null }}
          tasks={tasks}
          work={[]}
          attention={[]}
          details={new Map()}
          agents={[]}
          shells={[]}
          expanded={{}}
          selected={options.selected}
          onClearSelection={options.onClearSelection}
          onRestoreSelection={options.onRestoreSelection}
          activePanel=""
          membersFor={() => []}
          shellFor={() => false}
          onSelect={() => {}}
          onToggle={() => {}}
          onSession={() => {}}
          onShell={() => {}}
          onAgent={() => {}}
          onAttempt={() => {}}
          onReloadHistory={() => {}}
        />
      </TaskContext.Provider>
    </WorkspaceIdentity.Provider>
  ));
  await act(async () => { await tick(); await tick(); });
  if (options.selecting) {
    const select = all(dom.container).find(n => n.localName === "button" && /^Select$/.test(domText(n).trim()));
    expect(select).toBeTruthy();
    await act(async () => { click(select!); await tick(); await tick(); });
  }
  return { dom, all: () => all(dom.container) };
}

test("card more menu lives on the title row and offers Retry/Dismiss/Open result", async () => {
  const { dom, all: nodes } = await openList();
  const moreStopped = nodes().find(n => n.getAttribute?.("aria-label") === "More actions for Stopped task");
  expect(moreStopped).toBeTruthy();
  const card = nodes().find(n => String(n.getAttribute?.("class") || "").includes("pc-workspace-card")
    && all(n).some(child => child === moreStopped || child.contains?.(moreStopped)));
  expect(card).toBeTruthy();
  const row = all(card!).find(n => String(n.getAttribute?.("class") || "").includes("pc-workspace-card__row"));
  const footer = all(card!).find(n => String(n.getAttribute?.("class") || "").includes("pc-workspace-card__footer"));
  expect(row).toBeTruthy();
  expect(footer).toBeTruthy();
  expect(all(row!).some(n => n === moreStopped || n.contains?.(moreStopped))).toBe(true);
  expect(all(footer!).some(n => n === moreStopped || n.contains?.(moreStopped))).toBe(false);
  expect(all(footer!).some(n => /Dismiss/.test(n.getAttribute?.("aria-label") || ""))).toBe(false);
  expect(String(all(row!).find(n => String(n.getAttribute?.("class") || "").includes("pc-workspace-card__more"))?.getAttribute?.("class") || "")).toContain("pc-workspace-card__more");

  await act(async () => { click(moreStopped!); await tick(); });
  expect(nodes().some(n => n.getAttribute?.("role") === "menuitem" && domText(n).includes("Retry"))).toBe(true);
  expect(nodes().some(n => n.getAttribute?.("role") === "menuitem" && domText(n).includes("Dismiss"))).toBe(true);
  const menu = nodes().find(n => n.getAttribute?.("role") === "menu");
  expect(menu).toBeTruthy();
  expect(String(menu!.getAttribute?.("class") || "")).toContain("pc-action-menu__items");
  const css = await Bun.file(new URL("../app/src/screens/workspace/workspace.css", import.meta.url)).text();
  expect(css).toContain(".pc-workspace-card:has(.pc-action-menu__items){position:relative;z-index:var(--layer-overlay)}");
  expect(css).toMatch(/\.pc-workspace-card__more\{[^}]*flex:\s*none/);
  expect(css).not.toMatch(/\.pc-workspace-card__acts\{/);
  expect(css).not.toMatch(/\.pc-workspace-card__footer\{[^}]*overflow:hidden/);

  const doneToggle = nodes().find(n => n.localName === "button" && /Done/.test(domText(n)) && n.getAttribute?.("aria-expanded") === "false");
  expect(doneToggle).toBeTruthy();
  await act(async () => { click(doneToggle!); await tick(); await tick(); });
  const moreDone = nodes().find(n => n.getAttribute?.("aria-label") === "More actions for Done task");
  expect(moreDone).toBeTruthy();
  await act(async () => { click(moreDone!); await tick(); });
  expect(nodes().some(n => n.getAttribute?.("role") === "menuitem" && domText(n).includes("Open result"))).toBe(true);
  await unmount(dom);
  dom.restore();
});

test("select mode card click toggles selection into the bulk bar", async () => {
  const now = Math.floor(Date.now() / 1000);
  const { dom, all: nodes } = await openList({
    selecting: true,
    tasks: [
      { id: "stop", goal: "Stopped task", title: "Stopped task", state: "failed", executor: "codex", updatedAt: now - 120, rev: 2, host: null, repo: { key: "r", label: "acme/api", path: "/tmp" } },
      { id: "run", goal: "Running task", title: "Running task", state: "running", executor: "codex", updatedAt: now - 10, rev: 4, host: null, repo: { key: "r", label: "acme/api", path: "/tmp" } },
    ] as ClientTask[],
  });
  const card = nodes().find(n => n.getAttribute?.("aria-label") === "Select task: Stopped task");
  expect(card).toBeTruthy();
  await act(async () => { click(card!); await tick(); await tick(); });
  const text = domText(dom.container);
  expect(text).toContain("1 selected");
  expect(text).toContain("Dismiss");
  await unmount(dom);
  dom.restore();
});

test("undo bar keeps a stable focus target after Undo", async () => {
  const { dom, all: nodes } = await openList();
  await dismissViaMore(nodes, "Stopped task");
  const undo = nodes().find(n => n.localName === "button" && domText(n).trim() === "Undo");
  expect(undo).toBeTruthy();
  const select = nodes().find(n => n.localName === "button" && /^Select$|^Cancel$/.test(domText(n).trim()));
  expect(select).toBeTruthy();
  await act(async () => { click(undo!); await tick(); await tick(); });
  expect(dom.doc.activeElement).toBe(select);
  await unmount(dom);
  dom.restore();
});

test("Undo selects the dismissed task again", async () => {
  const seen: string[] = [];
  const { dom, all: nodes } = await openList({ selected: "stop", onClearSelection: () => seen.push("cleared"), onRestoreSelection: id => seen.push(id) });
  await dismissViaMore(nodes, "Stopped task");
  const undo = nodes().find(n => n.localName === "button" && domText(n).trim() === "Undo");
  await act(async () => { click(undo!); await tick(); await tick(); });
  expect(seen).toEqual(["cleared", "stop"]);
  await unmount(dom);
  dom.restore();
});

test("retry tries toggle shows left-aligned Try N · status rows", async () => {
  const now = Math.floor(Date.now() / 1000);
  const { dom, all: nodes } = await openList({
    tasks: [
      {
        id: "orig",
        goal: "Probe reopen",
        title: "Probe reopen",
        state: "failed",
        executor: "cursor",
        updatedAt: now - 2400,
        rev: 1,
        host: null,
        repo: { key: "r", label: "acme/api", path: "/tmp" },
        retriedBy: "retry",
      },
      {
        id: "retry",
        goal: "Probe reopen",
        title: "Probe reopen",
        state: "failed",
        executor: "codex",
        updatedAt: now - 120,
        rev: 2,
        host: null,
        repo: { key: "r", label: "acme/api", path: "/tmp" },
        retryOf: "orig",
      },
    ] as ClientTask[],
  });
  const tries = nodes().find(n => n.localName === "button" && /2 tries/.test(domText(n)));
  expect(tries).toBeTruthy();
  await act(async () => { click(tries!); await tick(); await tick(); });
  const tryRow = nodes().find(n => n.localName === "button" && /Try 1 ·/.test(domText(n)));
  expect(tryRow).toBeTruthy();
  expect(tryRow!.getAttribute("class") || "").toContain("pc-workspace-try");
  expect(domText(tryRow!)).toMatch(/Try 1 · Failed|Try 1 · Stopped|Try 1 · Checks failed/);
  expect(tryRow!.getAttribute("aria-label") || "").toContain("Probe reopen");
  await unmount(dom);
  dom.restore();
});

test("failed attention tasks stay dismissable and empty workspace says No tasks yet", async () => {
  const now = Math.floor(Date.now() / 1000);
  const tasks = [{
    id: "fail",
    goal: "Broken build",
    title: "Broken build",
    state: "failed",
    executor: "codex",
    updatedAt: now - 60,
    rev: 2,
    host: null,
    repo: { key: "r", label: "acme/api", path: "/tmp" },
  }] as ClientTask[];
  const attention = [{
    id: "failed:fail",
    kind: "failed",
    severity: "problem",
    repo: null,
    taskId: "fail",
    title: "Broken build",
    detail: "Executor failed",
    raisedAt: now,
    since: now,
    actions: [],
    notify: "all",
  }] as unknown as import("../src/attention/types").AttentionItem[];
  resetWorkspaceDismissForTests();
  const dom = installDom();
  stubBrowserApis(dom);
  const api = { call: async () => ({}) } as unknown as BrowserApi;
  const state = {
    ...initialState(),
    connected: true,
    snapshot: { ...(initialState().snapshot as object), tasks, attention } as never,
    features: { readModel: true, ops: new Set(["task.dismiss"]) },
  };
  await mount(dom, (
    <WorkspaceIdentity.Provider value={`test-fail-${Math.random().toString(36).slice(2)}`}>
      <TaskContext.Provider value={{ state, api }}>
        <WorkspaceList
          query={{ repo: null, scope: null }}
          tasks={tasks}
          work={[]}
          attention={attention}
          details={new Map()}
          agents={[]}
          shells={[]}
          expanded={{}}
          activePanel=""
          membersFor={() => []}
          shellFor={() => false}
          onSelect={() => {}}
          onToggle={() => {}}
          onSession={() => {}}
          onShell={() => {}}
          onAgent={() => {}}
          onAttempt={() => {}}
          onReloadHistory={() => {}}
        />
      </TaskContext.Provider>
    </WorkspaceIdentity.Provider>
  ));
  await act(async () => { await tick(); await tick(); });
  expect(all(dom.container).some(n => n.getAttribute?.("aria-label") === "More actions for Broken build")).toBe(true);
  await unmount(dom);
  dom.restore();

  resetWorkspaceDismissForTests();
  const emptyDom = installDom();
  stubBrowserApis(emptyDom);
  const emptyState = {
    ...initialState(),
    connected: true,
    snapshot: { ...(initialState().snapshot as object), tasks: [], attention: [] } as never,
    features: { readModel: true, ops: new Set(["task.dismiss"]) },
  };
  await mount(emptyDom, (
    <WorkspaceIdentity.Provider value={`test-empty-${Math.random().toString(36).slice(2)}`}>
      <TaskContext.Provider value={{ state: emptyState, api }}>
        <WorkspaceList
          query={{ repo: null, scope: null }}
          tasks={[]}
          work={[]}
          attention={[]}
          details={new Map()}
          agents={[]}
          shells={[]}
          expanded={{}}
          activePanel=""
          membersFor={() => []}
          shellFor={() => false}
          onSelect={() => {}}
          onToggle={() => {}}
          onSession={() => {}}
          onShell={() => {}}
          onAgent={() => {}}
          onAttempt={() => {}}
          onReloadHistory={() => {}}
        />
      </TaskContext.Provider>
    </WorkspaceIdentity.Provider>
  ));
  await act(async () => { await tick(); await tick(); });
  expect(domText(emptyDom.container)).toContain("No tasks yet");
  expect(domText(emptyDom.container)).not.toContain("No task matches");
  await unmount(emptyDom);
  emptyDom.restore();
});

test("footer CSS no longer clips the ActionMenu with overflow:hidden", async () => {
  const css = await Bun.file(new URL("../app/src/screens/workspace/workspace.css", import.meta.url)).text();
  expect(css).toMatch(/\.pc-workspace-card__footer\{[^}]*min-width:0/);
  expect(css).not.toMatch(/\.pc-workspace-card__footer\{[^}]*overflow:hidden/);
  expect(css).toMatch(/\.pc-workspace--inline[^{]*\{[^}]*|\.pc-app--narrow \.pc-workspace--inline \.pc-workspace-list/);
});

test("undo expiry moves focus to Select only when focus was lost with the bar", async () => {
  const { DISMISS_UNDO_MS } = await import("../app/src/screens/workspace/pending-dismiss");
  const { dom, all: nodes } = await openList();
  const realSetTimeout = globalThis.setTimeout.bind(globalThis);
  const realClearTimeout = globalThis.clearTimeout.bind(globalThis);
  const timers = new Map<number, () => void>();
  let nextId = 1_000_000;
  globalThis.setTimeout = ((fn: TimerHandler, ms?: number, ...args: unknown[]) => {
    if (ms === DISMISS_UNDO_MS && typeof fn === "function") {
      const id = nextId++;
      timers.set(id, () => (fn as (...a: unknown[]) => void)(...args));
      return id as unknown as ReturnType<typeof setTimeout>;
    }
    return realSetTimeout(fn as TimerHandler, ms as number, ...args);
  }) as typeof setTimeout;
  globalThis.clearTimeout = ((id: ReturnType<typeof setTimeout>) => {
    if (timers.delete(id as unknown as number)) return;
    realClearTimeout(id);
  }) as typeof clearTimeout;
  try {
    await dismissViaMore(nodes, "Stopped task");
    const undo = nodes().find(n => n.localName === "button" && domText(n).trim() === "Undo");
    expect(undo).toBeTruthy();
    await act(async () => { undo!.focus(); await tick(); await tick(); });
    expect(timers.size).toBe(1);
    // Move focus elsewhere before expiry — Select must not steal it.
    const search = nodes().find(n => n.getAttribute?.("type") === "search" || n.getAttribute?.("aria-label") === "Search tasks");
    expect(search).toBeTruthy();
    search!.focus();
    expect(dom.doc.activeElement).toBe(search);
    const expiry = [...timers.values()][0]!;
    await act(async () => {
      expiry();
      await Promise.resolve();
      await tick();
      await tick();
    });
    expect(nodes().some(n => n.localName === "button" && domText(n).trim() === "Undo")).toBe(false);
    const select = nodes().find(n => n.localName === "button" && /^Select$/.test(domText(n).trim()));
    expect(dom.doc.activeElement).not.toBe(select);
    expect(dom.doc.activeElement?.getAttribute?.("type") === "search" || dom.doc.activeElement?.getAttribute?.("aria-label") === "Search tasks").toBe(true);
  } finally {
    globalThis.setTimeout = realSetTimeout as typeof setTimeout;
    globalThis.clearTimeout = realClearTimeout as typeof clearTimeout;
    await unmount(dom);
    dom.restore();
  }
});

test("undo expiry recovers focus to Select when the undo control disappears under focus", async () => {
  const { DISMISS_UNDO_MS } = await import("../app/src/screens/workspace/pending-dismiss");
  const { dom, all: nodes } = await openList();
  const realSetTimeout = globalThis.setTimeout.bind(globalThis);
  const realClearTimeout = globalThis.clearTimeout.bind(globalThis);
  const timers = new Map<number, () => void>();
  let nextId = 1_000_000;
  globalThis.setTimeout = ((fn: TimerHandler, ms?: number, ...args: unknown[]) => {
    if (ms === DISMISS_UNDO_MS && typeof fn === "function") {
      const id = nextId++;
      timers.set(id, () => (fn as (...a: unknown[]) => void)(...args));
      return id as unknown as ReturnType<typeof setTimeout>;
    }
    return realSetTimeout(fn as TimerHandler, ms as number, ...args);
  }) as typeof setTimeout;
  globalThis.clearTimeout = ((id: ReturnType<typeof setTimeout>) => {
    if (timers.delete(id as unknown as number)) return;
    realClearTimeout(id);
  }) as typeof clearTimeout;
  try {
    await dismissViaMore(nodes, "Stopped task");
    const undo = nodes().find(n => n.localName === "button" && domText(n).trim() === "Undo");
    expect(undo).toBeTruthy();
    await act(async () => { undo!.focus(); await tick(); });
    const select = nodes().find(n => n.localName === "button" && /^Select$/.test(domText(n).trim()));
    expect(select).toBeTruthy();
    const focusOpts: Array<{ preventScroll?: boolean } | undefined> = [];
    const originalFocus = select!.focus.bind(select);
    select!.focus = ((opts?: { preventScroll?: boolean }) => {
      focusOpts.push(opts);
      originalFocus(opts);
    }) as typeof select.focus;
    const expiry = [...timers.values()][0]!;
    await act(async () => {
      // Browser parks focus on body when the focused undo control unmounts.
      dom.doc.activeElement = null;
      expiry();
      await Promise.resolve();
      await tick();
      await tick();
    });
    expect(dom.doc.activeElement).toBe(select);
    expect(focusOpts.some(opts => opts?.preventScroll === true)).toBe(true);
  } finally {
    globalThis.setTimeout = realSetTimeout as typeof setTimeout;
    globalThis.clearTimeout = realClearTimeout as typeof clearTimeout;
    await unmount(dom);
    dom.restore();
  }
});

test("title-row More reserves width and the narrow bar clears Ask pacer", async () => {
  const css = await Bun.file(new URL("../app/src/screens/workspace/workspace.css", import.meta.url)).text();
  expect(css).toMatch(/\.pc-workspace-card__more\{[^}]*flex:\s*none/);
  expect(css).not.toMatch(/\.pc-workspace-card__acts\{/);
  expect(css).toMatch(/\.pc-app--narrow \.pc-workspace--inline \.pc-workspace-list__bar\{[^}]*frame-launcher-narrow/);
  // Bound only when the visible view-slot hosts the list — a cached [hidden] workspace must not match.
  expect(css).toMatch(/\.pc-side-panel--left:has\(\.pc-view-slot:not\(\[hidden\]\) > \.pc-workspace-list\)>\.pc-side-panel__content\{/);
  expect(css).toMatch(/\.pc-side-panel--left:has\(\.pc-view-slot:not\(\[hidden\]\) > \.pc-workspace-list\) \.pc-frame-slot\{/);
  expect(css).not.toMatch(/\.pc-side-panel--left:has\(\.pc-workspace-list\)>\.pc-side-panel__content\{/);
  expect(css).not.toMatch(/\.pc-side-panel--left>\.pc-side-panel__content\{/);
  expect(css).not.toMatch(/\.pc-side-panel--left \.pc-frame-slot\{/);
  expect(css).toMatch(/@media\(max-width:560px\),\(pointer:coarse\)\{[^}]*\.pc-workspace-card__more\{[^}]*control-touch/);
  expect(css).toMatch(/@media\(max-width:560px\),\(pointer:coarse\)\{[\s\S]*?\.pc-workspace-session-icon[^}]*control-touch/);
});

test("searching replaces section toggles with full-contrast headings", async () => {
  const { dom, all: nodes } = await openList();
  try {
    const search = nodes().find(n => n.getAttribute?.("type") === "search" || n.getAttribute?.("aria-label") === "Search tasks");
    expect(search).toBeTruthy();
    await act(async () => {
      search!.value = "Stopped";
      fire(search!, "input");
      await tick();
      await tick();
    });
    const heading = nodes().find(n => n.localName === "h2" && /Stopped or failed/.test(domText(n)));
    expect(heading).toBeTruthy();
    expect(nodes().some(n => n.localName === "button" && String(n.getAttribute?.("class") || "").includes("pc-workspace-section__toggle"))).toBe(false);
  } finally {
    await unmount(dom);
    dom.restore();
  }
});

test("workspace list bar and select-mode card CSS pin the bar and keep cards inside the panel", async () => {
  const css = await Bun.file(new URL("../app/src/screens/workspace/workspace.css", import.meta.url)).text();
  expect(css).not.toMatch(/\.pc-workspace-list__bar\{[^}]*position:absolute/);
  expect(css).toMatch(/\.pc-workspace-list__bar\{[^}]*(flex:\s*none|position:\s*sticky)/);
  expect(css).toMatch(/\.pc-workspace-card__select\.pc-btn\{[^}]*flex:\s*1/);
  expect(css).toMatch(/\.pc-workspace-card__select\.pc-btn\{[^}]*min-width:\s*0/);
  expect(css).toMatch(/\.pc-workspace-card__select\.pc-btn\{[^}]*width:\s*auto/);
  expect(css).toMatch(/\.pc-workspace-section__toggle\.pc-btn(?:,\.pc-workspace-section__toggle\.pc-btn\[aria-expanded=true\])?\{[^}]*background:\s*transparent/);
  expect(css).toMatch(/\.pc-workspace-card__agent\{[^}]*min-width:\s*var\(--size-/);
});

test("dismissed needs_input with retriedBy leaves the list", async () => {
  const now = Math.floor(Date.now() / 1000);
  const { dom } = await openList({
    tasks: [
      {
        id: "old-ask",
        goal: "Old ask",
        title: "Old ask",
        state: "needs_input",
        executor: "codex",
        updatedAt: now - 300,
        rev: 1,
        host: null,
        repo: { key: "r", label: "acme/api", path: "/tmp" },
        dismissed: true,
        retriedBy: "retry",
      },
      {
        id: "retry",
        goal: "Old ask",
        title: "Old ask",
        state: "done",
        executor: "codex",
        updatedAt: now - 60,
        rev: 2,
        host: null,
        repo: { key: "r", label: "acme/api", path: "/tmp" },
        retryOf: "old-ask",
        review: { accepted: true, kind: null, note: null, at: now },
      },
    ] as ClientTask[],
  });
  try {
    const text = domText(dom.container);
    // Filter chip label stays; the superseded needs_input card must not raise Needs you.
    expect(text).toMatch(/Needs you 0/);
    expect(text).toContain("Done");
    expect(all(dom.container).some(n => /Needs you/.test(domText(n)) && n.localName === "button" && String(n.getAttribute?.("class") || "").includes("pc-workspace-section__toggle"))).toBe(false);
    const doneToggle = all(dom.container).find(n => n.localName === "button" && /Done/.test(domText(n)) && n.getAttribute?.("aria-expanded") === "false");
    expect(doneToggle).toBeTruthy();
    await act(async () => { click(doneToggle!); await tick(); await tick(); });
    expect(domText(dom.container)).toContain("Old ask");
    expect(all(dom.container).some(n => n.getAttribute?.("aria-label") === "More actions for Old ask")).toBe(true);
  } finally {
    await unmount(dom);
    dom.restore();
  }
});
