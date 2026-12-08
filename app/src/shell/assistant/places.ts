import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import type { HarnessCapabilities } from "@pacer/view-model/wire/assistant";
import type { AssistantSettings } from "@pacer/view-model/wire/assistant";
import type { UsageState } from "@pacer/protocol-schema/shared/usage-types";
import { askModeCheckCopy, assistantCliName, isAskModeCheckReason } from "@pacer/view-model/copy";
import { resetWords, usageView } from "@pacer/view-model/usage";
import { ApiError } from "../../data/api";
import { placeAgent, type Candidate } from "./chats";

/** A place the assistant can answer from: one account through one backend (an account can answer through both). */
export interface Place { account: string; backend: "pacer" | "executor" }
/** Where a chat runs. A chat from before its backend was recorded has none: which of its account's ways answered it is unknown. */
export interface ChatPlace { account: string; backend: Place["backend"] | null }
export interface AccountDetail { name: string; label?: string; usage?: string; connection?: { base_url_host: string }; usageState?: UsageState }
export interface PlaceCandidate extends Candidate { capabilities?: HarnessCapabilities; isPlanner?: boolean; runners?: { id: string; model?: string | null }[] }
export interface Caller { call: <T>(op: string, params: unknown) => Promise<T> }
export type SettingsView = Pick<AssistantSettings, "rev"> & Partial<AssistantSettings>;

export const placeOf = (row: Candidate): Place => ({ account: row.account, backend: row.backend ?? "pacer" });
export const samePlace = (a: Place | null | undefined, b: Place | null | undefined): boolean => !!a && !!b && a.account === b.account && a.backend === b.backend;
/** The assistant's own place: what the settings, or its status, name. */
export const placeSet = (s: { account?: string | null; backend?: Place["backend"] } | null | undefined): Place | null => s?.account ? { account: s.account, backend: s.backend ?? "pacer" } : null;
/**
 * Where the chat on screen can be asked: its own place, or the assistant's while it has none. On an unknown backend that
 * is the assistant's place when it is on the chat's account (the service takes the question there), else any of the account's.
 */
export const chatPlaces = (chat: ChatPlace | null | undefined, set: Place | null, rows: { place: Place }[]): Place[] => {
  const { account, backend } = chat ?? {};
  if (account && backend) return [{ account, backend }];
  return !account || account === set?.account ? set ? [set] : [] : rows.map(r => r.place).filter(p => p.account === account);
};
/** Saves only what the user changed, against the revision they were looking at: a change made elsewhere is never overwritten. */
export async function changeSettings(api: Caller, rev: number, patch: Partial<Omit<AssistantSettings, "limits" | "retention">> & { limits?: object; retention?: object }): Promise<SettingsView> {
  try { return await api.call<SettingsView>("assistant.settings.set", { ...patch, expect_rev: rev }); }
  catch (e) { throw e instanceof ApiError && e.code === "conflict" ? settingsChanged() : e; }
}
export const settingsChanged = () => new Error("The assistant’s settings were changed elsewhere. They are shown as they are now; try again if you still want your change.");
export const placeKey = (p: Place): string => `${p.backend}:${p.account}`;

export interface PlaceRow {
  place: Place; candidate: PlaceCandidate; agent: string;
  /** The agent (a CLI's product name, or pacer's agent with the account it calls). */
  name: string; label: string;
  account: string; can: string;
  tone: "good" | "warn" | "bad"; status: string; action: "start" | "check" | null;
  /** Why it is not ready, in plain words, with the service's own words behind "Technical details". */
  why: string | null; detail: string | null;
  /** On this Mac and unmetered: what a first-time user is pointed to. */
  local: boolean;
}

/** One row of "Where this chat runs", drawn from what the service declares about the place. */
export function placeRow(candidate: PlaceCandidate, account: AccountDetail | undefined, now: number): PlaceRow {
  const place = placeOf(candidate), cli = place.backend === "executor", label = account?.label ?? candidate.account;
  let where = "Endpoint";
  try { const host = new URL(`http://${account?.connection?.base_url_host ?? ""}`).hostname; where = ["localhost", "127.0.0.1", "[::1]"].includes(host) ? "On this Mac" : host; } catch { /* Older services may omit connection details. */ }
  // The account's one usage record, quoted through usageView (ADR 0030).
  const state = account?.usageState, view = usageView(state, now), unmetered = account?.usage === "unmetered";
  const ready = candidate.available !== false, out = state?.verdict === "EXHAUSTED";
  // Out of quota is the pill's to say; the line keeps the figure.
  const usage = unmetered ? "unmetered" : out ? view.meter === null ? null : `${view.meter}% ${view.window ? `of ${view.window} ` : ""}used`
    : view.figure.endsWith("%") ? `${view.summaryUsed} · ${view.verdictLabel.toLowerCase()}` : view.figure.toLowerCase();
  const live = candidate.capabilities?.liveTools ?? candidate.liveTools === true;
  const needsCheck = !ready && cli && (!candidate.reason || isAskModeCheckReason(candidate.reason));
  const back = out ? resetWords(state?.limit?.until ?? state?.figure?.resetsAt ?? null, now) : "";
  const tools = live ? "Live tools" : needsCheck ? "Live tools if its check proves them" : "Answers from a summary only";
  return {
    place, candidate, agent: placeAgent(candidate).agent, label,
    name: cli ? assistantCliName(candidate.cli ?? "opencode") : `pacer’s agent · ${label}`,
    account: [cli ? label : where, usage].filter(Boolean).join(" · "),
    can: !ready && !needsCheck ? "" : candidate.capabilities?.resume ? `${tools} · resumes after a restart` : tools,
    ...(out ? { tone: "bad" as const, status: back.startsWith("resets ") ? `Out of quota · back ${back.slice(7)}` : "Out of quota", action: null }
      : ready ? { tone: "good" as const, status: "Ready", action: "start" as const }
      : needsCheck ? { tone: "warn" as const, status: "Check needed", action: "check" as const }
      : { tone: "bad" as const, status: "Not ready", action: null }),
    why: ready ? null : needsCheck ? askModeCheckCopy(candidate.reason, candidate.cli) : candidate.reason ?? null,
    detail: needsCheck ? candidate.reason ?? null : null,
    local: where === "On this Mac" && unmetered && !cli,
  };
}

export interface Places { rows: PlaceRow[]; settings: SettingsView; reads: string[] }

/** Everything the panel shows, read together and again after each change. A failed reload keeps what is on screen. */
export function usePlaces(api: Caller): { places: Places | null; failed: boolean; reload: () => Promise<void> } {
  const [places, setPlaces] = useState<Places | null>(null), [failed, setFailed] = useState(false);
  const read = useRef(0);
  const reload = useCallback(async () => {
    const mine = ++read.current;
    try {
      const [candidates, accounts, settings] = await Promise.all([
        api.call<{ accounts: PlaceCandidate[]; reads?: string[] }>("assistant.candidates", {}), api.call<AccountDetail[]>("account.list", {}), api.call<SettingsView>("assistant.settings.get", {}),
      ]);
      if (read.current !== mine) return;
      const now = Date.now() / 1000, list = Array.isArray(accounts) ? accounts : [];
      setPlaces({ rows: candidates.accounts.map(c => placeRow(c, list.find(a => a.name === c.account), now)), settings, reads: candidates.reads ?? [] });
      setFailed(false);
    } catch { if (read.current === mine) setFailed(true); }
  }, [api]);
  useEffect(() => { void reload(); return () => { read.current++; }; }, [reload]);
  return { places, failed, reload };
}
