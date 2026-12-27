use appbook::books::{design_book, reviews, store_meta};
use appbook::detect::{lookup_path, HttpGet, HttpResponse};
use appbook::interview::interview;
use appbook::project::{locate, resolve_project, LocateOptions};
use appbook::run::run_with;
use appbook::spec::{get, load, missing, save, set};
use appbook::store::{fetch_store, import_store};
use serde_norway::Value;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn yaml(x: &str) -> Value {
    serde_norway::from_str(x).unwrap()
}
fn tmp() -> TempDir {
    tempfile::tempdir().unwrap()
}

struct Mock<F: Fn(&str) -> HttpResponse>(F);
impl<F: Fn(&str) -> HttpResponse> HttpGet for Mock<F> {
    fn get(&self, url: &str) -> Result<HttpResponse, String> {
        Ok((self.0)(url))
    }
}
fn resp(body: &str) -> HttpResponse {
    HttpResponse {
        status: 200,
        body: body.as_bytes().to_vec(),
    }
}
fn json(body: serde_json::Value) -> HttpResponse {
    HttpResponse {
        status: 200,
        body: serde_json::to_vec(&body).unwrap(),
    }
}
fn err(status: u16) -> HttpResponse {
    HttpResponse {
        status,
        body: vec![],
    }
}
fn feed(entries: Vec<serde_json::Value>) -> HttpResponse {
    json(serde_json::json!({"feed":{"entry":entries}}))
}
fn review_entry(rating: u8, title: &str, body: &str, version: &str) -> serde_json::Value {
    serde_json::json!({"im:rating":{"label":rating.to_string()},"title":{"label":title},"content":{"label":body},"updated":{"label":"2026-11-01T10:00:00-07:00"},"im:version":{"label":version}})
}

/// hay.slice(hay.indexOf(start), hay.indexOf(end))
fn section<'a>(hay: &'a str, start: &str, end: &str) -> &'a str {
    let a = hay
        .find(start)
        .unwrap_or_else(|| panic!("no {start} in output"));
    let b = hay
        .find(end)
        .unwrap_or_else(|| panic!("no {end} in output"));
    &hay[a..b]
}

fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_sequence)
        .map(|xs| {
            xs.iter()
                .map(|x| x.as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default()
}

// ---- interview: asks only what is missing, saves each answer, a re-run asks nothing answered ----

#[test]
fn interview_complete_asks_saves_and_rerun() {
    let t = tmp();
    let p = t.path().join("appbook.yaml");
    let answers = RefCell::new(VecDeque::from(vec![
        "Demo",
        "",
        "-",
        "Health & Fitness",
        "us, de",
        "en de",
        "€19,99/Monat; €49,99/Jahr",
        "adults",
        "calm",
        "",
        "#fff, #000",
        "Inter",
        "ads",
        "-",
        "Onboarding=boards/ob-*.html",
        "map=web-map.json",
        "Editor=desktop/*.html",
        "appstore/{locale}/*.jpg",
        "yes",
        "store search; top charts",
        "Rival",
        "https://apps.apple.com/us/app/x/id123456789",
        "https://rival.example; https://rival.example/pricing",
        "rival.app",
        "-",
        "-",
        "-",
        "-",
        "",
        "Eat better, train smarter",
        "Paywall caps/r/pay",
        "Paywall = caps/r/pay; Onboarding=caps/r/onb",
        "",
    ]));
    let asked = RefCell::new(Vec::<String>::new());
    let saves = RefCell::new(0usize);
    let mut s = Value::Mapping(Default::default());
    {
        let mut ask = |q: &str| {
            asked.borrow_mut().push(q.to_string());
            Some(answers.borrow_mut().pop_front().unwrap_or("").to_string())
        };
        interview(
            &mut s,
            &mut ask,
            |x| {
                *saves.borrow_mut() += 1;
                save(&p, x);
            },
            None,
        );
    }
    assert!(answers.borrow().is_empty(), "all answers consumed");
    assert_eq!(
        get(&s, "competitors.0.name").and_then(|v| v.as_str()),
        Some("Rival")
    );
    assert_eq!(
        get(&s, "competitors.0.app_store_id").and_then(|v| v.as_str()),
        Some("123456789")
    );
    assert_eq!(
        strs(get(&s, "competitors.0.url")),
        vec!["https://rival.example", "https://rival.example/pricing"]
    );
    assert_eq!(
        strs(get(&s, "competitors.0.sources.store")),
        vec!["rival.app"]
    );
    assert!(get(&s, "competitors.0.sources.screens")
        .and_then(Value::as_sequence)
        .unwrap()
        .is_empty());
    assert!(get(&s, "competitors.0.sources.creatives")
        .and_then(Value::as_sequence)
        .unwrap()
        .is_empty());
    assert_eq!(
        strs(get(&s, "competitors.0.claims")),
        vec!["Eat better, train smarter"]
    );
    assert_eq!(
        get(&s, "competitors.0.captures.Paywall").and_then(|v| v.as_str()),
        Some("caps/r/pay")
    );
    assert_eq!(
        get(&s, "competitors.0.captures.Onboarding").and_then(|v| v.as_str()),
        Some("caps/r/onb")
    );
    assert_eq!(
        get(&s, "app.app_store_id").and_then(|v| v.as_str()),
        Some("")
    );
    assert_eq!(strs(get(&s, "direction.colours")), vec!["#fff", "#000"]);
    assert_eq!(strs(get(&s, "market.countries")), vec!["US", "DE"]);
    assert_eq!(strs(get(&s, "market.locales")), vec!["en", "de"]);
    assert_eq!(
        strs(get(&s, "market.price_points")),
        vec!["€19,99/Monat", "€49,99/Jahr"]
    );
    assert!(get(&s, "screens").is_none());
    assert_eq!(get(&s, "parts.landing"), Some(&Value::Bool(false)));
    assert_eq!(
        get(&s, "parts.mobile.sections.0.section").and_then(|v| v.as_str()),
        Some("Onboarding")
    );
    assert_eq!(
        get(&s, "parts.mobile.sections.0.boards").and_then(|v| v.as_str()),
        Some("boards/ob-*.html")
    );
    assert_eq!(
        get(&s, "parts.web.map").and_then(|v| v.as_str()),
        Some("web-map.json")
    );
    assert_eq!(
        get(&s, "parts.desktop.sections.0.section").and_then(|v| v.as_str()),
        Some("Editor")
    );
    assert_eq!(
        get(&s, "parts.store.frames").and_then(|v| v.as_str()),
        Some("appstore/{locale}/*.jpg")
    );
    assert!(get(&s, "parts.reference")
        .and_then(Value::as_mapping)
        .unwrap()
        .is_empty());
    assert_eq!(load(&p), s, "saved yaml loads back to the same spec");
    assert!(*saves.borrow() > 10);
    assert!(asked.borrow().contains(
        &"Rival: Public pages to capture for Reference: homepage, pricing, separated by ; (- for none)".to_string()
    ));
    assert!(asked.borrow().contains(
        &"Could not read that. Rival: Folders of screenshots you captured, by app section (e.g. Onboarding=screens/x/onboarding; Paywall=screens/x/paywall)".to_string()
    ));
    // second run: only the skipped answers come back, then the offer of another competitor
    let again = RefCell::new(Vec::<String>::new());
    let mut re = load(&p);
    {
        let mut ask = |q: &str| {
            again.borrow_mut().push(q.to_string());
            Some("".to_string())
        };
        interview(&mut re, &mut ask, |_| {}, None);
    }
    let first = asked.borrow();
    assert_eq!(
        again.borrow().clone(),
        vec![
            first[1].clone(),
            first[9].clone(),
            "Rival: Their prices you have seen (separate with ;)".to_string(),
            "Another competitor? Name (blank: no)".to_string(),
            "App Store header or search-card pictures? none, or header=x.png; Rival search=y.png"
                .to_string(),
        ]
    );
}

// ---- fetch/run: a name-search hit is a proposal and appbook.yaml stays byte-identical ----

#[test]
fn run_name_search_proposal_yaml_byte_identical() {
    let t = tmp();
    let dir = t.path();
    let yaml_path = dir.join("appbook.yaml");
    let text = r#"app:
  name: Demo
  pitch: Demo pitch
  app_store_id: ""
market:
  category: Health & Fitness
  countries: [DE]
  locales: [en]
  price_points: []
  audience: Testers
discovery: []
competitors:
  - name: Rival
    sources: []
    prices: []
    claims: []
    captures: {}
direction:
  mood: Calm
  references: []
  colours: []
  type: System
  avoid: []
parts:
  landing: false
  mobile: false
  web: false
  store: false
  reference: false
"#;
    fs::write(&yaml_path, text).unwrap();
    let before = fs::read(&yaml_path).unwrap();
    let lines = RefCell::new(Vec::<String>::new());
    let http = Mock(|u| {
        if u.contains("/rss/customerreviews/") {
            return feed(vec![]);
        }
        if u.contains("term=Rival") {
            return json(serde_json::json!({"results":[
                {"trackId":5,"trackName":"Something else","sellerName":"Other Inc","trackViewUrl":"https://apps.apple.com/de/app/something/id5"},
                {"trackId":111111,"trackName":"Rival: Calories","sellerName":"R Inc","trackViewUrl":"https://apps.apple.com/de/app/rival/id111111"}
            ]}));
        }
        if u.contains("id=111111") {
            return json(
                serde_json::json!({"results":[{"trackId":111111,"trackName":"Rival: Calories","sellerName":"R Inc","screenshotUrls":[],"trackViewUrl":"https://apps.apple.com/de/app/rival/id111111"}]}),
            );
        }
        resp("img")
    });
    let failed = {
        let mut ask = |_: &str| Some("".to_string());
        let mut log = |l: &str| lines.borrow_mut().push(l.to_string());
        run_with(&yaml_path, &mut ask, &http, &mut log)
    };
    assert_eq!(failed, Vec::<String>::new());
    assert_eq!(fs::read(&yaml_path).unwrap(), before, "yaml byte-identical");
    let lines = lines.borrow();
    assert!(lines.iter().any(|l| l.contains(
        "Rival: proposed App Store match \"Rival: Calories\" by R Inc, id 111111, https://apps.apple.com/de/app/rival/id111111"
    )));
    assert!(lines.iter().any(|l| l.contains("Rival: candidates:")
        && l.contains("111111 \"Rival: Calories\" by R Inc")
        && l.contains("5 \"Something else\" by Other Inc")));
    let loaded = load(&yaml_path);
    assert!(get(&loaded, "competitors.0.app_store_id").is_none());
    assert!(missing(&loaded, None).contains(&"competitors.0.app_store_id".to_string()));
}

// ---- fetch: skip at the same id, refetch at a new one, failures leave no meta, torn meta ----

#[test]
fn fetch_skip_refetch_failure_and_torn_meta() {
    let t = tmp();
    let dir = t.path();
    let urls = RefCell::new(Vec::<String>::new());
    let break_shots = RefCell::new(false);
    let http = Mock(|u| {
        urls.borrow_mut().push(u.to_string());
        if u.contains("/rss/customerreviews/") {
            return feed(vec![review_entry(5, "t", "b", "1.0")]);
        }
        if u.contains("term=Rival") {
            return json(serde_json::json!({"results":[
                {"trackId":5,"trackName":"Something else"},
                {"trackId":111111,"trackName":"Rival: Calories","sellerName":"R Inc"}
            ]}));
        }
        if u.contains("term=Nobody") {
            return json(serde_json::json!({"results":[{"trackId":7,"trackName":"Unrelated"}]}));
        }
        if u.contains("id=999999") {
            return json(serde_json::json!({"results":[]}));
        }
        let app = |id: u64, name: &str| serde_json::json!({"results":[{"trackId":id,"trackName":name,"screenshotUrls":["https://s/1.png","https://s/2.jpg"],"artworkUrl512":"https://s/i.jpg","formattedPrice":"Free","description":"Best app\nmore"}]});
        if u.contains("id=111111") {
            return json(app(111111, "Rival: Calories"));
        }
        if u.contains("id=222222") {
            return json(app(222222, "Rival 2"));
        }
        if *break_shots.borrow() && u.ends_with("2.jpg") {
            return err(500);
        }
        resp("img")
    });
    let s = yaml("market:\n  countries: [DE]\ncompetitors:\n  - name: Rival\n  - name: Gone\n    app_store_id: '999999'\n  - name: Nobody\n  - name: WebOnly\n    app_store_id: ''\n");
    let mut quiet = |_: &str| {};
    fetch_store(&s, dir, &http, false, &mut quiet);
    assert!(urls.borrow().iter().any(|u| u.contains("term=Nobody")));
    assert!(!urls.borrow().iter().any(|u| u.contains("term=WebOnly")));
    assert!(
        get(&s, "competitors.0.app_store_id").is_none(),
        "proposal never written into the spec"
    );
    assert_eq!(
        get(&s, "competitors.3.app_store_id").and_then(|v| v.as_str()),
        Some("")
    );
    let meta = store_meta(dir, "Rival", "de").unwrap();
    assert_eq!(meta.id, "111111");
    assert_eq!(meta.screenshots, vec!["01.png", "02.jpg"]);
    assert_eq!(meta.icon.as_deref(), Some("icon.jpg"));
    assert_eq!(meta.price.as_deref(), Some("Free"));
    assert!(appbook::books::design_book(&s, dir).contains("src=\"../store/rival/de/02.jpg\""));
    assert!(appbook::books::design_book(&s, dir).contains("Best app"));

    // same id, even unquoted in YAML (a number): skipped
    let mut s = yaml(
        "market:\n  countries: [DE]\ncompetitors:\n  - name: Rival\n    app_store_id: 111111\n",
    );
    urls.borrow_mut().clear();
    fetch_store(&s, dir, &http, false, &mut quiet);
    assert_eq!(urls.borrow().clone(), Vec::<String>::new());

    // corrected id, as a store URL: fetched again; a failed download leaves no meta.json, so the next run retries
    set(
        &mut s,
        "competitors.0.app_store_id",
        Value::String("https://apps.apple.com/de/app/x/id222222".into()),
    );
    *break_shots.borrow_mut() = true;
    assert_eq!(
        fetch_store(&s, dir, &http, false, &mut quiet),
        vec!["Rival: https://s/2.jpg: HTTP 500".to_string()]
    );
    assert!(!dir.join("store/rival/de/meta.json").exists());
    *break_shots.borrow_mut() = false;
    fetch_store(&s, dir, &http, false, &mut quiet);
    assert_eq!(store_meta(dir, "Rival", "de").unwrap().id, "222222");

    // a meta.json torn by a killed write is fetched again, not reported
    fs::write(dir.join("store/rival/de/meta.json"), "{\"id\": \"2222").unwrap();
    assert_eq!(
        fetch_store(&s, dir, &http, false, &mut quiet),
        Vec::<String>::new()
    );
    assert_eq!(store_meta(dir, "Rival", "de").unwrap().id, "222222");
}

// ---- fetch: --refresh bypasses the detection lookup cache ----

#[test]
fn fetch_refresh_bypasses_lookup_cache() {
    let t = tmp();
    let dir = t.path();
    let cache = lookup_path(dir, "111111", "us");
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    fs::write(
        &cache,
        serde_json::to_string(&serde_json::json!({"results":[{"trackId":111111,"trackName":"Cached","screenshotUrls":[]}]})).unwrap(),
    )
    .unwrap();
    let lookups = RefCell::new(0usize);
    let http = Mock(|u| {
        if u.contains("/rss/customerreviews/") {
            return feed(vec![]);
        }
        if u.contains("/lookup") {
            *lookups.borrow_mut() += 1;
            return json(
                serde_json::json!({"results":[{"trackId":111111,"trackName":"Fresh","screenshotUrls":[]}]}),
            );
        }
        resp("img")
    });
    let s = yaml("app:\n  name: Own\n  app_store_id: '111111'\nmarket:\n  countries: [US]\n");
    let mut quiet = |_: &str| {};
    fetch_store(&s, dir, &http, false, &mut quiet);
    assert_eq!(*lookups.borrow(), 0);
    assert_eq!(store_meta(dir, "Own", "us").unwrap().name, "Cached");
    fetch_store(&s, dir, &http, true, &mut quiet);
    assert_eq!(*lookups.borrow(), 1);
    assert_eq!(store_meta(dir, "Own", "us").unwrap().name, "Fresh");
}

// ---- fetch: every country in its own folder, cached and cleared per country ----

#[test]
fn fetch_per_country_folders_cache_and_clearing() {
    let t = tmp();
    let dir = t.path();
    let urls = RefCell::new(Vec::<String>::new());
    let http = Mock(|u| {
        urls.borrow_mut().push(u.to_string());
        if u.contains("/rss/customerreviews/") {
            return feed(vec![review_entry(5, "t", "b", "1.0")]);
        }
        if u.contains("term=Rival") {
            return json(
                serde_json::json!({"results":[{"trackId":111111,"trackName":"Rival","sellerName":"R"}]}),
            );
        }
        if u.contains("id=111111") && u.contains("country=gb") {
            return json(serde_json::json!({"results":[]}));
        }
        if u.contains("id=111111") {
            return json(
                serde_json::json!({"results":[{"trackId":111111,"trackName":"Rival","screenshotUrls":["https://s/1.png"],"artworkUrl512":"https://s/i.jpg"}]}),
            );
        }
        resp("img")
    });
    let s = yaml("market:\n  countries: [US, GB, DE]\ncompetitors:\n  - name: Rival\n");
    let mut quiet = |_: &str| {};
    let failed = fetch_store(&s, dir, &http, false, &mut quiet);
    assert_eq!(failed, Vec::<String>::new());
    let searches: Vec<_> = urls
        .borrow()
        .iter()
        .filter(|u| u.contains("/search?"))
        .cloned()
        .collect();
    assert_eq!(searches.len(), 1);
    assert!(searches[0].contains("country=us"));
    for cc in ["us", "de"] {
        for f in ["meta.json", "icon.jpg", "01.png"] {
            assert!(
                dir.join("store/rival").join(cc).join(f).exists(),
                "{cc}/{f}"
            );
        }
    }
    let gb = store_meta(dir, "Rival", "gb").expect("empty GB lookup is cached");
    assert_eq!(gb.id, "111111");
    assert_eq!(gb.not_sold, Some(true));
    assert!(!dir.join("store/rival/gb/01.png").exists());

    // an unaccepted id is searched again; per-country cache means the known absence is not looked up
    urls.borrow_mut().clear();
    fetch_store(&s, dir, &http, false, &mut quiet);
    assert_eq!(
        urls.borrow().clone(),
        vec![
            "https://itunes.apple.com/search?term=Rival&entity=software&country=us&limit=5"
                .to_string()
        ]
    );

    // --refresh clears each country's folder before refetching
    fs::write(dir.join("store/rival/us/stale.jpg"), "").unwrap();
    fetch_store(&s, dir, &http, true, &mut quiet);
    assert!(!dir.join("store/rival/us/stale.jpg").exists());
    assert!(dir.join("store/rival/de/01.png").exists());
}

#[test]
fn fetch_country_absence_is_a_cached_note_and_compare_fact() {
    let t = tmp();
    let dir = t.path();
    let urls = RefCell::new(Vec::<String>::new());
    let http = Mock(|u| {
        urls.borrow_mut().push(u.to_string());
        if u.contains("/rss/customerreviews/") {
            return feed(vec![review_entry(5, "Works", "solid", "1.0")]);
        }
        if u.contains("id=111111") && u.contains("country=gb") {
            return json(serde_json::json!({"results":[]}));
        }
        if u.contains("id=111111") {
            return json(
                serde_json::json!({"results":[{"trackId":111111,"trackName":"Rival","screenshotUrls":["https://s/1.png"],"artworkUrl512":"https://s/i.jpg"}]}),
            );
        }
        resp("img")
    });
    let s = yaml("market:\n  countries: [US, GB]\ncompetitors:\n  - name: Rival\n    app_store_id: '111111'\n");
    let mut logs = Vec::<String>::new();
    let failed = fetch_store(&s, dir, &http, false, &mut |l| logs.push(l.to_string()));

    assert_eq!(failed, Vec::<String>::new());
    assert!(logs.iter().any(|l| l == "Rival: not sold in GB"));
    let gb = store_meta(dir, "Rival", "gb").expect("negative store fact cached");
    assert_eq!(gb.id, "111111");
    assert_eq!(gb.not_sold, Some(true));
    assert!(!urls
        .borrow()
        .iter()
        .any(|u| u.contains("/gb/rss/customerreviews/")));

    let compare = design_book(&s, dir);
    let gb_section = section(&compare, "id=\"cc-gb\"", "id=\"research\"");
    assert!(gb_section.contains("Not sold in GB: Rival."));
    assert!(!gb_section.contains("<b>Rival</b>"));
    let store = section(&compare, "id=\"store\"", "id=\"reviews\"");
    assert!(store.contains("<h3>Rival · GB</h3><p class=\"none\">Not sold in GB.</p>"));
    let rev = section(&compare, "id=\"reviews\"", "id=\"creatives\"");
    assert!(rev.contains("<h3>Rival · GB</h3><p class=\"none\">Not sold in GB.</p>"));

    urls.borrow_mut().clear();
    let failed = fetch_store(&s, dir, &http, false, &mut |_| {});
    assert_eq!(failed, Vec::<String>::new());
    assert_eq!(urls.borrow().clone(), Vec::<String>::new());
}

#[test]
fn fetch_lookup_http_error_still_fails() {
    let t = tmp();
    let dir = t.path();
    let http = Mock(|u| {
        assert!(u.contains("/lookup?"));
        err(503)
    });
    let s = yaml(
        "market:\n  countries: [DE]\ncompetitors:\n  - name: Rival\n    app_store_id: '111111'\n",
    );

    let failed = fetch_store(&s, dir, &http, false, &mut |_| {});

    assert_eq!(
        failed,
        vec!["Rival: https://itunes.apple.com/lookup?id=111111&country=de: HTTP 503".to_string()]
    );
    assert!(store_meta(dir, "Rival", "de").is_none());
}

// ---- fetch: reviews per country into reviews.json, cached, torn refetched, refresh ----

#[test]
fn fetch_reviews_per_country_cache_torn_refresh() {
    let t = tmp();
    let dir = t.path();
    let urls = RefCell::new(Vec::<String>::new());
    let many: Vec<_> = (0..60)
        .map(|i| review_entry(5, &format!("t{i}"), "b", "1.0"))
        .collect();
    let http = Mock(|u| {
        urls.borrow_mut().push(u.to_string());
        if u.contains("/us/rss/customerreviews/") {
            return json(
                serde_json::json!({"feed":{"entry":[{"im:name":{"label":"Rival"}},review_entry(1,"Bad","crash","2.1"),review_entry(5,"Great","love","1.0")]}}),
            );
        }
        if u.contains("/gb/rss/customerreviews/") {
            return err(500);
        }
        if u.contains("/de/rss/customerreviews/") {
            return json(serde_json::json!({"feed":{}}));
        }
        if u.contains("/fr/rss/customerreviews/") {
            return feed(many.clone());
        }
        if u.contains("/lookup") {
            return json(
                serde_json::json!({"results":[{"trackId":111111,"trackName":"Rival","screenshotUrls":[]}]}),
            );
        }
        resp("img")
    });
    let s = yaml("market:\n  countries: [US, GB, DE, FR]\ncompetitors:\n  - name: Rival\n    app_store_id: '111111'\n");
    let mut quiet = |_: &str| {};
    let failed = fetch_store(&s, dir, &http, false, &mut quiet);
    assert!(urls.borrow().contains(
        &"https://itunes.apple.com/us/rss/customerreviews/page=1/id=111111/sortby=mostrecent/json"
            .to_string()
    ));
    assert_eq!(
        failed,
        vec!["Rival: reviews GB: https://itunes.apple.com/gb/rss/customerreviews/page=1/id=111111/sortby=mostrecent/json: HTTP 500".to_string()]
    );
    let us = reviews(dir, "Rival", "us").unwrap();
    assert_eq!(
        serde_json::to_value(&us).unwrap(),
        serde_json::json!([
            {"rating":1,"title":"Bad","body":"crash","date":"2026-11-01T10:00:00-07:00","version":"2.1"},
            {"rating":5,"title":"Great","body":"love","date":"2026-11-01T10:00:00-07:00","version":"1.0"},
        ])
    );
    assert_eq!(reviews(dir, "Rival", "fr").unwrap().len(), 50);
    // the listing is there whether or not its reviews were
    for cc in ["us", "gb", "de", "fr"] {
        assert!(dir.join("store/rival").join(cc).join("meta.json").exists());
    }
    assert!(!dir.join("store/rival/gb/reviews.json").exists());
    assert_eq!(
        reviews(dir, "Rival", "de").map(|r| r.len()),
        Some(0),
        "an empty feed is a fact: [], cached"
    );

    // cache: a country with reviews is not asked again, one without is, and its listing is not
    urls.borrow_mut().clear();
    fetch_store(&s, dir, &http, false, &mut quiet);
    assert_eq!(
        urls.borrow().clone(),
        vec!["https://itunes.apple.com/gb/rss/customerreviews/page=1/id=111111/sortby=mostrecent/json".to_string()]
    );

    // a torn reviews.json is fetched again
    fs::write(dir.join("store/rival/us/reviews.json"), "[{").unwrap();
    urls.borrow_mut().clear();
    fetch_store(&s, dir, &http, false, &mut quiet);
    assert_eq!(
        urls.borrow().iter().filter(|u| u.contains("/us/")).count(),
        1
    );
    assert_eq!(reviews(dir, "Rival", "us").unwrap().len(), 2);

    // --refresh asks every country again
    urls.borrow_mut().clear();
    fetch_store(&s, dir, &http, true, &mut quiet);
    assert_eq!(
        urls.borrow()
            .iter()
            .filter(|u| u.contains("/rss/customerreviews/"))
            .count(),
        4
    );
    assert_eq!(reviews(dir, "Rival", "fr").unwrap().len(), 50);
}

// ---- no subcommand: a fully answered appbook.yaml runs fetch, thumbs, build in order ----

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

#[test]
fn bare_run_order_with_mealmark_fixture() {
    let t = tmp();
    let dir = t.path();
    let yaml_path = dir.join("appbook.yaml");
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("examples/mealmark/product/appbook/appbook.yaml");
    fs::copy(&fixture, &yaml_path).unwrap();
    copy_dir(
        &fixture.with_file_name("landing-site"),
        &dir.join("landing-site"),
    );
    let asked = RefCell::new(Vec::<String>::new());
    let urls = RefCell::new(Vec::<String>::new());
    let lines = RefCell::new(Vec::<String>::new());
    let http = Mock(|u| {
        urls.borrow_mut().push(u.to_string());
        if u.contains("/rss/customerreviews/") {
            return feed(vec![review_entry(5, "t", "b", "1.0")]);
        }
        let caps = regex::Regex::new(r"id=(\d+)").unwrap().captures(u);
        if let Some(c) = caps {
            let id: u64 = c[1].parse().unwrap();
            return json(
                serde_json::json!({"results":[{"trackId":id,"trackName":format!("App {id}"),"screenshotUrls":["https://s/1.png"],"artworkUrl512":"https://s/i.jpg","formattedPrice":"Free"}]}),
            );
        }
        resp("img")
    });
    let failed = {
        let mut ask = |q: &str| {
            asked.borrow_mut().push(q.to_string());
            Some("".to_string())
        };
        let mut log = |l: &str| lines.borrow_mut().push(l.to_string());
        run_with(&yaml_path, &mut ask, &http, &mut log)
    };
    assert_eq!(failed, Vec::<String>::new());
    assert_eq!(asked.borrow().clone(), Vec::<String>::new());
    assert_eq!(urls.borrow().clone(), Vec::<String>::new());
    let lines = lines.borrow();
    let at = |pat: &str| {
        lines
            .iter()
            .position(|l| l.to_lowercase().contains(pat))
            .map(|x| x as isize)
            .unwrap_or(-1)
    };
    assert!(at("fetch") >= 0);
    assert!(at("fetch") < at("captures to render"));
    assert!(at("captures to render") < at("build"));
    assert!(lines
        .iter()
        .any(|l| l.starts_with("kind: ios (") && l.contains("parts:")));
    assert_eq!(
        lines[lines.len() - 2..],
        [
            format!("{}/book/compare.html", dir.display()),
            format!("{}/book/design.html", dir.display())
        ]
    );
    assert!(dir.join("book/compare.html").exists());
    assert!(dir.join("book/design.html").exists());
}

// ---- no subcommand: an empty appbook.yaml is interviewed first ----

#[test]
fn empty_yaml_interviewed_first() {
    let t = tmp();
    let yaml_path = t.path().join("appbook.yaml");
    let asked = RefCell::new(Vec::<String>::new());
    let http = Mock(|_| err(500));
    {
        let mut ask = |q: &str| {
            asked.borrow_mut().push(q.to_string());
            Some("".to_string())
        };
        let mut log = |_: &str| {};
        run_with(&yaml_path, &mut ask, &http, &mut log);
    }
    assert_eq!(asked.borrow()[0], "App name");
    assert_eq!(load(&yaml_path), Value::Mapping(Default::default()));
}

// ---- project resolution ----

fn git_repo() -> (TempDir, PathBuf) {
    let t = tmp();
    let repo = t.path().canonicalize().unwrap();
    Command::new("git")
        .args(["init", "-q"])
        .arg(&repo)
        .output()
        .unwrap();
    fs::create_dir_all(repo.join("a/b")).unwrap();
    (t, repo)
}

#[test]
fn project_flag_beats_git_toplevel_beats_cwd() {
    let (_t, repo) = git_repo();
    let other_t = tmp();
    let other = other_t.path().canonicalize().unwrap();
    assert_eq!(
        resolve_project(&repo.join("a/b"), Some(other.to_str().unwrap())),
        other
    );
    assert_eq!(resolve_project(&repo.join("a/b"), None), repo);
    assert_eq!(resolve_project(&other, None), other);
}

type AskBox = Box<dyn FnMut(&str) -> Option<String>>;

fn no_ask() -> Option<AskBox> {
    Some(Box::new(|_| panic!("asked again")))
}

#[test]
fn project_first_run_layout_gitignore_and_overrides() {
    let (_t, repo) = git_repo();
    let asked = RefCell::new(Vec::<String>::new());
    let data = {
        let mut ask = |q: &str| {
            asked.borrow_mut().push(q.to_string());
            Some("".to_string())
        };
        locate(
            &repo.join("a/b"),
            LocateOptions {
                project: None,
                dir: None,
                ask: Some(Box::new(&mut ask)),
                root: None,
            },
        )
        .unwrap()
    };
    assert_eq!(data, repo.join("product/appbook"));
    assert_eq!(asked.borrow().len(), 1);
    assert!(asked.borrow()[0].contains("product/appbook"));
    for d in ["store", "screens", "creatives", "boards", "book"] {
        assert!(data.join(d).is_dir());
    }
    assert_eq!(
        fs::read_to_string(data.join(".gitignore")).unwrap(),
        "book/\nstore/\n"
    );
    // a .gitignore of their own is never overwritten
    fs::write(data.join(".gitignore"), "mine\n").unwrap();
    let mut quiet_ask = |_: &str| Some("".to_string());
    locate(
        &repo,
        LocateOptions {
            project: None,
            dir: None,
            ask: Some(Box::new(&mut quiet_ask)),
            root: None,
        },
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(data.join(".gitignore")).unwrap(),
        "mine\n"
    );

    // --dir overrides the folder, relative to the project; the answer to the question does too
    assert_eq!(
        locate(
            &repo,
            LocateOptions {
                project: None,
                dir: Some("docs/ab"),
                ask: None,
                root: None,
            },
        )
        .unwrap(),
        repo.join("docs/ab")
    );
    let mut xy = |_: &str| Some("x/y".to_string());
    assert_eq!(
        locate(
            &repo,
            LocateOptions {
                project: None,
                dir: None,
                ask: Some(Box::new(&mut xy)),
                root: None,
            },
        )
        .unwrap(),
        repo.join("x/y")
    );
}

#[test]
fn project_rerun_from_subdirectory_finds_same_folder() {
    let (_t, repo) = git_repo();
    let mut quiet_ask = |_: &str| Some("".to_string());
    let first = locate(
        &repo,
        LocateOptions {
            project: None,
            dir: None,
            ask: Some(Box::new(&mut quiet_ask)),
            root: None,
        },
    )
    .unwrap();
    fs::write(first.join("appbook.yaml"), "{}\n").unwrap();
    assert_eq!(
        locate(
            &repo.join("a/b"),
            LocateOptions {
                project: None,
                dir: None,
                ask: no_ask(),
                root: None,
            },
        )
        .unwrap(),
        first
    );
    // then any yaml under product/
    let odd = repo.join("product/other/deep");
    fs::create_dir_all(&odd).unwrap();
    fs::write(odd.join("appbook.yaml"), "{}\n").unwrap();
    fs::remove_file(first.join("appbook.yaml")).unwrap();
    assert_eq!(
        locate(
            &repo.join("a"),
            LocateOptions {
                project: None,
                dir: None,
                ask: no_ask(),
                root: None,
            },
        )
        .unwrap(),
        odd
    );
}

#[test]
fn project_refuses_product_data_inside_the_appbook_repo() {
    let (_t, root) = git_repo();
    let mut quiet_ask = |_: &str| Some("".to_string());
    let r1 = locate(
        &root,
        LocateOptions {
            project: None,
            dir: None,
            ask: Some(Box::new(&mut quiet_ask)),
            root: Some(&root),
        },
    );
    assert!(r1.is_err());
    assert!(r1
        .unwrap_err()
        .contains("run it from the product's project"));
    let elsewhere = tmp();
    let abs = root.join("x");
    let r2 = locate(
        elsewhere.path(),
        LocateOptions {
            project: None,
            dir: Some(abs.to_str().unwrap()),
            ask: None,
            root: Some(&root),
        },
    );
    assert!(r2.is_err());
    assert!(r2
        .unwrap_err()
        .contains("run it from the product's project"));
    assert!(!root.join("product").exists());
}

// ---- cli behavior through the built binary ----

fn cli(cwd: &Path, args: &[&str]) -> std::process::Output {
    let home = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_appbook"))
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .env("HOME", home.path())
        .output()
        .unwrap()
}

#[test]
fn cli_prompt_has_one_space_after_the_colon() {
    let (_t, repo) = git_repo();
    fs::create_dir_all(repo.join("product/appbook")).unwrap();
    fs::write(repo.join("product/appbook/appbook.yaml"), "").unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_appbook"))
        .arg("interview")
        .current_dir(&repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .env("HOME", home.path())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"\n").unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with("App name: "), "stdout: {stdout:?}");
    assert!(!stdout.starts_with("App name:  "), "stdout: {stdout:?}");
}

#[test]
fn cli_subdirectory_repo_refusal_and_explicit_path() {
    let (_t, repo) = git_repo();
    let sub = repo.join("a/b");
    // from a subdirectory finds the project's folder
    let r1 = cli(&sub, &["interview"]);
    assert_eq!(r1.status.code(), Some(0));
    assert!(repo.join("product/appbook/boards").is_dir());
    assert!(!sub.join("product").exists());
    fs::write(
        repo.join("product/appbook/appbook.yaml"),
        "app:\n  name: X\n",
    )
    .unwrap();
    let r2 = cli(&sub, &["missing"]);
    assert_eq!(r2.status.code(), Some(1));
    let out = String::from_utf8_lossy(&r2.stdout);
    assert!(out.contains("app.pitch"));
    assert!(!out.contains("app.name"));
    // inside the appbook repo exits 2
    let r3 = cli(Path::new(env!("CARGO_MANIFEST_DIR")), &["interview"]);
    assert_eq!(r3.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&r3.stderr).contains("project"));
    // an explicit path still works
    let elsewhere = tmp();
    let r4 = cli(
        elsewhere.path(),
        &[
            "missing",
            repo.join("product/appbook/appbook.yaml").to_str().unwrap(),
        ],
    );
    assert_eq!(r4.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&r4.stdout).contains("app.pitch"));
}

// ---- fetch: Mac App Store search fallback and desktop/Mac preference ----

#[test]
fn fetch_mac_only_competitor_falls_back_to_mac_software_and_labels_proposal() {
    let t = tmp();
    let dir = t.path();
    let urls = RefCell::new(Vec::<String>::new());
    let http = Mock(|u| {
        urls.borrow_mut().push(u.to_string());
        if u.contains("/rss/customerreviews/") {
            return feed(vec![]);
        }
        if u.contains("entity=software") && u.contains("term=Adobe%20Lightroom") {
            return json(serde_json::json!({"results":[
                {"trackId":878783582,"trackName":"Lightroom Photo & Video Editor","sellerName":"Adobe Inc."}
            ]}));
        }
        if u.contains("entity=macSoftware") && u.contains("term=Adobe%20Lightroom") {
            return json(serde_json::json!({"results":[
                {"trackId":1451544217,"trackName":"Adobe Lightroom: Photo Editor","sellerName":"Adobe Inc.","trackViewUrl":"https://apps.apple.com/de/app/adobe-lightroom-photo-editor/id1451544217"}
            ]}));
        }
        if u.contains("id=1451544217") {
            return json(serde_json::json!({"results":[
                {"trackId":1451544217,"trackName":"Adobe Lightroom: Photo Editor","sellerName":"Adobe Inc.","kind":"mac-software","screenshotUrls":[]}
            ]}));
        }
        resp("img")
    });
    let s = yaml("market:\n  countries: [DE]\ncompetitors:\n  - name: Adobe Lightroom\n");
    let mut logs = Vec::<String>::new();
    let failed = fetch_store(&s, dir, &http, false, &mut |l| logs.push(l.to_string()));
    assert_eq!(failed, Vec::<String>::new());
    let searches: Vec<String> = urls
        .borrow()
        .iter()
        .filter(|u| u.contains("/search?"))
        .cloned()
        .collect();
    assert_eq!(
        searches,
        vec![
            "https://itunes.apple.com/search?term=Adobe%20Lightroom&entity=software&country=de&limit=5"
                .to_string(),
            "https://itunes.apple.com/search?term=Adobe%20Lightroom&entity=macSoftware&country=de&limit=5"
                .to_string(),
        ]
    );
    assert!(logs.iter().any(|l| l.contains(
        "Adobe Lightroom: proposed App Store match \"Adobe Lightroom: Photo Editor\" by Adobe Inc. (Mac App Store), id 1451544217, https://apps.apple.com/de/app/adobe-lightroom-photo-editor/id1451544217"
    )));
    assert_eq!(
        store_meta(dir, "Adobe Lightroom", "de").unwrap().id,
        "1451544217"
    );
    assert!(get(&s, "competitors.0.app_store_id").is_none());
}

#[test]
fn fetch_desktop_app_searches_mac_software_first_and_falls_back_to_ios() {
    let t = tmp();
    let dir = t.path();
    let urls = RefCell::new(Vec::<String>::new());
    let http = Mock(|u| {
        urls.borrow_mut().push(u.to_string());
        if u.contains("/rss/customerreviews/") {
            return feed(vec![]);
        }
        if u.contains("entity=macSoftware") && u.contains("term=DualApp") {
            return json(serde_json::json!({"results":[
                {"trackId":200001,"trackName":"DualApp for Mac","sellerName":"Maker"}
            ]}));
        }
        if u.contains("entity=macSoftware") && u.contains("term=MobileOnly") {
            return json(serde_json::json!({"results":[]}));
        }
        if u.contains("entity=software") && u.contains("term=MobileOnly") {
            return json(serde_json::json!({"results":[
                {"trackId":300002,"trackName":"MobileOnly Companion","sellerName":"Maker"}
            ]}));
        }
        if u.contains("id=200001") {
            return json(serde_json::json!({"results":[
                {"trackId":200001,"trackName":"DualApp for Mac","screenshotUrls":[]}
            ]}));
        }
        if u.contains("id=300002") {
            return json(serde_json::json!({"results":[
                {"trackId":300002,"trackName":"MobileOnly Companion","screenshotUrls":[]}
            ]}));
        }
        resp("img")
    });
    let s = yaml(
        "market:\n  countries: [US]\nparts:\n  desktop:\n    sections:\n      - section: Editor\n        boards: boards/*.html\ncompetitors:\n  - name: DualApp\n  - name: MobileOnly\n",
    );
    let mut logs = Vec::<String>::new();
    let failed = fetch_store(&s, dir, &http, false, &mut |l| logs.push(l.to_string()));
    assert_eq!(failed, Vec::<String>::new());
    let searches: Vec<String> = urls
        .borrow()
        .iter()
        .filter(|u| u.contains("/search?"))
        .cloned()
        .collect();
    assert_eq!(
        searches,
        vec![
            "https://itunes.apple.com/search?term=DualApp&entity=macSoftware&country=us&limit=5"
                .to_string(),
            "https://itunes.apple.com/search?term=MobileOnly&entity=macSoftware&country=us&limit=5"
                .to_string(),
            "https://itunes.apple.com/search?term=MobileOnly&entity=software&country=us&limit=5"
                .to_string(),
        ]
    );
    assert!(logs.iter().any(|l| l.contains(
        "DualApp: proposed App Store match \"DualApp for Mac\" by Maker (Mac App Store), id 200001"
    )));
    assert!(logs.iter().any(|l| l.contains(
        "MobileOnly: proposed App Store match \"MobileOnly Companion\" by Maker, id 300002"
    ) && !l.contains("(Mac App Store)")));
    assert_eq!(store_meta(dir, "DualApp", "us").unwrap().id, "200001");
    assert_eq!(store_meta(dir, "MobileOnly", "us").unwrap().id, "300002");
}

#[test]
fn import_empty_lookup_is_country_absence_but_missing_lookup_fails() {
    let t = tmp();
    let dir = t.path();
    let import_src = dir.join("imported");
    fs::create_dir_all(&import_src).unwrap();
    fs::write(
        import_src.join("lookup-111111-us.json"),
        r#"{"results":[{"trackId":111111,"trackName":"Rival","sellerName":"R Inc"}]}"#,
    )
    .unwrap();
    fs::write(
        import_src.join("lookup-111111-gb.json"),
        r#"{"results":[]}"#,
    )
    .unwrap();
    let s = yaml("market:\n  countries: [US, GB, DE]\ncompetitors:\n  - name: Rival\n    app_store_id: '111111'\n");
    let mut logs = Vec::<String>::new();

    let failed = import_store(&s, dir, &import_src, false, &mut |l| {
        logs.push(l.to_string())
    });

    assert_eq!(
        failed,
        vec![
            "Rival: id 111111 is not in the DE import (missing lookup-111111-de.json)".to_string()
        ]
    );
    assert!(logs.iter().any(|l| l == "Rival: not sold in GB"));
    let gb = store_meta(dir, "Rival", "gb").expect("empty import lookup is cached");
    assert_eq!(gb.id, "111111");
    assert_eq!(gb.not_sold, Some(true));
    assert!(!store_meta(dir, "Rival", "us").unwrap().is_not_sold());
}

// ---- fetch --import: offline import matches live meta.json fields, reviews, and landings ----

#[test]
fn import_store_matches_live_fetch_meta_fields_and_imports_reviews_and_landings() {
    let live_tmp = tmp();
    let live_dir = live_tmp.path();
    let imp_tmp = tmp();
    let imp_dir = imp_tmp.path();
    let src_tmp = tmp();
    let import_src = src_tmp.path();

    let lightroom_lookup = serde_json::json!({
        "resultCount": 1,
        "results": [{
            "trackId": 1451544217,
            "trackName": "Adobe Lightroom: Photo Editor",
            "sellerName": "Adobe Inc.",
            "trackViewUrl": "https://apps.apple.com/us/app/adobe-lightroom-photo-editor/id1451544217",
            "formattedPrice": "Free",
            "averageUserRating": 4.8,
            "userRatingCount": 12000,
            "primaryGenreName": "Photo & Video",
            "description": "Edit photos anywhere.\nMore details.",
            "kind": "mac-software",
            "artworkUrl512": "https://is1-ssl.mzstatic.com/icon.jpg",
            "screenshotUrls": ["https://is1-ssl.mzstatic.com/01.jpg", "https://is1-ssl.mzstatic.com/02.jpg"]
        }]
    });
    let pixelmator_search = serde_json::json!({
        "resultCount": 2,
        "results": [
            {"trackId": 999, "trackName": "Other App", "sellerName": "Other"},
            {
                "trackId": 1289583905,
                "trackName": "Pixelmator Pro",
                "sellerName": "Pixelmator Team",
                "trackViewUrl": "https://apps.apple.com/us/app/pixelmator-pro/id1289583905",
                "formattedPrice": "$49.99",
                "averageUserRating": 4.9,
                "userRatingCount": 8500,
                "primaryGenreName": "Graphics & Design",
                "description": "Pro image editor for Mac.",
                "kind": "mac-software",
                "artworkUrl512": "https://is1-ssl.mzstatic.com/pm-icon.jpg",
                "screenshotUrls": ["https://is1-ssl.mzstatic.com/pm-01.png"]
            }
        ]
    });
    let pixelmator_lookup = serde_json::json!({
        "resultCount": 1,
        "results": [pixelmator_search["results"][1].clone()]
    });
    let lightroom_reviews = serde_json::json!({
        "feed": {
            "entry": [
                {"im:name": {"label": "Adobe Lightroom"}},
                review_entry(5, "Fast", "Love the workflow", "8.0"),
                review_entry(2, "Pricey", "Subscription only", "8.0")
            ]
        }
    });

    fs::write(
        import_src.join("lookup-1451544217-us.json"),
        serde_json::to_string(&lightroom_lookup).unwrap(),
    )
    .unwrap();
    fs::write(
        import_src.join("search-us-pixelmator.json"),
        serde_json::to_string(&pixelmator_search).unwrap(),
    )
    .unwrap();
    fs::write(
        import_src.join("lookup-1289583905-us.json"),
        serde_json::to_string(&pixelmator_lookup).unwrap(),
    )
    .unwrap();
    fs::write(
        import_src.join("reviews-1451544217-us.json"),
        serde_json::to_string(&lightroom_reviews).unwrap(),
    )
    .unwrap();
    fs::create_dir_all(import_src.join("landing-forthtap.com")).unwrap();
    fs::write(
        import_src.join("landing-forthtap.com/home-1280.jpg"),
        "app-shot",
    )
    .unwrap();
    fs::create_dir_all(import_src.join("landing-aftershoot.com")).unwrap();
    fs::write(
        import_src.join("landing-aftershoot.com/home-1280.png"),
        "comp-shot",
    )
    .unwrap();

    let s = yaml(
        "app:\n  name: ForthTap\n  app_store_id: ''\nmarket:\n  countries: [US]\nparts:\n  landing:\n    url: https://forthtap.com\n  reference: {}\ncompetitors:\n  - name: Adobe Lightroom\n    app_store_id: '1451544217'\n  - name: Pixelmator Pro\n  - name: Aftershoot\n    app_store_id: ''\n    url: https://aftershoot.com\n",
    );

    let http = Mock(|u| {
        if u.contains("/rss/customerreviews/") && u.contains("id=1451544217") {
            return json(lightroom_reviews.clone());
        }
        if u.contains("/rss/customerreviews/") {
            return feed(vec![]);
        }
        if u.contains("entity=software") && u.contains("term=Pixelmator%20Pro") {
            return json(serde_json::json!({"results":[]}));
        }
        if u.contains("entity=macSoftware") && u.contains("term=Pixelmator%20Pro") {
            return json(pixelmator_search.clone());
        }
        if u.contains("id=1451544217") {
            return json(lightroom_lookup.clone());
        }
        if u.contains("id=1289583905") {
            return json(pixelmator_lookup.clone());
        }
        resp("img")
    });

    let live_failed = fetch_store(&s, live_dir, &http, false, &mut |_| {});
    assert_eq!(live_failed, Vec::<String>::new());

    let mut imp_logs = Vec::<String>::new();
    let imp_failed = import_store(&s, imp_dir, import_src, false, &mut |l| {
        imp_logs.push(l.to_string())
    });
    assert_eq!(imp_failed, Vec::<String>::new());

    for app_name in ["Adobe Lightroom", "Pixelmator Pro"] {
        let live = store_meta(live_dir, app_name, "us").unwrap();
        let imp = store_meta(imp_dir, app_name, "us").unwrap();
        assert_eq!(imp.id, live.id, "{app_name} id");
        assert_eq!(imp.name, live.name, "{app_name} name");
        assert_eq!(imp.seller, live.seller, "{app_name} seller");
        assert_eq!(imp.url, live.url, "{app_name} url");
        assert_eq!(imp.price, live.price, "{app_name} price");
        assert_eq!(imp.rating, live.rating, "{app_name} rating");
        assert_eq!(imp.ratings, live.ratings, "{app_name} ratings");
        assert_eq!(imp.genre, live.genre, "{app_name} genre");
        assert_eq!(imp.description, live.description, "{app_name} description");
        assert_eq!(imp.kind, live.kind, "{app_name} kind");
        assert!(imp.icon.is_none());
        assert!(imp.screenshots.is_empty());
    }

    assert!(imp_logs.iter().any(|l| l.contains(
        "Pixelmator Pro: proposed App Store match \"Pixelmator Pro\" by Pixelmator Team (Mac App Store), id 1289583905"
    )));
    assert!(imp_logs
        .iter()
        .any(|l| l.contains("is1-ssl.mzstatic.com/icon.jpg") && l.contains("missing")));
    let imp_rev = reviews(imp_dir, "Adobe Lightroom", "us").unwrap();
    assert_eq!(imp_rev.len(), 2);
    assert_eq!(imp_rev[0].title, "Fast");
    assert_eq!(imp_rev[1].rating, 2);
    assert!(imp_dir.join("book/shots/landing/home-1280.jpg").is_file());
    assert!(imp_dir
        .join("book/shots/reference/aftershoot/home-1280.png")
        .is_file());

    let compare = appbook::books::design_book(&s, imp_dir);
    assert!(compare.contains("4.8"));
    assert!(compare.contains("Edit photos anywhere."));
    assert!(compare.contains("$49.99"));
    assert!(compare.contains("Love the workflow"));
}

#[test]
fn cli_fetch_import_and_help_document_import_files() {
    let t = tmp();
    let dir = t.path();
    let import_src = dir.join("imported");
    fs::create_dir_all(&import_src).unwrap();
    fs::write(
        import_src.join("lookup-1451544217-us.json"),
        r#"{"results":[{"trackId":1451544217,"trackName":"Adobe Lightroom: Photo Editor","sellerName":"Adobe Inc.","formattedPrice":"Free","averageUserRating":4.8,"userRatingCount":12000,"description":"Edit photos."}]}"#,
    )
    .unwrap();
    let yaml_path = dir.join("appbook.yaml");
    fs::write(
        &yaml_path,
        "app:\n  name: ForthTap\n  app_store_id: ''\nmarket:\n  countries: [US]\ncompetitors:\n  - name: Adobe Lightroom\n    app_store_id: '1451544217'\n",
    )
    .unwrap();

    let help = cli(dir, &["--help"]);
    assert_eq!(help.status.code(), Some(0));
    let help_text = String::from_utf8_lossy(&help.stdout);
    for needle in [
        "--import",
        "lookup-<id>-<cc>.json",
        "search-<cc>-*.json",
        "reviews-<id>-<cc>.json",
        "landing-<host>/*.png|jpg",
    ] {
        assert!(
            help_text.contains(needle),
            "missing {needle} in:\n{help_text}"
        );
    }

    let out = cli(
        dir,
        &[
            "fetch",
            "--import",
            import_src.to_str().unwrap(),
            yaml_path.to_str().unwrap(),
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta = store_meta(dir, "Adobe Lightroom", "us").unwrap();
    assert_eq!(meta.id, "1451544217");
    assert_eq!(meta.price.as_deref(), Some("Free"));
    assert_eq!(meta.rating, Some(4.8));

    fs::write(
        import_src.join("lookup-999999-us.json"),
        r#"{"results":[]}"#,
    )
    .unwrap();
    fs::write(
        &yaml_path,
        "market:\n  countries: [US]\ncompetitors:\n  - name: Regional Only\n    app_store_id: '999999'\n",
    )
    .unwrap();
    let out = cli(
        dir,
        &[
            "fetch",
            "--import",
            import_src.to_str().unwrap(),
            yaml_path.to_str().unwrap(),
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("Regional Only: not sold in US"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("failed:"));
}
