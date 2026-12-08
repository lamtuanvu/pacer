/**
 * Which plugins' tools planner sessions may list and call. The person decides this per plugin (`plugin.tool.allow`).
 * It has its own file because planner sessions can save and switch strategies, and so could otherwise opt in by themselves.
 */
import { randomBytes } from "node:crypto";
import { chmodSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { withLock } from "../core/lock";
import type { Ctx } from "../types";
import { PLUGIN_ID } from "./tools-protocol";

type Home = Pick<Ctx, "pacerHome">;
const file = (ctx: Home) => join(ctx.pacerHome, "plugin-tools.json");

/** Plugin ids the person opted in. A missing or unreadable file means none. */
export function plannerToolPlugins(ctx: Home): ReadonlySet<string> {
  try {
    const stored = JSON.parse(readFileSync(file(ctx), "utf8")) as { planner?: unknown } | null;
    const ids: unknown[] = Array.isArray(stored?.planner) ? stored.planner : [];
    return new Set(ids.filter((id): id is string => typeof id === "string" && PLUGIN_ID.test(id)));
  } catch {
    return new Set();
  }
}

function write(ctx: Home, ids: ReadonlySet<string>): void {
  mkdirSync(ctx.pacerHome, { recursive: true, mode: 0o700 });
  const temporary = `${file(ctx)}.${randomBytes(6).toString("hex")}.tmp`;
  writeFileSync(temporary, `${JSON.stringify({ v: 1, planner: [...ids].sort() })}\n`, { mode: 0o600, flag: "wx" });
  chmodSync(temporary, 0o600);
  renameSync(temporary, file(ctx));
}

export function setPlannerTools(ctx: Ctx, id: string, allow: boolean): Promise<void> {
  return withLock(ctx, "plugin-tools", async () => {
    const ids = new Set(plannerToolPlugins(ctx));
    if (ids.has(id) === allow) return;
    if (allow) ids.add(id);
    else ids.delete(id);
    write(ctx, ids);
  });
}
