#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::discovery::{AdvertAction, advert_action, observation_from, validate_config};
use pacer_mdns::Interface;
use serde_json::json;
use std::{collections::HashMap, net::Ipv4Addr};

fn advert(txt: serde_json::Value) -> serde_json::Value {
    json!({"rev": 1, "enabled": true, "listen": true, "iface": "en0", "ifaceAddr": "192.168.1.10", "ifaceMask": "255.255.255.0", "advertise": {"instance": "a".repeat(26), "port": 9, "txt": txt}})
}

#[test]
fn config_carries_the_interface_and_no_interface_means_no_radio() {
    let cfg = validate_config(&advert(
        json!({"id": "a".repeat(26), "name": "n", "v": "1"}),
    ))
    .unwrap();
    assert_eq!(
        cfg.iface,
        Some(Interface {
            name: "en0".into(),
            addr: Ipv4Addr::new(192, 168, 1, 10),
            mask: Ipv4Addr::new(255, 255, 255, 0),
        })
    );
    assert!(cfg.listen && cfg.advertise.is_some());
    for iface in [
        json!(null),
        json!(""),
        json!("en0; rm"),
        json!("x".repeat(33)),
        json!(7),
    ] {
        let mut raw = advert(json!({"id": "a".repeat(26), "name": "n", "v": "1"}));
        raw["iface"] = iface;
        let cfg = validate_config(&raw).unwrap();
        assert_eq!(cfg.iface, None);
        assert!(!cfg.listen);
        assert!(cfg.advertise.is_none());
    }
    let mut raw = advert(json!({"id": "a".repeat(26), "name": "n", "v": "1"}));
    raw.as_object_mut().unwrap().remove("iface");
    assert!(!validate_config(&raw).unwrap().listen);
}

#[test]
fn without_a_usable_ipv4_address_and_netmask_there_is_no_radio() {
    let cases = [
        ("ifaceAddr", json!(null)),
        ("ifaceAddr", json!("fe80::1")),
        ("ifaceAddr", json!("192.168.1")),
        ("ifaceAddr", json!("127.0.0.1")),
        ("ifaceAddr", json!("0.0.0.0")),
        ("ifaceAddr", json!("224.0.0.251")),
        ("ifaceMask", json!(null)),
        ("ifaceMask", json!("255.0.255.0")),
        ("ifaceMask", json!("0.0.0.0")),
        ("ifaceMask", json!("255.255.255.255")),
    ];
    for (key, value) in cases {
        let mut raw = advert(json!({"id": "a".repeat(26), "name": "n", "v": "1"}));
        raw[key] = value.clone();
        let cfg = validate_config(&raw).unwrap();
        assert_eq!(cfg.iface, None, "{key} {value}");
        assert!(!cfg.listen && cfg.advertise.is_none(), "{key} {value}");
    }
}

#[test]
fn config_with_bounded_txt_is_accepted() {
    let raw = json!({"rev": 3, "enabled": true, "listen": true, "iface": "en0", "ifaceAddr": "10.0.0.2", "ifaceMask": "255.255.0.0", "advertise": {"instance": "a".repeat(26), "port": 9, "txt": {"id": "a".repeat(26), "name": "pacer-k3x9", "v": "3.1.0"}}});
    let cfg = validate_config(&raw).expect("valid");
    assert_eq!(cfg.rev, 3);
    assert!(cfg.listen);
    let advert = cfg.advertise.expect("advert");
    assert_eq!(advert.port, 9);
    assert_eq!(advert.txt["name"], "pacer-k3x9");
}

#[test]
fn oversized_or_unknown_txt_is_refused() {
    let long = advert(json!({"id": "a".repeat(26), "name": "x".repeat(65), "v": "1"}));
    assert!(validate_config(&long).unwrap().advertise.is_none());
    let extra = advert(json!({"id": "a".repeat(26), "name": "n", "v": "1", "user": "alex"}));
    assert!(validate_config(&extra).unwrap().advertise.is_none());
    let hints = advert(json!({"id": "a".repeat(26), "name": "n", "v": "1", "h": "x".repeat(201)}));
    assert!(validate_config(&hints).unwrap().advertise.is_none());
    let version = advert(json!({"id": "a".repeat(26), "name": "n", "v": "1".repeat(33)}));
    assert!(validate_config(&version).unwrap().advertise.is_none());
    let bad_id = advert(json!({"id": "A".repeat(26), "name": "n", "v": "1"}));
    assert!(validate_config(&bad_id).unwrap().advertise.is_none());
    let no_id = advert(json!({"name": "n", "v": "1"}));
    assert!(validate_config(&no_id).unwrap().advertise.is_none());
}

#[test]
fn largest_allowed_advert_fits_the_record_budget() {
    // The per-key bounds keep the four allowed keys at 338 bytes, inside the 400-byte budget.
    let max = advert(
        json!({"id": "a".repeat(26), "name": "n".repeat(64), "v": "1".repeat(32), "h": "x".repeat(200)}),
    );
    assert!(validate_config(&max).unwrap().advertise.is_some());
}

#[test]
fn disabled_config_neither_listens_nor_advertises() {
    let mut raw = advert(json!({"id": "a".repeat(26), "name": "n", "v": "1"}));
    raw["enabled"] = json!(false);
    let cfg = validate_config(&raw).unwrap();
    assert!(!cfg.listen);
    assert!(cfg.advertise.is_none());
}

#[test]
fn malformed_config_is_rejected() {
    assert!(validate_config(&json!({"enabled": true, "listen": true})).is_none());
    assert!(validate_config(&json!({"rev": -1, "enabled": true, "listen": true})).is_none());
    assert!(validate_config(&json!({"rev": 1, "enabled": "yes", "listen": true})).is_none());
    let port = json!({"rev": 1, "enabled": true, "listen": true, "advertise": {"instance": "a".repeat(26), "port": 70000, "txt": {"id": "a".repeat(26), "name": "n"}}});
    assert!(validate_config(&port).unwrap().advertise.is_none());
    let instance = json!({"rev": 1, "enabled": true, "listen": true, "advertise": {"instance": "my laptop", "port": 9, "txt": {"id": "a".repeat(26), "name": "n"}}});
    assert!(validate_config(&instance).unwrap().advertise.is_none());
    let null =
        json!({"rev": 1, "enabled": true, "listen": false, "iface": "en0", "advertise": null});
    assert_eq!(validate_config(&null).unwrap().advertise, None);
}

#[test]
fn observations_keep_only_known_bounded_keys() {
    let mut p = HashMap::new();
    p.insert("id".to_string(), "b".repeat(26));
    p.insert("name".to_string(), "studio".to_string());
    p.insert("v".to_string(), "3.1.0".to_string());
    p.insert("extra".to_string(), "x".to_string());
    let o = observation_from(&p).expect("kept");
    assert_eq!(o["name"], "studio");
    assert_eq!(o["h"], "");
    assert!(o.get("extra").is_none());
    p.insert("id".to_string(), "short".to_string());
    assert!(observation_from(&p).is_none());
}

#[test]
fn observations_above_any_bound_are_dropped() {
    let base = |k: &str, v: String| {
        let mut p = HashMap::from([("id".to_string(), "c".repeat(26))]);
        p.insert(k.to_string(), v);
        p
    };
    assert!(observation_from(&base("name", "n".repeat(64))).is_some());
    assert!(observation_from(&base("name", "n".repeat(65))).is_none());
    assert!(observation_from(&base("v", "1".repeat(33))).is_none());
    assert!(observation_from(&base("h", "x".repeat(201))).is_none());
    // Unknown keys are not forwarded, but they still count towards the record budget.
    assert!(observation_from(&base("pad", "x".repeat(380))).is_none());
}

fn config(rev: u64, txt: serde_json::Value) -> super::discovery::Config {
    let mut raw = advert(txt);
    raw["rev"] = json!(rev);
    validate_config(&raw).unwrap()
}

#[test]
fn a_new_rev_with_the_same_advert_keeps_the_registration() {
    let txt = json!({"id": "a".repeat(26), "name": "n", "v": "1"});
    let previous = config(1, txt.clone());
    let next = config(2, txt);
    assert_eq!(
        advert_action(Some(&previous), true, &next),
        AdvertAction::Keep
    );
    let mut quiet = next.clone();
    quiet.listen = false;
    assert_eq!(
        advert_action(Some(&previous), true, &quiet),
        AdvertAction::Keep
    );
}

#[test]
fn a_changed_advert_or_interface_registers_again() {
    let txt = json!({"id": "a".repeat(26), "name": "n", "v": "1"});
    let previous = config(1, txt.clone());
    let renamed = config(1, json!({"id": "a".repeat(26), "name": "m", "v": "1"}));
    assert_eq!(
        advert_action(Some(&previous), true, &renamed),
        AdvertAction::Register
    );
    let mut moved = previous.clone();
    moved.advertise.as_mut().unwrap().port = 10;
    assert_eq!(
        advert_action(Some(&previous), true, &moved),
        AdvertAction::Register
    );
    let mut wifi = previous.clone();
    wifi.iface.as_mut().unwrap().name = "en1".to_string();
    assert_eq!(
        advert_action(Some(&previous), true, &wifi),
        AdvertAction::Register
    );
    let mut readdressed = previous.clone();
    readdressed.iface.as_mut().unwrap().addr = Ipv4Addr::new(192, 168, 1, 11);
    assert_eq!(
        advert_action(Some(&previous), true, &readdressed),
        AdvertAction::Register
    );
    assert_eq!(
        advert_action(None, false, &previous),
        AdvertAction::Register
    );
    // A registration that failed is retried on the next poll.
    assert_eq!(
        advert_action(Some(&previous), false, &config(2, txt)),
        AdvertAction::Register
    );
}

#[test]
fn a_null_advert_unregisters() {
    let previous = config(1, json!({"id": "a".repeat(26), "name": "n", "v": "1"}));
    let mut next = previous.clone();
    next.rev = 2;
    next.advertise = None;
    assert_eq!(
        advert_action(Some(&previous), true, &next),
        AdvertAction::Unregister
    );
    assert_eq!(advert_action(Some(&next), false, &next), AdvertAction::Keep);
}

// The radio over an in-memory link: nothing here touches a socket or the network.
mod over_a_memory_link {
    use super::super::discovery::{Opener, Radio};
    use pacer_foundation::Ctx;
    use pacer_mdns::{Advert, Engine, Interface, Responder, Transport};
    use serde_json::{Value, json};
    use std::{
        collections::{BTreeMap, VecDeque},
        io,
        net::{Ipv4Addr, SocketAddrV4},
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    const PEER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbb";
    type Inbox = Arc<Mutex<VecDeque<(Vec<u8>, SocketAddrV4)>>>;
    type Sent = Arc<Mutex<Vec<Vec<u8>>>>;

    struct MemLink {
        inbox: Inbox,
        sent: Sent,
    }
    impl Transport for MemLink {
        fn send(&self, packet: &[u8]) -> io::Result<()> {
            self.sent.lock().unwrap().push(packet.to_vec());
            Ok(())
        }
        fn recv(
            &self,
            buf: &mut [u8],
            timeout: Duration,
        ) -> io::Result<Option<(usize, SocketAddrV4)>> {
            let next = self.inbox.lock().unwrap().pop_front();
            let Some((bytes, source)) = next else {
                std::thread::sleep(timeout.min(Duration::from_millis(10)));
                return Ok(None);
            };
            // Like a socket: what does not fit the buffer is cut, and the responder sees it as oversized.
            let n = bytes.len().min(buf.len());
            buf[..n].copy_from_slice(&bytes[..n]);
            Ok(Some((n, source)))
        }
    }

    struct World {
        _dir: tempfile::TempDir,
        ctx: Ctx,
        radio: Arc<Radio>,
        inbox: Inbox,
        sent: Sent,
        opened: Arc<AtomicUsize>,
        runtime: tokio::runtime::Runtime,
    }

    fn world(state: Option<Value>) -> World {
        let dir = tempfile::tempdir().unwrap();
        if let Some(state) = state {
            std::fs::create_dir_all(dir.path().join("discovery")).unwrap();
            std::fs::write(dir.path().join("discovery/state.json"), state.to_string()).unwrap();
        }
        let ctx = Ctx::with(
            dir.path().into(),
            dir.path().into(),
            Default::default(),
            5_000.0,
        );
        let (inbox, sent): (Inbox, Sent) = Default::default();
        let opened = Arc::new(AtomicUsize::new(0));
        let open: Opener = {
            let (inbox, sent, opened) = (inbox.clone(), sent.clone(), opened.clone());
            Box::new(move |iface: &Interface| {
                opened.fetch_add(1, Ordering::SeqCst);
                Ok(Responder::with_transport(
                    iface.clone(),
                    MemLink {
                        inbox: inbox.clone(),
                        sent: sent.clone(),
                    },
                ))
            })
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let radio = Radio::new(ctx.clone(), "1.2.3", open, runtime.handle().clone());
        World {
            _dir: dir,
            ctx,
            radio,
            inbox,
            sent,
            opened,
            runtime,
        }
    }

    fn on_state(networks: Value) -> Value {
        json!({"rev": 1, "networksRev": 1, "enabled": true, "networks": networks, "silenced": {}, "seen": {}, "prompts": []})
    }

    fn config(advertise: Value) -> Value {
        json!({"rev": 1, "enabled": true, "listen": true, "iface": "en0", "ifaceAddr": "192.168.1.10", "ifaceMask": "255.255.255.0", "advertise": advertise})
    }

    /// A peer's announcement as a second engine on the link would send it.
    fn peer_packets(name: &str) -> Vec<Vec<u8>> {
        peer_packets_as(PEER, name)
    }

    fn peer_packets_as(instance: &str, name: &str) -> Vec<Vec<u8>> {
        let iface = Interface {
            name: "en0".into(),
            addr: Ipv4Addr::new(192, 168, 1, 20),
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
        engine.poll(now)
    }

    fn hear(world: &World, from: [u8; 4], packets: Vec<Vec<u8>>) {
        let mut inbox = world.inbox.lock().unwrap();
        for packet in packets {
            inbox.push_back((packet, SocketAddrV4::new(Ipv4Addr::from(from), 5353)));
        }
    }

    fn seen(world: &World) -> Value {
        let text =
            std::fs::read(world.ctx.pacer_home.join("discovery/state.json")).unwrap_or_default();
        serde_json::from_slice::<Value>(&text).map_or(Value::Null, |s| s["seen"].clone())
    }

    fn pass_until(world: &World, done: impl Fn(&World) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            world.radio.pass_with(&world.ctx, &config(Value::Null));
            if done(world) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn discovery_off_opens_no_link() {
        let world = world(None);
        let off = json!({"rev": 0, "enabled": false, "listen": false, "iface": null, "ifaceAddr": null, "ifaceMask": null, "advertise": null});
        for _ in 0..3 {
            world.radio.pass_with(&world.ctx, &off);
        }
        assert_eq!(world.opened.load(Ordering::SeqCst), 0);
        assert!(world.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn an_on_link_announcement_is_listed_sanitized_and_an_off_link_one_is_dropped() {
        let world = world(Some(on_state(json!({}))));
        world.radio.pass_with(&world.ctx, &config(Value::Null));
        assert_eq!(world.opened.load(Ordering::SeqCst), 1);
        hear(&world, [10, 9, 9, 9], peer_packets("off link"));
        std::thread::sleep(Duration::from_millis(300));
        world.radio.pass_with(&world.ctx, &config(Value::Null));
        assert_eq!(
            seen(&world),
            json!({}),
            "a source outside the subnet is dropped"
        );
        hear(
            &world,
            [192, 168, 1, 20],
            peer_packets("ev\u{202e}il\u{0}name"),
        );
        assert!(
            pass_until(&world, |w| seen(w)[PEER]["name"] == "evilname"),
            "{}",
            seen(&world)
        );
        let s = seen(&world);
        assert_eq!(s[PEER]["version"], "9");
        assert!(
            s[PEER]["promptedAt"].is_number(),
            "the first sighting raises a prompt"
        );
        let raw =
            std::fs::read_to_string(world.ctx.pacer_home.join("discovery/state.json")).unwrap();
        assert!(!raw.contains("202e") && !raw.contains("\\u0000"));
        let _ = &world.runtime;
    }

    #[test]
    fn hostile_datagrams_are_dropped_or_cut_and_never_stored_raw() {
        let world = world(Some(on_state(json!({}))));
        world.radio.pass_with(&world.ctx, &config(Value::Null));
        let other = |c: char| "c".repeat(25) + &c.to_string();
        hear(
            &world,
            [10, 9, 9, 9],
            peer_packets_as(&other('b'), "off link"),
        );
        hear(&world, [192, 168, 1, 21], vec![vec![0xab; 10 * 1024]]);
        hear(
            &world,
            [192, 168, 1, 22],
            peer_packets_as(&other('c'), &"n".repeat(200)),
        );
        hear(
            &world,
            [192, 168, 1, 23],
            peer_packets_as(&other('d'), "ok\u{7}\u{1b}[31mred"),
        );
        assert!(
            pass_until(&world, |w| seen(w)
                .as_object()
                .is_some_and(|s| !s.is_empty())),
            "{}",
            seen(&world)
        );
        std::thread::sleep(Duration::from_millis(500));
        world.radio.pass_with(&world.ctx, &config(Value::Null));
        let names: Vec<Value> = seen(&world)
            .as_object()
            .unwrap()
            .values()
            .map(|x| x["name"].clone())
            .collect();
        assert_eq!(names, [json!("ok[31mred")]);
        let raw =
            std::fs::read_to_string(world.ctx.pacer_home.join("discovery/state.json")).unwrap();
        assert!(!raw.contains("\\u001b") && !raw.contains(&"n".repeat(65)));
    }

    #[test]
    fn observations_queued_when_discovery_is_turned_off_record_nothing() {
        let world = world(Some(on_state(json!({}))));
        world.radio.pass_with(&world.ctx, &config(Value::Null));
        hear(&world, [192, 168, 1, 20], peer_packets("studio"));
        // The responder hears it; the next tick would record it.
        std::thread::sleep(Duration::from_millis(400));
        let state = world.ctx.pacer_home.join("discovery/state.json");
        let mut off = on_state(json!({}));
        off["enabled"] = json!(false);
        std::fs::write(&state, off.to_string()).unwrap();
        let off_config = json!({"rev": 2, "enabled": false, "listen": false, "iface": null, "ifaceAddr": null, "ifaceMask": null, "advertise": null});
        world.radio.pass_with(&world.ctx, &off_config);
        world.radio.pass_with(&world.ctx, &off_config);
        assert_eq!(seen(&world), json!({}), "nothing recorded while off");
        let outbox = world.ctx.pacer_home.join("link/outbox.jsonl");
        let events = std::fs::read_to_string(outbox).unwrap_or_default();
        assert!(!events.contains("discovery.found"), "{events}");
    }

    #[test]
    fn advertising_withdraws_with_a_goodbye_when_the_radio_stops() {
        let world = world(Some(on_state(json!({}))));
        let advert = json!({"instance": "a".repeat(26), "port": 9, "txt": {"id": "a".repeat(26), "name": "studio", "v": "1"}});
        world.radio.pass_with(&world.ctx, &config(advert));
        let deadline = Instant::now() + Duration::from_secs(5);
        while world.sent.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let announced = world.sent.lock().unwrap().len();
        assert!(announced > 0, "the advert is announced");
        world.runtime.block_on(world.radio.stop());
        assert!(
            world.sent.lock().unwrap().len() > announced,
            "stop says goodbye"
        );
    }
}
