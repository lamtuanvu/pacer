//! Store operations for definitions that outside plugins contribute (origin
//! `plugin:<id>@<version>`): the TypeScript `addDefinition` options `supersede` and
//! `allowSourceMismatch`, the `disabled` flag that follows the plugin, and the `invalid`
//! marker that does not.
use crate::defs::{self, internal, prompts_of, replace_prompts};
use crate::js::stringify;
use crate::validate::check_source;
use pacer_config::yaml_value::Value as Y;
use pacer_foundation::api::CoreError;
use rusqlite::{Connection, TransactionBehavior, params};
use std::collections::BTreeMap;

/// Most stored definition versions one plugin may hold. A hostile plugin cannot grow the
/// table without bound by offering a new version on every sync.
pub const MAX_STORED_PER_PLUGIN: i64 = 256;

/// `plugin:<id>@<version>`.
pub fn origin_of(plugin_id: &str, version: &str) -> String {
    format!("plugin:{plugin_id}@{version}")
}

/// `plugin:<id>@<version>` to `(id, version)`; `None` for any other origin.
pub fn parse_origin(origin: &str) -> Option<(&str, &str)> {
    let rest = origin.strip_prefix("plugin:")?;
    let at = rest.find('@')?;
    let (id, version) = (&rest[..at], &rest[at + 1..]);
    (!id.is_empty() && !version.is_empty()).then_some((id, version))
}

/// What happened to one offered definition.
#[derive(Debug, PartialEq, Eq)]
pub enum Stored {
    Created,
    /// Same source and prompts already stored.
    Same,
    /// A stored definition that no longer validates was replaced.
    Superseded,
    /// Replacement wanted but a live run is pinned to the stored text.
    Pinned,
    /// The version is immutable and the stored text differs.
    Mismatch,
    /// Not stored; the reason is a diagnostic.
    Refused(String),
}

/// One definition a plugin offered, already validated.
pub struct Incoming<'a> {
    pub plugin_id: &'a str,
    pub origin: &'a str,
    pub def: &'a Y,
    pub id: &'a str,
    pub version: i64,
    pub source: &'a str,
    pub prompts: &'a BTreeMap<String, String>,
}

fn stored_invalid(source: &str) -> bool {
    let checked = check_source(source);
    checked.def.is_none() || !checked.errors.is_empty()
}

/// Stores one offered definition, `addDefinition` with `allowSourceMismatch` for a plugin.
/// A plugin cannot take an id some other origin holds (built-in, hand-added or another
/// plugin's), nor grow past [`MAX_STORED_PER_PLUGIN`] versions.
pub fn store(db: &mut Connection, inc: &Incoming<'_>, now: f64) -> Result<Stored, CoreError> {
    let own = format!("plugin:{}@", inc.plugin_id);
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(internal)?;
    let foreign: Option<String> = tx
        .query_row(
            "SELECT origin FROM workflow_defs WHERE id = ? AND COALESCE(origin, 'manual') NOT LIKE ? ESCAPE '\\' LIMIT 1",
            params![inc.id, format!("{}%", like_escape(&own))],
            |r| r.get(0),
        )
        .ok();
    if let Some(origin) = foreign {
        return Ok(Stored::Refused(format!(
            "definition id {} is already held by origin {origin}; a plugin cannot replace it",
            inc.id
        )));
    }
    let existing = defs::find(&tx, inc.id, inc.version)?;
    let outcome = match existing {
        None => {
            let held: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM workflow_defs WHERE substr(id, 1, ?) = ?",
                    params![
                        (inc.plugin_id.chars().count() + 1) as i64,
                        format!("{}/", inc.plugin_id)
                    ],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if held >= MAX_STORED_PER_PLUGIN {
                return Ok(Stored::Refused(format!(
                    "plugin already holds {MAX_STORED_PER_PLUGIN} stored definitions"
                )));
            }
            tx.execute(
                "INSERT INTO workflow_defs(id, version, source, def, added_at, origin, disabled, invalid) VALUES (?, ?, ?, ?, ?, ?, 0, 0)",
                params![inc.id, inc.version, inc.source, stringify(inc.def), now, inc.origin],
            )
            .map_err(internal)?;
            replace_prompts(&tx, inc.id, inc.version, inc.prompts)?;
            Stored::Created
        }
        Some(row) => {
            let same =
                row.source == inc.source && prompts_of(&tx, inc.id, inc.version)? == *inc.prompts;
            if same {
                Stored::Same
            } else if stored_invalid(&row.source) {
                let pinned: i64 = tx
                    .query_row(
                        "SELECT COUNT(*) FROM workflow_runs WHERE workflow = ? AND version = ? AND status IN ('running', 'waiting')",
                        params![inc.id, inc.version],
                        |r| r.get(0),
                    )
                    .map_err(internal)?;
                if pinned > 0 {
                    set_invalid_in(&tx, inc.id, inc.version, true)?;
                    Stored::Pinned
                } else {
                    tx.execute(
                        "UPDATE workflow_defs SET source = ?, def = ?, origin = ?, disabled = 0, invalid = 0, added_at = ? WHERE id = ? AND version = ?",
                        params![inc.source, stringify(inc.def), inc.origin, now, inc.id, inc.version],
                    )
                    .map_err(internal)?;
                    replace_prompts(&tx, inc.id, inc.version, inc.prompts)?;
                    Stored::Superseded
                }
            } else {
                Stored::Mismatch
            }
        }
    };
    tx.commit().map_err(internal)?;
    Ok(outcome)
}

fn like_escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn set_invalid_in(db: &Connection, id: &str, version: i64, invalid: bool) -> Result<(), CoreError> {
    db.execute(
        "UPDATE workflow_defs SET invalid = ? WHERE id = ? AND version = ?",
        params![i64::from(invalid), id, version],
    )
    .map_err(internal)?;
    Ok(())
}

/// Marks every definition of plugin `plugin_id` disabled (or clears the flag). Writes only
/// when a row would change; never touches `invalid`. Returns whether a row changed.
pub fn set_plugin_disabled(
    db: &Connection,
    plugin_id: &str,
    disabled: bool,
) -> Result<bool, CoreError> {
    let pattern = format!("{}%", like_escape(&format!("plugin:{plugin_id}@")));
    let changed = db
        .execute(
            "UPDATE workflow_defs SET disabled = ? WHERE origin LIKE ? ESCAPE '\\' AND disabled != ?",
            params![i64::from(disabled), pattern, i64::from(disabled)],
        )
        .map_err(internal)?;
    Ok(changed > 0)
}

/// Rows an earlier build disabled because they failed validation (before the distinct
/// `invalid` column) get `invalid` set, so clearing `disabled` for a live plugin cannot
/// make them startable. Idempotent.
pub fn backfill_invalid(db: &Connection, plugin_id: Option<&str>) -> Result<usize, CoreError> {
    let pattern = match plugin_id {
        Some(id) => format!("{}%", like_escape(&format!("plugin:{id}@"))),
        None => "plugin:%".to_owned(),
    };
    let mut stmt = db
        .prepare(
            "SELECT id, version, source FROM workflow_defs WHERE origin LIKE ? ESCAPE '\\' AND disabled != 0 AND invalid = 0",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map([pattern], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    let mut marked = 0;
    for (id, version, source) in rows {
        if stored_invalid(&source) {
            set_invalid_in(db, &id, version, true)?;
            marked += 1;
        }
    }
    Ok(marked)
}

/// Re-validates a plugin's stored definitions that the last sync did not offer, and marks
/// the ones that no longer pass `invalid`. Returns the keys it marked.
pub fn revalidate_stored(
    db: &Connection,
    plugin_id: &str,
    seen: &std::collections::HashSet<String>,
) -> Result<Vec<String>, CoreError> {
    let pattern = format!("{}%", like_escape(&format!("plugin:{plugin_id}@")));
    let mut stmt = db
        .prepare(
            "SELECT id, version, source FROM workflow_defs WHERE origin LIKE ? ESCAPE '\\' AND invalid = 0",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map([pattern], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    let mut marked = Vec::new();
    let prefix = format!("{plugin_id}/");
    for (id, version, source) in rows {
        let name = id.strip_prefix(&prefix).unwrap_or(&id);
        if seen.contains(&format!("{name}@{version}")) {
            continue;
        }
        if stored_invalid(&source) {
            set_invalid_in(db, &id, version, true)?;
            marked.push(format!("{id}@{version}"));
        }
    }
    Ok(marked)
}

/// Every plugin id that has stored definitions.
pub fn plugin_ids_with_definitions(db: &Connection) -> Result<Vec<String>, CoreError> {
    let mut stmt = db
        .prepare("SELECT DISTINCT origin FROM workflow_defs WHERE origin LIKE 'plugin:%'")
        .map_err(internal)?;
    let origins = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    let mut ids: Vec<String> = origins
        .iter()
        .filter_map(|o| parse_origin(o).map(|(id, _)| id.to_owned()))
        .collect();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// The bundled workflows were seeded by the TypeScript service under the origin of the
/// `pacer-dev` plugin that shipped them. Those rows become `bundled` and enabled, so the
/// plugin sync never treats them as a missing plugin's definitions; the next store open
/// refreshes any whose text differs. Returns how many rows moved.
pub fn adopt_legacy_bundled(db: &Connection) -> Result<usize, CoreError> {
    // A read first, over the bundled (id, version) pairs only: a home with nothing to
    // adopt (leftover older versions included) takes no write lock at every store open.
    let mut pending = false;
    for item in crate::bundled::definitions() {
        let found: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM workflow_defs WHERE id = ? AND version = ? AND origin LIKE 'plugin:pacer-dev@%'",
                params![item.id, item.version],
                |r| r.get(0),
            )
            .map_err(internal)?;
        pending |= found > 0;
    }
    if !pending {
        return Ok(0);
    }
    let mut moved = 0;
    for item in crate::bundled::definitions() {
        // `invalid` is cleared only when the stored text is the bundled text, which
        // validates (the TypeScript rule: an invalid mark follows the text, and a changed
        // text is rewritten by `ensure_bundled`, which clears it).
        moved += db
            .execute(
                "UPDATE workflow_defs SET origin = ?, disabled = 0, invalid = CASE WHEN source = ? THEN 0 ELSE invalid END WHERE id = ? AND version = ? AND origin LIKE 'plugin:pacer-dev@%'",
                params![crate::bundled::ORIGIN, item.source, item.id, item.version],
            )
            .map_err(internal)?;
    }
    Ok(moved)
}

/// Namespaces (`<plugin id>`) the bundled definitions occupy; no outside plugin may use one.
pub fn bundled_namespaces() -> Vec<String> {
    let mut out: Vec<String> = crate::bundled::definitions()
        .iter()
        .filter_map(|d| d.id.split('/').next().map(str::to_owned))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `getDefinitionRow`: `id@version`, or the latest version of `id`.
pub fn row_by_ref(db: &Connection, reference: &str) -> Result<Option<defs::DefRow>, CoreError> {
    use rusqlite::OptionalExtension;
    if let Some(at) = reference.rfind('@').filter(|at| *at > 0)
        && let Ok(version) = reference[at + 1..].parse::<i64>()
    {
        return defs::find(db, &reference[..at], version);
    }
    db.query_row(
        "SELECT * FROM workflow_defs WHERE id = ? ORDER BY version DESC LIMIT 1",
        params![reference],
        defs::row_of,
    )
    .optional()
    .map_err(internal)
}
