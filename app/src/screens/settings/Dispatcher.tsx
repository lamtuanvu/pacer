import { DispatcherModelChoice } from "./DispatcherModelChoice";
import type { DispatchConfig, DispatchPreview, ModelRecord } from "../../../../src/dispatch/types";
import { MAX_PROBES_PER_DAY, MAX_COST_PCT } from "../../../../src/view-model/certification-schedule";
import { executorLabel } from "../../../../src/view-model/words";
import type { RouteExplanation } from "../../../../src/core/dispatch-explain";
import { explainHeadline, modelCopy, plannerCopy, reasonCopy, reasonSeverity, type ExplainLabels } from "../../../../src/view-model/route-explain";
import type { Rule } from "../../model/executors";
import type { ProjectStrategyView } from "../../model/project-strategies";
import { kinds as taskKinds } from "../../model/tasks";
import { clock } from "../../../../src/view-model/time";
import type { RouteQuery } from "../../router";
import type { BrowserApi } from "../../data/api";
import { verifyFailureWords } from "../../../../src/view-model/control-words";
import { CONNECT_HREF } from "../../data/control-check";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { ComponentChildren } from "preact";
import { SortableList, useStableKeys } from "../../ds/SortableList";
import { DispatcherGuidedSetup } from "./DispatcherSetup";
import { useDispatcherStyles } from "./dispatcher-styles";
import { Button, ButtonLink, TextAction } from "../../ds/Button";
import { Checkbox, Disclosure, Field, TextArea, TextInput } from "../../ds/Controls";
import { ChoicePicker } from "../../ds/ChoicePicker";
import { AgentMark } from "../../ds/AgentMark";
import { SettingRow } from "../../ds/SettingRow";
import { SectionHeading } from "../../ds/SectionHeading";
import { ActionStatus } from "../../ds/ActionStatus";
import { ErrorMessage, useTaskContext } from "../task-shared";
import { Section, useResource } from "./shared";

const now = () => Date.now() / 1000;
const formatTime = (seconds: number | null): string => seconds === null ? "Never" : clock(seconds, now());
const formatDuration = (at: number, from: number): string => {
  if (at <= 0) return "—";
  const seconds = Math.max(0, Math.round(at - from));
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h ${Math.floor((seconds % 3600) / 60)}m`;
  const days = Math.floor(seconds / 86400);
  return `${days}d ${Math.floor((seconds % 86400) / 3600)}h`;
};

export interface DispatcherConfigView {
  strategy: string;
  planner: string;
  plannerAccount: string;
  source: "built-in" | "strategy";
  config: DispatchConfig;
}

const stepNames:Record<string,string>={"capable-with-headroom":"Capable model with spare capacity","usable-fallback":"Usable fallback"};
function stepTitle(id:string):string {return stepNames[id]??id.replaceAll("-"," ").replace(/\b\w/g,letter=>letter.toUpperCase());}
function capacityLabel(value:string):string {return value==="comfortable"?"Spare capacity":value==="usable"?"Some capacity":"Unknown capacity allowed";}
function modelLabel(model:Pick<ModelRecord,"binding">):string {return model.binding.kind==="exact"?model.binding.id:"Agent default";}
export interface DispatcherInventory {models:ModelRecord[];advertised:{runner:string;account:string;model:{id:string};authorized:boolean}[];observedAt:number|null}
interface EnforcementRunner {
  runner:string;account:string;agent:string;version:string|null;
  probeSupported:boolean;unsupportedReason:string|null;probeMode:"ask"|"auto"|"off";
  state:"certified"|"uncertified"|"stale";reason?:string;
  lastProbedAt:number|null;expiresAt:number|null;
  nextEligibleAt:number;probesToday:number;lastCostPct:number|null;
  consent:"granted"|"declined"|"unasked";
  /** Absent from a service older than this app. */
  scheduleReason?:string|null;
  scheduleRepo?:string|null;
  scheduleUnsupportedReason?:string|null;
  /** A maximum-length pause, as the doctor reports it. Absent from a service older than this app. */
  schedulePaused?:boolean|null;
}
interface EnforcementReading {repo:string;scope:string;runners:EnforcementRunner[]}
const enforcementStateCopy={certified:"Verified",uncertified:"Needs verification",stale:"Verification expired"};
function nativeControlReasonCopy(reason:string,probeSupported=true):string {
  if(reason.includes("no resolvable configuration folder"))return "Connect this account before verification";
  if(!probeSupported||reason.includes("interactive launches")||reason.includes("conversation launches")||reason.includes("Project-level native control overrides"))return "Verification is not available for this executor yet";
  if(reason.includes("not been verified")||reason.includes("is unverified"))return "Run verification before assigning managed work";
  if(reason.includes("verification expired"))return "Run verification again";
  if(reason.includes("configuration changed"))return "Executor settings changed; run verification again";
  if(reason.includes("tool-result observation")||reason.includes("no native tool-result observer")||reason.includes("does not yet have a host-observed canary"))return "Verification is not available for this executor yet";
  return "This executor cannot be verified in its current setup";
}
function consentLabel(consent:"granted"|"declined"|"unasked"):string {
  if(consent==="granted")return "consent: granted";
  if(consent==="declined")return "consent: declined";
  return "";
}
export interface ConsentAction {label:string;ariaLabel:string;send:readonly [account:string,granted:boolean];variant:"secondary"|"quiet"}
/**
 * The buttons each consent state offers, and the exact arguments each one
 * sends. The control passes `send` through unchanged, so an inverted boolean
 * or a wrong account here is one on screen, and a test of this is a test of
 * the wiring.
 */
export function consentActions(account:string, consent:"granted"|"declined"|"unasked"):ConsentAction[]{
  const grant:ConsentAction={label:"Grant consent",ariaLabel:`Grant consent for ${account}`,send:[account,true],variant:"secondary"};
  // Withdrawing is the only way to stop recurring spend, so it is as visible as granting.
  if(consent==="granted")return [{label:"Withdraw consent",ariaLabel:`Withdraw consent for ${account}`,send:[account,false],variant:"secondary"}];
  if(consent==="declined")return [grant];
  return [grant,{label:"Decline",ariaLabel:`Decline probes for ${account}`,send:[account,false],variant:"quiet"}];
}
export function scopedEnforcementReading(reading:EnforcementReading|undefined,repo:string,repos:readonly {key:string;path:string}[]):EnforcementReading|undefined {
  const path=repos.find(item=>item.key===repo)?.path??repo;
  return reading?.repo===path?reading:undefined;
}
function CertificationSchedule({item}:{item:EnforcementRunner}){
  const t=now();
  const parts:string[]=[];
  if(item.scheduleRepo)parts.push(`scheduled probing targets ${item.scheduleRepo}, not this repository`);
  // Turning scheduling off is a setting, not a fault, so it reads as plain state.
  if(item.probeMode==="off")parts.push("scheduled probing: off");
  if(item.lastProbedAt)parts.push(`last probe: ${formatTime(item.lastProbedAt)}`);
  if(item.expiresAt&&item.expiresAt>t)parts.push(`expires: ${formatTime(item.expiresAt)}`);
  if(item.probeMode!=="off"&&item.nextEligibleAt>t)parts.push(`next eligible: in ${formatDuration(item.nextEligibleAt,t)}`);
  if(item.probesToday>0)parts.push(`probes today: ${item.probesToday}`);
  // A measured delta carries full float precision; one decimal is all a reader needs.
  if(item.lastCostPct!==null)parts.push(`last probe cost: ${Math.round(item.lastCostPct)}% of account window`);
  const consentText=consentLabel(item.consent);
  if(consentText)parts.push(consentText);
  // Why renewal is not happening, in the doctor's words. A pause is Pacer's own
  // decision, so it reads as plain state; "off" and a current certificate
  // already say it above.
  // The obstacle is the scheduled repository, not this executor, which may well be
  // verifiable here and shows an enabled Verify control beside this line. Borrowing
  // nativeControlReasonCopy would repeat verbatim the sentence another row uses for a
  // genuinely unverifiable executor.
  const reason=item.scheduleReason??(item.scheduleUnsupportedReason
    ?(item.scheduleRepo?`verification is not available in ${item.scheduleRepo}`:nativeControlReasonCopy(item.scheduleUnsupportedReason,false))
    :null);
  if(reason&&item.probeMode!=="off"&&item.state!=="certified")
    parts.push(`${item.schedulePaused?"probing paused":"not probing now"}: ${reason}`);
  if(!parts.length)return null;
  return <div className="u3-muted">{parts.join(" · ")}</div>;
}
function ConsentControl({item,busy,onConsent}:{item:EnforcementRunner;busy?:boolean;onConsent:(account:string,granted:boolean)=>void}){
  // With scheduling off, consent decides nothing: offering it would be a control
  // that cannot take effect.
  if(!item.probeSupported||item.probeMode==="off")return null;

  const actions=consentActions(item.account,item.consent);
  // Every button that can start quota spend carries its price, whatever state led here.
  const offersGrant=actions.some(action=>action.send[1]);
  return <div className="u3-setting-consent pc-stack pc-stack--compact">
    {offersGrant&&<div className="u3-muted">
      Scheduled certification probes spend <strong>{item.account}</strong>'s quota to verify native child blocking.
      Certificates expire within 24 hours, so this recurs automatically.
      At most {MAX_PROBES_PER_DAY} probes per day. Pacer pauses probing for at least 24 hours if one costs more than {MAX_COST_PCT}% of the account's window, then retries when eligible.
      Probes start only when the account's measured headroom is above the certification headroom floor.
    </div>}
    <div className="pc-cluster">
      {actions.map(action=><Button key={action.label} size="sm" variant={action.variant} {...{[SLOT_ATTRIBUTE]:slotOf(item.runner,"consent")}}
        aria-disabled={busy||undefined} onClick={()=>{if(!busy)onConsent(...action.send);}} aria-label={action.ariaLabel}>{action.label}</Button>)}
    </div>
  </div>;
}
type EnforcementControl="probe"|"consent";
const slotOf=(runner:string,control:EnforcementControl)=>`${control}:${runner}`;
export function DispatcherEnforcementRows({reading,canProbe,canConsent=true,probing,probingElsewhere,consenting,status,onProbe,onConsent}:{
  reading:EnforcementReading;canProbe:boolean;canConsent?:boolean;probing:string|null;probingElsewhere?:boolean;consenting?:boolean;
  /** What the last action on one of this executor's controls said, shown beside that control. */
  status?:(runner:string,control:EnforcementControl)=>ComponentChildren;
  onProbe:(runner:string)=>void;onConsent:(account:string,granted:boolean,runner:string)=>void;
}){
  return <>{reading.runners.map(item=><div className="pc-stack pc-stack--compact" key={item.runner}>
    <SettingRow variant="board" label={executorLabel(item.runner)}
      description={<>Account {item.account} · {item.version??"version unknown"}{item.reason?` · ${nativeControlReasonCopy(item.reason,item.probeSupported)}`:""}</>}
      status={{tone:item.state==="certified"?"good":"neutral",label:!item.probeSupported&&item.state!=="certified"?"Unavailable":enforcementStateCopy[item.state]}}>
      {canProbe&&item.probeSupported&&item.state!=="certified"?
        <Button size="sm" {...{[SLOT_ATTRIBUTE]:slotOf(item.runner,"probe")}} aria-busy={probing===item.runner&&!probingElsewhere} aria-disabled={!!probing||undefined} onClick={()=>{if(!probing)onProbe(item.runner);}}>Verify control</Button>
      :null}
    </SettingRow>
    {status?.(item.runner,"probe")}
    {item.probeSupported?<CertificationSchedule item={item}/>:null}
    {!item.probeSupported&&item.state!=="certified"?
      <div className="u3-muted"><a className="pc-inline-link" href="#/settings/agents">View agents</a>, then refresh status.</div>
    :null}
    {canConsent?<ConsentControl item={item} busy={consenting} onConsent={(account,granted)=>onConsent(account,granted,item.runner)}/>:null}
    {canConsent?status?.(item.runner,"consent"):null}
  </div>)}</>;
}

export function DispatcherModelInventory({inventory}:{inventory:DispatcherInventory}) {
  return <div className="pc-card">
    <p>These models can be considered by the dispatcher. A declared tier is a configuration choice, not a measured quality score. <TextAction href="#/settings/agents">View agents</TextAction></p>
    {inventory.models.length?<div className="pc-stack pc-stack--compact">{inventory.models.map(model=><SettingRow variant="board" key={`${model.runner}:${modelLabel(model)}`}
      label={<>{executorLabel(model.executor)} · {modelLabel(model)}</>}
      description={<>Account {model.account} · {model.tier==="unknown"?"Tier unknown":`${model.tier} tier`} · {model.actualModel?`Observed model ${model.actualModel}`:"Exact model unknown"}</>}
      status={{tone:"neutral",label:model.provenance==="observed"?"Allowed from discovery":"Configured"}}>{null}</SettingRow>)}</div>:<p>No allowed models are configured for this saved setup.</p>}
    {!!inventory.advertised.filter(model=>!model.authorized).length&&<p className="u3-muted">Other advertised models are suggestions only; they are not enabled automatically.</p>}
  </div>;
}

function excludedCopy(reason:string):string {
  if(reason==="Task requirements not satisfied")return "Does not meet the task's requirements";
  if(reason==="Runner unavailable or disabled")return "Executor is unavailable or disabled";
  if(reason==="Quota exhausted")return "Account capacity is exhausted";
  if(reason==="Runner not healthy")return "Executor health check failed";
  if(reason==="Different pinned model")return "A different model was requested";
  if(reason.startsWith("Native subagent control")||reason.includes("native control"))return nativeControlReasonCopy(reason);
  return "This executor is not eligible for this task";
}
/** A `dispatch.explain` answer: the choice, why, who else was considered and what could change it. */
export function RouteExplanationResult({result,draftNote="Uses your unsaved choice ladder."}:{result:RouteExplanation;draftNote?:string}) {
  const labels:ExplainLabels={executor:executorLabel,step:stepTitle,now:Date.now()/1000,outcome:result.outcome};
  const copyReason=(item:RouteExplanation["reasons"][number])=>reasonCopy(item,labels,item.subject&&(item.subject!==result.chosen?.runner||item.code==="capacity_unmeasured"||item.code==="default_model_unresolved")?executorLabel(item.subject):undefined);
  const fallbacks=result.fallbacks.filter(item=>item.executor!==result.chosen?.executor||item.runner!==result.chosen?.runner);
  return <div className="pc-route-result">
    <div className="pc-route-result__header">{result.chosen?<div className="pc-route-result__choice"><span className="pc-current-setup__label">Would go to</span><strong className="pc-route-result__name">{executorLabel(result.chosen.runner)}</strong><span className="u3-muted">{result.chosen.account} · {modelCopy(result.chosen)} · {result.chosen.host?`Host ${result.chosen.host}`:"This machine"}</span></div>:<p><strong>{explainHeadline(result,labels)}</strong></p>}
    {result.step&&<p>Matched: Step {result.step.index+1} · {stepTitle(result.step.id)}</p>}</div>
    <div className="pc-route-result__body pc-stack pc-stack--compact">
    {result.strategy.draft&&<p className="u3-muted">{draftNote}</p>}
    {!!result.reasons.length&&<ul>{result.reasons.map((item,index)=><li key={`${item.code}:${index}`}>{copyReason(item)}</li>)}</ul>}
    {!!fallbacks.length&&<div><strong>Also considered</strong><ul className="pc-route-result__candidates">{fallbacks.map((item,index)=>{
      const severity=item.state==="eligible"?"good":reasonSeverity(item.reason?.code);
      return <li key={`${item.runner}:${index}`}><span aria-hidden="true" className={`pc-route-result__glyph pc-route-result__glyph--${severity}`}>{({good:"✓",neutral:"–",soft:"◐",hard:"✕"})[severity]}</span><span><strong>{executorLabel(item.runner)}</strong>: {item.state==="eligible"?(result.chosen?"Could take it if the choice above cannot.":"Could take it."):item.reason?reasonCopy(item.reason,labels):"Left out."}</span></li>;
    })}</ul></div>}
    <p className="u3-muted">{plannerCopy(result.planner,labels)}</p>
    {!!result.uncertainty.length&&<Disclosure summary="What could change this"><ul>{result.uncertainty.map((item,index)=><li key={`${item.code}:${index}`}>{copyReason(item)}</li>)}</ul></Disclosure>}
    </div>
  </div>;
}

function previewHeadline(preview:DispatchPreview):string {
  const proposal=preview.proposal;
  const top=preview.validation==="valid"&&proposal?.state==="ranked"?preview.request.candidates.find(candidate=>candidate.id===proposal.choices[0]?.id):undefined;
  if(top)return `Pacer would choose ${executorLabel(top.runner??top.executor)}`;
  return preview.recommendedAction==="queue"?"Pacer would hold this task until an executor can take it":"No executor can take this task now";
}

export function DispatcherPreviewResult({preview}:{preview:DispatchPreview}) {
  const proposal=preview.proposal;
  const top=proposal?.state==="ranked"?preview.request.candidates.find(candidate=>candidate.id===proposal.choices[0]?.id):undefined;
  return <div className="pc-card">
    <SectionHeading>Preview result</SectionHeading>
    {preview.validation!=="valid"?<p>{preview.validation==="timeout"?"The decision engine timed out.":"The decision engine returned an invalid choice."} Pacer {preview.recommendedAction==="queue"?"would queue this work.":"cannot select an executor."}</p>:proposal?.state==="ranked"&&top?<><p><strong>{executorLabel(top.executor)}</strong> · {modelLabel(top)} · {top.headroom===null?"Capacity unknown":`${Math.round(top.headroom)}% spare capacity`}</p><p>Matched step: {stepTitle(proposal.step)}. {top.actualModel?`Observed model ${top.actualModel}.`:"Exact model unknown."}</p>{proposal.choices.length>1&&<p>{proposal.choices.length-1} other eligible choice{proposal.choices.length===2?"":"s"}.</p>}</>:<p>{preview.recommendedAction==="queue"?"No eligible choice now. Pacer would queue this work.":"No eligible choice is available."}</p>}
    {!!preview.excluded.length&&<div><strong>Not considered</strong><ul>{preview.excluded.map((item,index)=><li key={`${item.id}:${index}`}>{executorLabel(item.id)}: {excludedCopy(item.reason)}</li>)}</ul></div>}
    {!!preview.uncertainty.length&&<p className="u3-muted">Some model or capacity readings are unknown. This preview uses cached readings and does not reserve an executor; the actual choice may change.</p>}
  </div>;
}

const rankOptions=[
  {value:"task-fit",label:"Task fit"},{value:"spare-capacity",label:"Spare capacity"},
  {value:"burn-before-reset",label:"Use capacity before reset"},{value:"cheapest-first",label:"Lower cost"},{value:"preference",label:"Model preference"},
];
const capacityOptions=[{value:"comfortable",label:"Spare capacity"},{value:"usable",label:"Some capacity"},{value:"unknown",label:"Allow unknown capacity"}];
const tierOptions=[{value:"",label:"Any tier"},{value:"small",label:"Small"},{value:"medium",label:"Medium"},{value:"frontier",label:"Frontier"}];
const splitList=(value:string)=>value.split(",").map(item=>item.trim()).filter(Boolean);
const optionalList=(value:string)=>{const items=splitList(value);return items.length?items:undefined;};
export const candidateRestriction=(candidate: LadderStep["candidates"], field:"executors"|"models", value:string):LadderStep["candidates"]=>({...candidate,[field]:optionalList(value)});
const rankLabel=(value:string)=>rankOptions.find(option=>option.value===value)?.label??"Other criterion";
/** A comma-separated list field: keeps the typed text (commas, spaces) while focused and reports it on each input. */
export function ListField({label,help,value,onText,disabled,placeholder,marker}:{label:string;help?:string;value:readonly string[]|undefined;onText:(text:string)=>void;disabled?:boolean;placeholder?:string;marker?:string}){
  const joined=value?.join(", ")??"",[text,setText]=useState(joined),focused=useRef(false);
  useEffect(()=>{if(!focused.current)setText(joined);},[joined]);
  return <Field label={label} help={help}><TextInput value={text} disabled={disabled} placeholder={placeholder} data-list-field={marker}
    onFocus={()=>{focused.current=true;}} onBlur={()=>{focused.current=false;setText(joined);}}
    onInput={event=>{const next=event.currentTarget.value;setText(next);onText(next);}}/></Field>;
}
type LadderStep=DispatchConfig["steps"][number];
const listFields:[string,string,(step:LadderStep)=>string[]|undefined,(step:LadderStep,value:string)=>LadderStep][]=[
  ["Only these executors","Optional hard restriction. Use executor IDs separated by commas.",step=>step.candidates.executors,(step,value)=>({...step,candidates:candidateRestriction(step.candidates,"executors",value)})],
  ["Only these models","Optional hard restriction. Model IDs must already be allowed by the strategy.",step=>step.candidates.models,(step,value)=>({...step,candidates:candidateRestriction(step.candidates,"models",value)})],
  ["Prefer these models","A preference ranks eligible models but does not exclude others.",step=>step.prefer.models,(step,value)=>({...step,prefer:{...step.prefer,models:splitList(value)}})],
];
export function DispatcherLadderFields({config,onChange,disabled}:{config:DispatchConfig;onChange:(config:DispatchConfig)=>void;disabled?:boolean}) {
  const keys=useStableKeys(config.steps.length);
  const patch=(index:number,change:(step:LadderStep)=>LadderStep)=>onChange({...config,steps:config.steps.map((step,at)=>at===index?change(step):step)});
  const reorder=(order:string[])=>{const byKey=new Map(keys.current.map((key,at)=>[key,config.steps[at]!]));keys.current=order;onChange({...config,steps:order.map(key=>byKey.get(key)!)});};
  const remove=(key:string)=>{const at=keys.current.indexOf(key);if(at<0)return;keys.current=keys.current.filter(item=>item!==key);onChange({...config,steps:config.steps.filter((_,index)=>index!==at)});};
  const add=()=>{let number=config.steps.length+1;while(config.steps.some(step=>step.id===`step-${number}`))number++;onChange({...config,steps:[...config.steps,{id:`step-${number}`,match:{},require:{},prefer:{models:[],strengths:[]},candidates:{},capacity:"comfortable",rank:["task-fit","spare-capacity"]}]});};
  return <div className="pc-stack pc-stack--section">
    <SettingRow variant="board" label="Spare capacity threshold" description="A step requiring spare capacity uses this percentage as its minimum."><TextInput type="number" min="0" max="100" disabled={disabled} value={String(config.comfortablePct)} onInput={event=>onChange({...config,comfortablePct:Number(event.currentTarget.value)})}/></SettingRow>
    <SettingRow variant="board" label="Keep capacity in reserve" description="Percentage Pacer leaves unused when selecting a model."><TextInput type="number" min="0" max="100" disabled={disabled} value={String(config.reservePct)} onInput={event=>onChange({...config,reservePct:Number(event.currentTarget.value)})}/></SettingRow>
    <SortableList iconControls label="Ladder steps, first match wins" disabled={disabled} onReorder={reorder} onRemove={config.steps.length>1?remove:undefined}
      items={config.steps.map((step,index)=>({key:keys.current[index]!,label:stepTitle(step.id),leading:<span className={`pc-ladder-number pc-ladder-number--${step.capacity==="comfortable"?"good":step.capacity==="usable"?"warn":"muted"}`} aria-hidden="true">{index+1}</span>,detail:<span className="u3-muted">Step {index+1} · {capacityLabel(step.capacity)}{step.match.kind?` · ${step.match.kind} tasks`:" · any task kind"} · Rank by {step.rank.map(rankLabel).join(", ")}</span>}))}
      renderExtra={(_,index)=>{const step=config.steps[index]!;return <Disclosure className="pc-disclosure-panel" summary={`Edit step ${index+1}`}><div className="pc-disclosure-panel__body pc-stack pc-stack--normal">
      <Field label={`Step ${index+1} name`}><TextInput value={step.id} maxLength={256} disabled={disabled} onInput={event=>patch(index,item=>({...item,id:event.currentTarget.value}))}/></Field>
      <Field label="Task kind" help="Optional. Leave empty to match any task kind."><TextInput value={step.match.kind??""} disabled={disabled} onInput={event=>patch(index,item=>({...item,match:event.currentTarget.value.trim()?{kind:event.currentTarget.value.trim()}:{}}))}/></Field>
      <Field label="Capacity needed"><ChoicePicker value={step.capacity} disabled={disabled} options={capacityOptions} onValueChange={value=>patch(index,item=>({...item,capacity:value as LadderStep["capacity"]}))}/></Field>
      <Field label="Minimum model tier"><ChoicePicker value={step.require.minTier??""} disabled={disabled} options={tierOptions} onValueChange={value=>patch(index,item=>({...item,require:{...item.require,minTier:value?value as NonNullable<LadderStep["require"]["minTier"]>:undefined}}))}/></Field>
      <Checkbox label="Model must support tools" disabled={disabled} checked={step.require.tools===true} onChange={event=>patch(index,item=>({...item,require:{...item.require,tools:event.currentTarget.checked?true:undefined}}))}/>
      {listFields.map(([label,help,read,write])=><ListField key={label} label={label} help={help} value={read(step)} disabled={disabled} onText={value=>patch(index,item=>write(item,value))}/>)}
      <Field label="Rank first by"><ChoicePicker value={step.rank[0]} disabled={disabled} options={rankOptions} onValueChange={value=>patch(index,item=>({...item,rank:[value as LadderStep["rank"][number],...item.rank.filter(rank=>rank!==value)]}))}/></Field>
    </div></Disclosure>;}}/>
    <div><Button disabled={disabled} onClick={add}>Add ladder step</Button></div>
    <SettingRow variant="board" label="When no step matches"><ChoicePicker value={config.onNoMatch} disabled={disabled} options={[{value:"queue",label:"Queue the work"},{value:"fail",label:"Report no eligible choice"}]} onValueChange={value=>onChange({...config,onNoMatch:value as DispatchConfig["onNoMatch"]})}/></SettingRow>
  </div>;
}

/** The Overview tab's intro line and its one header action, Preview a task. */
export function DispatcherOverview({previewOpen=false,onPreview}:{previewOpen?:boolean;onPreview?:()=>void}) {
  useDispatcherStyles();
  return <div className="pc-hub-intro" id="dispatcher">
    <p>The planner organizes the work. Pacer picks an agent and a model for each task it hands out.</p>
    {onPreview&&<Button size="sm" variant="secondary" aria-expanded={previewOpen} aria-controls="dispatch-preview" onClick={onPreview}>Try a task</Button>}
  </div>;
}

/** The profile list on Who can run what, also rendered in isolation by settings tests. */
export { DispatcherProfiles as SavedSetups } from "./DispatcherProfiles";

type DispatcherTab = "overview" | "rules";
/** Dispatcher Overview and the combined routing settings page. */
export function DispatcherSection({query,tab="overview"}:{query:RouteQuery;tab?:DispatcherTab}) {
  const {state}=useTaskContext();
  if(!state.features.ops.has("dispatch.config.get"))return <Section id="dispatcher" title="Dispatcher"><p>This service does not support dispatcher settings yet. Update the service to view the decision ladder.</p></Section>;
  return <DispatcherContent query={query} tab={tab}/>;
}
export function DispatcherReadError({error,reload,subject}:{error:unknown;reload:()=>void;subject:string}){
  if(!error)return null;
  return <div className="pc-stack pc-stack--compact"><p>Could not refresh {subject}. Showing the last loaded reading.</p><ErrorMessage error={error}/><div><Button onClick={reload}>Try again</Button></div></div>;
}
function DispatcherContent({query,tab}:{query:RouteQuery;tab:"overview"|"rules"}){
  const {state}=useTaskContext();
  const config=useResource<DispatcherConfigView>("dispatch.config.get");
  const models=useResource<DispatcherInventory>("dispatch.models");
  const [previewOpen,setPreviewOpen]=useState(false);
  const canPreview=state.features.ops.has("dispatch.explain")||state.features.ops.has("dispatch.preview");
  const preview=canPreview&&<DispatcherPreviewForm query={query} focusOnMount={tab==="overview"}/>;
  // Try a task opens the form under the intro; the form puts the cursor in its Task field when it mounts.
  const openPreview=()=>setPreviewOpen(open=>!open);
  if(!config.data)return <Section id="dispatcher" title="Dispatcher"><p role={config.error?"alert":undefined}>{config.error?"Dispatcher settings could not be loaded.":"Loading dispatcher settings…"}</p></Section>;
  return <><DispatcherReadError error={config.error} reload={config.reload} subject="dispatcher settings"/>
    {tab==="overview"?<><DispatcherOverview previewOpen={previewOpen} onPreview={canPreview?openPreview:undefined}/>
      {previewOpen&&preview}
      <DispatcherModelChoice initialConfig={config.data} initialInventory={models.data} onSaved={()=>{config.reload();models.reload();}}/></>
      :<DispatcherGuidedSetup view={config.data} onSaved={()=>{config.reload();models.reload();}}/>}
    {tab==="overview"&&(state.features.ops.has("dispatch.enforcement")?<DispatcherEnforcement query={query}/>:<Section id="native-control" title="Native subagent control"><p>Update the service to inspect managed delegation enforcement.</p></Section>)}
  </>;
}

/** What the last probe or consent answer said, per executor control, in the repository it was asked in. */
interface EnforcementFeedback {repo:string;text:string;running?:boolean;error?:unknown;verified?:boolean;since?:EnforcementReading;/** The check failed because the account's hooks are missing: offer Connect. */connect?:boolean;/** The service's own words, behind Details. */detail?:string}
/** A new action or a refresh clears what has settled, never the line of a request still running. */
const stillRunning=(all:Record<string,EnforcementFeedback>)=>Object.fromEntries(Object.entries(all).filter(([,item])=>item.running));
/*
 * Focus, per control (`slot`), as a small state machine:
 *
 *   idle    -- action starts --------------------------------------> running
 *   running -- reply succeeds -------------------------------------> settled
 *   running -- reply fails ----------------------------------------> idle
 *   settled -- first reading (or read error) after the reply -------> idle
 *   running or settled -- a render removes the button of this
 *             slot while it holds focus: focus its status ---------> idle
 *
 * Which control holds focus is read during render, before the DOM changes, because a browser drops focus as
 * soon as a button is removed. So it does not matter whether the removing reading arrives before or after the
 * reply, or what was pressed in between; and a reader who moved elsewhere is left there. Focus never moves to
 * a button, and a status that holds focus is never emptied or hidden.
 */
interface FocusClaim {repo:string;settled:boolean;since?:EnforcementReading}
interface FocusedControl {element:Element;slot:string;inView:boolean}
const SLOT_ATTRIBUTE="data-enforcement-slot";
function inViewport(element:Element):boolean {
  const box=element.getBoundingClientRect?.();
  return !!box&&box.bottom>0&&box.top<window.innerHeight;
}

function DispatcherEnforcement({query}:{query:RouteQuery}){
  const {state,api}=useTaskContext();
  const repos=state.snapshot?.repos??[];
  const [repo,setRepo]=useState(query.repo??repos[0]?.key??"");
  const selected=repos.length?repo:"";
  const reading=useResource<EnforcementReading>("dispatch.enforcement",{repo:selected},undefined,!!selected);
  const currentReading=selected?scopedEnforcementReading(reading.data,selected,repos):undefined;
  const [probing,setProbing]=useState<{runner:string;repo:string}|null>(null),[consenting,setConsenting]=useState(false),[feedback,setFeedback]=useState<Record<string,EnforcementFeedback>>({});
  const latest=useRef(reading.data);latest.current=reading.data;
  const probeInFlight=useRef(false),consentInFlight=useRef(false),statuses=useRef(new Map<string,HTMLParagraphElement>());
  const claims=useRef(new Map<string,FocusClaim>()),focusedControl=useRef<FocusedControl|null>(null);
  useEffect(()=>{if(!repo&&repos.length)setRepo(repos[0]!.key);},[repo,repos.length]);
  const activeElement=typeof document==="undefined"?null:document.activeElement;
  const activeSlot=activeElement?.getAttribute?.(SLOT_ATTRIBUTE);
  focusedControl.current=activeElement&&activeSlot?{element:activeElement,slot:activeSlot,inView:inViewport(activeElement)}:null;
  const beginClaim=(slot:string,at:string):FocusClaim=>{
    const claim:FocusClaim={repo:at,settled:false};claims.current.set(slot,claim);return claim;
  };
  const endClaim=(slot:string,claim:FocusClaim,succeeded:boolean)=>{
    if(claims.current.get(slot)!==claim)return;
    if(!succeeded){claims.current.delete(slot);return;}
    claim.settled=true;claim.since=latest.current;
  };
  useLayoutEffect(()=>{
    const was=focusedControl.current;
    if(!was||was.element.isConnected)return;
    focusedControl.current=null;
    if(claims.current.get(was.slot)?.repo!==selected)return;
    claims.current.delete(was.slot);
    const target=statuses.current.get(was.slot);
    if(!target)return;
    target.focus({preventScroll:true});
    // Rows change height with the answer. Keep the focus visible, but never pull back a reader who scrolled away.
    if(was.inView)target.scrollIntoView?.({block:"nearest"});
  });
  useEffect(()=>{
    for(const [slot,claim] of claims.current)if(claim.settled&&(reading.data!==claim.since||reading.error))claims.current.delete(slot);
  },[reading.data,reading.error]);
  // A later reading outranks "verified": drop the message once it says otherwise.
  useEffect(()=>{
    if(!currentReading)return;
    setFeedback(all=>{
      const stale=currentReading.runners.map(row=>({slot:slotOf(row.runner,"probe"),certified:row.state==="certified"}))
        .filter(({slot,certified})=>!certified&&all[slot]?.verified&&all[slot].repo===selected&&all[slot].since!==currentReading).map(({slot})=>slot);
      return stale.length?Object.fromEntries(Object.entries(all).filter(([slot])=>!stale.includes(slot))):all;
    });
  },[currentReading]);
  const probe=async(runner:string)=>{
    if(probeInFlight.current||!selected)return;
    probeInFlight.current=true;
    const at=selected,slot=slotOf(runner,"probe"),claim=beginClaim(slot,at),name=executorLabel(runner);
    const say=(next:Omit<EnforcementFeedback,"repo">)=>setFeedback(all=>({...all,[slot]:{repo:at,...next}}));
    const checking={text:`${name}: checking native child blocking…`,running:true};
    setProbing({runner,repo:at});setFeedback(all=>({...stillRunning(all),[slot]:{repo:at,...checking}}));
    try{
      const started=await api.call<{job:{id:string}}>("dispatch.enforcement.probe",{repo:at,runner});
      const deadline=Date.now()+300000;
      for(;;){
        const job=await api.call<{state:string;error?:{message:string}}>("job.get",{id:started.job.id});
        if(job.state!=="running"){
          const verified=job.state==="passed";
          // A failed check says the service's own reason, and Connect when the account's hooks are what is missing.
          const failure=verified?null:verifyFailureWords(job.error?.message,runner);
          say({text:verified?`${name}: native child blocking verified.`:failure!.text,verified,since:latest.current,connect:failure?.action==="connect",...(failure?.detail?{detail:failure.detail}:{})});
          endClaim(slot,claim,verified);reading.reload();break;
        }
        if(Date.now()>deadline)throw new Error("Control verification is still running. Refresh the status to see its result.");
        await new Promise(resolve=>setTimeout(resolve,1500));
      }
    }
    catch(error){endClaim(slot,claim,false);const failure=verifyFailureWords(error instanceof Error?error.message:String(error),runner);say({text:"",error:new Error(failure.text),connect:failure.action==="connect"});}
    finally{probeInFlight.current=false;setProbing(null);}
  };
  const consent=async(account:string,granted:boolean,runner:string)=>{
    if(consentInFlight.current||!selected)return;
    consentInFlight.current=true;
    const at=selected,slot=slotOf(runner,"consent"),claim=beginClaim(slot,at);
    const say=(next:Omit<EnforcementFeedback,"repo">)=>setFeedback(all=>({...all,[slot]:{repo:at,...next}}));
    setConsenting(true);setFeedback(all=>({...stillRunning(all),[slot]:{repo:at,text:`${granted?"Granting":"Declining"} consent for ${account}…`,running:true}}));
    try{
      await api.call("dispatch.enforcement.consent",{account,granted});
      say({text:granted?`Consent granted for ${account}. The next schedule check will consider probes.`:`Consent declined for ${account}. No automatic probes will run.`});
      endClaim(slot,claim,true);reading.reload();
    }catch(error){
      endClaim(slot,claim,false);say({text:"",error:error instanceof Error?error:new Error(String(error))});
    }finally{consentInFlight.current=false;setConsenting(false);}
  };
  const refresh=()=>{setFeedback(stillRunning);reading.reload();};
  /** Why a control with no message of its own is unavailable. */
  const waiting=(runner:string,control:EnforcementControl):string|undefined=>{
    const row=currentReading?.runners.find(item=>item.runner===runner);
    if(!row?.probeSupported)return undefined;
    if(control==="consent")return consenting&&row.probeMode!=="off"?"A consent answer is being saved.":undefined;
    if(!probing||row.state==="certified")return undefined;
    const where=repos.find(item=>item.key===probing.repo)?.label??"another repository";
    return `A check of ${executorLabel(probing.runner)} in ${where} is running. Verify control is available when it finishes.`;
  };
  /** What a status that holds focus says once it has no message: the row as it reads now. */
  const standIn=(runner:string,control:EnforcementControl,failed:boolean):string=>{
    const name=executorLabel(runner),row=currentReading?.runners.find(item=>item.runner===runner);
    if(failed)return `${name}: the last request did not complete.`;
    if(!row)return `${name}: status is not available.`;
    return control==="probe"?`${name}: ${enforcementStateCopy[row.state].toLowerCase()}.`
      :`${name}: consent ${row.consent==="unasked"?"not answered":row.consent}.`;
  };
  const status=(runner:string,control:EnforcementControl)=>{
    const slot=slotOf(runner,control),item=feedback[slot]?.repo===selected?feedback[slot]:undefined;
    const node=statuses.current.get(slot),held=!!node&&node===activeElement;
    const text=(item?item.text:waiting(runner,control))||(held?standIn(runner,control,!!item?.error):undefined);
    return <><ActionStatus ref={(node:HTMLParagraphElement|null)=>{if(node)statuses.current.set(slot,node);}}>{text}</ActionStatus><ErrorMessage error={item?.error}/>
      {item?.connect&&<ButtonLink size="sm" variant="primary" href={CONNECT_HREF}>Connect</ButtonLink>}
      {item?.detail&&<Disclosure summary="Details"><code>{item.detail}</code></Disclosure>}</>;
  };
  return <Section id="native-control" title="Native subagent control" detail="Pacer checks native child blocking before admitting strict managed work.">
    <div className="pc-card pc-stack pc-stack--normal">
      <p>New managed work requires verified native subagent control. Executors can ask Pacer to delegate child work; Pacer selects and records it. This check covers supported native subagent tools when work starts, not arbitrary AI commands run through a shell.</p>
      {repos.length?<SettingRow variant="board" label="Repository"><ChoicePicker value={repo} searchable options={repos.map(item=>({value:item.key,label:item.label}))} onValueChange={setRepo}/></SettingRow>:<p>No repository is registered yet, so there is nothing to inspect.</p>}
      {selected&&<div><Button size="sm" onClick={refresh}>Refresh status</Button></div>}
      <DispatcherReadError error={reading.error&&currentReading?reading.error:undefined} reload={reading.reload} subject="native subagent control"/>
      {currentReading&&<DispatcherEnforcementRows reading={currentReading} canProbe={state.features.ops.has("dispatch.enforcement.probe")} probing={probing?.runner??null} probingElsewhere={!!probing&&probing.repo!==selected} consenting={consenting} status={status} onProbe={runner=>void probe(runner)} canConsent={state.features.ops.has("dispatch.enforcement.consent")} onConsent={(account,granted,runner)=>void consent(account,granted,runner)}/>}
      {selected&&!currentReading&&<p role={reading.error?"alert":undefined}>{reading.error?"Native control status could not be loaded.":"Loading native control status…"}</p>}
      <p className="u3-muted">Verification starts the selected agent in a disposable repository and may use account quota.</p>
    </div>
  </Section>;
}

/** A strategy draft the preview explains with: the unsaved ladder, or a saved profile (`{from}` alone). */
export type PreviewDraft = { from?: string; set?: Record<string, unknown> };
interface PreviewLists { rules?: Rule[]; policies?: ProjectStrategyView[] }
function RoutingSteps({ taskKind, decision, repo, rules, policies }: PreviewLists & { taskKind?: string | null; decision: string; repo: string }) {
  const policy = policies?.find(p => p.repo.key === repo);
  const kind = rules?.find(rule => taskKind && rule.kinds?.includes(taskKind));
  const fallback = rules?.find(rule => !rule.kinds);
  const names = (ids: string[]) => ids.map(id => executorLabel(id)).join(" → ");
  const projectList = policy?.executors?.map(ref => policy.available.find(row => row.reference === ref)?.id ?? ref);
  const known = policies !== undefined;
  const steps = [
    { title: "Repository list", applied: known ? !!projectList : null, detail: projectList ? names(projectList) : known ? "No repository list" : "Repository list unavailable" },
    { title: "Task-kind list", applied: projectList ? false : known && rules ? !!kind : null, detail: projectList ? "Repository list takes precedence" : kind ? `${taskKind} · ${names(kind.executors)}` : !rules ? "List unavailable" : "No matching task-kind list" },
    { title: "Default list", applied: projectList || kind ? false : known && rules ? !!fallback : null, detail: projectList || kind ? "A more specific list applies" : fallback ? names(fallback.executors) : "List unavailable" },
    { title: "How Pacer picks", applied: true, detail: decision },
  ];
  return <ol className="pc-route-steps" aria-label="Routing steps">{steps.map((step, i) => <li key={step.title} className={step.applied ? undefined : "u3-muted"}>
    <strong><span aria-hidden="true">{step.applied ? "✓" : "–"} </span>{i + 1} · {step.title}</strong><span>{step.applied === null ? "Unconfirmed" : step.applied ? "Applied" : "Skipped"} · {step.detail}</span>
  </li>)}</ol>;
}

export function DispatcherPreviewForm({query,draft,draftNote,title="Try a task",focusOnMount=false,rules,policies}:PreviewLists & {query:RouteQuery;draft?:PreviewDraft;draftNote?:string;title?:string;focusOnMount?:boolean}) {
  const taskInput=useRef<HTMLTextAreaElement>(null);
  useEffect(()=>{if(focusOnMount)taskInput.current?.focus();},[]);
  const {state,api}=useTaskContext();
  const repos=state.snapshot?.repos??[];
  const [repo,setRepo]=useState(query.repo??""),[goal,setGoal]=useState(""),[kind,setKind]=useState("");
  const [busy,setBusy]=useState(false),[error,setError]=useState<unknown>(),[result,setResult]=useState<DispatchPreview>(),[explained,setExplained]=useState<RouteExplanation>();
  const explain=state.features.ops.has("dispatch.explain");
  const request=useRef(0),inFlight=useRef(false);
  const [announcement,setAnnouncement]=useState("");
  const [goalError,setGoalError]=useState("");
  useEffect(()=>{if(!repo&&repos.length)setRepo(repos[0]!.key);},[repo,repos.length]);
  useLayoutEffect(()=>{
    request.current++;inFlight.current=false;setBusy(false);setResult(undefined);setExplained(undefined);setError(undefined);setAnnouncement("");
    return ()=>{request.current++;};
  },[JSON.stringify([draft, rules, policies]),repo,goal,kind,explain]);
  const submit=async(event:Event)=>{
    event.preventDefault();if(inFlight.current)return;
    if(!goal.trim()){setGoalError("Describe the task to preview where it would go.");return;}
    setGoalError("");if(!repo)return;
    const id=++request.current;inFlight.current=true;setBusy(true);setError(undefined);setResult(undefined);setExplained(undefined);setAnnouncement("Previewing…");
    const params={repo,goal:goal.trim(),...(kind.trim()?{kind:kind.trim()}:{}),requirements:{}};
    try{
      if(explain){
        const next=await api.call<RouteExplanation>("dispatch.explain",{via:"dispatch",...params,...(draft?.from?{strategyDraft:draft}:{})});
        if(id===request.current){setExplained(next);setAnnouncement(explainHeadline(next,{executor:executorLabel,step:stepTitle,now:Date.now()/1000,outcome:next.outcome}));}
      }else{
        const next=await api.call<DispatchPreview>("dispatch.preview",params);
        if(id===request.current){setResult(next);setAnnouncement(previewHeadline(next));}
      }
    }catch(failure){if(id===request.current){setError(failure);setAnnouncement("Preview could not be loaded.");}}
    finally{if(id===request.current){inFlight.current=false;setBusy(false);}}
  };
  return <Section id="dispatch-preview" title={title} detail={explain?"See where a task would go, using recent readings. This does not start work or reserve capacity.":"See where a task would go, using saved settings and recent readings. This does not start work or reserve capacity."}>
    {explain && draft?.from && <p className="u3-muted">{draftNote ?? "This preview uses your unsaved capacity steps and the saved routing lists."}</p>}
    <span className="sr-only" role="status">{announcement}</span>
    <form className="dispatcher-preview-form pc-dispatcher-preview" onSubmit={event=>void submit(event)}>
      <div className="dispatcher-preview-row">
        {repos.length?<ChoicePicker aria-label="Repository" className="pc-choice-picker--mono" value={repo} searchable options={repos.map(item=>({value:item.key,label:item.label}))} onValueChange={setRepo}/>:<p>Choose a repository from the repository picker before previewing.</p>}
        <ChoicePicker aria-label="Task kind" value={kind} options={[{value:"",label:"Detect from goal"}, ...taskKinds.map(value=>({value,label:value}))]} onValueChange={setKind}/>
        <TextArea rows={3} ref={taskInput} aria-label="Task" aria-invalid={!!goalError} aria-describedby={goalError ? "dispatch-preview-goal-error" : undefined} value={goal} maxLength={8000} placeholder="What work should Pacer assign?" onInput={event=>{setGoal(event.currentTarget.value);setGoalError("");}}/>
        <div className="dispatcher-preview-submit"><Button type="submit" variant="secondary" busy={busy} disabled={!repo}>Show where it goes</Button></div>
      </div>
      {goalError&&<p id="dispatch-preview-goal-error" className="pc-field__error" role="alert">{goalError}</p>}
    </form>
    <ErrorMessage error={error}/>
    {result && <>{rules && <RoutingSteps rules={rules} policies={policies} repo={repo} taskKind={result.request?.task.kind ?? kind}
      decision={result.proposal?.state === "ranked" ? stepTitle(result.proposal.step) : previewHeadline(result)} />}<DispatcherPreviewResult preview={result}/></>}
    {explained&&<>{rules && <RoutingSteps taskKind={explained.kind.value} repo={repo} rules={rules} policies={policies}
      decision={explained.step ? stepTitle(explained.step.id) : explainHeadline(explained, {executor: executorLabel, step: stepTitle, now: explained.at, outcome: explained.outcome})} />}<RouteExplanationResult result={explained} draftNote={draftNote}/></>}
  </Section>;
}
