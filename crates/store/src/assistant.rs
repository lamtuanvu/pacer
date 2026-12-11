//! Assistant settings and history tables shared with `src/assistant/store.ts`.
//!
//! Values cross as Bun's SQLite binding returns them, and stored JSON parses with
//! `JSON.parse` key order (array-index keys first).
use crate::{StoreError, TaskStore};
pub use rusqlite::Connection;
use rusqlite::{
    OptionalExtension, Row, Transaction, TransactionBehavior, params, types::Value as SqlValue,
};
use serde_json::{Map, Value, json};

pub mod grants;
pub mod tool_lines;
pub mod turns;

type Result<T> = std::result::Result<T, StoreError>;

const SCHEMA: &str = "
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
  ";

/// One integer setting: `z.number().int().min(min).max(max).default(default)`.
pub struct Field {
    pub name: &'static str,
    pub min: i64,
    pub max: i64,
    pub default: i64,
}
const fn field(name: &'static str, min: i64, max: i64, default: i64) -> Field {
    Field {
        name,
        min,
        max,
        default,
    }
}
/// `assistantLimitsSchema`, in schema key order.
pub const LIMITS: [Field; 5] = [
    field("maxInputTokens", 1000, 200_000, 32_000),
    field("maxOutputTokens", 100, 32_000, 8_000),
    field("maxToolRounds", 0, 6, 6),
    field("turnsPerDay", 1, 1000, 50),
    field("deadlineMs", 1000, 120_000, 120_000),
];
/// `retentionSchema`, in schema key order.
pub const RETENTION: [Field; 2] = [
    field("days", 1, 365, 30),
    field("conversations", 1, 1000, 200),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub runner: Option<String>,
    pub account: Option<String>,
    /// `pacer` unless the stored row names `executor`; a row written before the column exists reads as `pacer`.
    pub backend: String,
    /// The model chosen for this account; `None` leaves it to the account.
    pub model: Option<String>,
    pub limits: Vec<i64>,
    pub retention: Vec<i64>,
    pub rev: i64,
}
impl Settings {
    fn defaults() -> Self {
        Self {
            runner: None,
            account: None,
            backend: "pacer".to_owned(),
            model: None,
            limits: LIMITS.iter().map(|f| f.default).collect(),
            retention: RETENTION.iter().map(|f| f.default).collect(),
            rev: 1,
        }
    }
    pub fn limit(&self, name: &str) -> i64 {
        LIMITS
            .iter()
            .position(|f| f.name == name)
            .map_or(0, |i| self.limits[i])
    }
    pub fn retention(&self, name: &str) -> i64 {
        RETENTION
            .iter()
            .position(|f| f.name == name)
            .map_or(0, |i| self.retention[i])
    }
    pub fn limits_json(&self) -> Value {
        fields_json(&LIMITS, &self.limits)
    }
    pub fn retention_json(&self) -> Value {
        fields_json(&RETENTION, &self.retention)
    }
    /// `AssistantSettings` as `readSettings` returns it.
    pub fn to_json(&self) -> Value {
        json!({"runner":self.runner,"account":self.account,"backend":self.backend,"model":self.model,"limits":self.limits_json(),"retention":self.retention_json(),"rev":self.rev})
    }
}

fn fields_json(fields: &[Field], values: &[i64]) -> Value {
    Value::Object(
        fields
            .iter()
            .zip(values)
            .map(|(f, v)| (f.name.to_owned(), json!(v)))
            .collect(),
    )
}

/// `schema.parse(JSON.parse(text))`; `None` where TypeScript throws.
fn stored_fields(text: &str, fields: &[Field]) -> Option<Vec<i64>> {
    let value: Value = serde_json::from_str(text).ok()?;
    let map = value.as_object()?;
    fields
        .iter()
        .map(|f| match map.get(f.name) {
            None => Some(f.default),
            Some(v) => {
                let n = v.as_f64()?;
                (n.fract() == 0.0 && n >= f.min as f64 && n <= f.max as f64).then_some(n as i64)
            }
        })
        .collect()
}

/// The value Bun's SQLite binding returns for a stored column.
pub fn sql_json(value: SqlValue) -> Value {
    match value {
        SqlValue::Null => Value::Null,
        SqlValue::Integer(n) => json!(n),
        SqlValue::Real(n) => js_number(n),
        SqlValue::Text(s) => json!(s),
        SqlValue::Blob(b) => json!(b),
    }
}

fn js_number(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n >= i64::MIN as f64 && n < i64::MAX as f64 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

fn array_index(key: &str) -> Option<u32> {
    key.parse::<u32>()
        .ok()
        .filter(|n| *n < u32::MAX && n.to_string() == key)
}

/// `JSON.parse` own-key order: array-index keys ascending, then insertion order.
fn js_order(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(js_order).collect()),
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> =
                map.into_iter().map(|(k, v)| (k, js_order(v))).collect();
            if entries.iter().any(|(k, _)| array_index(k).is_some()) {
                entries.sort_by_key(|(k, _)| array_index(k).map_or((1, 0), |n| (0, n)));
            }
            Value::Object(entries.into_iter().collect())
        }
        other => other,
    }
}

pub fn js_parse(text: &str) -> Result<Value> {
    Ok(js_order(serde_json::from_str(text)?))
}

/// `assistantDatabase`: the shared task database with the assistant tables.
pub fn database(store: &mut TaskStore) -> Result<&Connection> {
    let db = store.connection()?;
    db.execute_batch("PRAGMA secure_delete = ON")?;
    db.execute_batch(SCHEMA)?;
    // A store written before `backend` gained it at the end; the column is nullable and reads as `pacer`.
    let mut probe = db.prepare("PRAGMA table_info(assistant_settings)")?;
    let columns = probe
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !columns.iter().any(|column| column == "backend") {
        db.execute_batch("ALTER TABLE assistant_settings ADD COLUMN backend TEXT")?;
    }
    if !columns.iter().any(|column| column == "model") {
        db.execute_batch("ALTER TABLE assistant_settings ADD COLUMN model TEXT")?;
    }
    // The backend's resume handle per conversation (spec §6), added the same way TypeScript adds it.
    let mut probe = db.prepare("PRAGMA table_info(assistant_conversations)")?;
    let columns = probe
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !columns.iter().any(|column| column == "backend_session") {
        db.execute_batch("ALTER TABLE assistant_conversations ADD COLUMN backend_session TEXT")?;
    }
    // The last context figure of a conversation, added the same way TypeScript adds it.
    if !columns.iter().any(|column| column == "context") {
        db.execute_batch("ALTER TABLE assistant_conversations ADD COLUMN context TEXT")?;
    }
    // The summary that stands in for a conversation's turns up to `summary_upto`, added the same way TypeScript adds it.
    if !columns.iter().any(|column| column == "summary") {
        db.execute_batch("ALTER TABLE assistant_conversations ADD COLUMN summary TEXT")?;
    }
    if !columns.iter().any(|column| column == "summary_upto") {
        db.execute_batch("ALTER TABLE assistant_conversations ADD COLUMN summary_upto INTEGER")?;
    }
    // Where a conversation runs, recorded when it starts; added the same way TypeScript adds it.
    for column in ["account", "backend"] {
        if !columns.iter().any(|c| c == column) {
            db.execute_batch(&format!(
                "ALTER TABLE assistant_conversations ADD COLUMN {column} TEXT"
            ))?;
        }
    }
    // The process that owns a running turn (S6.A1), so a turn whose owner is gone can be settled.
    // Nullable: TypeScript never writes it, and a null reads as an owner nothing can check.
    let mut probe = db.prepare("PRAGMA table_info(assistant_turns)")?;
    let columns = probe
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !columns.iter().any(|column| column == "pid") {
        db.execute_batch("ALTER TABLE assistant_turns ADD COLUMN pid INTEGER")?;
    }
    // That process's start identity (S6.A3): a pid alone can be recycled, so it never proves an owner alive.
    if !columns.iter().any(|column| column == "pid_start") {
        db.execute_batch("ALTER TABLE assistant_turns ADD COLUMN pid_start TEXT")?;
    }
    // Which CLI reported an account's models, added the same way TypeScript adds it.
    let mut probe = db.prepare("PRAGMA table_info(assistant_models)")?;
    let columns = probe
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !columns.iter().any(|column| column == "adapter") {
        db.execute_batch("ALTER TABLE assistant_models ADD COLUMN adapter TEXT")?;
    }
    db.execute_batch("PRAGMA foreign_keys = ON")?;
    Ok(db)
}

/// `readSettings`; `None` when the stored row fails the TypeScript schemas.
pub fn read_settings(db: &Connection) -> Result<Option<Settings>> {
    let row = db
        .query_row(
            "SELECT runner,account,backend,limits,retention,rev,model FROM assistant_settings WHERE id=1",
            [],
            |r| {
                Ok((
                    r.get::<_, SqlValue>(0)?,
                    r.get::<_, SqlValue>(1)?,
                    r.get::<_, SqlValue>(2)?,
                    r.get::<_, SqlValue>(3)?,
                    r.get::<_, SqlValue>(4)?,
                    r.get::<_, SqlValue>(5)?,
                    r.get::<_, SqlValue>(6)?,
                ))
            },
        )
        .optional()?;
    let Some((runner, account, backend, limits, retention, rev, model)) = row else {
        return Ok(Some(Settings::defaults()));
    };
    let text = |v: SqlValue| match v {
        SqlValue::Null => Some(None),
        SqlValue::Text(s) => Some(Some(s)),
        _ => None,
    };
    let fields = |v: SqlValue, fields: &[Field]| match v {
        SqlValue::Text(s) => stored_fields(&s, fields),
        _ => None,
    };
    let rev = match rev {
        SqlValue::Integer(n) => Some(n),
        _ => None,
    };
    Ok((|| {
        Some(Settings {
            runner: text(runner)?,
            account: text(account)?,
            backend: backend_name(backend),
            model: text(model)?,
            limits: fields(limits, &LIMITS)?,
            retention: fields(retention, &RETENTION)?,
            rev: rev?,
        })
    })())
}

/// `row.backend === "executor" ? "executor" : "pacer"`.
fn backend_name(value: SqlValue) -> String {
    match value {
        SqlValue::Text(name) if name == "executor" => name,
        _ => "pacer".to_owned(),
    }
}

pub enum SettingsWrite {
    Saved(Settings),
    Conflict(i64),
    Unusable,
}

/// What `writeSettings` is given.
#[derive(Default)]
pub struct SettingsChange {
    /// Absent keeps the runner while the account stays; `Some(None)` clears it.
    pub runner: Option<Option<String>>,
    /// Absent keeps the account; `Some(None)` turns the assistant off.
    pub account: Option<Option<String>>,
    /// Absent keeps the stored choice, so an older client's save never moves a turn to another backend.
    pub backend: Option<String>,
    /// Absent keeps the model while the account, backend and runner stay; `Some(None)` clears it.
    pub model: Option<Option<String>>,
    /// In `LIMITS` order; an absent field keeps its value.
    pub limits: Option<Vec<Option<i64>>>,
    /// In `RETENTION` order; an absent field keeps its value.
    pub retention: Option<Vec<Option<i64>>>,
    pub expect_rev: i64,
}

impl SettingsChange {
    /// `savedPlace`: the account, backend and runner after this change.
    pub fn place(&self, current: &Settings) -> (Option<String>, String, Option<String>) {
        let account = self
            .account
            .clone()
            .unwrap_or_else(|| current.account.clone());
        let kept = || {
            current
                .runner
                .clone()
                .filter(|_| account == current.account)
        };
        let runner = self.runner.clone().unwrap_or_else(kept);
        let backend = self.backend.as_ref().unwrap_or(&current.backend).clone();
        (account, backend, runner)
    }
}

/// `{ ...stored, ...patch }` over one list of fields.
fn patched(stored: Vec<i64>, patch: Option<Vec<Option<i64>>>) -> Vec<i64> {
    let patch = patch.unwrap_or_default();
    stored
        .into_iter()
        .enumerate()
        .map(|(i, value)| patch.get(i).copied().flatten().unwrap_or(value))
        .collect()
}

/// `writeSettings`.
pub fn write_settings(db: &Connection, change: SettingsChange) -> Result<SettingsWrite> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let Some(current) = read_settings(&tx)? else {
        return Ok(SettingsWrite::Unusable);
    };
    if current.rev != change.expect_rev {
        return Ok(SettingsWrite::Conflict(current.rev));
    }
    let (account, backend, runner) = change.place(&current);
    let moved =
        account != current.account || backend != current.backend || runner != current.runner;
    let next = Settings {
        runner,
        account,
        backend,
        // A model belongs to where it was chosen.
        model: change
            .model
            .unwrap_or(if moved { None } else { current.model }),
        limits: patched(current.limits, change.limits),
        retention: patched(current.retention, change.retention),
        rev: current.rev + 1,
    };
    tx.execute("INSERT INTO assistant_settings(id,runner,account,backend,limits,retention,rev,model) VALUES(1,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET runner=excluded.runner,account=excluded.account,backend=excluded.backend,limits=excluded.limits,retention=excluded.retention,rev=excluded.rev,model=excluded.model",
        params![next.runner, next.account, next.backend, next.limits_json().to_string(), next.retention_json().to_string(), next.rev, next.model])?;
    tx.commit()?;
    Ok(SettingsWrite::Saved(next))
}

/// `enforceRetention`: conversations past their period or over the count.
pub fn enforce_retention(
    db: &Connection,
    now: f64,
    days: i64,
    conversations: i64,
) -> Result<usize> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let mut ids: Vec<String> = Vec::new();
    for (sql, bound) in [
        (
            "SELECT id FROM assistant_conversations WHERE updated_at<?",
            js_bound(now - (days * 86400) as f64),
        ),
        (
            "SELECT id FROM assistant_conversations ORDER BY updated_at DESC LIMIT -1 OFFSET ?",
            SqlValue::Integer(conversations),
        ),
    ] {
        let mut stmt = tx.prepare(sql)?;
        for id in stmt.query_map([bound], |r| r.get::<_, String>(0))? {
            let id = id?;
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    for id in &ids {
        tx.execute("DELETE FROM assistant_turns WHERE conversation_id=?", [id])?;
        tx.execute("DELETE FROM assistant_conversations WHERE id=?", [id])?;
    }
    tx.commit()?;
    Ok(ids.len())
}

/// How long a turn may stay `running` before it is settled, whatever its owner. The turn engine ends every turn
/// well before this, so a turn this old cannot finish.
pub const INTERRUPTED_AFTER_S: f64 = 300.0;
/// What a settled turn says. One sentence, and it names why.
pub const INTERRUPTED: &str = "The answer was interrupted: the service stopped before it finished.";

/// A running turn: its id, owner pid and start identity, and when it started.
type Running = (String, Option<i64>, Option<String>, f64);

fn running(db: &Connection) -> Result<Vec<Running>> {
    let mut stmt = db.prepare(
        "SELECT id,pid,pid_start,at FROM assistant_turns WHERE state='running' ORDER BY at",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// A turn left `running` that cannot finish, settled as `error` with [`INTERRUPTED`] (which frees its slot): one
/// whose recorded owner (pid and start identity, see [`turns::Owner`]) is gone, at once; any other once it is older
/// than `older_than` seconds. `alive` is asked only with a full identity, never with a pid alone. Returns the
/// settled turn ids. Each settled turn's `pag_` grants are revoked in the same transaction.
pub fn settle_interrupted(
    db: &Connection,
    now: f64,
    older_than: f64,
    alive: impl Fn(i64, &str) -> bool,
) -> Result<Vec<String>> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let mut settled = Vec::new();
    for (id, pid, start, at) in running(&tx)? {
        if turns::holds_slot(pid, start.as_deref(), at, now, older_than, &alive) {
            continue;
        }
        tx.execute(
            "UPDATE assistant_turns SET state='error',error=? WHERE id=? AND state='running'",
            params![INTERRUPTED, id],
        )?;
        // A turn that ended this way never closed its tools: its grants die with it, not at their expiry.
        grants::revoke(&tx, &id)?;
        settled.push(id);
    }
    tx.commit()?;
    Ok(settled)
}

/// The turn that holds the home's one live slot: `running`, younger than `older_than`, and not owned by a
/// process that is gone. A turn whose owner is gone holds nothing, even before it is settled.
pub fn live_turn(
    db: &Connection,
    now: f64,
    older_than: f64,
    alive: impl Fn(i64, &str) -> bool,
) -> Result<Option<String>> {
    Ok(running(db)?
        .into_iter()
        .find(|(_, pid, start, at)| {
            turns::holds_slot(*pid, start.as_deref(), *at, now, older_than, &alive)
        })
        .map(|(id, ..)| id))
}

/// The stored model list text `adapter` last reported for `account` (`readAccountModels` parses and cleans it).
pub fn account_models(db: &Connection, account: &str, adapter: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT models FROM assistant_models WHERE account=? AND adapter=?",
            [account, adapter],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
}

/// Every conversation id, for pruning the directories of conversations that are gone.
pub fn conversation_ids(db: &Connection) -> Result<Vec<String>> {
    let mut stmt = db.prepare("SELECT id FROM assistant_conversations")?;
    let ids = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ids)
}

/// Deleted text can linger in WAL frames until a checkpoint; a busy log retries on the next write.
pub fn checkpoint(db: &Connection) {
    let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
}

/// `listConversations`: newest first, before an `updated_at` bound, with the account and backend it runs on
/// (the newest turn's account, on an unknown backend, when that was not recorded) and whether a turn is running.
pub fn conversations(db: &Connection, before: f64, limit: i64) -> Result<Vec<Value>> {
    let mut stmt = db.prepare("SELECT c.id,c.title,c.updated_at,(SELECT COUNT(*) FROM assistant_turns t WHERE t.conversation_id=c.id) AS turns,
      COALESCE(c.account,(SELECT t.account FROM assistant_turns t WHERE t.conversation_id=c.id ORDER BY t.seq DESC LIMIT 1)) AS account,
      (SELECT t.state FROM assistant_turns t WHERE t.conversation_id=c.id ORDER BY t.seq DESC LIMIT 1) AS state, c.backend
     FROM assistant_conversations c WHERE c.updated_at<? ORDER BY c.updated_at DESC LIMIT ?")?;
    let rows = stmt
        .query_map(params![js_bound(before), limit], |r| {
            let state: Option<String> = r.get(5)?;
            let backend: Option<String> = r.get(6)?;
            let backend = backend.filter(|b| b == "pacer" || b == "executor");
            Ok(json!({"id":sql_json(r.get(0)?),"title":sql_json(r.get(1)?),"updatedAt":sql_json(r.get(2)?),"turns":sql_json(r.get(3)?),"account":sql_json(r.get(4)?),"backend":backend,"running":state.as_deref()==Some("running")}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

const TURN: &str = "SELECT id,conversation_id,at,question,answer,state,error,account,scope,cards,citations,tool_calls FROM assistant_turns";

fn usage(db: &Connection, id: &Value) -> Result<Value> {
    let Some(id) = id.as_str() else {
        return Ok(Value::Null);
    };
    let row = db
        .query_row(
            "SELECT input,output,cache_read,cache_write,coverage FROM assistant_usage WHERE turn_id=?",
            [id],
            |r| {
                let mut out = Map::new();
                out.insert("input".into(), sql_json(r.get(0)?));
                out.insert("output".into(), sql_json(r.get(1)?));
                out.insert("coverage".into(), sql_json(r.get(4)?));
                for (i, key) in [(2, "cacheRead"), (3, "cacheWrite")] {
                    let value = sql_json(r.get(i)?);
                    if !value.is_null() {
                        out.insert(key.into(), value);
                    }
                }
                Ok(Value::Object(out))
            },
        )
        .optional()?;
    Ok(row.unwrap_or(Value::Null))
}

fn raw_turn(r: &Row<'_>) -> rusqlite::Result<Vec<Value>> {
    (0..12)
        .map(|i| r.get::<_, SqlValue>(i).map(sql_json))
        .collect()
}

/// `itemsOf`: the stored journal items in `seq` order, or, for a turn stored before items
/// existed, a question, one done tool line per named `tool_calls` entry, and an answer
/// unless the turn is still running.
fn items(db: &Connection, row: &[Value]) -> Result<Value> {
    let id = row[0].as_str().unwrap_or("");
    let mut stmt = db.prepare("SELECT body FROM assistant_items WHERE turn_id=? ORDER BY seq")?;
    let bodies = stmt
        .query_map([id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !bodies.is_empty() {
        return bodies
            .iter()
            .map(|body| js_parse(body))
            .collect::<Result<Vec<_>>>()
            .map(Value::Array);
    }
    let mut out = vec![
        json!({"id":format!("{id}:q"),"turnId":id,"seq":1,"rev":1,"kind":"question","text":row[3]}),
    ];
    let calls = js_parse(row[11].as_str().unwrap_or("[]")).unwrap_or(Value::Null);
    for call in calls.as_array().into_iter().flatten() {
        let Some(name) = call.get("name").and_then(Value::as_str) else {
            continue;
        };
        let n = out.len();
        let (category, verb, target) = tool_lines::tool_line(name);
        out.push(json!({"id":format!("{id}:t{n}"),"turnId":id,"seq":n+1,"rev":1,"kind":"tool","name":name,"category":category,"verb":verb,"target":target,"state":"done","ms":null,"output":null,"truncated":false}));
    }
    if row[5].as_str() != Some("running") {
        let answer = if row[4].is_null() {
            json!("")
        } else {
            row[4].clone()
        };
        out.push(json!({"id":format!("{id}:a"),"turnId":id,"seq":out.len()+1,"rev":1,"kind":"answer","text":answer,"state":row[5]}));
    }
    Ok(Value::Array(out))
}

/// `toView`: the turn, its usage and its parsed cards, citations and scope.
fn turn_view(db: &Connection, row: Vec<Value>) -> Result<Value> {
    let parse = |v: &Value| js_parse(v.as_str().unwrap_or("null"));
    let mut out = Map::new();
    for (key, value) in [
        "id",
        "conversationId",
        "at",
        "question",
        "answer",
        "state",
        "error",
        "account",
    ]
    .into_iter()
    .zip(&row)
    {
        out.insert(key.into(), value.clone());
    }
    out.insert("usage".into(), usage(db, &row[0])?);
    out.insert("cards".into(), parse(&row[9])?);
    out.insert("citations".into(), parse(&row[10])?);
    out.insert("scope".into(), parse(&row[8])?);
    out.insert("items".into(), items(db, &row)?);
    Ok(Value::Object(out))
}

/// `getTurn`.
pub fn turn(db: &Connection, id: &str) -> Result<Option<Value>> {
    let row = db
        .query_row(&format!("{TURN} WHERE id=?"), [id], raw_turn)
        .optional()?;
    row.map(|row| turn_view(db, row)).transpose()
}

fn has_conversation(db: &Connection, id: &str) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT 1 FROM assistant_conversations WHERE id=?",
            [id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// `conversationTurns`; `None` for an unknown conversation.
pub fn conversation_turns(db: &Connection, id: &str) -> Result<Option<Vec<Value>>> {
    if !has_conversation(db, id)? {
        return Ok(None);
    }
    let mut stmt = db.prepare(&format!("{TURN} WHERE conversation_id=? ORDER BY seq"))?;
    let rows = stmt
        .query_map([id], raw_turn)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|row| turn_view(db, row))
        .collect::<Result<Vec<_>>>()
        .map(Some)
}

/// `!!readSummary`.
pub fn conversation_summarised(db: &Connection, id: &str) -> Result<bool> {
    let found = db
        .query_row(
            "SELECT COALESCE(summary,'')<>'' FROM assistant_conversations WHERE id=?",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.unwrap_or(false))
}

/// The largest window a stored figure may name (`MAX_TOKENS` in `src/assistant/reported.ts`).
const MAX_CONTEXT_TOKENS: f64 = 100_000_000.0;

/// `readConversationContext`: the last `{used,max,estimated}` figure of a conversation, or null when none
/// was stored or the stored one does not validate (finite, `used >= 0`, `0 < max <= 1e8` once rounded; `used` capped at `max`).
pub fn conversation_context(db: &Connection, id: &str) -> Result<Value> {
    let stored = db
        .query_row(
            "SELECT context FROM assistant_conversations WHERE id=?",
            [id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let Some(Ok(figure)) = stored.map(|text| serde_json::from_str::<Value>(&text)) else {
        return Ok(Value::Null);
    };
    let (Some(used), Some(max)) = (figure["used"].as_f64(), figure["max"].as_f64()) else {
        return Ok(Value::Null);
    };
    // JavaScript's `Math.round` rounds halves up; the window is checked after rounding, as TypeScript checks it.
    let round = |n: f64| (n + 0.5).floor();
    let window = round(max);
    if !used.is_finite()
        || !max.is_finite()
        || used < 0.0
        || window <= 0.0
        || window > MAX_CONTEXT_TOKENS
    {
        return Ok(Value::Null);
    }
    Ok(json!({
        "used": round(used).min(window) as i64,
        "max": window as i64,
        "estimated": figure["estimated"] == Value::Bool(true),
    }))
}

/// `deleteConversations`: text only, usage rows stay; `None` for an unknown conversation.
pub fn delete_conversations(db: &Connection, id: Option<&str>) -> Result<Option<usize>> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let deleted = match id {
        Some(id) => {
            if !has_conversation(&tx, id)? {
                return Ok(None);
            }
            tx.execute("DELETE FROM assistant_turns WHERE conversation_id=?", [id])?;
            tx.execute("DELETE FROM assistant_conversations WHERE id=?", [id])?
        }
        None => {
            tx.execute("DELETE FROM assistant_turns", [])?;
            tx.execute("DELETE FROM assistant_conversations", [])?
        }
    };
    tx.commit()?;
    Ok(Some(deleted))
}

/// What `fork_conversation` did.
pub enum Fork {
    UnknownConversation,
    UnknownTurn,
    Forked(String),
}

/// `randomUUID().slice(0, 12)`: eight hex digits, a hyphen and three more.
fn short_id() -> String {
    format!(
        "{:08x}-{:03x}",
        rand::random::<u32>(),
        rand::random::<u16>() & 0xfff
    )
}

/// `forkConversation`: copy a conversation, up to and including `upto`, into a new one titled
/// "<title> (copy)". Turns and journal items get new ids; there is no backend session, no usage, no
/// running turn, no context figure and no proposal still waiting for an answer (pending or stale), with its
/// item. The summary comes along only when every turn it stands in for does.
pub fn fork_conversation(
    db: &Connection,
    id: &str,
    upto: Option<&str>,
    now: f64,
    stringify: impl Fn(&Value) -> String,
) -> Result<Fork> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let Some((title, account, backend, summary, summary_upto)) = tx
        .query_row(
            "SELECT title,account,backend,summary,summary_upto FROM assistant_conversations WHERE id=?",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(Fork::UnknownConversation);
    };
    let mut last = i64::MAX;
    if let Some(turn) = upto {
        match tx
            .query_row(
                "SELECT seq FROM assistant_turns WHERE id=? AND conversation_id=?",
                [turn, id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            Some(seq) => last = seq,
            None => return Ok(Fork::UnknownTurn),
        }
    }
    let conversation = format!("conv-{}", short_id());
    let summary = summary.filter(|s| !s.is_empty() && summary_upto.unwrap_or(0) <= last);
    tx.execute(
        "INSERT INTO assistant_conversations(id,title,created_at,updated_at,account,backend,summary,summary_upto) VALUES(?,?,?,?,?,?,?,?)",
        params![
            conversation,
            format!("{title} (copy)"),
            js_bound(now),
            js_bound(now),
            account,
            backend,
            summary,
            summary_upto.filter(|_| summary.is_some())
        ],
    )?;
    let mut stmt = tx.prepare("SELECT id,seq,at,question,answer,state,error,account,scope,tool_calls,cards,citations FROM assistant_turns WHERE conversation_id=? AND seq<=? AND state!='running' ORDER BY seq")?;
    let turns = stmt
        .query_map(params![id, last], |r| {
            (0..12)
                .map(|i| r.get::<_, SqlValue>(i))
                .collect::<rusqlite::Result<Vec<_>>>()
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for row in turns {
        let SqlValue::Text(old) = &row[0] else {
            continue;
        };
        let turn = format!("turn-{}", short_id());
        let mut cards = js_parse(match &row[10] {
            SqlValue::Text(text) => text,
            _ => "[]",
        })?;
        if let Some(list) = cards.as_array_mut() {
            list.retain(|card| {
                // A link card runs nothing, so it is not a proposal.
                card.get("op").and_then(Value::as_str) == Some("navigate")
                    || !matches!(
                        card.get("state").and_then(Value::as_str),
                        Some("pending" | "stale")
                    )
            });
        }
        let kept: Vec<String> = cards
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|card| card.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let mut values = row.clone();
        values[0] = SqlValue::Text(turn.clone());
        values[10] = SqlValue::Text(stringify(&cards));
        // id, conversation, then the stored columns after `id`.
        let mut args = vec![values[0].clone(), SqlValue::Text(conversation.clone())];
        args.extend(values[1..].iter().cloned());
        tx.execute(
            "INSERT INTO assistant_turns(id,conversation_id,seq,at,question,answer,state,error,account,scope,tool_calls,cards,citations) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params_from_iter(args),
        )?;
        let mut items =
            tx.prepare("SELECT seq,body FROM assistant_items WHERE turn_id=? ORDER BY seq")?;
        let bodies = items
            .query_map([old], |r| {
                Ok((r.get::<_, SqlValue>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (seq, body) in bodies {
            let mut item = js_parse(&body)?;
            if item.get("kind").and_then(Value::as_str) == Some("proposal")
                && !item
                    .get("cardId")
                    .and_then(Value::as_str)
                    .is_some_and(|card| kept.iter().any(|k| k == card))
            {
                continue;
            }
            let item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
            let item_id = match item_id.strip_prefix(&format!("{old}:")) {
                Some(rest) => format!("{turn}:{rest}"),
                None => format!("{turn}:{item_id}"),
            };
            if let Some(map) = item.as_object_mut() {
                map.insert("id".into(), json!(item_id));
                map.insert("turnId".into(), json!(turn));
            }
            tx.execute(
                "INSERT INTO assistant_items(id,turn_id,seq,body) VALUES(?,?,?,?)",
                params![item_id, turn, seq, stringify(&item)],
            )?;
        }
    }
    drop(stmt);
    tx.commit()?;
    Ok(Fork::Forked(conversation))
}

pub enum CardUpdate {
    UnknownTurn,
    UnknownCard,
    Updated(Value),
}

/// `updateCard`: patch one card in place and store the cards as `stringify` writes them.
pub fn update_card(
    db: &Connection,
    turn_id: &str,
    card_id: &str,
    patch: impl FnOnce(&mut Map<String, Value>),
    stringify: impl Fn(&Value) -> String,
) -> Result<CardUpdate> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let Some(text) = tx
        .query_row(
            "SELECT cards FROM assistant_turns WHERE id=?",
            [turn_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(CardUpdate::UnknownTurn);
    };
    let mut cards = js_parse(&text)?;
    let Some(card) = cards.as_array_mut().and_then(|cards| {
        cards
            .iter_mut()
            .find(|c| c.get("id").and_then(Value::as_str) == Some(card_id))
    }) else {
        return Ok(CardUpdate::UnknownCard);
    };
    if let Some(map) = card.as_object_mut() {
        patch(map);
    }
    let updated = card.clone();
    tx.execute(
        "UPDATE assistant_turns SET cards=? WHERE id=?",
        params![stringify(&cards), turn_id],
    )?;
    tx.commit()?;
    Ok(CardUpdate::Updated(updated))
}

/// `usageToday` from a local-midnight bound: `[turns, input, output]`.
pub fn usage_since(db: &Connection, at: f64) -> Result<[Value; 3]> {
    let row = db.query_row(
        "SELECT COUNT(*) AS n,SUM(input) AS i,SUM(output) AS o FROM assistant_usage WHERE at>=?",
        [js_bound(at)],
        |r| {
            Ok([
                sql_json(r.get(0)?),
                sql_json(r.get(1)?),
                sql_json(r.get(2)?),
            ])
        },
    )?;
    Ok(row.map(|v| if v.is_null() { json!(0) } else { v }))
}

/// Bun binds an integral JavaScript number as an integer.
fn js_bound(n: f64) -> SqlValue {
    if n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 {
        SqlValue::Integer(n as i64)
    } else {
        SqlValue::Real(n)
    }
}

#[cfg(test)]
mod tests;
