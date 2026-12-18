/**
 * The deterministic checks of a design board. `checkBoard(boardHtml, tokens, report)` is pure: the same board, tokens and
 * report give the same findings, sorted by rule and then selector. No model, no network, nothing read from disk here (the
 * tools read the files and pass data in `CheckContext`). Bounded and linear in the size of the board and the report.
 */
import { componentSignatures, duplicateFindings } from "./components";
import { contrastFindings } from "./contrast";
import { staleFindings } from "./freshness";
import { parseHtml, type HtmlDoc } from "./html";
import { assetFindings, linkedSheets, linkFindings } from "./links";
import { nameFindings } from "./names";
import { networkFindings } from "./network";
import { overflowFindings } from "./overflow";
import { computedColorFindings, fontFindings, sizeFindings, staticColorFindings, unverifiedColorFindings } from "./tokens";
import type { CheckContext, Finding, Report, ReportElement, Tokens } from "./types";

export type { CheckContext, ComponentSignature, Finding, Report, ReportElement } from "./types";
export { componentSignatures } from "./components";
export { boardAssets, resolveLocal, sheetRefs } from "./links";
export { parseHtml } from "./html";

export const NO_RENDERER = "Not verified: no renderer";
export const REPORT_TRUNCATED = "Not verified: report truncated";
/** Findings of one rule that are listed; the rest are counted in one more. The host takes at most 200 findings. */
export const PER_RULE_MAX = 15;
export const FINDINGS_MAX = 200;
export const RENDER_ELEMENTS_MAX = 5000;

const cmp = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);

/** The report a page uploaded, or null when it is not one. Every field is checked: a board's own script can forge it. */
export function readReport(value: unknown): Report | null {
  const rec = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
  if (!rec(value) || value.v !== 1 || !Array.isArray(value.elements)) return null;
  const str = (v: unknown, max: number) => (typeof v === "string" ? v.slice(0, max) : "");
  const num = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : 0);
  const four = (v: unknown) => (Array.isArray(v) && v.length === 4 ? v.map(num) : [0, 0, 0, 0]);
  const elements: ReportElement[] = [];
  for (const raw of value.elements.slice(0, RENDER_ELEMENTS_MAX)) {
    if (!rec(raw) || !rec(raw.rect)) continue;
    elements.push({
      selector: str(raw.selector, 512), tag: str(raw.tag, 64), rect: { x: num(raw.rect.x), y: num(raw.rect.y), w: num(raw.rect.w), h: num(raw.rect.h) }, text: str(raw.text, 200),
      color: str(raw.color, 200), background: str(raw.background, 200), fontFamily: str(raw.fontFamily, 200), fontSize: num(raw.fontSize), fontWeight: num(raw.fontWeight), lineHeight: num(raw.lineHeight),
      radius: four(raw.radius), padding: four(raw.padding), gap: typeof raw.gap === "number" && Number.isFinite(raw.gap) ? raw.gap : null,
      overflowX: raw.overflowX === true, overflowY: raw.overflowY === true, clipped: raw.clipped === true,
      role: typeof raw.role === "string" ? raw.role.slice(0, 64) : null, name: typeof raw.name === "string" ? raw.name.slice(0, 200) : null,
      focusable: raw.focusable === true, href: typeof raw.href === "string" ? raw.href.slice(0, 512) : null,
    });
  }
  const viewport = rec(value.viewport) ? { w: num(value.viewport.w), h: num(value.viewport.h) } : { w: 0, h: 0 };
  return {
    v: 1, board: str(value.board, 128), hash: str(value.hash, 128), viewport, theme: value.theme === "dark" ? "dark" : "light", truncated: value.truncated === true || value.elements.length > RENDER_ELEMENTS_MAX, elements,
    ...(typeof value.pageBackground === "string" ? { pageBackground: value.pageBackground.slice(0, 200) } : {}),
  };
}

/** Sorted by rule, then selector (then message, theme and viewport so the order never depends on the input order); repeats dropped; each rule capped. */
export function finish(findings: readonly Finding[]): Finding[] {
  const seen = new Set<string>();
  const unique = findings.filter(f => { const key = JSON.stringify([f.rule, f.selector ?? "", f.message, f.theme ?? "", f.viewport ?? ""]); if (seen.has(key)) return false; seen.add(key); return true; });
  unique.sort((a, b) => cmp(a.rule, b.rule) || cmp(a.selector ?? "", b.selector ?? "") || cmp(a.message, b.message) || cmp(a.theme ?? "", b.theme ?? "") || cmp(a.viewport ?? "", b.viewport ?? ""));
  const out: Finding[] = [], per = new Map<string, number>();
  for (const f of unique) {
    const n = (per.get(f.rule) ?? 0) + 1;
    per.set(f.rule, n);
    if (n <= PER_RULE_MAX) out.push(f);
  }
  for (const [rule, n] of per) if (n > PER_RULE_MAX) {
    const sample = unique.find(f => f.rule === rule)!;
    out.push({ rule, severity: sample.severity, message: `${n - PER_RULE_MAX} more findings of this rule are not listed` });
  }
  out.sort((a, b) => cmp(a.rule, b.rule) || cmp(a.selector ?? "", b.selector ?? "") || cmp(a.message, b.message));
  return out.slice(0, FINDINGS_MAX);
}

/** What does not need a render: the markup alone, and the design system when there is one. */
function staticFindings(doc: HtmlDoc, tokens: Tokens, ctx: CheckContext): Finding[] {
  const out: Finding[] = [
    ...networkFindings(doc, linkedSheets(doc, ctx)),
    ...linkFindings(doc, ctx),
    ...assetFindings(doc, ctx),
  ];
  for (const limit of doc.limits) out.push({ rule: "check.limits", severity: "info", message: `Not fully checked: ${limit}` });
  if (tokens) out.push(...staticColorFindings(doc, tokens), ...staleFindings(ctx.source));
  return out;
}

/** Elements a screen reader skips: `alt=""`, `role` presentation or none, and everything inside `aria-hidden="true"`. */
export function decorativeSelectors(doc: HtmlDoc): Set<string> {
  const out = new Set<string>(), hidden = new Map<HtmlDoc["nodes"][number], boolean>();
  for (const node of doc.nodes) {
    const own = node.attrs["aria-hidden"]?.trim().toLowerCase() === "true";
    const inherited = node.parent ? hidden.get(node.parent) === true : false;
    hidden.set(node, own || inherited);
    const role = node.attrs.role?.trim().toLowerCase();
    const decorative = hidden.get(node) === true || role === "presentation" || role === "none" || (node.tag === "img" && node.attrs.alt !== undefined && node.attrs.alt.trim() === "");
    if (decorative && node.selector) out.add(node.selector);
  }
  return out;
}

function renderFindings(doc: HtmlDoc, tokens: Tokens, report: Report, ctx: CheckContext, viewport?: Finding["viewport"]): Finding[] {
  const out: Finding[] = [...contrastFindings(report, tokens), ...unverifiedColorFindings(report, tokens !== null), ...nameFindings(report, decorativeSelectors(doc)), ...overflowFindings(report)];
  if (tokens) {
    out.push(...computedColorFindings(report, tokens), ...sizeFindings(report, tokens), ...fontFindings(report, tokens));
    if (ctx.components?.length) {
      const classes = new Map<string, ReadonlySet<string>>();
      for (const node of doc.nodes) if (node.selector) classes.set(node.selector, node.classes);
      out.push(...duplicateFindings(report, classes, ctx.components));
    }
  }
  if (report.truncated) out.push({ rule: "render.unverified", severity: "block", message: REPORT_TRUNCATED });
  return out.map(f => ({ ...f, theme: report.theme, ...(viewport ? { viewport } : {}) }));
}

export interface RenderedReport { report: Report; viewport?: Finding["viewport"] }

/** The checks for a board with any number of reports (one per viewport and theme); with none, render-dependent rules are not verified. */
export function checkBoardReports(boardHtml: string, tokens: Tokens, reports: readonly RenderedReport[], ctx: CheckContext = {}): Finding[] {
  const doc = parseHtml(boardHtml);
  const out = staticFindings(doc, tokens, ctx);
  if (!reports.length) out.push({ rule: "render.unverified", severity: "block", message: NO_RENDERER });
  for (const { report, viewport } of reports) out.push(...renderFindings(doc, tokens, report, ctx, viewport));
  out.push(...ctx.extra ?? []);
  return finish(out);
}

/** The checks for one board: pure over its markup, the design system's tokens (null when it has none) and its layout report (null when no renderer made one). */
export function checkBoard(boardHtml: string, tokens: Tokens, report: Report | null, ctx: CheckContext = {}): Finding[] {
  return checkBoardReports(boardHtml, tokens, report ? [{ report }] : [], ctx);
}
