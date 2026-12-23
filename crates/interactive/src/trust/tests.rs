#![allow(clippy::unwrap_used)]
use super::*;

fn setup(config: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(".claude.json");
    fs::write(&file, config).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let folder = dir.path().join("wt");
    fs::create_dir(&folder).unwrap();
    (dir, file, folder)
}

fn read(file: &Path) -> Value {
    serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
}

#[test]
fn a_grant_touches_only_its_entries_and_keeps_the_mode() {
    let (dir, file, folder) =
        setup(r#"{"z":1,"oauthAccount":{"x":"y"},"projects":{"/other":{"a":1}}}"#);
    let root = dir.path().join("main");
    fs::create_dir(&root).unwrap();
    grant(&file, &folder, Some(&root)).unwrap();
    let config = read(&file);
    assert_eq!(config["z"], 1);
    assert_eq!(config["oauthAccount"]["x"], "y");
    assert_eq!(config["projects"]["/other"], json!({"a": 1}));
    let key = fs::canonicalize(&folder).unwrap().display().to_string();
    assert_eq!(config["projects"][key]["hasTrustDialogAccepted"], true);
    let key = fs::canonicalize(&root).unwrap().display().to_string();
    let entry = &config["projects"][key];
    assert_eq!(entry["hasClaudeMdExternalIncludesWarningShown"], true);
    // The repository itself is never trusted, only the import prompt is answered.
    assert!(entry.get("hasTrustDialogAccepted").is_none());
    let mode = fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let names: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names.len(), 3, "{names:?}");
    let before = fs::metadata(&file).unwrap().modified().unwrap();
    grant(&file, &folder, Some(&root)).unwrap();
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), before);
}

#[test]
fn a_config_that_is_absent_odd_or_locked_is_left_alone() {
    let (dir, file, folder) = setup("[]");
    assert!(grant(&file, &folder, None).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "[]");
    fs::write(&file, r#"{"projects":[]}"#).unwrap();
    assert!(grant(&file, &folder, None).is_err());
    assert_eq!(grant(&dir.path().join("none"), &folder, None), Err(ABSENT));
    fs::write(&file, "{}").unwrap();
    fs::create_dir(dir.path().join(".claude.json.lock")).unwrap();
    assert_eq!(
        grant(&file, &folder, None),
        Err("the Claude config file is locked by another process")
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "{}");
    assert!(dir.path().join(".claude.json.lock").exists());
}

#[test]
fn a_refused_mcp_server_stays_refused_and_an_unreadable_answer_fails_closed() {
    let (dir, file, folder) = setup("{}");
    let key = folder.display().to_string();
    fs::write(
        &file,
        json!({"projects": {key: {"enabledMcpjsonServers": ["a", "b"]}}}).to_string(),
    )
    .unwrap();
    fs::create_dir(folder.join(".claude")).unwrap();
    let local = folder.join(".claude/settings.local.json");
    fs::write(&local, r#"{"disabledMcpjsonServers":["b"]}"#).unwrap();
    let choices = mcp_choices(&file, &[&folder]).unwrap();
    assert_eq!(choices.enabled, ["a"]);
    assert_eq!(choices.disabled, ["b"]);
    fs::write(&local, "{").unwrap();
    assert!(mcp_choices(&file, &[&folder]).is_err());
    let none = dir.path().join("none");
    assert_eq!(mcp_choices(&none, &[dir.path()]), Ok(Choices::default()));
}

#[test]
fn the_config_file_follows_the_account_folder() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    assert_eq!(config_file(&Env::new(), home), home.join(".claude.json"));
    let env = Env::from([("CLAUDE_CONFIG_DIR".to_owned(), "/acct".to_owned())]);
    assert_eq!(config_file(&env, home), Path::new("/acct/.claude.json"));
    fs::create_dir(home.join(".claude")).unwrap();
    fs::write(home.join(".claude/.config.json"), "{}").unwrap();
    assert_eq!(
        config_file(&Env::new(), home),
        home.join(".claude/.config.json")
    );
}

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.email=t@example.test", "-c", "user.name=t"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// Refuses `server` in `folder` the way Claude's dialog stores it.
fn refuse(folder: &Path, server: &str) {
    fs::create_dir_all(folder.join(".claude")).unwrap();
    fs::write(
        folder.join(".claude/settings.local.json"),
        json!({"disabledMcpjsonServers": [server]}).to_string(),
    )
    .unwrap();
}

#[test]
fn a_server_refused_in_any_folder_of_the_source_checkout_stays_refused() {
    let dir = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(dir.path()).unwrap();
    let file = home.join(".claude.json");
    fs::write(&file, "{}").unwrap();
    let task = home.join("task");
    fs::create_dir(&task).unwrap();
    let main = home.join("main");
    fs::create_dir(&main).unwrap();
    git(&main, &["init", "-q"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "i"]);
    let (one, two) = (home.join("one"), home.join("two"));
    git(
        &main,
        &["worktree", "add", "-q", "-b", "one", one.to_str().unwrap()],
    );
    // A linked worktree made from a linked worktree.
    git(
        &one,
        &["worktree", "add", "-q", "-b", "two", two.to_str().unwrap()],
    );
    refuse(&main, "by-main");
    refuse(&two, "by-top");
    for checkout in [&main, &two] {
        fs::create_dir_all(checkout.join("sub/deep")).unwrap();
        refuse(&checkout.join("sub/deep"), "by-sub");
    }
    let asked = |repo: &Path| {
        let source = Checkout::of(repo);
        assert_eq!(source.root.as_deref(), Some(main.as_path()));
        let mut notes = String::new();
        let choices = answer_prompts(&file, &task, true, repo, &source, &mut notes);
        assert!(notes.is_empty(), "{notes}");
        choices.unwrap().disabled
    };
    // A subfolder of an ordinary checkout, and of a worktree of a worktree.
    assert_eq!(asked(&main.join("sub/deep")), ["by-main", "by-sub"]);
    assert_eq!(
        asked(&two.join("sub/deep")),
        ["by-main", "by-sub", "by-top"]
    );
    assert_eq!(asked(&two), ["by-main", "by-top"]);
    // An answer that cannot be read may be a refusal: nothing is approved for the person.
    fs::write(two.join(".claude/settings.local.json"), "{").unwrap();
    let mut notes = String::new();
    let source = Checkout::of(&two.join("sub/deep"));
    let repo = two.join("sub/deep");
    assert!(answer_prompts(&file, &task, true, &repo, &source, &mut notes).is_none());
    assert!(notes.contains("not pre-approved"), "{notes}");
}

#[test]
fn a_bare_repository_has_no_root_to_answer_for() {
    let dir = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(dir.path()).unwrap();
    let (seed, bare, tree) = (home.join("seed"), home.join("r.git"), home.join("tree"));
    fs::create_dir(&seed).unwrap();
    git(&seed, &["init", "-q"]);
    git(&seed, &["commit", "-q", "--allow-empty", "-m", "i"]);
    git(&home, &["clone", "-q", "--bare", "seed", "r.git"]);
    git(
        &bare,
        &["worktree", "add", "-q", "-b", "t", tree.to_str().unwrap()],
    );
    let source = Checkout::of(&tree);
    assert_eq!(source.top, Some(tree));
    assert_eq!(source.main, Some(home.clone()));
    assert_eq!(source.root, None);
    assert_eq!(Checkout::of(&home), Checkout::default());
}

#[test]
fn a_linked_config_stays_a_link_and_grants_at_the_same_time_all_land() {
    let (dir, file, _) = setup(r#"{"keep":1}"#);
    let link = dir.path().join("link.json");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let folders: Vec<PathBuf> = (0..6).map(|n| dir.path().join(format!("w{n}"))).collect();
    std::thread::scope(|scope| {
        for folder in &folders {
            fs::create_dir(folder).unwrap();
            let link = &link;
            scope.spawn(move || grant(link, folder, None).unwrap());
        }
    });
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    let config = read(&file);
    assert_eq!(config["keep"], 1);
    for folder in &folders {
        let key = fs::canonicalize(folder).unwrap().display().to_string();
        assert_eq!(config["projects"][key]["hasTrustDialogAccepted"], true);
    }
}

#[test]
fn an_old_copy_of_the_account_state_is_swept_and_a_fresh_one_is_left() {
    let (dir, file, folder) = setup("{}");
    let old = dir.path().join(".claude.json.pacer-trust-old.tmp");
    let new = dir.path().join(".claude.json.pacer-trust-new.tmp");
    let other = dir.path().join("mine.tmp");
    for path in [&old, &new, &other] {
        fs::write(path, "{}").unwrap();
    }
    let past = std::time::SystemTime::now() - Duration::from_secs(120);
    for path in [&old, &other] {
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(past).unwrap();
    }
    grant(&file, &folder, None).unwrap();
    assert!(!old.exists() && new.exists() && other.exists());
}

#[test]
fn a_decomposed_folder_name_is_keyed_as_claude_keys_it() {
    let (dir, file, _) = setup("{}");
    let folder = dir.path().join("cafe\u{301}");
    fs::create_dir(&folder).unwrap();
    grant(&file, &folder, None).unwrap();
    let config = read(&file);
    let keys: Vec<&String> = config["projects"].as_object().unwrap().keys().collect();
    assert!(!keys.is_empty());
    for key in keys {
        assert!(key.ends_with("caf\u{e9}"), "{key:?}");
    }
}
