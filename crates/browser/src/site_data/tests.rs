use super::*;

struct Engines {
    broker: Broker,
    out: [Receiver<Value>; 2],
}

const CHROMIUM: Side = Side::Chromium;
const FIREFOX: Side = Side::Firefox;
const SITE: &str = "https://app.example.com";

fn policy() -> Policy {
    Policy {
        share: true,
        separate: BTreeSet::new(),
    }
}

fn cookie(name: &str, value: &str) -> Value {
    json!({"name": name, "value": value, "domain": ".example.com", "path": "/",
        "secure": true, "http_only": true, "same_site": -1})
}

impl Engines {
    fn new(root: Option<&Path>) -> Self {
        let mut broker = Broker::new(root, policy());
        let out = [CHROMIUM, FIREFOX].map(|side| {
            let (send, out) = mpsc::channel();
            broker.handle(Input::Connect(
                side,
                side as u64,
                Box::new(move |m| drop(send.send(m))),
            ));
            out
        });
        let engines = Self { broker, out };
        engines.take(CHROMIUM);
        engines.take(FIREFOX);
        engines
    }

    fn started(root: Option<&Path>) -> Self {
        let mut engines = Self::new(root);
        engines.say(CHROMIUM, json!({"cookies": []}));
        engines.say(FIREFOX, json!({"cookies": []}));
        engines.take(FIREFOX);
        engines
    }

    fn say(&mut self, side: Side, message: Value) {
        self.broker
            .handle(Input::Message(side, side as u64, message));
    }

    fn take(&self, side: Side) -> Vec<Value> {
        self.out[side as usize].try_iter().collect()
    }

    fn one(&self, side: Side) -> Value {
        let mut all = self.take(side);
        assert_eq!(all.len(), 1, "{all:?}");
        all.pop().unwrap()
    }

    fn open(&mut self, state: Value) -> Value {
        self.say(FIREFOX, json!({"enter": SITE}));
        assert_eq!(self.one(CHROMIUM), json!({"site": SITE, "open": true}));
        self.say(CHROMIUM, json!({"site": SITE, "opened": state}));
        let seed = self.one(FIREFOX);
        self.say(FIREFOX, json!({"site": SITE, "seeded": null}));
        seed
    }

    fn delta(&mut self, side: Side, delta: Value) {
        self.say(side, json!({"site": SITE, "delta": delta}));
    }
}

fn local(key: &str, value: Value) -> Value {
    json!({"local": {key: value}, "databases": {}})
}

#[test]
fn firefox_starts_with_chromium_cookies_and_imports_its_own_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut e = Engines::new(Some(dir.path()));
    // Firefox can answer first. It has to wait for the trusted copy.
    e.say(
        FIREFOX,
        json!({"cookies": [cookie("both", "old"), cookie("mine", "1")]}),
    );
    assert!(e.take(FIREFOX).is_empty() && e.take(CHROMIUM).is_empty());
    e.say(
        CHROMIUM,
        json!({"cookies": [cookie("both", "new"), cookie("theirs", "2")]}),
    );
    assert_eq!(e.one(CHROMIUM)["cookie"]["set"]["name"], "mine");
    let sent = e.take(FIREFOX);
    let mut set: Vec<_> = sent
        .iter()
        .filter_map(|m| m["cookie"]["set"]["value"].as_str())
        .collect();
    set.sort();
    assert_eq!(set, ["2", "new"]);
    assert!(sent.contains(&json!({"ready": true})));

    // Next time, a cookie only Firefox has was deleted in Chromium.
    let mut e = Engines::new(Some(dir.path()));
    e.say(CHROMIUM, json!({"cookies": []}));
    e.say(FIREFOX, json!({"cookies": [cookie("mine", "1")]}));
    assert!(e.take(CHROMIUM).is_empty());
    let sent = e.take(FIREFOX);
    assert!(sent.iter().any(|m| m["cookie"]["delete"]["name"] == "mine"));
}

#[test]
fn cookie_changes_cross_once_and_echoes_stop() {
    let mut e = Engines::started(None);
    e.say(FIREFOX, json!({"set": cookie("sid", "1")}));
    let write = e.one(CHROMIUM)["cookie"].clone();
    // The echo and the acknowledgement travel separately in Chromium.
    e.say(CHROMIUM, json!({"set": write["set"]}));
    e.say(CHROMIUM, json!({"ack": write["sequence"], "ok": true}));
    e.say(CHROMIUM, json!({"set": write["set"]}));
    assert!(e.take(FIREFOX).is_empty() && e.take(CHROMIUM).is_empty());
    e.say(CHROMIUM, json!({"delete": write["set"]}));
    assert_eq!(e.one(FIREFOX)["cookie"]["delete"]["name"], "sid");
    // Partitions with the same name are different cookies.
    let mut partitioned = cookie("sid", "2");
    partitioned["partition"] = json!({"site": "https://top.test", "foreign": true});
    e.say(CHROMIUM, json!({"set": partitioned}));
    assert_eq!(
        e.one(FIREFOX)["cookie"]["set"]["partition"]["site"],
        "https://top.test"
    );
}

#[test]
fn simultaneous_cookie_writes_converge() {
    let mut e = Engines::started(None);
    e.say(FIREFOX, json!({"set": cookie("sid", "firefox")}));
    let write = e.one(CHROMIUM)["cookie"].clone();
    // Chromium changed it just before our write arrived and replaced it.
    e.say(CHROMIUM, json!({"set": cookie("sid", "chromium")}));
    assert!(e.take(FIREFOX).is_empty());
    e.say(CHROMIUM, json!({"set": write["set"]}));
    e.say(CHROMIUM, json!({"set": cookie("sid", "later")}));
    assert_eq!(e.one(FIREFOX)["cookie"]["set"]["value"], "later");
}

#[test]
fn separate_sites_and_browser_bound_cookies_stay_put() {
    let mut e = Engines::started(None);
    e.broker.policy.separate.insert("example.com".into());
    e.say(FIREFOX, json!({"set": cookie("sid", "1")}));
    e.say(FIREFOX, json!({"enter": SITE}));
    assert_eq!(e.one(FIREFOX), json!({"site": SITE, "skip": true}));
    e.broker.policy.separate.clear();
    e.say(FIREFOX, json!({"set": cookie("cf_clearance", "1")}));
    assert!(e.take(CHROMIUM).is_empty());
    assert_eq!(site_of(".accounts.google.co.uk"), "google.co.uk");
    assert_eq!(site_of("someone.github.io"), "someone.github.io");
    assert_eq!(site_of("127.0.0.1"), "127.0.0.1");
    assert_eq!(site_of("localhost"), "localhost");
    let secret: Cookie = serde_json::from_value(cookie("sid", "secret")).unwrap();
    assert!(!format!("{secret:?}").contains("secret"));
}

#[test]
fn a_site_merges_first_and_then_follows_chromium() {
    let dir = tempfile::tempdir().unwrap();
    let mut e = Engines::started(Some(dir.path()));
    let state = local("\"a\"", json!("\"1\""));
    assert_eq!(e.open(state.clone())["merge"], true);
    e.delta(FIREFOX, local("\"a\"", json!("\"2\"")));
    let write = e.one(CHROMIUM);
    // Leaving waits until Chromium has stored the last change.
    e.say(FIREFOX, json!({"leave": SITE}));
    assert!(e.take(CHROMIUM).is_empty());
    e.say(CHROMIUM, json!({"site": SITE, "ack": write["sequence"]}));
    assert_eq!(e.one(CHROMIUM), json!({"site": SITE, "close": true}));
    let mut e = Engines::started(Some(dir.path()));
    assert_eq!(e.open(state.clone())["merge"], false);
    // A Firefox crash can strand changes, so the next visit merges again.
    e.broker.handle(Input::Disconnect(FIREFOX, FIREFOX as u64));
    let mut e = Engines::started(Some(dir.path()));
    assert_eq!(e.open(state)["merge"], true);
}

#[test]
fn storage_conflicts_converge_by_key_and_by_record() {
    let mut e = Engines::started(None);
    e.open(json!({"local": {}, "databases": {}}));
    e.delta(
        FIREFOX,
        json!({"local": {"\"k\"": "\"f\""}, "databases": {"\"d\"": {
            "version": 1, "records": {"\"s\"": {"1": "\"f\""}}}}}),
    );
    let write = e.one(CHROMIUM);
    // Only the entries our pending write replaces are dropped.
    e.delta(
        CHROMIUM,
        json!({"local": {"\"k\"": "\"c\"", "\"other\"": "\"c\""}, "databases": {"\"d\"": {
            "version": 1, "records": {"\"s\"": {"1": "\"c\"", "2": "\"c\""}}}}}),
    );
    assert_eq!(
        e.one(FIREFOX)["apply"],
        json!({"local": {"\"other\"": "\"c\""}, "databases": {"\"d\"": {
            "version": 1, "records": {"\"s\"": {"2": "\"c\""}}}}})
    );
    e.say(CHROMIUM, json!({"site": SITE, "ack": write["sequence"]}));
    e.delta(CHROMIUM, local("\"k\"", json!(null)));
    assert_eq!(e.one(FIREFOX)["apply"]["local"], json!({"\"k\"": null}));
}

#[test]
fn chromium_recovers_from_the_live_firefox_copy() {
    let mut e = Engines::started(None);
    e.open(json!({"local": {}, "databases": {}}));
    e.say(FIREFOX, json!({"set": cookie("sid", "1")}));
    e.take(CHROMIUM);
    e.broker.handle(Input::Disconnect(CHROMIUM, 0));
    let (send, out) = mpsc::channel();
    e.broker.handle(Input::Connect(
        CHROMIUM,
        9,
        Box::new(move |m| drop(send.send(m))),
    ));
    let say = |e: &mut Engines, m| e.broker.handle(Input::Message(CHROMIUM, 9, m));
    say(&mut e, json!({"cookies": []}));
    let sent: Vec<_> = out.try_iter().collect();
    assert!(sent.iter().any(|m| m["cookie"]["set"]["name"] == "sid"));
    assert_eq!(e.one(FIREFOX), json!({"reset": true}));
    e.say(FIREFOX, json!({"enter": SITE}));
    say(
        &mut e,
        json!({"site": SITE, "opened": local("a", json!("old"))}),
    );
    assert_eq!(e.one(FIREFOX), json!({"site": SITE, "snapshot": true}));
    e.say(
        FIREFOX,
        json!({"site": SITE, "snapshot": local("a", json!("new"))}),
    );
    let seed = out.try_iter().last().unwrap();
    assert_eq!(seed["seed"]["local"]["a"], "new");
    assert_eq!(seed["merge"], false);
}

#[test]
fn a_flush_waits_for_chromium() {
    let dir = tempfile::tempdir().unwrap();
    let mut e = Engines::started(Some(dir.path()));
    e.open(local("a", json!("1")));
    let (reply, done) = mpsc::channel();
    e.broker.handle(Input::Flush { last: true, reply });
    let id = e.one(FIREFOX)["flush"].clone();
    e.say(FIREFOX, json!({"set": cookie("sid", "1")}));
    e.say(FIREFOX, json!({"flushed": id}));
    assert!(done.try_recv().is_err());
    let sequence = e.one(CHROMIUM)["cookie"]["sequence"].clone();
    e.say(CHROMIUM, json!({"ack": sequence, "ok": true}));
    done.try_recv().unwrap();
    // Firefox stops next. Its open sites have nothing left to merge.
    let mut e = Engines::started(Some(dir.path()));
    assert_eq!(e.open(local("a", json!("1")))["merge"], false);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod live {
    use super::*;
    use crate::{
        Engine, State,
        profile::{Options, Profile},
    };
    use browser_protocol::Command;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
        time::Instant,
    };

    // Only a hang should reach this. Starting Firefox alone can take many
    // seconds on a busy machine.
    const LIMIT: Duration = Duration::from_secs(60);

    // The query is a script. The title reports what the page can see, and
    // what its first script saw before anything could arrive late.
    const PAGE: &str = r#"<!doctype html><title>loading</title><script>
        const first = {sent: SENT, local: localStorage.getItem("user")};
        const wait = r => new Promise((a, b) => { r.onsuccess = () => a(r.result); r.onerror = () => b(r.error) });
        const events = [];
        let chip = null;
        addEventListener("message", e => chip = e.data);
        addEventListener("storage", e => events.push(e.key));
        async function notes() {
            if (!(await indexedDB.databases()).some(d => d.name === "app")) return null;
            const db = await wait(indexedDB.open("app"));
            try {
                const store = db.transaction("notes").objectStore("notes");
                const [keys, values] = await Promise.all([wait(store.getAllKeys()), wait(store.getAll())]);
                return Promise.all(values.map(async (v, i) => [keys[i], v.text, v.when.getTime(),
                    v.tags.get("a").length, v.self === v, await v.file.text(), store.indexNames.length]));
            } finally { db.close(); }
        }
        const note = (text) => { const v = {text, when: new Date(5), tags: new Map([["a", new Uint8Array(3)]]),
            file: new File(["file " + text], "n.txt")}; v.self = v; return v; };
        async function edit(run) {
            const open = indexedDB.open("app", 2);
            open.onupgradeneeded = () => open.result.createObjectStore("notes").createIndex("text", "text");
            const db = await wait(open);
            const t = db.transaction("notes", "readwrite");
            run(t.objectStore("notes"));
            await new Promise(r => t.oncomplete = r);
            db.close();
        }
        (async () => {
            await eval(decodeURIComponent(location.search.slice(1)) || "0");
            for (;;) {
                let saved; try { saved = await notes(); } catch (e) { saved = String(e); }
                document.title = JSON.stringify({first, cookie: document.cookie,
                    local: {...localStorage}, notes: saved, chip, events: events.length > 0});
                await new Promise(r => setTimeout(r, 60));
            }
        })().catch(e => document.title = "failed " + e);
        </script>"#;

    // A frame from another site, with a cookie kept only for the page around it.
    const FRAME: &str = "<!doctype html><script>parent.postMessage(SENT, '*')</script>";
    // Reports any visit to the page that our own storage reader loads.
    const WORKER: &str = r#"onfetch = e => {
        if (new URL(e.request.url).pathname === "/") e.waitUntil(fetch("/seen"));
    }"#;

    type Requests = Arc<Mutex<Vec<String>>>;

    fn serve() -> (String, Requests) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let origin = format!("http://127.0.0.1:{port}");
        let requests = Requests::default();
        let log = requests.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let log = log.clone();
                thread::spawn(move || {
                    let mut input = BufReader::new(stream.try_clone().unwrap());
                    let (mut path, mut cookie, mut line) =
                        (String::new(), String::new(), String::new());
                    while input.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                        if path.is_empty() {
                            path = line.split(' ').nth(1).unwrap_or("/").to_owned();
                        }
                        if line.to_ascii_lowercase().starts_with("cookie:") {
                            cookie = line[7..].trim().to_owned();
                        }
                        line.clear();
                    }
                    log.lock().unwrap().push(path.clone());
                    if path.starts_with("/slow") {
                        thread::sleep(Duration::from_secs(17));
                    }
                    let path = path.split('?').next().unwrap();
                    let chip = format!(
                        "Set-Cookie: chip={}; Secure; HttpOnly; SameSite=None; Partitioned; Path=/\r\n",
                        path.trim_start_matches("/frame")
                    );
                    let (kind, set, body) = match path {
                        "/login" => (
                            "text/html",
                            "Set-Cookie: sid=server; HttpOnly; Path=/; Max-Age=3600\r\n",
                            PAGE.into(),
                        ),
                        "/logout" => (
                            "text/html",
                            "Set-Cookie: sid=; Path=/; Max-Age=0\r\n",
                            PAGE.into(),
                        ),
                        "/worker.js" => ("text/javascript", "", WORKER.into()),
                        _ if path.starts_with("/frame") => ("text/html", &*chip, FRAME.into()),
                        _ if path.starts_with("/embed") => (
                            "text/html",
                            "",
                            format!(
                                "{PAGE}<iframe src='http://localhost:{port}/frame{}'></iframe>",
                                &path[6..]
                            ),
                        ),
                        _ => ("text/html", "", PAGE.to_owned()),
                    };
                    let body = body.replace("SENT", &json!(cookie).to_string());
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nCache-Control: no-store\r\n{set}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        (origin, requests)
    }

    struct Test {
        s: State,
        site: String,
        requests: Requests,
        root: tempfile::TempDir,
    }

    impl Test {
        fn state(root: &Path) -> State {
            let options = Options::parse(["--no-ublock".into()]).unwrap();
            let mut s = State::new();
            s.start(
                Profile::named(root, &options).unwrap(),
                &options,
                Arc::new(|| {}),
            )
            .unwrap();
            s.viewport = (640, 400, 1.);
            s
        }

        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let (site, requests) = serve();
            let mut s = Self::state(root.path());
            // A restored tab would run the script in its address again.
            s.toggle_restore_tabs();
            Self {
                s,
                site,
                requests,
                root,
            }
        }

        fn url(&self, path: &str, script: &str) -> String {
            let mut url = url::Url::parse(&format!("{}/{path}", self.site)).unwrap();
            let encoded: String = script.bytes().map(|b| format!("%{b:02X}")).collect();
            url.set_query((!script.is_empty()).then_some(&encoded));
            url.into()
        }

        fn go(&mut self, path: &str, script: &str) {
            let url = self.url(path, script);
            self.s.current(Command::Navigate(url));
        }

        fn wait(&mut self, what: &str, done: impl Fn(&Value) -> bool) -> Value {
            let start = Instant::now();
            loop {
                crate::drain(&mut self.s);
                let title = self.s.tab().title.clone();
                if let Ok(page) = serde_json::from_str::<Value>(&title)
                    && page.is_object()
                    && done(&page)
                {
                    eprintln!("{what}: {:?}", start.elapsed());
                    return page;
                }
                assert!(
                    start.elapsed() < LIMIT && !self.s.tab().crashed,
                    "{what}: {title} error {:?} crashed {}",
                    self.s.error,
                    self.s.tab().crashed
                );
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    fn sent(page: &Value, text: &str) -> bool {
        page["first"]["sent"].as_str().unwrap().contains(text)
    }

    #[test]
    #[ignore = "runs isolated Chromium and Firefox hosts against a loopback site"]
    fn live_site_data_crosses_engines() {
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let mut t = Test::new();
        t.go(
            "login",
            r#"localStorage.user = "ada"; localStorage.old = "1"; document.cookie = "theme=dark; path=/; max-age=3600";
               edit(s => { s.put(note("one"), 1); s.put(note("two"), "k"); })"#,
        );
        let expected = json!([
            [1, "one", 5, 3, true, "file one", 1],
            ["k", "two", 5, 3, true, "file two", 1]
        ]);
        t.wait("Chromium wrote", |p| p["notes"] == expected);

        // A login made in Chromium is complete before Firefox runs a script.
        let url = t.url("page", "");
        t.s.open_in_engine(url.clone(), Engine::Firefox);
        t.s.reveal();
        let page = t.wait("Firefox opened", |p| p["notes"] == expected);
        assert!(
            sent(&page, "sid=server") && sent(&page, "theme=dark"),
            "{page}"
        );
        assert_eq!(page["first"]["local"], "ada");

        // Changes made in Firefox reach the page still open in Chromium.
        t.go(
            "page",
            r#"localStorage.user = "grace"; localStorage.removeItem("old"); document.cookie = "lang=en; path=/";
               edit(s => { s.put(note("edited"), 1); s.delete("k"); s.put(note("three"), 3); })"#,
        );
        t.wait("Firefox wrote", |p| p["local"]["user"] == "grace");
        t.s.select(0);
        let page = t.wait("Chromium followed", |p| {
            p["local"] == json!({"user": "grace"})
                && p["cookie"].as_str().unwrap().contains("lang=en")
                && p["notes"][0][1] == "edited"
                && p["notes"][1][0] == 3
        });
        assert_eq!(page["events"], true);

        // And back again, while Firefox's tab is in the background.
        t.go(
            "logout",
            r#"localStorage.user = "none"; edit(s => s.clear())"#,
        );
        t.wait("Chromium signed out", |p| p["notes"] == json!([]));
        t.s.select(1);
        t.wait("Firefox followed", |p| {
            p["local"]["user"] == "none" && p["notes"] == json!([])
        });
        t.s.current(Command::Reload);
        let page = t.wait("Firefox reloaded", |p| !sent(p, "sid="));
        assert!(sent(&page, "theme=dark"));

        // Firefox's last write must survive an immediate switch and a quit.
        t.go("page", r#"localStorage.user = "switch""#);
        t.wait("Firefox wrote again", |p| p["local"]["user"] == "switch");
        t.s.open_in_engine(url.clone(), Engine::Chromium);
        t.s.reveal();
        let page = t.wait("Chromium copy", |_| true);
        assert_eq!(page["first"]["local"], "switch", "{page}");
        t.s.select(1);
        t.go("login", r#"localStorage.user = "quit""#);
        t.wait("Firefox wrote before quitting", |p| {
            p["local"]["user"] == "quit"
        });
        t.s.shutdown(&mut crate::Tx::default());
        t.s = State::new();
        t.s = Test::state(t.root.path());
        t.s.open_tab(url.clone());
        let page = t.wait("Chromium restarted", |_| true);
        assert_eq!(page["first"]["local"], "quit", "{page}");
        assert!(sent(&page, "sid=server") && !sent(&page, "lang="), "{page}");
        // Firefox was closed for this deletion.
        t.go("logout", r#"localStorage.clear()"#);
        t.wait("Chromium cleared", |p| p["local"] == json!({}));
        t.s.open_in_engine(url, Engine::Firefox);
        t.s.reveal();
        let page = t.wait("Firefox restarted", |_| true);
        assert_eq!(page["first"]["local"], json!(null));
        assert!(!sent(&page, "sid="), "{page}");
        thread::sleep(Duration::from_millis(700));
        crate::drain(&mut t.s);
        let page = t.wait("Firefox stayed clear", |_| true);
        assert_eq!(page["local"], json!({}));
        t.s.shutdown(&mut crate::Tx::default());
    }

    #[test]
    #[ignore = "waits for a slow loopback site in isolated Chromium and Firefox hosts"]
    fn live_site_data_follows_a_slow_page() {
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let mut t = Test::new();
        t.go("page", r#"localStorage.user = "ada""#);
        t.wait("Chromium wrote", |p| p["local"]["user"] == "ada");
        let url = t.url("slow", "");
        t.s.open_in_engine(url, Engine::Firefox);
        t.s.reveal();
        t.wait("Firefox opened", |p| p["first"]["local"] == "ada");
        t.s.select(0);
        t.go("page", r#"localStorage.user = "grace""#);
        t.wait("Chromium wrote again", |p| p["local"]["user"] == "grace");
        t.s.select(1);
        t.wait("Firefox followed", |p| p["local"]["user"] == "grace");
        t.s.shutdown(&mut crate::Tx::default());
    }

    #[test]
    #[ignore = "stops and restarts isolated Chromium and Firefox hosts"]
    fn live_site_data_survives_engine_crashes_and_opt_out() {
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let mut t = Test::new();
        t.go(
            "embed1",
            r#"localStorage.user = "ada"; navigator.serviceWorker.register("/worker.js").then(() => navigator.serviceWorker.ready)"#,
        );
        t.wait("Chromium wrote", |p| {
            p["local"]["user"] == "ada" && p["chip"] == ""
        });
        let url = t.url("embed2", "");
        t.s.open_in_engine(url.clone(), Engine::Firefox);
        t.s.reveal();
        t.wait("Firefox has the partitioned cookie", |p| {
            p["first"]["local"] == "ada" && p["chip"] == "chip=1"
        });
        t.s.select(0);
        t.go("embed3", "");
        t.wait("Chromium has Firefox's partitioned cookie", |p| {
            p["chip"] == "chip=2"
        });
        // Reading storage must never contact the site or wake its worker.
        let requests = t.requests.lock().unwrap().clone();
        assert!(
            !requests.iter().any(|path| path == "/" || path == "/seen"),
            "{requests:?}"
        );

        // Chromium stops while Firefox holds newer data.
        t.s.select(1);
        t.go("page", r#"localStorage.user = "before""#);
        t.wait("Firefox wrote", |p| p["local"]["user"] == "before");
        t.s.restart_engine();
        t.go(
            "page",
            r#"localStorage.user = "during"; document.cookie = "during=1; path=/"; edit(s => s.put(note("during"), 1))"#,
        );
        t.wait("Firefox kept working", |p| p["notes"][0][1] == "during");
        t.s.select(0);
        t.go("page", "");
        t.wait("Chromium caught up", |p| {
            p["local"]["user"] == "during"
                && p["notes"][0][1] == "during"
                && p["cookie"].as_str().unwrap().contains("during=1")
        });

        // Firefox stops while Chromium goes on. Park it on a page that writes
        // nothing when it reloads.
        t.s.select(1);
        t.go("page", "");
        t.wait("Firefox is idle", |p| p["first"]["local"] == "during");
        t.s.select(0);
        t.s.firefox.as_ref().unwrap().disconnect();
        let start = Instant::now();
        while t.s.firefox.is_some() {
            crate::drain(&mut t.s);
            assert!(start.elapsed() < LIMIT);
            thread::sleep(Duration::from_millis(5));
        }
        t.go(
            "page",
            r#"localStorage.user = "chromium"; edit(s => s.put(note("chromium"), 1))"#,
        );
        t.wait("Chromium went on", |p| p["notes"][0][1] == "chromium");
        t.s.select(1);
        t.s.reload_page();
        let page = t.wait("Firefox came back", |p| p["notes"][0][1] == "chromium");
        assert_eq!(page["first"]["local"], "chromium");

        // A separate site stays put until it is shared again.
        t.s.toggle_separate_site("127.0.0.1".into());
        t.go(
            "page",
            r#"localStorage.user = "mine"; localStorage.extra = "1"; document.cookie = "extra=1; path=/""#,
        );
        t.wait("Firefox is separate", |p| p["local"]["user"] == "mine");
        thread::sleep(Duration::from_millis(700));
        t.s.select(0);
        t.go("page", "");
        let page = t.wait("Chromium is separate", |_| true);
        assert_eq!(page["local"], json!({"user": "chromium"}));
        assert!(!sent(&page, "extra="));
        t.s.toggle_separate_site("127.0.0.1".into());
        t.wait("Sharing resumed", |p| {
            p["local"] == json!({"user": "chromium", "extra": "1"})
        });
        t.s.select(1);
        t.wait("Chromium's copy won", |p| p["local"]["user"] == "chromium");
        t.s.shutdown(&mut crate::Tx::default());
    }
}
