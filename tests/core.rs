use appbook::books::{boards, build, compare_book, design_book, store_meta};
use appbook::detect::{detect, prime_detection, DetectionKind, HttpGet, HttpResponse};
use appbook::interview::interview;
use appbook::project::{locate, LocateOptions};
use appbook::spec::{load, missing, parse_part, save, store_id, Spec};
use appbook::store::fetch_store;
use serde_norway::Value;
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn yaml(x: &str) -> Spec {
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

#[test]
fn missing_names_every_gap_and_competitor_gaps() {
    assert_eq!(
        missing(&Value::Mapping(Default::default()), None),
        vec![
            "app.name",
            "app.pitch",
            "app.app_store_id",
            "market.category",
            "market.countries",
            "market.locales",
            "market.price_points",
            "market.audience",
            "direction.mood",
            "direction.references",
            "direction.colours",
            "direction.type",
            "direction.avoid",
            "parts.landing",
            "parts.mobile",
            "parts.web",
            "parts.desktop",
            "parts.store",
            "parts.reference",
            "discovery",
            "competitors",
            "screens",
        ]
    );
    let s = yaml("competitors:\n  - name: A\n    app_store_id: '123456'\n    sources: [x]\n    prices: []\n    captures: {}\n");
    assert!(missing(&s, None).contains(&"competitors.0.claims".to_string()));
    assert!(
        missing(&s, None)
            .iter()
            .filter(|k| k.contains("sources"))
            .count()
            == 0
    );
    assert!(!missing(&s, None).contains(&"competitors.0.prices".to_string()));
    assert!(!missing(&s, None).contains(&"competitors".to_string()));
    assert!(!missing(&yaml("competitors: []\n"), None).contains(&"competitors".to_string()));
    assert!(missing(&yaml("competitors:\n"), None).contains(&"competitors".to_string()));
}

#[test]
fn missing_names_each_unanswered_where_branch() {
    let s = yaml("competitors:\n  - name: A\n    sources:\n      store: [https://apps.apple.com/us/app/id123456]\n      creatives: []\n");
    let got: Vec<_> = missing(&s, None)
        .into_iter()
        .filter(|k| k.starts_with("competitors.0.sources"))
        .collect();
    assert_eq!(
        got,
        vec![
            "competitors.0.sources.screens",
            "competitors.0.sources.reviews",
            "competitors.0.sources.pricing"
        ]
    );
    assert!(!missing(&yaml("discovery: []\n"), None).contains(&"discovery".to_string()));
}

#[test]
fn interview_asks_where_branches_and_saves_grouped() {
    let mut s = yaml("competitors:\n  - name: A\n");
    let answers = |q: &str| {
        if q.to_lowercase().starts_with("a: store:") {
            Some("https://apps.apple.com/us/app/id123456".into())
        } else if q.to_lowercase().starts_with("a: creatives:") {
            Some("Meta=https://x.test/ads; YouTube".into())
        } else if q.to_lowercase().starts_with("a: screens:") {
            Some("-".into())
        } else {
            Some("".into())
        }
    };
    let mut ask = answers;
    interview(&mut s, &mut ask, |_| {}, None);
    assert_eq!(
        appbook::spec::get(&s, "competitors.0.sources.store.0").and_then(|v| v.as_str()),
        Some("https://apps.apple.com/us/app/id123456")
    );
    assert_eq!(
        appbook::spec::get(&s, "competitors.0.sources.creatives.0").and_then(|v| v.as_str()),
        Some("Meta=https://x.test/ads")
    );
    assert_eq!(
        appbook::spec::get(&s, "competitors.0.sources.creatives.1").and_then(|v| v.as_str()),
        Some("YouTube")
    );
    assert!(appbook::spec::get(&s, "competitors.0.sources.screens")
        .and_then(|v| v.as_sequence())
        .unwrap()
        .is_empty());
}

#[test]
fn interview_store_cards_question_records_pairs_none_and_stays_optional() {
    let mut s = yaml("app:\n  name: Demo\ncompetitors:\n  - name: Rival\n  - name: Other\n");
    assert!(!missing(&s, None)
        .iter()
        .any(|key| key == "app.store.cards" || key.contains("store_cards")));
    let answers = RefCell::new(vec![
        "header=cards/own.png; Rival search=cards/rival.png; Rival header=none; Rival phone=-",
        "none",
    ]);
    let asked = RefCell::new(Vec::<String>::new());
    {
        let mut ask = |q: &str| {
            if q.starts_with("App Store header or search-card pictures?") {
                asked.borrow_mut().push(q.to_string());
                Some(answers.borrow_mut().remove(0).to_string())
            } else {
                Some(String::new())
            }
        };
        interview(&mut s, &mut ask, |_| {}, None);
    }
    assert_eq!(asked.borrow().len(), 1);
    assert_eq!(
        asked.borrow()[0],
        "App Store header or search-card pictures? none, or header=x.png; Rival search=y.png"
    );
    assert_eq!(
        appbook::spec::get(&s, "app.store.cards.0.kind").and_then(|v| v.as_str()),
        Some("header")
    );
    assert_eq!(
        appbook::spec::get(&s, "app.store.cards.0.file").and_then(|v| v.as_str()),
        Some("cards/own.png")
    );
    assert_eq!(
        appbook::spec::get(&s, "competitors.0.store_cards.0.kind").and_then(|v| v.as_str()),
        Some("search")
    );
    assert_eq!(
        appbook::spec::get(&s, "competitors.0.store_cards.0.file").and_then(|v| v.as_str()),
        Some("cards/rival.png")
    );
    assert_eq!(
        appbook::spec::get(&s, "competitors.0.store_cards.1.kind").and_then(|v| v.as_str()),
        Some("header")
    );
    assert!(
        appbook::spec::get(&s, "competitors.0.store_cards.1.file").is_some_and(Value::is_null),
        "none after = is a null file, not a file named none"
    );
    assert!(
        appbook::spec::get(&s, "competitors.0.store_cards.2.file").is_some_and(Value::is_null),
        "- after = is a null file too"
    );
    assert!(appbook::spec::get(&s, "competitors.1.store_cards").is_none());

    {
        let mut ask = |q: &str| {
            if q.starts_with("App Store header or search-card pictures?") {
                asked.borrow_mut().push(q.to_string());
                Some(answers.borrow_mut().remove(0).to_string())
            } else {
                Some(String::new())
            }
        };
        interview(&mut s, &mut ask, |_| {}, None);
    }
    assert_eq!(asked.borrow().len(), 2);
    assert_eq!(
        appbook::spec::get(&s, "app.store.cards.0.file").and_then(|v| v.as_str()),
        Some("cards/own.png"),
        "none fills only owners without an answer"
    );
    assert!(
        appbook::spec::get(&s, "competitors.1.store_cards")
            .and_then(Value::as_sequence)
            .unwrap()
            .is_empty(),
        "whole-answer none records an empty list, not claims about the store"
    );

    {
        let mut ask = |q: &str| {
            if q.starts_with("App Store header or search-card pictures?") {
                asked.borrow_mut().push(q.to_string());
            }
            Some(String::new())
        };
        interview(&mut s, &mut ask, |_| {}, None);
    }
    assert_eq!(
        asked.borrow().len(),
        2,
        "answered cards are not asked again"
    );
    assert!(missing(&s, None)
        .iter()
        .all(|key| key != "app.store.cards" && !key.contains("store_cards")));
}

#[test]
fn interview_store_cards_skips_duplicates_and_names_open_owners() {
    let mut s = yaml("app:\n  name: Demo\ncompetitors:\n  - name: Rival\n  - name: Other\n");
    let answers = RefCell::new(vec![
        "header=cards/own.png; Rival search=cards/rival.png",
        "header=cards/own.png; Rival search=cards/rival.png; Other header=cards/other.png",
    ]);
    let asked = RefCell::new(Vec::<String>::new());
    for _ in 0..2 {
        let mut ask = |q: &str| {
            if q.starts_with("App Store header or search-card pictures?") {
                asked.borrow_mut().push(q.to_string());
                Some(answers.borrow_mut().remove(0).to_string())
            } else {
                Some(String::new())
            }
        };
        interview(&mut s, &mut ask, |_| {}, None);
    }
    assert_eq!(asked.borrow().len(), 2);
    assert_eq!(
        asked.borrow()[0],
        "App Store header or search-card pictures? none, or header=x.png; Rival search=y.png"
    );
    assert!(
        asked.borrow()[1].contains("(still open: Other)"),
        "partly answered prompt must name the open owner: {}",
        asked.borrow()[1]
    );
    assert_eq!(
        appbook::spec::get(&s, "app.store.cards")
            .and_then(Value::as_sequence)
            .map(|xs| xs.len()),
        Some(1),
        "the same app card must not be added twice"
    );
    assert_eq!(
        appbook::spec::get(&s, "competitors.0.store_cards")
            .and_then(Value::as_sequence)
            .map(|xs| xs.len()),
        Some(1),
        "the same competitor card must not be added twice"
    );
    assert_eq!(
        appbook::spec::get(&s, "competitors.1.store_cards")
            .and_then(Value::as_sequence)
            .map(|xs| xs.len()),
        Some(1)
    );
}

#[test]
fn interview_colours_reask_once_with_example_and_keep_case() {
    let mut s = yaml("app:\n  name: Demo\n");
    let colour_answers = RefCell::new(vec!["bright primaries on white", "#fFf, #000"]);
    let asked = RefCell::new(Vec::<String>::new());
    {
        let mut ask = |q: &str| {
            asked.borrow_mut().push(q.to_string());
            if q.contains("Colours as hex") || q.contains("hex colours") {
                Some(colour_answers.borrow_mut().remove(0).to_string())
            } else {
                Some("".into())
            }
        };
        interview(&mut s, &mut ask, |_| {}, Some(&[]));
    }
    let colour_prompts: Vec<_> = asked
        .borrow()
        .iter()
        .filter(|q| q.contains("Colours as hex") || q.contains("hex colours"))
        .cloned()
        .collect();
    assert_eq!(colour_prompts.len(), 2);
    assert!(colour_prompts[1].contains("#FFFFFF #171717 #404040"));
    assert_eq!(
        appbook::spec::get(&s, "direction.colours.0").and_then(|v| v.as_str()),
        Some("#fFf")
    );
    assert_eq!(
        appbook::spec::get(&s, "direction.colours.1").and_then(|v| v.as_str()),
        Some("#000")
    );
}

#[test]
fn interview_colours_reask_only_once() {
    let mut s = yaml("app:\n  name: Demo\n");
    let asked = RefCell::new(Vec::<String>::new());
    {
        let mut ask = |q: &str| {
            asked.borrow_mut().push(q.to_string());
            if q.contains("Colours as hex") {
                Some("bright primaries on white".into())
            } else {
                Some("".into())
            }
        };
        interview(&mut s, &mut ask, |_| {}, Some(&[]));
    }
    assert_eq!(
        asked
            .borrow()
            .iter()
            .filter(|q| q.contains("Colours as hex"))
            .count(),
        2
    );
    assert!(appbook::spec::get(&s, "direction.colours").is_none());
}

#[test]
fn interview_dash_means_no_competitors() {
    let mut s = yaml(
        "app:\n  name: Demo\n  pitch: Demo app\n  app_store_id: ''\nmarket:\n  category: Health\n  countries: [US]\n  locales: [en]\n  price_points: []\n  audience: adults\ndirection:\n  mood: calm\n  references: []\n  colours: []\n  type: Inter\n  avoid: []\nparts:\n  landing: false\n  mobile: false\n  web: false\n  desktop: false\n  store: false\n  reference: false\ndiscovery: []\n",
    );
    let asked = RefCell::new(Vec::<String>::new());
    {
        let mut ask = |q: &str| {
            asked.borrow_mut().push(q.to_string());
            if q == "Competitor name (blank when done)" {
                Some("-".into())
            } else {
                Some("".into())
            }
        };
        interview(&mut s, &mut ask, |_| {}, Some(&[]));
    }
    assert!(appbook::spec::get(&s, "competitors")
        .and_then(|v| v.as_sequence())
        .is_some_and(|xs| xs.is_empty()));
    assert!(!missing(&s, Some(&[])).contains(&"competitors".to_string()));
    assert_eq!(
        asked
            .borrow()
            .iter()
            .filter(|q| q.contains("Competitor name"))
            .count(),
        1
    );
}

#[test]
fn interview_reasks_competitor_urls_until_valid() {
    let mut s = yaml("competitors:\n  - name: A\n");
    let answers = RefCell::new(vec![
        "a.example",
        "http://",
        "https://a.example; https://a.example/pricing",
    ]);
    let asked = RefCell::new(Vec::<String>::new());
    {
        let mut ask = |q: &str| {
            asked.borrow_mut().push(q.to_string());
            if q.starts_with("A: Public pages")
                || q.starts_with("Could not read that. A: Public pages")
            {
                Some(answers.borrow_mut().remove(0).to_string())
            } else {
                Some("".into())
            }
        };
        interview(&mut s, &mut ask, |_| {}, None);
    }
    assert_eq!(
        appbook::spec::get(&s, "competitors.0.url.0").and_then(|v| v.as_str()),
        Some("https://a.example")
    );
    assert_eq!(
        appbook::spec::get(&s, "competitors.0.url.1").and_then(|v| v.as_str()),
        Some("https://a.example/pricing")
    );
    assert!(asked
        .borrow()
        .iter()
        .any(|q| q.starts_with("Could not read that. A: Public pages")));
}

#[test]
fn ids_and_part_answers_parse() {
    assert_eq!(
        store_id("https://apps.apple.com/us/app/made-up-tracker/id640000001"),
        Some("640000001".into())
    );
    assert_eq!(store_id("640000001"), Some("640000001".into()));
    assert_eq!(store_id("Made Up"), None);
    assert_eq!(
        appbook::spec::get(
            &parse_part("parts.landing", "https://example.com").unwrap(),
            "url"
        )
        .and_then(|v| v.as_str()),
        Some("https://example.com")
    );
    let urls = parse_part(
        "parts.landing",
        "https://example.com; https://example.com/help.html;",
    )
    .unwrap();
    assert_eq!(
        appbook::spec::get(&urls, "url.1").and_then(|v| v.as_str()),
        Some("https://example.com/help.html")
    );
    assert_eq!(
        appbook::spec::get(
            &parse_part("parts.landing", "landing/*.jpg").unwrap(),
            "shots"
        )
        .and_then(|v| v.as_str()),
        Some("landing/*.jpg")
    );
    assert_eq!(
        appbook::spec::get(
            &parse_part("parts.landing", "site=dist/client").unwrap(),
            "site"
        )
        .and_then(|v| v.as_str()),
        Some("dist/client")
    );
    let both = parse_part(
        "parts.landing",
        "site=dist/client; https://example.com; https://example.com/help",
    )
    .unwrap();
    assert_eq!(
        appbook::spec::get(&both, "site").and_then(|v| v.as_str()),
        Some("dist/client")
    );
    assert_eq!(
        appbook::spec::get(&both, "url.1").and_then(|v| v.as_str()),
        Some("https://example.com/help")
    );
    let one_url = parse_part("parts.landing", "https://example.com; site=dist").unwrap();
    assert_eq!(
        appbook::spec::get(&one_url, "url").and_then(|v| v.as_str()),
        Some("https://example.com")
    );
    assert!(parse_part("parts.landing", "site=a; site=b").is_none());
    assert!(parse_part("parts.landing", "site=dist; landing/*.jpg").is_none());
    assert!(parse_part("parts.landing", "site=").is_none());
    let desktop = parse_part(
        "parts.desktop",
        "Editor=desktop/editor.html; Settings=desktop/settings.html",
    )
    .unwrap();
    assert_eq!(
        appbook::spec::get(&desktop, "sections.0.section").and_then(|v| v.as_str()),
        Some("Editor")
    );
    assert_eq!(parse_part("parts.desktop", "-"), Some(Value::Bool(false)));
}

#[test]
fn detect_cached_landing_and_store_lookup() {
    let t = tmp();
    let dir = t.path();
    let s = yaml("app:\n  name: Demo\n  app_store_id: '123456789'\nparts:\n  mobile: false\n");
    let http = Mock(|url| {
        if url.contains("itunes.apple.com/lookup") {
            json(serde_json::json!({"results":[{"kind":"software"}]}))
        } else {
            err(404)
        }
    });
    let mut lines = vec![];
    prime_detection(&s, dir, &http, &mut |l| lines.push(l.to_string()));
    let d = detect(&s, dir);
    assert_eq!(d.kind, DetectionKind::Ios);
    assert_eq!(d.signals[0], "App Store lookup kind \"software\"");
    assert!(!d.parts.contains(&"mobile".to_string()));
    assert!(!design_book(&s, dir).contains("value=\"mobile\""));

    let mac = tmp();
    let s = yaml("app:\n  name: MacDemo\n  app_store_id: '123456789'\n");
    // prime a mac lookup result in this fixture folder
    let http_mac = Mock(|url| {
        if url.contains("itunes.apple.com/lookup") {
            json(serde_json::json!({"results":[{"kind":"mac-software"}]}))
        } else {
            err(404)
        }
    });
    prime_detection(&s, mac.path(), &http_mac, &mut |_| {});
    assert_eq!(
        detect(&s, mac.path()).parts,
        vec!["desktop", "store", "reference"]
    );
}

#[test]
fn detect_landing_html_web_mac_and_idea() {
    let t = tmp();
    let dir = t.path();
    let s = yaml("parts:\n  landing:\n    url: https://web.example\n");
    let http = Mock(|url| {
        if url == "https://web.example" {
            resp(
                r#"<a href="https://app.web.example/signin">Sign in</a><button>Start free</button>"#,
            )
        } else {
            err(404)
        }
    });
    prime_detection(&s, dir, &http, &mut |_| {});
    let d = detect(&s, dir);
    assert_eq!(d.kind, DetectionKind::Web);
    assert_eq!(d.parts, vec!["web", "landing", "reference"]);
    let m = missing(&s, Some(&d.parts));
    for part in ["mobile", "desktop", "store"] {
        assert!(!m.contains(&format!("parts.{part}")));
    }
    assert!(m.contains(&"parts.reference".to_string()));

    let bare = Value::Mapping(Default::default());
    let d = detect(&bare, tmp().path());
    assert_eq!(d.kind, DetectionKind::Idea);
    assert_eq!(d.parts, vec!["reference"]);
}

#[test]
fn books_escape_html_and_include_boards() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("boards")).unwrap();
    fs::create_dir_all(dir.join("cap/rival/paywall")).unwrap();
    fs::write(dir.join("boards/paywall.html"), "<p>x</p>").unwrap();
    fs::write(dir.join("cap/rival/paywall/01 #2.png"), "").unwrap();
    let s = yaml(
        r#"app:
  name: Demo
competitors:
  - name: Rival <X>
    captures:
      paywall: cap/rival/paywall
      beside:
        boards/paywall: 'cap/rival/paywall/01 #2.png'
    claims: ['#1 app']
    sources: ['javascript:alert(1)']
  - name: Other
    captures:
      Paywall: cap/none
screens:
  - section: Paywall
    boards: boards/*.html
  - section: Home
  - section: Пейвол
    boards: nope/*.html
direction:
  colours: ['#1E6B3C', 'red;background:url(//x)']
  type: "x';background:url(//x)"
parts:
  links:
    Website: https://example.com/x
"#,
    );
    let bs = boards(&s, dir);
    assert_eq!(bs.len(), 1);
    assert_eq!(bs[0].section, "Paywall");
    assert_eq!(bs[0].href, "../boards/paywall.html");
    assert_eq!(bs[0].shot, "shots/boards/paywall-390.jpg");
    let d = design_book(&s, dir);
    assert!(d.contains("<img src=\"./shots/boards/paywall-390.jpg\" width=\"390\" height=\"844\""));
    assert!(d.contains("href=\"../boards/paywall.html\""));
    assert!(d.contains("No boards yet"));
    assert!(d.contains("No board matches <code>nope/*.html</code>"));
    assert!(d.contains("id=\"m-пейвол\""));
    assert!(d.contains("--bg:#1E6B3C"));
    assert!(d.contains("href=\"https://example.com/x\""));
    if !d.contains("data-kinds=\"ref\"") {
        eprintln!("{}", d);
    }
    assert!(d.contains("data-kinds=\"ref\""));
    assert!(d.contains("Rival &#60;X&#62; · 01 #2"));
    assert!(d.contains("Rival &#60;X&#62;"));
    assert!(!d.contains("Rival <X>"));
    assert_eq!(d.matches("id=\"t-paywall\"").count(), 1);
    assert!(!d.contains("href=\"javascript"));
    let c = compare_book(&s, dir);
    assert!(c.contains("design.html#part=compare"));
    assert_eq!(build(&s, dir), dir.join("book"));
}

fn review_entry(rating: u8, title: &str, body: &str) -> serde_json::Value {
    serde_json::json!({"im:rating":{"label":rating.to_string()},"title":{"label":title},"content":{"label":body},"updated":{"label":"2026-11-01T10:00:00-07:00"},"im:version":{"label":"1.0"}})
}

#[test]
fn fetch_store_search_listing_cache_reviews_and_failures() {
    let t = tmp();
    let dir = t.path();
    let _urls = RefCell::new(Vec::<String>::new());
    let http = Mock(|u| {
        if u.contains("/rss/customerreviews/") {
            return json(
                serde_json::json!({"feed":{"entry":[{"im:name":{"label":"Rival"}},review_entry(1,"Bad","crash"),review_entry(5,"Great","love")]}}),
            );
        }
        if u.contains("term=Rival") {
            return json(serde_json::json!({"results":[
                {"trackId":5,"trackName":"Something else","sellerName":"Other Inc"},
                {"trackId":111111,"trackName":"Rival: Calories","sellerName":"R Inc","trackViewUrl":"https://apps.apple.com/de/app/rival/id111111"}
            ]}));
        }
        if u.contains("term=Nobody") {
            return json(serde_json::json!({"results":[{"trackId":7,"trackName":"Unrelated"}]}));
        }
        if u.contains("id=999999") {
            return json(serde_json::json!({"results":[]}));
        }
        if u.contains("id=111111") {
            return json(
                serde_json::json!({"results":[{"trackId":111111,"trackName":"Rival: Calories","sellerName":"R Inc","screenshotUrls":["https://s/1.png","https://s/2.jpg"],"artworkUrl512":"https://s/i.jpg","formattedPrice":"Free","description":"Best app\nmore"}]}),
            );
        }
        resp("img")
    });
    let s = yaml("market:\n  countries: [DE]\ncompetitors:\n  - name: Rival\n  - name: Gone\n    app_store_id: '999999'\n  - name: Nobody\n  - name: WebOnly\n    app_store_id: ''\n  - name: Twin!\n  - name: twin\n  - name: 💪\n    app_store_id: '111111'\n");
    let mut logs = vec![];
    let failed = fetch_store(&s, dir, &http, false, &mut |l| logs.push(l.to_string()));
    let mut sorted = failed.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        vec![
            "Nobody: no App Store app titled \"Nobody\" in DE: set app_store_id by hand",
            "Twin!: another app has the same folder name, store/twin; rename one",
            "twin: another app has the same folder name, store/twin; rename one",
            "💪: the name needs a letter or digit to name its folder",
        ]
    );
    assert!(logs
        .iter()
        .any(|l| l
            .contains("Rival: proposed App Store match \"Rival: Calories\" by R Inc, id 111111")));
    let meta = store_meta(dir, "Rival", "de").unwrap();
    assert_eq!(meta.id, "111111");
    assert_eq!(meta.screenshots, vec!["01.png", "02.jpg"]);
    assert_eq!(meta.icon.as_deref(), Some("icon.jpg"));
    assert!(dir.join("store/rival/de/reviews.json").exists());
    let gone = store_meta(dir, "Gone", "de").expect("empty lookup is a cached market fact");
    assert_eq!(gone.id, "999999");
    assert_eq!(gone.not_sold, Some(true));
    let d = design_book(&s, dir);
    assert!(d.contains("Not sold in DE: Gone."));
    assert!(d.contains("Best app"));
    assert!(d.contains("Lowest rated"));
}

#[test]
fn project_first_run_layout_and_refusal() {
    let t = tmp();
    let project = t.path().join("product-app");
    fs::create_dir_all(&project).unwrap();
    let data = locate(
        &project,
        LocateOptions {
            project: None,
            dir: None,
            ask: None,
            root: None,
        },
    )
    .unwrap();
    assert_eq!(data, project.join("product/appbook"));
    for d in ["store", "screens", "creatives", "boards", "book"] {
        assert!(data.join(d).is_dir());
    }
    assert_eq!(
        fs::read_to_string(data.join(".gitignore")).unwrap(),
        "book/\nstore/\n"
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let inside = locate(
        root,
        LocateOptions {
            project: None,
            dir: Some("tmp-product"),
            ask: None,
            root: Some(root),
        },
    );
    assert!(inside.is_err());
}

#[test]
fn explicit_demo_builds_both_pages() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("examples/mealmark/product/appbook/appbook.yaml");
    let s = load(&fixture);
    assert!(missing(&s, None).is_empty());
    let out = build(&s, fixture.parent().unwrap());
    assert!(out.join("compare.html").exists());
    assert!(out.join("design.html").exists());
}

#[test]
fn interview_save_roundtrip_yaml() {
    let t = tmp();
    let p = t.path().join("appbook.yaml");
    let mut s = Value::Mapping(Default::default());
    let first = RefCell::new(true);
    {
        let mut ask = |_: &str| {
            if *first.borrow() {
                *first.borrow_mut() = false;
                Some("Demo".to_string())
            } else {
                Some("".to_string())
            }
        };
        interview(&mut s, &mut ask, |s| save(&p, s), None);
    }
    assert!(p.exists());
    assert_eq!(
        appbook::spec::get(&load(&p), "app.name").and_then(|v| v.as_str()),
        Some("Demo")
    );
}

#[test]
fn skill_link_refuses_foreign_path() {
    let t = tmp();
    let home = t.path().join("home");
    let skill = t.path().join("skill");
    fs::create_dir_all(&skill).unwrap();
    let line = appbook::skill::link_skill(&home, &skill).unwrap();
    assert!(line.contains("linked"));
    assert!(home.join(".claude/skills/appbook").is_symlink());
    assert!(appbook::skill::link_skill(&home, &skill)
        .unwrap()
        .contains("already linked"));
    fs::remove_file(home.join(".claude/skills/appbook")).unwrap();
    fs::create_dir_all(home.join(".claude/skills/appbook")).unwrap();
    assert!(appbook::skill::link_skill(&home, &skill).is_err());
}
