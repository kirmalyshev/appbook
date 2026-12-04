use crate::books::{book_dir, reviews, store_dir, store_meta, Review, StoreMeta};
use crate::detect::{cached_lookup, detect, landing_urls, DetectionKind, HttpGet};
use crate::spec::{
    countries, get, http_url, not_on_store, opt_string, slug, store_id, string_list, Spec,
};
use serde_norway::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) const SEARCH_ENTITIES: [&str; 2] = ["software", "macSoftware"];

pub(crate) fn encode_query(x: &str) -> String {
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

fn track_id(v: &serde_json::Value) -> String {
    v.get("trackId")
        .and_then(|x| {
            x.as_u64()
                .map(|n| n.to_string())
                .or_else(|| x.as_str().map(str::to_string))
        })
        .unwrap_or_default()
}

fn search_entities(s: &Spec, dir: &Path) -> [&'static str; 2] {
    if matches!(
        detect(s, dir).kind,
        DetectionKind::Mac | DetectionKind::Desktop
    ) {
        [SEARCH_ENTITIES[1], SEARCH_ENTITIES[0]]
    } else {
        SEARCH_ENTITIES
    }
}

fn collect_apps(s: &Spec) -> Vec<Value> {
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
    apps
}

fn slug_counts(apps: &[Value]) -> HashMap<String, usize> {
    let mut by_slug = HashMap::<String, usize>::new();
    for c in apps.iter().filter(|c| !not_on_store(c)) {
        *by_slug
            .entry(slug(&opt_string(get(c, "name")).unwrap_or_default()))
            .or_insert(0) += 1;
    }
    by_slug
}

fn build_store_meta(
    r: &serde_json::Value,
    fallback_id: &str,
    icon: Option<String>,
    screenshots: Vec<String>,
) -> StoreMeta {
    let tid = track_id(r);
    StoreMeta {
        id: if tid.is_empty() {
            fallback_id.to_string()
        } else {
            tid
        },
        name: jstr(r, "trackName").unwrap_or("").into(),
        seller: jstr(r, "sellerName").map(str::to_string),
        icon,
        url: jstr(r, "trackViewUrl").map(str::to_string),
        price: jstr(r, "formattedPrice").map(str::to_string),
        rating: jf64(r, "averageUserRating"),
        ratings: ju64(r, "userRatingCount"),
        genre: jstr(r, "primaryGenreName").map(str::to_string),
        description: jstr(r, "description").map(str::to_string),
        kind: jstr(r, "kind").map(str::to_string),
        screenshots,
        not_sold: None,
    }
}

fn not_sold_meta(id: &str) -> StoreMeta {
    StoreMeta {
        id: id.to_string(),
        name: String::new(),
        seller: None,
        icon: None,
        url: None,
        price: None,
        rating: None,
        ratings: None,
        genre: None,
        description: None,
        kind: None,
        screenshots: vec![],
        not_sold: Some(true),
    }
}

fn write_not_sold(out: &Path, id: &str) -> Result<(), String> {
    fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    fs::write(
        out.join("meta.json"),
        serde_json::to_string_pretty(&not_sold_meta(id)).unwrap_or_default(),
    )
    .map_err(|e| format!("{}: {e}", out.join("meta.json").display()))
}

fn known_not_sold(dir: &Path, name: &str, cc: &str) -> bool {
    store_meta(dir, name, cc)
        .map(|m| m.is_not_sold())
        .unwrap_or(false)
}

fn log_proposal(
    name: &str,
    cc: &str,
    hit: &serde_json::Value,
    results: &[serde_json::Value],
    is_mac: bool,
    log: &mut dyn FnMut(&str),
) -> String {
    let got = track_id(hit);
    let seller = jstr(hit, "sellerName").unwrap_or("unknown seller");
    let title = jstr(hit, "trackName").unwrap_or("");
    let url = jstr(hit, "trackViewUrl")
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://apps.apple.com/{cc}/app/id{got}"));
    let store_label = if is_mac { " (Mac App Store)" } else { "" };
    log(&format!(
        "{name}: proposed App Store match \"{title}\" by {seller}{store_label}, id {got}, {url}"
    ));
    let candidates = results
        .iter()
        .map(|h| {
            format!(
                "{} \"{}\" by {}",
                track_id(h),
                jstr(h, "trackName").unwrap_or(""),
                jstr(h, "sellerName").unwrap_or("unknown seller")
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    log(&format!("{name}: candidates: {candidates}"));
    got
}

fn search_store_match(
    http: &dyn HttpGet,
    api: &str,
    name: &str,
    cc: &str,
    entities: &[&str],
    log: &mut dyn FnMut(&str),
) -> Result<Option<String>, String> {
    let needle = name.to_lowercase();
    for &entity in entities {
        let search = format!(
            "{api}/search?term={}&entity={entity}&country={cc}&limit=5",
            encode_query(name)
        );
        let v = json(http, &search)?;
        let results = v
            .get("results")
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();
        let hit = results.iter().find(|h| {
            jstr(h, "trackName")
                .unwrap_or("")
                .to_lowercase()
                .contains(&needle)
        });
        if let Some(hit) = hit {
            let got = log_proposal(name, cc, hit, &results, entity == "macSoftware", log);
            return Ok(Some(got));
        }
    }
    Ok(None)
}

pub fn fetch_store(
    s: &Spec,
    dir: &Path,
    http: &dyn HttpGet,
    refresh: bool,
    log: &mut dyn FnMut(&str),
) -> Vec<String> {
    let ccs = countries(s);
    let entities = search_entities(s, dir);
    let api = "https://itunes.apple.com";
    let apps = collect_apps(s);
    let mut failed = Vec::<String>::new();
    let by_slug = slug_counts(&apps);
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
            match search_store_match(http, api, &name, &ccs[0], &entities, log) {
                Ok(Some(got)) => id = Some(got),
                Ok(None) => {
                    failed.push(format!(
                        "{name}: no App Store app titled \"{name}\" in {}: set app_store_id by hand",
                        ccs[0].to_uppercase()
                    ));
                    continue;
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
            .filter(|cc| {
                todo.contains(cc)
                    || (reviews(dir, &name, cc).is_none() && !known_not_sold(dir, &name, cc))
            })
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
                        let _ = fs::remove_dir_all(&out);
                        match write_not_sold(&out, &id) {
                            Ok(()) => log(&format!("{name}: not sold in {}", cc.to_uppercase())),
                            Err(e) => failed.push(format!("{name}: {e}")),
                        }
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
                let meta = build_store_meta(
                    &r,
                    &id,
                    jstr(&r, "artworkUrl512").map(|_| "icon.jpg".to_string()),
                    names.clone(),
                );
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
            if !known_not_sold(dir, &name, &cc)
                && (todo.contains(&cc) || reviews(dir, &name, &cc).is_none())
            {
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

fn read_json_file(path: &Path) -> Result<serde_json::Value, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn sorted_entries(dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let rd = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        out.push((name, entry.path()));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn find_entry<'a>(entries: &'a [(String, PathBuf)], lower_name: &str) -> Option<&'a Path> {
    entries
        .iter()
        .find(|(n, p)| p.is_file() && n.to_ascii_lowercase() == lower_name)
        .map(|(_, p)| p.as_path())
}

fn search_entries_for<'a>(entries: &'a [(String, PathBuf)], cc: &str) -> Vec<&'a Path> {
    let prefix = format!("search-{}-", cc.to_ascii_lowercase());
    entries
        .iter()
        .filter(|(n, p)| {
            let l = n.to_ascii_lowercase();
            p.is_file() && l.starts_with(&prefix) && l.ends_with(".json")
        })
        .map(|(_, p)| p.as_path())
        .collect()
}

fn import_search_match(
    entries: &[(String, PathBuf)],
    name: &str,
    cc: &str,
    prefer_mac: bool,
    log: &mut dyn FnMut(&str),
) -> Result<Option<(String, serde_json::Value)>, String> {
    let needle = name.to_lowercase();
    let mut batches: Vec<Vec<serde_json::Value>> = Vec::new();
    for path in search_entries_for(entries, cc) {
        let v = read_json_file(path)?;
        let results = v
            .get("results")
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();
        batches.push(results);
    }
    let find_in = |mac_only: bool| -> Option<(serde_json::Value, &[serde_json::Value])> {
        for results in &batches {
            if let Some(hit) = results.iter().find(|h| {
                let name_ok = jstr(h, "trackName")
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&needle);
                name_ok && (!mac_only || jstr(h, "kind") == Some("mac-software"))
            }) {
                return Some((hit.clone(), results.as_slice()));
            }
        }
        None
    };
    let found = if prefer_mac {
        find_in(true).or_else(|| find_in(false))
    } else {
        find_in(false)
    };
    if let Some((hit, results)) = found {
        let is_mac = jstr(&hit, "kind") == Some("mac-software");
        let got = log_proposal(name, cc, &hit, results, is_mac, log);
        return Ok(Some((got, hit)));
    }
    Ok(None)
}

fn lookup_in_search_files(
    entries: &[(String, PathBuf)],
    id: &str,
    cc: &str,
) -> Result<Option<serde_json::Value>, String> {
    for path in search_entries_for(entries, cc) {
        let v = read_json_file(path)?;
        if let Some(results) = v.get("results").and_then(|x| x.as_array()) {
            if let Some(hit) = results.iter().find(|h| track_id(h) == id) {
                return Ok(Some(hit.clone()));
            }
        }
    }
    Ok(None)
}

fn normalized_host(raw: &str) -> Option<String> {
    url::Url::parse(raw)
        .ok()?
        .host_str()
        .map(|h| {
            h.to_ascii_lowercase()
                .trim_start_matches("www.")
                .to_string()
        })
        .filter(|h| !h.is_empty())
}

fn copy_landing_images(from: &Path, to: &Path) -> Result<usize, String> {
    let entries = sorted_entries(from)?;
    let images: Vec<(String, PathBuf)> = entries
        .into_iter()
        .filter(|(_, p)| {
            p.is_file()
                && p.extension()
                    .and_then(|x| x.to_str())
                    .map(|x| {
                        matches!(
                            x.to_ascii_lowercase().as_str(),
                            "png" | "jpg" | "jpeg" | "webp"
                        )
                    })
                    .unwrap_or(false)
        })
        .collect();
    if images.is_empty() {
        return Ok(0);
    }
    fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for (fname, src) in &images {
        let dst = to.join(fname);
        fs::copy(src, &dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    }
    Ok(images.len())
}

fn import_landing_screenshots(
    s: &Spec,
    dir: &Path,
    entries: &[(String, PathBuf)],
    log: &mut dyn FnMut(&str),
) -> Vec<String> {
    let mut failed = Vec::new();
    let out = book_dir(dir);
    let app_name = opt_string(get(s, "app.name")).unwrap_or_else(|| "Your app".into());
    let app_hosts: Vec<String> = landing_urls(s)
        .iter()
        .filter_map(|u| normalized_host(u))
        .collect();
    let comp_targets: Vec<(String, String, Vec<String>)> = get(s, "competitors")
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|c| {
            let name = opt_string(get(&c, "name")).unwrap_or_default();
            let comp_slug = if slug(&name).is_empty() {
                "competitor".to_string()
            } else {
                slug(&name)
            };
            let hosts: Vec<String> = string_list(get(&c, "url"))
                .into_iter()
                .filter(|u| http_url(u))
                .filter_map(|u| normalized_host(&u))
                .collect();
            (name, comp_slug, hosts)
        })
        .collect();
    for (fname, path) in entries {
        if !path.is_dir() {
            continue;
        }
        let lower = fname.to_ascii_lowercase();
        let Some(raw_host) = lower.strip_prefix("landing-") else {
            continue;
        };
        let norm_host = raw_host.trim_start_matches("www.");
        if norm_host.is_empty() {
            continue;
        }
        if app_hosts.iter().any(|h| h == norm_host) {
            let dest = out.join("shots").join("landing");
            match copy_landing_images(path, &dest) {
                Ok(n) if n > 0 => {
                    log(&format!(
                        "{app_name}: imported {n} landing screenshots from {fname}"
                    ));
                }
                Ok(_) => {}
                Err(e) => failed.push(format!("{app_name}: {e}")),
            }
        }
        for (comp_name, comp_slug, hosts) in &comp_targets {
            if hosts.iter().any(|h| h == norm_host) {
                let dest = out.join("shots").join("reference").join(comp_slug);
                match copy_landing_images(path, &dest) {
                    Ok(n) if n > 0 => {
                        log(&format!(
                            "{comp_name}: imported {n} landing screenshots from {fname}"
                        ));
                    }
                    Ok(_) => {}
                    Err(e) => failed.push(format!("{comp_name}: {e}")),
                }
            }
        }
    }
    failed
}

pub fn import_store(
    s: &Spec,
    dir: &Path,
    import_dir: &Path,
    refresh: bool,
    log: &mut dyn FnMut(&str),
) -> Vec<String> {
    if !import_dir.is_dir() {
        return vec![format!(
            "{}: no such import directory",
            import_dir.display()
        )];
    }
    let entries = match sorted_entries(import_dir) {
        Ok(x) => x,
        Err(e) => return vec![e],
    };
    let ccs = countries(s);
    let prefer_mac = matches!(
        detect(s, dir).kind,
        DetectionKind::Mac | DetectionKind::Desktop
    );
    let apps = collect_apps(s);
    let by_slug = slug_counts(&apps);
    let mut failed = Vec::<String>::new();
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
            Some(store_id(&raw).unwrap_or(raw))
        };
        let mut search_fallback: Option<serde_json::Value> = None;
        if id.is_none() {
            match import_search_match(&entries, &name, &ccs[0], prefer_mac, log) {
                Ok(Some((got, hit))) => {
                    id = Some(got);
                    search_fallback = Some(hit);
                }
                Ok(None) => {
                    failed.push(format!(
                        "{name}: no App Store app titled \"{name}\" in {}: set app_store_id by hand",
                        ccs[0].to_uppercase()
                    ));
                    continue;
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
            .filter(|cc| {
                todo.contains(cc)
                    || (reviews(dir, &name, cc).is_none() && !known_not_sold(dir, &name, cc))
            })
            .cloned()
            .collect();
        if work.is_empty() {
            continue;
        }
        for cc in work {
            let out = base.join(&cc);
            let cc_tag = if ccs.len() > 1 {
                format!(" ({})", cc.to_uppercase())
            } else {
                String::new()
            };
            if todo.contains(&cc) {
                let lookup_name = format!("lookup-{id}-{}.json", cc.to_ascii_lowercase());
                let mut empty_lookup = false;
                let result = if let Some(path) = find_entry(&entries, &lookup_name) {
                    match read_json_file(path) {
                        Ok(v) => {
                            let results = v.get("results").and_then(|x| x.as_array());
                            empty_lookup = results.map(|a| a.is_empty()).unwrap_or(false);
                            results.and_then(|a| a.first()).cloned()
                        }
                        Err(e) => {
                            failed.push(format!("{name}: {e}"));
                            continue;
                        }
                    }
                } else if let Some(hit) = search_fallback.as_ref().filter(|_| cc == ccs[0]) {
                    Some(hit.clone())
                } else {
                    match lookup_in_search_files(&entries, &id, &cc) {
                        Ok(x) => x,
                        Err(e) => {
                            failed.push(format!("{name}: {e}"));
                            continue;
                        }
                    }
                };
                let Some(r) = result else {
                    if empty_lookup {
                        let _ = fs::remove_dir_all(&out);
                        match write_not_sold(&out, &id) {
                            Ok(()) => log(&format!("{name}: not sold in {}", cc.to_uppercase())),
                            Err(e) => failed.push(format!("{name}: {e}")),
                        }
                    } else {
                        failed.push(format!(
                            "{name}: id {id} is not in the {} import (missing {lookup_name})",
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
                let mut missing_imgs: Vec<String> = Vec::new();
                if let Some(icon) = jstr(&r, "artworkUrl512") {
                    missing_imgs.push(icon.to_string());
                }
                if let Some(xs) = r.get("screenshotUrls").and_then(|x| x.as_array()) {
                    for u in xs.iter().filter_map(|u| u.as_str()) {
                        missing_imgs.push(u.to_string());
                    }
                }
                let meta = build_store_meta(&r, &id, None, vec![]);
                if fs::write(
                    out.join("meta.json"),
                    serde_json::to_string_pretty(&meta).unwrap_or_default(),
                )
                .is_ok()
                {
                    if missing_imgs.is_empty() {
                        log(&format!("{name}{cc_tag}: imported store metadata"));
                    } else {
                        log(&format!(
                            "{name}{cc_tag}: imported store metadata (missing {} un-downloaded image URLs: {})",
                            missing_imgs.len(),
                            missing_imgs.join(", ")
                        ));
                    }
                }
            }
            if !known_not_sold(dir, &name, &cc)
                && (todo.contains(&cc) || reviews(dir, &name, &cc).is_none())
            {
                let reviews_name = format!("reviews-{id}-{}.json", cc.to_ascii_lowercase());
                if let Some(path) = find_entry(&entries, &reviews_name) {
                    match read_json_file(path) {
                        Ok(v) => {
                            let got = parse_reviews(&v);
                            if fs::create_dir_all(&out).is_ok()
                                && fs::write(
                                    out.join("reviews.json"),
                                    serde_json::to_string_pretty(&got).unwrap_or_default(),
                                )
                                .is_ok()
                            {
                                log(&format!("{name}{cc_tag}: {} reviews", got.len()));
                            }
                        }
                        Err(e) => {
                            failed.push(format!("{name}: reviews {}: {e}", cc.to_uppercase()))
                        }
                    }
                }
            }
        }
    }
    failed.extend(import_landing_screenshots(s, dir, &entries, log));
    failed
}

#[allow(dead_code)]
fn unused(_: PathBuf, _: Vec<String>, _: HashMap<String, String>) {}
