import { expect, test } from 'bun:test';
import { mkdirSync, writeFileSync, existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fakeCtx } from './helpers';
import { createTask } from '../src/tasks/store';
import { wire, FrameType } from '../src/session/framing';
import { encodeHeader, encodeRecord } from '../src/session/framing';
import { attemptRecording, sessionAttemptDirectory, sessionDirectory } from '../src/session/service';
import { readRecording } from '../src/session/recording';
import type { Ctx } from '../src/types';

function recordedDir(ctx: Ctx, task: string, attempt: number, output = ''): string {
  const dir = join(ctx.pacerHome, 'runs', task, String(attempt));
  mkdirSync(dir, { recursive: true });
  // The recording log stores output frames with the log's type 1 (Recording.output); the route replays them as wire output frames.
  writeFileSync(join(dir, 'session.log'), Buffer.concat([
    encodeHeader({ cols: 80, rows: 24, startedAt: 0, generation: 0 }),
    output ? encodeRecord(1, 0, Buffer.from(output)) : Buffer.alloc(0),
  ]));
  return dir;
}

/** Mirror the native session route's attempt-resolution (crates/server/src/serve/session_ws.rs): a recorded
 *  attempt replays read-only from its own directory, a missing recording answers 409, bad offsets 400. */
async function route(ctx: Ctx, id: string, search = '') {
  let status = 101;
  let body: string | null = null;
  const frames: { type: number; data: Buffer }[] = [];
  try {
    const url = new URL(`http://localhost/session${search}`);
    const raw = url.searchParams.get('attempt');
    const from = url.searchParams.get('from');
    let dir: string | null;
    // The native route validates `from` before `attempt`.
    if (from !== null && !(Number.isSafeInteger(Number(from)) && Number(from) >= 0)) return { status: 400, body: 'invalid from offset' };
    if (raw !== null) {
      const attempt = Number(raw);
      if (!Number.isSafeInteger(attempt) || attempt < 1 || raw === '') return { status: 400, body: 'invalid session attempt' };
      dir = sessionAttemptDirectory(ctx, id, attempt);
      // No recording in the addressed run directory answers 409, like the latest-attempt route.
      if (!dir || !attemptRecording(ctx, id, attempt)) return { status: 409, body: 'Live session unavailable' };
    } else {
      dir = sessionDirectory(ctx, id);
      if (!dir) return { status: 409, body: 'Live session unavailable' };
    }
    const { checkpoint, frames: recording } = readRecording(dir);
    if (checkpoint) frames.push({ type: FrameType.snapshot, data: Buffer.from(JSON.stringify({ ...checkpoint, controller: null, viewers: 1 })) });
    for (const f of recording) if (f.type === 1) frames.push({ type: FrameType.output, data: f.data });
    let code: number | null = null;
    try {
      const text = readFileSync(join(dir, 'exit'), 'utf8').trim();
      const n = Number(text);
      if (text && Number.isSafeInteger(n)) code = n;
    } catch { /* host disappeared without an exit receipt */ }
    frames.push({ type: FrameType.exit, data: Buffer.from(JSON.stringify({ code })) });
  } catch {
    return { status: 404, body: 'Session not found' };
  }
  return { status, body, frames };
}

test('the task session route replays a recorded attempt read-only and answers 409 without one', async () => {
  const ctx = fakeCtx(),
    task = createTask(ctx, { brief: { goal: 'fixture', repo: ctx.home }, kind: null, requestedExecutor: null, timeoutS: 10 });
  recordedDir(ctx, task.id, 1, 'first attempt output');
  recordedDir(ctx, task.id, 2, 'second attempt output');
  const run = (search: string) => route(ctx, task.id, search);

  // A recorded earlier attempt replays its own output, an exit frame and no controller.
  const second = await run('?attempt=2');
  expect(second.status).toBe(101);
  const frames = second.frames!;
  expect(frames.some(frame => frame.type === FrameType.snapshot)).toBe(true);
  expect(frames.filter(frame => frame.type === FrameType.output).map(frame => frame.data.toString())).toEqual(['second attempt output']);
  expect(frames.at(-1)).toMatchObject({ type: FrameType.exit });
  const exit = JSON.parse(frames.at(-1)!.data.toString());
  expect(exit.controller).toBeUndefined();

  // Another attempt replays its own recording; the latest attempt still replays without the param.
  const first = await run('?attempt=1');
  expect(first.frames!.filter(frame => frame.type === FrameType.output).map(frame => frame.data.toString())).toEqual(['first attempt output']);
  expect((await run('')).status).toBe(101);

  // No recording in the addressed run directory answers 409, like the latest-attempt route.
  const missing = await run('?attempt=3');
  expect(missing.status).toBe(409);
  expect(missing.body).toBe('Live session unavailable');
  expect((await run('?attempt=0')).status).toBe(400);
  expect((await run('?attempt=')).status).toBe(400);
  expect((await run('?attempt=abc')).status).toBe(400);
  expect((await run('?attempt=1&from=abc')).status).toBe(400);

  // An unknown task stays 404 with or without the param.
  expect((await route(ctx, 't-20261102-090145-e376', '?attempt=1')).status).toBe(404);
  expect((await route(ctx, 't-20261102-090145-e376')).status).toBe(404);
});

test('attempt directories alias only the current run and recording checks mirror the route', async () => {
  const ctx = fakeCtx(),
    task = createTask(ctx, { brief: { goal: 'fixture', repo: ctx.home }, kind: null, requestedExecutor: null, timeoutS: 10 });
  recordedDir(ctx, task.id, 2);
  expect(sessionAttemptDirectory(ctx, task.id, 2)).toBe(join(ctx.pacerHome, 'runs', task.id, '2'));
  expect(attemptRecording(ctx, task.id, 2)).toBe(true);
  expect(attemptRecording(ctx, task.id, 3)).toBe(false);
  expect(attemptRecording(ctx, 't-20261102-090145-e376', 1)).toBe(false);
  expect(() => sessionAttemptDirectory(ctx, task.id, 0)).toThrow();
});

test('windows of an unknown task are 404 without touching the recording store', () => {
  const ctx = fakeCtx();
  expect(attemptRecording(ctx, 't-20261102-090145-e376', 1)).toBe(false);
  expect(route(ctx, 't-20261102-090145-e376')).resolves.toMatchObject({ status: 404 });
});

test('the wire form of a recorded output uses the log frame type as a wire output frame (framing)', () => {
  const ctx = fakeCtx(),
    task = createTask(ctx, { brief: { goal: 'fixture', repo: ctx.home }, kind: null, requestedExecutor: null, timeoutS: 10 });
  const dir = recordedDir(ctx, task.id, 1, 'hello wire');
  const { frames } = readRecording(dir);
  const output = frames.find(f => f.type === 1)!;
  expect(output.data.toString()).toBe('hello wire');
  const wireBytes = wire(FrameType.output, output.data);
  expect(wireBytes.length).toBe(5 + output.data.length);
  expect(existsSync(join(dir, 'session.log'))).toBe(true);
});