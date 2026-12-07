import { useEffect, useRef, useState } from "preact/hooks";
import type { AssistantSettings as Settings } from "../../../../src/assistant/types";
import { ASSISTANT_READS_SUMMARY_ONLY } from "../../../../src/view-model/copy";
import { Alert } from "../../ds/Alert";
import { Button } from "../../ds/Button";
import { ChoicePicker } from "../../ds/ChoicePicker";
import { Field, TextInput } from "../../ds/Controls";
import { useDialogs } from "../../ds/useDialogs";
import { Skeleton } from "../../ds/Patterns";
import { assistantEntry } from "../../shell/assistant-entry";
import { changeSettings, type PlaceCandidate } from "../../shell/assistant/places";
import { RunsOn } from "../../shell/assistant/RunsOn";
import { ErrorMessage, useTaskContext } from "../task-shared";
import { Section, useResource } from "./shared";

interface Candidates { accounts: PlaceCandidate[]; reads: string[] }
interface Status { today: { turns: number; input: number; output: number } }

const OFF = "The assistant is off.";

/** Settings › Assistant: where it runs, what it can read, limits, history. Off until a place is chosen. */
export function AssistantSettingsSection() {
  const { api } = useTaskContext(), dialogs = useDialogs();
  const settings = useResource<Settings>("assistant.settings.get"), candidates = useResource<Candidates>("assistant.candidates"), status = useResource<Status>("assistant.status");
  // What is being typed, until it is saved; a change of the settings meanwhile leaves it alone.
  const [turns, setTurns] = useState<string | null>(null), [days, setDays] = useState<string | null>(null);
  const [busy, setBusy] = useState(false), [error, setError] = useState<unknown>(), [saved, setSaved] = useState<string | null>(null);
  // Turning it off takes the button away: focus goes to what it did.
  const outcome = useRef<HTMLParagraphElement>(null);
  useEffect(() => { if (saved === OFF) outcome.current?.focus(); }, [saved]);
  if (!settings.data || !candidates.data) return <Section id="assistant" title="Assistant"><Skeleton layout="settings" label="Loading assistant settings…" />{settings.error ? <ErrorMessage error={settings.error} /> : null}</Section>;
  const { account, runner } = settings.data, backend = settings.data.backend ?? "pacer";
  const chosen = candidates.data.accounts.find(a => a.account === account && (a.backend ?? "pacer") === backend);
  const reload = () => { settings.reload(); status.reload(); candidates.reload(); };
  const act = async (work: () => Promise<unknown>, message: string) => {
    setBusy(true); setError(undefined); setSaved(null);
    try { await work(); setSaved(message); } catch (e) { setError(e); } finally { reload(); setBusy(false); }
  };
  const { rev, limits: { turnsPerDay }, retention } = settings.data;
  const change = async (patch: Parameters<typeof changeSettings>[2]) => settings.setData(await changeSettings(api, rev, patch) as Settings);
  const save = (patch: Parameters<typeof changeSettings>[2], message = "Saved.") => act(() => change(patch), message);
  const saveLimits = async () => {
    const changed = { turns: turns !== null && Number(turns) !== turnsPerDay, days: days !== null && Number(days) !== retention.days };
    if (!changed.turns && !changed.days) { setSaved("Nothing to save."); return; }
    await act(async () => {
      await change({ ...(changed.turns ? { limits: { turnsPerDay: Number(turns) } } : {}), ...(changed.days ? { retention: { days: Number(days) } } : {}) });
      setTurns(null); setDays(null);
    }, "Saved.");
  };
  // A model that is not on the agent's own list, if it has one, is chosen by the runner set up with it; one already chosen can be taken back.
  const listed = (model: string) => chosen?.capabilities?.models !== "none" && chosen?.models.some(m => model === m.id || model.endsWith(`/${m.id}`));
  const runners = (chosen?.runners ?? []).filter(r => r.id === runner || r.model && !listed(r.model));
  if (runner && !runners.some(r => r.id === runner)) runners.push({ id: runner });
  // Pacer's agent always has live tools; an agent CLI only when its check proved a pacer tool call.
  const liveTools = backend === "pacer" || chosen?.liveTools === true;
  return <Section id="assistant" title="Assistant">
    <div className="pc-card pc-stack pc-stack--normal">
      <p>The assistant answers on one account and never moves to another by itself; its use is counted apart from your tasks. {account ? "Choosing another place here starts a new, empty chat there; the chats you have stay where they started. To take a summary of one along, choose the place from that chat instead." : "It is off until you choose a place."}</p>
      <RunsOn key={account ?? "off"} api={api} rev={rev} inUse="In use" onChanged={reload} onStart={() => { reload(); assistantEntry.ask({ newConversation: true }); }}>
        {runners.length > 0 && <Field label="Agent setup" help="Whose model and settings it uses."><ChoicePicker value={runner ?? ""} disabled={busy} onValueChange={value => void save({ runner: value || null })} options={[{ value: "", label: "The account’s default" }, ...runners.map(r => ({ value: r.id, agent: r.id, label: r.model ? `${r.id} · ${r.model}` : r.id }))]} /></Field>}
      </RunsOn>
      {chosen?.isPlanner && <Alert tone="warning" title="This is your planner’s account">The assistant follows the planner’s pacing: it answers in relaxed and normal mode and pauses in strict and emergency mode.</Alert>}
      {account && <div><Button disabled={busy} onClick={() => void save({ account: null, runner: null, backend: "pacer" }, OFF)}>Turn off the assistant</Button></div>}
    </div>
    <div className="pc-card pc-stack pc-stack--normal">
      <Field label="Questions per day" help="Turns beyond this wait until midnight."><TextInput type="number" min="1" max="1000" value={turns ?? String(turnsPerDay)} onInput={event => setTurns(event.currentTarget.value)} /></Field>
      <Field label="Keep history for (days)" help="Older conversations are deleted. At most 200 conversations are kept."><TextInput type="number" min="1" max="365" value={days ?? String(retention.days)} onInput={event => setDays(event.currentTarget.value)} /></Field>
      <div><Button variant="primary" busy={busy} onClick={() => void saveLimits()}>Save</Button></div>
      {saved && <p ref={outcome} tabIndex={-1} role="status">{saved}</p>}
      <ErrorMessage error={error} />
    </div>
    <div className="pc-card pc-stack pc-stack--compact">
      <p><strong>What the assistant can read</strong></p>
      {liveTools
        ? <>
          <ul>{candidates.data.reads.map(line => <li key={line}>{line}</li>)}</ul>
          {backend === "executor" && <p>The agent CLI reaches these only through pacer's tools.</p>}
        </>
        : <p>{ASSISTANT_READS_SUMMARY_ONLY}</p>}
      <p>It cannot see task goals, output, diffs, files, keys or terminal screens. Secrets and your home folder path are removed before anything is sent. What it reads, and your questions, go to the account’s model{account ? ` (${account})` : ""}.</p>
      <p>It can only suggest actions. Nothing runs until you press the button on its card.</p>
    </div>
    <div className="pc-card pc-stack pc-stack--compact">
      <p><strong>History</strong></p>
      <p>{status.data ? `${status.data.today.turns} question${status.data.today.turns === 1 ? "" : "s"} today.` : "Loading…"} Conversations are stored on this machine in pacer’s home.</p>
      <div><Button disabled={busy} onClick={() => void (async () => { if (await dialogs.confirm("Delete every assistant conversation? Usage figures stay, without the text.", "Clear history", "Clear history")) await act(() => api.call("assistant.delete", {}), "History cleared."); })()}>Clear history</Button></div>
    </div>
    {dialogs.dialog}
  </Section>;
}
