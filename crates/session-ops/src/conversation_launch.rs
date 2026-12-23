//! Attended CLI launch plans. Arguments are data, never a shell program.
#![allow(clippy::result_large_err)]
use crate::{
    conversation::{internal, invalid, refused, text},
    conversation_prepare::{Executor, command},
};
use pacer_foundation::{Ctx, api::CoreError, fsutil::write_private};
use pacer_session_host::run_dir::{RunSpec, SessionMode};
use pacer_store::{TaskStore, attachments};
use serde_json::{Value, json};
use std::path::Path;

pub(crate) struct PreparedLaunch {
    pub spec: RunSpec,
    pub identity: Option<String>,
    pub account_key: String,
    pub agent: String,
    pub model: Option<String>,
}

pub(crate) async fn prepare(
    ctx: &Ctx,
    task: &Value,
    dir: &Path,
    mut e: Executor,
    resume: Option<&str>,
) -> Result<PreparedLaunch, CoreError> {
    // `prepareAgentSession` is a call to the bundled agent-session plugin.
    pacer_plugin_ops::bundled::call_gate(ctx, "pacer-agent-session")?;
    let cwd = Path::new(text(task, "worktree"));
    std::fs::create_dir_all(dir).map_err(internal)?;
    let mut request = text(&task["brief"], "goal").to_string();
    if request.len() > 32768 {
        let prompt = dir.join("prompt.md");
        write_private(&prompt, request.as_bytes()).map_err(internal)?;
        request = format!(
            "Read the request in {} and continue this conversation.",
            json!(prompt)
        );
    }
    let id = if let Some(id) = resume {
        Some(id.to_string())
    } else if e.agent == "claude-code" {
        Some(uuid::Uuid::new_v4().to_string())
    } else if e.agent == "opencode" {
        let mut data = json!({"title":format!("pacer {}",text(task,"id")),"agent":"build"});
        if let Some(model) = &e.model {
            let (provider, model) = model
                .split_once('/')
                .filter(|(p, m)| !p.is_empty() && !m.is_empty())
                .ok_or_else(|| invalid("OpenCode models must use provider/model format."))?;
            data["model"] = json!({"providerID":provider,"id":model});
        }
        let output = command(
            &[
                e.binary.clone(),
                "api".into(),
                "--standalone".into(),
                "session.create".into(),
                "--data".into(),
                data.to_string(),
            ],
            cwd,
            &e.env,
        )
        .await?;
        let reply: Value = serde_json::from_str(&output)
            .map_err(|_| refused("Agent did not create a native session identity"))?;
        Some(
            reply["data"]["id"]
                .as_str()
                .filter(|id| pacer_sessions::params::valid_session_id(id))
                .ok_or_else(|| refused("Agent did not create a native session identity"))?
                .to_string(),
        )
    } else {
        None
    };
    if e.agent == "opencode"
        && let Some(resume) = resume
    {
        let output = command(
            &[
                e.binary.clone(),
                "api".into(),
                "--standalone".into(),
                "session.get".into(),
                "--param".into(),
                format!("sessionID={resume}"),
            ],
            cwd,
            &e.env,
        )
        .await?;
        let reply: Value = serde_json::from_str(&output)
            .map_err(|_| refused("Could not recover native session"))?;
        if reply["data"]["id"].as_str() != Some(resume) {
            return Err(refused("Could not recover native session"));
        }
    }
    let mut images = Vec::new();
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let draft = text(task, "sessionDraftId");
    if resume.is_none() && !draft.is_empty() {
        for meta in attachments::list_draft(&mut store, draft, ctx.now)?.unwrap_or_default() {
            // Only selected files claimed by this task are launch attachments.
            if !attachments::owned(&mut store, &meta.id, text(task, "id"))? {
                continue;
            }
            let file = attachments::read(&mut store, draft, &meta.id, ctx.now)?;
            if e.agent == "codex" && file.meta.mime.starts_with("image/") {
                images.extend(["-i".into(), file.path.display().to_string()]);
            } else {
                request.push_str(&format!(
                    "\n\nUse the attached file {} at {}.",
                    json!(file.meta.name),
                    json!(file.path)
                ));
            }
        }
    }
    // The run folder and, for a session with uploads, its own draft: never the folder of every draft.
    let mut folders = vec!["--add-dir".to_string(), dir.display().to_string()];
    if !draft.is_empty() {
        let own = ctx.pacer_home.join("attachments").join(draft);
        folders.extend(["--add-dir".into(), own.display().to_string()]);
    }
    let mut argv = vec![e.binary];
    if e.agent == "claude-code" {
        argv.extend(folders);
        if let Some(model) = &e.model {
            argv.extend(["--model".into(), model.clone()]);
        }
        if let Some(resume) = resume {
            argv.extend(["--resume".into(), resume.to_string()]);
        } else {
            if let Some(id) = &id {
                argv.extend(["--session-id".into(), id.clone()]);
            }
            argv.extend(["--".into(), request]);
        }
    } else if e.agent == "codex" {
        let mut help = vec![argv[0].clone()];
        if resume.is_some() {
            argv.push("resume".into());
            help.push("resume".into());
        }
        help.push("--help".into());
        // A shared daemon would keep the environment, and so the account, of whoever started it.
        // Only a CLI that says it has no such option goes without it.
        if command(&help, cwd, &e.env)
            .await
            .map_or(true, |help| has_option(&help, "--no-daemon"))
        {
            argv.push("--no-daemon".into());
        }
        argv.extend([
            "-C".into(),
            cwd.display().to_string(),
            "-s".into(),
            "workspace-write".into(),
        ]);
        argv.extend(folders);
        if let Some(model) = &e.model {
            argv.extend(["-m".into(), model.clone()]);
        }
        argv.extend(images);
        argv.extend(["--".into(), resume.map(str::to_string).unwrap_or(request)]);
    } else {
        argv.push("--standalone".into());
        if let Some(id) = &id {
            argv.extend(["--session".into(), id.clone()]);
        }
        if resume.is_none() {
            argv.extend(["--prompt".into(), request]);
        }
    }
    crate::conversation_reporting::prepare(&e.agent, dir, &mut argv)?;
    if e.agent == "opencode"
        && let Some(id) = &id
    {
        crate::conversation_reporting::opencode(dir, id, &mut e.env)?;
    }
    e.env
        .insert("PACER_HOME".into(), ctx.pacer_home.display().to_string());
    e.env.insert("PACER_ROLE".into(), "executor".into());
    e.env
        .insert("PACER_RUN_DIR".into(), dir.display().to_string());
    #[cfg(feature = "test-seams")]
    if let Some(value) = ctx.env.get("PACER_TEST_SESSION_HOST_STALL") {
        e.env
            .insert("PACER_TEST_SESSION_HOST_STALL".into(), value.clone());
    }
    #[cfg(feature = "test-seams")]
    if let Some(value) = ctx.env.get("PACER_TEST_SESSION_IDENTITY") {
        e.env
            .insert("PACER_TEST_SESSION_IDENTITY".into(), value.clone());
    }
    #[cfg(feature = "test-seams")]
    if ctx
        .env
        .get("PACER_TEST_SESSION_POST_SPAWN")
        .is_some_and(|v| v == "1")
    {
        e.env
            .insert("PACER_TEST_SESSION_POST_SPAWN".into(), "1".into());
    }
    let spec = RunSpec {
        dir: dir.to_path_buf(),
        argv,
        cwd: cwd.to_path_buf(),
        env: e.env,
        session: Some(SessionMode::Interactive),
        interaction_mode: Some("conversation".into()),
        // An agent session added to a task holds no claim on the task itself.
        task_id: (task["interactionMode"] == "conversation").then(|| text(task, "id").into()),
        umask: e.umask,
        keep_color: e.keep_color,
        ..Default::default()
    };
    Ok(PreparedLaunch {
        spec,
        identity: id,
        account_key: e.account_key,
        agent: e.agent,
        model: e.model,
    })
}

/// An option token of a CLI's help text, not a substring such as `--model-provider`.
pub(crate) fn has_option(help: &str, option: &str) -> bool {
    help.split(|c: char| c.is_whitespace() || matches!(c, ',' | '[' | ']' | '=' | '<'))
        .any(|word| word == option)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::{collections::BTreeMap, fs, os::unix::fs::PermissionsExt};

    fn executor(agent: &str, binary: &Path) -> Executor {
        Executor {
            agent: agent.into(),
            binary: binary.display().to_string(),
            model: Some("vendor/model".into()),
            env: BTreeMap::new(),
            umask: None,
            keep_color: vec![],
            account_key: "account".into(),
        }
    }

    #[tokio::test]
    async fn codex_create_and_resume_keep_hook_overrides_before_subcommand() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            tmp.path().into(),
            tmp.path().join("pacer"),
            Default::default(),
            1800000000.0,
        );
        let task = json!({"id":"t-20261211-211547-abcd","worktree":tmp.path(),"brief":{"goal":"request with spaces"},"sessionDraftId":"draft"});
        for resume in [None, Some("native-id")] {
            let dir = tmp
                .path()
                .join(if resume.is_some() { "resume" } else { "create" });
            let launch = prepare(
                &ctx,
                &task,
                &dir,
                executor("codex", Path::new("stub-codex")),
                resume,
            )
            .await
            .unwrap();
            let argv = launch.spec.argv;
            assert_eq!(
                &argv[..2],
                &["stub-codex", "--dangerously-bypass-hook-trust"]
            );
            let command = if resume.is_some() {
                argv.iter().position(|s| s == "resume").unwrap()
            } else {
                argv.iter().position(|s| s == "--no-daemon").unwrap()
            };
            // Seven hook events minus PostToolUseFailure, which codex does not know.
            assert_eq!(argv[..command].iter().filter(|s| *s == "-c").count(), 6);
            assert!(argv[..command].iter().any(|s| s.starts_with("hooks.Stop=")));
            let mut expected = vec![];
            if resume.is_some() {
                expected.push("resume".to_string());
            }
            // The stub has no help text, so nothing says it lacks the option.
            expected.push("--no-daemon".into());
            expected.extend([
                "-C".into(),
                tmp.path().display().to_string(),
                "-s".into(),
                "workspace-write".into(),
                "--add-dir".into(),
                dir.display().to_string(),
                "--add-dir".into(),
                ctx.pacer_home
                    .join("attachments/draft")
                    .display()
                    .to_string(),
                "-m".into(),
                "vendor/model".into(),
                "--".into(),
                resume.unwrap_or("request with spaces").into(),
            ]);
            assert_eq!(argv[command..], expected);
        }
    }

    #[tokio::test]
    async fn opencode_create_and_resume_use_native_identity_and_prompt_only_for_create() {
        let tmp = tempfile::tempdir().unwrap();
        let binary = tmp.path().join("stub-opencode");
        fs::write(&binary, "#!/bin/sh\ncase \"$3\" in\n session.create) test \"$4\" = --data || exit 1 ;;\n session.get) test \"$4\" = --param && test \"$5\" = sessionID=native-id || exit 1 ;;\n *) exit 1 ;;\nesac\nprintf '%s' '{\"data\":{\"id\":\"native-id\"}}'\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        let ctx = Ctx::with(
            tmp.path().into(),
            tmp.path().join("pacer"),
            Default::default(),
            1800000000.0,
        );
        let task = json!({"id":"t-20261211-211547-abcd","worktree":tmp.path(),"brief":{"goal":"request with spaces"},"sessionDraftId":"draft"});
        for resume in [None, Some("native-id")] {
            let launch = prepare(
                &ctx,
                &task,
                &tmp.path()
                    .join(if resume.is_some() { "resume" } else { "create" }),
                executor("opencode", &binary),
                resume,
            )
            .await
            .unwrap();
            assert_eq!(launch.identity.as_deref(), Some("native-id"));
            let mut expected = vec![
                binary.display().to_string(),
                "--standalone".into(),
                "--session".into(),
                "native-id".into(),
            ];
            if resume.is_none() {
                expected.extend(["--prompt".into(), "request with spaces".into()]);
            }
            assert_eq!(launch.spec.argv, expected);
            // The session reports its activity through a plugin of its own run folder.
            let config: Value =
                serde_json::from_str(&launch.spec.env["OPENCODE_CONFIG_CONTENT"]).unwrap();
            let folder = config["plugins"][0].as_str().unwrap();
            let source = fs::read_to_string(Path::new(folder).join("index.ts")).unwrap();
            assert!(
                source.contains("const sessionID = \"native-id\";"),
                "{source}"
            );
            assert!(source.contains(folder.trim_end_matches("/report-plugin")));
        }
    }
}
