import { useMemo } from "preact/hooks";
import { askModeCheckCopy, assistantCliName, isAskModeCheckReason } from "../../../../src/view-model/copy";
import { Alert } from "../../ds/Alert";
import { Button } from "../../ds/Button";
import { Disclosure } from "../../ds/Controls";
import { RunsOn } from "./RunsOn";
import { Transcript } from "./Transcript";
import type { Assistant } from "./engine";

const SUGGESTIONS = ["What needs me today?", "Summarise today’s dispatch", "How much of my week is left?"];

/** Questions to start from, while nothing is being answered or waiting for the user. */
export function suggestions({ pending, proposal, available, moved, chatLoad, summarising, send }: Assistant) {
  return !pending && !proposal && available && !moved && !chatLoad && !summarising ? SUGGESTIONS.map(s => <Button key={s} size="sm" className="pc-aurora-chip" onClick={() => void send(s)}>{s}</Button>) : undefined;
}

/** The log's content on both faces: the chat on screen, or what stands in its way. */
export function ChatMessages({ assistant }: { assistant: Assistant }) {
  const { api, status, available, chatLoad, notice, forkError, rows, turns, liveTurnId, pending, onTryAgain } = assistant;
  // The service pushes live updates that re-render the whole app; rebuild (and re-parse) the conversation only when it changes.
  const still = assistant.preferences.stillAurora;
  const conversation = useMemo(() => <Transcript rows={rows} turns={turns} liveTurnId={liveTurnId} status={pending?.status ?? "Thinking…"} still={still} onTryAgain={onTryAgain} />, [rows, turns, liveTurnId, pending?.status, still, onTryAgain]);
  if (assistant.setup) return <RunsOn setup api={api!} onStart={assistant.refresh} />;
  return <>
    {chatLoad && !chatLoad.error && <p className="pc-assistant-state" role="status">Loading this chat…</p>}
    {chatLoad?.error && <Alert tone="error" title="Could not open this chat"><p>{chatLoad.error}</p><Button size="sm" onClick={() => void assistant.openChat(chatLoad.id)}>Try again</Button></Alert>}
    {conversation}
    {assistant.seed && !assistant.conversationId && !pending && <p className="pc-assistant-state" role="status">{assistant.seed.from ? `Your first question takes the summary of “${assistant.seed.title}” along${assistant.seed.has ? "" : ", if it has one"}.` : assistant.seed.has === false ? `“${assistant.seed.title}” has no summary, so this chat starts empty.` : `This chat starts empty, without a summary of “${assistant.seed.title}”.`}</p>}
    {assistant.moved && <div id="assistant-moved-reason"><Alert tone="warning" title="This chat runs on another agent"><p>It started on {assistant.place?.account ?? "another account"}{assistant.place?.backend && assistant.place.account === status?.account ? assistant.place.backend === "pacer" ? " through pacer’s agent" : " through its agent CLI" : ""}, and the assistant now answers on {status?.cli ? `${assistantCliName(status.cli)} (${status.account})` : status?.account}. Ask there in a new chat.</p><Button size="sm" onClick={() => void assistant.startHere("summary")}>New chat here</Button></Alert></div>}
    {notice && <Alert tone="error" title="The assistant could not answer">{notice}</Alert>}
    {forkError && <Alert tone="error" title="Could not copy this chat">{forkError}</Alert>}
    {!available && <div id="assistant-unavailable-reason" data-assistant-refusal tabIndex={-1}><Alert tone="warning" title={status ? "The assistant is unavailable" : "Connecting to the assistant"}>{status
      ? isAskModeCheckReason(status.reason)
        ? <><p>{askModeCheckCopy(status.reason, status.cli)}{status.hint ? ` ${status.hint}` : ""}</p>{status.reason && <Disclosure summary="Technical details"><code className="pc-code-wrap">{status.reason}</code></Disclosure>}</>
        : `${status.reason ?? "The assistant could not be reached."}${status.hint ? ` ${status.hint}` : ""}`
      : "Waiting for the service. Try reopening the sheet if this continues."}</Alert></div>}
  </>;
}
