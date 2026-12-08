import { expect, test } from "bun:test";
import { existsSync, mkdirSync, readdirSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { callOp, parseOpParams } from "../src/api/ops";
import { fakeCtx, tmpDir } from "./helpers";

// Main checked absolute paths with node:path isAbsolute inside the op schema. The package schema is only a
// portable pre-check (it also accepts Windows forms), so the service must still apply the platform rule.
const PID = "cnv_aaaaaaaaaa";
const FORMS: Array<[string, boolean]> = [
  ["", false], ["rel/x", false], ["./x", false], ["~", false], ["~/x", false], ["c:x", false], ["C:", false],
  ["C:\\x", false], ["C:/x", false], ["\\\\srv\\share", false], ["/abs", true], ["//srv/x", true],
];
const OPS: Array<[string, (p: string) => Record<string, unknown>]> = [
  ["canvas.project.open", path => ({ path })],
  ["canvas.project.create", path => ({ path, name: "N" })],
  ["canvas.project.export", out => ({ id: PID, out })],
];

for (const [name, mk] of OPS) {
  test(`${name}: absolute-path rule equals the platform's isAbsolute`, () => {
    const ctx = fakeCtx();
    for (const [p, ok] of FORMS) {
      if (ok) expect(() => parseOpParams(ctx, name, mk(p))).not.toThrow();
      else expect(() => parseOpParams(ctx, name, mk(p))).toThrow(/invalid_input|must be an absolute path|String must contain|too_small|Too small/i);
    }
    for (const p of ["C:\\x", "C:/x", "\\\\srv\\share", "rel/x"]) {
      try { parseOpParams(ctx, name, mk(p)); throw new Error("accepted"); } catch (e) {
        expect((e as { code?: string }).code).toBe("invalid_input");
        expect(String((e as Error).message)).toContain("must be an absolute path");
      }
    }
  });
}

test("rejected Windows-form paths create nothing under the working directory", async () => {
  const cwd = realpathSync(tmpDir());
  const before = process.cwd();
  process.chdir(cwd);
  try {
    const ctx = fakeCtx();
    for (const p of ["C:\\x", "C:/x", "\\\\srv\\share", "c:x", "rel/x"]) {
      await expect(callOp(ctx, "canvas.project.create", { path: p, name: "N" }, { participant: "human" })).rejects.toMatchObject({ code: "invalid_input" });
      const out = join(cwd, "o");
      mkdirSync(out, { recursive: true });
      await expect(callOp(ctx, "canvas.project.export", { id: PID, out: p }, { participant: "human" })).rejects.toMatchObject({ code: "invalid_input" });
    }
    expect(readdirSync(cwd).filter(e => e !== "o")).toEqual([]);
    expect(existsSync(join(cwd, "C:\\x"))).toBe(false);
  } finally { process.chdir(before); }
});
