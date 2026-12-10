//! The fixed remote scripts. They are data: each file under `scripts/` is byte for byte the
//! TypeScript `SCRIPTS` entry (`src/remote/scripts.ts`, `plugins/pacer-ssh/probe.ts`). User
//! text never becomes script text; it is an argument or stdin.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    Probe,
    CheckRepo,
    SetIdentity,
    Clean,
    BundleOut,
    Binary,
    Question,
    CodexUsage,
    SessionPipe,
}

impl Script {
    pub const ALL: [Script; 9] = [
        Script::Probe,
        Script::CheckRepo,
        Script::SetIdentity,
        Script::Clean,
        Script::BundleOut,
        Script::Binary,
        Script::Question,
        Script::CodexUsage,
        Script::SessionPipe,
    ];

    pub fn text(self) -> &'static str {
        match self {
            Script::Probe => include_str!("../scripts/probe.sh"),
            Script::CheckRepo => include_str!("../scripts/check_repo.sh"),
            Script::SetIdentity => include_str!("../scripts/set_identity.sh"),
            Script::Clean => include_str!("../scripts/clean.sh"),
            Script::BundleOut => include_str!("../scripts/bundle_out.sh"),
            Script::Binary => include_str!("../scripts/binary.sh"),
            Script::Question => include_str!("../scripts/question.sh"),
            Script::CodexUsage => include_str!("../scripts/codex_usage.sh"),
            Script::SessionPipe => include_str!("../scripts/session_pipe.sh"),
        }
    }
}
