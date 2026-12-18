// The checks as a whole: pure and sorted, bounded on hostile boards and large reports, and wired to the tool and to canvas.check.
import { expect, test } from "bun:test";
import { mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import type { HostClient } from "@pacer/plugin";
import { checkBoard, checkBoardReports, FINDINGS_MAX, parseHtml, PER_RULE_MAX, readReport } from "../plugins/pacer-design/checks";
import { handlers } from "../plugins/pacer-design";
import { prepare, type Reader } from "../plugins/pacer-design/tools/check";
import { starterFiles } from "../plugins/pacer-design/system/rules";
import { createTrees } from "../packages/plugin-sdk/src/trees";
import { board, el, PAGE, report, run, tokens } from "./fixtures/design/check-helpers";
import { tmpDir } from "./helpers";

const sorted = (f: { rule: string; selector?: string }[]) => f.every((x, i) => i === 0 || `${f[i - 1]!.rule}\0${f[i - 1]!.selector ?? ""}` <= `${x.rule}\0${x.selector ?? ""}`);

test("the check is pure over (boardHtml, tokens, report) and its findings are sorted by rule, then selector", () => {
  const html = '<p style="color:#ff00aa" id="z">x</p><img id="a" src="https://x/y.png"><button id="m"></button>';
  const elements = [el({ selector: "#z", text: "x", color: "rgb(255, 0, 170)" }), el({ selector: "#m", tag: "button", focusable: true }), el({ selector: "#a", tag: "img", role: "img" })];
  const a = checkBoard(html, tokens, report(elements)), b = checkBoard(html, tokens, report([...elements].reverse()));
  expect(b).toEqual(a);
  expect(checkBoard(html, tokens, report(elements))).toEqual(a);
  expect(sorted(a)).toBe(true);
  expect(a.map(f => f.rule)).toEqual([...a.map(f => f.rule)].sort());
  expect(Object.isFrozen(tokens)).toBe(false);
});

test("a board with no design system gets only the rules that need none", () => {
  const rules = new Set(checkBoard(PAGE, null, null).map(f => f.rule));
  expect([...rules]).toEqual(["render.unverified"]);
});

test("the largest fixture (5000 elements, 1.5 MB of markup) is checked in under 2 s", () => {
  const rows = Array.from({ length: 5000 }, (_, i) => `<div class="row" id="r${i}" style="padding:8px;color:#18181b"><span>Row ${i} with some text to read</span><a href="b${i % 7}.html">go</a><img src="a${i % 9}.png" alt="x"></div>`);
  const html = `<!doctype html><html><head><style>${".a{color:#18181b}\n".repeat(2000)}</style></head><body>${rows.join("\n")}</body></html>`;
  const elements = rows.map((_, i) => el({ selector: `#r${i}`, text: `Row ${i}`, rect: { x: 0, y: i * 20, w: 400, h: 20 }, background: i % 3 ? "rgb(245, 245, 247)" : "rgba(0, 0, 0, 0)" }));
  const started = performance.now();
  const findings = checkBoardReports(html, tokens, [{ report: report(elements), viewport: "desktop" }, { report: report(elements, { theme: "dark" }) }], { boardFile: "a.html", boardFiles: new Set(["a.html"]), exists: () => true });
  expect(performance.now() - started).toBeLessThan(2000);
  expect(findings.length).toBeLessThanOrEqual(FINDINGS_MAX);
  // Per rule at most PER_RULE_MAX findings and one more that counts the rest.
  const perRule = new Map<string, number>();
  for (const f of findings) perRule.set(f.rule, (perRule.get(f.rule) ?? 0) + 1);
  expect(Math.max(...perRule.values())).toBeLessThanOrEqual(PER_RULE_MAX + 1);
});

test("hostile boards stay linear: no backtracking on long runs, huge attributes or deep nesting", () => {
  const big = (n: number, s: string) => s.repeat(n);
  const boards = [
    big(1_000_000, "<"), big(200_000, "<a b="), `<a href="${big(1_500_000, "x")}`, `<div style="${big(500_000, "color:#fff;")}">`,
    big(150_000, "<div>"), big(100_000, "<div><span>") + big(100_000, "</p>"), `<style>${big(300_000, "url(")}</style>`, `<style>${big(300_000, "@import ")}</style>`,
    `<p style="color:${big(100_000, "rgb(")}">`, big(100_000, "<!--"), big(100_000, "&#"), `<style>${big(400_000, "\\6")}</style>`, `<div style="${big(300_000, "var(")}">`,
    big(60_000, '<img src="http://') , `<p id="a" ${big(100_000, "x ")}>`, big(50_000, "<p>a<li>b<td>c<tr>"),
  ];
  for (const html of boards) {
    const started = performance.now();
    const findings = checkBoard(html, tokens, null);
    expect(performance.now() - started).toBeLessThan(2000);
    expect(findings.length).toBeLessThanOrEqual(FINDINGS_MAX);
  }
  const noted = checkBoard(big(30_000, "<i>"), tokens, null);
  expect(noted.some(f => f.rule === "check.limits" && f.severity === "info")).toBe(true);
});

test("a 2 MB hostile board is checked in under 2 s, including reading its files", async () => {
  const big = (n: number, s: string) => s.repeat(n);
  const files: Record<string, string> = { "system/tokens.json": "{}", "system/a.css": big(60_000, "url(") + big(20_000, "@import ") };
  const reader: Reader = { read: async p => files[p] ?? null, list: async () => [{ name: "a.css", kind: "file" }] };
  const boards = [
    big(400, `<p style="${big(1000, "url(")}">`), // 1.6 MB of repeated url( in style attributes (was quadratic)
    `<link rel="stylesheet" href="system/a.css">` + big(40_000, '<img src="x.png" style="background:url(a.png)">'),
    big(2_000_000 / 30, '<i style="color:#fff;color:rgb('),
    big(20_000, '<a href="b.html" style="@import url(\\68 ttp://x)">'),
    `<style>${big(250_000, "@import url(")}</style>`,
    big(100_000, "<img alt=\"\" src=\"a.png\" ") ,
  ];
  for (const html of boards) {
    const started = performance.now();
    const { tokens: t, ctx } = await prepare(reader, "a.html", html);
    checkBoardReports(html, t ?? tokens, [], { ...ctx, boardFiles: new Set(["a.html"]) });
    expect(performance.now() - started).toBeLessThan(2000);
  }
});

test("an unreadable design system is a sorted info finding, and a huge attribute name is dropped", async () => {
  const reader: Reader = { read: async p => (p === "system/tokens.json" ? "{ nope" : null), list: async () => [] };
  const html = '<img id="a" src="https://x/y.png"><a href="gone.html">x</a>';
  const { tokens: t, note, ctx } = await prepare(reader, "a.html", html);
  expect(t).toBeNull();
  expect(note).toMatchObject({ rule: "check.system", severity: "info" });
  const found = checkBoardReports(html, t, [], { ...ctx, boardFiles: new Set(["a.html"]) });
  expect(found.map(f => f.rule)).toEqual([...found.map(f => f.rule)].sort());
  expect(found.map(f => f.rule)).toContain("check.system");
  const doc = parseHtml(`<p ${"x".repeat(1_900_000)}="1" id="k">`);
  expect(Object.keys(doc.nodes.find(n => n.tag === "p")!.attrs)).toEqual(["id"]);
});

test("a hostile report is read field by field and never trusted", () => {
  expect(readReport(null)).toBeNull();
  expect(readReport({ v: 2, elements: [] })).toBeNull();
  const forged = readReport({ v: 1, theme: "dark", elements: [{ rect: { x: "a" }, selector: 5, radius: "no", __proto__: { x: 1 } }, "str", null, { rect: { x: 1, y: 2, w: 3, h: 4 }, text: "t".repeat(9999), fontSize: "NaN" }] })!;
  expect(forged.elements).toHaveLength(2);
  expect(forged.elements[1]!.text).toHaveLength(200);
  expect(forged.elements[1]!.fontSize).toBe(0);
  expect(readReport({ v: 1, elements: Array.from({ length: 5001 }, () => ({ rect: {} })) })).toMatchObject({ truncated: true });
  expect(() => run(PAGE, forged)).not.toThrow();
});

// ---- the tool and canvas.check through the plugin's own handlers ----

const writeAll = (root: string, files: Record<string, string>) => { for (const [p, t] of Object.entries(files)) { mkdirSync(dirname(join(root, p)), { recursive: true }); writeFileSync(join(root, p), t); } };

function projectFolder() {
  const root = join(tmpDir(), "design");
  const system = Object.fromEntries(Object.entries(starterFiles()).map(([p, t]) => [`system/${p}`, t]));
  writeAll(root, {
    "canvas.json": JSON.stringify({ v: 1, name: "P", kind: "design", boards: [{ id: "home", file: "home.html" }, { id: "other", file: "other.html" }], system: { source: "ds", sourceHash: "old" } }),
    ...system,
    "system/components/components.css": readFileSync(board("components-remote.css"), "utf8") + system["system/components/components.css"],
    "home.html": '<!doctype html><html><head><title>h</title><link id="cmp" rel="stylesheet" href="system/components/components.css"><link id="gone" rel="stylesheet" href="system/missing.css"></head><body><a href="other.html">o</a><a href="missing.html">m</a><img src="gone.png" alt="x"></body></html>',
    "other.html": '<!doctype html><html><head><title>o</title><link rel="stylesheet" href="system/tokens.css"></head><body><p>fine</p></body></html>',
  });
  return root;
}

/** A host client over folders: the tree calls the SDK makes, answered from disk. */
function fakeHost(trees: { name: string; path: string; mode: "read" | "read-write" }[], granted: string[]): HostClient {
  const dirOf = (tree: string, path: string) => join(trees[Number(tree)]!.path, path);
  const call = async (method: string, params: any): Promise<any> => {
    if (method === "capability.fs.tree.roots") return { trees: trees.map((t, i) => ({ tree: String(i), ...t })) };
    if (method === "capability.fs.tree.list") {
      const dir = dirOf(params.tree, params.path);
      let names: string[] = [];
      try { names = readdirSync(dir); } catch { throw Object.assign(new Error("not found"), { code: "not_found" }); }
      return { entries: names.map(name => ({ name, kind: statSync(join(dir, name)).isDirectory() ? "directory" : "file" })), skipped: 0 };
    }
    if (method === "capability.fs.tree.read") {
      let bytes: Buffer;
      try { bytes = readFileSync(dirOf(params.tree, params.path)); } catch { throw Object.assign(new Error("not found"), { code: "not_found" }); }
      return { base64: bytes.subarray(params.offset, params.offset + params.length).toString("base64"), size: bytes.length, mtimeMs: 1 };
    }
    if (method === "capability.fs.read") {
      if (!granted.includes(params.path)) throw new Error("capability_denied");
      return { text: readFileSync(params.path, "utf8") };
    }
    throw new Error(`unexpected ${method}`);
  };
  return { trees: createTrees(call), call } as unknown as HostClient;
}

test("the check tool runs the real checks on every board and on one, with no renderer", async () => {
  const root = projectFolder();
  const host = fakeHost([{ name: "project-p-1", path: root, mode: "read-write" }], []);
  const tool = async (input: object) => { const r = await (handlers["mcpTool.call"] as any)({ name: "check", input, caller: { kind: "planner" } }, host, new AbortController().signal); return { isError: r.isError, json: r.isError ? r.content[0].text : JSON.parse(r.content[0].text) }; };
  const all = await tool({ project: "p_1" });
  expect(all.isError).toBe(false);
  const home = all.json.boards.find((b: any) => b.board === "home");
  const rules = (b: any) => b.findings.map((f: any) => `${f.rule}:${f.severity}`);
  expect(rules(home)).toEqual(expect.arrayContaining(["network.reference:block", "link.board:block", "asset.missing:block", "render.unverified:block"]));
  expect(home.findings.find((f: any) => f.rule === "network.reference").selector).toBe("#cmp");
  expect(rules(all.json.boards.find((b: any) => b.board === "other"))).toEqual(["render.unverified:block"]);
  expect(all.json.notes.join(" ")).toContain("system.stale was not checked");
  const one = await tool({ project: "p_1", board: "other" });
  expect(one.json.boards).toHaveLength(1);
  expect((await tool({ project: "p_1", board: "nope" })).isError).toBe(true);
});

test("canvas.check reads the board, its index, every referenced file and its reports through granted trees only", async () => {
  const root = projectFolder();
  const reportDir = tmpDir(), reportPath = join(reportDir, "0-light.json");
  writeFileSync(reportPath, JSON.stringify(report([el({ selector: "#b", tag: "button", focusable: true }), el({ text: "x", color: "rgb(150,150,150)", background: "rgb(255,255,255)", selector: "#low" })])));
  const host = fakeHost([{ name: "project", path: root, mode: "read" }, { name: "reports", path: reportDir, mode: "read" }], []);
  const params = { project: { id: "p_1", name: "P", kind: "design" }, board: { id: "home", file: "home.html" }, hash: "h", projectPath: root, boardPath: join(root, "home.html"), assetsPath: null, reports: [{ path: reportPath, viewport: "desktop", theme: "light" }] };
  const ask = (over: object = {}, h = host) => (handlers["canvas.check"] as any)({ ...params, ...over }, h, new AbortController().signal) as Promise<{ findings: { rule: string; severity: string; message: string; theme?: string; viewport?: string }[] }>;
  const result = await ask();
  const rules = result.findings.map(f => f.rule);
  expect(rules).toEqual(expect.arrayContaining(["network.reference", "a11y.name", "a11y.contrast", "link.board", "asset.missing"]));
  // These two gate `ready`: a board with a broken board link or a missing file anywhere in the project.
  expect(result.findings.filter(f => f.rule === "link.board")).toMatchObject([{ severity: "block", message: expect.stringContaining("missing.html") }]);
  expect(result.findings.filter(f => f.rule === "asset.missing").map(f => f.message).join(" ")).toContain("gone.png");
  expect(result.findings.filter(f => f.rule === "asset.missing")).toHaveLength(2);
  expect(rules).not.toContain("design.checks-unavailable");
  // The host owns "no renderer" and "report truncated".
  expect(rules).not.toContain("render.unverified");
  expect(result.findings.find(f => f.rule === "a11y.name")).toMatchObject({ severity: "block", theme: "light", viewport: "desktop" });
  expect(result.findings.length).toBeLessThanOrEqual(200);
  expect((await ask({ reports: [] })).findings.map(f => f.rule)).not.toContain("render.unverified");
  // A report the plugin was given and cannot read is said.
  expect((await ask({ reports: [{ ...params.reports[0]!, path: join(reportDir, "nope.json") }] })).findings.find(f => f.rule === "render.unverified")).toMatchObject({ severity: "block" });
  // An unreadable board is a failed check, never a clean one.
  await expect(ask({ board: { id: "x", file: "nope.html" } })).rejects.toThrow();
  // Without a project tree there is nothing to check with.
  await expect(ask({}, fakeHost([], []))).rejects.toThrow();
});
