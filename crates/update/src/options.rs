//! Public updater arguments, shared by the CLI and the native job.
use crate::is_version;

pub const USAGE: &str = "usage: pacer update [--check [--json]] [--to <version>] [--base <url>] [--no-restart] [--no-reinstall] [--release-ownership [--force]]";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub check: bool,
    pub json: bool,
    pub to: Option<String>,
    pub base: Option<String>,
    pub no_restart: bool,
    pub no_reinstall: bool,
    pub release: bool,
    pub force: bool,
}

impl Options {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let release = args.iter().any(|a| a == "--release-ownership");
        let mut o = Self::default();
        let mut args = args.iter();
        while let Some(a) = args.next() {
            match a.as_str() {
                "--check" => o.check = true,
                "--json" => o.json = true,
                "--no-restart" => o.no_restart = true,
                "--no-reinstall" => o.no_reinstall = true,
                "--release-ownership" => o.release = true,
                "--force" if release => o.force = true,
                "--to" | "--base" => {
                    let Some(v) = args.next().filter(|v| !v.starts_with("--")) else {
                        return Err(format!("pacer update: {a} needs a value\n{USAGE}"));
                    };
                    if a == "--to" {
                        o.to = Some(v.strip_prefix('v').unwrap_or(v).into());
                    } else {
                        o.base = Some(v.clone());
                    }
                }
                _ => return Err(format!("pacer update: unknown argument \"{a}\"\n{USAGE}")),
            }
        }
        if o.json && !o.check {
            return Err(format!("pacer update: --json requires --check\n{USAGE}"));
        }
        if let Some(v) = &o.to
            && !is_version(v)
        {
            return Err(format!(
                "pacer update: invalid version \"{v}\" (expected MAJOR.MINOR.PATCH)"
            ));
        }
        if o.release && o.check {
            return Err(format!(
                "pacer update: --check and --release-ownership cannot be combined\n{USAGE}"
            ));
        }
        Ok(o)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    fn parse(s: &str) -> Result<Options, String> {
        Options::parse(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
    }
    #[test]
    fn flags_and_errors_match_ts() {
        let o = parse("--check --json --to v1.2.3 --base file:///feed --no-restart --no-reinstall")
            .unwrap();
        assert_eq!(o.to.as_deref(), Some("1.2.3"));
        assert!(o.check && o.json && o.no_restart && o.no_reinstall);
        for bad in [
            "--to --check",
            "--base",
            "--force",
            "--json",
            "--to 1",
            "--check --release-ownership",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
