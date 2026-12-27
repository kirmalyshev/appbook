//! Port of the thumbs-specific tests from the old Bun suite.
//! These launch real Chromium through appbook::thumbs::thumbs; a mutex serializes the browser/env cases.

use appbook::books::{boards, capture_error_path, design_book, desktop_images};
use appbook::detect::{HttpGet, HttpResponse, ReqwestGet};
use appbook::spec::Spec;
use appbook::thumbs::{ensure_chromium, pinned_chrome_path, reference_captures, stale, thumbs};
use std::cell::RefCell;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(unix)]
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
#[cfg(unix)]
use std::time::Instant;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

fn yaml(x: &str) -> Spec {
    serde_norway::from_str(x).unwrap()
}
fn tmp() -> TempDir {
    tempfile::tempdir().unwrap()
}

static TEST_LOCK: Mutex<()> = Mutex::new(());
fn test_lock() -> MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

struct EnvVarReset(&'static str, Option<std::ffi::OsString>);
impl EnvVarReset {
    fn set(key: &'static str, value: &str) -> Self {
        let old = std::env::var_os(key);
        std::env::set_var(key, value);
        Self(key, old)
    }
}

#[cfg(unix)]
fn own_browser_temp_entries(root: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(root)
        .unwrap()
        .filter_map(|x| x.ok())
        .filter_map(|x| x.file_name().into_string().ok())
        .filter(|x| {
            x.strip_prefix("appbook-chrome-")
                .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
                || x.starts_with("org.chromium.")
                || x.starts_with(".org.chromium.")
                || x.starts_with("com.google.chrome.for.testing.")
                || x.starts_with(".com.google.chrome.for.testing.")
        })
        .collect();
    out.sort();
    out
}

#[cfg(unix)]
fn browser_processes_using(root: &Path) -> Vec<String> {
    let out = Command::new("ps")
        .args(["-A", "-ww", "-o", "pid=,args="])
        .output()
        .expect("ps is needed to count browser processes");
    let needle = format!("{}/appbook-chrome-", root.display());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.contains(&needle))
        .map(str::to_string)
        .collect()
}

#[cfg(unix)]
fn wait_for_condition(deadline: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + deadline;
    loop {
        if condition() {
            return true;
        }
        let now = Instant::now();
        if now >= end {
            return false;
        }
        std::thread::sleep((end - now).min(Duration::from_millis(25)));
    }
}

#[cfg(unix)]
fn assert_no_browser_processes_using(root: &Path) {
    if wait_for_condition(Duration::from_secs(10), || {
        browser_processes_using(root).is_empty()
    }) {
        return;
    }
    panic!(
        "browser processes still use {}: {:?}",
        root.display(),
        browser_processes_using(root)
    );
}

impl Drop for EnvVarReset {
    fn drop(&mut self) {
        if let Some(value) = &self.1 {
            std::env::set_var(self.0, value);
        } else {
            std::env::remove_var(self.0);
        }
    }
}

// A tiny local HTTP server: one thread per connection, one response per connection.
// The handler receives the request path and returns (status, content-type, body).
fn serve<F>(handler: F) -> (u16, Arc<AtomicUsize>)
where
    F: Fn(&str) -> (u16, &'static str, Vec<u8>) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits2 = hits.clone();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut stream) = conn else { continue };
            let handler = handler.clone();
            let hits = hits2.clone();
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => return,
                    }
                    if buf.len() > 65536 {
                        return;
                    }
                }
                hits.fetch_add(1, Ordering::SeqCst);
                let req = String::from_utf8_lossy(&buf);
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (status, ct, body) = handler(&path);
                let reason = if (200..300).contains(&status) {
                    "OK"
                } else {
                    "Error"
                };
                let head = format!(
                    "HTTP/1.1 {status} {reason}\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            });
        }
    });
    (port, hits)
}

fn jpeg_size(bytes: &[u8]) -> (u32, u32) {
    let mut at = 2usize;
    while at + 9 < bytes.len() {
        if bytes[at] != 0xff {
            at += 1;
            continue;
        }
        let marker = bytes[at + 1];
        if marker == 0xc0 || marker == 0xc2 {
            let height = ((bytes[at + 5] as u32) << 8) | bytes[at + 6] as u32;
            let width = ((bytes[at + 7] as u32) << 8) | bytes[at + 8] as u32;
            return (width, height);
        }
        if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            at += 2;
        } else {
            at += 2 + (((bytes[at + 2] as usize) << 8) | bytes[at + 3] as usize);
        }
    }
    panic!("no JPEG size marker");
}

struct Mock<F: Fn(&str) -> HttpResponse>(F);
impl<F: Fn(&str) -> HttpResponse> HttpGet for Mock<F> {
    fn get(&self, url: &str) -> Result<HttpResponse, String> {
        Ok((self.0)(url))
    }
}

fn collect(lines: &RefCell<Vec<String>>, s: &Spec, dir: &Path, http: &dyn HttpGet) -> Vec<String> {
    thumbs(
        s,
        dir,
        &mut |l| lines.borrow_mut().push(l.to_string()),
        http,
    )
}

#[test]
fn desktop_local_and_url_images_and_caching() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("images")).unwrap();
    fs::write(dir.join("images/local.jpg"), "local image").unwrap();
    let (port, hits) = serve(|_| (200, "image/jpeg", b"downloaded image".to_vec()));
    let remote = format!("http://127.0.0.1:{port}/active.jpg");
    let s = yaml(&format!(
        "parts:\n  desktop:\n    sections:\n      - section: In Lightroom Classic\n        boards:\n          - images/*.jpg\n          - {remote}\n"
    ));
    let http = ReqwestGet::default();
    let lines = RefCell::new(vec![]);
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    let downloaded = dir.join("book/shots/desktop/in-lightroom-classic/active.jpg");
    assert!(downloaded.exists());
    assert_eq!(fs::read_to_string(&downloaded).unwrap(), "downloaded image");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // second run: the cached download is not fetched again
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let d = design_book(&s, dir);
    assert_eq!(d.matches("<figure class=\"s w\"").count(), 2);
    assert!(d.contains("src=\"../images/local.jpg\""));
    assert!(d.contains("src=\"./shots/desktop/in-lightroom-classic/active.jpg\""));
    assert!(d.contains("<figcaption>local.jpg</figcaption>"));
    assert!(d.contains("<figcaption>active.jpg</figcaption>"));
}

#[test]
fn duplicate_remote_image_names_are_stable_and_distinct() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    let s = yaml(
        "parts:\n  desktop:\n    sections:\n      - section: Editor\n        boards:\n          - https://a.example/x/active.jpg\n          - https://b.example/y/active.jpg\n          - https://a.example/x/active.jpg\n",
    );
    let names: Vec<String> = desktop_images(&s, dir, None)
        .into_iter()
        .map(|x| x.name)
        .collect();
    assert_eq!(names[0], "active.jpg");
    assert_eq!(names.len(), 2);
    let n = &names[1];
    assert!(n.starts_with("active-") && n.ends_with(".jpg"));
    let middle = &n["active-".len()..n.len() - ".jpg".len()];
    assert_eq!(middle.len(), 8);
    assert!(middle.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn failed_desktop_image_logs_once_and_is_not_fatal() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    let (port, _) = serve(|_| (500, "text/plain", b"no".to_vec()));
    let remote = format!("http://127.0.0.1:{port}/missing.jpg");
    let s = yaml(&format!(
        "parts:\n  desktop:\n    sections:\n      - section: Editor\n        boards:\n          - {remote}\n"
    ));
    let http = ReqwestGet::default();
    let lines = RefCell::new(vec![]);
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    let lines = lines.borrow();
    let matching: Vec<_> = lines
        .iter()
        .filter(|l| l.starts_with(&format!("desktop image {remote}")))
        .collect();
    assert_eq!(matching.len(), 1);
    assert!(matching[0].contains("HTTP 500"));
    assert!(!dir.join("book/shots/desktop/editor/missing.jpg").exists());
}

#[test]
fn reference_capture_inventory_and_skipped_reference() {
    let _guard = test_lock();
    let t = tmp();
    let out = t.path().join("book");
    let s = yaml(
        "parts:\n  reference: {}\ncompetitors:\n  - name: Aftershoot\n    url:\n      - https://aftershoot.com\n      - https://aftershoot.com/pricing\n",
    );
    let caps = reference_captures(&s, &out);
    let got: Vec<_> = caps
        .iter()
        .map(|x| {
            (
                x.competitor.clone().unwrap(),
                x.page.clone(),
                x.w,
                x.shot.clone(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "Aftershoot".to_string(),
                "home".to_string(),
                390,
                out.join("shots/reference/aftershoot/home-390.jpg")
            ),
            (
                "Aftershoot".to_string(),
                "home".to_string(),
                1280,
                out.join("shots/reference/aftershoot/home-1280.jpg")
            ),
            (
                "Aftershoot".to_string(),
                "pricing".to_string(),
                390,
                out.join("shots/reference/aftershoot/pricing-390.jpg")
            ),
            (
                "Aftershoot".to_string(),
                "pricing".to_string(),
                1280,
                out.join("shots/reference/aftershoot/pricing-1280.jpg")
            ),
        ]
    );
    let skipped = yaml(
        "parts:\n  reference: false\ncompetitors:\n  - name: Aftershoot\n    url:\n      - https://aftershoot.com\n",
    );
    assert!(reference_captures(&skipped, &out).is_empty());
}

#[test]
fn board_capture_fresh_css_redo_and_jpeg_dimensions() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("b")).unwrap();
    fs::write(dir.join("b/s.css"), "body{margin:0;background:#1E6B3C}").unwrap();
    fs::write(
        dir.join("b/one.html"),
        "<link rel=stylesheet href='s.css?v=2'><p>one</p>",
    )
    .unwrap();
    let s = yaml("screens:\n  - section: S\n    boards: b/*.html\n");
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    let b = boards(&s, dir).into_iter().next().unwrap();
    let jpg = fs::read(dir.join("book").join(&b.shot)).unwrap();
    assert_eq!([jpg[0], jpg[1]], [0xff, 0xd8]);
    // 390x844 at 2x: width 780, height 1688
    assert_eq!(jpeg_size(&jpg), (780, 1688));
    let out = dir.join("book");
    assert!(!stale(&b, &out));
    let before = lines.borrow().len();
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    assert_eq!(lines.borrow()[before], "0 of 1 captures to render");
    // date the css in the future: the capture is redone
    let later = SystemTime::now() + Duration::from_secs(3600);
    let css = fs::OpenOptions::new()
        .write(true)
        .open(dir.join("b/s.css"))
        .unwrap();
    css.set_modified(later).unwrap();
    drop(css);
    assert!(stale(&b, &out));
    let before = lines.borrow().len();
    collect(&lines, &s, dir, &http);
    assert_eq!(lines.borrow()[before], "1 of 1 captures to render");
    assert!(stale(&b, &out)); // the css is still dated in the future
}

#[test]
fn landing_urls_capture_full_pages_one_set_per_path() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    let (port, _) = serve(|_| {
        (
            200,
            "text/html",
            b"<!doctype html><style>body{margin:0}main{height:2000px}</style><main>landing</main>"
                .to_vec(),
        )
    });
    let base = format!("http://127.0.0.1:{port}");
    fs::create_dir_all(dir.join("book/shots/landing")).unwrap();
    for name in ["home", "help.html"] {
        for w in [390, 1280] {
            fs::write(dir.join(format!("book/shots/landing/{name}-{w}.jpg")), "").unwrap();
        }
    }
    let s = yaml(&format!(
        "parts:\n  landing:\n    url:\n      - {base}/\n      - {base}/help.html\n"
    ));
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    assert_eq!(lines.borrow()[0], "4 of 4 captures to render");
    for name in ["home", "help.html"] {
        for w in [390, 1280] {
            assert!(dir
                .join(format!("book/shots/landing/{name}-{w}.jpg"))
                .exists());
        }
    }
    let bytes = fs::read(dir.join("book/shots/landing/home-1280.jpg")).unwrap();
    let (_, height) = jpeg_size(&bytes);
    assert!(
        height > 800,
        "full page height {height} should exceed the 800 viewport"
    );
    let d = design_book(&s, dir);
    assert!(d.contains("src=\"./shots/landing/home-390.jpg\""));
    assert!(d.contains("src=\"./shots/landing/help.html-390.jpg\""));
    assert!(d.contains("<h3>help.html</h3>"));
    let before = lines.borrow().len();
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    assert_eq!(lines.borrow()[before], "0 of 4 captures to render");
    let empty = dir.join("book/shots/landing/home-390.jpg");
    fs::write(&empty, "").unwrap();
    let before = lines.borrow().len();
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    assert_eq!(lines.borrow()[before], "1 of 4 captures to render");
    assert!(fs::metadata(&empty).map(|x| x.len() > 0).unwrap_or(false));
}

#[test]
fn built_site_pages_capture_through_loopback_and_strict_inputs() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("site/assets")).unwrap();
    fs::write(
        dir.join("site/assets/site.css"),
        "body{margin:0}main{height:1200px}",
    )
    .unwrap();
    fs::write(
        dir.join("site/index.html"),
        "<!doctype html><title>Home</title><link rel=stylesheet href=\"/assets/site.css\"><main>home</main>",
    )
    .unwrap();
    let s = yaml("parts:\n  landing:\n    site: site\n    pages: [index.html]\n");
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    assert_eq!(lines.borrow()[0], "2 of 2 captures to render");
    for w in [390, 1280] {
        assert!(dir
            .join(format!("book/shots/site/index.html-{w}.jpg"))
            .exists());
    }
    let bytes = fs::read(dir.join("book/shots/site/index.html-1280.jpg")).unwrap();
    let (_, height) = jpeg_size(&bytes);
    assert!(
        height > 800,
        "root-linked css did not reach the loopback capture: height {height}"
    );
    let before = lines.borrow().len();
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    assert_eq!(lines.borrow()[before], "0 of 2 captures to render");
    let later = SystemTime::now() + Duration::from_secs(3600);
    let css = fs::OpenOptions::new()
        .write(true)
        .open(dir.join("site/assets/site.css"))
        .unwrap();
    css.set_modified(later).unwrap();
    drop(css);
    let before = lines.borrow().len();
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    assert_eq!(lines.borrow()[before], "2 of 2 captures to render");

    let older = SystemTime::now() - Duration::from_secs(3600);
    fs::OpenOptions::new()
        .write(true)
        .open(dir.join("site/assets/site.css"))
        .unwrap()
        .set_modified(older)
        .unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(dir.join("site/index.html"))
        .unwrap()
        .set_modified(later)
        .unwrap();
    let before = lines.borrow().len();
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    assert_eq!(lines.borrow()[before], "2 of 2 captures to render");
}

#[test]
fn a_failed_site_page_does_not_hold_the_fullpage_stamp() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("site")).unwrap();
    fs::write(
        dir.join("site/index.html"),
        "<script>document.documentElement.remove()</script>",
    )
    .unwrap();
    let (port, hits) = serve(|_| {
        (
            200,
            "text/html",
            b"<!doctype html><title>Live</title><main>live</main>".to_vec(),
        )
    });
    let live = format!("http://127.0.0.1:{port}/live");
    let s = yaml(&format!(
        "parts:\n  landing:\n    url: {live}\n    site: site\n"
    ));
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    let failed = collect(&lines, &s, dir, &http);
    assert_eq!(failed.len(), 2, "{failed:?}");
    assert!(
        dir.join("book/shots/landing/.fullpage-v2").exists(),
        "the site failure held the public-capture stamp"
    );
    let first_hits = hits.load(Ordering::SeqCst);
    assert!(first_hits > 0, "the public page was never captured");

    fs::write(dir.join("site/index.html"), "<p>fixed</p>").unwrap();
    let later = SystemTime::now() + Duration::from_secs(3600);
    fs::OpenOptions::new()
        .write(true)
        .open(dir.join("site/index.html"))
        .unwrap()
        .set_modified(later)
        .unwrap();
    let before = lines.borrow().len();
    let failed = collect(&lines, &s, dir, &http);
    assert_eq!(failed, Vec::<String>::new());
    assert_eq!(lines.borrow()[before], "2 of 4 captures to render");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        first_hits,
        "public pages were rendered over the network again"
    );
}

#[test]
fn a_failed_site_page_is_named_by_its_yaml_field_and_path_not_the_loopback_address() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("site")).unwrap();
    fs::write(
        dir.join("site/pricing.html"),
        "<script>document.documentElement.remove()</script>",
    )
    .unwrap();
    let s = yaml(
        "parts:
  landing:
    site: site
",
    );
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    let failed = collect(&lines, &s, dir, &http);
    assert!(!failed.is_empty(), "no failure reported");
    for line in &failed {
        assert!(
            line.starts_with("parts.landing.site/pricing.html (390px):")
                || line.starts_with("parts.landing.site/pricing.html (1280px):"),
            "failure does not name the yaml field and page path: {line}"
        );
        assert!(
            !line.contains("127.0.0.1"),
            "loopback address leaked: {line}"
        );
    }
}

#[test]
fn built_site_default_pages_have_distinct_capture_names_and_stay_fresh() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("site/pricing")).unwrap();
    for file in [
        "index.html",
        "pricing.html",
        "pricing/index.html",
        "pricing/table.html",
    ] {
        fs::write(dir.join("site").join(file), "<p>page</p>").unwrap();
    }
    for stem in [
        "index.html",
        "pricing.html",
        "pricing",
        "pricing/table.html",
    ] {
        for w in [390, 1280] {
            let shot = dir.join(format!("book/shots/site/{stem}-{w}.jpg"));
            fs::create_dir_all(shot.parent().unwrap()).unwrap();
            fs::write(shot, "jpg").unwrap();
        }
    }
    let s = yaml("parts:\n  landing:\n    site: site\n");
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    assert_eq!(lines.borrow().as_slice(), ["0 of 8 captures to render"]);
}

#[test]
fn site_errors_name_yaml_fields_and_other_captures_continue() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    fs::create_dir_all(dir.join("b")).unwrap();
    fs::write(dir.join("b/one.html"), "<p>one</p>").unwrap();
    let missing = yaml(
        "parts:\n  landing:\n    site: missing-dist\nscreens:\n  - section: S\n    boards: b/*.html\n",
    );
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    let failed = collect(&lines, &missing, dir, &http);
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(
        failed
            .iter()
            .any(|x| x.contains("parts.landing.site: folder not found")),
        "missing folder failure absent: {failed:?}"
    );
    assert!(
        lines
            .borrow()
            .iter()
            .any(|x| x == "1 of 1 captures to render"),
        "the board capture did not continue: {:?}",
        lines.borrow()
    );
    assert!(dir.join("book/shots/b/one-390.jpg").exists());

    fs::create_dir_all(dir.join("dist")).unwrap();
    let empty = yaml("parts:\n  landing:\n    site: dist\n");
    let failed = collect(&lines, &empty, dir, &http);
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(
        failed
            .iter()
            .any(|x| x.contains("parts.landing.pages: no matching page")),
        "no-page failure absent: {failed:?}"
    );
}

#[test]
fn url_capture_waits_for_content_injected_after_load() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    let (port, _) = serve(|_| {
        (
            200,
            "text/html",
            br#"<!doctype html><style>body{margin:0}main{height:100px}#late{height:1800px}</style><main>landing</main><script>setTimeout(() => document.body.appendChild(Object.assign(document.createElement("div"), { id: "late" })), 100)</script>"#.to_vec(),
        )
    });
    let s = yaml(&format!(
        "parts:\n  landing:\n    url: http://127.0.0.1:{port}/late\n"
    ));
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    let bytes = fs::read(dir.join("book/shots/landing/late-1280.jpg")).unwrap();
    let (_, height) = jpeg_size(&bytes);
    assert!(
        height > 1500,
        "height {height} should include the late-injected content"
    );
}

#[test]
fn competitor_subframe_http_error_does_not_fail_main_capture() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    let (port, _) = serve(|path| {
        if path == "/" {
            (
                200,
                "text/html",
                br#"<!doctype html><main>competitor</main><iframe src="/frame"></iframe>"#.to_vec(),
            )
        } else {
            (404, "text/plain", b"missing".to_vec())
        }
    });
    let url = format!("http://127.0.0.1:{port}/");
    let s = yaml(&format!(
        "parts:\n  reference: {{}}\ncompetitors:\n  - name: Rival\n    url: {url}\n"
    ));
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    assert!(dir.join("book/shots/reference/rival/home-390.jpg").exists());
    assert!(!lines
        .borrow()
        .iter()
        .any(|l| l.starts_with(&format!("Rival: {url}"))));
}

#[test]
fn failed_competitor_url_logs_http_once_and_is_not_fatal() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    let (port, _) = serve(|_| (403, "text/plain", b"cloudflare".to_vec()));
    let url = format!("http://127.0.0.1:{port}/");
    let s = yaml(&format!(
        "parts:\n  reference: {{}}\ncompetitors:\n  - name: Imagen\n    url: {url}\n"
    ));
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    let lines = lines.borrow();
    let failures: Vec<_> = lines
        .iter()
        .filter(|l| l.starts_with(&format!("Imagen: {url}")))
        .collect();
    assert_eq!(failures.len(), 1);
    assert!(failures[0].contains("HTTP 403"));
    assert!(!dir
        .join("book/shots/reference/imagen/home-390.jpg")
        .exists());
    let c = design_book(&s, dir);
    assert!(c.contains("no landing captured: 403"));
}

#[test]
fn failed_landing_url_is_one_line_and_not_repeated() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    let (port, _) = serve(|_| (500, "text/plain", b"no".to_vec()));
    let url = format!("http://127.0.0.1:{port}/");
    let s = yaml(&format!("parts:\n  landing:\n    url: {url}\n"));
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    let failed = collect(&lines, &s, dir, &http);
    assert_eq!(failed.len(), 2, "{failed:?}");
    for width in [390, 1280] {
        let matching: Vec<_> = failed
            .iter()
            .filter(|line| line.contains(&format!("({width}px)")))
            .collect();
        assert_eq!(matching.len(), 1, "{failed:?}");
        assert_eq!(matching[0].matches("HTTP 500").count(), 1);
    }
}

#[test]
fn never_finishing_landing_logs_timeout_with_url_and_width() {
    let _guard = test_lock();
    let _cdp_timeout = EnvVarReset::set("APPBOOK_CDP_TIMEOUT_MS", "1000");
    let t = tmp();
    let dir = t.path();
    let (port, _) = serve(|_| -> (u16, &'static str, Vec<u8>) {
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    });
    let url = format!("http://127.0.0.1:{port}/never");
    let s = yaml(&format!(
        "parts:
  landing:
    url: {url}
"
    ));
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    let failed = collect(&lines, &s, dir, &http);
    assert_eq!(failed.len(), 2, "{failed:?}");
    for width in [390, 1280] {
        let line = failed
            .iter()
            .find(|line| line.contains(&format!("({width}px)")))
            .unwrap_or_else(|| panic!("no failure line for {width}: {failed:?}"));
        assert!(line.contains(&url), "{line}");
        assert!(line.contains("timed out"), "{line}");
        assert!(!dir
            .join(format!("book/shots/landing/never-{width}.jpg"))
            .exists());
    }
}

#[test]
fn never_finishing_subresource_is_stopped_and_captured() {
    let _guard = test_lock();
    let _network_idle = EnvVarReset::set("APPBOOK_NETWORK_IDLE_TIMEOUT_MS", "250");
    let t = tmp();
    let dir = t.path();
    let (port, _) = serve(|path| {
        if path.starts_with("/asset.css") {
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
        (
            200,
            "text/html",
            br#"<!doctype html><html><head><link rel="stylesheet" href="/asset.css"></head><body><main style="height:1200px">partial</main></body></html>"#.to_vec(),
        )
    });
    let s = yaml(&format!(
        "parts:
  landing:
    url: http://127.0.0.1:{port}/page
"
    ));
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    for width in [390, 1280] {
        let shot = dir.join(format!("book/shots/landing/page-{width}.jpg"));
        assert!(fs::metadata(&shot).map(|x| x.len() > 0).unwrap_or(false));
    }
}

#[test]
fn tall_mobile_landing_drops_to_1x_before_texture_cap() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    let (port, _) = serve(|_| {
        (
            200,
            "text/html",
            b"<!doctype html><style>body{margin:0}main{height:8900px}footer{height:100px;background:#f00}</style><main>landing</main><footer></footer>".to_vec(),
        )
    });
    let s = yaml(&format!(
        "parts:\n  landing:\n    url: http://127.0.0.1:{port}/tall\n"
    ));
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    assert_eq!(lines.borrow()[0], "2 of 2 captures to render");
    let bytes = fs::read(dir.join("book/shots/landing/tall-390.jpg")).unwrap();
    // 1x scale: exactly 390 wide, and the full 9000 css px tall, under the 16384 cap
    assert_eq!(jpeg_size(&bytes), (390, 9000));
    let lines = lines.borrow();
    assert!(!lines.iter().any(|l| l.contains("cut at")));
}

#[test]
fn landing_past_device_texture_cap_is_clipped_and_logged() {
    let _guard = test_lock();
    let t = tmp();
    let dir = t.path();
    let (port, _) = serve(|_| {
        (
            200,
            "text/html",
            b"<!doctype html><style>body{margin:0}main{height:17000px}@media (min-width:500px){main{height:100px}}</style><main>landing</main>".to_vec(),
        )
    });
    let s = yaml(&format!(
        "parts:\n  landing:\n    url: http://127.0.0.1:{port}/huge\n"
    ));
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    assert_eq!(collect(&lines, &s, dir, &http), Vec::<String>::new());
    let bytes = fs::read(dir.join("book/shots/landing/huge-390.jpg")).unwrap();
    assert_eq!(jpeg_size(&bytes), (390, 16384));
    let lines = lines.borrow();
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.contains("capture cut at 16384 px"))
            .count(),
        1
    );
}

#[test]
fn chromium_resolution_prefers_appbook_chrome_then_pinned_cache() {
    let _guard = test_lock();
    struct EnvReset;
    impl Drop for EnvReset {
        fn drop(&mut self) {
            std::env::remove_var("APPBOOK_CHROME");
        }
    }
    let _env_reset = EnvReset;
    let t = tmp();
    let fake = t.path().join("fake-chrome");
    fs::write(&fake, "x").unwrap();
    std::env::set_var("APPBOOK_CHROME", &fake);
    let mut lines = vec![];
    let p = ensure_chromium(&mut |l| lines.push(l.to_string())).unwrap();
    assert_eq!(p, fake);
    // a nonexistent APPBOOK_CHROME is ignored in favour of the pinned cache
    std::env::set_var("APPBOOK_CHROME", t.path().join("missing-chrome"));
    if pinned_chrome_path().exists() {
        let p = ensure_chromium(&mut |l| lines.push(l.to_string())).unwrap();
        assert_eq!(p, pinned_chrome_path());
        // nothing was downloaded: no install log line
        assert!(!lines.iter().any(|l| l.contains("downloading")));
    }
    std::env::remove_var("APPBOOK_CHROME");
    if pinned_chrome_path().exists() {
        let p = ensure_chromium(&mut |_| {}).unwrap();
        assert_eq!(p, pinned_chrome_path());
    }
}

#[cfg(unix)]
fn profile_test_project(root: &Path) -> Spec {
    fs::create_dir_all(root.join("b")).unwrap();
    fs::write(root.join("b/one.html"), "<p>one</p>").unwrap();
    yaml("screens:\n  - section: S\n    boards: b/*.html\n")
}

#[cfg(unix)]
fn own_tmpdir() -> (TempDir, EnvVarReset) {
    let tmpdir = tempfile::Builder::new()
        .prefix("appbook-test-")
        .tempdir_in("/tmp")
        .unwrap();
    let reset = EnvVarReset::set("TMPDIR", tmpdir.path().to_str().unwrap());
    (tmpdir, reset)
}

#[cfg(unix)]
fn write_fake_browser(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
fn collect_bounded(s: &Spec, dir: &Path) -> Vec<String> {
    use std::sync::mpsc::channel;

    let s = s.clone();
    let dir = dir.to_path_buf();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let http = Mock(|_| HttpResponse {
            status: 404,
            body: vec![],
        });
        let lines = RefCell::new(vec![]);
        let failed = collect(&lines, &s, &dir, &http);
        let _ = tx.send(failed);
    });
    rx.recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("browser run did not finish in bounded time"))
}

#[cfg(unix)]
fn fake_cdp_result(method: &str, params: &serde_json::Value) -> serde_json::Value {
    match method {
        "Target.createBrowserContext" => serde_json::json!({"browserContextId":"context"}),
        "Target.createTarget" => serde_json::json!({"targetId":"target"}),
        "Target.attachToTarget" => serde_json::json!({"sessionId":"session"}),
        "Page.navigate" => serde_json::json!({"frameId":"frame","loaderId":"load"}),
        "Runtime.evaluate" => {
            let expression = params
                .get("expression")
                .and_then(|x| x.as_str())
                .unwrap_or_default();
            let value = if expression.contains("document.readyState") {
                serde_json::json!("complete\nhttp://fake.test/")
            } else if expression.contains("scrollHeight") {
                serde_json::json!(100)
            } else {
                serde_json::json!(true)
            };
            serde_json::json!({"result":{"value":value}})
        }
        "Page.captureScreenshot" => serde_json::json!({"data":"ZmFrZS1qcGVn"}),
        _ => serde_json::json!({}),
    }
}

#[cfg(unix)]
type CaptureGate = (Sender<()>, Receiver<()>);

fn fake_cdp_server_with_capture_gate(capture_gate: Option<CaptureGate>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let Ok(mut ws) = tungstenite::accept(stream) else {
            return;
        };
        loop {
            let Ok(message) = ws.read() else {
                break;
            };
            let payload = match message {
                tungstenite::Message::Text(text) => text.as_bytes().to_vec(),
                tungstenite::Message::Binary(bytes) => bytes.to_vec(),
                tungstenite::Message::Ping(bytes) => {
                    if ws.send(tungstenite::Message::Pong(bytes)).is_err() {
                        break;
                    }
                    continue;
                }
                tungstenite::Message::Close(_) => break,
                _ => continue,
            };
            let Ok(request) = serde_json::from_slice::<serde_json::Value>(&payload) else {
                continue;
            };
            let method = request
                .get("method")
                .and_then(|x| x.as_str())
                .unwrap_or_default();
            if method == "Page.navigate" {
                if let Some(session) = request.get("sessionId").cloned() {
                    for mut event in [
                        serde_json::json!({"method":"Network.requestWillBeSent","params":{"requestId":"fake-document"}}),
                        serde_json::json!({"method":"Network.responseReceived","params":{"requestId":"fake-document","frameId":"frame","type":"Document","response":{"status":200}}}),
                        serde_json::json!({"method":"Network.loadingFinished","params":{"requestId":"fake-document"}}),
                    ] {
                        event["sessionId"] = session.clone();
                        if ws
                            .send(tungstenite::Message::Text(event.to_string().into()))
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
            if method == "Page.captureScreenshot" {
                if let Some((started, release)) = &capture_gate {
                    let _ = started.send(());
                    let _ = release.recv_timeout(Duration::from_secs(5));
                    break;
                }
            }
            let result = fake_cdp_result(
                method,
                request.get("params").unwrap_or(&serde_json::Value::Null),
            );
            let mut response = serde_json::json!({
                "id": request.get("id").cloned().unwrap_or(serde_json::json!(0)),
                "result": result,
            });
            if let Some(session) = request.get("sessionId").cloned() {
                response["sessionId"] = session;
            }
            if ws
                .send(tungstenite::Message::Text(response.to_string().into()))
                .is_err()
            {
                break;
            }
        }
    });
    port
}

#[cfg(unix)]
fn fake_cdp_server() -> u16 {
    fake_cdp_server_with_capture_gate(None)
}

#[cfg(unix)]
fn browser_timeouts(start_ms: &str) -> [EnvVarReset; 4] {
    [
        EnvVarReset::set("APPBOOK_BROWSER_START_TIMEOUT_MS", start_ms),
        EnvVarReset::set("APPBOOK_BROWSER_STOP_TIMEOUT_MS", "100"),
        EnvVarReset::set("APPBOOK_BROWSER_TERM_TIMEOUT_MS", "100"),
        EnvVarReset::set("APPBOOK_CDP_TIMEOUT_MS", "500"),
    ]
}

#[cfg(unix)]
fn browser_start_timeouts() -> [EnvVarReset; 4] {
    browser_timeouts("250")
}

#[cfg(unix)]
fn browser_ready_timeouts() -> [EnvVarReset; 4] {
    browser_timeouts("2000")
}

#[cfg(unix)]
fn fake_browser_project() -> (TempDir, PathBuf, Spec) {
    let t = tmp();
    let dir = t.path().join("project");
    fs::create_dir_all(&dir).unwrap();
    let s = profile_test_project(&dir);
    (t, dir, s)
}

#[cfg(unix)]
fn assert_failed_run_leaves_nothing(
    tmpdir: &Path,
    dir: &Path,
    s: &Spec,
    before: &[String],
) -> Vec<String> {
    let failed = collect_bounded(s, dir);
    assert!(!failed.is_empty(), "the fake browser start must fail");
    assert_eq!(own_browser_temp_entries(tmpdir), before);
    assert_no_browser_processes_using(tmpdir);
    failed
}

#[cfg(unix)]
#[test]
fn silent_browser_start_errors_in_bounded_time_and_cleans_up() {
    let _guard = test_lock();
    let _timeouts = browser_start_timeouts();
    let (tmpdir, _tmp) = own_tmpdir();
    let tmpdir = tmpdir.path();
    let (t, dir, s) = fake_browser_project();
    let _keep_project = &t;
    let fake = t.path().join("silent-chrome");
    write_fake_browser(&fake, "#!/bin/sh\nwhile :; do sleep 1; done\n");
    let _chrome = EnvVarReset::set("APPBOOK_CHROME", fake.to_str().unwrap());
    let before = own_browser_temp_entries(tmpdir);
    let failed = assert_failed_run_leaves_nothing(tmpdir, &dir, &s, &before);
    assert!(
        failed.iter().any(|x| x.contains("timed out")),
        "silent browser must be a timeout: {failed:?}"
    );
}

#[cfg(unix)]
#[test]
fn handshakeless_browser_start_errors_in_bounded_time_and_cleans_up() {
    let _guard = test_lock();
    let _timeouts = browser_ready_timeouts();
    let (tmpdir, _tmp) = own_tmpdir();
    let tmpdir = tmpdir.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (t, dir, s) = fake_browser_project();
    let fake = t.path().join("handshakeless-chrome");
    write_fake_browser(
        &fake,
        &format!(
            "#!/bin/sh\necho 'DevTools listening on ws://127.0.0.1:{port}/devtools/browser/fake' >&2\nwhile :; do sleep 1; done\n"
        ),
    );
    let _chrome = EnvVarReset::set("APPBOOK_CHROME", fake.to_str().unwrap());
    let before = own_browser_temp_entries(tmpdir);
    let failed = assert_failed_run_leaves_nothing(tmpdir, &dir, &s, &before);
    drop(listener);
    assert!(
        failed.iter().any(|x| x.contains("devtools/browser/fake")),
        "handshake failure must name the socket: {failed:?}"
    );
}

#[cfg(unix)]
#[test]
fn wrapper_browser_without_exec_stops_the_whole_process_group() {
    let _guard = test_lock();
    let _timeouts = browser_ready_timeouts();
    let (tmpdir, _tmp) = own_tmpdir();
    let tmpdir = tmpdir.path();
    let (t, dir, s) = fake_browser_project();
    let inner = t.path().join("inner-chrome");
    write_fake_browser(
        &inner,
        "#!/bin/sh\ntrap '' TERM\nwhile :; do sleep 1; done\n",
    );
    let wrapper = t.path().join("wrapper-chrome");
    write_fake_browser(
        &wrapper,
        &format!(
            "#!/bin/sh\n\"{}\" \"$@\" >/dev/null 2>&1 &\nchild=$!\necho 'DevTools listening on ws://127.0.0.1:9/devtools/browser/fake' >&2\nwait \"$child\"\n",
            inner.display()
        ),
    );
    let _chrome = EnvVarReset::set("APPBOOK_CHROME", wrapper.to_str().unwrap());
    let before = own_browser_temp_entries(tmpdir);
    let failed = assert_failed_run_leaves_nothing(tmpdir, &dir, &s, &before);
    assert!(!failed.is_empty());
}

#[cfg(unix)]
fn successful_fake_browser_run(tmpdir: &Path, body: &str) -> Vec<String> {
    let port = fake_cdp_server();
    let (t, dir, s) = fake_browser_project();
    let fake = t.path().join("drop-chrome");
    write_fake_browser(
        &fake,
        &body.replace(
            "__WSURL__",
            &format!("ws://127.0.0.1:{port}/devtools/browser/fake"),
        ),
    );
    let _chrome = EnvVarReset::set("APPBOOK_CHROME", fake.to_str().unwrap());
    let before = own_browser_temp_entries(tmpdir);
    let failed = collect_bounded(&s, &dir);
    assert_eq!(failed, Vec::<String>::new());
    assert_eq!(own_browser_temp_entries(tmpdir), before);
    assert_no_browser_processes_using(tmpdir);
    failed
}

#[cfg(unix)]
#[test]
fn drop_with_hung_browser_kills_after_asking_it_to_end() {
    let _guard = test_lock();
    let _timeouts = browser_ready_timeouts();
    let (tmpdir, _tmp) = own_tmpdir();
    successful_fake_browser_run(
        tmpdir.path(),
        "#!/bin/sh\necho 'DevTools listening on __WSURL__' >&2\ntrap '' TERM\nwhile :; do sleep 1; done\n",
    );
}

#[cfg(unix)]
#[test]
fn drop_with_dead_browser_is_bounded_and_cleans_up() {
    let _guard = test_lock();
    let _timeouts = browser_ready_timeouts();
    let (tmpdir, _tmp) = own_tmpdir();
    successful_fake_browser_run(
        tmpdir.path(),
        "#!/bin/sh\necho 'DevTools listening on __WSURL__' >&2\nexit 0\n",
    );
}

#[cfg(unix)]
struct AppbookChildGuard {
    child: std::process::Child,
    finished: bool,
}

#[cfg(unix)]
impl Drop for AppbookChildGuard {
    fn drop(&mut self) {
        if self.finished || matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        let group = nix::unistd::Pid::from_raw(self.child.id() as i32);
        let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGTERM);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(unix)]
fn signal_test_project() -> (TempDir, PathBuf) {
    let project = tmp();
    let dir = project.path();
    fs::create_dir_all(dir.join("b")).unwrap();
    fs::write(dir.join("b/one.html"), "<p>one</p>").unwrap();
    let yaml_path = dir.join("appbook.yaml");
    fs::write(
        &yaml_path,
        "screens:\n  - section: S\n    boards: b/*.html\n",
    )
    .unwrap();
    (project, yaml_path)
}

#[cfg(unix)]
fn spawn_appbook_thumbs(
    yaml_path: &Path,
    fake: &Path,
    tmpdir: &Path,
    start_timeout: &str,
    stop_timeout: &str,
    hup_ignored_at_start: bool,
) -> AppbookChildGuard {
    let mut command = if hup_ignored_at_start {
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg("trap '' HUP; exec \"$@\"")
            .arg("appbook-sh")
            .arg(env!("CARGO_BIN_EXE_appbook"));
        command
    } else {
        Command::new(env!("CARGO_BIN_EXE_appbook"))
    };
    command
        .arg("thumbs")
        .arg(yaml_path)
        .env("APPBOOK_CHROME", fake)
        .env("TMPDIR", tmpdir)
        .env("APPBOOK_BROWSER_START_TIMEOUT_MS", start_timeout)
        .env("APPBOOK_BROWSER_STOP_TIMEOUT_MS", stop_timeout)
        .env("APPBOOK_BROWSER_TERM_TIMEOUT_MS", "1000")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let child = command.spawn().expect("appbook binary must start");
    AppbookChildGuard {
        child,
        finished: false,
    }
}

#[cfg(unix)]
fn wait_appbook(
    child: &mut AppbookChildGuard,
    deadline: Duration,
) -> (std::process::ExitStatus, String, String) {
    assert!(
        wait_for_condition(deadline, || {
            matches!(child.child.try_wait(), Ok(Some(_)))
        }),
        "appbook did not exit in bounded time"
    );
    let status = child
        .child
        .try_wait()
        .unwrap()
        .expect("appbook exit status must be known");
    child.finished = true;
    let mut out = String::new();
    if let Some(mut pipe) = child.child.stdout.take() {
        let _ = pipe.read_to_string(&mut out);
    }
    let mut err = String::new();
    if let Some(mut pipe) = child.child.stderr.take() {
        let _ = pipe.read_to_string(&mut err);
    }
    (status, out, err)
}

#[cfg(unix)]
#[test]
fn sigint_stops_browser_removes_temp_tree_and_exits_130() {
    let _guard = test_lock();
    let (tmpdir, _tmp) = own_tmpdir();
    let tmpdir = tmpdir.path();
    let before = own_browser_temp_entries(tmpdir);
    let (project, yaml_path) = signal_test_project();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let fake = project.path().join("signal-chrome");
    write_fake_browser(
        &fake,
        &format!(
            "#!/bin/sh\necho 'DevTools listening on ws://127.0.0.1:{port}/devtools/browser/fake' >&2\nsleep 30\n"
        ),
    );
    let mut child = spawn_appbook_thumbs(&yaml_path, &fake, tmpdir, "30000", "100", false);

    assert!(
        wait_for_condition(Duration::from_secs(10), || {
            own_browser_temp_entries(tmpdir) != before
        }),
        "browser temp tree did not appear"
    );
    let group = nix::unistd::Pid::from_raw(child.child.id() as i32);
    nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGINT)
        .expect("SIGINT must reach the appbook process group");
    let (status, out, err) = wait_appbook(&mut child, Duration::from_secs(10));
    assert_eq!(
        status.code(),
        Some(130),
        "appbook stdout:\n{out}\nappbook stderr:\n{err}"
    );
    assert_no_browser_processes_using(tmpdir);
    assert_eq!(own_browser_temp_entries(tmpdir), before);
    drop(listener);
}

#[cfg(unix)]
#[test]
fn sigint_plain_program_browser_stops_before_sigkill_limit() {
    let _guard = test_lock();
    let (tmpdir, _tmp) = own_tmpdir();
    let tmpdir = tmpdir.path();
    let before = own_browser_temp_entries(tmpdir);
    let (project, yaml_path) = signal_test_project();
    let fake = project.path().join("plain-chrome");
    write_fake_browser(&fake, "#!/bin/sh\nexec sleep 5\n");
    let mut child = spawn_appbook_thumbs(&yaml_path, &fake, tmpdir, "30000", "5000", false);

    assert!(
        wait_for_condition(Duration::from_secs(10), || {
            own_browser_temp_entries(tmpdir) != before
        }),
        "browser temp tree did not appear"
    );
    let group = nix::unistd::Pid::from_raw(child.child.id() as i32);
    nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGINT)
        .expect("SIGINT must reach the appbook process group");
    let (status, out, err) = wait_appbook(&mut child, Duration::from_millis(2500));
    assert_eq!(
        status.code(),
        Some(130),
        "appbook stdout:\n{out}\nappbook stderr:\n{err}"
    );
    assert_eq!(own_browser_temp_entries(tmpdir), before);
}

#[cfg(unix)]
#[test]
fn sighup_ignored_at_start_does_not_end_the_run() {
    let _guard = test_lock();
    let (tmpdir, _tmp) = own_tmpdir();
    let tmpdir = tmpdir.path();
    let before = own_browser_temp_entries(tmpdir);
    let (project, yaml_path) = signal_test_project();
    let fake = project.path().join("nohup-chrome");
    write_fake_browser(&fake, "#!/bin/sh\nexec sleep 5\n");
    let mut child = spawn_appbook_thumbs(&yaml_path, &fake, tmpdir, "700", "1000", true);

    assert!(
        wait_for_condition(Duration::from_secs(10), || {
            own_browser_temp_entries(tmpdir) != before
        }),
        "browser temp tree did not appear"
    );
    let group = nix::unistd::Pid::from_raw(child.child.id() as i32);
    nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGHUP)
        .expect("SIGHUP must reach the appbook process group");
    let (status, out, err) = wait_appbook(&mut child, Duration::from_secs(4));
    assert_eq!(
        status.code(),
        Some(1),
        "appbook stdout:\n{out}\nappbook stderr:\n{err}"
    );
    assert!(
        err.contains("timed out"),
        "the ignored SIGHUP must let the start reach its own timeout: {err}"
    );
    assert_eq!(own_browser_temp_entries(tmpdir), before);
}

#[cfg(unix)]
#[test]
fn sigint_during_capture_records_no_false_failure() {
    let _guard = test_lock();
    let (tmpdir, _tmp) = own_tmpdir();
    let tmpdir = tmpdir.path();
    let before = own_browser_temp_entries(tmpdir);
    let project = tmp();
    let dir = project.path();
    let yaml_text = "competitors:\n  - name: Comp\n    url: http://fake.test/\n";
    let yaml_path = dir.join("appbook.yaml");
    fs::write(&yaml_path, yaml_text).unwrap();
    let s = yaml(yaml_text);
    let out = dir.join("book");
    let captures = reference_captures(&s, &out);
    let shot = captures
        .iter()
        .find(|x| x.w == 390)
        .expect("the reference capture list has a phone shot")
        .shot
        .clone();
    fs::create_dir_all(shot.parent().unwrap()).unwrap();
    fs::write(&shot, b"old-jpeg").unwrap();

    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let port = fake_cdp_server_with_capture_gate(Some((started_tx, release_rx)));
    let term_seen = dir.join("term-seen");
    let fake = dir.join("capture-chrome");
    write_fake_browser(
        &fake,
        &format!(
            "#!/bin/sh\necho 'DevTools listening on ws://127.0.0.1:{port}/devtools/browser/fake' >&2\ntrap 'echo term > {}; exit 0' TERM\nwhile :; do sleep 1; done\n",
            term_seen.display()
        ),
    );
    let mut child = spawn_appbook_thumbs(&yaml_path, &fake, tmpdir, "30000", "10000", false);
    assert!(
        wait_for_condition(Duration::from_secs(10), || {
            own_browser_temp_entries(tmpdir) != before
        }),
        "browser temp tree did not appear"
    );
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the capture did not reach Page.captureScreenshot");

    let group = nix::unistd::Pid::from_raw(child.child.id() as i32);
    nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGINT)
        .expect("SIGINT must reach the appbook process group");
    assert!(
        wait_for_condition(Duration::from_secs(10), || term_seen.exists()),
        "the shutdown watcher did not reach the browser group"
    );
    let _ = release_tx.send(());
    let (status, stdout, err) = wait_appbook(&mut child, Duration::from_secs(5));

    assert_eq!(
        status.code(),
        Some(130),
        "appbook stdout:\n{stdout}\nappbook stderr:\n{err}"
    );
    assert_eq!(fs::read(&shot).unwrap(), b"old-jpeg");
    assert!(
        !capture_error_path(&shot).exists(),
        "shutdown recorded a false capture error at {}",
        capture_error_path(&shot).display()
    );
    assert!(!out
        .join("shots")
        .join("landing")
        .join(".fullpage-v2")
        .exists());
    assert_eq!(own_browser_temp_entries(tmpdir), before);
}

#[cfg(unix)]
#[test]
fn real_chromium_removes_the_linked_socket_folder_after_a_run() {
    let _guard = test_lock();
    let t = tmp();
    let (tmpdir, _tmp) = own_tmpdir();
    let tmpdir = tmpdir.path();
    let dir = t.path().join("project");
    fs::create_dir_all(&dir).unwrap();
    let s = profile_test_project(&dir);
    let real = ensure_chromium(&mut |_| {}).expect("real Chromium must be available");
    let wrapper = t.path().join("real-chrome-wrapper");
    write_fake_browser(
        &wrapper,
        "#!/bin/sh\nprofile=\nfor a in \"$@\"; do case $a in --user-data-dir=*) profile=\"${a#--user-data-dir=}\";; esac; done\n\"$APPBOOK_REAL_CHROME\" \"$@\" &\nbrowser=$!\n(\n  n=0\n  while [ \"$n\" -lt 200 ]; do\n    if [ -L \"$profile/SingletonSocket\" ]; then\n      readlink \"$profile/SingletonSocket\" >\"$APPBOOK_SOCKET_LINK_OUT\" 2>/dev/null || :\n      exit 0\n    fi\n    n=$((n + 1))\n    sleep 0.05 2>/dev/null || sleep 1\n  done\n) &\nmonitor=$!\nwait \"$browser\"\nstatus=$?\nkill \"$monitor\" 2>/dev/null || :\nwait \"$monitor\" 2>/dev/null || :\nexit \"$status\"\n",
    );
    let link_out = t.path().join("socket-link");
    let _real = EnvVarReset::set("APPBOOK_REAL_CHROME", real.to_str().unwrap());
    let _link_out = EnvVarReset::set("APPBOOK_SOCKET_LINK_OUT", link_out.to_str().unwrap());
    let _chrome = EnvVarReset::set("APPBOOK_CHROME", wrapper.to_str().unwrap());
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    let before = own_browser_temp_entries(tmpdir);
    assert_eq!(collect(&lines, &s, &dir, &http), Vec::<String>::new());
    assert_eq!(own_browser_temp_entries(tmpdir), before);
    assert_no_browser_processes_using(tmpdir);

    let link = fs::read_to_string(&link_out)
        .expect("the real browser profile must have a SingletonSocket link");
    let target = PathBuf::from(link.trim());
    assert!(
        target.is_absolute(),
        "socket link target: {}",
        target.display()
    );
    assert_eq!(
        target.file_name(),
        Some(std::ffi::OsStr::new("SingletonSocket")),
        "socket link target: {}",
        target.display()
    );
    let folder = target
        .parent()
        .expect("the socket link target has a parent");
    assert!(
        !folder.exists(),
        "linked socket folder survived the run: {}",
        folder.display()
    );
}

#[cfg(unix)]
#[test]
fn failed_browser_start_removes_profile_and_stops_browser() {
    use std::os::unix::fs::PermissionsExt;

    let _guard = test_lock();
    let t = tmp();
    let (tmpdir, _tmp) = own_tmpdir();
    let tmpdir = tmpdir.path();
    let dir = t.path().join("project");
    fs::create_dir_all(&dir).unwrap();
    let s = profile_test_project(&dir);
    let fake = t.path().join("fake-chrome");
    fs::write(
        &fake,
        "#!/bin/sh\nprofile=\nfor a in \"$@\"; do case $a in --user-data-dir=*) profile=\"${a#--user-data-dir=}\"; mkdir -p \"$profile\";; esac; done\nif [ -n \"${APPBOOK_MODE_OUT:-}\" ]; then (stat -c %a \"$profile\" 2>/dev/null || stat -f %Lp \"$profile\" 2>/dev/null) > \"$APPBOOK_MODE_OUT\"; fi\necho 'DevTools listening on ws://127.0.0.1:9/devtools/browser/fake' >&2\nwhile :; do sleep 1; done\n",
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let mode_out = t.path().join("profile-mode");
    let _mode_out = EnvVarReset::set("APPBOOK_MODE_OUT", mode_out.to_str().unwrap());
    let _chrome = EnvVarReset::set("APPBOOK_CHROME", fake.to_str().unwrap());
    let http = Mock(|_| HttpResponse {
        status: 404,
        body: vec![],
    });
    let lines = RefCell::new(vec![]);
    let before = own_browser_temp_entries(tmpdir);
    let failed = collect(&lines, &s, &dir, &http);
    assert!(!failed.is_empty(), "the fake browser start must fail");
    assert_eq!(fs::read_to_string(mode_out).unwrap().trim(), "700");
    assert_eq!(own_browser_temp_entries(tmpdir), before);
    assert_no_browser_processes_using(tmpdir);
}
