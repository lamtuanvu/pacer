// link.board, asset.missing, network.reference (also in the stylesheets a board links), component.duplicate, system.stale and render.unverified.
import { expect, test } from "bun:test";
import { checkBoard, componentSignatures } from "../plugins/pacer-design/checks";
import { starterFiles } from "../plugins/pacer-design/system/rules";
import { board, el, only, PAGE, read, report, run, tokens } from "./fixtures/design/check-helpers";

const ctx = (extra: object = {}) => ({ boardFile: "boards/a.html", boardFiles: new Set(["boards/a.html", "boards/b.html"]), exists: (p: string) => p === "boards/logo.png" || p === "system/tokens.css", ...extra });

test("link.board: a link to a board file that is not in the index blocks", () => {
  const found = run('<a href="b.html">ok</a><a href="b.html#x">ok</a><a href="gone.html" id="g">no</a><a href="https://example.com/x.html">remote</a><a href="#top">top</a><a href="../c.html">out</a>', null, ctx());
  expect(only(found, "link.board")).toMatchObject([{ selector: "#g", severity: "block" }, { severity: "block" }]);
  expect(only(found, "link.board")).toHaveLength(2);
  expect(only(run('<a href="b.html">ok</a>', null, ctx()), "link.board")).toEqual([]);
  expect(only(run('<a href="gone.html">x</a>', null), "link.board")).toEqual([]); // no index known: not judged
});

test("asset.missing: a referenced local file that does not exist blocks", () => {
  const found = run('<img id="a" src="logo.png"><img id="b" src="nope.png"><link id="c" rel="stylesheet" href="../system/tokens.css"><link id="d" rel="stylesheet" href="../system/missing.css"><div id="e" style="background:url(nope2.png)"></div><img id="f" src="/etc/x.png">', null, ctx());
  expect(only(found, "asset.missing").map(f => f.selector)).toEqual(["#b", "#d", "#e", "#f"]);
  expect(only(found, "asset.missing").every(f => f.severity === "block")).toBe(true);
  expect(only(run('<img src="data:image/png;base64,AAAA"><img src="https://x/y.png">', null, ctx()), "asset.missing")).toEqual([]);
});

test("asset.missing: files a linked stylesheet names count too, and unknowns are not judged", () => {
  const sheets = { "system/components/components.css": '.a{background:url("../nope.svg")}' };
  const html = '<link id="s" rel="stylesheet" href="../system/components/components.css">';
  expect(only(run(html, null, ctx({ stylesheets: sheets, exists: (p: string) => p === "system/components/components.css" })), "asset.missing")).toMatchObject([{ selector: "#s" }]);
  expect(only(run(html, null, ctx({ stylesheets: sheets, exists: () => undefined })), "asset.missing")).toEqual([]);
});

test("network.reference: http, https and protocol-relative addresses in src, stylesheet href, url() and @import block", async () => {
  const found = run(await read("network.html"), null, ctx());
  const net = only(found, "network.reference");
  expect(net.every(f => f.severity === "block")).toBe(true);
  expect(net.map(f => f.selector).sort()).toEqual(["#a", "#b", "#c", "#d", "#e", "#f", "#g", "#h", "html > head > style", "html > head > style"]);
  expect(only(run('<a href="https://example.com">link</a><img src="local.png"><div style="background:url(local.png)"></div>', null, ctx()), "network.reference")).toEqual([]);
});

test("network.reference: a remote @import in a stylesheet the board links from system/ blocks that board", async () => {
  const components = await Bun.file(board("components-remote.css")).text();
  const html = '<link id="tok" rel="stylesheet" href="../system/tokens.css"><link id="cmp" rel="stylesheet" href="../system/components/components.css">';
  const found = run(html, null, ctx({ stylesheets: { "system/tokens.css": ":root{--a:1}", "system/components/components.css": components }, exists: () => true }));
  const net = only(found, "network.reference");
  expect(net.map(f => [f.selector, f.severity])).toEqual([["#cmp", "block"], ["#cmp", "block"]]);
  expect(net[0]!.message).toContain("system/components/components.css");
  // An @import chain through a local file is followed.
  const chained = run('<link id="a" rel="stylesheet" href="a.css">', null, ctx({ boardFile: "a.html", stylesheets: { "a.css": '@import "b.css";', "b.css": "@import url(//cdn.example.com/x.css);" }, exists: () => true }));
  expect(only(chained, "network.reference")).toMatchObject([{ selector: "#a" }]);
  // Without the stylesheet text nothing is claimed about it.
  expect(only(run(html, null, ctx()), "network.reference")).toEqual([]);
});

test("network.reference: obfuscated schemes are seen", () => {
  const html = '<img id="a" src=" HTTP://x/y.png"><img id="b" src="ht&#9;tp://x"><img id="c" src="&#104;ttps://x"><div id="d" style="background:\\75 rl(//x/y)"></div><img id="e" src="\\\\x/y">';
  expect(only(run(html, null), "network.reference").map(f => f.selector)).toEqual(["#a", "#b", "#c", "#d", "#e"]);
});

test("component.duplicate: an element shaped like a component without its class warns", () => {
  const files = starterFiles();
  const components = componentSignatures([files["components/components.css"]!], [files["components/button.html"]!, files["components/card.html"]!], tokens);
  expect(components.map(c => c.cls)).toEqual(expect.arrayContaining(["btn", "card"]));
  const html = '<html><body><button id="mine" class="btn">ok</button><button id="copy">dup</button></body></html>';
  const rep = report([
    el({ selector: "#mine", tag: "button", radius: [8, 8, 8, 8], padding: [8, 16, 8, 16] }),
    el({ selector: "#copy", tag: "button", radius: [8, 8, 8, 8], padding: [8, 16, 8, 16] }),
    el({ selector: "html > body", tag: "body", radius: [8, 8, 8, 8], padding: [8, 16, 8, 16] }),
  ]);
  expect(only(run(html, rep, { components }), "component.duplicate")).toMatchObject([{ selector: "#copy", severity: "warn" }]);
  expect(only(run(html, rep, {}), "component.duplicate")).toEqual([]);
  expect(only(checkBoard(html, null, rep, { components }), "component.duplicate")).toEqual([]);
});

test("system.stale: warns when the recorded hash differs from the linked source's", () => {
  expect(only(run(PAGE, null, { source: { recorded: "a", current: "b" } }), "system.stale")).toMatchObject([{ severity: "warn" }]);
  for (const source of [{ recorded: "a", current: "a" }, { recorded: null, current: "b" }, { recorded: "a", current: null }]) expect(only(run(PAGE, null, { source }), "system.stale")).toEqual([]);
  expect(only(checkBoard(PAGE, null, null, { source: { recorded: "a", current: "b" } }), "system.stale")).toEqual([]);
});

test("render.unverified: without a report the finding is a block with the exact message; with one it is absent", () => {
  expect(only(run(PAGE, null), "render.unverified")).toEqual([{ rule: "render.unverified", severity: "block", message: "Not verified: no renderer" }]);
  expect(only(run(PAGE, report([])), "render.unverified")).toEqual([]);
  expect(only(run(PAGE, report([], { truncated: true })), "render.unverified")).toMatchObject([{ severity: "block", message: "Not verified: report truncated" }]);
});

test("network.reference: SVG image, use and feImage hrefs load remote resources", () => {
  const html = '<svg><image id="a" href="https://x/y.png"/><use id="b" xlink:href="//x/y.svg#i"/><feImage id="c" href="http://x/y.png"/><image id="d" href="local.png"/><a id="e" href="https://x">l</a></svg>';
  expect(only(run(html, null), "network.reference").map(f => f.selector)).toEqual(["#a", "#b", "#c"]);
});
