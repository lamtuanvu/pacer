// `pacer repo add|list`: register a git repository by path, as starting a task in it would, so pickers list it.
import { expect, test } from "bun:test";
import { mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { repoCmd } from "../src/commands/repo";
import { listRepos } from "../src/core/repos";
import { fakeCtx, realRun } from "./helpers";

const gitRepo = (root: string) => {
  mkdirSync(root, { recursive: true });
  Bun.spawnSync(["sh", "-c", "git init -q -b main && git -c user.email=t@t -c user.name=t commit -q --allow-empty -m init"], { cwd: root });
  return root;
};

test("pacer repo add registers a git repository, and pacer repo list shows it", async () => {
  const ctx = fakeCtx({ run: realRun });
  const repo = gitRepo(join(ctx.home, "notes-app"));
  const added = await repoCmd(["add", repo], ctx);
  expect(added.code).toBe(0);
  expect(added.out).toContain("Added notes-app");
  expect(listRepos(ctx).some(r => r.path === realpathSync(repo))).toBe(true);
  const listed = await repoCmd(["list", "--json"], ctx);
  expect(JSON.parse(listed.out).map((r: { path: string }) => r.path)).toContain(realpathSync(repo));
});

test("pacer repo add refuses a missing folder, a folder outside git and a bad call, in plain words", async () => {
  const ctx = fakeCtx({ run: realRun });
  mkdirSync(join(ctx.home, "plain"), { recursive: true });
  writeFileSync(join(ctx.home, "plain", "a.txt"), "x");
  const plain = await repoCmd(["add", join(ctx.home, "plain")], ctx);
  expect(plain.code).toBe(2);
  expect(plain.err).toContain("not a git repository");
  const missing = await repoCmd(["add", join(ctx.home, "gone")], ctx);
  expect(missing.code).toBe(2);
  expect(missing.err).toContain("does not exist");
  expect((await repoCmd(["add"], ctx)).err).toContain("usage: pacer repo");
});
