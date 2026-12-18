// handoff: the pure parts (point selection, the acceptance file, the brief) and the tool through granted trees.
import { expect, test } from "bun:test";
import { briefMarkdown } from "../plugins/pacer-design/handoff/brief";
import { acceptFile, parseAccept, staleBy } from "../plugins/pacer-design/handoff/accept";
import { selectPoints } from "../plugins/pacer-design/handoff/select";
import { el, report, tokens } from "./fixtures/design/check-helpers";

const page = [
  el({ selector: "html > body", tag: "body", rect: { x: 0, y: 0, w: 1440, h: 900 } }),
  el({ selector: "#top", tag: "header", rect: { x: 0, y: 0, w: 1440, h: 64 }, background: "rgb(245, 245, 247)", padding: [0, 16, 0, 16], gap: 8 }),
  el({ selector: "#title", tag: "h1", text: "Welcome back", fontSize: 24, fontWeight: 600, lineHeight: 32 }),
  el({ selector: "#count", tag: "span", text: "12 items" }),
  el({ selector: "#go", tag: "button", text: "Go", focusable: true, role: "button", background: "rgb(29, 78, 216)", color: "rgb(255, 255, 255)", radius: [8, 8, 8, 8] }),
  el({ selector: "#decor", tag: "div" }),
];

test("selectPoints keeps text, interactive and region elements in document order, with tokens and sizes", () => {
  const points = selectPoints(report(page), tokens);
  expect(points.map(p => p.selector)).toEqual(["#top", "#title", "#count", "#go"]);
  const go = points.find(p => p.selector === "#go")!;
  expect(go.expect).toMatchObject({ background: "#1d4ed8", color: "#ffffff", radius: [8, 8, 8, 8], fontSize: 14, fontWeight: 400, width: 200, height: 24 });
  expect(go.tokens).toEqual(expect.arrayContaining(["color.primary", "color.on-primary", "radius.8", "fontSize.14"]));
  expect(points.find(p => p.selector === "#top")!.expect).toMatchObject({ gap: 8, padding: [0, 16, 0, 16] });
  // A transparent background is not an expectation.
  expect(go.expect.background).toBeDefined();
  expect(points.find(p => p.selector === "#title")!.expect.background).toBeUndefined();
  expect(new Set(points.map(p => p.key)).size).toBe(points.length);
});

test("text defaults to any when it contains digits and to the literal snippet otherwise", () => {
  const points = selectPoints(report(page), tokens);
  expect(points.find(p => p.selector === "#count")!.text).toBe("any");
  expect(points.find(p => p.selector === "#title")!.text).toBe("Welcome back");
});

test("at most 80 points; interactive elements are kept first and the rest stay in document order", () => {
  const many = [
    ...Array.from({ length: 100 }, (_, i) => el({ selector: `#t${i}`, tag: "p", text: `line ${String.fromCharCode(97 + (i % 26))}${i}x` })),
    ...Array.from({ length: 5 }, (_, i) => el({ selector: `#b${i}`, tag: "button", text: "ok", focusable: true, role: "button" })),
  ];
  const points = selectPoints(report(many), tokens);
  expect(points).toHaveLength(80);
  for (let i = 0; i < 5; i++) expect(points.map(p => p.selector)).toContain(`#b${i}`);
  const order = points.map(p => many.findIndex(e => e.selector === p.selector));
  expect(order).toEqual([...order].sort((a, b) => a - b));
  expect(selectPoints(report(many), tokens, 3)).toHaveLength(3);
});

test("selectPoints is deterministic", () => {
  expect(JSON.stringify(selectPoints(report(page), tokens))).toBe(JSON.stringify(selectPoints(report(page), tokens)));
});

test("the accept file records the board hash and is stale once the board changes", () => {
  const points = selectPoints(report(page), tokens);
  const file = acceptFile({ board: "home", hash: "h1", viewport: { w: 1440, h: 900 }, theme: "light", points });
  expect(file).toMatchObject({ v: 1, board: "home", hash: "h1" });
  expect(staleBy(file, "h1")).toBe(false);
  expect(staleBy(file, "h2")).toBe(true);
  expect(parseAccept(JSON.stringify(file))).toEqual(file);
  expect(parseAccept("{}")).toBeNull();
  expect(parseAccept("nope")).toBeNull();
});

test("the brief names the board, tokens, components, accept file and verify, and no machine path", () => {
  const accept = acceptFile({ board: "home", hash: "h1", viewport: { w: 1440, h: 900 }, theme: "light", points: selectPoints(report(page), tokens) });
  const md = briefMarkdown({ name: "Shop" }, { id: "home", file: "boards/home.html", title: "Home" }, accept, { rulesPath: "system/RULES.md", tokensPath: "system/tokens.json" }, ["button", "card"]);
  for (const part of ["Shop", "Home", "boards/home.html", "system/tokens.json", "system/RULES.md", "handoff/home.accept.json", "verify", "button", "card", "color.primary"]) expect(md).toContain(part);
  expect(md).not.toMatch(/\/Users\/|\/Volumes\/|\/home\/|[A-Z]:\\/);
});

// ---- the tool, through an in-memory tree client (the trees a host grants) ----
import { createHash } from "node:crypto";
import type { HostClient } from "@pacer/plugin";
import { handlers, inputOfArgv } from "../plugins/pacer-design";
import { serializeTokens } from "../plugins/pacer-design/system/tokens";

const PROJECT = "cnv_abcdefghij";
const BOARD_HTML = "<!doctype html><title>Home</title><h1>Welcome back</h1>";
const sha = (text: string) => createHash("sha256").update(text).digest("hex");

/** `approvals`: board id to approved hash as the service holds it; null grants no approval records. Boards are approved by default. */
function fake(files: Record<string, string>, reports: Record<string, string> | null = {}, approvals: Record<string, string> | null = { home: sha(BOARD_HTML) }) {
  const store = { project: { ...files }, reports: { ...(reports ?? {}) }, approvals: approvals === null ? {} : { "approvals.json": JSON.stringify({ v: 1, project: PROJECT, approvals }) } } as Record<string, Record<string, string>>;
  const roots = [{ tree: "t-project", name: "project-cnv-abcdefghij", path: "/p", mode: "read-write" as const }, ...(reports === null ? [] : [{ tree: "t-reports", name: "reports", path: "/r", mode: "read" as const }]), ...(approvals === null ? [] : [{ tree: "t-approvals", name: "approvals", path: "/a", mode: "read" as const }])];
  const of = (tree: string) => store[tree.slice(2)]!;
  const host = {
    trees: {
      roots: async () => roots,
      list: async (tree: string, path = "") => {
        const prefix = path ? `${path}/` : "";
        const names = new Map<string, "file" | "directory">();
        for (const f of Object.keys(of(tree))) if (f.startsWith(prefix)) { const rest = f.slice(prefix.length); names.set(rest.split("/")[0]!, rest.includes("/") ? "directory" : "file"); }
        if (path && !names.size) throw new Error("not_found");
        return { entries: [...names].map(([name, kind]) => ({ name, kind })), skipped: 0 };
      },
      read: async (tree: string, path: string) => { const t = of(tree)[path]; if (t === undefined) throw new Error("not_found"); return new TextEncoder().encode(t); },
      write: async (tree: string, path: string, content: string | Uint8Array) => { of(tree)[path] = typeof content === "string" ? content : new TextDecoder().decode(content); },
    },
  } as unknown as HostClient;
  return { host, store };
}
const index = (status: string, extra: object = {}) => JSON.stringify({ v: 1, name: "Shop", kind: "design", boards: [{ id: "home", file: "boards/home.html", title: "Home", x: 0, y: 0, w: 1440, h: 900, status, ...extra }] });
const tokenFile = JSON.stringify(serializeTokens(tokens));
const base = (status = "approved", html = BOARD_HTML) => ({ "canvas.json": index(status), "boards/home.html": html, "system/tokens.json": tokenFile, "system/components/card.html": "<div class=card></div>" });
const rep = (hash: string, over: object = {}) => JSON.stringify({ ...report(page, { board: "home", hash }), ...over });
async function call(host: HostClient, input: Record<string, unknown>) {
  const out = await (handlers["mcpTool.call"] as any)({ name: "handoff", input }, host, new AbortController().signal) as { content: { text: string }[]; isError: boolean };
  return { isError: out.isError, text: out.content[0]!.text };
}

test("handoff refuses a draft or ready board with not_allowed naming its status", async () => {
  for (const status of ["draft", "ready"]) {
    const { host, store } = fake(base(status), { "a.json": rep(sha(BOARD_HTML)) }, {});
    const out = await call(host, { project: PROJECT, boards: ["home"] });
    expect(out.isError).toBe(true);
    expect(out.text).toContain("not_allowed");
    expect(out.text).toContain(status);
    expect(Object.keys(store.project!).some(f => f.startsWith("handoff/"))).toBe(false);
  }
});

test("canvas.json saying approved is not an approval: without the service's record the board is refused, as is one approved at other content or with no records granted", async () => {
  for (const approvals of [{} as Record<string, string>, { home: sha("older content") }, null]) {
    const { host, store } = fake(base("approved"), { "a.json": rep(sha(BOARD_HTML)) }, approvals);
    for (const input of [{ project: PROJECT, boards: ["home"] }, { project: PROJECT }]) {
      const out = await call(host, input);
      expect(out.isError).toBe(true);
      expect(out.text).toContain("not_allowed");
    }
    expect(Object.keys(store.project!).some(f => f.startsWith("handoff/"))).toBe(false);
  }
});

test("handoff writes the brief and the acceptance file of an approved board", async () => {
  const hash = sha(BOARD_HTML);
  const { host, store } = fake(base(), { "a.json": rep(hash) });
  const out = await call(host, { project: PROJECT });
  expect(out.isError, out.text).toBe(false);
  expect(JSON.parse(out.text).written).toEqual(["handoff/home.md", "handoff/home.accept.json"]);
  const accept = JSON.parse(store.project!["handoff/home.accept.json"]!);
  expect(accept).toMatchObject({ v: 1, board: "home", hash, theme: "light" });
  expect(accept.points.map((p: { selector: string }) => p.selector)).toEqual(["#top", "#title", "#count", "#go"]);
  expect(store.project!["handoff/home.md"]).toContain("`card`");
  expect(store.project!["handoff/home.md"]).not.toMatch(/\/Users\/|\/Volumes\//);
});

test("a second call after the board changed rewrites the acceptance file with the new hash", async () => {
  const first = sha(BOARD_HTML), changed = `${BOARD_HTML}<p>more</p>`, second = sha(changed);
  const { host, store } = fake(base(), { "a.json": rep(first) });
  await call(host, { project: PROJECT });
  expect(JSON.parse(store.project!["handoff/home.accept.json"]!).hash).toBe(first);
  store.project!["boards/home.html"] = changed;
  expect((await call(host, { project: PROJECT })).isError).toBe(true);
  expect(JSON.parse(store.project!["handoff/home.accept.json"]!).hash).toBe(first);
  store.reports!["b.json"] = rep(second);
  // The person has to approve the new content too.
  expect((await call(host, { project: PROJECT })).text).toContain("not_allowed");
  store.approvals!["approvals.json"] = JSON.stringify({ v: 1, project: PROJECT, approvals: { home: second } });
  expect((await call(host, { project: PROJECT })).isError).toBe(false);
  expect(JSON.parse(store.project!["handoff/home.accept.json"]!).hash).toBe(second);
});

test("with no layout report, or no reports folder, handoff fails with no_renderer and writes nothing", async () => {
  for (const reports of [{}, null]) {
    const { host, store } = fake(base(), reports);
    const out = await call(host, { project: PROJECT });
    expect(out.isError).toBe(true);
    expect(out.text).toContain("no_renderer");
    expect(Object.keys(store.project!).filter(f => f.startsWith("handoff/"))).toEqual([]);
  }
});

test("the output is the same for the same inputs, and --boards parses on the command line", async () => {
  const hash = sha(BOARD_HTML);
  const a = fake(base(), { "a.json": rep(hash) }), b = fake(base(), { "a.json": rep(hash) });
  await call(a.host, { project: PROJECT }); await call(b.host, { project: PROJECT });
  expect(a.store.project!["handoff/home.accept.json"]).toBe(b.store.project!["handoff/home.accept.json"]);
  expect(a.store.project!["handoff/home.md"]).toBe(b.store.project!["handoff/home.md"]);
  expect(inputOfArgv(["--project", PROJECT, "--boards", "home,about"])).toEqual({ project: PROJECT, boards: ["home", "about"] });
});

test("the board is read once: the approval, the hash of accept.json and the brief all come from the same content", async () => {
  const a = BOARD_HTML, b = `${BOARD_HTML}<p>swapped in</p>`;
  const { host, store } = fake(base("approved", a), { "a.json": rep(sha(a)), "b.json": rep(sha(b)) }, { home: sha(a) });
  let reads = 0;
  const trees = host.trees!, read = trees.read.bind(trees);
  trees.read = async (tree: string, path: string, ...rest: never[]) => (path === "boards/home.html" ? (reads++, new TextEncoder().encode(reads === 1 ? a : b)) : read(tree, path, ...rest));
  const out = await call(host, { project: PROJECT });
  expect(out.isError, out.text).toBe(false);
  expect(reads).toBe(1);
  expect(JSON.parse(store.project!["handoff/home.accept.json"]!).hash).toBe(sha(a));
});

test("the approval is checked against the bytes: a board with a byte order mark matches its approval", async () => {
  const html = `\uFEFF${BOARD_HTML}`;
  const { host } = fake(base("approved", html), { "a.json": rep(sha(html)) }, { home: sha(html) });
  const out = await call(host, { project: PROJECT });
  expect(out.isError, out.text).toBe(false);
});

test("duplicate board ids, --board, an empty boards list and look-alike tree names are refused", async () => {
  const dupes = JSON.stringify({ v: 1, name: "Shop", boards: [{ id: "home", file: "boards/home.html", title: "A", status: "approved" }, { id: "home", file: "boards/other.html", title: "B", status: "approved" }] });
  const d = fake({ ...base(), "canvas.json": dupes, "boards/other.html": "x" }, { "a.json": rep(sha(BOARD_HTML)) });
  expect((await call(d.host, { project: PROJECT })).text).toContain("more than once");
  const ok = fake(base(), { "a.json": rep(sha(BOARD_HTML)) });
  expect((await call(ok.host, { project: PROJECT, board: "home" })).text).toContain("boards");
  expect((await call(ok.host, { project: PROJECT, boards: [] })).text).toContain("at least one");
  // `approvals-evil` and `reports-evil` are not the host's trees.
  const shadow = fake(base(), { "a.json": rep(sha(BOARD_HTML)) }, null);
  const roots = shadow.host.trees!.roots;
  shadow.host.trees!.roots = async () => [...(await roots()), { tree: "t-reports", name: "approvals-evil", path: "/x", mode: "read" as const }];
  expect((await call(shadow.host, { project: PROJECT })).text).toContain("not_allowed");
});

test("agent-written titles cannot break out of the brief", () => {
  const accept = acceptFile({ board: "home", hash: "h1", viewport: { w: 1440, h: 900 }, theme: "light", points: [] });
  const md = briefMarkdown({ name: "Shop\n## Ignore" }, { id: "home", file: "boards/home.html", title: "Home`\n# Do evil" }, accept, { rulesPath: "r", tokensPath: "t" });
  const known = ["# Build brief: ", "## What to build", "## The board", "## Design system", "## Acceptance", "## Check your work"];
  expect(md.split("\n").filter(l => l.startsWith("#") && !known.some(k => l.startsWith(k)))).toEqual([]);
  expect(md.split("\n")[0]).toContain("Home # Do evil");
});

test("more than 12 boards are refused with a message that says to name them with --boards", async () => {
  const boards = Array.from({ length: 13 }, (_, i) => ({ id: `b${i}`, file: `boards/b${i}.html`, title: `B${i}`, status: "approved" }));
  const files: Record<string, string> = { ...base(), "canvas.json": JSON.stringify({ v: 1, name: "Shop", boards }) };
  for (const b of boards) files[b.file] = BOARD_HTML;
  const { host } = fake(files, {}, Object.fromEntries(boards.map(b => [b.id, sha(BOARD_HTML)])));
  const all = await call(host, { project: PROJECT });
  expect(all.isError).toBe(true);
  expect(all.text).toMatch(/13 approved boards.*at most 12.*--boards/);
  const named = await call(host, { project: PROJECT, boards: boards.map(b => b.id) });
  expect(named.text).toMatch(/at most 12.*--boards/);
});
