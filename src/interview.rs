use crate::spec::{
    get, http_url, missing, parse, parse_part, set, store_id, value_string, Spec,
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
}
