import { expect, test } from "bun:test";
import { startCanvasWatcher } from "../src/canvas/watch";
import { canvasDeliveryTick } from "../src/canvas/publish";
import { dismissAuthorThreads, successorTaskOf, variantAcceptRefusal } from "../src/canvas/run-link";
import { taskDatabase } from "../src/tasks/store";
import { checkHome } from "./fixtures/canvas-check-plugins";

// The background worker runs the delivery tick and the watcher in every service; a message write, a question answer or a task review
// runs the run-link hooks. None of them may create the canvas tables in a home that never used the canvas.
test("the delivery tick, the file watcher and the run-link hooks create no canvas table in a home that never used the canvas", async () => {
  const ctx = checkHome();
  const db = taskDatabase(ctx);
  const tables = () => db.query<{ name: string }, []>("SELECT name FROM sqlite_master WHERE name LIKE 'canvas_%'").all();
  const before = tables();
  await canvasDeliveryTick(ctx);
  const watcher = startCanvasWatcher(() => ctx, () => {});
  try {
    await Bun.sleep(200);
  } finally { watcher.stop(); }
  expect(dismissAuthorThreads(ctx, "t-none")).toEqual([]);
  expect(variantAcceptRefusal(ctx, "t-none")).toBeNull();
  expect(successorTaskOf(ctx, "cnv_none", "t-none")).toBeNull();
  expect(tables()).toEqual(before);
});
