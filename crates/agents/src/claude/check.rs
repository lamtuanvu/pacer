//! The runner check for Claude (E15): feature detection through the
//! capabilities the CLI reports, and a pinned tested version range.
//!
//! An "uncertain" harness still runs; the check only says what pacer could
//! not confirm, with the version.

/// The capability that promises an interrupt receipt (design §3.6, E15). Not
/// seen in the 2.1.332 recording, whose `system/init` carries no
/// `capabilities` at all: UNVERIFIED (S1.19 report).
pub const INTERRUPT_RECEIPT_CAPABILITY: &str = "interrupt_receipt_v1";
/// The versions the ported transcripts were recorded with.
pub const TESTED_MIN: &str = "2.1.281";
pub const TESTED_MAX: &str = "2.1.332";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessCheck {
    Supported {
        version: String,
    },
    Uncertain {
        version: Option<String>,
        reason: String,
    },
}

fn parse(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.split(['-', '+', ' ']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    let triple = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(triple)
}

/// Check a Claude Code `version` (from `system/init` `claude_code_version` or
/// `claude --version`) and the reported `capabilities`.
pub fn harness_check(version: Option<&str>, capabilities: &[String]) -> HarnessCheck {
    let uncertain = |reason: String| HarnessCheck::Uncertain {
        version: version.map(str::to_string),
        reason,
    };
    let Some(v) = version else {
        return uncertain("claude did not report its version".into());
    };
    let (Some(have), Some(min), Some(max)) = (parse(v), parse(TESTED_MIN), parse(TESTED_MAX))
    else {
        return uncertain(format!(
            "claude version {v} is not a version pacer can read"
        ));
    };
    if have < min || have > max {
        return uncertain(format!(
            "claude {v} is outside the tested range {TESTED_MIN}..={TESTED_MAX}"
        ));
    }
    if !capabilities
        .iter()
        .any(|c| c == INTERRUPT_RECEIPT_CAPABILITY)
    {
        return uncertain(format!(
            "claude {v} does not report the {INTERRUPT_RECEIPT_CAPABILITY} capability"
        ));
    }
    HarnessCheck::Supported {
        version: v.to_string(),
    }
}
