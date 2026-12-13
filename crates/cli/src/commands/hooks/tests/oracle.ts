// Isolated differential boundary: all process/host discovery is disabled.
import { shutdownPlugins } from '../../../../../../src/plugins';
import { makeCtx } from '../../../../../../src/ctx';
import { loadActivity } from '../../../../../../src/pace/activity';
import { statusLine } from '../../../../../../src/install/statusline';
import { makeClassifierHooks } from '../../../../../../src/classify/classifier-hooks';
import { guardEventId } from '../../../../../../src/classify/state';
const arg = JSON.parse(process.env.HOOK_ORACLE_INPUT ?? await Bun.stdin.text());
globalThis.fetch = async () => { throw new Error('oracle forbids network'); };
const ctx = makeCtx({home: process.env.HOME!, pacerHome: process.env.PACER_HOME!, env: process.env, now: arg.now, which: () => null, run: async () => ({code:127, stdout:'', stderr:''})});
if (arg.op === 'activity') console.log(JSON.stringify(await loadActivity(ctx)));
if (arg.op === 'statusline') console.log(await statusLine(ctx, arg.input ?? '{}'));
if (arg.op === 'unicode') console.log(JSON.stringify({excerpt:arg.text.slice(0,400), id:guardEventId({subagentType:'general-purpose',prompt:arg.text})}));
if (arg.op === 'classifier') {
  const hooks = makeClassifierHooks({loadStrategy: () => ({providers:{},classifier:{default:'ollama'}} as any), adapters: () => Object.fromEntries(['rules','ollama','jev'].map(id => [id,{id,external:false,ask:async()=>({value:false,confidence:0.99,latencyMs:0,costUsd:0})}])) as any});
  console.log(JSON.stringify(await hooks.guard(ctx,{subagentType:'general-purpose', prompt:'research design'})));
}

await shutdownPlugins(ctx);
process.exit(0);
