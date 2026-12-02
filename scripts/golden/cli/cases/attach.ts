import { readFileSync } from "node:fs";
import { join } from "node:path";
import type { CliCase } from "../../cli";

/**
 * B10-5 attach + takeover replay golden.
 *
 * The case replays a recorded session offline (`attach --replay --read-only`)
 * against the committed fixture under `test/fixtures/session/attach-replay/`.
 * The recorder writes the fixture's files into the copied home via `seedFiles`
 * (the recording is byte-preserving because every encoded byte is < 128), then
 * runs the TypeScript `attach` command with `replay: true`. The recorded
 * stdout is the deterministic transcript (checkpoint snapshot plus output
 * frames), which `crates/pacer/tests/attach.rs` compares against the native
 * binary.
 */

const FIXTURE = join(import.meta.dir, "../../../../", "test", "fixtures", "session", "attach-replay");
const id = "t-20270115-150000-feed";

/** Read a fixture file into a byte-preserving string (all fixture bytes < 128). */
const readSeed = (rel: string): string =>
  readFileSync(join(FIXTURE, rel), "binary");

export const cases: CliCase[] = [
  {
    name: "attach-replay",
    argv: ["attach", id, "--replay", "--read-only"],
    home: "basic",
    service: "none",
    seedFiles: {
      [`tasks/${id}.json`]: readSeed("tasks/task.json"),
      [`runs/${id}/1/session.log`]: readSeed("runs/session.log"),
      [`runs/${id}/1/session.ckpt`]: readSeed("runs/session.ckpt"),
    },
  },
];