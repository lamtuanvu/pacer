//! S5.4 scenarios D1-D9: LAN discovery, answered natively with the core off. Every scenario
//! runs with `PACER_CORE=off`; none may `allow_core_reach`. No scenario touches a real network:
//! the radio runs over a file link (`PACER_TEST_DISCOVERY_LINK`) and a fixed network
//! (`PACER_TEST_DISCOVERY_NETWORK`), both `test-seams` only, so those scenarios need
//! `--features test-seams`; the others run without any radio.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};

const KEY: &str = "0123456789abcdef0123456789abcdef";
const PEER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbb";
const MINE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaa";

fn off() -> Sandbox {
    Sandbox::new(Opts::core_off())
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn err(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_ne!(reply.status, 200, "{op} should fail: {}", reply.body);
    reply.json()["error"].clone()
}

fn state_path(sb: &Sandbox) -> PathBuf {
    sb.pacer_home().join("discovery/state.json")
}

fn write_state(sb: &Sandbox, state: &Value) {
    fs::create_dir_all(sb.pacer_home().join("discovery")).unwrap_or_else(|e| panic!("{e}"));
    fs::write(state_path(sb), state.to_string()).unwrap_or_else(|e| panic!("{e}"));
}

fn read_state(sb: &Sandbox) -> Value {
    serde_json::from_slice(&fs::read(state_path(sb)).unwrap_or_default()).unwrap_or(Value::Null)
}

fn state(enabled: bool, networks: Value, seen: Value) -> Value {
    json!({"rev": 1, "networksRev": 1, "enabled": enabled, "networks": networks, "silenced": {}, "seen": seen, "prompts": []})
}

fn peer(prompted: bool) -> Value {
    let mut peer = json!({"discoveryId": PEER, "name": "studio", "version": "1", "hints": "", "network": KEY, "firstSeen": 100, "lastSeen": 100});
    if prompted {
        peer["promptedAt"] = json!(100);
    }
    peer
}

fn home_network(advertise: Value) -> Value {
    json!({KEY: {"label": "Home", "advertise": advertise, "discoveryId": MINE, "muted": false}})
}

#[cfg(feature = "test-seams")]
mod radio {
    use super::*;
    use pacer_mdns::{Advert, Engine, Interface, wire};
    use std::{collections::BTreeMap, net::Ipv4Addr, time::Instant};

    /// A sandbox whose radio runs over a file link on a fixed network.
    pub struct Rig {
        pub sb: Sandbox,
        pub link: PathBuf,
    }

    pub fn rig() -> Rig {
        let mut sb = off();
        let link = sb.scratch("link");
        fs::create_dir_all(link.join("in")).unwrap_or_else(|e| panic!("{e}"));
        let network = sb.scratch("net").join("network.json");
        fs::write(
            &network,
            json!({"key": KEY, "label": "Home", "iface": "en0", "gw": "192.168.1.1", "kind": "mac", "addr": "192.168.1.10", "mask": "255.255.255.0"}).to_string(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        sb.set_env("PACER_DISCOVERY", "on");
        sb.set_env("PACER_TEST_DISCOVERY_LINK", &link.to_string_lossy());
        sb.set_env("PACER_TEST_DISCOVERY_NETWORK", &network.to_string_lossy());
        Rig { sb, link }
    }

    impl Rig {
        pub fn sent(&self) -> Vec<wire::Message> {
            fs::read_to_string(self.link.join("sent.log"))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| {
                    let bytes: Vec<u8> = (0..line.len() / 2)
                        .filter_map(|i| u8::from_str_radix(&line[2 * i..2 * i + 2], 16).ok())
                        .collect();
                    wire::decode(&bytes).ok()
                })
                .collect()
        }

        /// Waits until the radio is listening: it has sent its first browse query.
        pub fn listening(&self) {
            assert!(
                self.sb
                    .wait_until(Duration::from_secs(60), || !self.sent().is_empty()),
                "the radio never opened the link"
            );
        }

        pub fn put(&self, seq: u32, from: [u8; 4], bytes: &[u8]) {
            let [a, b, c, d] = from;
            fs::write(
                self.link
                    .join(format!("in/{seq:04}-{a}.{b}.{c}.{d}-5353.pkt")),
                bytes,
            )
            .unwrap_or_else(|e| panic!("{e}"));
        }

        /// What a second pacer on the link announces.
        pub fn announce(&self, seq: u32, from: [u8; 4], instance: &str, name: &str) {
            let iface = Interface {
                name: "en0".into(),
                addr: Ipv4Addr::from(from),
                mask: Ipv4Addr::new(255, 255, 255, 0),
            };
            let advert = Advert {
                instance: instance.into(),
                port: 9,
                txt: BTreeMap::from([
                    ("id".into(), instance.into()),
                    ("name".into(), name.into()),
                    ("v".into(), "9".into()),
                ]),
            };
            let mut engine = Engine::new(iface);
            let now = Instant::now();
            engine.set_advert(now, Some(advert));
            for (n, packet) in engine.poll(now).into_iter().enumerate() {
                self.put(seq + n as u32, from, &packet);
            }
        }
    }

    pub fn found(sb: &Sandbox, service: &Service) -> Vec<Value> {
        ok(sb, service, "discovery.list", json!({}))["found"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// D2: a second pacer announcing on an approved network is listed, with its name sanitised.
    #[test]
    fn d2_an_announcement_on_an_approved_network_is_listed_and_sanitised() {
        let rig = rig();
        write_state(&rig.sb, &state(true, home_network(json!(true)), json!({})));
        let service = rig.sb.serve();
        rig.listening();
        rig.announce(1, [192, 168, 1, 20], PEER, "stu\u{202e}dio\u{0}\u{200b}");
        assert!(
            rig.sb
                .wait_until(Duration::from_secs(60), || !found(&rig.sb, &service)
                    .is_empty()),
            "the announcement was never listed"
        );
        let list = found(&rig.sb, &service);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["discoveryId"], PEER);
        assert_eq!(list[0]["name"], "studio");
        let all = ok(&rig.sb, &service, "discovery.list", json!({}));
        assert_eq!(all["enabled"], true);
        assert_eq!(all["available"], true);
        assert_eq!(all["network"]["key"], KEY);
        assert_eq!(all["network"]["advertise"], true);
        // The first sighting raised a prompt: the event and the state say so.
        let outbox =
            fs::read_to_string(rig.sb.pacer_home().join("link/outbox.jsonl")).unwrap_or_default();
        assert!(
            outbox.contains("discovery.found") && outbox.contains(PEER),
            "{outbox}"
        );
        let raw = fs::read_to_string(state_path(&rig.sb)).unwrap_or_default();
        assert!(!raw.contains("202e") && !raw.contains("\\u0000"), "{raw}");
        assert!(!rig.sb.marker_present());
    }

    /// D3: a datagram from off the link, an oversized one, an over-long name and a name full of
    /// controls are each dropped or cut; none is stored raw.
    #[test]
    fn d3_hostile_datagrams_are_dropped_or_cut_and_never_stored_raw() {
        let rig = rig();
        write_state(&rig.sb, &state(true, home_network(json!(false)), json!({})));
        let service = rig.sb.serve();
        rig.listening();
        let other = |n: u8| "c".repeat(25) + &char::from(b'a' + n).to_string();
        rig.announce(1, [10, 9, 9, 9], &other(1), "off link");
        rig.put(10, [192, 168, 1, 21], &vec![0xab; 10 * 1024]);
        rig.announce(20, [192, 168, 1, 22], &other(2), &"n".repeat(200));
        rig.announce(30, [192, 168, 1, 23], &other(3), "ok\u{7}\u{1b}[31mred");
        assert!(
            rig.sb
                .wait_until(Duration::from_secs(60), || !found(&rig.sb, &service)
                    .is_empty()),
            "nothing was listed: state {} in {:?}",
            fs::read_to_string(state_path(&rig.sb)).unwrap_or_default(),
            fs::read_dir(rig.link.join("in")).map(|d| d
                .filter_map(|e| e.ok().map(|e| e.file_name()))
                .collect::<Vec<_>>())
        );
        std::thread::sleep(Duration::from_secs(6));
        let list = found(&rig.sb, &service);
        let names: Vec<_> = list
            .iter()
            .map(|f| f["name"].as_str().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(names, ["ok[31mred"], "{names:?}");
        let raw = fs::read(state_path(&rig.sb)).unwrap_or_default();
        assert!(
            !raw.windows(2).any(|w| w == [0x1b, b'['])
                && !String::from_utf8_lossy(&raw).contains("\\u001b")
        );
        assert!(!String::from_utf8_lossy(&raw).contains(&"n".repeat(65)));
    }

    /// D8: an approved network advertises the per-network id, the name and the version, and
    /// nothing else; turning the answer to No withdraws the advert with a goodbye.
    #[test]
    fn d8_the_advert_is_presence_only_and_a_no_withdraws_it() {
        let rig = rig();
        write_state(&rig.sb, &state(true, home_network(json!(true)), json!({})));
        let service = rig.sb.serve();
        rig.listening();
        let advert_keys = |rig: &Rig, ttl_zero: bool| {
            rig.sent()
                .into_iter()
                .flat_map(|m| m.answers.into_iter().chain(m.additionals))
                .filter_map(|r| match r.data {
                    wire::RData::Txt(entries) if (r.ttl == 0) == ttl_zero => Some(
                        entries
                            .iter()
                            .map(|e| String::from_utf8_lossy(e).into_owned())
                            .collect::<Vec<_>>(),
                    ),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert!(
            rig.sb
                .wait_until(Duration::from_secs(60), || !advert_keys(&rig, false)
                    .is_empty()),
            "never advertised"
        );
        let txt = &advert_keys(&rig, false)[0];
        let mut keys: Vec<_> = txt
            .iter()
            .map(|e| e.split('=').next().unwrap_or_default().to_owned())
            .collect();
        keys.sort();
        assert_eq!(keys, ["id", "name", "v"], "{txt:?}");
        assert!(txt.iter().any(|e| e == &format!("id={MINE}")), "{txt:?}");
        let machine = ok(&rig.sb, &service, "machine.get", json!({}));
        let sent = fs::read_to_string(rig.link.join("sent.log")).unwrap_or_default();
        let id = machine["id"].as_str().unwrap_or("-");
        assert!(
            !sent.contains(&id.bytes().map(|b| format!("{b:02x}")).collect::<String>()),
            "the machine id is never advertised"
        );
        let nets = ok(&rig.sb, &service, "discovery.network.get", json!({}));
        let rev = nets["networksRev"].clone();
        ok(
            &rig.sb,
            &service,
            "discovery.network.set",
            json!({"network": KEY, "advertise": false, "expect_rev": rev}),
        );
        assert!(
            rig.sb
                .wait_until(Duration::from_secs(60), || !advert_keys(&rig, true)
                    .is_empty()),
            "no goodbye after No"
        );
    }

    /// D9: the found-machine prompt is raised as an attention item and later closes it.
    #[test]
    fn d9_a_prompt_for_a_found_machine_closes_on_later() {
        let rig = rig();
        write_state(&rig.sb, &state(true, home_network(json!(true)), json!({})));
        let service = rig.sb.serve();
        rig.listening();
        rig.announce(1, [192, 168, 1, 20], PEER, "studio");
        assert!(rig.sb.wait_until(Duration::from_secs(60), || {
            !found(&rig.sb, &service).is_empty()
        }));
        ok(
            &rig.sb,
            &service,
            "discovery.respond",
            json!({"discoveryId": PEER, "action": "later"}),
        );
        let list = found(&rig.sb, &service);
        assert_eq!(list[0]["silenced"], true);
    }
}

/// D1: with discovery off, nothing is bound to the mDNS port, whatever the radio is told.
#[test]
fn d1_discovery_off_binds_no_udp_socket() {
    let mut sb = off();
    // The radio loop runs, but the home says off.
    sb.set_env("PACER_DISCOVERY", "on");
    write_state(&sb, &state(false, json!({}), json!({})));
    let service = sb.serve();
    // Two radio ticks.
    std::thread::sleep(Duration::from_secs(6));
    let list = ok(&sb, &service, "discovery.list", json!({}));
    assert_eq!(list["enabled"], false, "{list}");
    assert_eq!(list["available"], true, "the radio loop is running");
    let lsof = ["/usr/sbin/lsof", "/usr/bin/lsof"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists());
    if let Some(lsof) = lsof {
        let out = std::process::Command::new(lsof)
            .args(["-nP", "-a", "-p", &service.pid.to_string(), "-i", "UDP"])
            .output()
            .unwrap_or_else(|e| panic!("{e}"));
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.contains(":5353"), "{text}");
    }
    assert!(!sb.marker_present());
}

/// Whether the service has any UDP socket on the mDNS port (None when lsof is not installed).
fn binds_mdns(service: &Service) -> Option<bool> {
    let lsof = ["/usr/sbin/lsof", "/usr/bin/lsof"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())?;
    let out = std::process::Command::new(lsof)
        .args(["-nP", "-a", "-p", &service.pid.to_string(), "-i", "UDP"])
        .output()
        .unwrap_or_else(|e| panic!("{e}"));
    Some(String::from_utf8_lossy(&out.stdout).contains(":5353"))
}

/// D1b: a fresh home has discovery on (ADR 0013) and the service writes nothing until an answer is
/// recorded; turning it off and on writes the 0600 file.
#[test]
fn d1b_a_fresh_home_is_on_and_untouched() {
    let sb = off();
    let service = sb.serve();
    let list = ok(&sb, &service, "discovery.list", json!({}));
    assert_eq!(list["enabled"], true, "{list}");
    assert!(!state_path(&sb).exists());
    ok(&sb, &service, "discovery.set", json!({"enabled": false}));
    assert_eq!(read_state(&sb)["enabled"], false);
    ok(&sb, &service, "discovery.set", json!({"enabled": true}));
    assert_eq!(read_state(&sb)["enabled"], true);
    assert_eq!(
        fs::metadata(state_path(&sb))
            .map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777)
            .unwrap_or(0),
        0o600
    );
}

/// D1c: a test sandbox with a fresh home (discovery on by default, `PACER_DISCOVERY=off` from the
/// sandbox) runs no radio and opens no socket on the mDNS port, so no test reaches a real network.
#[test]
fn d1c_a_sandbox_with_a_fresh_home_opens_no_socket() {
    let sb = off();
    let service = sb.serve();
    std::thread::sleep(Duration::from_secs(6));
    let list = ok(&sb, &service, "discovery.list", json!({}));
    assert_eq!(list["enabled"], true, "{list}");
    assert_eq!(
        list["available"], false,
        "no radio loop under PACER_DISCOVERY=off"
    );
    assert_ne!(binds_mdns(&service), Some(true));
    assert!(!state_path(&sb).exists());
    assert!(!sb.marker_present());
}

/// D4: Pair with no pairing plugin is `unavailable` with a hint, the core is not asked, and the
/// prompt stays open.
#[test]
fn d4_pair_without_a_pairing_plugin_is_unavailable_and_the_prompt_stays_open() {
    let sb = off();
    write_state(
        &sb,
        &state(true, home_network(json!(true)), json!({PEER: peer(true)})),
    );
    let before = fs::read(state_path(&sb)).unwrap_or_default();
    let service = sb.serve();
    let error = err(
        &sb,
        &service,
        "discovery.respond",
        json!({"discoveryId": PEER, "action": "pair"}),
    );
    assert_eq!(error["code"], "unavailable", "{error}");
    assert!(
        error["hint"].as_str().is_some_and(|h| h.contains("plugin")),
        "{error}"
    );
    assert_eq!(
        fs::read(state_path(&sb)).unwrap_or_default(),
        before,
        "the prompt stays open"
    );
    assert!(!sb.marker_present());
}

/// D5: a hand-edited state file that does not parse is named, kept, and replaced only by turning
/// discovery on again.
#[test]
fn d5_an_unreadable_state_file_is_named_and_never_overwritten() {
    let sb = off();
    fs::create_dir_all(sb.pacer_home().join("discovery")).unwrap_or_else(|e| panic!("{e}"));
    fs::write(state_path(&sb), "{\"enabled\": tru").unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    let list = ok(&sb, &service, "discovery.list", json!({}));
    assert_eq!(list["enabled"], false);
    assert!(
        list["warning"]
            .as_str()
            .is_some_and(|w| w.contains("discovery/state.json")),
        "{list}"
    );
    let error = err(
        &sb,
        &service,
        "discovery.network.set",
        json!({"network": KEY, "advertise": true, "expect_rev": 0}),
    );
    assert_eq!(error["code"], "conflict", "{error}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|m| m.contains("discovery/state.json")),
        "{error}"
    );
    assert_eq!(
        fs::read_to_string(state_path(&sb)).unwrap_or_default(),
        "{\"enabled\": tru"
    );
    ok(&sb, &service, "discovery.set", json!({"enabled": true}));
    assert_eq!(read_state(&sb)["enabled"], true);
}

/// D6: two clients answering one question from the same revision: the second is a `conflict`.
#[test]
fn d6_two_answers_from_one_revision_conflict() {
    let sb = off();
    write_state(&sb, &state(true, home_network(Value::Null), json!({})));
    let service = sb.serve();
    let rev = ok(&sb, &service, "discovery.network.get", json!({}))["networksRev"].clone();
    let replies: Vec<_> = std::thread::scope(|scope| {
        let calls: Vec<_> = [true, false]
            .into_iter()
            .map(|advertise| {
                let (sb, service, rev) = (&sb, &service, rev.clone());
                scope.spawn(move || {
                    sb.http(
                        service,
                        "discovery.network.set",
                        json!({"network": KEY, "advertise": advertise, "expect_rev": rev}),
                    )
                })
            })
            .collect();
        calls
            .into_iter()
            .map(|c| c.join().unwrap_or_else(|_| panic!("thread")))
            .collect()
    });
    let statuses: Vec<_> = replies.iter().map(|r| r.status).collect();
    assert_eq!(
        statuses.iter().filter(|s| **s == 200).count(),
        1,
        "{statuses:?}"
    );
    let loser = replies
        .iter()
        .find(|r| r.status != 200)
        .map(|r| r.json()["error"].clone())
        .unwrap_or(Value::Null);
    assert_eq!(loser["code"], "conflict", "{loser}");
    assert_eq!(read_state(&sb)["networksRev"], 2);
}

/// D7: Later, Not mine and Stop on this network each close the prompt as their op says.
#[test]
fn d7_later_ignore_and_mute_answer_the_prompt() {
    let sb = off();
    write_state(
        &sb,
        &state(true, home_network(json!(true)), json!({PEER: peer(true)})),
    );
    let service = sb.serve();
    let found = || ok(&sb, &service, "discovery.list", json!({}))["found"][0].clone();
    assert_eq!(found()["silenced"], false);
    ok(
        &sb,
        &service,
        "discovery.respond",
        json!({"discoveryId": PEER, "action": "later"}),
    );
    assert_eq!(found()["silenced"], true);
    assert!(read_state(&sb)["silenced"][PEER].is_i64());
    ok(
        &sb,
        &service,
        "discovery.respond",
        json!({"discoveryId": PEER, "action": "ignore"}),
    );
    assert_eq!(read_state(&sb)["silenced"][PEER], "forever");
    ok(
        &sb,
        &service,
        "discovery.respond",
        json!({"discoveryId": PEER, "action": "mute-network"}),
    );
    assert_eq!(read_state(&sb)["networks"][KEY]["muted"], true);
    let gone = err(
        &sb,
        &service,
        "discovery.respond",
        json!({"discoveryId": "d".repeat(26), "action": "later"}),
    );
    assert_eq!(gone["code"], "not_found");
    // The unauthorised and the grant cases never reach the core either.
    assert!(!sb.marker_present());
}
