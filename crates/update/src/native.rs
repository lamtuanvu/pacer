//! Native effects for the shared updater. Nothing here starts the TypeScript core.
use crate::{download, manifest, replace, runner::Effects};
use pacer_foundation::Ctx;
use pacer_install::service::Setup;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub struct Native<'a> {
    pub ctx: &'a Ctx,
    pub target: PathBuf,
    asset: Option<manifest::Asset>,
    body: Vec<u8>,
    restart_summary: Option<String>,
    restart_warning: Option<String>,
}
impl<'a> Native<'a> {
    pub fn new(ctx: &'a Ctx, target: PathBuf) -> Self {
        Self {
            ctx,
            target,
            asset: None,
            body: Vec::new(),
            restart_summary: None,
            restart_warning: None,
        }
    }
}
impl Effects for Native<'_> {
    fn manifest(&mut self, base: Option<&str>, version: &str) -> Result<(), String> {
        let bytes = download::bytes(&manifest::url(base, version, "manifest.json"), 1024 * 1024)?;
        let doc = serde_json::from_slice(&bytes)
            .map_err(|e| format!("release metadata is not valid JSON ({e})"))?;
        let os = if cfg!(target_os = "macos") {
            "darwin"
        } else {
            std::env::consts::OS
        };
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else if cfg!(target_arch = "x86_64") {
            "x64"
        } else {
            std::env::consts::ARCH
        };
        self.asset = Some(manifest::parse(&doc, version, os, arch)?);
        Ok(())
    }
    fn download(&mut self, base: Option<&str>, version: &str) -> Result<(), String> {
        replace::guard_target(&self.target)?;
        let asset = self.asset.as_ref().ok_or("manifest not loaded")?;
        let sums = download::bytes(&manifest::url(base, version, "SHA256SUMS"), 1024 * 1024)?;
        let sums = manifest::sums(&String::from_utf8_lossy(&sums))?;
        if sums.get(&asset.file) != Some(&asset.sha256) {
            return Err(format!(
                "SHA256SUMS and manifest.json disagree about {}; refusing to install",
                asset.file
            ));
        }
        let body = download::bytes(&manifest::url(base, version, &asset.file), asset.size)?;
        let got = format!("{:x}", Sha256::digest(&body));
        if got != asset.sha256 || body.len() as u64 != asset.size {
            return Err(format!(
                "checksum mismatch for {} (expected {}, got {got}); nothing was changed",
                asset.file, asset.sha256
            ));
        }
        self.body = body;
        Ok(())
    }
    fn replace(&mut self, version: &str) -> Result<(PathBuf, PathBuf), String> {
        replace::replace(self.ctx, &self.target, &self.body, version)
    }
    fn refresh(&mut self, path: &Path) -> Result<String, String> {
        let warning =
            "WARNING: could not refresh integrations with the replacement binary; run pacer doctor";
        let result = replace::command_output(
            self.ctx,
            path,
            &["integrations", "refresh", "--json"],
            30,
            path.parent().ok_or("binary has no parent")?,
        );
        let Ok((success, text)) = result else {
            return Ok(warning.into());
        };
        let Ok(rows) = serde_json::from_str::<Vec<serde_json::Value>>(&text) else {
            return Ok(warning.into());
        };
        if rows.iter().any(|row| {
            row["target"].as_str().is_none()
                || !row["state"]
                    .as_str()
                    .is_some_and(|s| ["current", "refreshed", "conflict", "failed"].contains(&s))
        }) {
            return Ok(warning.into());
        }
        let mut failed = false;
        let mut lines = Vec::new();
        for row in rows {
            let bad = row["state"] == "failed" || row["state"] == "conflict";
            failed |= bad;
            lines.push(format!(
                "{}{}: {}{}{}",
                if bad { "WARNING: " } else { "" },
                row["target"].as_str().unwrap_or(""),
                row["state"].as_str().unwrap_or(""),
                row["detail"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map_or(String::new(), |s| format!(": {s}")),
                row["hint"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map_or(String::new(), |s| format!(". {s}"))
            ));
        }
        if !success && !failed {
            lines.push("WARNING: replacement integration refresh failed; run pacer doctor".into());
        }
        Ok(lines.join("\n"))
    }
    fn restart(&mut self, path: &Path, version: &str) -> Result<bool, String> {
        let setup = Setup::from_env(&self.ctx.env, path)?;
        let ctx = self.ctx;
        let wait = std::time::Duration::from_secs(30);
        #[cfg(feature = "test-seams")]
        let wait = ctx
            .env
            .get("PACER_TEST_SERVICE_WAIT_MS")
            .and_then(|v| v.parse().ok())
            .map_or(wait, std::time::Duration::from_millis);
        self.restart_with(&setup, version, &mut |svc, version| {
            crate::restart_health::wait_for_service(svc, version, wait, &mut || {
                crate::restart_health::version(ctx, svc.port)
            })
        })
    }
    fn restart_warning(&self) -> Option<&str> {
        self.restart_warning.as_deref()
    }
    fn restart_summary(&self) -> Option<&str> {
        self.restart_summary.as_deref()
    }
}

impl Native<'_> {
    pub(crate) fn restart_with(
        &mut self,
        setup: &Setup,
        version: &str,
        ready: &mut dyn FnMut(&pacer_install::service::Service<'_>, &str) -> bool,
    ) -> Result<bool, String> {
        self.restart_summary = None;
        self.restart_warning = None;
        let svc = setup.service();
        let file = svc.file();
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.to_string()),
        };
        let def = if file.extension().is_some_and(|e| e == "plist") {
            pacer_install::render::parse_plist(&text)
        } else {
            pacer_install::render::parse_unit_lenient(&text, &setup.roots.service_label)
        }
        .map_err(|e| e.to_string())?;
        if !def.argv.first().is_some_and(|exe| {
            std::fs::canonicalize(exe).ok() == std::fs::canonicalize(&self.target).ok()
        }) {
            return Ok(false);
        }
        let label = setup.roots.service_label.as_str();
        let state = setup.manager.state(label).map_err(|e| e.to_string())?;
        if !state.loaded {
            return Ok(false);
        }
        let work = crate::handover::running_work(self.ctx, version);
        if cfg!(target_os = "macos") && text.contains("<string>Background</string>") {
            svc.install(false).map_err(|e| e.to_string())?;
        } else {
            // Service owns the managed systemd migration before manager restart.
            svc.restart().map_err(|e| e.to_string())?;
        }
        if (!work.tasks.is_empty() || !work.sessions.is_empty()) && !ready(&svc, version) {
            self.restart_warning = Some(crate::restart_health::WARNING.into());
            return Ok(true);
        }
        let kept = work.tasks.iter().filter(|t| t.finish_on_old_code).count();
        self.restart_summary = Some(crate::handover::upgrade_summary(
            &format!("Updated to v{version}."),
            work.tasks.len(),
            work.sessions.len(),
            kept,
        ));
        Ok(true)
    }
}
