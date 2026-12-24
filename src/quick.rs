use crate::detect::HttpGet;
use crate::spec::{answered, get, load, save, set, string_list};
use regex::Regex;
use serde_norway::{Mapping, Value};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use url::Url;

static TITLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap());
static META_TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<meta\s+[^>]*>").unwrap());
static META_ATTR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?is)([a-z0-9_:-]+)\s*=\s*("[^"]*"|'[^']*'|[^\s>]+)"#).unwrap());

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickInput {
    Url(String),
    Idea(String),
}

pub fn quick_input(arg: &str) -> Option<QuickInput> {
    if crate::spec::http_url(arg) {
        return Some(QuickInput::Url(arg.to_string()));
    }
    let path = Path::new(arg);
    if path.exists() || arg.ends_with(".yaml") || arg.ends_with(".yml") {
        return None;
    }
    let idea = arg.trim();
    if idea.is_empty() || idea.starts_with('-') {
        None
    } else {
        Some(QuickInput::Idea(idea.to_string()))
    }
}

fn clean_text(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode_title_entities(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&#38;", "&")
        .replace("&lt;", "<")
        .replace("&#60;", "<")
        .replace("&gt;", ">")
        .replace("&#62;", ">")
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

pub fn html_title(html: &str) -> Option<String> {
    let raw = TITLE_RE.captures(html)?.get(1)?.as_str();
    let title = clean_text(&decode_title_entities(raw));
    if title.is_empty() {
        None
    } else {
        Some(title)
    }
}

fn meta_content(html: &str, wanted: &str) -> Option<String> {
    for tag in META_TAG_RE.find_iter(html) {
        let mut key = None;
        let mut content = None;
        for attr in META_ATTR_RE.captures_iter(tag.as_str()) {
            let raw_value = attr.get(2)?.as_str();
            let unquoted = raw_value
                .strip_prefix('"')
                .and_then(|x| x.strip_suffix('"'))
                .or_else(|| {
                    raw_value
                        .strip_prefix('\'')
                        .and_then(|x| x.strip_suffix('\''))
                })
                .unwrap_or(raw_value);
            let value = clean_text(&decode_title_entities(unquoted));
            match attr.get(1)?.as_str().to_ascii_lowercase().as_str() {
                "name" | "property" => key = Some(value.to_ascii_lowercase()),
                "content" => content = Some(value),
                _ => {}
            }
        }
        if key.as_deref() == Some(wanted) {
            if let Some(content) = content.filter(|x| !x.is_empty()) {
                return Some(content);
            }
        }
    }
    None
}

fn title_brand(title: &str) -> Option<String> {
    const MAX_BRAND_CHARS: usize = 32;
    let delimiters = [" · ", " | ", " - ", " — "];
    let (at, delimiter) = delimiters
        .iter()
        .filter_map(|d| title.rfind(d).map(|at| (at, *d)))
        .max_by_key(|(at, _)| *at)?;
    let brand = clean_text(&title[at + delimiter.len()..]);
    if !brand.is_empty() && brand.chars().count() <= MAX_BRAND_CHARS {
        Some(brand)
    } else {
        None
    }
}

fn domain(raw: &str) -> String {
    let host = Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| raw.to_string());
    host.strip_prefix("www.").unwrap_or(&host).to_string()
}

fn url_page_name(http: &dyn HttpGet, raw: &str) -> String {
    if let Ok(r) = http.get(raw) {
        if r.ok() {
            let html = r.text();
            if let Some(name) = meta_content(&html, "og:site_name")
                .or_else(|| meta_content(&html, "application-name"))
                .or_else(|| html_title(&html).and_then(|title| title_brand(&title)))
            {
                return name;
            }
        }
    }
    domain(raw)
}

fn set_string_list(spec: &mut Value, key: &str, values: Vec<String>) {
    set(
        spec,
        key,
        Value::Sequence(values.into_iter().map(Value::String).collect()),
    );
}

fn put_if_absent(spec: &mut Value, key: &str, value: Value) {
    if !answered(get(spec, key)) {
        set(spec, key, value);
    }
}

pub fn seed(path: &Path, input: &QuickInput, http: &dyn HttpGet) -> Result<bool, String> {
    let creating = !path.exists();
    let mut spec = if creating {
        Value::Mapping(Mapping::new())
    } else {
        load(path)
    };
    let before = serde_norway::to_string(&spec).unwrap_or_default();
    match input {
        QuickInput::Url(raw) => {
            if creating {
                put_if_absent(
                    &mut spec,
                    "app.name",
                    Value::String(url_page_name(http, raw)),
                );
                set_string_list(&mut spec, "market.countries", vec!["US".into()]);
                set_string_list(&mut spec, "market.locales", vec!["en".into()]);
            }
            let mut urls = string_list(get(&spec, "parts.landing.url"));
            if !urls.iter().any(|u| u == raw) {
                urls.push(raw.clone());
                set_string_list(&mut spec, "parts.landing.url", urls);
            }
        }
        QuickInput::Idea(text) => {
            put_if_absent(&mut spec, "app.name", Value::String(text.clone()));
            put_if_absent(&mut spec, "app.pitch", Value::String(text.clone()));
        }
    }
    let after = serde_norway::to_string(&spec).unwrap_or_default();
    let changed = creating || before != after;
    if changed {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        save(path, &spec);
    }
    Ok(changed)
}

fn opener() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        return Some("open");
    }
    if cfg!(target_os = "linux") {
        let display = std::env::var_os("DISPLAY").is_some_and(|x| !x.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|x| !x.is_empty());
        if display {
            return Some("xdg-open");
        }
    }
    None
}

pub fn open_design(book: &Path, log: &mut dyn FnMut(&str)) {
    let design = book.join("design.html");
    if let Some(cmd) = opener() {
        match Command::new(cmd)
            .arg(&design)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => {
                log(&format!("opened {} with {cmd}", design.display()));
                return;
            }
            Err(e) => log(&format!("could not run {cmd}: {e}")),
        }
    } else {
        log("no graphical display detected");
    }
    log(&format!("open {} in your browser", design.display()));
}
