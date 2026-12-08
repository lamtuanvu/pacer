import { useEffect, useMemo, useState } from "preact/hooks";
import { executorLabel } from "../../../../src/view-model/words";
import { Button } from "../../ds/Button";
import { Disclosure, Field, TextArea, TextInput } from "../../ds/Controls";
import { Dialog } from "../../ds/Dialog";
import { Pill } from "../../ds/Pill";
import { SectionHeading } from "../../ds/SectionHeading";
import { compareProfiles, profileSide, profileSummary, type ProfileChange, type ProfilePreview } from "../../model/dispatcher-hub";
import type { StrategyRow } from "../../model/strategy";
import { ErrorMessage, useTaskContext } from "../task-shared";
import { Feedback, ResourceState, useOperation, useResource } from "./shared";

export function SaveProfileDialog({ close, save }: { close: () => void; save: (name: string, reason: string) => Promise<void> }) {
  const { state } = useTaskContext();
  const profiles = useResource<StrategyRow[]>("strategy.list", {}, undefined, state.features.ops.has("strategy.list"));
  const [name, setName] = useState(""), [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false), [error, setError] = useState<unknown>();
  const invalid = name === "default" ? "Choose another name. The default profile is protected."
    : name && !/^[a-z0-9][a-z0-9-]{0,39}$/.test(name) ? "Use lowercase letters, numbers and hyphens, starting with a letter or number."
    : profiles.data?.some(row => row.name === name) ? "A profile with this name already exists." : "";
  const submit = async () => {
    if (!name || invalid || busy) return;
    setBusy(true); setError(undefined);
    try { await save(name, reason.trim()); close(); }
    catch (failure) { setError(failure); }
    finally { setBusy(false); }
  };
  return <Dialog title="Save as new profile" close={() => { if (!busy) close(); }}>
    <form className="pc-stack pc-stack--normal" onSubmit={event => { event.preventDefault(); void submit(); }}>
      <p>Saves these settings under a new name. Switch to the copy when you want to use it.</p>
      <Field label="Profile name" error={invalid || undefined}><TextInput autoFocus required maxLength={40} value={name} disabled={busy} onInput={e => setName(e.currentTarget.value)} /></Field>
      <Field label="What is it for?" help="Optional. Saved with the profile."><TextInput maxLength={500} value={reason} disabled={busy} onInput={e => setReason(e.currentTarget.value)} /></Field>
      <ErrorMessage error={error} />
      <div className="u3-actions"><Button variant="ghost" disabled={busy} onClick={close}>Cancel</Button><Button type="submit" busy={busy} disabled={!name || !!invalid}>Save profile</Button></div>
    </form>
  </Dialog>;
}

const sections: Record<string, string> = { "Default list": "3 · Default list", "Task-kind lists": "2 · Task-kind lists", Pacing: "4 · Pacing" };
function Differences({ changes }: { changes: ProfileChange[] }) {
  return <dl className="pc-hub-diff">{changes.map(change => <div key={change.what} className="pc-hub-diff__row">
    <dt>{sections[change.what] ?? change.what}</dt><dd><del>{change.from}</del><span aria-label="becomes">→</span>{change.to}</dd>
  </div>)}</dl>;
}

function Comparison({ active, target, repoLists }: { active: string; target: string; repoLists?: number }) {
  const current = useResource<ProfilePreview>("strategy.preview", { draft: { from: active } });
  const incoming = useResource<ProfilePreview>("strategy.preview", { draft: { from: target } });
  if (current.error || incoming.error) return <ErrorMessage error={current.error || incoming.error} />;
  if (!current.data || !incoming.data) return <p role="status">Reading profiles…</p>;
  const from = profileSide(current.data), to = profileSide(incoming.data);
  if (!from || !to) return <p role="alert">{[...(current.data.errors ?? []), ...(incoming.data.errors ?? [])].join(" ") || "The profile settings could not be compared."}</p>;
  const diff = compareProfiles({ active: from, target: to, label: executorLabel });
  const modelChanges = diff.changes.filter(c => c.what.endsWith(" models"));
  const changes = diff.changes.filter(c => !modelChanges.includes(c));
  const incomingAgents = [...new Set(to.routing.flatMap(rule => rule.executors))];
  const off = incomingAgents.filter(id => to.facts.switchedOff.includes(id));
  return <div className="pc-stack pc-stack--compact">
    {changes.length ? <Differences changes={changes} /> : <p>The compared routing settings match.</p>}
    {modelChanges.length ? <Disclosure summary={`Models change for ${modelChanges.length} agent${modelChanges.length === 1 ? "" : "s"}`}><Differences changes={modelChanges} /></Disclosure> : <p className="u3-muted">No model changes.</p>}
    {off.length > 0 && <Pill tone="warn">{off.length} of {incomingAgents.length} listed agents switched off in this profile</Pill>}
    <p className="u3-muted">{repoLists ?? "All"} {repoLists === 1 ? "repository keeps its list" : "repositories keep their own lists"}. Running tasks keep their agent.</p>
  </div>;
}

/** Read only visible rows. strategy.show reads saved settings without polling usage or ranking agents. */
function SavedProfileSummary({ row }: { row: StrategyRow }) {
  const { state } = useTaskContext();
  const saved = useResource<{yaml: string}>("strategy.show", { name: row.name }, undefined, state.features.ops.has("strategy.show"));
  const text = useMemo(() => profileSummary(row.summary, saved.data?.yaml), [row.summary, saved.data?.yaml]);
  return <p className="u3-muted">{text}</p>;
}

export function DispatcherProfiles({ onActivated, onCopy, dirty = false, disabled, repoLists, initialData }: {
  onActivated?: () => void; onCopy?: () => void; dirty?: boolean; disabled?: boolean; repoLists?: number; initialData?: StrategyRow[];
}) {
  const { state } = useTaskContext();
  const query = useResource<StrategyRow[]>("strategy.list", {}, initialData);
  const action = useOperation(query.reload);
  const [picked, setPicked] = useState(""), [all, setAll] = useState(false);
  const [building, setBuilding] = useState(false), [brief, setBrief] = useState("");
  const rows = [...(query.data ?? [])].sort((a, b) => Number(b.active) - Number(a.active));
  const active = rows.find(r => r.active);
  useEffect(() => setPicked(""), [active?.name]);
  const ops = state.features.ops;
  return <section className="pc-hub pc-stack pc-stack--normal" aria-labelledby="profiles-list-h">
    <SectionHeading id="profiles-list-h">Switch profile{query.data && ` · ${rows.length} saved`}</SectionHeading>
    <div className="pc-hub-intro__actions">
      {ops.has("strategy.build") && <Button aria-expanded={building} onClick={() => setBuilding(!building)}>Create from a brief</Button>}
      {onCopy && <Button disabled={disabled} onClick={onCopy}>Save current as a profile</Button>}
    </div>
    {building && <form className="pc-stack pc-stack--compact" onSubmit={e => { e.preventDefault(); void action.run("strategy.build", { brief }); }}>
      <Field label="What should this profile do?"><TextArea required maxLength={2000} value={brief} onInput={e => setBrief(e.currentTarget.value)} /></Field>
      <Button type="submit" busy={action.busy} disabled={!brief.trim() || !!action.unavailable}>Build profile</Button>
    </form>}
    {query.data?.length && !active ? <p>No profile is active, so there is nothing to compare with.</p> : null}
    <ResourceState resource={query} empty="No saved profiles yet.">
      <ul className="pc-hub-profiles">{(all ? rows : rows.slice(0, 4)).map(row => <li key={row.name} className={`pc-hub-profile${row.active ? " pc-hub-profile--active" : ""}`}>
        <div className="pc-hub-profile__name"><code>{row.name}</code>{row.active ? <Pill tone="info">Active</Pill>
          : <Button variant="quiet" aria-label={`Compare ${row.name}`} aria-expanded={picked === row.name} onClick={() => setPicked(picked === row.name ? "" : row.name)}>Compare</Button>}</div>
        <SavedProfileSummary row={row} />
        {!row.active && picked === row.name && <div className="pc-stack pc-stack--compact">
          {active && ops.has("strategy.preview") ? <Comparison key={active.name + "/" + row.name} active={active.name} target={row.name} repoLists={repoLists} />
            : <p>Comparison unavailable.</p>}
          {dirty && <p>Switching discards your unsaved edits. Save them first to keep them.</p>}
          <div className="pc-hub-compare__actions">{ops.has("strategy.use") && <Button disabled={disabled || !!action.unavailable} busy={action.busy}
            onClick={() => void action.run("strategy.use", { name: row.name }, () => { setPicked(""); onActivated?.(); })}>Switch to {row.name}</Button>}
            <Button variant="ghost" onClick={() => setPicked("")}>Close</Button></div>
        </div>}
      </li>)}</ul>
    </ResourceState>
    {rows.length > 4 && <Button variant="quiet" aria-expanded={all} onClick={() => setAll(!all)}>{all ? "Show fewer profiles" : `Show ${rows.length - 4} more`}</Button>}
    <Feedback action={action} />
  </section>;
}
