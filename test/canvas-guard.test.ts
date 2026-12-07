import { expect, test } from "bun:test";
import { join } from "node:path";
import { GUARD_SOURCE, defuse } from "../src/canvas/guard";

// canvas-guard-browser.test.ts checks what the guard does in a browser; these hold its shape.
test("GUARD_SOURCE is small, one IIFE that compiles, and safe to inline", () => {
  expect(new TextEncoder().encode(GUARD_SOURCE).length).toBeLessThan(8 * 1024);
  expect(GUARD_SOURCE.startsWith("(function(){")).toBe(true);
  expect(GUARD_SOURCE.endsWith("})();")).toBe(true);
  expect(GUARD_SOURCE.toLowerCase()).not.toContain("</script");
  expect(GUARD_SOURCE).not.toContain("<!--");
  expect(() => new Function(GUARD_SOURCE)).not.toThrow();
});

test("WebRTC goes first, before anything that an old engine could fail on", () => {
  const at = GUARD_SOURCE.indexOf("RTCPeerConnection");
  expect(at).toBeGreaterThan(0);
  for (const later of ["trustedTypes", "CustomElementRegistry", "HTMLLabelElement"]) expect(GUARD_SOURCE.indexOf(later)).toBeGreaterThan(at);
});

test("defuse: a link becomes a meta with its attributes, and a stylesheet one is followed by the style that imports it", () => {
  expect(defuse(`<head><link rel="stylesheet" href="system/a.css?x=1&amp;y=2" id="s" media="(width > 9px)"><p>`))
    .toBe(`<head><meta rel="stylesheet" href="system/a.css?x=1&amp;y=2" id="s" media="(width > 9px)"><style data-pacer-sheet media="(width > 9px)">@import "system/a.css?x=1&y=2";</style><p>`);
  expect(defuse(`<LINK href='a.css' REL='StyleSheet preload' />x`)).toContain(`<style data-pacer-sheet>@import "a.css";</style>x`);
  expect(defuse(`<link rel=stylesheet disabled href=a.css>`)).toContain(`<style data-pacer-sheet media="not all">`);
  for (const other of ["<link rel=icon href=x>", "<link rel='alternate stylesheet' href=x>", "<link rel=stylesheet>"]) expect(defuse(other)).toBe(other.replace("<link", "<meta"));
});

test("defuse: an href cannot leave the CSS string or the style element", () => {
  for (const href of [`x"; } </style><script>1</script>`, `x\\`, "x\ny", `x&quot;;}`]) {
    const style = defuse(`<link rel=stylesheet href='${href}'>`).split("<style data-pacer-sheet>")[1]!;
    expect(style).toMatch(/^@import "[^"\n<>]*";<\/style>$/);
    expect(style.replace(/\\[0-9a-f]+ /g, "")).not.toContain("\\");
  }
});

test("defuse: no link is left, however it is written", () => {
  for (const link of ["<link rel=preconnect href=x>", "<LINK/rel=preconnect href=x>", "<link\nrel='pre&#99;onnect' href=x>", "<link rel='preconnect stylesheet' href=x>", "<Link rel=preconnect href=x>",
    "<svg><link rel=stylesheet href=x></svg>", "<svg><foreignObject><link rel=preconnect href=x></svg>", "<template><link rel=dns-prefetch href=x></template>", "<script>s='<link rel=preconnect href=x>'</script>",
    "<script><!--<script></script><link rel=preconnect href=x>", "<!-- <link rel=stylesheet href=x> -->", "<!--><link rel=preconnect href=x>-->", "<title><link rel=preconnect href=x>", "<link>", "<link rel=x <link rel=preconnect>"]) {
    expect(defuse(link)).not.toMatch(/<link[\s/>]/i);
  }
  expect(defuse("<link-card>x</link-card><linked>")).toBe("<link-card>x</link-card><linked>");
});

test("defuse: srcdoc frames and declarative shadow roots are not parsed", () => {
  expect(defuse(`<iframe SrcDoc = "x">`)).toBe(`<iframe SrcDo\\u0063 = "x">`);
  expect(defuse(`<template shadowrootmode=closed>`)).toBe(`<template shadowrootmod\\u0065=closed>`);
  expect(defuse("<p>about srcdoc and shadowrootmode</p>")).toBe("<p>about srcdoc and shadowrootmode</p>");
});

test("defuse: a script stays the same program", () => {
  const src = `let frame = {}, link = 2, n = 0; frame.srcdoc = "a"; const srcdoc = "b", shadowrootmode = "c"; for (let i = 0; i<link ; i++) n++;
    return [frame.srcdoc, srcdoc, shadowrootmode, n, "<link rel=x>", \`srcdoc=\`, /<link >/.test("<link >"), Object.keys({ srcdoc, ...frame })]`;
  const out = defuse(`<script>${src}</script>`).slice(8, -9);
  expect(out).not.toBe(src);
  expect(new Function(out)()).toEqual(new Function(src)());
  expect(defuse("<script>x = <Link to='a'>b</Link></script>")).toBe("<script>x = < Link to='a'>b</Link></script>");
});

test("defuse keeps every byte it does not replace", () => {
  const all = Array.from({ length: 256 }, (_, i) => String.fromCharCode(i)).filter(c => c !== "<").join("");
  expect(defuse(`${all}<link rel=icon href=x>${all}`)).toBe(`${all}<meta rel=icon href=x>${all}`);
  expect(defuse(`<p>\xc3\xa9\xff</p><link rel=stylesheet href="\xc3\xa9.css">`)).toBe(`<p>\xc3\xa9\xff</p><meta rel=stylesheet href="\xc3\xa9.css"><style data-pacer-sheet>@import "\xc3\xa9.css";</style>`);
});

test("the browser test fails, not skips, when CI is set and no Chromium is found", () => {
  const file = join(import.meta.dir, "canvas-guard-browser.test.ts");
  const run = (ci: string) => Bun.spawnSync([process.execPath, "test", file], { env: { ...process.env, PACER_TEST_BROWSER: join(import.meta.dir, "no-such-chromium"), CI: ci }, stdout: "pipe", stderr: "pipe" });
  const failed = run("1");
  expect(failed.exitCode).not.toBe(0);
  expect(failed.stderr.toString() + failed.stdout.toString()).toContain("CI is set and no Chromium");
  expect(run("").exitCode).toBe(0);
});
