import type { TokenSet } from "../system/tokens";

export type Severity = "block" | "warn" | "info";
export interface Finding { rule: string; severity: Severity; message: string; selector?: string; viewport?: "phone" | "tablet" | "desktop"; theme?: "light" | "dark" }

/** The layout report of phase 3a (`src/canvas/report-schema.ts`), as far as the checks read it. */
export interface ReportElement {
  selector: string; tag: string; rect: { x: number; y: number; w: number; h: number }; text: string;
  color: string; background: string; fontFamily: string; fontSize: number; fontWeight: number; lineHeight: number;
  radius: number[]; padding: number[]; gap: number | null; overflowX: boolean; overflowY: boolean; clipped: boolean;
  role: string | null; name: string | null; focusable: boolean; href: string | null;
}
export interface Report {
  v: 1; board: string; hash: string; viewport: { w: number; h: number }; theme: "light" | "dark"; truncated: boolean; elements: ReportElement[];
  /** The colour the browser rendered behind everything in this theme; absent from reports made before it was measured. */
  pageBackground?: string;
}

/** A component of the design system that a board's element may repeat without using it. */
export interface ComponentSignature { name: string; cls: string; tag: string; radius?: number[]; padding?: number[] }

/** What the board's folder and the project say; everything is data, so the checks stay pure. Absent means not known, and the rules that need it do not run. */
export interface CheckContext {
  /** The board's file, relative to the project folder, with `/` separators. */
  boardFile?: string;
  /** Files of the board index. */
  boardFiles?: ReadonlySet<string>;
  /** Whether a project-relative file exists; undefined when it cannot be told. */
  exists?: (path: string) => boolean | undefined;
  /** Text of the stylesheets the board links, by project-relative path. */
  stylesheets?: Readonly<Record<string, string>>;
  components?: readonly ComponentSignature[];
  /** `sourceHash` recorded in the index, and the hash of the linked source now. */
  source?: { recorded: string | null; current: string | null };
  /** Findings of the reader (an unreadable design system), sorted in with the rest. */
  extra?: readonly Finding[];
}
export type Tokens = TokenSet | null;
