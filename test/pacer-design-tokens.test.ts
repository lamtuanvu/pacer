// The design system format of pacer-design: parsing, CSS, the two source adapters and the source hash. No host involved.
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { tokensCss } from "../plugins/pacer-design/system/css";
import { adapterCssVars } from "../plugins/pacer-design/system/adapter-css-vars";
import { adapterPacer } from "../plugins/pacer-design/system/adapter-pacer";
import { starterTokens } from "../plugins/pacer-design/system/rules";
import { detectAdapter, memoryFiles, sourceHash } from "../plugins/pacer-design/system/source";
import { parseTokens, serializeTokens, TokenError } from "../plugins/pacer-design/system/tokens";

const fixture = (path: string) => readFileSync(new URL(`./fixtures/design/${path}`, import.meta.url), "utf8");
const pacerFiles = () => memoryFiles({ "tokens.json": fixture("pacer-ds/tokens.json"), "components.css": fixture("pacer-ds/components.css") });
const cssFiles = () => memoryFiles({ "theme.css": fixture("css-vars/theme.css"), "RULES.md": fixture("css-vars/RULES.md") });

test("parseTokens reads nested groups, aliases and both dark forms", () => {
  const t = parseTokens({
    color: {
      brand: { primary: { $type: "color", $value: "#0a5cff", $extensions: { dark: "#6ea0ff" } }, hover: { $value: "{color.brand.primary}" } },
      ink: { $value: { light: "#111111", dark: "{color.brand.primary}" } },
      muted: { $value: "#777777" },
    },
    fontFamily: { sans: { $value: "Inter, sans-serif" } },
    fontSize: { base: { $value: "16px" }, small: { $value: "0.75rem" }, big: { $value: { value: 24, unit: "px" } } },
    fontWeight: { bold: { $value: "bold" }, body: { $value: 400 } },
    lineHeight: { tight: { $value: 20 } },
    space: { a: { $value: "{fontSize.base}" }, b: { $value: "8px" } },
    radius: { card: { $value: "12px" } },
    shadow: { card: { $value: "0 1px 2px rgb(0 0 0 / .2)" } },
    motion: { fast: { $value: "150ms" } },
    unknownGroup: { x: { $value: "kept out" } },
  });
  expect(t.color["brand.primary"]).toEqual({ light: "#0a5cff", dark: "#6ea0ff" });
  // An alias takes the target's value, in the mode asked for.
  expect(t.color["brand.hover"]).toEqual({ light: "#0a5cff" });
  expect(t.color.ink).toEqual({ light: "#111111", dark: "#6ea0ff" });
  expect(t.fontSize).toEqual([12, 16, 24]);
  expect(t.fontWeight).toEqual([400, 700]);
  expect(t.space).toEqual([8, 16]);
  expect(t.lineHeight).toEqual([20]);
  expect(t.radius).toEqual([12]);
  expect(t.fontFamily.sans).toBe("Inter, sans-serif");
  expect(t.shadow.card).toContain("rgb(0 0 0");
  expect(t.motion.fast).toBe("150ms");
});

test("parseTokens rejects a cycle, a dangling alias, bad shapes and values that could break out of CSS", () => {
  const bad = (json: unknown) => { try { parseTokens(json); return null; } catch (e) { expect(e).toBeInstanceOf(TokenError); return (e as Error).message; } };
  expect(bad({ color: { a: { $value: "{color.b}" }, b: { $value: "{color.a}" } } })).toMatch(/alias cycle/);
  expect(bad({ color: { a: { $value: "{color.a}" } } })).toMatch(/alias cycle/);
  expect(bad({ color: { a: { $value: "{color.nope}" } } })).toMatch(/names no token/);
  expect(bad({ color: { a: { $value: "red; } body { display: none" } } })).toMatch(/not allowed/);
  expect(bad({ color: { a: { $value: "url(https://example.com/x.png)" } } })).toMatch(/not allowed/);
  expect(bad({ color: { a: { $value: "red /* x */" } } })).toMatch(/not allowed/);
  expect(bad({ fontSize: { a: { $value: "-4px" } } })).toMatch(/non-negative/);
  expect(bad({ fontSize: { a: { $value: "big" } } })).toMatch(/pixels/);
  expect(bad({ color: { "a b": { $value: "red" } } })).toMatch(/names are/);
  expect(bad({ color: { $value: "red" } })).toMatch(/group/);
  expect(bad({ space: { $value: 4 } })).toMatch(/group/);
  expect(bad([])).toMatch(/expected an object/);
  expect(bad(null)).toMatch(/expected an object/);
});

test("tokensCss is deterministic, whatever order the tokens came in, and emits dark values in both forms", () => {
  const t = starterTokens();
  const reversed = { ...t, color: Object.fromEntries(Object.entries(t.color).reverse()), fontFamily: Object.fromEntries(Object.entries(t.fontFamily).reverse()), space: [...t.space].reverse() };
  expect(tokensCss(reversed)).toBe(tokensCss(t));
  const css = tokensCss(t);
  expect(css).toContain("--bg: #ffffff;");
  expect(css).toContain("--space-8: 8px;");
  expect(css).toContain("--font-size-14: 14px;");
  expect(css).toContain("--radius-12: 12px;");
  expect(css).toContain("--font-sans: system-ui");
  // Dark: under the media query, and under a class.
  const media = css.slice(css.indexOf("@media (prefers-color-scheme: dark)"), css.indexOf(".theme-dark"));
  expect(media).toContain(":root:not(.theme-light)");
  expect(media).toContain("--bg: #0b0b0f;");
  expect(css).toMatch(/\.theme-dark \{[^}]*--bg: #0b0b0f;/);
  expect(css).toMatch(/\.theme-light \{[^}]*--bg: #ffffff;/);
  // A system with no dark value has no dark blocks.
  expect(tokensCss({ ...t, color: { x: { light: "#fff" } } })).not.toContain("prefers-color-scheme");
});

test("serializeTokens and parseTokens round-trip", () => {
  const t = starterTokens();
  expect(parseTokens(JSON.parse(JSON.stringify(serializeTokens(t))))).toEqual(t);
  const dotted = { ...t, color: { "brand.primary": { light: "#123456" } } };
  expect(parseTokens(serializeTokens(dotted)).color).toEqual(dotted.color);
});

test("adapter-pacer reads pacer's own schema as it is: every colour and size token", async () => {
  const files = pacerFiles();
  expect(await detectAdapter(files)).toBe(adapterPacer);
  const read = await adapterPacer.read(files);
  const source = JSON.parse(fixture("pacer-ds/tokens.json"));
  for (const token of source.color.tokens) expect(read.tokens.color[token.name], token.name).toEqual({ light: token.value.light, dark: token.value.dark });
  expect(Object.keys(read.tokens.color)).toHaveLength(source.color.tokens.length);
  for (const group of ["spacing", "radius"]) for (const token of source[group].tokens) {
    if (!/^\d+(\.\d+)?px$/.test(token.value)) continue;
    expect(group === "radius" ? read.tokens.radius : read.tokens.space, `${group} ${token.name}`).toContain(parseFloat(token.value));
  }
  // Component geometry is not a scale (P3-R25): it stays out of the token set and is kept apart, as given.
  expect(read.tokens.space).not.toContain(28);
  expect(read.tokens.space).not.toContain(44);
  expect(read.sizes["control-compact"]).toBe("28px");
  expect(Object.keys(read.sizes)).toHaveLength(source.size.tokens.length);
  expect(read.rules).toContain("## Component sizes");
  expect(read.rules).toContain("`control-compact`: 28px");
  expect(read.skipped).toEqual([]);
  expect(read.tokens.fontSize).toEqual([11, 12, 13, 16, 22, 28]);
  expect(read.tokens.lineHeight).toEqual([14, 16, 18, 19, 22, 24, 26, 34]);
  expect(read.tokens.fontWeight).toEqual([400, 600, 650]);
  expect(read.tokens.fontFamily.sans).toContain("system-ui");
  expect(read.tokens.shadow["shadow-popover"]).toContain("rgb(0 0 0");
  expect(read.tokens.motion["motion-fast"]).toBe("150ms");
  expect(read.componentsCss).toContain(".btn");
  expect(read.rules).toContain("`surface-page`");
  // The tokens survive the format the project keeps them in; the sizes are in the file and the CSS, not in the set.
  expect(parseTokens(serializeTokens(read.tokens, read.sizes))).toEqual(read.tokens);
  expect(JSON.stringify(serializeTokens(read.tokens, read.sizes))).toContain('"control-compact"');
  expect(tokensCss(read.tokens, read.sizes)).toContain("--size-control-compact: 28px;");
});

test("adapter-css-vars reads custom properties from :root, with dark overrides and resolved var()", async () => {
  const files = cssFiles();
  expect(await detectAdapter(files)).toBe(adapterCssVars);
  const read = await adapterCssVars.read(files);
  expect(read.tokens.color.brand).toEqual({ light: "#0a5cff", dark: "#6ea0ff" });
  expect(read.tokens.color.ink).toEqual({ light: "#111111", dark: "#f5f5f5" });
  expect(read.tokens.color["ink-soft"]).toEqual({ light: "#111111" });
  expect(read.tokens.space).toEqual([4, 8]);
  expect(read.tokens.radius).toEqual([10]);
  expect(read.tokens.fontSize).toEqual([16]);
  expect(read.tokens.fontWeight).toEqual([700]);
  expect(read.tokens.fontFamily.body).toContain("Inter");
  expect(read.tokens.shadow["shadow-card"]).toContain("rgb(");
  expect(read.tokens.motion["transition-fast"]).toBe("150ms ease-out");
  // Not a colour, and scoped to a component rather than :root.
  expect(Object.keys(read.tokens.color)).not.toContain("display");
  expect(Object.keys(read.tokens.color)).not.toContain("local");
  expect(read.rules).toContain("--brand");
  expect(read.componentsCss).toBeNull();
});

test("a folder no adapter recognises is not a source", async () => {
  const files = memoryFiles({ "readme.md": "hello", "tokens.json": JSON.stringify({ not: "pacer's schema" }), "a.css": ".x { color: red }" });
  expect(await detectAdapter(files)).toBeNull();
  expect(await sourceHash(files)).toBeNull();
  expect(await detectAdapter(memoryFiles({}))).toBeNull();
});

test("sourceHash is stable, and changes with any file the adapter reads", async () => {
  const base = await sourceHash(pacerFiles());
  expect(base).toMatch(/^[0-9a-f]{64}$/);
  expect(await sourceHash(pacerFiles())).toBe(base);
  const changedCss = memoryFiles({ "tokens.json": fixture("pacer-ds/tokens.json"), "components.css": ".btn { color: red }" });
  expect(await sourceHash(changedCss)).not.toBe(base);
  const changedTokens = memoryFiles({ "tokens.json": fixture("pacer-ds/tokens.json").replace("#ffffff", "#fffffe"), "components.css": fixture("pacer-ds/components.css") });
  expect(await sourceHash(changedTokens)).not.toBe(base);
  // A file the adapter does not read does not matter.
  expect(await sourceHash(memoryFiles({ "tokens.json": fixture("pacer-ds/tokens.json"), "components.css": fixture("pacer-ds/components.css"), "notes.txt": "x" }))).toBe(base);
  const css = await sourceHash(cssFiles());
  expect(css).not.toBe(base);
  expect(await sourceHash(memoryFiles({ "theme.css": fixture("css-vars/theme.css").replace("#0a5cff", "#0a5cfe"), "RULES.md": fixture("css-vars/RULES.md") }))).not.toBe(css);
});

const pollutes = () => ["polluted", "evil", "x2"].filter(key => key in {});

test("names that reach for the prototype never build or change an object they should not", async () => {
  const before = Object.getOwnPropertyNames(Object.prototype).length;
  const attempts = [
    { color: { constructor: { polluted: { $value: "#fff" } } } },
    JSON.parse('{"color":{"__proto__":{"evil":{"$value":"#fff"}}}}'),
    { prototype: { a: { $value: "#fff" } }, color: { prototype: { $value: "#fff" } } },
    { color: { "constructor.polluted": { $value: "#fff" } } },
  ];
  for (const json of attempts) expect(() => parseTokens(json)).toThrow(TokenError);
  // The serialiser takes names only from a token set, and builds with null-prototype nodes.
  const hostile = { ...starterTokens(), color: { "constructor.polluted": { light: "#fff" }, "__proto__.evil": { light: "#000" } } };
  const out = JSON.stringify(serializeTokens(hostile));
  expect(out).toContain("polluted");
  expect(pollutes()).toEqual([]);
  expect(Object.getOwnPropertyNames(Object.prototype)).toHaveLength(before);
  expect(({} as any).polluted).toBeUndefined();
  expect(({} as any).evil).toBeUndefined();

  // Adapters validate names with the same rules: such a name is left out and reported.
  const pacer = JSON.parse(fixture("pacer-ds/tokens.json"));
  pacer.color.tokens.push({ name: "__proto__.evil", value: { light: "#fff", dark: "#000" } }, { name: "constructor", value: "#123456" }, { name: "prototype.x", value: "#123456" });
  pacer.shadow.tokens.push({ name: "__proto__.x2", value: "0 0 1px red" });
  const read = await adapterPacer.read(memoryFiles({ "tokens.json": JSON.stringify(pacer) }));
  expect(read.skipped.sort()).toEqual(["__proto__.evil", "__proto__.x2", "constructor", "prototype.x"]);
  const css = await adapterCssVars.read(memoryFiles({ "a.css": ":root { --__proto__: #fff; --constructor: #000; --__proto__.x2: #111; --ok: #222; }" }));
  expect(Object.keys(css.tokens.color)).toEqual(["ok"]);
  expect(css.skipped).toEqual(["__proto__", "__proto__.x2", "constructor"]);
  expect(pollutes()).toEqual([]);
});

test("an alias chain is bounded: a 5000-token chain is refused in well under a second, and a short chain resolves", () => {
  const chain: Record<string, unknown> = { t0: { $value: "#123456" } };
  for (let i = 1; i < 5000; i++) chain[`t${i}`] = { $value: `{color.t${i - 1}}` };
  const started = performance.now();
  expect(() => parseTokens({ color: chain })).toThrow(/at most 32 aliases/);
  expect(performance.now() - started).toBeLessThan(1000);
  const short: Record<string, unknown> = { t0: { $value: "#123456" } };
  for (let i = 1; i < 30; i++) short[`t${i}`] = { $value: `{color.t${i - 1}}` };
  const t = parseTokens({ color: short });
  expect(t.color.t29).toEqual({ light: "#123456" });
  // Many tokens, no chain: also quick, and capped.
  const many: Record<string, unknown> = {};
  for (let i = 0; i < 5000; i++) many[`c${i}`] = { $value: "#abcdef" };
  const quick = performance.now();
  expect(Object.keys(parseTokens({ color: many }).color)).toHaveLength(5000);
  expect(performance.now() - quick).toBeLessThan(1000);
  many.extra = { $value: "#abcdef" };
  expect(() => parseTokens({ color: many })).toThrow(/more than 5000 tokens/);
});

test("a value that is unbalanced or can fetch is not a token value", () => {
  const bad = (value: string) => expect(() => parseTokens({ color: { a: { $value: value } } }), value).toThrow(TokenError);
  for (const value of ['"abc', "'abc", `a "b'`, 'image-set("a.png" 1x)', '-webkit-image-set(x)', 'src("a")', "url(x)", "URL (x)", "image(x)", "cross-fade(a, b)",
    "@import x", "http://example.com/a", "https://example.com", "//example.com/a", "red /* x */", "a;b"]) bad(value);
  for (const value of ["#fff", "rgb(0 0 0 / .13)", "'Segoe UI', sans-serif", '"Inter", system-ui', "0 1px 2px rgb(0 0 0 / .2)", "color-mix(in srgb, red 20%, white)"])
    expect(() => parseTokens({ color: { a: { $value: value } } }), value).not.toThrow();
});

test("an extracted system round-trips: every name the adapters keep is a name parseTokens accepts", async () => {
  const read = await adapterCssVars.read(memoryFiles({ "a.css": ":root { --_x: #111; --a.b: #222; --ok: #333; --font-_odd: 'X', serif; --shadow-_s: 0 0 1px red; }" }));
  expect(Object.keys(read.tokens.color).sort()).toEqual(["a.b", "ok"]);
  expect(read.skipped).toContain("_x");
  expect(parseTokens(serializeTokens(read.tokens, read.sizes))).toEqual(read.tokens);
});

test("css-vars reads css files in subfolders, with a bound on depth and on how many", async () => {
  const files = memoryFiles({
    "styles/base/theme.css": ":root { --brand: #112233; --space-8: 8px; }",
    "styles/dark.css": ":root { --accent: #445566; }",
    "node_modules/pkg/skip.css": ":root { --skipped: #ffffff; }",
    ".cache/hidden.css": ":root { --hidden: #ffffff; }",
    "a/b/c/d/e/f/deep.css": ":root { --too-deep: #ffffff; }",
  });
  const adapter = await detectAdapter(files);
  expect(adapter?.id).toBe("css-vars");
  expect(await adapter!.inputs(files)).toEqual(["styles/base/theme.css", "styles/dark.css"]);
  const read = await adapter!.read(files);
  expect(Object.keys(read.tokens.color).sort()).toEqual(["accent", "brand"]);
  expect(read.tokens.space).toEqual([8]);
  // The hash follows a change in a subfolder.
  const before = await sourceHash(files);
  const changed = memoryFiles({ "styles/base/theme.css": ":root { --brand: #112234; --space-8: 8px; }", "styles/dark.css": ":root { --accent: #445566; }" });
  expect(await sourceHash(changed)).not.toBe(before);
  const many = memoryFiles(Object.fromEntries(Array.from({ length: 30 }, (_, i) => [`s/f${String(i).padStart(2, "0")}.css`, `:root { --c${i}: #0000${(i % 10)}0; }`])));
  expect((await detectAdapter(many)!.then(a => a!.inputs(many))).length).toBe(20);
});
