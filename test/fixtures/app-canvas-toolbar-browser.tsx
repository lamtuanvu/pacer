// Browser fixture for the canvas toolbar: the real Layout (rail, main, the right panel) around the real canvas page, with a stub service.
// ?project=<name> sets the project name; the route's board segment selects a board; ?built gives the board a built screen (Compare).
import { render } from "preact";
import { Layout } from "../../app/src/shell/Layout";
import { TaskContext } from "../../app/src/screens/task-shared";
import { NavigationProvider } from "../../app/src/navigation";
import { initialState } from "../../app/src/data/store";
import { resolveRoute, type Route } from "../../app/src/router";
import { CanvasPage } from "../../app/src/screens/canvas/CanvasPage";
import { NotificationProvider } from "../../app/src/data/notification-context";
import { boardState, projectState, PROJECT_ID } from "../app-canvas-fixtures";
import fixture from "./ui/snapshot.json";

if (!crypto.randomUUID) Object.defineProperty(crypto, "randomUUID", { value: () => "11111111-1111-4111-8111-111111111111" });
const query = new URLSearchParams(location.search);
const built = query.has("built");
const HASH = "a".repeat(64);
const verify = { at: 1, matched: 5, mismatches: 0, stale: false };
const boards = [
  boardState("sign-in-a", { title: "Sign in · A", status: "approved", ...(built ? { verify } : {}) } as never),
  boardState("pricing", { title: "Pricing", x: 1280, status: "ready" }),
];
const project = { ...projectState({ boards }), branch: query.get("branch"), check_kinds: ["design"], builds: [] };
if (query.get("project")) project.project = { ...project.project, name: query.get("project")! };
const KIND = { kind: "design", title: "Design", plugin: "pacer-design", state: "ready", enabled: true, tools: [], commands: [], skills: [], handoffTool: "handoff", startWorkflow: "pacer-design/new-design" };
const compared = { result: { board: "sign-in-a", hash: HASH, url: "http://127.0.0.1:5173/", matched: 5, extraElements: 0, at: 1, mismatches: [], labels: {} },
  stale: false, shots: { built: "shot_aaaaaaaaaaaa", board: "shot_bbbbbbbbbbbb", viewport: { w: 1200, h: 800 }, theme: "light", at: 1 } };
const api = { async call(op: string, params?: any) {
  if (op === "canvas.project.list") return { projects: [{ id: PROJECT_ID, name: project.project.name, root: project.project.root, boards: 2, approved: 1, ready: 1 }] };
  if (op === "canvas.project.get") return project;
  if (op === "canvas.kind.list") return { kinds: [KIND] };
  if (op === "canvas.finding.list") return { findings: [] };
  if (op === "canvas.comment.list") return { threads: [], more: false };
  if (op === "canvas.board.revisions") return { revisions: [] };
  if (op === "canvas.board.get") return params?.pictures ? { picture: null } : { compared: built ? compared : undefined };
  if (op === "task.list" || op === "dispatch.list") return { tasks: [], next: null };
  return {};
}, hello: async () => ({}), snapshot: async () => ({}) };
const state = { ...initialState(), connected: true, snapshot: fixture as any, features: { readModel: true, ops: new Set<string>() } };
const route = resolveRoute(location.hash) as Route & { name: "canvas" };
function App() {
  return <TaskContext.Provider value={{ api: api as any, state }}><NavigationProvider route={route}>
    <Layout route={route} state={state} title="Canvas">
      <CanvasPage projectId={route.id} board={route.board} query={{ repo: null, scope: null }} />
    </Layout>
  </NavigationProvider></TaskContext.Provider>;
}
render(<NotificationProvider><App /></NotificationProvider>, document.getElementById("app")!);
