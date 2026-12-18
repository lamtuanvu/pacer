import type { Finding } from "./types";

/** `system.stale`: the source the design system was extracted from has changed since. Needs both hashes. */
export function staleFindings(source: { recorded: string | null; current: string | null } | undefined): Finding[] {
  if (!source || source.recorded === null || source.current === null || source.recorded === source.current) return [];
  return [{ rule: "system.stale", severity: "warn", message: "the design system source has changed since system/ was extracted; run system-init extract with force to regenerate it" }];
}
