import { expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const front = process.env.PACER_TEST_FRONT_DOOR;
const root = resolve(import.meta.dir, "..");
const cli = join(root, "src/cli.ts");
const fixture = join(root, "crates/cli/tests/golden/homes/basic");

/** The foundation cases that need no service, replayed against both runtimes. */
const cases = [
  ["help"],
  ["--help"],
  ["-h"],
  ["frobnicate"],
  ["--pacer-component-descriptor", "x"],
  ["version", "extra"],
  ["pause"],
  ["resume", "now"],
  ["pause", "2h"],
  ["resume"],
  ["api", "nope"],
  ["api", "call", "no.such"],
  ["api", "--stdio", "extra"],
  ["serve", "--help"],
  ["serve", "--internal"],
  ["route"],
];

const normalize = (text: string) =>
  text
    .replace(/pacer \d+\.\d+\.\d+/g, "pacer VERSION")
    .replace(/"until":[\d.]+/g, '"until":TIME');

test.skipIf(!front)("native foundation commands match the TypeScript CLI on the in-process transport", () => {
  const sandbox = mkdtempSync(join(tmpdir(), "pacer-cli-parity-"));
  try {
    for (const [index, argv] of cases.entries()) {
      const run = (runtime: string) => {
        const home = join(sandbox, `${index}-${runtime}`);
        cpSync(fixture, home, { recursive: true });
        const user = join(sandbox, `${index}-${runtime}-user`);
        mkdirSync(user, { recursive: true });
        const env = {
          ...process.env,
          HOME: user,
          PACER_HOME: home,
          PACER_API: "inprocess",
          TZ: "Asia/Ho_Chi_Minh",
          PACER_NO_SELF_REPAIR: "1",
          PACER_CORE_ARGV: JSON.stringify([process.execPath, cli]),
          PACER_WORK_GRANT: runtime === "grant" ? "pwg_x" : "",
        };
        delete env.PACER_WORK_GRANT;
        if (argv[0] === "route") env.PACER_WORK_GRANT = "pwg_x";
        const command = runtime === "ts" ? [process.execPath, cli] : [front!];
        const child = spawnSync(command[0]!, [...command.slice(1), ...argv], {
          env,
          input: "",
          encoding: "utf8",
          timeout: 15_000,
        });
        return [child.status, normalize(child.stdout ?? ""), normalize(child.stderr ?? "")];
      };
      expect(run("rust"), `${index}: ${argv.join(" ")}`).toEqual(run("ts"));
    }
  } finally {
    rmSync(sandbox, { recursive: true, force: true });
  }
}, 120_000);
