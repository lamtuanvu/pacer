import { expect, test } from "bun:test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";

// Import rule (ADR 0030 §6): nothing under app/ or packages/view-model/ — except the one
// presentation module — reads the deprecated raw reading, imports the raw usage types,
// or defines a usage freshness constant of its own.

const ROOTS = ["app/src", "packages/view-model/src"];
// freshness.ts owns the raw types and the staleness caps; it sat outside these roots at src/usage/.
const ALLOWED = new Set(["packages/view-model/src/usage.ts", "packages/view-model/src/usage/freshness.ts"]);

function walk(dir: string, into: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    const path = join(dir, entry);
    if (statSync(path).isDirectory()) walk(path, into);
    else if (/\.(ts|tsx)$/.test(entry)) into.push(path);
  }
  return into;
}

const files = ROOTS.flatMap(root => walk(root)).map(path => ({ path: relative(".", path).replaceAll("\\", "/"), text: readFileSync(path, "utf8") }))
  .filter(file => !/\.(test|stories)\.[tj]sx?$/.test(file.path) && !ALLOWED.has(file.path));

test("no app or view-model file reads the deprecated raw usage reading", () => {
  const offenders = files.filter(file => /\.usageReading\b|usageReading\?*:|\busageReading\b(?!\()/.test(file.text));
  expect(offenders.map(f => f.path)).toEqual([]);
});

test("no app or view-model file imports the raw usage types", () => {
  const offenders = files.filter(file =>
    /import\b[^;]*\b(UsageReading|UsageWindow)\b/.test(file.text)
    || /import type \{[^}]*\b(UsageReading|UsageWindow)\b/.test(file.text));
  expect(offenders.map(f => f.path)).toEqual([]);
});

test("usage freshness constants live only in src/usage/freshness.ts and the presentation module", () => {
  const offenders = files.filter(file =>
    // Usage staleness caps; calendar-day duration math (7 * 86400 for a week) is not a freshness rule.
    /(?:stale|historical|fresh|observedAt|capturedAt|freshness|usage)[^\n]*\b(7200|21600|86400)\b/.test(file.text)
    || /\b(7200|21600)\b/.test(file.text));
  expect(offenders.map(f => f.path)).toEqual([]);
});

test("resets and capture ages are formatted by the shared clock helpers, not toLocaleString or ago", () => {
  const offenders = files.filter(file =>
    // toLocaleDateString/toLocaleString formatting a reset or an "until" — the one reset
    // format is resetWords/clockParts; ago(capturedAt) bypasses freshnessWords.
    /\.toLocale(?:Date)?String\([^)]*(?:resetsAt|until|capturedAt)/.test(file.text)
    || /\bago\(\s*(?:[a-zA-Z_$][\w$]*\.)?capturedAt\b/.test(file.text));
  expect(offenders.map(f => f.path)).toEqual([]);
});
