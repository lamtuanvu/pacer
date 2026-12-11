//! Which desktop installation a verified desktop belongs to (`inspectInstallation`,
//! `verifyInstallation` and `parseBundleRelease` in `src/update/desktop/identity.ts`, the
//! strict plist readers of `src/service/index.ts`).
//!
//! Static inspection only: it is trusted after, and together with, the native signature checks
//! of the peer and its bundle. It never installs, registers or adopts.
use crate::validate::version;
use pacer_desktop_native::IDENTIFIERS;
use pacer_desktop_native::adapter::{Arch, Installation, Ownership};
use pacer_desktop_native::peer::{CodeIdentity, Role};
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const BUNDLE_RELEASE_PATH: &str = "Contents/Resources/pacer-release.json";
pub const BUNDLED_CLI_PATH: &str = "Contents/Resources/pacer";
pub const BUNDLED_CORE_PATH: &str = "Contents/Resources/pacer-core";
pub const BUNDLED_HELPER_PATH: &str = "Contents/Resources/pacer-update-helper";
const DEFAULT_PORT: u16 = 4_317;

/// Where the service runs: the inputs of `inspectInstallation` that come from the service
/// itself, never from a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub home: PathBuf,
    pub pacer_home: PathBuf,
    /// `PACER_PORT` as the service saw it (`None` is the default port).
    pub port: Option<String>,
    pub label: String,
}

impl Context {
    pub fn registration_path(&self, home: &Path) -> PathBuf {
        home.join("Library/LaunchAgents")
            .join(format!("{}.plist", self.label))
    }
}

pub fn refusal(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::NotAllowed, message).hint(
        "Use a writable, user-owned desktop installation. Reconnect or explicitly adopt the intended service; older or coexisting CLIs require verified admission support before any update.",
    )
}

/// `pacer-release.json`, written by packaging before signing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleRelease {
    pub version: String,
    pub arch: Arch,
    pub protocol_majors: Vec<u64>,
    pub paired: bool,
}

/// `parseBundleRelease`.
pub fn parse_bundle_release(value: &Value) -> Result<BundleRelease, CoreError> {
    let refused = || refusal("Unsupported desktop release metadata or admission protocol");
    let object = value.as_object().ok_or_else(refused)?;
    let majors: Option<Vec<u64>> = object
        .get("protocolMajors")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().map(Value::as_u64).collect());
    let arch: Option<Arch> = object
        .get("arch")
        .and_then(|a| serde_json::from_value(a.clone()).ok());
    let layout = object.get("cliLayout");
    let ok = object.get("schema") == Some(&json!(1))
        && object.get("bundleId") == Some(&json!(IDENTIFIERS.app))
        && object.get("admissionProtocol") == Some(&json!(1))
        && object.get("rollbackCompatible") == Some(&json!(true))
        && object.get("nativeTransportAbi") == Some(&json!(1))
        && layout.is_none_or(|l| l == "paired");
    let version = object
        .get("version")
        .and_then(Value::as_str)
        .filter(|v| version(v));
    match (ok, version, arch, majors) {
        (true, Some(version), Some(arch), Some(majors))
            if !majors.is_empty() && majors.iter().all(|n| *n > 0) =>
        {
            Ok(BundleRelease {
                version: version.to_owned(),
                arch,
                protocol_majors: majors,
                paired: layout.is_some(),
            })
        }
        _ => Err(refused()),
    }
}

/// A plist value (`PlistValue`).
#[derive(Clone, Debug, PartialEq)]
pub enum Plist {
    Dict(BTreeMap<String, Plist>),
    Array(Vec<Plist>),
    Bool(bool),
    String(String),
    Integer(i64),
}

fn unxml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

struct Reader<'a> {
    source: &'a str,
    at: usize,
}

impl Reader<'_> {
    fn space(&mut self) {
        let rest = &self.source[self.at..];
        self.at += rest.len() - rest.trim_start().len();
    }
    fn take(&mut self, token: &str) -> bool {
        self.space();
        if self.source[self.at..].starts_with(token) {
            self.at += token.len();
            true
        } else {
            false
        }
    }
    fn content(&mut self, tag: &str) -> Option<String> {
        if !self.take(&format!("<{tag}>")) {
            return None;
        }
        let close = format!("</{tag}>");
        let end = self.source[self.at..].find(&close)? + self.at;
        let raw = &self.source[self.at..end];
        self.at = end + close.len();
        let entity_ok = raw.match_indices('&').all(|(i, _)| {
            ["amp;", "lt;", "gt;", "quot;", "apos;"]
                .iter()
                .any(|e| raw[i + 1..].starts_with(e))
        });
        if raw.contains('<') || !entity_ok {
            return None;
        }
        Some(unxml(raw))
    }
    fn value(&mut self, depth: usize) -> Option<Plist> {
        if depth > 16 {
            return None;
        }
        self.space();
        if self.take("<dict>") {
            let mut result = BTreeMap::new();
            while !self.take("</dict>") {
                let key = self.content("key")?;
                let value = self.value(depth + 1)?;
                if result.insert(key, value).is_some() {
                    return None;
                }
            }
            return Some(Plist::Dict(result));
        }
        if self.take("<array>") {
            let mut result = Vec::new();
            while !self.take("</array>") {
                result.push(self.value(depth + 1)?);
            }
            return Some(Plist::Array(result));
        }
        if self.take("<true/>") {
            return Some(Plist::Bool(true));
        }
        if self.take("<false/>") {
            return Some(Plist::Bool(false));
        }
        if self.take("<string/>") {
            return Some(Plist::String(String::new()));
        }
        if self.source[self.at..].starts_with("<string>") {
            return self.content("string").map(Plist::String);
        }
        if self.source[self.at..].starts_with("<integer>") {
            let raw = self.content("integer")?;
            let digits = raw.strip_prefix('-').unwrap_or(&raw);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let number: i64 = raw.parse().ok()?;
            return (number.unsigned_abs() < (1 << 53)).then_some(Plist::Integer(number));
        }
        None
    }
}

fn strip_comments(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let end = rest[start + 4..].find("-->")? + start + 4;
        rest = &rest[end + 3..];
    }
    out.push_str(rest);
    Some(out)
}

const DOCTYPE: &str = r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#;

/// `parsePlistDictionary`: the XML plist subset pacer writes and Info.plist uses; anything
/// else is refused.
pub fn parse_plist_dictionary(text: &str) -> Option<BTreeMap<String, Plist>> {
    if text.len() > 256 * 1024 {
        return None;
    }
    let mut source = text.trim_start();
    if source.starts_with("<?xml") {
        source = &source[source.find("?>")? + 2..];
    }
    let source = strip_comments(source)?;
    let source = source.replacen(DOCTYPE, "", 1);
    let source = source.trim();
    let body = source
        .strip_prefix("<plist version=\"1.0\">")
        .or_else(|| source.strip_prefix("<plist>"))?
        .strip_suffix("</plist>")?;
    let mut reader = Reader {
        source: body,
        at: 0,
    };
    let value = reader.value(0)?;
    reader.space();
    match value {
        Plist::Dict(dict) if reader.at == body.len() => Some(dict),
        _ => None,
    }
}

/// A desktop service registration (`DesktopServiceRegistration`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registration {
    pub label: String,
    pub argv: Vec<String>,
    pub home: String,
    pub pacer_home: String,
    pub port: u16,
}

/// `parseDesktopServiceRegistration`: only the launch agent pacer writes is accepted.
pub fn parse_registration(text: &str, expected_label: &str) -> Option<Registration> {
    let data = parse_plist_dictionary(text)?;
    let allowed = [
        "Label",
        "ProgramArguments",
        "EnvironmentVariables",
        "RunAtLoad",
        "KeepAlive",
        "ThrottleInterval",
        "ProcessType",
        "StandardOutPath",
        "StandardErrorPath",
    ];
    if data.keys().any(|k| !allowed.contains(&k.as_str())) {
        return None;
    }
    if data.get("Label") != Some(&Plist::String(expected_label.to_owned())) {
        return None;
    }
    let Some(Plist::Array(args)) = data.get("ProgramArguments") else {
        return None;
    };
    let argv: Vec<String> = args
        .iter()
        .map(|a| match a {
            Plist::String(s) => Some(s.clone()),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let Some(Plist::Dict(env)) = data.get("EnvironmentVariables") else {
        return None;
    };
    if env
        .keys()
        .any(|k| !["HOME", "PATH", "PACER_HOME", "PACER_PORT"].contains(&k.as_str()))
    {
        return None;
    }
    let text_of = |key: &str| match env.get(key) {
        Some(Plist::String(s)) => Some(s.clone()),
        _ => None,
    };
    let home = text_of("HOME")?;
    let pacer_home = text_of("PACER_HOME")?;
    if argv.get(1).map(String::as_str) != Some("serve")
        || !(argv.len() == 2 || (argv.len() == 4 && argv[2] == "--port"))
    {
        return None;
    }
    let configured = match env.get("PACER_PORT") {
        None => DEFAULT_PORT.to_string(),
        Some(Plist::String(s)) => s.clone(),
        Some(_) => return None,
    };
    if configured.is_empty() || !configured.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if argv.len() == 4 && argv[3] != configured {
        return None;
    }
    let port: u16 = configured.parse().ok().filter(|p| *p >= 1)?;
    Some(Registration {
        label: expected_label.to_owned(),
        argv,
        home,
        pacer_home,
        port,
    })
}

fn own_uid() -> u32 {
    nix::unistd::getuid().as_raw()
}

fn access(path: &Path, mode: nix::unistd::AccessFlags) -> bool {
    nix::unistd::access(path, mode).is_ok()
}

/// `owned`: a real file or directory of ours, not writable by group or others, not a link.
fn owned(path: &Path, uid: u32, directory: bool, executable: bool) -> Result<(), CoreError> {
    let refused = || {
        refusal("Desktop installation contains an unowned, writable-by-others, or redirected path")
    };
    let meta = path.symlink_metadata().map_err(|_| refused())?;
    let kind = if directory {
        meta.is_dir()
    } else {
        meta.is_file()
    };
    if meta.file_type().is_symlink() || !kind || meta.uid() != uid || meta.mode() & 0o022 != 0 {
        return Err(refused());
    }
    if executable && !access(path, nix::unistd::AccessFlags::X_OK) {
        return Err(refused());
    }
    Ok(())
}

fn bundle_file(
    app: &Path,
    relative: &str,
    uid: u32,
    executable: bool,
) -> Result<PathBuf, CoreError> {
    let path = app.join(relative);
    let mut parent = path.parent();
    while let Some(dir) = parent {
        if dir == app {
            break;
        }
        owned(dir, uid, true, false)?;
        parent = dir.parent();
    }
    owned(&path, uid, false, executable)?;
    if path.canonicalize().ok().as_deref() != Some(path.as_path()) {
        return Err(refusal("Desktop bundle payload was redirected"));
    }
    Ok(path)
}

/// `isBundledExecutable`: a conservative refusal guard, not proof of a signed app.
pub fn is_bundled_executable(path: &Path) -> bool {
    let bundled = |p: &Path| {
        let text = p.to_string_lossy().to_lowercase();
        ["/contents/resources/", "/contents/macos/"]
            .iter()
            .any(|part| {
                text.find(&format!(".app{part}"))
                    .is_some_and(|i| text.len() > i + 4 + part.len())
            })
    };
    bundled(path) || path.canonicalize().is_ok_and(|p| bundled(&p))
}

fn host_arch() -> Option<Arch> {
    match std::env::consts::ARCH {
        "aarch64" => Some(Arch::Aarch64),
        "x86_64" => Some(Arch::X86_64),
        _ => None,
    }
}

fn arch_name(arch: Arch) -> &'static str {
    match arch {
        Arch::Aarch64 => "aarch64",
        Arch::X86_64 => "x86_64",
    }
}

/// `installationFingerprint`: binds the public identity, the resolved service binary and the
/// registration text, so a redirected attached executable changes the id.
pub fn fingerprint(identity: &Installation, binary: &str, registration_text: &str) -> String {
    let mut object = Map::new();
    object.insert("appPath".into(), json!(identity.app_path));
    object.insert("bundleId".into(), json!(identity.bundle_id));
    object.insert("ownerUid".into(), json!(identity.owner_uid));
    object.insert("arch".into(), json!(arch_name(identity.arch)));
    object.insert("pacerHome".into(), json!(identity.pacer_home));
    object.insert("port".into(), json!(identity.port));
    object.insert("serviceLabel".into(), json!(identity.service_label));
    object.insert(
        "ownership".into(),
        json!(match identity.ownership {
            Ownership::Managed => "managed",
            Ownership::Attached => "attached",
        }),
    );
    object.insert("binary".into(), json!(binary));
    object.insert("registrationText".into(), json!(registration_text));
    let text = serde_json::to_string(&Value::Object(object)).unwrap_or_default();
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn utf8(path: &Path) -> Result<String, CoreError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| refusal("Desktop installation path is not UTF-8"))
}

fn inspect_failure(error: &std::io::Error) -> CoreError {
    refusal(format!(
        "Cannot establish desktop installation ownership: {error}"
    ))
}

/// `inspectInstallation`: trusted native registration only; never called with a path from a
/// public request.
pub fn inspect(ctx: &Context, app_path: &Path) -> Result<Installation, CoreError> {
    if !app_path.is_absolute() {
        return Err(refusal("Desktop app path must be absolute"));
    }
    let app = app_path.canonicalize().map_err(|e| inspect_failure(&e))?;
    let uid = own_uid();
    let app_text = utf8(&app)?;
    if !app_text.ends_with(".app")
        || app
            .components()
            .any(|c| c.as_os_str() == "AppTranslocation")
    {
        return Err(refusal("Unsupported or translocated desktop installation"));
    }
    owned(&app, uid, true, false)?;
    let parent = app
        .parent()
        .ok_or_else(|| refusal("Desktop destination is read-only"))?;
    let parent_mode = parent
        .metadata()
        .map_err(|e| inspect_failure(&e))?
        .permissions()
        .mode();
    let writable = nix::unistd::AccessFlags::W_OK | nix::unistd::AccessFlags::X_OK;
    if parent_mode & 0o222 == 0 || !access(parent, writable) || !access(&app, writable) {
        return Err(refusal("Desktop destination is read-only"));
    }
    let metadata = bundle_file(&app, BUNDLE_RELEASE_PATH, uid, false)?;
    let size = metadata.metadata().map_err(|e| inspect_failure(&e))?.len();
    if size > 64 * 1024 {
        return Err(refusal("Desktop release metadata exceeds inspection limit"));
    }
    let release_text = std::fs::read(&metadata).map_err(|e| inspect_failure(&e))?;
    let release = parse_bundle_release(
        &serde_json::from_slice(&release_text)
            .map_err(|_| refusal("Unsupported desktop release metadata or admission protocol"))?,
    )?;
    if Some(release.arch) != host_arch() {
        return Err(refusal("Desktop architecture does not match this process"));
    }
    let info_path = bundle_file(&app, "Contents/Info.plist", uid, false)?;
    let info_text = std::fs::read_to_string(&info_path).map_err(|e| inspect_failure(&e))?;
    let info = parse_plist_dictionary(&info_text).ok_or_else(|| {
        refusal("Cannot establish desktop installation ownership: unsupported plist")
    })?;
    let string = |key: &str| match info.get(key) {
        Some(Plist::String(s)) => Some(s.as_str()),
        _ => None,
    };
    if string("CFBundleIdentifier") != Some(IDENTIFIERS.app)
        || string("CFBundleShortVersionString") != Some(release.version.as_str())
        || string("CFBundleExecutable") != Some("pacer")
    {
        return Err(refusal(
            "Desktop bundle identity or version does not match its release metadata",
        ));
    }
    bundle_file(&app, "Contents/MacOS/pacer", uid, true)?;
    let cli = bundle_file(&app, BUNDLED_CLI_PATH, uid, true)?;
    if release.paired {
        bundle_file(&app, BUNDLED_CORE_PATH, uid, true)?;
    }
    bundle_file(&app, BUNDLED_HELPER_PATH, uid, true)?;
    let pacer_home = ctx
        .pacer_home
        .canonicalize()
        .map_err(|e| inspect_failure(&e))?;
    let home = ctx.home.canonicalize().map_err(|e| inspect_failure(&e))?;
    owned(&pacer_home, uid, true, false)?;
    let port_text = ctx.port.clone().unwrap_or_else(|| DEFAULT_PORT.to_string());
    let port: u16 = port_text
        .parse()
        .ok()
        .filter(|p| *p >= 1 && port_text.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| refusal("Invalid installation port"))?;
    let registration_path = ctx.registration_path(&ctx.home);
    owned(&registration_path, uid, false, false)?;
    if registration_path.canonicalize().ok() != Some(ctx.registration_path(&home)) {
        return Err(refusal("Service registration path was redirected"));
    }
    let registration_text =
        std::fs::read_to_string(&registration_path).map_err(|e| inspect_failure(&e))?;
    let registration = parse_registration(&registration_text, &ctx.label).ok_or_else(|| {
        refusal(
            "Cannot establish desktop installation ownership: unrecognized service registration",
        )
    })?;
    let same = |text: &str, expected: &Path| {
        Path::new(text).is_absolute()
            && Path::new(text).canonicalize().ok().as_deref() == Some(expected)
    };
    if !same(&registration.home, &home)
        || !same(&registration.pacer_home, &pacer_home)
        || registration.port != port
    {
        return Err(refusal(
            "Registered service belongs to a different home or port",
        ));
    }
    let executable = Path::new(&registration.argv[0]);
    if !executable.is_absolute() {
        return Err(refusal(
            "Service executable must be an absolute standalone path",
        ));
    }
    let binary = executable.canonicalize().map_err(|e| inspect_failure(&e))?;
    owned(&binary, uid, false, true)?;
    if binary != cli && is_bundled_executable(&binary) {
        return Err(refusal("Service belongs to another desktop installation"));
    }
    let mut installation = Installation {
        id: String::new(),
        app_path: app_text,
        bundle_id: IDENTIFIERS.app.to_owned(),
        owner_uid: u64::from(uid),
        arch: release.arch,
        pacer_home: utf8(&pacer_home)?,
        port,
        service_label: registration.label,
        ownership: if binary == cli {
            Ownership::Managed
        } else {
            Ownership::Attached
        },
        version: release.version,
    };
    installation.id = fingerprint(&installation, &utf8(&binary)?, &registration_text);
    Ok(installation)
}

/// `verifyInstallation`: every persisted field is rechecked.
pub fn verify(ctx: &Context, expected: &Installation) -> Result<(), CoreError> {
    let actual = inspect(ctx, Path::new(&expected.app_path))?;
    if &actual != expected {
        return Err(
            CoreError::new(Code::Conflict, "Desktop installation changed")
                .hint("Reconnect the desktop and verify its service before retrying."),
        );
    }
    Ok(())
}

/// `verifyBundle`: the app, its CLI (and paired core) and its helper carry the expected code
/// signatures.
pub fn verify_bundle(code: &dyn CodeIdentity, app: &Path) -> Result<(), CoreError> {
    let refused = || refusal("Desktop bundle signature could not be verified");
    if !code.check_static(app, Role::Desktop)
        || !code.check_static(&app.join(BUNDLED_CLI_PATH), Role::Cli)
    {
        return Err(refused());
    }
    let release_text = std::fs::read(app.join(BUNDLE_RELEASE_PATH)).map_err(|_| refused())?;
    let release =
        parse_bundle_release(&serde_json::from_slice(&release_text).map_err(|_| refused())?)?;
    if release.paired && !code.check_static(&app.join(BUNDLED_CORE_PATH), Role::Cli) {
        return Err(refused());
    }
    if !code.check_static(&app.join(BUNDLED_HELPER_PATH), Role::Helper) {
        return Err(refused());
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/installation.rs"]
mod tests;
