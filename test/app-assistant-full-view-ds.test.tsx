import { expect, test } from "bun:test";
import { renderToString } from "preact-render-to-string";
import { readFileSync } from "node:fs";
import { Button, IconButton } from "../app/src/ds/Button";
import { AuroraControls, AuroraTitle } from "../app/src/ds/AuroraSheet";
import { readTokens } from "../app/tokens-gen";
import { createKeyRegistry } from "../app/src/keys/registry";

// The full view's header controls and title are design-system variants, not consumer overrides (UI-19, UI-21, UI-9).
test("button_pill_shape_and_glass_variant_are_ds_variants", () => {
  const pill = renderToString(<Button shape="pill" variant="secondary">Fork chat</Button>);
  expect(pill).toContain("pc-btn--pill");
  expect(pill).toContain("pc-btn--secondary");
  const glass = renderToString(<IconButton aria-label="Hide chats" icon="panel-left" variant="glass" shape="pill" aria-pressed />);
  expect(glass).toContain("pc-btn--glass");
  expect(glass).toContain("pc-btn--pill");
  const css = readFileSync("app/src/ds/components.css", "utf8");
  for (const rule of [".pc-btn--pill{", ".pc-btn--glass{", ".pc-btn--glass[aria-pressed=false]{", ".pc-aurora-controls{", ".pc-aurora-title{"]) expect(css).toContain(rule);
});

test("aurora_controls_and_title_render_a_named_group_and_a_heading", () => {
  const group = renderToString(<AuroraControls label="Assistant size"><Button shape="pill" variant="quiet">Expand</Button></AuroraControls>);
  expect(group).toContain('role="group"');
  expect(group).toContain('aria-label="Assistant size"');
  expect(group).toContain("pc-aurora-controls");
  const title = renderToString(<AuroraTitle title="Why reviews pile up" />);
  expect(title).toMatch(/^<h2 [^>]*class="pc-aurora-title"/);
  expect(title).toContain('title="Why reviews pile up"');
});

test("the_assistant_stylesheet_adds_no_overrides_of_ds_primitives", () => {
  const css = readFileSync("app/src/shell/assistant/assistant.css", "utf8");
  // The Button overrides that were on main before the full view; none may be added.
  const known = new Set([".pc-btn.pc-assistant-chat", ".pc-btn.pc-assistant-pill", ".pc-btn.pc-assistant-pill--agent", ".pc-btn.pc-assistant-pill--title", ".pc-btn.pc-assistant-run__toggle", ".pc-btn.pc-assistant-tool__head"]);
  const found = [...css.matchAll(/\.pc-btn\.([a-z_-]+)/g)].map(m => `.pc-btn.${m[1]}`);
  expect(found.filter(sel => !known.has(sel))).toEqual([]);
  // Nor restyles a DS control or heading from a consumer selector, nor the app frame.
  expect(css).not.toMatch(/\.pc-search-input\{[^}]*margin/);
  expect(css).not.toMatch(/pc-assistant-full__title h2|pc-assistant-chat-panel__head strong\{[^}]*font-size/);
  expect(css).not.toContain(".pc-app--covered");
  expect(css).not.toMatch(/\.pc-aurora__lead \.pc-btn/);
  const catalog = readFileSync("docs/design-system.md", "utf8");
  for (const name of ['shape="pill"', "`glass`", "`AuroraControls`", "`AuroraTitle`"]) expect(catalog).toContain(name);
});

// Contrast of muted text on the light frosted panel over the darkest aurora colour behind it, with some margin (F6).
test("muted_text_on_the_light_frosted_panel_keeps_contrast_over_the_darkest_aurora", () => {
  const tokens = readTokens("app/src/ds");
  const colour = (name: string) => tokens.color.tokens.find(t => t.name === name)!.value.light;
  const share = Number(/(\d+)%/.exec(colour("assistant-glass"))![1]) / 100;
  const rgb = (hex: string) => hex.slice(1).match(/../g)!.map(v => parseInt(v, 16));
  const lum = (c: number[]) => c.map(v => { const x = v / 255; return x <= .04045 ? x / 12.92 : ((x + .055) / 1.055) ** 2.4; }).reduce((s, v, i) => s + v * [.2126, .7152, .0722][i]!, 0);
  const ratio = (a: number[], b: number[]) => { const [hi, lo] = [lum(a), lum(b)].sort((x, y) => y - x); return (hi! + .05) / (lo! + .05); };
  const card = rgb(colour("surface-card")), muted = rgb(colour("ink-muted"));
  const behind = tokens.color.tokens.filter(t => /^aurora-(gradient|blob)/.test(t.name)).map(t => rgb(t.value.light));
  expect(behind.length).toBeGreaterThan(3);
  const worst = Math.min(...behind.map(a => ratio(muted, card.map((c, i) => c * share + a[i]! * (1 - share)))));
  expect(worst).toBeGreaterThanOrEqual(4.6);
});

// Shift-Mod shortcuts follow the character on the key, as the rest of the registry does (F5): Dvorak's E is on the physical D key.
test("shift_mod_shortcuts_match_the_character_not_the_physical_key", () => {
  const ran: string[] = [];
  const registry = createKeyRegistry({ controlActive: () => false, mac: true });
  registry.register({ keys: "Shift-Mod-e", label: "size", scope: "global", run: () => ran.push("e") });
  const press = (key: string, code: string) => { const event = { key, code, metaKey: true, ctrlKey: false, altKey: false, shiftKey: true, target: { tagName: "BODY" }, prevented: false, preventDefault() { event.prevented = true; } }; return registry.handle(event); };
  expect(press("E", "KeyD")).toBe(true);
  expect(press("D", "KeyE")).toBe(false);
  // A key that gives no letter (some layouts with ⌘) falls back to the physical key.
  expect(press("Dead", "KeyE")).toBe(true);
  expect(ran).toEqual(["e", "e"]);
});
