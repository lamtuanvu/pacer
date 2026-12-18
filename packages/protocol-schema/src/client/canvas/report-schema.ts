// The layout report's shape and bounds, shared by the bridge script, the canvas page and the service. A report comes out
// of an untrusted board, so every string and list in it is bounded. A board's own script can also forge its report: it is
// evidence of quality, never a permission.
import { z } from "zod";
import { SELECTOR_MAX, TEXT_MAX } from "../params/canvas";

export const REPORT_MAX_ELEMENTS = 5000, REPORT_MAX_BYTES = 2 * 1024 * 1024, REPORT_TIMEOUT_MS = 15000;
/** A page looks for a request this often when no event told it. A free page that has not claimed one after
 *  `REPORT_UNCLAIMED_MS` (a poll and a half, with a lost event's delay) is taken for gone, which leaves the rest of the deadline to render. */
export const REPORT_POLL_MS = 3000, REPORT_UNCLAIMED_MS = 5000;
/** Frame widths of a board's declared viewport, and of the canvas's viewport toggle. */
export const VIEWPORT_WIDTHS = { phone: 375, tablet: 768, desktop: 1440 } as const;

/** Embedded into the bridge script as `REPORT`. `scan` bounds the elements looked at, `size` a chunk and `total` a report, in characters. */
export const REPORT = { elements: REPORT_MAX_ELEMENTS, chunk: 200, size: 128 * 1024, total: REPORT_MAX_BYTES, scan: 50000, style: 200, href: 512 } as const;

export interface ReportElement {
  /** Finds the element again; empty when no selector within the bound does. */
  selector: string;
  tag: string;
  /** In page pixels. */
  rect: { x: number; y: number; w: number; h: number };
  /** The element's own text, without its children's. */
  text: string;
  /** Computed colours; `background` also names the background image when there is one (its addresses left out). */
  color: string; background: string;
  fontFamily: string; fontSize: number; fontWeight: number;
  /** Pixels; `normal` counts as 1.2 times the font size. */
  lineHeight: number;
  /** Pixels, clockwise from the top left corner, or from the top. */
  radius: number[]; padding: number[];
  /** Along the main axis of a flex or grid container; null elsewhere. */
  gap: number | null;
  /** The content is larger than the box, and (`clipped`) part of it is cut off. */
  overflowX: boolean; overflowY: boolean; clipped: boolean;
  role: string | null; name: string | null; focusable: boolean;
  /** As written in the board. */
  href: string | null;
}
export interface LayoutReport {
  v: 1; board: string; hash: string; viewport: { w: number; h: number }; theme: "light" | "dark"; truncated: boolean; elements: ReportElement[];
  /**
   * The computed colour the browser renders behind everything in this theme: the root's background, else the body's, else
   * the canvas colour of the page's colour scheme. Optional: reports stored before it was measured have none.
   */
  pageBackground?: string;
}

const num = z.number().finite(), style = z.string().max(REPORT.style), four = z.array(num).length(4);
export const reportElementSchema: z.ZodType<ReportElement> = z.object({
  selector: z.string().max(SELECTOR_MAX), tag: z.string().max(64),
  rect: z.object({ x: num, y: num, w: num, h: num }).strict(), text: z.string().max(TEXT_MAX),
  color: style, background: style, fontFamily: style, fontSize: num, fontWeight: num, lineHeight: num,
  radius: four, padding: four, gap: num.nullable(), overflowX: z.boolean(), overflowY: z.boolean(), clipped: z.boolean(),
  role: z.string().max(64).nullable(), name: z.string().max(TEXT_MAX).nullable(), focusable: z.boolean(), href: z.string().max(REPORT.href).nullable(),
}).strict();

/** What a page uploads; the service knows the rest of the report from its own request. */
export const reportUploadSchema = z.object({ v: z.literal(1), truncated: z.boolean(), elements: z.array(reportElementSchema).max(REPORT_MAX_ELEMENTS), pageBackground: style.optional() }).strict();

export const layoutReportSchema: z.ZodType<LayoutReport> = z.object({
  v: z.literal(1), board: z.string(), hash: z.string(), viewport: z.object({ w: z.number().int(), h: z.number().int() }).strict(), theme: z.enum(["light", "dark"]),
  truncated: z.boolean(), elements: z.array(reportElementSchema).max(REPORT_MAX_ELEMENTS), pageBackground: style.optional(),
}).strict();
