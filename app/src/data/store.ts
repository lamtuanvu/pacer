import { keptInClientSnapshot, ordinaryVisibility } from "../../../src/workflow/ordinary-visibility";
import { restartingUpdate } from "../model/update-job";
import { platform } from "../platform";
import { parseEnvelope, reduce, type LinkSnapshot } from "../../../src/link/envelope";
import type { ApiEvent } from "../../../src/api/protocol";
import type { Hello } from "../../../src/api/client-types";
import { ENTITY_EVENT_TYPES, type ActivityEntry, type AttentionItem, type Job } from "../../../src/api/read-model/types";
import type { ClientSnapshot as SnapshotV2 } from "../../../src/view-model/snapshot";
/** The service's entity events plus pause, which a later service may send as an event. */
const READ_MODEL_EVENTS: readonly string[] = [...ENTITY_EVENT_TYPES, "pause"];
/** Workflow entity kinds unwrapped from SSE `entity` envelopes (run/step/decision/question). */
const WORKFLOW_ENTITY_EVENTS = ["run", "step", "decision", "question"] as const;
type EntityEventType = (typeof ENTITY_EVENT_TYPES)[number] | "pause" | (typeof WORKFLOW_ENTITY_EVENTS)[number];
import { attentionOrder } from "../../../src/view-model/selectors";
import { ApiError, createApi, type BrowserApi } from "./api";
import { invalidateQueryCache } from "./query";
import { createServiceNotifier, type ServiceNotifier } from "./service-notifier";

export interface Features { readModel: boolean; /** Absent on older services that never announced the event. */ terminalEvents?: boolean; ops: ReadonlySet<string> }
export interface StoreState {
  snapshot: SnapshotV2 | null; connectionRevision: number; connected: boolean; sessionEnded: boolean; needsSnapshot: boolean;
  invalidations: Record<string, number>; version: string | null;
  desktopBuildDiagnostic: 'unverified' | 'mismatch' | 'legacy' | 'unknown';
  /** The loopback service origin the desktop shell talks to (it adds this to hello); null in the browser or an older shell. */
  desktopServiceOrigin?: string | null;
  features: Features; jobs: Record<string, Job>; activity: ActivityEntry[];
  pluginStates: Record<string, { state: string; error: string | null }>;
  /** Recent canvas_* events, newest last, for the Canvas screen to apply by seq. */
  canvas?: ApiEvent[];
}
type EventType = ApiEvent["type"] | EntityEventType;
export type StoreAction = { type: "waiting"; waiting: NonNullable<SnapshotV2["service"]>["waiting"] } | { type: "snapshot"; snapshot: LinkSnapshot | SnapshotV2 } | { type: "event"; event: Omit<ApiEvent, "type"> & { type: EventType } } | { type: "disconnected" | "connected" | "reconnected" | "session-ended" } | { type: "hello"; hello: Hello };
const V1_EVENTS = ["budget", "task", "mode", "alert", "config", "reset"] as const;
const TASK_CAP = 200, ACTIVITY_CAP = 200, CANVAS_CAP = 200;
type WindowTask = {
  id?: string; updatedAt?: number; runStep?: boolean; engineOwned?: boolean; kind?: string | null;
  state?: string; activeAgentSessions?: number; question?: { answer?: unknown } | null; retriedBy?: unknown; dismissed?: boolean;
};
/** Same pin as `awaitsAnswer`, plus a running row or an open agent session. */
function pinnedTask(task: WindowTask): boolean {
  return task.state === "running" || !!task.activeAgentSessions || (task.state === "needs_input" && !!task.question && task.question.answer === undefined && !task.retriedBy && !task.dismissed);
}
/**
 * Newest 200 including pins, then any pin outside that 200.
 * Ordinary rows and run steps each get their own window, matching the service.
 */
function capWindow<T extends WindowTask>(items: T[]): Set<T> {
  const sorted = [...items].sort((a, b) => (b.updatedAt ?? 0) - (a.updatedAt ?? 0) || String(b.id ?? "").localeCompare(String(a.id ?? "")));
  const kept = new Set(sorted.slice(0, TASK_CAP));
  for (const task of sorted) if (pinnedTask(task)) kept.add(task);
  return kept;
}
/** Keeps the incoming order; only which rows stay is decided by the windows. */
function retainTasks<T extends WindowTask>(items: T[]): T[] {
  const ordinary: T[] = [], steps: T[] = [];
  for (const item of items) {
    const visibility = ordinaryVisibility(item);
    if (visibility === "engine-owned") continue;
    if (visibility === "run-step") steps.push(item);
    else ordinary.push(item);
  }
  const kept = new Set<T>([...capWindow(ordinary), ...capWindow(steps)]);
  return items.filter(item => kept.has(item));
}
export function initialState(): StoreState {
  return { snapshot: null, connectionRevision: 0, connected: false, sessionEnded: false, needsSnapshot: true, invalidations: {}, version: null, desktopBuildDiagnostic: 'unknown', desktopServiceOrigin: null, features: { readModel: false, terminalEvents: false, ops: new Set() }, jobs: {}, activity: [], pluginStates: {} };
}
/** The 2.1 read model is on when the service says protocol >= 2.1 and announces attention events. */
/** The only origin the desktop shell connects to: loopback by address, never "localhost". */
export const LOOPBACK_ORIGIN = /^http:\/\/127\.0\.0\.1:\d{1,5}$/;
export function featuresOf(hello: Hello): Features {
  const [major = 0, minor = 0] = hello.protocol.split(".").map(Number);
  return { readModel: (major > 2 || (major === 2 && minor >= 1)) && hello.events.includes("attention"), terminalEvents: hello.events.includes("terminal"), ops: new Set(hello.ops) };
}

type Keyed = Record<string, unknown>;
const isObj = (v: unknown): v is Keyed => typeof v === "object" && v !== null && !Array.isArray(v);
/** Applies one entity event to a list: upsert by key, or remove on { id, removed: true }. Returns null when nothing changed. */
function upsert<T>(list: T[] | undefined, data: Keyed, key: string, place: "end" | "start" | ((items: T[]) => T[])): T[] | null {
  const items = list ?? [], id = data.removed === true ? data.id : data[key];
  if (typeof id !== "string") return null;
  const at = items.findIndex(item => (item as Keyed)[key] === id);
  if (data.removed === true) return at < 0 ? null : items.filter((_, i) => i !== at);
  if (at >= 0) {
    const replaced = items.map((item, i) => i === at ? data as T : item);
    // Updates settle a pin in place; the window has to be applied again or the row stays past the cap.
    return typeof place === "function" ? place(replaced) : replaced;
  }
  if (place === "end") return [...items, data as T];
  if (place === "start") return [data as T, ...items];
  return place([...items, data as T]);
}
function reduceReadModel(state: StoreState, snapshot: SnapshotV2, type: EventType, data: unknown, seq: number, at: number): StoreState {
  if (!isObj(data)) return state;
  const patch = (fields: Partial<SnapshotV2>): StoreState => ({ ...state, snapshot: { ...snapshot, ...fields, seq, at } });
  const list = <K extends "tasks" | "attention" | "executors" | "accounts" | "hosts" | "repos">(field: K, key: string, place: Parameters<typeof upsert>[3]) => {
    const next = upsert(snapshot[field] as unknown[] | undefined, data, key, place);
    return next ? patch({ [field]: next } as Partial<SnapshotV2>) : state;
  };
  switch (type) {
    case "task": {
      if (data.removed !== true && !keptInClientSnapshot(data as WindowTask)) {
        const id = data.id;
        if (typeof id !== "string") return state;
        const tasks = (snapshot.tasks ?? []).filter(task => task.id !== id);
        return tasks.length === (snapshot.tasks ?? []).length ? patch({}) : patch({ tasks });
      }
      // A new row goes first; an update keeps its place. Both then apply the windows.
      const known = (snapshot.tasks ?? []).some(task => task.id === data.id);
      return list("tasks", "id", known
        ? items => retainTasks(items as SnapshotV2["tasks"])
        : items => retainTasks([items.at(-1)!, ...items.slice(0, -1)] as SnapshotV2["tasks"]));
    }
    case "attention": {
      // Re-sort on update too: a changed severity or raisedAt moves the item.
      const next = upsert(snapshot.attention, data, "id", "end");
      return next ? patch({ attention: next.sort(attentionOrder) }) : state;
    }
    case "executor": return list("executors", "id", "end");
    case "account": return list("accounts", "name", "end");
    case "host": return list("hosts", "alias", "end");
    case "repo": return list("repos", "key", "start");
    case "desktop.update": {
      if (typeof data.installationId !== "string" || !Number.isSafeInteger(data.revision) || Number(data.revision) < 0) return state;
      const previous = snapshot.desktopUpdates?.find(item => item.installationId === data.installationId);
      const adoptionRevision = isObj(data.adoption) && Number.isSafeInteger(data.adoption.revision) && Number(data.adoption.revision) >= 0 ? Number(data.adoption.revision) : -1;
      const previousAdoptionRevision = previous?.adoption?.revision ?? -1;
      if (previous && previous.revision > Number(data.revision)) return patch({});
      // Durable revisions guard mutations; connection safety and notification
      // delivery can change without a disk write. Newer event sequence numbers
      // must refresh those controls even when both durable revisions are equal.
      if (previous && previous.revision === Number(data.revision) && adoptionRevision <= previousAdoptionRevision) {
        if (adoptionRevision < previousAdoptionRevision || data.phase !== previous.phase) return patch({});
        // Equal revisions may only refresh volatile safety/delivery fields.
        // An old phase or candidate must never replace persisted update state.
        const next = upsert(snapshot.desktopUpdates, { ...previous, actions: data.actions, error: data.error }, "installationId", "end");
        return next ? patch({ desktopUpdates: next }) : state;
      }
      // Independently persisted revisions can produce an incomparable response.
      // Refresh the authoritative pair instead of combining stale controls.
      if (previous && adoptionRevision < previousAdoptionRevision) return { ...patch({}), needsSnapshot: true };
      const next = upsert(snapshot.desktopUpdates, data, "installationId", "end");
      return next ? patch({ desktopUpdates: next }) : state;
    }
    case "planner": return patch({ planner: data as unknown as SnapshotV2["planner"] });
    case "counts": return patch({ counts: data as unknown as SnapshotV2["counts"] });
    case "pause": return patch({ pause: (data.removed === true || !Object.keys(data).length ? null : data) as SnapshotV2["pause"] });
    case "job": return typeof data.id === "string" ? { ...state, jobs: { ...state.jobs, [data.id]: data as unknown as Job }, snapshot: { ...snapshot, seq, at } } : state;
    // A thread refetches its own messages; the snapshot holds no message rows.
    case "message": {
      const key = typeof data.taskId === "string" ? `msg:${data.taskId}` : null;
      return { ...state, snapshot: { ...snapshot, seq, at }, invalidations: key ? { ...state.invalidations, [key]: (state.invalidations[key] ?? 0) + 1 } : state.invalidations };
    }
    case "activity": return typeof data.id === "string" ? { ...state, activity: [data as unknown as ActivityEntry, ...state.activity].slice(0, ACTIVITY_CAP), snapshot: { ...snapshot, seq, at } } : state;
    default: return state;
  }
}
/** Reaching pacer again means a restarting update has finished; its closing job event can predate the fresh snapshot. */
export function withoutRestartedUpdates(jobs: Record<string, Job>): Record<string, Job> {
  return Object.values(jobs).some(restartingUpdate) ? Object.fromEntries(Object.entries(jobs).filter(([, job]) => !restartingUpdate(job))) : jobs;
}
export function reduceStore(state: StoreState, action: StoreAction): StoreState {
  switch (action.type) {
    case "waiting": return state.snapshot?.service ? { ...state, snapshot: { ...state.snapshot, service: { ...state.snapshot.service, waiting: action.waiting } } } : state;
    case "snapshot": return { ...state, snapshot: action.snapshot as SnapshotV2, needsSnapshot: false, pluginStates: {} };
    case "disconnected": return { ...state, connected: false };
    case "connected": return { ...state, connected: true, jobs: withoutRestartedUpdates(state.jobs) };
    case "reconnected": return { ...state, connected: true, connectionRevision: state.connectionRevision + 1, jobs: withoutRestartedUpdates(state.jobs) };
    case "session-ended": return { ...state, sessionEnded: true, connected: false, connectionRevision: state.connectionRevision + 1 };
    case "hello": {
      const d = action.hello.desktopBuildDiagnostic;
      const diagnostic = isObj(d) && d.proof === "unverified" && (d.status === "mismatch" || d.status === "unverified" || d.status === "legacy") ? d.status : "unknown";
      const origin = action.hello.desktopServiceOrigin;
      const desktopServiceOrigin = typeof origin === "string" && LOOPBACK_ORIGIN.test(origin) ? origin : null;
      return { ...state, version: action.hello.pacer, desktopBuildDiagnostic: diagnostic, desktopServiceOrigin, features: featuresOf(action.hello) };
    }
    case "event": {
      const event = action.event;
      if (event.type === "reset") return { ...state, needsSnapshot: true, pluginStates: {} };
      if (!state.snapshot || state.needsSnapshot || event.seq <= state.snapshot.seq) return state;
      // A notice does not change the snapshot body. Advance the cursor so a reconnect does not replay it.
      if (event.type === "notify") return { ...state, snapshot: { ...state.snapshot, seq: event.seq, at: event.at } };
      // Plugin catalog rows change only on state/error changes; ui invalidations get a
      // separate counter so surfaces re-render without refetching plugin.list.
      if (event.type === "plugin") {
        const data = isObj(event.data) ? event.data : {};
        const id = typeof data.id === "string" ? data.id : null;
        const nextState = typeof data.state === "string" ? data.state : String(data.state ?? "");
        const nextError = data.error == null ? null : String(data.error);
        const hasUi = Object.prototype.hasOwnProperty.call(data, "ui");
        const pluginStates = state.pluginStates ?? {};
        const previous = id ? pluginStates[id] : undefined;
        const stateChanged = !previous || previous.state !== nextState || previous.error !== nextError;
        const nextPluginStates = id ? { ...pluginStates, [id]: { state: nextState, error: nextError } } : pluginStates;
        const nextInvalidations = { ...state.invalidations };
        if (stateChanged) nextInvalidations.plugin = (nextInvalidations.plugin ?? 0) + 1;
        if (hasUi) nextInvalidations["plugin-ui"] = (nextInvalidations["plugin-ui"] ?? 0) + 1;
        return { ...state, pluginStates: nextPluginStates, snapshot: { ...state.snapshot, seq: event.seq, at: event.at }, invalidations: nextInvalidations };
      }
      // A machine seen on the network changes discovery.list without a config change.
      if (event.type === "discovery.found") return { ...state, snapshot: { ...state.snapshot, seq: event.seq, at: event.at }, invalidations: { ...state.invalidations, discovery: (state.invalidations.discovery ?? 0) + 1 } };
      // A terminal tab changed (create, rename, close or shell exit); the Terminal screen
      // refetches terminal.list on this counter instead of polling.
      // A request for a canvas page: CanvasPage looks for it at once.
      if (event.type === "terminal" || event.type === "control") return { ...state, snapshot: { ...state.snapshot, seq: event.seq, at: event.at }, invalidations: { ...state.invalidations, [event.type]: (state.invalidations[event.type] ?? 0) + 1 } };
      // Canvas entities are not in the snapshot; the Canvas screen applies them to its own project state.
      if (event.type.startsWith("canvas_")) {
        return { ...state, snapshot: { ...state.snapshot, seq: event.seq, at: event.at }, canvas: [...(state.canvas ?? []), event as ApiEvent].slice(-CANVAS_CAP) };
      }
      // 2.1 entities carry fields the v1 envelope parser would strip, so they skip it.
      if (state.features.readModel && (event.type === "task" || READ_MODEL_EVENTS.includes(event.type))) return reduceReadModel(state, state.snapshot, event.type, event.data, event.seq, event.at);
      // Workflow entities: bump runs invalidation so the Runs store refetches; keep seq fresh.
      if ((WORKFLOW_ENTITY_EVENTS as readonly string[]).includes(event.type)) {
        return {
          ...state,
          snapshot: { ...state.snapshot, seq: event.seq, at: event.at },
          invalidations: { ...state.invalidations, runs: (state.invalidations.runs ?? 0) + 1 },
        };
      }
      // Without the read model, an attention or counts event means the snapshot is out of date.
      if (event.type === "attention" || event.type === "counts") return { ...state, needsSnapshot: true };
      const envelope = parseEnvelope({ v: 1, type: event.type, data: event.data });
      if (!envelope) return state;
      // An assistant event says only that its chats changed.
      const area = envelope.type === "config" ? envelope.data.area : envelope.type === "assistant" ? "assistant" : null;
      const snapshot = { ...state.snapshot, ...reduce(state.snapshot as LinkSnapshot, envelope, event.at), seq: event.seq } as SnapshotV2;
      return { ...state, snapshot, needsSnapshot: state.needsSnapshot, invalidations: area ? { ...state.invalidations, [area]: (state.invalidations[area] ?? 0) + 1 } : state.invalidations };
    }
  }
}

/** Hide only the exact attention rows acknowledged by a successful review write.
 * A later question or review with a new timestamp remains visible. */
export function withoutReviewedAttention(snapshot: SnapshotV2, acknowledged: ReadonlySet<string>): SnapshotV2 {
  if (!snapshot.attention) return snapshot;
  const attention = snapshot.attention.filter(item => !acknowledged.has(`${item.id}:${item.since}`));
  return attention.length === snapshot.attention.length ? snapshot : {...snapshot, attention};
}

/** Effects live here; the reducer above remains usable without a DOM. */
export function createStore(injectedApi?: BrowserApi, Events?: typeof EventSource) {
  let state = initialState();
  const listeners = new Set<() => void>();
  let stream: EventSource | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let stopped = true;
  let generation = 0;
  let retryDelay = 1000;
  let cursorReset = false;
  let protocol: string | undefined;
  let identity: string | undefined;
  let opened = false, dropped = false;
  let offlineTimer: ReturnType<typeof setTimeout> | undefined;
  let waitingTimer: ReturnType<typeof setInterval> | undefined;
  let waitingRead = false;
  const acknowledgedReviews = new Set<string>();
  let serviceNotifier: ServiceNotifier | undefined;
  const stopServiceNotifier = () => { serviceNotifier?.stop(); serviceNotifier = undefined; };
  const dispatch = (action: StoreAction) => { if (["disconnected", "session-ended"].includes(action.type)) invalidateQueryCache(api); state = reduceStore(state, action); if (state.snapshot && acknowledgedReviews.size) state = {...state,snapshot:withoutReviewedAttention(state.snapshot,acknowledgedReviews)}; if (action.type === "disconnected") platform.setConnectionStatus("reconnecting"); else if (action.type === "reconnected") platform.setConnectionStatus("connected"); else if (action.type === "session-ended") platform.setConnectionStatus("disconnected"); for (const listener of listeners) listener(); };
  const endSession = () => { stopServiceNotifier(); stream?.close(); clearTimeout(timer); clearTimeout(offlineTimer); api.setConnected?.(false); dispatch({ type: "session-ended" }); };
  const api = injectedApi ?? createApi(endSession);
  const ensureServiceNotifier = (version: string): Promise<void> => {
    if (platform.desktop) return Promise.resolve();
    serviceNotifier ??= createServiceNotifier({
      call: (op, params) => api.call(op, params ?? {}),
      notify: (title, options) => platform.notify(title, options),
      desktop: false,
      version: version || "0.0.0-dev",
    });
    return serviceNotifier.start();
  };
  const pollWaiting = async () => {
    if (stopped || !state.connected || waitingRead) return;
    waitingRead = true;
    const current = generation;
    try {
      const result = await api.snapshot();
      if (!stopped && state.connected && current === generation) dispatch({ type: "waiting", waiting: (result.snapshot as SnapshotV2).service?.waiting });
    } catch { /* The stream owns connection and retry state. */ }
    finally { waitingRead = false; }
  };
  const retry = () => {
    clearTimeout(timer);
    timer = setTimeout(() => { if (!stopped && !state.sessionEnded) void refresh(); }, retryDelay);
    retryDelay = Math.min(retryDelay * 2, 30_000);
  };
  async function refresh() {
    const current = ++generation;
    stream?.close();
    clearTimeout(timer);
    try {
      const hello = await api.hello();
      if (stopped || current !== generation) return;
      const changedProtocol = protocol !== undefined && protocol !== hello.protocol;
      const changedIdentity = identity !== undefined && identity !== hello.pacer;
      if (changedProtocol || changedIdentity) { cursorReset = true; invalidateQueryCache(api); }
      const resync = !state.snapshot || state.needsSnapshot || changedProtocol || changedIdentity;
      const result = resync ? await api.snapshot() : { snapshot: state.snapshot!, seq: state.snapshot!.seq };
      protocol = hello.protocol;
      identity = hello.pacer;
      if (stopped || current !== generation) return;
      // A warm service cache can lag behind the event that prompted this read.
      // Never rewind the cursor and replay that same invalidation in a tight loop.
      if (!cursorReset && state.snapshot && result.seq < state.snapshot.seq) { retry(); return; }
      cursorReset = false;
      dispatch({ type: "hello", hello });
      dispatch({ type: "snapshot", snapshot: { ...result.snapshot, seq: result.seq } });
      // Register before subscribing so a notify cannot be committed before this client id exists.
      await ensureServiceNotifier(hello.pacer);
      if (stopped || current !== generation) return;
      const eventPath = `${hello.protocol.split(".")[0] === "3" ? "/v3/events?since=" : "/v2/events?since="}${result.seq}`;
      const source = stream = (Events ? new Events(eventPath) : platform.subscribeEvents(eventPath));
      const active = () => !stopped && stream === source && !state.sessionEnded;
      source.addEventListener("open", () => {
        if (!active()) return;
        retryDelay = 1000;
        clearTimeout(offlineTimer); api.setConnected?.(true); platform.setConnectionStatus("connected");
        dispatch({ type: opened && dropped ? "reconnected" : "connected" });
        opened = true; dropped = false;
        // Layout marks the shared client offline before the first hello. Register again now that it is connected.
        void ensureServiceNotifier(hello.pacer);
      });
      source.addEventListener("error", () => {
        if (!active()) return;
        // Own retries: HTTP errors can permanently close the native EventSource.
        source.close();
        retry();
        if (opened) dropped = true;
        clearTimeout(offlineTimer);
        if (opened && api.setConnected) offlineTimer = setTimeout(() => api.setConnected?.(false), 2000);
        dispatch({ type: "disconnected" });
        // EventSource does not expose HTTP status. A normal request detects expired cookies.
        void api.hello().catch(error => { if (active() && error instanceof ApiError && error.status === 401) endSession(); });
      });
      for (const type of new Set<string>([...V1_EVENTS, ...hello.events])) source.addEventListener(type, event => {
        if (!active()) return;
        try {
          const message = event as MessageEvent;
          const seq = Number(message.lastEventId);
          if (!Number.isSafeInteger(seq) || seq < 0) return;
          if (type === "reset") cursorReset = true;
          const data = JSON.parse(message.data);
          const cursor = state.snapshot?.seq;
          dispatch({ type: "event", event: { seq, at: Date.now() / 1000, type: type as EventType, data } });
          if (type === "notify" && cursor !== undefined && seq > cursor && state.snapshot?.seq === seq) serviceNotifier?.event({ type: "notify", data });
          if (state.needsSnapshot) void refresh();
        } catch { cursorReset = true; state = { ...state, needsSnapshot: true }; void refresh(); }
      });
    } catch (error) {
      if (stopped || current !== generation) return;
      if (error instanceof ApiError && error.status === 401) { endSession(); return; }
      dispatch({ type: "disconnected" });
      retry();
    }
  }
  return {
    getState: () => state,
    acceptReview(id: string) {
      if (!state.snapshot) return;
      for (const item of state.snapshot.attention ?? []) if (item.taskId === id) acknowledgedReviews.add(`${item.id}:${item.since}`);
      dispatch({type:"snapshot",snapshot:state.snapshot});
    },
    /** Resynchronize after an unreplayable gap or an explicit identity/protocol change. */
    refresh: () => { cursorReset = true; state = { ...state, needsSnapshot: true }; invalidateQueryCache(api); return refresh(); },
    subscribe(listener: () => void) { listeners.add(listener); return () => { listeners.delete(listener); }; },
    start() { stopped = false; platform.setConnectionStatus("connecting"); void refresh(); waitingTimer = setInterval(() => void pollWaiting(), 5000); return () => { stopped = true; stopServiceNotifier(); clearInterval(waitingTimer); generation++; stream?.close(); clearTimeout(timer); clearTimeout(offlineTimer); platform.setConnectionStatus("disconnected"); }; },
  };
}
