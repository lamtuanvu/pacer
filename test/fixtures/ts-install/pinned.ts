// Reconstruct the immutable release sources in the disposable HOME, never the checkout.
import { mkdirSync, writeFileSync, readdirSync, symlinkSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
export const tag = "v0.22.0";
export const commit = "82b4b1aa1fac859ce70b511175a9e02d8ca6550d";
const repo = resolve(import.meta.dir, "../../..");
function git(...args: string[]): string {
  const p = Bun.spawnSync(["git", "-C", repo, ...args]);
  if (p.exitCode) throw Error(p.stderr.toString());
  return p.stdout.toString();
}
if (git("rev-parse", `${tag}^{}`).trim() !== commit) throw Error("release tag moved");
export const root = join(process.env.HOME!, "ts-release");
mkdirSync(root, { recursive: true });
// Batch immutable blob reads: git show concatenates each requested blob verbatim;
// ls-tree's byte lengths delimit them without changing any content.
const paths = git("ls-tree", "-rl", tag, "src", "packages", "plugins", "scripts/lib", "crates/assistant-pacer/manifest.json", "package.json")
  .trim().split("\n").map(line => {
    const match = line.match(/^\d+ blob [a-f0-9]+\s+(\d+)\t(.+)$/);
    if (!match) throw Error(`unexpected release entry: ${line}`);
    return { size: Number(match[1]), path: match[2] };
  });
for (let start = 0; start < paths.length; start += 100) {
  const batch = paths.slice(start, start + 100);
  const p = Bun.spawnSync(["git", "-C", repo, "show", ...batch.map(({path}) => `${tag}:${path}`)], { maxBuffer: 64 * 1024 * 1024 });
  if (p.exitCode) throw Error(p.stderr.toString());
  let offset = 0;
  for (const {path, size} of batch) {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), p.stdout.subarray(offset, offset + size));
    offset += size;
  }
  if (offset !== p.stdout.length) throw Error("release blob length mismatch");
}
mkdirSync(join(root, "node_modules/@pacer"), { recursive: true });
for (const entry of readdirSync(join(repo, "node_modules"))) {
  if (entry !== "@pacer") symlinkSync(join(repo, "node_modules", entry), join(root, "node_modules", entry));
}
for (const entry of readdirSync(join(root, "packages"))) {
  const file = Bun.file(join(root, "packages", entry, "package.json"));
  if (await file.exists()) {
    const pkg = await file.json();
    if (pkg.name?.startsWith("@pacer/")) symlinkSync(join(root, "packages", entry), join(root, "node_modules", pkg.name));
  }
}
