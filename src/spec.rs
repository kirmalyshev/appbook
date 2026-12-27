use regex::Regex;
use serde_norway::{Mapping, Value};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;
use url::Url;

static STORE_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|id)(\d{6,})").unwrap());

pub type Spec = Value;

pub const SOURCE_KINDS: [&str; 5] = ["store", "screens", "creatives", "reviews", "pricing"];

#[derive(Clone, Copy, Debug)]
pub struct Question {
    pub key: &'static str,
    pub ask: &'static str,
    pub kind: Option<&'static str>,
}

pub const QUESTIONS: &[Question] = &[
    Question { key: "app.name", ask: "App name", kind: None },
    Question { key: "app.pitch", ask: "One line: what it does and for whom", kind: None },
    Question { key: "app.app_store_id", ask: "Your App Store id or URL, if it is live (- if not)", kind: None },
    Question { key: "market.category", ask: "App Store category (e.g. Health & Fitness)", kind: None },
    Question { key: "market.countries", ask: "Countries you sell in, ISO codes, first is primary (e.g. US GB DE)", kind: Some("codes") },
    Question { key: "market.locales", ask: "Languages you ship, first is the default (e.g. en de es-MX; - for one)", kind: Some("locales") },
    Question { key: "market.price_points", ask: "Your price points (e.g. $9.99/mo; $39.99/yr; 3-day trial)", kind: Some("list") },
    Question { key: "market.audience", ask: "Who buys it (age, situation, what they tried before)", kind: None },
    Question { key: "direction.mood", ask: "Visual mood in a few words (e.g. calm, editorial, warm off-white)", kind: None },
    Question { key: "direction.references", ask: "Visual references: URLs or image paths you want it to feel like, separated by ;", kind: Some("list") },
    Question { key: "direction.colours", ask: "Colours as hex, background first, accent last (e.g. #FFFFFF #171717 #404040)", kind: Some("colours") },
    Question { key: "direction.type", ask: "Typeface (e.g. Montserrat)", kind: None },
    Question { key: "direction.avoid", ask: "What to avoid (e.g. gradients; stock photos; gamification)", kind: Some("list") },
    Question { key: "parts.landing", ask: "Landing part: a shots glob, site=<folder>, or landing URLs, separated by ; (- skips the part)", kind: None },
    Question { key: "parts.mobile", ask: "Mobile app part: sections as Section=board glob, separated by ; (- skips the part)", kind: None },
    Question { key: "parts.web", ask: "Web application part: sections as Section=board glob, or map=<web-map.json> (- skips the part)", kind: None },
    Question { key: "parts.desktop", ask: "Desktop app part: sections as Section=board or image glob/URL, separated by ; (- skips the part)", kind: None },
    Question { key: "parts.store", ask: "Store part: frames glob or list with {locale}, e.g. appstore/{locale}/*.jpg; optional large/play follow in yaml (- skips the part)", kind: None },
    Question { key: "parts.reference", ask: "Reference part: yes if competitors' capture folders should be a pane (- skips the part)", kind: None },
    Question { key: "discovery", ask: "How the competitor list was found: search keywords, \"You might also like\", category top charts per country, names you had (separate with ;)", kind: Some("list") },
];

pub const COMPETITOR_QUESTIONS: &[Question] = &[
    Question { key: "app_store_id", ask: "App Store id or URL (blank: fetch prints a name-match proposal to confirm; - if not on the App Store)", kind: None },
    Question { key: "url", ask: "Public pages to capture for Reference: homepage, pricing, separated by ; (- for none)", kind: Some("list") },
    Question { key: "sources.store", ask: "Store: their App Store page per country in market.countries (URLs; separate with ;)", kind: Some("list") },
    Question { key: "sources.screens", ask: "Screens: where to find their screens, e.g. store screenshots, your captures, onboarding and paywall recordings and who records them (separate with ;)", kind: Some("list") },
    Question { key: "sources.creatives", ask: "Creatives: Meta Ad Library, TikTok Creative Center, Apple Ads, Google Ads Transparency, YouTube: the query or URL for them (separate with ;)", kind: Some("list") },
    Question { key: "sources.reviews", ask: "Reviews: App Store reviews per country, what to pull (complaints, praised features; separate with ;)", kind: Some("list") },
    Question { key: "sources.pricing", ask: "Pricing: store IAP list, paywall captures, web checkout (separate with ;)", kind: Some("list") },
    Question { key: "prices", ask: "Their prices you have seen (separate with ;)", kind: Some("list") },
    Question { key: "claims", ask: "What they claim (headline promises in store, ads, onboarding; separate with ;)", kind: Some("list") },
    Question { key: "captures", ask: "Folders of screenshots you captured, by app section (e.g. Onboarding=screens/x/onboarding; Paywall=screens/x/paywall)", kind: Some("pairs") },
];

pub fn yaml_key(k: &str) -> Value {
    Value::String(k.to_string())
}

pub fn get<'a>(o: &'a Value, key: &str) -> Option<&'a Value> {
    let mut cur = o;
    for k in key.split('.') {
        cur = match cur {
            Value::Mapping(m) => m.get(yaml_key(k))?,
            Value::Sequence(xs) => xs.get(k.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn set_path(cur: &mut Value, parts: &[&str], v: Value) {
    if parts.is_empty() {
        *cur = v;
        return;
    }
    let key = parts[0];
    if let Ok(index) = key.parse::<usize>() {
        if !cur.is_sequence() {
            *cur = Value::Sequence(Vec::new());
        }
        let seq = cur.as_sequence_mut().unwrap();
        while seq.len() <= index {
            seq.push(Value::Null);
        }
        if parts.len() == 1 {
            seq[index] = v;
        } else {
            if seq[index].is_null() {
                seq[index] = if parts[1].parse::<usize>().is_ok() {
                    Value::Sequence(Vec::new())
                } else {
                    Value::Mapping(Mapping::new())
                };
            }
            let next = &mut seq[index];
            set_path(next, &parts[1..], v);
        }
        return;
    }
    if !cur.is_mapping() {
        *cur = Value::Mapping(Mapping::new());
    }
    let map = cur.as_mapping_mut().unwrap();
    if parts.len() == 1 {
        map.insert(yaml_key(key), v);
    } else {
        let entry = map.entry(yaml_key(key)).or_insert_with(|| {
            if parts[1].parse::<usize>().is_ok() {
                Value::Sequence(Vec::new())
            } else {
                Value::Mapping(Mapping::new())
            }
        });
        set_path(entry, &parts[1..], v);
    }
}

pub fn set(o: &mut Value, key: &str, v: Value) {
    let parts: Vec<&str> = key.split('.').collect();
    set_path(o, &parts, v);
}

pub fn answered(v: Option<&Value>) -> bool {
    matches!(v, Some(x) if !x.is_null())
}

pub fn value_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => serde_norway::to_string(other)
            .unwrap_or_default()
            .trim()
            .to_string(),
    }
}

pub fn opt_string(v: Option<&Value>) -> Option<String> {
    v.filter(|x| !x.is_null()).map(value_string)
}

pub fn string_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Sequence(xs)) => xs.iter().map(value_string).collect(),
        Some(x) if !x.is_null() => vec![value_string(x)],
        _ => Vec::new(),
    }
}

pub fn mapping(v: Option<&Value>) -> Option<&Mapping> {
    v.and_then(Value::as_mapping)
}

pub fn missing(s: &Value, detected_parts: Option<&[String]>) -> Vec<String> {
    let part_keys = ["landing", "mobile", "web", "desktop", "store", "reference"];
    let skipped: Vec<&str> = detected_parts
        .map(|dp| {
            part_keys
                .iter()
                .copied()
                .filter(|p| !dp.iter().any(|x| x == p))
                .collect()
        })
        .unwrap_or_default();
    let mut out = Vec::new();
    for q in QUESTIONS {
        let is_skipped_part =
            q.key.starts_with("parts.") && skipped.contains(&q.key.split('.').nth(1).unwrap_or(""));
        if !answered(get(s, q.key)) && !is_skipped_part {
            out.push(q.key.to_string());
        }
    }
    let competitors = get(s, "competitors")
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default();
    if !matches!(get(s, "competitors"), Some(Value::Sequence(_))) {
        out.push("competitors".into());
    }
    for (i, c) in competitors.iter().enumerate() {
        let flat_sources = matches!(get(c, "sources"), Some(Value::Sequence(_)));
        for q in COMPETITOR_QUESTIONS {
            if flat_sources && q.key.starts_with("sources.") {
                continue;
            }
            if !answered(get(c, q.key)) {
                out.push(format!("competitors.{i}.{}", q.key));
            }
        }
    }
    let screens = get(s, "screens")
        .and_then(Value::as_sequence)
        .map(|x| !x.is_empty())
        .unwrap_or(false);
    let mobile_answered = answered(get(s, "parts.mobile"));
    let wants_mobile = detected_parts
        .map(|p| p.iter().any(|x| x == "mobile"))
        .unwrap_or(true);
    if !screens && !mobile_answered && wants_mobile {
        out.push("screens".into());
    }
    out
}

pub fn parse(raw: &str, kind: Option<&str>) -> Option<Value> {
    let v = raw.trim();
    if v == "-" {
        return Some(match kind {
            Some("pairs") => Value::Mapping(Mapping::new()),
            Some(_) => Value::Sequence(vec![]),
            None => Value::String(String::new()),
        });
    }
    if kind.is_none() {
        return Some(Value::String(v.to_string()));
    }
    let kind = kind.unwrap();
    let items: Vec<String> = if kind == "codes" || kind == "locales" || kind == "colours" {
        v.split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect()
    } else {
        v.split([';', '\n'])
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect()
    };
    match kind {
        "codes" => Some(Value::Sequence(
            items
                .into_iter()
                .map(|x| Value::String(x.to_uppercase()))
                .collect(),
        )),
        "locales" | "list" => Some(Value::Sequence(
            items.into_iter().map(Value::String).collect(),
        )),
        "colours" => {
            let valid = !items.is_empty()
                && items.iter().all(|x| {
                    x.strip_prefix('#')
                        .map(|hex| {
                            matches!(hex.len(), 3 | 6) && hex.chars().all(|c| c.is_ascii_hexdigit())
                        })
                        .unwrap_or(false)
                });
            valid.then(|| Value::Sequence(items.into_iter().map(Value::String).collect()))
        }
        "pairs" => {
            let mut map = Mapping::new();
            for item in items {
                let at = item.find('=')?;
                if at == 0 {
                    return None;
                }
                let k = item[..at].trim();
                let val = item[at + 1..].trim();
                if k.is_empty() || val.is_empty() {
                    return None;
                }
                map.insert(yaml_key(k), Value::String(val.to_string()));
            }
            Some(Value::Mapping(map))
        }
        _ => None,
    }
}

pub fn parse_part(key: &str, raw: &str) -> Option<Value> {
    let v = raw.trim();
    if v == "-" {
        return Some(Value::Bool(false));
    }
    let part = key.split('.').nth(1)?;
    if part == "landing" {
        let entries: Vec<&str> = v
            .split([';', '\n'])
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .collect();
        let is_site = |x: &&&str| x.get(..5).is_some_and(|y| y.eq_ignore_ascii_case("site="));
        let sites: Vec<&&str> = entries.iter().filter(|x| is_site(x)).collect();
        if sites.len() > 1 {
            return None;
        }
        if let Some(site) = sites.first() {
            let folder = site[5..].trim();
            let urls: Vec<&&str> = entries.iter().filter(|x| !is_site(x)).collect();
            if folder.is_empty() || !urls.iter().all(|u| http_url(u)) {
                return None;
            }
            let mut map = small_map(&[("site", Value::String(folder.to_string()))]);
            if urls.len() == 1 {
                map.insert(yaml_key("url"), Value::String(urls[0].to_string()));
            } else if urls.len() > 1 {
                map.insert(
                    yaml_key("url"),
                    Value::Sequence(urls.iter().map(|x| Value::String(x.to_string())).collect()),
                );
            }
            return Some(Value::Mapping(map));
        }
        if !entries.is_empty() && entries.iter().all(|u| http_url(u)) {
            return Some(if entries.len() == 1 {
                Value::Mapping(small_map(&[("url", Value::String(entries[0].to_string()))]))
            } else {
                Value::Mapping(small_map(&[(
                    "url",
                    Value::Sequence(
                        entries
                            .into_iter()
                            .map(|x| Value::String(x.to_string()))
                            .collect(),
                    ),
                )]))
            });
        }
        return Some(Value::Mapping(small_map(&[(
            "shots",
            Value::String(v.to_string()),
        )])));
    }
    if part == "store" {
        return Some(Value::Mapping(small_map(&[(
            "frames",
            Value::String(v.to_string()),
        )])));
    }
    if part == "reference" {
        return Some(Value::Mapping(Mapping::new()));
    }
    if part == "mobile" || part == "web" || part == "desktop" {
        let entries: Vec<&str> = v
            .split([';', '\n'])
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .collect();
        let mut out = Mapping::new();
        let mut sections = Vec::new();
        for x in entries {
            let at = x.find('=')?;
            if at == 0 {
                return None;
            }
            let k = x[..at].trim();
            let val = x[at + 1..].trim();
            if val.is_empty() {
                return None;
            }
            if part == "web" && k.eq_ignore_ascii_case("map") {
                out.insert(yaml_key("map"), Value::String(val.to_string()));
            } else {
                sections.push(Value::Mapping(small_map(&[
                    ("section", Value::String(k.to_string())),
                    ("boards", Value::String(val.to_string())),
                ])));
            }
        }
        if !sections.is_empty() {
            out.insert(yaml_key("sections"), Value::Sequence(sections));
        }
        return if out.is_empty() {
            None
        } else {
            Some(Value::Mapping(out))
        };
    }
    Some(Value::String(v.to_string()))
}

fn small_map(pairs: &[(&str, Value)]) -> Mapping {
    let mut m = Mapping::new();
    for (k, v) in pairs {
        m.insert(yaml_key(k), v.clone());
    }
    m
}

pub fn not_on_store(c: &Value) -> bool {
    get(c, "app_store_id")
        .map(|v| value_string(v).trim().is_empty())
        .unwrap_or(false)
}

pub fn http_url(v: &str) -> bool {
    Url::parse(v)
        .map(|u| u.scheme() == "http" || u.scheme() == "https")
        .unwrap_or(false)
}

pub fn store_id(v: &str) -> Option<String> {
    STORE_ID_RE
        .captures(v)?
        .get(1)
        .map(|m| m.as_str().to_string())
}

pub fn load(path: &Path) -> Value {
    fs::read_to_string(path)
        .ok()
        .and_then(|x| serde_norway::from_str::<Value>(&x).ok())
        .filter(|v| !v.is_null())
        .unwrap_or_else(|| Value::Mapping(Mapping::new()))
}

pub fn save(path: &Path, s: &Value) {
    let mut text = serde_norway::to_string(s).unwrap_or_else(|_| "{}\n".into());
    if !text.ends_with('\n') {
        text.push('\n');
    }
    let _ = fs::write(path, text);
}

pub fn countries(s: &Value) -> Vec<String> {
    let vals = string_list(get(s, "market.countries"));
    let vals = if vals.is_empty() {
        vec!["US".to_string()]
    } else {
        vals
    };
    let mut out = Vec::<String>::new();
    for c in vals {
        let c = c.to_lowercase();
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

pub fn slug(s: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in s.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(ch);
        } else {
            dash = true;
        }
    }
    out.trim_matches('-').to_string()
}
