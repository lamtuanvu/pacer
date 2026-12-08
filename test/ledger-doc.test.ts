import { expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync, cpSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { LEDGER_DIR, LEDGER_DOC, loadAreas, renderLedgerDoc } from "../scripts/ledger-doc";

test("docs/testing/m2-ledger.md matches the area files: run `bun run ledger:doc`", () => {
  const current = readFileSync(LEDGER_DOC, "utf8");
  expect(renderLedgerDoc(current, loadAreas())).toBe(current);
});

test("totals and the Selective list equal what the tables imply", () => {
  const ops = loadAreas();
  const doc = readFileSync(LEDGER_DOC, "utf8");
  const selective = ops.filter(o => o.status === "selective").map(o => o.name);
  const native = ops.filter(o => o.status !== "forwarded").length;
  expect(doc).toContain(`Total native: **${native}** of ${ops.length}`);
  expect(doc).toContain(`Selective: **${selective.length}**.`);
  expect(doc).toContain(`Selective operations: ${selective.map(n => `\`${n}\``).join(", ")}.`);
  expect(doc).toContain(`Total forwarded: **${ops.length - native}**.`);
  expect(new Set(ops.map(o => o.name)).size).toBe(ops.length);
});

test("a status change in one area file changes only that area's row, the totals and the list", () => {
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
    expect(changed.length).toBe(3);
    const rows = changed.filter(([a]) => a.startsWith("| "));
    expect(rows.length).toBe(1);
    expect(rows[0]![0]).toContain("`mode.release`");
    expect(rows[0]![1]).toContain("`mode.release`");
    expect(rows[0]![1]).toContain("selective");
    expect(changed.filter(([a]) => a.startsWith("Total native:")).length).toBe(1);
    expect(changed.filter(([a]) => a.startsWith("Selective operations:")).length).toBe(1);
    expect(after.join("\n")).toContain("`mode.release`");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
