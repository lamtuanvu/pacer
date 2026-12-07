import { expect, test } from "bun:test";
import { GUARD_SOURCE, defuse } from "../src/canvas/guard";

// What the guard does in a browser is checked by the boards in conformance/canvas-surface; these hold its shape.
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

test("defuse: a stylesheet link becomes a style that imports it, and keeps its id, class, media and title", () => {
  expect(defuse(`<head><link rel="stylesheet" href="system/a.css?x=1&amp;y=2" id="s" media="(width > 9px)"><p>`))
    .toBe(`<head><style id="s" media="(width > 9px)">@import "system/a.css?x=1&y=2";</style><p>`);
  expect(defuse(`<LINK href='a.css' REL=StyleSheet />x`)).toBe(`<style>@import "a.css";</style>x`);
});

test("defuse: an href cannot leave the CSS string or the style element", () => {
  for (const href of [`x"; } </style><script>1</script>`, `x\\`, "x\ny", `x&quot;;}`]) {
    const out = defuse(`<link rel=stylesheet href='${href}'>`);
    expect(out).toMatch(/^<style>@import "[^"\n<>]*";<\/style>$/);
    expect(out.replace(/\\[0-9a-f]+ /g, "")).not.toContain("\\");
  }
});

test("defuse: no other link is left, however it is written", () => {
  for (const link of ["<link rel=preconnect href=x>", "<LINK/rel=preconnect href=x>", "<link\nrel='pre&#99;onnect' href=x>", "<link rel='preconnect stylesheet' href=x>",
    "<svg><link rel=stylesheet href=x></svg>", "<template><link rel=dns-prefetch href=x></template>", "<script>s='<link rel=preconnect href=x>'</script>", "<!-- <link rel=stylesheet href=x> -->", "<link>"]) {
    expect(defuse(link)).not.toMatch(/<link[\s/>]/i);
  }
  expect(defuse("<link-card>x</link-card><linked>")).toBe("<link-card>x</link-card><linked>");
});

test("defuse: srcdoc frames and declarative shadow roots are not parsed", () => {
  expect(defuse(`<iframe SrcDoc = "x">`)).toBe(`<iframe x-SrcDoc = "x">`);
  expect(defuse(`<template shadowrootmode=closed>`)).toBe(`<template x-shadowrootmode=closed>`);
  expect(defuse("<p>about srcdoc and shadowrootmode</p>")).toBe("<p>about srcdoc and shadowrootmode</p>");
});

test("defuse keeps every byte it does not replace", () => {
  const all = Array.from({ length: 256 }, (_, i) => String.fromCharCode(i)).filter(c => c !== "<").join("");
  expect(defuse(`${all}<link rel=icon href=x>${all}`)).toBe(`${all}<meta rel=icon href=x>${all}`);
  expect(defuse(`<p>\xc3\xa9\xff</p><link rel=stylesheet href="\xc3\xa9.css">`)).toBe(`<p>\xc3\xa9\xff</p><style>@import "\xc3\xa9.css";</style>`);
});
