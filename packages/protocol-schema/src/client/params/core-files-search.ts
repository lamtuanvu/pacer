// Moved verbatim from src/core/files-search.ts (A1b). The src module re-exports these names.
import { z } from "zod";

export const filesSearchInputSchema = z.strictObject({
  query: z.string().min(1).max(200),
  repo: z.string().min(1).max(512).optional(),
  limit: z.number().int().min(1).max(50).optional(),
});
