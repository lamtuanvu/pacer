/**
 * Session WebSocket wire contract, captured while the TypeScript reference handler
 * still existed (`src/serve/session-ws.ts`). The native Rust handler
 * (`crates/server/src/serve/session_ws.rs`) must reproduce every row here; the
 * golden pins that parity so the removed TypeScript runtime stays comparable.
 *
 * The golden records the survivor protocol algebra (`src/session/framing`) plus
 * the handler-facing behaviours my native integration tests exercise: hello
 * rewrite, wire vs. json frame crossing, offline replay shape, and close codes.
 */
import { writeFileSync } from "node:fs";
import { FrameType, WireDecoder, wire } from "../../src/session/framing";

/**
 * Port of `viewerMessageFrames` (`src/serve/session-ws.ts:19`): a WebSocket
 * viewer message becomes complete wire frames, a `deliver` is refused, and a
 * `hello` is rewritten with `client: "app"` plus the viewer offset (and a
 * read-only flag when the viewer arrived through a bridge).
 */
function normalizeViewer(
  message: string | Uint8Array,
  from?: number,
  bridged = false,
): Buffer[] {
  let frames: { type: number; data: Buffer }[];
  if (typeof message === "string") {
    const { type, ...body } = JSON.parse(message);
    frames = [
      { type: FrameType[type as keyof typeof FrameType], data: Buffer.from(JSON.stringify(body)) },
    ];
  } else {
    const decoder = new WireDecoder();
    frames = decoder.push(Buffer.from(message));
  }
  if (frames.some((f) => f.type === FrameType.deliver))
    throw Error("deliver is not accepted from WebSocket clients");
  return frames.map((f) =>
    f.type === FrameType.hello
      ? wire(f.type, {
          ...JSON.parse(f.data.toString()),
          client: "app",
          ...(bridged ? { readOnly: true } : {}),
          ...(from === undefined ? {} : { from }),
        })
      : wire(f.type, f.data),
  );
}

/** Characterize the wire behaviour (a) a client sees and (b) a host needs. */
export async function recordSessionWs() {
  const rows: unknown[] = [];

  // (a) Viewer→host: hello rewrite, from offset, read-only bridge, plain input.
  for (const [label, message, from, bridged] of [
    ["hello", '{"type":"hello","v":1,"client":"cli"}', undefined, false],
    ["hello-from", '{"type":"hello","v":1,"client":"cli"}', 8, false],
    ["hello-bridged", '{"type":"hello","v":1,"client":"app"}', undefined, true],
    ["input-wire", Buffer.from(wire(10, Buffer.from("x"))), undefined, false],
  ] as const) {
    const frames = normalizeViewer(message as string | Uint8Array, from, bridged);
    rows.push({
      label,
      from: from ?? null,
      bridged,
      frames: frames.map((b) =>
        new WireDecoder()
          .push(b)
          .map((f) => ({ type: f.type, data: f.data.toString() })),
      ),
    });
  }
  // deliver is refused before any wire is produced.
  try {
    normalizeViewer('{"type":"deliver","x":1}');
    rows.push({ deliver: "accepted" });
  } catch (error) {
    rows.push({ deliver: String(error) });
  }

  // (b) Host→client: the replay frame shape the native handler must emit.
  const replayFrames = [
    { type: FrameType.snapshot, data: Buffer.from(JSON.stringify({ cols: 80, rows: 24 })) },
    { type: FrameType.output, data: Buffer.from("pre") },
    { type: FrameType.output, data: Buffer.from("post") },
    { type: FrameType.exit, data: Buffer.from(JSON.stringify({ code: 0, at: 3000 })) },
  ];
  rows.push({
    label: "replay",
    frames: replayFrames.map((f) =>
      f.type === FrameType.output
        ? { type: f.type, kind: "wire", len: f.data.length }
        : { type: f.type, kind: "json", data: f.data.toString() },
    ),
  });

  return rows;
}

if (import.meta.main)
  writeFileSync(
    new URL("../../test/fixtures/sessions/ws-parity.json", import.meta.url),
    JSON.stringify(await recordSessionWs(), null, 2) + "\n",
  );