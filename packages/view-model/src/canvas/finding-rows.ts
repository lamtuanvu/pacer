// Findings as a person reads them, shared by the service and the app. No storage here: the app bundle imports it.

import { FINDING_SEVERITIES } from "@pacer/protocol-schema/client/params/canvas";
export { FINDING_SEVERITIES };
export type FindingSeverity = (typeof FINDING_SEVERITIES)[number];

export interface Finding {
  id: string; projectId: string; board: string; view: string;
  /** The board's content hash the finding was made for. */
  hash: string;
  plugin: string; rule: string; severity: FindingSeverity;
  /** Plain text, one line, at most 500 characters: the plugin's words are never markup. */
  message: string;
  selector?: string; viewport?: "phone" | "tablet" | "desktop"; theme?: "light" | "dark";
  /** Set on a blocking finding the person overrode for the board's current content (a view of the finding, never stored). */
  overridden?: true;
}

/**
 * One finding as a person reads it: a rule on an element that fires in both themes is one row that lists both
 * ("light, dark"). Every count a person sees ("3 blocking") counts rows, in the CLI and in the app; the stored findings
 * stay one per theme, which is what a plugin gave and what a stale-content check compares.
 */
export type FindingRow = Finding & { themes: ("light" | "dark")[] };
const THEME_ORDER = ["light", "dark"] as const;
/** The identity of a row: everything about a finding except its theme and id. */
export const rowKey = (f: Finding): string => JSON.stringify([f.view, f.board, f.plugin, f.rule, f.severity, f.message, f.selector ?? "", f.viewport ?? ""]);
/** Merges findings that differ only in theme; the first of each keeps its id, order is kept. */
export function groupFindings(list: readonly Finding[]): FindingRow[] {
  const rows = new Map<string, FindingRow>();
  for (const f of list) {
    const key = rowKey(f), row = rows.get(key);
    if (!row) rows.set(key, { ...f, themes: f.theme ? [f.theme] : [] });
    else {
      if (f.theme && !row.themes.includes(f.theme)) row.themes = THEME_ORDER.filter(t => t === f.theme || row.themes.includes(t));
      if (f.overridden) row.overridden = true;
    }
  }
  return [...rows.values()];
}
