use crate::books::build;
use crate::detect::{detect_now, HttpGet, ReqwestGet};
use crate::interview::interview;
use crate::spec::{load, missing, save};
use crate::store::fetch_store;
use crate::thumbs::thumbs;
use std::path::Path;
use std::time::Instant;

pub fn run_with(
    path: &Path,
    ask: &mut dyn FnMut(&str) -> Option<String>,
    http: &dyn HttpGet,
    log: &mut dyn FnMut(&str),
) -> Vec<String> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut spec = load(path);
    let mut quiet = |_: &str| {};
    let mut detection = detect_now(&spec, dir, http, &mut quiet);
    if !missing(&spec, Some(&detection.parts)).is_empty() {
        interview(&mut spec, ask, |s| save(path, s), Some(&detection.parts));
        let left = missing(&spec, Some(&detection.parts)).len();
        if left > 0 {
            log(&format!(
                "{left} answers still missing; run appbook again to give them"
            ));
        }
    }
    detection = detect_now(&spec, dir, http, &mut quiet);
    log(&format!(
        "kind: {}{}; parts: {}",
        detection.kind.as_str(),
        detection
            .signals
            .first()
            .map(|s| format!(" ({s})"))
            .unwrap_or_default(),
        detection.parts.join(", ")
    ));
    let mut failed = Vec::<String>::new();
    let t = Instant::now();
    log("fetching App Store listings");
    failed.extend(fetch_store(&spec, dir, http, false, log));
    log(&format!("  ({} ms)", t.elapsed().as_millis()));
    let t = Instant::now();
    log("capturing boards");
    failed.extend(thumbs(&spec, dir, log, http));
    log(&format!("  ({} ms)", t.elapsed().as_millis()));
    let t = Instant::now();
    log("building the books");
    let out = build(&spec, dir);
    log(&format!("  ({} ms)", t.elapsed().as_millis()));
    if !failed.is_empty() {
        log(&format!(
            "{} problems:\n{}",
            failed.len(),
            failed.join("\n")
        ));
    }
    log(&format!("{}/compare.html", out.display()));
    log(&format!("{}/design.html", out.display()));
    failed
}

pub fn run(path: &Path) -> Vec<String> {
    let http = ReqwestGet::default();
    let mut ask = |q: &str| crate::prompt(q);
    let mut log = |line: &str| println!("{line}");
    run_with(path, &mut ask, &http, &mut log)
}
