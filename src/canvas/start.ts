// Starting a canvas kind's workflow for a brief (`canvas.kind.start`): which workflow, and which folder in the repository the run's project lives in.
// The core names no kind. The workflow, its variant counts and the kind's title all come from the plugin's manifest; the folder is `<kind>/<slug>/`.
import { existsSync, readdirSync, realpathSync, statSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import { CoreError } from "../core/errors";
import { boundedGitRead } from "../core/git";
import { withLock } from "../core/lock";
import { resolveRepo } from "../core/repos";
import type { Ctx } from "../types";
import { listRuns, workflowSchemaPresent } from "../workflow/store";
import { kindForStart, type KindInfo } from "./kinds";

/** The folder line the run's first step reads (`Project folder:` in the brief). */
export const FOLDER_LINE = /^Project folder: (\S+)\/$/m;
const SLUG_MAX = 48;
const BRIEF_MAX = 8000;
const SLUG_MAX_NAME = "x".repeat(SLUG_MAX);

/** The title lowercased with every run of other characters turned into `-`, at most 48 characters, cut at a word boundary
 *  (a single word longer than that is cut where it reaches 48); `fallback` when nothing is left. */
export function slugOf(title: string, fallback: string): string {
  const full = title.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
  if (full.length <= SLUG_MAX) return full || fallback;
  const cut = full.slice(0, SLUG_MAX + 1);
  const at = cut.lastIndexOf("-");
  return (at > 0 ? cut.slice(0, at) : full.slice(0, SLUG_MAX)).replace(/-+$/g, "") || fallback;
}

/** The repository as one spelling: symlinks resolved, no trailing slash. A path that cannot be resolved keeps its own spelling without the slash. */
export function normalRepo(repo: string): string {
  try { return realpathSync(repo); } catch { return repo.length > 1 ? repo.replace(/\/+$/, "") : repo; }
}

/** Folders chosen by starts whose run row is not written yet (`repo\0folder`): choosing a folder and claiming it happen in one synchronous step. */
const reserved = new Set<string>();

/** Folders `<root>/<slug>` already in use in a repository: on disk, or named by the brief of a run that will create one. */
function takenFolders(ctx: Ctx, repo: string, root: string): Set<string> {
  const taken = new Set<string>();
  try { for (const entry of readdirSync(join(repo, root))) taken.add(entry); } catch { /* no folder yet */ }
  if (workflowSchemaPresent(ctx)) {
    for (const run of listRuns(ctx)) {
      if (normalRepo(run.repo) !== repo) continue;
      // Only the first line is ours: a brief's own words never claim a folder.
      const named = FOLDER_LINE.exec(run.brief.split("\n")[0]!)?.[1];
      if (named?.startsWith(`${root}/`)) taken.add(named.slice(root.length + 1));
    }
  }
  return taken;
}

/** `<root>/<slug>/` for the first free slug: the slug, then `-2`, `-3` and so on. */
export function pickFolder(ctx: Ctx, repo: string, root: string, title: string): string {
  const base = slugOf(title, root);
  const taken = takenFolders(ctx, repo, root);
  let slug = base;
  const claimed = (name: string): boolean => taken.has(name) || reserved.has(`${repo}\0${root}/${name}`);
  for (let n = 2; claimed(slug); n++) slug = `${base.slice(0, SLUG_MAX - String(n).length - 1).replace(/-+$/g, "")}-${n}`;
  reserved.add(`${repo}\0${root}/${slug}`);
  return `${root}/${slug}/`;
}

/** Lets go of a folder reserved by `pickFolder` once the run that names it is recorded (or the start failed). */
export function releaseFolder(repo: string, folder: string): void { reserved.delete(`${normalRepo(repo)}\0${folder.replace(/\/$/, "")}`); }

/** A refusal of the chosen folder, said next to the Repository field (`data.field`). */
const repoError = (message: string): CoreError => new CoreError("invalid_input", message, undefined, { field: "repo" });

/**
 * The repository a start runs in, from the folder the person chose: it must be an existing folder in a git repository (a folder
 * inside one starts in the repository itself). It is registered as a task's repository is, so the next New design lists it.
 * Returns the repository's top folder, as one spelling.
 */
export async function startRepo(ctx: Ctx, folder: string): Promise<string> {
  if (!isAbsolute(folder)) throw repoError("Choose a folder by its full path, starting with /.");
  let isFolder: boolean;
  try { isFolder = statSync(folder).isDirectory(); } catch { throw repoError(`That folder doesn't exist: ${folder}`); }
  if (!isFolder) throw repoError(`That is a file, not a folder: ${folder}`);
  let top: string;
  try {
    const read = await boundedGitRead(ctx.run, ["git", "-C", folder, "rev-parse", "--show-toplevel"], 2000);
    top = read.code === 0 ? read.stdout.trim() : "";
  } catch { throw repoError(`That folder is not responding: ${folder}. Try again when its disk is available.`); }
  if (!top) throw repoError("That folder is not a git repository. A design run works in a git repository: choose the repository's folder, or a folder inside one.");
  const repo = normalRepo(top);
  await withLock(ctx, "repos", async () => resolveRepo(ctx, repo));
  return repo;
}

export interface StartPlan { kind: KindInfo; workflow: string; variants: number | null; folder: string; brief: string; repo: string }

/** A brief's own `Project folder:` lines are only text: the word is changed so the one line pacer writes is the only one a step reads. */
const quoteFolderLines = (brief: string): string => brief.replace(/^([ \t]*)Project folder:/gim, "$1Project folder (quoted from the brief):");

/** The variant count asked for: the run input `variants`, a whole number among those the kind offers (default: the kind's own workflow). */
function variantsOf(info: KindInfo, inputs: Record<string, unknown>): { workflow: string; variants: number | null } {
  const { variants: asked, ...rest } = inputs;
  const unknown = Object.keys(rest);
  if (unknown.length) throw new CoreError("invalid_input", `${info.title} takes no run input named ${unknown.join(", ")}`, "inputs: variants");
  const offered = info.startVariants ?? {};
  const base = info.startWorkflow!;
  const counts = Object.keys(offered).map(Number).sort((a, b) => a - b);
  const defaultCount = counts.find(count => offered[String(count)] === base) ?? null;
  if (asked === undefined) return { workflow: base, variants: defaultCount };
  const count = typeof asked === "number" ? asked : typeof asked === "string" && /^\d+$/.test(asked.trim()) ? Number(asked) : NaN;
  const workflow = Number.isInteger(count) ? offered[String(count)] : undefined;
  if (workflow === undefined) {
    throw new CoreError("invalid_input", `variants is ${counts.length ? `${counts[0]} to ${counts[counts.length - 1]}` : "not offered here"}: ${JSON.stringify(asked)} is not a variant count ${info.title} offers`, "inputs: variants=2");
  }
  return { workflow, variants: count };
}

/** Checks a start and names its workflow and folder; starts nothing. */
export function planStart(ctx: Ctx, p: { kind: string; repo: string; brief: string; title?: string | undefined; inputs?: Record<string, unknown> | undefined }, opts: { turningOn?: boolean } = {}): StartPlan {
  const info = kindForStart(ctx, p.kind);
  if (!info.startWorkflow) throw new CoreError("invalid_input", `${info.title} has no workflow to start`);
  // A start that turns the kind on checks everything else first, so a refused brief or input never turns anything on.
  if (!info.enabled && !opts.turningOn) throw new CoreError("not_allowed", `Turn on ${info.title} first`, `pacer canvas enable ${info.kind}`);
  const { workflow, variants } = variantsOf(info, p.inputs ?? {});
  if (!existsSync(p.repo)) throw new CoreError("invalid_input", `the repository ${p.repo} does not exist`);
  const repo = normalRepo(p.repo);
  const body = quoteFolderLines(p.brief);
  const folderLength = `Project folder: ${info.kind}/${SLUG_MAX_NAME}/\n\n`.length;
  if (folderLength + body.length > BRIEF_MAX) throw new CoreError("invalid_input", `the brief is at most ${BRIEF_MAX - folderLength} characters`);
  const folder = pickFolder(ctx, repo, info.kind, p.title ?? p.brief.split("\n")[0]!.slice(0, 120));
  const brief = `Project folder: ${folder}\n\n${body}`;
  if (brief.length > BRIEF_MAX) { releaseFolder(repo, folder); throw new CoreError("invalid_input", `the brief is at most ${BRIEF_MAX - (brief.length - body.length)} characters`); }
  return { kind: info, workflow, variants, folder, brief, repo };
}
