import { settingsPageTitle } from "./settings-pages";

/** Hash routes for the redesigned shell. Unknown hashes fall back to the Dispatch home. */
export interface RouteQuery { repo: string | null; scope: string | null }
type RouteBase =
  | { name: "plugin"; plugin: string; id: string }
  | { name: "new-task" | "dispatch" | "loading" | "setup" | "insights" | "assistant" }
  | { name: "add-executor"; host?: string }
  | { name: "task-failure" | "task-review"; id: string }
  | { name: "review" | "sessions" | "terminal"; id?: string; view?: "trace"; panel?: string }
  | { name: "runs"; id?: string }
  | { name: "live"; id?: string; view?: "journey" }
  | { name: "canvas"; id?: string; board?: string }
  | { name: "settings"; section?: string; agent?: string; account?: string }
  | { name: "hosts"; alias?: string }
  ;
export type Route = RouteBase & { query: RouteQuery };
export type RouteName = Route["name"];
export type PrimaryRoute = "insights" | "dispatch" | "review" | "sessions" | "runs" | "canvas" | "settings" | null;
type TargetQuery = Partial<RouteQuery>;
export type RouteTarget =
  | { name: "task-failure" | "task-review"; id: string; query?: TargetQuery }
  | { name: "plugin"; plugin: string; id: string; query?: TargetQuery }
  | { name: "new-task" | "dispatch" | "review" | "setup" | "insights" | "assistant"; query?: TargetQuery }
  | { name: "runs"; id?: string; query?: TargetQuery }
  | { name: "live"; id?: string; view?: "journey"; query?: TargetQuery }
  | { name: "canvas"; id?: string; board?: string; query?: TargetQuery }
  | { name: "sessions"; id?: string; view?: "trace"; query?: TargetQuery }
  | { name: "terminal"; id: string; panel?: string; query?: TargetQuery }
  | { name: "settings"; section?: string; agent?: string; account?: string; query?: TargetQuery }
  | { name: "hosts"; alias?: string; query?: TargetQuery }
  | { name: "add-executor"; host?: string; query?: TargetQuery };
export const SETTINGS_SECTIONS = ["plugins", "apps", "planner", "machine", "dispatcher", "agents", "rules", "app", "updates", "notifications", "appearance", "assistant", "diagnostics", "pairing"] as const;
/** Retired Settings pages whose behavior moved to Dispatcher › Agents; their links redirect there. */
export const AGENTS_ALIASES = ["executors", "accounts", "models"] as const;
const EMPTY_QUERY: RouteQuery = { repo: null, scope: null };
const withTargetQuery = <T extends RouteTarget>(target: T, query?: TargetQuery): T => query ? { ...target, query } : target;
export const routes = {
  workspace: (id: string, panel?: string) => ({ name: "terminal", id, panel } as const),
  failure: (id: string, query?: TargetQuery) => withTargetQuery({ name: "task-failure", id } as const, query),
  reviewTask: (id: string, query?: TargetQuery) => withTargetQuery({ name: "task-review", id } as const, query),
  assistant: (query?: TargetQuery) => withTargetQuery({ name: "assistant" } as const, query),
  insights: (query?: TargetQuery) => withTargetQuery({ name: "insights" } as const, query),
  plugin: (plugin: string, id: string, query?: TargetQuery) => withTargetQuery({ name: "plugin", plugin, id } as const, query),
  dispatch: (query?: TargetQuery) => withTargetQuery({ name: "dispatch" } as const, query),
  needsYou: (query?: TargetQuery) => withTargetQuery({ name: "review" } as const, query),
  runs: (id?: string, query?: TargetQuery) => typeof id === "string"
    ? withTargetQuery({ name: "runs", id } as const, query)
    : withTargetQuery({ name: "runs" } as const, id),
  live: (id?: string, view?: "journey", query?: TargetQuery) => withTargetQuery({ name: "live", ...(id ? { id } : {}), ...(id && view ? { view } : {}) } as const, query),
  /** The design canvas, optionally with a project open and one of its boards selected (a board needs a project). */
  canvas: (id?: string, board?: string, query?: TargetQuery) => withTargetQuery({ name: "canvas", ...(id ? { id } : {}), ...(id && board ? { board } : {}) } as const, query),
  newTask: (query?: TargetQuery) => withTargetQuery({ name: "new-task" } as const, query),
  tasks: (query?: TargetQuery) => withTargetQuery({ name: "sessions" } as const, query),
  trace: (id: string, query?: TargetQuery) => withTargetQuery({ name: "sessions", id, view: "trace" } as const, query),
  taskReview: (id: string, query?: TargetQuery) => withTargetQuery({ name: "task-review", id } as const, query),
  task: (id: string, query?: TargetQuery) => withTargetQuery({ name: "sessions", id } as const, query),
  terminal: (id: string, query?: TargetQuery) => withTargetQuery({ name: "terminal", id } as const, query),
  pluginSettings: (plugin: string, query?: TargetQuery) => withTargetQuery({ name: "settings", section: `plugins/${plugin}` } as const, query),
  settings: (section?: string, query?: TargetQuery) => withTargetQuery({ name: "settings", ...(section ? { section } : {}) } as const, query),
  /** Dispatcher › Agents, optionally with one agent (runner id) selected. */
  agents: (agent?: string, query?: TargetQuery) => withTargetQuery({ name: "settings", section: "agents", ...(agent ? { agent } : {}) } as const, query),
  /** Dispatcher › Agents with an account that no agent uses selected. */
  agentsAccount: (account: string, query?: TargetQuery) => withTargetQuery({ name: "settings", section: "agents", account } as const, query),
  hosts: (query?: TargetQuery) => withTargetQuery({ name: "hosts" } as const, query),
  host: (alias: string, query?: TargetQuery) => withTargetQuery({ name: "hosts", alias } as const, query),
  addExecutor: (host?: string, query?: TargetQuery) => withTargetQuery({ name: "add-executor", ...(host ? { host } : {}) } as const, query),
  setup: (query?: TargetQuery) => withTargetQuery({ name: "setup" } as const, query),
};

function mergedQuery(target: RouteTarget, current: RouteQuery = EMPTY_QUERY): RouteQuery {
  return { repo: target.query?.repo === undefined ? current.repo : target.query.repo, scope: target.query?.scope === undefined ? current.scope : target.query.scope };
}
export function hrefFor(target: RouteTarget, current: RouteQuery = EMPTY_QUERY): string {
  let href: string;
  switch (target.name) {
    case "task-failure": href = `#/tasks/${encodeURIComponent(target.id)}`; break;
    case "task-review": href = `#/tasks/${encodeURIComponent(target.id)}`; break;
    case "insights": href = "#/insights"; break;
    case "assistant": href = "#/assistant"; break;
    case "plugin": href = `#/plugins/${encodeURIComponent(target.plugin)}/${encodeURIComponent(target.id)}`; break;
    case "dispatch": href = "#/"; break;
    case "review": href = "#/needs-you"; break;
    case "runs": href = target.id ? `#/runs/${encodeURIComponent(target.id)}` : "#/runs"; break;
    case "live": href = target.id ? `#/live/${encodeURIComponent(target.id)}${target.view === "journey" ? "/journey" : ""}` : "#/live"; break;
    case "canvas": href = target.id ? `#/canvas/${encodeURIComponent(target.id)}${target.board ? `/${encodeURIComponent(target.board)}` : ""}` : "#/canvas"; break;
    case "new-task": href = "#/tasks/new"; break;
    case "sessions": href = target.id ? `#/tasks/${encodeURIComponent(target.id)}` : "#/tasks"; break;
    case "terminal": href = `#/workspace?task=${encodeURIComponent(target.id)}${target.panel ? `&panel=${encodeURIComponent(target.panel)}` : ""}`; break;
    case "settings": href = target.section?.startsWith("plugins/") ? `#/settings/plugins/${encodeURIComponent(target.section.slice(8))}` : target.section ? `#/settings/${encodeURIComponent(target.section)}` : "#/settings"; break;
    case "hosts": href = target.alias ? `#/settings/hosts/${encodeURIComponent(target.alias)}` : "#/settings/hosts"; break;
    case "add-executor": href = "#/settings/add-executor"; break;
    case "setup": href = "#/setup"; break;
  }
  const query = mergedQuery(target, current);
  const extra: Record<string, string> | null = target.name === "add-executor" && target.host ? { host: target.host } : target.name === "settings" && target.agent ? { agent: target.agent } : target.name === "settings" && target.account ? { account: target.account } : null;
  if (!extra) return withQuery(href, query);
  const params = new URLSearchParams(extra);
  if (query.repo !== null) params.set("repo", query.repo);
  if (query.scope) params.set("scope", query.scope);
  return `${href}?${params}`;
}
export function parentFor(route: Route): RouteTarget | null {
  if (route.name === "task-failure" || route.name === "task-review") return routes.needsYou(route.query);
  if (route.name === "runs" && route.id) return routes.runs(undefined, route.query);
  if (route.name === "live") return route.id ? routes.live(route.view ? route.id : undefined, undefined, route.query) : routes.runs(undefined, route.query);
  if (route.name === "new-task" || (route.name === "sessions" && route.id)) return routes.tasks(route.query);
  if (route.name === "terminal" && route.id) return routes.tasks(route.query);
  if (route.name === "settings" && route.section) return routes.settings(route.section.startsWith("plugins/") ? "plugins" : undefined, route.query);
  if (route.name === "hosts") return route.alias ? routes.hosts(route.query) : routes.settings(undefined, route.query);
  if (route.name === "add-executor") return routes.agents(undefined, route.query);
  return null;
}
/** Insights, the assistant, Runs and the Live boards carry their own in-page h1, so the top bar omits its title there (UI-9). */
export function pageOwnsTitle(route: Route): boolean { return route.name === "insights" || route.name === "assistant" || route.name === "runs" || route.name === "live" || route.name === "canvas" || route.name === "task-failure" || route.name === "task-review" || (route.name === "sessions" && !!route.id); }
export function titleFor(route: Route, pluginTitle = "Plugin view"): string {
  if (route.name === "task-failure") return "Inspect failures";
  if (route.name === "task-review") return "Review result";
  if (route.name === "new-task") return "New task";
  if (route.name === "sessions" && route.id) return "Task";
  if (route.name === "terminal") return "Workspace";
  if (route.name === "hosts" && route.alias) return "Host";
  if (route.name === "insights") return "Insights";
  if (route.name === "canvas") return "Canvas";
  if (route.name === "assistant") return "Assistant";
  if (route.name === "live") return route.view === "journey" ? "Journey replay" : route.id ? "Live board" : "Several runs";
  if (route.name === "plugin") return pluginTitle;
  if (route.name === "settings") return route.section?.startsWith("plugins/") ? "Plugin settings" : settingsPageTitle(route.section);
  return route.name === "dispatch" ? "Dispatch" : route.name === "review" ? "Needs you" : route.name === "runs" ? "Runs" : route.name === "sessions" ? "Tasks" : route.name === "hosts" ? "Machines" : route.name === "add-executor" ? "Add an agent" : route.name === "setup" ? "Set up pacer" : "pacer";
}
export function primaryFor(route: Route): PrimaryRoute {
  if (route.name === "task-failure" || route.name === "task-review") return "review";
  if (route.name === "new-task" || route.name === "terminal") return "sessions";
  if (route.name === "insights") return "insights";
  if (route.name === "runs" || route.name === "live") return "runs";
  if (route.name === "canvas") return "canvas";
  return route.name === "dispatch" || route.name === "review" || route.name === "sessions" ? route.name : route.name === "settings" || route.name === "hosts" || route.name === "add-executor" ? "settings" : null;
}

/** Map service settings sections to Settings; setup item ids open the Dispatch home. */
export function settingsPath(section: unknown): string {
  if (typeof section !== "string") return "/settings";
  if (section === "profiles") return "/settings/rules";
  if (section === "routing" || section === "strategies") return "/settings/dispatcher";
  if ((AGENTS_ALIASES as readonly string[]).includes(section)) return "/settings/agents";
  return (SETTINGS_SECTIONS as readonly string[]).includes(section) ? `/settings/${section}` : "/";
}

export function withQuery(href: string, query: RouteQuery): string {
  const params = new URLSearchParams();
  if (query.repo !== null) params.set("repo", query.repo);
  if (query.scope) params.set("scope", query.scope);
  const search = params.toString();
  return search ? `${href}${href.includes("?") ? "&" : "?"}${search}` : href;
}
/** A setup check that has not answered, or failed, leaves setup unknown: screens wait rather than flash Setup. Onboarded (sticky) or complete opens the app; older services without onboarded fall back to complete. */
export const setupCompleteFrom = (check: { complete: boolean; onboarded?: boolean } | "error" | undefined): boolean | null => check === undefined || check === "error" ? null : !!(check.onboarded || check.complete);
function decode(part: string): string | null { try { return decodeURIComponent(part); } catch { return null; } }

/**
 * setupComplete: true, false, or null while the first setup check is still in flight (screens wait rather than flash Setup).
 */
export function resolveRoute(hash: string, setupComplete: boolean | null = true, interactiveEntry = false): Route | { redirect: string } {
  const raw = hash.replace(/^#/, "") || "/";
  const [path = "/", search = ""] = raw.split("?");
  const params = new URLSearchParams(search);
  const query: RouteQuery = { repo: params.get("repo"), scope: params.get("scope") };
  if (path === "/settings/profiles") return { redirect: withQuery("#/settings/rules", query) };
  if (path === "/settings/routing" || path === "/settings/strategies") return {redirect:withQuery("#/settings/dispatcher",query)};
  // Agents, Accounts and the Model matrix are now Dispatcher › Agents; old links keep their selected agent.
  if ((AGENTS_ALIASES as readonly string[]).some(name => path === `/settings/${name}`)) {
    const agent = params.get("agent");
    return { redirect: withQuery(agent ? `#/settings/agents?${new URLSearchParams({ agent })}` : "#/settings/agents", query) };
  }
  // Start and Overview merged into the Dispatch home; old Overview links keep their repo and scope.
  if (path === "/overview") return { redirect: withQuery("#/", query) };
  // The native tray cannot send a query string: `/sessions/<id>/answer` opens the task with its answer box focused.
  const answer = /^\/sessions\/([^/]+)\/answer$/.exec(path);
  if (answer && decode(answer[1]!) !== null) {
    const target = new URLSearchParams({ tab: "answer" });
    if (query.repo !== null) target.set("repo", query.repo);
    if (query.scope) target.set("scope", query.scope);
    return { redirect: `#/tasks/${answer[1]}?${target}` };
  }
  const oldTask = /^\/tasks\/([^/]+)(?:\/(trace|review|failure))?$/.exec(path);
  if (oldTask && oldTask[1] !== "new" && decode(oldTask[1]!) !== null) {
    const tab = params.get("tab");
    if (tab && ["session", "changes", "brief"].includes(tab)) return {redirect: withQuery(`#/workspace?task=${oldTask[1]}&panel=${tab === "session" ? "session" : tab === "brief" ? "notes" : "changes"}`, query)};
    if (oldTask[2]) return {redirect: withQuery(`#/tasks/${oldTask[1]}`, query)};
  }
  if (path === "/terminal" || (path === "/workspace" && !params.get("task"))) return { redirect: withQuery("#/tasks", query) };
  if (/^\/terminal\/[^/]+$/.test(path)) return { redirect: withQuery(`#/workspace?task=${path.slice(10)}`, query) };
  const route = path === "/workspace" ? { name: "terminal" as const, id: params.get("task")!, panel: params.get("panel") ?? undefined } : match(path);
  // The canvas works with the service that serves this page, so a first-time person can use it before finishing setup. A run's
  // own page opens too: the canvas sends the person there to accept the variant they choose, so a design run is never a dead end.
  const settingsArea = route.name === "settings" || route.name === "hosts" || route.name === "add-executor" || route.name === "canvas"
    || (route.name === "runs" && "id" in route && !!route.id);
  const interactiveArea = interactiveEntry && (route.name === "dispatch" || route.name === "sessions" || route.name === "terminal");
  if (!settingsArea && !interactiveArea && setupComplete === null) return { name: "loading", query };
  if (!settingsArea && !interactiveArea && route.name !== "setup" && setupComplete === false) return { redirect: withQuery("#/setup", query) };
  const legacy = /^\/(review|sessions)(?:\/(.*))?$/.exec(path);
  if (legacy) {
    const destination = legacy[2] !== undefined ? `/tasks/${legacy[2]}` : legacy[1] === "review" ? "/needs-you" : "/tasks";
    if (legacy[2] === undefined || (!legacy[2].includes("/") && decode(legacy[2]) !== null)) return {redirect:withQuery(`#${destination}`,query)};
  }
  return { ...route, ...(route.name === "add-executor" && params.has("host") ? { host: params.get("host")! } : {}), ...(route.name === "settings" && route.section === "agents" && params.get("agent") ? { agent: params.get("agent")! } : {}), ...(route.name === "settings" && route.section === "agents" && params.get("account") ? { account: params.get("account")! } : {}), query } as Route;
}
function match(path: string): RouteBase {
  const result = /^\/tasks\/([^/]+)\/(failure|review)$/.exec(path);
  if (result) { const id = decode(result[1]!); return id ? { name: result[2] === "failure" ? "task-failure" : "task-review", id } : { name: "dispatch" }; }
  const plugin = /^\/plugins\/([^/]+)\/([^/]+)$/.exec(path);
  if (plugin) { const owner = decode(plugin[1]!), id = decode(plugin[2]!); return owner && id ? { name: "plugin", plugin: owner, id } : { name: "dispatch" }; }
  if (path === "/insights") return { name: "insights" };
  if (path === "/assistant") return { name: "assistant" };
  if (path === "/setup") return { name: "setup" };
  if (path === "/") return { name: "dispatch" };
  if (path === "/settings") return { name: "settings" };
  if (path === "/settings/hosts") return { name: "hosts" };
  if (path === "/settings/add-executor") return { name: "add-executor" };
  if (path === "/needs-you") return {name:"review"};
  if (path === "/runs") return { name: "runs" };
  if (path === "/live") return { name: "live" };
  if (path === "/canvas") return { name: "canvas" };
  const canvas = /^\/canvas\/([^/]+)(?:\/([^/]+))?$/.exec(path);
  if (canvas) {
    const id = decode(canvas[1]!), board = canvas[2] === undefined ? undefined : decode(canvas[2]);
    return id === null || board === null ? { name: "dispatch" } : { name: "canvas", id, ...(board ? { board } : {}) };
  }
  const liveBoard = /^\/live\/([^/]+)(\/journey)?$/.exec(path);
  if (liveBoard) { const id = decode(liveBoard[1]!); return id === null ? { name: "dispatch" } : { name: "live", id, ...(liveBoard[2] ? { view: "journey" as const } : {}) }; }
  const runView = /^\/runs\/([^/]+)$/.exec(path);
  if (runView) { const id = decode(runView[1]!); return id === null ? { name: "dispatch" } : { name: "runs", id }; }
  if (path === "/tasks") return {name:"sessions"};
  if (path === "/tasks/new") return {name:"new-task"};
  const taskView = /^\/tasks\/([^/]+)\/(trace)$/.exec(path);
  if (taskView) { const id = decode(taskView[1]!); return id === null ? { name: "dispatch" } : { name: "sessions", id, view: taskView[2] as "trace" }; }
  const parts = /^\/(review|sessions|tasks)(?:\/([^/]+))?$/.exec(path);
  if (parts) {
    if (parts[2] === undefined) return { name: parts[1] as "review" | "sessions" };
    const id = decode(parts[2]);
    return id === null ? { name: "dispatch" } : { name: parts[1] === "tasks" ? "sessions" : parts[1] as "review" | "sessions", id };
  }
  const settingsPlugin = /^\/settings\/plugins\/([^/]+)$/.exec(path);
  if (settingsPlugin) { const id = decode(settingsPlugin[1]!); return id ? { name: "settings", section: `plugins/${id}` } : { name: "dispatch" }; }
  const host = /^\/settings\/hosts\/([^/]+)$/.exec(path);
  if (host) { const alias = decode(host[1]!); return alias === null ? { name: "dispatch" } : { name: "hosts", alias }; }
  const section = /^\/settings\/([^/]+)$/.exec(path)?.[1];
  if (section && (SETTINGS_SECTIONS as readonly string[]).includes(section)) return { name: "settings", section };
  return { name: "dispatch" };
}

/** Preserve work scope on internal navigation, while allowing an explicit filter change. */
export function inheritQuery(href: string, current: string): string {
  if (!href.startsWith("#/")) return href;
  const [path, search = ""] = href.split("?");
  const params = new URLSearchParams(search), before = new URLSearchParams(current.split("?")[1] ?? "");
  for (const key of ["repo", "scope"]) if (!params.has(key) && before.has(key)) params.set(key, before.get(key)!);
  return `${path}${params.size ? `?${params}` : ""}`;
}

/** Follow compatibility redirects before choosing the screen for this paint. */
export function resolveRouteBeforeRender(hash: string, setupComplete: boolean | null = true, interactiveEntry = false): { route: Route; hash: string } {
  let resolved = resolveRoute(hash, setupComplete, interactiveEntry);
  for (let hops = 0; "redirect" in resolved && hops < 5; hops++) {
    hash = resolved.redirect;
    resolved = resolveRoute(hash, setupComplete, interactiveEntry);
  }
  return { route: "redirect" in resolved ? {name:"dispatch",query:{repo:null,scope:null}} : resolved, hash };
}
