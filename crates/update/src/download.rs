//! Bounded argv-free release downloads; redirects have the same HTTPS policy as TS.
use std::{io::Read, time::Duration};
pub fn bytes(url: &str, max: u64) -> Result<Vec<u8>, String> {
    let fail = |e: String| format!("download failed: {url} ({e})");
    let mut current = url::Url::parse(url).map_err(|e| fail(e.to_string()))?;
    let read = |r: &mut dyn Read| -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        r.take(max.saturating_add(1))
            .read_to_end(&mut out)
            .map_err(|e| fail(e.to_string()))?;
        if out.len() as u64 > max {
            return Err(fail(format!("exceeds {max} byte limit")));
        }
        Ok(out)
    };
    if current.scheme() == "file" {
        let path = current
            .to_file_path()
            .map_err(|()| fail("invalid file URL".into()))?;
        return read(&mut std::fs::File::open(path).map_err(|e| fail(e.to_string()))?);
    }
    crate::feed::normalize_base(url)?;
    let agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(300)))
        .build()
        .new_agent();
    for hop in 0..=5 {
        let mut response = agent
            .get(current.as_str())
            .call()
            .map_err(|e| fail(e.to_string()))?;
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            let loc = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| fail(format!("redirect HTTP {status} has no Location")))?;
            if hop == 5 {
                return Err(fail("redirect limit (5) exceeded".into()));
            }
            let next = current.join(loc).map_err(|e| fail(e.to_string()))?;
            if next.scheme() != "https" || !next.username().is_empty() || next.password().is_some()
            {
                return Err(fail(
                    "redirect must target https:// without user info".into(),
                ));
            }
            current = next;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(fail(format!("HTTP {status}")));
        }
        return read(&mut response.body_mut().as_reader());
    }
    Err(fail("redirect limit exceeded".into()))
}
