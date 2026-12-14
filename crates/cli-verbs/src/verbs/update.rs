//! Binary updater CLI: the same implementation with Core enabled or disabled.
use pacer_foundation::Ctx;
use pacer_update::{native::Native, options::Options, runner};
use std::{collections::HashMap, path::Path};

pub fn run(args: &[String], env: &HashMap<String, String>, exe: &Path, version: &str) -> i32 {
    let o = match Options::parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let home = env
        .get("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let pacer_home = env
        .get("PACER_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".pacer"));
    let ctx = Ctx::with(
        home,
        pacer_home,
        env.clone(),
        pacer_foundation::ctx::unix_now(),
    );
    let target = env
        .get("PACER_BIN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| exe.to_path_buf());
    if !o.check {
        if let Err(e) = runner::preflight(&ctx) {
            eprintln!("pacer update: {e}");
            return 2;
        }
        let state_guard = pacer_install::guard::RealInstall::of_account()
            .map(|real| pacer_install::guard::Guard::new(real, false));
        if let Err(e) =
            state_guard.and_then(|g| g.check_path(&ctx.pacer_home, "write update state"))
        {
            eprintln!("pacer update: {e}");
            return 1;
        }
        if let Err(e) = pacer_update::replace::guard_target(&target) {
            eprintln!("pacer update: {e}");
            return 1;
        }
    }
    if o.check && o.to.is_none() {
        println!("{}", runner::check_report(&ctx, &o, version));
        return 0;
    }
    // Bad base is a usage error in TS, before any feed access.
    if let Some(base) = o.base.as_ref().or_else(|| env.get("PACER_RELEASE_BASE"))
        && let Err(e) = pacer_update::normalize_release_base(base)
    {
        eprintln!("pacer update: {e}");
        return 2;
    }
    let mut fx = Native::new(&ctx, target);
    let mut run = || runner::run(&ctx, &o, version, &mut fx, &mut |_, _, _| Ok(()));
    let result = if o.check {
        run()
    } else {
        pacer_foundation::lock::with_lock(&ctx, "binary-update", Default::default(), run)
            .map_err(|e| e.to_string())
            .and_then(|r| r)
    };
    match result {
        Ok(out) => {
            println!("{out}");
            0
        }
        Err(e) => {
            eprintln!("pacer update: {e}");
            1
        }
    }
}
