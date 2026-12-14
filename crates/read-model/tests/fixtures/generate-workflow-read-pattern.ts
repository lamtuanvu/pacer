// Run from the repository root with Bun. Captures TS workflow attention and
// run-summary read failures; it does not model ordinary task projection reads.
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { workflowDatabase } from "../../../../src/workflow/store";
import { deriveWorkflowAttention } from "../../../../src/workflow/attention";
import { composeSnapshotRuns } from "../../../../src/api/read-model/runs";
import type { Ctx } from "../../../../src/types";

const states = ["empty", "between", "blocked", "failed", "active", "acting", "review", "conflict"];
const tables = [
  "workflow_decisions", "workflow_steps", "workflow_defs", "workflow_turns",
  "workflow_wakeups", "work_nodes", "workflow_questions",
];
const cases: unknown[] = [];
let schema = "";
for (const state of states) {
  for (const table of tables) {
    const home = mkdtempSync(join(tmpdir(), "pacer-read-oracle-"));
    try {
      const ctx = { home, pacerHome: join(home, "pacer"), now: 1000, env: {} } as Ctx;
      const db = workflowDatabase(ctx);
      if (!schema) {
        schema = db.query<{ sql: string }, []>(
          "SELECT sql FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        ).all().map(row => `${row.sql};`).join("\n");
      }
      let setup = "";
      if (state !== "empty") {
        setup += `INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,branch,orchestrator_state)
          VALUES('run_fixture','test',1,'/tmp/fixture','B','Ship','running','{}',1,10,20,'pacer/run_fixture','${state === "blocked" ? "blocked" : "idle"}');`;
      }
      if (state === "failed") {
        setup += `INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,ended_at,error)
          VALUES('run_fixture','build',1,'','failed',10,20,'failed');`;
      }
      if (["active", "review", "conflict"].includes(state)) {
        setup += `INSERT INTO workflow_defs(id,version,source,def,added_at)
          VALUES('test',1,'fixture','{"id":"test","version":1,"entry":"build","steps":{"build":{"type":"agent","kind":"feature"}}}',1);`;
        if (state === "active") {
          setup += `INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at)
            VALUES('run_fixture','build',1,'','running',10);`;
        } else {
          const task = {
            id: "t-20261213-000000-abcd", rev: 1, state: "done", createdAt: 10,
            settledAt: 20, title: "Build", brief: { goal: "Build", repo: "/tmp/fixture" }, attempts: [],
          };
          setup += `INSERT INTO tasks(id,rev,state,created_at,updated_at,record)
            VALUES('${task.id}',1,'done',10,20,'${JSON.stringify(task)}');`;
          setup += `INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,task_id,result,started_at)
            VALUES('run_fixture','build',1,'','waiting','${task.id}','{}',10);`;
          if (state === "conflict") {
            setup += `UPDATE workflow_runs SET conflict='[{"taskId":"${task.id}","resolutionTaskId":"record","branch":"main"}]'
              WHERE id='run_fixture';`;
          }
        }
      }
      if (state === "acting") {
        setup += `INSERT INTO workflow_turns(id,run_id,planner,status,started_at,deadline)
          VALUES('turn1','run_fixture','codex','running',30,500);`;
      }
      if (setup) db.exec(setup);
      const fault = `DROP TABLE IF EXISTS ${table}; CREATE TABLE ${table}(id TEXT PRIMARY KEY) WITHOUT ROWID;`;
      db.exec(fault);
      let throws = false;
      let items: ReturnType<typeof deriveWorkflowAttention> = [];
      let runs: ReturnType<typeof composeSnapshotRuns> = [];
      try {
        items = deriveWorkflowAttention(ctx);
        runs = composeSnapshotRuns(ctx);
      } catch {
        throws = true;
      }
      cases.push({ name: `${state}:${table}`, sql: setup + fault, throws, items, runs });
      // The task-store connection cache owns and evicts these handles.
    } finally {
      rmSync(home, { recursive: true, force: true });
    }
  }
}
writeFileSync(
  "crates/read-model/tests/fixtures/workflow-read-pattern.json",
  JSON.stringify({ schema, cases }, null, 2) + "\n",
);
console.log(`Captured ${cases.length} TS workflow read scenarios`);
