// What a design plugin reports of a built screen compared with a board (phase 5): bounded, because it is stored as given and shown.
import { z } from "zod";

/** Most differences one result lists. A plugin cuts a longer list here, keeps every missing element, and says how many it left out (`omitted`). */
export const VERIFY_MISMATCHES_MAX = 500;
const short = z.string().max(500);
/** The longest element label the host keeps from a handoff. */
export const LABEL_MAX = 120;
const rect = z.object({ x: z.number().finite(), y: z.number().finite(), w: z.number().finite(), h: z.number().finite() }).strict();
/** Where the element is on the board and on the built screen (page pixels); only for drawing an outline. */
const rects = z.object({ board: rect.optional(), built: rect.optional() }).strict().optional();
/** What a plugin says about a comparison. Bounded: it is stored as given and shown to the person. */
export const verifyResultSchema = z.object({
  board: z.string().min(1).max(128), hash: z.string().regex(/^[0-9a-f]{64}$/), url: z.string().max(2048),
  matched: z.number().int().min(0).max(100_000), extraElements: z.number().int().min(0).max(1_000_000), at: z.number().finite(),
  mismatches: z.array(z.discriminatedUnion("kind", [
    z.object({ key: short, selector: short, kind: z.literal("missing"), rects }).strict(),
    z.object({ key: short, selector: short, kind: z.literal("style"), property: short, expected: short, actual: short, rects }).strict(),
    z.object({ key: short, selector: short, kind: z.literal("text"), expected: short, actual: short, rects }).strict(),
  ])).max(VERIFY_MISMATCHES_MAX),
  /** Differences found but not listed: only when the list is cut at VERIFY_MISMATCHES_MAX. A cut keeps every missing element, so the counts still add up. */
  omitted: z.number().int().min(1).max(1_000_000).optional(),
}).strict();
export type VerifyResult = z.infer<typeof verifyResultSchema>;

/**
 * A result as the host stores it: the plugin's result, plus `from` when an executor's task (or another checkout) verified a board it
 * left as the base view has it. Such a result is the base board's (the board the agent compared against), noted with the view whose
 * built screen it is. The plugin never sets `from`; the protocol's schema has no such field.
 */
export const storedVerifySchema = verifyResultSchema.extend({
  from: z.string().regex(/^(task|checkout):[A-Za-z0-9_.-]{1,128}$/).optional(),
  /** What to call each listed difference's element, by point key, from the handoff the host read (`button "Sign up"`); absent for a handoff without labels. */
  labels: z.record(short, z.string().max(LABEL_MAX)).optional(),
}).strict();
export type StoredVerifyResult = z.infer<typeof storedVerifySchema>;
