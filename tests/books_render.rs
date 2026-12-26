//! Non-network design/compare book rendering tests, ported from the Bun suite
//! (src/appbook.test.ts). Thumbs/CDP/server and book-structure browser cases are
//! intentionally not here.

use appbook::books::{
    boards, capture_error_path, compare_book, design_book, desktop_images, store_card_warnings,
};
use appbook::detect::{HttpGet, HttpResponse};
use appbook::spec::{load, Spec};
use appbook::store::fetch_store;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn yaml(x: &str) -> Spec {
    serde_norway::from_str(x).unwrap()
}
fn tmp() -> TempDir {
    tempfile::tempdir().unwrap()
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

struct Mock<F: Fn(&str) -> HttpResponse>(F);
impl<F: Fn(&str) -> HttpResponse> HttpGet for Mock<F> {
    fn get(&self, url: &str) -> Result<HttpResponse, String> {
        Ok((self.0)(url))
    }
}

// "design: reference renders competitor URL captures by page, beside folder captures"
#[test]
fn design_reference_renders_url_captures_beside_folder_captures() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("cap/rival/landing")).unwrap();
    fs::create_dir_all(dir.join("book/shots/reference/rival")).unwrap();
    fs::create_dir_all(dir.join("book/shots/reference/only")).unwrap();
    fs::write(dir.join("cap/rival/landing/manual.jpg"), "").unwrap();
    fs::write(dir.join("book/shots/reference/rival/home-390.jpg"), "").unwrap();
    fs::write(dir.join("book/shots/reference/rival/pricing-1280.jpg"), "").unwrap();
    fs::write(dir.join("book/shots/reference/only/home-1280.jpg"), "").unwrap();
    let s = yaml(
        "competitors:\n  - name: Rival\n    url: [https://rival.example, https://rival.example/pricing]\n    captures:\n      landing: cap/rival/landing\n  - name: Only\n    url: https://only.example\n    captures: {}\nparts:\n  reference: {}\n",
    );
    let d = design_book(&s, dir);
    let r = &d[d
        .find("<div class=\"pane pr\">")
        .expect("no reference pane")..];
    assert!(r.contains("<h2 class=\"g\" id=\"r-rival\">Rival</h2>"));
    assert!(r.contains("<h2 class=\"g\" id=\"r-only\">Only</h2>"));
    assert!(r.find("manual.jpg").unwrap() < r.find("home-390.jpg").unwrap());
    assert!(r.contains("src=\"./shots/reference/rival/home-390.jpg\""));
    assert!(r.contains("src=\"./shots/reference/rival/pricing-1280.jpg\""));
    assert!(r.contains("Home · 390 px"));
    assert!(r.contains("pricing · 1280 px"));
    assert!(r.contains("<h3 class=\"rs\" id=\"r-only-landing\">Landing</h3>"));
}

// "compare book: the app's own row renders from yaml without an App Store id"
#[test]
fn compare_own_row_renders_from_yaml_without_store_id() {
    let t = tmp();
    let dir = t.path();
    let prices = [
        "€9.99/month",
        "€79/year",
        "€149 one-time for 1.x",
        "14-day free trial without a card",
        "30-day money-back guarantee",
    ];
    fs::create_dir_all(dir.join("store/forthtap/us")).unwrap();
    fs::write(
        dir.join("store/forthtap/us/meta.json"),
        r#"{"id":"1","name":"ForthTap","rating":4.9,"ratings":10,"price":"$9","description":"stale store description","screenshots":[]}"#,
    )
    .unwrap();
    let s = yaml(&format!(
        "app:\n  name: ForthTap\n  pitch: macOS companion for Lightroom Classic that syncs new edits to a whole series\n  app_store_id: ''\nmarket:\n  price_points: [{}]\ncompetitors:\n  - name: Rival\n    claims: [claim]\n",
        prices
            .iter()
            .map(|p| format!("\"{p}\""))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    let c = design_book(&s, dir);
    let glance = section(&c, "id=\"glance\"", "id=\"sources\"");
    let row_start = glance.find("<b>ForthTap").expect("no ForthTap row");
    let row = &glance[row_start..row_start + glance[row_start..].find("</tr>").unwrap()];
    assert!(row.contains("<b>ForthTap</b> (you)"));
    assert!(row
        .contains("macOS companion for Lightroom Classic that syncs new edits to a whole series"));
    assert_eq!(row.matches("<li>").count(), 5);
    for p in prices {
        assert!(row.contains(&format!("<li>{p}</li>")), "missing {p}");
    }
    assert!(!row.contains("4.9"));
    assert!(!row.contains("$9"));
    assert!(!row.contains("stale store description"));
    assert!(glance.find("<b>ForthTap</b>").unwrap() < glance.find("<b>Rival</b>").unwrap());
}

// "fetch/compare: an empty app_store_id means not on the App Store"
#[test]
fn empty_app_store_id_means_not_on_the_app_store() {
    let t = tmp();
    let dir = t.path();
    let hits = std::cell::RefCell::new(0u32);
    let http = Mock(|_| {
        *hits.borrow_mut() += 1;
        HttpResponse {
            status: 200,
            body: vec![],
        }
    });
    let s = yaml(
        "market:\n  countries: [US, DE]\ncompetitors:\n  - name: WebOnly\n    app_store_id: ''\n",
    );
    let failed = fetch_store(&s, dir, &http, false, &mut |_| {});
    assert!(failed.is_empty());
    assert_eq!(*hits.borrow(), 0);
    let c = design_book(&s, dir);
    let store = section(&c, "id=\"store\"", "id=\"reviews\"");
    let rev = section(&c, "id=\"reviews\"", "id=\"creatives\"");
    for sec in [store, rev] {
        assert!(sec.contains("<h3>WebOnly</h3><p class=\"none\">Not on the App Store.</p>"));
        assert_eq!(sec.matches("<h3>WebOnly").count(), 1);
        assert!(!sec.contains("None yet."));
    }
}

// "compare book: Reviews counts the stars, lowest-rated and five-star reviews per app and country, escaped"
#[test]
fn compare_reviews_counts_stars_lowest_and_five_star() {
    let t = tmp();
    let dir = t.path();
    let rv = |rating: u8, title: &str| serde_json::json!({"rating": rating, "title": title, "body": format!("body {title}"), "date": "2026-11-01", "version": "1.0"});
    let mut all: Vec<serde_json::Value> = (1..=7).map(|i| rv(5, &format!("P{i}"))).collect();
    for (r, ti) in [
        (1, "L1"),
        (2, "L2"),
        (1, "L3"),
        (3, "L4"),
        (4, "L5"),
        (2, "<i>L6</i>"),
    ] {
        all.push(rv(r, ti));
    }
    fs::create_dir_all(dir.join("store/rival/us")).unwrap();
    fs::write(
        dir.join("store/rival/us/reviews.json"),
        serde_json::to_string(&all).unwrap(),
    )
    .unwrap();
    fs::create_dir_all(dir.join("store/rival/gb")).unwrap();
    fs::write(dir.join("store/rival/gb/reviews.json"), "[]").unwrap();
    let s =
        yaml("market:\n  countries: [US, GB]\ncompetitors:\n  - name: Rival\n  - name: Quiet\n");
    let c = design_book(&s, dir);
    let sec = section(&c, "id=\"reviews\"", "id=\"creatives\"");
    assert!(sec.contains("5★ 7 · 4★ 1 · 3★ 1 · 2★ 2 · 1★ 2 of 13 recent"));
    // the five lowest below five stars, lowest first, newest first among equals; the 4★ is the sixth
    let lows: Vec<&str> = sec
        .match_indices("<li><b>")
        .filter_map(|(i, _)| {
            let rest = &sec[i + 7..];
            let end = rest.find("</b>")?;
            let title = &rest[..end];
            (title.starts_with('L') || title.contains("L6")).then_some(title)
        })
        .collect();
    assert_eq!(
        lows,
        vec!["L1", "L3", "L2", "&#60;i&#62;L6&#60;/i&#62;", "L4"]
    );
    assert!(!sec.contains("<i>L6"));
    // the first five five-star reviews, title and body
    let fives: Vec<&str> = sec
        .match_indices("<b>P")
        .filter_map(|(i, _)| {
            let rest = &sec[i + 3..];
            let end = rest.find("</b>")?;
            Some(&rest[..end])
        })
        .collect();
    assert_eq!(fives, vec!["P1", "P2", "P3", "P4", "P5"]);
    assert!(sec.contains("body P1"));
    // one block per app and country under the country filter; no file is None yet.
    assert!(sec.contains("data-country=\"us\""));
    assert!(sec.contains("data-country=\"gb\""));
    assert_eq!(sec.matches("None yet.").count(), 2); // Quiet US, Quiet GB: not fetched
    assert_eq!(sec.matches("No reviews in this store.").count(), 1); // Rival GB: fetched, empty
    assert!(c.find("data-flt=\"country\"").unwrap() < c.find("id=\"reviews\"").unwrap());
}

// "compare book: Creatives shows saved images, URL chips, a Meta Ad Library search per country, and None yet."
#[test]
fn compare_creatives_images_chips_meta_search() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("creatives/rival")).unwrap();
    for f in ["b ad.jpg", "a.png", "notes.txt"] {
        fs::write(dir.join("creatives/rival").join(f), "").unwrap();
    }
    let s = yaml(
        "market:\n  countries: [US, GB]\ncompetitors:\n  - name: Rival & Co\n    sources:\n      creatives: [https://ads.example/rival, 'Meta Ad Library: Rival', 'javascript:x']\n  - name: Rival\n    sources:\n      creatives: [https://ads.example/rival, 'Meta Ad Library: Rival', 'javascript:x']\n  - name: Empty\n",
    );
    let c = design_book(&s, dir);
    let sec = section(&c, "id=\"creatives\"", "id=\"landing-desktop\"");
    let row = |n: &str| {
        let a = sec
            .find(&format!("<h3>{n}</h3>"))
            .unwrap_or_else(|| panic!("no row {n}"));
        let rest = &sec[a..];
        let b = rest.find("<div class=\"row\"").unwrap_or(rest.len());
        rest[..b].to_string()
    };
    let rival = row("Rival");
    assert!(rival.find("a.png").is_some());
    assert!(rival.find("a.png").unwrap() < rival.find("b%20ad.jpg").unwrap());
    assert!(rival.contains("src=\"../creatives/rival/a.png\""));
    assert!(!rival.contains("notes.txt"));
    assert!(rival.contains("<a href=\"https://ads.example/rival\""));
    assert!(!rival.contains("href=\"javascript"));
    assert!(rival.contains("<a href=\"https://www.facebook.com/ads/library/?active_status=all&#38;ad_type=all&#38;country=US&#38;q=Rival&#38;search_type=keyword_unordered\" target=\"_blank\" data-country=\"us\">"));
    assert!(rival.contains("country=GB&#38;q=Rival&#38;"));
    assert!(!rival.contains("None yet."));
    // the name is URL-encoded in the query, then escaped for HTML
    assert!(row("Rival &#38; Co").contains("q=Rival%20%26%20Co&#38;"));
    // nothing saved and no URL of its own: None yet., the generated searches still offered
    assert!(row("Empty").contains("None yet."));
    assert!(row("Empty").contains("q=Empty&#38;"));
}

// "boards: a suffix is a locale only when market.locales declares it"
#[test]
fn boards_suffix_is_locale_only_when_declared() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("boards")).unwrap();
    for f in [
        "paywall",
        "paywall-de",
        "paywall-ES-mx",
        "onboarding-2-goal",
    ] {
        fs::write(dir.join("boards").join(format!("{f}.html")), "").unwrap();
    }
    let s = yaml("market:\n  locales: [en, de, es-MX]\nscreens:\n  - section: All\n    boards: boards/*.html\n");
    let loc = |s: &Spec| -> Vec<(String, Option<String>)> {
        boards(s, dir)
            .iter()
            .map(|b| {
                (
                    b.file.file_name().unwrap().to_string_lossy().to_string(),
                    b.locale.clone(),
                )
            })
            .collect()
    };
    let got = loc(&s);
    let find = |got: &[(String, Option<String>)], f: &str| {
        got.iter()
            .find(|(n, _)| n == f)
            .and_then(|(_, l)| l.clone())
    };
    assert_eq!(find(&got, "onboarding-2-goal.html"), Some("en".into()));
    assert_eq!(find(&got, "paywall-ES-mx.html"), Some("es-MX".into()));
    assert_eq!(find(&got, "paywall-de.html"), Some("de".into()));
    assert_eq!(find(&got, "paywall.html"), Some("en".into()));
    let bare = yaml("screens:\n  - section: All\n    boards: boards/*.html\n");
    assert!(loc(&bare).iter().all(|(_, l)| l.is_none()));
}

// "design: steps order a section as numbered rows and pull boards outside its glob"
#[test]
fn design_steps_order_numbered_rows() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("boards")).unwrap();
    fs::create_dir_all(dir.join("elsewhere")).unwrap();
    fs::write(dir.join("boards/a.html"), "").unwrap();
    fs::write(dir.join("elsewhere/z.html"), "").unwrap();
    let s = yaml(
        "parts:\n  mobile:\n    sections:\n      - section: Onboarding\n        boards: boards/*.html\n        steps:\n          - title: Last step\n            boards: elsewhere/z.html\n          - title: First step\n            boards: boards/a.html\n",
    );
    let d = design_book(&s, dir);
    assert!(d.contains("<h3>1 · Last step</h3>"));
    assert!(d.contains("<h3>2 · First step</h3>"));
    assert!(d.find("<h3>1 · Last step</h3>").unwrap() < d.find("<h3>2 · First step</h3>").unwrap());
}

#[test]
fn a_row_says_what_the_board_or_the_config_says() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("boards")).unwrap();
    let board = |name: &str, head: &str| {
        let html = format!(
            "<!doctype html><head>{head}</head><body><svg><title>Icon</title></svg></body>"
        );
        fs::write(dir.join(format!("boards/{name}.html")), html).unwrap();
    };
    board("day", "<title>Today &amp; tomorrow | Acme</title><meta content='What is left \"today\".' name=\"description\">");
    board(
        "day-de",
        "<title>Heute</title><meta name=\"description\" content=\"Was heute bleibt.\">",
    );
    board("empty-state", "");
    board("same-1", "<title>Board</title>");
    board("same-2", "<title>Board</title>");
    board("app-only", "<title>Acme</title>");
    board(
        "step",
        "<title>From the board</title><meta name=\"description\" content=\"From the board.\">",
    );
    let s = yaml(
        "app:\n  name: Acme\nmarket:\n  locales: [en, de]\nparts:\n  mobile:\n    sections:\n      - section: All\n        boards: boards/*.html\n        steps:\n          - title: Its step\n            note: From the step.\n            boards: boards/step.html\n",
    );
    let d = design_book(&s, dir);
    for row in [
        "<h3>Today &#38; tomorrow</h3><p>What is left &#34;today&#34;.</p><div",
        "<h3>Empty State</h3><div",
        "<h3>Same 1</h3><div",
        "<h3>Same 2</h3><div",
        "<h3>App Only</h3><div",
        "<h3>1 · Its step</h3><p>From the step.</p><div",
    ] {
        assert!(d.contains(row), "{row}");
    }
    assert!(!d.contains("Heute"), "the row speaks the default language");
}

#[test]
fn a_board_s_title_and_note_are_read_as_a_browser_reads_them() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("boards")).unwrap();
    for (name, html) in [
        ("dash", "<title>Goal &mdash; Meal</title><meta name=description content='It&rsquo;s one&nbsp;tap &#8212; &#x64;one &amp;lt; &unknown;'>"),
        ("word", "<title>Pick a PreMeal</title>"),
        ("sentence", "<title>Order a Meal</title>"),
        ("hyphen", "<title>The Pre-Meal</title>"),
        ("pipe", "<title>Plan|Meal</title>"),
        ("icon-only", "<svg><title>Close icon</title></svg>"),
        ("upper", "<HTML><HEAD></HEAD><BODY><svg><title>Upper icon</title></svg></BODY></HTML>"),
        ("comment", "<!-- <title>Old</title> --><style>b{content:'<title>Css</title>'}</style><title>New one</title><p>"),
        ("short", "<title>Two metas</title><meta name=\"description-short\" content=\"wrong\"><meta content=\"More > less\" name=\"Description\">"),
    ] {
        fs::write(dir.join(format!("boards/{name}.html")), html).unwrap();
    }
    let s = yaml("app:\n  name: Meal\nparts:\n  mobile:\n    sections:\n      - section: All\n        boards: boards/*.html\n");
    let d = design_book(&s, dir);
    for row in [
        "<h3>Goal</h3><p>It’s one tap — done &#38;lt; &#38;unknown;</p><div",
        "<h3>Pick a PreMeal</h3><div",
        "<h3>Order a Meal</h3><div",
        "<h3>The Pre-Meal</h3><div",
        "<h3>Plan</h3><div",
        "<h3>Icon Only</h3><div",
        "<h3>Upper</h3><div",
        "<h3>New one</h3><div",
        "<h3>Two metas</h3><p>More &#62; less</p><div",
    ] {
        assert!(d.contains(row), "{row}");
    }
}

// "design: an empty web section says it is not on the web"
#[test]
fn design_empty_web_section_not_on_web() {
    let t = tmp();
    let dir = t.path();
    fs::write(dir.join("web-map.json"), "[]").unwrap();
    let s = yaml(
        "parts:\n  web:\n    map: web-map.json\n    sections:\n      - section: Phone break\n        screens: [focus]\n",
    );
    let d = design_book(&s, dir);
    assert!(d.contains("<h3>Not on the web</h3>"));
    assert!(d.contains("This section has no tile on the web."));
}

// "design: brand icons accept explicit labels"
#[test]
fn design_brand_icons_explicit_labels() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("assets")).unwrap();
    fs::write(dir.join("assets/icon.png"), "").unwrap();
    let s =
        yaml("parts:\n  brand:\n    icons:\n      - file: assets/icon.png\n        label: Light\n");
    let d = design_book(&s, dir);
    assert!(d.contains("alt=\"Light\""));
    assert!(!d.contains(">Icon</figure>"));
}

// "design: a store locale keeps its declared casing in the section id"
#[test]
fn design_store_locale_keeps_declared_casing() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("frames/es-MX")).unwrap();
    fs::write(dir.join("frames/es-MX/01.jpg"), "").unwrap();
    let s =
        yaml("market:\n  locales: [es-MX]\nparts:\n  store:\n    frames: frames/{locale}/*.jpg\n");
    let d = design_book(&s, dir);
    assert!(d.contains("id=\"as-es-MX\""));
    assert!(d.contains("value=\"es-MX\""));
    assert!(d.contains("data-l=\"es-MX\" data-k=\"store\""));
    assert!(d.contains(">Español</bdi></h2>"));
    assert!(d.contains(">Español</bdi></a>"));
}

// "design: a store locale uses its native name and an unlisted locale says so"
#[test]
fn design_store_locale_native_name_and_unlisted() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("frames/id")).unwrap();
    fs::create_dir_all(dir.join("frames/ru")).unwrap();
    fs::write(dir.join("frames/id/01.jpg"), "").unwrap();
    fs::write(dir.join("frames/ru/01.jpg"), "").unwrap();
    let s = yaml(
        "market:\n  locales: [id, ru]\nparts:\n  store:\n    frames: frames/{locale}/*.jpg\n    unlisted: [ru]\n",
    );
    let d = design_book(&s, dir);
    assert!(d.contains(">Bahasa Indonesia</bdi></a>"));
    assert!(d.contains(">Bahasa Indonesia</bdi></h2>"));
    assert!(d.contains(">Русский · no store listing yet</bdi></a>"));
    assert!(d.contains(">Русский · no store listing yet</bdi></h2>"));
}

// "design: nested store frames keep distinct logical tile keys"
#[test]
fn design_nested_store_frames_distinct_keys() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("frames/en/duo")).unwrap();
    fs::write(dir.join("frames/en/01.jpg"), "").unwrap();
    fs::write(dir.join("frames/en/duo/01.jpg"), "").unwrap();
    let s = yaml("market:\n  locales: [en]\nparts:\n  store:\n    frames: frames/{locale}/*.jpg\n");
    let d = design_book(&s, dir);
    assert!(d.contains("data-key=\"store-01.jpg\""));
    assert!(d.contains("data-key=\"store-duo/01.jpg\""));
}

// "design: a flow is one arrow-joined row and its boards leave the plain grid"
#[test]
fn design_flow_arrow_joined_row() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("boards")).unwrap();
    fs::write(dir.join("boards/a.html"), "").unwrap();
    fs::write(dir.join("boards/b.html"), "").unwrap();
    let s = yaml(
        "parts:\n  mobile:\n    sections:\n      - section: Paywall\n        boards: boards/*.html\n    flows:\n      - section: Paywall\n        title: A → B\n        boards: [boards/a.html, boards/b.html]\n",
    );
    let d = design_book(&s, dir);
    assert!(d.contains("<h3>A → B</h3>"));
    assert!(d.contains("<span class=\"arr\">→</span>"));
    assert!(!d.contains("<h3>A</h3>"));
    let names: Vec<String> = boards(&s, dir)
        .iter()
        .map(|b| b.file.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(names, vec!["a.html", "b.html"]);
}

// "design: the desktop part renders wide boards between web and store"
#[test]
fn design_desktop_part_wide_boards_between_web_and_store() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("boards/desktop")).unwrap();
    fs::create_dir_all(dir.join("frames/en")).unwrap();
    fs::write(dir.join("boards/web.html"), "").unwrap();
    fs::write(dir.join("boards/desktop/editor.html"), "").unwrap();
    fs::write(dir.join("frames/en/01.jpg"), "").unwrap();
    let s = yaml(
        "market:\n  locales: [en]\nparts:\n  web:\n    sections:\n      - section: Web\n        boards: boards/web.html\n  desktop:\n    sections:\n      - section: Editor\n        boards: boards/desktop/*.html\n  store:\n    frames: frames/{locale}/*.jpg\n",
    );
    let d = design_book(&s, dir);
    let radio = |part: &str| {
        d.find(&format!("name=\"part\" value=\"{part}\""))
            .unwrap_or(usize::MAX)
    };
    assert!(radio("web") < radio("desktop"));
    assert!(radio("desktop") < radio("store"));
    assert!(d.contains("<div class=\"pane pd\">"));
    assert!(d.contains("id=\"d-editor\""));
    assert!(d.contains("<figure class=\"wb\""));
    assert!(d.contains("width=\"1280\" height=\"800\""));
    let b = boards(&s, dir)
        .into_iter()
        .find(|b| b.file.ends_with("desktop/editor.html"))
        .expect("no desktop board");
    assert_eq!((b.w, b.h), (1280, 800));
    let off = yaml("parts:\n  desktop: false\n");
    assert!(!design_book(&off, dir).contains("value=\"desktop\""));
    let absent = yaml("parts: {}\n");
    assert!(!design_book(&absent, dir).contains("value=\"desktop\""));
}

// "desktop image URLs that share a file name download under distinct stable names"
#[test]
fn desktop_image_urls_sharing_a_name_get_distinct_stable_names() {
    let t = tmp();
    let dir = t.path();
    let s = yaml(
        "parts:\n  desktop:\n    sections:\n      - section: Editor\n        boards: [https://a.example/x/active.jpg, https://b.example/y/active.jpg, https://a.example/x/active.jpg]\n",
    );
    let names: Vec<String> = desktop_images(&s, dir, None)
        .iter()
        .map(|x| x.name.clone())
        .collect();
    assert_eq!(names[0], "active.jpg");
    let re = regex_lite(names[1].clone());
    assert!(re, "name {} is not active-<8 hex>.jpg", names[1]);
    assert_eq!(names.len(), 2);
}
fn regex_lite(name: String) -> bool {
    // manual check: active-[0-9a-f]{8}.jpg
    if let Some(rest) = name.strip_prefix("active-") {
        if let Some(hex) = rest.strip_suffix(".jpg") {
            return hex.len() == 8
                && hex
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
        }
    }
    false
}

// "design: a locale live capture overlays the default and sits beside the board in its own locale"
#[test]
fn design_locale_live_capture_overlays_default() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("boards")).unwrap();
    fs::create_dir_all(dir.join("now")).unwrap();
    fs::write(dir.join("boards/paywall.html"), "<p>x</p>").unwrap();
    fs::write(dir.join("now/en-paywall.jpg"), "").unwrap();
    fs::write(dir.join("now/de-paywall.jpg"), "").unwrap();
    let s = yaml(
        "market:\n  locales: [en, de]\nparts:\n  mobile:\n    sections:\n      - section: Paywall\n        boards: boards/*.html\n        now: now/*.jpg\n",
    );
    let d = design_book(&s, dir);
    assert!(d.contains("class=\"cap\" href=\"../now/en-paywall.jpg\""));
    assert!(d.contains("data-l=\"de\" data-k=\"live\" data-kinds=\"live\""));
    assert!(d.contains("Paywall · Deutsch"));
}

// "boards: the thumbs inventory includes part sections and web-map targets once" (mealmark fixture)
#[test]
fn boards_inventory_includes_parts_and_web_map_targets_once() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/mealmark/product/appbook");
    let s = load(&dir.join("appbook.yaml"));
    let bs = boards(&s, &dir);
    let at = |f: &str| -> Vec<u32> {
        bs.iter()
            .filter(|b| b.file.ends_with(f))
            .map(|b| b.w)
            .collect()
    };
    assert_eq!(at("boards/en/paywall.html"), vec![390]);
    assert_eq!(at("boards/web-home.html"), vec![1280, 390]);
    let keys: Vec<String> = bs
        .iter()
        .map(|b| format!("{}\0{}", b.file.display(), b.w))
        .collect();
    let mut deduped = keys.clone();
    deduped.sort();
    deduped.dedup();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(sorted, deduped, "duplicate (file, width) in inventory");
}

// "filters: absent with one country or locale, present with two, default checked, boards and stores tagged"
#[test]
fn filters_absent_with_one_present_with_two() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("boards")).unwrap();
    for f in ["paywall", "paywall-de"] {
        fs::write(dir.join("boards").join(format!("{f}.html")), "").unwrap();
    }
    let base = "app:\n  name: D\ncompetitors:\n  - name: Rival\nscreens:\n  - section: Paywall\n    boards: boards/*.html\n";
    let s = yaml(base);
    assert!(!design_book(&s, dir).contains("<form class=\"flt\" data-flt="));
    let one_loc = yaml(&format!("{base}market:\n  locales: [en]\n"));
    assert!(!design_book(&one_loc, dir).contains("<form class=\"flt\" data-flt="));
    let two_c = yaml(&format!("{base}market:\n  countries: [US, GB]\n"));
    let c = design_book(&two_c, dir);
    assert!(c.contains("<form class=\"flt\" data-flt=\"country\">"));
    assert!(c.contains("<input type=\"radio\" name=\"country\" value=\"us\" checked>"));
    assert!(c.contains("<input type=\"radio\" name=\"country\" value=\"gb\">"));
    assert!(c.contains("<input type=\"radio\" name=\"country\" value=\"\">"));
    assert!(c.contains("data-country=\"gb\""));
    let two_l = yaml(&format!("{base}market:\n  locales: [en, de]\n"));
    let d = design_book(&two_l, dir);
    assert!(d.contains("<input type=\"radio\" name=\"loc\" value=\"en\" checked>"));
    assert!(d.contains("<input type=\"radio\" name=\"loc\" value=\"de\">"));
    assert!(d.contains("<figure class=\"b\" data-l=\"de\""));
    assert!(d.contains("Paywall · Deutsch"));
    assert!(!d.contains("paywall · en"));
}

// compare-book "Where this comes from" rendering for flat and grouped sources
// (from the big "books: both pages from one spec" test — the parts not already in core.rs)
#[test]
fn compare_sources_flat_and_grouped_rendering() {
    let t = tmp();
    let dir = t.path();
    let flat = yaml(
        "competitors:\n  - name: R\n    sources: [https://r.app/x, reviews]\n    prices:\n      - a: 1\n",
    );
    assert!(design_book(&flat, dir).contains(
        "<li><a href=\"https://r.app/x\" target=\"_blank\">r.app/x</a></li><li>reviews</li>"
    ));
    let grouped = yaml(
        "competitors:\n  - name: R\n    sources:\n      store: [https://r.app/s]\n      creatives: ['Meta Ad Library: R', 'javascript:x']\n",
    );
    let g = design_book(&grouped, dir);
    assert!(g.contains("Where this comes from"));
    assert!(g.contains(
        "<b>creatives</b><ul class=\"t\"><li>Meta Ad Library: R</li><li>javascript:x</li></ul>"
    ));
    assert!(g.contains("<b>store</b><ul class=\"t\"><li><a href=\"https://r.app/s\" target=\"_blank\">r.app/s</a></li></ul>"));
    assert!(!g.contains("href=\"javascript"));
}

// design book style-injection guard, from the big books test (not in core.rs):
// dangerous css values must never reach a style attribute
#[test]
fn design_book_never_inline_style_url() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("boards")).unwrap();
    fs::write(dir.join("boards/paywall.html"), "<p>x</p>").unwrap();
    let s = yaml(
        "screens:\n  - section: Paywall\n    boards: boards/*.html\ndirection:\n  colours: ['#1E6B3C', 'red;background:url(//x)']\n  type: \"x';background:url(//x)\"\n",
    );
    let d = design_book(&s, dir);
    assert!(d.contains("--bg:#1E6B3C"));
    let re_find = |hay: &str| -> bool {
        // style="...url(
        hay.match_indices("style=\"").any(|(i, _)| {
            let rest = &hay[i..];
            let end = rest.find('"').unwrap_or(rest.len());
            let attr_end = rest[7..].find('"').map(|x| x + 7).unwrap_or(end);
            rest[..attr_end].contains("url(")
        })
    };
    assert!(!re_find(&d), "style attribute with url() found");
}

#[test]
fn compare_mealmark_landing_rows_show_app_first_then_every_competitor() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/mealmark/product/appbook");
    let s = load(&dir.join("appbook.yaml"));
    let c = design_book(&s, &dir);

    let glance_at = c.find("id=\"glance\"").expect("no glance");
    let sets_at = c.find("id=\"sets\"").expect("no sets");
    let cc_at = c.find("id=\"cc-us\"").expect("no country section");
    let research_at = c.find("id=\"research\"").expect("no research");
    let in_store_at = glance_at;
    let store_at = c.find("id=\"store\"").expect("no store");
    let rev_at = c.find("id=\"reviews\"").expect("no reviews");
    let cre_at = c.find("id=\"creatives\"").expect("no creatives");
    let desk_at = c
        .find("id=\"landing-desktop\"")
        .expect("no landing-desktop");
    let mob_at = c.find("id=\"landing-mobile\"").expect("no landing-mobile");
    assert!(sets_at < cc_at && cc_at < research_at && research_at < glance_at);
    assert!(in_store_at < store_at);
    assert!(!c.contains("id=\"in-store\""));
    assert!(store_at < rev_at);
    assert!(rev_at < cre_at);
    assert!(cre_at < desk_at);
    assert!(desk_at < mob_at);

    let desk = section(&c, "id=\"landing-desktop\"", "id=\"landing-mobile\"");
    let names = ["Mealmark (you)", "NutriFaux", "FitFable", "PlatePal"];
    let mut prev = 0;
    for name in names {
        let pos = desk
            .find(name)
            .unwrap_or_else(|| panic!("missing {name} in desktop landing row"));
        assert!(pos >= prev, "{name} out of order in desktop landing row");
        prev = pos;
    }
    assert!(desk.contains("src=\"../landing/home-1280.jpg\""));
    assert!(desk.contains("href=\"../landing/home-1280.jpg\" target=\"_blank\">open</a>"));
    assert!(desk.contains("src=\"../ref/nutrifaux/landing/01.png\""));
    assert!(desk.contains("src=\"../ref/fitfable/landing/01.png\""));
    assert!(desk.contains("cmp-shot empty\">no landing captured"));

    let mob = section(&c, "id=\"landing-mobile\"", "id=\"t-");
    let mut prev = 0;
    for name in names {
        let pos = mob
            .find(name)
            .unwrap_or_else(|| panic!("missing {name} in mobile landing row"));
        assert!(pos >= prev, "{name} out of order in mobile landing row");
        prev = pos;
    }
    assert!(mob.contains("src=\"../landing/home-390.jpg\""));
    assert!(mob.contains("href=\"../landing/home-390.jpg\" target=\"_blank\">open</a>"));
    assert_eq!(mob.matches("cmp-shot empty").count(), 3);

    let store = section(&c, "id=\"store\"", "id=\"reviews\"");
    assert!(store.contains("<h3>Mealmark (you)</h3><p class=\"none\">Not on the App Store.</p>"));
    assert!(store.find("Mealmark (you)").unwrap() < store.find("NutriFaux").unwrap());
}

#[test]
fn compare_url_captures_error_slots_and_store_screenshots_alignment() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("book/shots/landing")).unwrap();
    fs::create_dir_all(dir.join("book/shots/reference/aftershoot")).unwrap();
    fs::create_dir_all(dir.join("book/shots/reference/tourbox")).unwrap();
    fs::create_dir_all(dir.join("book/shots/reference/imagen")).unwrap();
    for w in [390, 1280] {
        fs::write(dir.join(format!("book/shots/landing/home-{w}.jpg")), "").unwrap();
        fs::write(
            dir.join(format!("book/shots/reference/aftershoot/home-{w}.jpg")),
            "",
        )
        .unwrap();
        fs::write(
            dir.join(format!("book/shots/reference/tourbox/home-{w}.jpg")),
            "",
        )
        .unwrap();
        fs::write(
            capture_error_path(&dir.join(format!("book/shots/reference/imagen/home-{w}.jpg"))),
            "403",
        )
        .unwrap();
    }
    fs::create_dir_all(dir.join("store/tourbox/us")).unwrap();
    fs::write(
        dir.join("store/tourbox/us/meta.json"),
        r#"{"id":"123456","name":"TourBox","screenshots":["01.jpg","02.jpg","03.jpg","04.jpg","05.jpg","06.jpg","07.jpg"]}"#,
    )
    .unwrap();
    let s = yaml(
        "app:\n  name: ForthTap\n  app_store_id: ''\nmarket:\n  countries: [US]\nparts:\n  landing:\n    url: https://forthtap.com\n  reference: {}\ncompetitors:\n  - name: Aftershoot\n    app_store_id: ''\n    url: https://aftershoot.com\n  - name: TourBox\n    app_store_id: '123456'\n    url: https://tourboxtech.com\n  - name: Imagen\n    app_store_id: ''\n    url: https://imagen-ai.com\n  - name: Rival <X>\n    app_store_id: ''\n",
    );
    let c = design_book(&s, dir);
    assert!(!c.contains("Rival <X>"));

    for (sec, w) in [
        (
            section(&c, "id=\"landing-desktop\"", "id=\"landing-mobile\""),
            1280,
        ),
        (section(&c, "id=\"landing-mobile\"", "id=\"sources\""), 390),
    ] {
        let f_pos = sec.find("ForthTap (you)").expect("missing ForthTap");
        let a_pos = sec.find("Aftershoot").expect("missing Aftershoot");
        let t_pos = sec.find("TourBox").expect("missing TourBox");
        let i_pos = sec.find("Imagen").expect("missing Imagen");
        let r_pos = sec
            .find("Rival &#60;X&#62;")
            .expect("missing escaped Rival");
        assert!(f_pos < a_pos && a_pos < t_pos && t_pos < i_pos && i_pos < r_pos);
        assert!(sec.contains(&format!("src=\"./shots/landing/home-{w}.jpg\"")));
        assert!(sec.contains(&format!(
            "src=\"./shots/reference/aftershoot/home-{w}.jpg\""
        )));
        assert!(sec.contains(&format!("src=\"./shots/reference/tourbox/home-{w}.jpg\"")));
        assert!(sec.contains("no landing captured: 403"));
        assert!(sec.contains("no landing captured: no URL"));
    }

    let store = section(&c, "id=\"store\"", "id=\"reviews\"");
    assert!(store.contains("<h3>ForthTap (you)</h3><p class=\"none\">Not on the App Store.</p>"));
    assert!(store.find("ForthTap (you)").unwrap() < store.find("Aftershoot").unwrap());
    assert!(store.contains("src=\"../store/tourbox/us/01.jpg\""));
    assert!(store.contains("src=\"../store/tourbox/us/05.jpg\""));
    assert!(!store.contains("src=\"../store/tourbox/us/06.jpg\""));
}

#[test]
fn compare_store_screenshots_shows_own_app_first_when_on_app_store() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("store/my-app/us")).unwrap();
    fs::create_dir_all(dir.join("store/rival/us")).unwrap();
    fs::write(
        dir.join("store/my-app/us/meta.json"),
        r#"{"id":"111111","name":"My App","screenshots":["01.jpg","02.jpg"]}"#,
    )
    .unwrap();
    fs::write(
        dir.join("store/rival/us/meta.json"),
        r#"{"id":"222222","name":"Rival","screenshots":["01.jpg","02.jpg"]}"#,
    )
    .unwrap();
    let s = yaml(
        "app:\n  name: My App\n  app_store_id: '111111'\nmarket:\n  countries: [US]\ncompetitors:\n  - name: Rival\n    app_store_id: '222222'\n",
    );
    let c = design_book(&s, dir);
    let store = section(&c, "id=\"store\"", "id=\"reviews\"");
    let you_pos = store
        .find("<h3>My App (you)</h3>")
        .expect("no own store row");
    let rival_pos = store.find("<h3>Rival</h3>").expect("no rival store row");
    assert!(you_pos < rival_pos);
    assert!(store.contains("src=\"../store/my-app/us/01.jpg\""));
    assert!(store.contains("src=\"../store/rival/us/01.jpg\""));
}

#[test]
fn design_section_note_renders_escaped_under_h2_for_mobile_web_and_desktop() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("boards/mobile")).unwrap();
    fs::create_dir_all(dir.join("boards/desktop")).unwrap();
    fs::create_dir_all(dir.join("boards/web")).unwrap();
    fs::write(dir.join("boards/mobile/home.html"), "<p>m</p>").unwrap();
    fs::write(dir.join("boards/desktop/editor.html"), "<p>d</p>").unwrap();
    fs::write(dir.join("boards/web/dash.html"), "<p>w</p>").unwrap();
    fs::write(dir.join("web-map.json"), "[]").unwrap();

    let s = yaml(
        "parts:\n  mobile:\n    sections:\n      - section: Home\n        note: \"Captured on iOS 18 <beta> & dark mode\"\n        boards: boards/mobile/*.html\n      - section: EmptyNote\n        note: \"   \"\n        boards: boards/mobile/*.html\n  desktop:\n    sections:\n      - section: Editor\n        note: Recorded at 1280px on macOS.\n        boards: boards/desktop/*.html\n  web:\n    map: web-map.json\n    sections:\n      - section: Dashboard\n        note: Captured from staging build.\n        screens: [dash]\n",
    );
    let d = design_book(&s, dir);
    assert!(d.contains(
        "<h2 class=\"g\" id=\"m-home\">Home</h2><p class=\"note\">Captured on iOS 18 &#60;beta&#62; &#38; dark mode</p>"
    ));
    assert!(!d.contains("<beta>"));
    assert!(d.contains("<h2 class=\"g\" id=\"m-emptynote\">EmptyNote</h2><div class=\"grp\">"));
    assert!(d.contains(
        "<h2 class=\"g\" id=\"d-editor\">Editor</h2><p class=\"note\">Recorded at 1280px on macOS.</p>"
    ));
    assert!(d.contains(
        "<h2 class=\"g\" id=\"w-dashboard\">Dashboard</h2><p class=\"note\">Captured from staging build.</p>"
    ));

    let web_boards = yaml(
        "parts:\n  web:\n    sections:\n      - section: Dash\n        note: Plain web board section note.\n        boards: boards/web/*.html\n",
    );
    let dw = design_book(&web_boards, dir);
    assert!(dw.contains(
        "<h2 class=\"g\" id=\"w-dash\">Dash</h2><p class=\"note\">Plain web board section note.</p>"
    ));
}

#[test]
fn compare_board_sets_then_country_columns_current_and_drafts() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("assets")).unwrap();
    fs::write(dir.join("assets/icon.png"), "").unwrap();
    fs::create_dir_all(dir.join("creatives/store/a")).unwrap();
    for f in ["01.png", "02.png", "03.png", "04.png"] {
        fs::write(dir.join("creatives/store/a").join(f), "").unwrap();
    }
    fs::create_dir_all(dir.join("creatives/pano")).unwrap();
    fs::write(dir.join("creatives/pano/banner.png"), "").unwrap();

    for (app_slug, cc, id, title, shots) in [
        (
            "mealmark",
            "us",
            "640000000",
            "Mealmark: Photo Log",
            vec!["01.jpg", "02.jpg", "03.jpg", "04.jpg"],
        ),
        (
            "nutrifaux",
            "us",
            "640000001",
            "NutriFaux Tracker",
            vec!["01.jpg", "02.jpg", "03.jpg", "04.jpg"],
        ),
        (
            "nutrifaux",
            "de",
            "640000001",
            "NutriFaux Kalorien",
            vec!["01.jpg", "02.jpg", "03.jpg"],
        ),
        (
            "fitfable",
            "us",
            "640000002",
            "FitFable Coach",
            vec!["01.jpg", "02.jpg", "03.jpg", "04.jpg"],
        ),
    ] {
        let base = dir.join("store").join(app_slug).join(cc);
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("icon.jpg"), "").unwrap();
        for s in &shots {
            fs::write(base.join(s), "").unwrap();
        }
        fs::write(
            base.join("meta.json"),
            serde_json::to_string(&serde_json::json!({
                "id": id,
                "name": title,
                "seller": "Maker",
                "icon": "icon.jpg",
                "genre": "Health & Fitness",
                "screenshots": shots,
            }))
            .unwrap(),
        )
        .unwrap();
    }

    let s = yaml(
        "app:\n  name: Mealmark\n  subtitle: Snap a plate, get macros\n  icon: assets/icon.png\n  app_store_id: '640000000'\n  keywords: [calorie counter, photo calorie]\n  store:\n    sets:\n      - name: Live\n      - name: Draft A\n        frames: creatives/store/a/*.png\n      - name: Panorama\n        frames: creatives/pano/banner.png\n        slices: 3\n        ad: true\nmarket:\n  category: Health & Fitness\n  countries: [US, DE]\ncompetitors:\n  - name: NutriFaux\n    app_store_id: '640000001'\n  - name: FitFable\n    app_store_id: '640000002'\n  - name: PlatePal\n    app_store_id: ''\n",
    );
    let c = design_book(&s, dir);

    // Board order: creative sets, one compare section per country, then collapsed research
    let sets = section(&c, "id=\"sets\"", "id=\"cc-us\"");
    assert!(c.find("id=\"cc-us\"").unwrap() < c.find("id=\"cc-de\"").unwrap());
    assert!(c.contains("<h2 class=\"g\" id=\"research\" data-shut>Research</h2>"));
    assert!(c.find("id=\"cc-de\"").unwrap() < c.find("id=\"research\"").unwrap());
    assert!(!c.contains("data-flt=\"set\""));

    // One card per set; Live keeps current badge and every set carries + Compare
    assert!(sets.contains("<div class=\"c top\" data-set=\"live\">"));
    assert!(sets.contains("<span class=\"tag cur\">current</span>"));
    assert!(sets.contains("data-cmp=\"us-live\""));
    assert!(sets.contains("data-cmp=\"us-draft-a\""));
    assert!(sets.contains("data-cmp=\"us-panorama\""));
    assert_eq!(
        sets.matches("creatives/pano/banner.png\" loading").count(),
        1
    );

    // Query from app.keywords[0], country name in the head
    assert!(c.contains(
        "<h2 class=\"g\" id=\"cc-us\" data-cc=\"us\">US · United States — calorie counter</h2>"
    ));
    assert!(c.contains(
        "<h2 class=\"g\" id=\"cc-de\" data-cc=\"de\">DE · Germany — calorie counter</h2>"
    ));

    let us = section(&c, "id=\"cc-us\"", "id=\"cc-de\"");
    let de = section(&c, "id=\"cc-de\"", "id=\"research\"");

    // CURRENT column + all draft columns visible, each with + Compare into the side panel
    assert!(us.contains("<div class=\"c col cur\" data-col=\"us-live\">"));
    assert!(us.contains("<div class=\"c col\" data-col=\"us-draft-a\">"));
    assert!(us.contains("<div class=\"c col\" data-col=\"us-panorama\">"));
    assert!(de.contains("data-cmp=\"de-draft-a\""));
    assert!(c.contains("id=\"cmp-data\""));

    // Inside the current search phone: app row first, then NutriFaux, then FitFable, 3 shots each
    let cur = section(us, "c col cur", "data-col=\"us-draft-a\"");
    let us_search = section(cur, "dev mk-search", "dev mk-product");
    let app_pos = us_search.find("mk-row mk-you").expect("no app row");
    let nf_pos = us_search.find("NutriFaux Tracker").expect("no NutriFaux");
    let ff_pos = us_search.find("FitFable Coach").expect("no FitFable");
    assert!(app_pos < nf_pos && nf_pos < ff_pos);
    assert!(!us_search.contains("PlatePal"));
    assert!(us.contains("Not on the App Store: PlatePal."));
    assert!(us_search.contains("../store/nutrifaux/us/03.jpg"));
    assert!(!us_search.contains("../store/nutrifaux/us/04.jpg"));
    assert!(us_search.contains("../store/fitfable/us/03.jpg"));
    assert!(!us_search.contains("../store/fitfable/us/04.jpg"));

    // Panorama column: 3 slices and an Ad-tinted row
    let pano = &us[us.find("data-col=\"us-panorama\"").unwrap()..];
    let pano_search = section(pano, "dev mk-search", "dev mk-product");
    assert!(pano_search.contains("mk-row mk-you ad"));
    assert!(pano_search.contains("<div class=\"mk-adt\">Ad</div>"));
    assert_eq!(pano_search.matches("class=\"mk-slice\"").count(), 3);

    // Draft A product phone has the full 4-frame strip
    let draft = section(us, "data-col=\"us-draft-a\"", "data-col=\"us-panorama\"");
    let prod = &draft[draft.find("dev mk-product").expect("no product phone")..];
    assert!(prod.contains("../creatives/store/a/04.png"));
    assert!(prod.contains("src=\"../assets/icon.png\""));

    // DE uses the localized NutriFaux name and falls back to US for FitFable
    let de_search = section(de, "dev mk-search", "dev mk-product");
    assert!(de_search.contains("NutriFaux Kalorien"));
    assert!(de_search.contains("../store/nutrifaux/de/01.jpg"));
    assert!(de_search.contains("FitFable Coach"));
    assert!(de_search.contains("../store/fitfable/us/01.jpg"));
}

#[test]
fn compare_board_final_set_on_top_and_per_country_query_map() {
    let t = tmp();
    let dir = t.path();
    for d in ["a", "b"] {
        fs::create_dir_all(dir.join("creatives").join(d)).unwrap();
        fs::write(dir.join("creatives").join(d).join("01.png"), "").unwrap();
    }
    let s = yaml(
        "app:\n  name: Mealmark\n  keywords: {US: calorie counter, DE: kalorienzähler}\n  store:\n    sets:\n      - name: First\n        frames: creatives/a/*.png\n      - name: Chosen\n        note: The <final> pick\n        final: true\n        frames: creatives/b/*.png\nmarket:\n  countries: [US, DE]\ncompetitors:\n  - name: Rival\n    app_store_id: ''\n",
    );
    let c = design_book(&s, dir);
    let sets = section(&c, "id=\"sets\"", "id=\"cc-us\"");
    assert!(sets.find("data-set=\"chosen\"").unwrap() < sets.find("data-set=\"first\"").unwrap());
    assert!(sets.contains("<div class=\"c top\" data-set=\"chosen\">"));
    assert!(
        sets.contains("<p class=\"n\">The &#60;final&#62; pick</p>"),
        "{sets}"
    );
    assert!(c.contains(
        "<h2 class=\"g\" id=\"cc-us\" data-cc=\"us\">US · United States — calorie counter</h2>"
    ));
    assert!(c.contains(
        "<h2 class=\"g\" id=\"cc-de\" data-cc=\"de\">DE · Germany — kalorienzähler</h2>"
    ));
    // no Live fetched: no CURRENT column, all sets visible with country-scoped + Compare
    assert!(!c.contains("c col cur"));
    assert!(c.contains("<div class=\"c col\" data-col=\"us-first\">"));
    assert!(c.contains("<div class=\"c col\" data-col=\"us-chosen\">"));
    assert!(c.contains("<div class=\"c col\" data-col=\"de-first\">"));
    assert!(c.contains("<div class=\"c col\" data-col=\"de-chosen\">"));
}

#[test]
fn compare_search_phone_ranks_competitors_by_country_rating_count_unless_listed() {
    let t = tmp();
    let dir = t.path();
    for (slug, id, ratings) in [
        ("alpha", "1", 10),
        ("beta", "2", 9000),
        ("gamma", "3", 500),
        ("delta", "4", 0),
        ("omega", "5", 70000),
    ] {
        let base = dir.join("store").join(slug).join("us");
        fs::create_dir_all(&base).unwrap();
        fs::write(
            base.join("meta.json"),
            serde_json::json!({ "id": id, "name": slug, "ratings": ratings, "screenshots": [] })
                .to_string(),
        )
        .unwrap();
    }
    let comps = "competitors:\n  - {name: alpha, app_store_id: '1'}\n  - {name: beta, app_store_id: '2'}\n  - {name: gamma, app_store_id: '3'}\n  - {name: delta, app_store_id: '4'}\n  - {name: omega, app_store_id: '5'}\nmarket:\n  countries: [US]\n";
    let order = |extra: &str| {
        let c = design_book(&yaml(&format!("app:\n  name: Me\n{extra}{comps}")), dir);
        let phone = section(&c, "dev mk-search", "dev mk-product").to_string();
        let mut hits: Vec<(usize, &str)> = ["omega", "beta", "gamma", "alpha", "delta"]
            .iter()
            .filter_map(|n| phone.find(&format!("<b>{n}</b>")).map(|p| (p, *n)))
            .collect();
        hits.sort();
        hits.into_iter().map(|(_, n)| n).collect::<Vec<_>>()
    };
    assert_eq!(order(""), ["omega", "beta", "gamma", "alpha"]);
    assert_eq!(
        order("  store:\n    search: [delta, alpha]\n"),
        ["delta", "alpha"]
    );
}

// "design: a board shows its own capture, or none"
#[test]
fn a_board_shows_its_own_capture_or_none() {
    let book = |captures: &[&str], boards: &[&str]| {
        let t = tmp();
        let dir = t.path();
        for f in captures.iter().chain(boards) {
            fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            fs::write(dir.join(f), "").unwrap();
        }
        let s = yaml("market:\n  locales: [en, de]\nparts:\n  mobile:\n    shots: renders/**/*.jpg\n    sections:\n      - section: All\n        boards: boards/**/*.html\n");
        let d = design_book(&s, dir);
        // the picture of each tile, in the order of the boards
        boards
            .iter()
            .map(|b| {
                let link = d
                    .find(&format!("href=\"../{b}\""))
                    .unwrap_or_else(|| panic!("{b} is not in the book"));
                let img = d[..link].rfind("<img src=\"").unwrap() + 10;
                d[img..img + d[img..].find('"').unwrap()].to_string()
            })
            .collect::<Vec<_>>()
    };
    let own = |b: &str| format!("./shots/{b}-390.jpg"); // what `appbook thumbs` draws

    // a longer name is another board, whichever sorts first
    assert_eq!(
        book(
            &["renders/home-dark-390.jpg", "renders/home-390.jpg"],
            &["boards/home.html"]
        ),
        ["../renders/home-390.jpg"]
    );
    assert_eq!(
        book(&["renders/home-dark-390.jpg"], &["boards/home.html"]),
        [own("boards/home")]
    );
    // both spellings of the name
    assert_eq!(
        book(&["renders/home.html-390.jpg"], &["boards/home.html"]),
        ["../renders/home.html-390.jpg"]
    );
    // the same name in several folders: the board's own folder, then the shortest way to it
    assert_eq!(
        book(
            &[
                "renders/app/home-390.jpg",
                "renders/old/app/home-390.jpg",
                "renders/web/home-390.jpg"
            ],
            &["boards/app/home.html", "boards/web/home.html"]
        ),
        ["../renders/app/home-390.jpg", "../renders/web/home-390.jpg"]
    );
    // a folder of another language is another picture, and between two equals nobody guesses
    assert_eq!(
        book(&["renders/de/home-390.jpg"], &["boards/home.html"]),
        [own("boards/home")]
    );
    assert_eq!(
        book(
            &["renders/de/home-390.jpg", "renders/home-390.jpg"],
            &["boards/de/home.html"]
        ),
        ["../renders/de/home-390.jpg"]
    );
    assert_eq!(
        book(
            &["renders/a/home-390.jpg", "renders/b/home-390.jpg"],
            &["boards/home.html"]
        ),
        [own("boards/home")]
    );
    // the board's folders count wherever they stand in the capture's path
    assert_eq!(
        book(
            &[
                "renders/app/phone/x/home-390.jpg",
                "renders/web/phone/home-390.jpg"
            ],
            &["boards/app/home.html"]
        ),
        ["../renders/app/phone/x/home-390.jpg"]
    );
    for below in ["390", "en"] {
        let [app, web] = ["app", "web"].map(|f| format!("renders/{f}/{below}/home-390.jpg"));
        assert_eq!(
            book(
                &[&app, &web],
                &["boards/app/home.html", "boards/web/home.html"]
            ),
            [format!("../{app}"), format!("../{web}")]
        );
    }
    // a capture that fits another board of that name as well or better is not this board's
    assert_eq!(
        book(
            &["renders/web/home-390.jpg"],
            &["boards/app/home.html", "boards/web/home.html"]
        ),
        [
            own("boards/app/home"),
            "../renders/web/home-390.jpg".to_string()
        ]
    );
    assert_eq!(
        book(
            &["renders/home-390.jpg"],
            &["boards/app/home.html", "boards/web/home.html"]
        ),
        [own("boards/app/home"), own("boards/web/home")]
    );
}

/// The other board of that name is known however the book comes to draw it, at the width it is drawn at.
#[test]
fn a_capture_of_a_board_known_only_by_a_step_or_the_web_map_stays_that_board_s() {
    let shown = |parts: &str, files: &[&str], capture: &str| {
        let t = tmp();
        let dir = t.path();
        for f in files.iter().chain([&capture]) {
            fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            fs::write(dir.join(f), "").unwrap();
        }
        let rows: Vec<_> = files
            .iter()
            .map(|b| format!("{{\"screen\":\"home\",\"now\":\"x-390.png\",\"target\":\"{b}\"}}"))
            .collect();
        fs::write(dir.join("map.json"), format!("[{}]", rows.join(","))).unwrap();
        let s = yaml(&format!("parts:\n{parts}"));
        let widths: Vec<_> = boards(&s, dir).iter().map(|b| b.w).collect();
        assert_eq!(widths, [390, 390], "what `appbook thumbs` draws");
        let d = design_book(&s, dir);
        files
            .iter()
            .map(|b| {
                let link = d
                    .find(&format!("href=\"../{b}\""))
                    .unwrap_or_else(|| panic!("{b} is not in the book"));
                let img = d[..link].rfind("<img src=\"").unwrap() + 10;
                d[img..].starts_with(&format!("../{capture}\""))
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        shown(
            "  mobile:\n    shots: renders/**/*.jpg\n    sections:\n      - {section: A, boards: boards/app/*.html}\n      - {section: B, steps: [boards/web/home.html]}\n",
            &["boards/app/home.html", "boards/web/home.html"],
            "renders/web/home-390.jpg"
        ),
        [false, true]
    );
    assert_eq!(
        shown(
            "  web:\n    shots: renders/**/*.jpg\n    sections:\n      - {section: All, boards: boards/**/*.html}\n",
            &["boards/app/phone/home.html", "boards/web/phone/home.html"],
            "renders/web/phone/home-390.jpg"
        ),
        [false, true]
    );
    assert_eq!(
        shown(
            "  web:\n    map: map.json\n    shots: renders/**/*.jpg\n    sections:\n      - {section: Home, screens: [home]}\n",
            &["boards/app/home.html", "boards/web/home.html"],
            "renders/web/home-390.jpg"
        ),
        [false, true]
    );
}

#[test]
fn a_web_now_capture_never_comes_from_another_language() {
    let book = |captures: &[&str]| {
        let t = tmp();
        let dir = t.path();
        fs::create_dir_all(dir.join("boards/de")).unwrap();
        fs::write(dir.join("boards/de/home.html"), "<p>x</p>").unwrap();
        for f in captures {
            fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            fs::write(dir.join(f), "").unwrap();
        }
        fs::write(
            dir.join("map.json"),
            r#"[{"now":"home-390.png","target":"boards/de/home.html","screen":"home","state":"today","width":390}]"#,
        )
        .unwrap();
        let s = yaml(
            "market:
  locales: [en, de]
parts:
  web:
    map: map.json
    base: .
    now: web-shots/**/*.jpg
    sections:
      - section: Home
        screens: [home]
",
        );
        design_book(&s, dir)
    };
    let both = book(&["web-shots/en/home-390.jpg", "web-shots/de/home-390.jpg"]);
    assert!(both.contains("class=\"cap\" href=\"../web-shots/de/home-390.jpg\""));
    assert!(!both.contains("../web-shots/en/home-390.jpg"));
    let wrong_only = book(&["web-shots/en/home-390.jpg"]);
    assert!(!wrong_only.contains("../web-shots/en/home-390.jpg"));
}

#[test]
fn a_capture_s_language_is_read_inside_the_project() {
    let shown = |project: &str, locales: &str, capture: &str, board: &str| {
        let t = tmp();
        let dir = &t.path().join(project);
        for f in [capture, board] {
            fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            fs::write(dir.join(f), "").unwrap();
        }
        let s = yaml(&format!("market:\n  locales: [{locales}]\nparts:\n  mobile:\n    shots: renders/**/*.jpg\n    sections:\n      - section: All\n        boards: boards/**/*.html\n"));
        design_book(&s, dir).contains(&format!("<img src=\"../{capture}\""))
    };
    // a project that lies under a folder named like a language
    assert!(shown(
        "de/shop",
        "en, de",
        "renders/en/home-390.jpg",
        "boards/home.html"
    ));
    assert!(!shown(
        "de/shop",
        "en, de",
        "renders/de/home-390.jpg",
        "boards/home.html"
    ));
    // `de` is the folder of `de-DE`
    assert!(!shown(
        "shop",
        "en-US, de-DE",
        "renders/de/home-390.jpg",
        "boards/home.html"
    ));
    assert!(shown(
        "shop",
        "en-US, de-DE",
        "renders/de/home-390.jpg",
        "boards/de-DE/home.html"
    ));
}

fn write_phone_width_project(dir: &Path) {
    fs::create_dir_all(dir.join("boards")).unwrap();
    fs::write(dir.join("boards/home.html"), "<p>home</p>").unwrap();
}

fn phone_width_spec() -> Spec {
    yaml("parts:\n  web:\n    sections:\n      - section: Home\n        boards: boards/*.html\n")
}

#[test]
fn folders_above_the_project_never_decide_phone_board_width() {
    let t = tmp();
    let plain = t.path().join("plain/project");
    let nested = t.path().join("ios/project");
    for dir in [&plain, &nested] {
        write_phone_width_project(dir);
    }
    let s = phone_width_spec();
    let plain_widths: Vec<_> = boards(&s, &plain).iter().map(|b| b.w).collect();
    let nested_widths: Vec<_> = boards(&s, &nested).iter().map(|b| b.w).collect();
    assert_eq!(plain_widths, nested_widths);
    assert_eq!(design_book(&s, &plain), design_book(&s, &nested));
}

#[test]
fn phone_board_width_and_narrow_are_whole_file_name_parts() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("boards")).unwrap();
    for name in [
        "wide-3900.html",
        "wide-390x.html",
        "unnarrow.html",
        "narrower.html",
        "phone-390.html",
        "phone-390x844.html",
        "phone-narrow.html",
    ] {
        fs::write(dir.join("boards").join(name), "<p>x</p>").unwrap();
    }
    let s = phone_width_spec();
    let widths: std::collections::HashMap<String, u32> = boards(&s, dir)
        .iter()
        .map(|b| {
            (
                b.file.file_name().unwrap().to_string_lossy().to_string(),
                b.w,
            )
        })
        .collect();
    for name in [
        "wide-3900.html",
        "wide-390x.html",
        "unnarrow.html",
        "narrower.html",
    ] {
        assert_eq!(widths[name], 1280, "{name}");
    }
    for name in ["phone-390.html", "phone-390x844.html", "phone-narrow.html"] {
        assert_eq!(widths[name], 390, "{name}");
    }
}

fn write_beside_board_project(root: &Path) -> PathBuf {
    let dir = root.join("product/appbook");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("appbook.yaml"), "parts: {}\n").unwrap();
    for file in [
        "product/design/ios/a.html",
        "product/design/phone/b.html",
        "product/design/web/c.html",
    ] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "<p>x</p>").unwrap();
    }
    dir
}

fn beside_board_spec() -> Spec {
    yaml("parts:\n  web:\n    sections:\n      - section: Home\n        boards: [../design/ios/a.html, ../design/phone/b.html, ../design/web/c.html]\n")
}

fn widths_by_file_name(s: &Spec, dir: &Path) -> std::collections::HashMap<String, u32> {
    boards(s, dir)
        .iter()
        .map(|b| {
            (
                b.file.file_name().unwrap().to_string_lossy().to_string(),
                b.w,
            )
        })
        .collect()
}

#[test]
fn board_folders_relative_to_appbook_yaml_decide_phone_width() {
    let t = tmp();
    let plain = write_beside_board_project(&t.path().join("plain/project"));
    let nested = write_beside_board_project(&t.path().join("ios/project"));
    let s = beside_board_spec();
    let plain_widths = widths_by_file_name(&s, &plain);
    let nested_widths = widths_by_file_name(&s, &nested);
    for (root, widths) in [("plain", &plain_widths), ("nested", &nested_widths)] {
        assert_eq!(widths["a.html"], 390, "{root} ios board");
        assert_eq!(widths["b.html"], 390, "{root} phone board");
        assert_eq!(widths["c.html"], 1280, "{root} web board");
    }
    assert_eq!(plain_widths, nested_widths);
    assert_eq!(design_book(&s, &plain), design_book(&s, &nested));
}

#[test]
fn book_without_competitors_has_no_compare_part_and_no_broken_link() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("boards")).unwrap();
    fs::write(dir.join("boards/home.html"), "<title>Home</title>").unwrap();
    let s = yaml(
        "app:\n  name: Solo\nparts:\n  mobile:\n    sections:\n      - section: Main\n        boards: boards/*.html\n",
    );
    let d = design_book(&s, dir);
    assert!(!d.contains("value=\"compare\""));
    assert!(!d.contains("pane pc"));
    let c = compare_book(&s, dir);
    assert!(c.contains("design.html"));
    assert!(!c.contains("#part=compare"));
    assert!(
        c.len() < 1000,
        "compare stub should be short, got {} B",
        c.len()
    );
}

#[test]
fn compare_html_is_short_redirect_stub_for_books_with_competitors() {
    let t = tmp();
    let dir = t.path();
    let s = yaml("app:\n  name: Mealmark\ncompetitors:\n  - name: Rival\n    app_store_id: ''\n");
    let c = compare_book(&s, dir);
    assert!(c.contains("design.html#part=compare"));
    assert!(c.contains("cmp"));
    assert!(
        c.len() < 1000,
        "compare stub should be short, got {} B",
        c.len()
    );
    let d = design_book(&s, dir);
    assert!(d.contains("name=\"part\" value=\"compare\""));
    assert!(d.contains("<div class=\"pane pc\""));
}

#[test]
fn store_sets_map_languages_to_countries_and_name_fallback_in_title() {
    let t = tmp();
    let dir = t.path();
    let parse_sets = |yaml_text: &str| -> Vec<serde_json::Value> {
        let d = design_book(&yaml(yaml_text), dir);
        let marker = "<script type=\"application/json\" id=\"cmp-data\">";
        let start = d.find(marker).expect("missing cmp-data") + marker.len();
        let end = d[start..].find("</script>").expect("unterminated cmp-data");
        let v: serde_json::Value = serde_json::from_str(&d[start..start + end]).unwrap();
        v["sets"].as_array().unwrap().clone()
    };

    // Table test: (folder, locale, countries) -> (country, optional "beside XX" note)
    // Covers every example across all four reviews.
    type Case<'a> = (&'a str, &'a str, &'a [&'a str], &'a str, Option<&'a str>);
    let cases: &[Case<'_>] = &[
        // Review 1: language -> country mapping and primary-country fallback
        (
            "en",
            "en",
            &["US", "SE", "DK", "CZ", "UA", "CN"],
            "us",
            None,
        ),
        (
            "sv",
            "sv",
            &["US", "SE", "DK", "CZ", "UA", "CN"],
            "se",
            None,
        ),
        (
            "da",
            "da",
            &["US", "SE", "DK", "CZ", "UA", "CN"],
            "dk",
            None,
        ),
        (
            "cs",
            "cs",
            &["US", "SE", "DK", "CZ", "UA", "CN"],
            "cz",
            None,
        ),
        (
            "uk",
            "uk",
            &["US", "SE", "DK", "CZ", "UA", "CN"],
            "ua",
            None,
        ),
        (
            "zh",
            "zh",
            &["US", "SE", "DK", "CZ", "UA", "CN"],
            "cn",
            None,
        ),
        ("sv", "sv", &["US", "DE"], "us", Some("beside US")),
        // Review 2: missing named region carries "beside XX" even on language hit
        ("de", "de", &["US", "GB", "DE"], "de", None),
        (
            "de-CH",
            "de-CH",
            &["US", "GB", "DE"],
            "de",
            Some("beside DE"),
        ),
        ("pt-PT", "pt-PT", &["US", "BR"], "br", Some("beside BR")),
        ("de-CH", "de-CH", &["US", "CH"], "ch", None),
        // Review 3: parts.store.dirs folder region, 3-digit regions, es-419 LatAm before ES
        ("en-GB", "en", &["US", "GB", "ES", "MX"], "gb", None),
        ("en-AU", "en", &["US", "ES"], "us", Some("beside US")),
        ("german", "de", &["US", "GB", "DE"], "de", None),
        ("es-419", "es-419", &["US", "GB", "ES", "MX"], "mx", None),
        ("es-419", "es-419", &["US", "AR", "ES"], "ar", None),
        ("es-419", "es-419", &["US", "ES"], "es", Some("beside ES")),
        ("en-001", "en-001", &["US", "GB"], "us", Some("beside US")),
        // Review 4: regional locale reusing bare language folder, en_GB, and nested folder paths
        ("en", "en-GB", &["US", "GB"], "gb", None),
        ("de", "de-CH", &["DE", "CH"], "ch", None),
        ("pt", "pt-PT", &["BR", "PT"], "pt", None),
        ("de", "de-CH", &["US", "DE"], "de", Some("beside DE")),
        ("en_GB", "en", &["US", "GB"], "gb", None),
        ("en-GB/iphone", "en", &["US", "GB"], "gb", None),
        ("ios/en-GB/iphone", "en", &["US", "GB"], "gb", None),
        ("en/en-GB", "en", &["US", "GB"], "gb", None),
        ("ui/en-GB", "en", &["US", "GB"], "gb", None),
        ("tv/en-GB", "en", &["US", "GB"], "gb", None),
        ("my/de", "de", &["US", "MY", "DE"], "de", None),
        ("gb", "en", &["US", "GB"], "gb", None),
        ("au", "en", &["US", "AU"], "au", None),
        ("mx", "es", &["ES", "MX"], "mx", None),
        ("at", "de", &["DE", "AT"], "at", None),
        ("gb/en", "en", &["US", "GB"], "gb", None),
        ("en/gb", "en", &["US", "GB"], "gb", None),
        ("gb/en", "en", &["US", "DE"], "us", Some("beside US")),
        ("ch/de", "de", &["DE", "CH"], "ch", None),
        ("mx/es", "es", &["ES", "MX"], "mx", None),
        ("my/en", "en", &["US", "MY"], "us", None),
        ("en-US", "en-GB", &["US", "GB"], "us", None),
        ("us/en", "en-GB", &["US", "GB"], "us", None),
        ("en-AU", "en-GB", &["US", "GB"], "gb", None),
        ("au/en", "en-GB", &["US", "GB"], "gb", None),
    ];

    for &(folder, loc, ccs, want_cc, want_note) in cases {
        let p = dir.join("frames").join(folder);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("01.jpg"), "").unwrap();
        let cc_list = ccs.join(", ");
        let dirs_block = if folder == loc {
            String::new()
        } else {
            format!("    dirs:\n      \"{loc}\": \"{folder}\"\n")
        };
        let yaml_text = format!(
            "app:\n  name: Demo\nmarket:\n  countries: [{cc_list}]\n  locales: [\"{loc}\"]\nparts:\n  store:\n    frames: frames/{{locale}}/*.jpg\n{dirs_block}competitors:\n  - name: Rival\n    app_store_id: ''\n"
        );
        let sets = parse_sets(&yaml_text);
        let set_id = format!("store-{}", loc.to_ascii_lowercase().replace('_', "-"));
        let s = sets
            .iter()
            .find(|x| x["id"].as_str() == Some(set_id.as_str()))
            .unwrap_or_else(|| {
                panic!("missing set {set_id} for folder={folder} loc={loc}: {sets:?}")
            });
        assert_eq!(
            s["cc"].as_str(),
            Some(want_cc),
            "folder={folder} loc={loc} ccs={ccs:?}: {s}"
        );
        let label = s["label"].as_str().unwrap();
        match want_note {
            Some(note) => assert!(
                label.ends_with(&format!(" · {note}")),
                "expected '{note}' in label for folder={folder} loc={loc} ccs={ccs:?}, got '{label}'"
            ),
            None => assert!(
                !label.contains("beside"),
                "unexpected fallback note for folder={folder} loc={loc} ccs={ccs:?}, got '{label}'"
            ),
        }
    }

    // Equal folder labels must never yield duplicate set titles: show the locale too
    let dup_shared = parse_sets(
        "app:\n  name: Demo\nmarket:\n  countries: [US, GB]\n  locales: [en, en-GB]\nparts:\n  store:\n    frames: frames/{locale}/*.jpg\n    dirs:\n      en-GB: en\ncompetitors:\n  - name: Rival\n    app_store_id: ''\n",
    );
    let find = |sets: &[serde_json::Value], id: &str| {
        sets.iter()
            .find(|x| x["id"].as_str() == Some(id))
            .unwrap_or_else(|| panic!("missing set {id}"))
            .clone()
    };
    let s_en = find(&dup_shared, "store-en");
    let s_gb = find(&dup_shared, "store-en-gb");
    assert_eq!(s_en["cc"], serde_json::json!("us"));
    assert_eq!(s_gb["cc"], serde_json::json!("gb"));
    assert_eq!(s_en["label"], serde_json::json!("Store · English (EN)"));
    assert_eq!(s_gb["label"], serde_json::json!("Store · English (UK)"));
    assert_ne!(s_en["label"], s_gb["label"]);

    let dup_both = parse_sets(
        "app:\n  name: Demo\nmarket:\n  countries: [US, GB]\n  locales: [en-US, en-GB]\nparts:\n  store:\n    frames: frames/{locale}/*.jpg\n    dirs:\n      en-US: en\n      en-GB: en\ncompetitors:\n  - name: Rival\n    app_store_id: ''\n",
    );
    let s_us2 = find(&dup_both, "store-en-us");
    let s_gb2 = find(&dup_both, "store-en-gb");
    assert_eq!(s_us2["cc"], serde_json::json!("us"));
    assert_eq!(s_gb2["cc"], serde_json::json!("gb"));
    assert_eq!(s_us2["label"], serde_json::json!("Store · English (US)"));
    assert_eq!(s_gb2["label"], serde_json::json!("Store · English (UK)"));
    assert_ne!(s_us2["label"], s_gb2["label"]);
}

#[test]
fn second_build_in_same_process_sees_changed_meta_added_picture_and_swapped_symlink() {
    let write = |path: &Path, content: &str| {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    };
    let dir = tmp();
    let root = dir.path();

    // Store meta.json for a competitor
    let meta_path = root.join("store/rival/us/meta.json");
    write(
        &meta_path,
        r#"{"id":"111111","name":"Rival","seller":"Old Seller","price":"$4.99","rating":4.2,"ratings":100,"screenshots":[]}"#,
    );

    // Captures folder with one initial picture
    write(&root.join("captures/rival/01.jpg"), "img1");

    // Two real targets for symlink swap (both a file symlink and a folder symlink)
    write(&root.join("targets/file-v1.jpg"), "v1");
    write(&root.join("targets/file-v2.jpg"), "v2");
    write(&root.join("targets/dir-v1/shot.jpg"), "d1");
    write(&root.join("targets/dir-v2/shot.jpg"), "d2");
    fs::create_dir_all(root.join("linked")).unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            root.join("targets/file-v1.jpg"),
            root.join("linked/file.jpg"),
        )
        .unwrap();
        std::os::unix::fs::symlink(root.join("targets/dir-v1"), root.join("linked/folder"))
            .unwrap();
    }
    #[cfg(not(unix))]
    {
        write(&root.join("linked/file.jpg"), "v1");
        write(&root.join("linked/folder/shot.jpg"), "d1");
    }

    let s = yaml(
        "app:\n  name: Demo\nmarket:\n  countries: [US]\n  locales: [en]\nparts:\n  reference: {}\ncompetitors:\n  - name: Rival\n    app_store_id: '111111'\n    captures:\n      store: captures/rival\n      onboarding: linked\n      product: linked/folder\n",
    );

    // First build
    let out1 = appbook::books::build(&s, root);
    let html1 = fs::read_to_string(out1.join("design.html")).unwrap();
    assert!(html1.contains("Old Seller"));
    assert!(html1.contains("01.jpg"));
    assert!(!html1.contains("02.jpg"));
    #[cfg(unix)]
    {
        assert!(html1.contains("targets/file-v1.jpg"));
        assert!(!html1.contains("targets/file-v2.jpg"));
        assert!(html1.contains("targets/dir-v1/shot.jpg"));
        assert!(!html1.contains("targets/dir-v2/shot.jpg"));
    }

    // Mutate all three before building a second time in the same process:
    // 1. Change meta.json
    write(
        &meta_path,
        r#"{"id":"111111","name":"Rival","seller":"New Seller","price":"$9.99","rating":4.9,"ratings":250,"screenshots":[]}"#,
    );
    // 2. Add a picture
    write(&root.join("captures/rival/02.jpg"), "img2");
    // 3. Swap both symbolic links
    #[cfg(unix)]
    {
        fs::remove_file(root.join("linked/file.jpg")).unwrap();
        std::os::unix::fs::symlink(
            root.join("targets/file-v2.jpg"),
            root.join("linked/file.jpg"),
        )
        .unwrap();
        fs::remove_file(root.join("linked/folder")).unwrap();
        std::os::unix::fs::symlink(root.join("targets/dir-v2"), root.join("linked/folder"))
            .unwrap();
    }

    // Second build in the same process must see every change
    let out2 = appbook::books::build(&s, root);
    let html2 = fs::read_to_string(out2.join("design.html")).unwrap();
    assert!(html2.contains("New Seller"));
    assert!(!html2.contains("Old Seller"));
    assert!(html2.contains("$9.99"));
    assert!(html2.contains("01.jpg"));
    assert!(html2.contains("02.jpg"));
    #[cfg(unix)]
    {
        assert!(html2.contains("targets/file-v2.jpg"));
        assert!(!html2.contains("targets/file-v1.jpg"));
        assert!(html2.contains("targets/dir-v2/shot.jpg"));
        assert!(!html2.contains("targets/dir-v1/shot.jpg"));
    }
}

#[test]
fn project_folder_with_glob_brackets_keeps_compare_store_set_frames() {
    let dir = tmp();
    let project = dir.path().join("pro[1]");
    fs::create_dir_all(project.join("shots/en")).unwrap();
    fs::write(project.join("shots/en/01.jpg"), "f1").unwrap();
    fs::write(project.join("shots/en/02.jpg"), "f2").unwrap();

    let s = yaml(
        "app:\n  name: Demo\n  store:\n    sets:\n      - name: Main\n        frames: shots/{locale}\nmarket:\n  countries: [US]\n  locales: [en]\nparts:\n  store:\n    frames: shots/{locale}\ncompetitors:\n  - name: Rival\n    app_store_id: ''\n",
    );

    let html = design_book(&s, &project);
    let cmp = section(&html, "id=\"sets\"", "id=\"research\"");
    assert!(
        cmp.contains("../shots/en/01.jpg") && cmp.contains("../shots/en/02.jpg"),
        "expected Compare creative set frames under pro[1], got:\n{cmp}"
    );
    assert!(
        !cmp.contains("No frames yet."),
        "Compare lost store set frames when project dir contained brackets:\n{cmp}"
    );
}

fn filesystem_ignores_case(dir: &Path) -> bool {
    let probe = dir.join("CaseProbe.txt");
    fs::write(&probe, "probe").unwrap();
    let lower = dir.join("caseprobe.txt");
    let same = lower.exists()
        && probe
            .canonicalize()
            .ok()
            .zip(lower.canonicalize().ok())
            .is_some_and(|(a, b)| a == b);
    let _ = fs::remove_file(&probe);
    same
}

#[test]
fn typed_paths_preserve_on_disk_case_on_case_insensitive_disk() {
    let dir = tmp();
    let root = dir.path();
    if !filesystem_ignores_case(root) {
        return;
    }

    fs::create_dir_all(root.join("assets/sub")).unwrap();
    fs::create_dir_all(root.join("boards")).unwrap();
    fs::write(root.join("assets/icon.png"), "ic").unwrap();
    fs::write(root.join("assets/sub/badge.png"), "bg").unwrap();
    fs::write(
        root.join("boards/home.html"),
        "<!doctype html><html><head><title>Home</title></head><body></body></html>",
    )
    .unwrap();
    fs::write(
        root.join("web-map.json"),
        r#"[{"screen":"main","state":"Home","now":"","target":"boards/Home.HTML"}]"#,
    )
    .unwrap();

    let s = yaml(
        "app:\n  name: Demo\n  icon: assets/Icon.PNG\nmarket:\n  countries: [US]\n  locales: [en]\nparts:\n  brand:\n    icons: [assets/*/Badge.PNG]\n  web:\n    map: web-map.json\n    base: .\ncompetitors:\n  - name: Rival\n    app_store_id: ''\n",
    );

    let html = design_book(&s, root);
    assert!(
        html.contains("../assets/icon.png"),
        "app.icon should resolve to on-disk lowercase icon.png"
    );
    assert!(
        !html.contains("Icon.PNG"),
        "app.icon kept typed case instead of on-disk case"
    );
    assert!(
        html.contains("../assets/sub/badge.png"),
        "glob with literal last segment should resolve to on-disk lowercase badge.png"
    );
    assert!(
        !html.contains("Badge.PNG"),
        "glob with literal last segment kept typed case"
    );
    assert!(
        html.contains("../boards/home.html"),
        "web map target should resolve to on-disk lowercase home.html"
    );
    assert!(
        !html.contains("Home.HTML"),
        "web map target kept typed case instead of on-disk case"
    );
}

fn parse_cmp_data(html: &str) -> serde_json::Value {
    let marker = "<script type=\"application/json\" id=\"cmp-data\">";
    let start = html.find(marker).expect("missing cmp-data") + marker.len();
    let end = html[start..]
        .find("</script>")
        .expect("unterminated cmp-data");
    serde_json::from_str(&html[start..start + end]).unwrap()
}

#[test]
fn store_cards_absent_leaves_cmp_data_and_compare_redirect_unchanged() {
    let t = tmp();
    let dir = t.path();
    let s = yaml(
        "app:\n  name: Plain\nmarket:\n  countries: [US, DE]\ncompetitors:\n  - name: Rival\n    app_store_id: ''\n",
    );
    let html = design_book(&s, dir);
    let data = parse_cmp_data(&html);
    assert!(
        data.get("cards").is_none(),
        "no store_cards anywhere must omit cards from cmp-data: {data}"
    );
    assert!(
        data.get("country_names").is_none(),
        "no store_cards anywhere must omit country_names from cmp-data: {data}"
    );
    assert!(store_card_warnings(&s, dir).is_empty());
    let cmp = compare_book(&s, dir);
    assert!(
        !cmp.contains("\"view\""),
        "compare.html should stay identical when no store_cards exist: {cmp}"
    );
}

#[test]
fn store_cards_json_warnings_escaping_and_http_only_links() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("cards")).unwrap();
    fs::write(dir.join("cards/own.svg"), "<svg/>").unwrap();
    fs::write(dir.join("cards/rival.svg"), "<svg/>").unwrap();

    let s = yaml(
        r#"app:
  name: Demo
  store:
    cards:
      - kind: header
        file: cards/own.svg
        medium: "picture <script>x</script>"
        date: "2026-04-10"
        source: https://example.com/store/demo?a=1&b=2
        note: "Own <b>note</b>"
      - kind: banner
        file: cards/own.svg
market:
  countries: [US, DE]
competitors:
  - name: Rival
    app_store_id: ""
    store_cards:
      - kind: phone
        file: cards/rival.svg
        medium: photo on phone
        date: "2026-04-09"
        country: US
        source: "javascript:alert(1)"
      - kind: search
        file: null
        medium: checked
        date: "2026-04-09"
        source: App Store US
      - kind: header
        file: cards/does-not-exist.png
        medium: picture
        country: DE
"#,
    );

    let warnings = store_card_warnings(&s, dir);
    assert_eq!(warnings.len(), 2, "expected 2 warnings, got {warnings:?}");
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("app.store.cards[1]") && w.contains("banner")),
        "unknown kind warning missing: {warnings:?}"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("Rival store_cards[2]") && w.contains("cards/does-not-exist.png")),
        "missing file warning missing: {warnings:?}"
    );

    let html = design_book(&s, dir);
    assert!(
        !html.contains("<script>x</script>"),
        "raw script tag must never appear in HTML"
    );
    assert!(html.contains("class=\"note warn\""));
    assert!(html.contains("unknown store card kind"));
    assert!(html.contains("cards/does-not-exist.png"));

    let data = parse_cmp_data(&html);
    let me_cards = data["cards"]["me"].as_array().expect("me cards");
    assert_eq!(me_cards.len(), 1, "unknown kind must be skipped");
    assert_eq!(me_cards[0]["kind"], "header");
    assert_eq!(me_cards[0]["state"], "found");
    assert_eq!(me_cards[0]["src"], "../cards/own.svg");
    assert_eq!(
        me_cards[0]["source_href"],
        "https://example.com/store/demo?a=1&b=2"
    );
    assert_eq!(
        me_cards[0]["source_label"],
        "example.com/store/demo?a=1&b=2"
    );

    let rival_cards = data["cards"]["rival"].as_array().expect("rival cards");
    assert_eq!(rival_cards.len(), 3);
    assert_eq!(rival_cards[0]["kind"], "phone");
    assert_eq!(rival_cards[0]["state"], "found");
    assert_eq!(rival_cards[0]["country"], "us");
    assert_eq!(rival_cards[0]["source"], "javascript:alert(1)");
    assert!(
        rival_cards[0].get("source_href").is_none(),
        "javascript: source must never become a link"
    );
    assert_eq!(rival_cards[1]["kind"], "search");
    assert_eq!(rival_cards[1]["state"], "none");
    assert!(rival_cards[1].get("source_href").is_none());
    assert_eq!(rival_cards[2]["kind"], "header");
    assert_eq!(rival_cards[2]["state"], "missing");
    assert_eq!(rival_cards[2]["missing"], "cards/does-not-exist.png");

    let cmp = compare_book(&s, dir);
    assert!(cmp.contains("\"view\""));

    // CLI `appbook build` names both warnings on stderr and still succeeds without breaking output
    let yaml_path = dir.join("appbook.yaml");
    appbook::spec::save(&yaml_path, &s);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_appbook"))
        .args(["build", yaml_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "build should succeed: {out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("banner"),
        "stderr missing kind warning: {stderr}"
    );
    assert!(
        stderr.contains("cards/does-not-exist.png"),
        "stderr missing file warning: {stderr}"
    );
    assert!(dir.join("book/design.html").is_file());
}

#[test]
fn off_store_card_only_competitor_leaves_frames_mocks_and_research_unchanged() {
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("store/live-rival/us")).unwrap();
    fs::write(
        dir.join("store/live-rival/us/meta.json"),
        r#"{"id":"100001","name":"Live Rival","seller":"Live Co","price":"Free","rating":4.6,"ratings":200,"genre":"Utilities","screenshots":[]}"#,
    )
    .unwrap();
    fs::create_dir_all(dir.join("cards")).unwrap();
    fs::write(dir.join("cards/off.svg"), "<svg/>").unwrap();

    let without_cards = yaml(
        r#"app:
  name: Demo
market:
  countries: [US, DE]
competitors:
  - name: Live Rival
    app_store_id: "100001"
  - name: OffStore
    app_store_id: ""
"#,
    );
    let with_cards = yaml(
        r#"app:
  name: Demo
market:
  countries: [US, DE]
competitors:
  - name: Live Rival
    app_store_id: "100001"
  - name: OffStore
    app_store_id: ""
    store_cards:
      - kind: search
        file: null
        date: "2026-04-10"
      - kind: header
        file: cards/off.svg
        medium: picture
"#,
    );

    let html_without = design_book(&without_cards, dir);
    let html_with = design_book(&with_cards, dir);

    // Search mocks (from #sets through #research) and Research (from #research through end of .pane.pc) are identical.
    let cmp_without = section(&html_without, "id=\"sets\"", "<aside id=\"cmpd\"");
    let cmp_with = section(&html_with, "id=\"sets\"", "<aside id=\"cmpd\"");
    assert_eq!(
        cmp_with, cmp_without,
        "Compare search mocks, Not on the App Store note, and Research must be identical with and without store_cards"
    );
    assert!(cmp_with.contains("Not on the App Store: OffStore."));

    // Frames panel data (`countries`) is identical, while `card_comps` and `cards` carry OffStore for card views.
    let data_without = parse_cmp_data(&html_without);
    let data_with = parse_cmp_data(&html_with);
    assert_eq!(
        data_with["countries"], data_without["countries"],
        "Frames panel competitor lists must be identical with and without store_cards"
    );
    assert_eq!(data_with["card_comps"].as_array().unwrap().len(), 1);
    assert_eq!(data_with["card_comps"][0]["slug"], "offstore");
    assert_eq!(data_with["cards"]["offstore"].as_array().unwrap().len(), 2);
}
