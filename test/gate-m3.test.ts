import { expect, test } from "bun:test";
import { mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { tmpDir } from "./helpers";
import { maskRust } from "../scripts/gate/forward-terms";
import {
  collect, main, ratchet, renderReport, rustNonTest, selectiveDeclared, selectiveMismatch, toBaseline, type RowId,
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
  "a_ops::a_stays_forwarded", "b_ops::b_check", "client_ops::FORWARD_TO_CORE", "config_writes::config_set_stays_forwarded",
  "json::NESTING_FALLBACK", "session_ops::Admission::Core", "task_delegation_ops::Admission::Core",
];

const CASES: [RowId, Record<string, string>, number][] = [
  ["selective", { "docs/testing/m2-ledger.md": "x\nSelective operations: `a.b`, `c.d`, `e`.\n" }, 3],
  ["forward_terms", {
    "crates/server/src/serve/mod.rs": "fn h(){ if crate::native::a_gate(&c) || crate::native::b_gate(&c) || crate::native::a_gate(&c) { return proxy::forward(r); } }\n#[cfg(test)]\nmod tests { fn t(){ if c_gate() { proxy::forward(r); } } }\n",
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
    "crates/server/src/serve/core_child.rs": "#[cfg(test)]\nmod tests {\n  fn t(){ CoreChild::spawn(x); }\n}\n",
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
    "crates/server/src/stdio_hello.json": JSON.stringify({ v3: { ops: ["a.native", "b.plugin", "c.ts", "d.ts"] } }),
    "crates/server/src/native.rs": "static OPS: &[NativeOp] = &[\n    NativeOp {\n        name: \"a.native\",\n        call: a,\n    },\n];\n",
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
  writeFileSync(join(root, "crates/server/src/serve/mod.rs"), "");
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

test("the repository ledger states the same Selective figure as its list", () => {
  expect(selectiveMismatch(REPO, collect(REPO))).toBeNull();
});

test("--ratchet passes at the baseline, fails above it with the new hits, and reminds when lower", () => {
  const files = { "src/serve/http.ts": "setInterval(a, 1);\n", "src/a.ts": "x\n" };
  const root = tree(files);
  const baseline = toBaseline(collect(root));
  expect(ratchet(collect(root), baseline, root).failed).toBe(false);

  const higher = tree({ ...files, "src/serve/http.ts": "setInterval(a, 1);\nnew Worker(u);\n", "src/a.ts": "x\ny\n" });
  const up = ratchet(collect(higher), baseline, higher);
  expect(up.failed).toBe(true);
  expect(up.lines.join("\n")).toContain("FAIL `ts_service_timers`");
  expect(up.lines.join("\n")).toContain("src/serve/http.ts:2  new Worker(u);");
  expect(up.lines.join("\n")).not.toContain("src/serve/http.ts:1");
  expect(up.lines.join("\n")).toContain("src/a.ts: +1");

  const lower = tree({ "src/a.ts": "x\n" });
  const down = ratchet(collect(lower), baseline, lower);
  expect(down.failed).toBe(false);
  expect(down.lines.join("\n")).toContain("lower `ts_service_timers`");
});

test("--ratchet counts a repeated hit line by multiplicity", () => {
  const one = tree({ "src/serve/http.ts": "setInterval(a, 1);\n" });
  const baseline = toBaseline(collect(one));
  const two = tree({ "src/serve/http.ts": "setInterval(a, 1);\nsetInterval(a, 1);\n" });
  const result = ratchet(collect(two), baseline, two);
  expect(result.failed).toBe(true);
  const timers = result.lines.filter(line => /^  \+ src\/serve\/http\.ts:\d/.test(line));
  expect(timers).toEqual(["  + src/serve/http.ts:2  setInterval(a, 1);"]);
});

test("--ratchet and --write-baseline through main, with --root and --baseline", () => {
  const root = tree({ "src/serve/http.ts": "setInterval(a, 1);\n" });
  const file = join(tmpDir(), "baseline.json");
  expect(main(["--ratchet", "--root", root, "--baseline", file])).toBe(2);
  expect(main(["--write-baseline", "--root", root, "--baseline", file])).toBe(0);
  expect(main(["--ratchet", "--root", root, "--baseline", file])).toBe(0);
  writeFileSync(join(root, "src/serve/http.ts"), "setInterval(a, 1);\nsetInterval(b, 1);\n");
  expect(main(["--ratchet", "--root", root, "--baseline", file])).toBe(1);
  expect(main(["--ratchet", "--baseline"])).toBe(2);
  expect(main(["--ratchet", "--report"])).toBe(2);
});

test("the committed baseline covers every row", () => {
  const baseline = JSON.parse(readFileSync(join(REPO, "scripts/gate/m3-baseline.json"), "utf8"));
  for (const row of collect(tree({}))) expect(baseline.rows[row.id]).toBeDefined();
});
