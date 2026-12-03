// Retained for src/remote/{session,viewer,recording}.ts until B5-11 deletes remote session bridges.
import { createHash } from "node:crypto";
import { chmodSync, mkdirSync, readFileSync, readdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

export function socketPath(dir: string): string {
  const direct = join(dir, "session.sock");
  if (Buffer.byteLength(direct) < 104) return direct;
  const root = join(tmpdir(), `pacer-${process.getuid?.() ?? "user"}`);
  mkdirSync(root, { recursive: true, mode: 0o700 });
  chmodSync(root, 0o700);
  return join(root, `${createHash("sha256").update(dir).digest("hex").slice(0, 12)}.sock`);
}

export function sessionSecrets(env: NodeJS.ProcessEnv, home: string): string[] {
  const values = Object.entries(env).filter(([name]) => name.startsWith("PACER_KEY_")).map(([, v]) => v!);
  try {
    for (const f of readdirSync(join(home, "secrets"))) {
      if (f.endsWith(".key")) values.push(readFileSync(join(home, "secrets", f), "utf8"));
    }
  } catch { /* optional store */ }
  return values;
}
