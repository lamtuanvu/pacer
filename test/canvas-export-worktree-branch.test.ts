// A read-only Claude Design export opened from a git worktree: the VIEW label names the folder's own worktree branch.
import { expect, test } from "bun:test";
import { cpSync, mkdirSync, realpathSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import type { ProjectState } from "../src/canvas/scan";
import { projectPlace } from "../src/canvas/views";
import { fakeCtx, tmpDir } from "./helpers";

const FIXTURE = join(import.meta.dir, "fixtures", "canvas-export-v3");
const git = (cwd: string, ...args: string[]) => {
  const r = Bun.spawnSync(["git", "-c", "user.email=t@t", "-c", "user.name=t", "-c", "commit.gpgsign=false", ...args], { cwd });
  if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr.toString()}`);
};

test("an export in a linked worktree shows that worktree's branch, not the main checkout's", async () => {
  const base = realpathSync(tmpDir());
  const repo = join(base, "repo");
  mkdirSync(join(repo, "designs"), { recursive: true });
  cpSync(FIXTURE, join(repo, "designs", "shell"), { recursive: true });
  git(repo, "init", "-q", "-b", "main");
  git(repo, "add", ".");
  git(repo, "commit", "-q", "-m", "init");
  const wt = join(base, "wt");
  git(repo, "worktree", "add", "-q", "-b", "feature/x", wt);
  const ctx = fakeCtx();
  const state = await callOp(ctx, "canvas.project.open", { path: join(wt, "designs", "shell"), mode: "read_only" }, { participant: "human" }) as ProjectState & { read_only?: true };
  expect(state.read_only).toBe(true);
  expect(state.branch).toBe("feature/x");
  const got = await callOp(ctx, "canvas.project.get", { id: state.project.id }, { participant: "human" }) as ProjectState;
  expect(got.branch).toBe("feature/x");
});

test("the Open a design folder form lays out as a row, so its field uses the dialog's width", () => {
  const css = require("node:fs").readFileSync("app/src/screens/canvas/canvas.css", "utf8") as string;
  // The global `form { flex-direction: column }` would otherwise stack it and, with align-items: flex-end, push it to the right.
  expect(css).toMatch(/\.cv-open-folder \{[^}]*flex-direction: row/);
});

// The geometry itself is measured in a real browser: test/app-canvas-toolbar-browser.test.ts (no control cut off or under the panel).
test("the canvas toolbar's caption gives way, the view's name keeps room for a short label, and a selected board or the built-screen row moves controls into View earlier", () => {
  const css = require("node:fs").readFileSync("app/src/screens/canvas/canvas.css", "utf8") as string;
  expect(css).toMatch(/\.cv-toolbar__view > code \{[^}]*min-width: var\(--size-32\);[^}]*text-overflow: ellipsis/);
  expect(css).toMatch(/\.cv-toolbar__view > \.cv-toolbar__caption \{ flex-shrink: 1; \}|\.cv-toolbar__view > \.cv-toolbar__caption/);
  expect(css).toContain(".cv-toolbar--board .cv-toolbar__wide { display: none; }");
  expect(css).toContain(".cv-toolbar--built .cv-toolbar__wide { display: none; }");
  const page = require("node:fs").readFileSync("app/src/screens/canvas/CanvasPage.tsx", "utf8") as string;
  expect(page).toContain("cv-toolbar cv-toolbar--built");
});

test("an export opened through a symlinked path keeps a relative path inside its checkout", async () => {
  const base = realpathSync(tmpDir());
  const repo = join(base, "repo");
  mkdirSync(join(repo, "designs"), { recursive: true });
  cpSync(FIXTURE, join(repo, "designs", "shell"), { recursive: true });
  git(repo, "init", "-q", "-b", "main");
  git(repo, "add", ".");
  git(repo, "commit", "-q", "-m", "init");
  const link = join(base, "link");
  symlinkSync(repo, link);
  const place = projectPlace(join(link, "designs", "shell"));
  expect(place.relPath).toBe("designs/shell");
  expect(place.root).toBe(join(repo, "designs", "shell"));
});
