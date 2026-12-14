//! The planner adapter trait (spec 4.2). S2 defines the interface; the four
//! implementations (claude-code, codex, cursor, opencode) land with S4.4, and the
//! transaction engine, journal and undo with S4.3. Nothing here writes.

use std::path::PathBuf;

/// A planner tool pacer can install its MCP entry and skills into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PlannerId {
    ClaudeCode,
    Codex,
    Cursor,
    Opencode,
}

/// Where to look; the adapter never reads the real home on its own.
#[derive(Debug, Clone)]
pub struct DetectEnv {
    pub home: PathBuf,
    pub path: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub installed: bool,
    pub version: Option<String>,
    pub hint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PlanInput {
    pub home: PathBuf,
    pub pacer_home: PathBuf,
    /// The pacer entry to manage, as JSON text the adapter places in its file.
    pub mcp_entry: String,
    pub uninstall: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChangeKind {
    Create,
    Update,
    Restore,
    Unchanged,
    /// A user's own content kept in place.
    Kept,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: PathBuf,
    pub kind: FileChangeKind,
    /// The file's bytes after the change (`None` for a delete or no change).
    pub after: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct CheckEnv {
    pub home: PathBuf,
    pub pacer_home: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub path: PathBuf,
    pub intact: bool,
    pub message: String,
}

pub trait PlannerAdapter: Send + Sync {
    fn id(&self) -> PlannerId;
    /// Binary, version and install hint. No writes.
    fn detect(&self, env: &DetectEnv) -> Detection;
    /// Pure: what would change.
    fn plan(&self, input: &PlanInput) -> Vec<FileChange>;
    /// Whether the managed files are intact.
    fn check(&self, env: &CheckEnv) -> Vec<Finding>;
}
