import { expect, test } from "bun:test";
import { chmodSync, copyFileSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpDir } from "./helpers";

const manifest = (text: string) =>
  JSON.stringify({ version: "1.0.0", files: [{ path: "index.html", type: "text/html", text }] }, null, 2) + "\n";

test("the server build embeds app/assets.generated.json without bun or src/, and reruns when it changes", () => {
  const root = tmpDir();
  const crate = join(root, "crates/server");
  for (const dir of [crate, join(crate, "src"), join(root, "app"), join(root, "bin")]) mkdirSync(dir, { recursive: true });
  // Deliberately no src/ in this fixture: the build must not need it.
  writeFileSync(join(root, "package.json"), '{"version":"1.0.0"}');
  writeFileSync(join(root, "app/assets.generated.json"), manifest("one"));
  copyFileSync("crates/server/build.rs", join(crate, "build.rs"));
  writeFileSync(join(crate, "Cargo.toml"), '[package]\nname="asset-build-regression"\nversion="0.1.0"\nedition="2021"\n[build-dependencies]\nserde_json="1"\n');
  writeFileSync(join(crate, "src/lib.rs"), 'pub const ASSETS: &str = include_str!(concat!(env!("OUT_DIR"), "/app-assets.json"));\n');
  // A bun that records any call: the build must never run it.
  const bun = join(root, "bin/bun");
  // Absolute path: a call from any working directory must still be recorded.
  writeFileSync(bun, `#!/bin/sh\necho run >> ${JSON.stringify(join(root, "calls"))}\nexit 1\n`);
  chmodSync(bun, 0o755);
  const { CARGO_TARGET_DIR: _target, ...env } = process.env;
  const target = join(root, "target");
  const build = () =>
    Bun.spawnSync(["cargo", "build", "--offline"], {
      cwd: crate,
      env: { ...env, PATH: `${join(root, "bin")}:${process.env.PATH}`, CARGO_TARGET_DIR: target },
      stdout: "pipe",
      stderr: "pipe",
    });
  const embedded = () => {
    const [path] = [...new Bun.Glob("debug/build/asset-build-regression-*/out/app-assets.json").scanSync(target)];
    if (!path) throw new Error("no embedded asset file under the fixture target");
    return JSON.parse(readFileSync(join(target, path), "utf8"));
  };
  const first = build();
  if (first.exitCode !== 0) throw new Error(first.stderr.toString());
  expect(embedded()[0].text).toBe("one");
  writeFileSync(join(root, "app/assets.generated.json"), manifest("two"));
  const second = build();
  if (second.exitCode !== 0) throw new Error(second.stderr.toString());
  expect(embedded()[0].text).toBe("two");
  expect(() => readFileSync(join(root, "calls"), "utf8")).toThrow();
}, 120_000);
