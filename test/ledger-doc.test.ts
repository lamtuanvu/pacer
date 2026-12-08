import { expect, test } from "bun:test";
import { mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync, cpSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { LEDGER_DIR, LEDGER_DOC, computeTotals, loadAreas, renderLedgerDoc } from "../scripts/ledger-doc";

test("docs/testing/m2-ledger.md matches the area files: run `bun run ledger:doc`", () => {
  const current = readFileSync(LEDGER_DOC, "utf8");
  expect(renderLedgerDoc(current, loadAreas())).toBe(current);
});

function areaFiles(): { area: string; operations: { name: string; status: string }[] }[] {
  return readdirSync(LEDGER_DIR).filter(f => f.endsWith(".json")).sort()
    .map(f => JSON.parse(readFileSync(join(LEDGER_DIR, f), "utf8")));
}

test("the document stores no totals or Selective list, and --totals --json matches the area files", () => {
  const doc = readFileSync(LEDGER_DOC, "utf8");
  expect(doc).not.toMatch(/^Total native:/m);
  expect(doc).not.toMatch(/^Selective operations:/m);
  expect(doc).not.toMatch(/^Total forwarded:/m);

  const all = areaFiles().flatMap(a => a.operations);
  const selective = all.filter(o => o.status === "selective").map(o => o.name).sort();
  const forwarded = all.filter(o => o.status === "forwarded").length;
  const run = Bun.spawnSync(["bun", "scripts/ledger-doc.ts", "--totals", "--json"], { cwd: join(LEDGER_DIR, "..", "..", "..") });
  expect(run.exitCode).toBe(0);
  expect(JSON.parse(run.stdout.toString())).toEqual({
    native: all.length - forwarded,
    selective: selective.length,
    forwarded,
    total: all.length,
    selectiveOps: selective,
  });
  expect(computeTotals(loadAreas()).selectiveOps).toEqual(selective);
  expect(new Set(all.map(o => o.name)).size).toBe(all.length);
});

function withAreaDir(mutate: (dir: string) => void): string {
  const dir = mkdtempSync(join(tmpdir(), "ledger-doc-"));
  try {
    cpSync(LEDGER_DIR, dir, { recursive: true });
    mutate(dir);
    return "ok";
  } catch (error) {
    return (error as Error).message;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

function appendOp(dir: string, file: string, op: object): void {
  const path = join(dir, file);
  const data = JSON.parse(readFileSync(path, "utf8")) as { operations: object[] };
  data.operations.push(op);
  writeFileSync(path, JSON.stringify(data, null, 2) + "\n");
}

test("a duplicate operation name is rejected, and so is the same name filed under another area", () => {
  const dup = withAreaDir(dir => {
    appendOp(dir, "account.json", { name: "account.add", status: "forwarded", reason: "dup" });
    loadAreas(dir);
  });
  expect(dup).toContain("account.add is already listed");
  const across = withAreaDir(dir => {
    appendOp(dir, "agent.json", { name: "account.add", status: "forwarded", reason: "dup" });
    loadAreas(dir);
  });
  expect(across).toContain("account.add does not belong to area agent");
});

test("an operation filed in the wrong area file is rejected", () => {
  const message = withAreaDir(dir => {
    appendOp(dir, "agent.json", { name: "mode.newop", status: "forwarded", reason: "misfiled" });
    loadAreas(dir);
  });
  expect(message).toContain("does not belong to area agent");
});

test("a duplicate END marker is rejected", () => {
  const doc = readFileSync(LEDGER_DOC, "utf8");
  const end = "<!-- END GENERATED: operations -->";
  expect(() => renderLedgerDoc(doc.replace(end, end + "\n" + end), loadAreas())).toThrow("exactly one");
});

test("a status change in one area file changes only that area's row", () => {
  const dir = mkdtempSync(join(tmpdir(), "ledger-doc-"));
  try {
    cpSync(LEDGER_DIR, dir, { recursive: true });
    const file = join(dir, "mode.json");
    const data = JSON.parse(readFileSync(file, "utf8")) as { operations: { name: string; status: string; route?: string }[] };
    const target = data.operations.find(o => o.name === "mode.release")!;
    expect(target.status).toBe("native");
    target.status = "selective";
    delete target.route;
    writeFileSync(file, JSON.stringify(data, null, 2) + "\n");

    const before = readFileSync(LEDGER_DOC, "utf8").split("\n");
    const after = renderLedgerDoc(before.join("\n"), loadAreas(dir)).split("\n");
    expect(after.length).toBe(before.length);
    const changed = after.map((line, i) => [before[i]!, line] as const).filter(([a, b]) => a !== b);
    expect(changed.length).toBe(1);
    expect(changed[0]![0]).toContain("`mode.release`");
    expect(changed[0]![1]).toContain("selective");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
