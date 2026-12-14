//! Hostile preview documents. No credential except the project path token is consulted.
use crate::{files, internal, store};
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::Value;
use std::path::Path;
use subtle::ConstantTimeEq;

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}
fn hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn project_by_token(db: &rusqlite::Connection, token: &str) -> Result<Option<Value>, CoreError> {
    if !hex(token) {
        return Ok(None);
    }
    let mut found = None;
    for id in store::ids(db)? {
        let project = store::project(db, &id)?;
        let candidate = project["token"].as_str().unwrap_or_default();
        if hex(candidate)
            && bool::from(candidate.as_bytes().ct_eq(token.as_bytes()))
            && found.is_none()
        {
            found = Some(project);
        }
    }
    Ok(found)
}
fn segment(raw: &str) -> Option<String> {
    // decodeURIComponent rejects malformed escapes and invalid UTF-8.
    let bytes = raw.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'%'
            && (i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit())
        {
            return None;
        }
    }
    let s = percent_encoding::percent_decode_str(raw)
        .decode_utf8()
        .ok()?
        .into_owned();
    if s.is_empty()
        || s == "."
        || s == ".."
        || s.bytes()
            .any(|b| b < 32 || b == 127 || b == b'/' || b == b'\\')
    {
        return None;
    }
    Some(s)
}
fn view_name(s: &str) -> bool {
    s == "base"
        || [("task:", 128), ("checkout:", 32)].iter().any(|(p, max)| {
            s.strip_prefix(p).is_some_and(|s| {
                !s.is_empty()
                    && s.len() <= *max
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
        })
}
/// Match the TS posix.normalize used only for index entries, never for request paths.
fn normalize(s: &str) -> Option<String> {
    let s = s.replace('\\', "/");
    if s.starts_with('/') {
        return None;
    }
    let mut out = Vec::new();
    for part in s.split('/') {
        match part {
            "" | "." => (),
            ".." => {
                out.pop()?;
            }
            _ => out.push(part),
        }
    }
    (!out.is_empty()).then(|| out.join("/"))
}
pub fn handle(ctx: &Ctx, method: &str, path: &str, query: &str, limit: usize) -> Reply {
    if method != "GET" && method != "HEAD" {
        return empty(405);
    }
    serve(ctx, method, path, query, limit)
        .ok()
        .flatten()
        .unwrap_or_else(|| empty(404))
}
fn serve(
    ctx: &Ctx,
    method: &str,
    path: &str,
    query: &str,
    limit: usize,
) -> Result<Option<Reply>, CoreError> {
    let Some(rest) = path.strip_prefix("/canvas-preview/") else {
        return Ok(None);
    };
    let raw: Vec<_> = rest.split('/').collect();
    if raw.len() < 3 {
        return Ok(None);
    }
    let db = store::db(ctx)?;
    let Some(project) = project_by_token(&db, raw[0])? else {
        return Ok(None);
    };
    let id = project["id"].as_str().unwrap_or_default();
    let Some(view) = segment(raw[1]).filter(|s| view_name(s)) else {
        return Ok(None);
    };
    let root: Option<String> = db
        .query_row(
            "SELECT root FROM canvas_views WHERE project_id=? AND view=? AND state='ok'",
            rusqlite::params![id, view],
            |r| r.get(0),
        )
        .ok();
    let Some(root) = root else {
        return Ok(None);
    };
    let Some(parts) = raw[2..]
        .iter()
        .map(|s| segment(s))
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    let rel = parts.join("/");
    let Some(typ) = rel
        .rsplit_once('.')
        .and_then(|(_, ext)| content_type(&ext.to_ascii_lowercase()))
    else {
        return Ok(None);
    };
    let Some(index) = files::index(Path::new(&root))
        .ok()
        .or_else(|| store::cached_index(&db, id, &view))
    else {
        return Ok(None);
    };
    let board = index["boards"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b["file"].as_str())
        .find(|file| normalize(file).as_deref() == Some(&rel));
    if board.is_none()
        && !normalize(index["assets"].as_str().unwrap_or("system"))
            .is_some_and(|a| rel.starts_with(&format!("{a}/")))
    {
        return Ok(None);
    }
    let params: Vec<_> = form_urlencoded::parse(query.as_bytes()).collect();
    let param = |name| {
        params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_ref())
    };
    let bytes = if let Some(rev) = param("rev") {
        let Some(file) = board.filter(|_| hex(rev)) else {
            return Ok(None);
        };
        let mut recorded = false;
        for file in [file, &rel] {
            recorded |= store::revisions(&db, id, file, None)?
                .iter()
                .any(|r| r["hash"] == rev);
        }
        if !recorded {
            return Ok(None);
        }
        let Some(bytes) = store::blob(ctx, rev) else {
            return Ok(None);
        };
        bytes
    } else {
        match files::read(
            Path::new(&root),
            &rel,
            limit.min(if board.is_some() {
                files::BOARD_LIMIT
            } else {
                files::ASSET_LIMIT
            }),
        ) {
            Ok(bytes) => bytes,
            Err(e)
                if e.code == pacer_foundation::api::Code::TooLarge
                    && limit < files::ASSET_LIMIT =>
            {
                return Ok(Some(empty(413)));
            }
            Err(e) => return Err(e),
        }
    };
    ok(
        bytes,
        typ,
        board.is_some(),
        method == "HEAD",
        param("theme"),
    )
    .map(Some)
}

pub const PREVIEW_CSP: &str = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' 'self'; style-src 'unsafe-inline' 'self'; img-src 'self' data: blob:; font-src 'self' data:; media-src 'self'; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-src 'none'; object-src 'none'; worker-src 'none'; require-trusted-types-for 'script'; trusted-types default";
pub fn security_headers(board: bool) -> Vec<(String, String)> {
    let csp = if board {
        PREVIEW_CSP.into()
    } else {
        PREVIEW_CSP
            .replace("sandbox allow-scripts", "sandbox")
            .replace("script-src 'unsafe-inline' 'self'", "script-src 'none'")
    };
    vec![
        ("content-security-policy".into(), csp),
        ("connection-allowlist".into(), "(response-origin)".into()),
        ("x-dns-prefetch-control".into(), "off".into()),
        ("x-content-type-options".into(), "nosniff".into()),
        ("cross-origin-resource-policy".into(), "cross-origin".into()),
        ("referrer-policy".into(), "no-referrer".into()),
        ("cache-control".into(), "no-store".into()),
    ]
}
pub fn empty(status: u16) -> Reply {
    Reply {
        status,
        headers: security_headers(true),
        body: Vec::new(),
    }
}
fn ok(
    bytes: Vec<u8>,
    typ: &str,
    board: bool,
    head: bool,
    theme: Option<&str>,
) -> Result<Reply, CoreError> {
    let body = if typ.starts_with("text/html") {
        crate::guard::with_scripts(&bytes, if board { theme } else { None }).map_err(internal)?
    } else {
        bytes
    };
    let mut headers = security_headers(board);
    headers.push(("content-type".into(), typ.into()));
    if head {
        headers.push(("content-length".into(), body.len().to_string()));
    }
    Ok(Reply {
        status: 200,
        headers,
        body: if head { Vec::new() } else { body },
    })
}
fn content_type(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => return None,
    })
}

#[cfg(test)]
#[path = "preview_tests.rs"]
mod tests;
