use appbook::detect::{HttpGet, HttpResponse};
use appbook::quick::{quick_input, seed, QuickInput};
use appbook::spec::{get, load, string_list};
use appbook::thumbs::missing_libraries_message;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::Duration;

struct Mock;
impl HttpGet for Mock {
    fn get(&self, _url: &str) -> Result<HttpResponse, String> {
        Ok(HttpResponse {
            status: 200,
            body: b"<title>Existing Name</title>".to_vec(),
        })
    }
}

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut stream) = conn else { continue };
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = b"<html><head><title>Demo Landing | Demo</title></head><body><h1>Demo</h1></body></html>";
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            });
        }
    });
    port
}

fn seeded_url_name(html: &'static str, url: &str) -> String {
    struct Page(&'static str);
    impl HttpGet for Page {
        fn get(&self, _url: &str) -> Result<HttpResponse, String> {
            Ok(HttpResponse {
                status: 200,
                body: self.0.as_bytes().to_vec(),
            })
        }
    }
    let t = tempfile::tempdir().unwrap();
    let yaml = t.path().join("appbook.yaml");
    seed(&yaml, &QuickInput::Url(url.into()), &Page(html)).unwrap();
    let spec = load(&yaml);
    get(&spec, "app.name")
        .and_then(|v| v.as_str())
        .unwrap()
        .to_string()
}

#[test]
fn url_name_prefers_og_site_name_over_other_page_names() {
    let name = seeded_url_name(
        r#"<html><head>
        <meta name="application-name" content="Application Brand">
        <meta property="og:site_name" content="OpenGraph Brand">
        <title>A very long selling point · Title Brand</title>
        </head></html>"#,
        "https://example.com",
    );
    assert_eq!(name, "OpenGraph Brand");
}

#[test]
fn url_name_uses_application_name_before_the_title() {
    let name = seeded_url_name(
        r#"<html><head>
        <meta name="application-name" content="Application Brand">
        <title>A very long selling point · Title Brand</title>
        </head></html>"#,
        "https://example.com",
    );
    assert_eq!(name, "Application Brand");
}

#[test]
fn url_name_uses_a_short_last_title_segment() {
    let name = seeded_url_name(
        "<title>Copy just your new edits to the whole series · ForthTap</title>",
        "https://forthtap.com",
    );
    assert_eq!(name, "ForthTap");
}

#[test]
fn url_name_falls_back_to_the_domain_without_www() {
    let name = seeded_url_name(
        "<title>A landing title with no brand separator</title>",
        "https://www.example.com/path",
    );
    assert_eq!(name, "example.com");
}

#[test]
fn url_name_rejects_a_long_last_title_segment() {
    let name = seeded_url_name(
        "<title>A landing title · This closing segment is much too long to be a brand</title>",
        "https://www.example.com/path",
    );
    assert_eq!(name, "example.com");
}

fn appbook_in(dir: &std::path::Path, arg: &str) -> std::process::Output {
    appbook_args_in(dir, &[arg])
}

fn appbook_args_in(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_appbook"))
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .unwrap()
}

fn copy_dir(src: &std::path::Path, dst: &std::path::Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if entry.file_type().unwrap().is_dir() && (name == "book" || name == "store") {
            continue;
        }
        let to = dst.join(&name);
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &to);
        } else {
            fs::copy(entry.path(), to).unwrap();
        }
    }
}

#[test]
fn readme_demo_exits_zero_without_store_problems() {
    let source =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/mealmark/product/appbook");
    let t = tempfile::tempdir().unwrap();
    let demo = t.path().join("mealmark");
    copy_dir(&source, &demo);
    let yaml = demo.join("appbook.yaml");
    let out = appbook_in(t.path(), yaml.to_str().unwrap());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(!stdout.contains("problems:"), "stdout:\n{stdout}");
    assert!(!stderr.contains("problems:"), "stderr:\n{stderr}");
    assert!(demo.join("book/compare.html").exists());
    assert!(demo.join("book/design.html").exists());
}

#[test]
fn url_mode_against_local_server_asks_nothing_and_builds_books() {
    let t = tempfile::tempdir().unwrap();
    let project = t.path().join("project");
    fs::create_dir(&project).unwrap();
    let url = format!("http://127.0.0.1:{}", serve());
    let out = appbook_in(&project, &url);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(!stdout.contains("App name"));
    assert!(!stdout.contains("Where should appbook keep"));
    let data = project.join("product/appbook");
    let spec = load(&data.join("appbook.yaml"));
    assert_eq!(
        get(&spec, "app.name").and_then(|v| v.as_str()),
        Some("Demo")
    );
    assert_eq!(
        string_list(get(&spec, "parts.landing.url")),
        vec![url.clone()]
    );
    assert_eq!(string_list(get(&spec, "market.countries")), vec!["US"]);
    assert_eq!(string_list(get(&spec, "market.locales")), vec!["en"]);
    assert!(data.join("book/compare.html").exists());
    assert!(data.join("book/design.html").exists());
    assert!(data.join("book/shots/landing/home-390.jpg").exists());
    assert!(stdout.contains("compare.html"));
    assert!(stdout.contains("design.html"));
}

#[test]
fn idea_mode_writes_name_and_pitch_and_compare_has_the_idea_row() {
    let t = tempfile::tempdir().unwrap();
    let project = t.path().join("project");
    fs::create_dir(&project).unwrap();
    let out = appbook_in(&project, "a test idea");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout:\n{stdout}\nstderr:\n{stderr}");
    let data = project.join("product/appbook");
    let spec = load(&data.join("appbook.yaml"));
    assert_eq!(
        get(&spec, "app.name").and_then(|v| v.as_str()),
        Some("a test idea")
    );
    assert_eq!(
        get(&spec, "app.pitch").and_then(|v| v.as_str()),
        Some("a test idea")
    );
    let design = fs::read_to_string(data.join("book/design.html")).unwrap();
    assert!(design.contains("a test idea"));
    assert!(!design.contains("value=\"compare\""));
    let compare = fs::read_to_string(data.join("book/compare.html")).unwrap();
    assert!(compare.contains("design.html"));
    assert!(!compare.contains("#part=compare"));
}

#[test]
fn existing_yaml_gains_the_url_once() {
    let t = tempfile::tempdir().unwrap();
    let yaml = t.path().join("appbook.yaml");
    fs::write(
        &yaml,
        "app:\n  name: Kept Name\nparts:\n  landing:\n    url: https://one.example\n",
    )
    .unwrap();
    let input = quick_input("https://two.example").unwrap();
    assert_eq!(input, QuickInput::Url("https://two.example".into()));
    let http = Mock;
    seed(&yaml, &input, &http).unwrap();
    seed(&yaml, &input, &http).unwrap();
    let spec = load(&yaml);
    assert_eq!(
        get(&spec, "app.name").and_then(|v| v.as_str()),
        Some("Kept Name")
    );
    assert_eq!(
        string_list(get(&spec, "parts.landing.url")),
        vec!["https://one.example", "https://two.example"]
    );
    assert!(get(&spec, "market.countries").is_none());
    assert!(get(&spec, "parts.reference").is_none());
}

fn fake_appbook_checkout(root: &std::path::Path) {
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"appbook\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
}

#[test]
fn version_help_and_unknown_flags_are_never_ideas() {
    assert_eq!(quick_input("--bogus"), None);
    let t = tempfile::tempdir().unwrap();
    let project = t.path().join("project");
    fs::create_dir(&project).unwrap();

    let version = appbook_args_in(&project, &["--version"]);
    assert_eq!(version.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        concat!("appbook ", env!("CARGO_PKG_VERSION"))
    );

    for flag in ["--help", "-h"] {
        let help = appbook_args_in(&project, &[flag]);
        assert_eq!(help.status.code(), Some(0));
        assert!(String::from_utf8_lossy(&help.stdout).contains("usage: appbook"));
    }

    let bogus = appbook_args_in(&project, &["--bogus"]);
    assert_eq!(bogus.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bogus.stderr).contains("usage: appbook"));
    assert!(!project.join("product").exists());
}

#[test]
fn url_and_idea_modes_refuse_inside_an_appbook_checkout() {
    let t = tempfile::tempdir().unwrap();
    let checkout = t.path().join("appbook-clone");
    fs::create_dir(&checkout).unwrap();
    fake_appbook_checkout(&checkout);

    let url = format!("http://127.0.0.1:{}", serve());
    for input in [url, "a test idea".to_string()] {
        let out = appbook_in(&checkout, &input);
        assert_eq!(out.status.code(), Some(2), "input {input}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("inside appbook itself"));
        assert!(!checkout.join("product").exists(), "input {input}");
    }
}

#[test]
fn missing_library_message_names_libs_and_one_apt_install_line() {
    let message = missing_libraries_message(
        "linux-vdso.so.1 => (x)\n\tlibnss3.so => not found\n\tlibatk-1.0.so.0 => not found\n\tlibnss3.so => not found\n",
    )
    .unwrap();
    assert!(message.contains("libnss3.so"));
    assert!(message.contains("libatk-1.0.so.0"));
    assert!(message.contains("sudo apt-get install -y libnss3 libatk1.0-0"));
    assert_eq!(message.matches("apt-get install").count(), 1);

    let message = missing_libraries_message("\tlibasound.so.2 => not found\n").unwrap();
    assert!(message.contains("apt-cache show libasound2t64"));
    assert!(message.contains("echo libasound2"));
}
