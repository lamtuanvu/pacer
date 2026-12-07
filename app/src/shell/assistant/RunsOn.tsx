import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import { askModeCheckCopy } from "../../../../src/view-model/copy";
import { AgentMark } from "../../ds/AgentMark";
import { Alert } from "../../ds/Alert";
import { AuroraAvatar } from "../../ds/AuroraSheet";
import { Button } from "../../ds/Button";
import { ChoicePicker } from "../../ds/ChoicePicker";
import { Disclosure, Field } from "../../ds/Controls";
import { Dialog } from "../../ds/Dialog";
import { Pill } from "../../ds/Pill";
import { useDialogs } from "../../ds/useDialogs";
import type { Assistant } from "./engine";
import { confirmExecutorTrust } from "./executor-trust";
import { placeKey, samePlace, usePlaces, type Caller, type Place, type PlaceRow, type SettingsView } from "./places";

interface Failure { title: string; text: string; detail?: string | null }
/** The chat being left, when a summary of it can come along. */
export interface LeavingChat { id: string; title: string }
/** What becomes of the chat being left: a summary of it starts the new chat, it does not, or there was none to leave. */
export type Start = "summary" | "empty" | "new";

export interface RunsOnProps {
  api: Caller;
  /** The first choice, inside the sheet: an introduction, and a way to add an endpoint. */
  setup?: boolean;
  /** Where the chat on screen runs; without one, the settings' own place is the one in use. */
  chat?: Place | null;
  inUse?: string;
  leaving?: LeavingChat | null;
  /** Called once the settings name this place. */
  onStart: (row: PlaceRow, start: Start) => void | Promise<void>;
  /** The settings changed without a new chat (the model, or back to the chat's own place). */
  onChanged?: () => void | Promise<void>;
  children?: ComponentChildren;
}

const words = (error: unknown, fallback: string) => {
  const { message, hint } = (error ?? {}) as { message?: string; hint?: string };
  return error instanceof Error && message ? hint ? `${message} ${hint}` : message : fallback;
};
const wait = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));

/**
 * "Where this chat runs": every place the assistant can answer from, with what it declares it can do. A chat stays where
 * it started, so choosing another place starts a new chat; nothing is saved before that choice is confirmed.
 */
export function RunsOn({ api, setup = false, chat, inUse = "This chat", leaving, onStart, onChanged, children }: RunsOnProps) {
  const dialogs = useDialogs(), { places, failed, reload } = usePlaces(api);
  const [busy, setBusy] = useState<string | null>(null), [error, setError] = useState<Failure | null>(null);
  // The row whose "New chat here" waits for what to take along, and how far that has got.
  const [step, setStep] = useState<{ row: PlaceRow; summarising: boolean; failed?: string } | null>(null);
  // Bumped to drop a summary still being written: skipped, cancelled, or the panel closed.
  const attempt = useRef(0), alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; attempt.current++; }; }, []);
  const settings = places?.settings, set: Place | null = settings?.account ? { account: settings.account, backend: settings.backend ?? "pacer" } : null;
  const current = chat ?? set;

  const act = async (key: string, title: string, work: () => Promise<void>) => {
    if (busy) return;
    setBusy(key); setError(null);
    try { await work(); }
    catch (e) { if (alive.current) setError({ title, text: words(e, "pacer could not be reached. Try again.") }); }
    finally { if (alive.current) setBusy(null); }
  };
  const save = async (row: PlaceRow) => {
    const now = await api.call<SettingsView>("assistant.settings.get", {});
    if (!samePlace(now.account ? { account: now.account, backend: now.backend ?? "pacer" } : null, row.place))
      await api.call("assistant.settings.set", { ...row.place, runner: null, expect_rev: now.rev });
  };
  /** An agent CLI runs as the user: switching onto one is confirmed, as it always was. */
  const trusted = async (row: PlaceRow) => row.place.backend !== "executor" || settings?.backend === "executor" || confirmExecutorTrust(dialogs.confirm, row.candidate.liveTools === true, row.candidate.cli);
  const COULD_NOT = setup ? "Could not set up the assistant" : "Could not change where the assistant runs";
  const commit = (row: PlaceRow, start: Start) => act(placeKey(row.place), COULD_NOT, async () => {
    attempt.current++; setStep(null);
    await save(row);
    await onStart(row, start);
    if (alive.current) await reload();
  });
  // The confirmation comes before anything is busy, so focus returns to the button that asked.
  const choose = async (row: PlaceRow) => {
    if (!(await trusted(row)) || !alive.current) return;
    // Where the settings already moved on from the chat's place, no summary can be made there: the one it has is used.
    if (leaving && samePlace(chat, set)) setStep({ row, summarising: false });
    else await commit(row, leaving ? "summary" : "new");
  };
  /** Back to the place the chat on screen runs on. */
  const back = async (row: PlaceRow) => {
    if (await trusted(row)) await act(placeKey(row.place), COULD_NOT, async () => {
      await save(row); await onChanged?.();
      if (alive.current) await reload();
    });
  };
  const summarise = async (row: PlaceRow) => {
    const mine = ++attempt.current, gone = () => attempt.current !== mine;
    setStep({ row, summarising: true }); setError(null);
    let reason: string | null = null;
    try {
      const ask = () => api.call<{ summarised: boolean; reason?: string }>("assistant.summarise", { id: leaving!.id });
      let result = await ask();
      // A turn that has only just ended can still hold the service's one slot.
      if (!gone() && !result.summarised && /still answering/i.test(result.reason ?? "")) { await wait(1500); if (!gone()) result = await ask(); }
      // Nothing newer than the summary the chat already has: that one comes along.
      if (!result.summarised && !/nothing new/i.test(result.reason ?? "")) reason = result.reason ?? "The chat could not be summarised.";
    } catch (e) { reason = words(e, "pacer could not be reached."); }
    if (gone()) return;
    if (reason) setStep({ row, summarising: false, failed: reason }); else void commit(row, "summary");
  };
  const check = (row: PlaceRow) => act(placeKey(row.place), setup ? COULD_NOT : "The ask-mode check did not run", async () => {
    const result = await api.call<{ passed: boolean; reason?: string }>("assistant.selftest", { account: row.place.account });
    if (!alive.current) return;
    if (!result.passed) setError({ title: "The ask-mode check did not pass", text: `${row.label}: ${askModeCheckCopy(result.reason, row.candidate.cli)}`, detail: result.reason });
    await reload();
  });
  const chooseModel = (model: string) => act("model", "Could not change the model", async () => {
    const now = await api.call<SettingsView>("assistant.settings.get", {});
    await api.call("assistant.settings.set", { account: now.account, backend: now.backend, runner: now.runner ?? null, model: model || null, expect_rev: now.rev });
    await onChanged?.(); if (alive.current) await reload();
  });

  const first = places?.rows.find(r => r.local && r.action === "start"), checking = busy && places?.rows.find(r => placeKey(r.place) === busy)?.action === "check";
  const chosen = places?.rows.find(r => samePlace(r.place, set)), source = chosen?.candidate.capabilities?.models;
  const models = source && source !== "none" ? chosen!.candidate.models : [];
  return <section className={setup ? "pc-runs-on pc-assistant-setup" : "pc-runs-on"} data-assistant-setup={setup ? "" : undefined} tabIndex={setup ? -1 : undefined} aria-labelledby={setup ? "assistant-setup-heading" : undefined}>
    {setup && <div className="pc-assistant-setup__intro"><AuroraAvatar /><div><h2 id="assistant-setup-heading">Choose where the assistant runs</h2><p>It answers on one account and never moves to another. Through pacer’s agent it calls the account’s model directly; through an agent CLI it runs on this computer after a one-time check, reaching pacer only through pacer’s tools when that check proved them. Your question and what pacer reads for it go to that account’s model.</p></div></div>}
    {!!places?.rows.length && <ul className="pc-runs-on__rows">{places.rows.map(row => {
      const key = placeKey(row.place), here = samePlace(row.place, current), home = here && !samePlace(current, set);
      const used = here && row.action === "start";
      const action = row.action === "check" ? { label: "Run check", run: () => check(row) } : row.action !== "start" ? null
        : home ? { label: "Continue here", run: () => back(row) } : here && !setup ? null : { label: "New chat here", run: () => choose(row) };
      return <li key={key} className="pc-runs-on__row" data-place={key}>
        <div className="pc-runs-on__line">
          <AgentMark agent={row.agent} size={28} labelled={false} />
          <div className="pc-runs-on__text">
            <div className="pc-runs-on__name"><strong>{row.name}</strong><Pill tone={used && !setup ? "info" : row.tone}>{used && !setup ? inUse : row.status}</Pill></div>
            <span>{row.account}{row.candidate.isPlanner ? " · your planner’s account" : ""}</span>
            {row.can && <span>{row.can}</span>}
            {row.why && <span>{row.why}</span>}
          </div>
          {action && <Button size="sm" variant={setup && row === first ? "primary" : "secondary"} aria-label={`${action.label}: ${row.name}${row.name.includes(row.label) ? "" : `, ${row.label}`}`} busy={busy === key} disabled={!!busy || !!step} onClick={() => void action.run()}>{action.label}</Button>}
        </div>
        {row.detail && <Disclosure className="pc-runs-on__detail" summary="Technical details"><code className="pc-code-wrap">{row.detail}</code></Disclosure>}
        {step && placeKey(step.row.place) === key && <TakeAlong step={step} chat={leaving!} start={() => void summarise(row)} empty={() => void commit(row, "empty")} cancel={() => { attempt.current++; setStep(null); }} />}
      </li>;
    })}</ul>}
    {checking && <p role="status">Checking. This takes a minute or two and uses a little of the account’s quota.</p>}
    {!places && !failed && <p role="status">Loading accounts…</p>}
    {places?.rows.length === 0 && <p>No accounts the assistant can use are set up.</p>}
    {failed && <Alert tone="error" title="Could not load accounts"><Button size="sm" onClick={() => void reload()}>Try again</Button></Alert>}
    {error && <Alert tone="error" title={error.title}>{error.text}{error.detail && <Disclosure summary="Technical details"><code className="pc-code-wrap">{error.detail}</code></Disclosure>}</Alert>}
    {!setup && !!models.length && <Field label="Model" help={`${source === "reported" ? "The list comes from the installed CLI, not from pacer." : "The models set up for this account."} Changes apply from the next message.`}>
      <ChoicePicker value={settings?.model ?? ""} disabled={!!busy} onValueChange={value => void chooseModel(value)} options={[{ value: "", label: "Default" }, ...models.map(m => ({ value: m.id, label: m.name })), ...(settings?.model && !models.some(m => m.id === settings.model) ? [{ value: settings.model, label: settings.model }] : [])]} />
    </Field>}
    {children}
    {places?.rows.some(r => r.place.backend === "executor") && <p>For an agent CLI, “Ready” means the ask-mode check passed for this version of it: it was refused everything but pacer’s own tools.</p>}
    {setup && <p>No endpoint you want here? <a className="pc-inline-link" href="#/settings/add-executor">Add an endpoint</a> in Settings › Dispatcher › Agents. Hide this button in <a className="pc-inline-link" href="#/settings/app">App preferences</a>.</p>}
    {dialogs.dialog}
  </section>;
}

/** What to do about the chat being left, under the row it leaves for. */
function TakeAlong({ step, chat, start, empty, cancel }: { step: { summarising: boolean; failed?: string }; chat: LeavingChat; start: () => void; empty: () => void; cancel: () => void }) {
  const group = useRef<HTMLDivElement>(null);
  // Its buttons replace each other as it goes: focus stays in the group.
  useEffect(() => { group.current?.focus({ preventScroll: true }); group.current?.scrollIntoView({ block: "nearest" }); }, [step.summarising, step.failed]);
  return <div ref={group} className="pc-runs-on__step" role="group" tabIndex={-1} aria-label={`Take “${chat.title}” along?`}>
    <p role="status">{step.summarising ? "Summarising this chat. It can take up to two minutes…" : step.failed ? `No summary: ${step.failed} Nothing has changed yet.` : `“${chat.title}” stays where it is. A summary of it can start the new chat; writing one is one question to the agent it runs on.`}</p>
    <div className="pc-runs-on__actions">
      {!step.summarising && !step.failed && <Button size="sm" variant="primary" onClick={start}>Start with a summary</Button>}
      <Button size="sm" onClick={empty}>{step.summarising || step.failed ? "Start without it" : "Start empty"}</Button>
      <Button size="sm" variant="ghost" onClick={cancel}>Cancel</Button>
    </div>
  </div>;
}

/** The panel for the chat on screen. */
export function RunsOnDialog({ assistant, close }: { assistant: Assistant; close: () => void }) {
  return <Dialog title="Where this chat runs" close={close}>
    <p className="pc-runs-on__lead">Every agent gets the same chat. What differs is listed on its row. A chat stays on the agent it started with; switching starts a new chat, with a summary of this one if you like.</p>
    <RunsOn api={assistant.api!} chat={assistant.place} leaving={assistant.leaving} onChanged={assistant.refresh}
      onStart={async (_row, start) => { await assistant.startHere(start); close(); }} />
  </Dialog>;
}

/** The full view's right column: where the chat on screen runs, and what it may read. */
export function RunsOnColumn({ assistant }: { assistant: Assistant }) {
  const { places } = usePlaces(assistant.api!), { status } = assistant, [open, setOpen] = useState(false);
  const set: Place | null = status?.account ? { account: status.account, backend: status.backend ?? "pacer" } : null;
  const at = assistant.place ?? set, row = places?.rows.find(r => samePlace(r.place, at));
  if (!places || !at) return null;
  const model = samePlace(at, set) ? status?.model : undefined;
  return <div className="pc-runs-on-column">
    <section aria-label="Runs on">
      <h2>Runs on</h2>
      <div className="pc-runs-on__line">
        {row && <AgentMark agent={row.agent} size={28} labelled={false} />}
        <div className="pc-runs-on__text"><strong>{row?.name ?? at.account}</strong><span>{[row?.candidate.models.find(m => m.id === model)?.name ?? model, row?.account ?? "No longer set up"].filter(Boolean).join(" · ")}</span></div>
        <Button size="sm" onClick={() => setOpen(true)}>Change</Button>
      </div>
      {row && <div className="pc-runs-on__pills"><Pill tone={row.candidate.liveTools ? "good" : "neutral"}>{row.candidate.liveTools ? "Live tools" : "Answers from a summary only"}</Pill><Pill>Read only</Pill></div>}
    </section>
    <section aria-label="What it can read">
      <h2>What it can read</h2>
      {row?.candidate.liveTools ? <ul>{places.reads.map(line => <li key={line}>{line}</li>)}</ul> : <p>pacer’s summary of your work, written for each question.</p>}
      <p>Never sent: goals, diffs, files, keys, terminal screens.</p>
    </section>
    {open && <RunsOnDialog assistant={assistant} close={() => setOpen(false)} />}
  </div>;
}
