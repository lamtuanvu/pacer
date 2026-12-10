/** The service context the live scripts' trimmed readers need (home, pacerHome, env); not the service's Ctx. */
import { homedir } from "node:os";
import { join } from "node:path";

export interface ScriptCtx {
  home: string;
  pacerHome: string;
  now: number;
  env: Record<string, string | undefined>;
  which: (bin: string) => string | null | undefined;
}

export function makeScriptCtx(o: Partial<ScriptCtx> = {}): ScriptCtx {
  const env = o.env ?? process.env;
  const home = o.home ?? env.HOME ?? process.env.HOME ?? homedir();
  const pacerHome = o.pacerHome ?? env.PACER_HOME ?? join(home, ".pacer");
  return { home, pacerHome, now: o.now ?? Date.now() / 1000, env, which: o.which ?? ((bin) => Bun.which(bin)) };
}
