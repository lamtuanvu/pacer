//! Skill files follow the plugin that brings them (`syncPluginSkills` of `src/install/plugin-skills.ts`): when
//! a plugin is enabled its skill text is taken once and written to every connected agent, and when it is
//! disabled or removed the files go away from every one of them.
use crate::{
    reconcile::{IntegrationResult, reconcile_integrations, refuse_integrations},
    skill::usable_folder,
    skill_sources::{BODY_MAX_BYTES, SkillSource, skills_for},
};
use pacer_agent_connect::{
    ops::{Registry, engine},
    record::Manifest,
};
use pacer_foundation::{Ctx, api::CoreError, fsutil::write_json_atomic};
use pacer_js_json::js_semantics::trim;
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// What changed: one plugin, as the plugin registry holds it after the change.
pub struct Change<'a> {
    pub id: &'a str,
    /// It was just enabled: its skill text is taken now.
    pub taking: bool,
    /// Its manifest declares skills, whatever its state is.
    pub contributes: bool,
    /// The folder of an installed plugin.
    pub dir: Option<&'a Path>,
}

/// Reads one file of a plugin's folder as text (`readBundleFile`). The path comes from the plugin: it must
/// stay inside the folder and name a small regular file with one link. No link at its end is followed, and
/// a special file never blocks.
pub fn read_bundle_file(dir: &Path, file: &str) -> Result<String, String> {
    let bad = |part: &str| matches!(part, "" | "." | "..");
    if file.encode_utf16().count() > 256 || file.contains(['\0', '\\']) || file.split('/').any(bad)
    {
        return Err("the file path is not a path inside the plugin folder".into());
    }
    let io = |e: std::io::Error| e.to_string();
    let root = fs::canonicalize(dir).map_err(io)?;
    let path = root.join(file);
    let resolved = fs::canonicalize(&path).map_err(io)?;
    if resolved == root || !resolved.starts_with(&root) {
        return Err("the file resolves outside the plugin folder".into());
    }
    let named = fs::symlink_metadata(&path).map_err(io)?;
    if named.is_symlink() {
        return Err("the file is a symbolic link".into());
    }
    let opened = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&resolved)
        .map_err(io)?;
    let meta = opened.metadata().map_err(io)?;
    if !meta.is_file() {
        return Err("the file is not a regular file".into());
    }
    if meta.nlink() != 1 {
        return Err("the file has more than one link".into());
    }
    if (meta.dev(), meta.ino()) != (named.dev(), named.ino()) {
        return Err("the file changed while it was read".into());
    }
    let mut bytes = Vec::new();
    let most = BODY_MAX_BYTES as u64 + 1;
    opened.take(most).read_to_end(&mut bytes).map_err(io)?;
    if bytes.len() > BODY_MAX_BYTES {
        return Err(format!("the file is over {BODY_MAX_BYTES} bytes"));
    }
    let text = String::from_utf8(bytes).map_err(|_| "the file is not valid UTF-8 text")?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if text.contains('\0') {
        return Err("the file contains a NUL character".into());
    }
    if trim(text).is_empty() {
        return Err("the file is empty".into());
    }
    Ok(text.to_owned())
}

fn snapshot_path(ctx: &Ctx, id: &str) -> PathBuf {
    ctx.pacer_home
        .join("plugin-skills")
        .join(format!("{id}.json"))
}

/// Keeps the text of an installed plugin's skills. Its folder is not read again until it is enabled again.
fn take(ctx: &Ctx, source: &SkillSource, dir: Option<&Path>) -> std::io::Result<()> {
    let (mut skills, mut skipped) = (Vec::new(), Vec::new());
    for entry in &source.skills {
        let body = match dir {
            Some(dir) => read_bundle_file(dir, &entry.file),
            None => Err("the plugin has no folder".into()),
        };
        match body {
            Ok(body) => skills
                .push(json!({"name": entry.name, "description": entry.description, "body": body})),
            Err(why) => {
                let line = format!(
                    "skill {} of plugin {} was not installed: {why}",
                    entry.name, source.id
                );
                // A longer line would make the whole file unreadable.
                skipped.push(line.chars().take(1000).collect::<String>());
            }
        }
    }
    let taken =
        json!({"schema": 1, "version": source.version, "skills": skills, "skipped": skipped});
    write_json_atomic(&snapshot_path(ctx, &source.id), &taken)
}

/// The folder of a plugin's skill file (`<folder>/skills/<name>/SKILL.md`), never pacer's own.
fn skill_folder(file: &str) -> Option<&Path> {
    let folder = file.strip_suffix("/SKILL.md")?;
    let (above, name) = folder.rsplit_once('/')?;
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let known = (2..=64).contains(&name.len())
        && plain(name.as_bytes()[0])
        && name.bytes().all(|b| plain(b) || b == b'-')
        && name != "pacer";
    (above.ends_with("/skills") && known).then_some(Path::new(folder))
}

/// The folders of the plugin skill files the install records name.
fn recorded(manifest: &Manifest) -> Result<BTreeSet<PathBuf>, String> {
    let mut folders = BTreeSet::new();
    for key in manifest.planners.keys() {
        let record = manifest.record(key).map_err(|e| e.to_string())?;
        for file in record.iter().flat_map(|r| &r.files) {
            folders.extend(skill_folder(&file.path).map(Path::to_path_buf));
        }
    }
    Ok(folders)
}

/// Brings the connected agents in line after a plugin changed, and says what the person should know: each
/// agent that could not be updated and why, and each skill file that was kept. It does nothing unless the
/// plugin brings skills or an install record still names a plugin's skill file. The refresh runs no agent
/// command and leaves a file the person changed alone. `registry` is asked for only when it is needed.
pub fn sync(
    ctx: &Ctx,
    change: &Change<'_>,
    sources: &[SkillSource],
    registry: impl FnOnce() -> Result<Registry, CoreError>,
) -> Vec<String> {
    let id = change.id;
    if !usable_folder(id) {
        return vec![format!("not a plugin id: {id}")];
    }
    let mut notes = Vec::new();
    match sources.iter().find(|source| source.id == id) {
        Some(source) if change.taking && !source.bundled => {
            if let Err(e) = take(ctx, source, change.dir) {
                notes.push(format!("the skills of {id} could not be read: {e}"));
            }
        }
        Some(_) => {}
        None => {
            let _ = fs::remove_file(snapshot_path(ctx, id));
        }
    }
    let records = engine(ctx, &crate::registry())
        .and_then(|engine| engine.manifest())
        .map_err(|e| e.message)
        .and_then(|manifest| recorded(&manifest));
    let folders = match records {
        Ok(folders) => folders,
        Err(e) => {
            // A plugin without skills has nothing to tell about a record that cannot be read.
            if change.contributes {
                notes.push(format!("skills were not updated: {e}"));
            }
            return notes;
        }
    };
    if change.contributes || !folders.is_empty() {
        let rows = match registry() {
            Ok(registry) => reconcile_integrations(ctx, &registry, None),
            Err(e) => refuse_integrations(ctx, &e),
        };
        match rows {
            Ok(rows) => rows.iter().for_each(|row| notes.extend(told(row))),
            Err(e) => notes.push(format!("skills were not updated: {}", e.message)),
        }
        // A folder whose file went away goes too, unless something else is in it. A link stays.
        for folder in folders {
            if fs::symlink_metadata(&folder).is_ok_and(|m| m.is_dir()) {
                let _ = fs::remove_dir(&folder);
            }
        }
    }
    // A plugin held in place is said at every change, so changing another one is not silent about it.
    let held = skills_for(ctx, sources).skipped;
    notes.extend(
        held.into_iter()
            .filter(|l| l.contains("were left as they are")),
    );
    notes
}

fn told(row: &IntegrationResult) -> Vec<String> {
    let mut lines = Vec::new();
    if matches!(row.state, "conflict" | "failed") {
        let why = row.detail.as_deref().unwrap_or(row.state);
        lines.push(format!(
            "{}: plugin skills were not updated: {why}",
            row.target
        ));
    }
    let about = |note: &&String| {
        let note = note.to_lowercase();
        note.contains("/skills/") || note.contains("plugin skill")
    };
    let notes = row.notes.iter().filter(about);
    lines.extend(notes.map(|note| format!("{}: {note}", row.target)));
    lines
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::skill_sources::SkillEntry;

    fn source(file: &str) -> SkillSource {
        SkillSource {
            id: "acme".into(),
            version: "1.0.0".into(),
            bundled: false,
            skills: vec![SkillEntry {
                name: "how".into(),
                description: "d".into(),
                file: file.into(),
            }],
            files: Default::default(),
        }
    }

    #[test]
    fn only_a_small_plain_file_inside_the_folder_is_read() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("p");
        fs::create_dir(&dir).unwrap();
        let read = |file: &str| read_bundle_file(&dir, file);
        fs::write(dir.join("ok.md"), "\u{feff}# Hi\n").unwrap();
        assert_eq!(read("ok.md").unwrap(), "# Hi\n");
        fs::write(tmp.path().join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("secret"), dir.join("out.md")).unwrap();
        std::os::unix::fs::symlink(dir.join("ok.md"), dir.join("in.md")).unwrap();
        fs::write(dir.join("two.md"), "x").unwrap();
        fs::hard_link(dir.join("two.md"), dir.join("three.md")).unwrap();
        fs::write(dir.join("big.md"), "x".repeat(BODY_MAX_BYTES + 1)).unwrap();
        fs::write(dir.join("blank.md"), " \n").unwrap();
        fs::write(dir.join("nul.md"), "a\0").unwrap();
        fs::write(dir.join("bytes.md"), [0xff]).unwrap();
        for (file, why) in [
            ("", "not a path inside"),
            ("/etc/hosts", "not a path inside"),
            ("../secret", "not a path inside"),
            ("a//b", "not a path inside"),
            ("out.md", "resolves outside"),
            ("in.md", "symbolic link"),
            ("two.md", "more than one link"),
            ("big.md", "is over 32768 bytes"),
            ("blank.md", "is empty"),
            ("nul.md", "NUL"),
            ("bytes.md", "UTF-8"),
            ("gone.md", "No such file"),
        ] {
            let error = read(file).unwrap_err();
            assert!(error.contains(why), "{file}: {error}");
        }
    }

    /// The text is taken at enable, not when the folder changes, and is forgotten at disable.
    #[test]
    fn the_text_is_taken_once_and_forgotten_when_the_plugin_is_off() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("h");
        let dir = tmp.path().join("acme");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("s.md"), "first").unwrap();
        let ctx = Ctx::with(home.clone(), home.join(".pacer"), Default::default(), 0.0);
        let change = |taking| Change {
            id: "acme",
            taking,
            contributes: true,
            dir: Some(&dir),
        };
        let run = |taking, sources: &[SkillSource]| {
            sync(&ctx, &change(taking), sources, || Ok(crate::registry()))
        };
        let body = || skills_for(&ctx, &[source("s.md")]).skills[0].body.clone();
        assert_eq!(run(true, &[source("s.md")]), Vec::<String>::new());
        assert_eq!(body(), "first");
        fs::write(dir.join("s.md"), "second").unwrap();
        run(false, &[source("s.md")]);
        assert_eq!(body(), "first");
        run(true, &[source("s.md")]);
        assert_eq!(body(), "second");
        run(false, &[]);
        assert!(!snapshot_path(&ctx, "acme").exists());
        // Still enabled, its text gone: held in place, and said.
        let notes = run(false, &[source("s.md")]);
        assert!(notes[0].contains("were left as they are"), "{notes:?}");
    }

    #[test]
    fn a_skill_folder_is_a_plugins_and_never_pacers_own() {
        let folder = |f| skill_folder(f).map(|p| p.to_str().unwrap());
        assert_eq!(
            folder("/c/skills/acme-how/SKILL.md"),
            Some("/c/skills/acme-how")
        );
        for file in [
            "/c/skills/pacer/SKILL.md",
            "/c/skills/a/SKILL.md",
            "/c/skills/Ab/SKILL.md",
            "/c/x/ab/SKILL.md",
            "/c/skills/ab/x.md",
        ] {
            assert_eq!(folder(file), None, "{file}");
        }
    }
}
