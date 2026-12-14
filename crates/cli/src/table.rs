//! The argument table: one row per verb. It drives parsing, usage errors, `--help`, the role
//! allow-lists, the hook list and the exit codes, so none of them can drift from the others.
//! Rows are plain data (command-line design, "The argument table").
use crate::{error::CliError, roles::RoleSet, router::Invocation};

#[path = "table/rows.rs"]
mod rows;
pub use rows::VERBS;

/// The order of the top-level help.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    CoreLoop,
    Accounts,
    Install,
    Sessions,
    Workflow,
    Meta,
}

impl Group {
    pub const ALL: [Group; 6] = [
        Group::CoreLoop,
        Group::Accounts,
        Group::Install,
        Group::Sessions,
        Group::Workflow,
        Group::Meta,
    ];
    pub fn title(self) -> &'static str {
        match self {
            Group::CoreLoop => "Core loop",
            Group::Accounts => "Accounts and plugins",
            Group::Install => "Install and service",
            Group::Sessions => "Sessions and messaging",
            Group::Workflow => "Workflow and canvas",
            Group::Meta => "Meta",
        }
    }
}

/// What a value is. A `Bool` flag never takes a value; every other kind requires one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Str,
    Int {
        min: i64,
        max: i64,
    },
    Enum(&'static [&'static str]),
    /// A file path; `-` means standard input where the flag says so.
    Path,
    /// A legacy optional value: consume a following word only when it matches
    /// `choices` (empty means any word). Otherwise keep the declared default.
    OptionalValue {
        default: &'static str,
        choices: &'static [&'static str],
    },
}

#[derive(Debug, Clone, Copy)]
pub struct Arg {
    pub name: &'static str,
    pub kind: Kind,
    pub required: bool,
    pub variadic: bool,
    pub help: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct Flag {
    /// Without the leading `--`.
    pub name: &'static str,
    pub kind: Kind,
    pub repeatable: bool,
    pub required: bool,
    /// The placeholder shown in usage (`<json>`); empty for booleans.
    pub value: &'static str,
    pub help: &'static str,
}

impl Arg {
    pub const fn required(name: &'static str, help: &'static str) -> Self {
        Self {
            name,
            kind: Kind::Str,
            required: true,
            variadic: false,
            help,
        }
    }
    pub const fn optional(name: &'static str, help: &'static str) -> Self {
        Self {
            name,
            kind: Kind::Str,
            required: false,
            variadic: false,
            help,
        }
    }
}

impl Flag {
    pub const fn boolean(name: &'static str, help: &'static str) -> Self {
        Self {
            name,
            kind: Kind::Bool,
            repeatable: false,
            required: false,
            value: "",
            help,
        }
    }
    pub const fn valued(name: &'static str, value: &'static str, help: &'static str) -> Self {
        Self {
            name,
            kind: Kind::Str,
            repeatable: false,
            required: false,
            value,
            help,
        }
    }
    /// The flag may be given more than once; the values keep their order.
    pub const fn repeated(mut self) -> Self {
        self.repeatable = true;
        self
    }
    pub const fn path(name: &'static str, value: &'static str, help: &'static str) -> Self {
        Self {
            name,
            kind: Kind::Path,
            repeatable: false,
            required: false,
            value,
            help,
        }
    }
}

/// Where a row's usage comes from. `Table` rows are generated from `args` and `flags` and are
/// parsed by the table. `Text` rows are verbs that still run in `pacer-core`: the table knows
/// the verb, who may run it and its summary, and the core keeps parsing the arguments.
#[derive(Debug, Clone, Copy)]
pub enum Syntax {
    Table,
    Text(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// No operation: the verb works on local files or starts a process.
    None,
    /// Answered by the CLI itself (help, version).
    Local,
    /// Streams raw bytes (a terminal or a recording).
    Stream,
    /// Calls one operation of the v3 catalog.
    Call(&'static str),
}

/// `Core` rows are handed to `pacer-core` as today. `Retired` rows exit 2 with the hint.
/// Piece C8 deletes `Core`; after it a `Core` row cannot be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Native,
    Core,
    Retired(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    /// Reads or changes the user's own planner session; a silent no-op under a grant.
    UserPlanner,
    /// The planner guard hook: denies in strict mode, fails open otherwise.
    Guard,
    /// A hidden maintenance worker.
    Worker,
}

/// The exit code of one named outcome, where it is not the default (success 0, failure 2).
#[derive(Debug, Clone, Copy)]
pub struct Exit {
    pub on: &'static str,
    pub code: i32,
}

/// How an operation error maps to an exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrMap {
    /// Every error is 2, as nearly every verb does today.
    AllTwo,
    /// `pacer api`: 2 for `invalid_input`, `too_large` and `unknown_op`, 1 for every other code.
    Api,
}

pub type Handler = fn(&mut Invocation<'_>) -> Result<i32, CliError>;

#[derive(Clone, Copy)]
pub struct Verb {
    /// Words after `pacer`; unique across the table.
    pub path: &'static [&'static str],
    pub group: Group,
    pub summary: &'static str,
    pub syntax: Syntax,
    pub args: &'static [Arg],
    pub flags: &'static [Flag],
    pub op: Op,
    /// Who may run it. Required: a row cannot be built without one.
    pub roles: RoleSet,
    /// The step-worker role applies only when this predicate holds for the arguments.
    pub form: Option<fn(&[String]) -> bool>,
    pub needs_service: bool,
    pub hook: Option<HookKind>,
    pub stage: Stage,
    pub hidden: bool,
    pub err_map: ErrMap,
    pub exit: &'static [Exit],
    /// `--json` failures print `{"error":{...}}` on stderr (`pacer api`).
    pub json_errors: bool,
    /// Flags may come before the subcommand word (`run --json show`).
    pub flags_before_sub: bool,
    /// Pass every argument literally (plugin commands own their flags).
    pub raw_args: bool,
    /// The JSON field line the top-level help carries for this verb.
    pub json_fields: &'static [&'static str],
    /// The Rust implementation. `None` means the verb is answered elsewhere (the core hand-off,
    /// `serve`, `api --stdio`, `status --line`).
    pub run: Option<Handler>,
}

impl Verb {
    pub const fn new(
        path: &'static [&'static str],
        group: Group,
        summary: &'static str,
        roles: RoleSet,
    ) -> Self {
        Self {
            path,
            group,
            summary,
            syntax: Syntax::Table,
            args: &[],
            flags: &[],
            op: Op::None,
            roles,
            form: None,
            needs_service: false,
            hook: None,
            stage: Stage::Core,
            hidden: false,
            err_map: ErrMap::AllTwo,
            exit: &[],
            json_errors: false,
            flags_before_sub: true,
            raw_args: false,
            json_fields: &[],
            run: None,
        }
    }
    pub const fn text(mut self, syntax: &'static str) -> Self {
        self.syntax = Syntax::Text(syntax);
        self
    }
    pub const fn args(mut self, args: &'static [Arg]) -> Self {
        self.args = args;
        self
    }
    pub const fn flags(mut self, flags: &'static [Flag]) -> Self {
        self.flags = flags;
        self
    }
    pub const fn op(mut self, op: Op) -> Self {
        self.op = op;
        self
    }
    pub const fn native(mut self, run: Handler) -> Self {
        self.stage = Stage::Native;
        self.run = Some(run);
        self
    }
    /// Native, but answered by code outside the router (`serve`, `api --stdio`, `version`).
    pub const fn answered_elsewhere(mut self) -> Self {
        self.stage = Stage::Native;
        self
    }
    pub const fn retired(mut self, hint: &'static str) -> Self {
        self.stage = Stage::Retired(hint);
        self
    }
    pub const fn needs_service(mut self) -> Self {
        self.needs_service = true;
        self
    }
    pub const fn hook(mut self, kind: HookKind) -> Self {
        self.hook = Some(kind);
        self
    }
    pub const fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }
    pub const fn err_map(mut self, map: ErrMap) -> Self {
        self.err_map = map;
        self
    }
    pub const fn exit(mut self, exit: &'static [Exit]) -> Self {
        self.exit = exit;
        self
    }
    pub const fn json_errors(mut self) -> Self {
        self.json_errors = true;
        self
    }
    pub const fn raw_args(mut self) -> Self {
        self.raw_args = true;
        self
    }
    pub const fn strict_sub(mut self) -> Self {
        self.flags_before_sub = false;
        self
    }
    pub const fn form(mut self, form: fn(&[String]) -> bool) -> Self {
        self.form = Some(form);
        self
    }
    pub const fn json_fields(mut self, lines: &'static [&'static str]) -> Self {
        self.json_fields = lines;
        self
    }

    pub fn name(&self) -> String {
        self.path.join(" ")
    }

    /// The exit code of a named outcome: the row's override, else 0 for `ok` and 2.
    pub fn exit_code(&self, outcome: &str) -> i32 {
        self.exit
            .iter()
            .find(|e| e.on == outcome)
            .map_or(if outcome == "ok" { 0 } else { 2 }, |e| e.code)
    }

    pub fn is_family_root(&self) -> bool {
        VERBS
            .iter()
            .any(|other| other.path.len() > self.path.len() && other.path.starts_with(self.path))
    }
}

pub const fn exit(on: &'static str, code: i32) -> Exit {
    Exit { on, code }
}
