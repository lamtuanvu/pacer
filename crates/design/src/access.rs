//! The folders the host granted this call (`tools/access.ts`): text in, text out, every path below a tree.
use crate::js;
use base64::{Engine, engine::general_purpose::STANDARD};
use pacer_plugin_ops::bundled::BuiltinCaps;
use serde_json::{Value, json};

const CHUNK: u64 = 256 * 1024;
const READ_MAX: u64 = 4 * 1024 * 1024;
const WRITE_MAX: usize = 512 * 1024;

/// One granted tree.
pub struct Folder {
    tree: String,
    writable: bool,
}

pub struct Item {
    pub name: String,
    pub kind: String,
}

/// The project (read and write) and its source (read only), if any.
pub struct Access {
    pub project: Folder,
    pub source: Option<Folder>,
    /// The host path of the source folder, only to tell which folder a granted source is; never written.
    pub source_root: Option<String>,
}

type Refusal = (String, String);

/// A path that is not there is an answer, not a failure.
fn or_missing<T>(result: Result<T, Refusal>) -> Result<Option<T>, String> {
    result.map(Some).or_else(|(code, message)| {
        let text = format!("{code} {message}").to_lowercase();
        let missing = [
            "not_found",
            "enoent",
            "no such",
            "not found",
            "not a directory",
        ];
        if missing.iter().any(|m| text.contains(m)) {
            Ok(None)
        } else {
            Err(message)
        }
    })
}

fn own(message: impl Into<String>) -> Refusal {
    ("error".into(), message.into())
}

impl Folder {
    /// The entries of a folder (`""` is the root); none when it is missing.
    pub async fn list(&self, caps: &mut dyn BuiltinCaps, dir: &str) -> Result<Vec<Item>, String> {
        let pages = async {
            let mut out = Vec::new();
            let mut after: Option<String> = None;
            loop {
                let mut params = json!({"tree": self.tree, "path": dir});
                if let Some(after) = &after {
                    params["after"] = json!(after);
                }
                let page = caps.capability("capability.fs.tree.list", params).await?;
                for entry in page["entries"].as_array().into_iter().flatten() {
                    let text = |key: &str| entry[key].as_str().unwrap_or_default().to_owned();
                    out.push(Item {
                        name: text("name"),
                        kind: text("kind"),
                    });
                }
                match page["next"].as_str() {
                    Some(next) => after = Some(next.to_owned()),
                    None => return Ok(out),
                }
            }
        };
        Ok(or_missing(pages.await)?.unwrap_or_default())
    }

    /// A file's text, or `None` when it is missing.
    pub async fn read(
        &self,
        caps: &mut dyn BuiltinCaps,
        path: &str,
    ) -> Result<Option<String>, String> {
        let whole = async {
            let changed = || own("file changed during the read");
            let mut bytes: Vec<u8> = Vec::new();
            let mut first: Option<(u64, Value)> = None;
            loop {
                let params = json!({"tree": self.tree, "path": path, "offset": bytes.len(), "length": CHUNK});
                let chunk = caps.capability("capability.fs.tree.read", params).await?;
                let now = (
                    chunk["size"].as_u64().unwrap_or(0),
                    chunk["mtimeMs"].clone(),
                );
                if now.0 > READ_MAX {
                    return Err(own(format!("file is over {READ_MAX} bytes")));
                }
                let first = first.get_or_insert_with(|| now.clone());
                if *first != now {
                    return Err(changed());
                }
                let part = STANDARD
                    .decode(chunk["base64"].as_str().unwrap_or_default())
                    .map_err(|_| changed())?;
                if part.is_empty() && (bytes.len() as u64) < now.0 {
                    return Err(changed());
                }
                bytes.extend(part);
                if bytes.len() as u64 >= now.0 {
                    return Ok(bytes);
                }
            }
        };
        Ok(or_missing(whole.await)?.map(|bytes| js::decode(&bytes)))
    }

    pub async fn write(
        &self,
        caps: &mut dyn BuiltinCaps,
        path: &str,
        text: &str,
    ) -> Result<(), String> {
        if !self.writable {
            return Err("this folder is read only".into());
        }
        if text.len() > WRITE_MAX {
            return Err("a tree write is at most 512 KiB".into());
        }
        let params = json!({"tree": self.tree, "path": path, "base64": STANDARD.encode(text)});
        let written = caps.capability("capability.fs.tree.write", params).await;
        written.map(|_| ()).map_err(|(_, message)| message)
    }
}

/// The folders granted for the project the input names.
pub async fn project(
    caps: &mut dyn BuiltinCaps,
    project: Option<&Value>,
) -> Result<Access, String> {
    let id = project
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or("project is required: the id of a canvas project")?;
    let roots = caps
        .capability("capability.fs.tree.roots", json!({}))
        .await
        .map_err(|(_, message)| message)?;
    let suffix = id.replacen('_', "-", 1);
    let find = |kind: &str| {
        let name = format!("{kind}-{suffix}");
        let trees = roots["trees"].as_array().into_iter().flatten();
        trees.into_iter().find(|tree| tree["name"] == name)
    };
    let folder = |tree: &Value, writable| Folder {
        tree: tree["tree"].as_str().unwrap_or_default().to_owned(),
        writable,
    };
    let own =
        find("project").ok_or_else(|| format!("project {id} is not available to this call"))?;
    let source = find("source");
    Ok(Access {
        project: folder(own, true),
        source: source.map(|tree| folder(tree, false)),
        source_root: source.and_then(|tree| tree["path"].as_str().map(str::to_owned)),
    })
}
