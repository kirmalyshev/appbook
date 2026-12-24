// Opens both books from file:// in one real Chromium and turns filter values, ported from the
// retired bun book-structure.test.ts onto the mealmark fixture. compare.html keeps its Country
// filter; design.html is the part book: Locale x Design type x App part, hash-kept, collapsible,
// with English fallback inside one logical tile. The CDP harness below is self-contained:
// it launches appbook::thumbs::ensure_chromium with remote debugging and evaluates JS over a
// websocket (tungstenite), reading DOM facts back as JSON (serde_json).
use appbook::books::build;
use appbook::spec::{countries, get, load, not_on_store, set, value_string, Spec};
use serde_json::{json, Value as J};
use serde_norway::Value;
use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread::sleep;
use std::time::{Duration, Instant};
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
    TEST_LOCK.lock().unwrap()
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

    fn rpc(&mut self, method: &str, params: J, session: Option<&str>) -> J {
        self.id += 1;
        let id = self.id;
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        self.ws.send(Message::Text(msg.to_string().into())).unwrap();
        loop {
            match self.ws.read() {
                Ok(Message::Text(t)) => {
                    let v: J = serde_json::from_str(&t).unwrap_or(json!({}));
                    if v["id"].as_u64() == Some(id) {
                        if v.get("error").is_some() {
                            panic!("cdp error on {method}: {}", v["error"]);
                        }
                        return v["result"].clone();
                    }
                }
                Ok(_) => continue,
                Err(e) => panic!("cdp read failed: {e}"),
            }
        }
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
        loop {
            let state = self.eval(&sid, "document.readyState");
            if state.as_str() == Some("complete") {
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

    fn eval(&mut self, sid: &str, expr: &str) -> J {
        let r = self.rpc(
            "Runtime.evaluate",
            json!({ "expression": expr, "returnByValue": true }),
            Some(sid),
        );
        if !r["exceptionDetails"].is_null() {
            panic!(
                "js exception: {} in {}",
                r["exceptionDetails"],
                &expr[..expr.len().min(200)]
            );
        }
        r["result"]["value"].clone()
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
        json!(["landing", "mobile", "web", "store", "compare", "reference"])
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
        &json!({ "h2": 3, "kinds": ["board"], "untagged": 0 }),
        "pm",
    );
    assert_matches(
        &facts["panes"]["pw"],
        &json!({ "h2": 2, "kinds": ["board", "live"], "untagged": 0 }),
        "pw",
    );
    assert_matches(
        &facts["panes"]["pa"],
        &json!({ "h2": 3, "kinds": ["store"], "untagged": 0 }),
        "pa",
    );
    assert_matches(
        &facts["panes"]["pr"],
        &json!({ "h2": 2, "kinds": ["ref"], "untagged": 0 }),
        "pr",
    );
    assert!(
        facts["collapse"].as_u64().unwrap_or(0) > 5,
        "collapse count {}",
        facts["collapse"]
    );
    assert_eq!(facts["expanders"], json!(12));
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
      caption: f.querySelector("figcaption") ? f.querySelector("figcaption").textContent : "",
    })))()"#,
    );
    let find = |key: &str| {
        seen.as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"].as_str() == Some(key))
            .unwrap_or_else(|| panic!("no figure {key}"))
            .clone()
    };
    assert_matches(
        &find("boards/paywall"),
        &json!({ "locale": "de", "hidden": false, "fallback": false }),
        "paywall",
    );
    assert_matches(
        &find("boards/onboarding-1-welcome"),
        &json!({ "locale": "en", "hidden": false, "fallback": true }),
        "onboarding-1-welcome",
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
    assert_eq!(facts["storeIds"], json!(["as-play", "as-en", "as-de"]));
    assert_eq!(
        facts["navTexts"],
        json!(["Google Play", "English (en-US)", "Deutsch (de-DE)"])
    );
    let tiles = facts["storeTiles"].as_array().unwrap();
    assert_eq!(
        tiles.iter().filter(|l| l.as_str() == Some("en")).count(),
        2,
        "en store tiles"
    );
    assert_eq!(
        tiles.iter().filter(|l| l.as_str() == Some("de")).count(),
        2,
        "de store tiles"
    );
    assert_eq!(facts["refIds"], json!(["r-nutrifaux", "r-fitfable"]));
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
    assert_eq!(facts["refFigures"], json!(7));

    br.pick(&page, "part", "store");
    br.pick(&page, "loc", "de");
    let visible_nav = br.eval(
        &page,
        r#"(() => Array.from(document.querySelectorAll(".pa .nav a")).filter((a) => !a.hidden).map((a) => a.textContent))()"#,
    );
    assert_eq!(visible_nav, json!(["Google Play", "Deutsch (de-DE)"]));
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
            "reference"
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
        json!(["landing", "web", "compare", "reference"])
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
    assert_eq!(parts, json!(6), "part radio count");
    let types = br.eval(
        &d,
        r#"document.querySelectorAll('input[name="type"]').length"#,
    );
    assert!(types.as_u64().unwrap_or(0) > 1, "type radio count {types}");
}

#[test]
fn compare_board_plus_compare_adds_a_column_per_country_and_keeps_hash() {
    let _guard = test_lock();
    let dir = mk();
    let mut s = load(&dir.path().join("appbook.yaml"));
    set(
        &mut s,
        "competitors.0.app_store_id",
        Value::String("640000001".into()),
    );
    set(
        &mut s,
        "competitors.1.app_store_id",
        Value::String("640000002".into()),
    );
    set(
        &mut s,
        "app.store.sets",
        yaml("- name: Draft A\n  frames: creatives/a/*.png\n- name: Draft B\n  frames: creatives/b/*.png\n"),
    );
    let sample_png = dir.path().join("ref/nutrifaux/appstore/01.png");
    for set_dir in ["creatives/a", "creatives/b"] {
        let p = dir.path().join(set_dir);
        fs::create_dir_all(&p).unwrap();
        for f in ["01.png", "02.png", "03.png"] {
            fs::copy(&sample_png, p.join(f)).unwrap();
        }
    }
    for (comp_slug, id, title) in [
        ("nutrifaux", "640000001", "NutriFaux"),
        ("fitfable", "640000002", "FitFable"),
    ] {
        let base = dir.path().join("store").join(comp_slug).join("us");
        fs::create_dir_all(&base).unwrap();
        for f in ["01.png", "02.png", "03.png", "04.png"] {
            fs::copy(&sample_png, base.join(f)).unwrap();
        }
        fs::write(
            base.join("meta.json"),
            serde_json::to_string(&json!({
                "id": id,
                "name": title,
                "seller": "Maker",
                "genre": "Health & Fitness",
                "screenshots": ["01.png", "02.png", "03.png", "04.png"],
            }))
            .unwrap(),
        )
        .unwrap();
    }
    build(&s, dir.path());

    let mut br = Browser::launch();
    let page = br.page(&format!(
        "file://{}#part=compare",
        dir.path().join("book/design.html").display()
    ));
    let read = r#"(() => {
      const box = document.querySelector('.pc .row2[data-cc="us"]');
      const cols = Array.from(box.querySelectorAll('.col')).filter((c) => !c.hidden).map((c) => ({
        set: c.dataset.col,
        rows: Array.from(c.querySelectorAll('.mk-search .mk-row')).map((r) => ({
          you: r.classList.contains('mk-you'),
          name: r.querySelector('.mk-tx b').textContent,
          imgs: Array.from(r.querySelectorAll('.mk-shots img')).map((i) => i.getAttribute('src')),
        })),
        prod: Array.from(c.querySelectorAll('.mk-product .mk-strip img')).map((i) => i.getAttribute('src')),
      }));
      const btn = document.querySelector('.pc [data-cmp="draft-b"]').textContent;
      return { cols, btn, hash: location.hash };
    })()"#;

    let before = br.eval(&page, read);
    let shown = br.eval(
        &page,
        "Array.from(document.querySelectorAll('.pc .row2[data-cc]')).filter((d) => d.checkVisibility()).length",
    );
    assert_eq!(
        shown,
        json!(3),
        "every market country keeps its section visible"
    );
    let cols = before["cols"].as_array().unwrap();
    assert_eq!(cols.len(), 1, "default: the first draft only: {before}");
    assert_eq!(cols[0]["set"], json!("draft-a"));
    let rows_a = cols[0]["rows"].as_array().unwrap();
    assert_eq!(rows_a.len(), 3, "app + 2 competitors: {before}");
    assert_eq!(rows_a[0]["you"], json!(true));
    assert_eq!(rows_a[0]["name"], json!("Mealmark"));
    assert_eq!(rows_a[0]["imgs"].as_array().unwrap().len(), 3);
    assert!(rows_a[0]["imgs"][0]
        .as_str()
        .unwrap()
        .contains("creatives/a/"));
    assert_eq!(rows_a[1]["name"], json!("NutriFaux"));
    assert_eq!(rows_a[2]["name"], json!("FitFable"));
    assert_eq!(before["btn"], json!("+ Compare"));

    br.eval(
        &page,
        "document.querySelector('.pc [data-cmp=\"draft-b\"]').click()",
    );
    let after = br.eval(&page, read);
    let cols_b = after["cols"].as_array().unwrap();
    assert_eq!(cols_b.len(), 2, "+ Compare adds a column: {after}");
    assert_eq!(cols_b[1]["set"], json!("draft-b"));
    assert!(cols_b[1]["rows"][0]["imgs"][0]
        .as_str()
        .unwrap()
        .contains("creatives/b/"));
    assert_eq!(
        cols_b[1]["rows"][1], rows_a[1],
        "competitor rows must not change"
    );
    assert!(cols_b[1]["prod"][0]
        .as_str()
        .unwrap()
        .contains("creatives/b/"));
    assert_eq!(after["btn"], json!("✓ In compare"));
    assert!(
        after["hash"]
            .as_str()
            .unwrap_or("")
            .contains("cmp=draft-a,draft-b"),
        "hash keeps the compare set: {}",
        after["hash"]
    );
    assert!(
        after["hash"]
            .as_str()
            .unwrap_or("")
            .contains("part=compare"),
        "hash keeps part=compare: {}",
        after["hash"]
    );

    // compare.html redirects to design.html#part=compare and preserves #cmp=
    let redir = br.page(&format!(
        "file://{}#cmp=draft-a,draft-b",
        dir.path().join("book/compare.html").display()
    ));
    let landed = br.eval(&redir, "({ href: location.href, part: document.querySelector('input[name=\"part\"]:checked')?.value, cols: Array.from(document.querySelectorAll('.pc .row2[data-cc=\"us\"] .col')).filter((c) => !c.hidden).map((c) => c.dataset.col) })");
    assert!(
        landed["href"]
            .as_str()
            .unwrap_or("")
            .contains("design.html#part=compare&cmp=draft-a,draft-b"),
        "redirect href wrong: {landed}"
    );
    assert_eq!(landed["part"], json!("compare"));
    assert_eq!(landed["cols"], json!(["draft-a", "draft-b"]));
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
