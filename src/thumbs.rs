use crate::books::{boards, book_dir, desktop_images, Board};
use crate::detect::HttpGet;
use crate::spec::{get, http_url, slug, string_list, Spec};
use base64::Engine;
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tungstenite::{connect, stream::MaybeTlsStream, Message, WebSocket};

const CHROME_VERSION: &str = "156.0.8078.4";
const MAX_DEVICE_HEIGHT: u32 = 16384;

fn mtime_ms(p: &Path) -> u128 {
    p.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|x| x.duration_since(UNIX_EPOCH).ok())
        .map(|x| x.as_millis())
        .unwrap_or(0)
}

pub fn stale(b: &Board, out: &Path) -> bool {
    let shot = mtime_ms(&out.join(&b.shot));
    if shot == 0 {
        return true;
    }
    let html = fs::read_to_string(&b.file).unwrap_or_default();
    let re = regex::Regex::new(r#"<link[^>]+href=["']?([^"'\s>?#]+\.css)"#).unwrap();
    let mut deps = vec![b.file.clone()];
    for cap in re.captures_iter(&html) {
        deps.push(
            b.file
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(cap.get(1).unwrap().as_str()),
        );
    }
    deps.iter().any(|f| mtime_ms(f) > shot)
}

fn chrome_platform() -> (&'static str, &'static str) {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    return ("linux64", "chrome-linux64/chrome");
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    return (
        "mac-x64",
        "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    );
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return (
        "mac-arm64",
        "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    );
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    return ("win64", "chrome-win64/chrome.exe");
    #[allow(unreachable_code)]
    ("linux64", "chrome-linux64/chrome")
}

fn pinned_chrome_in(cache_root: &Path) -> PathBuf {
    let (_, exe) = chrome_platform();
    cache_root
        .join("appbook")
        .join("chrome")
        .join(CHROME_VERSION)
        .join(exe)
}

pub fn pinned_chrome_path() -> PathBuf {
    pinned_chrome_in(&dirs::cache_dir().unwrap_or_else(|| PathBuf::from(".")))
}

fn ensure_chromium_in(
    cache_root: &Path,
    log: &mut dyn FnMut(&str),
    download: &dyn Fn(&str) -> Result<Vec<u8>, String>,
) -> Result<PathBuf, String> {
    let exe = pinned_chrome_in(cache_root);
    if exe.exists() {
        return Ok(exe);
    }
    let (platform, _) = chrome_platform();
    let url = format!("https://storage.googleapis.com/chrome-for-testing-public/{CHROME_VERSION}/{platform}/chrome-{platform}.zip");
    log(&format!(
        "Chromium not found: downloading Chrome for Testing {CHROME_VERSION} (one time, ~150 MB)"
    ));
    let bytes = download(&url)?;
    let root = cache_root
        .join("appbook")
        .join("chrome")
        .join(CHROME_VERSION);
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let tmp = root.join("chrome-download.zip");
    fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
    let file = fs::File::open(&tmp).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    zip.extract(root).map_err(|e| e.to_string())?;
    let _ = fs::remove_file(&tmp);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if exe.exists() {
            let _ = fs::set_permissions(&exe, fs::Permissions::from_mode(0o755));
        }
    }
    if exe.exists() {
        Ok(exe)
    } else {
        Err(format!(
            "downloaded Chromium did not contain {}",
            exe.display()
        ))
    }
}

pub fn ensure_chromium(log: &mut dyn FnMut(&str)) -> Result<PathBuf, String> {
    if let Ok(path) = std::env::var("APPBOOK_CHROME") {
        let p = PathBuf::from(path);
        if p.exists() {
            return Ok(p);
        }
    }
    let cache_root = dirs::cache_dir().unwrap_or_else(|| PathBuf::from("."));
    ensure_chromium_in(&cache_root, log, &|url| {
        reqwest::blocking::get(url)
            .map_err(|e| format!("could not download Chromium: {e}"))?
            .bytes()
            .map(|b| b.to_vec())
            .map_err(|e| format!("could not download Chromium: {e}"))
    })
}

struct CdpBrowser {
    child: Child,
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    browser_context: String,
    network_active: HashMap<String, usize>,
    network_activity: HashMap<String, Instant>,
    document_statuses: HashMap<String, HashMap<String, u16>>,
    document_frame: HashMap<String, String>,
}

impl CdpBrowser {
    fn launch(log: &mut dyn FnMut(&str)) -> Result<Self, String> {
        let chrome = ensure_chromium(log)?;
        let profile = std::env::temp_dir().join(format!(
            "appbook-chrome-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|x| x.as_millis())
                .unwrap_or(0)
        ));
        let mut child = Command::new(&chrome)
            .args([
                "--headless=new",
                "--disable-gpu",
                "--disable-checker-imaging",
                "--no-first-run",
                "--no-default-browser-check",
                "--remote-debugging-port=0",
                "--no-sandbox",
                &format!("--user-data-dir={}", profile.display()),
                "about:blank",
            ])
            .stderr(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .map_err(|e| format!("{}: {e}", chrome.display()))?;
        let stderr = child.stderr.take().ok_or("Chromium stderr was not piped")?;
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        let wsurl = loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => return Err("Chromium exited before exposing CDP".into()),
                Ok(_) => {
                    if let Some(at) = line.find("DevTools listening on ") {
                        let u = line[at + "DevTools listening on ".len()..]
                            .trim()
                            .to_string();
                        break u;
                    }
                }
                Err(e) => return Err(e.to_string()),
            }
            if Instant::now() > deadline {
                return Err("timed out waiting for Chromium CDP".into());
            }
        };
        let (mut ws, _) = connect(&wsurl).map_err(|e| format!("{wsurl}: {e}"))?;
        if let MaybeTlsStream::Plain(stream) = ws.get_mut() {
            // A page must never hang the whole run: treat half a minute without a CDP reply as that capture's failure.
            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        }
        let mut browser = Self {
            child,
            ws,
            next_id: 0,
            browser_context: String::new(),
            network_active: HashMap::new(),
            network_activity: HashMap::new(),
            document_statuses: HashMap::new(),
            document_frame: HashMap::new(),
        };
        browser.browser_context = browser
            .send(
                "Target.createBrowserContext",
                json!({"disposeOnDetach":true}),
                None,
            )
            .ok()
            .and_then(|r| {
                r.get("browserContextId")
                    .and_then(|x| x.as_str().map(str::to_string))
            })
            .unwrap_or_default();
        Ok(browser)
    }

    fn send(
        &mut self,
        method: &str,
        params: serde_json::Value,
        session: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            msg["sessionId"] = json!(session);
        }
        self.ws
            .send(Message::Text(msg.to_string().into()))
            .map_err(|e| e.to_string())?;
        loop {
            let read = self.ws.read().map_err(|e| e.to_string())?;
            if let Message::Text(text) = read {
                let v: serde_json::Value =
                    serde_json::from_str(&text).map_err(|e| e.to_string())?;
                if let (Some(method), Some(session)) = (
                    v.get("method").and_then(|x| x.as_str()),
                    v.get("sessionId").and_then(|x| x.as_str()),
                ) {
                    if method == "Network.requestWillBeSent" {
                        *self.network_active.entry(session.to_string()).or_insert(0) += 1;
                        self.network_activity
                            .insert(session.to_string(), Instant::now());
                    } else if method == "Network.responseReceived" {
                        let is_document = v
                            .get("params")
                            .and_then(|p| p.get("type"))
                            .and_then(|x| x.as_str())
                            == Some("Document");
                        if is_document {
                            if let (Some(frame), Some(status)) = (
                                v.get("params")
                                    .and_then(|p| p.get("frameId"))
                                    .and_then(|x| x.as_str()),
                                v.get("params")
                                    .and_then(|p| p.get("response"))
                                    .and_then(|r| r.get("status"))
                                    .and_then(|x| x.as_u64())
                                    .map(|x| x as u16),
                            ) {
                                self.document_statuses
                                    .entry(session.to_string())
                                    .or_default()
                                    .insert(frame.to_string(), status);
                            }
                        }
                    } else if method == "Network.loadingFinished"
                        || method == "Network.loadingFailed"
                    {
                        let n = self.network_active.entry(session.to_string()).or_insert(0);
                        *n = n.saturating_sub(1);
                        self.network_activity
                            .insert(session.to_string(), Instant::now());
                    }
                }
                if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                    if let Some(err) = v.get("error") {
                        return Err(format!(
                            "{method}: {}",
                            err.get("message")
                                .and_then(|x| x.as_str())
                                .unwrap_or("CDP error")
                        ));
                    }
                    return Ok(v.get("result").cloned().unwrap_or(json!({})));
                }
            }
        }
    }

    fn close_target(&mut self, target: &str) {
        let _ = self.send("Target.closeTarget", json!({"targetId": target}), None);
    }

    fn main_document_status(&self, session: &str) -> Option<u16> {
        let frame = self.document_frame.get(session)?;
        self.document_statuses.get(session)?.get(frame).copied()
    }
}

impl Drop for CdpBrowser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct PageSession {
    target: String,
    session: String,
}

fn open_page(
    browser: &mut CdpBrowser,
    url: &str,
    w: u32,
    h: u32,
    scale: u32,
) -> Result<PageSession, String> {
    let target = browser
        .send(
            "Target.createTarget",
            if browser.browser_context.is_empty() {
                json!({"url":"about:blank"})
            } else {
                json!({"url":"about:blank","browserContextId":browser.browser_context})
            },
            None,
        )?
        .get("targetId")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    let session = browser
        .send(
            "Target.attachToTarget",
            json!({"targetId":target,"flatten":true}),
            None,
        )?
        .get("sessionId")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    let p = PageSession { target, session };
    browser.send("Page.enable", json!({}), Some(&p.session))?;
    browser.send("Runtime.enable", json!({}), Some(&p.session))?;
    browser.send("Network.enable", json!({}), Some(&p.session))?;
    browser
        .network_activity
        .insert(p.session.clone(), Instant::now());
    browser
        .document_statuses
        .insert(p.session.clone(), HashMap::new());
    browser.send(
        "Emulation.setDeviceMetricsOverride",
        json!({"width":w,"height":h,"deviceScaleFactor":scale,"mobile":false}),
        Some(&p.session),
    )?;
    browser.send(
        "Emulation.setEmulatedMedia",
        json!({"features":[{"name":"prefers-reduced-motion","value":"reduce"}]}),
        Some(&p.session),
    )?;
    let nav = browser.send("Page.navigate", json!({"url":url}), Some(&p.session))?;
    if let Some(frame) = nav.get("frameId").and_then(|x| x.as_str()) {
        browser
            .document_frame
            .insert(p.session.clone(), frame.to_string());
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let v = browser
            .send(
                "Runtime.evaluate",
                json!({"expression":"document.readyState","returnByValue":true}),
                Some(&p.session),
            )
            .ok()
            .and_then(|r| {
                r.get("result")
                    .and_then(|x| x.get("value"))
                    .and_then(|x| x.as_str().map(str::to_string))
            })
            .unwrap_or_default();
        if v == "complete" || v == "interactive" {
            break;
        }
        if Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    let _ = browser.send(
        "Runtime.evaluate",
        json!({"expression":"document.fonts ? document.fonts.ready.then(()=>true) : true","awaitPromise":true,"returnByValue":true}),
        Some(&p.session),
    );
    Ok(p)
}

fn network_idle(browser: &mut CdpBrowser, session: &str) {
    let start = Instant::now();
    let timeout = Duration::from_secs(5);
    loop {
        let active = browser.network_active.get(session).copied().unwrap_or(0);
        let quiet_for = browser
            .network_activity
            .get(session)
            .map(|x| x.elapsed())
            .unwrap_or_else(|| start.elapsed());
        if active == 0 && quiet_for >= Duration::from_millis(500) {
            return;
        }
        if start.elapsed() >= timeout {
            return;
        }
        let _ = browser.send(
            "Runtime.evaluate",
            json!({"expression":"1","returnByValue":true}),
            Some(session),
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn eval_f64(browser: &mut CdpBrowser, session: &str, expression: &str) -> Result<f64, String> {
    Ok(browser
        .send(
            "Runtime.evaluate",
            json!({"expression":expression,"returnByValue":true}),
            Some(session),
        )?
        .get("result")
        .and_then(|x| x.get("value"))
        .and_then(|x| x.as_f64())
        .unwrap_or(0.0))
}

fn screenshot(
    browser: &mut CdpBrowser,
    session: &str,
    to: &Path,
    full_page: bool,
    clip: Option<(u32, u32)>,
) -> Result<(), String> {
    let mut params = json!({"format":"jpeg","quality":72,"captureBeyondViewport":full_page});
    if let Some((width, height)) = clip {
        params["clip"] = json!({"x":0,"y":0,"width":width,"height":height,"scale":1});
    }
    let data = browser
        .send("Page.captureScreenshot", params, Some(session))?
        .get("data")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| e.to_string())?;
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = to.with_extension("tmp");
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    fs::rename(&tmp, to).map_err(|e| e.to_string())?;
    Ok(())
}

fn capture_board(browser: &mut CdpBrowser, b: &Board, out: &Path) -> Result<(), String> {
    let url = url::Url::from_file_path(&b.file)
        .map_err(|_| format!("bad file URL {}", b.file.display()))?
        .to_string();
    let p = open_page(browser, &url, b.w, b.h, if b.w < 500 { 2 } else { 1 })?;
    let result = screenshot(browser, &p.session, &out.join(&b.shot), false, None);
    browser.close_target(&p.target);
    result
}

#[derive(Clone, Debug)]
pub struct LandingCapture {
    pub w: u32,
    pub h: u32,
    pub url: String,
    pub page: String,
    pub shot: PathBuf,
    pub competitor: Option<String>,
}

pub fn landing_page_name(raw: &str) -> String {
    crate::detect::page_name(raw)
}

fn captures_for(url: &str, _out: &Path, base: PathBuf) -> Vec<LandingCapture> {
    [(390, 844), (1280, 800)]
        .into_iter()
        .map(|(w, h)| LandingCapture {
            w,
            h,
            url: url.into(),
            page: landing_page_name(url),
            shot: base.join(format!("{}-{w}.jpg", landing_page_name(url))),
            competitor: None,
        })
        .collect()
}

pub fn landing_captures(landing: &serde_norway::Mapping, out: &Path) -> Vec<LandingCapture> {
    let mut urls = Vec::<String>::new();
    for u in string_list(landing.get(crate::spec::yaml_key("url"))) {
        if !urls.contains(&u) {
            urls.push(u);
        }
    }
    urls.into_iter()
        .flat_map(|u| captures_for(&u, out, out.join("shots").join("landing")))
        .collect()
}

pub fn reference_captures(s: &Spec, out: &Path) -> Vec<LandingCapture> {
    if matches!(
        get(s, "parts.reference"),
        Some(serde_norway::Value::Bool(false))
    ) {
        return vec![];
    }
    let mut outv = Vec::new();
    for c in get(s, "competitors")
        .and_then(serde_norway::Value::as_sequence)
        .cloned()
        .unwrap_or_default()
    {
        let name = crate::spec::opt_string(get(&c, "name")).unwrap_or_default();
        let mut urls = Vec::<String>::new();
        for u in string_list(get(&c, "url"))
            .into_iter()
            .filter(|u| http_url(u))
        {
            if !urls.contains(&u) {
                urls.push(u);
            }
        }
        for u in urls {
            for mut x in captures_for(
                &u,
                out,
                out.join("shots")
                    .join("reference")
                    .join(if slug(&name).is_empty() {
                        "competitor".into()
                    } else {
                        slug(&name)
                    }),
            ) {
                x.competitor = Some(name.clone());
                outv.push(x);
            }
        }
    }
    outv
}

fn capture_landing(
    browser: &mut CdpBrowser,
    x: &LandingCapture,
    log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let mut scale = if x.w < 500 { 2 } else { 1 };
    let mut last_err = None;
    for _ in 0..2 {
        let p = open_page(browser, &x.url, x.w, x.h, scale)?;
        // networkidle is intentionally bounded: long-poll pages must not hang a capture.
        network_idle(browser, &p.session);
        if x.competitor.is_some() {
            match browser.main_document_status(&p.session) {
                None => {
                    browser.close_target(&p.target);
                    return Err("no response".into());
                }
                Some(status) if !(200..300).contains(&status) => {
                    browser.close_target(&p.target);
                    return Err(format!("HTTP {status}"));
                }
                _ => {}
            }
        }
        let height = eval_f64(
            browser,
            &p.session,
            "Math.ceil(Math.max(document.documentElement.scrollHeight,document.documentElement.offsetHeight,document.body?document.body.scrollHeight:0,document.body?document.body.offsetHeight:0))",
        )
        .unwrap_or(x.h as f64) as u32;
        if height * scale > MAX_DEVICE_HEIGHT && scale > 1 {
            browser.close_target(&p.target);
            scale = 1;
            continue;
        }
        let cut = height * scale > MAX_DEVICE_HEIGHT;
        let full_height = height.max(x.h);
        let clip = Some((
            x.w,
            if cut {
                MAX_DEVICE_HEIGHT / scale
            } else {
                full_height
            },
        ));
        let result = screenshot(browser, &p.session, &x.shot, true, clip);
        browser.close_target(&p.target);
        if cut {
            log(&format!("{}: page is taller than {MAX_DEVICE_HEIGHT} device px; capture cut at {MAX_DEVICE_HEIGHT} px", x.url));
        }
        return result;
    }
    Err(last_err.take().unwrap_or_else(|| "capture failed".into()))
}

pub fn thumbs(s: &Spec, dir: &Path, log: &mut dyn FnMut(&str), http: &dyn HttpGet) -> Vec<String> {
    let out = book_dir(dir);
    let all = boards(s, dir);
    let todo: Vec<_> = all.iter().filter(|b| stale(b, &out)).cloned().collect();
    let wanted = {
        let mut v = vec![];
        if let Some(serde_norway::Value::Mapping(landing)) = get(s, "parts.landing") {
            v.extend(landing_captures(landing, &out));
        }
        v.extend(reference_captures(s, &out));
        v
    };
    let stamp = out.join("shots").join("landing").join(".fullpage-v2");
    let pages: Vec<_> = wanted
        .iter()
        .filter(|x| !stamp.exists() || !x.shot.exists())
        .cloned()
        .collect();
    let downloads: Vec<_> = desktop_images(s, dir, Some(&out))
        .into_iter()
        .filter(|x| x.remote.is_some() && !x.file.exists())
        .collect();
    log(&format!(
        "{} of {} captures to render",
        todo.len() + pages.len(),
        all.len() + wanted.len()
    ));
    if !downloads.is_empty() {
        log(&format!(
            "{} desktop image{} to download",
            downloads.len(),
            if downloads.len() == 1 { "" } else { "s" }
        ));
    }
    let mut failed = Vec::<String>::new();
    for x in downloads {
        let remote = x.remote.clone().unwrap_or_default();
        match http.get(&remote) {
            Ok(r) if r.ok() => {
                if let Some(parent) = x.file.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let tmp = x.file.with_extension("tmp");
                if fs::write(&tmp, r.body).is_ok() {
                    let _ = fs::rename(&tmp, &x.file);
                }
            }
            Ok(r) => log(&format!("desktop image {remote}: HTTP {}", r.status)),
            Err(e) => log(&format!(
                "desktop image {remote}: {}",
                e.replace(char::is_whitespace, " ")
            )),
        }
    }
    if todo.is_empty() && pages.is_empty() {
        return failed;
    }
    let mut browser = match CdpBrowser::launch(log) {
        Ok(b) => b,
        Err(e) => {
            failed.push(e);
            return failed;
        }
    };
    let mut landing_failed = Vec::<String>::new();
    let mut reference_logged = std::collections::HashSet::new();
    for x in &pages {
        let mut errs = Vec::new();
        for _ in 0..3 {
            match capture_landing(&mut browser, x, log) {
                Ok(()) => break,
                Err(e) => errs.push(e),
            }
            if errs.len() == 3 {
                break;
            }
        }
        if errs.len() == 3 {
            let line = format!(
                "{}{}: {}",
                x.competitor
                    .as_ref()
                    .map(|c| format!("{c}: "))
                    .unwrap_or_default(),
                x.url,
                errs.join(", then ")
            );
            if let Some(comp) = &x.competitor {
                if reference_logged.insert(format!("{comp}\0{}", x.url)) {
                    log(&line);
                }
            } else {
                landing_failed.push(line.clone());
                failed.push(line);
            }
        }
    }
    if !wanted.is_empty() && landing_failed.is_empty() {
        if let Some(parent) = stamp.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&stamp, "1");
    }
    for b in &todo {
        let mut errs = Vec::new();
        for _ in 0..3 {
            match capture_board(&mut browser, b, &out) {
                Ok(()) => break,
                Err(e) => errs.push(e),
            }
            if errs.len() == 3 {
                break;
            }
        }
        if errs.len() == 3 {
            failed.push(format!("{}: {}", b.file.display(), errs.join(", then ")));
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn chromium_install_downloads_unpacks_and_reuses_cache() {
        let cache = tempfile::tempdir().unwrap();
        let (_, exe_name) = chrome_platform();
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            use std::io::Write;
            let mut writer = zip::ZipWriter::new(&mut cursor);
            writer
                .start_file(
                    exe_name,
                    zip::write::SimpleFileOptions::default().unix_permissions(0o755),
                )
                .unwrap();
            writer.write_all(b"#!/bin/sh\nexit 0\n").unwrap();
            writer.finish().unwrap();
        }
        let zip = cursor.into_inner();
        let calls = Cell::new(0);
        let download = |url: &str| {
            calls.set(calls.get() + 1);
            assert!(url.contains("chrome-for-testing-public"));
            assert!(url.ends_with(".zip"));
            Ok(zip.clone())
        };
        let lines = RefCell::new(Vec::<String>::new());
        let exe = {
            let mut log = |l: &str| lines.borrow_mut().push(l.to_string());
            ensure_chromium_in(cache.path(), &mut log, &download).unwrap()
        };
        assert!(exe.exists());
        assert_eq!(fs::read_to_string(&exe).unwrap(), "#!/bin/sh\nexit 0\n");
        assert_eq!(calls.get(), 1);
        assert_eq!(lines.borrow().len(), 1);
        assert!(lines.borrow()[0].contains("downloading Chrome for Testing"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(fs::metadata(&exe).unwrap().permissions().mode() & 0o111, 0);
        }
        let again = {
            let mut log = |l: &str| lines.borrow_mut().push(l.to_string());
            ensure_chromium_in(cache.path(), &mut log, &download).unwrap()
        };
        assert_eq!(again, exe);
        assert_eq!(calls.get(), 1);
        assert_eq!(lines.borrow().len(), 1);
    }
}
