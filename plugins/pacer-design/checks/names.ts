import type { Finding, Report } from "./types";

/** `a11y.name`: a focusable element or an image with no accessible name. */
/** `ignore` holds the selectors of decorative elements: `alt=""`, `role="presentation"`/`"none"`, and anything under `aria-hidden="true"`. */
export function nameFindings(report: Report, ignore: ReadonlySet<string> = new Set()): Finding[] {
  const out: Finding[] = [];
  for (const e of report.elements) {
    if (e.role === "presentation" || e.role === "none" || ignore.has(e.selector)) continue;
    const image = e.tag === "img" || e.role === "img";
    if ((e.focusable || image) && !(e.name ?? "").trim()) out.push({ rule: "a11y.name", severity: "block", message: `${image ? "image" : `${e.role ?? e.tag} control`} has no accessible name (label, aria-label${image ? ", alt" : ""} or text)`, ...(e.selector ? { selector: e.selector } : {}) });
  }
  return out;
}
