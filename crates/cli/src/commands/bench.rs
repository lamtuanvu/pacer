//! Native `bench` (`src/commands/plan4.ts`). Argument validation runs
//! natively; the classifier run falls to the core.

use super::Env;
use crate::output::CmdResult;

const DECISIONS: &[&str] = &["default", "launch", "plain", "skyline"];
const ADAPTER_IDS: &[&str] = &["rules", "ollama", "jev"];

fn bad(message: String) -> CmdResult {
    CmdResult::fail(2, format!("pacer: {message}\n"))
}

pub fn bench(args: &[String], _env: &Env) -> Option<CmdResult> {
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        if flag == "--json" {
            i += 1;
            continue;
        }
        if !["--decision", "--adapters", "--since", "--limit"].contains(&flag) {
            return Some(bad(format!("unknown flag: {flag}")));
        }
        let Some(value) = args.get(i + 1) else {
            return Some(bad(format!("{flag} requires a value")));
        };
        if value.starts_with("--") {
            return Some(bad(format!("{flag} requires a value")));
        }
        match flag {
            "--decision" => {
                if !DECISIONS.contains(&value.as_str()) {
                    return Some(bad(format!("unknown decision: {value}")));
                }
            }
            "--adapters" => {
                let ids: Vec<&str> = value.split(',').collect();
                if ids.iter().any(|id| !ADAPTER_IDS.contains(id)) {
                    return Some(bad(format!("unknown adapter: {value}")));
                }
            }
            "--since" => {
                if !is_duration(value) {
                    return Some(bad(format!("invalid duration: {value}")));
                }
            }
            _ => {
                if !value.chars().all(|c| c.is_ascii_digit()) || value.parse::<u64>().ok() == Some(0) {
                    return Some(bad(format!("invalid limit: {value}")));
                }
            }
        }
        i += 2;
    }
    None
}

fn is_duration(value: &str) -> bool {
    if let Some(num) = value.strip_suffix('d') {
        return num.parse::<u64>().map(|n| n > 0).unwrap_or(false);
    }
    if let Some(num) = value.strip_suffix('h') {
        return num.parse::<u64>().map(|n| n > 0).unwrap_or(false);
    }
    value.parse::<u64>().map(|n| n > 0).unwrap_or(false)
}