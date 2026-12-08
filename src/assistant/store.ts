import { randomUUID } from "node:crypto";
import { taskDatabase } from "../tasks/store";
import { CoreError } from "../core/errors";
import type { Ctx } from "../types";
import type { AskAdapter } from "./ask-mode";
import type { JournalItem } from "./journal";
import { cleanModels, storedContext, type AssistantModel, type ContextFigure } from "./reported";
import { toolLine } from "./tool-lines";
import { type ActionCard, type AssistantBackend, type AssistantLimits, type AssistantRetention, type AssistantScope, type AssistantSettings, type AssistantUsage, type Citation, type ConversationView, type TurnView, assistantLimitsSchema, retentionSchema } from "./types";

/** Assistant tables live in the service's private SQLite store (0600, WAL, secure_delete) under PACER_HOME. */
export function assistantDatabase(ctx: Ctx) {
  const db = taskDatabase(ctx);
  db.run("PRAGMA secure_delete = ON");
  db.exec(`
    CREATE TABLE IF NOT EXISTS assistant_settings(id INTEGER PRIMARY KEY CHECK(id=1), runner TEXT, account TEXT, backend TEXT, limits TEXT NOT NULL, retention TEXT NOT NULL, rev INTEGER NOT NULL, model TEXT);
    CREATE TABLE IF NOT EXISTS assistant_conversations(id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at REAL NOT NULL, updated_at REAL NOT NULL);
    CREATE INDEX IF NOT EXISTS assistant_conversations_updated ON assistant_conversations(updated_at);
    CREATE TABLE IF NOT EXISTS assistant_turns(id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL REFERENCES assistant_conversations(id) ON DELETE CASCADE, seq INTEGER NOT NULL, at REAL NOT NULL,
      question TEXT NOT NULL, answer TEXT, state TEXT NOT NULL, error TEXT, account TEXT, scope TEXT NOT NULL, tool_calls TEXT NOT NULL DEFAULT '[]', cards TEXT NOT NULL DEFAULT '[]', citations TEXT NOT NULL DEFAULT '[]');
    CREATE INDEX IF NOT EXISTS assistant_turns_conversation ON assistant_turns(conversation_id, seq);
    CREATE TABLE IF NOT EXISTS assistant_usage(turn_id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, at REAL NOT NULL, account TEXT, input INTEGER NOT NULL DEFAULT 0, output INTEGER NOT NULL DEFAULT 0,
      cache_read INTEGER, cache_write INTEGER, coverage TEXT NOT NULL DEFAULT 'unknown' CHECK(coverage IN ('measured','partial','unknown')));
    CREATE INDEX IF NOT EXISTS assistant_usage_at ON assistant_usage(at);
    CREATE TABLE IF NOT EXISTS assistant_items(id TEXT PRIMARY KEY, turn_id TEXT NOT NULL REFERENCES assistant_turns(id) ON DELETE CASCADE, seq INTEGER NOT NULL, body TEXT NOT NULL);
    CREATE INDEX IF NOT EXISTS assistant_items_turn ON assistant_items(turn_id, seq);
    CREATE TABLE IF NOT EXISTS assistant_models(account TEXT PRIMARY KEY, models TEXT NOT NULL, at REAL NOT NULL, adapter TEXT);
  `);
  // A store written before `backend` gained it at the end; the column is nullable and reads as `pacer`.
  if (!db.query<{ name: string }, []>("PRAGMA table_info(assistant_settings)").all().some(column => column.name === "backend"))
    db.run("ALTER TABLE assistant_settings ADD COLUMN backend TEXT");
  if (!db.query<{ name: string }, []>("PRAGMA table_info(assistant_settings)").all().some(column => column.name === "model"))
    db.run("ALTER TABLE assistant_settings ADD COLUMN model TEXT");
  // The backend's resume handle per conversation (spec §6), added the same way; never shown to clients.
  if (!db.query<{ name: string }, []>("PRAGMA table_info(assistant_conversations)").all().some(column => column.name === "backend_session"))
    db.run("ALTER TABLE assistant_conversations ADD COLUMN backend_session TEXT");
  // The last context figure of a conversation (`{used,max,estimated}` as JSON), added the same way.
  if (!db.query<{ name: string }, []>("PRAGMA table_info(assistant_conversations)").all().some(column => column.name === "context"))
    db.run("ALTER TABLE assistant_conversations ADD COLUMN context TEXT");
  // The summary that stands in for a conversation's turns up to `summary_upto`, added the same way.
  // `account` and `backend` are where a conversation runs, recorded when it starts.
  for (const [column, type] of [["summary", "TEXT"], ["summary_upto", "INTEGER"], ["account", "TEXT"], ["backend", "TEXT"]] as const)
    if (!db.query<{ name: string }, []>("PRAGMA table_info(assistant_conversations)").all().some(c => c.name === column))
      db.run(`ALTER TABLE assistant_conversations ADD COLUMN ${column} ${type}`);
  // Which CLI reported an account's models, added the same way; a row without one is never offered.
  if (!db.query<{ name: string }, []>("PRAGMA table_info(assistant_models)").all().some(column => column.name === "adapter"))
    db.run("ALTER TABLE assistant_models ADD COLUMN adapter TEXT");
  db.run("PRAGMA foreign_keys = ON");
  return db;
}

const defaults = (): AssistantSettings => ({ runner: null, account: null, backend: "pacer", model: null, limits: assistantLimitsSchema.parse({}), retention: retentionSchema.parse({}), rev: 1 });

export function readSettings(ctx: Ctx): AssistantSettings {
  const row = assistantDatabase(ctx).query<{ runner: string | null; account: string | null; backend: string | null; model: string | null; limits: string; retention: string; rev: number }, []>("SELECT runner,account,backend,model,limits,retention,rev FROM assistant_settings WHERE id=1").get();
  if (!row) return defaults();
  return { runner: row.runner, account: row.account, backend: row.backend === "executor" ? "executor" : "pacer", model: row.model, limits: assistantLimitsSchema.parse(JSON.parse(row.limits)), retention: retentionSchema.parse(JSON.parse(row.retention)), rev: row.rev };
}

export interface SettingsInput { runner?: string | null; account?: string | null; backend?: AssistantBackend; model?: string | null; limits?: Partial<AssistantLimits>; retention?: Partial<AssistantRetention>; expect_rev: number }

/** Where a save leaves the assistant: an absent field keeps its value, so a save of something else never moves it. A runner stays only with its account. */
export function savedPlace(current: AssistantSettings, input: SettingsInput): Pick<AssistantSettings, "account" | "backend" | "runner"> {
  const account = input.account === undefined ? current.account : input.account;
  return { runner: input.runner !== undefined ? input.runner : account === current.account ? current.runner : null, account, backend: input.backend ?? current.backend };
}

export function writeSettings(ctx: Ctx, input: SettingsInput): AssistantSettings {
  const db = assistantDatabase(ctx);
  return db.transaction(() => {
    const current = readSettings(ctx);
    if (current.rev !== input.expect_rev) throw new CoreError("conflict", "Assistant settings changed since you loaded them.", "Reload the settings and try again.", { rev: current.rev });
    const place = savedPlace(current, input);
    // A model belongs to where it was chosen: absent keeps it there, and a change of account, backend or runner drops it.
    const moved = place.account !== current.account || place.backend !== current.backend || place.runner !== current.runner;
    const next: AssistantSettings = { ...place, model: input.model !== undefined ? input.model : moved ? null : current.model, limits: assistantLimitsSchema.parse({ ...current.limits, ...input.limits }), retention: retentionSchema.parse({ ...current.retention, ...input.retention }), rev: current.rev + 1 };
    db.query("INSERT INTO assistant_settings(id,runner,account,backend,limits,retention,rev,model) VALUES(1,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET runner=excluded.runner,account=excluded.account,backend=excluded.backend,limits=excluded.limits,retention=excluded.retention,rev=excluded.rev,model=excluded.model")
      .run(next.runner, next.account, next.backend, JSON.stringify(next.limits), JSON.stringify(next.retention), next.rev, next.model);
    return next;
  }).immediate();
}

interface TurnRow { id: string; conversation_id: string; seq: number; at: number; question: string; answer: string | null; state: TurnView["state"]; error: string | null; account: string | null; scope: string; tool_calls: string; cards: string; citations: string }
const usageOf = (db: ReturnType<typeof assistantDatabase>, id: string): AssistantUsage | null => {
  const u = db.query<{ input: number; output: number; cache_read: number | null; cache_write: number | null; coverage: AssistantUsage["coverage"] }, [string]>("SELECT input,output,cache_read,cache_write,coverage FROM assistant_usage WHERE turn_id=?").get(id);
  return u ? { input: u.input, output: u.output, coverage: u.coverage, ...(u.cache_read !== null ? { cacheRead: u.cache_read } : {}), ...(u.cache_write !== null ? { cacheWrite: u.cache_write } : {}) } : null;
};
/** The journal items of a turn: the stored rows in `seq` order, or, for a turn stored before items existed, ones built from its question, tool names and answer. */
const itemsOf = (db: ReturnType<typeof assistantDatabase>, r: TurnRow): JournalItem[] => {
  const stored = db.query<{ body: string }, [string]>("SELECT body FROM assistant_items WHERE turn_id=? ORDER BY seq").all(r.id);
  if (stored.length) return stored.map(row => JSON.parse(row.body) as JournalItem);
  const out: JournalItem[] = [{ id: `${r.id}:q`, turnId: r.id, seq: 1, rev: 1, kind: "question", text: r.question }];
  let calls: unknown = [];
  try { calls = JSON.parse(r.tool_calls); } catch { /* an unreadable list synthesises no tool lines */ }
  for (const call of Array.isArray(calls) ? calls : []) {
    const name = call && typeof call === "object" ? (call as { name?: unknown }).name : undefined;
    if (typeof name !== "string") continue;
    const n = out.length;
    out.push({ id: `${r.id}:t${n}`, turnId: r.id, seq: n + 1, rev: 1, kind: "tool", name, ...toolLine(name, {}), state: "done", ms: null, output: null, truncated: false });
  }
  if (r.state !== "running") out.push({ id: `${r.id}:a`, turnId: r.id, seq: out.length + 1, rev: 1, kind: "answer", text: r.answer ?? "", state: r.state });
  return out;
};
const toView = (db: ReturnType<typeof assistantDatabase>, r: TurnRow): TurnView => ({
  id: r.id, conversationId: r.conversation_id, at: r.at, question: r.question, answer: r.answer, state: r.state, error: r.error, account: r.account,
  usage: usageOf(db, r.id), cards: JSON.parse(r.cards) as ActionCard[], citations: JSON.parse(r.citations) as Citation[], scope: JSON.parse(r.scope) as AssistantScope,
  items: itemsOf(db, r),
});

export function startTurn(ctx: Ctx, input: { conversationId?: string; /** Start the new conversation with this one's summary. */ seedFrom?: string; question: string; scope: AssistantScope; account: string | null; backend?: AssistantBackend }): { conversationId: string; turnId: string } {
  const db = assistantDatabase(ctx);
  return db.transaction(() => {
    let conversationId = input.conversationId;
    if (conversationId) {
      if (!db.query("SELECT 1 FROM assistant_conversations WHERE id=?").get(conversationId)) throw new CoreError("not_found", "Unknown conversation.");
      // A chat from before this was recorded stays, from now on, where this question runs.
      if (input.backend) db.query("UPDATE assistant_conversations SET account=COALESCE(account,?),backend=COALESCE(backend,?) WHERE id=?").run(input.account, input.backend, conversationId);
    } else {
      conversationId = `conv-${randomUUID().slice(0, 12)}`;
      db.query("INSERT INTO assistant_conversations(id,title,created_at,updated_at,account,backend) VALUES(?,?,?,?,?,?)").run(conversationId, input.question.replace(/\s+/g, " ").slice(0, 80), ctx.now, ctx.now, input.account, input.backend ?? null);
      if (input.seedFrom) {
        const source = db.query<{ summary: string | null }, [string]>("SELECT summary FROM assistant_conversations WHERE id=?").get(input.seedFrom);
        if (!source) throw new CoreError("not_found", "Unknown conversation.");
        // The copy is the new conversation's own; none of its turns are covered by it.
        if (source.summary) db.query("UPDATE assistant_conversations SET summary=?,summary_upto=0 WHERE id=?").run(source.summary, conversationId);
      }
    }
    const seq = (db.query<{ n: number | null }, [string]>("SELECT MAX(seq) AS n FROM assistant_turns WHERE conversation_id=?").get(conversationId)?.n ?? 0) + 1;
    const turnId = `turn-${randomUUID().slice(0, 12)}`;
    db.query("INSERT INTO assistant_turns(id,conversation_id,seq,at,question,state,account,scope) VALUES(?,?,?,?,?,'running',?,?)").run(turnId, conversationId, seq, ctx.now, input.question, input.account, JSON.stringify(input.scope));
    startUsage(ctx, { turnId, conversationId, account: input.account });
    db.query("UPDATE assistant_conversations SET updated_at=? WHERE id=?").run(ctx.now, conversationId);
    return { conversationId, turnId };
  }).immediate();
}

export function finishTurn(ctx: Ctx, turnId: string, input: { state: TurnView["state"]; answer?: string | null; error?: string | null; cards?: ActionCard[]; citations?: Citation[]; toolCalls?: unknown[]; usage?: AssistantUsage; items?: JournalItem[] }): void {
  const db = assistantDatabase(ctx);
  db.transaction(() => {
    const updated = db.query("UPDATE assistant_turns SET state=?,answer=?,error=?,cards=?,citations=?,tool_calls=? WHERE id=?")
      .run(input.state, input.answer ?? null, input.error ?? null, JSON.stringify(input.cards ?? []), JSON.stringify(input.citations ?? []), JSON.stringify(input.toolCalls ?? []), turnId);
    // The conversation may have been deleted while the turn ran: its items have no turn to belong to, and usage is still recorded.
    if (updated.changes > 0) for (const item of input.items ?? []) db.query("INSERT OR REPLACE INTO assistant_items(id,turn_id,seq,body) VALUES(?,?,?,?)").run(item.id, turnId, item.seq, JSON.stringify(item));
    if (input.usage) finishUsage(ctx, turnId, input.usage);
    const conv = db.query<{ conversation_id: string }, [string]>("SELECT conversation_id FROM assistant_turns WHERE id=?").get(turnId);
    if (conv) db.query("UPDATE assistant_conversations SET updated_at=? WHERE id=?").run(ctx.now, conv.conversation_id);
  }).immediate();
}

/** Count a turn, or a summary, against the day from the moment it starts. */
export function startUsage(ctx: Ctx, input: { turnId: string; conversationId: string; account: string | null }): void {
  assistantDatabase(ctx).query("INSERT INTO assistant_usage(turn_id,conversation_id,at,account) VALUES(?,?,?,?)").run(input.turnId, input.conversationId, ctx.now, input.account);
}

export function finishUsage(ctx: Ctx, turnId: string, usage: AssistantUsage): void {
  assistantDatabase(ctx).query("UPDATE assistant_usage SET input=?,output=?,cache_read=?,cache_write=?,coverage=? WHERE turn_id=?")
    .run(usage.input, usage.output, usage.cacheRead ?? null, usage.cacheWrite ?? null, usage.coverage, turnId);
}

/** A conversation's summary and the last turn (`seq`) it stands in for, or null when it has none. */
export function readSummary(ctx: Ctx, conversationId: string): { text: string; upto: number } | null {
  const row = assistantDatabase(ctx).query<{ summary: string | null; upto: number | null }, [string]>("SELECT summary,summary_upto AS upto FROM assistant_conversations WHERE id=?").get(conversationId);
  return row?.summary ? { text: row.summary, upto: row.upto ?? 0 } : null;
}

/** What a summary of a conversation would cover, and the state it is based on. */
export interface Unsummarised {
  summary: string | null; upto: number;
  /** Answered turns after `upto`, oldest first. */
  turns: { seq: number; question: string; answer: string; account: string | null }[];
  /** The newest turn of any state: a later one means the conversation moved on. */
  tip: number;
  /** A turn other than the excluded one is being answered, here or in another process. */
  busy: boolean;
}

/** Null when the conversation does not exist. */
export function unsummarised(ctx: Ctx, conversationId: string, excludeTurnId: string | null): Unsummarised | null {
  const db = assistantDatabase(ctx);
  return db.transaction(() => {
    if (!db.query("SELECT 1 FROM assistant_conversations WHERE id=?").get(conversationId)) return null;
    const summary = readSummary(ctx, conversationId), upto = summary?.upto ?? 0;
    return {
      summary: summary?.text ?? null, upto,
      turns: db.query<Unsummarised["turns"][number], [string, number]>("SELECT seq,question,answer,account FROM assistant_turns WHERE conversation_id=? AND seq>? AND state='done' AND answer IS NOT NULL ORDER BY seq").all(conversationId, upto),
      tip: db.query<{ n: number | null }, [string]>("SELECT MAX(seq) AS n FROM assistant_turns WHERE conversation_id=?").get(conversationId)?.n ?? 0,
      busy: !!db.query("SELECT 1 FROM assistant_turns WHERE conversation_id=? AND state='running' AND id IS NOT ?").get(conversationId, excludeTurnId),
    };
  })();
}

/**
 * Store a summary, and with it drop the backend's session and the context figure: both describe the longer history. One
 * statement, and only while the conversation still exists and is as `based` found it. False when it changed nothing.
 */
export function writeSummary(ctx: Ctx, conversationId: string, based: Pick<Unsummarised, "summary" | "upto" | "tip">, next: { text: string; upto: number }): boolean {
  return assistantDatabase(ctx).query(`UPDATE assistant_conversations SET summary=?,summary_upto=?,backend_session=NULL,context=NULL
    WHERE id=? AND summary IS ? AND COALESCE(summary_upto,0)=? AND COALESCE((SELECT MAX(seq) FROM assistant_turns WHERE conversation_id=?),0)=?`)
    .run(next.text, next.upto, conversationId, based.summary, based.upto, conversationId, based.tip).changes > 0;
}

const backendName = (value: string | null): AssistantBackend | null => value === "executor" || value === "pacer" ? value : null;

/** Where a conversation runs. One from before this was recorded takes its newest turn's account, on an unknown backend. Null when it does not exist. */
export function conversationHome(ctx: Ctx, id: string): { account: string | null; backend: AssistantBackend | null } | null {
  const row = assistantDatabase(ctx).query<{ account: string | null; backend: string | null }, [string]>(`SELECT COALESCE(c.account,(SELECT t.account FROM assistant_turns t WHERE t.conversation_id=c.id ORDER BY t.seq DESC LIMIT 1)) AS account, c.backend FROM assistant_conversations c WHERE c.id=?`).get(id);
  return row ? { account: row.account, backend: backendName(row.backend) } : null;
}

/** A backend's resume handle for one conversation, with the account and backend it belongs to. */
export interface BackendSession { handle: string; account: string; backend: AssistantBackend }

/** The stored resume handle of a conversation, or null. A row that does not parse reads as none. */
export function readBackendSession(ctx: Ctx, conversationId: string): BackendSession | null {
  const row = assistantDatabase(ctx).query<{ backend_session: string | null }, [string]>("SELECT backend_session FROM assistant_conversations WHERE id=?").get(conversationId);
  if (!row?.backend_session) return null;
  try {
    const v = JSON.parse(row.backend_session) as Partial<BackendSession>;
    return typeof v.handle === "string" && typeof v.account === "string" && (v.backend === "pacer" || v.backend === "executor") ? { handle: v.handle, account: v.account, backend: v.backend } : null;
  } catch { return null; }
}

/** Store or clear a conversation's resume handle. */
export function writeBackendSession(ctx: Ctx, conversationId: string, value: BackendSession | null): void {
  assistantDatabase(ctx).query("UPDATE assistant_conversations SET backend_session=? WHERE id=?").run(value ? JSON.stringify(value) : null, conversationId);
}

/** The last context figure of a conversation, or null when none was stored or the stored one does not validate. */
export function readConversationContext(ctx: Ctx, conversationId: string): ContextFigure | null {
  return storedContext(assistantDatabase(ctx).query<{ context: string | null }, [string]>("SELECT context FROM assistant_conversations WHERE id=?").get(conversationId)?.context ?? null);
}

/** Store a conversation's last context figure. An estimate never replaces a CLI's own figure; a conversation deleted meanwhile has no row to update. */
export function writeConversationContext(ctx: Ctx, conversationId: string, figure: ContextFigure): void {
  if (figure.estimated && readConversationContext(ctx, conversationId)?.estimated === false) return;
  assistantDatabase(ctx).query("UPDATE assistant_conversations SET context=? WHERE id=?").run(JSON.stringify({ used: figure.used, max: figure.max, estimated: figure.estimated }), conversationId);
}

/** The latest model list `adapter` reported for an account, or none. A list from another CLI (the name was reused) is not this account's. */
export function readAccountModels(ctx: Ctx, account: string, adapter: AskAdapter): AssistantModel[] {
  const row = assistantDatabase(ctx).query<{ models: string }, [string, string]>("SELECT models FROM assistant_models WHERE account=? AND adapter=?").get(account, adapter);
  if (!row) return [];
  try { return cleanModels(JSON.parse(row.models), m => [m.id, m.name]); } catch { return []; }
}

const MODELS_FRESH_S = 24 * 3600;
/** Whether `adapter` reported this account's models within the last day. */
export function freshAccountModels(ctx: Ctx, account: string, adapter: AskAdapter): boolean {
  const at = assistantDatabase(ctx).query<{ at: number }, [string, string]>("SELECT at FROM assistant_models WHERE account=? AND adapter=?").get(account, adapter)?.at;
  return at !== undefined && at <= ctx.now && ctx.now - at < MODELS_FRESH_S;
}

/** Keep the latest reported model list of an account; an empty list leaves the stored one alone. */
export function writeAccountModels(ctx: Ctx, account: string, adapter: AskAdapter, models: AssistantModel[]): void {
  if (!models.length) return;
  assistantDatabase(ctx).query("INSERT INTO assistant_models(account,models,at,adapter) VALUES(?,?,?,?) ON CONFLICT(account) DO UPDATE SET models=excluded.models,at=excluded.at,adapter=excluded.adapter").run(account, JSON.stringify(models), ctx.now, adapter);
}

export function updateCard(ctx: Ctx, turnId: string, cardId: string, patch: Partial<Pick<ActionCard, "state" | "result" | "params" | "summary" | "title" | "editable" | "facts" | "question" | "decidedAt">>): ActionCard {
  const db = assistantDatabase(ctx);
  return db.transaction(() => {
    const row = db.query<{ cards: string }, [string]>("SELECT cards FROM assistant_turns WHERE id=?").get(turnId);
    if (!row) throw new CoreError("not_found", "Unknown turn.");
    const cards = JSON.parse(row.cards) as ActionCard[];
    const at = cards.findIndex(c => c.id === cardId);
    if (at < 0) throw new CoreError("not_found", "Unknown action card.");
    cards[at] = { ...cards[at]!, ...patch };
    db.query("UPDATE assistant_turns SET cards=? WHERE id=?").run(JSON.stringify(cards), turnId);
    return cards[at]!;
  }).immediate();
}

export function getTurn(ctx: Ctx, turnId: string): TurnView | null {
  const db = assistantDatabase(ctx);
  const row = db.query<TurnRow, [string]>("SELECT * FROM assistant_turns WHERE id=?").get(turnId);
  return row ? toView(db, row) : null;
}

export function conversationTurns(ctx: Ctx, id: string): TurnView[] {
  const db = assistantDatabase(ctx);
  if (!db.query("SELECT 1 FROM assistant_conversations WHERE id=?").get(id)) throw new CoreError("not_found", "Unknown conversation.");
  return db.query<TurnRow, [string]>("SELECT * FROM assistant_turns WHERE conversation_id=? ORDER BY seq").all(id).map(r => toView(db, r));
}

export function listConversations(ctx: Ctx, o: { before?: number; limit?: number } = {}): ConversationView[] {
  const db = assistantDatabase(ctx);
  // `account` and `backend` are where the chat runs (see `conversationHome`); `running` is whether an answer is still coming.
  return db.query<{ id: string; title: string; updated_at: number; turns: number; account: string | null; backend: string | null; state: string | null }, [number, number]>(
    `SELECT c.id,c.title,c.updated_at,(SELECT COUNT(*) FROM assistant_turns t WHERE t.conversation_id=c.id) AS turns,
      COALESCE(c.account,(SELECT t.account FROM assistant_turns t WHERE t.conversation_id=c.id ORDER BY t.seq DESC LIMIT 1)) AS account, c.backend,
      (SELECT t.state FROM assistant_turns t WHERE t.conversation_id=c.id ORDER BY t.seq DESC LIMIT 1) AS state
     FROM assistant_conversations c WHERE c.updated_at<? ORDER BY c.updated_at DESC LIMIT ?`)
    .all(o.before ?? Number.MAX_SAFE_INTEGER, Math.min(o.limit ?? 30, 100)).map(r => ({ id: r.id, title: r.title, updatedAt: r.updated_at, turns: r.turns, account: r.account, backend: backendName(r.backend), running: r.state === "running" }));
}

/**
 * Copies a conversation, up to and including `uptoTurnId`, into a new one titled "<title> (copy)": its turns and journal
 * items under new ids, and nothing else. No backend session (the copy starts a fresh one), no usage rows (a copy is not a
 * question asked), no running turn, no proposal still waiting for an answer, so none waits in two chats, and no
 * context figure (it describes a session the copy does not have). The summary comes along only when every turn it stands
 * in for does: turns keep their `seq`, so `summary_upto` needs no change. Otherwise the copy sends its turns in full.
 */
export function forkConversation(ctx: Ctx, id: string, uptoTurnId?: string): { conversationId: string } {
  const db = assistantDatabase(ctx);
  return db.transaction(() => {
    const source = db.query<{ title: string; account: string | null; backend: string | null; summary: string | null; upto: number | null }, [string]>("SELECT title,account,backend,summary,summary_upto AS upto FROM assistant_conversations WHERE id=?").get(id);
    if (!source) throw new CoreError("not_found", "Unknown conversation.");
    let upto = Number.MAX_SAFE_INTEGER;
    if (uptoTurnId !== undefined) {
      const at = db.query<{ seq: number }, [string, string]>("SELECT seq FROM assistant_turns WHERE id=? AND conversation_id=?").get(uptoTurnId, id);
      if (!at) throw new CoreError("not_found", "Unknown turn.");
      upto = at.seq;
    }
    const conversationId = `conv-${randomUUID().slice(0, 12)}`;
    const summarised = !!source.summary && (source.upto ?? 0) <= upto;
    db.query("INSERT INTO assistant_conversations(id,title,created_at,updated_at,account,backend,summary,summary_upto) VALUES(?,?,?,?,?,?,?,?)").run(conversationId, `${source.title} (copy)`, ctx.now, ctx.now, source.account, source.backend, summarised ? source.summary : null, summarised ? source.upto : null);
    const turns = db.query<TurnRow, [string, number]>("SELECT * FROM assistant_turns WHERE conversation_id=? AND seq<=? AND state!='running' ORDER BY seq").all(id, upto);
    for (const turn of turns) {
      const turnId = `turn-${randomUUID().slice(0, 12)}`;
      // A proposal still open (pending or stale) stays with the original, with its item. A link card runs nothing: it is copied.
      const cards = (JSON.parse(turn.cards) as ActionCard[]).filter(card => card.op === "navigate" || card.state !== "pending" && card.state !== "stale");
      db.query("INSERT INTO assistant_turns(id,conversation_id,seq,at,question,answer,state,error,account,scope,tool_calls,cards,citations) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .run(turnId, conversationId, turn.seq, turn.at, turn.question, turn.answer, turn.state, turn.error, turn.account, turn.scope, turn.tool_calls, JSON.stringify(cards), turn.citations);
      const kept = new Set(cards.map(card => card.id));
      for (const row of db.query<{ seq: number; body: string }, [string]>("SELECT seq,body FROM assistant_items WHERE turn_id=? ORDER BY seq").all(turn.id)) {
        const item = JSON.parse(row.body) as JournalItem;
        if (item.kind === "proposal" && !kept.has(item.cardId)) continue;
        // Item ids embed their turn's id (`<turnId>:q`): the copy's carry the new one.
        const itemId = item.id.startsWith(`${turn.id}:`) ? `${turnId}${item.id.slice(turn.id.length)}` : `${turnId}:${item.id}`;
        db.query("INSERT INTO assistant_items(id,turn_id,seq,body) VALUES(?,?,?,?)").run(itemId, turnId, row.seq, JSON.stringify({ ...item, id: itemId, turnId }));
      }
    }
    return { conversationId };
  }).immediate();
}

/**
 * The conversation window sent to the backend: of the turns its summary does not stand in for, the last 20 or 24 KiB,
 * whichever is smaller. With a summary it is the last 19, because the summary is sent ahead of them. Every turn stays here.
 */
export function conversationWindow(ctx: Ctx, conversationId: string, excludeTurnId: string): { question: string; answer: string }[] {
  const db = assistantDatabase(ctx);
  const summary = readSummary(ctx, conversationId);
  const rows = db.query<{ question: string; answer: string | null }, [string, string, number, number]>("SELECT question,answer FROM assistant_turns WHERE conversation_id=? AND id!=? AND seq>? AND state='done' AND answer IS NOT NULL ORDER BY seq DESC LIMIT ?").all(conversationId, excludeTurnId, summary?.upto ?? 0, summary ? 19 : 20);
  const out: { question: string; answer: string }[] = [];
  let bytes = 0;
  for (const r of rows) {
    bytes += Buffer.byteLength(r.question) + Buffer.byteLength(r.answer ?? "");
    if (bytes > 24 * 1024) break;
    out.unshift({ question: r.question, answer: r.answer ?? "" });
  }
  return out;
}

/** Deletes text only: usage rows stay so budget figures do not change. */
export function deleteConversations(ctx: Ctx, id?: string): { deleted: number } {
  const db = assistantDatabase(ctx);
  return db.transaction(() => {
    if (id) {
      if (!db.query("SELECT 1 FROM assistant_conversations WHERE id=?").get(id)) throw new CoreError("not_found", "Unknown conversation.");
      db.query("DELETE FROM assistant_turns WHERE conversation_id=?").run(id);
      return { deleted: db.query("DELETE FROM assistant_conversations WHERE id=?").run(id).changes };
    }
    db.query("DELETE FROM assistant_turns").run();
    return { deleted: db.query("DELETE FROM assistant_conversations").run().changes };
  }).immediate();
}
/** Deleted text can linger in WAL frames until a checkpoint; truncate so it does not. */
export function checkpoint(ctx: Ctx): void {
  try { assistantDatabase(ctx).run("PRAGMA wal_checkpoint(TRUNCATE)"); } catch { /* another connection holds the log; the next write retries */ }
}

export function enforceRetention(ctx: Ctx, retention: AssistantRetention = readSettings(ctx).retention): { deleted: number } {
  const db = assistantDatabase(ctx);
  return db.transaction(() => {
    const old = db.query<{ id: string }, [number]>("SELECT id FROM assistant_conversations WHERE updated_at<?").all(ctx.now - retention.days * 86400).map(r => r.id);
    const overflow = db.query<{ id: string }, [number]>("SELECT id FROM assistant_conversations ORDER BY updated_at DESC LIMIT -1 OFFSET ?").all(retention.conversations).map(r => r.id);
    const ids = [...new Set([...old, ...overflow])];
    for (const id of ids) { db.query("DELETE FROM assistant_turns WHERE conversation_id=?").run(id); db.query("DELETE FROM assistant_conversations WHERE id=?").run(id); }
    return { deleted: ids.length };
  }).immediate();
}

/** Turns started since local midnight, for the daily cap. */
export function turnsToday(ctx: Ctx): number {
  const midnight = new Date(ctx.now * 1000); midnight.setHours(0, 0, 0, 0);
  return assistantDatabase(ctx).query<{ n: number }, [number]>("SELECT COUNT(*) AS n FROM assistant_usage WHERE at>=?").get(midnight.getTime() / 1000)?.n ?? 0;
}

export function usageToday(ctx: Ctx): { turns: number; input: number; output: number } {
  const midnight = new Date(ctx.now * 1000); midnight.setHours(0, 0, 0, 0);
  const r = assistantDatabase(ctx).query<{ n: number; i: number | null; o: number | null }, [number]>("SELECT COUNT(*) AS n,SUM(input) AS i,SUM(output) AS o FROM assistant_usage WHERE at>=?").get(midnight.getTime() / 1000);
  return { turns: r?.n ?? 0, input: r?.i ?? 0, output: r?.o ?? 0 };
}

/** A turn left `running` by a restart cannot finish. Settle it so History never shows an answer that will not come. */
export function settleInterruptedTurns(ctx: Ctx, activeTurnId: string | null, olderThanS = 300): number {
  return assistantDatabase(ctx).query("UPDATE assistant_turns SET state='error',error='The service restarted before this answer finished.' WHERE state='running' AND at<? AND id IS NOT ?")
    .run(ctx.now - olderThanS, activeTurnId).changes;
}
