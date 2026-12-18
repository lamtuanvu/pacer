import type { Finding, Report } from "./types";

/** `layout.overflow`: text that is wider than its box, or cut off. */
export function overflowFindings(report: Report): Finding[] {
  const out: Finding[] = [];
  for (const e of report.elements) {
    if (!(e.overflowX || e.clipped) || !e.text.trim()) continue;
    out.push({ rule: "layout.overflow", severity: "warn", message: e.clipped ? "text is cut off by its box" : "text is wider than its box", ...(e.selector ? { selector: e.selector } : {}) });
  }
  return out;
}
