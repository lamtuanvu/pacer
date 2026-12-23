//! Answering an open question of a live attempt (R48 step 1).
//!
//! The wrapper serves one connection, and the attempt's tracker holds it. So the service never
//! writes to the agent itself: [`answer_live`] reads the journal for the open question request,
//! posts the answer into the run directory (`answer.<key>.json`, created exclusively, so a
//! request is answered once) and waits for the tracker, which delivers it through the driver and
//! reports in `answer.<key>.result`. A service restart in between loses nothing: the next
//! tracker finds the file, and checks that the request is still open before it answers.
use pacer_exec::{
    driver::{AgentDriver, AgentEvent, DriverState, RequestKind},
    journal,
    launch::Launch,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// A question the agent has asked and nobody has answered.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenQuestion {
    pub id: Value,
    pub summary: String,
    /// When the agent asked, in the journal's milliseconds.
    pub at: u64,
}

/// The question an answer is for, as the person who answers saw it.
#[derive(Debug, Clone, Copy)]
pub struct Asked<'a> {
    pub text: &'a str,
    /// `question.at` of the task. `None` when only the text is known.
    pub at: Option<f64>,
}

impl<'a> Asked<'a> {
    /// The question on a task's record.
    pub fn of(question: &'a Value) -> Option<Self> {
        Some(Self {
            text: question["text"].as_str()?,
            at: question["at"].as_f64(),
        })
    }

    fn is(&self, open: &OpenQuestion) -> bool {
        open.summary == self.text
            && self
                .at
                .is_none_or(|at| (at * 1000.0).round() == open.at as f64)
    }
}

/// Why an answer could not be delivered.
#[derive(Debug, PartialEq)]
pub enum AnswerError {
    /// The agent has no open question request.
    NoQuestion,
    /// The attempt's wrapper is gone; its open questions died with it (R44).
    AttemptGone,
    /// This request was already answered.
    Duplicate,
    /// No tracker took the answer in time.
    Unreachable,
    /// The tracker took it and could not deliver it.
    Refused(String),
    Io(String),
}

/// The open `Question` requests the journal in `dir` holds, oldest first.
pub fn open_questions(dir: &Path, driver: &dyn AgentDriver) -> Vec<OpenQuestion> {
    let mut state = DriverState(Value::Null);
    let mut open: Vec<(OpenQuestion, RequestKind)> = Vec::new();
    let mut torn = 0;
    let _ = journal::each_from(
        dir,
        0,
        &mut |line| {
            for event in driver.decode(&line, &mut state) {
                match event {
                    AgentEvent::Request { id, kind, summary } => {
                        let at = line.at;
                        open.push((
                            OpenQuestion {
                                id: id.0,
                                summary,
                                at,
                            },
                            kind,
                        ));
                    }
                    AgentEvent::RequestResolved { id } => open.retain(|(q, _)| q.id != id.0),
                    _ => {}
                }
            }
            true
        },
        &mut torn,
    );
    open.into_iter()
        .filter(|(_, kind)| *kind == RequestKind::Question)
        .map(|(q, _)| q)
        .collect()
}

fn key(id: &Value) -> String {
    id.to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(64)
        .collect()
}

fn file(dir: &Path, key: &str, suffix: &str) -> PathBuf {
    dir.join(format!("answer.{key}.{suffix}"))
}

/// An answer the tracker has not yet delivered.
pub(crate) struct Pending {
    pub request: Value,
    pub text: String,
    delivery_id: Value,
    key: String,
    dir: PathBuf,
}

impl Pending {
    /// Reports the delivery to the service waiting in [`answer_live`].
    pub(crate) fn report(self, outcome: Result<(), String>) {
        let mut body = match outcome {
            Ok(()) => json!({"ok": true}),
            Err(why) => json!({"ok": false, "error": why}),
        };
        // Bind the receipt to the payload taken by this tracker, even if a later
        // publication has replaced `.taken` before this result is observed.
        body["request"] = self.request;
        body["text"] = json!(self.text);
        body["deliveryId"] = self.delivery_id;
        // 0600, written whole under its own name then renamed (SEC-7).
        let _ = pacer_foundation::fsutil::write_private(
            &file(&self.dir, &self.key, "result"),
            body.to_string().as_bytes(),
        );
    }
}

/// The answers posted into `dir`, each taken (renamed) by this caller alone.
pub(crate) fn take_pending(dir: &Path) -> Vec<Pending> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(key) = name
            .strip_prefix("answer.")
            .and_then(|n| n.strip_suffix(".json"))
        else {
            continue;
        };
        let taken = file(dir, key, "taken");
        if std::fs::rename(entry.path(), &taken).is_err() {
            continue;
        }
        let parsed = std::fs::read(&taken)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        let Some(body) = parsed else {
            continue;
        };
        out.push(Pending {
            request: body["request"].clone(),
            text: body["text"].as_str().unwrap_or_default().to_owned(),
            delivery_id: body["deliveryId"].clone(),
            key: key.to_owned(),
            dir: dir.to_path_buf(),
        });
    }
    out
}

fn post(dir: &Path, question: &OpenQuestion, text: &str, now: f64) -> Result<String, AnswerError> {
    let key = key(&question.id);
    let io = |e: std::io::Error| AnswerError::Io(e.to_string());
    if file(dir, &key, "taken").exists() || file(dir, &key, "json").exists() {
        return Err(AnswerError::Duplicate);
    }
    // Its own name: concurrent posters must not swap bodies under each other (B3).
    let tmp = file(
        dir,
        &key,
        &format!("{}.{:016x}.tmp", std::process::id(), rand::random::<u64>()),
    );
    let body = json!({"request": question.id, "text": text, "at": now});
    pacer_foundation::fsutil::write_private(&tmp, body.to_string().as_bytes()).map_err(io)?;
    // `link` fails when the name exists: exactly one poster wins.
    let linked = std::fs::hard_link(&tmp, file(dir, &key, "json"));
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(key),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(AnswerError::Duplicate),
        Err(e) => Err(io(e)),
    }
}

/// The answer this run was given last, whichever way it came.
pub(crate) fn last_given(dir: &Path) -> Option<String> {
    let entries = std::fs::read_dir(dir).ok()?;
    let given = entries.flatten().filter_map(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        let key = name.strip_prefix("answer.")?.strip_suffix(".result")?;
        let read = |suffix| -> Option<Value> {
            serde_json::from_slice(&std::fs::read(file(dir, key, suffix)).ok()?).ok()
        };
        (read("result")?["ok"] == true).then_some(())?;
        let taken = read("taken")?;
        Some((
            taken["at"].as_f64()?,
            entry.metadata().ok()?.modified().ok()?,
            taken["text"].as_str()?.to_owned(),
        ))
    });
    given
        .max_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
        .map(|(_, _, text)| text)
}

fn wait_result(dir: &Path, key: &str, within: Duration) -> Option<Result<(), String>> {
    let end = Instant::now() + within;
    loop {
        if let Some(body) = std::fs::read(file(dir, key, "result"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        {
            return Some(if body["ok"] == true {
                Ok(())
            } else {
                Err(body["error"].as_str().unwrap_or("refused").to_owned())
            });
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Answers the question `asked` of the live attempt in `dir` (`pid` is its wrapper) with `text`, and no
/// other: [`AnswerError::NoQuestion`] when that one is not open any more, whatever else the agent asks.
/// Blocks until the tracker has delivered it, for at most `within` plus a short grace.
pub fn answer_live(
    dir: &Path,
    pid: i32,
    asked: Asked<'_>,
    text: &str,
    now: f64,
    within: Duration,
) -> Result<OpenQuestion, AnswerError> {
    if !pacer_exec::procs::wrapper_alive(pid, dir) {
        return Err(AnswerError::AttemptGone);
    }
    let launch = Launch::read(dir).map_err(|e| AnswerError::Io(e.to_string()))?;
    let driver = pacer_agents::registry()
        .get(&launch.driver)
        .ok_or_else(|| AnswerError::Io(format!("driver {} is not registered", launch.driver)))?;
    let question = open_questions(dir, driver.as_ref())
        .into_iter()
        .rfind(|open| asked.is(open))
        .ok_or(AnswerError::NoQuestion)?;
    let key = post(dir, &question, text, now)?;
    match wait_result(dir, &key, within) {
        Some(Ok(())) => Ok(question),
        Some(Err(why)) => Err(AnswerError::Refused(why)),
        None => {
            // Nobody took it: withdraw it, so a tracker that arrives later does not answer an
            // answer the caller was told failed. If it was taken meanwhile, the result follows.
            if std::fs::remove_file(file(dir, &key, "json")).is_ok() {
                return Err(AnswerError::Unreachable);
            }
            match wait_result(dir, &key, Duration::from_secs(10)) {
                Some(Ok(())) => Ok(question),
                Some(Err(why)) => Err(AnswerError::Refused(why)),
                None => Err(AnswerError::Unreachable),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn question(n: u64) -> OpenQuestion {
        OpenQuestion {
            id: json!(format!("req-{n}")),
            summary: "which?".into(),
            at: 1_000 * n,
        }
    }

    #[test]
    fn a_request_is_answered_once() {
        let dir = tempfile::tempdir().unwrap();
        let key = post(dir.path(), &question(1), "left", 1.0).unwrap();
        assert_eq!(
            post(dir.path(), &question(1), "right", 2.0),
            Err(AnswerError::Duplicate)
        );
        // Another request has its own file.
        post(dir.path(), &question(2), "up", 2.0).unwrap();
        let mut taken = take_pending(dir.path());
        taken.sort_by(|a, b| a.text.cmp(&b.text));
        assert_eq!(
            taken.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
            ["left", "up"]
        );
        assert_eq!(taken[0].request, json!("req-1"));
        // Taken, so still answered once, and nobody takes it twice.
        assert_eq!(
            post(dir.path(), &question(1), "again", 3.0),
            Err(AnswerError::Duplicate)
        );
        assert!(take_pending(dir.path()).is_empty());
        // The tracker's report reaches the waiting caller.
        let first = taken.remove(0);
        first.report(Err("not open".into()));
        assert_eq!(
            wait_result(dir.path(), &key, Duration::from_millis(100)),
            Some(Err("not open".into()))
        );
    }

    #[test]
    fn receipts_keep_the_taken_payload_when_a_later_answer_replaces_it() {
        let dir = tempfile::tempdir().unwrap();
        let key = post(dir.path(), &question(1), "ordinary", 1.0).unwrap();
        let ordinary = take_pending(dir.path()).pop().unwrap();
        let receipt = || -> Value {
            serde_json::from_slice(&std::fs::read(file(dir.path(), &key, "result")).unwrap())
                .unwrap()
        };
        let old = json!({"ok":true,"request":"req-1","text":"ordinary","deliveryId":null});
        assert!(!file(dir.path(), &key, "result").exists());
        // Simulate a structured publisher that passed its ownership scan before
        // the ordinary winner and now reuses the vacant pending filename.
        std::fs::write(
            file(dir.path(), &key, "json"),
            json!({
                "request":"req-1","text":"structured","deliveryId":"question.answer:q:2"
            })
            .to_string(),
        )
        .unwrap();
        let structured = take_pending(dir.path()).pop().unwrap();
        ordinary.report(Ok(()));
        assert_eq!(wait_result(dir.path(), &key, Duration::ZERO), Some(Ok(())));
        assert_eq!(
            receipt(),
            old,
            "taking another payload cannot rebind the old receipt"
        );
        structured.report(Err("not open".into()));
        assert_eq!(
            receipt(),
            json!({"ok":false,"error":"not open","request":"req-1", "text":"structured","deliveryId":"question.answer:q:2"})
        );
        assert_eq!(
            wait_result(dir.path(), &key, Duration::ZERO),
            Some(Err("not open".into()))
        );
    }

    #[test]
    fn an_answer_is_for_the_question_that_was_seen() {
        let open = question(7);
        let is = |text, at| Asked { text, at }.is(&open);
        assert!(is("which?", Some(7.0)) && is("which?", None));
        assert!(!is("which?", Some(8.0)), "the same words, asked again");
        assert!(!is("what?", Some(7.0)) && !is("what?", None));
        assert!(Asked::of(&json!({"at": 7.0})).is_none());
    }

    #[test]
    fn the_last_answer_is_the_last_one_that_was_delivered() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(last_given(dir.path()), None);
        for (n, text, delivered) in [(1, "left", true), (2, "up", true), (3, "down", false)] {
            post(dir.path(), &question(n), text, n as f64).unwrap();
            for pending in take_pending(dir.path()) {
                let outcome = if delivered { Ok(()) } else { Err("no".into()) };
                pending.report(outcome);
            }
        }
        assert_eq!(last_given(dir.path()).as_deref(), Some("up"));
    }

    #[test]
    fn concurrent_posts_never_swap_texts() {
        for round in 0..50 {
            let dir = tempfile::tempdir().unwrap();
            let q = question(round);
            let path = dir.path().to_path_buf();
            let handles: Vec<_> = ["A-text", "B-text"]
                .into_iter()
                .map(|text| {
                    let (path, q) = (path.clone(), q.clone());
                    std::thread::spawn(move || post(&path, &q, text, 1.0))
                })
                .collect();
            let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
            let wins: Vec<usize> = (0..2).filter(|i| results[*i].is_ok()).collect();
            assert_eq!(wins.len(), 1, "{results:?}");
            let taken = take_pending(dir.path());
            assert_eq!(taken.len(), 1);
            let expected = ["A-text", "B-text"][wins[0]];
            assert_eq!(taken[0].text, expected, "round {round}");
            assert_eq!(results[1 - wins[0]], Err(AnswerError::Duplicate));
        }
    }

    #[test]
    fn an_answer_nobody_takes_is_withdrawn() {
        let dir = tempfile::tempdir().unwrap();
        let key = post(dir.path(), &question(3), "late", 1.0).unwrap();
        assert!(wait_result(dir.path(), &key, Duration::from_millis(60)).is_none());
        std::fs::remove_file(file(dir.path(), &key, "json")).unwrap();
        assert!(take_pending(dir.path()).is_empty());
    }
}
