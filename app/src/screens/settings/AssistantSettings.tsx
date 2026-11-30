import { useEffect, useState } from "preact/hooks";
import type { AssistantSettings as Settings } from "../../../../src/assistant/types";
import { askModeCheckCopy, ASSISTANT_READS_SUMMARY_ONLY, assistantBackendChoiceLabel, executorAssistantDescription, type AssistantCli } from "../../../../src/view-model/copy";
import { Alert } from "../../ds/Alert";
import { Button } from "../../ds/Button";
import { ChoicePicker } from "../../ds/ChoicePicker";
import { Disclosure, Field, TextInput } from "../../ds/Controls";
import { useDialogs } from "../../ds/useDialogs";
import { Skeleton } from "../../ds/Patterns";
import { confirmExecutorTrust } from "../../shell/assistant/executor-trust";
import { ErrorMessage, useTaskContext } from "../task-shared";
import { Section, useResource } from "./shared";

type Backend = "pacer" | "executor";
interface Candidate { account: string; backend: Backend; available: boolean; liveTools?: boolean; cli?: AssistantCli; reason?: string; models: { id: string; name: string }[]; runners: { id: string; model: string | null }[]; isPlanner: boolean }
interface Candidates { accounts: Candidate[]; reads: string[] }
/** One picker value per account and backend: an account can answer through both. */
const choiceOf = (account: string | null, backend: Backend) => account ? `${backend}:${account}` : "";
const parseChoice = (value: string): { account: string | null; backend: Backend } =>
  value.startsWith("executor:") ? { account: value.slice(9), backend: "executor" } : value.startsWith("pacer:") ? { account: value.slice(6), backend: "pacer" } : { account: null, backend: "pacer" };
interface Status { available: boolean; liveTools?: boolean; cli?: AssistantCli; reason?: string; hint?: string; today: { turns: number; input: number; output: number } }

/** Settings › Assistant: which account answers, what it can read, limits, history. Off until an account is chosen. */
export function AssistantSettingsSection() {
  const { api } = useTaskContext(), dialogs = useDialogs();
  const settings = useResource<Settings>("assistant.settings.get"), candidates = useResource<Candidates>("assistant.candidates"), status = useResource<Status>("assistant.status");
  const [account, setAccount] = useState<string | null>(null), [backend, setBackend] = useState<Backend>("pacer"), [runner, setRunner] = useState<string>(""), [turns, setTurns] = useState(""), [days, setDays] = useState("");
  const [busy, setBusy] = useState(false), [error, setError] = useState<unknown>(), [saved, setSaved] = useState<string | null>(null);
  const [checkError, setCheckError] = useState<string | null>(null), [checkDetail, setCheckDetail] = useState<string | null>(null);
  useEffect(() => {
    if (!settings.data) return;
    setAccount(settings.data.account); setBackend(settings.data.backend ?? "pacer"); setRunner(settings.data.runner ?? ""); setTurns(String(settings.data.limits.turnsPerDay)); setDays(String(settings.data.retention.days));
  }, [settings.data?.rev]);
  if (!settings.data || !candidates.data) return <Section id="assistant" title="Assistant"><Skeleton layout="settings" label="Loading assistant settings…" />{settings.error ? <ErrorMessage error={settings.error} /> : null}</Section>;
  const chosen = candidates.data.accounts.find(a => a.account === account && a.backend === backend);
  const runnerOptions = [{ value: "", agent: chosen?.runners[0]?.id ?? chosen?.account ?? "opencode", label: "The account’s default model" }, ...(chosen?.runners ?? []).map(r => ({ value: r.id, agent: r.id, label: r.model ? `${r.id} · ${r.model}` : r.id }))];
  const act = async (work: () => Promise<unknown>, message: string) => {
    setBusy(true); setError(undefined); setSaved(null); setCheckError(null); setCheckDetail(null);
    try { await work(); setSaved(message); settings.reload(); status.reload(); } catch (e) { setError(e); } finally { setBusy(false); }
  };
  const save = async () => {
    // Choosing an agent CLI to answer is a trust decision (spec §7): say what it can and cannot do, once per switch.
    if (backend === "executor" && settings.data!.backend !== "executor" && !(await confirmExecutorTrust(dialogs.confirm, chosen?.liveTools === true, chosen?.cli))) return;
    await act(() => api.call("assistant.settings.set", { account, backend, runner: runner || null, expect_rev: settings.data!.rev, limits: { turnsPerDay: Number(turns) }, retention: { days: Number(days) } }), "Saved.");
  };
  const check = async () => {
    setBusy(true); setError(undefined); setSaved(null); setCheckError(null); setCheckDetail(null);
    try {
      const result = await api.call<{ passed: boolean; reason?: string }>("assistant.selftest", { account });
      if (!result.passed) {
        setCheckError(askModeCheckCopy(result.reason, chosen?.cli));
        setCheckDetail(result.reason ?? null);
      } else {
        setSaved("Check finished.");
      }
      settings.reload(); status.reload(); candidates.reload();
    } catch (e) { setError(e); } finally { setBusy(false); }
  };
  // Pacer's agent always has live tools; an executor row only when its self-test proved a pacer tool call.
  const liveTools = backend === "pacer" || chosen?.liveTools === true;
  return <Section id="assistant" title="Assistant">
    <div className="pc-card pc-stack pc-stack--normal">
      <Field label="Account that answers" help="The assistant uses this account only. It never moves to another one, and its use is counted as assistant use, apart from your tasks.">
        <ChoicePicker value={choiceOf(account, backend)} placeholder="Off — choose an account" options={[{ value: "", agent: "opencode", label: "Off" }, ...candidates.data.accounts.map(a => ({
          value: choiceOf(a.account, a.backend), agent: a.backend === "executor" ? (a.cli ?? a.runners[0]?.id ?? a.account) : (a.runners[0]?.id ?? a.account),
          label: assistantBackendChoiceLabel(a.account, a.backend, a.cli, a.isPlanner),
          description: a.backend === "executor" ? executorAssistantDescription(a.available, a.liveTools) : "Answers directly with this account's key. Fastest.",
        }))]} onValueChange={value => { const next = parseChoice(value); setAccount(next.account); setBackend(next.backend); setRunner(""); setCheckError(null); setCheckDetail(null); }} />
      </Field>
      {chosen?.isPlanner && <Alert tone="warning" title="This is your planner’s account">The assistant follows the planner’s pacing: it answers in relaxed and normal mode and pauses in strict and emergency mode.</Alert>}
      {chosen && <Field label="Model"><ChoicePicker value={runner} options={runnerOptions} onValueChange={setRunner} /></Field>}
      <Field label="Questions per day" help="Turns beyond this wait until midnight."><TextInput type="number" min="1" max="1000" value={turns} onInput={event => setTurns(event.currentTarget.value)} /></Field>
      <Field label="Keep history for (days)" help="Older conversations are deleted. At most 200 conversations are kept."><TextInput type="number" min="1" max="365" value={days} onInput={event => setDays(event.currentTarget.value)} /></Field>
      {chosen?.backend === "executor" && !chosen.available && <Alert tone="warning" title="This account has not passed the ask-mode check">
        <p>{askModeCheckCopy(chosen.reason, chosen.cli)} The check asks the agent to run a command, read a file and fetch a page, and passes only when each attempt is refused.</p>
        {chosen.reason && <Disclosure summary="Technical details"><code className="pc-code-wrap">{chosen.reason}</code></Disclosure>}
        <div><Button busy={busy} onClick={() => void check()}>Run ask-mode check</Button></div>
      </Alert>}
      {checkError && <Alert tone="error" title="The ask-mode check did not pass">{checkError}{checkDetail && <Disclosure summary="Technical details"><code className="pc-code-wrap">{checkDetail}</code></Disclosure>}</Alert>}
      <div><Button variant="primary" busy={busy} disabled={chosen?.backend === "executor" && !chosen.available} onClick={() => void save()}>Save</Button></div>
      {saved && <p role="status">{saved}</p>}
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
