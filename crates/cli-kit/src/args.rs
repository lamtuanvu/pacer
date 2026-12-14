//! Parsing driven by a table row (command-line design, "Parsing rules"). A flag declared `Bool`
//! never takes a value; every other kind requires one. This replaces the TypeScript `parseFlags`
//! guess that a flag is boolean when it is the last word.
use crate::table::{Flag, Kind, Verb};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub positionals: Vec<String>,
    /// Position at which `--` ended option parsing.
    pub separator: Option<usize>,
    /// Flags in the order given: name and value (empty for booleans).
    pub flags: Vec<(&'static str, String)>,
}

impl Parsed {
    pub fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|(n, _)| *n == name)
    }
    pub fn flag(&self, name: &str) -> Option<&str> {
        self.flags
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
    }
    pub fn all(&self, name: &str) -> Vec<&str> {
        self.flags
            .iter()
            .filter(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }
    pub fn pos(&self, index: usize) -> Option<&str> {
        self.positionals.get(index).map(String::as_str)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parse {
    Ok(Parsed),
    /// `-h` or `--help` before `--`.
    Help,
    Usage(UsageError),
}

/// A usage error. `bare` means the usage line alone says what is wrong (a missing or extra
/// argument); otherwise `problem` is printed first.
#[derive(Debug, PartialEq, Eq)]
pub struct UsageError {
    pub problem: String,
    pub bare: bool,
}

fn bare(problem: impl Into<String>) -> Parse {
    Parse::Usage(UsageError {
        problem: problem.into(),
        bare: true,
    })
}
fn named(problem: impl Into<String>) -> Parse {
    Parse::Usage(UsageError {
        problem: problem.into(),
        bare: false,
    })
}

fn check_value(flag: &Flag, value: &str) -> Result<(), String> {
    match flag.kind {
        Kind::Bool | Kind::Str | Kind::Path | Kind::OptionalValue { .. } => Ok(()),
        Kind::Int { min, max } => match value.parse::<i64>() {
            Ok(n) if (min..=max).contains(&n) && value.bytes().all(|b| b.is_ascii_digit()) => {
                Ok(())
            }
            _ => Err(format!("{} must be {min} to {max}", flag.name)),
        },
        Kind::Enum(choices) => {
            if choices.contains(&value) {
                Ok(())
            } else {
                Err(format!(
                    "{} must be one of {}",
                    flag.name,
                    choices.join("|")
                ))
            }
        }
    }
}

/// Parses what follows the matched verb path.
pub fn parse(verb: &Verb, rest: &[String]) -> Parse {
    let mut parsed = Parsed::default();
    let mut options = !verb.raw_args;
    let mut i = 0;
    while i < rest.len() {
        let word = rest[i].as_str();
        i += 1;
        if !options || word == "-" || !word.starts_with('-') {
            parsed.positionals.push(word.to_owned());
            continue;
        }
        if word == "--" {
            parsed.separator = Some(parsed.positionals.len());
            options = false;
            continue;
        }
        if word == "-h" || word == "--help" {
            return Parse::Help;
        }
        let Some(long) = word.strip_prefix("--") else {
            return named(format!("unknown flag {word}"));
        };
        let (name, inline) = match long.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (long, None),
        };
        let Some(flag) = verb.flags.iter().find(|f| f.name == name) else {
            return named(format!("unknown flag --{name}"));
        };
        if !flag.repeatable && parsed.has(flag.name) {
            return named(format!("--{} given more than once", flag.name));
        }
        if flag.kind == Kind::Bool {
            if inline.is_some() {
                return named(format!("--{} takes no value", flag.name));
            }
            parsed.flags.push((flag.name, String::new()));
            continue;
        }
        if let Kind::OptionalValue { default, choices } = flag.kind {
            let value = match inline {
                Some(value) => value,
                None => match rest.get(i).filter(|v| {
                    !v.starts_with("--") && (choices.is_empty() || choices.contains(&v.as_str()))
                }) {
                    Some(value) => {
                        i += 1;
                        value.clone()
                    }
                    None => default.to_owned(),
                },
            };
            parsed.flags.push((flag.name, value));
            continue;
        }
        let value = match inline {
            Some(value) => value,
            None => match rest.get(i) {
                // A value may not start with `--` unless written `--flag=value`.
                Some(next) if !next.starts_with("--") => {
                    i += 1;
                    next.clone()
                }
                _ => return named(format!("--{} needs a value", flag.name)),
            },
        };
        if let Err(problem) = check_value(flag, &value) {
            return named(problem);
        }
        parsed.flags.push((flag.name, value));
    }
    if let Some(flag) = verb
        .flags
        .iter()
        .find(|f| f.required && !parsed.has(f.name))
    {
        return bare(format!("missing --{}", flag.name));
    }
    let required = verb.args.iter().filter(|a| a.required).count();
    if parsed.positionals.len() < required {
        let missing = verb.args[parsed.positionals.len()].name;
        return bare(format!("missing <{missing}>"));
    }
    let variadic = verb.args.last().is_some_and(|a| a.variadic);
    if !variadic && parsed.positionals.len() > verb.args.len() {
        let extra = &parsed.positionals[verb.args.len()];
        return bare(format!("unexpected argument {extra}"));
    }
    Parse::Ok(parsed)
}
