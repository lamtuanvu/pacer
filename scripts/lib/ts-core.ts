/**
 * The one place the live tooling names the TypeScript core entry. Three surfaces still need it until cutover
 * (`live integrations`, `live repair`, `live undo-store`): their operations are not answered by the Rust binary yet.
 * Everything else in `scripts/live` runs against the Rust `pacer` alone (PACER_CORE=off). Delete this file with `src/`.
 * It is a path string, not an import: `scripts/check-no-src-imports.ts` stays at zero allowed edges.
 */
import { existsSync } from "node:fs";
import { join } from "node:path";

export function transitionalCoreArgv(checkout: string, surface: string): string[] {
  const entry = join(checkout, "src", "cli.ts");
  if (!existsSync(entry)) throw Error(`${surface} needs the TypeScript core, which this checkout does not have: UNVERIFIED until the Rust build answers these operations`);
  return [process.execPath, entry];
}
