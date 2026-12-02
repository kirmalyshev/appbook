use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const DEFAULT_DIR: &str = "product/appbook";

pub fn resolve_project(cwd: &Path, flag: Option<&str>) -> PathBuf {
    if let Some(flag) = flag {
        return cwd.join(flag);
    }
    let git = Command::new("git")
        .args(["-C", &cwd.to_string_lossy(), "rev-parse", "--show-toplevel"])
        .output();
    if let Ok(out) = git {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !text.is_empty() {
                return PathBuf::from(text);
            }
        }
    }
    cwd.to_path_buf()
}

fn find(project: &Path) -> Option<PathBuf> {
    let dflt = project.join(DEFAULT_DIR).join("appbook.yaml");
    if dflt.exists() {
        return dflt.parent().map(Path::to_path_buf);
    }
    let pat = project
        .join("product/**/appbook.yaml")
        .to_string_lossy()
        .to_string();
    let mut hits: Vec<PathBuf> = glob::glob(&pat).ok()?.flatten().collect();
    hits.sort();
    hits.first().and_then(|p| p.parent().map(Path::to_path_buf))
}

fn canonicalish(p: &Path) -> PathBuf {
    if p.exists() {
        return p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    }
    let mut missing = Vec::new();
    let mut cur = p.to_path_buf();
    while !cur.exists() {
        missing.push(cur.file_name().unwrap_or_default().to_os_string());
        if !cur.pop() {
            break;
        }
    }
    let mut base = cur.canonicalize().unwrap_or(cur);
    for part in missing.iter().rev() {
        base.push(part);
    }
    base
}

pub fn inside(path: &Path, root: &Path) -> bool {
    canonicalish(path).starts_with(canonicalish(root))
}

fn looks_like_appbook_checkout(project: &Path) -> bool {
    let cargo = fs::read_to_string(project.join("Cargo.toml")).unwrap_or_default();
    let mut package = false;
    for line in cargo.lines().map(str::trim) {
        if line.starts_with('[') {
            package = line == "[package]";
            continue;
        }
        if package {
            let mut parts = line.splitn(2, '=');
            if parts.next().map(str::trim) == Some("name")
                && parts.next().map(str::trim) == Some("\"appbook\"")
            {
                return true;
            }
        }
    }
    false
}

type AskFn<'a> = Box<dyn FnMut(&str) -> Option<String> + 'a>;

pub struct LocateOptions<'a> {
    pub project: Option<&'a str>,
    pub dir: Option<&'a str>,
    pub ask: Option<AskFn<'a>>,
    pub root: Option<&'a Path>,
}

pub fn locate(cwd: &Path, mut o: LocateOptions<'_>) -> Result<PathBuf, String> {
    let project = resolve_project(cwd, o.project);
    let found = find(&project);
    let rel = if let Some(dir) = o.dir {
        Some(dir.to_string())
    } else if found.is_none() {
        let answer = o.ask.as_mut().and_then(|ask| {
            ask(&format!(
                "Where should appbook keep this product's files, relative to {}? [{}]",
                project.display(),
                DEFAULT_DIR
            ))
        });
        Some(
            answer
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .unwrap_or_else(|| DEFAULT_DIR.to_string()),
        )
    } else {
        None
    };
    let data = if let Some(rel) = rel {
        project.join(rel)
    } else {
        found.unwrap()
    };
    let root = o
        .root
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let own_checkout = looks_like_appbook_checkout(&project) && inside(&data, &project);
    if inside(&data, &root) || own_checkout {
        return Err(format!(
            "{} is inside appbook itself; run it from the product's project (or pass --project <dir>)",
            data.display()
        ));
    }
    for d in ["", "store", "screens", "creatives", "boards", "book"] {
        fs::create_dir_all(data.join(d)).map_err(|e| format!("{}: {e}", data.join(d).display()))?;
    }
    let ignore = data.join(".gitignore");
    if !ignore.exists() {
        fs::write(&ignore, "book/\nstore/\n").map_err(|e| format!("{}: {e}", ignore.display()))?;
    }
    Ok(data)
}
