//! A person's write that names no revision. TypeScript reads the task and saves under one task lock, so no
//! other write comes in between. A native write that prepares outside the lock saves by the revision it
//! read; when another write took that revision, the person's is decided again on the task as it is now.
use pacer_foundation::api::{Code, CoreError};
use pacer_store::TaskStore;
use serde_json::Value;

/// A task that keeps changing is refused in the end; the tracker writes about once a second.
const TRIES: usize = 3;

/// Why a write did not happen.
#[derive(Debug)]
pub enum Refused<E> {
    /// The task changed since it was read. Nothing was saved, started or sent.
    Moved(E),
    Final(E),
}

impl<E> From<E> for Refused<E> {
    fn from(error: E) -> Self {
        Self::Final(error)
    }
}

/// A conflict of a step that changes nothing before it is sure of the task's revision.
pub fn moved(error: CoreError) -> Refused<CoreError> {
    match error.code {
        Code::Conflict => Refused::Moved(error),
        _ => Refused::Final(error),
    }
}

/// Runs `write` on `task`, and again on the task as it is now while it answers [`Refused::Moved`], unless
/// the caller named a revision or what they asked for no longer `stands`. A verdict given or taken back
/// meanwhile always ends it: this write was not decided about a reviewed task.
pub fn write_unnamed<T, E>(
    store: &mut TaskStore,
    mut task: Value,
    named: bool,
    stands: impl Fn(&Value) -> bool,
    mut write: impl FnMut(&mut TaskStore, &Value) -> Result<T, Refused<E>>,
) -> Result<T, E> {
    let id = task["id"].as_str().unwrap_or_default().to_owned();
    let verdict = task["review"].clone();
    let stands = |now: &Value| now["review"] == verdict && stands(now);
    let mut left = if named { 0 } else { TRIES - 1 };
    loop {
        let error = match write(store, &task) {
            Ok(done) => return Ok(done),
            Err(Refused::Final(error)) => return Err(error),
            Err(Refused::Moved(error)) => error,
        };
        let now = store.read(&id).ok().flatten();
        match now.filter(|now| left > 0 && now["rev"] != task["rev"] && stands(now)) {
            Some(now) => task = now,
            None => return Err(error),
        }
        left -= 1;
    }
}

/// Whether `now` still waits for an answer to the question `asked` showed.
pub fn same_question(asked: &Value, now: &Value) -> bool {
    let (was, is) = (&asked["question"], &now["question"]);
    is.is_object()
        && is["answer"].is_null()
        && is["text"] == was["text"]
        && is["at"] == was["at"]
        && now["retriedBy"].is_null()
}
