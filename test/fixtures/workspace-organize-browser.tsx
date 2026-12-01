import { render } from "preact";
import { useState } from "preact/hooks";
import { NARROW_MEDIA, PANEL_MEDIA, useMedia } from "../../app/src/shell/narrow";
import { Rail } from "../../app/src/shell/Rail";
import { AppFrame } from "../../app/src/shell/AppFrame";
import { SidePanel } from "../../app/src/ds/SidePanel";
import { TopBar } from "../../app/src/shell/TopBar";
import { Workspace } from "../../app/src/screens/workspace/Workspace";
import { TaskContext } from "../../app/src/screens/task-shared";
import { FrameContext } from "../../app/src/shell/slots";
import { ActionContext } from "../../app/src/data/action-context";
import { createActionRunner } from "../../app/src/data/actions";
import { initialState } from "../../app/src/data/store";

const now = Math.floor(Date.now() / 1000);
const tasks = Array.from({ length: 24 }, (_, i) => ({
  id: `org-${i}`,
  goal: `Organize fixture task ${i}`,
  title: `Organize fixture task ${i}`,
  state: i % 5 === 0 ? "failed" : i % 5 === 1 ? "done" : i % 5 === 2 ? "running" : i % 5 === 3 ? "needs_input" : "stopped",
  executor: "codex",
  updatedAt: now - 60 * (i + 1),
  rev: i + 1,
  host: null,
  repo: { key: "r", label: i % 2 ? "acme/api" : "acme/web", path: "/tmp" },
  review: i % 5 === 1 ? { accepted: true, kind: null, note: null, at: now - 60 } : null,
  reviewRequest: null,
  dismissed: false,
  activeAgentSessions: 0,
  retryOf: i === 0 ? "org-4" : undefined,
  retriedBy: i === 4 ? "org-0" : undefined,
  attempts: i === 0
    ? [{ executor: "codex", startedAt: now - 120, endedAt: now - 60, log: "" }]
    : [],
})) as any[];

const calls: string[] = [];
(window as any).workspaceCalls = calls;
const state = {
  ...initialState(),
  connected: true,
  snapshot: { tasks, attention: [], repos: [] },
  features: {
    ...initialState().features,
    ops: new Set(["task.get", "task.list", "task.dismiss", "task.stop", "terminal.list", "dispatch.list", "dispatch.tree", "session.agent.list"]),
  },
} as any;

const api = {
  call: async (op: string, params: any) => {
    calls.push(op);
    if (op === "task.list") return { tasks };
    if (op === "task.get") return { ...tasks.find(t => t.id === params.id), attempts: tasks.find(t => t.id === params.id)?.attempts ?? [], work: false };
    if (op === "dispatch.list") return { tasks: [] };
    if (op === "dispatch.tree") return { nodes: [], totals: {} };
    if (op === "terminal.list") {
      return Array.from({ length: 2 }, (_, i) => ({
        id: `shell-org-${i}`,
        cwd: "/tmp",
        title: `Shell ${i + 1}`,
        live: i === 0,
        cols: 80,
        rows: 24,
        attach: { ws: `/shell-${i}` },
      }));
    }
    if (op === "session.agent.list") {
      return Array.from({ length: 3 }, (_, i) => ({
        id: `agent-org-${i}`,
        task_id: "org-0",
        executor: "codex",
        ordinal: i + 1,
        live: i === 0,
        state: i === 0 ? "running" : "ended",
        request: `Agent ${i + 1}`,
        ownerTask: tasks[0],
      }));
    }
    if (op === "task.session") return { host: "builtin", live: false, driving: false, takeover: { available: false }, attempt: 1, cols: 80, rows: 24, controller: null, viewers: 0, capabilities: { control: true, resize: true }, attach: { ws: "/session" } };
    if (op === "task.dismiss") {
      for (const id of params.ids ?? []) {
        const row = tasks.find(t => t.id === id);
        if (row) row.dismissed = true;
      }
      return {};
    }
    return {};
  },
} as any;

const runner = createActionRunner({ call: api.call, waitFor: async () => true, refetch: () => {}, navigate: href => { location.hash = href; } });

function App() {
  const narrow = useMedia(NARROW_MEDIA);
  const panels = useMedia(PANEL_MEDIA) && !narrow;
  const [title, setTitle] = useState<HTMLElement | null>(null);
  const [actions, setActions] = useState<HTMLElement | null>(null);
  const [left, setLeft] = useState<HTMLElement | null>(null);
  const [right, setRight] = useState<HTMLElement | null>(null);
  return (
    <TaskContext.Provider value={{ state, api }}>
      <ActionContext.Provider value={runner}>
        <FrameContext.Provider value={{ title, actions, left, right, header: null, inline: !panels, heading() {} }}>
          <AppFrame
            narrow={narrow}
            activity={<Rail narrow={narrow} route={{ name: "terminal", query: { repo: null, scope: null } } as any} counts={null} />}
            top={<TopBar narrow={narrow} title="Workspace" planner={null} mode="normal" connected lastUpdate={null} onDelegate={() => {}} context={setTitle} actions={setActions} search={<span>Search fixture</span>} narrowSearch={<button aria-label="Search">Search</button>} />}
            left={panels && <SidePanel side="left" label="Workspace" open onToggle={() => {}} bar={false} contentToggle resize={{ key: "fixture-left-org", initial: 260, min: 200, max: 480 }}><div ref={setLeft} className="pc-frame-slot" /></SidePanel>}
            right={panels && <SidePanel side="right" label="Task" open onToggle={() => {}} bar={false} resize={{ key: "fixture-right-org", initial: 320, min: 260, max: 560 }}><div ref={setRight} className="pc-frame-slot" /></SidePanel>}
            status={<footer className="pc-statusbar">Fixture status</footer>}
            overlay={<div className={narrow ? "pc-aurora-layer pc-aurora-layer--narrow" : "pc-aurora-layer"}><div className="pc-assistant-positioner"><button type="button" className="pc-aurora-launcher" aria-label="Open assistant"><span className="pc-aurora-avatar" aria-hidden="true" /><span>Ask pacer</span></button></div></div>}
            mainClass="pc-main pc-main--canvas pc-main--workbench"
            main={<Workspace query={{ repo: null, scope: null }} />}
          />
        </FrameContext.Provider>
      </ActionContext.Provider>
    </TaskContext.Provider>
  );
}

render(<App />, document.getElementById("app")!);
