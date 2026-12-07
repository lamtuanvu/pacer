import { useMemo } from "preact/hooks";
import { askModeCheckCopy, isAskModeCheckReason } from "../../../../src/view-model/copy";
import { Alert } from "../../ds/Alert";
import { Button } from "../../ds/Button";
import { Disclosure } from "../../ds/Controls";
import { AssistantSetup } from "./AssistantSetup";
import { Transcript } from "./Transcript";
import type { Assistant } from "./engine";

const SUGGESTIONS = ["What needs me today?", "Summarise today’s dispatch", "How much of my week is left?"];

/** Questions to start from, while nothing is being answered or waiting for the user. */
export function suggestions({ pending, proposal, available, chatLoad, send }: Assistant) {
  return !pending && !proposal && available && !chatLoad ? SUGGESTIONS.map(s => <Button key={s} size="sm" className="pc-aurora-chip" onClick={() => void send(s)}>{s}</Button>) : undefined;
}

/** The log's content on both faces: the chat on screen, or what stands in its way. */
export function ChatMessages({ assistant }: { assistant: Assistant }) {
  const { api, status, available, chatLoad, notice, forkError, rows, turns, liveTurnId, pending, onTryAgain } = assistant;
  // The service pushes live updates that re-render the whole app; rebuild (and re-parse) the conversation only when it changes.
  const conversation = useMemo(() => <Transcript rows={rows} turns={turns} liveTurnId={liveTurnId} status={pending?.status ?? "Thinking…"} onTryAgain={onTryAgain} />, [rows, turns, liveTurnId, pending?.status, onTryAgain]);
  if (assistant.setup) return <AssistantSetup api={api!} refresh={assistant.refresh} />;
  return <>
    {chatLoad && !chatLoad.error && <p className="pc-assistant-state" role="status">Loading this chat…</p>}
    {chatLoad?.error && <Alert tone="error" title="Could not open this chat"><p>{chatLoad.error}</p><Button size="sm" onClick={() => void assistant.openChat(chatLoad.id)}>Try again</Button></Alert>}
    {conversation}
    {notice && <Alert tone="error" title="The assistant could not answer">{notice}</Alert>}
    {forkError && <Alert tone="error" title="Could not copy this chat">{forkError}</Alert>}
    {!available && <div id="assistant-unavailable-reason" data-assistant-refusal tabIndex={-1}><Alert tone="warning" title={status ? "The assistant is unavailable" : "Connecting to the assistant"}>{status
      ? isAskModeCheckReason(status.reason)
        ? <><p>{askModeCheckCopy(status.reason, status.cli)}{status.hint ? ` ${status.hint}` : ""}</p>{status.reason && <Disclosure summary="Technical details"><code className="pc-code-wrap">{status.reason}</code></Disclosure>}</>
        : `${status.reason ?? "The assistant could not be reached."}${status.hint ? ` ${status.hint}` : ""}`
      : "Waiting for the service. Try reopening the sheet if this continues."}</Alert></div>}
  </>;
}
