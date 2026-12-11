// Gated run.publish: push the run branch and open a PR (Phase 5).
// Gate: a publish_approved decision newer than the branch tip, or draft opt-in with draft:true.
// External side effects (push, gh) are argv/stdin only, never force-push, and recoverable after a crash.
import type { Ctx } from "../types";
import { CoreError } from "../core/errors";
import { ghEnv } from "../core/issue-import";
import {
  branchOwner, getRun, listDecisions, recordDecision, setRunPrUrl, type RunRow,
} from "./store";
import {
  adoptGeneratedBranches, integrationWorktreeUnderLock, withMergeLock,
} from "./branch";
import { pruneAbandonedConflicts } from "./review";
import { approvedTipFromReason, unpublishedApproval } from "./publish-hold";

/** Extra names beyond ghEnv that publish children may need. */
const PUBLISH_EXTRA = new Set([
  "GH_ENTERPRISE_TOKEN", "GH_HOST", "SSH_AUTH_SOCK",
  "ALL_PROXY", "NODE_EXTRA_CA_CERTS",
  "http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY", "no_proxy", "NO_PROXY",
  "LANG", "LC_ALL",
]);
const PUBLISH_EXTRA_PREFIXES = ["GCM_", "SSH_"];
const PUBLISH_EXTRA_SUFFIXES = ["_CA_BUNDLE"];
/** GIT_* that must not leak a caller's checkout into engine-owned git. */
const GIT_DROP = new Set(["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"]);

/**
 * Child env for git push / gh: allowlist only; never PACER_* (I10).
 * Engine-owned pushes still run repo pre-push hooks (GH_TOKEN / SSH_AUTH_SOCK
 * available); they do not pass --no-verify so hooks can refuse a bad push.
 */
export function publishChildEnv(ctx: Ctx): Record<string, string | undefined> {
  const fromGh = ghEnv(ctx.env);
  const out: Record<string, string | undefined> = { ...fromGh };
  for (const [name, value] of Object.entries(ctx.env)) {
    if (value === undefined) continue;
    if (name.startsWith("PACER_")) continue;
    if (GIT_DROP.has(name)) continue;
    if (name.startsWith("GIT_") || PUBLISH_EXTRA.has(name)
      || PUBLISH_EXTRA_PREFIXES.some(p => name.startsWith(p))
      || PUBLISH_EXTRA_SUFFIXES.some(s => name.endsWith(s))) {
      out[name] = value;
    }
  }
  out.PATH = ctx.env.PATH ?? process.env.PATH;
  out.GIT_TERMINAL_PROMPT = "0";
  return out;
}

const TITLE_MAX = 256;
const BODY_MAX = 60 * 1024;
const STDERR_CAP = 4 * 1024;

const firstLine = (s: string) => s.trim().split("\n")[0] ?? "";
const cap = (s: string, n: number) => (s.length <= n ? s : s.slice(0, n));

export type PublishInput = {
  draft: boolean;
  title: string;
  body: string;
  expectRev: number;
};

export type PublishResult = { pr_url: string; run: RunRow };

function validatePublishInput(input: PublishInput): void {
  if (typeof input.title !== "string" || input.title.trim().length < 1 || input.title.length > TITLE_MAX) {
    throw new CoreError("invalid_input", `title must be 1..${TITLE_MAX} characters`);
  }
  // Leading '-' is refused so titles cannot be mistaken for argv flags when passed to gh.
  if (input.title.startsWith("-")) {
    throw new CoreError("invalid_input", "title must not start with '-'");
  }
  if (/[\u0000-\u001f\u007f]/.test(input.title)) {
    throw new CoreError("invalid_input", "title must not contain control characters");
  }
  if (typeof input.body !== "string" || Buffer.byteLength(input.body, "utf8") > BODY_MAX) {
    throw new CoreError("invalid_input", `body must be at most ${BODY_MAX} bytes`);
  }
  if (typeof input.draft !== "boolean") {
    throw new CoreError("invalid_input", "draft must be a boolean");
  }
  if (!Number.isInteger(input.expectRev)) {
    throw new CoreError("invalid_input", "expect_rev must be an integer");
  }
}

/** True when the run still has at least one durable unresolved conflict entry (I1/R2-F3). */
export function hasUnresolvedConflictTask(ctx: Ctx, runId: string): boolean {
  return (getRun(ctx, runId)?.conflict?.length ?? 0) > 0;
}

async function branchTipSha(ctx: Ctx, repo: string, branch: string): Promise<string> {
  // M9: qualify refs/heads/ so a tag of the same name cannot spoof the tip.
  const tip = await ctx.run(["git", "-C", repo, "rev-parse", "--verify", `refs/heads/${branch}`], 10_000);
  const sha = tip.stdout.trim();
  if (tip.code !== 0 || !/^[0-9a-f]{40,64}$/i.test(sha)) {
    throw new CoreError("unavailable", `cannot read branch tip: ${firstLine(tip.stderr)}`);
  }
  return sha;
}

async function branchTipCommitTime(ctx: Ctx, repo: string, branch: string): Promise<number> {
  const tip = await ctx.run(["git", "-C", repo, "log", "-1", "--format=%ct", `refs/heads/${branch}`], 10_000);
  const n = Number(tip.stdout.trim());
  if (tip.code !== 0 || !Number.isFinite(n)) {
    throw new CoreError("unavailable", `cannot read branch tip time: ${firstLine(tip.stderr)}`);
  }
  return n;
}

/** What allows a publish: the person's approval of this tip, or only their draft
 *  opt-in, which must never reach anything but a draft pull request. */
export type PublishAuthority = "approval" | "draft_opt_in";

/** Gate check (D5): a person publish_approved for the current tip, or a draft
 *  opt-in. A generated child is checked as the run that owns its branch. */
export async function assertPublishGate(ctx: Ctx, of: RunRow, draft: boolean): Promise<PublishAuthority> {
  const run = branchOwner(ctx, of);
  if (!run.branch) throw new CoreError("invalid_input", `run ${run.id} has no branch to publish`);
  pruneAbandonedConflicts(ctx, run.id);
  if (hasUnresolvedConflictTask(ctx, run.id)) {
    throw new CoreError("not_allowed", "run has an unresolved conflict task");
  }
  try {
    await assertApprovedTip(ctx, run);
    return "approval";
  } catch (error) {
    if (run.publishOptIn === "draft" && draft === true) return "draft_opt_in";
    throw error;
  }
}

/** A person approved publishing exactly the current run branch tip. */
async function assertApprovedTip(ctx: Ctx, run: RunRow): Promise<void> {
  const branch = run.branch!;
  const approvals = listDecisions(ctx, run.id).filter(d => d.kind === "publish_approved" && d.actor === "person");
  const latest = approvals[approvals.length - 1];
  if (!latest) {
    throw new CoreError("not_allowed", "publishing requires a must approval or draft opt-in");
  }
  const tipSha = (await branchTipSha(ctx, run.repo, branch)).toLowerCase();
  const approvedTip = approvedTipFromReason(latest.reason);
  if (approvedTip) {
    if (approvedTip !== tipSha) {
      throw new CoreError("not_allowed", "publish approval is for a different run branch tip");
    }
    return;
  }
  // Legacy decisions without tip=: require floored approval time strictly after tip time.
  const tipCt = await branchTipCommitTime(ctx, run.repo, branch);
  if (!(Math.floor(latest.at) > tipCt)) {
    throw new CoreError("not_allowed", "publish approval is older than the run branch's last change");
  }
}

function assertHttpsPrUrl(url: string): string {
  const trimmed = url.trim();
  if (!/^https:\/\//i.test(trimmed)) {
    throw new CoreError("unavailable", "gh returned a non-https PR URL");
  }
  return trimmed;
}

/** Defensive: never push or open a PR for a branch that holds no work. A count
 *  git cannot make is left to the push. */
async function assertBranchHasCommits(ctx: Ctx, run: RunRow): Promise<void> {
  const count = await ctx.run(
    ["git", "-C", run.repo, "rev-list", "--count", `${run.baseSha ?? run.baseRef}..refs/heads/${run.branch}`],
    15_000,
  );
  if (count.code === 0 && count.stdout.trim() === "0") {
    throw new CoreError("not_allowed", "the run branch has no commits beyond its base: nothing to publish");
  }
}

/** The tip a stored pull request must carry for the run to count as published:
 *  the unpaid approval's tip, else the local run branch tip when the branch
 *  exists, else the last published tip. Null when nothing is confirmable. */
async function requiredPublishTip(ctx: Ctx, run: RunRow): Promise<string | null> {
  const approval = unpublishedApproval(ctx, run.id);
  const approved = approval ? approvedTipFromReason(approval.reason) : null;
  if (approved) return approved;
  if (run.branch) {
    try { return (await branchTipSha(ctx, run.repo, run.branch)).toLowerCase(); }
    catch { /* the branch may be deleted */ }
  }
  const published = listDecisions(ctx, run.id).filter(d => d.kind === "published").at(-1);
  return published ? approvedTipFromReason(published.reason) : null;
}

/** Confirm a stored pull request already carries the work and return the confirmed
 *  tip, or null when a push is still owed. The pull request's head (headRefOid,
 *  or the remote branch when that is missing) must match the tip that must be on
 *  it: the approved tip when one is owed, else the local run branch tip when the
 *  branch still exists, else the last published tip. Nothing is ever recorded
 *  without such a confirmed tip. A closed pull request never counts, and a
 *  replacement pull request is never adopted: closing one and opening a new one
 *  for the run is a known limitation (the stored URL is not replaced). Later
 *  accepted local work must be on the pull request or it is pushed or refused. */
async function confirmStoredPublication(ctx: Ctx, run: RunRow): Promise<string | null> {
  if (!run.prUrl) return null;
  const ghBin = ctx.which("gh");
  if (!ghBin) throw new CoreError("unavailable", "gh is not installed");
  const seen = await ghJson(
    ctx,
    [ghBin, "pr", "view", run.prUrl, "--json", "url,state,isDraft,headRefOid"],
    run.repo,
    publishChildEnv(ctx),
    `the state of ${run.prUrl}`,
  );
  const pr = asPullRequest(seen, run.prUrl);
  if (!pr) throw new CoreError("unavailable", `cannot confirm the state of ${run.prUrl}, so nothing was published`);
  const required = await requiredPublishTip(ctx, run);
  const localTip = await localRunTip(ctx, run);
  if (pr.state === "CLOSED") {
    // A closed pull request never counts, even when a new open one of the branch
    // already carries the tip: the stored URL is not replaced.
    throw new CoreError(
      "not_allowed",
      `${run.prUrl} is closed: it does not count as published. ${byHand(run)}`,
    );
  }
  // Later accepted local work ahead of the pull request must be pushed (or, for
  // a merged pull request that can take no more, refused). Without this check a
  // stored pull request at an approved but older tip would be recorded as
  // published while the run branch silently keeps newer work. A deleted local
  // branch (merged and cleaned up) still counts when the head is the required tip.
  const localCurrent = localTip === null || localTip === required;
  if (pr.state === "MERGED") {
    if (required && pr.headRefOid === required && localCurrent) return required;
    throw new CoreError(
      "not_allowed",
      `${run.prUrl} is merged: the later work was not pushed. ${byHand(run)}`,
    );
  }
  if (pr.state === "OPEN") {
    if (!required) return null;
    // Leave later work to be pushed (or refused by the gate when an approval is
    // for a different tip) rather than record the stored, older publication.
    if (localTip !== null && localTip !== required) return null;
    // Spec: use headRefOid when it can be read; fall back to the remote branch
    // only when the head is missing — never when it was read and differs.
    if (pr.headRefOid) return pr.headRefOid === required ? required : null;
    return (await remoteHasTip(ctx, run, required)) ? required : null;
  }
  throw new CoreError("unavailable", `cannot confirm the state of ${run.prUrl}, so nothing was published`);
}

/** True when the origin run branch carries `tip`. Never assumed: this needs git. */
async function remoteHasTip(ctx: Ctx, run: RunRow, tip: string): Promise<boolean> {
  if (!run.branch) return false;
  const remote = await ctx.run(
    ["git", "-C", run.repo, "ls-remote", "origin", `refs/heads/${run.branch}`],
    60_000, { env: publishChildEnv(ctx) },
  );
  if (remote.code !== 0) {
    throw new CoreError("unavailable", `cannot confirm that ${run.prUrl} has the run branch's latest work: ${firstLine(remote.stderr) || `git ls-remote exit ${remote.code}`}`);
  }
  return remote.stdout.trim().split(/\s+/)[0]?.toLowerCase() === tip;
}

/** The local run branch tip, or null when the branch is gone. */
async function localRunTip(ctx: Ctx, run: RunRow): Promise<string | null> {
  if (!run.branch) return null;
  try { return (await branchTipSha(ctx, run.repo, run.branch)).toLowerCase(); }
  catch { return null; }
}

/** A pull request that already has the work answers a publish without a push. When
 *  that is how an approval was met (the person pushed by hand), record the
 *  confirmed tip — never `unknown`. */
async function alreadyPublished(ctx: Ctx, run: RunRow, tip: string): Promise<PublishResult> {
  if (unpublishedApproval(ctx, run.id)) {
    const last = listDecisions(ctx, run.id).filter(d => d.kind === "published").at(-1);
    const current = getRun(ctx, run.id) ?? run;
    recordDecision(ctx, {
      runId: run.id, stepId: "publish", attempt: 1, actor: "engine", kind: "published", choice: current.prUrl ?? run.prUrl!,
      reason: `tip=${tip} draft=${/\bdraft=true\b/.test(last?.reason ?? "")}`,
    });
  }
  const latest = getRun(ctx, run.id) ?? run;
  return { pr_url: latest.prUrl ?? run.prUrl!, run: latest };
}

/** The publish gate; on a run with a pull request, says that it lacks later work. */
async function gateFor(ctx: Ctx, run: RunRow, draft: boolean): Promise<PublishAuthority> {
  try {
    return await assertPublishGate(ctx, run, draft);
  } catch (error) {
    if (run.prUrl && error instanceof CoreError) {
      throw new CoreError(error.code, `the run branch has work that was not pushed to ${run.prUrl}: ${error.message}. ${byHand(run)}`);
    }
    throw error;
  }
}

/** The way out when pacer may not push: the person's own git. A finished approval
 *  step cannot be answered again, so such a refusal is final inside pacer. Only
 *  suggest actions pacer can then record — never "open a new pull request" for a
 *  closed or merged URL that the run keeps. */
const byHand = (run: RunRow) => run.branch
  ? `To publish it yourself, run: git push origin ${run.branch}`
  : "To publish it yourself, push the approved tip";

/** Prefer git's rejection reason over the leading `To ...` remote line. */
function pushFailureReason(stderr: string, stdout: string, code: number): string {
  const text = `${stderr}\n${stdout}`;
  const lines = text.split(/\r?\n/).map(l => l.trim()).filter(Boolean);
  const reason = lines.find(l =>
    /rejected|non-fast-forward|failed to push|error:/i.test(l) && !/^To\s+\S+/i.test(l),
  );
  if (reason) return reason.replace(/^!\s*/, "").replace(/^error:\s*/i, "");
  const first = firstLine(stderr) || firstLine(stdout);
  if (first && !/^To\s+\S+/i.test(first)) return first;
  const fallback = lines.find(l => !/^To\s+\S+/i.test(l));
  return fallback || first || `git push exit ${code}`;
}

type PullRequest = { url: string; state: string; isDraft: boolean; headRefOid?: string };

const asPullRequest = (value: unknown, url?: string): PullRequest | null => {
  const pr = value as { url?: unknown; state?: unknown; isDraft?: unknown; headRefOid?: unknown } | null;
  const at = typeof pr?.url === "string" ? pr.url : url;
  if (!(pr && at && typeof pr.state === "string" && typeof pr.isDraft === "boolean")) return null;
  const out: PullRequest = { url: at, state: pr.state.toUpperCase(), isDraft: pr.isDraft };
  if (typeof pr.headRefOid === "string" && /^[0-9a-f]{40,64}$/i.test(pr.headRefOid)) {
    out.headRefOid = pr.headRefOid.toLowerCase();
  }
  return out;
};

/** What gh says now. Anything it cannot confirm refuses: nothing is pushed. */
async function ghJson(
  ctx: Ctx, argv: string[], wt: string, env: Record<string, string | undefined>, what: string,
): Promise<unknown> {
  const got = await ctx.run(argv, 30_000, { env, stdin: "", cwd: wt });
  if (got.code === 0) {
    try { return JSON.parse(got.stdout); } catch { /* reported below */ }
  }
  throw new CoreError(
    "unavailable",
    `cannot confirm ${what}, so nothing was pushed: ${cap(firstLine(got.stderr) || `gh exit ${got.code}`, STDERR_CAP)}`,
  );
}

/**
 * Checks the pull requests a push would change. A stored one must still be open;
 * the draft opt-in additionally requires every pull request of the branch to be a
 * draft now, and a stored one to have been published as one. Returns the stored
 * pull request, when there is one.
 */
async function assertPushablePr(
  ctx: Ctx, run: RunRow, via: PublishAuthority, wt: string,
  env: Record<string, string | undefined>, ghBin: string, repoSlug: string | null,
): Promise<PullRequest | null> {
  const onlyDraft = (url: string) => new CoreError(
    "not_allowed",
    `the draft opt-in only publishes to a draft pull request, and ${url} is not one (or cannot be confirmed as one): nothing was pushed. ${byHand(run)}`,
  );
  if (run.prUrl) {
    const seen = await ghJson(ctx, [ghBin, "pr", "view", run.prUrl, "--json", "url,state,isDraft,headRefOid"], wt, env, `the state of ${run.prUrl}`);
    const pr = asPullRequest(seen, run.prUrl);
    if (!pr) throw new CoreError("unavailable", `cannot confirm the state of ${run.prUrl}, so nothing was pushed`);
    if (pr.state !== "OPEN") {
      throw new CoreError(
        "not_allowed",
        `${run.prUrl} is ${pr.state.toLowerCase()}: the later work was not pushed. ${byHand(run)}`,
      );
    }
    const published = listDecisions(ctx, run.id).filter(d => d.kind === "published").at(-1);
    if (via === "draft_opt_in" && !(pr.isDraft && /\bdraft=true\b/.test(published?.reason ?? ""))) throw onlyDraft(run.prUrl);
    return pr;
  }
  if (via === "draft_opt_in") {
    const listed = await ghJson(ctx, [
      ghBin, "pr", "list", "--head", run.branch!, "--state", "open", "--json", "url,state,isDraft", "--limit", "30",
      ...(repoSlug ? ["--repo", repoSlug] : []),
    ], wt, env, "that the branch has no ready pull request");
    if (!Array.isArray(listed)) throw new CoreError("unavailable", "cannot confirm that the branch has no ready pull request, so nothing was pushed");
    for (const entry of listed) {
      const pr = asPullRequest(entry);
      if (!pr?.isDraft) throw onlyDraft(pr?.url ?? "an open pull request of the branch");
    }
  }
  return null;
}

/** Why a run cannot be published at all: pacer pushes the run branch to `origin` and opens the pull request there. */
export const NO_ORIGIN = "This repository has no remote named origin, so pacer cannot push the run branch or open a pull request. Add one (git remote add origin <url>), or merge the run branch yourself.";

/** Whether the checkout at `repoOrWt` has a remote named origin. */
export async function hasOrigin(ctx: Ctx, repoOrWt: string): Promise<boolean> {
  const got = await ctx.run(["git", "-C", repoOrWt, "remote", "get-url", "origin"], 10_000);
  return got.code === 0 && got.stdout.trim() !== "";
}

/** Parse `owner/name` from an origin remote URL for `gh --repo` (M9). */
export async function originRepoSlug(ctx: Ctx, repoOrWt: string): Promise<string | null> {
  const got = await ctx.run(["git", "-C", repoOrWt, "remote", "get-url", "origin"], 10_000);
  if (got.code !== 0) return null;
  const url = got.stdout.trim();
  // Repo names may contain dots (owner/my.repo); only a trailing .git is stripped.
  const m = /(?:github\.com[:/]|git@[^:]+:)([^/]+)\/([^/]+?)(?:\.git)?$/i.exec(url)
    || /[:/]([^/]+)\/([^/]+?)(?:\.git)?$/i.exec(url);
  if (!m) return null;
  return `${m[1]}/${m[2]}`;
}

async function existingPrUrl(
  ctx: Ctx, wt: string, branch: string, env: Record<string, string | undefined>, ghBin: string, repoSlug: string | null,
): Promise<string | null> {
  const listed = await ctx.run(
    [
      ghBin, "pr", "list", "--head", branch, "--json", "url", "--limit", "1",
      ...(repoSlug ? ["--repo", repoSlug] as const : []),
    ],
    30_000,
    { env, stdin: "", cwd: wt },
  );
  if (listed.code !== 0) return null;
  const text = listed.stdout.trim();
  if (!text || text === "[]") return null;
  try {
    const parsed = JSON.parse(text) as unknown;
    if (Array.isArray(parsed) && parsed[0] && typeof (parsed[0] as { url?: unknown }).url === "string") {
      return assertHttpsPrUrl((parsed[0] as { url: string }).url);
    }
  } catch (error) {
    if (error instanceof CoreError) throw error;
    // Non-JSON stub output: a bare URL from our recovery path.
  }
  const candidate = text.split(/\s+/)[0] ?? "";
  if (/^https:\/\//i.test(candidate)) return assertHttpsPrUrl(candidate);
  return null;
}

/**
 * Push the run branch to origin and open a PR. Library form of `run.publish`
 * (ops/CLI arrive in a later batch). Never force-pushes. Idempotent when `pr_url`
 * is already stored, and recoverable when push or `gh` already succeeded.
 */
export async function publishRun(ctx: Ctx, runId: string, input: PublishInput): Promise<PublishResult> {
  validatePublishInput(input);
  const asked = getRun(ctx, runId);
  if (!asked) throw new CoreError("not_found", `unknown run ${runId}`);
  if (asked.rev !== input.expectRev) {
    throw new CoreError("conflict", `conflict: run ${runId} changed since rev ${input.expectRev}`);
  }
  await adoptGeneratedBranches(ctx, asked);
  // A generated child publishes its owner's branch, under the owner's gate.
  const run = branchOwner(ctx, asked);
  const rev = run.rev;
  const confirmed = run.prUrl ? await confirmStoredPublication(ctx, run) : null;
  if (confirmed !== null) return alreadyPublished(ctx, run, confirmed);

  await gateFor(ctx, run, input.draft);

  return withMergeLock(ctx, run.id, async () => {
    const live = getRun(ctx, run.id) ?? run;
    if (live.rev !== rev) {
      throw new CoreError("conflict", `conflict: run ${runId} changed since rev ${input.expectRev}`);
    }
    const reconfirmed = live.prUrl ? await confirmStoredPublication(ctx, live) : null;
    if (reconfirmed !== null) return alreadyPublished(ctx, live, reconfirmed);
    const via = await gateFor(ctx, live, input.draft);
    if (!live.branch || !live.baseRef) {
      throw new CoreError("invalid_input", `run ${runId} has no branch to publish`);
    }
    await assertBranchHasCommits(ctx, live);

    const wt = await integrationWorktreeUnderLock(ctx, live);
    if (!await hasOrigin(ctx, wt)) throw new CoreError("not_allowed", NO_ORIGIN);
    const pathEnv = publishChildEnv(ctx);
    const ghBin = ctx.which("gh");
    if (!ghBin) {
      throw new CoreError("unavailable", "gh is not installed");
    }
    const repoSlug = await originRepoSlug(ctx, wt);
    const stored = await assertPushablePr(ctx, live, via, wt, pathEnv, ghBin, repoSlug);

    const { canvasInUse } = await import("../canvas/store");
    if (canvasInUse(ctx)) (await import("../canvas/build")).assertBuildVerified(ctx, live.id);
    const pushed = await ctx.run(
      ["git", "-C", wt, "push", "origin", `refs/heads/${live.branch}:refs/heads/${live.branch}`],
      120_000,
      { env: pathEnv },
    );
    if (pushed.code !== 0) {
      throw new CoreError("unavailable", cap(pushFailureReason(pushed.stderr, pushed.stdout, pushed.code), STDERR_CAP));
    }

    // Later work goes to the branch of the pull request already opened.
    let prUrl = live.prUrl ?? await existingPrUrl(ctx, wt, live.branch, pathEnv, ghBin, repoSlug);
    // Whether pacer knows the pull request is a draft (recorded for later pushes):
    // seen just now, created as one, or found under the opt-in, which allows no other.
    let isDraft = stored?.isDraft ?? (!!prUrl && via === "draft_opt_in");
    if (!prUrl) {
      isDraft = input.draft;
      const base = live.baseRef.startsWith("origin/") ? live.baseRef.slice("origin/".length) : live.baseRef;
      const argv = [
        ghBin, "pr", "create",
        "--head", live.branch,
        "--base", base,
        `--title=${input.title}`,
        "--body-file", "-",
        ...(repoSlug ? ["--repo", repoSlug] as const : []),
        ...(input.draft ? ["--draft"] as const : []),
      ];
      const created = await ctx.run(argv, 120_000, { env: pathEnv, stdin: input.body, cwd: wt });
      if (created.code !== 0) {
        // Crash recovery: push may have left a PR from a prior attempt.
        prUrl = await existingPrUrl(ctx, wt, live.branch, pathEnv, ghBin, repoSlug);
        if (!prUrl) {
          throw new CoreError("unavailable", cap(firstLine(created.stderr) || firstLine(created.stdout) || `gh pr create exit ${created.code}`, STDERR_CAP));
        }
        isDraft = false;
      } else {
        const token = created.stdout.trim().split(/\s+/).find(s => /:\/\//.test(s));
        if (token) {
          prUrl = assertHttpsPrUrl(token);
        } else {
          prUrl = await existingPrUrl(ctx, wt, live.branch, pathEnv, ghBin, repoSlug);
        }
        if (!prUrl) {
          throw new CoreError("unavailable", "gh pr create succeeded without a PR URL");
        }
      }
    }
    prUrl = assertHttpsPrUrl(prUrl);

    setRunPrUrl(ctx, live.id, prUrl);
    recordDecision(ctx, {
      runId: live.id, stepId: "publish", attempt: 1, actor: "engine", kind: "published", choice: prUrl,
      reason: `tip=${await branchTipSha(ctx, live.repo, live.branch)} draft=${isDraft}`,
    });
    const updated = getRun(ctx, live.id) ?? { ...live, prUrl };
    return { pr_url: prUrl, run: updated };
  });
}
