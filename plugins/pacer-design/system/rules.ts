import { tokensCss } from "./css";
import { serializeTokens, type TokenSet } from "./tokens";

/** What `system-init create` writes: a neutral starter the agent then edits. */
export function starterTokens(): TokenSet {
  return {
    color: {
      bg: { light: "#ffffff", dark: "#0b0b0f" },
      surface: { light: "#f5f5f7", dark: "#17171c" },
      text: { light: "#18181b", dark: "#fafafa" },
      "text-muted": { light: "#52525b", dark: "#a1a1aa" },
      border: { light: "#d4d4d8", dark: "#3f3f46" },
      primary: { light: "#1d4ed8", dark: "#93c5fd" },
      "on-primary": { light: "#ffffff", dark: "#0b0b0f" },
      danger: { light: "#b91c1c", dark: "#fca5a5" },
    },
    fontFamily: { sans: "system-ui, -apple-system, 'Segoe UI', sans-serif", mono: "ui-monospace, Menlo, Consolas, monospace" },
    fontSize: [12, 14, 16, 20, 24, 32],
    fontWeight: [400, 500, 600, 700],
    lineHeight: [16, 20, 24, 28, 32, 40],
    space: [4, 8, 12, 16, 24, 32, 48],
    radius: [4, 8, 12, 999],
    shadow: { sm: "0 1px 2px rgb(0 0 0 / .12)", md: "0 4px 12px rgb(0 0 0 / .16)" },
    motion: { fast: "120ms", base: "200ms" },
  };
}

export const STARTER_RULES = `# Design rules

These rules bind every board of this project. Edit them to say what this product looks like.

- Use only the tokens in \`tokens.css\` (link it from every board): colours as \`var(--name)\`, sizes, spacing and radii from the scales.
- Use the components in \`components/\` before writing a new one; copy their classes and markup.
- Text is at least 14px; body text meets 4.5:1 contrast against its background in light and dark.
- Every control has a visible label or an accessible name, and a visible focus state.
- Show the empty, loading and error states of any screen that has data.
- Boards are standard HTML and CSS with local assets only: no network references, no scripts that fetch.
`;

export const STARTER_COMPONENTS_CSS = `/* Starter components. They use only tokens.css custom properties. */
.btn { display: inline-flex; align-items: center; gap: var(--space-8); padding: var(--space-8) var(--space-16); border: 1px solid var(--border); border-radius: var(--radius-8); background: var(--surface); color: var(--text); font: var(--font-weight-500) var(--font-size-14)/var(--line-height-20) var(--font-sans); cursor: pointer; }
.btn-primary { background: var(--primary); border-color: var(--primary); color: var(--on-primary); }
.btn:focus-visible { outline: 2px solid var(--primary); outline-offset: 2px; }
.card { padding: var(--space-16); border: 1px solid var(--border); border-radius: var(--radius-12); background: var(--surface); color: var(--text); }
.field { display: grid; gap: var(--space-4); font: var(--font-size-14)/var(--line-height-20) var(--font-sans); color: var(--text); }
.field input { padding: var(--space-8) var(--space-12); border: 1px solid var(--border); border-radius: var(--radius-8); background: var(--bg); color: var(--text); font: inherit; }
`;

/** Example markup, one file per component: what an agent copies. */
export const STARTER_COMPONENT_EXAMPLES: Record<string, string> = {
  "button.html": `<button class="btn btn-primary" type="button">Save</button>\n<button class="btn" type="button">Cancel</button>\n`,
  "card.html": `<section class="card">\n  <h2>Title</h2>\n  <p>Supporting text.</p>\n</section>\n`,
  "field.html": `<label class="field">Name\n  <input type="text" name="name" />\n</label>\n`,
};

/** The files `system-init create` writes below `system/`. */
export function starterFiles(): Record<string, string> {
  const tokens = starterTokens();
  return {
    "tokens.json": `${JSON.stringify(serializeTokens(tokens), null, 2)}\n`,
    "tokens.css": tokensCss(tokens),
    "RULES.md": STARTER_RULES,
    "components/components.css": STARTER_COMPONENTS_CSS,
    ...Object.fromEntries(Object.entries(STARTER_COMPONENT_EXAMPLES).map(([name, html]) => [`components/${name}`, html])),
  };
}

/** Rules for a system whose source gave none: the same house rules, as a start. */
export const DEFAULT_RULES = STARTER_RULES;
