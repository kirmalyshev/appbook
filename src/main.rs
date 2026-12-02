use appbook::books::build;
use appbook::detect::{detect_now, ReqwestGet};
use appbook::interview::interview;
use appbook::project::{locate, LocateOptions};
use appbook::quick::{open_design, quick_input, seed};
use appbook::run::{run, run_quick};
use appbook::skill::{link_skill, materialize_skill};
use appbook::spec::{load, missing, save};
use appbook::store::fetch_store;
use appbook::thumbs::thumbs;
use std::path::{Path, PathBuf};
use std::time::Instant;

const USAGE: &str = "usage: appbook [--version] [--help] [--no-interview] [appbook.yaml | <https-url> | <idea>] [--project <dir>] [--dir <path>] | interview | missing | fetch [--refresh] | build | thumbs [appbook.yaml] | skill";

enum Meta {
    Help,
    Version,
}

struct CliArgs {
    cmd: String,
    project: Option<String>,
    dir: Option<String>,
    refresh: bool,
    no_interview: bool,
    pos: Vec<String>,
    meta: Option<Meta>,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let commands = ["interview", "missing", "fetch", "build", "thumbs", "skill"];
    let cmd = if args
        .first()
        .map(|x| commands.contains(&x.as_str()))
        .unwrap_or(false)
    {
        args.remove(0)
    } else {
        "run".into()
    };
    let mut project = None;
    let mut dir = None;
    let mut refresh = false;
    let mut no_interview = false;
    let mut pos = Vec::new();
    let mut meta = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                meta = Some(Meta::Help);
                i += 1;
            }
            "--version" => {
                meta = Some(Meta::Version);
                i += 1;
            }
            "--project" => {
                let Some(value) = args.get(i + 1) else {
                    return Err(format!("--project needs a directory\n{USAGE}"));
                };
                project = Some(value.clone());
                i += 2;
            }
            "--dir" => {
                let Some(value) = args.get(i + 1) else {
                    return Err(format!("--dir needs a path\n{USAGE}"));
                };
                dir = Some(value.clone());
                i += 2;
            }
            "--refresh" => {
                refresh = true;
                i += 1;
            }
            "--no-interview" => {
                no_interview = true;
                i += 1;
            }
            x if x.starts_with('-') => {
                return Err(format!("unknown flag {x}\n{USAGE}"));
            }
            x => {
                pos.push(x.to_string());
                i += 1;
            }
        }
    }
    Ok(CliArgs {
        cmd,
        project,
        dir,
        refresh,
        no_interview,
        pos,
        meta,
    })
}

fn locate_path(project: Option<&str>, dirflag: Option<&str>, ask: bool) -> Result<PathBuf, String> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    locate(
        &cwd,
        LocateOptions {
            project,
            dir: dirflag,
            ask: if ask {
                Some(Box::new(appbook::prompt))
            } else {
                None
            },
            root: None,
        },
    )
    .map(|dir| dir.join("appbook.yaml"))
}

fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    match args.meta {
        Some(Meta::Help) => {
            println!("{USAGE}");
            return;
        }
        Some(Meta::Version) => {
            println!("appbook {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        None => {}
    }
    let (cmd, project, dirflag, refresh, no_interview, pos) = (
        args.cmd,
        args.project,
        args.dir,
        args.refresh,
        args.no_interview,
        args.pos,
    );
    let file = pos.first();
    let quick = if cmd == "run" {
        file.and_then(|x| quick_input(x))
    } else {
        None
    };
    if cmd == "run" && quick.is_none() {
        if let Some(file) = file {
            if !(file.ends_with(".yaml") || file.ends_with(".yml") || Path::new(file).exists()) {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
        }
    }
    let path: PathBuf = if quick.is_some() {
        match locate_path(project.as_deref(), dirflag.as_deref(), false) {
            Ok(path) => path,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        }
    } else if let Some(file) = file {
        PathBuf::from(file)
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(file))
    } else if cmd == "skill" {
        PathBuf::new()
    } else {
        let ask_needed = (cmd == "run" && !no_interview) || cmd == "interview";
        match locate_path(project.as_deref(), dirflag.as_deref(), ask_needed) {
            Ok(path) => path,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        }
    };
    let dir = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    if !["run", "interview", "missing", "skill"].contains(&cmd.as_str()) && !path.exists() {
        eprintln!(
            "{}: no such file; `appbook interview` creates it",
            path.display()
        );
        std::process::exit(2);
    }
    if cmd == "skill" {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let result = materialize_skill().and_then(|skill_dir| link_skill(&home, &skill_dir));
        match result {
            Ok(line) => {
                println!("{line}");
                return;
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }
    if let Some(input) = quick {
        let http = ReqwestGet::default();
        if let Err(e) = seed(&path, &input, &http) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        let failed = run_quick(&path);
        open_design(&dir.join("book"), &mut |line: &str| println!("{line}"));
        std::process::exit(if failed.is_empty() { 0 } else { 1 });
    }
    if cmd == "run" {
        let failed = if no_interview {
            run_quick(&path)
        } else {
            run(&path)
        };
        std::process::exit(if failed.is_empty() { 0 } else { 1 });
    }
    let mut spec = load(&path);
    let http = ReqwestGet::default();
    match cmd.as_str() {
        "interview" => {
            let mut quiet = |_: &str| {};
            let detection = detect_now(&spec, &dir, &http, &mut quiet);
            {
                let mut ask = |q: &str| appbook::prompt(q);
                interview(
                    &mut spec,
                    &mut ask,
                    |s| save(&path, s),
                    Some(&detection.parts),
                );
            }
            println!(
                "saved {}; still missing: {}",
                path.display(),
                missing(&spec, Some(&detection.parts)).len()
            );
        }
        "missing" => {
            let mut quiet = |_: &str| {};
            let detection = detect_now(&spec, &dir, &http, &mut quiet);
            let m = missing(&spec, Some(&detection.parts));
            if !m.is_empty() {
                println!("{}", m.join("\n"));
            }
            std::process::exit(if m.is_empty() { 0 } else { 1 });
        }
        "fetch" => {
            let t = Instant::now();
            let mut log = |line: &str| println!("{line}");
            let failed = fetch_store(&spec, &dir, &http, refresh, &mut log);
            println!("({} ms)", t.elapsed().as_millis());
            if !failed.is_empty() {
                eprintln!("failed:\n{}", failed.join("\n"));
                std::process::exit(1);
            }
        }
        "build" => {
            let t = Instant::now();
            let mut quiet = |_: &str| {};
            detect_now(&spec, &dir, &http, &mut quiet);
            let out = build(&spec, &dir);
            println!(
                "{}/compare.html\n{}/design.html\n({} ms)",
                out.display(),
                out.display(),
                t.elapsed().as_millis()
            );
        }
        "thumbs" => {
            let t = Instant::now();
            let mut log = |line: &str| println!("{line}");
            let failed = thumbs(&spec, &dir, &mut log, &http);
            println!("({} ms)", t.elapsed().as_millis());
            if !failed.is_empty() {
                eprintln!("{} captures failed:\n{}", failed.len(), failed.join("\n"));
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}
