/**
 * The one place the live tooling names the TypeScript core entry. Three surfaces still need it until cutover
 * (`live integrations`, `live repair`, `live undo-store`): their operations are not answered by the Rust binary yet.
 * The default `live up` also needs it (forwarding to the core, as on rust/build); `live up --core off` runs the Rust `pacer` alone (PACER_CORE=off) and never calls this. Delete this file with `src/`.
 * It is a path string, not an import: `scripts/check-no-src-imports.ts` stays at zero allowed edges.
 */
import { existsSync } from "node:fs";
import { join } from "node:path";

export function transitionalCoreArgv(checkout: string, surface: string, coreOffHint = true): string[] {
  const entry = join(checkout, "src", "cli.ts");
  if (!existsSync(entry)) throw Error(`${surface} needs src/ until cutover (the TypeScript core is not in this checkout): UNVERIFIED.${coreOffHint ? " Use --core off for the Rust binary alone." : ""}`);
  return [process.execPath, entry];
}
