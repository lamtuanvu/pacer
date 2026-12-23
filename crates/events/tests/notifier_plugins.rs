//! EXT1: `deliverWithPlugins`. The plugins are a fake host; the bundled notifier runs a stub command
//! found through its own search path.
#![allow(clippy::unwrap_used, clippy::result_large_err)]
use pacer_events::{
    Notifier, OsNotifier, PluginNotifier,
    notifier::{Message, dispatch},
    notifier_os::Platform,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_ops::{
    consumers::{AskError, ConsumerGuard, ConsumerPlugins, UsageAnswer, UsageAsk, set_provider},
    public::Entry,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
    time::Duration,
};

/// Each notifier's answer; `None` is a failed call. Every ask and warning is kept in order.
struct Fake {
    rows: Option<Vec<(&'static str, &'static str)>>,
    answers: HashMap<&'static str, bool>,
    seen: Mutex<Vec<String>>,
    sent: Mutex<Vec<Value>>,
    /// Every ask passes its deadline.
    hangs: std::sync::atomic::AtomicBool,
    /// A message with one of these titles makes the ask pass its deadline.
    hangs_for: Mutex<Vec<&'static str>>,
}

impl ConsumerPlugins for Fake {
    fn entries(&self, _: &Ctx) -> Result<Vec<Entry>, CoreError> {
        let rows = self
            .rows
            .as_ref()
            .ok_or_else(|| CoreError::new(Code::Internal, "unreadable"))?;
        Ok(rows
            .iter()
            .map(|(id, state)| {
                serde_json::from_value(json!({
                    "id": id, "manifest": {"contributes": {"notifier": {}}},
                    "bundled": *id == "pacer-notify", "grant": {}, "state": state, "error": null,
                    "pid": null, "served": [], "protocol": null, "restarts": 0,
                }))
                .unwrap()
            })
            .collect())
    }
    fn usage<'a>(&'a self, _: &'a Ctx, _: &'a str, _: UsageAsk) -> UsageAnswer<'a> {
        unreachable!()
    }
    fn notify(&self, _: &Ctx, id: &str, message: Value) -> Result<bool, AskError> {
        self.seen.lock().unwrap().push(id.into());
        let title = message["title"].as_str().unwrap_or_default();
        let hangs = self.hangs_for.lock().unwrap().iter().any(|t| *t == title);
        self.sent.lock().unwrap().push(message);
        if hangs || self.hangs.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(AskError::Pacer(CoreError::new(Code::PluginTimeout, "late")));
        }
        let answer = self.answers.get(id).copied();
        answer.ok_or_else(|| AskError::Plugin("secret detail".into()))
    }
    fn observe(&self, _: &Ctx, _: Vec<(String, Value)>, _: Duration) -> Vec<Option<Value>> {
        unreachable!()
    }
    fn warn(&self, id: &str, line: &str) {
        self.seen.lock().unwrap().push(format!("{id}: {line}"));
    }
}

struct World {
    dir: tempfile::TempDir,
    ctx: Ctx,
    fake: Arc<Fake>,
    notifier: Arc<dyn Notifier>,
    _guard: ConsumerGuard,
}

/// `command` is the exit code of the platform's command, or `None` when it is not installed.
fn world(
    rows: Option<Vec<(&'static str, &'static str)>>,
    answers: &[(&'static str, bool)],
    command: Option<i32>,
) -> World {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    std::fs::write(
        home.join("strategy.yaml"),
        "planner: claude-code\naccounts: {claude: {kind: claude}}\n",
    )
    .unwrap();
    let bin = home.join("bin");
    std::fs::create_dir(&bin).unwrap();
    if let Some(code) = command {
        let path = bin.join("notify-send");
        let script = format!(
            "#!/bin/sh\necho ran >> '{}'\nexit {code}\n",
            home.join("os.log").display()
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let ctx = Ctx::with(home.clone(), home.clone(), HashMap::new(), 1200.0);
    let fake = Arc::new(Fake {
        rows,
        answers: answers.iter().copied().collect(),
        seen: Mutex::default(),
        sent: Mutex::default(),
        hangs: Default::default(),
        hangs_for: Mutex::default(),
    });
    let os = OsNotifier::with_platform(Platform::Linux).with_search_path(bin.as_os_str());
    World {
        _guard: set_provider(&home, fake.clone()),
        dir,
        ctx,
        fake,
        notifier: Arc::new(PluginNotifier::new(os)),
    }
}

impl World {
    fn deliver(&self) -> bool {
        let message = Message {
            key: "k".into(),
            title: "T".into(),
            body: "B".into(),
            url: "/app/#/".into(),
        };
        self.notifier.deliver(&self.ctx, &message).unwrap()
    }
    fn seen(&self) -> Vec<String> {
        self.fake.seen.lock().unwrap().clone()
    }
    fn os_runs(&self) -> usize {
        std::fs::read_to_string(self.dir.path().join("os.log"))
            .unwrap_or_default()
            .lines()
            .count()
    }
}

const ON: &str = "ready";

/// Id order, not bundled first, and the first that delivers ends it: nobody shows it twice.
#[test]
fn the_first_notifier_in_id_order_that_delivers_is_the_only_one() {
    let w = world(
        Some(vec![
            ("pacer-notify", ON),
            ("zz", ON),
            ("bb", ON),
            ("aa", "idle"),
            ("a-off", "disabled"),
        ]),
        &[("aa", false), ("bb", true), ("zz", true)],
        Some(0),
    );
    assert!(w.deliver());
    assert_eq!(w.seen(), ["aa", "bb"]);
    assert_eq!(w.os_runs(), 0);
    let told = json!({"key": "k", "title": "T", "body": "B", "url": "/app/#/"});
    assert_eq!(*w.fake.sent.lock().unwrap(), [told.clone(), told]);
}

/// A failed call is a fixed line in that plugin's log, without what it said, and the next is asked.
#[test]
fn a_failing_notifier_is_logged_and_the_os_one_still_shows_it() {
    let w = world(
        Some(vec![("pacer-notify", ON), ("fx", ON), ("zz", ON)]),
        &[("zz", true)],
        Some(0),
    );
    assert!(w.deliver());
    assert_eq!(w.seen(), ["fx", "fx: notifier.deliver failed"]);
    assert_eq!(w.os_runs(), 1);
    // The command failing is "not delivered", so the ones after it are asked.
    let w = world(
        Some(vec![("pacer-notify", ON), ("zz", ON)]),
        &[("zz", true)],
        Some(1),
    );
    assert!(w.deliver());
    assert_eq!((w.seen(), w.os_runs()), (vec!["zz".to_owned()], 1));
}

/// Plugins that cannot be listed never silence pacer's own notifier. It reads the same configuration
/// itself, so one that is switched off, or cannot be read, still shows nothing.
#[test]
fn with_plugins_unreadable_the_desktop_notifier_still_decides_for_itself() {
    let w = world(None, &[], Some(0));
    assert!(w.notifier.available(&w.ctx));
    assert!(w.deliver());
    assert_eq!(w.seen(), ["pacer-notify: notifier discovery failed"]);
    assert_eq!(w.os_runs(), 1);
    let strategy = w.dir.path().join("strategy.yaml");
    let base = std::fs::read_to_string(&strategy).unwrap();
    for text in [
        format!("{base}plugins: {{disabled: [pacer-notify]}}\n"),
        "a: [".to_owned(),
    ] {
        std::fs::write(&strategy, text).unwrap();
        assert!(!w.deliver());
    }
    assert_eq!(w.os_runs(), 1);
}

/// A notifier that hangs is waited for once in a pass, however many notifications wait; the desktop one
/// shows them all, and the next pass asks it again.
#[test]
fn a_hung_notifier_is_asked_once_in_a_pass() {
    let item = |n: u32| {
        json!({"id": format!("update:{n}"), "kind": "update", "severity": "decide", "title": "T",
            "detail": "v2", "actions": [], "since": 1000, "notify": "important"})
    };
    let w = world(Some(vec![("fx", ON), ("pacer-notify", ON)]), &[], Some(0));
    w.fake
        .hangs
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let pass = |items: &[Value]| {
        let mut acknowledged = false;
        dispatch(&w.ctx, items, &[], &w.notifier, || acknowledged = true);
        acknowledged
    };
    assert!(pass(&[item(1), item(2), item(3)]));
    assert_eq!(w.seen(), ["fx", "fx: notifier.deliver failed"]);
    assert_eq!(w.os_runs(), 3);
    assert!(pass(&[item(4)]));
    assert_eq!(w.seen().len(), 4);
    assert_eq!(w.os_runs(), 4);
}

/// Messages that make the only notifier hang never hold the others back: the one that timed out last goes
/// last in the next pass, and two such take turns.
#[test]
fn a_message_that_hangs_a_notifier_goes_last_in_the_next_pass() {
    let item = |n: u32, title: &str| {
        json!({"id": format!("update:{n}"), "kind": "update", "severity": "decide", "title": title,
            "detail": "v2", "actions": [], "since": 1000 + n, "notify": "important"})
    };
    let items = [
        item(1, "Bad A"),
        item(2, "Bad B"),
        item(3, "Good C"),
        item(4, "Good D"),
    ];
    let w = world(Some(vec![("fx", ON)]), &[("fx", true)], None);
    *w.fake.hangs_for.lock().unwrap() = vec!["Bad A", "Bad B"];
    let pass = || {
        let before = w.fake.sent.lock().unwrap().len();
        let mut acknowledged = false;
        dispatch(&w.ctx, &items, &[], &w.notifier, || acknowledged = true);
        let sent = w.fake.sent.lock().unwrap();
        let titles = sent[before..]
            .iter()
            .map(|m| m["title"].as_str().unwrap().to_owned());
        (titles.collect::<Vec<_>>(), acknowledged)
    };
    let mut asked: Vec<String> = Vec::new();
    for _ in 0..4 {
        let (titles, acknowledged) = pass();
        assert!(!acknowledged);
        asked.extend(titles);
    }
    let count = |title: &str| asked.iter().filter(|t| *t == title).count();
    assert_eq!((count("Good C"), count("Good D")), (1, 1), "{asked:?}");
    assert_eq!((count("Bad A"), count("Bad B")), (2, 2), "{asked:?}");
    w.fake.hangs_for.lock().unwrap().clear();
    assert!(pass().1, "both are delivered once it answers");
}

/// An installed notifier is enough where the platform has no command, and it has its own full time.
#[test]
fn availability_and_time_count_the_installed_ones() {
    let bundled = world(Some(vec![("pacer-notify", ON)]), &[], None);
    assert!(!bundled.notifier.available(&bundled.ctx));
    assert_eq!(bundled.notifier.bound(&bundled.ctx), Duration::from_secs(6));
    let more = world(
        Some(vec![("pacer-notify", ON), ("fx", ON), ("zz", ON)]),
        &[],
        None,
    );
    assert!(more.notifier.available(&more.ctx));
    assert_eq!(more.notifier.bound(&more.ctx), Duration::from_secs(16));
}

/// Through `dispatch`: a declined notification stays pending, a delivered one is never sent again.
#[test]
fn a_delivered_notification_is_recorded_once_and_a_declined_one_is_retried() {
    let items = [json!({"id":"update:x","kind":"update","severity":"decide",
        "title":"Update ready","detail":"v2","actions":[],"since":1000,"notify":"important"})];
    for (delivers, asked) in [(true, 1), (false, 2)] {
        let w = world(Some(vec![("fx", ON)]), &[("fx", delivers)], None);
        for _ in 0..2 {
            let mut acknowledged = false;
            dispatch(&w.ctx, &items, &[], &w.notifier, || acknowledged = true);
            assert_eq!(acknowledged, delivers);
        }
        assert_eq!(w.seen().len(), asked);
        let sent = w.fake.sent.lock().unwrap()[0].clone();
        assert_eq!(
            sent,
            json!({"key": "update:x:1000", "title": "Update ready", "body": "v2",
            "url": "/app/#/settings/updates"})
        );
    }
}
