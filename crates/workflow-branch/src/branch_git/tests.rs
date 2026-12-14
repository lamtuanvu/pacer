use super::*;

#[test]
fn refs_cannot_be_options_revisions_or_paths() {
    for value in [
        "-c",
        "--upload-pack=evil",
        "a..b",
        "a^{commit}",
        "a@{1}",
        "a b",
        "a\nb",
        "a\\b",
        "a.lock",
        "/tmp/x",
        ".hidden",
        "a/",
        "a//b",
        "a:",
    ] {
        assert!(!valid_ref(value), "{value:?}");
    }
    for value in [
        "main",
        "origin/main",
        "refs/heads/pacer/task",
        "a-b_c",
        "feature/café",
    ] {
        assert!(valid_ref(value), "{value}");
    }
    assert!(!valid_id("../run"));
}

#[test]
fn only_fixed_operations_and_environment_are_forwarded() {
    for args in [
        vec!["-c", "alias.run=!echo bad", "run"],
        vec!["-C", "/tmp", "status"],
        vec!["config", "x", "y"],
        vec!["merge", "--evil"],
        vec!["status", "--porcelain", "extra"],
    ] {
        assert!(writer_request(&args).is_err());
    }
    assert_eq!(
        writer_request(&["worktree", "add", "-q", "/ignored", "main"])
            .ok()
            .flatten(),
        Some(vec!["integration-create".into()])
    );
    assert_eq!(
        writer_request(&["merge", "--abort"]).ok().flatten(),
        Some(vec!["merge-abort".into()])
    );
    assert!(matches!(
        writer_request(&["status", "--porcelain"]),
        Ok(None)
    ));
    let ctx = Ctx::with(
        "/fixture".into(),
        "/fixture/pacer".into(),
        [
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
            "GIT_DIR",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_EXEC_PATH",
            "GIT_NAMESPACE",
            "GIT_CEILING_DIRECTORIES",
            "PACER_SECRET",
            "USER",
            "UNRELATED",
        ]
        .into_iter()
        .map(|key| (key.into(), "poison".into()))
        .collect(),
        0.0,
    );
    let cmd = git_command(&ctx);
    let env = cmd
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|v| v.to_string_lossy().into_owned()),
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    assert!(!env.contains_key("GIT_CONFIG_NOSYSTEM"));
    assert_eq!(env.get("GIT_OPTIONAL_LOCKS"), Some(&Some("0".into())));
    assert!(!env.contains_key("GIT_CONFIG_GLOBAL"));
    assert_eq!(env.get("GIT_TERMINAL_PROMPT"), Some(&Some("0".into())));
    for key in [
        "HOME",
        "PATH",
        "SSH_ASKPASS",
        "SSH_ASKPASS_REQUIRE",
        "GIT_ASKPASS",
        "GIT_TERMINAL_PROMPT",
        "ALL_PROXY",
        "CURL_CA_BUNDLE",
        "NODE_EXTRA_CA_CERTS",
        "LANG",
        "LC_ALL",
        "SSH_AUTH_SOCK",
        "GIT_SSH_COMMAND",
        "GH_TOKEN",
        "GCM_INTERACTIVE",
        "HTTPS_PROXY",
    ] {
        assert!(allowed(key), "{key}");
    }
    assert!(!env.values().any(|value| value.as_deref() == Some("poison")));
    assert_eq!(env.get("GIT_ASKPASS"), Some(&Some("true".into())));
    let mut inherited = ctx.clone();
    for key in [
        "GIT_ASKPASS",
        "SSH_ASKPASS",
        "SSH_ASKPASS_REQUIRE",
        "GIT_TERMINAL_PROMPT",
    ] {
        inherited.env.insert(key.into(), "inherited".into());
    }
    let cmd = git_command(&inherited);
    let env = cmd.get_envs().collect::<std::collections::HashMap<_, _>>();
    for key in [
        "GIT_ASKPASS",
        "SSH_ASKPASS",
        "SSH_ASKPASS_REQUIRE",
        "GIT_TERMINAL_PROMPT",
    ] {
        assert_eq!(
            env.get(std::ffi::OsStr::new(key)),
            Some(&Some(std::ffi::OsStr::new("inherited"))),
            "{key}"
        );
    }
    for request in [
        vec!["-c", "alias.run=!echo bad", "run"],
        vec!["merge", "-c"],
        vec!["integration-create", "/tmp"],
    ] {
        assert!(
            operation_command(
                &ctx,
                "run_fixture",
                &request.into_iter().map(str::to_owned).collect::<Vec<_>>(),
                |_, _| unreachable!("invalid requests cannot read the run store"),
            )
            .is_err()
        );
    }
}
