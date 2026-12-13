//! `pacer doctor [--json]`.
use crate::{env::DoctorEnv, model::render, ops, registry::has_failure};
use pacer_foundation::Ctx;
use std::{collections::HashMap, sync::Arc};

pub const USAGE: &str = "usage: pacer doctor [--json]";

/// Runs the checks and prints them; exit 1 when any is a failure. Nothing is stored: the
/// report belongs to the `doctor.run` operation.
pub fn run(args: &[String], env: &HashMap<String, String>) -> i32 {
    let json = match args {
        [] => false,
        [flag] if flag == "--json" => true,
        _ => {
            eprintln!("{USAGE}");
            return 2;
        }
    };
    let mut ctx = Ctx::from_env();
    ctx.env = env.clone();
    ctx.now = pacer_foundation::ctx::unix_now();
    let doctor_env = Arc::new(DoctorEnv::system(ctx.clone()));
    let found = ops::run_checks(&ops::registry(&ctx), doctor_env);
    if json {
        match serde_json::to_string_pretty(&found) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                eprintln!("pacer: {error}");
                return 1;
            }
        }
    } else {
        print!("{}", render(&found));
    }
    i32::from(has_failure(&found))
}
