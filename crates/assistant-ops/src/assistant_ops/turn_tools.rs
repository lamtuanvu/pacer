//! One turn's tools (`src/assistant/turn-tools.ts` and `runAssistantTool` in `service.ts`): the turn engine opens a
//! turn's tool context, and every tool call of that turn, whichever backend asks for it, runs here, charged to the
//! turn's one tool-round budget. The context is addressable by turn id for the client operation `assistant.tool`.
//!
//! Opening a turn may issue its `pag_` grant; closing it (or dropping the [`OpenTurn`]) revokes every grant of the
//! turn and removes the context at once, so a call after the turn ends is refused even with a grant that had not
//! yet expired. Closing takes what the calls collected under the same lock that marks the turn closed, and a call
//! records its card, note or result only under that lock while the turn is still open: a call that loses the race
//! is told the turn ended, so the model is never told a card is shown when it is not, and a read that finishes
//! after the end returns nothing. `assistant.tool` checks the caller's grant against the store itself before any read, on top of the
//! caller-role table's check at the door.
#![allow(clippy::result_large_err)]
use super::actions::{self, CardDeps, CardResult};
use super::params::{Params, parse};
use super::redact::Redactor;
use super::tools::{ReadOps, Scope, parse_args, run_read_tool};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_store::{
    TaskStore,
    assistant::{grants, tool_lines::tool_line_with},
};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

pub const TURN_ENDED: &str = "That assistant turn has ended; its tools are closed.";
pub const BUDGET_SPENT: &str = "That turn has used its tool-call budget.";

/// What one turn's tool calls collect, for the end of the turn: cards, notes, the log and cited tasks.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolState {
    pub cards: Vec<Value>,
    pub notes: Vec<String>,
    pub tool_log: Vec<Value>,
    /// Task ids the tool results named, in the order first seen.
    pub seen_tasks: Vec<String>,
    pub used: u32,
    pub max: u32,
}

/// The host-drawn line of one tool call (`toolLine`) and its one-line name, for the turn's journal item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolLine {
    pub name: String,
    pub category: String,
    pub verb: String,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolOutcome {
    pub content: String,
    pub ok: bool,
    pub line: ToolLine,
}

/// The tool context of one live turn.
pub struct TurnTools {
    pub turn_id: String,
    pub conversation_id: String,
    pacer_home: PathBuf,
    pub scope: Scope,
    pub redactor: Redactor,
    reads: Arc<dyn ReadOps>,
    cards: Arc<dyn CardDeps>,
    state: Mutex<ToolState>,
    /// Set only while `state` is locked, so a call that checks it under that lock sees the close or none of it.
    closed: AtomicBool,
    /// The turn's grant is revoked once, on the first close.
    revoked: AtomicBool,
}

/// `\bt-\d{8}-\d{6}-[0-9a-f]{4}\b`: the task ids a result names.
fn task_ids(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let word = |i: usize| {
        bytes
            .get(i)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    };
    let shape = |s: &[u8]| {
        s.len() == 22
            && s[0] == b't'
            && s[1] == b'-'
            && s[2..10].iter().all(u8::is_ascii_digit)
            && s[10] == b'-'
            && s[11..17].iter().all(u8::is_ascii_digit)
            && s[17] == b'-'
            && s[18..22]
                .iter()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i + 22 <= bytes.len() {
        if (i == 0 || !word(i - 1)) && shape(&bytes[i..i + 22]) && !word(i + 22) {
            out.push(text[i..i + 22].to_owned());
            i += 22;
        } else {
            i += 1;
        }
    }
    out
}

/// Model-supplied text as one clean line of at most 128 code points (`oneLineName`).
fn one_line_name(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(128)
        .collect()
}

/// The read ops see the person's own view: none of the caller's grant or role variables travel with them.
fn read_ctx(ctx: &Ctx) -> Ctx {
    let mut ctx = ctx.clone();
    for var in [
        "PACER_ASSISTANT_GRANT",
        "PACER_WORK_GRANT",
        "PACER_RUN_GRANT",
        "PACER_ENFORCEMENT_TOKEN",
        "PACER_ROLE",
        "PACER_TASK_ID",
    ] {
        ctx.env.remove(var);
    }
    ctx
}

impl TurnTools {
    /// A driver decision consumes no tool round; actual MCP calls are charged through assistant.tool.
    pub(crate) fn record_permission(&self, tool: &str, allowed: bool) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.closed.load(Ordering::SeqCst) && state.tool_log.len() < 64 {
            state
                .tool_log
                .push(json!({"tool":tool,"status":if allowed {"allowed"} else {"denied"}}));
            return true;
        }
        false
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ToolState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A copy of what the turn's calls collected so far.
    pub fn state(&self) -> ToolState {
        self.lock().clone()
    }

    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Run one tool call of the turn: charge the budget first, so one past the maximum is refused; then
    /// `propose_action` becomes a card the user confirms, and every other call runs through the read pipeline and
    /// comes back as delimited data.
    pub async fn call(
        &self,
        ctx: &Ctx,
        name: &str,
        args: &Value,
    ) -> Result<ToolOutcome, CoreError> {
        self.call_with(ctx, name, args, &mut |_| {}).await
    }

    /// [`call`](Self::call), telling `started` the call's line once it is charged and before it runs (the turn
    /// engine shows it as a running journal item).
    pub async fn call_with(
        &self,
        ctx: &Ctx,
        name: &str,
        args: &Value,
        started: &mut (dyn FnMut(&ToolLine) + Send),
    ) -> Result<ToolOutcome, CoreError> {
        let ended = || CoreError::new(Code::NotAllowed, TURN_ENDED);
        {
            let mut state = self.lock();
            if self.closed() {
                return Err(ended());
            }
            if state.used >= state.max {
                return Err(CoreError::new(Code::NotAllowed, BUDGET_SPENT));
            }
            state.used += 1;
        }
        // A line never shows arguments the tool itself refuses.
        let shown = parse_args(name, args).unwrap_or_default();
        let redact = |text: &str| self.redactor.text(text);
        let (category, verb, target) = tool_line_with(name, &shown, &redact);
        let line = ToolLine {
            name: one_line_name(&self.redactor.text(name)),
            category,
            verb,
            target,
        };
        started(&line);
        let ctx = read_ctx(ctx);
        if name == "propose_action" {
            let proposal = actions::parse_proposal(args);
            let card = match proposal {
                Some(_) => actions::build_card(&ctx, args, &*self.cards, &self.redactor),
                None => CardResult::Note("A proposed action was dropped: it was malformed.".into()),
            };
            let mut state = self.lock();
            if self.closed() {
                return Err(ended());
            }
            state.tool_log.push(
                json!({"name": name, "op": proposal.map(|(op, ..)| self.redactor.text(&op))}),
            );
            return Ok(match card {
                CardResult::Card(card) => {
                    state.cards.push(card);
                    ToolOutcome {
                        content: "The proposal is shown to the user as a card. It has not run."
                            .into(),
                        ok: true,
                        line,
                    }
                }
                CardResult::Note(note) => {
                    state.notes.push(note.clone());
                    ToolOutcome {
                        content: note,
                        ok: false,
                        line,
                    }
                }
            });
        }
        let out = run_read_tool(&ctx, name, args, &*self.reads, &self.scope, &self.redactor).await;
        let mut state = self.lock();
        if self.closed() {
            return Err(ended());
        }
        for id in task_ids(&out.content) {
            if !state.seen_tasks.contains(&id) {
                state.seen_tasks.push(id);
            }
        }
        let mut entry = Map::new();
        entry.insert("name".into(), json!(name));
        entry.insert("ok".into(), json!(out.ok));
        if !args.is_null() {
            entry.insert("args".into(), self.redactor.json(args));
        }
        state.tool_log.push(Value::Object(entry));
        // Tool results travel as delimited data, apart from the instructions.
        Ok(ToolOutcome {
            content: format!(
                "<data tool=\"{}\">\n{}\n</data>",
                // Only a known tool's name is shown; the model's own text never reaches the tag.
                super::tools::TOOL_NAMES
                    .iter()
                    .find(|known| **known == name)
                    .copied()
                    .unwrap_or("unknown"),
                out.content
            ),
            ok: out.ok,
            line,
        })
    }

    /// End the turn's tools at once: mark them closed and take what they collected under one lock, remove the
    /// turn from the registry, and revoke its grant (once). Safe to call again; later calls only read the state.
    pub fn shut(self: &Arc<Self>) -> ToolState {
        let state = {
            let state = self.lock();
            self.closed.store(true, Ordering::SeqCst);
            state.clone()
        };
        {
            let mut open = open_turns();
            if open
                .get(&self.turn_id)
                .is_some_and(|t| Arc::ptr_eq(t, self))
            {
                open.remove(&self.turn_id);
            }
        }
        if !self.revoked.swap(true, Ordering::SeqCst) {
            // A grant that is not revoked stays live until its deadline: say so, never silently.
            let revoked = TaskStore::open(&self.pacer_home)
                .map_err(|e| e.to_string())
                .and_then(|mut store| {
                    let db = store.connection().map_err(|e| e.to_string())?;
                    grants::revoke(db, &self.turn_id).map_err(|e| e.to_string())
                });
            if let Err(error) = revoked {
                eprintln!(
                    "pacer: assistant turn {}: its grant was not revoked: {error}",
                    self.turn_id
                );
            }
        }
        state
    }
}

static OPEN: LazyLock<Mutex<HashMap<String, Arc<TurnTools>>>> = LazyLock::new(Mutex::default);

fn open_turns() -> std::sync::MutexGuard<'static, HashMap<String, Arc<TurnTools>>> {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The live turn `turn_id` of this home, if its tools are open.
pub fn find(ctx: &Ctx, turn_id: &str) -> Option<Arc<TurnTools>> {
    open_turns()
        .get(turn_id)
        .filter(|t| t.pacer_home == ctx.pacer_home && !t.closed())
        .cloned()
}

/// What the turn engine knows when a turn starts.
pub struct TurnSpec {
    pub turn_id: String,
    pub conversation_id: String,
    pub scope: Scope,
    /// `limits.maxToolRounds`.
    pub max_rounds: u32,
    /// When the turn's grant stops answering even if the turn never ends (seconds).
    pub deadline_at: f64,
    /// Issue a `pag_` grant (a backend that calls tools from another process needs one).
    pub grant: bool,
    /// The turn's redactor when the engine already built it; none reads the keys again.
    pub redactor: Option<Redactor>,
}

/// A live turn's tools. Closing or dropping it ends them and revokes the turn's grant.
pub struct OpenTurn {
    tools: Arc<TurnTools>,
    grant: Option<String>,
}

impl OpenTurn {
    pub fn tools(&self) -> &Arc<TurnTools> {
        &self.tools
    }

    /// The turn's `pag_` token, for the backend only. Never log it.
    pub fn grant(&self) -> Option<&str> {
        self.grant.as_deref()
    }

    /// End the turn's tools; returns what they collected.
    pub fn close(self) -> ToolState {
        self.tools.shut()
    }
}

impl Drop for OpenTurn {
    fn drop(&mut self) {
        self.tools.shut();
    }
}

/// Open a turn's tools: its redactor over every configured key, its scope and budget, and, when asked, its grant.
/// A turn id that is already open is refused.
pub async fn open(
    ctx: &Ctx,
    spec: TurnSpec,
    reads: Arc<dyn ReadOps>,
    cards: Arc<dyn CardDeps>,
) -> Result<OpenTurn, CoreError> {
    let redactor = match spec.redactor {
        Some(redactor) => redactor,
        None => super::secrets::redactor_for(ctx).await,
    };
    let tools = Arc::new(TurnTools {
        turn_id: spec.turn_id.clone(),
        conversation_id: spec.conversation_id.clone(),
        pacer_home: ctx.pacer_home.clone(),
        scope: spec.scope,
        redactor,
        reads,
        cards,
        state: Mutex::new(ToolState {
            max: spec.max_rounds,
            ..ToolState::default()
        }),
        closed: AtomicBool::new(false),
        revoked: AtomicBool::new(false),
    });
    {
        let mut open = open_turns();
        if open.get(&spec.turn_id).is_some_and(|t| !t.closed()) {
            return Err(CoreError::new(
                Code::Conflict,
                "That assistant turn is already open.",
            ));
        }
        open.insert(spec.turn_id.clone(), Arc::clone(&tools));
    }
    // From here a drop closes the turn, so a failed grant leaves nothing open.
    let mut turn = OpenTurn { tools, grant: None };
    if spec.grant {
        let mut store = TaskStore::open(&ctx.pacer_home).map_err(super::store_error)?;
        let db = store.connection().map_err(super::store_error)?;
        turn.grant = Some(
            grants::issue(
                db,
                &spec.turn_id,
                &spec.conversation_id,
                spec.deadline_at,
                ctx.now,
            )
            .map_err(|e| CoreError::new(Code::InvalidInput, e.to_string()))?,
        );
    }
    Ok(turn)
}

/// The caller's own grant, checked against the store: it must be live and name this turn. Fails closed.
fn check_grant(ctx: &Ctx, turn_id: &str) -> Result<(), CoreError> {
    let refused = |message: &str| CoreError::new(Code::NotAllowed, message);
    let token = ctx
        .env
        .get("PACER_ASSISTANT_GRANT")
        .filter(|t| !t.is_empty())
        .ok_or_else(|| refused("assistant.tool needs the turn's assistant grant."))?;
    if !grants::well_formed(token) {
        return Err(refused("Invalid assistant grant"));
    }
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(super::store_error)?;
    let db = store.connection().map_err(super::store_error)?;
    match grants::authorize(db, token, ctx.now).map_err(super::store_error)? {
        None => Err(refused("Expired or revoked assistant grant")),
        Some(grant) if grant.turn_id != turn_id => {
            Err(refused("This assistant grant belongs to another turn."))
        }
        Some(_) => Ok(()),
    }
}

/// `assistant.tool`: run one tool for the turn in progress, under that turn's grant.
pub fn assistant_tool(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let Params::Tool {
            turn_id,
            name,
            params,
        } = parse("assistant.tool", params)?
        else {
            return Err(CoreError::new(Code::Internal, "assistant.tool parameters"));
        };
        check_grant(ctx, &turn_id)?;
        let turn =
            find(ctx, &turn_id).ok_or_else(|| CoreError::new(Code::NotAllowed, TURN_ENDED))?;
        let out = turn.call(ctx, &name, &params).await?;
        Ok(json!({"name": name, "content": out.content, "ok": out.ok}))
    })
}

#[cfg(test)]
#[path = "turn_tools_tests.rs"]
mod tests;
