import type { ComponentChildren } from "preact";
import { Button, IconButton } from "../../ds/Button";
import { ChoicePicker } from "../../ds/ChoicePicker";
import { TextInput } from "../../ds/Controls";
import { ComposerMenu } from "./ComposerMenu";
import { ProposalPrompt } from "./ProposalPrompt";
import { QueueCards } from "./QueueCard";
import { RunsOnButton } from "./RunsOnButton";
import type { Assistant } from "./engine";

/**
 * Where the user types, on both faces: the queued follow-ups, then the composer or the proposal that holds its place.
 * `chats` and `leave` are the sheet's chat button and "Full view"; they stay in reach while a proposal is asked.
 */
export function Composer({ assistant, chats, leave }: { assistant: Assistant; chats?: ComponentChildren; leave?: ComponentChildren }) {
  const { api, available, connected, pending, proposal, hasCard, waiting, text, drafting, choices, chatLoad } = assistant;
  if (assistant.setup || !api) return null;
  const offline = "Reconnecting… Send when pacer reconnects.";
  return <>
    <QueueCards items={assistant.waitingItems} hold={assistant.queueHold} sending={assistant.claiming} sendBlocked={assistant.sendBlocked} onSendNow={assistant.sendNow} onRemove={assistant.unqueue} />
    {assistant.queueNote && assistant.waitingItems.length > 0 && <p className="pc-assistant-queue__note" role="status">{assistant.queueNote}</p>}
    {proposal && <ProposalPrompt key={proposal.card.id} card={proposal.card} position={proposal.position} total={proposal.total}
        edits={assistant.edits[proposal.card.id] ?? {}} onEdit={(name, value) => assistant.editCard(proposal.card.id, name, value)}
        call={(op, params) => api.call(op, params)}
        record={async (state, result) => { await api.call("assistant.card.record", { turnId: proposal.turn.id, cardId: proposal.card.id, state, ...(result ? { result } : {}) }); }}
        onRefresh={async () => {
          await api.call("assistant.card.refresh", { turnId: proposal.turn.id, cardId: proposal.card.id });
          await assistant.reload(proposal.turn.conversationId);
        }}
        onNewTask={assistant.onNewTask}
        settle={(state, result) => assistant.settle(proposal.turn.id, proposal.card, state, result)}
        onReply={() => assistant.setAside(proposal.card.id)} />}
    {!proposal && waiting > 0 && <Button size="sm" variant="quiet" className="pc-assistant-waiting" onClick={assistant.showWaiting}>{waiting} {waiting === 1 ? "proposal" : "proposals"} waiting</Button>}
    {/* One element in both states, so a chat menu that is open stays open, and keeps focus, when a proposal comes or goes. */}
    {(!proposal || chats || leave) && <form className={proposal ? "pc-assistant-tools" : "pc-aurora-composer pc-assistant-composer"} onSubmit={event => { event.preventDefault(); if (proposal) return; if (pending) assistant.queueUp(text); else void assistant.send(text, { draft: text }); }}>
        {!proposal && !connected && <span id="assistant-offline-reason" className="muted">{offline}</span>}
        {!proposal && <TextInput id="assistant-draft" disabled={!available && !text && !drafting} aria-describedby={!available ? "assistant-unavailable-reason" : undefined} data-autofocus value={text} aria-label="Ask pacer" placeholder="Ask about your tasks, dispatch or budget" onInput={event => assistant.write(event.currentTarget.value)} />}
        <div className="pc-assistant-composer__row">
          {!proposal && <ComposerMenu sheetOpen={assistant.open || assistant.onPage} canStartNew={assistant.turns.length > 0 || !!assistant.conversationId} busy={!!pending} onNew={assistant.startConversation} onContext={() => assistant.scopeButton.current?.click()} />}
          {chats}
          {!proposal && <ChoicePicker ref={assistant.scopeButton} className="pc-aurora-scope" aria-label="Change context" value={choices.some(c => c.value === assistant.scopeValue) ? assistant.scopeValue : "dispatch"} options={choices.map(c => ({ value: c.value, label: c.label }))} onValueChange={assistant.setScopeValue} />}
          {!proposal && <RunsOnButton assistant={assistant} />}
          <span className="grow" />
          {leave}
          {!proposal && pending && <IconButton icon="end-session" size="sm" className="pc-aurora-send" variant="secondary" aria-label="Stop answer" onClick={assistant.stop} />}
          {!proposal && <IconButton type="submit" icon="send" size="sm" className="pc-aurora-send" variant={pending || hasCard ? "secondary" : "primary"} aria-label={pending ? "Queue follow-up" : "Send"} aria-describedby={!available ? "assistant-unavailable-reason" : assistant.moved ? "assistant-moved-reason" : !connected ? "assistant-offline-reason" : undefined} disabled={!connected || !available || assistant.moved || !!chatLoad || !text.trim()} title={!connected ? offline : undefined} />}
        </div>
      </form>}
  </>;
}
