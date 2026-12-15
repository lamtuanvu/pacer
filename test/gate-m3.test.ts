import { expect, test } from "bun:test";
import { mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { tmpDir } from "./helpers";
import { maskRust } from "../scripts/gate/forward-terms";
import {
  collect, compareRows, main, parseRaises, raiseValuesFromBody, renderReport, rustNonTest, selectiveDeclared, selectiveMismatch, sliceExceptions, sliceForwards, type RowId,
} from "../scripts/gate/m3";

const FIXTURES = join(import.meta.dir, "fixtures", "gate-m3");
const REPO = join(import.meta.dir, "..");

function tree(files: Record<string, string>): string {
  const root = tmpDir();
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), text);
  }
  return root;
}
const count = (root: string, id: RowId) => collect(root).find(row => row.id === id)!.count;
const rowOf = (root: string, id: RowId) => collect(root).find(row => row.id === id)!;
const keys = (root: string) => collect(root).find(row => row.id === "forward_terms")!.hits.map(hit => hit.key).sort();

/** A temp copy of a fixture layout with `edit` applied to every file's text. */
function layout(name: string, edit: (text: string) => string = text => text): string {
  const root = tmpDir();
  const walk = (dir: string) => {
    for (const entry of readdirSync(dir)) {
      const path = join(dir, entry);
      if (statSync(path).isDirectory()) { walk(path); continue; }
      const target = join(root, relative(join(FIXTURES, name), path));
      mkdirSync(dirname(target), { recursive: true });
      writeFileSync(target, edit(readFileSync(path, "utf8")));
    }
  };
  walk(join(FIXTURES, name));
  return root;
}
const INLINE_KEYS = [
  "a_ops::a_stays_forwarded", "b_ops::b_check", "x_ops::FORWARD_TO_CORE", "config_writes::config_set_stays_forwarded",
  "json::NESTING_FALLBACK", "session_ops::Admission::Core", "task_delegation_ops::Admission::Core",
];

const CASES: [RowId, Record<string, string>, number][] = [
  ["selective", { "docs/testing/m2-ledger.md": "x\nSelective operations: `a.b`, `c.d`, `e`.\n" }, 3],
  ["forward_terms", {
    "crates/server/src/serve/mod.rs": "fn h(){ if crate::native::a_gate(&c) || crate::native::b_gate(&c) || crate::native::a_gate(&c) { return proxy::forward(r); } }\n#[cfg(test)]\nmod tests { fn t(){ if c_gate() { proxy::forward(r); } } }\n",
    "crates/core-stdio/src/stdio_proxy.rs": "fn f(){ core.write_all(&line); }\n",
  }, 2],
  ["proxy_forward", {
    "crates/server/src/serve/mod.rs": "proxy::forward(a);\nproxy::forward(b);\n#[cfg(test)]\n#[path = \"tests/x.rs\"]\nmod x_tests;\n",
    "crates/server/src/serve/log_sse.rs": "let r = proxy::forward(x);\n",
    "crates/server/src/serve/tests/x.rs": "proxy::forward(y);\n",
  }, 3],
  ["internal_http", { "src/serve/http.ts": 'if (p === "/_internal/a") 1; if (p === "/_internal/a") 2; if (p === "/_internal/b/c") 3;\n' }, 2],
  ["internal_stdio", { "src/api/stdio.ts": 'case "_internal.a.b": case "_internal.c": if (m === "_internal.a.b") {}\n' }, 2],
  ["stdio_ts_methods", { "src/api/stdio.ts": 'case "snapshot": {} case "subscribe": {} case "hello": {}\n' }, 2],
  ["core_bridge_sync", { "crates/core-bridge/src/a_sync.rs": "", "crates/core-bridge/src/b_sync.rs": "", "crates/core-bridge/src/lib.rs": "" }, 2],
  ["exec_core", {
    "crates/cli/src/dispatch.rs": "use crate::core_exec::exec_core;\nfn m(){ exec_core(&c, a, &e) }\n",
    "crates/cli/src/core_exec.rs": "pub fn exec_core(c: &[String]) -> ! { loop {} }\n",
  }, 1],
  ["cli_case", { "src/cli.ts": 'function f(x){ switch (x) { case "zzz": } }\nasync function main(){\n  switch (cmd) {\n    case "a": case "b":\n      break;\n    case "c": {}\n  }\n}\n' }, 3],
  ["cli_extra", {
    "src/commands/index.ts": 'import { COMMANDS as A } from "./a";\nexport const EXTRA_COMMANDS = [...A, { name: "watch", usage: "", run }];\n',
    "src/commands/a.ts": "export const COMMANDS = [{ name: \"alpha\" }, { name: 'beta' }];\n",
  }, 3],
  ["core_child_spawn", {
    "crates/server/src/serve/mod.rs": "let a = core_child::CoreChild::spawn(c);\nlet b = core_child::CoreChild::spawn_native(c);\n",
    "crates/core-stdio/src/core_child.rs": "#[cfg(test)]\nmod tests {\n  fn t(){ CoreChild::spawn(x); }\n}\n",
  }, 2],
  ["bundled_ts", { "plugins/bundled.ts": '[{main:()=>import("./a")},{ main: () => import("./b") },{ executable: "x" }]\n' }, 2],
  ["app_src_imports", {
    "app/src/a.ts": 'import { x } from "../../src/view-model/words";\n',
    "app/src/b.tsx": 'type T = import("../../src/types").UsageState;\n',
    "app/src/c.ts": 'import { y } from "./a";\n',
    "app/dist/d.js": 'import { z } from "../../src/x";\n',
  }, 2],
  ["consumer_src_imports", {
    "scripts/a.ts": 'import { a } from "../src/a";\n',
    "conformance/b.ts": 'export * from "../src/b";\n',
    "packages/p/src/c.ts": 'import { z } from "zod";\n',
  }, 2],
  ["build_rs_src", { "crates/server/build.rs": 'let a = root.join("src/app/assets.generated.ts");\n#[path = "src/x.rs"]\nmod x;\n' }, 1],
  ["release_pacer_core", {
    "scripts/release/npm.ts": "pacer-core\nx\npacer-core pacer-core\n",
    "install.sh": "rm pacer-core\n",
    "desktop/scripts/stage-cli.sh": "cp pacer-core .\n",
  }, 4],
  ["ts_service_timers", { "src/serve/http.ts": "setInterval(a, 1); setInterval(b, 2);\nnew Worker(u);\n" }, 3],
  ["catalog_unregistered", {
    "crates/core-stdio/src/stdio_hello.json": JSON.stringify({ v3: { ops: ["a.native", "b.plugin", "c.ts", "d.ts"] } }),
    "crates/server-ops/src/native.rs": "static OPS: &[NativeOp] = &[\n    NativeOp {\n        name: \"a.native\",\n        call: a,\n    },\n];\n",
    "crates/plugin-ops/src/public.rs": "pub const OPERATIONS: &[&str] = &[\n    \"b.plugin\",\n];\n",
  }, 2],
  ["src_ts_lines", { "src/a.ts": "a\nb\n", "src/x/b.ts": "c", "src/c.tsx": "d\n", "app/d.ts": "e\n" }, 3],
];

for (const [id, files, expected] of CASES) {
  test(`${id} counts the positive fixture`, () => expect(count(tree(files), id)).toBe(expected));
  test(`${id} is zero on an empty tree`, () => expect(count(tree({}), id)).toBe(0));
}

test("hits carry file and 1-based line", () => {
  const root = tree({ "src/serve/http.ts": "x\nsetInterval(a, 1);\n" });
  expect(collect(root).find(r => r.id === "ts_service_timers")!.hits).toEqual([{ file: "src/serve/http.ts", line: 2, text: "setInterval(a, 1);" }]);
});

test("import rows count each file once, however many src imports it has", () => {
  const two = 'import a from "../../src/a";\nimport b from "../../src/b";\n';
  expect(count(tree({ "app/src/x.ts": two }), "app_src_imports")).toBe(1);
  expect(count(tree({ "scripts/x.ts": two }), "consumer_src_imports")).toBe(1);
});

test("app/dist is excluded from the app import row", () => {
  expect(count(tree({ "app/dist/x.ts": 'import a from "../../src/a";\n' }), "app_src_imports")).toBe(0);
});

test("rustNonTest drops cfg(test) items with attributes, one-liners and blocks", () => {
  const text = "a();\n#[cfg(test)]\n#[path = \"t.rs\"]\nmod t;\nb();\n#[cfg(test)]\nmod u {\n  fn x() { y(); }\n}\nc();\n";
  expect(rustNonTest(text).split("\n").filter(Boolean)).toEqual(["a();", "b();", "c();"]);
});

test("rustNonTest keeps the original line numbers of the lines after a stripped block", () => {
  const text = "a();\n#[cfg(test)]\nmod t {\n  fn x() {}\n}\nb();\n";
  const out = rustNonTest(text).split("\n");
  expect(out.length).toBe(text.split("\n").length);
  expect(out[5]).toBe("b();");
  expect(out[1]).toBe("");
});

test("unknown flags are rejected in any position, including first", () => {
  const dirty = tree({ "plugins/bundled.ts": "main: () => import(\"./a\")\n" });
  expect(main(["--bogus"])).toBe(2);
  expect(main(["typo", "--check"])).toBe(2);
  expect(main(["--root", dirty, "--bogus"])).toBe(2);
});

test("--report exits 0, --check exits 1 on any count and 0 on an empty tree", () => {
  const dirty = tree({ "plugins/bundled.ts": "main: () => import(\"./a\")\n" });
  expect(main(["--report", "--root", dirty])).toBe(0);
  expect(main(["--check", "--root", dirty])).toBe(1);
  expect(main(["--check", "--root", tree({})])).toBe(0);
});

test("the report is a markdown table with every row", () => {
  const text = renderReport(collect(tree({})), false);
  expect(text).toContain("| Row | Count |");
  for (const [id] of CASES) expect(text).toContain(`\`${id}\``);
});

test("forward_terms counts the inline chain and the per-area table the same way", () => {
  expect(keys(layout("inline"))).toEqual(INLINE_KEYS);
  expect(keys(layout("split"))).toEqual(INLINE_KEYS);
});

test("forward_terms still counts a renamed predicate, in either layout", () => {
  // PR #1419 renamed config_set_stays_forwarded to planner_install_exception and kept forwarding.
  const rename = (text: string) => text.replaceAll("config_set_stays_forwarded", "planner_install_exception");
  for (const name of ["inline", "split"]) {
    const renamed = layout(name, rename);
    expect(count(renamed, "forward_terms")).toBe(INLINE_KEYS.length);
    expect(keys(renamed)).toContain("config_writes::planner_install_exception");
  }
  // Renaming the expanded helper or a leaf to a name without "forwarded" changes nothing either.
  const quiet = layout("inline", text => text.replaceAll("area_stays_forwarded", "route_gate").replaceAll("a_stays_forwarded", "a_check"));
  expect(count(quiet, "forward_terms")).toBe(INLINE_KEYS.length);
});

test("forward_terms rises when a door gains a term", () => {
  const added = layout("inline", text => text.replace(
    "|| crate::native::area_stays_forwarded(&ctx, op.name, &params)",
    "|| crate::native::area_stays_forwarded(&ctx, op.name, &params)\n            || crate::native::new_gate(&ctx)",
  ));
  expect(count(added, "forward_terms")).toBe(INLINE_KEYS.length + 1);
  const area = layout("split", text => text.replace("_ => b_ops::b_check(ctx, op),", "\"c.run\" => c_ops::c_check(ctx),\n        _ => b_ops::b_check(ctx, op),"));
  expect(count(area, "forward_terms")).toBe(INLINE_KEYS.length + 1);
});

test("forward_terms counts the stdio fall-through gate on its own", () => {
  const root = layout("inline");
  writeFileSync(join(root, "crates/server/src/serve/mod.rs"), "fn h() { proxy::forward(r) }\n");
  expect(keys(root)).toEqual([
    "a_ops::a_stays_forwarded", "b_ops::b_check", "config_writes::config_set_stays_forwarded", "session_ops::Admission::Core",
  ]);
});

test("forward_terms ignores unguarded fallbacks, availability checks and test code", () => {
  const root = tree({
    "crates/server/src/serve/mod.rs": [
      "async fn h(req: R) -> Response {",
      "    let Some(target) = core.target(helper(x)).await else { return proxy::unavailable(false); };",
      "    if auth == AuthKind::Preview { return proxy::forward(req, target).await; }",
      "    proxy::forward(req, target).await",
      "}",
      "#[cfg(test)]",
      "mod tests { fn t() { if gate() { proxy::forward(x); } } }",
    ].join("\n"),
  });
  expect(count(root, "forward_terms")).toBe(0);
});

test("maskRust blanks strings, chars and comments but keeps offsets and lifetimes", () => {
  const text = "let a = \"{(\"; // }\nlet b = '{'; let c: &'a str = r#\"}\"#; /* { */";
  const masked = maskRust(text);
  expect(masked.length).toBe(text.length);
  expect(masked).not.toMatch(/[{}]/);
  expect(masked).toContain("&'a str");
});

test("selective counts the list and detects a stated figure that disagrees", () => {
  const agree = tree({ "docs/testing/m2-ledger.md": "Selective: **2**.\n\nSelective operations: `a`, `b`.\n" });
  const rows = collect(agree);
  expect(selectiveDeclared(agree)).toBe(2);
  expect(selectiveMismatch(agree, rows)).toBeNull();
  const disagree = tree({ "docs/testing/m2-ledger.md": "Selective: **162**.\n\nSelective operations: `a`, `b`.\n" });
  expect(count(disagree, "selective")).toBe(2);
  expect(selectiveMismatch(disagree, collect(disagree))).toContain("162");
});

test("selective counts status selective across the generated ledger directory", () => {
  const area = (name: string, statuses: string[]) => JSON.stringify({
    area: name,
    operations: statuses.map((status, i) => ({ name: `${name}.op${i}`, status, slice: "P1", reason: "r" })),
  }, null, 2);
  const root = tree({
    "docs/testing/m2-ledger/a.json": area("a", ["native", "selective", "selective"]),
    "docs/testing/m2-ledger/b.json": area("b", ["selective", "native"]),
    "docs/testing/m2-ledger/notes.txt": "selective",
  });
  const row = rowOf(root, "selective");
  expect(row.count).toBe(3);
  expect(row.hits.map(h => h.text)).toEqual(["a.op1", "a.op2", "b.op0"]);
  expect(row.hits[0]).toMatchObject({ file: "docs/testing/m2-ledger/a.json", line: 11 });
  expect(selectiveMismatch(root, collect(root))).toBeNull();
  // Both layouts present: the md figure and list must agree with the directory.
  const files = { "docs/testing/m2-ledger/a.json": area("a", ["selective", "native"]) };
  const agree = tree({ ...files, "docs/testing/m2-ledger.md": "Selective: **1**.\n\nSelective operations: `a.op0`.\n" });
  expect(rowOf(agree, "selective").error).toBeUndefined();
  const stated = tree({ ...files, "docs/testing/m2-ledger.md": "Selective: **99**.\n" });
  expect(rowOf(stated, "selective").error).toContain("layouts disagree");
  const listed = tree({ ...files, "docs/testing/m2-ledger.md": "Selective operations: `x`, `y`.\n" });
  expect(rowOf(listed, "selective").error).toContain("layouts disagree");
  const broken = tree({ "docs/testing/m2-ledger/a.json": "{" });
  expect(rowOf(broken, "selective").error).toContain("not valid JSON");
});

test("the repository ledger states the same Selective figure as its list", () => {
  expect(selectiveMismatch(REPO, collect(REPO))).toBeNull();
});

test("the repository counts forward terms and has no row in error", () => {
  const rows = collect(REPO);
  expect(rows.find(r => r.id === "forward_terms")!.count).toBeGreaterThan(0);
  expect(rows.filter(r => r.error).map(r => r.error)).toEqual([]);
});

// Loud failure: a door that cannot be read is an error, never a lower count.
const FWD = "fn h(){ if crate::native::a_gate(&c) { return proxy::forward(r); } }\n";
const STDIO = "async fn f(){ if !crate::native::b_gate(&c) { foo(); } core.write_all(&line).await?; }\n";
const doors = (mod: string, stdio: string, extra: Record<string, string> = {}) => tree({
  "crates/server/src/serve/mod.rs": mod, "crates/core-stdio/src/stdio_proxy.rs": stdio, ...extra,
});

test("forward_terms is an error when a door file is missing from a tree with crates/server", () => {
  const root = tree({ "crates/server/src/serve/mod.rs": FWD });
  const row = rowOf(root, "forward_terms");
  expect(row.error).toContain("crates/core-stdio/src/stdio_proxy.rs");
  expect(main(["--report", "--root", root])).toBe(1);
  expect(rowOf(tree({}), "forward_terms").error).toBeUndefined();
});

test("forward_terms is an error when a door yields no sinks, as after moving a router out", () => {
  const moved = doors("// everything moved to serve/router.rs\n", STDIO, { "crates/server/src/serve/router.rs": FWD });
  expect(rowOf(moved, "forward_terms").error).toContain("crates/server/src/serve/mod.rs");
  expect(main(["--check", "--root", moved])).toBe(1);
  expect(rowOf(doors(FWD, "// moved\n"), "forward_terms").error).toContain("stdio_proxy.rs");
});

test("forward_terms counts proxy aliases (use ... as fwd) like the plain call", () => {
  const plain = doors(FWD + "fn g(){ if crate::native::c_gate(&c) { proxy::forward(r) } }\n", STDIO);
  const aliased = doors(
    "use crate::serve::proxy::forward as fwd;\n" + FWD.replace("proxy::forward", "fwd") + "fn g(){ if crate::native::c_gate(&c) { fwd(r) } }\n",
    STDIO,
  );
  expect(count(plain, "forward_terms")).toBe(3);
  expect(count(aliased, "forward_terms")).toBe(3);
  const moduleAlias = doors("use crate::serve::proxy as p;\n" + FWD.replace("proxy::forward", "p::forward"), STDIO);
  expect(count(moduleAlias, "forward_terms")).toBe(2);
});

test("forward_terms counts a renamed stdio child (child.write_all) and a sliced line the same", () => {
  const base = count(doors(FWD, STDIO), "forward_terms");
  expect(count(doors(FWD, STDIO.replace("core.write_all(&line)", "child.write_all(&line)")), "forward_terms")).toBe(base);
  expect(count(doors(FWD, STDIO.replace("core.write_all(&line)", "core.write_all(&line[..])")), "forward_terms")).toBe(base);
});

test("forward_unclassified lists sinks outside the doors and rises when a forward moves out", () => {
  const home = doors(FWD, STDIO);
  expect(count(home, "forward_unclassified")).toBe(0);
  const outside = doors(FWD, STDIO, {
    "crates/server/src/serve/log_sse.rs": "async fn a(){ proxy::forward(x).await; }\nfn b(){ return proxy::unavailable(false); }\n",
    "crates/server/src/serve/tests/t.rs": "fn t(){ proxy::forward(x); }\n",
    "crates/server/src/serve/other.rs": "#[cfg(test)]\nmod t { fn x(){ proxy::forward(y); } }\n",
  });
  const row = rowOf(outside, "forward_unclassified");
  expect(row.count).toBe(2);
  expect(row.hits.map(h => `${h.file}:${h.line}`)).toEqual(["crates/server/src/serve/log_sse.rs:1", "crates/server/src/serve/log_sse.rs:2"]);
  // Moving part of the router to another file lowers forward_terms but raises forward_unclassified.
  const split = doors(FWD, STDIO, { "crates/server/src/serve/router.rs": "use super::proxy::forward as fwd;\nfn g(){ fwd(r) }\n" });
  expect(count(split, "forward_unclassified")).toBe(1);
});

// Dedupe refactors must not read lower: sink functions are followed wherever they live.
const total = (root: string) => count(root, "forward_terms") + count(root, "forward_unclassified");
const HTTP = "async fn h(){ if crate::native::forwards_undecodable_body(&c) { return proxy::forward(r).await; } }\n";
const PROXY = "pub fn unavailable(a: bool) {}\npub async fn forward(r: R) {}\n";
const stdioWith = (write: string, extra = "") => [
  "async fn f(){",
  "  match crate::native::admit(&c) {",
  `    Ok(crate::native::Admission::Core) => { ${write}; core.flush().await?; }`,
  "    _ => {}",
  "  }",
  "  if !crate::native::b_gate(&c) { foo(); }",
  "  core.write_all(&line).await?;",
  "}",
  extra,
].join("\n");
const PUT = "async fn put(core: &mut W, bytes: &[u8]) { core.write_all(&bytes).await.ok(); }\n";

test("stdio dedupe refactors keep the count: helper, bare buffer, helper in another file, renamed buffer", () => {
  const base = total(doors(HTTP, stdioWith("core.write_all(&line).await?")));
  expect(base).toBeGreaterThan(2);
  const helper = doors(HTTP, stdioWith("put(&mut core, &line).await?", PUT));
  expect(total(helper)).toBeGreaterThanOrEqual(base);
  expect(total(doors(HTTP, stdioWith("core.write_all(line).await?")))).toBeGreaterThanOrEqual(base);
  expect(total(doors(HTTP, stdioWith("core.write_all(&raw).await?")))).toBeGreaterThanOrEqual(base);
  const moved = doors(HTTP, stdioWith("put(&mut core, &line).await?"), { "crates/server/src/stdio_core.rs": PUT });
  expect(total(moved)).toBeGreaterThanOrEqual(base);
  expect(count(moved, "forward_unclassified")).toBe(1);
  // The Core writer is told from the output side by its binding, not by the buffer's name.
  const out = stdioWith("out.write_all(&line).await?");
  expect(count(doors(HTTP, out), "forward_terms")).toBeLessThan(count(doors(HTTP, stdioWith("core.write_all(&line).await?")), "forward_terms"));
});

test("HTTP dedupe refactors keep the count: proxy helper, method, macro and a helper file", () => {
  const base = total(doors(HTTP, STDIO, { "crates/server/src/serve/proxy.rs": PROXY }));
  expect(base).toBeGreaterThan(1);
  const withProxy = (mod: string, extra: Record<string, string> = {}, proxy = PROXY) =>
    doors(mod, STDIO, { "crates/server/src/serve/proxy.rs": proxy, ...extra });
  const gate = "if crate::native::forwards_undecodable_body(&c) { return CALL; }";
  const call = (c: string, defs = "") => `async fn h(){ ${gate.replace("CALL", c)} }\n${defs}`;
  const viaProxy = withProxy(call("proxy::forward_core(r).await"), {}, PROXY + "pub async fn forward_core(r: R) { unavailable(false); forward(r).await }\n");
  expect(total(viaProxy)).toBeGreaterThanOrEqual(base);
  const viaMethod = withProxy(call("self.forward_to_core(r).await", "impl Listener { async fn forward_to_core(&self, r: R) { proxy::forward(r).await } }\n"));
  expect(total(viaMethod)).toBeGreaterThanOrEqual(base);
  const viaMacro = withProxy(call("fwd!(r)", "macro_rules! fwd { ($r:expr) => { proxy::forward($r).await }; }\n"));
  expect(total(viaMacro)).toBeGreaterThanOrEqual(base);
  const door = "async fn forward_plugin_read(r: R) { proxy::forward(r).await }\n";
  const viaFile = withProxy(call("helper::go(r).await", door), { "crates/server/src/serve/helper.rs": "async fn go(r: R) { super::forward_plugin_read(r).await }\n" });
  expect(total(viaFile)).toBeGreaterThanOrEqual(base);
  // A call from a file outside the doors is an unclassified site, not a lost one.
  const outside = withProxy(HTTP + door, { "crates/server/src/serve/helper.rs": "fn go(r: R) { forward_plugin_read(r) }\n" });
  expect(count(outside, "forward_unclassified")).toBe(1);
});

test("a stdio door whose Core writer cannot be identified is an error", () => {
  const root = doors(HTTP, "async fn f(){ out.write_all(&line).await; let mut w = o.lock().await; w.write_all(&line).await; }\n");
  expect(rowOf(root, "forward_terms").error).toContain("stdio_proxy.rs");
});

// proxy_forward counts the `proxy::forward(` call form; indirections that would hide a forward are errors.
const SITE = "async fn h(){ return proxy::forward(r).await; }\n";
const proxyTree = (mod: string, extra: Record<string, string> = {}) => tree({ "crates/server/src/serve/mod.rs": mod, ...extra });

test("proxy_forward counts whitespace-tolerant calls across lines", () => {
  expect(count(proxyTree("fn a(){ proxy::forward (r); proxy::forward\n(r); }\n// proxy::forward(x)\nlet s = \"proxy::forward(\";\n"), "proxy_forward")).toBe(2);
});

test("proxy_forward is an error for imports of forward, aliases and globs of proxy", () => {
  for (const use of [
    "use proxy::forward;", "use crate::serve::proxy::forward as fwd;", "use proxy::{unavailable, forward};",
    "use super::proxy::*;", "use super::proxy as p;", "use super::proxy::{self as p};", "use super::{proxy as p, auth};",
  ]) {
    const root = proxyTree(`${use}\n${SITE}`);
    expect(rowOf(root, "proxy_forward").error).toContain("proxy::forward(");
    expect(main(["--report", "--root", root])).toBe(1);
  }
  expect(rowOf(proxyTree(`use super::proxy;\nuse proxy::unavailable;\n${SITE}`), "proxy_forward").error).toBeUndefined();
});

test("proxy_forward is an error for a wrapper of forward in proxy.rs and for a macro naming proxy::forward", () => {
  const wrapper = proxyTree(SITE.replace("proxy::forward(", "proxy::forward_core("), {
    "crates/server/src/serve/proxy.rs": "pub async fn forward(r: R) {}\npub async fn forward_core(r: R) { if x { return unavailable(false); } forward(r).await }\n",
  });
  expect(rowOf(wrapper, "proxy_forward").error).toContain("forward_core wraps forward");
  const macro = proxyTree("macro_rules! fwd { ($r:expr) => { proxy::forward($r) }; }\nasync fn h(){ fwd!(r) }\n");
  expect(rowOf(macro, "proxy_forward").error).toContain("macro_rules!");
  const fine = proxyTree(SITE, { "crates/server/src/serve/proxy.rs": "pub async fn forward(r: R) { helper(r) }\npub fn unavailable(a: bool) {}\n" });
  expect(rowOf(fine, "proxy_forward").error).toBeUndefined();
});

test("a new forward through an aliased import: the row errors, a warning unless --ratchet-heuristic", () => {
  const root = repo();
  commit(root, "doors", { "crates/server/src/serve/mod.rs": SITE });
  git(root, "branch", "-f", "main", "HEAD");
  commit(root, "hidden forward", { "crates/server/src/serve/mod.rs": SITE + "use proxy::forward as send_core;\nasync fn g(){ send_core(r).await }\n" });
  expect(main(["--ratchet", "--against", "main", "--root", root])).toBe(0);
  expect(main(["--ratchet", "--ratchet-heuristic", "--against", "main", "--root", root])).toBe(1);
});

test("proxy_forward rising does not fail --ratchet but fails with --ratchet-heuristic; the enforced list has 15 rows", () => {
  const root = repo();
  commit(root, "site", { "crates/server/src/serve/mod.rs": SITE });
  git(root, "branch", "-f", "main", "HEAD");
  commit(root, "more", { "crates/server/src/serve/mod.rs": SITE + "async fn g(){ proxy::forward(r).await }\n" });
  expect(main(["--ratchet", "--against", "main", "--root", root])).toBe(0);
  expect(main(["--ratchet", "--ratchet-heuristic", "--against", "main", "--root", root])).toBe(1);
  const lines = compareRows(collect(tree({})), collect(tree({})), tmpDir()).lines;
  expect(lines[0]).toStartWith("ratcheted rows (15):");
  expect(lines[0]).not.toContain("proxy_forward");
});

test("proxy_forward follows wrapper fns: nine callers read as nine sites, a new caller raises it, one caller adds nothing", () => {
  const nine = Array.from({ length: 9 }, (_, i) => `async fn a${i}(r: R){ proxy::forward(r).await }\n`).join("");
  expect(count(proxyTree(nine), "proxy_forward")).toBe(9);
  const calls = (n: number) => Array.from({ length: n }, (_, i) => `async fn a${i}(r: R){ forward_core(r).await }\n`).join("");
  const wrapper = "async fn forward_core(r: R){ proxy::forward(r).await }\n";
  expect(count(proxyTree(wrapper + calls(9)), "proxy_forward")).toBeGreaterThanOrEqual(9);
  expect(count(proxyTree(calls(9), { "crates/server/src/serve/core_fwd.rs": wrapper }), "proxy_forward")).toBeGreaterThanOrEqual(9);
  expect(count(proxyTree(wrapper + calls(2)), "proxy_forward")).toBe(2);
  expect(count(proxyTree(wrapper + calls(3)), "proxy_forward")).toBe(3);
  expect(count(proxyTree(wrapper + calls(1)), "proxy_forward")).toBe(1);
  // Recursion does not count as a caller.
  expect(count(proxyTree("async fn f(r: R){ proxy::forward(r).await; f(r).await }\n"), "proxy_forward")).toBe(1);
});

test("proxy_forward is an error for a wrapper whose name is defined twice and called", () => {
  const wrapper = "async fn forward_core(r: R){ proxy::forward(r).await }\n";
  const root = proxyTree("async fn a(r: R){ forward_core(r).await }\n" + wrapper, { "crates/server/src/serve/other.rs": "fn forward_core(x: u8) {}\n" });
  expect(rowOf(root, "proxy_forward").error).toContain("rename so the gate can count its callers");
  expect(rowOf(proxyTree(wrapper, { "crates/server/src/serve/other.rs": "fn forward_core(x: u8) {}\n" }), "proxy_forward").error).toBeUndefined();
});

test("core_bridge_sync finds nested files and bundled_ts tolerates async and a line break", () => {
  expect(count(tree({ "crates/core-bridge/src/a_sync.rs": "", "crates/core-bridge/src/x/b_sync.rs": "" }), "core_bridge_sync")).toBe(2);
  expect(count(tree({ "plugins/bundled.ts": 'x({main: async () => import("./a")}, {main: () =>\n  import("./b")}, {main: () => import("./c")})\n' }), "bundled_ts")).toBe(3);
});

test("--ratchet needs --against, and --against needs --ratchet", () => {
  const root = tree({});
  expect(main(["--ratchet", "--root", root])).toBe(2);
  expect(main(["--report", "--against", "main", "--root", root])).toBe(2);
  expect(main(["--ratchet", "--against"])).toBe(2);
  expect(main(["--report", "--ratchet-ts", "--root", root])).toBe(2);
  expect(main(["--ratchet", "--baseline", "x.json", "--against", "main"])).toBe(2);
});

const row = (id: RowId, count: number, extra: object = {}) => ({ id, label: id, count, hits: [], ...extra });

test("compareRows fails on any rise, passes on equal or lower, and reports per-hit growth", () => {
  const hit = (n: number, text: string) => ({ file: "src/serve/http.ts", line: n, text });
  const base = [{ ...row("ts_service_timers", 1), hits: [hit(1, "setInterval(a, 1);")] }];
  const same = compareRows(base, base, tmpDir());
  expect(same.failed).toBe(false);
  const up = compareRows([{ ...row("ts_service_timers", 2), hits: [hit(1, "setInterval(a, 1);"), hit(2, "new Worker(u);")] }], base, tmpDir());
  expect(up.failed).toBe(true);
  expect(up.lines.join("\n")).toContain("FAIL `ts_service_timers`");
  expect(up.lines.join("\n")).toContain("src/serve/http.ts:2  new Worker(u);");
  expect(up.lines.join("\n")).not.toContain("src/serve/http.ts:1");
  const dup = compareRows([{ ...row("ts_service_timers", 2), hits: [hit(1, "setInterval(a, 1);"), hit(2, "setInterval(a, 1);")] }], base, tmpDir());
  expect(dup.lines.filter(l => l.startsWith("  + "))).toEqual(["  + src/serve/http.ts:2  setInterval(a, 1);"]);
  const down = compareRows([row("ts_service_timers", 0)], base, tmpDir());
  expect(down.failed).toBe(false);
  expect(down.lines.join("\n")).toContain("lower `ts_service_timers`");
});

test("compareRows accepts a raise up to its trailer, reports TS rows, and skips rows the base cannot measure", () => {
  const raise = [{ row: "exec_core" as RowId, max: 2, reason: "new subcommand" }];
  const base = [row("exec_core", 1)];
  const ok = compareRows([row("exec_core", 3)], base, tmpDir(), { raises: raise });
  expect(ok.failed).toBe(false);
  expect(ok.lines.join("\n")).toContain("accepted raise `exec_core`: +2 of at most 2 (new subcommand)");
  expect(compareRows([row("exec_core", 4)], base, tmpDir(), { raises: raise }).failed).toBe(true);
  expect(compareRows([row("exec_core", 2)], base, tmpDir(), { raises: [{ ...raise[0]!, row: "cli_case" }] }).failed).toBe(true);

  const ts = [row("src_ts_lines", 10)];
  const grown = [row("src_ts_lines", 12)];
  expect(compareRows(grown, ts, tmpDir()).failed).toBe(false);
  expect(compareRows(grown, ts, tmpDir()).lines.join("\n")).toContain("reported `src_ts_lines`: 12 (base 10), not ratcheted");
  expect(compareRows(grown, ts, tmpDir(), { includeTs: true }).failed).toBe(true);

  const absent = compareRows([row("exec_core", 5)], [row("exec_core", 0, { absent: true })], tmpDir());
  expect(absent.failed).toBe(false);
  expect(absent.lines.join("\n")).toContain("not comparable `exec_core`");
  expect(compareRows([row("exec_core", 0, { error: "door missing" })], base, tmpDir()).failed).toBe(true);
});

test("parseRaises reads trailer values with a row, a number from 1 to 50 and a reason", () => {
  const values = "exec_core 2 new subcommand needs it\n\nnope 1 unknown row\ncli_case 3\ncli_case 0 zero\ncli_case 51 too many\ncli_case 50 the limit\n";
  expect(parseRaises(values)).toEqual([
    { row: "exec_core", max: 2, reason: "new subcommand needs it" },
    { row: "cli_case", max: 50, reason: "the limit" },
  ]);
});

test("selective is an error for an empty ledger directory and for an unknown status", () => {
  const empty = tree({ "docs/testing/m2-ledger/README.md": "x" });
  expect(rowOf(empty, "selective").error).toContain("no *.json");
  const odd = tree({ "docs/testing/m2-ledger/a.json": JSON.stringify({ area: "a", operations: [{ name: "a.x", status: "Selective" }] }) });
  expect(rowOf(odd, "selective").error).toContain("unknown status");
});

test("compareRows fails when the selective inputs vanish from HEAD", () => {
  const gone = compareRows([row("selective", 0, { absent: true })], [row("selective", 5)], tmpDir());
  expect(gone.failed).toBe(true);
  expect(compareRows([row("exec_core", 0, { absent: true })], [row("exec_core", 5)], tmpDir()).failed).toBe(false);
});

test("src_ts_lines skips generated files", () => {
  expect(count(tree({ "src/a.ts": "a\n", "src/app/assets.generated.ts": "x\ny\nz\n" }), "src_ts_lines")).toBe(1);
});

test("the report footer says what forward_terms does not count", () => {
  const text = renderReport(collect(tree({})), false);
  for (const term of ["scoped_work", "AuthKind::Task", "Preview", "forward_events", "PACER_FORWARD_OPS", "HttpEffects"]) {
    expect(text).toContain(term);
  }
});

// git-backed --ratchet --against, in a throwaway repository.
function git(root: string, ...args: string[]): string {
  const r = Bun.spawnSync(["git", "-C", root, ...args], {
    stdout: "pipe", stderr: "pipe",
    env: { ...process.env, GIT_AUTHOR_NAME: "t", GIT_AUTHOR_EMAIL: "t@example.invalid", GIT_COMMITTER_NAME: "t", GIT_COMMITTER_EMAIL: "t@example.invalid", GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_SYSTEM: "/dev/null" },
  });
  if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr.toString()}`);
  return r.stdout.toString().trim();
}
function commit(root: string, message: string, files: Record<string, string | null>): void {
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    if (text === null) rmSync(join(root, path), { force: true });
    else writeFileSync(join(root, path), text);
  }
  git(root, "add", "-A");
  git(root, "commit", "-q", "-m", message);
}
function repo(): string {
  const root = tmpDir();
  git(root, "init", "-q", "-b", "main");
  commit(root, "base", { "src/serve/http.ts": "setInterval(a, 1);\n" });
  git(root, "checkout", "-q", "-b", "topic");
  return root;
}

test("--ratchet --against compares HEAD with the merge-base", () => {
  const root = repo();
  expect(main(["--ratchet", "--against", "main", "--root", root])).toBe(0);
  commit(root, "more timers", { "src/serve/http.ts": "setInterval(a, 1);\nnew Worker(u);\n" });
  expect(main(["--ratchet", "--against", "main", "--root", root])).toBe(1);
  commit(root, "fewer timers\n\nSigned-off-by: t <t@example.invalid>", { "src/serve/http.ts": "setInterval(a, 1);\n" });
  expect(main(["--ratchet", "--against", "main", "--root", root])).toBe(0);
  commit(root, "none", { "src/serve/http.ts": null });
  expect(main(["--ratchet", "--against", "main", "--root", root])).toBe(0);
  expect(main(["--ratchet", "--against", "nope", "--root", root])).toBe(2);
});

test("--ratchet --against honours an M3-Ratchet-Raise trailer in the range", () => {
  const root = repo();
  commit(root, "feat: x\n\nM3-Ratchet-Raise: ts_service_timers 1 a new timer is the point of this change", {
    "src/serve/http.ts": "setInterval(a, 1);\nnew Worker(u);\n",
  });
  expect(main(["--ratchet", "--against", "main", "--root", root])).toBe(0);
  commit(root, "another", { "src/serve/http.ts": "setInterval(a, 1);\nnew Worker(u);\nnew Worker(v);\n" });
  expect(main(["--ratchet", "--against", "main", "--root", root])).toBe(1);
});

test("--ratchet --against ignores a raise line that is not in the trailer block", () => {
  const root = repo();
  commit(root, "feat: x\n\nM3-Ratchet-Raise: ts_service_timers 1 inside the body\n\nmore prose after it", {
    "src/serve/http.ts": "setInterval(a, 1);\nnew Worker(u);\n",
  });
  expect(main(["--ratchet", "--against", "main", "--root", root])).toBe(1);
});

test("--ratchet --against reports TS and heuristic rows; --ratchet-ts and --ratchet-heuristic enforce them", () => {
  const root = repo();
  commit(root, "ts grows", { "src/a.ts": "a\nb\n" });
  expect(main(["--ratchet", "--against", "main", "--root", root])).toBe(0);
  expect(main(["--ratchet", "--ratchet-ts", "--against", "main", "--root", root])).toBe(1);
  // A door error is a warning for the heuristic rows unless they are ratcheted.
  commit(root, "half a router", { "crates/server/src/serve/mod.rs": FWD });
  expect(main(["--ratchet", "--against", "main", "--root", root])).toBe(0);
  expect(main(["--ratchet", "--ratchet-heuristic", "--against", "main", "--root", root])).toBe(1);
});

test("heuristic rows rising do not fail --ratchet but fail with --ratchet-heuristic", () => {
  const root = repo();
  commit(root, "doors", { "crates/server/src/serve/mod.rs": HTTP, "crates/core-stdio/src/stdio_proxy.rs": STDIO });
  git(root, "branch", "-f", "main", "HEAD");
  commit(root, "another gate", {
    "crates/core-stdio/src/stdio_proxy.rs": STDIO.replace("!crate::native::b_gate(&c)", "!crate::native::b_gate(&c) && !crate::native::c_gate(&c)"),
  });
  expect(count(root, "forward_terms")).toBeGreaterThan(0);
  expect(main(["--ratchet", "--against", "main", "--root", root])).toBe(0);
  expect(main(["--ratchet", "--ratchet-heuristic", "--against", "main", "--root", root])).toBe(1);
  const out = compareRows(
    [row("forward_terms", 3), row("proxy_forward", 1)], [row("forward_terms", 2), row("proxy_forward", 1)], tmpDir(),
  ).lines.join("\n");
  expect(out).toContain("ratcheted rows (");
  expect(out).not.toContain("forward_terms, ");
  expect(out).toContain("reported `forward_terms` (heuristic): 3 (base 2), not ratcheted");
});

test("the cumulative raise total per row is capped at 50", () => {
  const raises = [{ row: "exec_core" as RowId, max: 40, reason: "a" }, { row: "exec_core" as RowId, max: 40, reason: "b" }];
  expect(compareRows([row("exec_core", 61)], [row("exec_core", 0)], tmpDir(), { raises }).failed).toBe(true);
  expect(compareRows([row("exec_core", 50)], [row("exec_core", 0)], tmpDir(), { raises }).failed).toBe(false);
});

test("a squash message with a mid-body raise is accepted on the push path only", () => {
  const squash = "feat: x (#1)\n\n* first commit\n\nM3-Ratchet-Raise: ts_service_timers 1 squashed reason\n\n* second commit\n\nSigned-off-by: t <t@example.invalid>\n";
  expect(parseRaises(raiseValuesFromBody(squash))).toEqual([{ row: "ts_service_timers", max: 1, reason: "squashed reason" }]);
  const root = repo();
  commit(root, squash, { "src/serve/http.ts": "setInterval(a, 1);\nnew Worker(u);\n" });
  expect(main(["--ratchet", "--against", "HEAD~1", "--root", root])).toBe(0);
  expect(main(["--ratchet", "--against", "main", "--root", root])).toBe(1);
});

const ledgerTree = (slices: Record<string, string>, ops: { name: string; status: string }[]) => tree({
  "crates/server-ops/src/op_slices.json": JSON.stringify(slices),
  "docs/testing/m2-ledger/area.json": JSON.stringify({ area: "x", operations: ops }),
});
const zero = (slice: string) => ({ slice, forwarded: 0, selective: 0, ops: [] as string[] });

test("sliceForwards counts forwarded and selective operations per delivery slice", () => {
  const root = ledgerTree(
    { "a.get": "S1", "a.set": "S1", "b.run": "S6", "c.x": "S5" },
    [{ name: "a.get", status: "native" }, { name: "a.set", status: "selective" }, { name: "b.run", status: "forwarded" }, { name: "c.x", status: "native" }],
  );
  expect(sliceForwards(root)).toEqual([
    { slice: "S1", forwarded: 0, selective: 1, ops: ["a.set"] },
    zero("S2"), zero("S3"), zero("S4"), zero("S5"),
    { slice: "S6", forwarded: 1, selective: 0, ops: ["b.run"] },
    zero("S7"), zero("meta"),
  ].sort((a, b) => a.slice.localeCompare(b.slice)));
});

test("an operation with no ledger row counts as forwarded", () => {
  const root = ledgerTree({ "a.get": "S1", "n.ack": "S1" }, [{ name: "a.get", status: "native" }]);
  const s1 = sliceForwards(root).find(c => c.slice === "S1")!;
  expect(s1.forwarded).toBe(1);
  expect(s1.ops).toEqual(["n.ack (no ledger row)"]);
  expect(main(["--slices", "--slice", "S1", "--root", root])).toBe(1);
});

test("--slices --slice S1 fails while an S1 operation still reaches the core and passes once none does", () => {
  const dirty = ledgerTree({ "a.set": "S1" }, [{ name: "a.set", status: "selective" }]);
  expect(main(["--slices", "--slice", "S1", "--root", dirty])).toBe(1);
  const clean = ledgerTree({ "a.set": "S1" }, [{ name: "a.set", status: "native" }]);
  expect(main(["--slices", "--slice", "S1", "--root", clean])).toBe(0);
  expect(main(["--slices", "--root", dirty])).toBe(0);
});

test("a native operation with a stated core-on exception is listed and never counted", () => {
  const root = tree({
    "crates/server-ops/src/op_slices.json": JSON.stringify({ "a.get": "S1", "a.set": "S1" }),
    "docs/testing/m2-ledger/a.json": JSON.stringify({ area: "a", operations: [
      { name: "a.get", status: "native", reason: "r", exception: "forwards a plugin engine while the core is on" },
      { name: "a.set", status: "native", reason: "r" },
    ] }),
  });
  expect(sliceExceptions(root)).toEqual([{ slice: "S1", op: "a.get", reason: "forwards a plugin engine while the core is on" }]);
  expect(sliceForwards(root).find(c => c.slice === "S1")).toEqual({ slice: "S1", forwarded: 0, selective: 0, ops: [] });
  expect(main(["--slices", "--slice", "S1", "--root", root])).toBe(0);
});

test("an exception needs a reason and a native operation", () => {
  const rows = (op: Record<string, unknown>) => tree({
    "crates/server-ops/src/op_slices.json": JSON.stringify({ "a.get": "S1" }),
    "docs/testing/m2-ledger/a.json": JSON.stringify({ area: "a", operations: [{ name: "a.get", reason: "r", ...op }] }),
  });
  expect(() => sliceExceptions(rows({ status: "native", exception: " " }))).toThrow(/no reason/);
  expect(() => sliceExceptions(rows({ status: "selective", exception: "why" }))).toThrow(/belongs to a native operation/);
  expect(main(["--slices", "--slice", "S1", "--root", rows({ status: "native", exception: "" })])).toBe(1);
});

test("--slice rejects a name outside S1..S7", () => {
  const clean = ledgerTree({ "a.set": "S1" }, [{ name: "a.set", status: "native" }]);
  for (const name of ["S9", "s1", "S0", "meta", ""]) expect(main(["--slices", "--slice", name, "--root", clean])).toBe(2);
});

test("a table entry naming an unknown slice is a gate error", () => {
  const root = ledgerTree({ "a.set": "unplaced" }, [{ name: "a.set", status: "native" }]);
  expect(() => sliceForwards(root)).toThrow(/not one of meta, S1/);
  expect(main(["--slices", "--root", root])).toBe(1);
});

test("an operation with no slice is a gate error", () => {
  const root = ledgerTree({}, [{ name: "a.set", status: "native" }]);
  expect(() => sliceForwards(root)).toThrow(/no entry in crates\/server-ops\/src\/op_slices.json/);
  expect(main(["--slices", "--root", root])).toBe(1);
});

test("the checked-in slice table covers every catalog operation, placed in a real slice", () => {
  const counts = sliceForwards(REPO);
  const table = JSON.parse(readFileSync(join(REPO, "crates/server-ops/src/op_slices.json"), "utf8")) as Record<string, string>;
  const catalog = JSON.parse(readFileSync(join(REPO, "crates/server-ops/src/op_catalog.json"), "utf8")) as Record<string, unknown>;
  expect(Object.keys(table).sort()).toEqual(Object.keys(catalog).sort());
  expect(counts.map(c => c.slice)).toEqual(["meta", "S1", "S2", "S3", "S4", "S5", "S6", "S7"]);
});
