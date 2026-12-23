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
