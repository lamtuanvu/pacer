/** The design canvas screen (boards 29 and 29b): a project's boards as live previews, incoming boards from tasks, status and revisions. */
import { useContext, useEffect, useMemo, useRef, useState } from "preact/hooks";
import { useCanvasStyles } from "./canvas-styles";
import { Alert } from "../../ds/Alert";
import { Button, IconButton } from "../../ds/Button";
import { FilterChip, SegmentedControl, SelectableRow } from "../../ds/Patterns";
import { Kbd } from "../../ds/Kbd";
import { Pill } from "../../ds/Pill";
import { canvasStore } from "../../data/canvas";
import { hrefFor, routes, type RouteQuery } from "../../router";
import { useMedia } from "../../shell/narrow";
import { FrameSlot, useFrame, useFrameHeading } from "../../shell/slots";
import { TaskContext } from "../task-shared";
import { usePanZoom } from "../use-pan-zoom";
import { panBy, ZOOM_STEP, type BoardView } from "../runs/live-board-view";
import type { BoardState } from "../../../../src/canvas/scan";
import type { ProjectSummary } from "../../data/canvas";
import type { BoardStatus } from "../../../../src/canvas/schema";
import type { ApiEvent } from "../../../../src/api/protocol";
import { boardsBeyond, clampPan, DESKTOP_FIT_MIN, FIT_PAD, FIT_ZOOM_MIN, fitToBoards, LABEL_ROOM, LABEL_ROOM_PHONE, phoneFit, phoneSideways, SECTION_LABEL_ROOM, spaceRows, ZOOM_MAX } from "./canvas-layout";
import { boardKeyOf, CanvasStage, layoutBoards, sectionAnchors, type DrawingSlot, type FailedSlot } from "./CanvasStage";
import { isIncomingChange, previewOrigin } from "./BoardFrame";
import { offerReports } from "./report";
import { VIEWPORT_WIDTHS } from "../../../../src/canvas/report-schema";
import { isDesktop } from "../../data/desktop";
import { executorLabel } from "../../../../src/view-model/words";
import { OpenFolderForm, ProjectPicker } from "./ProjectPicker";
import { recentFolders, rememberFolder } from "./FolderPicker";
import { ExportChoice, exportChoiceOf, OpenDesignFolder, type ExportChoiceData } from "./ExportChoice";
import { StartStatusLine } from "./StartStatus";
import { readReadiness } from "../../data/control-check";
import type { StartStatus } from "./start-status-model";
import { CanvasSidePanel, type CanvasPanelTab, type NumberedRevision } from "./SidePanel";
import { Composer } from "./Composer";
import { useComments, useSignal } from "./use-comments";
import { RevisionCompare } from "./RevisionCompare";
import { DisableDesign, EnableDesign } from "./EnableDesign";
import { blankDraft, NewDesign, type NewDesignDraft, type NewDesignResult, type RepoChoice } from "./NewDesign";
import { RunStrip } from "./RunStrip";
import { ViewMenu } from "./ViewMenu";
import { projectOfSteps } from "./CanvasLink";
import type { StripModel } from "./run-strip-model";
import { CHECKING, countsOf, isUnverified, isCheckingNote, findingsOf, headerCount, NOT_CHECKED, SEVERITY_WORDS } from "./findings-model";
import { Glyph } from "./Glyph";
import { BuiltCompare, type PicturesState } from "./BuiltCompare";
import type { BuildRun, Compared } from "../../data/canvas";
import { buildHeader, diffRows, fromDesignRun } from "./verify-model";
import { VerifyPanel, type ComparedState, type VerifyPanelProps } from "./VerifyPanel";
import { runsHref } from "./build-links";

export { VIEWPORT_WIDTHS };
type Viewport = keyof typeof VIEWPORT_WIDTHS;
const VIEWPORT_ICONS: Record<Viewport, string> = {
  desktop: "M3 4h18v12H3zM8 20h8M12 16v4",
  tablet: "M5 3h14v18H5zM11 18h2",
  phone: "M7 3h10v18H7zM11 18h2",
};
/** Used when the stage cannot be measured (before layout, or a test DOM). */
const FALLBACK_STAGE = { width: 1200, height: 800 };

/** The chrome theme (stage backdrop) is remembered per project on this device; previews are not themed. */
const THEME_KEY = "pacer.canvas.theme";
function savedThemes(): Record<string, "light" | "dark"> {
  try { const v = JSON.parse(globalThis.localStorage?.getItem(THEME_KEY) ?? "{}"); return v && typeof v === "object" ? v : {}; } catch { return {}; }
}
/** The app's current colour scheme: its `data-theme` when set, else the system's; kept current while the screen is open. */
function appThemeNow(): "light" | "dark" {
  if (typeof document === "undefined") return "light";
  const set = document.documentElement?.dataset?.theme;
  return set === "dark" || (!set && typeof window !== "undefined" && !!window.matchMedia?.("(prefers-color-scheme: dark)")?.matches) ? "dark" : "light";
}
function useAppTheme(): "light" | "dark" {
  const [now, setNow] = useState(appThemeNow);
  useEffect(() => {
    const update = () => setNow(appThemeNow());
    const media = typeof window !== "undefined" ? window.matchMedia?.("(prefers-color-scheme: dark)") : undefined;
    media?.addEventListener?.("change", update);
    const observer = typeof MutationObserver === "undefined" || typeof document === "undefined" ? null : new MutationObserver(update);
    if (observer && document.documentElement?.nodeType) { try { observer.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] }); } catch { /* no observer: the scheme is read on mount */ } }
    update();
    return () => { media?.removeEventListener?.("change", update); observer?.disconnect(); };
  }, []);
  return now;
}
/** Forget the choice for a project, so its stage follows the app's theme again. */
function clearTheme(project: string) {
  try { const all = savedThemes(); delete all[project]; globalThis.localStorage?.setItem(THEME_KEY, JSON.stringify(all)); } catch { /* storage unavailable */ }
}
function saveTheme(project: string, theme: "light" | "dark") {
  try { globalThis.localStorage?.setItem(THEME_KEY, JSON.stringify({ ...savedThemes(), [project]: theme })); } catch { /* storage unavailable: the choice lasts this visit */ }
}

const DRAFT_KEY = "pacer.canvas.newDesign";
function savedDraft(): NewDesignDraft {
  try {
    const v = JSON.parse(globalThis.localStorage?.getItem(DRAFT_KEY) ?? "null") as Partial<NewDesignDraft> | null;
    return v && typeof v === "object" ? { brief: typeof v.brief === "string" ? v.brief : "", repo: typeof v.repo === "string" ? v.repo : "", variants: typeof v.variants === "number" ? v.variants : blankDraft.variants, consent: v.consent !== false } : blankDraft;
  } catch { return blankDraft; }
}
function saveDraft(draft: NewDesignDraft): void {
  try { if (draft === blankDraft) globalThis.localStorage?.removeItem(DRAFT_KEY); else globalThis.localStorage?.setItem(DRAFT_KEY, JSON.stringify(draft)); } catch { /* storage unavailable: the draft lasts this visit */ }
}

const go = (hash: string) => { location.hash = hash; };
/** Selecting a board records it in the address without a new history entry or a route change. */
function recordBoard(href: string) {
  try { if (typeof history !== "undefined" && history.replaceState) history.replaceState(history.state, "", href); } catch { /* address bar is informational */ }
}

/** What a project in the list says about itself: what waits for the person, or that it is read-only. */
function projectNote(p: ProjectSummary): { tone: "info" | "good" | "warn" | "neutral"; label: string } | null {
  if (p.index_error) return { tone: "warn", label: "Can't be read" };
  if (p.read_only) return { tone: "neutral", label: "Read-only" };
  if (p.ready) return { tone: "info", label: `${p.ready} to review` };
  if (p.boards > 0 && p.approved === p.boards) return { tone: "good", label: "Approved" };
  return null;
}

/** The canvas with no project open (board CanvasStart, frame 1): one sentence, New design, Open a design folder…, and the projects. */
function EmptyCanvas({ projects, listError, onChoose, onNew, onOpenFolder, newRef }: {
  projects: ProjectSummary[]; listError: string | null; onChoose: (id: string) => void;
  /** Absent where the service cannot start a design run. */
  onNew?: (() => void) | undefined;
  onOpenFolder: () => void;
  newRef: { current: HTMLButtonElement | null };
}) {
  return <div className="cv-stage cv-stage--center">
    <section className="cv-card cv-welcome" aria-labelledby="cv-empty-title">
      <svg className="cv-card__icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M7 3v18M17 3v18M3 7h18M3 17h18" /></svg>
      <h2 id="cv-empty-title" className="cv-card__title">Canvas</h2>
      <p className="cv-card__text">Agents draw screen designs here; you comment, pick one and approve it; then an agent builds it.</p>
      <div className="cv-welcome__actions">
        {onNew && <Button ref={newRef} variant="primary" onClick={onNew}>New design</Button>}
        <Button onClick={onOpenFolder}>Open a design folder…</Button>
      </div>
      {listError && <Alert tone="error" title="Your projects could not be listed" compact>{listError}</Alert>}
      {projects.length > 0 ? <div className="cv-welcome__projects">
        <span className="cv-label" id="cv-empty-projects">Your projects</span>
        <div role="group" aria-labelledby="cv-empty-projects" className="cv-welcome__list">
          {projects.map(p => { const note = projectNote(p); return <SelectableRow key={p.id} layout="list" title={p.root} onClick={() => onChoose(p.id)}
            aria-label={`${p.name}, ${p.boards} ${p.boards === 1 ? "board" : "boards"}${note ? `, ${note.label}` : ""}`}>
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M7 3v18M17 3v18M3 7h18M3 17h18" /></svg>
            <span className="cv-menu__text"><strong>{p.name}</strong><span className="cv-cap">{p.boards} {p.boards === 1 ? "board" : "boards"}</span></span>
            {note && <Pill tone={note.tone}>{note.label}</Pill>}
          </SelectableRow>; })}
        </div>
      </div> : !listError && <p className="cv-cap">Projects you start will be listed here.</p>}
    </section>
  </div>;
}

/** The board's build run: the one the service lists (it outlives a reload), else the one this page just started. */
function buildRunOf(board: BoardState | null | undefined, startedHere: Record<string, string>, listed: BuildRun[] | undefined): VerifyPanelProps["started"] {
  if (!board) return null;
  const here = startedHere[boardKeyOf(board)];
  // The service keeps one build per board id. A design run's copy is that build's board when the build was of this copy's content;
  // any other view's board (a task's incoming copy) is built once it reaches base, never from here.
  const known = board.view === "base" ? listed?.find(b => b.board === board.id)
    : fromDesignRun(board.view) ? listed?.find(b => b.board === board.id && b.hash === board.hash) : undefined;
  if (known && (!here || known.runId === here)) return { run: known.runId, href: runsHref(known.runId), status: known.status, hash: known.hash, workflow: known.workflow };
  return here ? { run: here, href: runsHref(here), status: "started" } : null;
}

export function CanvasPage({ projectId, board: routeBoard, query }: { projectId?: string; board?: string; query: RouteQuery }) {
  useCanvasStyles();
  const { state: app, api } = useContext(TaskContext);
  const store = useMemo(() => canvasStore(api), [api]);
  const projects = useSignal(store.projects), state = useSignal(store.state), message = useSignal(store.message), listError = useSignal(store.listError);
  const findings = useSignal(store.findings), findingsError = useSignal(store.findingsError), kinds = useSignal(store.kinds), kindsError = useSignal(store.kindsError);
  const frame = useFrame(), side = !!frame && !frame.inline;
  const [loadError, setLoadError] = useState<string | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [selected, setSelected] = useState<string | null>(null);
  const [tab, setTab] = useState<CanvasPanelTab>("boards");
  const [viewports, setViewports] = useState<Record<string, Viewport>>({});
  // The preview theme the person chose for this project wins; without one it is the app's own, which it follows.
  const [chosenTheme, setChosenTheme] = useState<"light" | "dark" | null>(() => (projectId && savedThemes()[projectId]) || null);
  const appTheme = useAppTheme();
  const theme = chosenTheme ?? appTheme;
  const [busy, setBusy] = useState(false);
  const [revisions, setRevisions] = useState<NumberedRevision[] | null>(null);
  const [revisionsError, setRevisionsError] = useState<string | null>(null);
  const [said, setSaid] = useState("");
  const [enable, setEnable] = useState<"closed" | "open" | "cancelled">("closed");
  const [disabling, setDisabling] = useState(false);
  const [statusFail, setStatusFail] = useState<string | null>(null);
  const narrow = useMedia("(width <= 767px)");
  /** The control that gets focus once it is on the page (a dialog closed, and its opener went away). */
  const [focusNext, setFocusNext] = useState<"turn-on" | "turn-off" | "banner" | "new-design" | "read-only" | "project" | null>(null);
  const turnOn = useRef<HTMLButtonElement>(null), turnOff = useRef<HTMLButtonElement>(null), banner = useRef<HTMLButtonElement>(null);
  // A project just opened from the export choice: its read-only notice, or the picker that names it (the dialog's buttons are gone).
  const readOnlyNotice = useRef<HTMLDivElement>(null), pickerButton = useRef<HTMLButtonElement>(null);
  const [systemRev, setSystemRev] = useState(0);
  // New design: the dialog and its draft (kept while the person turns Design on), the run just started, and what the strip read of the run.
  const [creating, setCreating] = useState(false);
  // The New design draft outlives Cancel and leaving the canvas, on this device: a brief is never lost.
  const [draft, setDraftState] = useState<NewDesignDraft>(savedDraft);
  const setDraft = (next: NewDesignDraft) => { setDraftState(next); saveDraft(next); };
  const [reopenNew, setReopenNew] = useState(false);
  const [pending, setPending] = useState<{ runId: string; folder: string; repo: string } | null>(null);
  const [runModel, setRunModel] = useState<StripModel | null>(null);
  // While a new run's variants are drawn: a placeholder board per variant and the status line (board CanvasStart, frame 3).
  const [startModel, setStartModel] = useState<StartStatus | null>(null);
  const newButton = useRef<HTMLButtonElement>(null), viewButton = useRef<HTMLButtonElement>(null), deskViewButton = useRef<HTMLButtonElement>(null);
  const [compare, setCompare] = useState<{ older: NumberedRevision; newer: NumberedRevision } | null>(null);
  // The built screen against its board: the latest comparison of the selected board, what the stage shows, and the difference picked.
  // Kept with the board it was read for: a board that is selected next shows loading, never the one before.
  const [comparedFor, setCompared] = useState<{ key: string | null; value: ComparedState }>({ key: null, value: { state: "loading" } });
  const currentKey = selected;
  const compared: ComparedState = comparedFor.key === currentKey ? comparedFor.value : { state: "loading" };
  const [showBuilt, setShowBuilt] = useState(false);
  const [builtAs, setBuiltAs] = useState<"side" | "slider">("side");
  const [pickedDiff, setPickedDiff] = useState<string | null>(null);
  const [builds, setBuilds] = useState<Record<string, string>>({});
  // The desktop page comes from the app bundle, so previews load from the service origin its shell reported.
  const origin = previewOrigin(isDesktop(), app.desktopServiceOrigin);
  const supported = !app.features.ops.size || app.features.ops.has("canvas.project.get");
  const commentable = !app.features.ops.size || app.features.ops.has("canvas.comment.list");
  const checkable = !app.features.ops.size || (app.features.ops.has("canvas.finding.list") && app.features.ops.has("canvas.kind.list"));
  const name = state?.project.name ?? null;
  useFrameHeading(name ? { title: `Canvas · ${name}` } : null);

  // The project list and the open project load on arrival and again after a reconnect (events may have been missed).
  const applied = useRef(0);
  useEffect(() => {
    if (!supported) return;
    let active = true;
    setLoadError(null);
    applied.current = Math.max(0, ...(app.canvas ?? []).map(e => e.seq));
    void store.list();
    // New design is offered with no project open too (the list and empty state), so the kinds are read here as well.
    if (!projectId) { setLoaded(true); if (checkable) void store.readKinds(); return; }
    store.open(projectId).then(() => { if (active) setLoaded(true); if (commentable) void store.refreshThreads(); if (checkable) { void store.readKinds(); void store.readFindings(); } }, (e: unknown) => {
      if (active) { setLoadError(e instanceof Error ? e.message : String(e)); setLoaded(true); }
    });
    return () => { active = false; };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- app.canvas is read for its cursor only
  }, [store, projectId, app.connectionRevision, supported]);

  // Live updates: apply canvas events newer than the last one applied. Project events always apply, so the picker
  // and the empty screen follow projects opened or closed elsewhere. Board events wait until the open project's
  // state is here: the cursor does not move past them before then, so none is lost.
  useEffect(() => {
    const fresh = (app.canvas ?? []).filter((e: ApiEvent) => e.seq > applied.current);
    if (!fresh.length) return;
    if (state) {
      for (const e of fresh) store.applyEvent(e);
      applied.current = fresh.at(-1)!.seq;
      return;
    }
    for (const e of fresh) if (e.type === "canvas_project") store.applyEvent(e);
    if (!projectId) applied.current = fresh.at(-1)!.seq;
  }, [app.canvas, state, store, projectId]);

  // This page renders boards for layout reports while it shows their project, and at no other time.
  const reportable = app.features.ops.has("canvas.board.report") && !loadError && state?.project.id === projectId ? projectId : undefined;
  const serviceOrigin = useRef(app.desktopServiceOrigin), reports = useRef<ReturnType<typeof offerReports>>();
  serviceOrigin.current = app.desktopServiceOrigin;
  useEffect(() => {
    if (!reportable) return;
    const offered = reports.current = offerReports(api, reportable, () => serviceOrigin.current);
    return () => { reports.current = undefined; offered.stop(); };
  }, [api, reportable]);
  useEffect(() => { if (app.invalidations.control) reports.current?.poke(); }, [app.invalidations.control]);

  const boards = state?.boards ?? [];
  // Frames that loaded while canvas.json was unreadable load again once it is readable (BUG-1).
  const [reload, setReload] = useState(0);
  const hadIndexError = useRef(false);
  useEffect(() => {
    const broken = !!state?.project.indexError;
    if (hadIndexError.current && !broken) setReload(n => n + 1);
    hadIndexError.current = broken;
  }, [state?.project.indexError]);
  // A board's frame width: the viewport chosen here, else the viewport its index entry names, else its own width.
  const widthFor = (v: Viewport | null | undefined) => v ? VIEWPORT_WIDTHS[v] : undefined;
  const frameWidth = (b: BoardState) => widthFor(viewports[boardKeyOf(b)]) ?? widthFor(b.viewport) ?? b.w;
  const laidBase = useMemo(() => layoutBoards(boards, frameWidth), [boards, viewports]);
  const sections = useMemo(() => new Map((state?.sections ?? []).map(x => [x.id, x.title])), [state?.sections]);

  // Selection: the route's board (base first) on arrival; a board that disappears drops the selection.
  useEffect(() => {
    if (!routeBoard || !state) return;
    const match = boards.find(b => b.id === routeBoard && !b.incoming) ?? boards.find(b => b.id === routeBoard);
    if (match) setSelected(boardKeyOf(match));
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once per route board and project load
  }, [routeBoard, !!state]);
  const current = boards.find(b => boardKeyOf(b) === selected) ?? null;
  const select = (key: string) => {
    setSelected(key);
    const b = boards.find(x => boardKeyOf(x) === key);
    if (b && !b.incoming && projectId) recordBoard(hrefFor(routes.canvas(projectId, b.id), query));
  };

  // Revisions of the selected board, refetched when its content changes.
  useEffect(() => {
    setRevisions(null); setRevisionsError(null); setCompare(null);
    if (!current) return;
    let active = true;
    store.revisions(current.id, current.view).then(
      list => { if (active) setRevisions(list.map((r, i) => ({ ...r, n: i + 1 }))); },
      (e: unknown) => { if (active) setRevisionsError(e instanceof Error ? e.message : String(e)); });
    return () => { active = false; };
  }, [store, current?.view, current?.id, current?.hash]);

  // The latest comparison of the selected board, read again when the board, its handoff or its result changes.
  useEffect(() => {
    setPickedDiff(null);
    const key = currentKey;
    const put = (value: ComparedState) => setCompared({ key, value });
    if (!current || !checkable) { put({ state: "ready", data: null }); return; }
    if (!current.handoff && !current.verify && !current.attempt) { put({ state: "ready", data: null }); return; }
    let active = true;
    // A reload of the same board keeps what is shown until the new answer comes; another board starts empty.
    setCompared(was => was.key === key ? was : { key, value: { state: "loading" } });
    store.readCompared(current).then(
      ({ compared: data, attempt }) => { if (active) put({ state: "ready", data, attempt }); },
      (e: unknown) => { if (active) put({ state: "error", message: e instanceof Error ? e.message : String(e) }); });
    return () => { active = false; };
  }, [store, current?.view, current?.id, current?.hash, current?.verify?.at, current?.handoff?.at, current?.handoff?.stale, current?.attempt?.at, checkable]);
  const comparedData: Compared | null = compared.state === "ready" ? compared.data : null;
  const builtShots = comparedData?.shots && comparedData.shots.built !== null ? comparedData : null;
  useEffect(() => { if (!builtShots) setShowBuilt(false); }, [!!builtShots]);
  useEffect(() => { setShowBuilt(false); }, [current?.view, current?.id]);
  // The pictures: read through the API client as blobs and shown from object URLs, so no image loads from another origin (the desktop policy allows `blob:`).
  // Read only while Compare is open; the URLs are revoked when the comparison, the board or the view changes.
  const wantPictures = showBuilt && !!builtShots && !!current;
  const builtId = builtShots?.shots?.built ?? null, boardId = builtShots?.shots?.board ?? null;
  const [pictures, setPictures] = useState<PicturesState>({ state: "loading" });
  useEffect(() => {
    if (!wantPictures || !current) return;
    let active = true;
    const urls: string[] = [];
    setPictures({ state: "loading" });
    store.readPictures(current).then(got => {
      if (!active) return;
      const make = (b: Blob | null) => { if (!b) return null; const u = URL.createObjectURL(b); urls.push(u); return u; };
      // Pictures of another run than the one this page was told of are not shown with its result.
      const same = got.ids.built === builtId && got.ids.board === boardId;
      setPictures(same ? { state: "ready", built: make(got.built), board: make(got.board) } : { state: "error" });
    }, () => { if (active) setPictures({ state: "error" }); });
    return () => { active = false; for (const u of urls) URL.revokeObjectURL(u); };
  }, [store, wantPictures, current?.id, current?.view, builtId, boardId]);
  const pickedRow = comparedData && pickedDiff !== null ? diffRows(comparedData.result).find(r => r.key === pickedDiff) ?? null : null;
  const buildBoard = async () => {
    if (!current) return;
    const started = await store.buildBoards([current.id]);
    setBuilds(b => ({ ...b, [boardKeyOf(current)]: started.run.id }));
    void store.refreshRun();
  };

  // Camera: fit once per project when its boards arrive; the person's view is kept after that.
  const stageRef = useRef<HTMLElement>(null);
  // A branch of this project's run that failed and wrote no board gets a slot after the boards that did arrive. A variant the person did not
  // choose gets a neutral slot named by its board while the run goes on (board CanvasNewDesign frame 04).
  const letterOf = (branch: string) => branch.length === 1 ? branch.toUpperCase() : branch;
  // Variants usually share a board title: the slot names the variant too, "Sign in · B", as frame 04 does.
  const titleOf = (branch: string) => {
    const id = state?.run?.boardsByBranch[branch]?.[0], title = id ? state?.run?.boardTitles?.[id] : undefined, suffix = ` · ${letterOf(branch)}`;
    return title ? (title.endsWith(suffix) ? title : `${title}${suffix}`) : `Variant ${letterOf(branch)}`;
  };
  const failedBranches: { branch: string; taskId?: string; notChosen?: { title: string; chose: string } }[] = state?.run && runModel ? [
    ...runModel.failedBranches,
    ...runModel.notChosen.map(n => ({ ...n, notChosen: { title: titleOf(n.branch), chose: runModel.chose.map(letterOf).join(", ") } })),
  ].sort((a, b) => a.branch.localeCompare(b.branch)) : [];
  const tasks = app.snapshot?.tasks;
  const executorOf = useMemo(() => (taskId: string) => { const t = (tasks ?? []).find(x => x.id === taskId) as { executor?: string } | undefined; return t?.executor ? executorLabel(t.executor) : undefined; }, [tasks]);
  const waitOf = useMemo(() => (taskId: string) => { const t = (tasks ?? []).find(x => x.id === taskId) as { queue?: { detail?: string } | null } | undefined; return t?.queue?.detail; }, [tasks]);
  const hasBoard = useMemo(() => (taskId: string) => boards.some(b => b.view === `task:${taskId}`), [boards]);
  const stopRun = async (id: string, rev: number) => { await api.call("run.stop", { id, expect_rev: rev }); setSaid("The run is stopped. Its agents' finished work stays in Runs."); };
  const agentOf = (taskId?: string) => { const t = taskId ? (app.snapshot?.tasks ?? []).find(x => x.id === taskId) as { executor?: string } | undefined : undefined; return t?.executor ? executorLabel(t.executor) : undefined; };
  type Box = { x: number; y: number; w: number; h: number; incoming?: boolean };
  const slotsFor = (laid: readonly Box[]): FailedSlot[] => {
    const slotRef = laid.filter(b => b.incoming).at(-1) ?? laid.at(-1);
    return slotRef ? failedBranches.map((f, i) => ({ branch: f.branch, x: Math.max(...laid.map(b => b.x + b.w)) + 80 + i * (slotRef.w + 80), y: slotRef.y, w: slotRef.w, h: slotRef.h, ...(agentOf(f.taskId) ? { agent: agentOf(f.taskId)! } : {}), ...(f.notChosen ? { notChosen: f.notChosen } : {}) })) : [];
  };
  // A placeholder per variant still being drawn: after the boards there are, or a row of desktop-sized frames on an empty canvas.
  const drawingCount = state ? startModel?.placeholders.length ?? 0 : 0;
  const drawingFor = (laid: readonly Box[]): DrawingSlot[] => {
    if (!drawingCount || !startModel) return [];
    const ref = laid.filter(b => b.incoming).at(-1) ?? laid.at(-1);
    const w = ref?.w ?? VIEWPORT_WIDTHS.desktop, h = ref?.h ?? 900, x0 = laid.length ? Math.max(...laid.map(b => b.x + b.w)) + 80 : 0;
    return startModel.placeholders.map((p, i) => ({ ...p, x: x0 + i * (w + 80), y: ref?.y ?? 0, w, h }));
  };
  const withSlots = (laid: readonly Box[]) => { const drawing = drawingFor(laid); return { drawing, failed: slotsFor([...laid, ...drawing]) }; };
  // A row that starts a section carries the section label above its header: on a phone it gets more room.
  const sectionTops = useMemo(() => new Set(sectionAnchors(laidBase, sections).map(a => a.y)), [laidBase, sections]);
  const startsSection = (b: { y: number }) => sectionTops.has(b.y);
  const labelRoom = narrow ? LABEL_ROOM_PHONE + (laidBase.length && sectionTops.has(Math.min(...laidBase.map(b => b.y))) ? SECTION_LABEL_ROOM : 0) : LABEL_ROOM;
  const fit = (s: { width: number; height: number }): BoardView => {
    const extra = withSlots(laidBase), room = { w: s.width, h: s.height - labelRoom }, base = [...laidBase, ...extra.drawing, ...extra.failed];
    if (!narrow) { const c = fitToBoards(base, room, FIT_PAD, DESKTOP_FIT_MIN); return { x: c.x, y: c.y + labelRoom, k: c.zoom }; }
    // On a phone the widest row fills the stage width (never below 30%); the rest is reached by scrolling down.
    const c = phoneFit(base, { w: s.width });
    return { x: c.x, y: c.y + labelRoom, k: c.zoom };
  };
  const zoom = (v: BoardView, factor: number, cx: number, cy: number): BoardView => {
    // Zooming out goes as far as a fit can, so a fitted wide canvas never jumps in on the first zoom out.
    const k = Math.min(ZOOM_MAX, Math.max(FIT_ZOOM_MIN, v.k * factor));
    if (k === v.k) return v;
    const ratio = k / v.k, round = (n: number) => Math.round(n * 100) / 100;
    return { x: round(cx - (cx - v.x) * ratio), y: round(cy - (cy - v.y) * ratio), k: Math.round(k * 10000) / 10000 };
  };
  // A drag that starts on a board pans once it moves; a click without movement still selects the board.
  // What a pan may not leave behind: the boards (and failed slots) as laid out, and the header room above them. Read when a pan happens.
  const extent = useRef<{ boards: { x: number; y: number; w: number; h: number }[]; top: number }>({ boards: [], top: 0 });
  const pan = usePanZoom({ clamp: (next, prev, size) => clampPan(next, prev, extent.current.boards, { w: size.width, h: size.height }, extent.current.top), viewport: stageRef, fallback: FALLBACK_STAGE, fit, fitMessage: narrow ? "Fitted to the width; scroll down for more rows" : "All boards fitted to the window", zoom, deferDrag: t => !!t?.closest?.("[data-board]"), plainWheel: "pan",
    skipDrag: t => !!t?.closest?.("[data-composer]") });
  // On a phone the rows of boards are spaced for their 44 px headers at the current zoom.
  const laidOut = useMemo(() => narrow ? spaceRows(laidBase, pan.view.k, startsSection) : laidBase, [laidBase, narrow, pan.view.k, sectionTops]);
  const { drawing: drawingSlots, failed: slots } = withSlots(laidOut);
  extent.current = { boards: [...laidOut, ...drawingSlots, ...slots], top: labelRoom };
  const fittedFor = useRef<string | null>(null);
  useEffect(() => {
    // Once per project, and once more when a failed branch's slot arrives (it sits beyond the boards that did).
    // A placeholder that comes or goes (a variant's board arrived) moves what is on the canvas: fit again, as for a failed slot.
    const key = `${state?.project.id}:${slots.length}:${drawingSlots.length}`;
    if (!state || (!laidOut.length && !drawingSlots.length) || fittedFor.current === key) return;
    fittedFor.current = key;
    pan.refit();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- fit once per project
  }, [state?.project.id, laidOut.length, slots.length, drawingSlots.length]);

  // The stage's size, kept current by a ResizeObserver so a resized window re-culls the frames.
  const baseView = state?.views.find(v => v.view === "base");
  const stageShown = !!state && (boards.length > 0 || drawingCount > 0) && !compare && !(showBuilt && builtShots) && baseView?.state !== "missing";
  const [stageSize, setStageSize] = useState(FALLBACK_STAGE);
  useEffect(() => {
    const el = stageRef.current;
    if (!el) return;
    const measure = () => { const next = pan.size(); setStageSize(prev => prev.width === next.width && prev.height === next.height ? prev : next); };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- re-observe when the stage mounts or unmounts
  }, [stageShown]);

  const showComments = () => { setTab("comments"); if (side && frame?.details && !frame.details.open) frame.details.toggle(); };
  const comments = useComments({ store, app, boards: laidOut, view: pan.view, stageRef, select, showPanel: showComments, panBy: (dx, dy) => pan.setView(v => panBy(v, dx, dy)), enabled: commentable && !!state, stepsOver: runModel?.stepsOver ?? [] });
  // Escape leaves comment mode wherever focus is on the page (a toolbar button, the panel), not only on the stage; a field or
  // dialog that uses Escape itself (the composer, a menu) handles it first.
  useEffect(() => {
    if (!comments.on || typeof document === "undefined") return;
    const leave = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented || comments.composing) return;
      const t = e.target as HTMLElement | null;
      if (t?.closest?.("input, textarea, [contenteditable='true'], dialog, [role='menu']")) return;
      comments.setMode(false);
    };
    document.addEventListener("keydown", leave);
    return () => document.removeEventListener("keydown", leave);
  }, [comments.on, comments.composing]);
  const handlers = { ...pan.handlers, onKeyDown: (e: KeyboardEvent) => { if (comments.onKey(e)) e.preventDefault(); else pan.handlers.onKeyDown(e); } };

  // Closing a compare returns focus to the control that opened it.
  const compareButton = useRef<HTMLButtonElement>(null);
  const comparing = useRef(false);
  useEffect(() => {
    if (comparing.current && !compare) compareButton.current?.focus();
    comparing.current = !!compare;
  }, [compare]);

  const setStatus = async (status: BoardStatus) => {
    if (!current) return;
    setBusy(true);
    try { await store.setBoard(current.id, { status }); setStatusFail(store.message.value); } finally { setBusy(false); }
  };
  // Findings: what the checks found for the selected board's current content, and what the person may do about it.
  const onKind = kinds?.find(k => k.enabled) ?? null;
  const offKind = onKind ? null : kinds?.find(k => !k.enabled) ?? null;
  // The Findings and System tabs show for a project a turned-on kind answers for (an older service does not say: then any).
  // New design is the person's: the service answers canvas.kind.start for a person only, and the screen offers it where the service has it.
  const startable = kinds?.find(k => k.startWorkflow) ?? null;
  const canStart = !!startable && (!app.features.ops.size || app.features.ops.has("canvas.kind.start"));
  // Recent folders for New design: those this person started a design in here, then the repositories pacer knows.
  const repos: RepoChoice[] = recentFolders((app.snapshot?.repos ?? []).map(r => ({ path: r.path, label: r.label, ...(r.unreachable ? { unreachable: true } : {}) })));
  const runId = state?.run?.runId ?? pending?.runId ?? null;
  const canBuild = !!onKind?.handoffTool && (!app.features.ops.size || app.features.ops.has("canvas.kind.build"));
  const design = !!kinds?.some(k => k.enabled && (state?.check_kinds ? state.check_kinds.includes(k.kind) : true));
  const noChecks = !!onKind && !design;
  const currentFindings = current ? findingsOf(findings, current) : [];
  const buildFor = (b: BoardState) => buildHeader(b);
  // A board with no file or too large to preview is never checked: its header says nothing, as the board draws it. With the kind off
  // the old findings of this session are not shown (a fresh load has none), so the header says Not checked.
  const findingFor = (b: BoardState) => b.problem ? null : design ? (isCheckingNote(b.status_note) ? CHECKING : headerCount(findingsOf(findings, b))) : noChecks ? null : offKind ? NOT_CHECKED : findings.length ? headerCount(findingsOf(findings, b)) : null;
  const override = async () => {
    if (!current) return;
    const blocking = countsOf(currentFindings).open;
    setBusy(true);
    try {
      const ok = await store.overrideReady(current.id);
      setStatusFail(ok ? null : store.message.value);
      // The override is the service's record for this content: read the findings again, now marked.
      if (ok) await store.readFindings();
      if (ok) setSaid(`Marked ready. ${blocking} blocking ${blocking === 1 ? "finding" : "findings"} overridden for this content.`);
    } finally { setBusy(false); }
  };
  const regenerate = async (plugin: string) => {
    await store.initSystem("extract", true, plugin);
    setSystemRev(n => n + 1);
    if (current) store.recheck(current.id);
  };
  // A status write that failed says why under the status control when the panel shows one, else at the top of the page.
  // On a phone the Build tab is a full-height sheet (board CanvasPhone); it has no status control, so a failed write shows at the top.
  const sheetOpen = narrow && !!design && tab === "build" && !!current;
  const [focusTab, setFocusTab] = useState<string | null>(null);
  useEffect(() => { if (!focusTab) return; const el = document.getElementById(`cv-panel-${focusTab}-tab`); if (el) { el.focus(); setFocusTab(null); } });
  const statusShown = !!current && !current.incoming && (tab === "boards" || (tab === "findings" && design) || (tab === "build" && design && !sheetOpen));
  useEffect(() => { setStatusFail(null); }, [current?.view, current?.id]);
  // Focus goes where the person was: a dialog's opener may be gone (hidden, or swapped for its opposite) when it closes.
  useEffect(() => {
    const target = focusNext === "turn-on" || focusNext === "turn-off" ? (narrow ? viewButton : focusNext === "turn-on" ? turnOn : turnOff.current && turnOff.current.offsetParent === null ? deskViewButton : turnOff) : focusNext === "banner" ? banner : focusNext === "new-design" ? newButton
      : focusNext === "read-only" ? readOnlyNotice : focusNext === "project" && state?.project.id === projectId ? pickerButton : null;
    if (target?.current) { target.current.focus(); setFocusNext(null); }
  });
  // The run just started has no project until its first step makes one: follow the project list, and go to the canvas when it appears.
  // Follow the run, not a folder name: the run's `system` step names the project it made (an id, or a folder in the run's repository).
  const went = useRef<string | null>(null);
  useEffect(() => {
    if (!pending) return;
    if (state?.run?.runId === pending.runId) { setPending(null); return; }
    let active = true;
    // Looks again on a run event only: the list is read here and used from the store, so a changed list never starts another look.
    const looked = Promise.all([store.list(), api.call<{ steps: { stepId: string; attempt: number; result?: unknown }[] }>("run.get", { id: pending.runId })]).then(([, got]) => got);
    looked.then(got => {
      const named = projectOfSteps(got?.steps ?? []);
      if (!active || !named || went.current === `${pending.runId}:${named}`) return;
      const repo = pending.repo.replace(/\/+$/, ""), folder = named.replace(/\/+$/, "");
      const found = /^cnv_/.test(named) ? { id: named, name: "the new project" } : store.projects.value.find(p => p.root.replace(/\/+$/, "") === (folder.startsWith("/") ? folder : `${repo}/${folder}`));
      if (!found) return;
      // Already on the run's project: the strip stays on the pending run until the project read names it.
      if (found.id === projectId) return;
      went.current = `${pending.runId}:${named}`;
      setSaid(`The run made its project, ${found.name}. Showing its canvas.`);
      go(hrefFor(routes.canvas(found.id), query));
    }, () => { /* the strip shows the run; the next change of the run looks again */ });
    return () => { active = false; };
  }, [pending, state?.run?.runId, projectId, app.invalidations.runs]);
  // The project's run is read again on each run event: a project read before its run was linked (or after it moved on) shows the strip all run.
  useEffect(() => {
    if (!projectId || !app.invalidations.runs) return;
    void store.refreshRun();
  }, [app.invalidations.runs, projectId]);
  const openNew = () => {
    const home = state?.project.repo ?? null;
    if (!draft.repo) setDraft({ ...draft, repo: repos.find(r => r.path === home)?.path ?? repos.find(r => !r.unreachable)?.path ?? "" });
    setCreating(true);
  };
  const closeNew = (result: NewDesignResult) => {
    setCreating(false);
    setFocusNext("new-design");
    if (result === "cancelled") return;
    rememberFolder(result.repo);
    // A start that turned Design on changed the kinds: read them again so the toolbar says Design is on.
    if (checkable) void store.readKinds();
    setPending({ runId: result.started.run_id, folder: result.folder, repo: result.repo });
    setDraft(blankDraft);
    // The service registered the run's project: the canvas opens on it at once, with a placeholder per variant.
    const made = result.started.project_id;
    if (made) {
      went.current = `${result.started.run_id}:${made}`;
      setSaid(`Design run started. Showing its project, ${result.folder}, while the agents draw.`);
      if (made !== projectId) go(hrefFor(routes.canvas(made), query));
      return;
    }
    setSaid(`Design run started. Its folder is ${result.folder}. The canvas opens when the first step has made the project.`);
  };
  const restore = async (r: NumberedRevision) => {
    if (!current) return;
    setBusy(true);
    try { if (await store.restore(current.id, r.hash)) setCompare(null); } finally { setBusy(false); }
  };
  // Opening a folder: a Claude Design export is not opened until the person chose read-only or an imported copy.
  const [folderDialog, setFolderDialog] = useState(false);
  const [exportChoice, setExportChoice] = useState<ExportChoiceData | null>(null);
  const openFolder = async (path: string) => {
    let id: string;
    try { id = await store.openFolder(path); }
    catch (e) { const choice = exportChoiceOf(e, path); if (!choice) throw e; setFolderDialog(false); setExportChoice(choice); return; }
    setFolderDialog(false);
    go(hrefFor(routes.canvas(id), query));
  };
  const chooseExport = async (mode: "read_only" | "import") => {
    if (!exportChoice) return;
    const id = await store.openFolder(exportChoice.path, mode);
    setExportChoice(null);
    setFocusNext(mode === "import" ? "project" : "read-only");
    setSaid(mode === "import" ? "Imported an editable copy. Showing it; the original folder is unchanged." : "Opened read-only. Agents cannot change it.");
    go(hrefFor(routes.canvas(id), query));
  };
  const choose = (id: string) => go(hrefFor(routes.canvas(id), query));
  // Picking the theme the app already has is not a choice to keep: the stage goes on following the app.
  const chooseTheme = (t: "light" | "dark") => {
    if (t === appTheme) { setChosenTheme(null); if (projectId) clearTheme(projectId); return; }
    setChosenTheme(t); if (projectId) saveTheme(projectId, t);
  };

  const pct = Math.round(pan.view.k * 100);
  // On a phone a row too wide for the stage pans sideways: the next board peeks in, the edges fade and a chip says where it is.
  const sideways = narrow && stageShown ? phoneSideways([...laidOut, ...drawingSlots, ...slots], { x: pan.view.x, y: pan.view.y, zoom: pan.view.k }, { w: stageSize.width, h: stageSize.height }) : null;
  // After a fit that left boards beyond the stage (the desktop floor is DESKTOP_FIT_MIN), fades and a chip say which way more of the canvas is. On a phone the sideways chip says it for rows, so only the vertical fades show.
  const beyond = stageShown ? boardsBeyond([...laidOut, ...drawingSlots, ...slots], pan.view, { w: stageSize.width, h: stageSize.height }, labelRoom) : null;
  const beyondWords = beyond ? [beyond.left && "left", beyond.right && "right", beyond.up && "above", beyond.down && "below"].filter(Boolean) as string[] : [];
  // Said when the person pans or changes the board in the middle, never while panning between the same two. When the chip
  // first appears, or after a Fit, nothing is said: the Fit message already speaks, and the chip shows where it is.
  const [boardNote, setBoardNote] = useState("");
  const lastBoard = useRef<{ key: string; fits: number; asked: number } | null>(null);
  useEffect(() => {
    if (!sideways) { lastBoard.current = null; setBoardNote(""); return; }
    const key = `${sideways.index}/${sideways.count}`, last = lastBoard.current;
    // A fit is two steps: asked for (the ref, in this commit), then shown (the state, the next): neither is a pan.
    const asked = pan.fitCount.current;
    lastBoard.current = { key, fits: pan.fits, asked };
    if (!last || last.fits !== pan.fits || last.asked !== asked) setBoardNote("");
    else if (last.key !== key) setBoardNote(`Board ${sideways.index} of ${sideways.count}`);
  }, [sideways?.index, sideways?.count, !!sideways, pan.fits]);
  // A design run's own copy is the design the person chose, not a change coming in (frame 05): it is not counted as incoming.
  const incoming = boards.filter(isIncomingChange).length;
  const incomingFromTasks = boards.every(b => !isIncomingChange(b) || b.view.startsWith("task:"));
  const brokenViews = (state?.views ?? []).filter(v => v.view !== "base" && v.indexError);
  const stageLabel = `Boards, ${pct}% zoom. Arrow keys pan, plus and minus zoom, 0 fits.`;
  const viewportChoice: Viewport | "" = current ? viewports[boardKeyOf(current)] ?? current.viewport ?? "" : "";

  const buildProps = state ? { projectId: state.project.id, compared, canBuild, workflow: "pacer-dev/feature", onBuild: buildBoard,
      started: buildRunOf(current, builds, state.builds),
      picked: pickedDiff, onPick: setPickedDiff,
      verifyCommand: current && onKind ? `pacer x ${onKind.plugin} verify --project ${state.project.id} --board ${current.id} --url http://127.0.0.1:<port>/` : "" } : undefined;
  const panel = state && <CanvasSidePanel comments={comments} boards={boards} sections={sections} selected={current} onSelect={select} tab={tab} onTab={setTab}
    revisions={revisions} revisionsError={revisionsError} onStatus={s => void setStatus(s)} busy={busy}
    onCompare={(older, newer) => setCompare({ older, newer })} onRestore={r => void restore(r)} compareRef={compareButton}
    design={design && !state.read_only} failed={failedBranches.map(f => ({ branch: f.branch, ...(agentOf(f.taskId) ? { agent: agentOf(f.taskId)! } : {}), ...(f.notChosen ? { notChosen: { title: f.notChosen.title } } : {}) }))} findings={currentFindings} findingsError={findingsError} checksNote={noChecks ? (state?.project.indexError ? "unreadable" : "kind") : undefined} status={{ human: true, message: statusShown ? statusFail : null, onOverride: () => void override(), ...(state.read_only ? { readOnly: true } : {}) }}
    onHighlight={comments.highlight} onRegenerate={regenerate} say={setSaid}
    build={state.read_only ? undefined : buildProps}
    system={{ projectId: state.project.id, rev: systemRev, read: store.readSystem, create: () => store.initSystem("create"), previewBase: state.preview_base, origin }} />;

  // On a phone (board CanvasPhone) the toolbar is one row: the project, New design and a View menu that holds the rest.
  const stageTools = !!state && !compare && stageShown;
  const kindItem = state && !state.read_only && offKind && enable !== "cancelled" ? { title: offKind.title, on: false, onClick: () => setEnable("open") }
    : state && onKind && !state.read_only ? { title: onKind.title, on: true, onClick: () => setDisabling(true) } : null;
  const phoneToolbar = <div className="cv-toolbar cv-toolbar--phone" role="group" aria-label="Canvas tools">
    <ProjectPicker triggerRef={pickerButton} projects={projects} error={listError} current={state ? { id: state.project.id, name: state.project.name } : null} onChoose={choose} onOpenFolder={openFolder} />
    {canStart && !!projectId && <Button ref={newButton} variant="primary" size="sm" className="cv-new-design" onClick={openNew} title="New design (a person starts it)">
      <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14M5 12h14" /></svg>New design</Button>}
    {state && <ViewMenu triggerRef={viewButton} kind={kindItem}
      zoom={stageTools ? { pct, canOut: pan.view.k > FIT_ZOOM_MIN, canIn: pan.view.k < ZOOM_MAX, onOut: () => pan.act({ type: "zoom", factor: 1 / ZOOM_STEP }), onIn: () => pan.act({ type: "zoom", factor: ZOOM_STEP }), onFit: () => pan.act({ type: "fit" }) } : null}
      comment={stageTools && comments.enabled ? { on: comments.on, onChange: on => comments.setMode(on) } : null}
      theme={stageTools ? { value: theme, onChange: chooseTheme } : null}
      viewport={stageTools && current ? { label: `Viewport of ${current.title || current.id}`, value: viewportChoice, onChange: v => setViewports(all => ({ ...all, [boardKeyOf(current)]: v as Viewport })),
        options: (["desktop", "tablet", "phone"] as const).map(v => ({ value: v, label: v === "desktop" ? "Desktop" : v === "tablet" ? "Tablet" : "Phone" })) } : null}
      show={current && builtShots && !compare ? { value: showBuilt ? "compare" : "boards", onChange: v => setShowBuilt(v === "compare") } : null} />}
  </div>;
  const captionText = `· base checkout${incoming ? `, ${incoming} incoming${incomingFromTasks ? ` from ${incoming === 1 ? "a task" : "tasks"}` : ""}` : ""}`;
  // The toolbar's width steps count what it holds: the built screen's Show control, or a selected board's viewport buttons.
  const toolbarClass = state && current && builtShots && !compare ? "cv-toolbar cv-toolbar--built" : stageTools && current ? "cv-toolbar cv-toolbar--board" : "cv-toolbar";
  const desktopToolbar = <div className={toolbarClass} role="group" aria-label="Canvas tools">
    <ProjectPicker triggerRef={pickerButton} projects={projects} error={listError} current={state ? { id: state.project.id, name: state.project.name } : null} onChoose={choose} onOpenFolder={openFolder} />
    {state && <code className="cv-mono cv-muted cv-toolbar__where" title={state.project.relPath ?? state.project.root}>{state.project.relPath ?? state.project.root}</code>}
    {state && <><span className="cv-sep" aria-hidden="true" />
      <span className="cv-toolbar__view"><span className="cv-label">View</span><code className="cv-mono cv-strong" title={state.branch ?? "base"}>{state.branch ?? "base"}</code>
        {baseView?.state === "missing" ? <Pill tone="bad">Missing</Pill> : <span className="cv-cap cv-toolbar__caption" title={captionText}>{captionText}</span>}</span></>}
    {state && !state.read_only && offKind && enable !== "cancelled" && <Button ref={turnOn} size="sm" onClick={() => setEnable("open")}>Turn on {offKind.title}</Button>}
    {state && onKind && !state.read_only && <span className="cv-toolbar__wide"><Button ref={turnOff} size="sm" variant="quiet" onClick={() => setDisabling(true)}>Turn off {onKind.title}</Button></span>}
    <span className="cv-grow" />
    {state && !compare && stageShown && <>
      <div className="cv-toolbar__group" role="group" aria-label="Zoom">
        <IconButton size="sm" variant="quiet" aria-label="Zoom out (−)" title="Zoom out (−)" disabled={pan.view.k <= FIT_ZOOM_MIN} onClick={() => pan.act({ type: "zoom", factor: 1 / ZOOM_STEP })}><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12h14" /></svg></IconButton>
        <span className="cv-zoom" aria-hidden="true">{pct}%</span>
        <IconButton size="sm" variant="quiet" aria-label="Zoom in (+)" title="Zoom in (+)" disabled={pan.view.k >= ZOOM_MAX} onClick={() => pan.act({ type: "zoom", factor: ZOOM_STEP })}><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14M5 12h14" /></svg></IconButton>
        <Button size="sm" variant="quiet" aria-label="Fit all boards (0)" title="Fit all boards (0)" onClick={() => pan.act({ type: "fit" })}>Fit</Button>
      </div>
      <span className="cv-sep" aria-hidden="true" />
      <span className="cv-toolbar__wide">
      {comments.enabled && <><FilterChip selected={comments.on} aria-label="Comment mode" title="Comment mode (C)" onClick={() => comments.setMode(!comments.on)} onKeyDown={e => { if (e.key === "Escape" && comments.on) comments.setMode(false); }}>
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M21 12a8 8 0 0 1-8 8H4l2-3.500A8 8 0 1 1 21 12z" /></svg>Comment<span className="cv-chip-state" aria-hidden="true">{comments.on ? "On" : "Off"}</span></FilterChip>
        <span className="cv-sep" aria-hidden="true" /></>}
      <SegmentedControl label="Canvas theme" value={theme} onChange={v => chooseTheme(v as "light" | "dark")}
        options={[{ value: "light", label: "Light", buttonProps: { title: "Light canvas background" } }, { value: "dark", label: "Dark", buttonProps: { title: "Dark canvas background" } }]} />
      {current && <span className="cv-label cv-toolbar__label" aria-hidden="true">Viewport</span>}
      {current && <SegmentedControl label={`Viewport of ${current.title || current.id}`} value={viewportChoice}
        onChange={v => setViewports(all => ({ ...all, [boardKeyOf(current)]: v as Viewport }))}
        options={(["desktop", "tablet", "phone"] as const).map(v => ({ value: v,
          label: <><svg viewBox="0 0 24 24" aria-hidden="true"><path d={VIEWPORT_ICONS[v]} /></svg><span className="cv-viewport__word">{v === "desktop" ? "Desktop" : v === "tablet" ? "Tablet" : "Phone"}</span></>,
          buttonProps: { title: `${v === "desktop" ? "Desktop" : v === "tablet" ? "Tablet" : "Phone"} · ${VIEWPORT_WIDTHS[v]} wide` } }))} />}
      </span>
      {/* On a narrow toolbar these move into the View menu, as on a phone, so New design stays in view. */}
      <span className="cv-toolbar__narrow"><ViewMenu triggerRef={deskViewButton} onHidden={() => { (turnOff.current ?? turnOn.current)?.focus(); }} kind={kindItem && onKind ? kindItem : null} zoom={null} show={null}
        comment={comments.enabled ? { on: comments.on, onChange: on => comments.setMode(on) } : null}
        theme={{ value: theme, onChange: chooseTheme }}
        viewport={current ? { label: `Viewport of ${current.title || current.id}`, value: viewportChoice, onChange: v => setViewports(all => ({ ...all, [boardKeyOf(current)]: v as Viewport })),
          options: (["desktop", "tablet", "phone"] as const).map(v => ({ value: v, label: v === "desktop" ? "Desktop" : v === "tablet" ? "Tablet" : "Phone" })) } : null} /></span>
    </>}
    {state && current && builtShots && !compare && <span className="cv-toolbar__built" role="group" aria-label="Built screen">
      <span className="cv-toolbar__pair"><span className="cv-label" id="cv-show-label">Show</span>
      <SegmentedControl checked label="Show" value={showBuilt ? "compare" : "boards"} onChange={v => setShowBuilt(v === "compare")}
        options={[{ value: "boards", label: "Boards" }, { value: "compare", label: "Compare", buttonProps: { title: "The built screen beside its board" } }]} /></span>
      {showBuilt && <span className="cv-toolbar__pair"><span className="cv-label">Compare as</span>
        <SegmentedControl checked label="Compare as" value={builtAs} onChange={v => setBuiltAs(v as "side" | "slider")} options={[{ value: "side", label: "Side by side" }, { value: "slider", label: "Slider" }]} /></span>}
    </span>}
    {canStart && !!projectId && <><span className="cv-sep" aria-hidden="true" /><Button ref={newButton} variant="primary" size="sm" className="cv-new-design" onClick={openNew} title="New design (a person starts it)">
      <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14M5 12h14" /></svg>New design</Button></>}
  </div>;
  const toolbar = narrow ? phoneToolbar : desktopToolbar;

  let body;
  if (!supported) body = <div className="cv-stage cv-stage--center"><Alert tone="warning" title="Canvas needs a newer pacer service">Update pacer, then reopen this screen.</Alert></div>;
  else if (!projectId) body = <EmptyCanvas projects={projects} listError={listError} onChoose={choose} onNew={canStart ? openNew : undefined} onOpenFolder={() => setFolderDialog(true)} newRef={newButton} />;
  else if (loadError && !state) body = <div className="cv-stage cv-stage--center"><Alert tone="error" title="The canvas project could not be opened">{loadError}</Alert></div>;
  else if (!state) body = <div className="cv-stage cv-stage--center"><p className="cv-cap">{loaded ? "" : "Loading the canvas…"}</p></div>;
  else if (baseView?.state === "missing") body = <div className="cv-stage cv-stage--center">
    <section className="cv-card" aria-labelledby="cv-missing-title">
      <h2 id="cv-missing-title" className="cv-card__title">This view's folder is missing</h2>
      <p className="cv-card__text"><code className="cv-mono">{state.project.relPath ?? state.project.root}</code> is no longer where it was{state.project.repo ? " in the main checkout" : ""}. It was moved, deleted or is on another branch. Revisions are kept.</p>
      <OpenFolderForm onOpen={openFolder} />
      <div><Button size="sm" onClick={() => setTab("revisions")}>Show revisions</Button></div>
      <span className="cv-cap">Reopening the folder recovers the view. A missing task worktree marks only that task's incoming boards.</span>
    </section>
  </div>;
  else if (compare && current) body = <RevisionCompare board={current} previewBase={state.preview_base} origin={origin} older={compare.older} newer={compare.newer}
    currentN={revisions?.length ?? compare.newer.n} onRestore={r => void restore(r)} onClose={() => setCompare(null)} busy={busy} />;
  else if (showBuilt && builtShots && current) body = <BuiltCompare key={`${boardKeyOf(current)}:${builtId}:${boardId}`} board={current} compared={builtShots} mode={builtAs} pictures={pictures} picked={current.handoff?.stale ? null : pickedRow} />;
  else if (!boards.length && !drawingSlots.length) body = <div className="cv-stage cv-stage--center"><section className="cv-card" aria-labelledby="cv-noboards-title">
    {state?.project.indexError
      ? <><h2 id="cv-noboards-title" className="cv-card__title">Boards can't be shown yet</h2>
        <p className="cv-card__text"><code className="cv-mono">canvas.json</code> can't be read, so no boards are listed. Fix the file and they appear here.</p></>
      : <><h2 id="cv-noboards-title" className="cv-card__title">No boards yet</h2>
        <p className="cv-card__text">Boards appear here as soon as an agent adds them to <code className="cv-mono">canvas.json</code>.</p></>}
  </section></div>;
  else body = <CanvasStage boards={laidOut} failed={slots} drawing={drawingSlots} previewBase={state.preview_base} origin={origin} view={pan.view} viewport={stageSize} stageRef={stageRef} handlers={handlers}
    dragging={pan.dragging} selected={selected} onSelect={select} sections={sections} label={stageLabel} theme={theme} reload={reload} comments={comments} findingFor={findingFor} buildFor={buildFor}>
    {sideways && <>
      {sideways.before && <div className="cv-fade cv-fade--left" aria-hidden="true" />}
      {sideways.after && <div className="cv-fade cv-fade--right" aria-hidden="true" />}
      <span className="cv-thumb" aria-hidden="true"><span style={{ transform: `translateX(${sideways.thumb.left * 100}%) scaleX(${sideways.thumb.width})` }} /></span>
      <span className="cv-sideways"><Pill tone="neutral">Board {sideways.index} of {sideways.count} · scroll sideways</Pill></span>
    </>}
    {beyond && <>
      {beyond.up && <div className="cv-fade cv-fade--top" aria-hidden="true" />}
      {beyond.down && <div className="cv-fade cv-fade--bottom" aria-hidden="true" />}
      {!narrow && beyond.left && <div className="cv-fade cv-fade--left" aria-hidden="true" />}
      {!narrow && beyond.right && <div className="cv-fade cv-fade--right" aria-hidden="true" />}
      {!narrow && beyondWords.length > 0 && <span className="cv-more"><Pill tone="neutral">More boards {beyondWords.join(" and ")} · drag, scroll or use the arrow keys</Pill></span>}
    </>}
    {comments.on && <p className="cv-mode"><strong>Comment mode</strong><span>{narrow ? "Tap an element." : <>Click an element, or press <Kbd size="sm">Enter</Kbd> on a focused board. <Kbd size="sm">Esc</Kbd> leaves.</>}</span></p>}
    {comments.composing && !narrow && <Composer comments={comments} stage={stageSize} narrow={false} />}
  </CanvasStage>;

  return <div className="cv">
    <h1 className="sr-only">{name ? `Canvas · ${name}` : "Canvas"}</h1>
    {toolbar}
    {runId && <RunStrip key={runId} runId={runId} query={query} name={state?.project.name} onModel={setRunModel} hidden={!!startModel} />}
    {/* Under the toolbar, where the run strip goes: the bottom corner belongs to Ask pacer. */}
    {state && runId && <StartStatusLine key={runId} runId={runId} executorOf={executorOf} hasBoard={hasBoard} boardsByBranch={state.run?.runId === runId ? state.run.boardsByBranch : undefined}
      onModel={setStartModel} stop={stopRun} waitOf={waitOf} api={api} repo={state.project.repo} />}
    {state?.project.indexError && <div className="cv-banner" role="status" data-index-error="">
      <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 3l9 16H3zM12 10v4M12 17h.01" /></svg>
      <span className="cv-banner__text"><span><strong>canvas.json could not be read:</strong> <code className="cv-mono">{state.project.indexError}</code>.{boards.length ? " Showing the last good version." : ""}</span>
        <span className="cv-cap">The canvas updates on its own once the file is valid again. Board files still update live.</span></span>
    </div>}
    {brokenViews.map(v => <div key={v.view} className="cv-banner" role="status" data-view-index-error={v.view}>
      <span className="cv-banner__text"><span><strong>canvas.json in {v.taskId ? `task ${v.taskId}` : v.view.replace(/^checkout:/, "checkout ")} could not be read:</strong> <code className="cv-mono">{v.indexError}</code>.</span>
        <span className="cv-cap">Its incoming boards show that view's last good version.</span></span>
    </div>)}
    {state?.read_only && <div ref={readOnlyNotice} tabIndex={-1} className="cv-notice cv-notice--info cv-notice--bar" role="status" data-read-only-project=""><Glyph d={SEVERITY_WORDS.info.glyph} />
      <span className="cv-notice__text"><strong>Read-only · exported from Claude Design</strong><span>Look at the boards and leave comments. pacer never writes to this folder, and agents' design tools can only read it.</span>
        <span><Button size="sm" onClick={() => setExportChoice({ path: state.project.root, ...(state.export?.title ? { title: state.export.title } : {}) })}>Import a copy…</Button></span></span></div>}
    {offKind && enable === "cancelled" && <div className="cv-notice cv-notice--info cv-notice--bar" role="status"><Glyph d={SEVERITY_WORDS.info.glyph} />
      <span className="cv-notice__text"><strong>{offKind.title} stays off</strong><span>Nothing was changed: the plugin is not enabled, planner sessions have no new tools, and no skill was installed.</span>
        <span><Button ref={banner} size="sm" onClick={() => setEnable("open")}>Turn on {offKind.title}</Button></span></span></div>}
    {kindsError && <Alert tone="warning" title={`${kinds?.[0]?.title ?? "The check kind"} could not be read`} compact>{kindsError} <Button size="sm" onClick={() => void store.readKinds()}>Retry</Button></Alert>}
    {message && !(statusShown && message === statusFail) && <Alert tone="warning" title="Not saved" compact>{message}</Alert>}
    <p className="sr-only" role="status" aria-live="polite">{said}</p>
    <p className="sr-only" role="status" aria-live="polite">{pan.announce}</p>
    <p className="sr-only" role="status" aria-live="polite">{boardNote}</p>
    <p className="sr-only" role="status" aria-live="polite">{comments.announce}</p>
    {/* The sheet is outside the canvas, whose keys would otherwise take what is typed. */}
    {comments.composing && narrow && <Composer comments={comments} stage={stageSize} narrow />}
    {sheetOpen && current && buildProps ? <section className="cv-sheet" aria-label={`Build · ${current.title || current.id}`} onKeyDown={e => { if (e.key === "Escape" && !e.defaultPrevented) { e.stopPropagation(); setTab("boards"); setFocusTab("build"); } }}>
      <div className="cv-sheet__head"><h2>Build · {current.title || current.id}</h2>
        <IconButton variant="quiet" aria-label="Close Build" onClick={() => { setTab("boards"); setFocusTab("build"); }}><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M6 6l12 12M18 6L6 18" /></svg></IconButton></div>
      <VerifyPanel {...buildProps} sheet board={current} boardKey={boardKeyOf(current)} busy={busy} human blocking={countsOf(currentFindings).open} unverified={isUnverified(currentFindings)} message={statusShown ? statusFail : null}
        onStatus={s => void setStatus(s)} onOverride={() => void override()} onHighlight={comments.highlight} say={setSaid} />
    </section> : <div className="cv-body">
      {body}
      {panel && (side ? <FrameSlot name="right">{panel}</FrameSlot> : <div className="cv-inline-panel">{panel}</div>)}
    </div>}
    {creating && startable && <NewDesign kind={startable} folders={repos} draft={draft} onDraft={setDraft} start={store.startKind} onClose={closeNew} narrow={narrow}
      {...(app.features.ops.has("dispatch.enforcement") ? { readiness: (repo: string) => readReadiness(api, repo), api } : {})} />}
    {folderDialog && <OpenDesignFolder narrow={narrow} onOpen={openFolder} onClose={() => setFolderDialog(false)} />}
    {exportChoice && <ExportChoice choice={exportChoice} narrow={narrow} choose={chooseExport} onClose={() => setExportChoice(null)} />}
    {enable === "open" && offKind && <EnableDesign kind={offKind} narrow={narrow} preview={store.previewKind} enable={store.enableKind}
      onClose={result => {
        setEnable(result === "cancelled" ? "cancelled" : "closed");
        // Turning Design on from the New design dialog goes back to that dialog, brief kept.
        if (reopenNew) { setReopenNew(false); if (result === "done") { setSaid(`${offKind.title} is on.`); setCreating(true); return; } setFocusNext("new-design"); return; }
        setFocusNext(result === "cancelled" ? "banner" : result === "done" ? "turn-off" : "turn-on"); if (result === "done") setSaid(`${offKind.title} is on.`);
      }} />}
    {disabling && onKind && <DisableDesign kind={onKind} narrow={narrow} disable={store.disableKind}
      onClose={result => { setDisabling(false); setFocusNext(result === "done" ? "turn-on" : "turn-off"); if (result === "done") setSaid(`${onKind.title} is off.`); }} />}
  </div>;
}
