// Checks on boards: asks the check plugins of the project's kind about a board's current content and keeps what they find
// (findings.ts). Runs in the service's main thread, which holds the plugin host and the connected pages; the background
// worker's watcher only says that a project changed (check-schedule.ts decides what to check).
//
// Each plugin is asked on its own. A plugin that is slow, throws, floods or answers badly costs only its own findings: it
// leaves one `info` finding that names it, and the others' findings are kept. A check never blocks the canvas.
// A board is checked one run at a time and at most one more waits behind it, so a board that changes all the time is
// not checked over and over; the result of a run is dropped when the content changed while it ran.
import { existsSync, realpathSync, statSync } from "node:fs";
import { join } from "node:path";
import { CoreError, raisedByPacer } from "../core/errors";
import type { EntityData } from "../link/envelope";
import { publish } from "../link/publish";
import { CallAdmission } from "../plugins/admission";
import type { CallResources } from "../plugins/authority";
import { pluginRegistry } from "../plugins";
import {
  CANVAS_CHECK_DEADLINE_MS, CANVAS_FINDINGS_MAX, canvasCheckParams, canvasCheckResult, type CanvasCheckParams, type CanvasFindingWire,
} from "../plugins/canvas-check-protocol";
import type { PluginManifest } from "../plugins/protocol";
import { linkedSourceRequest } from "../plugins/canvas-grant";
import { withTrees } from "../plugins/tree-grant";
import type { Ctx } from "../types";
import { readIndexFile, resolveInProject } from "./files";
import { privateFolder } from "./private-copy";
import {
  checkRecord, CORE_FINDING_SOURCE, rememberedKinds, rememberKind, setChecksApply, FINDING_MESSAGE_MAX, FINDING_RULE_MAX, FINDING_SELECTOR_MAX, forgetFindings, isOverridden, plainText, recordCheck,
  replaceFindings, storedFindings, withIds, type Finding, type FindingDraft, type FindingSeverity,
  groupFindings,
} from "./findings";
import { reportKey, requestReport } from "./report";
import { VIEWPORT_WIDTHS } from "./report-schema";
import { boardKey, projectState, type BoardState } from "./scan";
import { getProject, listViews, runsOfProject, viewIndex, type ProjectRow } from "./store";
import { readTask } from "../tasks/store";
import { BASE_VIEW, runOfView } from "./views";
import { stepByTaskLineage, workflowSchemaPresent } from "../workflow/store";
import { pokeCanvas } from "./watch";

export type { Finding, FindingSeverity } from "./findings";

/** How long a layout report may take when a check asks for it (the report's own limit is 15 s). */
export const CHECK_REPORT_TIMEOUT_MS = 10_000;
/** Said when no page rendered the board, and when the report that came back is cut short (spec: "Not verified: no renderer"). */
export const UNVERIFIED_NO_RENDERER = "Not verified: no renderer";
export const UNVERIFIED_TRUNCATED = "Not verified: report truncated";
export const UNVERIFIED_RULE = "render.unverified";
/** The finding of a board that was checked while no page could render it. */
export const isNoRenderer = (f: Pick<Finding, "rule" | "message">): boolean => f.rule === UNVERIFIED_RULE && f.message === UNVERIFIED_NO_RENDERER;

/** The boards (`[view, board]` as JSON) whose stored findings say no page rendered them. */
export function unrenderedBoards(ctx: Ctx, projectId: string): Set<string> {
  return new Set(storedFindings(ctx, projectId).filter(isNoRenderer).map(f => JSON.stringify([f.view, f.board])));
}

/** Plugin calls of checks wait for each other here, apart from the pool every other plugin call shares. */
const admission = new CallAdmission(4, 32, "canvas check");

export interface Checker {
  id: string; version: string; kind: string; manifest: PluginManifest;
  /** Why it cannot be asked now (`failing`, `needs_grant`); null when it can. */
  unable: string | null;
}
/** `data.reason` of the `conflict` that refuses ready or approved while blocking findings stand; a stale revision has no such reason. */
export const FINDINGS_BLOCK = "findings_block";
export const UNAVAILABLE_RULE = "check.unavailable";

/**
 * The enabled plugins that check a project that has named these kinds: the plugins that declare one of them (ruling
 * P3-R17). A project that has named no kind is checked by no plugin.
 */
export function checkersFor(ctx: Ctx, kinds: readonly string[]): Checker[] {
  return pluginRegistry(ctx).canvasCheckers(ctx)
    .filter(({ manifest: m }) => m.id !== CORE_FINDING_SOURCE && kinds.includes(m.contributes.canvasCheck!.kind.id))
    .map(({ manifest: m, unable }) => ({ id: m.id, version: m.version, kind: m.contributes.canvasCheck!.kind.id, manifest: m, unable }));
}
/** What decides which findings a board gets besides its content: which plugins check it, in which version. */
export const checkSignature = (checkers: readonly Checker[]): string => JSON.stringify(checkers.map(c => [c.id, c.version, c.kind, c.unable]));

/** The kind a project names in its own (base) index; undefined when it names none or the index cannot be read. */
export function projectKind(ctx: Ctx, project: Pick<ProjectRow, "id" | "root">): string | undefined {
  try {
    const read = readIndexFile(project.root);
    return (read.ok ? read.index : viewIndex(ctx, project.id, BASE_VIEW))?.kind;
  } catch { return undefined; }
}

/**
 * Every kind the project has had that a check plugin declares: what the service remembered (findings.ts) and the one named now. The file's kind is
 * the agent's word, so the checks it once led to keep applying after it is changed or removed.
 */
export function projectKinds(ctx: Ctx, project: Pick<ProjectRow, "id" | "root">): string[] {
  // Only a kind that a check plugin declares is kept (the file is agent-written text). Naming none is not kept: a project
  // that names a kind later is checked for that kind alone.
  // A design run's view counts too (its own copy, or one of its steps' worktrees): such a project has a canvas.json only there until it is
  // built. Any other task's view is an agent's word about a project it was not started for, and is never remembered.
  const runs = new Set(runsOfProject(ctx, project.id));
  const ofDesignRun = (v: { view: string; taskId: string | null }) => runOfView(v.view) !== null
    || (!!v.taskId && workflowSchemaPresent(ctx) && runs.has(stepByTaskLineage(ctx, v.taskId)?.runId ?? ""));
  const named = [projectKind(ctx, project), ...listViews(ctx, project.id).filter(v => v.view !== BASE_VIEW && v.state === "ok" && ofDesignRun(v)).map(v => viewIndex(ctx, project.id, v.view)?.kind)];
  const served = new Set(pluginRegistry(ctx).canvasCheckers(ctx).map(c => c.manifest.contributes.canvasCheck!.kind.id));
  for (const kind of new Set(named)) if (kind && served.has(kind)) rememberKind(ctx, project.id, kind);
  return rememberedKinds(ctx, project.id);
}

export function projectCheckers(ctx: Ctx, projectId: string): Checker[] {
  const project = getProject(ctx, projectId);
  if (!project?.token) return [];
  // Nothing to look up when no check plugin is enabled.
  if (!pluginRegistry(ctx).canvasCheckers(ctx).length) return [];
  return checkersFor(ctx, projectKinds(ctx, project));
}

/** The viewport a board is checked at: its declared preset's width, else its own size. */
export function checkViewport(board: Pick<BoardState, "viewport" | "w" | "h">): { w: number; h: number } {
  const size = (n: number, max: number) => Math.min(max, Math.max(1, Math.round(n)));
  return { w: size(board.viewport ? VIEWPORT_WIDTHS[board.viewport] : board.w, 4096), h: size(board.h, 8192) };
}

/** A checker that cannot answer holds the board: ready needs a person (reset or disable the plugin, or override). */
const unavailable = (ctx: Ctx, c: Checker): FindingDraft => ({
  plugin: CORE_FINDING_SOURCE, rule: UNAVAILABLE_RULE, severity: "block",
  // With the native plugin host only an enable through the service clears the owner's failing mark; a CLI enable cannot.
  message: plainText(`Check plugin ${c.id} is ${c.unable === "needs_grant" ? "waiting for a grant" : "failing"} and cannot check this board. A person can reset it (${pluginRegistry(ctx).offByDefault(c.id) ? `pacer canvas disable ${c.kind}, then pacer canvas enable ${c.kind}` : ctx.env.PACER_HOST_SOCKET ? `turn ${c.id} off and on in the pacer app` : `pacer plugin enable ${c.id}`}), disable it, or override the findings.`, FINDING_MESSAGE_MAX, "A check plugin cannot check this board."),
});

/** The owner of a plugin's process refuses starts while it holds the plugin as failing: a refusal of the service's own, not a failed check. */
const ownerHoldsFailing = (error: unknown): boolean =>
  raisedByPacer(error) && error.code === "plugin_unavailable" && /^plugin \S+ is failing: /.test(error.message);

/** Raised by `askChecker` when the plugin cannot answer at all, so the caller holds the board as for a plugin known to be failing. */
class CannotAnswer extends Error {}

/** What a checker that cannot answer found for this very content before: kept, not wiped. */
const kept = (ctx: Ctx, projectId: string, view: string, board: string, hash: string, plugin: string): FindingDraft[] =>
  storedFindings(ctx, projectId, { view, board }).filter(f => f.plugin === plugin && f.hash === hash)
    .map(({ plugin: p, rule, severity, message, selector, viewport, theme }) => ({ plugin: p, rule, severity, message, ...(selector ? { selector } : {}), ...(viewport ? { viewport } : {}), ...(theme ? { theme } : {}) }));

const entity = (data: EntityData) => ({ type: "entity" as const, data });
const eventId = (projectId: string, view: string, board: string) => `${projectId}/${view}/${board}`;
const eventFor = (projectId: string, view: string, board: string, hash: string | null, findings: readonly Finding[]) =>
  entity({ kind: "canvas_finding", id: eventId(projectId, view, board), value: { projectId, view, board, hash, findings } });

/** Findings of the boards as they are now. A board that changed since its findings were made has none until it is checked again. */
export function listFindings(ctx: Ctx, projectId: string, filter: { board?: string; view?: string; severity?: FindingSeverity } = {}): Finding[] {
  const state = projectState(ctx, projectId);
  const current = new Map(state.boards.map(b => [boardKey(b), b.hash]));
  // Findings are stored de-duplicated (`withIds`), so none is repeated here.
  return storedFindings(ctx, projectId, filter).filter(f =>
    current.get(`${f.view}/${f.board}`) === f.hash && (filter.severity === undefined || f.severity === filter.severity));
}

/** The blocking findings the person overrode for the content their board has now are marked `overridden`. */
export function markOverridden(ctx: Ctx, projectId: string, findings: readonly Finding[]): Finding[] {
  const overridden = new Map<string, boolean>();
  const isOver = (view: string, board: string): boolean => {
    const k = `${view}/${board}`;
    if (!overridden.has(k)) {
      let key: string | null = null;
      try { key = reportKey(ctx, projectId, board, view).key; } catch { /* the board went away */ }
      overridden.set(k, key !== null && isOverridden(ctx, projectId, view, board, key));
    }
    return overridden.get(k)!;
  };
  return findings.map(f => f.severity === "block" && isOver(f.view, f.board) ? { ...f, overridden: true as const } : f);
}

/** The blocking findings open for a board's current content. */
export function blocking(ctx: Ctx, projectId: string, board: string, view: string = BASE_VIEW): Finding[] {
  return listFindings(ctx, projectId, { board, view, severity: "block" });
}

/** Tells subscribers that boards' findings changed (or went away), and has the board states rescanned: their shown status follows the findings. */
async function announce(ctx: Ctx, projectId: string, changes: { view: string; board: string; hash: string | null; findings: readonly Finding[] | null }[]): Promise<void> {
  if (!changes.length) return;
  await publish(ctx, changes.map(c => c.findings === null
    ? entity({ kind: "canvas_finding", id: eventId(projectId, c.view, c.board), removed: true })
    : eventFor(projectId, c.view, c.board, c.hash, markOverridden(ctx, projectId, c.findings))));
  await pokeCanvas(ctx, projectId);
}

/** Tells subscribers a board's findings again, with the person's override marked on them (it changes what the board shows, not what was found). */
export async function announceBoardFindings(ctx: Ctx, projectId: string, view: string, board: string): Promise<void> {
  const found = listFindings(ctx, projectId, { view, board });
  const hash = found[0]?.hash ?? null;
  if (hash !== null) await announce(ctx, projectId, [{ view, board, hash, findings: found }]);
}

/** Drops the findings of a board (in one view, or in every view) or of a whole project, with their records and overrides, and says so. */
export async function dropFindings(ctx: Ctx, projectId: string, board?: string, view?: string, o: { keepOverrides?: boolean } = {}): Promise<void> {
  const had = forgetFindings(ctx, projectId, board, view, o);
  await announce(ctx, projectId, had.map(h => ({ ...h, hash: null, findings: null })));
}

interface Ref { path: string; viewport: "phone" | "tablet" | "desktop"; theme: "light" | "dark" }

/** The layout reports of a board at its viewport in both themes, and what could not be verified. Never throws. */
async function layoutReports(ctx: Ctx, projectId: string, board: BoardState, view: string): Promise<{ refs: Ref[]; unverified: FindingDraft[] }> {
  const viewport = checkViewport(board), label = board.viewport ?? "desktop";
  const got = await Promise.all((["light", "dark"] as const).map(async theme => {
    try { return { theme, ...await requestReport(ctx, projectId, board.id, { view, viewport, theme }, { timeoutMs: CHECK_REPORT_TIMEOUT_MS }) }; }
    catch { return { theme, path: null, report: null }; }
  }));
  const refs: Ref[] = got.flatMap(g => g.path === null ? [] : [{ path: g.path, viewport: label, theme: g.theme }]);
  const unverified = (message: string, theme?: "light" | "dark"): FindingDraft =>
    ({ plugin: CORE_FINDING_SOURCE, rule: UNVERIFIED_RULE, severity: "block", message, viewport: label, ...(theme ? { theme } : {}) });
  const drafts: FindingDraft[] = [];
  // A report that is absent (no page, too slow, unusable) and one that was cut short each stop `ready`: elements that are not in it were not checked.
  if (got.some(g => g.report === null)) drafts.push(unverified(UNVERIFIED_NO_RENDERER));
  const cut = got.find(g => g.report?.truncated);
  if (cut) drafts.push(unverified(UNVERIFIED_TRUNCATED, cut.theme));
  return { refs, unverified: drafts };
}

/** The files the plugin is handed for one call, and what ends them. */
interface Granted { resources: CallResources; assetsPath: string | null; reports: CanvasCheckParams["reports"]; dispose: () => void }

/**
 * What the plugin may read for this call. A plugin that declares `canvas.projects` (and `fs.tree`) gets read-only trees and
 * nothing else: `project` (the board's project folder), `source` (the design system source its index links, inside its
 * repository) and `reports` (this board's layout reports, copied into a private folder that goes with the call, because
 * reports live in pacer's own data, which is never granted). A plugin without it gets what it always got: the board file and
 * the reports as exact reads (`fs.read`) and the shared assets as one tree (`fs.tree`).
 */
export function callResources(ctx: Ctx, manifest: PluginManifest, params: CanvasCheckParams, repo: string | null): Granted {
  const declares = (name: string) => manifest.capabilities.some(c => c.name === name);
  const none = { dispose: (): void => {} };
  if (declares("canvas.projects") && declares("fs.tree")) {
    const base: CallResources = { reads: [], commands: [], stores: [] };
    let resources = withTrees(ctx, [{ name: "project", root: params.projectPath, mode: "read" }], base) ?? base;
    const source = linkedSourceRequest({ root: params.projectPath, repo });
    // A source that may not be granted is left out; the project still is. It goes through the tree's own path checks.
    if (source !== null) try { resources = withTrees(ctx, [{ name: "source", ...source, mode: "read" }], resources) ?? resources; } catch { /* not shown */ }
    let reports = params.reports, dispose = none.dispose;
    if (params.reports.length) {
      const made = privateFolder("pacer-check-", params.reports.map((r, i) => ({ name: `${i}-${r.theme}.json`, from: r.path })));
      dispose = made.dispose;
      try {
        reports = params.reports.map((r, i) => ({ ...r, path: join(made.dir, `${i}-${r.theme}.json`) }));
        resources = withTrees(ctx, [{ name: "reports", root: made.dir, mode: "read" }], resources) ?? resources;
      } catch (error) { made.dispose(); throw error; }
    }
    return { resources, assetsPath: null, reports, dispose };
  }
  const reads = declares("fs.read") ? [params.boardPath, ...params.reports.map(r => r.path)].map(path => ({ path, kind: "file" as const })) : [];
  const base: CallResources = { reads, commands: [], stores: [] };
  if (!declares("fs.tree") || params.assetsPath === null) return { resources: base, assetsPath: declares("fs.tree") ? null : params.assetsPath, reports: params.reports, ...none };
  try {
    return { resources: withTrees(ctx, [{ name: "assets", root: params.assetsPath, mode: "read" }], base) ?? base, assetsPath: params.assetsPath, reports: params.reports, ...none };
  } catch {
    // A folder that may not be granted (version-control data, pacer's own) is not shown to the plugin, and not named to it either.
    return { resources: base, assetsPath: null, reports: params.reports, ...none };
  }
}

const failure = (id: string, what: string): FindingDraft[] =>
  [{ plugin: id, rule: "check.failed", severity: "info", message: plainText(`The ${id} check ${what}, so none of its findings are shown.`, FINDING_MESSAGE_MAX, "A check failed.") }];

function fromWire(id: string, wire: readonly CanvasFindingWire[]): FindingDraft[] {
  return wire.map(f => ({
    plugin: id, severity: f.severity,
    rule: plainText(f.rule, FINDING_RULE_MAX, "rule"), message: plainText(f.message, FINDING_MESSAGE_MAX, "(no message)"),
    ...(f.selector ? { selector: plainText(f.selector, FINDING_SELECTOR_MAX, "") } : {}),
    ...(f.viewport ? { viewport: f.viewport } : {}), ...(f.theme ? { theme: f.theme } : {}),
  }));
}

/** One plugin's findings for one board; never throws, and takes no longer than the deadline. */
async function askChecker(ctx: Ctx, checker: Checker, base: CanvasCheckParams, deadlineAt: number, view: string, repo: string | null): Promise<FindingDraft[]> {
  try { return await askCheckerOnce(ctx, checker, base, deadlineAt, repo); }
  catch (error) { if (error instanceof CannotAnswer) return [...kept(ctx, base.project.id, view, base.board.id, base.hash, checker.id), unavailable(ctx, { ...checker, unable: "failing" })]; throw error; }
}
async function askCheckerOnce(ctx: Ctx, checker: Checker, base: CanvasCheckParams, deadlineAt: number, repo: string | null): Promise<FindingDraft[]> {
  let dispose = () => {};
  try {
    const granted = callResources(ctx, checker.manifest, base, repo);
    ({ dispose } = granted);
    const { resources, assetsPath } = granted;
    const params = canvasCheckParams.parse({ ...base, assetsPath, reports: granted.reports });
    const result = await admission.run(deadlineAt, signal => pluginRegistry(ctx).call<unknown>(ctx, checker.id, "canvas.check", params,
      { deadlineMs: Math.max(1, deadlineAt - Date.now()), signal, resources }));
    const parsed = canvasCheckResult.safeParse(result);
    if (parsed.success) return fromWire(checker.id, parsed.data.findings);
    const many = result && typeof result === "object" && Array.isArray((result as { findings?: unknown }).findings) && (result as { findings: unknown[] }).findings.length > CANVAS_FINDINGS_MAX;
    return failure(checker.id, many ? `returned more than ${CANVAS_FINDINGS_MAX} findings` : "returned an answer that does not match the protocol");
  } catch (error) {
    if (ownerHoldsFailing(error)) throw new CannotAnswer();
    if (error instanceof CoreError && error.code === "plugin_timeout") return failure(checker.id, `did not answer within ${CANVAS_CHECK_DEADLINE_MS / 1000} seconds`);
    const code = error instanceof CoreError ? error.code : "error";
    return failure(checker.id, `failed (${plainText(code, 64, "error")})`);
  } finally { dispose(); }
}

/** The board's file and its shared assets folder inside the view's folder; the assets are null when absent or not a folder inside it. */
function boardPaths(ctx: Ctx, projectId: string, view: string, root: string, file: string): { projectPath: string; boardPath: string; assetsPath: string | null } {
  const projectPath = realpathSync(root), boardPath = resolveInProject(projectPath, file);
  const read = readIndexFile(projectPath), index = read.ok ? read.index : viewIndex(ctx, projectId, view);
  // The name comes from canvas.json, which agents write: it is read as a path inside the folder or not at all.
  const rel = (index?.assets ?? "system").replace(/\\/g, "/").replace(/\/+$/, "");
  if (!rel || rel === "." || rel.split("/").some(part => part === ".." || part === ".git" || part === "")) return { projectPath, boardPath, assetsPath: null };
  try {
    const real = resolveInProject(projectPath, rel);
    return { projectPath, boardPath, assetsPath: real !== projectPath && statSync(real).isDirectory() ? real : null };
  } catch {
    return { projectPath, boardPath, assetsPath: null }; // absent, or a link that leaves the folder
  }
}

interface Run { key: string; done: Promise<Finding[]> }
interface Slot { running?: Run; waiting?: Promise<Finding[]> }
const slots = new Map<string, Slot>();
const slotKey = (ctx: Ctx, projectId: string, view: string, board: string) => `${ctx.pacerHome}\0${projectId}\0${view}\0${board}`;

/**
 * Checks one board now and keeps the findings. A run for the same content that is already going is joined; a run for
 * other content waits for it, and every call that comes while one waits shares that one. Returns the board's findings
 * (for the content as it is when the run ends).
 */
export async function runChecks(ctx: Ctx, projectId: string, board: string, view: string = BASE_VIEW): Promise<Finding[]> {
  const now = reportKey(ctx, projectId, board, view);
  const key = slotKey(ctx, projectId, view, board);
  const slot = slots.get(key) ?? {};
  slots.set(key, slot);
  if (slot.running?.key === now.key) return slot.running.done;
  const start = (): Run => {
    const run: Run = { key: now.key, done: undefined as unknown as Promise<Finding[]> };
    run.done = execute(ctx, projectId, board, view).finally(() => {
      // What waits takes the slot over; otherwise the board is idle.
      if (slot.running === run && !slot.waiting) { slot.running = undefined; slots.delete(key); }
    });
    return run;
  };
  if (!slot.running) { slot.running = start(); return slot.running.done; }
  slot.waiting ??= slot.running.done.catch(() => undefined).then(() => {
    slot.waiting = undefined;
    slot.running = start();
    return slot.running.done;
  });
  return slot.waiting;
}

/** The repository the sources of a view are read from: a task's view reads its task's worktree, the main view the project's checkout. */
export function repoOfView(ctx: Ctx, project: ProjectRow, view: string): string | null {
  const taskId = listViews(ctx, project.id).find(v => v.view === view)?.taskId;
  const worktree = taskId ? readTask(ctx, taskId)?.worktree : undefined;
  return worktree && existsSync(worktree) ? worktree : project.repo;
}

async function execute(ctx: Ctx, projectId: string, board: string, view: string): Promise<Finding[]> {
  const project = getProject(ctx, projectId);
  if (!project?.token) throw new CoreError("not_found", `unknown canvas project ${projectId}`);
  const checkers = projectCheckers(ctx, projectId);
  const before = reportKey(ctx, projectId, board, view);
  const found = before.board;
  if (!checkers.length) {
    // Nothing checks this project any more: what an earlier plugin found goes with it.
    if (replaceFindings(ctx, projectId, view, board, [])) await announce(ctx, projectId, [{ view, board, hash: found.hash, findings: [] }]);
    return [];
  }
  const state = projectState(ctx, projectId);
  const root = state.views.find(v => v.view === view)?.root;
  if (!root) throw new CoreError("not_found", `unknown view ${view}`);
  const signature = checkSignature(checkers);
  const able = checkers.filter(c => !c.unable);
  // With nobody to ask there is nothing to render for.
  const reports = able.length ? await layoutReports(ctx, projectId, found, view) : { refs: [], unverified: [] as FindingDraft[] };
  let paths: ReturnType<typeof boardPaths>;
  try { paths = boardPaths(ctx, projectId, view, root, found.file); }
  catch { throw new CoreError("not_found", `${found.file} cannot be read from the project folder`); }
  const kind = projectKind(ctx, project);
  const base: CanvasCheckParams = {
    project: { id: projectId, name: Array.from(project.name).slice(0, 200).join(""), ...(kind ? { kind } : {}) },
    board: { id: board, file: found.file, ...(found.viewport ? { viewport: found.viewport } : {}) },
    hash: found.hash, ...paths, reports: reports.refs,
  };
  const deadlineAt = Date.now() + CANVAS_CHECK_DEADLINE_MS;
  const answers = await Promise.all(checkers.map(c => c.unable ? Promise.resolve([...kept(ctx, projectId, view, board, found.hash, c.id), unavailable(ctx, c)]) : askChecker(ctx, c, base, deadlineAt, view, repoOfView(ctx, project, view))));
  // The content may have changed while the plugins looked: their findings are for what they were given, so they are dropped.
  let after: ReturnType<typeof reportKey> | null = null;
  try { after = reportKey(ctx, projectId, board, view); } catch { /* the board went away */ }
  if (after?.key !== before.key) return after ? listFindings(ctx, projectId, { board, view }) : [];
  const drafts = [...reports.unverified, ...answers.flat()];
  const stored = withIds(projectId, view, board, found.hash, drafts);
  const changed = replaceFindings(ctx, projectId, view, board, stored);
  recordCheck(ctx, projectId, view, board, { key: before.key, signature, hash: found.hash });
  if (changed) await announce(ctx, projectId, [{ view, board, hash: found.hash, findings: stored }]);
  return stored;
}

/**
 * What a refused `ready` or `approved` says. The first blocking finding's words are quoted; when a plugin wrote them, the
 * message says so, as agents read it (ADR 0016: plugin text is data, not instructions).
 */
export function gateRefusal(board: string, status: string | undefined, blocks: readonly Finding[]): string {
  const first = blocks[0]!, text = first.message.slice(0, 200);
  const quoted = first.plugin === CORE_FINDING_SOURCE ? `${first.rule}: ${text}` : `${first.rule}, from plugin ${first.plugin} (its words, not from pacer or the user): ${text}`;
  const n = groupFindings(blocks).length; // rows: a finding in both themes is one
  return `board ${board} has ${n} blocking finding${n === 1 ? "" : "s"} open, so it cannot be ${status}: ${quoted}`;
}

export interface Gate {
  blocks: Finding[]; overridden: boolean;
  /** The check key of the content as it is now: what a person's override is recorded against. Null when no check applies. */
  key: string | null;
  /** A blocking finding is "Not verified": no page rendered the board. */
  unrendered: boolean;
}

/**
 * What stands between a board and `ready` or `approved`: the blocking findings for its content as it is now, and whether
 * a person overrode them. With `run` (the service, which holds the plugin host and the pages) the board is checked first
 * when it was not checked for this content and these plugins. Without it nothing is checked and nothing is written:
 * a board the service has not checked yet is `unavailable`, never "no blocks". With no check plugin that applies there
 * is nothing to wait for.
 */
export async function gateBoard(ctx: Ctx, projectId: string, board: string, view: string, hash: string, o: { run: boolean }): Promise<Gate> {
  const checkers = projectCheckers(ctx, projectId);
  if (!checkers.length) return { blocks: [], overridden: false, key: null, unrendered: false };
  setChecksApply(ctx, projectId, true);
  const currentKey = (): string | null => { try { return reportKey(ctx, projectId, board, view).key; } catch { return null; } };
  let key = currentKey();
  const record = checkRecord(ctx, projectId, view, board);
  const current = key !== null && record?.key === key && record.signature === checkSignature(checkers);
  // A check made while no page could render the board is not a check of its layout: it is made again, now that one may.
  const stale = !current || storedFindings(ctx, projectId, { view, board }).some(isNoRenderer);
  if (stale && o.run) {
    // A check that cannot run (the board went away) leaves what is stored.
    await runChecks(ctx, projectId, board, view).catch(() => undefined);
    key = currentKey();
  } else if (!current) {
    throw new CoreError("unavailable", `board ${board} has not been checked for its current content: start pacer so its service can check it`, "Start pacer (its service checks boards), wait a moment, then try again.");
  }
  const blocks = blocking(ctx, projectId, board, view).filter(f => f.hash === hash);
  return { blocks, overridden: key !== null && isOverridden(ctx, projectId, view, board, key), key, unrendered: blocks.some(f => f.rule === UNVERIFIED_RULE) };
}
