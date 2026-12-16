//! The definitions store: `workflow_defs` and `workflow_prompts` in the task store's
//! database, in the shape the TypeScript store leaves them (the schema pin). A definition
//! version is immutable: the same `id@version` with the same text is a no-op, with different
//! text it is a conflict. The bundled `pacer-dev` workflows are seeded with origin `bundled`.
use crate::bundled;
use crate::js::stringify;
use pacer_config::yaml_value::Value as Y;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_store::TaskStore;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The pinned DDL of every workflow table, generated from a home the TypeScript store
/// initialised (`crates/workflow/tests/oracle/schema-pin.ts`).
pub const SCHEMA_PIN: &str = include_str!("../../store/tests/fixtures/schema-pin/workflow.sql");

const TABLES: [&str; 13] = [
    "workflow_defs",
    "workflow_runs",
    "workflow_steps",
    "workflow_cursor",
    "workflow_live_answers",
    "workflow_live_closed",
    "workflow_wakeups",
    "workflow_turns",
    "workflow_decisions",
    "workflow_graphs",
    "workflow_questions",
    "workflow_artifacts",
    "workflow_prompts",
];

pub fn internal(error: impl std::fmt::Display) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

/// A column the pin has and the database lacks: `(table, ADD COLUMN text)`.
fn missing_columns(db: &Connection) -> Result<Vec<(String, String)>, CoreError> {
    let pin = Connection::open_in_memory().map_err(internal)?;
    pin.execute_batch(SCHEMA_PIN).map_err(internal)?;
    let mut out = Vec::new();
    for table in TABLES {
        let live = columns_of(db, table)?;
        if live.is_empty() {
            continue; // the table is created whole
        }
        for (name, ddl, primary) in columns_of_pin(&pin, table)? {
            if !primary && !live.contains(&name) {
                out.push(((*table).to_owned(), format!("{name} {ddl}")));
            }
        }
    }
    Ok(out)
}

fn columns_of(db: &Connection, table: &str) -> Result<Vec<String>, CoreError> {
    let mut stmt = db
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(internal)?;
    stmt.query_map([], |row| row.get::<_, String>(1))
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)
}

/// `(name, type with default, is primary key)` of each pinned column.
fn columns_of_pin(pin: &Connection, table: &str) -> Result<Vec<(String, String, bool)>, CoreError> {
    let mut stmt = pin
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(internal)?;
    stmt.query_map([], |row| {
        let name: String = row.get(1)?;
        let kind: String = row.get(2)?;
        let notnull: i64 = row.get(3)?;
        let default: Option<String> = row.get(4)?;
        let primary: i64 = row.get(5)?;
        let mut ddl = kind;
        if let Some(default) = default {
            ddl.push_str(&format!(" DEFAULT {default}"));
            if notnull != 0 {
                ddl.push_str(" NOT NULL");
            }
        }
        Ok((name, ddl, primary != 0))
    })
    .map_err(internal)?
    .collect::<Result<Vec<_>, _>>()
    .map_err(internal)
}

fn tables_present(db: &Connection) -> Result<usize, CoreError> {
    let present: i64 = db
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ({})",
                TABLES
                    .iter()
                    .map(|t| format!("'{t}'"))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            [],
            |row| row.get(0),
        )
        .map_err(internal)?;
    Ok(present as usize)
}

/// Creates what is missing, with exactly the pinned shape, and adds the columns a database
/// written by an older release lacks (the TypeScript store's own upgrade ladder, derived
/// from the pin). A database that is already complete is only read. The probe is repeated
/// inside the write transaction, so concurrent first callers never both alter.
pub fn ensure_schema(db: &Connection) -> Result<(), CoreError> {
    if tables_present(db)? == TABLES.len() && missing_columns(db)?.is_empty() {
        return Ok(());
    }
    db.execute_batch("BEGIN IMMEDIATE").map_err(internal)?;
    let run = || -> Result<(), CoreError> {
        let mut advanced_added = false;
        for (table, column) in missing_columns(db)? {
            db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column}"))
                .map_err(internal)?;
            advanced_added |= table == "workflow_steps" && column.starts_with("advanced_at ");
        }
        db.execute_batch(SCHEMA_PIN).map_err(internal)?;
        // The TypeScript store's own data steps, in the same transaction: a database that
        // predates `advanced_at` has its finished steps marked already advanced (so an
        // upgrade does not replay every historical step's edges), and a legacy single
        // `conflict` object becomes a one-entry list. Both are idempotent.
        if advanced_added {
            db.execute_batch(
                "UPDATE workflow_steps SET advanced_at = COALESCE(ended_at, started_at) WHERE status NOT IN ('running', 'waiting')",
            )
            .map_err(internal)?;
        }
        db.execute_batch(
            "UPDATE workflow_runs SET conflict = json_array(json(conflict)) WHERE conflict IS NOT NULL AND json_valid(conflict) AND json_type(conflict) = 'object'",
        )
        .map_err(internal)
    };
    match run() {
        Ok(()) => db.execute_batch("COMMIT").map_err(internal),
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// `JSON.parse` of a stored number column the way Bun returns it.
fn js_number(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// One row of `workflow_defs`.
pub struct DefRow {
    pub id: String,
    pub version: i64,
    pub source: String,
    pub def: String,
    pub added_at: f64,
    pub origin: String,
    pub disabled: bool,
    pub invalid: bool,
}

pub(crate) fn row_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<DefRow> {
    Ok(DefRow {
        id: row.get("id")?,
        version: row.get("version")?,
        source: row.get("source")?,
        def: row.get("def")?,
        added_at: row.get("added_at")?,
        origin: row
            .get::<_, Option<String>>("origin")?
            .unwrap_or_else(|| "manual".into()),
        disabled: row.get::<_, Option<i64>>("disabled")?.unwrap_or(0) != 0,
        invalid: row.get::<_, Option<i64>>("invalid")?.unwrap_or(0) != 0,
    })
}

/// A definition's stored prompt files, keyed by path.
pub fn prompts_of(
    db: &Connection,
    id: &str,
    version: i64,
) -> Result<BTreeMap<String, String>, CoreError> {
    let mut stmt = db
        .prepare("SELECT path, text FROM workflow_prompts WHERE def_id = ? AND version = ?")
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![id, version], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(internal)?;
    rows.collect::<Result<_, _>>().map_err(internal)
}

pub(crate) fn replace_prompts(
    db: &Connection,
    id: &str,
    version: i64,
    prompts: &BTreeMap<String, String>,
) -> Result<(), CoreError> {
    db.execute(
        "DELETE FROM workflow_prompts WHERE def_id = ? AND version = ?",
        params![id, version],
    )
    .map_err(internal)?;
    for (path, text) in prompts {
        db.execute(
            "INSERT INTO workflow_prompts(def_id, version, path, text) VALUES (?, ?, ?, ?)",
            params![id, version, path, text],
        )
        .map_err(internal)?;
    }
    Ok(())
}

pub fn find(db: &Connection, id: &str, version: i64) -> Result<Option<DefRow>, CoreError> {
    db.query_row(
        "SELECT * FROM workflow_defs WHERE id = ? AND version = ?",
        params![id, version],
        row_of,
    )
    .optional()
    .map_err(internal)
}

/// The result of storing a definition.
pub struct Added {
    pub id: String,
    pub version: i64,
    pub created: bool,
}

/// `addDefinition` for a hand-added definition: the same text is a no-op, other text under
/// the same `id@version` is a `conflict`.
pub fn add_definition(
    db: &mut Connection,
    def: &Y,
    source: &str,
    now: f64,
) -> Result<Added, CoreError> {
    let (id, version) = identity(def)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(internal)?;
    let added = match find(&tx, &id, version)? {
        Some(existing) if existing.source == source => Added {
            id,
            version,
            created: false,
        },
        Some(_) => {
            return Err(CoreError::new(
                Code::Conflict,
                format!(
                    "conflict: definition {id}@{version} already exists with a different source"
                ),
            ));
        }
        None => {
            tx.execute(
                "INSERT INTO workflow_defs(id, version, source, def, added_at, origin, disabled, invalid) VALUES (?, ?, ?, ?, ?, ?, 0, 0)",
                params![id, version, source, stringify(def), now, "manual"],
            )
            .map_err(internal)?;
            Added {
                id,
                version,
                created: true,
            }
        }
    };
    tx.commit().map_err(internal)?;
    Ok(added)
}

fn identity(def: &Y) -> Result<(String, i64), CoreError> {
    match (def.get("id"), def.get("version")) {
        (Some(Y::String(id)), Some(Y::Number(v))) => Ok((id.clone(), *v as i64)),
        _ => Err(internal("a validated definition has an id and a version")),
    }
}

/// Seeds the bundled definitions that are missing and refreshes a `bundled` row whose text
/// an upgrade changed, unless a live run is pinned to it. Rows of any other origin are
/// never touched.
pub fn ensure_bundled(db: &mut Connection, now: f64) -> Result<(), CoreError> {
    for item in bundled::definitions() {
        // A read decides whether anything needs writing; the decision is made again inside
        // the write transaction, because another caller may have seeded in between.
        if !needs_write(db, &item)? {
            continue;
        }
        let checked = crate::validate::check_source(item.source);
        let Some(def) = checked.def.filter(|_| checked.errors.is_empty()) else {
            return Err(internal(format!(
                "bundled workflow {}@{} does not validate",
                item.id, item.version
            )));
        };
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(internal)?;
        if !needs_write(&tx, &item)? {
            continue;
        }
        if find(&tx, &item.id, item.version)?.is_some() {
            let pinned: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM workflow_runs WHERE workflow = ? AND version = ? AND status IN ('running', 'waiting')",
                    params![item.id, item.version],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if pinned > 0 {
                continue;
            }
            tx.execute(
                "UPDATE workflow_defs SET source = ?, def = ?, origin = ?, disabled = 0, invalid = 0, added_at = ? WHERE id = ? AND version = ?",
                params![item.source, stringify(&def), bundled::ORIGIN, now, item.id, item.version],
            )
            .map_err(internal)?;
        } else {
            tx.execute(
                "INSERT INTO workflow_defs(id, version, source, def, added_at, origin, disabled, invalid) VALUES (?, ?, ?, ?, ?, ?, 0, 0) ON CONFLICT(id, version) DO NOTHING",
                params![item.id, item.version, item.source, stringify(&def), now, bundled::ORIGIN],
            )
            .map_err(internal)?;
        }
        replace_prompts(&tx, &item.id, item.version, &item.prompts)?;
        tx.commit().map_err(internal)?;
    }
    Ok(())
}

/// Whether the bundled definition is missing or its `bundled` row is out of date.
fn needs_write(db: &Connection, item: &bundled::Bundled) -> Result<bool, CoreError> {
    Ok(match find(db, &item.id, item.version)? {
        None => true,
        Some(row) if row.origin == bundled::ORIGIN => {
            row.source != item.source || prompts_of(db, &item.id, item.version)? != item.prompts
        }
        Some(_) => false,
    })
}

/// `listDefinitions`: every definition, ordered by id then version.
pub fn list_definitions(db: &Connection) -> Result<Vec<Value>, CoreError> {
    let mut stmt = db
        .prepare("SELECT * FROM workflow_defs ORDER BY id, version")
        .map_err(internal)?;
    let rows = stmt
        .query_map([], row_of)
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    rows.into_iter()
        .map(|row| {
            let def: Value = serde_json::from_str(&row.def).map_err(internal)?;
            let mut entry = Map::new();
            entry.insert("id".into(), json!(row.id));
            entry.insert("version".into(), json!(row.version));
            entry.insert("addedAt".into(), js_number(row.added_at));
            entry.insert("origin".into(), json!(row.origin));
            entry.insert("disabled".into(), json!(row.disabled));
            entry.insert("invalid".into(), json!(row.invalid));
            if let Some(title) = def.get("title") {
                entry.insert("title".into(), title.clone());
            }
            Ok(Value::Object(entry))
        })
        .collect()
}

/// Opens the task store and prepares the workflow tables and the bundled definitions.
pub fn with_store<T>(
    ctx: &Ctx,
    run: impl FnOnce(&mut Connection) -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    // Opening the task store creates the database file and its tables; the workflow
    // tables are written through a handle of this crate's own.
    let _store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let path = ctx.pacer_home.join("state/tasks.db");
    let mut own = pacer_store::db_open::open_read_write(&path, false).map_err(internal)?;
    own.busy_timeout(std::time::Duration::from_millis(5000))
        .map_err(internal)?;
    ensure_schema(&own)?;
    // A database that cannot be written (read-only, full, locked) still answers what it
    // holds; the bundled definitions are seeded on a later call.
    // Rows the TypeScript service seeded under the `pacer-dev` plugin origin become
    // `bundled` before anything reads them (S6.W10 F7), whatever the plugin registry says.
    if let Err(e) = crate::plugin_store::adopt_legacy_bundled(&own) {
        eprintln!("workflow: bundled rows not adopted: {}", e.message);
    }
    if let Err(e) = ensure_bundled(&mut own, ctx.now) {
        eprintln!("workflow: bundled definitions not seeded: {}", e.message);
    }
    run(&mut own)
}
