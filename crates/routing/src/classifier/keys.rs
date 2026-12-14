use pacer_foundation::Ctx;
use std::{collections::HashMap, path::PathBuf};

/// Where an adapter finds the key a configured name stands for.
///
/// Join with S2.1: the endpoint store's `KeyStore` can implement this later to add the Keychain
/// and `secrets/<name>.key` sources. Today's TypeScript sources (environment, then the
/// `secrets` file) are [`EnvSecretsKeys`].
pub trait KeyLookup: Send + Sync {
    /// `Ok(None)` when no key is set; `Err` when the source is unusable. An error text never
    /// holds a key.
    fn key(&self, name: &str) -> Result<Option<String>, String>;
}

/// The process environment, then a `NAME=value` secrets file that must be mode 0600
/// (`src/classify/secrets.ts`).
pub struct EnvSecretsKeys {
    env: HashMap<String, String>,
    secrets: PathBuf,
}

impl EnvSecretsKeys {
    pub fn from_ctx(ctx: &Ctx) -> Self {
        Self {
            env: ctx.env.clone(),
            secrets: ctx.pacer_home.join("secrets"),
        }
    }
}

impl KeyLookup for EnvSecretsKeys {
    fn key(&self, name: &str) -> Result<Option<String>, String> {
        if let Some(value) = self.env.get(name).filter(|v| !v.is_empty()) {
            return Ok(Some(value.clone()));
        }
        let meta = match std::fs::metadata(&self.secrets) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("secrets file is unreadable".into()),
        };
        if meta.is_dir() {
            // The endpoint store keeps `secrets/<name>.key` files here; there is no file key.
            return Ok(None);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                return Err(format!(
                    "secrets file must be mode 0600 (is {mode:04o}); run: chmod 600 {}",
                    self.secrets.display()
                ));
            }
        }
        let _ = meta;
        let text = std::fs::read_to_string(&self.secrets)
            .map_err(|_| "secrets file is unreadable".to_owned())?;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if key.trim() == name && !key.trim().is_empty() {
                let value = value.trim();
                return Ok((!value.is_empty()).then(|| value.to_owned()));
            }
        }
        Ok(None)
    }
}
