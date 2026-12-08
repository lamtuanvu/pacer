import { expect, test } from "bun:test";
import { createConnection } from "node:net";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { decodeLog, FrameType, wire, WireDecoder } from "../src/session/framing";
import { replayRecording } from "../src/session/recording";
import { xtermRestore } from "../scripts/replay-gate/oracle";
import { gateState, type GateState } from "../scripts/replay-gate/state";

type NormalizedFrame = { type: number; text?: string; hex?: string; data?: unknown };

interface ParityCase {
  name: string;
  exit: string;
  stdout: string;
  sessionState: { viewers: number; controller: string | null; active: string | null; cols: number; rows: number };
  frames: NormalizedFrame[];
  ckpt: { cols: number; rows: number };
  ckptState: GateState;
  finalState: GateState;
}

const golden = JSON.parse(
  readFileSync(join(import.meta.dir, "fixtures/sessions/host-e2e-parity.json"), "utf8"),
) as { schema: number; cases: ParityCase[] };

function normalizeFrames(frames: { type: number; data: Buffer }[]): NormalizedFrame[] {
  const out: NormalizedFrame[] = [];
  for (const frame of frames) {
    if (frame.type === 1) {
      const prev = out.at(-1);
      if (prev && prev.type === 1) {
        prev.hex = (prev.hex ?? "") + frame.data.toString("hex");
        prev.text = Buffer.from(prev.hex, "hex").toString("utf8");
      } else {
        out.push({ type: frame.type, hex: frame.data.toString("hex"), text: frame.data.toString("utf8") });
      }
    } else if (frame.type === 2) {
      out.push({ type: frame.type, data: { cols: frame.data.readUInt16BE(0), rows: frame.data.readUInt16BE(2) } });
    } else if (frame.type === 3) {
      out.push({ type: frame.type, data: JSON.parse(frame.data.toString("utf8")) });
    } else {
      out.push({ type: frame.type, hex: frame.data.toString("hex") });
    }
  }
  return out;
}

function readAllLogFrames(dir: string) {
  const frames: { type: number; data: Buffer }[] = [];
  for (const name of ["session.log.1", "session.log"]) {
    const p = join(dir, name);
    if (existsSync(p)) frames.push(...decodeLog(readFileSync(p)).frames);
  }
  return frames;
}

function firstRetainedOutputOffset(dir: string): number {
  for (const name of ["session.log.1", "session.log"]) {
    const p = join(dir, name);
    if (existsSync(p)) return decodeLog(readFileSync(p)).header.outputOffset ?? 0;
  }
  return 0;
}

function sliceFramesFromOffset(expectedFrames: NormalizedFrame[], offset: number): NormalizedFrame[] {
  if (offset === 0) return expectedFrames;
  let pos = 0;
  const out: NormalizedFrame[] = [];
  for (const frame of expectedFrames) {
    if (frame.type !== 1 || !frame.hex) {
      if (pos >= offset) out.push(frame);
      continue;
    }
    const buf = Buffer.from(frame.hex, "hex");
    const end = pos + buf.length;
    if (end > offset) {
      const slice = buf.subarray(Math.max(0, offset - pos));
      out.push({ type: 1, hex: slice.toString("hex"), text: slice.toString("utf8") });
    }
    pos = end;
  }
  return out;
}

async function waitFor<T>(fn: () => T | undefined | false | null, timeoutMs = 8000): Promise<T> {
  const start = Date.now();
  while (Date.now() - start < timeoutMs) {
    const v = fn();
    if (v) return v;
    await Bun.sleep(20);
  }
  throw new Error("timed out waiting");
}

async function resizeDriver(dir: string, goFile: string) {
  const sock = await waitFor(() => {
    const p = existsSync(join(dir, "session.sock.path"))
      ? readFileSync(join(dir, "session.sock.path"), "utf8").trim()
      : join(dir, "session.sock");
    return existsSync(p) ? p : false;
  });
  const conn = createConnection(sock);
  const decoder = new WireDecoder();
  const frames: { type: number; data: Buffer }[] = [];
  let outputText = "";
  conn.on("data", chunk => {
    for (const f of decoder.push(Buffer.from(chunk))) {
      frames.push(f);
      if (f.type === FrameType.output) outputText += f.data.toString("utf8");
      if (f.type === FrameType.snapshot) {
        const snap = JSON.parse(f.data.toString("utf8"));
        if (typeof snap.screenAnsi === "string") outputText += snap.screenAnsi;
      }
    }
  });
  await new Promise<void>((res, rej) => { conn.once("connect", res); conn.once("error", rej); });
  conn.write(wire(FrameType.hello, { v: 1, versions: [1, 2], client: "cli", label: "parity-viewer" }));
  await waitFor(() => frames.some(f => f.type === FrameType.snapshot));
  await waitFor(() => outputText.includes("READY"));
  conn.write(wire(FrameType.take, {}));
  await waitFor(() => frames.some(f => f.type === FrameType.control && JSON.parse(f.data.toString()).you === true));
  conn.write(wire(FrameType.size, { cols: 92, rows: 31 }));
  await waitFor(() => frames.some(f => f.type === FrameType.resize && (() => { const r = JSON.parse(f.data.toString()); return r.cols === 92 && r.rows === 31; })()));
  conn.write(wire(FrameType.release, {}));
  await waitFor(() => frames.some(f => f.type === FrameType.control && JSON.parse(f.data.toString()).controller === null));
  await new Promise<void>(res => { conn.once("close", () => res()); conn.end(); });
  await waitFor(() => readAllLogFrames(dir).some(f => f.type === 3 && f.data.toString("utf8").includes('"detach"')));
  writeFileSync(goFile, "go");
}

const SCENARIOS: Record<string, {
  argv: string[];
  interactive?: boolean;
  stdinText?: string;
  capBytes?: number;
  driver?: (dir: string, goFile: string) => Promise<void>;
}> = {
  prompt: {
    stdinText: "alice\n",
    argv: ["/bin/sh", "-c", "printf 'prompt> '; IFS= read -r line; printf 'got:%s\\n' \"$line\""],
  },
  colors: {
    argv: ["/bin/sh", "-c", "printf '\\033[1;31mRED\\033[0m \\033[38;2;10;20;30mRGB\\033[0m\\n'"],
  },
  "alt-screen": {
    argv: ["/bin/sh", "-c", "printf 'normal\\n\\033[?1049halt-line\\033[2;5Hpos'"],
  },
  resize: {
    interactive: true,
    argv: ["/bin/sh", "-c", "printf 'READY\\n'; while [ ! -f \"$1\" ]; do sleep 0.02; done; stty size", "pacer-resize", "__GO__"],
    driver: resizeDriver,
  },
  cpr: {
    interactive: true,
    argv: ["/bin/sh", "-c", "stty raw -echo min 6 time 20; printf 'XY\\033[6n'; out=$(dd bs=6 count=1 2>/dev/null | od -An -tx1 | tr -d ' \\n'); stty sane; printf ':%s\\n' \"$out\""],
  },
  "ckpt-rotation": {
    capBytes: 80,
    argv: ["/bin/sh", "-c", "printf 'line1 \\033[32mgreen\\033[0m\\nline2 \\033[34mblue\\033[0m\\nline3 end\\n'"],
  },
};

for (const expected of golden.cases) {
  test(`native _session host matches TS golden for ${expected.name}`, async () => {
    const hostBin = process.env.PACER_SESSION_HOST;
    expect(hostBin).toBeTruthy();
    const spec = SCENARIOS[expected.name];
    expect(spec).toBeDefined();

    const root = mkdtempSync(join(tmpdir(), `pacer-native-parity-${expected.name}-`));
    const pacerHome = join(root, "home");
    const taskId = "pt-cap00001";
    const dir = join(pacerHome, "runs", taskId, "1");
    const work = join(root, "work");
    const goFile = join(root, "go");
    mkdirSync(dir, { recursive: true });
    mkdirSync(work, { recursive: true });
    if (spec.stdinText !== undefined) writeFileSync(join(dir, "stdin"), spec.stdinText, { mode: 0o600 });
    const argv = spec.argv.map(a => a === "__GO__" ? goFile : a);
    writeFileSync(join(dir, "session.json"), JSON.stringify({
      argv,
      cwd: work,
      pacerHome,
      taskId,
      interactive: spec.interactive ?? false,
      ...(spec.capBytes !== undefined ? { capBytes: spec.capBytes } : {}),
    }));

    const proc = Bun.spawn([hostBin!, "_session", dir], {
      env: { ...process.env, PACER_HOME: pacerHome, HOME: root },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });

    try {
      if (spec.driver) await spec.driver(dir, goFile);
      const code = await proc.exited;
      const stderrText = await new Response(proc.stderr).text();
      expect({ code, stderrText }).toEqual({ code: 0, stderrText: "" });

      // SEC-7 expected divergence: Rust enforces 0700 on run dir and 0600 on session files.
      expect(statSync(dir).mode & 0o777).toBe(0o700);
      expect(statSync(join(dir, "session.version")).mode & 0o777).toBe(0o600);

      const ckpt = JSON.parse(readFileSync(join(dir, "session.ckpt"), "utf8"));
      const ckptState = await xtermRestore(ckpt.cols, ckpt.rows, Buffer.from(ckpt.screenAnsi, "utf8"));
      const replayed = await replayRecording(dir);
      let finalState: GateState;
      try { finalState = gateState(replayed.term); } finally { replayed.dispose(); }
      const frames = normalizeFrames(readAllLogFrames(dir));
      const retainedOffset = firstRetainedOutputOffset(dir);
      const stdout = readFileSync(join(dir, "stdout"), "utf8");
      const sessionState = JSON.parse(readFileSync(join(dir, "session.state"), "utf8"));
      const exit = readFileSync(join(dir, "exit"), "utf8");

      expect(exit).toBe(expected.exit);
      expect(stdout).toBe(expected.stdout);
      expect(sessionState).toEqual(expected.sessionState);
      if (spec.capBytes === undefined) {
        expect(retainedOffset).toBe(0);
        expect(frames).toEqual(expected.frames);
      } else {
        // Recording retains at most 2 log files (session.log.1 + session.log); when PTY read()
        // splits printf lines into multiple chunks under a tight capBytes (80 B < header+frame),
        // multiple rotations occur and session.log.1 starts at a non-zero outputOffset.
        expect(existsSync(join(dir, "session.log.1"))).toBe(true);
        expect(frames.length).toBeGreaterThan(0);
        expect(frames).toEqual(sliceFramesFromOffset(expected.frames, retainedOffset));
      }
      expect({ cols: ckpt.cols, rows: ckpt.rows }).toEqual(expected.ckpt);
      expect(ckptState).toEqual(expected.ckptState);
      expect(finalState).toEqual(expected.finalState);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }, 15_000);
}
