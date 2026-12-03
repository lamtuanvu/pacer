import { resolveBuildVersion } from "../exec/cursor-cli";
import type { Ctx } from "../types";

/** A migrated Cursor installation uses the same default Grok login, even when it has multiple executable paths. */
export async function discoverBuildClis(ctx: Ctx) {
  const [cursor, grok] = await Promise.all([
    resolveBuildVersion(ctx, undefined, "cursor"),
    resolveBuildVersion(ctx, undefined, "grok"),
  ]);
  return {
    cursor: cursor?.path ?? ctx.which("cursor-agent"),
    cursorVersion: cursor?.version ?? null,
    grok: grok?.path ?? null,
    grokVersion: grok?.version ?? null,
    shared: cursor?.kind === "grok",
  };
}
