import { createPortal } from "preact/compat";
import { useState } from "preact/hooks";
import { agentKey, markAgent } from "../../../../src/view-model/agents";
import { assistantCliName } from "../../../../src/view-model/copy";
import { AgentMark } from "../../ds/AgentMark";
import { Button } from "../../ds/Button";
import { useFrame } from "../slots";
import { contextView } from "./model";
import type { Assistant } from "./engine";
import { RunsOnDialog } from "./RunsOn";

/** The composer's agent pill: who answers here, and the way to "Where this chat runs". */
export function RunsOnButton({ assistant }: { assistant: Assistant }) {
  const [open, setOpen] = useState(false), { status } = assistant;
  // The full view has the meter in its right panel, while that is open.
  const inPanel = !!useFrame()?.right && assistant.onPage, context = inPanel ? null : contextView(assistant.contextFigure)?.short;
  const account = assistant.place?.account ?? status?.account;
  if (!account) return null;
  // The chat's own agent is named by its CLI only while it is the one the status describes.
  const cli = account === status?.account && (assistant.place?.backend ?? status.backend) === status.backend ? status.cli : undefined, name = cli ? assistantCliName(cli) : account;
  return <>
    <Button size="sm" className="pc-assistant-pill pc-assistant-pill--agent" aria-haspopup="dialog" aria-label={`Where this chat runs: ${name}${context ? `, ${context}` : ""}`} title="Where this chat runs" onClick={() => setOpen(true)}><AgentMark agent={agentKey(cli ?? markAgent(assistant.executors?.find(e => e.account === account)?.id ?? account)) ?? account} size={16} labelled={false} /><span>{name}</span>{context && <span className="pc-assistant-pill__context"> · {context}</span>}</Button>
    {/* Outside the composer's form, so nothing pressed in it asks a question. */}
    {open && createPortal(<RunsOnDialog assistant={assistant} close={() => setOpen(false)} />, document.body)}
  </>;
}
