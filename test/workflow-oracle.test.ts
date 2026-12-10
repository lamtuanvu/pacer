import { expect, test } from "bun:test";

// The Rust workflow crate (crates/workflow) is held to what this TypeScript validator answers
// and to the schema this TypeScript store creates. Both fixtures are generated from the
// TypeScript code; these checks fail when the code changes and the fixtures were not regenerated.
async function check(script: string): Promise<{ code: number; out: string }> {
  const proc = Bun.spawn(["bun", "run", script, "--check"], { stdout: "pipe", stderr: "pipe" });
  const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
  return { code: await proc.exited, out: out + err };
}

test("the Rust validation corpus matches the TypeScript validator", async () => {
  const r = await check("crates/workflow/tests/oracle/corpus.ts");
  expect(r.out).not.toContain("differs");
  expect(r.code).toBe(0);
}, 120_000);

test("the Rust schema pin matches the TypeScript workflow tables", async () => {
  const r = await check("crates/workflow/tests/oracle/schema-pin.ts");
  expect(r.out).not.toContain("differs");
  expect(r.code).toBe(0);
}, 60_000);
