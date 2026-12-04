// Moved verbatim from src/core/issue-import.ts (A1b). The src module re-exports these names.
import { z } from "zod";

export const issueImportParams = z.object({ repo: z.string(), issue: z.string() }).strict();

export const issueSearchParams = z.object({ repo: z.string(), query: z.string(), state: z.string().optional(), limit: z.number().int().optional() }).strict();
