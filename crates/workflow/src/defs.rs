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

fn internal(error: impl std::fmt::Display) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

/// Creates what is missing, with exactly the pinned shape, and adds the `workflow_defs`
/// columns a database written by an older release lacks.
pub fn ensure_schema(db: &Connection) -> Result<(), CoreError> {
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
    if present as usize != TABLES.len() {
        db.execute_batch(&format!("BEGIN IMMEDIATE;\n{SCHEMA_PIN}\nCOMMIT;"))
            .map_err(internal)?;
    }
    let mut probe = db
        .prepare("PRAGMA table_info(workflow_defs)")
        .map_err(internal)?;
    let columns = probe
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    for (name, ddl) in [
        ("origin", "TEXT NOT NULL DEFAULT 'manual'"),
        ("disabled", "INTEGER NOT NULL DEFAULT 0"),
        ("invalid", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !columns.iter().any(|c| c == name) {
            db.execute_batch(&format!(
                "ALTER TABLE workflow_defs ADD COLUMN {name} {ddl}"
            ))
            .map_err(internal)?;
        }
    }
    Ok(())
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

fn row_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<DefRow> {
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

fn replace_prompts(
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

fn find(db: &Connection, id: &str, version: i64) -> Result<Option<DefRow>, CoreError> {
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
        let existing = find(db, &item.id, item.version)?;
        let stale = match &existing {
            None => true,
            Some(row) if row.origin == bundled::ORIGIN => {
                row.source != item.source || prompts_of(db, &item.id, item.version)? != item.prompts
            }
            Some(_) => false,
        };
        if !stale {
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
        if existing.is_some() {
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
                "INSERT INTO workflow_defs(id, version, source, def, added_at, origin, disabled, invalid) VALUES (?, ?, ?, ?, ?, ?, 0, 0)",
                params![item.id, item.version, item.source, stringify(&def), now, bundled::ORIGIN],
            )
            .map_err(internal)?;
        }
        replace_prompts(&tx, &item.id, item.version, &item.prompts)?;
        tx.commit().map_err(internal)?;
    }
    Ok(())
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
    let mut own = Connection::open(&path).map_err(internal)?;
    own.busy_timeout(std::time::Duration::from_millis(5000))
        .map_err(internal)?;
    ensure_schema(&own)?;
    ensure_bundled(&mut own, ctx.now)?;
    run(&mut own)
}
