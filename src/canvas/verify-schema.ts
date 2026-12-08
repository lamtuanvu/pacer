// What a design plugin reports of a built screen compared with a board (phase 5): bounded, because it is stored as given and shown.
import { z } from "zod";

/** Most differences one result lists; a plugin cuts its list here (the highest keys stay) and the counts of the board are of what is kept. */
export const VERIFY_MISMATCHES_MAX = 500;
const short = z.string().max(500);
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
}).strict();
export type VerifyResult = z.infer<typeof verifyResultSchema>;
