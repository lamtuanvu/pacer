/** The canvas screen's report worker: it offers to render this project's boards only while the screen shows them. */
import { expect, test } from "bun:test";
import { offerReports } from "../app/src/screens/canvas/report";

const ID = "cnv_abcdefghij";
async function offer(answer: (request: any, worker: string, api: unknown, origin: unknown, left: AbortSignal) => Promise<void>) {
  const queue: unknown[] = [], calls: [string, any][] = [], gates: Record<string, Promise<unknown>> = {};
  let refuse = false;
  const call = async (op: string, params: any) => {
    calls.push([op, params]);
    await gates[op];
    if (op === "client.control.enroll") return { client_id: "c", worker_token: "t" };
    if (op === "client.control.claim") { if (refuse) { refuse = false; throw Object.assign(Error("gone"), { code: "not_allowed" }); } return queue.shift() ?? null; }
    return {};
  };
  const offered = offerReports({ call } as never, ID, () => null, () => () => {}, answer as never);
  const settle = () => Bun.sleep(5);
  await settle();
  return { ...offered, queue, gates, settle, forget: () => { refuse = true; }, of: (op: string) => calls.filter(c => c[0] === `client.control.${op}`).map(c => c[1]) };
}
const ask = (id: string) => ({ request_id: id, action: { type: "canvas.report", timeout_ms: 5000 } });

test("it enrolls for this project, looks again when told to, and does one report at a time", async () => {
  const seen: string[] = [];
  let release!: () => void;
  const w = await offer((r, token) => { seen.push(`${r.request_id}/${token}`); return new Promise(done => { release = done; }); });
  expect(w.of("enroll")).toEqual([{ kind: "app", window: "main", features: [`canvas.report:${ID}`] }]);
  expect(w.of("claim")).toHaveLength(1);
  w.queue.push(ask("r1"), ask("r2"));
  w.poke(); w.poke();
  await w.settle();
  expect(seen).toEqual(["r1/t"]);
  release(); await w.settle();
  expect(seen).toEqual(["r1/t", "r2/t"]);
  release(); await w.settle();
  expect(w.of("complete")).toEqual([{ request_id: "r1", worker_token: "t", result: {} }, { request_id: "r2", worker_token: "t", result: {} }]);
  w.stop();
  const claims = w.of("claim").length;
  w.poke(); await w.settle();
  expect(w.of("claim")).toHaveLength(claims);
});

test("leaving the canvas ends the report it was on, and one it gets too late is refused without rendering", async () => {
  const started: string[] = [];
  const answer = (r: any, _w: string, _a: unknown, _o: unknown, left: AbortSignal) => new Promise<void>((_, no) => { started.push(r.request_id); left.addEventListener("abort", () => no(Error("left"))); });
  const busy = await offer(answer);
  busy.queue.push(ask("r1"), ask("r2"));
  busy.poke(); await busy.settle();
  busy.stop(); await busy.settle();
  expect(busy.of("complete")).toEqual([{ request_id: "r1", worker_token: "t", error: "client_failed" }]);
  const late = await offer(answer);
  let claim!: () => void;
  late.gates["client.control.claim"] = new Promise<void>(done => { claim = done; });
  late.queue.push(ask("r3"));
  late.poke(); await late.settle();
  late.stop(); claim(); await late.settle();
  expect(late.of("complete")).toEqual([{ request_id: "r3", worker_token: "t", error: "client_failed" }]);
  expect(started).toEqual(["r1"]);
});

test("it leaves before it has enrolled: it never claims; after a service restart it enrolls again", async () => {
  const w = await offer(async () => {});
  w.forget(); w.poke(); await w.settle();
  expect(w.of("enroll")).toHaveLength(2);
  expect(w.of("claim")).toHaveLength(3);
  w.stop();
  const calls: string[] = [];
  let enroll!: (v: unknown) => void;
  const { stop } = offerReports({ call: (op: string) => { calls.push(op); return new Promise(done => { enroll = done; }); } } as never, ID, () => null, () => () => {});
  stop(); enroll({ client_id: "c", worker_token: "t" });
  await w.settle();
  expect(calls).toEqual(["client.control.enroll"]);
});
