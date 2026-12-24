use crate::spec::{countries, get, http_url, slug, store_id, string_list, value_string, Spec};
use regex::{Regex, RegexBuilder};
use serde_norway::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use url::Url;

fn ci_regex(pat: &str) -> Regex {
    RegexBuilder::new(pat)
        .case_insensitive(true)
        .build()
        .unwrap()
}

static MT12_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:[?&])mt=12(?:[&#]|$)").unwrap());
static HTML_TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]+>").unwrap());
static ANCHOR_RE: LazyLock<Regex> =
    LazyLock::new(|| ci_regex(r#"(?s)<a\b[^>]*href\s*=\s*["']([^"']+)["'][^>]*>(.*?)</a>"#));
static MAC_TEXT_RE: LazyLock<Regex> = LazyLock::new(|| ci_regex(r"\bmac\s+app\s+store\b"));
static MAC_SCHEME_RE: LazyLock<Regex> = LazyLock::new(|| ci_regex(r"macappstore:"));
static APPLE_URL_RE: LazyLock<Regex> =
    LazyLock::new(|| ci_regex(r"(?:https?:)?//apps\.apple\.com[^\s\x22'<>]+"));
static PLAY_STORE_RE: LazyLock<Regex> = LazyLock::new(|| ci_regex(r"play\.google\.com"));
static DOWNLOAD_MAC_RE: LazyLock<Regex> =
    LazyLock::new(|| ci_regex(r"download\s+for\s+(?:a\s+)?mac(?:os)?\b"));
static DMG_PKG_RE: LazyLock<Regex> =
    LazyLock::new(|| ci_regex(r#"href=["'][^"']+\.(?:dmg|pkg)(?:[?#][^"']*)?["']"#));
static DOWNLOAD_WIN_RE: LazyLock<Regex> = LazyLock::new(|| ci_regex(r"download\s+for\s+windows\b"));
static EXE_MSI_RE: LazyLock<Regex> =
    LazyLock::new(|| ci_regex(r#"href=["'][^"']+\.(?:exe|msi)(?:[?#][^"']*)?["']"#));
static SIGN_IN_RE: LazyLock<Regex> = LazyLock::new(|| ci_regex(r"\b(?:sign|log)[ -]?in\b"));
static START_FREE_RE: LazyLock<Regex> = LazyLock::new(|| ci_regex(r"\bstart\s+free\b"));
static APP_SUBDOMAIN_RE: LazyLock<Regex> = LazyLock::new(|| ci_regex(r"https?://app\."));

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetectionKind {
    Ios,
    Android,
    Mac,
    Desktop,
    Web,
    Idea,
}

impl DetectionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ios => "ios",
            Self::Android => "android",
            Self::Mac => "mac",
            Self::Desktop => "desktop",
            Self::Web => "web",
            Self::Idea => "idea",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Detection {
    pub kind: DetectionKind,
    pub signals: Vec<String>,
    pub parts: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, String> {
        serde_json::from_slice(&self.body).map_err(|e| e.to_string())
    }
}

pub trait HttpGet {
    fn get(&self, url: &str) -> Result<HttpResponse, String>;

    fn get_many(&self, urls: &[String]) -> Vec<(String, Result<HttpResponse, String>)> {
        urls.iter()
            .map(|url| (url.clone(), self.get(url)))
            .collect()
    }
}

pub struct ReqwestGet {
    client: reqwest::blocking::Client,
}

impl Default for ReqwestGet {
    fn default() -> Self {
        Self {
            client: reqwest::blocking::Client::builder()
                .user_agent("appbook/0.1")
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .unwrap_or_else(|_| reqwest::blocking::Client::new()),
        }
    }
}

fn reqwest_get(client: &reqwest::blocking::Client, url: &str) -> Result<HttpResponse, String> {
    let r = client
        .get(url)
        .send()
        .map_err(|e| format!("{url} could not be reached: {e}"))?;
    let status = r.status().as_u16();
    let body = r
        .bytes()
        .map_err(|e| format!("{url} could not be reached: {e}"))?
        .to_vec();
    Ok(HttpResponse { status, body })
}

impl HttpGet for ReqwestGet {
    fn get(&self, url: &str) -> Result<HttpResponse, String> {
        reqwest_get(&self.client, url)
    }

    fn get_many(&self, urls: &[String]) -> Vec<(String, Result<HttpResponse, String>)> {
        let mut out = Vec::new();
        for chunk in urls.chunks(8) {
            let results = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|url| {
                        let client = self.client.clone();
                        let url = url.clone();
                        scope.spawn(move || {
                            let result = reqwest_get(&client, &url);
                            (url, result)
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().expect("HTTP worker panicked"))
                    .collect::<Vec<_>>()
            });
            out.extend(results);
        }
        out
    }
}

pub const PART_KEYS: [&str; 6] = ["landing", "mobile", "web", "desktop", "store", "reference"];

pub fn page_name(raw: &str) -> String {
    let u = match Url::parse(raw) {
        Ok(u) => u,
        Err(_) => return "home".into(),
    };
    let parts: Vec<&str> = u
        .path()
        .trim_end_matches('/')
        .split('/')
        .filter(|x| !x.is_empty())
        .collect();
    if parts.is_empty() {
        "home".into()
    } else {
        parts.join("/")
    }
}

pub fn landing_urls(s: &Spec) -> Vec<String> {
    let landing = get(s, "parts.landing");
    let mut out = Vec::new();
    for u in string_list(
        landing
            .and_then(|x| x.as_mapping())
            .and_then(|m| m.get(crate::spec::yaml_key("url"))),
    ) {
        if http_url(&u) && !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

pub fn landing_html_path(dir: &Path, raw: &str) -> PathBuf {
    dir.join("book")
        .join("shots")
        .join("landing")
        .join(format!("{}.html", page_name(raw)))
}

fn encode_component(x: &str) -> String {
    x.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
                c.to_string()
            } else {
                format!("%{:02X}", c as u32)
            }
        })
        .collect()
}

pub fn lookup_path(dir: &Path, id: &str, cc: &str) -> PathBuf {
    dir.join("book").join("detect").join("lookup").join(format!(
        "{}-{}.json",
        cc,
        encode_component(id)
    ))
}

pub fn own_id(s: &Spec) -> Option<String> {
    let raw = get(s, "app.app_store_id")?;
    let text = value_string(raw);
    if text.trim().is_empty() {
        None
    } else {
        Some(store_id(&text).unwrap_or(text))
    }
}

pub fn prime_detection(s: &Spec, dir: &Path, http: &dyn HttpGet, log: &mut dyn FnMut(&str)) {
    for url in landing_urls(s) {
        let to = landing_html_path(dir, &url);
        if to.exists() {
            continue;
        }
        match http.get(&url) {
            Ok(r) if r.ok() => {
                if let Some(parent) = to.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let tmp = to.with_extension("html.tmp");
                if fs::write(&tmp, r.text()).is_ok() {
                    let _ = fs::rename(&tmp, &to);
                }
            }
            Ok(r) => log(&format!("landing HTML {url}: HTTP {}", r.status)),
            Err(e) => log(&format!(
                "landing HTML {url}: {}",
                e.replace(char::is_whitespace, " ")
            )),
        }
    }
    let Some(id) = own_id(s) else { return };
    let cc = countries(s)[0].clone();
    let meta = dir
        .join("store")
        .join(slug(
            &crate::spec::opt_string(get(s, "app.name")).unwrap_or_else(|| "Your app".into()),
        ))
        .join(&cc)
        .join("meta.json");
    let cache = lookup_path(dir, &id, &cc);
    if cache.exists() {
        return;
    }
    if let Ok(text) = fs::read_to_string(&meta) {
        if serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("kind").and_then(|x| x.as_str().map(str::to_string)))
            .is_some()
        {
            return;
        }
    }
    let url = format!(
        "https://itunes.apple.com/lookup?id={}&country={}",
        encode_component(&id),
        cc
    );
    match http.get(&url) {
        Ok(r) if r.ok() => {
            if let Some(parent) = cache.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let tmp = cache.with_extension("json.tmp");
            if fs::write(&tmp, r.text()).is_ok() {
                let _ = fs::rename(&tmp, &cache);
            }
        }
        Ok(r) => log(&format!("App Store lookup {id}: HTTP {}", r.status)),
        Err(e) => log(&format!(
            "App Store lookup {id}: {}",
            e.replace(char::is_whitespace, " ")
        )),
    }
}

fn read_json(file: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&fs::read_to_string(file).ok()?).ok()
}

pub fn cached_lookup(dir: &Path, id: &str, cc: &str) -> (bool, Option<serde_json::Value>) {
    let json = read_json(&lookup_path(dir, id, cc));
    let result = json
        .as_ref()
        .and_then(|j| j.get("results"))
        .and_then(|r| r.as_array())
        .and_then(|a| a.first())
        .cloned();
    (result.is_some(), result)
}

fn store_kind(s: &Spec, dir: &Path, id: Option<&str>) -> Option<String> {
    let id = id?;
    let cc = countries(s)[0].clone();
    let appname = crate::spec::opt_string(get(s, "app.name")).unwrap_or_else(|| "Your app".into());
    let meta = read_json(
        &dir.join("store")
            .join(slug(&appname))
            .join(&cc)
            .join("meta.json"),
    );
    if let Some(k) = meta
        .as_ref()
        .and_then(|m| m.get("kind"))
        .and_then(|x| x.as_str())
    {
        return Some(k.to_string());
    }
    read_json(&lookup_path(dir, id, &cc)).and_then(|j| {
        j.get("results")?
            .as_array()?
            .first()?
            .get("kind")?
            .as_str()
            .map(str::to_string)
    })
}

#[derive(Default)]
struct HtmlSignals {
    ios: Option<String>,
    android: Option<String>,
    mac: Vec<String>,
    windows: Vec<String>,
    web: Vec<String>,
}

fn mac_app_store_url(raw: &str) -> bool {
    let normalized = raw.replace("&amp;", "&");
    if let Ok(u) = Url::parse(&normalized) {
        if u.query_pairs()
            .any(|(k, v)| k.eq_ignore_ascii_case("mt") && v == "12")
        {
            return true;
        }
    }
    MT12_RE.is_match(&normalized)
}

fn without_tags(html: &str) -> String {
    HTML_TAG_RE.replace_all(html, "").replace("&amp;", "&")
}

fn apple_store_link_platforms(html: &str) -> (bool, bool) {
    let mut ios = false;
    let mut mac = false;
    for cap in ANCHOR_RE.captures_iter(html) {
        let href = cap.get(1).map(|x| x.as_str()).unwrap_or_default();
        let lower = href.to_ascii_lowercase();
        let apple = lower.contains("apps.apple.com");
        let mac_scheme = lower.starts_with("macappstore:");
        if !apple && !mac_scheme {
            continue;
        }
        let inner = cap.get(2).map(|x| x.as_str()).unwrap_or_default();
        let text = without_tags(inner);
        if mac_scheme
            || mac_app_store_url(href)
            || MAC_TEXT_RE.is_match(&text)
            || MAC_TEXT_RE.is_match(inner)
        {
            mac = true;
        } else {
            ios = true;
        }
    }
    if MAC_SCHEME_RE.is_match(html) {
        mac = true;
    }
    let outside_anchors = ANCHOR_RE.replace_all(html, "");
    for cap in APPLE_URL_RE.captures_iter(outside_anchors.as_ref()) {
        if mac_app_store_url(cap.get(0).map(|x| x.as_str()).unwrap_or_default()) {
            mac = true;
        } else {
            ios = true;
        }
    }
    (ios, mac)
}

fn html_signals(html: &str, host: &str) -> HtmlSignals {
    let mut out = HtmlSignals::default();
    let (apple_ios, apple_mac) = apple_store_link_platforms(html);
    if apple_ios {
        out.ios = Some(format!("App Store link on {host}"));
    }
    if apple_mac {
        out.mac.push(format!("Mac App Store link on {host}"));
    } else if MAC_TEXT_RE.is_match(html) {
        out.mac.push(format!("Mac App Store button on {host}"));
    }
    if PLAY_STORE_RE.is_match(html) {
        out.android = Some(format!("Play Store link on {host}"));
    }
    if DOWNLOAD_MAC_RE.is_match(html) {
        out.mac.push(format!("Download for Mac link on {host}"));
    }
    if DMG_PKG_RE.is_match(html) {
        out.mac.push(format!(".dmg/.pkg download link on {host}"));
    }
    if DOWNLOAD_WIN_RE.is_match(html) {
        out.windows
            .push(format!("Download for Windows link on {host}"));
    }
    if EXE_MSI_RE.is_match(html) {
        out.windows
            .push(format!(".exe/.msi download link on {host}"));
    }
    if SIGN_IN_RE.is_match(html) {
        out.web.push(format!("sign-in on {host}"));
    }
    if START_FREE_RE.is_match(html) {
        out.web.push(format!("start free on {host}"));
    }
    if APP_SUBDOMAIN_RE.is_match(html) {
        out.web.push(format!("app. subdomain link on {host}"));
    }
    out
}

pub fn explicit_part(s: &Spec, key: &str) -> bool {
    match get(s, &format!("parts.{key}")) {
        Some(Value::Bool(false)) | None => false,
        Some(_) => true,
    }
}

fn part_false(s: &Spec, key: &str) -> bool {
    matches!(get(s, &format!("parts.{key}")), Some(Value::Bool(false)))
}

fn select_parts(
    s: &Spec,
    kind: &DetectionKind,
    has_landing: bool,
    has_store_id: bool,
    mobile_signaled: bool,
    desktop_signaled: bool,
) -> Vec<String> {
    let mut base: Vec<&str> = match kind {
        DetectionKind::Ios | DetectionKind::Android => vec!["mobile", "store"],
        DetectionKind::Mac => {
            let mut x = vec!["desktop"];
            if has_store_id {
                x.push("store");
            }
            x
        }
        DetectionKind::Desktop => vec!["desktop"],
        DetectionKind::Web => vec!["web"],
        DetectionKind::Idea => vec![],
    };
    if mobile_signaled && !base.contains(&"mobile") {
        let at = base
            .iter()
            .position(|x| matches!(*x, "web" | "desktop" | "store" | "landing" | "reference"))
            .unwrap_or(base.len());
        base.insert(at, "mobile");
    }
    if desktop_signaled && !base.contains(&"desktop") {
        let at = if let Some(i) = base.iter().position(|x| *x == "mobile") {
            i + 1
        } else {
            base.iter()
                .position(|x| matches!(*x, "store" | "landing" | "reference"))
                .unwrap_or(base.len())
        };
        base.insert(at, "desktop");
    }
    if has_landing || explicit_part(s, "landing") {
        base.push("landing");
    }
    base.push("reference");
    for key in PART_KEYS {
        if explicit_part(s, key) && !base.contains(&key) {
            base.push(key);
        }
    }
    base.into_iter()
        .filter(|key| !part_false(s, key))
        .map(str::to_string)
        .collect()
}

pub fn detect_now(
    s: &Spec,
    dir: &Path,
    http: &dyn HttpGet,
    log: &mut dyn FnMut(&str),
) -> Detection {
    prime_detection(s, dir, http, log);
    detect(s, dir)
}

pub fn detect(s: &Spec, dir: &Path) -> Detection {
    let mut signals = Vec::<String>::new();
    let urls = landing_urls(s);
    let host = urls
        .first()
        .and_then(|u| Url::parse(u).ok())
        .and_then(|u| {
            u.host_str()
                .map(|h| h.trim_start_matches("www.").to_string())
        })
        .unwrap_or_default();
    let pages: Vec<(String, String)> = urls
        .iter()
        .map(|u| {
            let h = Url::parse(u)
                .ok()
                .and_then(|x| {
                    x.host_str()
                        .map(|y| y.trim_start_matches("www.").to_string())
                })
                .unwrap_or_default();
            let html = fs::read_to_string(landing_html_path(dir, u)).unwrap_or_default();
            (h, html)
        })
        .collect();
    let found: Vec<HtmlSignals> = pages
        .iter()
        .map(|(h, html)| html_signals(html, h))
        .collect();
    let id = own_id(s);
    let apple_kind = store_kind(s, dir, id.as_deref());
    let mut kind: Option<DetectionKind> = None;
    if apple_kind.as_deref() == Some("mac-software") {
        kind = Some(DetectionKind::Mac);
        signals.push("App Store lookup kind \"mac-software\"".into());
    } else if apple_kind.as_deref() == Some("software") {
        kind = Some(DetectionKind::Ios);
        signals.push("App Store lookup kind \"software\"".into());
    }
    let ios = found.iter().find_map(|x| x.ios.clone());
    let android = found.iter().find_map(|x| x.android.clone());
    let mac: Vec<String> = found.iter().flat_map(|x| x.mac.clone()).collect();
    let windows: Vec<String> = found.iter().flat_map(|x| x.windows.clone()).collect();
    let web: Vec<String> = found.iter().flat_map(|x| x.web.clone()).collect();
    let mobile_signaled = ios.is_some() || android.is_some();
    let desktop_signaled = !mac.is_empty() || !windows.is_empty();
    if kind.is_none() {
        if let Some(ios) = ios {
            kind = Some(DetectionKind::Ios);
            signals.push(ios);
        } else if let Some(android) = android {
            kind = Some(DetectionKind::Android);
            signals.push(android);
        } else if !mac.is_empty() && windows.is_empty() {
            kind = Some(DetectionKind::Mac);
            signals.push(mac[0].clone());
        } else if !mac.is_empty() || !windows.is_empty() {
            kind = Some(DetectionKind::Desktop);
            signals.push(if !mac.is_empty() {
                format!("Mac and Windows download links on {host}")
            } else {
                windows[0].clone()
            });
        } else if !web.is_empty() {
            kind = Some(DetectionKind::Web);
            signals.push(web[0].clone());
        }
    }
    if kind.is_none() && id.is_some() {
        kind = Some(DetectionKind::Ios);
        signals.push("App Store id present".into());
    }
    if kind.is_none()
        && (explicit_part(s, "mobile")
            || get(s, "screens")
                .and_then(Value::as_sequence)
                .map(|x| !x.is_empty())
                .unwrap_or(false))
    {
        kind = Some(DetectionKind::Ios);
        signals.push("mobile part answered".into());
    } else if kind.is_none() && explicit_part(s, "desktop") {
        kind = Some(DetectionKind::Desktop);
        signals.push("desktop part answered".into());
    } else if kind.is_none() && explicit_part(s, "web") {
        kind = Some(DetectionKind::Web);
        signals.push("web part answered".into());
    }
    if kind.is_none() && !urls.is_empty() {
        kind = Some(DetectionKind::Web);
        signals.push(format!(
            "landing page without app or download links on {host}"
        ));
    }
    if kind.is_none() {
        kind = Some(DetectionKind::Idea);
        signals.push("no store id or landing URL".into());
    }
    for signal in found.iter().flat_map(|x| {
        let mut all = vec![];
        if let Some(v) = &x.ios {
            all.push(v.clone());
        }
        if let Some(v) = &x.android {
            all.push(v.clone());
        }
        all.extend(x.mac.clone());
        all.extend(x.windows.clone());
        all.extend(x.web.clone());
        all
    }) {
        if !signals.contains(&signal) {
            signals.push(signal);
        }
    }
    let kind = kind.unwrap();
    let parts = select_parts(
        s,
        &kind,
        !urls.is_empty(),
        id.is_some(),
        mobile_signaled,
        desktop_signaled,
    );
    Detection {
        kind,
        signals,
        parts,
    }
}
