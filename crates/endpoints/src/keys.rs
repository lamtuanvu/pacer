//! Endpoint keys: read, write, probe and delete across the three stores
//! (`src/endpoints/keys.ts`). The Keychain goes through [`Keychain`]; files
//! are `$PACER_HOME/secrets/<name>.key` (0600, directory 0700, atomic write).

use crate::error::{EndpointError, Result};
use crate::keychain::{Keychain, SERVICE, SecurityKeychain};
use crate::secret::Secret;
use crate::source::{KeySource, check_name};
use pacer_foundation::Ctx;
use std::collections::HashMap;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone)]
pub struct KeyStore {
    home: PathBuf,
    env: HashMap<String, String>,
    keychain: Arc<dyn Keychain>,
}

/// A key file over this is refused, not read.
const MAX_KEY_FILE: usize = 64 * 1024;

fn account(name: &str) -> String {
    format!("endpoint/{name}")
}

impl KeyStore {
    /// The production store: the real `security` tool found on `ctx`'s `PATH`.
    pub fn from_ctx(ctx: &Ctx) -> Self {
        Self::with_keychain(ctx, Arc::new(SecurityKeychain::from_ctx(ctx)))
    }

    pub fn with_keychain(ctx: &Ctx, keychain: Arc<dyn Keychain>) -> Self {
        Self {
            home: ctx.pacer_home.clone(),
            env: ctx.env.clone(),
            keychain,
        }
    }

    pub fn key_path(&self, name: &str) -> PathBuf {
        self.home.join("secrets").join(format!("{name}.key"))
    }

    fn check(name: &str, source: &str) -> Result<KeySource> {
        check_name(name)?;
        KeySource::parse(source)
    }

    pub fn write(&self, name: &str, source: &str, key: &str) -> Result<()> {
        match Self::check(name, source)? {
            KeySource::None => Ok(()),
            KeySource::Env(_) => Err(EndpointError::EnvKeyNotWritable),
            _ if key.is_empty() => Err(EndpointError::EmptyKey),
            KeySource::Keychain => self.keychain.write(SERVICE, &account(name), key.as_bytes()),
            KeySource::File => {
                pacer_foundation::fsutil::write_private(&self.key_path(name), key.as_bytes())
                    .map_err(|_| EndpointError::KeyFileWrite)
            }
        }
    }

    /// The key, or `None` when absent. A key file with a wider mode than 0600,
    /// a link, or a file owned by someone else is refused.
    pub fn read(&self, name: &str, source: &str) -> Result<Option<Secret>> {
        match Self::check(name, source)? {
            KeySource::None => Ok(None),
            KeySource::Env(var) => Ok(self
                .env
                .get(&var)
                .filter(|v| !v.is_empty())
                .map(|v| Secret::new(v.as_str()))),
            KeySource::Keychain => self.keychain.read(SERVICE, &account(name)),
            KeySource::File => read_key_file(&self.key_path(name)),
        }
    }

    /// Whether the key is present, without reading a Keychain value.
    pub fn has(&self, name: &str, source: &str) -> Result<bool> {
        Ok(match Self::check(name, source)? {
            KeySource::None => true,
            KeySource::Env(var) => self.env.get(&var).is_some_and(|v| !v.is_empty()),
            KeySource::File => read_key_file(&self.key_path(name))?.is_some(),
            KeySource::Keychain => self.keychain.exists(SERVICE, &account(name))?,
        })
    }

    pub fn delete(&self, name: &str, source: &str) -> Result<()> {
        match Self::check(name, source)? {
            KeySource::None | KeySource::Env(_) => Ok(()),
            KeySource::Keychain => self.keychain.delete(SERVICE, &account(name)),
            KeySource::File => match std::fs::remove_file(self.key_path(name)) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(_) => Err(EndpointError::KeyFileDelete),
            },
        }
    }
}

fn read_key_file(path: &Path) -> Result<Option<Secret>> {
    if let Some(dir) = path.parent() {
        match std::fs::metadata(dir) {
            Ok(meta) if meta.permissions().mode() & 0o022 != 0 => {
                return Err(EndpointError::KeyDirMode {
                    path: dir.to_owned(),
                });
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(EndpointError::KeyFileRead),
        }
    }
    // Open without following links, then judge the opened file: no swap
    // between the check and the read.
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits());
    let file = match options.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(nix::errno::Errno::ELOOP as i32) => {
            return Err(EndpointError::KeyFileKind {
                path: path.to_owned(),
            });
        }
        Err(_) => return Err(EndpointError::KeyFileRead),
    };
    let meta = file.metadata().map_err(|_| EndpointError::KeyFileRead)?;
    if !meta.is_file() || meta.uid() != nix::unistd::geteuid().as_raw() {
        return Err(EndpointError::KeyFileKind {
            path: path.to_owned(),
        });
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(EndpointError::KeyFileMode {
            path: path.to_owned(),
            mode,
        });
    }
    let mut text = String::new();
    let cap = MAX_KEY_FILE as u64 + 1;
    std::io::Read::read_to_string(&mut std::io::Read::take(&file, cap), &mut text)
        .map_err(|_| EndpointError::KeyFileRead)?;
    if text.len() > MAX_KEY_FILE {
        return Err(EndpointError::KeyFileTooLarge {
            path: path.to_owned(),
        });
    }
    Ok((!text.is_empty()).then(|| Secret::new(text)))
}
