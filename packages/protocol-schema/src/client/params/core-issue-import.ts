import { z } from "zod";

/**
 * The published parameter shapes. Bounds are enforced by issueImportSchema and issueSearchSchema in
 * src/core/issue-import.ts, so the
 * protocol schema stays small: bounded strings generate a Rust newtype each and the client-protocol
 * crate is at its CRATE-3 generated-size budget.
 */
export const issueImportParams = z.object({ repo: z.string(), issue: z.string() }).strict();

export const issueSearchParams = z.object({ repo: z.string(), query: z.string(), state: z.string().optional(), limit: z.number().int().optional() }).strict();
