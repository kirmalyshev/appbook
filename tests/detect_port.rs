// Port of /tmp/detect.test.ts (the eight detect/interview cases) to Rust.
// Original brand-fixture references adapted to examples/mealmark; forthtap fixture used as in the original.

use appbook::books::design_book;
use appbook::detect::{detect, prime_detection, DetectionKind, HttpGet, HttpResponse};
use appbook::interview::interview;
use appbook::spec::{load, missing, Spec};
use serde_norway::Value;
use std::cell::RefCell;
use std::path::PathBuf;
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

fn mealmark() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/mealmark/product/appbook/appbook.yaml")
}
fn forthtap() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/forthtap/product/appbook/appbook.yaml")
}

fn lookup_or_404(
    pages: Vec<(&'static str, &'static str)>,
    lookup_kind: Option<&'static str>,
) -> impl Fn(&str) -> HttpResponse {
    move |url| {
        if let Some((_, body)) = pages.iter().find(|(u, _)| *u == url) {
            return resp(body);
        }
        if url.contains("itunes.apple.com/lookup") {
            let kind = lookup_kind.unwrap_or("");
            return json(serde_json::json!({"results":[{"kind":kind}]}));
        }
        err(404)
    }
}

#[test]
fn detect_mealmark_fixture_is_ios() {
    let t = tmp();
    let d = detect(&load(&mealmark()), t.path());
    assert_eq!(d.kind, DetectionKind::Ios);
    for part in ["mobile", "store", "landing", "reference"] {
        assert!(d.parts.contains(&part.to_string()), "missing part {part}");
    }
}

#[test]
fn detect_forthtap_mac_landing_html_cached() {
    let t = tmp();
    let dir = t.path();
    let s = load(&forthtap());
    let page = r#"<a href="https://updates.forthtap.com/download">Download for Mac</a>"#;
    let http = Mock(lookup_or_404(
        vec![
            ("https://forthtap.com", page),
            ("https://forthtap.com/help.html", page),
        ],
        None,
    ));
    prime_detection(&s, dir, &http, &mut |_| {});
    let d = detect(&s, dir);
    assert_eq!(d.kind, DetectionKind::Mac);
    assert_eq!(d.signals[0], "Download for Mac link on forthtap.com");
    assert_eq!(d.parts, vec!["desktop", "landing", "reference"]);
    assert!(dir.join("book/shots/landing/home.html").exists());
}

#[test]
fn detect_web_signin_excludes_native_parts_from_missing() {
    let t = tmp();
    let dir = t.path();
    let s = yaml("parts:\n  landing:\n    url: https://web.example\n");
    let http = Mock(lookup_or_404(
        vec![(
            "https://web.example",
            r#"<a href="https://app.web.example/signin">Sign in</a><button>Start free</button>"#,
        )],
        None,
    ));
    prime_detection(&s, dir, &http, &mut |_| {});
    let d = detect(&s, dir);
    assert_eq!(d.kind, DetectionKind::Web);
    assert_eq!(d.parts, vec!["web", "landing", "reference"]);
    let m = missing(&s, Some(&d.parts));
    assert!(!m.contains(&"parts.mobile".to_string()));
    assert!(!m.contains(&"parts.desktop".to_string()));
    assert!(!m.contains(&"parts.store".to_string()));
    assert!(m.contains(&"parts.reference".to_string()));
}

#[test]
fn detect_no_store_id_no_landing_is_idea_with_only_reference() {
    let bare: Spec = Value::Mapping(Default::default());
    let d = detect(&bare, tmp().path());
    assert_eq!(d.kind, DetectionKind::Idea);
    assert_eq!(d.parts, vec!["reference"]);
    let m = missing(&bare, Some(&d.parts));
    for part in ["landing", "mobile", "web", "desktop", "store"] {
        assert!(!m.contains(&format!("parts.{part}")));
    }
    assert!(!m.contains(&"screens".to_string()));
}

#[test]
fn detect_cached_ios_lookup_wins_and_mobile_false_keeps_mobile_off() {
    let t = tmp();
    let dir = t.path();
    let s = yaml("app:\n  name: Demo\n  app_store_id: '123456789'\nparts:\n  mobile: false\n");
    let http = Mock(lookup_or_404(vec![], Some("software")));
    prime_detection(&s, dir, &http, &mut |_| {});
    let d = detect(&s, dir);
    assert_eq!(d.kind, DetectionKind::Ios);
    assert_eq!(d.signals[0], "App Store lookup kind \"software\"");
    assert!(!d.parts.contains(&"mobile".to_string()));
    assert!(!design_book(&s, dir).contains("value=\"mobile\""));
}

#[test]
fn detect_empty_detected_part_is_one_note_not_missing_board_pane() {
    let t = tmp();
    let dir = t.path();
    let s = yaml("app:\n  name: Demo\n  app_store_id: '123456789'\n");
    let http = Mock(lookup_or_404(vec![], Some("software")));
    prime_detection(&s, dir, &http, &mut |_| {});
    let html = design_book(&s, dir);
    assert!(html.contains("Detected as ios"));
    assert!(html.contains("<code>parts.mobile</code>"));
    assert!(!html.contains("No boards yet"));
}

#[test]
fn detect_mac_lookup_includes_store_and_explicit_object_overrides_detected_parts() {
    let t = tmp();
    let dir = t.path();
    let s = yaml("app:\n  name: MacDemo\n  app_store_id: '123456789'\n");
    let http = Mock(lookup_or_404(vec![], Some("mac-software")));
    prime_detection(&s, dir, &http, &mut |_| {});
    assert_eq!(detect(&s, dir).parts, vec!["desktop", "store", "reference"]);

    let odd = tmp();
    let oddir = odd.path();
    let override_spec = yaml(
        "parts:\n  landing:\n    url: https://web.example\n  mobile:\n    sections:\n      - section: Overlay\n        boards: boards/*.html\n",
    );
    let http2 = Mock(lookup_or_404(
        vec![(
            "https://web.example",
            r#"<a href="https://app.web.example">Sign in</a>"#,
        )],
        None,
    ));
    prime_detection(&override_spec, oddir, &http2, &mut |_| {});
    let overridden = detect(&override_spec, oddir);
    assert_eq!(overridden.kind, DetectionKind::Web);
    assert!(overridden.parts.contains(&"mobile".to_string()));
}

#[test]
fn detect_mac_app_store_mt12_link_is_mac_not_ios() {
    let t = tmp();
    let dir = t.path();
    let s = yaml("parts:\n  landing:\n    url: https://bear.example\n");
    let http = Mock(lookup_or_404(
        vec![(
            "https://bear.example",
            r#"<a href="https://apps.apple.com/app/bear/id1091189122?uo=4&amp;mt=12">Download</a>"#,
        )],
        None,
    ));
    prime_detection(&s, dir, &http, &mut |_| {});
    let d = detect(&s, dir);
    assert_eq!(d.kind, DetectionKind::Mac);
    assert!(d.signals.iter().any(|x| x.contains("Mac App Store")));
    assert!(d.parts.contains(&"desktop".to_string()));
    assert!(!d.parts.contains(&"mobile".to_string()));
}

#[test]
fn detect_ios_app_store_link_stays_mobile_only() {
    let t = tmp();
    let dir = t.path();
    let s = yaml("parts:\n  landing:\n    url: https://bear.example\n");
    let http = Mock(lookup_or_404(
        vec![(
            "https://bear.example",
            r#"<a href="https://apps.apple.com/us/app/bear/id1016366447">Download on the App Store</a>"#,
        )],
        None,
    ));
    prime_detection(&s, dir, &http, &mut |_| {});
    let d = detect(&s, dir);
    assert_eq!(d.kind, DetectionKind::Ios);
    assert!(d.parts.contains(&"mobile".to_string()));
    assert!(!d.parts.contains(&"desktop".to_string()));
}

#[test]
fn detect_ios_and_mac_app_store_links_select_mobile_and_desktop() {
    let t = tmp();
    let dir = t.path();
    let s = yaml("parts:\n  landing:\n    url: https://bear.example\n");
    let http = Mock(lookup_or_404(
        vec![(
            "https://bear.example",
            r#"<a href="https://apps.apple.com/app/bear/id1091189122?mt=12">Mac</a><a href="https://apps.apple.com/app/bear/id1016366447">iOS</a>"#,
        )],
        None,
    ));
    prime_detection(&s, dir, &http, &mut |_| {});
    let d = detect(&s, dir);
    assert_eq!(d.kind, DetectionKind::Ios);
    assert!(d.signals.iter().any(|x| x.contains("Mac App Store")));
    assert_eq!(
        d.parts,
        vec!["mobile", "desktop", "store", "landing", "reference"]
    );
}

#[test]
fn detect_jsonld_app_store_urls_select_mobile_and_desktop() {
    let t = tmp();
    let dir = t.path();
    let s = yaml("parts:\n  landing:\n    url: https://bear.example\n");
    let http = Mock(lookup_or_404(
        vec![(
            "https://bear.example",
            r#"<script type="application/ld+json">{"downloadUrl":["https://apps.apple.com/app/bear/id1091189122?mt=12","https://apps.apple.com/app/bear/id1016366447"]}</script>"#,
        )],
        None,
    ));
    prime_detection(&s, dir, &http, &mut |_| {});
    let d = detect(&s, dir);
    assert_eq!(d.kind, DetectionKind::Ios);
    assert_eq!(
        d.parts,
        vec!["mobile", "desktop", "store", "landing", "reference"]
    );
}

#[test]
fn detect_macappstore_url_and_button_text_are_mac_signals() {
    let t = tmp();
    let dir = t.path();
    let s = yaml("parts:\n  landing:\n    url: https://bear.example\n");
    let http = Mock(lookup_or_404(
        vec![(
            "https://bear.example",
            r#"<a href="macappstore://apps.apple.com/app/id1091189122">Open</a>"#,
        )],
        None,
    ));
    prime_detection(&s, dir, &http, &mut |_| {});
    let d = detect(&s, dir);
    assert_eq!(d.kind, DetectionKind::Mac);

    let text_only = tmp();
    let text_dir = text_only.path();
    let http = Mock(lookup_or_404(
        vec![(
            "https://bear.example",
            r#"<button>Download on the Mac App Store</button>"#,
        )],
        None,
    ));
    prime_detection(&s, text_dir, &http, &mut |_| {});
    let d = detect(&s, text_dir);
    assert_eq!(d.kind, DetectionKind::Mac);

    let image_alt = tmp();
    let image_dir = image_alt.path();
    let http = Mock(lookup_or_404(
        vec![(
            "https://bear.example",
            r#"<a href="https://apps.apple.com/app/bear/id1091189122"><img alt="Download on the Mac App Store"></a>"#,
        )],
        None,
    ));
    prime_detection(&s, image_dir, &http, &mut |_| {});
    let d = detect(&s, image_dir);
    assert_eq!(d.kind, DetectionKind::Mac);
    assert!(!d.parts.contains(&"mobile".to_string()));
}

#[test]
fn interview_detected_exclusions_are_not_asked() {
    let asked = RefCell::new(Vec::<String>::new());
    let mut s: Spec = Value::Mapping(Default::default());
    {
        let mut ask = |q: &str| {
            asked.borrow_mut().push(q.to_string());
            Some("".to_string())
        };
        let parts = vec!["reference".to_string()];
        interview(&mut s, &mut ask, |_| {}, Some(&parts));
    }
    let asked = asked.borrow();
    for part in [
        "Landing part",
        "Mobile app part",
        "Web application part",
        "Desktop app part",
        "Store part",
    ] {
        assert!(
            !asked.iter().any(|q| q.contains(part)),
            "asked about {part}"
        );
    }
    assert!(!asked.iter().any(|q| q.contains("App section")));
}
