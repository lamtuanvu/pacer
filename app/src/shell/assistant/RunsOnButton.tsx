import { createPortal } from "preact/compat";
import { useState } from "preact/hooks";
import { AgentMark } from "../../ds/AgentMark";
import { Button } from "../../ds/Button";
import { useFrame } from "../slots";
import { answeredBy, useCandidates } from "./chats";
import { contextView } from "./model";
import type { Assistant } from "./engine";
import { RunsOnDialog } from "./RunsOn";

/** The composer's agent pill: who answers here, and the way to "Where this chat runs". */
export function RunsOnButton({ assistant }: { assistant: Assistant }) {
  const [open, setOpen] = useState(false), { status } = assistant;
  // The full view has the meter in its right panel, while that is open.
  const inPanel = !!useFrame()?.right && assistant.onPage, context = inPanel ? null : contextView(assistant.contextFigure)?.short;
  const account = assistant.place?.account ?? status?.account;
  // The status describes the agent of a chat that runs where the assistant does, unless that agent is gone (no CLI is named); any other is read.
  const backend = assistant.place ? assistant.place.backend : status?.backend, here = !!status && (!!status.cli || status.backend !== "executor") && account === status.account && (backend ?? status.backend) === status.backend;
  const candidates = useCandidates(assistant.api, !!account && !!status && !here, status?.account);
  if (!account) return null;
  const { agent, name } = answeredBy(account, here ? [{ account, backend: status.backend ?? (status.cli ? "executor" : "pacer"), cli: status.cli, models: [] }] : candidates ?? [], status ?? undefined, assistant.executors, backend);
  return <>
    <Button size="sm" className="pc-assistant-pill pc-assistant-pill--agent" aria-haspopup="dialog" aria-label={`Where this chat runs: ${name}${context ? `, ${context}` : ""}`} title="Where this chat runs" onClick={() => setOpen(true)}><AgentMark agent={agent} size={16} labelled={false} /><span>{name}</span>{context && <span className="pc-assistant-pill__context"> · {context}</span>}</Button>
    {/* Outside the composer's form, so nothing pressed in it asks a question. */}
    {open && createPortal(<RunsOnDialog assistant={assistant} close={() => setOpen(false)} />, document.body)}
  </>;
}
