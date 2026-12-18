//! Compile-time build configuration: bundle identifiers, the public build identity and the
//! live harness's fixture lease. Runtime input never changes any of it.

/// Bundle and code-signing identifiers for one build flavour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identifiers {
    pub app: &'static str,
    pub cli: &'static str,
}
pub const RELEASE_IDENTIFIERS: Identifiers = Identifiers {
    app: "dev.pacer.desktop",
    cli: "dev.pacer.cli",
};
/// Fixture builds run beside the user's app and never satisfy a release check.
pub const FIXTURE_IDENTIFIERS: Identifiers = Identifiers {
    app: "dev.pacer.desktop.fixture",
    cli: "dev.pacer.desktop.fixture.cli",
};
pub const fn identifiers(fixture: bool) -> Identifiers {
    if fixture {
        FIXTURE_IDENTIFIERS
    } else {
        RELEASE_IDENTIFIERS
    }
}
/// Selected only by the compiled `ota-fixture` feature, never by runtime input.
pub const IDENTIFIERS: Identifiers = identifiers(cfg!(feature = "ota-fixture"));
pub const APP_ID: &str = IDENTIFIERS.app;

/// Public build diagnostics, also checked before a staged bundle is production-signed.
pub fn build_identity() -> serde_json::Value {
    use sha2::{Digest, Sha256};
    // Diagnostics describe compiled inputs; they confer no authority.
    let enabled = cfg!(any(feature = "ota-production", feature = "ota-fixture"));
    let key = enabled
        .then_some(option_env!("PACER_OTA_PUBLIC_KEY"))
        .flatten();
    let team = if cfg!(feature = "ota-production") {
        option_env!("PACER_APPLE_TEAM_ID").filter(|v| !v.is_empty())
    } else if cfg!(feature = "ota-fixture") {
        Some("FIXTURE000")
    } else {
        None
    };
    let cert = cfg!(feature = "ota-production")
        .then_some(option_env!("PACER_SIGNING_CERT_SHA1").filter(|v| !v.is_empty()))
        .flatten();
    let signer = cfg!(feature = "ota-production")
        .then(|| signer_kind(team, cert))
        .flatten();
    serde_json::json!({
        "fixture":cfg!(feature="ota-fixture"),
        "otaMode":if cfg!(feature="ota-production") {"production"} else if cfg!(feature="ota-fixture") {"fixture"} else {"disabled"},
        "appleTeamId":team,
        "signingCertSha1":cert,
        "signer":signer,
        "updaterKeySha256":key.map(|key|format!("{:x}",Sha256::digest(key.as_bytes()))),
        "fixturePolicySha256":if cfg!(feature="ota-fixture") { option_env!("PACER_OTA_FIXTURE_POLICY").map(|policy|format!("{:x}",Sha256::digest(policy.as_bytes()))) } else { None },
    })
}

fn signer_kind(team: Option<&str>, cert: Option<&str>) -> Option<&'static str> {
    match (team, cert) {
        (Some(_), Some(_)) => Some("both"),
        (Some(_), None) => Some("apple"),
        (None, Some(_)) => Some("self"),
        (None, None) => None,
    }
}

/// The live harness's compiled lease (home, port, service label), while it is still live.
/// Always `None` outside a fixture build.
pub fn fixture_policy() -> Option<crate::fixture_policy::FixturePolicy> {
    #[cfg(feature = "ota-fixture")]
    {
        let policy =
            crate::fixture_policy::FixturePolicy::parse(env!("PACER_OTA_FIXTURE_POLICY")).ok()?;
        policy.validate_live().ok()?;
        Some(policy)
    }
    #[cfg(not(feature = "ota-fixture"))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_signer_kind_names_the_pinned_signers() {
        assert_eq!(signer_kind(Some("TEAM"), Some("CERT")), Some("both"));
        assert_eq!(signer_kind(Some("TEAM"), None), Some("apple"));
        assert_eq!(signer_kind(None, Some("CERT")), Some("self"));
        assert_eq!(signer_kind(None, None), None);
    }
    #[test]
    fn an_ordinary_build_has_no_fixture_lease_and_release_identifiers() {
        if cfg!(feature = "ota-fixture") {
            return;
        }
        assert!(fixture_policy().is_none());
        assert_eq!(APP_ID, "dev.pacer.desktop");
        assert_eq!(build_identity()["otaMode"], "disabled");
    }
}
