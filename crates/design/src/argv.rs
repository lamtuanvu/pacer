//! `--project X --mode Y --from Z --force` as the tools' input (`inputOfArgv`).
use pacer_js_json::stringify;
use serde_json::{Map, Value, json};

const FLAGS: [&str; 9] = [
    "project", "mode", "from", "force", "board", "boards", "url", "theme", "viewport",
];

pub fn input(argv: &[&str]) -> Result<Map<String, Value>, String> {
    let mut input = Map::new();
    let mut args = argv.iter();
    while let Some(arg) = args.next() {
        let (flag, joined) = match arg.strip_prefix("--").map(|rest| rest.split_once('=')) {
            Some(Some((flag, value))) => (flag, Some(value)),
            Some(None) => (&arg[2..], None),
            None => ("", None),
        };
        if !FLAGS.contains(&flag) {
            return Err(format!(
                "unexpected argument {}; flags are --project, --board, --boards, --url, --theme, --viewport, --mode, --from and --force",
                stringify(&json!(arg))
            ));
        }
        if input.contains_key(flag) {
            return Err(format!("--{flag} is given twice"));
        }
        if flag == "force" {
            input.insert("force".into(), json!(joined.is_none_or(|v| v == "true")));
            continue;
        }
        let Some(value) = joined.or_else(|| args.next().copied()) else {
            return Err(format!("--{flag} needs a value"));
        };
        let value = match flag {
            "viewport" => {
                let digits = |s: &str| {
                    let ok = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
                    ok.then(|| s.parse::<f64>().ok()).flatten()
                };
                let size = value.split_once('x');
                let size = size.and_then(|(w, h)| Some((digits(w)?, digits(h)?)));
                let (w, h) = size.ok_or("--viewport is <width>x<height>, for example 390x844")?;
                json!({"w": w, "h": h})
            }
            "boards" => {
                let boards = value.split(',').map(str::trim).filter(|b| !b.is_empty());
                json!(boards.collect::<Vec<_>>())
            }
            _ => json!(value),
        };
        input.insert(flag.into(), value);
    }
    Ok(input)
}
