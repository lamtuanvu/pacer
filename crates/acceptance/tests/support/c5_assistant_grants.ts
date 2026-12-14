import assert from "node:assert/strict";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { makeCtx } from "../../../../src/ctx";
import { createRedactor } from "../../../../src/assistant/redact";
import { openAssistantTurnFor } from "../../../../src/assistant/turn-tools";
import { issueAssistantGrant, revokeAssistantGrants } from "../../../../src/dispatch/work";
import { startServer } from "../../../../src/serve/http";
const ctx = makeCtx();
const turn = "c5-bound-turn";
let effects = 0;
const close = openAssistantTurnFor(turn, {
  turnId: turn, scope: { kind: "dispatch", days: 7 },
  read: async () => { effects++; return { snapshot: { counts: { open: 3 } } }; },
  redactor: createRedactor([], ctx.home), cards: { task: () => null },
  state: { cards: [], notes: [], toolLog: [], seenTasks: new Set(), rounds: { used: 0, max: 6 } },
});
const server = startServer(() => ctx, { port: 0, listener: false, pumpMs: 0, backgroundWorker: false, supervisionWorker: false });
const issue = (expiresAt: number) => issueAssistantGrant(ctx, { turnId: turn, conversationId: "c5-conversation", expiresAt });
async function check(grant: string, turnId: string, refused: boolean, allTools = false) {
  const transport = new StdioClientTransport({ command: process.env.PACER_ACCEPTANCE_PACER!, args: ["mcp", "--assistant"], env: {
    ...process.env as Record<string, string>, PACER_CORE: "off", PACER_ASSISTANT_GRANT: grant,
    PACER_ASSISTANT_TURN: turnId, PACER_ASSISTANT_URL: `http://127.0.0.1:${server.port}`,
  } });
  const client = new Client({ name: "c5-grant-regression", version: "1" });
  try {
    await client.connect(transport);
    const tools = (await client.listTools()).tools;
    assert(tools.length > 1);
    for (const name of allTools ? tools.map(t => t.name) : ["snapshot"]) {
      const result = await client.callTool({ name, arguments: {} });
      assert.equal(result.isError === true, refused, `${name}: ${JSON.stringify(result)}`);
      if (refused) assert(!JSON.stringify(result).includes(grant));
    }
    // Even a well-formed link cannot use the owner/planner operation catalog.
    const outside = await client.callTool({ name: "delegate", arguments: { goal: "must not launch" } });
    assert.equal(outside.isError, true);
  } finally { await client.close(); await transport.close(); }
}
try {
  const valid = issue(ctx.now + 3600);
  await check(valid, turn, false);
  assert.equal(effects, 1);
  await check(valid, "c5-wrong-turn", true);
  assert.equal(effects, 1);
  const expired = issue(ctx.now + 1);
  ctx.now += 2;
  // Every advertised tool remains powerless once the turn grant expires.
  await check(expired, turn, true, true);
  assert.equal(effects, 1);
  revokeAssistantGrants(ctx, turn);
  await check(valid, turn, true, true);
  assert.equal(effects, 1);
  console.log("PASS: live, wrong-turn, expired, revoked; catalog adds no grant authority");
} finally { close(); await server.stop(); }
