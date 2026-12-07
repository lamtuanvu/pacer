import { useEffect, useState } from "preact/hooks";
import { askModeCheckCopy, assistantCliName, executorSetupToolsCopy } from "../../../../src/view-model/copy";
import { usageView } from "../../../../src/view-model/usage";
import { AgentMark } from "../../ds/AgentMark";
import { Alert } from "../../ds/Alert";
import { AuroraAvatar } from "../../ds/AuroraSheet";
import { Button } from "../../ds/Button";
import { Disclosure } from "../../ds/Controls";
import { useDialogs } from "../../ds/useDialogs";
import { placeAgent, type Candidate } from "./chats";
import { confirmExecutorTrust } from "./executor-trust";

interface AccountDetail { name: string; label?: string; usage?: string; connection?: { base_url_host: string }; usageState?: import("../../../../src/types").UsageState }
/** Choosing where the assistant runs, the first time. */
export function AssistantSetup({ api, refresh }: { api: { call: <T>(op: string, params: unknown) => Promise<T> }; refresh: () => Promise<void> }) {
  const dialogs = useDialogs();
  const [accounts, setAccounts] = useState<(Candidate & { name: string; note: string; local: boolean })[] | null>(null);
  const [error, setError] = useState<string | null>(null), [errorDetail, setErrorDetail] = useState<string | null>(null), [busy, setBusy] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let live = true;
    void Promise.all([api.call<{ accounts: Candidate[] }>("assistant.candidates", {}), api.call<AccountDetail[]>("account.list", {})]).then(([candidates, details]) => {
      if (!live) return;
      setAccounts(candidates.accounts.map(candidate => {
        const detail = details.find(row => row.name === candidate.account);
        let location = "Endpoint";
        try { const host = new URL(`http://${detail?.connection?.base_url_host ?? ""}`).hostname; location = ["localhost", "127.0.0.1", "[::1]"].includes(host) ? "on this Mac" : host; } catch { /* Older services may omit connection details. */ }
        const local = location === "on this Mac" && detail?.usage === "unmetered";
        // The account's one usage record, quoted through usageView (ADR 0030).
        const view = usageView(detail?.usageState, Date.now() / 1000);
        return { ...candidate, name: detail?.label ?? candidate.account, local, note: [candidate.models.map(model => model.name).join(", "), location, detail?.usage === "unmetered" ? "unmetered" : view.figure.endsWith("%") ? view.summaryUsed : detail?.usage ?? view.figure].join(" · ") };
      }));
    }).catch(() => { if (live) { setError("Could not load accounts. Try again."); setErrorDetail(null); } });
    return () => { live = false; };
  }, [api, attempt]);
  // One row per account and backend: the same account can answer through pacer's agent and an agent CLI.
  const rowKey = (row: Candidate) => `${row.backend ?? "pacer"}:${row.account}`;
  const choose = async (row: Candidate) => {
    if (busy) return;
    setBusy(rowKey(row)); setError(null); setErrorDetail(null);
    try {
      const settings = await api.call<{ rev: number; backend?: string }>("assistant.settings.get", {});
      // Same trust confirmation as Settings when switching onto an agent CLI.
      if (row.backend === "executor" && settings.backend !== "executor" && !(await confirmExecutorTrust(dialogs.confirm, row.liveTools === true, row.cli))) return;
      await api.call("assistant.settings.set", { account: row.account, backend: row.backend ?? "pacer", runner: null, expect_rev: settings.rev });
      await refresh();
    } catch (error) { setError(error instanceof Error ? error.message : "Could not save the assistant account."); }
    finally { setBusy(null); }
  };
  // An agent CLI answers only after it passes the ask-mode check; run it from here, then reload the rows.
  const check = async (row: Candidate) => {
    if (busy) return;
    setBusy(rowKey(row)); setError(null); setErrorDetail(null);
    try {
      const result = await api.call<{ passed: boolean; reason?: string }>("assistant.selftest", { account: row.account });
      if (!result.passed) {
        setError(`${row.account}: ${askModeCheckCopy(result.reason, row.cli)}`);
        setErrorDetail(result.reason ?? null);
      }
      // Reload rows after a check; keep a failed check's alert (the effect must not clear it).
      setAttempt(n => n + 1);
    } catch (error) { setError(error instanceof Error ? error.message : "Could not run the ask-mode check."); }
    finally { setBusy(null); }
  };
  const primary = accounts?.find(account => account.local && account.backend !== "executor");
  return <section className="pc-assistant-setup" data-assistant-setup tabIndex={-1} aria-labelledby="assistant-setup-heading">
    <div className="pc-assistant-setup__intro"><AuroraAvatar /><div><h2 id="assistant-setup-heading">Choose where the assistant runs</h2><p>It answers on one account and never moves to another. Through pacer's agent it calls the account's model directly; through an agent CLI (Claude Code, Codex or OpenCode) it runs on this Mac after a one-time check, reaching pacer only through pacer's tools when that check proved them. Your question and what pacer reads for it go to that account's model.</p></div></div>
    {!!accounts?.length && <div className="pc-assistant-setup__accounts">{accounts.map(account => {
      const executor = account.backend === "executor", ready = !executor || account.available !== false;
      const cli = account.cli ?? "opencode";
      const plain = askModeCheckCopy(account.reason, account.cli);
      const tools = executorSetupToolsCopy(account.liveTools, cli);
      // Strong line owns `via {CLI}` once (shared product name); the note is status only (UI-15).
      const note = executor ? (ready ? tools.note : plain) : account.note;
      const noteTitle = executor && ready ? tools.title : note;
      return <div className="pc-assistant-setup__account" key={rowKey(account)}>
        <AgentMark agent={placeAgent(account).agent} size={16} labelled={false} />
        <div className="pc-assistant-setup__name"><strong>{executor ? `${account.name} · via ${assistantCliName(cli)}` : account.name}</strong><span title={noteTitle}>{note}</span></div>
        {ready
          ? <Button size="sm" variant={account === primary ? "primary" : "secondary"} busy={busy === rowKey(account)} disabled={!!busy} onClick={() => void choose(account)}>Use {account.name}</Button>
          : <Button size="sm" busy={busy === rowKey(account)} disabled={!!busy} onClick={() => void check(account)}>Check {account.name}</Button>}
      </div>;
    })}</div>}
    {!accounts && !error && <p role="status">Loading accounts…</p>}
    {accounts?.length === 0 && <p>No endpoint accounts are configured.</p>}
    {error && <Alert tone="error" title="Could not set up the assistant">{error}{errorDetail && <Disclosure summary="Technical details"><code className="pc-code-wrap">{errorDetail}</code></Disclosure>} <Button size="sm" onClick={() => { setError(null); setErrorDetail(null); setAttempt(n => n + 1); }}>Try again</Button></Alert>}
    <p>No endpoint you want here? <a className="pc-inline-link" href="#/settings/add-executor">Add an endpoint</a> in Settings › Dispatcher › Agents. Hide this button in <a className="pc-inline-link" href="#/settings/app">App preferences</a>.</p>
    {dialogs.dialog}
  </section>;
}
