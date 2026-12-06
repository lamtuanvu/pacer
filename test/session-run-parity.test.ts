import { expect, test } from "bun:test";
import { readFileSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { readRun, type RunState } from "../src/supervisor/run";
import { tmpDir } from "./helpers";

interface Scenario {
  name: string;
  useOwnPid?: boolean;
  files: Record<string, string>;
  mtimes: Record<string, number>;
}

const SCENARIOS: Scenario[] = [
  {
    name: "empty-dir",
    files: {},
    mtimes: {},
  },
  {
    name: "exited-headless-outputs-and-activity",
    files: {
      pid: "99999999",
      started: "1700000000",
      exit: "7",
      stdout: "hello\n",
      stderr: "oops",
      "session.activity": "",
    },
    mtimes: {
      stdout: 1700000010.25,
      stderr: 1700000012.5,
      "session.activity": 1700000015.75,
    },
  },
  {
    name: "zero-byte-stdout-ignored-for-last-output-at",
    files: {
      stdout: "",
      stderr: "x",
      "session.activity": "",
    },
    mtimes: {
      stdout: 1700000500,
      stderr: 1700000100.5,
      "session.activity": 1700000090.25,
    },
  },
  {
    name: "own-pid-command-mismatch",
    useOwnPid: true,
    files: {
      started: "1700000000.25",
      "session.activity": "",
    },
    mtimes: {
      "session.activity": 1700000001.5,
    },
  },
  {
    name: "interactive-controller-version-report-and-inputs",
    files: {
      "interactive.json": JSON.stringify({ interactionMode: "task" }),
      "session.state": JSON.stringify({ viewers: 1, controller: "cli:alice", cols: 120, rows: 40 }),
      "session.version": JSON.stringify({
        pacer: "0.14.0",
        versions: [1, 2],
        identity: { pid: 42, bootId: "b", birth: "1" },
      }),
      "report.json": JSON.stringify({
        status: "done",
        summary: "Finished\u0007\u001b\tok\nnext",
        at: 1700000020,
        source: "agent",
      }),
      "session.input": "",
      "session.human-input": "",
    },
    mtimes: {
      "session.input": 1700000018.125,
      "session.human-input": 1700000017.5,
    },
  },
  {
    name: "interactive-conversation-prefers-session-status-and-skips-empty-controller",
    files: {
      "interactive.json": JSON.stringify({ interactionMode: "conversation" }),
      "report.json": JSON.stringify({ status: "done", summary: "Ignored in conversation", at: 1700000000 }),
      "session-status.json": JSON.stringify({
        status: "turn-ended",
        summary: "Agent finished turn",
        at: 1700000030.5,
      }),
      "session.state": JSON.stringify({ controller: "" }),
      "session.version": JSON.stringify({ pacer: "0.14.0", versions: [1, 1] }),
    },
    mtimes: {},
  },
  {
    name: "interactive-invalid-metadata-and-null-report",
    files: {
      "interactive.json": "{}",
      "session.state": "{",
      "session.version": JSON.stringify({ pacer: "bad" }),
      "report.json": JSON.stringify({ status: "invalid", summary: "x", at: 1 }),
      "session-status.json": JSON.stringify({ status: "running", summary: "   \t\n ", at: 1 }),
    },
    mtimes: {},
  },
  {
    name: "non-interactive-ignores-controller-version-and-report",
    files: {
      "session.state": JSON.stringify({ controller: "cli:alice" }),
      "session.version": JSON.stringify({ pacer: "0.14.0", versions: [1, 2] }),
      "report.json": JSON.stringify({ status: "done", summary: "Ignored", at: 1 }),
    },
    mtimes: {},
  },
  {
    name: "whitespace-and-non-finite-numbers",
    files: {
      pid: "   \n",
      started: "NaN",
      exit: "Infinity",
    },
    mtimes: {},
  },
];

type CapturedRunState = Omit<RunState, "pid"> & { pid: number | "$OWN_PID" | null };

function captureRunParity() {
  return SCENARIOS.map((scenario) => {
    const dir = tmpDir();
    if (scenario.useOwnPid) writeFileSync(join(dir, "pid"), String(process.pid));
    for (const [name, content] of Object.entries(scenario.files)) {
      writeFileSync(join(dir, name), content);
    }
    for (const [name, seconds] of Object.entries(scenario.mtimes)) {
      utimesSync(join(dir, name), seconds, seconds);
    }
    const raw = readRun(dir);
    if (scenario.useOwnPid) {
      expect(raw.pid).toBe(process.pid);
      expect(raw.alive).toBe(false);
    }
    const state: CapturedRunState = {
      ...raw,
      pid: scenario.useOwnPid && raw.pid === process.pid ? "$OWN_PID" : raw.pid,
    };
    return {
      name: scenario.name,
      ...(scenario.useOwnPid ? { useOwnPid: true } : {}),
      files: scenario.files,
      mtimes: scenario.mtimes,
      state,
    };
  });
}

test("TS readRun matches captured run-parity golden corpus", () => {
  const actual = captureRunParity();
  const path = new URL("./fixtures/sessions/run-parity.json", import.meta.url);
  if (process.env.UPDATE_SESSION_GOLDENS === "1") {
    writeFileSync(path, JSON.stringify(actual, null, 2) + "\n");
  }
  expect(actual).toEqual(JSON.parse(readFileSync(path, "utf8")));
});
