// Opens both books from file:// in one real Chromium and turns filter values, ported from the
// retired bun book-structure.test.ts onto the mealmark fixture. compare.html keeps its Country
// filter; design.html is the part book: Locale x Design type x App part, hash-kept, collapsible,
// with English fallback inside one logical tile. The CDP harness below is self-contained:
// it launches appbook::thumbs::ensure_chromium with remote debugging and evaluates JS over a
// websocket (tungstenite), reading DOM facts back as JSON (serde_json).
use appbook::books::{build, build_report, capture_is_older, Board, BOARD_CAPTURE_GRACE_MS};
use appbook::spec::{countries, get, load, not_on_store, set, value_string, Spec};
use serde_json::{json, Value as J};
use serde_norway::Value;
use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread::sleep;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tempfile::TempDir;
use tungstenite::{connect, stream::MaybeTlsStream, Message, WebSocket};

const SRC: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/examples/mealmark/product/appbook"
);

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dst = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dst);
        } else {
            fs::copy(e.path(), &dst).unwrap();
        }
    }
}

fn mk() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(Path::new(SRC), dir.path());
    dir
}

fn yaml(x: &str) -> Value {
    serde_norway::from_str(x).unwrap()
}

static TEST_LOCK: Mutex<()> = Mutex::new(());
fn test_lock() -> MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

// ── minimal CDP client ──────────────────────────────────────────────────────

struct Browser {
    child: Child,
    ws: WebSocket<MaybeTlsStream<std::net::TcpStream>>,
    id: u64,
    _data: TempDir,
}

impl Browser {
    fn launch() -> Browser {
        let chrome = appbook::thumbs::ensure_chromium(&mut |_| {}).expect("no chromium");
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let data = tempfile::tempdir().unwrap();
        let child = Command::new(chrome)
            .args(appbook::thumbs::NO_KEYCHAIN)
            .args([
                "--headless",
                "--disable-gpu",
                "--no-sandbox",
                "--no-first-run",
                "--no-default-browser-check",
                "--mute-audio",
                &format!("--remote-debugging-port={port}"),
                &format!("--user-data-dir={}", data.path().display()),
                "about:blank",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("could not launch chromium");
        let deadline = Instant::now() + Duration::from_secs(30);
        let ws_url = loop {
            if let Ok(r) = reqwest::blocking::get(format!("http://127.0.0.1:{port}/json/version")) {
                if let Ok(v) = r.json::<J>() {
                    if let Some(u) = v["webSocketDebuggerUrl"].as_str() {
                        break u.to_string();
                    }
                }
            }
            assert!(
                Instant::now() < deadline,
                "chromium devtools endpoint never came up"
            );
            sleep(Duration::from_millis(100));
        };
        let (mut ws, _) = connect(&ws_url).expect("could not connect to chromium websocket");
        if let MaybeTlsStream::Plain(tcp) = ws.get_mut() {
            let _ = tcp.set_read_timeout(Some(Duration::from_secs(20)));
        }
        Browser {
            child,
            ws,
            id: 0,
            _data: data,
        }
    }

    fn rpc_result(&mut self, method: &str, params: J, session: Option<&str>) -> Result<J, String> {
        self.id += 1;
        let id = self.id;
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        self.ws
            .send(Message::Text(msg.to_string().into()))
            .map_err(|e| format!("cdp send failed: {e}"))?;
        loop {
            match self.ws.read() {
                Ok(Message::Text(t)) => {
                    let v: J = serde_json::from_str(&t).unwrap_or(json!({}));
                    if v["id"].as_u64() == Some(id) {
                        if v.get("error").is_some() {
                            return Err(format!("cdp error on {method}: {}", v["error"]));
                        }
                        return Ok(v["result"].clone());
                    }
                }
                Ok(_) => continue,
                Err(e) => return Err(format!("cdp read failed: {e}")),
            }
        }
    }

    fn rpc(&mut self, method: &str, params: J, session: Option<&str>) -> J {
        self.rpc_result(method, params, session)
            .unwrap_or_else(|e| panic!("{e}"))
    }

    fn page(&mut self, url: &str) -> String {
        let t = self.rpc("Target.createTarget", json!({ "url": "about:blank" }), None);
        let target = t["targetId"].as_str().unwrap().to_string();
        let a = self.rpc(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            None,
        );
        let sid = a["sessionId"].as_str().unwrap().to_string();
        self.rpc("Page.navigate", json!({ "url": url }), Some(&sid));
        let deadline = Instant::now() + Duration::from_secs(15);
        let ready_expr = if url.contains("compare.html") {
            r#"location.pathname.endsWith("design.html") && document.readyState === "complete""#
        } else {
            r#"location.href !== "about:blank" && document.readyState === "complete""#
        };
        loop {
            if self.eval_during_navigation(&sid, ready_expr) == json!(true) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "page never finished loading: {url}"
            );
            sleep(Duration::from_millis(50));
        }
        // let error-debounced re-applies and image onerror removals settle
        sleep(Duration::from_millis(150));
        sid
    }

    fn eval_result(&mut self, sid: &str, expr: &str) -> Result<J, String> {
        let r = self.rpc_result(
            "Runtime.evaluate",
            json!({ "expression": expr, "returnByValue": true }),
            Some(sid),
        )?;
        if !r["exceptionDetails"].is_null() {
            return Err(format!(
                "js exception: {} in {}",
                r["exceptionDetails"],
                &expr[..expr.len().min(200)]
            ));
        }
        Ok(r["result"]["value"].clone())
    }

    fn eval(&mut self, sid: &str, expr: &str) -> J {
        self.eval_result(sid, expr)
            .unwrap_or_else(|e| panic!("{e}"))
    }

    fn eval_during_navigation(&mut self, sid: &str, expr: &str) -> J {
        match self.eval_result(sid, expr) {
            Ok(v) => v,
            Err(e)
                if e.contains("Inspected target navigated or closed")
                    || e.contains("Cannot find context") =>
            {
                json!(false)
            }
            Err(e) => panic!("{e}"),
        }
    }

    fn open_book(&mut self, dir: &Path, file: &str) -> String {
        self.page(&format!("file://{}", dir.join("book").join(file).display()))
    }

    fn pick(&mut self, sid: &str, name: &str, value: &str) {
        self.eval(
            sid,
            &format!(
                "(() => {{ const i = document.querySelector('input[name=\"{name}\"][value=\"{value}\"]'); if (!i) throw new Error('no radio {name}={value}'); i.click(); return true; }})()"
            ),
        );
    }

    fn set_viewport(&mut self, sid: &str, width: u32, height: u32, mobile: bool) {
        let size_before = self.eval(sid, "[window.innerWidth, window.innerHeight]");
        let width_before = size_before[0].as_u64().unwrap_or(0);
        let height_before = size_before[1].as_u64().unwrap_or(0);
        let resize_count_before = if mobile {
            0
        } else {
            self.eval(
                sid,
                r#"(() => {
                  if (!window.__abResizeProbe) {
                    window.__abResizeCount = 0;
                    window.__abResizeProbe = true;
                    addEventListener("resize", () => { window.__abResizeCount += 1; });
                  }
                  return window.__abResizeCount;
                })()"#,
            )
            .as_u64()
            .unwrap_or(0)
        };
        self.rpc(
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": width, "height": height, "deviceScaleFactor": 1, "mobile": mobile }),
            Some(sid),
        );
        if mobile {
            self.rpc("Page.reload", json!({}), Some(sid));
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if self.eval_during_navigation(
                    sid,
                    r#"location.href !== "about:blank" && document.readyState === "complete" && !!document.getElementById("cmpd")"#,
                ) == json!(true)
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "page did not reload at {width}x{height} within 10s"
                );
                sleep(Duration::from_millis(30));
            }
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if self.eval_during_navigation(sid, &format!("window.innerWidth === {width}"))
                == json!(true)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "viewport did not resize to {width}x{height} within 10s (got {})",
                self.eval(sid, "window.innerWidth")
            );
            sleep(Duration::from_millis(25));
        }
        let resize_started = Instant::now();
        let resize_deadline = resize_started + Duration::from_secs(10);
        if !mobile && (width_before != width as u64 || height_before != height as u64) {
            let mut nudged = false;
            loop {
                if self
                    .eval(sid, "window.__abResizeCount || 0")
                    .as_u64()
                    .unwrap_or(0)
                    > resize_count_before
                {
                    break;
                }
                if !nudged && resize_started.elapsed() > Duration::from_millis(250) {
                    self.eval(sid, r#"dispatchEvent(new Event("resize")); true"#);
                    nudged = true;
                }
                assert!(
                    Instant::now() < resize_deadline,
                    "resize handlers did not run at {width}x{height} within 10s"
                );
                sleep(Duration::from_millis(25));
            }
        }
        self.eval(sid, "document.body.offsetHeight; true");
    }

    fn wait_for_card_images(&mut self, sid: &str, label: &str) {
        self.eval(
            sid,
            r##"(() => {
              const panel = document.getElementById("cmpd");
              const prevTop = panel ? panel.scrollTop : 0;
              for (const img of document.querySelectorAll("#cmpd .card-media img")) {
                img.loading = "eager";
                if (!img.complete || img.naturalWidth === 0) {
                  img.scrollIntoView({ block: "nearest" });
                }
              }
              if (panel) panel.scrollTop = prevTop;
              return true;
            })()"##,
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let pending = self.eval(
                sid,
                r##"(() => {
                  const stuck = [];
                  for (const img of document.querySelectorAll("#cmpd .card-media img")) {
                    const b = img.getBoundingClientRect();
                    if (!img.complete || img.naturalWidth === 0 || b.width <= 0 || b.height <= 0) {
                      stuck.push({
                        src: img.getAttribute("src"),
                        complete: img.complete,
                        nw: img.naturalWidth,
                        w: Math.round(b.width),
                        h: Math.round(b.height),
                      });
                    }
                  }
                  return stuck;
                })()"##,
            );
            if pending == json!([]) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "card images did not finish loading within 10s ({label}): {pending}"
            );
            sleep(Duration::from_millis(30));
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.rpc("Browser.close", json!({}), None);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ── JS fact gatherers, verbatim ports ───────────────────────────────────────

const GENERIC_JS: &str = r##"(() => {
  const ids = new Set(Array.from(document.querySelectorAll("[id]")).map((x) => x.id));
  const links = Array.from(document.querySelectorAll(".nav a")).map((a) => a.getAttribute("href")).filter((h) => h.startsWith("#"));
  const h2 = Array.from(document.querySelectorAll("h2"));
  const titles = h2.map((h) => h.textContent);
  return {
    badLinks: links.filter((h) => !ids.has(h.slice(1))),
    dupTitles: titles.filter((t, i) => titles.indexOf(t) !== i),
  };
})()"##;

const SECTIONS_JS: &str = r#"(() => {
  const out = {};
  const research = document.getElementById("research")?.closest("details.c");
  if (!research) return out;
  research.open = true;
  for (const sub of research.querySelectorAll("details.c.l2")) {
    sub.open = true;
    const h = sub.querySelector(":scope > summary > h3.rs");
    if (!h || !h.id) continue;
    out[h.id] = Array.from(sub.querySelectorAll(":scope > .row"))
      .filter((r) => r.checkVisibility())
      .map((r) => ({
        name: r.querySelector("h3") ? r.querySelector("h3").textContent : "",
        country: r.dataset.country,
        chips: Array.from(r.querySelectorAll("a[data-country]"))
          .filter((a) => a.checkVisibility())
          .map((a) => a.dataset.country),
      }));
  }
  return out;
})()"#;

const DESIGN_FACTS_JS: &str = r#"(() => {
  const vals = (n) => Array.from(document.querySelectorAll('input[name="' + n + '"]')).map((i) => i.value);
  const panes = Object.fromEntries(
    Array.from(document.querySelectorAll(".pane")).map((p) => [
      Array.from(p.classList).find((c) => c.startsWith("p") && c.length === 2),
      {
        h2: p.querySelectorAll("h2").length,
        figures: p.querySelectorAll("figure").length,
        kinds: [...new Set(Array.from(p.querySelectorAll("[data-k]")).flatMap((f) => [f.dataset.k]))].sort(),
        untagged: Array.from(p.querySelectorAll("figure")).filter((f) => !f.getAttribute("data-k") || !f.getAttribute("data-l") || !f.getAttribute("data-kinds") || !f.getAttribute("data-key")).length,
      },
    ]),
  );
  return {
    parts: vals("part"),
    locales: vals("loc"),
    types: vals("type"),
    panes,
    collapse: document.querySelectorAll("details.c").length,
    expanders: document.querySelectorAll(".xa button").length,
  };
})()"#;

// recursive subset match, the toMatchObject port
fn assert_matches(got: &J, want: &J, path: &str) {
    match (got, want) {
        (J::Object(g), J::Object(w)) => {
            for (k, wv) in w {
                assert!(
                    g.contains_key(k),
                    "{path}.{k}: missing key in got {}",
                    serde_json::to_string_pretty(got).unwrap()
                );
                assert_matches(&g[k], wv, &format!("{path}.{k}"));
            }
        }
        _ => assert_eq!(got, want, "{path}: mismatch"),
    }
}

fn sorted_strings(v: &J) -> Vec<String> {
    let mut xs: Vec<String> = v
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|x| x.as_str().unwrap_or("").to_string())
        .collect();
    xs.sort();
    xs
}

fn competitors(s: &Spec) -> Vec<(String, bool)> {
    get(s, "competitors")
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|c| {
            (
                value_string(get(c, "name").unwrap_or(&Value::Null)),
                not_on_store(c),
            )
        })
        .collect()
}

// ── the eight tests ─────────────────────────────────────────────────────────

#[test]
fn compare_every_country_value_every_check() {
    let _guard = test_lock();
    let dir = mk();
    let mut s = load(&dir.path().join("appbook.yaml"));
    set(
        &mut s,
        "competitors.0.app_store_id",
        Value::String("640000001".into()),
    );
    build(&s, dir.path());
    let ccs = countries(&s);
    let apps = competitors(&s);
    let mut br = Browser::launch();
    let page = br.page(&format!(
        "file://{}#part=compare",
        dir.path().join("book/design.html").display()
    ));
    let vis = br.eval(
        &page,
        r#"(() => ({
      pc: document.querySelector(".pc").checkVisibility(),
      loc: document.querySelector('[data-fb="loc"]').checkVisibility(),
      type: document.querySelector('[data-fb="type"]').checkVisibility(),
      part: document.querySelector('[data-fb="part"]').checkVisibility(),
      researchOpen: document.getElementById("research").closest("details.c").open,
    }))()"#,
    );
    assert_eq!(vis["pc"], json!(true), "compare pane visible: {vis}");
    assert_eq!(
        vis["loc"],
        json!(false),
        "locale filter hidden in compare: {vis}"
    );
    assert_eq!(
        vis["type"],
        json!(false),
        "type filter hidden in compare: {vis}"
    );
    assert_eq!(
        vis["part"],
        json!(true),
        "part switch visible in compare: {vis}"
    );
    assert_eq!(
        vis["researchOpen"],
        json!(false),
        "research collapsed by default: {vis}"
    );
    let mut values: Vec<String> = ccs.clone();
    values.push(String::new());
    for v in &values {
        br.pick(&page, "country", v);
        let g = br.eval(
            &page,
            r##"(() => {
              const ids = new Set(Array.from(document.querySelectorAll("[id]")).map((x) => x.id));
              const links = Array.from(document.querySelectorAll(".pc .nav a")).map((a) => a.getAttribute("href")).filter((h) => h.startsWith("#"));
              const titles = Array.from(document.querySelectorAll(".pc h2")).map((h) => h.textContent);
              return {
                badLinks: links.filter((h) => !ids.has(h.slice(1))),
                dupTitles: titles.filter((t, i) => titles.indexOf(t) !== i),
              };
            })()"##,
        );
        assert_eq!(
            g,
            json!({ "badLinks": [], "dupTitles": [] }),
            "generic facts failed for country '{v}'"
        );
        let sec = br.eval(&page, SECTIONS_JS);
        let want: Vec<String> = if v.is_empty() {
            let mut w = ccs.clone();
            w.sort();
            w
        } else {
            vec![v.clone()]
        };
        for id in ["store", "reviews"] {
            for (app, off_store) in &apps {
                let rows: Vec<&J> = sec[id]
                    .as_array()
                    .unwrap_or_else(|| panic!("no section {id}"))
                    .iter()
                    .filter(|r| r["name"].as_str().unwrap_or("").starts_with(app.as_str()))
                    .collect();
                let mut got: Vec<String> = rows
                    .iter()
                    .map(|r| r["country"].as_str().unwrap_or("").to_string())
                    .collect();
                got.sort();
                let want_rows = if *off_store {
                    vec![String::new()]
                } else {
                    want.clone()
                };
                assert_eq!(got, want_rows, "{id}/{app} rows wrong for country '{v}'");
            }
        }
        for (app, _) in &apps {
            let rows: Vec<&J> = sec["creatives"]
                .as_array()
                .expect("no creatives section")
                .iter()
                .filter(|r| r["name"].as_str().unwrap_or("") == app)
                .collect();
            assert_eq!(
                rows.len(),
                1,
                "creatives row count for {app}, country '{v}'"
            );
            assert_eq!(
                sorted_strings(&rows[0]["chips"]),
                want,
                "creatives chips for {app}, country '{v}'"
            );
        }
    }
}

#[test]
fn design_parts_kinds_locales_tagged_figures_and_collapse() {
    let _guard = test_lock();
    let dir = mk();
    let s = load(&dir.path().join("appbook.yaml"));
    build(&s, dir.path());
    let mut br = Browser::launch();
    let page = br.open_book(dir.path(), "design.html");
    let g = br.eval(&page, GENERIC_JS);
    assert_eq!(g["badLinks"], json!([]), "bad nav links");
    let dup = br.eval(
        &page,
        r#"(() => Array.from(document.querySelectorAll(".pane")).every((p) => { const t = Array.from(p.querySelectorAll("h2")).map((h) => h.textContent); return new Set(t).size === t.length; }))()"#,
    );
    assert_eq!(dup, json!(true), "duplicate h2 titles inside a pane");
    let facts = br.eval(&page, DESIGN_FACTS_JS);
    assert_eq!(
        facts["parts"],
        json!([
            "landing",
            "mobile",
            "web",
            "store",
            "compare",
            "reference",
            "icons",
            "system"
        ])
    );
    assert_eq!(facts["locales"], json!(["en", "de", "all"]));
    assert_eq!(
        facts["types"],
        json!(["all", "live", "board", "store", "ref"])
    );
    assert_matches(
        &facts["panes"]["pl"],
        &json!({ "h2": 2, "kinds": ["live"], "untagged": 0 }),
        "pl",
    );
    assert_matches(
        &facts["panes"]["pm"],
        &json!({ "h2": 3, "kinds": ["board", "ref"], "untagged": 0 }),
        "pm",
    );
    assert_matches(
        &facts["panes"]["pw"],
        &json!({ "h2": 2, "kinds": ["board", "live"], "untagged": 0 }),
        "pw",
    );
    assert_matches(
        &facts["panes"]["pa"],
        &json!({ "h2": 2, "kinds": ["store"], "untagged": 0 }),
        "pa",
    );
    assert_matches(
        &facts["panes"]["pr"],
        &json!({ "h2": 3, "kinds": ["ref"], "untagged": 0 }),
        "pr",
    );
    assert!(
        facts["collapse"].as_u64().unwrap_or(0) > 5,
        "collapse count {}",
        facts["collapse"]
    );
    assert_eq!(facts["expanders"], json!(16));
}

fn set_mtime(path: &Path, secs: u64) {
    let f = fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

fn figure_with_key<'a>(html: &'a str, key: &str) -> &'a str {
    let marker = format!("data-key=\"{key}\"");
    let at = html
        .find(&marker)
        .unwrap_or_else(|| panic!("no figure for {key}"));
    let start = html[..at].rfind("<figure").unwrap_or(0);
    let end = html[at..]
        .find("</figure>")
        .map(|x| at + x + "</figure>".len())
        .unwrap_or(html.len());
    &html[start..end]
}

#[test]
fn freshness_marks_stale_board_captures_and_uses_the_shared_threshold() {
    let _guard = test_lock();
    let dir = mk();
    let root = dir.path();
    let yaml_path = root.join("appbook.yaml");
    let original = fs::read_to_string(&yaml_path).unwrap();
    let with_captures = original.replace(
        "  mobile:
    sections:",
        "  mobile:
    shots: custom/*.jpg
    now: live/*.jpg
    sections:",
    );
    assert_ne!(with_captures, original);
    fs::write(&yaml_path, with_captures).unwrap();

    let zero = Command::new(env!("CARGO_BIN_EXE_appbook"))
        .args(["build", yaml_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(zero.status.success(), "zero-count build failed: {zero:?}");
    let zero_stdout = String::from_utf8_lossy(&zero.stdout);
    assert!(
        !zero_stdout.contains("pictures older than"),
        "{zero_stdout}"
    );

    let base = 1_700_000_000;
    let shots = root.join("book/shots/boards");
    fs::create_dir_all(&shots).unwrap();
    fs::create_dir_all(root.join("custom")).unwrap();
    fs::create_dir_all(root.join("live")).unwrap();
    for file in [
        shots.join("home-390.jpg"),
        shots.join("onboarding-1-welcome-390.jpg"),
        shots.join("home-fresh-390.jpg"),
        root.join("custom/onboarding-2-goal-390.jpg"),
        root.join("custom/home-own-fresh-390.jpg"),
        root.join("live/home-live-390.jpg"),
    ] {
        fs::write(&file, "jpg").unwrap();
        set_mtime(&file, base);
    }
    let fresh_board = root.join("boards/home-fresh.html");
    let home_html = fs::read_to_string(root.join("boards/home.html")).unwrap();
    fs::write(
        &fresh_board,
        home_html
            .replace(r#"<link rel="stylesheet" href="board.css">"#, "")
            .replace("<title>Today", "<title>Fresh"),
    )
    .unwrap();

    set_mtime(root.join("boards/home.html").as_path(), base + 10);
    set_mtime(root.join("boards/board.css").as_path(), base + 3_600);
    set_mtime(
        root.join("boards/onboarding-1-welcome.html").as_path(),
        base + 3_600,
    );
    set_mtime(
        root.join("boards/onboarding-2-goal.html").as_path(),
        base + 3_600,
    );
    let own_fresh_board = root.join("boards/home-own-fresh.html");
    fs::write(
        &own_fresh_board,
        home_html
            .replace(r#"<link rel="stylesheet" href="board.css">"#, "")
            .replace("<title>Today", "<title>Own fresh"),
    )
    .unwrap();
    let live_board = root.join("boards/home-live.html");
    fs::write(
        &live_board,
        home_html
            .replace(r#"<link rel="stylesheet" href="board.css">"#, "")
            .replace("<title>Today", "<title>Live"),
    )
    .unwrap();
    set_mtime(&fresh_board, base + 1);
    set_mtime(&own_fresh_board, base + 1);

    let spec = load(&yaml_path);
    let report = build_report(&spec, root);
    let html = fs::read_to_string(report.out.join("design.html")).unwrap();
    assert_eq!(report.older_than_board, 4);
    assert_eq!(html.matches("Older than its board").count(), 6);

    let home = figure_with_key(&html, "boards/home");
    assert!(home.contains("Older than its board"), "{home}");
    assert!(
        home.contains("Board files: 2023-11-14 23:13:20 UTC · capture: 2023-11-14 22:13:20 UTC"),
        "{home}"
    );
    let custom = figure_with_key(&html, "boards/onboarding-2-goal");
    assert!(custom.contains("Older than its board"), "{custom}");
    let fresh = figure_with_key(&html, "boards/home-fresh");
    assert!(fresh.contains("Older than its board"), "{fresh}");
    let own_fresh = figure_with_key(&html, "boards/home-own-fresh");
    assert!(!own_fresh.contains("Older than its board"), "{own_fresh}");
    let live = figure_with_key(&html, "boards/home-live");
    assert!(live.contains("class=\"cap\""), "{live}");
    assert!(!live.contains("Older than its board"), "{live}");

    let base_ms = base as u128 * 1_000;
    assert!(capture_is_older(base_ms + 1_000, base_ms, 0));
    assert!(!capture_is_older(
        base_ms + 1_000,
        base_ms,
        BOARD_CAPTURE_GRACE_MS
    ));
    assert!(!capture_is_older(
        base_ms + 119_000,
        base_ms,
        BOARD_CAPTURE_GRACE_MS
    ));
    assert!(capture_is_older(
        base_ms + 120_000,
        base_ms,
        BOARD_CAPTURE_GRACE_MS
    ));
    let board = Board {
        section: "Home".into(),
        file: fresh_board.clone(),
        href: "../boards/home-fresh.html".into(),
        shot: "shots/boards/home-fresh-390.jpg".into(),
        w: 390,
        h: 844,
        locale: None,
    };
    assert!(appbook::thumbs::stale(&board, &report.out));

    let cli = Command::new(env!("CARGO_BIN_EXE_appbook"))
        .args(["build", yaml_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(cli.status.success(), "build failed: {cli:?}");
    let stdout = String::from_utf8_lossy(&cli.stdout);
    assert_eq!(
        stdout.matches("4 pictures older than their source").count(),
        1,
        "{stdout}"
    );
}

#[test]
fn freshness_count_counts_each_capture_path_once() {
    let _guard = test_lock();
    let dir = mk();
    let root = dir.path();
    let map_path = root.join("web-map.json");
    let map = fs::read_to_string(&map_path).unwrap();
    let mut rows: serde_json::Value = serde_json::from_str(&map).unwrap();
    let row = rows
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row["now"].is_null())
        .expect("web-map fallback row not found");
    row["now"] = json!("missing-now.png");
    fs::write(&map_path, serde_json::to_string_pretty(&rows).unwrap()).unwrap();

    let base = 1_700_000_000;
    let capture = root.join("book/shots/boards/web-home-1280.jpg");
    fs::create_dir_all(capture.parent().unwrap()).unwrap();
    fs::write(&capture, "jpg").unwrap();
    set_mtime(&capture, base);
    set_mtime(root.join("boards/web-home.html").as_path(), base + 3_600);

    let spec = load(&root.join("appbook.yaml"));
    let report = build_report(&spec, root);
    let html = fs::read_to_string(report.out.join("design.html")).unwrap();
    assert_eq!(
        html.matches("Older than its board").count(),
        3,
        "the same old capture is shown as first target, fallback Now, and fallback target"
    );
    assert_eq!(
        report.older_than_board, 1,
        "the count line counts distinct capture paths, not tiles"
    );
}

#[test]
fn jump_links_clear_only_hiding_filter_keep_hash_and_back() {
    let _guard = test_lock();
    let dir = mk();
    fs::copy(
        dir.path().join("store-frames/de-DE/01-home.jpg"),
        dir.path().join("store-frames/de-DE/03-de-only.jpg"),
    )
    .unwrap();
    fs::copy(
        dir.path().join("boards/home.html"),
        dir.path().join("boards/home-x=y.html"),
    )
    .unwrap();
    let s = load(&dir.path().join("appbook.yaml"));
    build(&s, dir.path());
    let mut br = Browser::launch();

    let page = br.open_book(dir.path(), "design.html");
    br.rpc(
        "Emulation.setEmulatedMedia",
        json!({ "features": [{ "name": "prefers-reduced-motion", "value": "reduce" }] }),
        Some(&page),
    );
    br.pick(&page, "type", "store");
    let before = br.eval(
        &page,
        r##"(() => ({
      targetVisible: document.getElementById("m-paywall").checkVisibility(),
      linkHidden: document.querySelector('a[href="#m-paywall"]').hidden,
      hash: location.hash,
    }))()"##,
    );
    assert_eq!(before["targetVisible"], json!(false));
    assert_eq!(before["linkHidden"], json!(true), "{before}");
    assert!(before["hash"].as_str().unwrap_or("").contains("type=store"));
    br.eval(
        &page,
        r##"(() => { const a = document.createElement("a"); a.href = "#m-paywall"; a.textContent = "paywall"; document.querySelector(".fb").after(a); a.click(); })()"##,
    );
    let jumped = br.eval(
        &page,
        r#"(() => ({
      part: document.querySelector('input[name="part"]:checked').value,
      loc: document.querySelector('input[name="loc"]:checked').value,
      type: document.querySelector('input[name="type"]:checked').value,
      open: document.getElementById("m-paywall").closest("details").open,
      visible: document.getElementById("m-paywall").checkVisibility(),
      top: document.getElementById("m-paywall").getBoundingClientRect().top,
      marked: document.getElementById("m-paywall").classList.contains("jumped"),
      animation: getComputedStyle(document.getElementById("m-paywall")).animationName,
      reduced: matchMedia("(prefers-reduced-motion: reduce)").matches,
      hash: location.hash,
      to: new URLSearchParams(location.hash.slice(1)).get("to"),
    }))()"#,
    );
    assert_eq!(jumped["part"], json!("mobile"));
    assert_eq!(jumped["loc"], json!("en"));
    assert_eq!(jumped["type"], json!("all"));
    assert_eq!(jumped["open"], json!(true));
    assert_eq!(jumped["visible"], json!(true));
    assert_eq!(jumped["marked"], json!(true));
    assert_eq!(jumped["reduced"], json!(true));
    assert_eq!(jumped["animation"], json!("none"));
    assert_eq!(jumped["to"], json!("m-paywall"));
    assert!(
        jumped["top"].as_f64().unwrap_or(-1.0) >= 0.0
            && jumped["top"].as_f64().unwrap_or(1000.0) < 220.0,
        "jump target is not scrolled near the top: {jumped}"
    );
    assert!(
        jumped["hash"]
            .as_str()
            .unwrap_or("")
            .contains("part=mobile")
            && jumped["hash"].as_str().unwrap_or("").contains("type=all"),
        "jump hash missing state: {jumped}"
    );

    br.eval(&page, "history.back(); true");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let back = br.eval(
            &page,
            r#"(() => ({
          type: document.querySelector('input[name="type"]:checked')?.value,
          hash: location.hash,
        }))()"#,
        );
        if back["type"] == json!("store")
            && back["hash"].as_str().unwrap_or("").contains("type=store")
        {
            assert!(
                !back["hash"].as_str().unwrap_or("").contains("to="),
                "back hash still has a jump target: {back}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Back did not restore the pre-jump filter within 5s: {back}"
        );
        sleep(Duration::from_millis(30));
    }

    br.pick(&page, "type", "all");
    let scroll_y = br
        .eval(
            &page,
            r#"(() => {
          const y = Math.min(700, document.documentElement.scrollHeight - innerHeight);
          window.dispatchEvent(new WheelEvent("wheel"));
          scrollTo(0, y);
          return scrollY;
        })()"#,
        )
        .as_f64()
        .unwrap();
    br.eval(
        &page,
        r##"(() => { const a = document.createElement("a"); a.href = "#r-fitfable"; a.textContent = "FitFable"; document.querySelector(".fb").after(a); a.click(); })()"##,
    );
    let cross = br.eval(
        &page,
        r#"(() => ({
      part: document.querySelector('input[name="part"]:checked').value,
      visible: document.getElementById("r-fitfable").checkVisibility(),
    }))()"#,
    );
    assert_eq!(cross["part"], json!("reference"));
    assert_eq!(cross["visible"], json!(true));
    br.eval(&page, "history.back(); true");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let back = br.eval(
            &page,
            r#"(() => ({
          part: document.querySelector('input[name="part"]:checked')?.value,
          y: scrollY,
        }))()"#,
        );
        if back["part"] == json!("mobile")
            && (back["y"].as_f64().unwrap_or(-1000.0) - scroll_y).abs() <= 4.0
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Back did not restore part and scroll within 5s: got {back}, want y {scroll_y}"
        );
        sleep(Duration::from_millis(30));
    }
    br.eval(&page, "history.forward(); true");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let forward = br.eval(
            &page,
            r#"(() => ({
          part: document.querySelector('input[name="part"]:checked')?.value,
          visible: document.getElementById("r-fitfable")?.checkVisibility(),
        }))()"#,
        );
        if forward["part"] == json!("reference") && forward["visible"] == json!(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Forward did not show the jump target within 5s: {forward}"
        );
        sleep(Duration::from_millis(30));
    }

    let tile_key = "boards/web-home#1280#target";
    let tile_url = format!(
        "file://{}#part=mobile&type=live&to=boards%2Fweb-home%231280%23target",
        dir.path().join("book/design.html").display()
    );
    let tile = br.page(&tile_url);
    let tile_facts = br.eval(
        &tile,
        &format!(
            r#"(() => {{
          const t = [...document.querySelectorAll("[data-key]")].find((a) => a.dataset.key == {tile_key:?});
          return {{
            part: document.querySelector('input[name="part"]:checked').value,
            loc: document.querySelector('input[name="loc"]:checked').value,
            type: document.querySelector('input[name="type"]:checked').value,
            visible: t?.checkVisibility(),
            marked: t?.classList.contains("jumped"),
            to: new URLSearchParams(location.hash.slice(1)).get("to"),
          }};
        }})()"#,
        ),
    );
    assert_eq!(tile_facts["part"], json!("web"));
    assert_eq!(tile_facts["loc"], json!("en"));
    assert_eq!(tile_facts["type"], json!("all"));
    assert_eq!(tile_facts["visible"], json!(true));
    assert_eq!(tile_facts["marked"], json!(true));
    assert_eq!(tile_facts["to"], json!(tile_key));

    let slow = TcpListener::bind("127.0.0.1:0").unwrap();
    let slow_port = slow.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in slow.incoming().flatten() {
            std::thread::spawn(move || {
                sleep(Duration::from_millis(350));
                let body = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="360"><rect width="120" height="360" fill="#888"/></svg>"##;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/svg+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream
                    .try_clone()
                    .and_then(|mut x| x.write_all(response.as_bytes()));
            });
        }
    });
    let before_slow = br.eval(
        &tile,
        &format!(
            r#"(() => {{
          const t = [...document.querySelectorAll("[data-key]")].find((a) => a.dataset.key == {tile_key:?});
          return t?.getBoundingClientRect().top;
        }})()"#,
        ),
    )
    .as_f64()
    .unwrap();
    br.eval(
        &tile,
        &format!(
            r#"(() => {{
          const t = [...document.querySelectorAll("[data-key]")].find((a) => a.dataset.key == {tile_key:?});
          const row = t.closest(".row");
          const img = new Image();
          img.alt = "slow";
          img.src = "http://127.0.0.1:{slow_port}/slow.svg";
          row.insertBefore(img, row.querySelector(".fs"));
        }})()"#,
        ),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let late = br.eval(
            &tile,
            &format!(
                r#"(() => {{
              const t = [...document.querySelectorAll("[data-key]")].find((a) => a.dataset.key == {tile_key:?});
              const img = [...document.images].find((x) => x.alt === "slow");
              return {{
                loaded: img?.complete && img?.naturalWidth > 0,
                top: t?.getBoundingClientRect().top,
              }};
            }})()"#,
            ),
        );
        if late["loaded"] == json!(true)
            && (late["top"].as_f64().unwrap_or(-1000.0) - before_slow).abs() <= 2.0
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "slow image did not load and settle on the copied-link target within 5s:              before {before_slow}, after {late}"
        );
        sleep(Duration::from_millis(30));
    }

    let store_url = format!(
        "file://{}#part=mobile&loc=en&type=all&to=store-03-de-only.jpg",
        dir.path().join("book/design.html").display()
    );
    let store = br.page(&store_url);
    let store_facts = br.eval(
        &store,
        r#"(() => {
      const t = [...document.querySelectorAll("[data-key]")].find((a) => a.dataset.key === "store-03-de-only.jpg");
      return {
        part: document.querySelector('input[name="part"]:checked').value,
        loc: document.querySelector('input[name="loc"]:checked').value,
        type: document.querySelector('input[name="type"]:checked').value,
        visible: t?.checkVisibility(),
        locale: t?.dataset.l,
        to: new URLSearchParams(location.hash.slice(1)).get("to"),
      };
    })()"#,
    );
    assert_eq!(store_facts["part"], json!("store"));
    assert_eq!(store_facts["loc"], json!("all"));
    assert_eq!(store_facts["type"], json!("all"));
    assert_eq!(store_facts["visible"], json!(true));
    assert_eq!(store_facts["locale"], json!("de"));
    assert_eq!(store_facts["to"], json!("store-03-de-only.jpg"));

    let legacy = br.page(&format!(
        "file://{}#m-home",
        dir.path().join("book/design.html").display()
    ));
    let legacy_facts = br.eval(
        &legacy,
        r#"(() => ({
      part: document.querySelector('input[name="part"]:checked').value,
      visible: document.getElementById("m-home").checkVisibility(),
      to: new URLSearchParams(location.hash.slice(1)).get("to"),
    }))()"#,
    );
    assert_eq!(legacy_facts["part"], json!("mobile"));
    assert_eq!(legacy_facts["visible"], json!(true));
    assert_eq!(legacy_facts["to"], json!("m-home"));

    let fresh = br.open_book(dir.path(), "design.html");
    assert_eq!(br.eval(&fresh, "location.hash"), json!(""));
    let start_y = br
        .eval(&fresh, r#"(() => { window.dispatchEvent(new WheelEvent("wheel")); scrollTo(0, 300); return scrollY; })()"#)
        .as_f64()
        .unwrap();
    let informed = br.eval(
        &fresh,
        r#"(() => {
      const a = document.querySelector(".pm .informed a");
      if (!a) throw new Error("no informed link");
      a.click();
      return {
        target: decodeURIComponent(a.hash.slice(1)),
        part: document.querySelector('input[name="part"]:checked').value,
      };
    })()"#,
    );
    assert_eq!(informed["part"], json!("reference"));
    let ref_target = informed["target"].as_str().unwrap().to_string();
    br.eval(&fresh, "history.back(); true");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let back = br.eval(
            &fresh,
            r#"(() => ({
          part: document.querySelector('input[name="part"]:checked')?.value,
          hash: location.hash,
          y: scrollY,
        }))()"#,
        );
        if back["part"] == json!("mobile")
            && back["hash"].as_str().unwrap_or("x").is_empty()
            && (back["y"].as_f64().unwrap_or(-1000.0) - start_y).abs() <= 4.0
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Back from a fresh book did not restore the original part, hash and scroll: {back}"
        );
        sleep(Duration::from_millis(30));
    }

    let farther_y = br
        .eval(
            &fresh,
            r#"(() => {
          window.dispatchEvent(new WheelEvent("wheel"));
          const y = Math.min(1200, document.documentElement.scrollHeight - innerHeight);
          scrollTo(0, y);
          return scrollY;
        })()"#,
        )
        .as_f64()
        .unwrap();
    assert!(
        farther_y > start_y + 100.0,
        "mobile page could not scroll farther: {farther_y} from {start_y}"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let state_y = br.eval(
            &fresh,
            r#"(() => typeof history.state?.y === "number" ? history.state.y : null)()"#,
        );
        if state_y
            .as_f64()
            .is_some_and(|y| (y - farther_y).abs() <= 4.0)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "settled reader scroll was not stored in history state: {state_y}, want {farther_y}"
        );
        sleep(Duration::from_millis(30));
    }

    br.eval(&fresh, "history.forward(); true");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let forward = br.eval(
            &fresh,
            &format!(
                r#"(() => {{
              const t = [...document.querySelectorAll("[data-key]")].find((a) => a.dataset.key === {ref_target:?});
              return {{
                part: document.querySelector('input[name="part"]:checked')?.value,
                visible: t?.checkVisibility(),
              }};
            }})()"#
            ),
        );
        if forward["part"] == json!("reference") && forward["visible"] == json!(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Forward did not reopen the reference target within 5s: {forward}"
        );
        sleep(Duration::from_millis(30));
    }
    br.eval(&fresh, "history.back(); true");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let back = br.eval(
            &fresh,
            r#"(() => ({
          part: document.querySelector('input[name="part"]:checked')?.value,
          hash: location.hash,
          y: scrollY,
        }))()"#,
        );
        if back["part"] == json!("mobile")
            && back["hash"].as_str().unwrap_or("x").is_empty()
            && (back["y"].as_f64().unwrap_or(-1000.0) - farther_y).abs() <= 4.0
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Back after Forward did not restore the settled scroll place: {back}, want y {farther_y}"
        );
        sleep(Duration::from_millis(30));
    }

    br.eval(&fresh, "history.forward(); true");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let forward = br.eval(
            &fresh,
            &format!(
                r#"(() => {{
              const t = [...document.querySelectorAll("[data-key]")].find((a) => a.dataset.key === {ref_target:?});
              return {{
                part: document.querySelector('input[name="part"]:checked')?.value,
                visible: t?.checkVisibility(),
              }};
            }})()"#
            ),
        );
        if forward["part"] == json!("reference") && forward["visible"] == json!(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "second Forward did not reopen the reference target within 5s: {forward}"
        );
        sleep(Duration::from_millis(30));
    }

    let moved = br.eval(
        &fresh,
        r#"(() => {
      window.dispatchEvent(new WheelEvent("wheel"));
      const before = scrollY;
      scrollTo(0, before + 150);
      return { before, after: scrollY };
    })()"#,
    );
    assert!(
        moved["after"].as_f64().unwrap_or(0.0) - moved["before"].as_f64().unwrap_or(0.0) >= 100.0,
        "reference page could not scroll on by 150: {moved}"
    );
    let stored_y = moved["after"].as_f64().unwrap();
    br.eval(
        &fresh,
        &format!(
            r#"(() => {{
          const f = [...document.querySelectorAll("[data-key]")].find((a) => a.dataset.key === {ref_target:?} && a.checkVisibility());
          const a = f && [...f.querySelectorAll(".usedin a")].find((x) => x.checkVisibility());
          if (!a) throw new Error("no used-in link");
          a.click();
          return true;
        }})()"#
        ),
    );
    br.eval(&fresh, "history.back(); true");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let back = br.eval(
            &fresh,
            r#"(() => ({
          part: document.querySelector('input[name="part"]:checked')?.value,
          y: scrollY,
          to: new URLSearchParams(location.hash.slice(1)).get("to"),
        }))()"#,
        );
        if back["part"] == json!("reference")
            && back["to"].as_str().is_some_and(|x| x == ref_target)
            && (back["y"].as_f64().unwrap_or(-1000.0) - stored_y).abs() <= 4.0
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Back did not prefer the stored scroll place over the target: got {back}, want y {stored_y}"
        );
        sleep(Duration::from_millis(30));
    }

    br.eval(
        &fresh,
        r##"(() => { const a = document.createElement("a"); a.href = "#boards%2Fhome-x%3Dy"; a.textContent = "equals"; document.querySelector(".fb").after(a); a.click(); })()"##,
    );
    let equals = br.eval(
        &fresh,
        r#"(() => {
      const t = [...document.querySelectorAll("[data-key]")].find((a) => a.dataset.key === "boards/home-x=y");
      return {
        part: document.querySelector('input[name="part"]:checked')?.value,
        visible: t?.checkVisibility(),
      };
    })()"#,
    );
    assert_eq!(equals["part"], json!("mobile"));
    assert_eq!(equals["visible"], json!(true));
}

#[test]
fn jump_targets_clear_the_sticky_filter_bar() {
    let _guard = test_lock();
    let dir = mk();
    let s = load(&dir.path().join("appbook.yaml"));
    build(&s, dir.path());
    let mut br = Browser::launch();

    for width in [1440, 1000, 390] {
        let page = br.open_book(dir.path(), "design.html");
        br.set_viewport(&page, width, 800, false);
        let facts = br.eval(
            &page,
            r##"(() => {
              const a = document.querySelector('.pm .informed a');
              if (!a) throw new Error('no informed link');
              const key = decodeURIComponent(a.hash.slice(1));
              a.click();
              const t = [...document.querySelectorAll('[data-key]')].find((x) => x.dataset.key === key && x.checkVisibility());
              if (!t) throw new Error('no visible jump target ' + key);
              const bar = document.querySelector('.fb').getBoundingClientRect();
              const tile = t.getBoundingClientRect();
              return { key, top: tile.top, barBottom: bar.bottom, width: innerWidth };
            })()"##,
        );
        assert_eq!(facts["width"].as_u64().unwrap_or(0), width as u64);
        assert!(
            facts["top"].as_f64().unwrap_or(-1000.0) + 0.5
                >= facts["barBottom"].as_f64().unwrap_or(1000.0),
            "jump target top must clear the filter bar at {width}px: {facts}"
        );
    }
}

#[test]
fn back_inside_one_part_does_not_keep_scrolling_to_the_old_target() {
    let _guard = test_lock();
    let dir = mk();
    let s = load(&dir.path().join("appbook.yaml"));
    build(&s, dir.path());
    let mut br = Browser::launch();
    let page = br.open_book(dir.path(), "design.html");
    br.set_viewport(&page, 1000, 700, false);

    br.eval(
        &page,
        r#"(() => { window.dispatchEvent(new WheelEvent("wheel")); scrollTo(0, 20); return true; })()"#,
    );
    br.eval(
        &page,
        r##"(() => {
          const a = document.querySelector('.pm .nav a[href="#m-home"]');
          if (!a) throw new Error('no same-part section link');
          a.click();
          return true;
        })()"##,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let y = br.eval(&page, "scrollY").as_f64().unwrap_or(0.0);
        if y > 500.0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "same-part jump did not scroll down: y {y}"
        );
        sleep(Duration::from_millis(30));
    }

    br.eval(&page, "history.back(); true");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let y = br.eval(&page, "scrollY").as_f64().unwrap_or(-1000.0);
        if (y - 20.0).abs() <= 4.0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Back did not restore y 20 within 5s: y {y}"
        );
        sleep(Duration::from_millis(30));
    }

    let added = br.eval(
        &page,
        r#"(() => {
          const img = new Image();
          img.alt = 'late picture';
          document.body.append(img);
          img.src = '../assets/favicon.png';
          img.dispatchEvent(new Event('load'));
          return img.isConnected;
        })()"#,
    );
    assert_eq!(added, json!(true), "late picture was not added");
    let y = br.eval(&page, "scrollY").as_f64().unwrap_or(-1000.0);
    assert!(
        (y - 20.0).abs() <= 4.0,
        "a late picture after Back moved the reader to the old target: y {y}"
    );
}

#[test]
fn informed_links_follow_reference_membership_and_collapse_width_variants() {
    let _guard = test_lock();
    let dir = mk();
    for width in [390, 1280] {
        let variant = fs::read_to_string(dir.path().join("boards/home.html"))
            .unwrap()
            .replace("<title>Today", &format!("<title>Today {width}"));
        fs::write(
            dir.path().join(format!("boards/home-{width}.html")),
            variant,
        )
        .unwrap();
    }
    let yaml_path = dir.path().join("appbook.yaml");
    let original = fs::read_to_string(&yaml_path).unwrap();
    let mapped = original.replace(
        "        boards/home: ref/nutrifaux/product/home-plan.png",
        "        boards/home: ref/nutrifaux/product/home-plan.png\n        boards/home-390: ref/nutrifaux/product/home-plan.png\n        boards/home-1280: ref/nutrifaux/product/home-plan.png",
    );
    assert_ne!(mapped, original, "demo beside mapping not found");
    fs::write(&yaml_path, &mapped).unwrap();
    let s = load(&yaml_path);
    build(&s, dir.path());
    let html = fs::read_to_string(dir.path().join("book/design.html")).unwrap();

    let informed: Vec<&str> = html
        .match_indices("<p class=\"xref informed\">")
        .map(|(at, _)| {
            let end = html[at..].find("</p>").unwrap() + at;
            &html[at..end]
        })
        .collect();
    assert_eq!(
        informed.len(),
        3,
        "home and its two width rows: {informed:?}"
    );
    for line in &informed {
        assert_eq!(
            line.matches("<a ").count(),
            1,
            "one linkable capture: {line}"
        );
        assert!(line.contains("NutriFaux · Home Plan"), "{line}");
        assert!(
            line.contains("r-nutrifaux-ref%2Fnutrifaux%2Fproduct%2Fhome-plan.png"),
            "{line}"
        );
        assert!(!line.contains("FitFable · Product Plan"), "{line}");
    }
    assert!(
        html.contains("FitFable · Product Plan"),
        "the loose capture still stands beside the board"
    );
    assert!(
        !html.contains("r-fitfable-inspiration"),
        "no dead link to a capture outside the Reference folders"
    );

    let used: Vec<&str> = html
        .match_indices("<div class=\"xref usedin\">")
        .map(|(at, _)| {
            let end = html[at..].find("</div>").unwrap() + at;
            &html[at..end]
        })
        .collect();
    assert_eq!(used.len(), 1, "one Reference picture has one Used in line");
    assert_eq!(
        used[0].matches("<a ").count(),
        1,
        "width variants collapse to one screen link: {}",
        used[0]
    );
    assert!(
        used[0].contains("href=\"#boards%2Fhome\""),
        "the return link names the base screen row: {}",
        used[0]
    );
    assert!(used[0].contains("Today"), "{}", used[0]);

    let off = mapped.replace("  reference: {}", "  reference: false");
    assert_ne!(off, mapped, "reference setting not found");
    fs::write(&yaml_path, off).unwrap();
    let s = load(&yaml_path);
    build(&s, dir.path());
    let off_html = fs::read_to_string(dir.path().join("book/design.html")).unwrap();
    assert!(
        !off_html.contains("xref informed"),
        "Reference off: no Informed by links"
    );
    assert!(
        off_html.contains("NutriFaux · Home Plan") && off_html.contains("FitFable · Product Plan"),
        "Reference off: the beside captures themselves remain"
    );
}

#[test]
fn informed_by_and_used_in_links_jump_both_ways() {
    let _guard = test_lock();
    let dir = mk();
    let s = load(&dir.path().join("appbook.yaml"));
    build(&s, dir.path());
    let mut br = Browser::launch();
    let page = br.open_book(dir.path(), "design.html");
    br.pick(&page, "part", "mobile");
    let start = br.eval(
        &page,
        r#"(() => {
      const line = document.querySelector(".pm .informed");
      return {
        lines: document.querySelectorAll(".pm .informed").length,
        links: [...(line?.querySelectorAll("a") ?? [])].map((a) => a.textContent),
      };
    })()"#,
    );
    assert_eq!(start["lines"], json!(1));
    assert_eq!(start["links"], json!(["NutriFaux · Home Plan"]));

    br.eval(
        &page,
        r#"document.querySelector(".pm .informed a").click(); true"#,
    );
    let reference_key = "r-nutrifaux-ref/nutrifaux/product/home-plan.png";
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let at = br.eval(
            &page,
            &format!(
                r#"(() => {{
              const t = [...document.querySelectorAll("[data-key]")].find((a) => a.dataset.key == {reference_key:?});
              return {{
                part: document.querySelector('input[name="part"]:checked')?.value,
                visible: t?.checkVisibility(),
                used: t?.querySelector(".usedin a")?.textContent,
              }};
            }})()"#
            ),
        );
        if at["part"] == json!("reference") && at["visible"] == json!(true) {
            assert_eq!(at["used"], json!("Today"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Informed by did not open the Reference capture within 5s: {at}"
        );
        sleep(Duration::from_millis(30));
    }

    br.eval(
        &page,
        &format!(
            r#"(() => {{
          const t = [...document.querySelectorAll("[data-key]")].find((a) => a.dataset.key == {reference_key:?});
          t.querySelector(".usedin a").click();
        }})()"#
        ),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let back = br.eval(
            &page,
            r#"(() => {
          const t = [...document.querySelectorAll("[data-key]")].find((a) => a.dataset.key === "boards/home");
          return {
            part: document.querySelector('input[name="part"]:checked')?.value,
            visible: t?.checkVisibility(),
          };
        })()"#,
        );
        if back["part"] == json!("mobile") && back["visible"] == json!(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Used in did not return to the board within 5s: {back}"
        );
        sleep(Duration::from_millis(30));
    }
}

#[test]
fn design_non_english_locale_uses_variant_and_marks_fallback() {
    let _guard = test_lock();
    let dir = mk();
    let s = load(&dir.path().join("appbook.yaml"));
    build(&s, dir.path());
    let mut br = Browser::launch();
    let page = br.open_book(dir.path(), "design.html");
    br.pick(&page, "part", "mobile");
    br.pick(&page, "loc", "de");
    let seen = br.eval(
        &page,
        r#"(() => Array.from(document.querySelectorAll(".pm figure")).map((f) => ({
      key: f.dataset.key,
      locale: f.dataset.l,
      hidden: f.hidden,
      fallback: f.classList.contains("en-fallback"),
      flow: !!f.closest(".flowrow"),
      caption: f.querySelector("figcaption") ? f.querySelector("figcaption").textContent : "",
    })))()"#,
    );
    let find = |key: &str| {
        seen.as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"].as_str() == Some(key) && f["flow"] == json!(false))
            .unwrap_or_else(|| panic!("no figure {key}"))
            .clone()
    };
    assert_matches(
        &find("boards/paywall"),
        &json!({ "locale": "de", "hidden": false, "fallback": false }),
        "paywall",
    );
    assert_matches(
        &find("boards/home"),
        &json!({ "locale": "en", "hidden": false, "fallback": true }),
        "home",
    );
    let url = br
        .eval(&page, "location.href")
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(url.contains("loc=de"), "url missing loc=de: {url}");
    assert!(
        url.contains("part=mobile"),
        "url missing part=mobile: {url}"
    );
}

#[test]
fn design_web_rows_are_now_target_pairs_with_missing_now_named() {
    let _guard = test_lock();
    let dir = mk();
    let map_file = dir.path().join("web-map.json");
    let mut mapped: J = serde_json::from_str(&fs::read_to_string(&map_file).unwrap()).unwrap();
    mapped.as_array_mut().unwrap().push(json!({
        "now": null,
        "target": "boards/web-home.html",
        "screen": "misc",
        "state": "misc state",
        "width": 1280,
        "note": "unmapped rows fall back to Other",
    }));
    fs::write(&map_file, serde_json::to_string(&mapped).unwrap()).unwrap();
    let s = load(&dir.path().join("appbook.yaml"));
    build(&s, dir.path());
    let mut br = Browser::launch();
    let page = br.open_book(dir.path(), "design.html");
    let rows = br.eval(
        &page,
        r#"(() => Array.from(document.querySelectorAll(".pw .row.prow")).map((r) => ({
      title: r.querySelector("h3") ? r.querySelector("h3").textContent : null,
      labels: Array.from(r.querySelectorAll("figcaption b")).map((b) => b.textContent),
      note: r.querySelector("p") ? r.querySelector("p").textContent : "",
      missingNow: r.textContent.includes("Not on the web yet"),
    })))()"#,
    );
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 4, "web row count");
    assert_matches(
        &rows[0],
        &json!({ "title": "today", "labels": ["Now", "Target"], "note": "wide home" }),
        "row0",
    );
    assert_matches(
        &rows[1],
        &json!({ "title": "today", "labels": ["Now", "Target"], "note": "narrow home" }),
        "row1",
    );
    assert_matches(
        &rows[2],
        &json!({ "title": "accounts", "labels": ["Now", "Target"], "missingNow": true }),
        "row2",
    );
    assert_matches(
        &rows[3],
        &json!({ "title": "misc state", "labels": ["Now", "Target"], "missingNow": true }),
        "row3",
    );
    let other = br.eval(&page, r#"document.querySelectorAll('#w-other').length"#);
    assert_eq!(other, json!(1), "w-other h2 count");
}

#[test]
fn design_store_frames_in_locale_grids_and_reference_groups_by_area() {
    let _guard = test_lock();
    let dir = mk();
    let s = load(&dir.path().join("appbook.yaml"));
    build(&s, dir.path());
    let mut br = Browser::launch();
    let page = br.open_book(dir.path(), "design.html");
    let facts = br.eval(
        &page,
        r#"(() => ({
    storeIds: Array.from(document.querySelectorAll(".pa h2")).map((h) => h.id),
    storeTiles: Array.from(document.querySelectorAll('.pa [data-k="store"]')).map((a) => a.dataset.l),
    navTexts: Array.from(document.querySelectorAll(".pa .nav a")).map((a) => a.textContent),
    refIds: Array.from(document.querySelectorAll(".pr h2")).map((h) => h.id),
    refAreas: Array.from(document.querySelectorAll(".pr h3")).map((h) => h.textContent),
    refFigures: document.querySelectorAll('.pr figure[data-k="ref"]').length,
  }))()"#,
    );
    assert_eq!(facts["storeIds"], json!(["as-en", "as-de"]));
    assert_eq!(facts["navTexts"], json!(["English", "Deutsch"]));
    let tiles = facts["storeTiles"].as_array().unwrap();
    assert_eq!(
        tiles.iter().filter(|l| l.as_str() == Some("en")).count(),
        9,
        "en store tiles"
    );
    assert_eq!(
        tiles.iter().filter(|l| l.as_str() == Some("de")).count(),
        8,
        "de store tiles"
    );
    assert_eq!(
        facts["refIds"],
        json!(["r-nutrifaux", "r-fitfable", "r-platepal"])
    );
    for area in ["Landing", "App Store", "Application"] {
        assert!(
            facts["refAreas"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a.as_str() == Some(area)),
            "refAreas missing {area}"
        );
    }
    assert_eq!(facts["refFigures"], json!(14));

    br.pick(&page, "part", "store");
    br.pick(&page, "loc", "all");
    let visible_shared = br.eval(
        &page,
        r#"document.querySelectorAll('.pa [data-shared]:not([hidden])').length"#,
    );
    assert_eq!(
        visible_shared,
        json!(1),
        "shared store asset duplicated under All"
    );
    br.pick(&page, "loc", "de");
    let visible_nav = br.eval(
        &page,
        r#"(() => Array.from(document.querySelectorAll(".pa .nav a")).filter((a) => !a.hidden).map((a) => a.textContent))()"#,
    );
    assert_eq!(visible_nav, json!(["Deutsch"]));
    let visible_store = br.eval(
        &page,
        r#"(() => ({
      headings: Array.from(document.querySelectorAll(".pa h2.g")).filter((h) => h.checkVisibility()).map((h) => h.textContent),
      locales: [...new Set(Array.from(document.querySelectorAll('.pa [data-k="store"]')).filter((a) => !a.hidden).map((a) => a.dataset.l))],
      compareButtons: Array.from(document.querySelectorAll(".pa .cmpb")).filter((b) => b.checkVisibility()).length,
    }))()"#,
    );
    assert_eq!(visible_store["headings"], json!(["Deutsch"]));
    assert_eq!(visible_store["locales"], json!(["de"]));
    assert_eq!(visible_store["compareButtons"], json!(1));
}

#[test]
fn design_desktop_radio_shows_its_wide_pane() {
    let _guard = test_lock();
    let dir = mk();
    let mut s = load(&dir.path().join("appbook.yaml"));
    set(
        &mut s,
        "parts.desktop",
        yaml("sections:\n  - section: Editor\n    boards: boards/web-home.html\n"),
    );
    build(&s, dir.path());
    let mut br = Browser::launch();
    let page = br.open_book(dir.path(), "design.html");
    let facts = br.eval(&page, DESIGN_FACTS_JS);
    assert_eq!(
        facts["parts"],
        json!([
            "landing",
            "mobile",
            "web",
            "desktop",
            "store",
            "compare",
            "reference",
            "icons",
            "system"
        ])
    );
    assert_matches(
        &facts["panes"]["pd"],
        &json!({ "h2": 1, "kinds": ["board"], "untagged": 0 }),
        "pd",
    );
    br.pick(&page, "part", "desktop");
    let vis = br.eval(
        &page,
        r#"(() => ({
    pd: document.querySelector(".pd").checkVisibility(),
    pm: document.querySelector(".pm").checkVisibility(),
    wb: document.querySelectorAll(".pd figure.wb").length,
  }))()"#,
    );
    assert_eq!(vis["pd"], json!(true), "desktop pane not visible");
    assert_eq!(vis["pm"], json!(false), "mobile pane still visible");
    assert_eq!(vis["wb"], json!(1), "wide board count");
    let url = br
        .eval(&page, "location.href")
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(
        url.contains("part=desktop"),
        "url missing part=desktop: {url}"
    );
}

// "design and compare: no part is wider than the window; a long flow scrolls inside its row"
#[test]
fn no_part_is_wider_than_the_window() {
    let _guard = test_lock();
    let dir = mk();
    let mut s = load(&dir.path().join("appbook.yaml"));
    let flow = "boards/home.html, ".repeat(14);
    set(
        &mut s,
        "parts.mobile.flows",
        yaml(&format!("- title: A long way\n  boards: [{flow}]\n")),
    );
    set(
        &mut s,
        "app.keywords",
        yaml("US: meal planner\nDE: Nahrungsmittelunverträglichkeit\n"),
    );
    let long_url = format!("https://example.com/{}", "unbrokenpathsegment".repeat(6));
    if let Some(first_comp) = s
        .get_mut("competitors")
        .and_then(Value::as_sequence_mut)
        .and_then(|xs| xs.first_mut())
        .and_then(Value::as_mapping_mut)
    {
        first_comp.insert(
            Value::String("sources".into()),
            yaml(&format!("- \"{long_url}\"\n")),
        );
    }
    build(&s, dir.path());
    let mut br = Browser::launch();
    for file in ["design.html", "compare.html"] {
        let page = br.open_book(dir.path(), file);
        for width in [390, 768, 1440] {
            br.rpc(
                "Emulation.setDeviceMetricsOverride",
                json!({ "width": width, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
                Some(&page),
            );
            let wide = br.eval(
                &page,
                r#"(() => {
                    const d = document.documentElement, parts = [...document.querySelectorAll('input[name="part"]')];
                    for (const det of document.querySelectorAll("details.c")) det.open = true;
                    const over = () => d.scrollWidth - d.clientWidth;
                    if (!parts.length) return over() > 0 ? ["page +" + over()] : [];
                    return parts.flatMap((p) => (p.click(), over() > 0 ? [p.value + " +" + over()] : []));
                })()"#,
            );
            assert_eq!(wide, json!([]), "{file} at {width} px");
        }
        if file == "design.html" {
            br.pick(&page, "part", "mobile");
            let scrolls = br.eval(&page, r#"[...document.querySelectorAll(".pm .prow .fs")].some((f) => f.scrollWidth > f.clientWidth + 500)"#);
            assert_eq!(
                scrolls,
                json!(true),
                "the flow is whole and scrolls in its row"
            );

            // At 390 px with Research open, the "At a glance" table scrolls inside .tbl-wrap
            // while keeping every heading word unbroken on one line, and the page does not scroll.
            br.rpc(
                "Emulation.setDeviceMetricsOverride",
                json!({ "width": 390, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
                Some(&page),
            );
            br.pick(&page, "part", "compare");
            let tbl = br.eval(
                &page,
                r#"(() => {
                    for (const det of document.querySelectorAll(".pc details.c")) det.open = true;
                    const wrap = document.querySelector(".pc .tbl-wrap");
                    const ths = [...wrap.querySelectorAll("th")];
                    const broken = [];
                    const singleWordWrapped = [];
                    for (const th of ths) {
                        const text = th.textContent.trim();
                        const node = th.firstChild;
                        if (!node || node.nodeType !== Node.TEXT_NODE) continue;
                        const raw = node.textContent;
                        for (const m of raw.matchAll(/\S+/g)) {
                            const r = document.createRange();
                            r.setStart(node, m.index);
                            r.setEnd(node, m.index + m[0].length);
                            if (r.getClientRects().length > 1) broken.push(m[0]);
                        }
                        if (!/\s/.test(text) && text.length) {
                            const r = document.createRange();
                            r.selectNodeContents(node);
                            if (r.getClientRects().length > 1) singleWordWrapped.push(text);
                        }
                    }
                    return {
                        thCount: ths.length,
                        broken,
                        singleWordWrapped,
                        wrapScrolls: wrap.scrollWidth > wrap.clientWidth,
                        pageOver: document.documentElement.scrollWidth - document.documentElement.clientWidth,
                    };
                })()"#,
            );
            assert!(
                tbl["thCount"].as_u64().unwrap_or(0) >= 3,
                "table headings: {tbl}"
            );
            assert_eq!(
                tbl["broken"],
                json!([]),
                "no heading word may break mid-word: {tbl}"
            );
            assert_eq!(
                tbl["singleWordWrapped"],
                json!([]),
                "single-word headings stay on one line: {tbl}"
            );
            assert_eq!(
                tbl["wrapScrolls"],
                json!(true),
                ".tbl-wrap should scroll sideways at 390 px: {tbl}"
            );
            assert!(
                tbl["pageOver"].as_i64().unwrap_or(1) <= 0,
                "page must not scroll sideways: {tbl}"
            );
        }
    }
}

// rows of one line: short, long and no note, a caption that wraps, a beside picture taller than the tile
#[test]
fn pictures_of_rows_side_by_side_start_on_one_line() {
    let _guard = test_lock();
    let dir = mk();
    let long = "A sentence that says what this screen is for. ".repeat(5);
    for (name, head) in [
        ("line-1", "<title>One</title>".to_string()),
        (
            "line-2",
            format!("<title>Two</title><meta name=\"description\" content=\"{long}\">"),
        ),
        (
            "line-3",
            "<title>A title long enough to need a second line under it</title>".to_string(),
        ),
        (
            "line-4",
            "<title>Four</title><meta name=\"description\" content=\"Short.\">".to_string(),
        ),
    ] {
        fs::write(
            dir.path().join(format!("boards/{name}.html")),
            format!("<!doctype html><head>{head}</head><body></body>"),
        )
        .unwrap();
    }
    for (name, height) in [("low", 100), ("tall", 900)] {
        let svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"200\" height=\"{height}\"/>"
        );
        fs::write(dir.path().join(format!("ref/{name}.svg")), svg).unwrap();
    }
    let mut s = load(&dir.path().join("appbook.yaml"));
    set(
        &mut s,
        "parts.mobile.sections",
        yaml("- section: Lines\n  boards: boards/line-*.html\n"),
    );
    set(
        &mut s,
        "competitors",
        yaml("- name: A competitor whose name is so long that the caption under its picture wraps\n  captures:\n    beside:\n      boards/line-1: ref/low.svg\n- name: Tall\n  captures:\n    beside:\n      boards/line-2: ref/tall.svg\n"),
    );
    build(&s, dir.path());
    let mut br = Browser::launch();
    let page = br.open_book(dir.path(), "design.html");
    br.pick(&page, "part", "mobile");
    for width in [1440, 390] {
        br.rpc(
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": width, "height": 4000, "deviceScaleFactor": 1, "mobile": false }),
            Some(&page),
        );
        sleep(Duration::from_millis(300));
        let facts = br.eval(
            &page,
            r#"(() => {
                const lines = {};
                for (const row of document.querySelectorAll(".pm .grp > .row")) {
                    const box = (x) => x.getBoundingClientRect(), text = [...row.querySelectorAll(":scope > h3, :scope > p")];
                    const pictures = [...row.querySelectorAll(".tn, .sh")].map((x) => Math.round(box(x).top));
                    (lines[Math.round(box(row).top)] ??= []).push({ top: pictures[0], gap: Math.round(pictures[0] - Math.max(...text.map((x) => box(x).bottom))) });
                }
                const one = Object.values(lines), h = (q) => document.querySelector(q)?.offsetHeight ?? 0;
                const cap = [...document.querySelectorAll(".pm figcaption")].find((x) => x.textContent.startsWith("A competitor"));
                return {
                    rows: one.flat().length,
                    longest: Math.max(...one.map((l) => l.length)),
                    uneven: one.filter((l) => new Set(l.map((r) => r.top)).size > 1),
                    holes: one.map((l) => Math.min(...l.map((r) => r.gap))).filter((gap) => gap < 11 || gap > 13),
                    wraps: cap.offsetHeight > 30,
                    tall: h('.pm .sh:has(img[src*="tall"])') > h(".pm .tn"),
                };
            })()"#,
        );
        assert_eq!(facts["rows"], json!(4), "{width} px: {facts}");
        assert_eq!(facts["uneven"], json!([]), "{width} px: {facts}");
        assert_eq!(facts["holes"], json!([]), "{width} px: {facts}");
        assert_eq!(facts["wraps"], json!(true), "{width} px: {facts}");
        assert_eq!(facts["tall"], json!(true), "{width} px: {facts}");
        if width == 1440 {
            assert!(
                facts["longest"].as_u64() > Some(1),
                "rows stand side by side: {facts}"
            );
        }
    }
}

// a click that opens every section measures the rows once, not once per section
#[test]
fn expand_all_levels_the_rows_once() {
    let _guard = test_lock();
    let dir = mk();
    let mut s = load(&dir.path().join("appbook.yaml"));
    let sections: String = (0..12)
        .map(|i| format!("- section: Part {i}\n  boards: boards/home*.html\n"))
        .collect();
    set(&mut s, "parts.mobile.sections", yaml(&sections));
    build(&s, dir.path());
    let mut br = Browser::launch();
    let page = br.open_book(dir.path(), "design.html");
    br.pick(&page, "part", "mobile");
    sleep(Duration::from_millis(300));
    br.eval(
        &page,
        r#"(() => {
            const all = document.querySelectorAll.bind(document);
            window.runs = 0; window.toggles = 0;
            document.querySelectorAll = (q) => (q === ".grp > .row > .fs" && window.runs++, all(q));
            document.addEventListener("toggle", () => window.toggles++, true);
            return true;
        })()"#,
    );
    for button in ["Collapse all", "Expand all"] {
        br.eval(&page, &format!(r#"(() => {{ window.runs = window.toggles = 0; [...document.querySelectorAll(".pm .xa button")].find((b) => b.textContent === "{button}").click(); return true; }})()"#));
        sleep(Duration::from_millis(400));
        let facts = br.eval(&page, "({ runs, toggles })");
        assert!(facts["toggles"].as_u64() >= Some(12), "{button}: {facts}");
        let runs = facts["runs"].as_u64().unwrap();
        // toggle events may fall into two frames
        assert!((1..=2).contains(&runs), "{button}: {facts}");
    }
}

// a desktop picture sets the width of its row, so its title wraps anew once it is there
#[test]
fn a_picture_that_loads_late_keeps_its_line_even() {
    let _guard = test_lock();
    let dir = mk();
    fs::create_dir_all(dir.path().join("desk")).unwrap();
    // a black 480 x 280 bitmap; the browser goes by the content, not by the name
    let mut picture = b"BM".to_vec();
    for n in [
        62 + 60 * 280,
        0,
        62,
        40,
        480,
        280,
        1 | 1 << 16,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0xFFFFFF_u32,
    ] {
        picture.extend(n.to_le_bytes());
    }
    picture.resize(62 + 60 * 280, 0);
    for name in [
        "a",
        "b-window-with-a-name-that-is-long-enough-to-wrap-above-it",
    ] {
        fs::write(dir.path().join(format!("desk/{name}.png")), &picture).unwrap();
    }
    let mut s = load(&dir.path().join("appbook.yaml"));
    set(
        &mut s,
        "parts.desktop",
        yaml("sections:\n  - section: Windows\n    boards: desk/*.png\n"),
    );
    build(&s, dir.path());
    let mut br = Browser::launch();
    let page = br.open_book(dir.path(), "design.html");
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 1440, "height": 2000, "deviceScaleFactor": 1, "mobile": false }),
        Some(&page),
    );
    br.pick(&page, "part", "desktop");
    sleep(Duration::from_millis(400));
    let tops = r#"[...document.querySelectorAll(".pd .grp > .row .sh")].map((x) => Math.round(x.getBoundingClientRect().top - x.closest(".row").getBoundingClientRect().top))"#;
    let loaded = br.eval(&page, tops);
    // take the picture away, as before it has loaded, and level that state
    br.eval(&page, r#"(() => { const i = document.querySelector('.pd img[src*="b-window"]'); window.late = [i, i.src, i.closest(".sh")]; i.remove(); late[2].style.width = "200px"; late[2].parentElement.style.width = "200px"; dispatchEvent(new Event("resize")); return true; })()"#);
    sleep(Duration::from_millis(300));
    let waiting = br.eval(&page, tops);
    assert_ne!(
        waiting, loaded,
        "the title wraps while the picture is not there"
    );
    assert_eq!(waiting[0], waiting[1], "{waiting}");
    br.eval(&page, r#"(() => { const [i, src, sh] = late; sh.style.width = sh.parentElement.style.width = ""; const n = new Image(); n.src = src; sh.append(n); return true; })()"#);
    sleep(Duration::from_millis(300));
    assert_eq!(br.eval(&page, tops), loaded, "level again once it is there");
    assert_eq!(loaded[0], loaded[1], "{loaded}");
}

#[test]
fn skipped_part_renders_neither_radio_nor_pane() {
    let _guard = test_lock();
    let dir = mk();
    let mut s = load(&dir.path().join("appbook.yaml"));
    set(&mut s, "parts.mobile", yaml("{}\n"));
    set(&mut s, "parts.store", yaml("{}\n"));
    set(&mut s, "parts.desktop", yaml("false\n"));
    build(&s, dir.path());
    let mut br = Browser::launch();
    let page = br.open_book(dir.path(), "design.html");
    let facts = br.eval(&page, DESIGN_FACTS_JS);
    assert_eq!(
        facts["parts"],
        json!(["landing", "web", "compare", "reference", "icons", "system"])
    );
    assert!(facts["panes"]["pm"].is_null(), "pm pane should be absent");
    assert!(facts["panes"]["pa"].is_null(), "pa pane should be absent");
}

#[test]
fn one_country_one_locale_no_compare_filter_design_still_filters() {
    let _guard = test_lock();
    let dir = mk();
    let mut s = load(&dir.path().join("appbook.yaml"));
    set(&mut s, "market.countries", yaml("[US]\n"));
    set(&mut s, "market.locales", yaml("[en]\n"));
    build(&s, dir.path());
    let mut br = Browser::launch();
    let d = br.open_book(dir.path(), "design.html");
    let flt = br.eval(&d, r#"document.querySelectorAll(".pc [data-flt]").length"#);
    assert_eq!(
        flt,
        json!(0),
        "compare filter should not render for one country"
    );
    let parts = br.eval(
        &d,
        r#"document.querySelectorAll('input[name="part"]').length"#,
    );
    assert_eq!(parts, json!(8), "part radio count");
    let types = br.eval(
        &d,
        r#"document.querySelectorAll('input[name="type"]').length"#,
    );
    assert!(types.as_u64().unwrap_or(0) > 1, "type radio count {types}");
}

#[test]
fn compare_side_panel_add_remove_move_hide_width_reload_and_unknown_link() {
    let _guard = test_lock();
    let dir = mk();
    let s = load(&dir.path().join("appbook.yaml"));
    build(&s, dir.path());

    let mut br = Browser::launch();
    let design_url = format!("file://{}", dir.path().join("book/design.html").display());
    let page = br.page(&format!("{design_url}#part=compare"));
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
        Some(&page),
    );
    sleep(Duration::from_millis(150));

    let read_panel = r#"(() => {
      const panel = document.getElementById("cmpd");
      const cols = [...panel.querySelectorAll(".cw")].map(c => ({
        set: c.dataset.set,
        title: c.querySelector(".ch b")?.textContent,
        apps: [...c.querySelectorAll(".srow[data-app]")].map(r => r.dataset.app),
        imgs: [...c.querySelectorAll("img")].map(i => ({ src: i.getAttribute("src"), loading: i.getAttribute("loading") })),
      }));
      const checks = [...panel.querySelectorAll("details.apps input[type=checkbox]")].map(i => ({
        slug: i.value,
        checked: i.checked,
      }));
      const edge = panel.querySelector(".edge");
      return {
        hidden: panel.hidden,
        width: Math.round(panel.getBoundingClientRect().width),
        paddingRight: document.body.style.paddingRight,
        overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        edgeVal: edge?.getAttribute("aria-valuenow"),
        cols,
        checks,
        hash: location.hash,
        storageLen: localStorage.length,
      };
    })()"#;

    let initial = br.eval(&page, read_panel);
    assert_eq!(
        initial["hidden"],
        json!(true),
        "panel starts closed: {initial}"
    );
    assert_eq!(initial["overflow"], json!(0), "no overflow closed");

    // Add from Compare Creative sets (US Plate hero) + another country (DE Coach chat) + Store part (store-de)
    br.eval(
        &page,
        r#"document.querySelector('.pc button[data-cmp="us-plate-hero"]').click()"#,
    );
    br.eval(
        &page,
        r#"document.querySelector('.pc button[data-cmp="de-coach-chat"]').click()"#,
    );
    br.pick(&page, "part", "store");
    br.eval(
        &page,
        r#"document.querySelector('.pa button[data-cmp="store-de"]').click()"#,
    );
    br.pick(&page, "part", "compare");

    let added = br.eval(&page, read_panel);
    assert_eq!(added["hidden"], json!(false), "panel opens: {added}");
    assert_eq!(added["storageLen"], json!(0), "never uses localStorage");
    assert!(
        added["overflow"].as_i64().unwrap_or(1) <= 0,
        "no sideways scroll at 1440 px: {added}"
    );
    let cols = added["cols"].as_array().unwrap();
    assert_eq!(cols.len(), 3, "3 sets side by side: {added}");
    assert_eq!(cols[0]["set"], json!("us-plate-hero"));
    assert_eq!(cols[1]["set"], json!("de-coach-chat"));
    assert_eq!(cols[2]["set"], json!("store-de"));
    for col in cols {
        assert_eq!(
            col["apps"],
            json!(["me", "nutrifaux", "fitfable", "platepal"]),
            "own app first then 3 competitors: {col}"
        );
        let imgs = col["imgs"].as_array().unwrap();
        assert!(!imgs.is_empty(), "column has images");
        assert!(
            imgs.iter().all(|i| i["loading"] == json!("lazy")),
            "all panel images load lazily: {col}"
        );
    }
    assert_eq!(
        added["checks"],
        json!([
            { "slug": "me", "checked": true },
            { "slug": "nutrifaux", "checked": true },
            { "slug": "fitfable", "checked": true },
            { "slug": "platepal", "checked": true },
        ])
    );

    // Move own app down once -> order holds for ALL 3 columns
    br.eval(
        &page,
        r#"document.querySelector('#cmpd .cw[data-set="us-plate-hero"] .srow[data-app="me"] .mv-btn.dn').click()"#,
    );
    let moved = br.eval(&page, read_panel);
    for col in moved["cols"].as_array().unwrap() {
        assert_eq!(
            col["apps"],
            json!(["nutrifaux", "me", "fitfable", "platepal"]),
            "order holds across all columns: {col}"
        );
    }
    assert!(moved["hash"]
        .as_str()
        .unwrap_or("")
        .contains("order=nutrifaux,me"));

    // Hide own app + one competitor via Apps checkboxes
    br.eval(
        &page,
        r#"(() => {
          document.querySelector('#cmpd details.apps input[value="me"]').click();
          document.querySelector('#cmpd details.apps input[value="fitfable"]').click();
        })()"#,
    );
    let hidden_apps = br.eval(&page, read_panel);
    for col in hidden_apps["cols"].as_array().unwrap() {
        assert_eq!(
            col["apps"],
            json!(["nutrifaux", "platepal"]),
            "own app and fitfable hidden across all columns: {col}"
        );
    }
    assert!(hidden_apps["hash"]
        .as_str()
        .unwrap_or("")
        .contains("hide=me,fitfable"));

    // Resize via keyboard on handle (ArrowLeft widens)
    let before_w = hidden_apps["width"].as_i64().unwrap();
    br.eval(
        &page,
        r##"(() => {
          const edge = document.querySelector("#cmpd .edge");
          edge.focus();
          edge.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft", shiftKey: true, bubbles: true }));
        })()"##,
    );
    let wider = br.eval(&page, read_panel);
    let wider_w = wider["width"].as_i64().unwrap();
    assert!(
        wider_w > before_w,
        "ArrowLeft widens: before={before_w} wider={wider_w}"
    );
    assert!(
        wider["overflow"].as_i64().unwrap_or(1) <= 0,
        "no overflow after widening: {wider}"
    );
    assert!(wider["hash"]
        .as_str()
        .unwrap_or("")
        .contains(&format!("w={wider_w}")));

    // Resize via pointer drag on handle
    br.eval(
        &page,
        r##"(() => {
          const edge = document.querySelector("#cmpd .edge");
          edge.dispatchEvent(new PointerEvent("pointerdown", { clientX: 800, pointerId: 1, bubbles: true }));
          dispatchEvent(new PointerEvent("pointermove", { clientX: 920, pointerId: 1, bubbles: true }));
          dispatchEvent(new PointerEvent("pointerup", { clientX: 920, pointerId: 1, bubbles: true }));
        })()"##,
    );
    let dragged = br.eval(&page, read_panel);
    assert_eq!(
        dragged["width"],
        json!(520),
        "dragged to 1440-920=520: {dragged}"
    );
    assert!(dragged["hash"].as_str().unwrap_or("").contains("w=520"));

    // Reload from the exact link in a fresh tab -> identical view
    let saved_url = br
        .eval(&page, "location.href")
        .as_str()
        .unwrap()
        .to_string();
    let reloaded_page = br.page(&saved_url);
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
        Some(&reloaded_page),
    );
    sleep(Duration::from_millis(150));
    let reloaded = br.eval(&reloaded_page, read_panel);
    assert_eq!(reloaded["hidden"], json!(false));
    assert_eq!(reloaded["width"], json!(520), "width restored from link");
    assert_eq!(
        reloaded["cols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| &c["set"])
            .collect::<Vec<_>>(),
        vec![
            &json!("us-plate-hero"),
            &json!("de-coach-chat"),
            &json!("store-de")
        ]
    );
    assert_eq!(
        reloaded["cols"][0]["apps"],
        json!(["nutrifaux", "platepal"])
    );

    // Unknown names in the link are ignored
    let noisy = br.page(&format!(
        "{design_url}#part=compare&cmp=unknown-set,us-plate-hero,nope&order=ghost,platepal,me&hide=phantom,fitfable&w=520"
    ));
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
        Some(&noisy),
    );
    sleep(Duration::from_millis(150));
    let noisy_state = br.eval(&noisy, read_panel);
    assert_eq!(noisy_state["hidden"], json!(false));
    assert_eq!(noisy_state["width"], json!(520));
    assert_eq!(noisy_state["cols"].as_array().unwrap().len(), 1);
    assert_eq!(noisy_state["cols"][0]["set"], json!("us-plate-hero"));
    assert_eq!(
        noisy_state["cols"][0]["apps"],
        json!(["platepal", "me", "nutrifaux"])
    );

    // Legacy compare.html#cmp=plate-hero,coach-chat redirects and resolves aliases
    let legacy = br.page(&format!(
        "file://{}#cmp=plate-hero,coach-chat",
        dir.path().join("book/compare.html").display()
    ));
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
        Some(&legacy),
    );
    sleep(Duration::from_millis(150));
    let legacy_state = br.eval(&legacy, read_panel);
    assert_eq!(
        legacy_state["cols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| &c["set"])
            .collect::<Vec<_>>(),
        vec![&json!("us-plate-hero"), &json!("us-coach-chat")]
    );

    // Remove sets with ✕; removing the last one closes the panel and survives reload
    br.eval(
        &legacy,
        r#"document.querySelector('#cmpd .cw[data-set="us-plate-hero"] .cx').click()"#,
    );
    let one_left = br.eval(&legacy, read_panel);
    assert_eq!(one_left["hidden"], json!(false));
    assert_eq!(one_left["cols"].as_array().unwrap().len(), 1);
    br.eval(
        &legacy,
        r#"document.querySelector('#cmpd .cw[data-set="us-coach-chat"] .cx').click()"#,
    );
    let closed = br.eval(&legacy, read_panel);
    assert_eq!(
        closed["hidden"],
        json!(true),
        "last ✕ closes panel: {closed}"
    );
    assert_eq!(closed["paddingRight"], json!(""));
    assert!(!closed["hash"].as_str().unwrap_or("").contains("cmp="));

    let closed_url = br
        .eval(&legacy, "location.href")
        .as_str()
        .unwrap()
        .to_string();
    let after_reload = br.page(&closed_url);
    let reloaded_closed = br.eval(&after_reload, read_panel);
    assert_eq!(
        reloaded_closed["hidden"],
        json!(true),
        "removing the last set stays closed on reload: {reloaded_closed}"
    );

    // An explicit empty #cmp= through compare.html means none (panel stays closed)
    let empty_cmp = br.page(&format!(
        "file://{}#cmp=",
        dir.path().join("book/compare.html").display()
    ));
    let empty_state = br.eval(
        &empty_cmp,
        r##"({ href: location.href, hidden: document.getElementById("cmpd").hidden, cols: document.querySelectorAll("#cmpd .cw").length })"##,
    );
    assert!(
        empty_state["href"]
            .as_str()
            .unwrap_or("")
            .contains("design.html#part=compare&cmp="),
        "empty cmp= preserved through compare.html: {empty_state}"
    );
    assert_eq!(empty_state["hidden"], json!(true));
    assert_eq!(empty_state["cols"], json!(0));
}

#[test]
fn compare_side_panel_phone_width_bar_and_no_sideways_scroll() {
    let _guard = test_lock();
    let dir = mk();
    let s = load(&dir.path().join("appbook.yaml"));
    build(&s, dir.path());

    let mut br = Browser::launch();
    let page = br.page(&format!(
        "file://{}#part=compare",
        dir.path().join("book/design.html").display()
    ));
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 390, "height": 844, "deviceScaleFactor": 1, "mobile": true }),
        Some(&page),
    );
    sleep(Duration::from_millis(150));

    br.eval(
        &page,
        r#"document.querySelector('.pc button[data-cmp="us-plate-hero"]').click()"#,
    );
    br.eval(
        &page,
        r#"document.querySelector('.pc button[data-cmp="us-coach-chat"]').click()"#,
    );

    let bar_state = br.eval(
        &page,
        r#"(() => ({
          barHidden: document.getElementById("cmpbar").hidden,
          barText: document.getElementById("cmpbar").textContent,
          panelHidden: document.getElementById("cmpd").hidden,
          overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        }))()"#,
    );
    assert_eq!(
        bar_state["barHidden"],
        json!(false),
        "bar shown on phone: {bar_state}"
    );
    assert_eq!(bar_state["barText"], json!("Compare (2)"));
    assert_eq!(bar_state["panelHidden"], json!(true));
    assert!(
        bar_state["overflow"].as_i64().unwrap_or(1) <= 0,
        "no overflow at 390 px: {bar_state}"
    );

    // Open full-width panel from bar
    br.eval(&page, r#"document.getElementById("cmpbar").click()"#);
    let open_state = br.eval(
        &page,
        r##"(() => ({
          barHidden: document.getElementById("cmpbar").hidden,
          panelHidden: document.getElementById("cmpd").hidden,
          panelWidth: Math.round(document.getElementById("cmpd").getBoundingClientRect().width),
          cols: document.querySelectorAll("#cmpd .cw").length,
          of: [...document.querySelectorAll("#cmpd .of")].map(x => x.textContent),
          overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        }))()"##,
    );
    assert_eq!(open_state["barHidden"], json!(true));
    assert_eq!(open_state["panelHidden"], json!(false));
    assert_eq!(
        open_state["panelWidth"],
        json!(390),
        "full width on 390 px phone: {open_state}"
    );
    assert_eq!(open_state["cols"], json!(2));
    assert_eq!(open_state["of"], json!(["1 of 2", "2 of 2"]));
    assert!(
        open_state["overflow"].as_i64().unwrap_or(1) <= 0,
        "no overflow with phone sheet open: {open_state}"
    );

    // Back button returns to the bar
    br.eval(
        &page,
        r#"document.querySelector('#cmpd .bar button[aria-label="Back to page"]').click()"#,
    );
    let back_state = br.eval(
        &page,
        r#"({ barHidden: document.getElementById("cmpbar").hidden, panelHidden: document.getElementById("cmpd").hidden })"#,
    );
    assert_eq!(
        back_state,
        json!({ "barHidden": false, "panelHidden": true })
    );
}

#[test]
fn compare_side_panel_review_fixes_anchor_order_focus_fallback_and_top_padding() {
    let _guard = test_lock();
    let dir = mk();
    let s = load(&dir.path().join("appbook.yaml"));
    build(&s, dir.path());

    let mut br = Browser::launch();
    let design_url = format!("file://{}", dir.path().join("book/design.html").display());

    // 1. Adding from an anchor hash (#cc-de) writes the checked part, loc and type; reload keeps Compare.
    let anchored = br.page(&format!("{design_url}#cc-de"));
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
        Some(&anchored),
    );
    sleep(Duration::from_millis(150));
    br.eval(
        &anchored,
        r#"document.querySelector('.pc button[data-cmp="de-coach-chat"]').click()"#,
    );
    let anchored_href = br
        .eval(&anchored, "location.href")
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        anchored_href.contains("part=compare")
            && anchored_href.contains("loc=")
            && anchored_href.contains("type=")
            && anchored_href.contains("cmp=de-coach-chat"),
        "anchor hash add must keep part/loc/type: {anchored_href}"
    );
    let reloaded_anchor = br.page(&anchored_href);
    let anchor_check = br.eval(
        &reloaded_anchor,
        r##"({ part: document.querySelector('input[name="part"]:checked')?.value, sets: [...document.querySelectorAll("#cmpd .cw")].map(c => c.dataset.set) })"##,
    );
    assert_eq!(
        anchor_check,
        json!({ "part": "compare", "sets": ["de-coach-chat"] })
    );

    // Also from empty hash (open design.html -> switch to Store -> add the first store-en size set -> reload keeps Store).
    let plain = br.page(&design_url);
    br.pick(&plain, "part", "store");
    br.eval(
        &plain,
        r#"document.querySelector('.pa button[data-cmp="store-en-180x390"]').click()"#,
    );
    let store_href = br
        .eval(&plain, "location.href")
        .as_str()
        .unwrap()
        .to_string();
    assert!(store_href.contains("part=store") && store_href.contains("cmp=store-en-180x390"));

    // 2. Reordering (buttons AND pointer drag) keeps hidden apps in their original places.
    let order_page = br.page(&format!(
        "{design_url}#part=compare&cmp=us-plate-hero&hide=nutrifaux"
    ));
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
        Some(&order_page),
    );
    sleep(Duration::from_millis(150));
    // Move FitFable down (past PlatePal), then show NutriFaux again -> NutriFaux must stay second.
    br.eval(
        &order_page,
        r#"document.querySelector('#cmpd .srow[data-app="fitfable"] .mv-btn.dn').click()"#,
    );
    br.eval(
        &order_page,
        r#"document.querySelector('#cmpd details.apps input[value="nutrifaux"]').click()"#,
    );
    let after_btn = br.eval(
        &order_page,
        r##"[...document.querySelectorAll("#cmpd .srow[data-app]")].map(r => r.dataset.app)"##,
    );
    assert_eq!(
        after_btn,
        json!(["me", "nutrifaux", "platepal", "fitfable"]),
        "button move must preserve hidden app's slot"
    );

    // Hide NutriFaux again, then pointer-drag FitFable above Me -> NutriFaux still keeps index 1.
    br.eval(
        &order_page,
        r#"document.querySelector('#cmpd details.apps input[value="nutrifaux"]').click()"#,
    );
    br.eval(
        &order_page,
        r##"(() => {
          const src = document.querySelector('#cmpd .srow[data-app="fitfable"]');
          const dst = document.querySelector('#cmpd .srow[data-app="me"]');
          const s = src.getBoundingClientRect();
          const d = dst.getBoundingClientRect();
          src.dispatchEvent(new PointerEvent("pointerdown", { clientX: s.left + 10, clientY: s.top + 10, bubbles: true }));
          dispatchEvent(new PointerEvent("pointermove", { clientX: d.left + 10, clientY: d.top + 4, bubbles: true }));
          dispatchEvent(new PointerEvent("pointerup", { clientX: d.left + 10, clientY: d.top + 4, bubbles: true }));
        })()"##,
    );
    br.eval(
        &order_page,
        r#"document.querySelector('#cmpd details.apps input[value="nutrifaux"]').click()"#,
    );
    let after_drag = br.eval(
        &order_page,
        r##"[...document.querySelectorAll("#cmpd .srow[data-app]")].map(r => r.dataset.app)"##,
    );
    assert_eq!(
        after_drag,
        json!(["fitfable", "nutrifaux", "me", "platepal"]),
        "pointer drag must preserve hidden app's slot"
    );

    // 4. Focus restored on ✕ (next column's ✕, or trigger button when closing) and on Close all;
    // 5. "Search · ..." top line has equal padding above and below.
    let focus_page = br.page(&format!(
        "{design_url}#part=compare&cmp=us-plate-hero,us-coach-chat"
    ));
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
        Some(&focus_page),
    );
    sleep(Duration::from_millis(150));

    let pad = br.eval(
        &focus_page,
        r##"(() => { const st = getComputedStyle(document.querySelector("#cmpd .dev .mk-top")); return { top: st.paddingTop, bottom: st.paddingBottom }; })()"##,
    );
    assert_eq!(
        pad["top"], pad["bottom"],
        "Search header equal vertical padding: {pad}"
    );
    assert_ne!(
        pad["top"],
        json!("0px"),
        "Search header must have top padding: {pad}"
    );

    // Click ✕ on first column -> focus moves to next column's ✕
    br.eval(
        &focus_page,
        r#"document.querySelector('#cmpd .cw[data-set="us-plate-hero"] .cx').click()"#,
    );
    let f1 = br.eval(
        &focus_page,
        r#"({ cls: document.activeElement?.className, set: document.activeElement?.closest(".cw")?.dataset.set })"#,
    );
    assert_eq!(f1, json!({ "cls": "cx", "set": "us-coach-chat" }));

    // Click ✕ on last column -> panel closes and focus returns to that set's + Compare button
    br.eval(
        &focus_page,
        r#"document.querySelector('#cmpd .cw[data-set="us-coach-chat"] .cx').click()"#,
    );
    let f2 = br.eval(
        &focus_page,
        r#"({ tag: document.activeElement?.tagName, cmp: document.activeElement?.dataset?.cmp })"#,
    );
    assert_eq!(f2, json!({ "tag": "BUTTON", "cmp": "us-coach-chat" }));

    // Re-open and click Close all -> focus returns to its + Compare button (never BODY)
    br.eval(
        &focus_page,
        r#"document.querySelector('.pc button[data-cmp="us-plate-hero"]').click()"#,
    );
    br.eval(
        &focus_page,
        r#"document.querySelector('#cmpd .bar button[aria-label="Close compare panel"]').click()"#,
    );
    let f3 = br.eval(
        &focus_page,
        r#"({ tag: document.activeElement?.tagName, cmp: document.activeElement?.dataset?.cmp })"#,
    );
    assert_eq!(f3, json!({ "tag": "BUTTON", "cmp": "us-plate-hero" }));

    // Collapsed section: Collapse all -> ✕ and Close all focus the closed section's <summary>, never BODY
    let collapsed_page = br.page(&format!("{design_url}#part=compare&cmp=de-coach-chat"));
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
        Some(&collapsed_page),
    );
    sleep(Duration::from_millis(150));
    br.eval(
        &collapsed_page,
        r#"Array.from(document.querySelectorAll('.pc button')).find(b => b.textContent === 'Collapse all').click()"#,
    );
    br.eval(
        &collapsed_page,
        r#"document.querySelector('#cmpd .cw[data-set="de-coach-chat"] .cx').click()"#,
    );
    let f_collapsed_x = br.eval(
        &collapsed_page,
        r#"({ tag: document.activeElement?.tagName, containsBtn: !!document.activeElement?.closest("details")?.querySelector('button[data-cmp="de-coach-chat"]') })"#,
    );
    assert_eq!(
        f_collapsed_x,
        json!({ "tag": "SUMMARY", "containsBtn": true }),
        "closing a set whose section is collapsed must focus its closed section summary"
    );

    // Same for Close all while collapsed
    let collapsed_all_page = br.page(&format!("{design_url}#part=compare&cmp=de-coach-chat"));
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
        Some(&collapsed_all_page),
    );
    sleep(Duration::from_millis(150));
    br.eval(
        &collapsed_all_page,
        r#"Array.from(document.querySelectorAll('.pc button')).find(b => b.textContent === 'Collapse all').click()"#,
    );
    br.eval(
        &collapsed_all_page,
        r#"document.querySelector('#cmpd .bar button[aria-label="Close compare panel"]').click()"#,
    );
    let f_collapsed_all = br.eval(
        &collapsed_all_page,
        r#"({ tag: document.activeElement?.tagName, containsBtn: !!document.activeElement?.closest("details")?.querySelector('button[data-cmp="de-coach-chat"]') })"#,
    );
    assert_eq!(
        f_collapsed_all,
        json!({ "tag": "SUMMARY", "containsBtn": true }),
        "Close all when section is collapsed must focus its closed section summary"
    );

    // When the set's pane is hidden (another part active), focus falls back to the checked part radio
    let hidden_pane_page = br.page(&format!("{design_url}#part=landing&cmp=de-coach-chat"));
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": false }),
        Some(&hidden_pane_page),
    );
    sleep(Duration::from_millis(150));
    br.eval(
        &hidden_pane_page,
        r#"document.querySelector('#cmpd .cw[data-set="de-coach-chat"] .cx').click()"#,
    );
    let f_hidden_pane = br.eval(
        &hidden_pane_page,
        r#"({ tag: document.activeElement?.tagName, name: document.activeElement?.name, value: document.activeElement?.value })"#,
    );
    assert_eq!(
        f_hidden_pane,
        json!({ "tag": "INPUT", "name": "part", "value": "landing" }),
        "closing a set from another part must focus the checked part radio"
    );

    // Width from link is preserved in smaller viewports and clamped only for display;
    // explicit resize via key press or drag writes the new width.
    let phone_w = br.page(&format!(
        "{design_url}#part=compare&cmp=us-plate-hero&w=900"
    ));
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 390, "height": 844, "deviceScaleFactor": 1, "mobile": true }),
        Some(&phone_w),
    );
    br.rpc("Page.reload", json!({}), Some(&phone_w));
    sleep(Duration::from_millis(300));
    br.eval(
        &phone_w,
        r#"(() => { document.querySelector('#cmpd details.apps').open = true; document.querySelector('#cmpd details.apps input[value="nutrifaux"]').click(); })()"#,
    );
    let phone_check = br.eval(
        &phone_w,
        r#"({ iw: window.innerWidth, hash: location.hash })"#,
    );
    assert_eq!(phone_check["iw"], json!(390));
    assert!(
        phone_check["hash"].as_str().unwrap().contains("w=900"),
        "phone viewport must not overwrite w=900: {phone_check}"
    );

    let narrow_w = br.page(&format!(
        "{design_url}#part=compare&cmp=us-plate-hero&w=900"
    ));
    br.rpc(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": 1000, "height": 800, "deviceScaleFactor": 1, "mobile": false }),
        Some(&narrow_w),
    );
    br.rpc("Page.reload", json!({}), Some(&narrow_w));
    sleep(Duration::from_millis(300));
    let narrow_state = br.eval(
        &narrow_w,
        r##"(() => {
          const iw = window.innerWidth;
          const displayed = Math.round(document.getElementById("cmpd").getBoundingClientRect().width);
          document.querySelector('#cmpd details.apps input[value="nutrifaux"]').click();
          const hashAfterHide = location.hash;
          document.querySelector("#cmpd .edge").dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
          const hashAfterKey = location.hash;
          const edge = document.querySelector("#cmpd .edge");
          edge.dispatchEvent(new PointerEvent("pointerdown", { clientX: 252, clientY: 100, bubbles: true }));
          dispatchEvent(new PointerEvent("pointermove", { clientX: 500, clientY: 100, bubbles: true }));
          dispatchEvent(new PointerEvent("pointerup", { clientX: 500, clientY: 100, bubbles: true }));
          const hashAfterDrag = location.hash;
          return { iw, displayed, hashAfterHide, hashAfterKey, hashAfterDrag };
        })()"##,
    );
    assert_eq!(narrow_state["iw"], json!(1000));
    assert_eq!(narrow_state["displayed"], json!(780));
    assert!(
        narrow_state["hashAfterHide"]
            .as_str()
            .unwrap()
            .contains("w=900"),
        "narrow desktop hide must preserve link w=900: {narrow_state}"
    );
    assert!(
        narrow_state["hashAfterKey"]
            .as_str()
            .unwrap()
            .contains("w=748"),
        "keyboard resize must write the new width (780 - 32 = 748): {narrow_state}"
    );
    assert!(
        narrow_state["hashAfterDrag"]
            .as_str()
            .unwrap()
            .contains("w=500"),
        "drag resize must write the new width (1000 - 500 = 500): {narrow_state}"
    );

    // 3. Browser check for Store locale fallback title ("Store · Svenska · beside US" and "Store · Deutsch (CH) · beside DE")
    let dir2 = mk();
    for loc in ["sv", "de-CH"] {
        let loc_dir = dir2.path().join("store-frames").join(loc);
        fs::create_dir_all(&loc_dir).unwrap();
        fs::copy(
            dir2.path().join("store-frames/en-US/01-home.jpg"),
            loc_dir.join("01-home.jpg"),
        )
        .unwrap();
    }
    let mut s2 = load(&dir2.path().join("appbook.yaml"));
    set(&mut s2, "market.locales", yaml("[en, de, sv, de-CH]\n"));
    build(&s2, dir2.path());
    let fb_page = br.page(&format!(
        "file://{}#part=store&cmp=store-sv,store-de-ch",
        dir2.path().join("book/design.html").display()
    ));
    let fb_titles = br.eval(
        &fb_page,
        r##"[...document.querySelectorAll('#cmpd .cw .ch b')].map(b => b.textContent)"##,
    );
    assert_eq!(
        fb_titles,
        json!([
            "Store · Svenska · beside US",
            "Store · Deutsch (CH) · beside DE"
        ])
    );
}

#[test]
fn book_without_competitors_redirects_compare_to_design_without_broken_part() {
    let _guard = test_lock();
    let dir = mk();
    let mut s = load(&dir.path().join("appbook.yaml"));
    set(&mut s, "competitors", yaml("[]\n"));
    build(&s, dir.path());
    let mut br = Browser::launch();
    let page = br.open_book(dir.path(), "compare.html");
    let facts = br.eval(
        &page,
        r#"({
          href: location.href,
          parts: Array.from(document.querySelectorAll('input[name="part"]')).map((i) => i.value),
          hasComparePane: !!document.querySelector('.pane.pc'),
        })"#,
    );
    assert!(
        facts["href"]
            .as_str()
            .unwrap_or("")
            .ends_with("design.html"),
        "should land on design.html without #part=compare: {facts}"
    );
    assert!(!facts["parts"]
        .as_array()
        .unwrap()
        .contains(&json!("compare")));
    assert_eq!(facts["hasComparePane"], json!(false));
}

#[test]
fn compare_side_panel_store_cards_switch_address_countries_order_hide_and_responsive() {
    let _guard = test_lock();
    let dir = mk();
    let s = load(&dir.path().join("appbook.yaml"));
    build(&s, dir.path());

    let mut br = Browser::launch();
    let design_url = format!("file://{}", dir.path().join("book/design.html").display());

    // 1. Old address without view= opens Frames as today; switch is shown because mealmark has store_cards
    let page = br.page(&format!(
        "{design_url}#part=compare&cmp=us-plate-hero,de-coach-chat"
    ));
    br.set_viewport(&page, 1440, 900, false);

    let frames_facts = br.eval(
        &page,
        r##"(() => ({
          view: document.getElementById("cmpd").dataset.view,
          buttons: [...document.querySelectorAll("#cmpd .view-sw button")].map(b => ({
            view: b.dataset.view,
            text: b.textContent,
            pressed: b.getAttribute("aria-pressed"),
          })),
          hash: location.hash,
          cols: document.querySelectorAll("#cmpd .cw[data-set]").length,
        }))()"##,
    );
    assert_eq!(frames_facts["view"], json!("frames"));
    assert_eq!(
        frames_facts["buttons"],
        json!([
            { "view": "frames", "text": "Frames", "pressed": "true" },
            { "view": "header", "text": "Header", "pressed": "false" },
            { "view": "search", "text": "Search card", "pressed": "false" },
        ])
    );
    assert!(!frames_facts["hash"]
        .as_str()
        .unwrap_or("")
        .contains("view="));
    assert_eq!(frames_facts["cols"], json!(2));

    // 2. Click Header: address gets view=header; US & DE columns show own cards first, phone in Header,
    //    exact country match vs country-less vs fallback with country tag in caption, http(s) links only
    br.eval(
        &page,
        r#"document.querySelector('#cmpd .view-sw button[data-view="header"]').click()"#,
    );
    let header_facts = br.eval(
        &page,
        r##"(() => {
          const cols = [...document.querySelectorAll("#cmpd .cw[data-cc]")].map(c => ({
            cc: c.dataset.cc,
            title: c.querySelector(".ch b")?.textContent,
            rows: [...c.querySelectorAll(".srow[data-app]")].map(r => ({
              app: r.dataset.app,
              cards: [...r.querySelectorAll("figure.scard")].map(f => ({
                kind: f.dataset.kind,
                img: f.querySelector("img")?.getAttribute("src") ?? null,
                empty: f.querySelector(".card-empty")?.textContent ?? null,
                tags: [...f.querySelectorAll(".card-tag")].map(t => t.textContent),
                medium: f.querySelector(".card-medium")?.textContent ?? null,
                date: f.querySelector(".card-date")?.textContent ?? null,
                srcLink: f.querySelector("a.card-src")?.getAttribute("href") ?? null,
                srcText: f.querySelector(".card-src")?.textContent ?? null,
                note: f.querySelector(".card-note")?.textContent ?? null,
              })),
              uncollected: r.querySelector(".card-empty.is-uncollected")?.textContent ?? null,
            })),
          }));
          return {
            view: document.getElementById("cmpd").dataset.view,
            hash: location.hash,
            cols,
          };
        })()"##,
    );
    assert_eq!(header_facts["view"], json!("header"));
    assert!(header_facts["hash"]
        .as_str()
        .unwrap_or("")
        .contains("view=header"));
    let hcols = header_facts["cols"].as_array().unwrap();
    assert_eq!(hcols.len(), 2);
    assert_eq!(hcols[0]["cc"], json!("us"));
    assert_eq!(hcols[1]["cc"], json!("de"));

    let us_rows = hcols[0]["rows"].as_array().unwrap();
    assert_eq!(
        us_rows
            .iter()
            .map(|r| r["app"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["me", "nutrifaux", "fitfable", "platepal"]
    );
    // Mealmark (country-less): shown in US with no country badge
    assert_eq!(
        us_rows[0]["cards"][0]["img"],
        json!("../store-cards/mealmark-header.svg")
    );
    assert_eq!(us_rows[0]["cards"][0]["tags"], json!([]));
    assert_eq!(us_rows[0]["cards"][0]["medium"], json!("picture"));
    assert_eq!(us_rows[0]["cards"][0]["date"], json!("2026-04-10"));
    assert_eq!(us_rows[0]["cards"][0]["srcLink"], json!(null));
    assert_eq!(
        us_rows[0]["cards"][0]["srcText"],
        json!("mock product page")
    );
    // NutriFaux US: exact US match, http(s) source is a link, no country badge
    assert_eq!(
        us_rows[1]["cards"][0]["img"],
        json!("../store-cards/nutrifaux-header-us.svg")
    );
    assert_eq!(us_rows[1]["cards"][0]["tags"], json!([]));
    assert_eq!(
        us_rows[1]["cards"][0]["srcLink"],
        json!("https://www.nutrifaux.example/store-us")
    );
    // FitFable US: kind=phone shown in Header view, no country badge in US
    assert_eq!(us_rows[2]["cards"][0]["kind"], json!("phone"));
    assert_eq!(
        us_rows[2]["cards"][0]["img"],
        json!("../store-cards/fitfable-phone.svg")
    );
    assert_eq!(us_rows[2]["cards"][0]["tags"], json!(["phone"]));
    // PlatePal: no store_cards -> "not collected"
    assert_eq!(us_rows[3]["uncollected"], json!("not collected"));

    let de_rows = hcols[1]["rows"].as_array().unwrap();
    // NutriFaux DE: exact DE match
    assert_eq!(
        de_rows[1]["cards"][0]["img"],
        json!("../store-cards/nutrifaux-header-de.svg")
    );
    assert_eq!(de_rows[1]["cards"][0]["tags"], json!([]));
    // FitFable in DE: no DE card, no country-less card -> falls back to US card WITH "US" in caption
    assert_eq!(
        de_rows[2]["cards"][0]["img"],
        json!("../store-cards/fitfable-phone.svg")
    );
    assert_eq!(de_rows[2]["cards"][0]["tags"], json!(["phone", "US"]));

    // 3. Click Search card: address gets view=search; FitFable reads "none" and PlatePal reads "not collected"
    br.eval(
        &page,
        r#"document.querySelector('#cmpd .view-sw button[data-view="search"]').click()"#,
    );
    let search_facts = br.eval(
        &page,
        r##"(() => ({
          view: document.getElementById("cmpd").dataset.view,
          hash: location.hash,
          usApps: [...document.querySelectorAll('#cmpd .cw[data-cc="us"] .srow[data-app]')].map(r => ({
            app: r.dataset.app,
            img: r.querySelector("figure.scard img")?.getAttribute("src") ?? null,
            noneText: r.querySelector("figure.scard.is-none .card-empty")?.textContent ?? null,
            uncollected: r.querySelector(".card-empty.is-uncollected")?.textContent ?? null,
          })),
        }))()"##,
    );
    assert_eq!(search_facts["view"], json!("search"));
    assert!(search_facts["hash"]
        .as_str()
        .unwrap_or("")
        .contains("view=search"));
    assert_eq!(
        search_facts["usApps"],
        json!([
            { "app": "me", "img": "../store-cards/mealmark-search.svg", "noneText": null, "uncollected": null },
            { "app": "nutrifaux", "img": "../store-cards/nutrifaux-search.svg", "noneText": null, "uncollected": null },
            { "app": "fitfable", "img": null, "noneText": "none", "uncollected": null },
            { "app": "platepal", "img": null, "noneText": null, "uncollected": "not collected" },
        ])
    );

    // 4. Order and hiding work in Search card and carry across to Header and Frames + reload
    br.eval(
        &page,
        r#"document.querySelector('#cmpd .cw[data-cc="us"] .srow[data-app="me"] .mv-btn.dn').click()"#,
    );
    br.eval(
        &page,
        r#"document.querySelector('#cmpd details.apps input[value="platepal"]').click()"#,
    );
    let saved_href = br
        .eval(&page, "location.href")
        .as_str()
        .unwrap()
        .to_string();
    let reloaded = br.page(&saved_href);
    let rel_facts = br.eval(
        &reloaded,
        r##"({
          view: document.getElementById("cmpd").dataset.view,
          usApps: [...document.querySelectorAll('#cmpd .cw[data-cc="us"] .srow[data-app]')].map(r => r.dataset.app),
          deApps: [...document.querySelectorAll('#cmpd .cw[data-cc="de"] .srow[data-app]')].map(r => r.dataset.app),
        })"##,
    );
    assert_eq!(rel_facts["view"], json!("search"));
    assert_eq!(rel_facts["usApps"], json!(["nutrifaux", "me", "fitfable"]));
    assert_eq!(rel_facts["deApps"], json!(["nutrifaux", "me", "fitfable"]));

    // 5. Unknown view in address falls back to Frames; compare.html redirect preserves view=header
    let bogus = br.page(&format!(
        "{design_url}#part=compare&cmp=us-plate-hero&view=unknown-mode"
    ));
    assert_eq!(
        br.eval(&bogus, r#"document.getElementById("cmpd").dataset.view"#),
        json!("frames")
    );
    let via_compare = br.page(&format!(
        "file://{}#cmp=plate-hero&view=header",
        dir.path().join("book/compare.html").display()
    ));
    assert_eq!(
        br.eval(
            &via_compare,
            r#"document.getElementById("cmpd").dataset.view"#
        ),
        json!("header")
    );

    // 6. GB column falls back to all other countries' headers with their country tags in caption
    let gb_page = br.page(&format!(
        "{design_url}#part=compare&cmp=gb-plate-hero&view=header"
    ));
    let gb_nf_tags = br.eval(
        &gb_page,
        r##"[...document.querySelectorAll('#cmpd .cw[data-cc="gb"] .srow[data-app="nutrifaux"] .card-cc')].map(x => x.textContent)"##,
    );
    assert_eq!(gb_nf_tags, json!(["US", "DE"]));

    // 7. 1440 and 390 px, light and dark: nothing cut, no sideways scrolling of the page
    for scheme in ["light", "dark"] {
        br.rpc(
            "Emulation.setEmulatedMedia",
            json!({ "features": [{ "name": "prefers-color-scheme", "value": scheme }] }),
            Some(&page),
        );
        for (width, height, mobile) in [(1440, 900, false), (390, 844, true)] {
            br.set_viewport(&page, width, height, mobile);
            for view in ["header", "search", "frames"] {
                br.eval(
                    &page,
                    &format!(
                        r##"(() => {{
                          const bar = document.getElementById("cmpbar");
                          if (!bar.hidden) bar.click();
                          document.querySelector('#cmpd .view-sw button[data-view="{view}"]')?.click();
                        }})()"##
                    ),
                );
                if view != "frames" {
                    br.wait_for_card_images(&page, &format!("{width}px {scheme} {view}"));
                }
                let layout = br.eval(
                    &page,
                    r##"(() => {
                      const panel = document.getElementById("cmpd");
                      const pBox = panel.getBoundingClientRect();
                      const pageOver = document.documentElement.scrollWidth - document.documentElement.clientWidth;
                      const cutCards = [];
                      const narrowCaps = [];
                      for (const col of panel.querySelectorAll(".cw[data-cc]")) {
                        const dev = col.querySelector(".dev.cards");
                        const cBox = dev.getBoundingClientRect();
                        if (dev.scrollWidth > dev.clientWidth + 1) {
                          cutCards.push({ kind: "dev-overflow", cc: col.dataset.cc, sw: dev.scrollWidth, cw: dev.clientWidth });
                        }
                        for (const card of col.querySelectorAll(".srow.card-row .scard")) {
                          const b = card.getBoundingClientRect();
                          if (b.width <= 0 || b.height <= 0 || b.left < cBox.left - 1 || b.right > cBox.right + 1) {
                            cutCards.push({ kind: "card", w: b.width, h: b.height, l: b.left, r: b.right, cl: cBox.left, cr: cBox.right });
                          }
                          const img = card.querySelector(".card-media img");
                          if (img) {
                            const ib = img.getBoundingClientRect();
                            if (ib.width <= 0 || ib.height <= 0 || ib.left < cBox.left - 1 || ib.right > cBox.right + 1) {
                              cutCards.push({ kind: "img", w: ib.width, h: ib.height, l: ib.left, r: ib.right, cl: cBox.left, cr: cBox.right });
                            }
                          }
                          const cap = card.querySelector(".card-cap");
                          if (cap) {
                            const cb = cap.getBoundingClientRect();
                            if (cb.width <= 0 || cb.height <= 0 || cb.left < cBox.left - 1 || cb.right > cBox.right + 1 || cap.scrollWidth > cap.clientWidth + 1) {
                              cutCards.push({ kind: "cap", w: cb.width, h: cb.height, l: cb.left, r: cb.right, cl: cBox.left, cr: cBox.right, sw: cap.scrollWidth, cw: cap.clientWidth });
                            }
                            if (cb.width < b.width - 2) {
                              narrowCaps.push({ capW: Math.round(cb.width), cardW: Math.round(b.width) });
                            }
                          }
                        }
                      }
                      return { pageOver, cutCards, narrowCaps, panelW: Math.round(pBox.width) };
                    })()"##,
                );
                assert!(
                    layout["pageOver"].as_i64().unwrap_or(1) <= 0,
                    "page overflow at {width}px {scheme} {view}: {layout}"
                );
                assert_eq!(
                    layout["cutCards"],
                    json!([]),
                    "cut/clipped card, image, or caption at {width}px {scheme} {view}: {layout}"
                );
                assert_eq!(
                    layout["narrowCaps"],
                    json!([]),
                    "caption must use full card width at {width}px {scheme} {view}: {layout}"
                );
            }
        }
    }

    // 8. Book with NO store_cards anywhere: switch is NOT shown, view=header still opens Frames
    let dir_plain = mk();
    let mut s_plain = load(&dir_plain.path().join("appbook.yaml"));
    if let Some(store) = s_plain
        .get_mut("app")
        .and_then(Value::as_mapping_mut)
        .and_then(|m| m.get_mut(Value::String("store".into())))
        .and_then(Value::as_mapping_mut)
    {
        store.remove(Value::String("cards".into()));
    }
    if let Some(comps) = s_plain
        .get_mut("competitors")
        .and_then(Value::as_sequence_mut)
    {
        for c in comps {
            if let Some(m) = c.as_mapping_mut() {
                m.remove(Value::String("store_cards".into()));
            }
        }
    }
    build(&s_plain, dir_plain.path());
    let plain_page = br.page(&format!(
        "file://{}#part=compare&cmp=us-plate-hero&view=header",
        dir_plain.path().join("book/design.html").display()
    ));
    let plain_facts = br.eval(
        &plain_page,
        r##"({
          switchCount: document.querySelectorAll("#cmpd .view-sw").length,
          frameCols: document.querySelectorAll("#cmpd .cw[data-set]").length,
          cardCols: document.querySelectorAll("#cmpd .cw[data-cc]").length,
        })"##,
    );
    assert_eq!(
        plain_facts,
        json!({ "switchCount": 0, "frameCols": 1, "cardCols": 0 }),
        "no store_cards anywhere must hide switch and stay in Frames"
    );

    // 9. Missing file on disk renders a clean placeholder without broken <img> and without breaking the page
    let dir_miss = mk();
    let mut s_miss = load(&dir_miss.path().join("appbook.yaml"));
    if let Some(comps) = s_miss
        .get_mut("competitors")
        .and_then(Value::as_sequence_mut)
    {
        if let Some(m) = comps[2].as_mapping_mut() {
            m.insert(
                Value::String("store_cards".into()),
                yaml("- kind: header\n  file: store-cards/not-there.png\n  medium: picture\n  source: javascript:alert(1)\n"),
            );
        }
    }
    build(&s_miss, dir_miss.path());
    let miss_page = br.page(&format!(
        "file://{}#part=compare&cmp=us-plate-hero&view=header",
        dir_miss.path().join("book/design.html").display()
    ));
    let miss_facts = br.eval(
        &miss_page,
        r##"(() => {
          const row = document.querySelector('#cmpd .cw[data-cc="us"] .srow[data-app="platepal"]');
          return {
            imgs: row.querySelectorAll("figure.scard img").length,
            missingText: row.querySelector("figure.scard.is-missing .card-empty")?.textContent ?? null,
            srcLinks: row.querySelectorAll("a.card-src").length,
            srcText: row.querySelector(".card-src")?.textContent ?? null,
          };
        })()"##,
    );
    assert_eq!(
        miss_facts,
        json!({
            "imgs": 0,
            "missingText": "missing file: store-cards/not-there.png",
            "srcLinks": 0,
            "srcText": "javascript:alert(1)",
        })
    );
}

#[test]
fn compare_card_views_show_all_card_competitors_not_sold_fallback_and_country_close() {
    let _guard = test_lock();
    let dir = mk();
    let root = dir.path();

    // 8 store competitors (Rival marked not_sold in DE, plus C1..C7) all with a header card,
    // plus an off-store card-only competitor (OffStore) with a search card.
    let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"320\" height=\"180\"><rect width=\"320\" height=\"180\" fill=\"#eee\"/></svg>";
    fs::create_dir_all(root.join("cards")).unwrap();
    fs::write(root.join("cards/rival-us.svg"), svg).unwrap();
    fs::write(root.join("cards/generic.svg"), svg).unwrap();

    let write_meta = |slug_name: &str,
                      cc: &str,
                      id: usize,
                      name: &str,
                      ratings: u64,
                      not_sold: bool| {
        let p = root.join(format!("store/{slug_name}/{cc}"));
        fs::create_dir_all(&p).unwrap();
        let body = if not_sold {
            format!(r#"{{"id":"{id}","name":"{name}","screenshots":[],"not_sold":true}}"#)
        } else {
            format!(
                r#"{{"id":"{id}","name":"{name}","seller":"{name} Co","price":"Free","rating":4.5,"ratings":{ratings},"genre":"Health","screenshots":[]}}"#
            )
        };
        fs::write(p.join("meta.json"), body).unwrap();
    };

    write_meta("rival", "us", 100001, "Rival", 900, false);
    write_meta("rival", "de", 100001, "Rival", 0, true);
    let mut comps_yaml = String::from(
        "  - name: Rival\n    app_store_id: '100001'\n    store_cards:\n      - kind: header\n        file: cards/rival-us.svg\n        medium: picture\n        country: US\n",
    );
    for i in 1..=7 {
        let name = format!("C{i}");
        let sl = format!("c{i}");
        let ratings = (800 - i * 50) as u64;
        write_meta(&sl, "us", 100001 + i, &name, ratings, false);
        write_meta(&sl, "de", 100001 + i, &name, ratings, false);
        comps_yaml.push_str(&format!(
            "  - name: {name}\n    app_store_id: '{}'\n    store_cards:\n      - kind: header\n        file: cards/generic.svg\n        medium: picture\n",
            100001 + i
        ));
    }
    comps_yaml.push_str(
        "  - name: OffStore\n    app_store_id: ''\n    store_cards:\n      - kind: search\n        file: null\n        medium: checked\n",
    );

    let mut s = load(&root.join("appbook.yaml"));
    set(&mut s, "market.countries", yaml("[US, DE]\n"));
    set(&mut s, "competitors", yaml(&comps_yaml));
    build(&s, root);

    let mut br = Browser::launch();
    let design_url = format!("file://{}", root.join("book/design.html").display());
    // Open two US sets + one DE set in Header view.
    let page = br.page(&format!(
        "{design_url}#part=compare&cmp=us-plate-hero,us-coach-chat,de-coach-chat&view=header"
    ));
    br.set_viewport(&page, 1440, 900, false);
    br.wait_for_card_images(&page, "8-comp 1440 header");

    let facts = br.eval(
        &page,
        r##"(() => ({
          usApps: [...document.querySelectorAll('#cmpd .cw[data-cc="us"] .srow[data-app]')].map(r => r.dataset.app),
          deApps: [...document.querySelectorAll('#cmpd .cw[data-cc="de"] .srow[data-app]')].map(r => r.dataset.app),
          appsList: [...document.querySelectorAll('#cmpd details.apps input[type=checkbox]')].map(i => i.value),
          deRivalImg: document.querySelector('#cmpd .cw[data-cc="de"] .srow[data-app="rival"] figure.scard img')?.getAttribute("src") ?? null,
          deRivalCc: document.querySelector('#cmpd .cw[data-cc="de"] .srow[data-app="rival"] .card-cc')?.textContent ?? null,
          usSetNames: document.querySelector('#cmpd .cw[data-cc="us"] .ch-sets')?.textContent ?? null,
          deSetNames: document.querySelector('#cmpd .cw[data-cc="de"] .ch-sets')?.textContent ?? null,
          offNote: document.querySelector('.pc .mk-off')?.textContent ?? "",
        }))()"##,
    );
    let expected_all = json!(["me", "rival", "c1", "c2", "c3", "c4", "c5", "c6", "c7", "offstore"]);
    assert_eq!(
        facts["usApps"], expected_all,
        "US Header column must list own app + all 8 header competitors + OffStore"
    );
    assert_eq!(
        facts["deApps"], expected_all,
        "DE Header column must list own app + all 8 header competitors (including not_sold Rival) + OffStore"
    );
    assert_eq!(
        facts["appsList"], expected_all,
        "Apps checklist in Header view must offer the same apps"
    );
    assert_eq!(
        facts["deRivalImg"],
        json!("../cards/rival-us.svg"),
        "not_sold Rival must show its US header card in DE"
    );
    assert_eq!(
        facts["deRivalCc"],
        json!("US"),
        "Rival's fallback US card in DE must show US in caption"
    );
    assert_eq!(facts["usSetNames"], json!("Plate hero · Coach chat"));
    assert_eq!(facts["deSetNames"], json!("Coach chat"));
    assert!(
        facts["offNote"].as_str().unwrap_or("").contains("OffStore"),
        "OffStore must stay in Not on the App Store note: {}",
        facts["offNote"]
    );

    // Hide c7 and move c6 up in Header -> switch to Frames -> reorder in Frames -> back to Header:
    // Frames keeps only its 4 competitors per country, and returning to Header keeps c6/c7 order & hide!
    br.eval(
        &page,
        r#"(() => {
          document.querySelector('#cmpd details.apps input[value="c7"]').click();
          document.querySelector('#cmpd .cw[data-cc="us"] .srow[data-app="c6"] .mv-btn.up').click();
          document.querySelector('#cmpd .view-sw button[data-view="frames"]').click();
        })()"#,
    );
    let frames_check = br.eval(
        &page,
        r##"({
          usFramesApps: [...document.querySelectorAll('#cmpd .cw[data-set="us-plate-hero"] .srow[data-app]')].map(r => r.dataset.app),
          deFramesApps: [...document.querySelectorAll('#cmpd .cw[data-set="de-coach-chat"] .srow[data-app]')].map(r => r.dataset.app),
          appsList: [...document.querySelectorAll('#cmpd details.apps input[type=checkbox]')].map(i => i.value),
        })"##,
    );
    assert_eq!(
        frames_check["usFramesApps"],
        json!(["me", "rival", "c1", "c2", "c3"])
    );
    assert_eq!(
        frames_check["deFramesApps"],
        json!(["me", "c1", "c2", "c3", "c4"])
    );
    assert_eq!(
        frames_check["appsList"],
        json!(["me", "rival", "c1", "c2", "c3", "c4"])
    );

    // Move me down in Frames, then return to Header: c6 must still precede c5, and c7 must stay hidden!
    br.eval(
        &page,
        r#"(() => {
          document.querySelector('#cmpd .cw[data-set="us-plate-hero"] .srow[data-app="me"] .mv-btn.dn').click();
          document.querySelector('#cmpd .view-sw button[data-view="header"]').click();
        })()"#,
    );
    let back_to_header = br.eval(
        &page,
        r##"({
          usApps: [...document.querySelectorAll('#cmpd .cw[data-cc="us"] .srow[data-app]')].map(r => r.dataset.app),
          c7Checked: document.querySelector('#cmpd details.apps input[value="c7"]')?.checked,
        })"##,
    );
    assert_eq!(
        back_to_header["usApps"],
        json!(["rival", "me", "c1", "c2", "c3", "c4", "c6", "c5", "offstore"]),
        "reordering in Frames must not lose card-only / 5th-8th apps or their order"
    );
    assert_eq!(back_to_header["c7Checked"], json!(false));

    // Close button on US country column removes BOTH US sets (us-plate-hero and us-coach-chat), leaving DE open
    br.eval(
        &page,
        r#"document.querySelector('#cmpd .cw[data-cc="us"] .cx').click()"#,
    );
    let after_us_close = br.eval(
        &page,
        r##"({
          cols: [...document.querySelectorAll('#cmpd .cw[data-cc]')].map(c => c.dataset.cc),
          hash: location.hash,
          focusedCc: document.activeElement?.closest(".cw")?.dataset.cc ?? null,
        })"##,
    );
    assert_eq!(after_us_close["cols"], json!(["de"]));
    assert!(
        after_us_close["hash"]
            .as_str()
            .unwrap_or("")
            .contains("cmp=de-coach-chat")
            && !after_us_close["hash"]
                .as_str()
                .unwrap_or("")
                .contains("us-plate-hero")
            && !after_us_close["hash"]
                .as_str()
                .unwrap_or("")
                .contains("us-coach-chat"),
        "closing US column must remove all US sets from hash: {after_us_close}"
    );
    assert_eq!(after_us_close["focusedCc"], json!("de"));

    // Closing the last country column closes the panel and restores focus to its trigger button
    br.eval(
        &page,
        r#"document.querySelector('#cmpd .cw[data-cc="de"] .cx').click()"#,
    );
    let after_last_close = br.eval(
        &page,
        r#"({
          hidden: document.getElementById("cmpd").hidden,
          activeTag: document.activeElement?.tagName,
          activeCmp: document.activeElement?.dataset?.cmp ?? null,
        })"#,
    );
    assert_eq!(
        after_last_close,
        json!({ "hidden": true, "activeTag": "BUTTON", "activeCmp": "de-coach-chat" })
    );

    // Card views size the panel by the number of country columns (3 US sets -> 1 country column = 340 px, not 760 px)
    let sized = br.page(&format!(
        "{design_url}#part=compare&cmp=us-plate-hero,us-coach-chat,store-en-180x390"
    ));
    br.set_viewport(&sized, 1440, 900, false);
    let frames_w = br
        .eval(
            &sized,
            r#"Math.round(document.getElementById("cmpd").getBoundingClientRect().width)"#,
        )
        .as_i64()
        .unwrap();
    assert_eq!(frames_w, 760, "3 sets in Frames size panel to 760 px");
    br.eval(
        &sized,
        r#"document.querySelector('#cmpd .view-sw button[data-view="header"]').click()"#,
    );
    br.wait_for_card_images(&sized, "3-us-sets header width");
    let header_w = br
        .eval(
            &sized,
            r#"Math.round(document.getElementById("cmpd").getBoundingClientRect().width)"#,
        )
        .as_i64()
        .unwrap();
    assert_eq!(
        header_w, 340,
        "3 sets of one country in Header must size panel for 1 country column (340 px), not 3 sets"
    );
    br.eval(
        &sized,
        r#"document.querySelector('#cmpd .view-sw button[data-view="frames"]').click()"#,
    );
    let back_frames_w = br
        .eval(
            &sized,
            r#"Math.round(document.getElementById("cmpd").getBoundingClientRect().width)"#,
        )
        .as_i64()
        .unwrap();
    assert_eq!(back_frames_w, 760, "returning to Frames restores 760 px");
}

#[test]
fn compare_panel_default_order_follows_primary_country_without_store_cards() {
    let _guard = test_lock();
    let dir = mk();
    let root = dir.path();

    let write_meta = |slug_name: &str,
                      cc: &str,
                      id: usize,
                      name: &str,
                      ratings: u64,
                      not_sold: bool| {
        let p = root.join(format!("store/{slug_name}/{cc}"));
        fs::create_dir_all(&p).unwrap();
        let body = if not_sold {
            format!(r#"{{"id":"{id}","name":"{name}","screenshots":[],"not_sold":true}}"#)
        } else {
            format!(
                r#"{{"id":"{id}","name":"{name}","seller":"{name} Co","price":"Free","rating":4.5,"ratings":{ratings},"genre":"Health","screenshots":[]}}"#
            )
        };
        fs::write(p.join("meta.json"), body).unwrap();
    };

    // No store_cards anywhere; US is primary, DE sorts alphabetically before US; Rival is top in US and not_sold in DE.
    write_meta("rival", "us", 100001, "Rival", 900, false);
    write_meta("rival", "de", 100001, "Rival", 0, true);
    let mut comps_yaml = String::from("  - name: Rival\n    app_store_id: '100001'\n");
    for i in 1..=4 {
        let name = format!("C{i}");
        let sl = format!("c{i}");
        let ratings = (800 - i * 50) as u64;
        write_meta(&sl, "us", 100001 + i, &name, ratings, false);
        write_meta(&sl, "de", 100001 + i, &name, ratings, false);
        comps_yaml.push_str(&format!(
            "  - name: {name}\n    app_store_id: '{}'\n",
            100001 + i
        ));
    }

    let mut s = load(&root.join("appbook.yaml"));
    if let Some(store) = s
        .get_mut("app")
        .and_then(Value::as_mapping_mut)
        .and_then(|m| m.get_mut(Value::String("store".into())))
        .and_then(Value::as_mapping_mut)
    {
        store.remove(Value::String("cards".into()));
    }
    set(&mut s, "market.countries", yaml("[US, DE]\n"));
    set(&mut s, "competitors", yaml(&comps_yaml));
    build(&s, root);

    let mut br = Browser::launch();
    let page = br.page(&format!(
        "file://{}#part=compare&cmp=us-plate-hero&view=frames",
        root.join("book/design.html").display()
    ));
    br.set_viewport(&page, 1440, 900, false);

    let facts = br.eval(
        &page,
        r##"({
          switchCount: document.querySelectorAll("#cmpd .view-sw").length,
          usApps: [...document.querySelectorAll('#cmpd .cw[data-set="us-plate-hero"] .srow[data-app]')].map(r => r.dataset.app),
        })"##,
    );
    assert_eq!(facts["switchCount"], json!(0));
    assert_eq!(
        facts["usApps"],
        json!(["me", "rival", "c1", "c2", "c3"]),
        "primary country (US) decides default Frames app order even when DE sorts alphabetically first"
    );
}

#[test]
fn short_flow_rows_share_lines_level_pictures_and_wide_flows_scroll_inside() {
    let _guard = test_lock();
    let dir = mk();
    let root = dir.path();
    let yaml_path = root.join("appbook.yaml");
    let text = fs::read_to_string(&yaml_path).unwrap();
    let short_list = "boards: [boards/onboarding-1-welcome.html, boards/onboarding-2-goal.html, boards/onboarding-3-plan.html, boards/en/paywall.html]";
    let wide_list = "boards: [boards/onboarding-1-welcome.html, boards/onboarding-2-goal.html, boards/onboarding-3-plan.html, boards/en/paywall.html, boards/onboarding-1-welcome.html, boards/onboarding-2-goal.html, boards/en/paywall.html]";
    assert!(text.contains(short_list), "demo flow list changed");
    let text = text.replace(short_list, wide_list);
    let welcome_list = "boards: [boards/onboarding-1-welcome.html, boards/onboarding-2-goal.html]";
    let german_list =
        "boards: [boards/de/onboarding-1-welcome.html, boards/de/onboarding-2-goal.html]";
    assert!(text.contains(welcome_list), "demo short flow list changed");
    fs::create_dir_all(root.join("boards/de")).unwrap();
    for name in ["onboarding-1-welcome.html", "onboarding-2-goal.html"] {
        fs::copy(
            root.join("boards").join(name),
            root.join("boards/de").join(name),
        )
        .unwrap();
    }
    fs::write(&yaml_path, text.replace(welcome_list, german_list)).unwrap();
    let s = load(&yaml_path);
    build(&s, root);

    let mut br = Browser::launch();
    let page = br.page(&format!(
        "file://{}#part=mobile",
        root.join("book/design.html").display()
    ));
    br.pick(&page, "loc", "all");
    sleep(Duration::from_millis(100));
    let facts_js = r##"(() => {
      const rows = [...document.querySelectorAll(".pm .flowrow")].map(row => {
        const r = row.getBoundingClientRect();
        const fs = row.querySelector(".fs");
        const pic = fs.querySelector("figure")?.getBoundingClientRect();
        return {
          title: row.querySelector("h3")?.textContent ?? "",
          left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width,
          fsTop: pic?.top ?? 0, fsScroll: fs.scrollWidth - fs.clientWidth,
          hidden: row.hidden,
        };
      });
      const overlap = (a, b) => a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
      let overlaps = 0;
      for (let i = 0; i < rows.length; i++) for (let j = i + 1; j < rows.length; j++) {
        if (overlap(rows[i], rows[j])) overlaps++;
      }
      return {
        rows,
        overlaps,
        overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    })()"##;

    for (width, mobile) in [(1440, false), (1000, false), (390, true)] {
        br.set_viewport(&page, width, 844, mobile);
        sleep(Duration::from_millis(100));
        let f = br.eval(&page, facts_js);
        let rows = f["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 3, "three demo flows at {width}: {f}");
        assert_eq!(f["overlaps"], json!(0), "flow rows overlap at {width}: {f}");
        assert!(
            f["overflow"].as_i64().unwrap_or(1) <= 0,
            "page is no wider than {width}px: {f}"
        );
        if width > 900 {
            let long = &rows[0];
            let short_a = &rows[1];
            let short_b = &rows[2];
            assert!(
                long["fsScroll"].as_i64().unwrap_or(0) > 0,
                "the wide long flow scrolls inside its row at {width}: {long}"
            );
            assert!(
                long["bottom"].as_f64().unwrap() <= short_a["top"].as_f64().unwrap() + 1.0,
                "the wide long flow keeps its own line at {width}: {f}"
            );
            let row_top_diff =
                (short_a["top"].as_f64().unwrap() - short_b["top"].as_f64().unwrap()).abs();
            let fs_top_diff =
                (short_a["fsTop"].as_f64().unwrap() - short_b["fsTop"].as_f64().unwrap()).abs();
            assert!(
                row_top_diff < 1.0,
                "short rows share one line at {width}: {f}"
            );
            assert!(
                fs_top_diff < 1.0,
                "flow pictures start level at {width}: {f}"
            );
            assert!(
                short_a["right"].as_f64().unwrap() <= short_b["left"].as_f64().unwrap()
                    || short_b["right"].as_f64().unwrap() <= short_a["left"].as_f64().unwrap(),
                "short rows stand beside each other at {width}: {f}"
            );
            let flow_gap =
                (short_b["left"].as_f64().unwrap() - short_a["right"].as_f64().unwrap()).abs();
            assert!(
                flow_gap >= 55.0,
                "two flows on one line read as separate rows at {width}: {f}"
            );
        } else {
            assert!(
                rows[0]["top"].as_f64().unwrap() < rows[1]["top"].as_f64().unwrap()
                    && rows[1]["top"].as_f64().unwrap() < rows[2]["top"].as_f64().unwrap(),
                "one flow per line at 390 px: {f}"
            );
        }
    }

    // A row hidden by the locale filter leaves no empty slot: the surviving short row takes its place.
    br.set_viewport(&page, 1440, 844, false);
    let before = br.eval(&page, facts_js);
    br.pick(&page, "loc", "en");
    sleep(Duration::from_millis(100));
    let after = br.eval(&page, facts_js);
    let before_a = &before["rows"][1];
    let after_b = &after["rows"][2];
    let top_diff = (before_a["top"].as_f64().unwrap() - after_b["top"].as_f64().unwrap()).abs();
    let left_diff = (before_a["left"].as_f64().unwrap() - after_b["left"].as_f64().unwrap()).abs();
    assert!(
        top_diff < 1.0 && left_diff < 1.0,
        "a hidden row leaves no gap: before {before_a}, after {after_b}"
    );
}

#[test]
fn large_picture_view_opens_moves_zooms_closes_and_restores() {
    let _guard = test_lock();
    let dir = mk();
    let root = dir.path();
    let s = load(&root.join("appbook.yaml"));
    build(&s, root);

    let mut br = Browser::launch();
    let page = br.page(&format!(
        "file://{}#part=store",
        root.join("book/design.html").display()
    ));
    br.set_viewport(&page, 1440, 900, false);
    br.eval(&page, "scrollTo(0, 420); true");
    sleep(Duration::from_millis(180));
    let first = br.eval(
        &page,
        r##"(() => {
          const a = document.querySelector('.pa .asf a');
          window.__pvFirst = a;
          a.click();
          return { src: a.querySelector('img').getAttribute('src'), y: scrollY, clientwBefore: document.documentElement.clientWidth };
        })()"##,
    );
    let before_y = first["y"].as_f64().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval(&page, "!!document.querySelector('dialog.pv')?.open") == json!(true) {
            break;
        }
        assert!(Instant::now() < deadline, "picture dialog did not open");
        sleep(Duration::from_millis(30));
    }
    let opened = br.eval(
        &page,
        r##"(() => {
          const d = document.querySelector('dialog.pv');
          const img = d.querySelector('.pvstage img');
          return {
            count: d.querySelector('.pvcount').textContent,
            src: img.getAttribute('src'),
            view: new URLSearchParams(location.hash.slice(1)).getAll('view').at(-1),
            prev: d.querySelector('[data-pv="prev"]').disabled,
            next: d.querySelector('[data-pv="next"]').disabled,
            y: scrollY,
            boxw: d.getBoundingClientRect().width,
            clientw: document.documentElement.clientWidth,
            rootOverflow: getComputedStyle(document.documentElement).overflow,
          };
        })()"##,
    );
    assert_eq!(opened["count"], json!("1 of 2"), "first size group opens");
    assert!(
        opened["boxw"].as_f64().unwrap() <= opened["clientw"].as_f64().unwrap() + 0.5,
        "the dialog stays inside the window's scrollbar: {opened}"
    );
    assert_eq!(
        opened["rootOverflow"],
        json!("hidden"),
        "the page behind is scroll-locked: {opened}"
    );
    assert_eq!(
        opened["clientw"], first["clientwBefore"],
        "locking the page does not move its layout: {opened}"
    );
    assert_eq!(
        opened["view"].as_str().unwrap(),
        first["src"].as_str().unwrap().trim_start_matches("./"),
        "the address carries the picture path"
    );
    assert_eq!(opened["prev"], json!(true));
    assert_eq!(opened["next"], json!(false));
    assert!(
        (opened["y"].as_f64().unwrap() - before_y).abs() < 0.5,
        "opening does not scroll"
    );

    br.eval(
        &page,
        r#"const b = document.querySelector('dialog.pv [data-pv="next"]'); b.focus(); b.click(); true"#,
    );
    let moved = br.eval(
        &page,
        r##"(() => {
          const d = document.querySelector('dialog.pv');
          return {
            count: d.querySelector('.pvcount').textContent,
            prev: d.querySelector('[data-pv="prev"]').disabled,
            next: d.querySelector('[data-pv="next"]').disabled,
            focus: document.activeElement?.dataset?.pv ?? '',
          };
        })()"##,
    );
    assert_eq!(
        moved["count"],
        json!("2 of 2"),
        "next stays inside the size group"
    );
    assert_eq!(moved["prev"], json!(false));
    assert_eq!(moved["next"], json!(true), "no wrapping at the end");
    assert_eq!(
        moved["focus"],
        json!("prev"),
        "focus leaves the disabled end button"
    );
    br.eval(
        &page,
        r#"document.querySelector('dialog.pv [data-pv="next"]').click(); true"#,
    );
    assert_eq!(
        br.eval(
            &page,
            "document.querySelector('dialog.pv .pvcount').textContent"
        ),
        json!("2 of 2"),
        "the disabled end does not wrap"
    );
    br.eval(
        &page,
        r#"document.querySelector('dialog.pv').dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true })); true"#,
    );
    assert_eq!(
        br.eval(
            &page,
            "document.querySelector('dialog.pv .pvcount').textContent"
        ),
        json!("1 of 2"),
        "arrow keys move"
    );
    let alt_arrow = br.eval(
        &page,
        r##"(() => {
          const ev = new KeyboardEvent('keydown', { key: 'ArrowLeft', altKey: true, bubbles: true, cancelable: true });
          document.querySelector('dialog.pv').dispatchEvent(ev);
          return {
            count: document.querySelector('dialog.pv .pvcount').textContent,
            prevented: ev.defaultPrevented,
          };
        })()"##,
    );
    assert_eq!(
        alt_arrow["count"],
        json!("1 of 2"),
        "Alt+Left keeps the browser's own Back shortcut"
    );
    assert_eq!(alt_arrow["prevented"], json!(false));
    br.eval(
        &page,
        r#"document.querySelector('dialog.pv').dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true })); true"#,
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval(
            &page,
            "document.querySelector('dialog.pv .pvstage img').complete && document.querySelector('dialog.pv .pvstage img').naturalWidth > 0",
        ) == json!(true)
        {
            break;
        }
        assert!(Instant::now() < deadline, "large picture did not load");
        sleep(Duration::from_millis(30));
    }
    let zoom = br.eval(
        &page,
        r##"(() => {
          const d = document.querySelector('dialog.pv');
          const img = d.querySelector('.pvstage img');
          const fitted = img.getBoundingClientRect().width;
          const pressedBefore = d.querySelector('[data-pv="full"]').getAttribute('aria-pressed');
          d.querySelector('[data-pv="full"]').click();
          const full = img.getBoundingClientRect().width;
          const inFull = d.classList.contains('full');
          const pressedFull = d.querySelector('[data-pv="full"]').getAttribute('aria-pressed');
          img.click();
          return { fitted, full, inFull, pressedBefore, pressedFull, pressedAfter: d.querySelector('[data-pv="full"]').getAttribute('aria-pressed'), fittedAgain: !d.classList.contains('full') };
        })()"##,
    );
    assert!(
        zoom["inFull"].as_bool().unwrap(),
        "full size state is named"
    );
    assert!(
        zoom["full"].as_f64().unwrap() >= zoom["fitted"].as_f64().unwrap() * 2.0 - 1.0,
        "full size is at least twice the fitted width: {zoom}"
    );
    assert!(
        zoom["fittedAgain"].as_bool().unwrap(),
        "clicking the picture toggles back"
    );
    assert_eq!(zoom["pressedBefore"], json!("false"));
    assert_eq!(
        zoom["pressedFull"],
        json!("true"),
        "Full size names its pressed state"
    );
    assert_eq!(zoom["pressedAfter"], json!("false"));
    let opened_file = br.eval(
        &page,
        r##"(() => {
          const d = document.querySelector('dialog.pv');
          const src = d.querySelector('.pvstage img').getAttribute('src');
          const a = [...document.querySelectorAll('.pa .asf a')].find(x => x.querySelector('img').getAttribute('src') === src);
          window.__openedFile = null;
          window.open = u => { window.__openedFile = u; return null; };
          d.querySelector('[data-pv="open"]').click();
          return { opened: window.__openedFile, expected: a.href };
        })()"##,
    );
    assert_eq!(
        opened_file["opened"], opened_file["expected"],
        "Open file keeps the picture's old click destination"
    );

    for key_type in ["keyDown", "keyUp"] {
        br.rpc(
            "Input.dispatchKeyEvent",
            json!({ "type": key_type, "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27, "nativeVirtualKeyCode": 27 }),
            Some(&page),
        );
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval(&page, "!document.querySelector('dialog.pv')?.open && !(new URLSearchParams(location.hash.slice(1)).getAll('view').at(-1) ?? null)") == json!(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Escape did not close the picture"
        );
        sleep(Duration::from_millis(30));
    }
    let closed = br.eval(
        &page,
        r##"(() => ({
          focus: document.activeElement === window.__pvFirst,
          view: new URLSearchParams(location.hash.slice(1)).getAll('view').at(-1) ?? null,
          y: scrollY,
        }))()"##,
    );
    assert_eq!(closed["focus"], json!(true), "focus returns to the picture");
    assert_eq!(
        closed["view"],
        json!(null),
        "closing removes the picture path"
    );
    assert!(
        (closed["y"].as_f64().unwrap() - before_y).abs() < 2.0,
        "the page behind keeps its scroll position: {closed}"
    );

    br.eval(&page, "window.__pvFirst.click(); true");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval(&page, "!!document.querySelector('dialog.pv')?.open") == json!(true) {
            break;
        }
        assert!(Instant::now() < deadline, "picture did not reopen");
        sleep(Duration::from_millis(30));
    }
    br.eval(&page, "history.back(); true");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval_during_navigation(&page, "!document.querySelector('dialog.pv')?.open")
            == json!(true)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "browser Back did not close the picture"
        );
        sleep(Duration::from_millis(30));
    }
    sleep(Duration::from_millis(120));
    let after_back = br.eval(&page, "scrollY");
    assert!(
        (after_back.as_f64().unwrap() - before_y).abs() < 2.0,
        "browser Back restores the scroll position: before {before_y}, after {after_back}"
    );

    let jumped = br.eval(
        &page,
        r##"(() => {
          const a = [...document.querySelectorAll('.nav a[href^="#"]')].find(x => x.hash && !x.hash.includes('='));
          if (!a) return { missing: true };
          a.click();
          return { hash: location.hash, jumped: !!document.querySelector('.jumped') };
        })()"##,
    );
    assert_ne!(
        jumped["missing"],
        json!(true),
        "a jump link exists after closing"
    );
    assert!(
        jumped["hash"].as_str().unwrap().contains("to="),
        "jump links still write their target: {jumped}"
    );
    assert_eq!(
        jumped["jumped"],
        json!(true),
        "jump links still flash their target"
    );
}

#[test]
fn large_picture_view_links_filters_and_modified_clicks() {
    let _guard = test_lock();
    let dir = mk();
    let root = dir.path();
    let mut demo_yaml = fs::read_to_string(root.join("appbook.yaml")).unwrap();
    demo_yaml = demo_yaml.replace(
        "        boards/home: ref/nutrifaux/product/home-plan.png",
        "        boards/home: ref/nutrifaux/appstore/02.png",
    );
    fs::write(root.join("appbook.yaml"), demo_yaml).unwrap();
    let web_capture = root.join("book/shots/boards/web-home-1280.jpg");
    fs::create_dir_all(web_capture.parent().unwrap()).unwrap();
    fs::copy(root.join("web-shots/home-1280.jpg"), web_capture).unwrap();
    let s = load(&root.join("appbook.yaml"));
    build(&s, root);
    let book = root.join("book/design.html");

    let mut br = Browser::launch();
    let page = br.page(&format!("file://{}#part=store", book.display()));
    br.eval(
        &page,
        r##"(() => {
          const a = document.querySelector('.pa .asf a');
          a.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, button: 0, ctrlKey: true }));
          return true;
        })()"##,
    );
    sleep(Duration::from_millis(120));
    assert_eq!(
        br.eval(&page, "!!document.querySelector('dialog.pv')?.open"),
        json!(false),
        "a modified click keeps the old file opening"
    );

    br.set_viewport(&page, 390, 844, true);
    br.eval(&page, "document.querySelector('.pa .asf a').click(); true");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval(&page, "!!document.querySelector('dialog.pv')?.open") == json!(true) {
            break;
        }
        assert!(Instant::now() < deadline, "picture did not open at 390px");
        sleep(Duration::from_millis(30));
    }
    let mobile = br.eval(
        &page,
        r##"(() => {
          const r = document.querySelector('dialog.pv').getBoundingClientRect();
          return { w: r.width, overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth };
        })()"##,
    );
    assert!(
        (mobile["w"].as_f64().unwrap() - 390.0).abs() < 0.5,
        "dialog fits the phone width"
    );
    assert!(
        mobile["overflow"].as_i64().unwrap() <= 0,
        "dialog does not widen the page"
    );
    let pinch = br.eval(
        &page,
        r##"(() => {
          const stage = document.querySelector('dialog.pv .pvstage');
          const before = document.querySelector('dialog.pv .pvcount').textContent;
          if (typeof Touch !== 'function' || typeof TouchEvent !== 'function') return { available: false, before, after: before };
          const touch = (id, x) => new Touch({ identifier: id, target: stage, clientX: x, clientY: 160 });
          const one = touch(1, 100), two = touch(2, 250);
          stage.dispatchEvent(new TouchEvent('touchstart', { touches: [one], changedTouches: [one], bubbles: true, cancelable: true }));
          stage.dispatchEvent(new TouchEvent('touchstart', { touches: [one, two], changedTouches: [two], bubbles: true, cancelable: true }));
          const lifted = touch(1, 60);
          stage.dispatchEvent(new TouchEvent('touchend', { touches: [two], changedTouches: [lifted], bubbles: true, cancelable: true }));
          return { available: true, before, after: document.querySelector('dialog.pv .pvcount').textContent };
        })()"##,
    );
    assert_eq!(pinch["available"], json!(true), "touch events exist");
    assert_eq!(
        pinch["after"], pinch["before"],
        "a pinch does not turn into a row swipe"
    );
    br.eval(
        &page,
        "document.querySelector('dialog.pv [data-pv=\"close\"]').click(); true",
    );
    sleep(Duration::from_millis(120));

    let filter_page = br.page(&format!("file://{}#part=web&type=live", book.display()));
    let filtered = br.eval(
        &filter_page,
        r##"(() => {
          const row = [...document.querySelectorAll('.pw .prow')].find(r => [...r.querySelectorAll('img')].some(x => !x.closest('[hidden]') && x.getClientRects().length));
          const all = [...row.querySelectorAll('img')].length;
          const visibleImgs = [...row.querySelectorAll('img')].filter(x => !x.closest('[hidden]') && x.getClientRects().length);
          visibleImgs[0].click();
          const d = document.querySelector('dialog.pv');
          return { all, visible: visibleImgs.length, open: !!d?.open, count: d?.querySelector('.pvcount').textContent ?? '' };
        })()"##,
    );
    assert!(filtered["open"].as_bool().unwrap(), "a live picture opens");
    assert!(
        filtered["visible"].as_u64().unwrap() < filtered["all"].as_u64().unwrap(),
        "the live filter hides at least one row picture: {filtered}"
    );
    assert_eq!(
        filtered["count"],
        json!(format!("1 of {}", filtered["visible"].as_u64().unwrap())),
        "hidden pictures are skipped in the count"
    );

    br.eval(
        &filter_page,
        r##"(() => {
          const p = new URLSearchParams(location.hash.slice(1));
          p.set('type', 'all');
          location.hash = '#' + p.toString();
          return true;
        })()"##,
    );
    let want_count = json!(format!("1 of {}", filtered["all"].as_u64().unwrap()));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval(
            &filter_page,
            "document.querySelector('dialog.pv .pvcount')?.textContent ?? ''",
        ) == want_count
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "a filter change with the same picture did not rebuild its row"
        );
        sleep(Duration::from_millis(30));
    }
    br.eval(
        &filter_page,
        r##"(() => {
          window.__pvHashSeen = 0;
          window.__pvSettled = false;
          addEventListener('hashchange', () => { window.__pvHashSeen += 1; setTimeout(() => { window.__pvSettled = true; }, 0); });
          document.querySelector('dialog.pv [data-pv="close"]').click();
          return true;
        })()"##,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval_during_navigation(&filter_page, "window.__pvSettled") == json!(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "closing after a filter change did not navigate"
        );
        sleep(Duration::from_millis(30));
    }
    let filter_closed = br.eval(
        &filter_page,
        r##"(() => ({
          open: !!document.querySelector('dialog.pv')?.open,
          view: new URLSearchParams(location.hash.slice(1)).getAll('view').at(-1) ?? null,
          type: new URLSearchParams(location.hash.slice(1)).get('type'),
        }))()"##,
    );
    assert_eq!(
        filter_closed["open"],
        json!(false),
        "one Close closes a picture whose filters changed under it: {filter_closed}"
    );
    assert_eq!(filter_closed["view"], json!(null));
    assert_eq!(filter_closed["type"], json!("all"));

    let cmp_page = br.page(&format!(
        "file://{}#part=compare&cmp=us-plate-hero&view=header",
        book.display()
    ));
    let compared = br.eval(
        &cmp_page,
        r##"(() => {
          const a = document.querySelector('#cmpd .card-media');
          window.__pvCmpTrigger = a;
          a.click();
          const d = document.querySelector('dialog.pv');
          return { open: !!d?.open, count: d?.querySelector('.pvcount').textContent ?? '', views: new URLSearchParams(location.hash.slice(1)).getAll('view') };
        })()"##,
    );
    assert!(
        compared["open"].as_bool().unwrap(),
        "a Compare side-panel picture opens"
    );
    assert!(
        compared["count"].as_str().unwrap().starts_with("1 of "),
        "Compare pictures keep their own row count: {compared}"
    );
    assert_eq!(
        compared["views"][0],
        json!("header"),
        "a compare card view survives beside the picture path: {compared}"
    );
    assert_eq!(
        compared["views"].as_array().unwrap().len(),
        2,
        "the picture path is the second view value: {compared}"
    );
    br.eval(
        &cmp_page,
        r##"(() => {
          window.__pvCmpSettled = false;
          addEventListener('hashchange', () => setTimeout(() => { window.__pvCmpSettled = true; }, 0));
          document.querySelector('dialog.pv [data-pv="close"]').click();
          return true;
        })()"##,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval_during_navigation(&cmp_page, "window.__pvCmpSettled") == json!(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "closing the Compare card picture did not settle"
        );
        sleep(Duration::from_millis(30));
    }
    let cmp_closed = br.eval(
        &cmp_page,
        r##"(() => ({
          open: !!document.querySelector('dialog.pv')?.open,
          focus: document.activeElement === window.__pvCmpTrigger,
          connected: !!window.__pvCmpTrigger?.isConnected,
        }))()"##,
    );
    assert_eq!(cmp_closed["open"], json!(false));
    assert_eq!(
        cmp_closed["focus"],
        json!(true),
        "focus returns to the Compare panel picture: {cmp_closed}"
    );

    let phone_cmp = br.page(&format!(
        "file://{}#part=store&cmp=store-en",
        book.display()
    ));
    br.set_viewport(&phone_cmp, 390, 844, true);
    br.eval(
        &phone_cmp,
        r#"document.querySelector('#cmpd .bar button[aria-label="Back to page"]').click(); true"#,
    );
    assert_eq!(
        br.eval(&phone_cmp, "document.getElementById('cmpd').hidden"),
        json!(true),
        "Back to sets closes the phone panel before the picture opens"
    );
    br.eval(
        &phone_cmp,
        r##"(() => {
          const a = document.querySelector('.pa .asf a');
          window.__pvPhoneTrigger = a;
          a.click();
          return true;
        })()"##,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval(&phone_cmp, "!!document.querySelector('dialog.pv')?.open") == json!(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "store picture did not open over the phone page"
        );
        sleep(Duration::from_millis(30));
    }
    br.eval(
        &phone_cmp,
        r##"(() => {
          window.__pvPhoneHashSeen = 0;
          window.__pvPhoneSettled = false;
          addEventListener('hashchange', () => { window.__pvPhoneHashSeen += 1; setTimeout(() => { window.__pvPhoneSettled = true; }, 0); });
          document.querySelector('dialog.pv [data-pv="close"]').click();
          return true;
        })()"##,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval_during_navigation(&phone_cmp, "window.__pvPhoneSettled") == json!(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "closing the phone picture did not navigate back"
        );
        sleep(Duration::from_millis(30));
    }
    let phone_closed = br.eval(
        &phone_cmp,
        r##"(() => ({
          open: !!document.querySelector('dialog.pv')?.open,
          panel: document.getElementById('cmpd').hidden,
          focus: document.activeElement === window.__pvPhoneTrigger,
        }))()"##,
    );
    assert_eq!(phone_closed["open"], json!(false));
    assert_eq!(
        phone_closed["panel"],
        json!(true),
        "closing a picture must not reopen the phone Compare panel: {phone_closed}"
    );
    assert_eq!(
        phone_closed["focus"],
        json!(true),
        "focus returns to the store picture: {phone_closed}"
    );

    let icons_page = br.page(&format!("file://{}#part=icons", book.display()));
    let keyed = br.eval(
        &icons_page,
        r##"(() => {
          const img = [...document.querySelectorAll('.pi img')].find(x => x.getClientRects().length);
          img.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
          return { open: !!document.querySelector('dialog.pv')?.open, tab: img.tabIndex };
        })()"##,
    );
    assert_eq!(keyed["tab"], json!(0), "a direct picture is focusable");
    assert_eq!(keyed["open"], json!(true), "Enter opens a direct picture");

    let src = br
        .eval(
            &page,
            "document.querySelector('.pa .asf img').getAttribute('src')",
        )
        .as_str()
        .unwrap()
        .trim_start_matches("./")
        .to_string();
    let direct = br.page(&format!("file://{}#part=store&view={src}", book.display()));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval(&direct, "!!document.querySelector('dialog.pv')?.open") == json!(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "direct picture link did not open"
        );
        sleep(Duration::from_millis(30));
    }
    let linked = br.eval(
        &direct,
        r##"(() => ({
          src: document.querySelector('dialog.pv .pvstage img').getAttribute('src'),
          state: !!(history.state && history.state.picture),
        }))()"##,
    );
    assert_eq!(
        linked["src"].as_str().unwrap().trim_start_matches("./"),
        src
    );
    assert_eq!(
        linked["state"],
        json!(true),
        "the link is rebased onto its own history entry"
    );
    br.eval(
        &direct,
        "document.querySelector('dialog.pv [data-pv=\"close\"]').click(); true",
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval_during_navigation(&direct, "!document.querySelector('dialog.pv')?.open && !(new URLSearchParams(location.hash.slice(1)).getAll('view').at(-1) ?? null)")
            == json!(true)
        {
            break;
        }
        assert!(Instant::now() < deadline, "direct link Close did not close");
        sleep(Duration::from_millis(30));
    }
    assert_eq!(
        br.eval(
            &direct,
            "new URLSearchParams(location.hash.slice(1)).getAll('view').at(-1) ?? null"
        ),
        json!(null),
        "closing a direct link removes its view path"
    );

    let duplicate = br.page(&format!(
        "file://{}#part=reference&view=../ref/nutrifaux/appstore/02.png",
        book.display()
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if br.eval(&duplicate, "!!document.querySelector('dialog.pv')?.open") == json!(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "a duplicated Reference picture link did not open"
        );
        sleep(Duration::from_millis(30));
    }
    assert_eq!(
        br.eval(
            &duplicate,
            "document.querySelector('dialog.pv .pvcount').textContent"
        ),
        json!("2 of 3"),
        "a view link prefers the visible Reference copy and keeps its row"
    );
    let duplicate_moves = br.eval(
        &duplicate,
        r##"(() => ({
          prev: document.querySelector('dialog.pv [data-pv="prev"]').disabled,
          next: document.querySelector('dialog.pv [data-pv="next"]').disabled,
        }))()"##,
    );
    assert_eq!(duplicate_moves["prev"], json!(false));
    assert_eq!(duplicate_moves["next"], json!(false));

    let bad = br.page(&format!(
        "file://{}#part=store&view=shots/not-there.jpg",
        book.display()
    ));
    sleep(Duration::from_millis(700));
    let unknown = br.eval(
        &bad,
        r##"(() => ({ open: !!document.querySelector('dialog.pv')?.open, filters: !!document.querySelector('.fb') }))()"##,
    );
    assert_eq!(
        unknown["open"],
        json!(false),
        "an unknown path opens nothing"
    );
    assert_eq!(
        unknown["filters"],
        json!(true),
        "an unknown path breaks nothing"
    );
}

#[test]
fn store_frame_size_groups_keep_one_row_per_size_inside_the_window() {
    let _guard = test_lock();
    let dir = mk();
    let root = dir.path();
    let frames = root.join("store-frames/en-US");
    for i in 3..=8 {
        fs::copy(
            frames.join("01-home.jpg"),
            frames.join(format!("0{i}-extra.jpg")),
        )
        .unwrap();
    }
    let s = load(&root.join("appbook.yaml"));
    build(&s, root);

    let mut br = Browser::launch();
    let page = br.page(&format!(
        "file://{}#part=store",
        root.join("book/design.html").display()
    ));
    let facts_js = r##"(() => {
      const en = [...document.querySelectorAll(".pa .sl")].find(b => b.querySelector("h2")?.textContent.trim().startsWith("English"));
      const rect = x => { const r = x.getBoundingClientRect(); return { l: r.left, t: r.top, r: r.right, b: r.bottom, w: r.width }; };
      const overlap = items => {
        let n = 0;
        for (let i = 0; i < items.length; i++) for (let j = i + 1; j < items.length; j++) {
          const a = items[i], b = items[j];
          if (a.l < b.r && b.l < a.r && a.t < b.b && b.t < a.b) n++;
        }
        return n;
      };
      const grids = [...en.querySelectorAll(".asf")].map(g => {
        const items = [...g.children].map(rect);
        const tops = items.map(x => x.t);
        return {
          cls: g.className,
          cols: getComputedStyle(g).gridTemplateColumns.split(" ").filter(Boolean).length,
          count: items.length,
          overlap: overlap(items),
          sameTop: items.length < 2 || Math.max(...tops) - Math.min(...tops) < 1,
          minWidth: Math.min(...items.map(x => x.w)),
        };
      });
      const featureImg = en.querySelector(".asw img");
      const featureGrid = featureImg?.closest(".asw");
      const featureRect = featureImg?.getBoundingClientRect();
      return {
        heads: [...en.querySelectorAll("h4.sub")].map(h => h.textContent),
        cmp: [...en.querySelectorAll("button.cmpb")].map(b => b.dataset.cmp),
        cmpPlaces: [...en.querySelectorAll(".cmp-act")].map(x => x.previousElementSibling?.textContent.trim() ?? ""),
        feature: featureImg ? {
          w: featureRect.width,
          cls: featureGrid?.className ?? "",
          cols: featureGrid ? getComputedStyle(featureGrid).gridTemplateColumns.split(" ").filter(Boolean).length : 0,
        } : null,
        grids,
        overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    })()"##;

    for (width, mobile, want_cols) in [(1440, false, 8), (1000, false, 8), (390, true, 3)] {
        br.set_viewport(&page, width, 844, mobile);
        let f = br.eval(&page, facts_js);
        assert!(
            f["heads"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x.as_str() == Some("Phone frames · 180×390")),
            "first size heading at {width}: {f}"
        );
        assert!(
            f["heads"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x.as_str() == Some("Phone frames · 430×932")),
            "second size heading at {width}: {f}"
        );
        assert_eq!(
            f["cmp"],
            json!(["store-en-180x390", "store-en-430x932"]),
            "one compare set per size at {width}"
        );
        assert_eq!(
            f["cmpPlaces"],
            json!(["Phone frames · 180×390", "Phone frames · 430×932"]),
            "each compare button stands with its own size group at {width}"
        );
        let feature = &f["feature"];
        assert_eq!(
            feature["cls"],
            json!("asw"),
            "wide store grid at {width}: {f}"
        );
        assert_eq!(
            feature["cols"],
            json!(if width > 900 { 3 } else { 1 }),
            "wide store grid columns at {width}: {f}"
        );
        let min_feature_width = if width == 1440 {
            350.0
        } else if width == 1000 {
            250.0
        } else {
            300.0
        };
        assert!(
            feature["w"].as_f64().unwrap_or(0.0) > min_feature_width,
            "the feature graphic keeps a wide picture width at {width}: {f}"
        );
        assert!(
            f["overflow"].as_i64().unwrap_or(1) <= 0,
            "page is no wider than {width}px: {f}"
        );
        let first = &f["grids"][0];
        assert_eq!(
            first["count"],
            json!(8),
            "eight same-size frames at {width}: {first}"
        );
        assert_eq!(
            first["cols"],
            json!(want_cols),
            "column count at {width}: {first}"
        );
        assert_eq!(first["overlap"], json!(0), "no overlap at {width}: {first}");
        if width > 900 {
            assert_eq!(
                first["sameTop"],
                json!(true),
                "the group is one row at {width}: {first}"
            );
            assert!(
                first["minWidth"].as_f64().unwrap_or(0.0) > 20.0,
                "pictures have width at {width}: {first}"
            );
        }
        let second = &f["grids"][1];
        assert_eq!(
            second["count"],
            json!(1),
            "second size group at {width}: {second}"
        );
        if width > 900 {
            assert_eq!(
                second["cols"],
                json!(6),
                "small groups keep six columns at {width}: {second}"
            );
        }
    }

    let old_link = br.page(&format!(
        "file://{}#part=store&cmp=store-en",
        root.join("book/design.html").display()
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut opened = json!(null);
    loop {
        opened = br.eval(
            &old_link,
            r##"({
              hidden: document.getElementById("cmpd")?.hidden,
              sets: [...document.querySelectorAll("#cmpd .cw[data-set]")].map(c => c.dataset.set),
            })"##,
        );
        if opened["hidden"] == json!(false) && !opened["sets"].as_array().unwrap().is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the old store compare link did not open within 5s: {opened}"
        );
        sleep(Duration::from_millis(30));
    }
    assert_eq!(
        opened["sets"],
        json!(["store-en-180x390"]),
        "the old compare id opens the first size group"
    );
}

#[test]
fn system_font_probe_claims_missing_fonts_and_cells_stay_bounded() {
    let _guard = test_lock();
    let dir = mk();
    let mut s = load(&dir.path().join("appbook.yaml"));
    set(
        &mut s,
        "parts.system.type",
        yaml("- {name: Missing, family: Definitelynotafontappbook, size: 20}\n"),
    );
    build(&s, dir.path());
    let mut br = Browser::launch();
    let page = br.open_book(dir.path(), "design.html");
    br.pick(&page, "part", "system");
    let claims = br.eval(
        &page,
        r#"Array.from(document.querySelectorAll(".sysmiss")).map((d) => d.textContent)"#,
    );
    assert_eq!(
        claims,
        json!(["Definitelynotafontappbook is not installed here, shown in a substitute"]),
        "a missing font is named once"
    );
    let over = br.eval(
        &page,
        r#"Array.from(document.querySelectorAll(".syscell")).filter((c) => c.getBoundingClientRect().width > 321).length"#,
    );
    assert_eq!(over, json!(0), "no swatch cell is wider than 320 px");
    br.set_viewport(&page, 390, 844, true);
    let width = br.eval(&page, "document.documentElement.scrollWidth");
    assert!(
        width.as_u64().unwrap_or(0) <= 390,
        "nothing sticks out at 390 px: {width}"
    );
}
