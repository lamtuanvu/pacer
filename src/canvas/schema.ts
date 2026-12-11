// Design canvas index (canvas.json). Unknown fields are stripped, not rejected, so a
// newer writer's extra keys never break an older reader.
import { z } from "zod";
import { convertExportV3 } from "./export-v3";

export const BOARD_STATUSES = ["draft", "ready", "approved"] as const;
export type BoardStatus = (typeof BOARD_STATUSES)[number];

export interface BoardEntry {
  id: string;
  file: string;
  title: string;
  x: number;
  y: number;
  w: number;
  h: number;
  section?: string;
  viewport?: "phone" | "tablet" | "desktop";
  status: BoardStatus;
  variantOf?: string;
}

export interface CanvasIndex {
  v: 1;
  name: string;
  boards: BoardEntry[];
  sections?: { id: string; title: string }[];
  assets?: string;
  /** The canvas kind the project is for (a plugin's `canvasCheck` kind id); only the plugin that names the kind gives it meaning. */
  kind?: string;
  /** The design system's linked source and its hash when `system/` was generated from one (written by a plugin's tools). */
  system?: { source?: string; sourceHash?: string };
  /** Set when the index was read from a Claude Design export (canvas.json version 3): the folder is read-only. Never written to disk. */
  format?: "claude-design";
}

const BOARD_ID = /^[a-z0-9][a-z0-9-]{0,63}$/;
/** The grammar of a plugin id, which a kind id shares (`pluginName` in plugins/tools-protocol.ts). */
const KIND_ID = /^[a-z0-9][a-z0-9-]{1,63}$/;

const boardSchema = z.object({
  id: z.string().regex(BOARD_ID, "board id must match /^[a-z0-9][a-z0-9-]{0,63}$/"),
  file: z.string().min(1)
    .refine(f => f.toLowerCase().endsWith(".html"), "board file must end in .html")
    .refine(f => !f.split(/[/\\]/).includes(".."), "board file must not contain a .. segment")
    .refine(f => !f.startsWith("/") && !f.startsWith("\\") && !/^[A-Za-z]:/.test(f), "board file must be a relative path"),
  title: z.string(),
  x: z.number().finite(),
  y: z.number().finite(),
  w: z.number().finite().positive(),
  h: z.number().finite().positive(),
  section: z.string().optional(),
  viewport: z.enum(["phone", "tablet", "desktop"]).optional(),
  status: z.enum(BOARD_STATUSES),
  variantOf: z.string().optional(),
});

export const canvasIndexSchema = z.object({
  v: z.literal(1),
  name: z.string().min(1),
  boards: z.array(boardSchema),
  sections: z.array(z.object({ id: z.string(), title: z.string() })).optional(),
  assets: z.string().optional(),
  kind: z.string().regex(KIND_ID, "kind must be 2-64 lowercase letters, digits and hyphens").optional(),
  system: z.object({
    source: z.string().min(1).max(1024).refine(s => !s.includes("\0"), "source must not contain NUL").optional(),
    sourceHash: z.string().min(1).max(128).optional(),
  }).optional(),
}).superRefine((value, ctx) => {
  const ids = new Set<string>();
  value.boards.forEach((board, i) => {
    if (ids.has(board.id)) ctx.addIssue({ code: "custom", path: ["boards", i, "id"], message: `duplicate board id ${board.id}` });
    ids.add(board.id);
  });
  value.boards.forEach((board, i) => {
    if (board.variantOf !== undefined && (board.variantOf === board.id || !ids.has(board.variantOf))) {
      ctx.addIssue({ code: "custom", path: ["boards", i, "variantOf"], message: `variantOf must name a different existing board: ${board.variantOf}` });
    }
  });
}) as unknown as z.ZodType<CanvasIndex>;

export function parseIndex(text: string): { ok: true; index: CanvasIndex } | { ok: false; error: string } {
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch (e) {
    return { ok: false, error: `canvas.json is not valid JSON: ${(e as Error).message}` };
  }
  // A Claude Design export: read as the v1 shape, marked so nothing writes it (export-v3.ts).
  if (raw && typeof raw === "object" && !Array.isArray(raw) && (raw as { v: unknown }).v === 3) return convertExportV3(raw as Record<string, unknown>);
  if (raw && typeof raw === "object" && "v" in raw && (raw as { v: unknown }).v !== 1) {
    return { ok: false, error: `unsupported canvas index version ${JSON.stringify((raw as { v: unknown }).v)}; expected 1` };
  }
  const result = canvasIndexSchema.safeParse(raw);
  if (!result.success) {
    const issue = result.error.issues[0];
    const path = issue?.path.join(".") ?? "";
    return { ok: false, error: `${path ? `${path}: ` : ""}${issue?.message ?? "invalid canvas index"}` };
  }
  return { ok: true, index: result.data };
}
