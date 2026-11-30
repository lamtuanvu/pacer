//! Hand parsers ported from `src/cli.ts` and `src/commands/accounts.ts`.
//! clap is the router only; arguments are parsed exactly as the core does.

#[cfg(test)]
mod tests;

/// A flag's value, or `true` when it takes none (or is trailing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Flag {
    Value(String),
    True,
}

/// Insertion-ordered options with a map-like lookup, so `--json` rendering keeps order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Opts(Vec<(String, Flag)>);

impl Opts {
    pub fn get(&self, key: &str) -> Option<&Flag> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn insert(&mut self, key: String, value: Flag) {
        if let Some((_, old)) = self.0.iter_mut().find(|(name, _)| *name == key) {
            *old = value;
        } else {
            self.0.push((key, value));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Flag)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parsed {
    pub opts: Opts,
    pub pos: Vec<String>,
}

impl Parsed {
    /// The string value of an option, if it was given one.
    pub fn str(&self, key: &str) -> Option<&str> {
        match self.opts.get(key) {
            Some(Flag::Value(value)) => Some(value),
            _ => None,
        }
    }

    /// True when a boolean option is present, whatever its `Flag` shape.
    pub fn has(&self, key: &str) -> bool {
        self.opts.contains(key)
    }
}

/// `parseFlags` (`src/cli.ts:161-175`). A non-boolean `--k` consumes the next word
/// even when it starts with `--`; a trailing `--k` becomes `true`.
pub fn parse_flags(args: &[String], booleans: &[&str]) -> Parsed {
    let mut opts = Opts::default();
    let mut pos = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if !arg.starts_with("--") {
            pos.push(arg.clone());
        } else {
            let key = arg[2..].to_string();
            if booleans.contains(&key.as_str()) || i + 1 >= args.len() {
                opts.insert(key, Flag::True);
            } else {
                i += 1;
                opts.insert(key, Flag::Value(args[i].clone()));
            }
        }
        i += 1;
    }
    Parsed { opts, pos }
}

/// `commandArgs` (`src/commands/accounts.ts:55-67`): duplicates are errors and
/// a value may not start with `--`.
pub fn command_args(
    args: &[String],
    values: &[&str],
    booleans: &[&str],
) -> Result<Parsed, String> {
    let mut opts = Opts::default();
    let mut pos = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if !arg.starts_with("--") {
            pos.push(arg.clone());
            i += 1;
            continue;
        }
        let key = arg[2..].to_string();
        if opts.contains(&key) {
            return Err(format!("duplicate option: {arg}"));
        }
        if booleans.contains(&key.as_str()) {
            opts.insert(key, Flag::True);
        } else if values.contains(&key.as_str())
            && args.get(i + 1).is_some_and(|next| !next.starts_with("--"))
        {
            i += 1;
            opts.insert(key, Flag::Value(args[i].clone()));
        } else {
            return Err(format!("unknown option or missing value: {arg}"));
        }
        i += 1;
    }
    Ok(Parsed { opts, pos })
}
