use crate::books::{reviews, store_dir, Review, StoreMeta};
use crate::detect::{cached_lookup, HttpGet};
use crate::spec::{countries, get, not_on_store, opt_string, slug, store_id, Spec};
use serde_norway::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

fn encode_query(x: &str) -> String {
    x.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
                c.to_string()
            } else if c == ' ' {
                "%20".to_string()
            } else {
                let mut buf = [0; 4];
                c.encode_utf8(&mut buf)
                    .bytes()
                    .map(|b| format!("%{b:02X}"))
                    .collect::<String>()
            }
        })
        .collect()
}

fn json(http: &dyn HttpGet, url: &str) -> Result<serde_json::Value, String> {
    let r = http.get(url)?;
    if !r.ok() {
        return Err(format!("{url}: HTTP {}", r.status));
    }
    serde_json::from_slice(&r.body).map_err(|e| format!("{url}: {e}"))
}

fn download(http: &dyn HttpGet, url: &str, to: &Path) -> Result<(), String> {
    let r = http.get(url)?;
    if !r.ok() {
        return Err(format!("{url}: HTTP {}", r.status));
    }
    fs::write(to, &r.body).map_err(|e| format!("{url}: {e}"))
}

fn jstr<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str())
}
fn jf64(v: &serde_json::Value, key: &str) -> Option<f64> {
    v.get(key).and_then(|x| x.as_f64())
}
fn ju64(v: &serde_json::Value, key: &str) -> Option<u64> {
    v.get(key).and_then(|x| x.as_u64())
}

fn cached_id(base: &Path, cc: &str) -> Option<String> {
    let text = fs::read_to_string(base.join(cc).join("meta.json")).ok()?;
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()?
        .get("id")?
        .as_str()
        .map(str::to_string)
}

fn ext_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut x| x.next_back())
                .map(str::to_string)
        })
        .and_then(|f| f.rsplit_once('.').map(|(_, e)| format!(".{e}")))
        .filter(|e| e.len() <= 6)
        .unwrap_or_else(|| ".jpg".into())
}

fn parse_reviews(v: &serde_json::Value) -> Vec<Review> {
    let raw = v
        .get("feed")
        .and_then(|f| f.get("entry"))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let entries = match raw {
        serde_json::Value::Array(xs) => xs,
        serde_json::Value::Object(_) => vec![raw],
        _ => vec![],
    };
    entries
        .iter()
        .filter(|x| x.get("im:rating").is_some())
        .take(50)
        .map(|x| Review {
            rating: x
                .get("im:rating")
                .and_then(|r| r.get("label"))
                .and_then(|l| l.as_str())
                .and_then(|n| n.parse::<u8>().ok())
                .unwrap_or(0),
            title: x
                .get("title")
                .and_then(|r| r.get("label"))
                .and_then(|l| l.as_str())
                .unwrap_or("")
                .into(),
            body: x
                .get("content")
                .and_then(|r| r.get("label"))
                .and_then(|l| l.as_str())
                .unwrap_or("")
                .into(),
            date: x
                .get("updated")
                .and_then(|r| r.get("label"))
                .and_then(|l| l.as_str())
                .unwrap_or("")
                .into(),
            version: x
                .get("im:version")
                .and_then(|r| r.get("label"))
                .and_then(|l| l.as_str())
                .unwrap_or("")
                .into(),
        })
        .collect()
}

pub fn fetch_store(
    s: &Spec,
    dir: &Path,
    http: &dyn HttpGet,
    refresh: bool,
    log: &mut dyn FnMut(&str),
) -> Vec<String> {
    let ccs = countries(s);
    let api = "https://itunes.apple.com";
    let mut apps: Vec<Value> = vec![];
    if get(s, "app.app_store_id").is_some() {
        let mut app = serde_norway::Mapping::new();
        app.insert(
            crate::spec::yaml_key("name"),
            get(s, "app.name")
                .cloned()
                .unwrap_or(Value::String("Your app".into())),
        );
        app.insert(
            crate::spec::yaml_key("app_store_id"),
            get(s, "app.app_store_id").cloned().unwrap(),
        );
        apps.push(Value::Mapping(app));
    }
    apps.extend(
        get(s, "competitors")
            .and_then(Value::as_sequence)
            .cloned()
            .unwrap_or_default(),
    );
    let mut failed = Vec::<String>::new();
    let mut by_slug = HashMap::<String, usize>::new();
    for c in apps.iter().filter(|c| !not_on_store(c)) {
        *by_slug
            .entry(slug(&opt_string(get(c, "name")).unwrap_or_default()))
            .or_insert(0) += 1;
    }
    for c in apps {
        if not_on_store(&c) {
            continue;
        }
        let name = opt_string(get(&c, "name")).unwrap_or_default();
        let sl = slug(&name);
        if sl.is_empty() {
            failed.push(format!(
                "{name}: the name needs a letter or digit to name its folder"
            ));
            continue;
        }
        if by_slug.get(&sl).copied().unwrap_or(0) > 1 {
            failed.push(format!(
                "{name}: another app has the same folder name, store/{sl}; rename one"
            ));
            continue;
        }
        let base = store_dir(dir).join(&sl);
        let raw = opt_string(get(&c, "app_store_id")).unwrap_or_default();
        let mut id = if raw.is_empty() {
            None
        } else {
            Some(store_id(&raw).unwrap_or(raw.clone()))
        };
        if id.is_none() {
            let search = format!(
                "{api}/search?term={}&entity=software&country={}&limit=5",
                encode_query(&name),
                ccs[0]
            );
            match json(http, &search) {
                Ok(v) => {
                    let results = v
                        .get("results")
                        .and_then(|x| x.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let hit = results.iter().find(|h| {
                        jstr(h, "trackName")
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(&name.to_lowercase())
                    });
                    if let Some(hit) = hit {
                        let got = hit
                            .get("trackId")
                            .and_then(|x| {
                                x.as_u64()
                                    .map(|n| n.to_string())
                                    .or_else(|| x.as_str().map(str::to_string))
                            })
                            .unwrap_or_default();
                        let seller = jstr(hit, "sellerName").unwrap_or("unknown seller");
                        let title = jstr(hit, "trackName").unwrap_or("");
                        let url = jstr(hit, "trackViewUrl")
                            .map(str::to_string)
                            .unwrap_or_else(|| {
                                format!("https://apps.apple.com/{}/app/id{}", ccs[0], got)
                            });
                        log(&format!("{name}: proposed App Store match \"{title}\" by {seller}, id {got}, {url}"));
                        let candidates = results
                            .iter()
                            .map(|h| {
                                let tid = h
                                    .get("trackId")
                                    .and_then(|x| {
                                        x.as_u64()
                                            .map(|n| n.to_string())
                                            .or_else(|| x.as_str().map(str::to_string))
                                    })
                                    .unwrap_or_default();
                                format!(
                                    "{tid} \"{}\" by {}",
                                    jstr(h, "trackName").unwrap_or(""),
                                    jstr(h, "sellerName").unwrap_or("unknown seller")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("; ");
                        log(&format!("{name}: candidates: {candidates}"));
                        id = Some(got);
                    } else {
                        failed.push(format!("{name}: no App Store app titled \"{name}\" in {}: set app_store_id by hand", ccs[0].to_uppercase()));
                        continue;
                    }
                }
                Err(e) => {
                    failed.push(format!("{name}: {e}"));
                    continue;
                }
            }
        }
        let Some(id) = id else { continue };
        let todo: Vec<String> = ccs
            .iter()
            .filter(|cc| refresh || cached_id(&base, cc).as_deref() != Some(id.as_str()))
            .cloned()
            .collect();
        let work: Vec<String> = ccs
            .iter()
            .filter(|cc| todo.contains(cc) || reviews(dir, &name, cc).is_none())
            .cloned()
            .collect();
        if work.is_empty() {
            continue;
        }
        for cc in work {
            let out = base.join(&cc);
            if todo.contains(&cc) {
                let lookup_result = if !refresh {
                    let (cached, result) = cached_lookup(dir, &id, &cc);
                    if cached {
                        result
                    } else {
                        None
                    }
                } else {
                    None
                };
                let mut lookup_error = None;
                let result = if let Some(r) = lookup_result {
                    Some(r)
                } else {
                    match json(http, &format!("{api}/lookup?id={id}&country={cc}")) {
                        Ok(v) => v
                            .get("results")
                            .and_then(|x| x.as_array())
                            .and_then(|a| a.first())
                            .cloned(),
                        Err(e) => {
                            lookup_error = Some(e);
                            None
                        }
                    }
                };
                let Some(r) = result else {
                    if let Some(e) = lookup_error {
                        failed.push(format!("{name}: {e}"));
                    } else {
                        failed.push(format!(
                            "{name}: id {id} is not in the {} store",
                            cc.to_uppercase()
                        ));
                    }
                    continue;
                };
                let _ = fs::remove_dir_all(&out);
                if fs::create_dir_all(&out).is_err() {
                    failed.push(format!("{name}: could not create {}", out.display()));
                    continue;
                }
                let shots: Vec<String> = r
                    .get("screenshotUrls")
                    .and_then(|x| x.as_array())
                    .map(|xs| {
                        xs.iter()
                            .filter_map(|u| u.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let names: Vec<String> = shots
                    .iter()
                    .enumerate()
                    .map(|(i, u)| format!("{:02}{}", i + 1, ext_of(u)))
                    .collect();
                let mut err = None;
                for (u, n) in shots.iter().zip(&names) {
                    if let Err(e) = download(http, u, &out.join(n)) {
                        err = Some(e);
                        break;
                    }
                }
                if err.is_none() {
                    if let Some(icon) = jstr(&r, "artworkUrl512") {
                        if let Err(e) = download(http, icon, &out.join("icon.jpg")) {
                            err = Some(e);
                        }
                    }
                }
                if let Some(e) = err {
                    failed.push(format!("{name}: {e}"));
                    continue;
                }
                let meta = StoreMeta {
                    id: r
                        .get("trackId")
                        .and_then(|x| {
                            x.as_u64()
                                .map(|n| n.to_string())
                                .or_else(|| x.as_str().map(str::to_string))
                        })
                        .unwrap_or_else(|| id.clone()),
                    name: jstr(&r, "trackName").unwrap_or("").into(),
                    seller: jstr(&r, "sellerName").map(str::to_string),
                    icon: jstr(&r, "artworkUrl512").map(|_| "icon.jpg".to_string()),
                    url: jstr(&r, "trackViewUrl").map(str::to_string),
                    price: jstr(&r, "formattedPrice").map(str::to_string),
                    rating: jf64(&r, "averageUserRating"),
                    ratings: ju64(&r, "userRatingCount"),
                    genre: jstr(&r, "primaryGenreName").map(str::to_string),
                    description: jstr(&r, "description").map(str::to_string),
                    kind: jstr(&r, "kind").map(str::to_string),
                    screenshots: names.clone(),
                };
                if fs::write(
                    out.join("meta.json"),
                    serde_json::to_string_pretty(&meta).unwrap_or_default(),
                )
                .is_ok()
                {
                    log(&format!(
                        "{}{}: {} screenshots",
                        name,
                        if ccs.len() > 1 {
                            format!(" ({})", cc.to_uppercase())
                        } else {
                            String::new()
                        },
                        names.len()
                    ));
                }
            }
            if todo.contains(&cc) || reviews(dir, &name, &cc).is_none() {
                let url =
                    format!("{api}/{cc}/rss/customerreviews/page=1/id={id}/sortby=mostrecent/json");
                match http.get(&url) {
                    Ok(r) if r.ok() => match serde_json::from_slice::<serde_json::Value>(&r.body) {
                        Ok(v) => {
                            let got = parse_reviews(&v);
                            if fs::write(
                                out.join("reviews.json"),
                                serde_json::to_string_pretty(&got).unwrap_or_default(),
                            )
                            .is_ok()
                            {
                                log(&format!(
                                    "{}{}: {} reviews",
                                    name,
                                    if ccs.len() > 1 {
                                        format!(" ({})", cc.to_uppercase())
                                    } else {
                                        String::new()
                                    },
                                    got.len()
                                ));
                            }
                        }
                        Err(e) => failed
                            .push(format!("{name}: reviews {}: {url}: {e}", cc.to_uppercase())),
                    },
                    Ok(r) => failed.push(format!(
                        "{name}: reviews {}: {url}: HTTP {}",
                        cc.to_uppercase(),
                        r.status
                    )),
                    Err(e) => failed.push(format!("{name}: reviews {}: {e}", cc.to_uppercase())),
                }
            }
        }
    }
    failed
}

#[allow(dead_code)]
fn unused(_: PathBuf, _: Vec<String>, _: HashMap<String, String>) {}
