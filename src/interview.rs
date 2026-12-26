use crate::spec::{
    answered, get, http_url, missing, parse, parse_part, set, store_id, value_string, Spec,
    COMPETITOR_QUESTIONS, QUESTIONS,
};
use serde_norway::{Mapping, Value};

pub type Ask<'a> = dyn FnMut(&str) -> Option<String> + 'a;

fn put<F: FnMut(&Spec)>(
    s: &mut Spec,
    key: &str,
    q: &str,
    kind: Option<&str>,
    ask: &mut Ask<'_>,
    save: &mut F,
) {
    let mut prompt = q.to_string();
    let mut colour_reasked = false;
    while let Some(raw) = ask(&prompt) {
        if raw.trim().is_empty() {
            break;
        }
        let v = raw.trim();
        let mut p = if key.ends_with("app_store_id") && v != "-" {
            Value::String(store_id(v).unwrap_or_else(|| v.to_string()))
        } else if key.starts_with("parts.") {
            parse_part(key, v).unwrap_or(Value::Null)
        } else {
            parse(v, kind).unwrap_or(Value::Null)
        };
        if key == "url" || key.ends_with(".url") {
            if let Value::Sequence(xs) = &p {
                if xs.iter().any(|u| !http_url(&value_string(u))) {
                    p = Value::Null;
                }
            }
        }
        if p.is_null() {
            if key == "direction.colours" {
                if colour_reasked {
                    return;
                }
                colour_reasked = true;
            }
            prompt = format!("Could not read that. {q}");
            continue;
        }
        set(s, key, p);
        save(s);
        return;
    }
}

const STORE_CARDS_ASK: &str =
    "App Store header or search-card pictures? none, or header=x.png; Rival search=y.png";

fn store_card_kind(kind: &str) -> bool {
    matches!(kind, "header" | "search" | "phone")
}

fn store_cards_complete(s: &Spec) -> bool {
    if !answered(get(s, "app.store.cards")) {
        return false;
    }
    get(s, "competitors")
        .and_then(Value::as_sequence)
        .map(|cs| cs.iter().all(|c| answered(get(c, "store_cards"))))
        .unwrap_or(true)
}

fn store_cards_prompt(s: &Spec) -> String {
    let competitors = get(s, "competitors")
        .and_then(Value::as_sequence)
        .map(|cs| cs.len())
        .unwrap_or(0);
    let mut open = Vec::new();
    if !answered(get(s, "app.store.cards")) {
        open.push("app".to_string());
    }
    for i in 0..competitors {
        if !answered(get(s, &format!("competitors.{i}.store_cards"))) {
            let name = get(s, &format!("competitors.{i}.name"))
                .map(value_string)
                .filter(|x| !x.is_empty())
                .unwrap_or_else(|| format!("competitor {}", i + 1));
            open.push(name);
        }
    }
    if open.len() < competitors + 1 && !open.is_empty() {
        format!("{STORE_CARDS_ASK} (still open: {})", open.join(", "))
    } else {
        STORE_CARDS_ASK.to_string()
    }
}

fn card_owner(s: &Spec, owner: &str) -> Option<Option<usize>> {
    if matches!(owner.to_ascii_lowercase().as_str(), "app" | "own" | "me") {
        return Some(None);
    }
    get(s, "competitors")
        .and_then(Value::as_sequence)
        .and_then(|cs| {
            cs.iter().position(|c| {
                get(c, "name")
                    .map(value_string)
                    .is_some_and(|name| name.eq_ignore_ascii_case(owner))
            })
        })
        .map(Some)
}

fn split_card_key(key: &str) -> Option<(String, String)> {
    let key = key.trim();
    if store_card_kind(&key.to_ascii_lowercase()) {
        return Some(("app".into(), key.to_ascii_lowercase()));
    }
    for (at, c) in key.char_indices().rev() {
        if c != ' ' && c != '.' {
            continue;
        }
        let kind = key[at + c.len_utf8()..].trim().to_ascii_lowercase();
        if store_card_kind(&kind) {
            let owner = key[..at].trim();
            if !owner.is_empty() {
                return Some((owner.to_string(), kind));
            }
        }
    }
    None
}

struct StoreCardAnswer {
    owner: Option<usize>,
    kind: String,
    file: Option<String>,
}

fn parse_store_cards_answer(s: &Spec, raw: &str) -> Option<Vec<StoreCardAnswer>> {
    let mut out = Vec::new();
    for item in raw
        .split([';', '\n'])
        .map(str::trim)
        .filter(|x| !x.is_empty())
    {
        let at = item.find('=')?;
        if at == 0 {
            return None;
        }
        let (owner, kind) = split_card_key(&item[..at])?;
        let file = item[at + 1..].trim();
        if file.is_empty() {
            return None;
        }
        let file = if file == "-" || file.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(file.to_string())
        };
        out.push(StoreCardAnswer {
            owner: card_owner(s, &owner)?,
            kind,
            file,
        });
    }
    Some(out)
}

fn store_card_duplicate(s: &Spec, key: &str, kind: &str, file: &Value) -> bool {
    get(s, key).and_then(Value::as_sequence).is_some_and(|xs| {
        xs.iter().any(|x| {
            get(x, "kind").and_then(Value::as_str) == Some(kind) && get(x, "file") == Some(file)
        })
    })
}

fn write_missing_store_card_answers(s: &mut Spec) {
    if !answered(get(s, "app.store.cards")) {
        set(s, "app.store.cards", Value::Sequence(vec![]));
    }
    if let Some(count) = get(s, "competitors")
        .and_then(Value::as_sequence)
        .map(|cs| cs.len())
    {
        for i in 0..count {
            let key = format!("competitors.{i}.store_cards");
            if !answered(get(s, &key)) {
                set(s, &key, Value::Sequence(vec![]));
            }
        }
    }
}

fn ask_store_cards<F: FnMut(&Spec)>(s: &mut Spec, ask: &mut Ask<'_>, save: &mut F) {
    if store_cards_complete(s) {
        return;
    }
    let mut prompt = store_cards_prompt(s);
    while let Some(raw) = ask(&prompt) {
        let answer = raw.trim();
        if answer.is_empty() {
            return;
        }
        if answer == "-" || answer.eq_ignore_ascii_case("none") {
            write_missing_store_card_answers(s);
            save(s);
            return;
        }
        if let Some(entries) = parse_store_cards_answer(s, answer).filter(|xs| !xs.is_empty()) {
            for entry in entries {
                let key = match entry.owner {
                    None => "app.store.cards".to_string(),
                    Some(i) => format!("competitors.{i}.store_cards"),
                };
                let file = entry.file.map(Value::String).unwrap_or(Value::Null);
                if !store_card_duplicate(s, &key, &entry.kind, &file) {
                    push_mapping(
                        s,
                        &key,
                        &[("kind", Value::String(entry.kind)), ("file", file)],
                    );
                }
            }
            save(s);
            return;
        }
        prompt = format!("Could not read that. {}", store_cards_prompt(s));
    }
}

fn push_mapping(s: &mut Spec, key: &str, fields: &[(&str, Value)]) -> usize {
    if get(s, key).is_none() {
        set(s, key, Value::Sequence(vec![]));
    }
    let idx = get(s, key)
        .and_then(Value::as_sequence)
        .map(|x| x.len())
        .unwrap_or(0);
    let mut m = Mapping::new();
    for (k, v) in fields {
        m.insert(crate::spec::yaml_key(k), v.clone());
    }
    set(s, &format!("{key}.{idx}"), Value::Mapping(m));
    idx
}

fn add_competitors<F: FnMut(&Spec)>(s: &mut Spec, first: bool, ask: &mut Ask<'_>, save: &mut F) {
    let mut first = first;
    loop {
        let q = if first {
            "Competitor name (blank when done)"
        } else {
            "Another competitor? Name (blank: no)"
        };
        let Some(name) = ask(q)
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
        else {
            break;
        };
        if name == "-" {
            if get(s, "competitors").is_none() {
                set(s, "competitors", Value::Sequence(vec![]));
                save(s);
            }
            break;
        }
        first = true;
        let idx = push_mapping(s, "competitors", &[("name", Value::String(name.clone()))]);
        save(s);
        for cq in COMPETITOR_QUESTIONS {
            put(
                s,
                &format!("competitors.{idx}.{}", cq.key),
                &format!("{name}: {}", cq.ask),
                cq.kind,
                ask,
                save,
            );
        }
    }
}

fn add_screens<F: FnMut(&Spec)>(s: &mut Spec, first: bool, ask: &mut Ask<'_>, save: &mut F) {
    let mut first = first;
    loop {
        let q = if first {
            "App section for the design book, e.g. Onboarding (blank when done)"
        } else {
            "Another app section? Name (blank: no)"
        };
        let Some(section) = ask(q)
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
        else {
            break;
        };
        first = true;
        let idx = push_mapping(s, "screens", &[("section", Value::String(section.clone()))]);
        save(s);
        if let Some(raw) = ask(&format!(
            "{section}: board HTML files, a glob relative to appbook.yaml (blank: none yet)"
        )) {
            if !raw.trim().is_empty() {
                set(
                    s,
                    &format!("screens.{idx}.boards"),
                    Value::String(raw.trim().to_string()),
                );
                save(s);
            }
        }
        if ask(&format!("{section}: phone or web boards (blank: phone)"))
            .map(|x| x.trim().eq_ignore_ascii_case("web"))
            .unwrap_or(false)
        {
            set(
                s,
                &format!("screens.{idx}.size"),
                Value::String("web".into()),
            );
            save(s);
        }
    }
}

pub fn interview<F: FnMut(&Spec)>(
    s: &mut Spec,
    ask: &mut Ask<'_>,
    mut save: F,
    detected_parts: Option<&[String]>,
) {
    let todo = missing(s, detected_parts);
    let wants_mobile = detected_parts
        .map(|p| p.iter().any(|x| x == "mobile"))
        .unwrap_or(true);
    for key in todo.clone() {
        if let Some(q) = QUESTIONS.iter().find(|q| q.key == key) {
            put(s, q.key, q.ask, q.kind, ask, &mut save);
        } else if key == "competitors" {
            add_competitors(s, true, ask, &mut save);
        } else if key == "screens" {
            if get(s, "parts.mobile").is_none() && wants_mobile {
                add_screens(s, true, ask, &mut save);
            }
        } else if key.starts_with("competitors.") {
            let parts: Vec<&str> = key.split('.').collect();
            if parts.len() >= 3 {
                let idx = parts[1];
                let sub = parts[2..].join(".");
                if let Some(cq) = COMPETITOR_QUESTIONS.iter().find(|q| q.key == sub) {
                    let name = get(s, &format!("competitors.{idx}.name"))
                        .map(value_string)
                        .unwrap_or_default();
                    put(
                        s,
                        &key,
                        &format!("{name}: {}", cq.ask),
                        cq.kind,
                        ask,
                        &mut save,
                    );
                }
            }
        }
    }
    if !todo.iter().any(|x| x == "competitors") {
        add_competitors(s, false, ask, &mut save);
    }
    if !todo.iter().any(|x| x == "screens") && get(s, "parts.mobile").is_none() && wants_mobile {
        add_screens(s, false, ask, &mut save);
    }
    ask_store_cards(s, ask, &mut save);
}
