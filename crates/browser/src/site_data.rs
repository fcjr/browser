//! Shares cookies, localStorage and IndexedDB between the engines in a window.
//!
//! Each engine keeps its own store and stays synchronous for its own pages.
//! One worker orders the changes. Chromium runs for the life of the window, so
//! its copy is the one we trust when Firefox starts or opens a site.
//!
//! An engine applies our writes in order and acknowledges each one. A change it
//! reports before that acknowledgement was made before our write landed, so our
//! write has already replaced it there. Dropping it keeps both copies equal.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const FILE: &str = "site-data.json";
/// Bot checks tie these to the browser that earned them.
const ENGINE_COOKIES: [&str; 2] = ["cf_clearance", "__cf_bm"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Chromium,
    Firefox,
}

impl Side {
    fn other(self) -> Self {
        match self {
            Self::Chromium => Self::Firefox,
            Self::Firefox => Self::Chromium,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub share: bool,
    /// Registrable domains that keep a separate copy in each engine.
    pub separate: BTreeSet<String>,
}

/// The registrable domain of a host, or the host itself for addresses,
/// `localhost` and public suffixes.
pub fn site_of(host: &str) -> &str {
    let host = host.trim_start_matches('.');
    if host.starts_with('[') || host.parse::<std::net::IpAddr>().is_ok() {
        return host;
    }
    psl::domain_str(host).unwrap_or(host)
}

impl Policy {
    fn allows(&self, host: &str) -> bool {
        self.share && !self.separate.contains(site_of(host))
    }

    fn allows_origin(&self, origin: &str) -> bool {
        url::Url::parse(origin)
            .ok()
            .and_then(|url| url.host_str().map(|host| self.allows(host)))
            .unwrap_or(false)
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Partition {
    site: String,
    foreign: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Cookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    secure: bool,
    http_only: bool,
    same_site: i32,
    #[serde(default)]
    scheme: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    partition: Option<Partition>,
}

// A cookie is a credential. Never let one reach a log or a panic message.
impl fmt::Debug for Cookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Cookie({} on {})", self.name, self.domain)
    }
}

type CookieKey = (String, String, String, Option<Partition>);

impl Cookie {
    fn key(&self) -> CookieKey {
        (
            self.domain.clone(),
            self.path.clone(),
            self.name.clone(),
            self.partition.clone(),
        )
    }

    /// Engines round and cap expiry differently, and only Chromium records the
    /// scheme on every cookie. Neither is a change worth repeating.
    fn same(&self, other: &Self) -> bool {
        self.value == other.value
            && self.secure == other.secure
            && self.http_only == other.http_only
            && self.same_site == other.same_site
            && match (self.expires, other.expires) {
                (Some(a), Some(b)) => (a - b).abs() < 2000.,
                (None, None) => true,
                _ => false,
            }
    }

    fn expired(&self) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        self.expires
            .is_some_and(|end| end <= now.as_millis() as f64)
    }
}

fn matches(a: Option<&Cookie>, b: Option<&Cookie>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.same(b),
        (None, None) => true,
        _ => false,
    }
}

type Outbox = Box<dyn Fn(Value) + Send>;

struct Link {
    id: u64,
    send: Outbox,
    /// The engine's cookies are part of the jar.
    attached: bool,
    writes: HashMap<CookieKey, VecDeque<(u64, Option<Cookie>)>>,
}

#[derive(Default)]
struct Site {
    /// Firefox holds the current copy and its page may be running.
    firefox: bool,
    /// Firefox may hold changes that never reached Chromium.
    merge: bool,
    leaving: bool,
    failures: u32,
    writes: [VecDeque<(u64, HashSet<String>)>; 2],
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    /// Cookies that Firefox kept before sharing existed are in the jar.
    imported: bool,
    /// Sites whose Firefox copy was fully returned to Chromium.
    synced: BTreeSet<String>,
}

struct Flush {
    id: u64,
    /// Firefox is about to stop, so its open sites end in sync.
    last: bool,
    received: bool,
    reply: Sender<()>,
}

struct Broker {
    policy: Policy,
    file: Option<PathBuf>,
    saved: Saved,
    jar: Option<HashMap<CookieKey, Cookie>>,
    links: [Option<Link>; 2],
    sites: HashMap<String, Site>,
    /// Open in Firefox when Chromium stopped. Firefox has the newer copy.
    survivors: HashSet<String>,
    held: Option<Vec<Cookie>>,
    sequence: u64,
    flushes: Vec<Flush>,
}

enum Input {
    Connect(Side, u64, Outbox),
    Disconnect(Side, u64),
    Message(Side, u64, Value),
    Configure(Policy),
    Flush { last: bool, reply: Sender<()> },
    Stop,
}

fn records(name: &str, store: &str, key: &str) -> String {
    format!("r{name}\0{store}\0{key}")
}

/// Everything a delta writes. Replacing a database covers all its records.
fn touched(delta: &Value) -> HashSet<String> {
    let mut keys = HashSet::new();
    let entries = |v: &Value| v.as_object().cloned().unwrap_or_default();
    for (key, _) in entries(&delta["local"]) {
        keys.insert(format!("l{key}"));
    }
    for (name, db) in entries(&delta["databases"]) {
        if db.is_null() || db.get("schema").is_some() {
            keys.insert(format!("d{name}"));
            continue;
        }
        for (store, rows) in entries(&db["records"]) {
            for (key, _) in entries(&rows) {
                keys.insert(records(&name, &store, &key));
            }
        }
    }
    keys
}

/// Remove changes that a pending write has replaced. Returns false if nothing
/// is left to pass on.
fn discard(delta: &mut Value, pending: &VecDeque<(u64, HashSet<String>)>) -> bool {
    let lost = |key: &str| pending.iter().any(|(_, keys)| keys.contains(key));
    if let Some(local) = delta["local"].as_object_mut() {
        local.retain(|key, _| !lost(&format!("l{key}")));
    }
    if let Some(databases) = delta["databases"].as_object_mut() {
        databases.retain(|name, db| {
            if lost(&format!("d{name}")) {
                return false;
            }
            if db.is_null() || db.get("schema").is_some() {
                return true;
            }
            let Some(stores) = db["records"].as_object_mut() else {
                return false;
            };
            stores.retain(|store, rows| {
                rows.as_object_mut().is_some_and(|rows| {
                    rows.retain(|key, _| !lost(&records(name, store, key)));
                    !rows.is_empty()
                })
            });
            !stores.is_empty()
        });
    }
    ["local", "databases"]
        .iter()
        .any(|part| delta[part].as_object().is_some_and(|v| !v.is_empty()))
}

impl Broker {
    fn new(root: Option<&Path>, policy: Policy) -> Self {
        let file = root.map(|root| root.join(FILE));
        let saved = file
            .as_ref()
            .and_then(|file| fs::read(file).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            policy,
            file,
            saved,
            jar: None,
            links: [None, None],
            sites: HashMap::new(),
            survivors: HashSet::new(),
            held: None,
            sequence: 0,
            flushes: Vec::new(),
        }
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let write = || -> io::Result<()> {
            let mut out = tempfile::NamedTempFile::new_in(file.parent().unwrap())?;
            serde_json::to_writer(&mut out, &self.saved)?;
            out.persist(file)?;
            Ok(())
        };
        if let Err(e) = write() {
            eprintln!("Cannot record shared site data ({e})");
        }
    }

    fn link(&self, side: Side) -> Option<&Link> {
        self.links[side as usize].as_ref()
    }

    fn send(&self, side: Side, message: Value) {
        if let Some(link) = self.link(side) {
            (link.send)(message);
        }
    }

    fn handle(&mut self, input: Input) {
        match input {
            Input::Connect(side, id, send) => {
                self.links[side as usize] = Some(Link {
                    id,
                    send,
                    attached: false,
                    writes: HashMap::new(),
                });
                if self.policy.share {
                    self.send(side, json!({"observe": true}));
                } else if side == Side::Firefox {
                    self.send(side, json!({"ready": true}));
                }
            }
            Input::Disconnect(side, id) => {
                if self.link(side).is_some_and(|link| link.id == id) {
                    self.disconnect(side);
                }
            }
            Input::Message(side, id, message) => {
                if self.link(side).is_some_and(|link| link.id == id) {
                    self.message(side, message);
                }
            }
            Input::Configure(policy) => self.configure(policy),
            Input::Flush { last, reply } => {
                if self.policy.share && self.link(Side::Firefox).is_some_and(|l| l.attached) {
                    self.sequence += 1;
                    self.flushes.push(Flush {
                        id: self.sequence,
                        last,
                        received: false,
                        reply,
                    });
                    self.send(Side::Firefox, json!({"flush": self.sequence}));
                }
            }
            Input::Stop => {}
        }
        self.settle();
    }

    /// Answer a flush once Chromium has stored everything Firefox sent before it.
    fn settle(&mut self) {
        if self.flushes.is_empty() {
            return;
        }
        let chromium = Side::Chromium as usize;
        let busy = self.links[chromium]
            .as_ref()
            .is_some_and(|link| !link.writes.is_empty())
            || self.sites.values().any(|s| !s.writes[chromium].is_empty());
        if busy {
            return;
        }
        let done: Vec<_> = self
            .flushes
            .extract_if(.., |flush| flush.received)
            .collect();
        if done.iter().any(|flush| flush.last) {
            let open = self.sites.iter().filter(|(_, site)| site.firefox);
            self.saved
                .synced
                .extend(open.map(|(origin, _)| origin.clone()));
            self.save();
        }
        for flush in done {
            let _ = flush.reply.send(());
        }
    }

    fn disconnect(&mut self, side: Side) {
        self.links[side as usize] = None;
        match side {
            Side::Firefox => {
                self.held = None;
                self.flushes.clear();
                self.survivors.clear();
                for (origin, _) in std::mem::take(&mut self.sites) {
                    self.send(Side::Chromium, json!({"site": origin, "close": true}));
                }
            }
            Side::Chromium => {
                self.survivors.extend(
                    std::mem::take(&mut self.sites)
                        .into_iter()
                        .filter(|(_, site)| site.firefox)
                        .map(|(origin, _)| origin),
                );
            }
        }
    }

    fn configure(&mut self, policy: Policy) {
        if self.policy == policy {
            return;
        }
        self.policy = policy;
        // Both copies may have moved on while separate. Merge them again.
        self.jar = None;
        self.held = None;
        self.survivors.clear();
        self.saved = Saved::default();
        self.save();
        for (origin, _) in std::mem::take(&mut self.sites) {
            self.send(Side::Chromium, json!({"site": origin, "close": true}));
        }
        for side in [Side::Chromium, Side::Firefox] {
            if let Some(link) = &mut self.links[side as usize] {
                link.attached = false;
                link.writes.clear();
            }
            if self.policy.share {
                self.send(side, json!({"observe": true}));
            }
        }
    }

    fn message(&mut self, side: Side, mut message: Value) {
        if !self.policy.share {
            if let Some(origin) = message["enter"].as_str() {
                self.send(side, json!({"site": origin, "skip": true}));
            }
            return;
        }
        if let Some(cookies) = message.get_mut("cookies") {
            let cookies = cookies
                .as_array_mut()
                .map(std::mem::take)
                .unwrap_or_default();
            let cookies = cookies
                .into_iter()
                .filter_map(|c| serde_json::from_value(c).ok())
                .filter(|c| self.shares(c) && !c.expired())
                .collect();
            self.attach(side, cookies);
        } else if message.get("site").is_some() {
            self.storage(side, message);
        } else if let Some(origin) = message["enter"].as_str() {
            self.enter(origin.to_owned());
        } else if let Some(origin) = message["leave"].as_str() {
            self.leave(origin);
        } else if let Some(id) = message["flushed"].as_u64() {
            for flush in &mut self.flushes {
                flush.received |= flush.id <= id;
            }
        } else if let Some(sequence) = message["ack"].as_f64() {
            self.acknowledge(side, sequence as u64);
        } else {
            for (field, set) in [("set", true), ("delete", false)] {
                if let Some(cookie) = message.get_mut(field)
                    && let Ok(cookie) = serde_json::from_value(cookie.take())
                {
                    self.cookie(side, cookie, set);
                }
            }
        }
    }

    // Cookies --------------------------------------------------------------

    fn shares(&self, cookie: &Cookie) -> bool {
        self.policy.allows(&cookie.domain)
            && !ENGINE_COOKIES.contains(&cookie.name.as_str())
            && cookie
                .partition
                .as_ref()
                .is_none_or(|p| self.policy.allows_origin(&p.site))
    }

    fn write(&mut self, side: Side, key: CookieKey, last: &Cookie, next: Option<Cookie>) {
        self.sequence += 1;
        let sequence = self.sequence;
        let Some(link) = self.links[side as usize].as_mut() else {
            return;
        };
        let message = match &next {
            Some(cookie) => json!({"cookie": {"sequence": sequence, "set": cookie}}),
            None => json!({"cookie": {"sequence": sequence, "delete": last}}),
        };
        link.writes
            .entry(key)
            .or_default()
            .push_back((sequence, next));
        (link.send)(message);
    }

    fn attach(&mut self, side: Side, cookies: Vec<Cookie>) {
        let mut theirs: HashMap<_, _> = cookies.into_iter().map(|c| (c.key(), c)).collect();
        let Some(jar) = &mut self.jar else {
            // Only Chromium's copy starts a jar. Firefox waits for it.
            if side == Side::Firefox {
                self.held = Some(theirs.into_values().collect());
                return;
            }
            self.jar = Some(theirs);
            self.links[side as usize].as_mut().unwrap().attached = true;
            if let Some(held) = self.held.take() {
                self.attach(Side::Firefox, held);
            }
            self.send(Side::Firefox, json!({"reset": true}));
            return;
        };
        if side == Side::Firefox && !self.saved.imported {
            let new: Vec<_> = theirs
                .iter()
                .filter(|(key, _)| !jar.contains_key(*key))
                .map(|(key, cookie)| (key.clone(), cookie.clone()))
                .collect();
            jar.extend(new.iter().cloned());
            for (key, cookie) in new {
                self.write(Side::Chromium, key, &cookie.clone(), Some(cookie));
            }
            self.saved.imported = true;
            self.save();
        }
        let jar = self.jar.as_mut().unwrap();
        jar.retain(|_, cookie| !cookie.expired());
        let mut writes = Vec::new();
        for (key, cookie) in jar.iter() {
            if !theirs.remove(key).is_some_and(|c| c.same(cookie)) {
                writes.push((key.clone(), cookie.clone(), Some(cookie.clone())));
            }
        }
        writes.extend(theirs.into_iter().map(|(key, cookie)| (key, cookie, None)));
        // A second snapshot from a live engine replaces what was in flight.
        let link = self.links[side as usize].as_mut().unwrap();
        link.writes.clear();
        link.attached = true;
        for (key, last, next) in writes {
            self.write(side, key, &last, next);
        }
        if side == Side::Firefox {
            self.send(side, json!({"ready": true}));
        } else {
            // Chromium is back. Reconnect every site still open in Firefox.
            self.send(Side::Firefox, json!({"reset": true}));
        }
    }

    fn acknowledge(&mut self, side: Side, sequence: u64) {
        if let Some(link) = self.links[side as usize].as_mut() {
            link.writes.retain(|_, queue| {
                queue.retain(|(n, _)| *n != sequence);
                !queue.is_empty()
            });
        }
    }

    fn cookie(&mut self, side: Side, cookie: Cookie, set: bool) {
        if !self.shares(&cookie) {
            return;
        }
        let key = cookie.key();
        let last = cookie.clone();
        let next = set.then_some(cookie);
        let Some(link) = self.links[side as usize].as_mut() else {
            return;
        };
        if !link.attached {
            return;
        }
        if let Some(queue) = link.writes.get_mut(&key) {
            // Chromium's change stream and its replies are separate, so an
            // echo can arrive before the acknowledgement for the same write.
            if let Some(i) = queue
                .iter()
                .position(|(_, write)| matches(write.as_ref(), next.as_ref()))
            {
                queue.drain(..=i);
                if queue.is_empty() {
                    link.writes.remove(&key);
                }
            }
            return;
        }
        let Some(jar) = &mut self.jar else { return };
        if matches(jar.get(&key), next.as_ref()) {
            return;
        }
        match &next {
            Some(cookie) => jar.insert(key.clone(), cookie.clone()),
            None => jar.remove(&key),
        };
        if self.link(side.other()).is_some_and(|link| link.attached) {
            self.write(side.other(), key, &last, next);
        }
    }

    // Storage --------------------------------------------------------------

    fn enter(&mut self, origin: String) {
        let ready = self.link(Side::Chromium).is_some_and(|link| link.attached);
        if !ready || !self.policy.allows_origin(&origin) {
            self.send(Side::Firefox, json!({"site": origin, "skip": true}));
            return;
        }
        let merge = !self.saved.synced.remove(&origin);
        if !merge {
            self.save();
        }
        self.sites.insert(
            origin.clone(),
            Site {
                firefox: self.survivors.remove(&origin),
                merge,
                ..Default::default()
            },
        );
        self.send(Side::Chromium, json!({"site": origin, "open": true}));
    }

    fn leave(&mut self, origin: &str) {
        self.survivors.remove(origin);
        let Some(site) = self.sites.get_mut(origin) else {
            return;
        };
        site.leaving = true;
        self.close_if_done(origin);
    }

    fn close_if_done(&mut self, origin: &str) {
        let Some(site) = self.sites.get(origin) else {
            return;
        };
        if !site.leaving || !site.writes[Side::Chromium as usize].is_empty() {
            return;
        }
        if site.firefox {
            self.saved.synced.insert(origin.to_owned());
            self.save();
        }
        self.sites.remove(origin);
        self.send(Side::Chromium, json!({"site": origin, "close": true}));
    }

    fn forward(&mut self, from: Side, origin: &str, mut delta: Value) {
        let to = from.other();
        self.sequence += 1;
        let sequence = self.sequence;
        let Some(site) = self.sites.get_mut(origin) else {
            return;
        };
        if !discard(&mut delta, &site.writes[from as usize]) {
            return;
        }
        site.writes[to as usize].push_back((sequence, touched(&delta)));
        self.send(
            to,
            json!({"site": origin, "sequence": sequence, "apply": delta}),
        );
    }

    fn storage(&mut self, side: Side, mut message: Value) {
        let Some(origin) = message["site"].as_str().map(str::to_owned) else {
            return;
        };
        let Some(site) = self.sites.get_mut(&origin) else {
            return;
        };
        if let Some(sequence) = message["ack"].as_u64() {
            site.writes[side as usize].retain(|(n, _)| *n > sequence);
            self.close_if_done(&origin);
        } else if let Some(delta) = message.get_mut("delta") {
            let delta = delta.take();
            self.forward(side, &origin, delta);
        } else if let Some(state) = message.get_mut("opened") {
            let state = state.take();
            if site.firefox {
                self.send(Side::Firefox, json!({"site": origin, "snapshot": true}));
            } else {
                let merge = site.merge;
                self.send(
                    Side::Firefox,
                    json!({"site": origin, "seed": state, "merge": merge}),
                );
            }
        } else if let Some(state) = message.get_mut("snapshot") {
            let state = state.take();
            self.send(
                Side::Chromium,
                json!({"site": origin, "seed": state, "merge": false}),
            );
        } else if let Some(delta) = message.get_mut("seeded") {
            let delta = delta.take();
            if side == Side::Firefox {
                site.firefox = true;
                if !delta.is_null() {
                    self.forward(side, &origin, delta);
                }
            }
        } else if message.get("failed").is_some() {
            site.failures += 1;
            site.writes[Side::Chromium as usize].clear();
            if site.failures < 3 && !site.leaving {
                self.send(Side::Chromium, json!({"site": origin, "open": true}));
            } else {
                self.sites.remove(&origin);
                self.send(Side::Firefox, json!({"site": origin, "skip": true}));
            }
        }
    }
}

/// A connection to one engine process. Dropping it ends that engine's part.
pub struct Port {
    side: Side,
    id: u64,
    input: Sender<Input>,
}

impl Port {
    pub fn receive(&self, bytes: &[u8]) {
        match serde_json::from_slice(bytes) {
            Ok(message) => self.receive_value(message),
            // Leave the contents out. They may include credentials.
            Err(_) => eprintln!("Ignored unreadable site data from {:?}", self.side),
        }
    }

    pub fn receive_value(&self, message: Value) {
        let _ = self.input.send(Input::Message(self.side, self.id, message));
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        let _ = self.input.send(Input::Disconnect(self.side, self.id));
    }
}

pub struct SiteData {
    input: Sender<Input>,
    worker: Option<JoinHandle<()>>,
}

impl SiteData {
    /// `root` is absent for temporary and private profiles.
    pub fn start(root: Option<&Path>, policy: Policy) -> Self {
        let mut broker = Broker::new(root, policy);
        let (input, messages): (_, Receiver<Input>) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("site data".into())
            .spawn(move || {
                while let Ok(message) = messages.recv() {
                    if matches!(message, Input::Stop) {
                        break;
                    }
                    broker.handle(message);
                }
            })
            .expect("start the site data worker");
        Self {
            input,
            worker: Some(worker),
        }
    }

    pub fn connect(&self, side: Side, send: impl Fn(Value) + Send + 'static) -> Port {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let _ = self.input.send(Input::Connect(side, id, Box::new(send)));
        Port {
            side,
            id,
            input: self.input.clone(),
        }
    }

    pub fn configure(&self, policy: Policy) {
        let _ = self.input.send(Input::Configure(policy));
    }

    /// Wait until Chromium has stored every change made in Firefox so far.
    pub fn flush(&self, limit: Duration) {
        self.wait(false, limit);
    }

    /// The same, just before Firefox stops.
    pub fn finish(&self, limit: Duration) {
        self.wait(true, limit);
    }

    fn wait(&self, last: bool, limit: Duration) {
        // Tests check what a completed flush stores, however slow the machine.
        let limit = if cfg!(test) {
            Duration::from_secs(60)
        } else {
            limit
        };
        let (reply, done) = mpsc::channel();
        if self.input.send(Input::Flush { last, reply }).is_ok() {
            let _ = done.recv_timeout(limit);
        }
    }
}

impl Drop for SiteData {
    fn drop(&mut self) {
        let _ = self.input.send(Input::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests;
