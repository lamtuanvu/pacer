//! The non-internal startServer.fetch authentication checks, in wire order.
use axum::{
    body::Body,
    http::{HeaderValue, Request, StatusCode},
    response::Response,
};
use pacer_foundation::Ctx;
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
};
use subtle::ConstantTimeEq;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    Bearer,
    Cookie,
    Task,
    /// A canvas board preview: no cookie or bearer, the path token is the only key (ADR 0033).
    Preview,
}

pub enum Decision {
    Reject(Response),
    Health,
    AppAuth,
    Forward { auth: AuthKind },
}

/// A rejected app request becomes a native error page; status and message stay
/// the marker the front door renders with `serve::app_pages::app_page`.
#[derive(Debug, Clone)]
pub struct AppPage {
    pub message: &'static str,
    pub status: StatusCode,
}

pub fn safe_equal(left: &str, right: &str) -> bool {
    left.len() == right.len() && bool::from(left.as_bytes().ct_eq(right.as_bytes()))
}

/// ECMAScript String.prototype.trim whitespace (WhiteSpace and LineTerminator).
pub fn js_trim(value: &str) -> &str {
    super::js_trim::js_trim(value)
}

/// Why a token file cannot be trusted, judged from its own metadata (not through a link).
fn untrusted_token_file(meta: &fs::Metadata, euid: u32) -> Option<&'static str> {
    if meta.file_type().is_symlink() {
        Some("a symlink")
    } else if meta.is_dir() {
        None
    } else if !meta.is_file() {
        Some("not a regular file")
    } else if meta.uid() != euid {
        Some("owned by another user")
    } else {
        None
    }
}

pub fn ensure_token(ctx: &Ctx) -> io::Result<String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&ctx.pacer_home)?;
    fs::set_permissions(&ctx.pacer_home, fs::Permissions::from_mode(0o700))?;
    // Keep the lock file stable: unlinking it would allow concurrent locks on
    // different inodes. The OS releases the lock if the process exits.
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(ctx.pacer_home.join(".token.lock"))?;
    lock.lock()?;
    let path = ctx.pacer_home.join("token");
    // A token file we cannot trust (a symlink, not a regular file, owned by another user, for
    // example left by an earlier `sudo pacer serve`) is replaced, not read or chmodded: the
    // service must still start, and the client refuses such a file.
    let untrusted = match fs::symlink_metadata(&path) {
        Ok(meta) => untrusted_token_file(&meta, nix::unistd::geteuid().as_raw()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if let Some(why) = untrusted {
        eprintln!("pacer: the token file was {why}; replacing it with a fresh private file");
    } else {
        match fs::read_to_string(&path) {
            Ok(token) if !js_trim(&token).is_empty() => {
                // SEC-7: a token file left with another mode (an older release, a restore from
                // backup) is repaired here, so a client that refuses an unsafe file works after a
                // restart.
                if fs::metadata(&path)?.permissions().mode() & 0o7777 != 0o600 {
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
                }
                return Ok(js_trim(&token).to_owned());
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    let token = hex::encode(rand::random::<[u8; 24]>());
    let temp = ctx.pacer_home.join(format!(
        ".token.{}.tmp",
        hex::encode(rand::random::<[u8; 12]>())
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        writeln!(file, "{token}")?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    let _ = fs::remove_file(&temp);
    result?;
    Ok(token)
}

fn reject(status: StatusCode, body: &'static str, app_message: Option<&'static str>) -> Decision {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    // The Bun listener's Host rejection has no Content-Type. Its other string
    // responses use Bun's exact default, rather than axum's spaced parameter.
    if status != StatusCode::MISDIRECTED_REQUEST {
        response.headers_mut().insert(
            "content-type",
            HeaderValue::from_static("text/plain;charset=utf-8"),
        );
    }
    if let Some(message) = app_message {
        response
            .extensions_mut()
            .insert(AppPage { message, status });
    }
    Decision::Reject(response)
}

/// True when no segment is empty, `.` or `..` (a trailing slash is allowed) and the path has no
/// encoded dot, slash or backslash. Clients never send other forms; Bun would rewrite them.
fn normalized(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let lower = rest.to_ascii_lowercase();
    if lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || rest.contains('\\')
    {
        return false;
    }
    let segments: Vec<&str> = rest.split('/').collect();
    let last = segments.len() - 1;
    segments
        .iter()
        .enumerate()
        .all(|(i, segment)| !matches!(*segment, "." | "..") && (!segment.is_empty() || i == last))
}

pub fn classify<B>(req: &Request<B>, port: u16, token: &str, ctx: &Ctx) -> Decision {
    // The listener binds loopback; also reject a non-loopback source before a
    // hostile preview reaches either the native route or the TypeScript proxy.
    let path = req.uri().path();
    if (path == "/canvas-preview" || path.starts_with("/canvas-preview/"))
        && req
            .extensions()
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .is_some_and(|peer| !peer.0.ip().is_loopback())
    {
        return reject(
            StatusCode::MISDIRECTED_REQUEST,
            "misdirected request\n",
            None,
        );
    }
    let header = |name: &str| super::header_value(req.headers(), name);
    let hosts = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    if !hosts
        .iter()
        .any(|host| Some(host.as_str()) == header("host").as_deref())
    {
        return reject(
            StatusCode::MISDIRECTED_REQUEST,
            "misdirected request\n",
            None,
        );
    }
    let path = req.uri().path();
    // Preview refusals have one wire representation, including malformed paths.
    // Host has already been checked; no cookie, bearer or operation identity is read.
    if path == "/canvas-preview" || path.starts_with("/canvas-preview/") {
        if !normalized(path) {
            return Decision::Reject(super::canvas_preview::response(
                pacer_canvas::preview::empty(404),
            ));
        }
        if req.method() != "GET" && req.method() != "HEAD" {
            return Decision::Reject(super::canvas_preview::response(
                pacer_canvas::preview::empty(405),
            ));
        }
        return Decision::Forward {
            auth: AuthKind::Preview,
        };
    }
    if !normalized(path) {
        return reject(StatusCode::BAD_REQUEST, "bad request\n", None);
    }
    if path.starts_with("/_internal/") {
        return reject(StatusCode::NOT_FOUND, "not found\n", None);
    }
    let app = path.starts_with("/app/");
    if req.method() == "OPTIONS" {
        return reject(
            StatusCode::METHOD_NOT_ALLOWED,
            "method not allowed\n",
            app.then_some("Method not allowed."),
        );
    }
    if req.method() == "GET" && path == "/health" {
        return Decision::Health;
    }
    if path == "/app/auth" {
        return Decision::AppAuth;
    }
    if safe_equal(
        header("authorization").as_deref().unwrap_or(""),
        &format!("Bearer {token}"),
    ) {
        return Decision::Forward {
            auth: AuthKind::Bearer,
        };
    }
    // Only the core can validate a scoped grant (`pwg_`, `pet_`, `pag_`, `prg_`). The front
    // door limits its transport before forwarding it with the internal generation credential.
    let authorization = header("authorization");
    let bearer = authorization
        .as_deref()
        .unwrap_or("")
        .strip_prefix("Bearer ")
        .unwrap_or("");
    // A run grant is its own principal. With the core off, reject it here before
    // any route can reinterpret an expired credential as an operator or executor.
    if bearer.starts_with("prg_") && pacer_foundation::core_off::is_off() {
        let live = rusqlite::Connection::open_with_flags(
            ctx.pacer_home.join("state/tasks.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()
        .and_then(|db| {
            pacer_workflow_run::grant::verify(&db, bearer, ctx.now)
                .ok()
                .flatten()
        });
        if live.is_none() {
            // Judge the credential before refusing the requested operation, just as
            // the scoped handler does for the other bearer kinds.
            return reject(StatusCode::UNAUTHORIZED, "unauthorized\n", None);
        }
    }
    if bearer.len() == 68
        && ["pwg_", "pet_", "pag_", "prg_"]
            .iter()
            .any(|prefix| bearer.starts_with(prefix))
        && bearer[4..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        // The assistant grant (`pag_`) is a third, narrower credential: one operation, `assistant.tool`.
        // The workflow run grant (`prg_`, API-5b) posts operations; the core checks that it is
        // live, that the operation is a run-grant one and that the target is in its own run.
        if req.method() == "POST"
            && ((bearer.starts_with("pwg_") || bearer.starts_with("prg_"))
                && path.starts_with("/v3/ops/")
                || bearer.starts_with("pet_")
                    && (path == "/v3/ops/dispatch.enforcement.denied"
                        || path.strip_prefix("/v3/ops/").is_some_and(|op| {
                            crate::caller_role::STEP_SELF_OPS.contains(&op)
                                || pacer_workflow_run::participant::is_read(op)
                        }))
                || bearer.starts_with("pag_") && path == "/v3/ops/assistant.tool")
        {
            return Decision::Forward {
                auth: AuthKind::Task,
            };
        }
        return reject(StatusCode::FORBIDDEN, "forbidden\n", None);
    }
    let api = path.starts_with("/v3/");
    let cookie_header = header("cookie");
    let cookie = cookie_header
        .as_deref()
        .unwrap_or("")
        .split(';')
        .map(js_trim)
        .find_map(|part| part.strip_prefix("pacer_session="));
    if !(app || api)
        || !cookie.is_some_and(|value| {
            !value.is_empty() && super::sessions::check(ctx, value).unwrap_or(false)
        })
    {
        return reject(
            StatusCode::UNAUTHORIZED,
            "unauthorized\n",
            app.then_some("Session ended. Run `pacer open`."),
        );
    }
    if path == "/v3/session/exchange" {
        return reject(StatusCode::FORBIDDEN, "forbidden\n", None);
    }
    // Every task-owned session endpoint, including independent agent sessions,
    // requires Origin even for cookie-authenticated GET/WebSocket requests.
    let session_route = api
        && (path.starts_with("/v3/tasks/") || path.starts_with("/v3/terminals/"))
        && path.ends_with("/session");
    let local_origin = hosts
        .iter()
        .any(|host| header("origin").as_deref() == Some(format!("http://{host}").as_str()));
    if (session_route && !local_origin)
        || header("sec-fetch-site").is_some_and(|site| site != "same-origin" && site != "none")
        || (req.method() != "GET"
            && req.method() != "HEAD"
            && (!local_origin || header("x-pacer-client").as_deref() != Some("app")))
    {
        return reject(
            StatusCode::FORBIDDEN,
            "forbidden\n",
            app.then_some("Forbidden."),
        );
    }
    Decision::Forward {
        auth: AuthKind::Cookie,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use axum::http::{Method, Request};
    use std::collections::HashMap;

    #[test]
    fn ensure_token_repairs_the_mode_of_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ph");
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join("token");
        std::fs::write(&path, "abc\n").unwrap();
        std::fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let ctx = Ctx::with(dir.path().to_owned(), home, HashMap::new(), 0.0);
        assert_eq!(ensure_token(&ctx).unwrap(), "abc");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
            0o600
        );
    }

    #[test]
    fn ensure_token_replaces_a_symlinked_token_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ph");
        std::fs::create_dir_all(&home).unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::write(&target, "outside\n").unwrap();
        std::fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        let path = home.join("token");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let ctx = Ctx::with(dir.path().to_owned(), home, HashMap::new(), 0.0);
        let token = ensure_token(&ctx).unwrap();
        assert_ne!(token, "outside");
        let meta = fs::symlink_metadata(&path).unwrap();
        assert!(meta.is_file() && !meta.file_type().is_symlink());
        assert_eq!(meta.permissions().mode() & 0o7777, 0o600);
        assert_eq!(fs::read_to_string(&target).unwrap(), "outside\n");
        assert_eq!(fs::read_to_string(&path).unwrap().trim(), token);
    }

    #[test]
    fn a_token_file_owned_by_another_user_is_untrusted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        std::fs::write(&path, "abc\n").unwrap();
        let meta = fs::symlink_metadata(&path).unwrap();
        let mine = nix::unistd::geteuid().as_raw();
        assert_eq!(untrusted_token_file(&meta, mine), None);
        assert_eq!(
            untrusted_token_file(&meta, mine.wrapping_add(1)),
            Some("owned by another user")
        );
    }

    #[test]
    fn ensure_token_replaces_a_token_file_that_is_not_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ph");
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join("token");
        nix::unistd::mkfifo(&path, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
        let ctx = Ctx::with(dir.path().to_owned(), home, HashMap::new(), 0.0);
        let token = ensure_token(&ctx).unwrap();
        assert!(fs::symlink_metadata(&path).unwrap().is_file());
        assert_eq!(fs::read_to_string(&path).unwrap().trim(), token);
    }

    const PORT: u16 = 4317;
    const SERVICE_TOKEN: &str = "service-token";
    const HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[derive(Debug, PartialEq, Eq)]
    enum Verdict {
        /// Forwarded to the core with the task-grant header.
        Task,
        Rejected(StatusCode),
        /// Bearer, cookie, health or app-auth: never a scoped credential.
        Unscoped,
    }

    fn verdict(method: Method, path: &str, bearer: &str) -> Verdict {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", format!("127.0.0.1:{PORT}"))
            .header("authorization", format!("Bearer {bearer}"))
            .body(())
            .unwrap();
        let ctx = Ctx::with(
            "/nonexistent".into(),
            "/nonexistent".into(),
            HashMap::new(),
            1.0,
        );
        match classify(&request, PORT, SERVICE_TOKEN, &ctx) {
            Decision::Forward {
                auth: AuthKind::Task,
            } => Verdict::Task,
            Decision::Forward { .. } | Decision::Health | Decision::AppAuth => Verdict::Unscoped,
            Decision::Reject(response) => Verdict::Rejected(response.status()),
        }
    }

    const ASSISTANT: &str = "pag_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn assistant_grant_forwards_only_its_one_operation() {
        assert_eq!(
            verdict(Method::POST, "/v3/ops/assistant.tool", ASSISTANT),
            Verdict::Task
        );
        for path in [
            "/v3/ops/assistant.status",
            "/v3/ops/assistant.ask",
            "/v3/ops/task.get",
            "/v3/ops/dispatch.child",
            "/v3/snapshot",
            "/v3/assistant/turns/turn-1/stream",
            "/v2/ops/assistant.tool",
        ] {
            assert_eq!(
                verdict(Method::POST, path, ASSISTANT),
                Verdict::Rejected(StatusCode::FORBIDDEN),
                "{path}"
            );
        }
        assert_eq!(
            verdict(Method::GET, "/v3/ops/assistant.tool", ASSISTANT),
            Verdict::Rejected(StatusCode::FORBIDDEN)
        );
    }

    #[test]
    fn a_malformed_assistant_grant_is_never_a_task_grant() {
        // Wrong length, uppercase hex and a wrong prefix all fall through to the session path.
        for bearer in [
            "pag_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde".to_string(),
            format!("pag_{}", "A".repeat(64)),
            format!("pag_{}", HEX.replace('a', "g")),
            format!("pwag_{HEX}"),
        ] {
            assert_ne!(
                verdict(Method::POST, "/v3/ops/assistant.tool", &bearer),
                Verdict::Task,
                "{bearer}"
            );
        }
    }

    #[test]
    fn work_and_enforcement_grants_keep_their_own_routes() {
        let work = format!("pwg_{HEX}");
        assert_eq!(
            verdict(Method::POST, "/v3/ops/assistant.tool", &work),
            Verdict::Task
        );
        assert_eq!(
            verdict(Method::POST, "/v3/ops/task.get", &work),
            Verdict::Task
        );
        assert_eq!(
            verdict(Method::POST, "/v3/snapshot", &work),
            Verdict::Rejected(StatusCode::FORBIDDEN)
        );
        let enforcement = format!("pet_{HEX}");
        assert_eq!(
            verdict(
                Method::POST,
                "/v3/ops/dispatch.enforcement.denied",
                &enforcement
            ),
            Verdict::Task
        );
        assert_eq!(
            verdict(Method::POST, "/v3/ops/assistant.tool", &enforcement),
            Verdict::Rejected(StatusCode::FORBIDDEN)
        );
    }

    #[test]
    fn a_run_grant_forwards_operation_posts_for_the_core_to_verify() {
        // The core, not the front door, decides which operations and which run the grant covers.
        let run = format!("prg_{HEX}");
        for path in [
            "/v3/ops/run.get",
            "/v3/ops/run.publish",
            "/v3/ops/run.submit_graph",
            "/v3/ops/run.choose",
            "/v3/ops/run.decide",
            "/v3/ops/step.retry",
            "/v3/ops/step.skip",
            "/v3/ops/question.answer",
            "/v3/ops/run.answer",
            "/v3/ops/run.start",
        ] {
            assert_eq!(verdict(Method::POST, path, &run), Verdict::Task, "{path}");
        }
    }

    #[test]
    fn a_run_grant_is_refused_off_the_operation_route() {
        let run = format!("prg_{HEX}");
        for path in [
            "/v3/snapshot",
            "/v3/events",
            "/v3/hello",
            "/v3/session/exchange",
            "/v3/tasks/t-1/log",
            "/v3/tasks/t-1/session",
            "/v2/ops/run.get",
            "/v3/ops",
            "/app/x",
            "/other",
        ] {
            assert_eq!(
                verdict(Method::POST, path, &run),
                Verdict::Rejected(StatusCode::FORBIDDEN),
                "{path}"
            );
        }
        for method in [Method::GET, Method::HEAD, Method::PUT, Method::DELETE] {
            assert_eq!(
                verdict(method.clone(), "/v3/ops/run.get", &run),
                Verdict::Rejected(StatusCode::FORBIDDEN),
                "{method}"
            );
        }
    }

    #[test]
    fn a_malformed_run_grant_is_never_a_task_grant() {
        for bearer in [
            format!("prg_{}", &HEX[1..]),
            format!("prg_{HEX}0"),
            format!("prg_{}", "A".repeat(64)),
            format!("prg_{}", HEX.replace('a', "g")),
            format!("prgx{HEX}"),
        ] {
            assert_eq!(
                verdict(Method::POST, "/v3/ops/run.get", &bearer),
                Verdict::Rejected(StatusCode::UNAUTHORIZED),
                "{bearer}"
            );
        }
    }

    fn preview(method: Method, path: &str, host: &str) -> Decision {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", host)
            .body(())
            .unwrap();
        let ctx = Ctx::with(
            "/nonexistent".into(),
            "/nonexistent".into(),
            HashMap::new(),
            1.0,
        );
        classify(&request, PORT, SERVICE_TOKEN, &ctx)
    }

    #[test]
    fn a_cookieless_preview_get_forwards_without_credentials() {
        let host = format!("127.0.0.1:{PORT}");
        let path = format!("/canvas-preview/{HEX}/base/a.html");
        for method in [Method::GET, Method::HEAD] {
            assert!(matches!(
                preview(method, &path, &host),
                Decision::Forward {
                    auth: AuthKind::Preview
                }
            ));
        }
    }

    #[test]
    fn a_non_loopback_preview_peer_is_rejected_before_token_lookup() {
        let mut request = Request::builder()
            .uri(format!("/canvas-preview/{HEX}/base/a.html"))
            .header("host", format!("127.0.0.1:{PORT}"))
            .body(())
            .unwrap();
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                [192, 0, 2, 1],
                1234,
            ))));
        let ctx = Ctx::with(
            "/nonexistent".into(),
            "/nonexistent".into(),
            HashMap::new(),
            1.0,
        );
        let Decision::Reject(reply) = classify(&request, PORT, SERVICE_TOKEN, &ctx) else {
            panic!("non-loopback peer reached route");
        };
        assert_eq!(reply.status(), StatusCode::MISDIRECTED_REQUEST);
    }

    #[test]
    fn a_preview_with_another_method_is_405() {
        let host = format!("127.0.0.1:{PORT}");
        let path = format!("/canvas-preview/{HEX}/base/a.html");
        for method in [Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS] {
            let Decision::Reject(response) = preview(method.clone(), &path, &host) else {
                panic!("{method} was not rejected");
            };
            assert_eq!(
                response.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{method}"
            );
        }
    }

    #[test]
    fn a_preview_with_a_foreign_host_or_encoded_dots_is_refused() {
        let path = format!("/canvas-preview/{HEX}/base/a.html");
        let Decision::Reject(response) = preview(Method::GET, &path, "evil.example") else {
            panic!("foreign host was forwarded");
        };
        assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
        let host = format!("127.0.0.1:{PORT}");
        for path in [
            format!("/canvas-preview/{HEX}/base/%2e%2e/secret.html"),
            format!("/canvas-preview/{HEX}/base/..%2fsecret.html"),
            format!("/canvas-preview/{HEX}/base/../secret.html"),
        ] {
            let Decision::Reject(response) = preview(Method::GET, &path, &host) else {
                panic!("{path} was forwarded");
            };
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[test]
    fn the_service_bearer_still_authenticates_every_route() {
        for (method, path) in [
            (Method::POST, "/v3/ops/assistant.tool"),
            (Method::GET, "/v3/snapshot"),
        ] {
            assert_eq!(
                verdict(method, path, SERVICE_TOKEN),
                Verdict::Unscoped,
                "{path}"
            );
        }
    }
}
