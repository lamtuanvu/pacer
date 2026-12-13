//! One-binary release metadata. Companion fields are accepted but never installed (S4.16).
use crate::is_version;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct Asset {
    pub file: String,
    pub sha256: String,
    pub size: u64,
}

pub fn parse(raw: &Value, version: &str, os: &str, arch: &str) -> Result<Asset, String> {
    let v = raw["version"]
        .as_str()
        .filter(|v| is_version(v))
        .ok_or_else(|| "invalid manifest.json: version must be MAJOR.MINOR.PATCH".to_owned())?;
    if v != version {
        return Err(format!("manifest.json is for {v}, not {version}"));
    }
    let assets = raw["assets"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "invalid manifest.json: assets must be a non-empty list".to_owned())?;
    let mut seen = HashSet::new();
    let mut found = None;
    for a in assets {
        let (o, ar) = (
            a["os"].as_str().unwrap_or(""),
            a["arch"].as_str().unwrap_or(""),
        );
        if !["darwin", "linux"].contains(&o) || !["arm64", "x64"].contains(&ar) {
            return Err(format!(
                "invalid manifest.json: unsupported os/arch {o}-{ar}"
            ));
        }
        if !seen.insert((o, ar)) {
            return Err(format!(
                "invalid manifest.json: duplicate platform {o}-{ar}"
            ));
        }
        let file = format!("pacer-{o}-{ar}");
        if a["file"] != file {
            return Err(format!("invalid manifest.json: file must be \"{file}\""));
        }
        let hash = a["sha256"]
            .as_str()
            .filter(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            .ok_or_else(|| {
                "invalid manifest.json: sha256 must be 64 lowercase hex characters".to_owned()
            })?;
        let size = a["size"]
            .as_u64()
            .filter(|n| *n > 0 && *n <= 9_007_199_254_740_991)
            .ok_or_else(|| "invalid manifest.json: size must be a positive integer".to_owned())?;
        if o == os && ar == arch {
            found = Some(Asset {
                file,
                sha256: hash.into(),
                size,
            });
        }
    }
    found.ok_or_else(|| format!("release {version} has no build for {os}-{arch}"))
}

pub fn sums(text: &str) -> Result<HashMap<String, String>, String> {
    let mut out = HashMap::new();
    for line in text.lines().map(str::trim) {
        let b = line.as_bytes();
        if b.len() < 67
            || !b[..64].iter().all(u8::is_ascii_hexdigit)
            || b[64] != b' '
            || !b" *".contains(&b[65])
        {
            continue;
        }
        let hash = line[..64].to_ascii_lowercase();
        let file = &line[66..];
        if out.get(file).is_some_and(|p| p != &hash) {
            return Err(format!("SHA256SUMS has conflicting hashes for {file}"));
        }
        out.insert(file.into(), hash);
    }
    Ok(out)
}

pub fn url(base: Option<&str>, version: &str, file: &str) -> String {
    base.map_or_else(
        || format!("https://github.com/lamtuanvu/pacer/releases/download/v{version}/{file}"),
        |b| format!("{b}/{version}/{file}"),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn strict_asset_and_sums() {
        let hash = "a".repeat(64);
        let mut m = json!({"version":"1.2.3","assets":[{"os":"linux","arch":"x64","file":"pacer-linux-x64","sha256":hash,"size":1,"companions":[]}]});
        assert!(parse(&m, "1.2.3", "linux", "x64").is_ok());
        m["assets"][0]["file"] = "../evil".into();
        assert!(parse(&m, "1.2.3", "linux", "x64").is_err());
        assert!(
            sums(&format!(
                "{}  pacer\n{} *pacer",
                "a".repeat(64),
                "b".repeat(64)
            ))
            .is_err()
        );
        assert_eq!(
            sums(&format!("{} *pacer", "A".repeat(64))).unwrap()["pacer"],
            hash
        );
    }
}
