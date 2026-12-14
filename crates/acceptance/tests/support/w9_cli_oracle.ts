// Read/validation-only CLI oracle. The harness supplies a private HOME, service and PATH.
import { makeCtx } from "../../../../src/ctx";
import { runCmd } from "../../../../src/commands/run";
import { workflowCmd } from "../../../../src/commands/workflow";
const [family, ...args] = process.argv.slice(2);
if (!(family === "run" && ["show", "list", "graph"].includes(args[0]!) || family === "workflow" && ["validate", "list"].includes(args[0]!))) throw Error("oracle accepts only reads and validation");
const ctx = makeCtx();
console.log(JSON.stringify(family === "run" ? await runCmd(args, ctx) : await workflowCmd(args, ctx)));
