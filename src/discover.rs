use crate::books::store_meta;
use crate::detect::HttpGet;
use crate::spec::{countries, get, opt_string, store_id, string_list, value_string, Spec};
use crate::store::{encode_query, SEARCH_ENTITIES};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const CHARTS: [&str; 2] = ["top-free", "top-paid"];
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "app", "apps", "are", "best", "easy", "for", "from", "in", "into", "it",
    "made", "make", "new", "of", "on", "or", "simple", "that", "the", "this", "to", "using", "way",
    "with", "you", "your", "yours", "by", "is", "all",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveryCandidate {
    pub id: String,
    pub title: String,
    pub seller: String,
    pub hits: usize,
    pub total: usize,
    pub countries: Vec<String>,
    pub ratings: u64,
}

#[derive(Default)]
struct Aggregate {
    title: String,
    seller: String,
    hit_pairs: HashSet<(String, String)>,
    countries: HashSet<String>,
    ratings: u64,
}

fn clean_term(x: &str) -> String {
    x.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clean_terms(xs: Vec<String>) -> Vec<String> {
    let mut out = Vec::<String>::new();
    for x in xs {
        let x = clean_term(&x);
        if x.len() >= 2 && !out.iter().any(|y| y.eq_ignore_ascii_case(&x)) {
            out.push(x);
        }
    }
    out
}

fn words(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::<String>::new();
    let mut cur = String::new();
    for (i, ch) in chars.iter().enumerate() {
        if ch.is_alphanumeric() {
            let previous = cur.chars().last();
            let next_is_lower = chars
                .get(i + 1)
                .map(|next| next.is_lowercase())
                .unwrap_or(false);
            let camel_boundary = ch.is_uppercase()
                && next_is_lower
                && previous
                    .map(|last| last.is_lowercase() || last.is_uppercase())
                    .unwrap_or(false);
            if camel_boundary {
                out.push(cur.clone());
                cur.clear();
            }
            cur.extend(ch.to_lowercase());
        } else if !cur.is_empty() {
            out.push(cur.clone());
            cur.clear();
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn significant(word: &str) -> bool {
    word.chars().count() >= 3 && !STOPWORDS.contains(&word)
}

fn text_keywords(source: &str) -> Vec<String> {
    let all = words(source);
    let meaningful: Vec<(usize, String)> = all
        .iter()
        .cloned()
        .enumerate()
        .filter(|(_, word)| significant(word))
        .collect();
    let mut out = Vec::<String>::new();
    for pair in meaningful.windows(2) {
        if pair[1].0 == pair[0].0 + 1 {
            out.push(format!("{} {}", pair[0].1, pair[1].1));
        }
    }
    if out.is_empty() {
        out.extend(meaningful.iter().map(|(_, word)| word.clone()));
    }
    if out.is_empty() {
        out.push(clean_term(&source.to_lowercase()));
    }
    clean_terms(out)
}

fn derive_keywords(name: &str, pitch: &str) -> Vec<String> {
    let mut out = text_keywords(pitch);
    out.extend(text_keywords(name));
    clean_terms(out).into_iter().take(5).collect()
}

pub fn keywords(s: &Spec) -> Vec<String> {
    let explicit = clean_terms(string_list(get(s, "app.keywords")));
    if !explicit.is_empty() {
        return explicit;
    }
    derive_keywords(
        &opt_string(get(s, "app.name")).unwrap_or_default(),
        &opt_string(get(s, "app.pitch")).unwrap_or_default(),
    )
}

fn norm(x: &str) -> String {
    clean_term(&x.to_lowercase())
}

fn json_text(v: &serde_json::Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| v.get(key).and_then(|x| x.as_str()))
        .unwrap_or("")
        .to_string()
}

fn json_id(v: &serde_json::Value) -> String {
    for key in ["trackId", "id"] {
        if let Some(x) = v.get(key) {
            if let Some(n) = x.as_u64() {
                return n.to_string();
            }
            if let Some(s) = x.as_str() {
                return s.to_string();
            }
        }
    }
    String::new()
}

fn json_u64(v: &serde_json::Value, key: &str) -> u64 {
    v.get(key).and_then(|x| x.as_u64()).unwrap_or(0)
}

fn excluded(id: &str, title: &str, own_id: Option<&str>, own_name: &str) -> bool {
    own_id == Some(id) || (!own_name.is_empty() && norm(title) == own_name)
}

#[derive(Clone, Copy)]
struct OwnApp<'a> {
    id: Option<&'a str>,
    name: &'a str,
}

struct FoundCandidate {
    id: String,
    title: String,
    seller: String,
    ratings: u64,
    country: String,
    hit: Option<(String, String)>,
}

struct SearchRequest {
    keyword: String,
    country: String,
    url: String,
}

struct ChartRequest {
    country: String,
    url: String,
}

fn response_json(
    url: &str,
    result: Result<crate::detect::HttpResponse, String>,
) -> Result<serde_json::Value, String> {
    let r = result?;
    if !r.ok() {
        return Err(format!("{url}: HTTP {}", r.status));
    }
    serde_json::from_slice(&r.body).map_err(|e| format!("{url}: {e}"))
}

fn add_candidate(all: &mut HashMap<String, Aggregate>, found: FoundCandidate, own: OwnApp<'_>) {
    if found.id.len() < 3
        || found.title.is_empty()
        || excluded(&found.id, &found.title, own.id, own.name)
    {
        return;
    }
    let entry = all.entry(found.id).or_default();
    if entry.title.is_empty() {
        entry.title = found.title;
    }
    if entry.seller.is_empty() {
        entry.seller = found.seller;
    }
    entry.ratings = entry.ratings.max(found.ratings);
    entry.countries.insert(found.country);
    if let Some(pair) = found.hit {
        entry.hit_pairs.insert(pair);
    }
}

fn app_genres(s: &Spec, dir: &Path) -> Vec<String> {
    let mut out = Vec::<String>::new();
    if let Some(category) = opt_string(get(s, "market.category")) {
        out.push(norm(&category));
    }
    let cc = countries(s)[0].clone();
    let name = opt_string(get(s, "app.name")).unwrap_or_else(|| "Your app".into());
    if let Some(genre) = store_meta(dir, &name, &cc).and_then(|meta| meta.genre) {
        out.push(norm(&genre));
    }
    out.retain(|x| !x.is_empty());
    out.dedup();
    out
}

fn genre_matches(entry: &serde_json::Value, genres: &[String]) -> bool {
    entry
        .get("genres")
        .and_then(|x| x.as_array())
        .map(|xs| {
            xs.iter().any(|genre| {
                genre
                    .get("name")
                    .and_then(|x| x.as_str())
                    .map(|name| genres.iter().any(|want| *want == norm(name)))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

pub fn discover(
    s: &Spec,
    dir: &Path,
    http: &dyn HttpGet,
) -> (Vec<DiscoveryCandidate>, Vec<String>) {
    let keywords = keywords(s);
    let ccs = countries(s);
    let total = keywords.len() * ccs.len();
    let raw_own_id = get(s, "app.app_store_id")
        .map(value_string)
        .unwrap_or_default();
    let own_id = if raw_own_id.trim().is_empty() {
        None
    } else {
        Some(store_id(&raw_own_id).unwrap_or(raw_own_id))
    };
    let own_name = norm(&opt_string(get(s, "app.name")).unwrap_or_default());
    let mut all = HashMap::<String, Aggregate>::new();
    let mut failed = Vec::<String>::new();

    let mut searches = Vec::new();
    for keyword in &keywords {
        for cc in &ccs {
            for entity in SEARCH_ENTITIES {
                searches.push(SearchRequest {
                    keyword: keyword.clone(),
                    country: cc.clone(),
                    url: format!(
                        "https://itunes.apple.com/search?term={}&entity={entity}&country={cc}&limit=25",
                        encode_query(keyword)
                    ),
                });
            }
        }
    }
    let urls: Vec<String> = searches.iter().map(|x| x.url.clone()).collect();
    let mut responses: HashMap<_, _> = http.get_many(&urls).into_iter().collect();
    for request in searches {
        let Some(result) = responses.remove(&request.url) else {
            failed.push(format!("{}: no response", request.url));
            continue;
        };
        match response_json(&request.url, result) {
            Ok(v) => {
                for result in v
                    .get("results")
                    .and_then(|x| x.as_array())
                    .cloned()
                    .unwrap_or_default()
                {
                    add_candidate(
                        &mut all,
                        FoundCandidate {
                            id: json_id(&result),
                            title: json_text(&result, &["trackName", "name"]),
                            seller: json_text(&result, &["sellerName", "artistName"]),
                            ratings: json_u64(&result, "userRatingCount"),
                            country: request.country.clone(),
                            hit: Some((request.keyword.clone(), request.country.clone())),
                        },
                        OwnApp {
                            id: own_id.as_deref(),
                            name: &own_name,
                        },
                    );
                }
            }
            Err(e) => failed.push(e),
        }
    }

    let genres = app_genres(s, dir);
    if !genres.is_empty() {
        let mut charts = Vec::new();
        for cc in &ccs {
            for chart in CHARTS {
                charts.push(ChartRequest {
                    country: cc.clone(),
                    url: format!(
                        "https://rss.applemarketingtools.com/api/v2/{cc}/apps/{chart}/50/apps.json"
                    ),
                });
            }
        }
        let urls: Vec<String> = charts.iter().map(|x| x.url.clone()).collect();
        let mut responses: HashMap<_, _> = http.get_many(&urls).into_iter().collect();
        for request in charts {
            let Some(result) = responses.remove(&request.url) else {
                failed.push(format!("{}: no response", request.url));
                continue;
            };
            match response_json(&request.url, result) {
                Ok(v) => {
                    for entry in v
                        .get("feed")
                        .and_then(|x| x.get("results"))
                        .and_then(|x| x.as_array())
                        .cloned()
                        .unwrap_or_default()
                    {
                        if genre_matches(&entry, &genres) {
                            add_candidate(
                                &mut all,
                                FoundCandidate {
                                    id: json_id(&entry),
                                    title: json_text(&entry, &["name", "trackName"]),
                                    seller: json_text(&entry, &["artistName", "sellerName"]),
                                    ratings: json_u64(&entry, "userRatingCount"),
                                    country: request.country.clone(),
                                    hit: None,
                                },
                                OwnApp {
                                    id: own_id.as_deref(),
                                    name: &own_name,
                                },
                            );
                        }
                    }
                }
                Err(e) => failed.push(e),
            }
        }
    }

    let mut out: Vec<DiscoveryCandidate> = all
        .into_iter()
        .map(|(id, x)| {
            let mut countries: Vec<String> =
                x.countries.iter().map(|cc| cc.to_uppercase()).collect();
            countries.sort();
            DiscoveryCandidate {
                id,
                title: x.title,
                seller: if x.seller.is_empty() {
                    "unknown seller".into()
                } else {
                    x.seller
                },
                hits: x.hit_pairs.len(),
                total,
                countries,
                ratings: x.ratings,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.hits
            .cmp(&a.hits)
            .then_with(|| b.ratings.cmp(&a.ratings))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    out.truncate(10);
    (out, failed)
}

pub fn format_candidate(c: &DiscoveryCandidate) -> String {
    format!(
        "candidate {} {} by {} — hits {}/{}, countries {}, ratings {}",
        c.id,
        c.title,
        c.seller,
        c.hits,
        c.total,
        c.countries.join(", "),
        c.ratings
    )
}
