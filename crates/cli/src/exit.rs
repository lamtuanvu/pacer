//! Exit codes. The rule is that the Rust CLI keeps today's code per verb: the table row says how an
//! operation error maps, and `test/fixtures/cli-exit/exit-codes.json` (captured from the TypeScript
//! CLI) is the authority the tests compare against.
use crate::table::{ErrMap, Verb};
use pacer_foundation::api::Code;

pub const OK: i32 = 0;
/// The default for a usage error, a refusal and nearly every operation failure.
pub const FAILURE: i32 = 2;
/// A wait or watch interrupted with Ctrl-C.
pub const INTERRUPTED: i32 = 130;
/// A verb that exists but is not available in this build yet (`PACER_CORE=off` and a `Core` row).
pub const UNAVAILABLE: i32 = 69;

/// The exit code a verb returns for an operation error.
pub fn for_error(verb: &Verb, code: Code) -> i32 {
    match verb.err_map {
        ErrMap::AllTwo => FAILURE,
        ErrMap::Api => {
            if matches!(code, Code::InvalidInput | Code::TooLarge | Code::UnknownOp) {
                2
            } else {
                1
            }
        }
    }
}
