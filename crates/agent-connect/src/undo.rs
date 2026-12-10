//! Undo operations recorded per file and the code that applies them, as `src/install/manifest.ts`
//! and `packages/plugin-sdk/src/install/undo.ts`.
use crate::blocks::{BlockStyle, has_block, remove_block};
use crate::hookjson::{HookFormat, RemovedHook, remove_hooks, restore_hooks};
use crate::jsonc::{get_member, is_empty_object, parse_jsonc, remove_member};
use pacer_foundation::api::CoreError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlockRestore {
    pub text: String,
    /// `null` when the block was at the top of the file.
    pub anchor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spacing: Option<String>,
    #[serde(default, rename = "atMarker", skip_serializing_if = "Option::is_none")]
    pub at_marker: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum UndoOp {
    #[serde(rename = "block")]
    Block {
        style: BlockStyle,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore: Option<Vec<BlockRestore>>,
    },
    #[serde(rename = "toml-table")]
    TomlTable { table: String },
    #[serde(rename = "json-member")]
    JsonMember {
        path: Vec<String>,
        #[serde(default, rename = "dropEmpty", skip_serializing_if = "Option::is_none")]
        drop_empty: Option<Vec<String>>,
    },
    #[serde(rename = "hooks")]
    Hooks {
        format: HookFormat,
        commands: Vec<String>,
        restore: Vec<RemovedHook>,
    },
    #[serde(rename = "json-key")]
    JsonKey { key: String },
}

/// A dotted key defined as bare keys may be spelled with each segment quoted.
fn table_headers(table: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for segment in table.split('.') {
        names = if names.is_empty() {
            vec![segment.to_string(), format!("\"{segment}\"")]
        } else {
            names
                .iter()
                .flat_map(|p| [format!("{p}.{segment}"), format!("{p}.\"{segment}\"")])
                .collect()
        };
    }
    names.into_iter().map(|n| format!("[{n}]")).collect()
}

/// `^[\t ]*(?:#[^\r\n]*)?(?:\r?\n)?$`
fn header_rest_ok(rest: &str) -> bool {
    let mut r = rest.trim_start_matches([' ', '\t']);
    if r.starts_with('#') {
        r = r.trim_start_matches(|c| c != '\r' && c != '\n');
    }
    matches!(r, "" | "\n" | "\r\n")
}

fn table_start(lines: &[&str], headers: &[String]) -> Option<usize> {
    headers
        .iter()
        .filter_map(|h| {
            lines
                .iter()
                .position(|l| l.starts_with(h.as_str()) && header_rest_ok(&l[h.len()..]))
        })
        .min()
}

pub fn remove_toml_table(text: &str, table: &str) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let Some(start) = table_start(&lines, &table_headers(table)) else {
        return text.to_string();
    };
    let mut end = start + 1;
    while end < lines.len() && !lines[end].starts_with('[') {
        end += 1;
    }
    lines[..start].concat() + &lines[end..].concat()
}

fn restore_block(
    mut text: String,
    style: BlockStyle,
    restore: &[BlockRestore],
    notes: &mut Vec<String>,
) -> Result<String, CoreError> {
    let marker0 = if style == BlockStyle::Hash && has_block(&text, style) {
        text.find("# >>> pacer >>>")
    } else {
        None
    };
    let prefix = marker0.map(|m| text[..m].to_string());
    text = remove_block(&text, style)?;
    // Removing an appended block trims its separator; a replacement needs it back.
    if let (Some(m), Some(p)) = (marker0, prefix)
        && text.len() < m
        && restore.iter().any(|r| r.at_marker == Some(true))
    {
        text = p;
    }
    let mut marker = marker0.map(|m| m as i64).unwrap_or(-1);
    let mut position = 0usize;
    for removed in restore {
        if text.contains(&removed.text) {
            continue;
        }
        let mut at: i64 = -1;
        if removed.at_marker == Some(true) && marker >= 0 {
            at = marker;
        } else if removed.anchor.is_none() {
            at = position as i64;
        } else if let Some(anchor) = &removed.anchor {
            // Match whole lines, searching forward so repeated anchors retain order.
            let mut offset = 0usize;
            for line in text.split_inclusive('\n') {
                if offset >= position && line == anchor {
                    let mut a = offset + line.len();
                    if let Some(sp) = &removed.spacing
                        && text[a..].starts_with(sp.as_str())
                    {
                        a += sp.len();
                    }
                    at = a as i64;
                    break;
                }
                offset += line.len();
            }
        }
        if at < 0 {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            at = text.len() as i64;
            notes.push("Legacy statusline block anchor missing; appended restored block.".into());
        }
        let at_u = (at as usize).min(text.len());
        text.insert_str(at_u, &removed.text);
        if marker >= at {
            marker += removed.text.len() as i64;
        }
        position = at_u;
    }
    Ok(text)
}

pub fn apply_undo(
    mut text: String,
    ops: &[UndoOp],
    notes: &mut Vec<String>,
) -> Result<String, CoreError> {
    for op in ops {
        match op {
            UndoOp::Block { style, restore } => {
                text = restore_block(text, *style, restore.as_deref().unwrap_or(&[]), notes)?;
            }
            UndoOp::TomlTable { table } => text = remove_toml_table(&text, table),
            UndoOp::JsonMember { path, drop_empty } => {
                text = remove_member(&text, path)?;
                if let Some(d) = drop_empty
                    && is_empty_object(&text, d)?
                {
                    text = remove_member(&text, d)?;
                }
            }
            UndoOp::Hooks {
                format,
                commands,
                restore,
            } => {
                let doc = parse_jsonc(&text)?;
                let (doc, _) = remove_hooks(&doc, *format, &|c| commands.iter().any(|x| x == c))?;
                text = crate::hookjson::render_doc(&restore_hooks(&doc, *format, restore)?)?;
            }
            UndoOp::JsonKey { key } => {
                let mut doc = parse_jsonc(&text)?;
                doc.shift_remove(key);
                text = crate::hookjson::render_doc(&doc)?;
            }
        }
    }
    Ok(text)
}

fn key(op: &UndoOp) -> String {
    match op {
        UndoOp::Block { style, .. } => format!("block:{style:?}"),
        UndoOp::TomlTable { table } => format!("toml:{table}"),
        UndoOp::JsonMember { path, .. } => format!("member:{}", serde_json::json!(path)),
        UndoOp::JsonKey { key } => format!("key:{key}"),
        UndoOp::Hooks { format, .. } => format!("hooks:{format:?}"),
    }
}

pub fn merge_undo(old: &[UndoOp], added: &[UndoOp]) -> Vec<UndoOp> {
    let mut result = old.to_vec();
    for op in added {
        let Some(prior) = result.iter_mut().find(|p| key(p) == key(op)) else {
            result.push(op.clone());
            continue;
        };
        match (prior, op) {
            (
                UndoOp::Block { restore: pr, .. },
                UndoOp::Block {
                    restore: Some(new), ..
                },
            ) if !new.is_empty() => {
                let list = pr.get_or_insert_with(Vec::new);
                for r in new {
                    if !list.iter().any(|i| i.text == r.text) {
                        list.push(r.clone());
                    }
                }
            }
            (
                UndoOp::Hooks {
                    commands, restore, ..
                },
                UndoOp::Hooks {
                    commands: nc,
                    restore: nr,
                    ..
                },
            ) => {
                for c in nc {
                    if !commands.contains(c) {
                        commands.push(c.clone());
                    }
                }
                restore.extend(nr.iter().cloned());
            }
            _ => {}
        }
    }
    result
}

/// Whether every recorded piece is still present in `text` (doctor's "intact" check).
pub fn pieces_present(text: &str, ops: &[UndoOp]) -> bool {
    let check = |op: &UndoOp| -> Result<bool, CoreError> {
        Ok(match op {
            UndoOp::Block { style, .. } => has_block(text, *style),
            UndoOp::TomlTable { table } => remove_toml_table(text, table) != text,
            UndoOp::JsonMember { path, .. } => get_member(text, path)?.is_some(),
            UndoOp::JsonKey { key } => parse_jsonc(text)?.contains_key(key),
            UndoOp::Hooks {
                format, commands, ..
            } => {
                let doc = parse_jsonc(text)?;
                let (_, removed) =
                    remove_hooks(&doc, *format, &|c| commands.iter().any(|x| x == c))?;
                commands.iter().all(|c| {
                    removed
                        .iter()
                        .any(|r| r.hook.get("command").and_then(Value::as_str) == Some(c))
                })
            }
        })
    };
    ops.iter().all(|op| check(op).unwrap_or(false))
}
