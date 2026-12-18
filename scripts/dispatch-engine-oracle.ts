// Regenerates crates/dispatch/src/oracle/engine_outcomes.json: `runDecision` (src/dispatch/engines.ts)
// run over a plugin engine's answers. The Rust test `a_plugin_engines_answer_is_judged_as_run_decision_judges_it`
// feeds the same answers to `pacer_dispatch::Pending::finish`. A string "$pad:N" stands for N "x" (both sides expand it).
// Usage: bun scripts/dispatch-engine-oracle.ts
import { runDecision } from "../src/dispatch/engines";
import { decisionRequestSchema } from "../src/dispatch/types";

const config = {tierTargets:{simple:"small",standard:"medium",complex:"frontier"},engine:"plugin:xx",engineFallback:"queue",timeoutMs:1000,learning:{enabled:false,minSamples:20,maxAgeDays:90},discovery:{enabled:false,runners:[],models:[]},reservePct:0,comfortablePct:20,steps:[{id:"capable-with-headroom",match:{},require:{},prefer:{models:[],strengths:[]},candidates:{},capacity:"comfortable",rank:["task-fit","spare-capacity"]}],onNoMatch:"queue"};
const cand = (id: string) => ({runner:"codex",account:"codex",executor:"codex",id,binding:{kind:"exact",id:"m"},actualModel:null,tier:"medium",strengths:[],provenance:"declared",poolIds:[],headroom:null,burn:null,cost:null,capacityKnown:false});
const request: any = {schemaVersion:1,requestId:"r",now:10,deadline:11,task:{kind:null,requirements:{},preferences:{models:[],strengths:[]},provenance:"request"},candidates:[cand("a"),cand("b")],observations:[],observationRevision:"o",strategyHash:"s",config};
const parsed = decisionRequestSchema.safeParse(request);
if (!parsed.success) { console.error(JSON.stringify(parsed.error.issues)); process.exit(2); }

const emoji = (n: number) => "😀".repeat(n);
const ranked = (over: any = {}) => ({state:"ranked",choices:[{id:"b",factors:[1,2],reason:"é"}],step:"s",skipped:["x"],...over});
const choice = (over: any = {}) => ({id:"a",factors:[],reason:"",...over});
const nomatch = (over: any = {}) => ({state:"no-match",reason:"r",skipped:[],...over});
const tier = (over: any = {}) => ({targetTier:"medium",selectedTier:"unknown",reason:"target-match",...over});
const outs: Record<string, unknown> = {
  ranked: ranked({tier: tier()}),
  nomatch: nomatch(),
  abstain: {state:"abstain",reason:"",skipped:[]},
  unknown: ranked({choices:[choice({id:"zz"})]}),
  dup: ranked({choices:[choice(),choice()]}),
  extra: ranked({x:1}),
  noskipped: {state:"ranked",choices:[choice()],step:"s"},
  badtier: nomatch({tier: tier({targetTier:"unknown",selectedTier:"small"})}),
  emptychoices: ranked({choices:[]}),
  str: "x", nul: null,
  choiceExtra: ranked({choices:[choice({extra:1})]}),
  tierExtra: ranked({tier: tier({extra:1})}),
  tierNull: ranked({tier: null}),
  tierBadReason: ranked({tier: tier({reason:"other"})}),
  reason501Emoji: nomatch({reason: emoji(501)}),
  reason1000Emoji: nomatch({reason: emoji(1000)}),
  reason1001Emoji: nomatch({reason: emoji(1001)}),
  reason1000Ascii: nomatch({reason: "x".repeat(1000)}),
  reason1001Ascii: nomatch({reason: "x".repeat(1001)}),
  choiceReason1000Emoji: ranked({choices:[choice({reason: emoji(1000)})]}),
  choiceReason1001Emoji: ranked({choices:[choice({reason: emoji(1001)})]}),
  step256Emoji: ranked({step: emoji(256)}),
  step257Emoji: ranked({step: emoji(257)}),
  step129Emoji: ranked({step: emoji(129)}),
  emptyStep: ranked({step: ""}),
  skipped64: ranked({skipped: Array.from({length:64},(_, i)=>`s${i}`)}),
  skipped65: ranked({skipped: Array.from({length:65},(_, i)=>`s${i}`)}),
  skippedEmptyName: ranked({skipped: [""]}),
  skippedName256Emoji: ranked({skipped: [emoji(256)]}),
  skippedName257Emoji: ranked({skipped: [emoji(257)]}),
  factors16: ranked({choices:[choice({factors: Array(16).fill(1)})]}),
  factors17: ranked({choices:[choice({factors: Array(17).fill(1)})]}),
  factorString: ranked({choices:[choice({factors: ["1"]})]}),
  emptyChoiceId: ranked({choices:[choice({id:""})]}),
  oversize: nomatch({extra: "$pad:300000"}),
};
const expand = (v: any): any => typeof v === "string" && v.startsWith("$pad:") ? "x".repeat(Number(v.slice(5)))
  : Array.isArray(v) ? v.map(expand) : v && typeof v === "object" ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, expand(x)])) : v;
const engine = (decide: () => Promise<unknown>) => ({id:"plugin:xx",version:"1",decide});
const strip = ({request: _r, ...rest}: any) => rest;
const cases: Record<string, unknown> = {};
for (const [k, v] of Object.entries(outs)) cases[k] = {output: v, expected: strip(await runDecision(request, engine(async () => expand(v)), () => 10))};
cases.late = {output: outs.ranked, late: true, expected: strip(await runDecision(request, engine(async () => outs.ranked), () => 11))};
cases.throws = {failed: true, expected: strip(await runDecision(request, engine(async () => { throw new Error("x"); }), () => 10))};
await Bun.write(new URL("../crates/dispatch/src/oracle/engine_outcomes.json", import.meta.url), JSON.stringify({request, cases}, null, 1) + "\n");
