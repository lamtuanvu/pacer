//! The LAN discovery radio (SEC-11, SEC-16): presence-only mDNS adverts and browsing, a loop on
//! the one scheduler (`pacer-runtime`). Each tick asks `pacer-discovery-ops` for the advert
//! config (every policy decision stays there) and hands it bounded raw observations, both as
//! in-process calls. mDNS runs on `pacer-mdns`, which answers and accepts only on-link IPv4
//! traffic on the one interface. mDNS failures never stop `pacer serve`.
use pacer_discovery_ops::{
    network::record_radio_contact,
    radio::{build_radio_config, radio_network, record_observations},
};
use pacer_foundation::Ctx;
use pacer_mdns::{Advert, Interface, Responder, valid_netmask};
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, TickCx, TickReport};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    net::Ipv4Addr,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

const ID_LEN: usize = 26;
const IFACE_MAX: usize = 32;
const TXT_MAX: usize = 400;
const QUEUE_MAX: usize = 64;
const STOP_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub rev: u64,
    pub enabled: bool,
    pub listen: bool,
    /// The default route's interface with its IPv4 address and netmask (SEC-11): the only link the
    /// radio uses. None means no radio.
    pub iface: Option<Interface>,
    pub advertise: Option<Advert>,
}

/// An interface name such as `en0` or `wlp2s0`.
fn is_iface(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= IFACE_MAX
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:@-".contains(&b))
}

/// An IPv4 address the radio can serve a link from.
fn ipv4(raw: &Value, key: &str) -> Option<Ipv4Addr> {
    raw.get(key)?.as_str()?.parse().ok()
}

/// The interface name with its IPv4 address and netmask, all three valid, or None.
fn iface_from(raw: &Value) -> Option<Interface> {
    let name = raw.get("iface")?.as_str().filter(|i| is_iface(i))?;
    let addr = ipv4(raw, "ifaceAddr").filter(|a| {
        !(a.is_unspecified() || a.is_loopback() || a.is_multicast() || a.is_broadcast())
    })?;
    let mask = ipv4(raw, "ifaceMask").filter(|m| valid_netmask(*m))?;
    Some(Interface {
        name: name.to_string(),
        addr,
        mask,
    })
}

/// A per-network discovery id: 26 lowercase base32 characters.
fn is_id(s: &str) -> bool {
    s.len() == ID_LEN
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
}

/// The byte bound for each allowed TXT key; any other key is refused.
fn bound(key: &str) -> Option<usize> {
    match key {
        "id" => Some(ID_LEN),
        "name" => Some(64),
        "v" => Some(32),
        "h" => Some(200),
        _ => None,
    }
}

/// Wire size of a TXT record: a length byte, the key, `=` and the value per entry.
fn txt_size<'a>(entries: impl Iterator<Item = (&'a str, &'a str)>) -> usize {
    entries.map(|(k, v)| k.len() + v.len() + 2).sum()
}

fn bounded_txt(txt: &BTreeMap<String, String>) -> bool {
    txt.get("id").is_some_and(|id| is_id(id))
        && txt.get("name").is_some_and(|name| !name.is_empty())
        && txt
            .iter()
            .all(|(k, v)| bound(k).is_some_and(|max| v.len() <= max))
        && txt_size(txt.iter().map(|(k, v)| (k.as_str(), v.as_str()))) <= TXT_MAX
}

fn advert_from(raw: &Value) -> Option<Advert> {
    let instance = raw.get("instance")?.as_str()?;
    let port = u16::try_from(raw.get("port")?.as_u64()?).ok()?;
    let txt = raw
        .get("txt")?
        .as_object()?
        .iter()
        .map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
        .collect::<Option<BTreeMap<_, _>>>()?;
    (is_id(instance) && port != 0 && bounded_txt(&txt)).then(|| Advert {
        instance: instance.to_string(),
        port,
        txt,
    })
}

/// Parses the core's radio config. An advert outside the hard bounds is dropped, never trimmed.
/// Without a valid interface, IPv4 address and netmask the radio neither listens nor advertises.
pub fn validate_config(raw: &Value) -> Option<Config> {
    let rev = raw.get("rev")?.as_u64()?;
    let enabled = raw.get("enabled")?.as_bool()?;
    let listen = raw.get("listen")?.as_bool()?;
    let iface = iface_from(raw).filter(|_| enabled);
    let advertise = raw.get("advertise").and_then(advert_from);
    Some(Config {
        rev,
        enabled,
        listen: listen && iface.is_some(),
        advertise: advertise.filter(|_| iface.is_some()),
        iface,
    })
}

/// Keeps only the bounded `id`, `name`, `v` and `h` of a discovered TXT record; the core sanitizes them.
pub fn observation_from(props: &HashMap<String, String>) -> Option<Value> {
    let id = props.get("id").filter(|id| is_id(id))?;
    if txt_size(props.iter().map(|(k, v)| (k.as_str(), v.as_str()))) > TXT_MAX {
        return None;
    }
    let mut out = json!({"id": id});
    for key in ["name", "v", "h"] {
        let value = props.get(key).map_or("", String::as_str);
        if bound(key).is_none_or(|max| value.len() > max) {
            return None;
        }
        out[key] = json!(value);
    }
    Some(out)
}

/// What the radio does with its advert after a poll.
#[derive(Debug, PartialEq, Eq)]
pub enum AdvertAction {
    Keep,
    /// Publish the next advert; `pacer-mdns` says goodbye to a renamed one.
    Register,
    Unregister,
}

/// Decides from the effective advert alone. `rev` moves with every batch of observations, so it
/// must not cause goodbye packets and a re-announce, which mDNS answers with conflict suffixes.
pub fn advert_action(previous: Option<&Config>, advertised: bool, next: &Config) -> AdvertAction {
    let same = previous.is_some_and(|p| p.iface == next.iface && p.advertise == next.advertise);
    match (&next.advertise, advertised) {
        (None, true) => AdvertAction::Unregister,
        (None, false) => AdvertAction::Keep,
        (Some(_), true) if same => AdvertAction::Keep,
        (Some(_), _) => AdvertAction::Register,
    }
}

/// Opens the radio on an interface. The default opens the multicast socket; tests inject a
/// responder over an in-memory link, so no scenario touches the network.
pub type Opener = Box<dyn Fn(&Interface) -> Result<Responder, String> + Send + Sync>;

/// The multicast socket on the interface, except in a `test-seams` build, which never opens a
/// real socket: it runs over the file link named by `PACER_TEST_DISCOVERY_LINK`, or not at all.
pub fn system_opener() -> Opener {
    Box::new(|iface| {
        #[cfg(feature = "test-seams")]
        {
            match std::env::var_os("PACER_TEST_DISCOVERY_LINK") {
                Some(dir) => Ok(Responder::with_transport(
                    iface.clone(),
                    super::discovery_link::FileLink::new(dir.into()),
                )),
                None => Err("test build: no real multicast".into()),
            }
        }
        #[cfg(not(feature = "test-seams"))]
        Responder::start(&iface.name, iface.addr, iface.mask).map_err(|error| error.to_string())
    })
}

struct Mdns {
    responder: Responder,
    iface: Interface,
    advertised: bool,
    browsing: bool,
}

#[derive(Default)]
struct State {
    config: Option<Config>,
    mdns: Option<Mdns>,
    queue: VecDeque<Value>,
    mdns_warned: bool,
    refused_rev: Option<u64>,
}

impl State {
    fn apply(&mut self, next: Config, refused: bool, open: &Opener) {
        if refused && self.refused_rev != Some(next.rev) {
            eprintln!("pacer: discovery: advert outside the TXT bounds; not advertising");
            self.refused_rev = Some(next.rev);
        }
        if self.config.as_ref() == Some(&next) {
            return;
        }
        let Some(iface) = next
            .iface
            .clone()
            .filter(|_| next.listen || next.advertise.is_some())
        else {
            self.teardown();
            self.config = Some(next);
            return;
        };
        // A new interface or address gets a new responder: the old one says goodbye on its link.
        if self.mdns.as_ref().is_some_and(|m| m.iface != iface) {
            self.teardown();
            self.config = None;
        }
        if self.mdns.is_none() {
            match open(&iface) {
                Ok(responder) => {
                    self.mdns = Some(Mdns {
                        responder,
                        iface,
                        advertised: false,
                        browsing: false,
                    });
                }
                Err(error) => {
                    if !self.mdns_warned {
                        eprintln!("pacer: discovery: mDNS unavailable: {error}");
                        self.mdns_warned = true;
                    }
                    // Not stored, so the next tick tries again.
                    return;
                }
            }
        }
        let Some(mdns) = self.mdns.as_mut() else {
            return;
        };
        match advert_action(self.config.as_ref(), mdns.advertised, &next) {
            AdvertAction::Keep => {}
            AdvertAction::Register => {
                let result = mdns.responder.set_advert(next.advertise.clone());
                if let Err(error) = &result {
                    eprintln!("pacer: discovery: advertise: {error}");
                }
                mdns.advertised = result.is_ok();
            }
            AdvertAction::Unregister => {
                let _ = mdns.responder.set_advert(None);
                mdns.advertised = false;
            }
        }
        if next.listen != mdns.browsing {
            match mdns.responder.set_browse(next.listen) {
                Ok(()) => mdns.browsing = next.listen,
                Err(error) => eprintln!("pacer: discovery: browse: {error}"),
            }
        }
        self.config = Some(next);
    }

    /// Queues resolved services, keeping the newest `QUEUE_MAX`. `pacer-mdns` already dropped
    /// anything not heard from the interface's link.
    fn drain(&mut self) {
        let Some(mdns) = self.mdns.as_ref().filter(|m| m.browsing) else {
            return;
        };
        while let Ok(resolved) = mdns.responder.browse_events().try_recv() {
            let Some(observation) = observation_from(&resolved.txt) else {
                continue;
            };
            if self.queue.len() >= QUEUE_MAX {
                self.queue.pop_front();
            }
            self.queue.push_back(observation);
        }
    }

    /// Withdraws the advert with goodbye packets and stops the responder thread.
    fn teardown(&mut self) {
        if let Some(mdns) = self.mdns.take() {
            mdns.responder.shutdown();
        }
    }
}

/// The radio as a loop on the one scheduler: every tick pulls the config, applies it and
/// records what was heard. Single flight, so a slow probe never overlaps the next tick.
pub struct Radio {
    ctx: Ctx,
    version: String,
    open: Opener,
    handle: tokio::runtime::Handle,
    state: Mutex<State>,
}

impl Radio {
    pub fn new(
        ctx: Ctx,
        version: &str,
        open: Opener,
        handle: tokio::runtime::Handle,
    ) -> Arc<Radio> {
        Arc::new(Radio {
            ctx,
            version: version.to_owned(),
            open,
            handle,
            state: Mutex::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// One pass: pull the config from the core's policy and run it.
    pub fn pass(&self) {
        let ctx = self.ctx.at_now();
        let name = |create: bool| {
            use pacer_machine_ops::machine_identity as identity;
            if create {
                let machine = identity::machine_get(&ctx, &identity::Env::system()).ok()?;
                machine["name"].as_str().map(str::to_owned)
            } else {
                identity::cached_name(&ctx)
            }
        };
        let raw = self
            .handle
            .block_on(build_radio_config(&ctx, &self.version, name));
        self.pass_with(&ctx, &raw);
    }

    /// Drain, apply `raw` (the config `pacer-discovery-ops` built), drain, record what was heard.
    pub fn pass_with(&self, ctx: &Ctx, raw: &Value) {
        self.state().drain();
        record_radio_contact();
        if let Some(config) = validate_config(raw) {
            let refused = config.iface.is_some()
                && config.advertise.is_none()
                && raw.get("advertise").is_some_and(|a| !a.is_null());
            self.state().apply(config, refused, &self.open);
        }
        let batch: Vec<Value> = {
            let mut state = self.state();
            state.drain();
            state.queue.iter().cloned().collect()
        };
        if batch.is_empty() {
            return;
        }
        match record_observations(ctx, &batch, radio_network().as_ref()) {
            Ok(recorded) => {
                self.state().queue.clear();
                if !recorded.events.is_empty() {
                    for error in pacer_store::publish(ctx, &recorded.events).errors {
                        eprintln!("pacer: discovery: publish: {error}");
                    }
                }
            }
            // The batch stays queued for the next tick.
            Err(error) => eprintln!("pacer: discovery: {}", error.message),
        }
    }

    /// Withdraws the advert with goodbye packets and stops the responder.
    pub async fn stop(self: &Arc<Self>) {
        let radio = self.clone();
        let stop = tokio::task::spawn_blocking(move || radio.state().teardown());
        let _ = tokio::time::timeout(STOP_TIMEOUT, stop).await;
    }
}

impl Loop for Radio {
    fn name(&self) -> LoopName {
        LoopName::new("discovery-radio")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_secs(5)).deadline(Duration::from_secs(30))
    }
    fn tick(&self, _cx: &TickCx) -> Result<TickReport, LoopError> {
        self.pass();
        Ok(TickReport::done())
    }
}
